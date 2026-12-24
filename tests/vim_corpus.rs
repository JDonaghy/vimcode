//! Replays the engine-neutral Vim corpus (`tests/corpus/*.toml`) against two
//! drivers — vimcode's own `Engine` (`Builtin`), and `quadraui_vim::VimEngine`
//! driving that same `Engine` through `src/core/vim_bridge.rs` (`Quadraui`)
//! — no `nvim` needed for either.
//!
//! The fixtures are Neovim's recorded end states, exported from
//! `tests/nvim_conformance.rs`'s `CATEGORIES` by its `export_vim_corpus`
//! test (see that section's doc comment for the command) — except
//! `nvim.toml`, which is hand-authored (rows mined from Neovim's own test
//! suite). Format: `tests/corpus/README.md`.
//!
//! ## Known deviations — per driver, per area
//!
//! Cases a driver does not yet match are listed one label per line in
//! `tests/corpus/known_deviations/<driver>/<area>.txt` (`#` starts a comment;
//! a missing file is an empty list). One file per area keeps parallel fixes
//! in different areas from editing the same list. The gate is
//! **bidirectional**, like `nvim_conformance`'s `KNOWN_DEVIATIONS`:
//!
//!   * an unlisted label that fails → regression, test fails;
//!   * a listed label that passes → fix landed, test fails until the line
//!     is deleted;
//!   * a listed label that names no fixture in that area → stale, test fails.
//!
//! `VIM_CORPUS_FILTER=<label-substring>` restricts the run (and skips the
//! stale check); `VIM_CORPUS_VERBOSE=1` prints every failure, listed or not.
//! Both apply to every driver's `#[test]` — there is no per-driver filter.

mod common;

use common::vim_driver::{Builtin, Expect, Fixture, Pos, Quadraui, Selection, VimDriver};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use vimcode_core::RegType;

