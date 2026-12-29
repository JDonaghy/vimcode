//! `vim_engine = "shadow"`: the built-in engine stays authoritative while
//! `quadraui_vim::VimEngine` runs on a snapshot of every eligible key, and
//! each difference between the two is counted and logged
//! (`src/core/vim_bridge.rs`).
//!
//! * [`stub_engine_that_differs_once_logs_exactly_one_entry`] — a shadow
//!   engine that differs on exactly one key produces exactly one log line
//!   with the documented fields.
//! * [`shadow_never_changes_builtin_results_across_the_corpus`] — with
//!   `shadow`, every corpus fixture ends with the same text, cursor, mode,
//!   registers and clipboard writes as `builtin`.
//! * [`shadow_differences_across_the_corpus_are_listed`] — every corpus
//!   fixture runs through both engines; a fixture whose keys produced a
//!   difference must be listed in
//!   `tests/corpus/known_deviations/shadow/<area>.txt`, and a listed one
//!   that no longer differs must be removed (the same bidirectional gate as
//!   `tests/vim_corpus.rs`). `VIM_SHADOW_VERBOSE=1` prints each difference.

mod common;

use common::engine_with;
use common::vim_driver::{Builtin, Fixture, Pos, Selection, VimDriver};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use vimcode_core::core::settings::VimEngineKind;
use vimcode_core::core::vim_bridge::{RopeTextBuffer, ShadowEngine, SnapshotRegisters};
use vimcode_core::Engine;

// ── Corpus loading (the fields this suite needs) ─────────────────────────

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus")
}

fn pos(v: &toml::Value) -> Pos {
    Pos::new(
        v["line"].as_integer().unwrap() as usize,
        v["col"].as_integer().unwrap() as usize,
    )
}

fn load_corpus() -> Vec<(String, Vec<Fixture>)> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(corpus_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let area = p.file_stem().unwrap().to_string_lossy().into_owned();
            let doc: toml::Value = toml::from_str(&std::fs::read_to_string(&p).unwrap())
                .unwrap_or_else(|e| panic!("parse {}: {e}", p.display()));
            let cases = doc
                .get("case")
                .and_then(|c| c.as_array())
                .cloned()
                .unwrap_or_default();
            let fixtures = cases
                .iter()
                .map(|c| Fixture {
                    label: c["label"].as_str().unwrap().to_string(),
                    lines: c["lines"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|l| l.as_str().unwrap().to_string())
                        .collect(),
                    selections: c["selections"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| Selection {
                            anchor: pos(&s["anchor"]),
                            head: pos(&s["head"]),
                        })
                        .collect(),
                    keys: c["keys"].as_str().unwrap().to_string(),
                    setup: c
                        .get("setup")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string(),
                    ..Fixture::default()
                })
                .collect();
            (area, fixtures)
        })
        .collect()
}