// ── TOML loading ──────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    case: Vec<RawCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCase {
    label: String,
    lines: Vec<String>,
    keys: String,
    #[serde(default)]
    setup: String,
    selections: Vec<RawSelection>,
    expect: RawExpect,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSelection {
    anchor: RawPos,
    head: RawPos,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct RawPos {
    line: usize,
    col: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExpect {
    lines: Vec<String>,
    selections: Vec<RawSelection>,
    mode: String,
    #[serde(default)]
    regs: Option<BTreeMap<String, RawReg>>,
    #[serde(default)]
    effects: Option<HashMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawReg {
    text: String,
    #[serde(rename = "type")]
    ty: String,
}

impl RawPos {
    fn pos(self) -> Pos {
        Pos::new(self.line, self.col)
    }
}

fn selections(raw: &[RawSelection]) -> Vec<Selection> {
    raw.iter()
        .map(|s| Selection {
            anchor: s.anchor.pos(),
            head: s.head.pos(),
        })
        .collect()
}

fn reg_type(name: &str, ty: &str) -> Result<RegType, String> {
    match ty {
        "charwise" => Ok(RegType::Charwise),
        "linewise" => Ok(RegType::Linewise),
        "blockwise" => Ok(RegType::Blockwise),
        other => Err(format!("register {name:?}: unknown type {other:?}")),
    }
}

/// Parse one corpus file's text into fixtures.
fn parse_corpus(text: &str) -> Result<Vec<Fixture>, String> {
    let raw: RawFile = toml::from_str(text).map_err(|e| e.to_string())?;
    raw.case
        .into_iter()
        .map(|c| {
            let regs = match c.expect.regs {
                None => None,
                Some(map) => {
                    let mut out = HashMap::new();
                    for (name, reg) in map {
                        let mut chars = name.chars();
                        let (Some(ch), None) = (chars.next(), chars.next()) else {
                            return Err(format!(
                                "{:?}: register name {name:?} is not one character",
                                c.label
                            ));
                        };
                        out.insert(ch, (reg.text, reg_type(&name, &reg.ty)?));
                    }
                    Some(out)
                }
            };
            Ok(Fixture {
                selections: selections(&c.selections),
                expect: Expect {
                    lines: c.expect.lines,
                    selections: selections(&c.expect.selections),
                    mode: c.expect.mode,
                    regs,
                    effects: c.expect.effects,
                },
                label: c.label,
                lines: c.lines,
                keys: c.keys,
                setup: c.setup,
            })
        })
        .collect()
}

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus")
}

/// Every `tests/corpus/<area>.toml`, sorted by area name.
fn load_corpus() -> Vec<(String, Vec<Fixture>)> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(corpus_dir())
        .expect("read tests/corpus")
        .map(|e| e.expect("read tests/corpus entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let area = p.file_stem().unwrap().to_string_lossy().into_owned();
            let text =
                std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let fixtures =
                parse_corpus(&text).unwrap_or_else(|e| panic!("parse {}: {e}", p.display()));
            (area, fixtures)
        })
        .collect()
}

/// Parse a deviation file: one label per line, `#` comments, blank lines
/// ignored, surrounding whitespace trimmed.
fn parse_deviations(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn deviations_dir(driver_name: &str) -> PathBuf {
    corpus_dir().join("known_deviations").join(driver_name)
}

/// `area`'s deviation list for `driver_name`; a missing file is an empty
/// list.
fn load_deviations(driver_name: &str, area: &str) -> Vec<String> {
    let path = deviations_dir(driver_name).join(format!("{area}.txt"));
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_deviations(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("read {}: {e}", path.display()),
    }
}

// ── Comparison ────────────────────────────────────────────────────────────

/// Compare `driver`'s end state against `fixture.expect`; `None` on a match,
/// otherwise a description of every mismatching field.
///
/// One tolerance, shared with `nvim_conformance`'s `run_case`: Neovim
/// reports a buffer ending in a newline as a trailing empty line, Ropey
/// does not, so trailing empty lines are ignored and the cursor may sit one
/// line earlier on the vimcode side in exactly that case.
fn compare(fixture: &Fixture, driver: &impl VimDriver) -> Option<String> {
    let want = &fixture.expect;
    let got_lines = driver.lines();
    let got_text = got_lines.join("\n");
    let want_text = want.lines.join("\n");
    let lines_ok = got_text.trim_end_matches('\n') == want_text.trim_end_matches('\n');

    let got_sel = driver.selections();
    let trailing_quirk =
        got_text.ends_with('\n') && want.lines.last().is_some_and(|l| l.is_empty());
    let pos_ok = |got: Pos, want: Pos| {
        got == want || (trailing_quirk && got.line + 1 == want.line && got.col == want.col)
    };
    let sel_ok = got_sel.len() == want.selections.len()
        && got_sel
            .iter()
            .zip(&want.selections)
            .all(|(g, w)| pos_ok(g.head, w.head) && pos_ok(g.anchor, w.anchor));

    let got_mode = driver.mode();
    let mode_ok = got_mode == want.mode;

    let mut regs_bad = Vec::new();
    if let Some(want_regs) = &want.regs {
        let got_regs = driver.regs();
        let mut names: Vec<&char> = want_regs.keys().collect();
        names.sort();
        for name in names {
            if got_regs.get(name) != want_regs.get(name) {
                regs_bad.push(format!(
                    "    reg {name:?}: want={:?} got={:?}",
                    want_regs[name],
                    got_regs.get(name)
                ));
            }
        }
    }

    if lines_ok && sel_ok && mode_ok && regs_bad.is_empty() {
        return None;
    }
    let mut tags = Vec::new();
    let mut detail = Vec::new();
    if !lines_ok {
        tags.push("LINES");
        detail.push(format!(
            "    lines: want={:?} got={:?}",
            want.lines, got_lines
        ));
    }
    if !sel_ok {
        tags.push("SEL");
        detail.push(format!(
            "    selections: want={:?} got={:?}",
            want.selections, got_sel
        ));
    }
    if !mode_ok {
        tags.push("MODE");
        detail.push(format!("    mode: want={:?} got={:?}", want.mode, got_mode));
    }
    if !regs_bad.is_empty() {
        tags.push("REGS");
        detail.extend(regs_bad);
    }
    Some(format!(
        "{} [{}] keys={:?} start={:?}@{:?}\n{}",
        tags.join("+"),
        fixture.label,
        fixture.keys,
        fixture.lines,
        fixture.selections,
        detail.join("\n")
    ))
}

// ── The bidirectional gate ────────────────────────────────────────────────

#[derive(Debug, Default, PartialEq, Eq)]
struct Verdict {
    /// Failing labels not in the deviation list.
    regressions: Vec<String>,
    /// Passing labels that are in the deviation list.
    fixed: Vec<String>,
    /// Deviation-list entries naming no fixture in the area.
    stale: Vec<String>,
}

/// `outcomes` is `(label, passed)` for every fixture that ran. `all_labels`
/// is the area's full fixture set for the stale check; `None` when a filter
/// meant most labels legitimately didn't run.
fn classify(
    outcomes: &[(&str, bool)],
    known: &[String],
    all_labels: Option<&HashSet<&str>>,
) -> Verdict {
    let known_set: HashSet<&str> = known.iter().map(String::as_str).collect();
    let mut verdict = Verdict::default();
    for (label, passed) in outcomes {
        match (known_set.contains(label), passed) {
            (false, false) => verdict.regressions.push(label.to_string()),
            (true, true) => verdict.fixed.push(label.to_string()),
            _ => {}
        }
    }
    if let Some(all) = all_labels {
        verdict.stale = known
            .iter()
            .filter(|l| !all.contains(l.as_str()))
            .cloned()
            .collect();
    }
    verdict
}

// ── Tests ─────────────────────────────────────────────────────────────────

/// Runs the whole corpus through `D`, enforcing `driver_name`'s bidirectional
/// known-deviations gate (`tests/corpus/known_deviations/<driver_name>/`).
/// Shared by [`vim_corpus_builtin`] and [`vim_corpus_quadraui`] so the two
/// drivers can never drift on how a fixture is loaded, compared, or
/// reported — only on `driver_name` and which deviation list applies.
fn run_vim_corpus<D: VimDriver>(driver_name: &str) {
    let corpus = load_corpus();
    assert!(
        !corpus.is_empty(),
        "no tests/corpus/*.toml found — regenerate with nvim_conformance's export_vim_corpus"
    );
    let filter = std::env::var("VIM_CORPUS_FILTER").ok();
    let verbose = std::env::var_os("VIM_CORPUS_VERBOSE").is_some();

    // Every deviation file must belong to an area that has a corpus file —
    // otherwise its entries are silently never checked.
    let areas: HashSet<&str> = corpus.iter().map(|(a, _)| a.as_str()).collect();
    if let Ok(entries) = std::fs::read_dir(deviations_dir(driver_name)) {
        for entry in entries {
            let path = entry.expect("read deviation dir entry").path();
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            assert!(
                path.extension().is_some_and(|x| x == "txt") && areas.contains(stem.as_str()),
                "{} matches no tests/corpus/<area>.toml",
                path.display()
            );
        }
    }

    let mut seen = HashSet::new();
    let mut problems = Vec::new();
    let (mut total, mut passed, mut listed) = (0usize, 0usize, 0usize);
    for (area, fixtures) in &corpus {
        for f in fixtures {
            assert!(
                seen.insert(f.label.as_str()),
                "duplicate corpus label {:?} — labels key the deviation lists",
                f.label
            );
        }
        let known = load_deviations(driver_name, area);
        let mut outcomes: Vec<(&str, bool)> = Vec::new();
        let mut detail: HashMap<&str, String> = HashMap::new();
        for f in fixtures {
            if filter.as_deref().is_some_and(|s| !f.label.contains(s)) {
                continue;
            }
            let driver = D::run(f);
            let result = compare(f, &driver);
            total += 1;
            // `load_deviations`/`parse_deviations` trims surrounding
            // whitespace off every list entry (so a human can indent one for
            // readability) — matched against `f.label.trim()` here, not the
            // raw label, so a label whose *own* text happens to carry
            // incidental leading/trailing whitespace (e.g. `misc.toml`'s
            // `"misc:dot after @: "`) can still be listed.
            let label = f.label.trim();
            match result {
                None => {
                    passed += 1;
                    outcomes.push((label, true));
                }
                Some(why) => {
                    if verbose {
                        eprintln!("{area}: {why}");
                    }
                    outcomes.push((label, false));
                    detail.insert(label, why);
                }
            }
        }
        listed += known.len();
        let all: HashSet<&str> = fixtures.iter().map(|f| f.label.trim()).collect();
        let verdict = classify(&outcomes, &known, filter.is_none().then_some(&all));
        let file = format!("tests/corpus/known_deviations/{driver_name}/{area}.txt");
        for label in &verdict.regressions {
            problems.push(format!(
                "REGRESSION ({area}): {}\n  (or, if intentional, add the label to {file})",
                detail[label.as_str()]
            ));
        }
        for label in &verdict.fixed {
            problems.push(format!(
                "FIXED ({area}): {label:?} now matches Neovim — delete it from {file}"
            ));
        }
        for label in &verdict.stale {
            problems.push(format!(
                "STALE ({area}): {label:?} in {file} names no fixture in tests/corpus/{area}.toml"
            ));
        }
    }
    eprintln!(
        "vim corpus ({driver_name}): {passed}/{total} match, {} failing, {listed} listed deviations",
        total - passed
    );
    assert!(problems.is_empty(), "\n\n{}\n", problems.join("\n\n"));
}

#[test]
fn vim_corpus_builtin() {
    run_vim_corpus::<Builtin>("builtin");
}

/// Measures how much of the corpus `quadraui_vim::VimEngine` already matches
/// when driving vimcode's own `Engine` through `src/core/vim_bridge.rs` —
/// see that module's doc comment. Run both this and [`vim_corpus_builtin`]
/// with `VIM_CORPUS_VERBOSE=1 cargo test --test vim_corpus -- --nocapture`
/// to see both drivers' pass counts side by side.
#[test]
fn vim_corpus_quadraui() {
    run_vim_corpus::<Quadraui>("quadraui");
}

#[test]
fn deviation_gate_is_bidirectional() {
    let known = vec!["listed-fail".to_string(), "listed-pass".to_string()];
    let all: HashSet<&str> = ["listed-fail", "listed-pass", "new-fail", "ok"]
        .into_iter()
        .collect();
    let outcomes = [
        ("listed-fail", false),
        ("listed-pass", true),
        ("new-fail", false),
        ("ok", true),
    ];
    let verdict = classify(&outcomes, &known, Some(&all));
    assert_eq!(verdict.regressions, vec!["new-fail".to_string()]);
    assert_eq!(verdict.fixed, vec!["listed-pass".to_string()]);
    assert!(verdict.stale.is_empty());

    let stale = classify(&[], &["gone".to_string()], Some(&all));
    assert_eq!(stale.stale, vec!["gone".to_string()]);
    // A filtered run never reports stale entries.
    assert!(classify(&[], &["gone".to_string()], None).stale.is_empty());
}

#[test]
fn deviation_files_ignore_comments_and_blank_lines() {
    let text = "# heading\n\n  op:a  \n# TODO(#1): note\nop:b\n";
    assert_eq!(
        parse_deviations(text),
        vec!["op:a".to_string(), "op:b".to_string()]
    );
}

#[test]
fn corpus_parser_reads_the_readme_format_including_regs() {
    let text = r#"
[[case]]
label = "visual: v3l selects three chars"
lines = ["café 日本語 end"]
keys = "v3l"

[[case.selections]]
anchor = { line = 0, col = 3 }
head   = { line = 0, col = 3 }

[case.expect]
lines = ["café 日本語 end"]
mode = "visual"
regs = { a = { text = "x", type = "linewise" } }

[[case.expect.selections]]
anchor = { line = 0, col = 3 }
head   = { line = 0, col = 6 }
"#;
    let fixtures = parse_corpus(text).expect("README example parses");
    assert_eq!(fixtures.len(), 1);
    let f = &fixtures[0];
    assert_eq!(f.setup, "");
    assert_eq!(f.selections, vec![Selection::cursor(Pos::new(0, 3))]);
    assert_eq!(
        f.expect.selections,
        vec![Selection {
            anchor: Pos::new(0, 3),
            head: Pos::new(0, 6)
        }]
    );
    let regs = f.expect.regs.as_ref().expect("regs parsed");
    assert_eq!(regs[&'a'], ("x".to_string(), RegType::Linewise));
    // The README's own lines/selection/mode match `Builtin`; only the
    // register this test adds (never written by `v3l`) is reported.
    let why = compare(f, &Builtin::run(f)).expect("register `a` mismatch reported");
    assert!(why.starts_with("REGS "), "{why}");
}

#[test]
fn compare_flags_each_mismatching_field() {
    let mut f = Fixture {
        label: "self-test:compare".to_string(),
        lines: vec!["abc".to_string()],
        selections: vec![Selection::cursor(Pos::new(0, 0))],
        keys: "x".to_string(),
        setup: String::new(),
        expect: Expect {
            lines: vec!["bc".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 0))],
            mode: "normal".to_string(),
            regs: None,
            effects: None,
        },
    };
    assert_eq!(compare(&f, &Builtin::run(&f)), None);

    f.expect.lines = vec!["abc".to_string()];
    f.expect.selections = vec![Selection::cursor(Pos::new(0, 1))];
    f.expect.mode = "insert".to_string();
    let why = compare(&f, &Builtin::run(&f)).expect("mismatch reported");
    assert!(why.starts_with("LINES+SEL+MODE "), "{why}");
}

#[test]
fn unknown_fixture_fields_are_rejected() {
    let text = "[[case]]\nlabel = \"x\"\nlines = [\"a\"]\nkeys = \"x\"\nbogus = 1\n\
                [[case.selections]]\nanchor = { line = 0, col = 0 }\nhead = { line = 0, col = 0 }\n\
                [case.expect]\nlines = [\"\"]\nmode = \"normal\"\n";
    let err = parse_corpus(text).expect_err("unknown field rejected");
    assert!(err.contains("bogus"), "{err}");
}