fn load_deviations(area: &str) -> Vec<String> {
    let path = corpus_dir()
        .join("known_deviations/shadow")
        .join(format!("{area}.txt"));
    match std::fs::read_to_string(&path) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("read {}: {e}", path.display()),
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// Installs a clipboard that records every write and serves the latest one
/// back, so `"+y`/`"+p` round-trip and the writes can be compared.
fn record_clipboard(engine: &mut Engine) -> Rc<RefCell<Vec<String>>> {
    let writes = Rc::new(RefCell::new(Vec::new()));
    let w = writes.clone();
    engine.clipboard_write = Some(Box::new(move |text: &str| {
        w.borrow_mut().push(text.to_string());
        Ok(())
    }));
    let r = writes.clone();
    engine.clipboard_read = Some(Box::new(move || {
        Ok(r.borrow().last().cloned().unwrap_or_default())
    }));
    writes
}

struct Outcome {
    lines: Vec<String>,
    selections: Vec<Selection>,
    mode: String,
    regs: BTreeMap<char, (String, vimcode_core::RegType)>,
    clipboard: Vec<String>,
}

fn run_fixture(fixture: &Fixture, engine_kind: VimEngineKind) -> (Outcome, Builtin) {
    let mut driver = Builtin::from_fixture(fixture);
    let clipboard = record_clipboard(driver.engine_mut());
    driver.engine_mut().settings.vim_engine = engine_kind;
    driver.feed_keys(&fixture.keys);
    let outcome = Outcome {
        lines: driver.lines(),
        selections: driver.selections(),
        mode: driver.mode(),
        regs: driver.regs().into_iter().collect(),
        clipboard: clipboard.borrow().clone(),
    };
    (outcome, driver)
}

fn shadow_engine(text: &str) -> Engine {
    let mut engine = engine_with(text);
    engine.settings.vim_engine = VimEngineKind::Shadow;
    engine
}

fn send(engine: &mut Engine, keys: &str) {
    common::vim_driver::send_keys(engine, keys);
}

/// Wraps the real shared engine but appends `X` to the snapshot on its
/// `differ_on`-th key (1-based) — one known difference.
struct DiffersOnce {
    inner: quadraui_vim::VimEngine,
    seen: usize,
    differ_on: usize,
}

impl ShadowEngine for DiffersOnce {
    fn handle_key(
        &mut self,
        buf: &mut RopeTextBuffer,
        ctx: &quadraui_vim::HostContext,
        regs: &mut SnapshotRegisters<'_>,
        key: quadraui_text::Key,
        mods: quadraui_text::Modifiers,
    ) -> Vec<quadraui_text::Effect> {
        let effects = ShadowEngine::handle_key(&mut self.inner, buf, ctx, regs, key, mods);
        self.seen += 1;
        if self.seen == self.differ_on {
            use quadraui_text::TextBuffer;
            let last = buf.line_count() - 1;
            let col = buf.line_len(last);
            buf.apply(quadraui_text::Edit::insert(
                quadraui_text::Pos::new(last, col),
                "X",
            ))
            .unwrap();
        }
        effects
    }

    fn mode(&self) -> quadraui_vim::Mode {
        ShadowEngine::mode(&self.inner)
    }

    fn selections(&self) -> quadraui_text::Selections {
        ShadowEngine::selections(&self.inner)
    }

    fn resync(&mut self, mode: quadraui_vim::Mode, selections: quadraui_text::Selections) {
        self.inner.resync(mode, selections)
    }

    fn set_scroll_top(&mut self, scroll_top: usize) {
        ShadowEngine::set_scroll_top(&mut self.inner, scroll_top)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[test]
fn stub_engine_that_differs_once_logs_exactly_one_entry() {
    let dir = std::env::temp_dir().join(format!("vimcode-shadow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let log = dir.join("differences.jsonl");

    let mut engine = shadow_engine("alpha beta gamma");
    engine.vim_shadow_install(Box::new(DiffersOnce {
        inner: quadraui_vim::VimEngine::new(),
        seen: 0,
        differ_on: 2,
    }));
    engine.vim_shadow_set_log_path(Some(log.clone()));
    send(&mut engine, "wwbx");

    assert_eq!(engine.buffer().to_string(), "alpha eta gamma");
    let report = engine.vim_shadow_report().expect("shadow report");
    assert_eq!(report.differences, 1, "{report:?}");
    assert_eq!(report.compared, 4, "{report:?}");

    let text = std::fs::read_to_string(&log).expect("log written");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "exactly one entry: {text}");
    let entry: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(entry["key_seq_tail"], "ww");
    assert_eq!(entry["before"]["lines"][0], "alpha beta gamma");
    assert_eq!(entry["before"]["cursor"]["col"], 6);
    assert_eq!(entry["builtin_after"]["lines"][0], "alpha beta gamma");
    assert_eq!(entry["builtin_after"]["cursor"]["col"], 11);
    assert_eq!(entry["crate_after"]["lines"][0], "alpha beta gammaX");
    assert_eq!(entry["crate_after"]["mode"], "normal");
    assert_eq!(engine.vim_shadow_entries().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shadow_resynchronises_so_one_divergence_is_logged_once() {
    // The shared engine's `.`/marks are never seeded from the built-in
    // engine, so a cursor moved by something other than a key (a click)
    // must resync silently rather than count as a difference.
    let mut engine = shadow_engine("one two three\nfour five six");
    send(&mut engine, "w");
    engine.view_mut().cursor = vimcode_core::Cursor { line: 1, col: 5 };
    send(&mut engine, "w");
    let report = engine.vim_shadow_report().unwrap();
    assert_eq!(report.differences, 0, "{report:?}");
    assert_eq!(report.compared, 2);
    assert_eq!(engine.cursor().col, 10);
}

/// Whole Insert/Replace sessions, each repeated by `.`, run through both
/// engines with every key compared — including the Insert-mode keys the
/// shadow engine reaches vimcode's own logic for through its host hooks.
#[test]
fn shadow_compares_whole_insert_sessions_and_their_dot_repeat() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "one two\nthree four",
            "ciwfoo<Esc>w.",
            "foo foo\nthree four",
        ),
        ("ab\ncd", "3ix<Esc>j0.", "xxxab\nxxxcd"),
        ("ab\ncd", "Ayz<Esc>j.", "abyz\ncdyz"),
        ("ab\ncd", "onew<Esc>j.", "ab\nnew\ncd\nnew"),
        ("abcd\nefgh", "RXY<Esc>j0.", "XYcd\nXYgh"),
        ("abc\ndef\nghi", "l<C-v>jI-<Esc>j.", "a-bc\nd--ef\ng-hi"),
    ];
    for (text, keys, want) in cases {
        let mut engine = shadow_engine(text);
        send(&mut engine, keys);
        assert_eq!(engine.buffer().to_string(), *want, "{keys}");
        let report = engine.vim_shadow_report().unwrap();
        assert_eq!(
            report.differences,
            0,
            "{keys}: {report:?}\n{:?}",
            engine.vim_shadow_entries()
        );
        assert_eq!(report.skipped, 0, "{keys}: every key compared — {report:?}");
        assert!(report.compared >= keys.len() / 2, "{keys}: {report:?}");
    }
}

/// The Insert-mode keys shadow mode used to skip — `<CR>` with
/// auto-indent, an abbreviation trigger, `Ctrl-N` — are compared now.
#[test]
fn shadow_compares_autoindent_abbreviation_and_completion_keys() {
    let mut engine = shadow_engine("if x {\nfoobar\nf");
    engine.settings.smartindent = true;
    engine.settings.abbreviations = vec!["i teh the".to_string()];
    engine.rebuild_user_abbrevs();
    send(&mut engine, "A<CR>teh <Esc>GA<C-n><Esc>");
    assert_eq!(
        engine.buffer().to_string(),
        "if x {\n    the \nfoobar\nfoobar"
    );
    let report = engine.vim_shadow_report().unwrap();
    assert_eq!(
        report.differences,
        0,
        "{report:?}\n{:?}",
        engine.vim_shadow_entries()
    );
    assert_eq!(report.skipped, 0, "{report:?}");
}

#[test]
fn shadow_skips_ex_commands_and_counts_them() {
    let mut engine = shadow_engine("a\nb\nc");
    send(&mut engine, ":2<CR>x");
    let report = engine.vim_shadow_report().unwrap();
    assert_eq!(report.differences, 0, "{report:?}");
    assert!(report.skipped >= 1, "{report:?}");
    assert_eq!(engine.buffer().to_string(), "a\n\nc");
}

#[test]
fn shadow_skips_keys_sent_to_a_focused_panel() {
    // `j` with Source Control focused is routed to `handle_sc_key`
    // (`handle_key_dispatch`, `src/core/engine/keys.rs`), never reaching
    // the editor at all. Shadowing it would run the shared engine on the
    // editor snapshot while the built-in engine never touched it — a false
    // "difference" full of buffer text, not a real one.
    let mut engine = shadow_engine("alpha beta\ngamma delta");
    engine.sc_has_focus = true;
    send(&mut engine, "j");
    let report = engine.vim_shadow_report().unwrap();
    assert_eq!(report.differences, 0, "{report:?}");
    assert_eq!(report.compared, 0, "{report:?}");
    assert_eq!(
        report.skip_reasons.get("overlay").copied().unwrap_or(0),
        1,
        "{report:?}"
    );
}

#[test]
fn vim_shadow_report_summarises_counts_by_key() {
    let mut engine = shadow_engine("alpha beta");
    engine.vim_shadow_install(Box::new(DiffersOnce {
        inner: quadraui_vim::VimEngine::new(),
        seen: 0,
        differ_on: 1,
    }));
    send(&mut engine, "ww:VimShadowReport<CR>");
    let msg = engine.message.clone();
    assert!(
        msg.contains("2 compared, 1 differences"),
        "report message: {msg}"
    );
    assert!(
        msg.lines()
            .any(|l| l.split_whitespace().collect::<Vec<_>>() == ["w", "2", "1", "0"]),
        "per-key row for `w`: {msg}"
    );
}

#[test]
fn default_builtin_engine_runs_no_shadow() {
    let mut engine = engine_with("alpha beta");
    assert_eq!(engine.settings.vim_engine, VimEngineKind::Builtin);
    send(&mut engine, "wdw");
    assert!(engine.vim_shadow_report().is_none());
    engine.execute_command("VimShadowReport");
    assert!(engine.message.contains("off"), "{}", engine.message);
}

#[test]
fn vim_engine_is_a_set_option() {
    let mut engine = engine_with("");
    engine.execute_command("set vim_engine=shadow");
    assert_eq!(engine.settings.vim_engine, VimEngineKind::Shadow);
    engine.execute_command("set vim_engine=builtin");
    assert_eq!(engine.settings.vim_engine, VimEngineKind::Builtin);
}

#[test]
fn shadow_never_changes_builtin_results_across_the_corpus() {
    let mut problems = Vec::new();
    for (area, fixtures) in load_corpus() {
        for f in &fixtures {
            let (plain, _) = run_fixture(f, VimEngineKind::Builtin);
            let (shadowed, _) = run_fixture(f, VimEngineKind::Shadow);
            let mut bad = Vec::new();
            if plain.lines != shadowed.lines {
                bad.push(format!("lines {:?} vs {:?}", plain.lines, shadowed.lines));
            }
            if plain.selections != shadowed.selections {
                bad.push(format!(
                    "selections {:?} vs {:?}",
                    plain.selections, shadowed.selections
                ));
            }
            if plain.mode != shadowed.mode {
                bad.push(format!("mode {} vs {}", plain.mode, shadowed.mode));
            }
            if plain.regs != shadowed.regs {
                bad.push(format!("regs {:?} vs {:?}", plain.regs, shadowed.regs));
            }
            if plain.clipboard != shadowed.clipboard {
                bad.push(format!(
                    "clipboard {:?} vs {:?}",
                    plain.clipboard, shadowed.clipboard
                ));
            }
            if !bad.is_empty() {
                problems.push(format!("{area} [{}]: {}", f.label, bad.join("; ")));
            }
        }
    }
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

#[test]
fn shadow_differences_across_the_corpus_are_listed() {
    let verbose = std::env::var_os("VIM_SHADOW_VERBOSE").is_some();
    let mut problems = Vec::new();
    let (mut total, mut differing, mut compared, mut skipped) = (0, 0, 0, 0);
    for (area, fixtures) in load_corpus() {
        let known = load_deviations(&area);
        let known_set: HashSet<&str> = known.iter().map(String::as_str).collect();
        let all: HashSet<&str> = fixtures.iter().map(|f| f.label.trim()).collect();
        let file = format!("tests/corpus/known_deviations/shadow/{area}.txt");
        for f in &fixtures {
            let (_, driver) = run_fixture(f, VimEngineKind::Shadow);
            let report = driver.engine().vim_shadow_report().unwrap_or_default();
            total += 1;
            compared += report.compared;
            skipped += report.skipped;
            let label = f.label.trim();
            let differs = report.differences > 0;
            if differs {
                differing += 1;
                if verbose {
                    for entry in driver.engine().vim_shadow_entries() {
                        eprintln!("{area} [{label}] keys={:?}: {entry}", f.keys);
                    }
                }
            }
            match (differs, known_set.contains(label)) {
                (true, false) => problems.push(format!(
                    "DIFFERENCE ({area}) [{label}] keys={:?}: {:?}\n  (list it in {file} and file it on quadraui)",
                    f.keys,
                    driver.engine().vim_shadow_entries()
                )),
                (false, true) => problems.push(format!(
                    "FIXED ({area}) [{label}] no longer differs — delete it from {file}"
                )),
                _ => {}
            }
        }
        for label in &known {
            if !all.contains(label.as_str()) {
                problems.push(format!(
                    "STALE ({area}) {label:?} in {file} names no fixture"
                ));
            }
        }
    }
    eprintln!(
        "vim shadow: {differing}/{total} fixtures differ; {compared} keys compared, {skipped} skipped"
    );
    assert!(problems.is_empty(), "\n\n{}\n", problems.join("\n\n"));
}

/// Shadow overhead per key. Run with
/// `cargo test --release --test vim_differential -- --ignored --nocapture
/// shadow_overhead`.
#[test]
#[ignore = "timing measurement, not a correctness check"]
fn shadow_overhead() {
    let text: String = (0..2000)
        .map(|i| format!("line {i} with some words to move across\n"))
        .collect();
    let keys = "wwwbbjjjkkxu".repeat(50) + "ihello world<Esc>";
    let time = |kind: VimEngineKind| {
        let mut engine = engine_with(&text);
        engine.settings.vim_engine = kind;
        let start = std::time::Instant::now();
        send(&mut engine, &keys);
        let n = common::vim_driver::parse_keys(&keys).len();
        start.elapsed().as_secs_f64() * 1e6 / n as f64
    };
    let builtin = time(VimEngineKind::Builtin);
    let shadow = time(VimEngineKind::Shadow);
    eprintln!(
        "per key: builtin {builtin:.1}µs, shadow {shadow:.1}µs (+{:.1}µs)",
        shadow - builtin
    );
}
