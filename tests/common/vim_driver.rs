//! Engine-neutral Vim-conformance fixture format and driver trait.
//!
//! The full format is documented in `tests/corpus/README.md`; this module
//! defines its in-memory shape ([`Fixture`], [`Pos`], [`Selection`]) and the
//! [`VimDriver`] trait a corpus runner drives, plus [`Builtin`] — the
//! `VimDriver` that runs a fixture through vimcode's own [`Engine`] rather
//! than a real Neovim. [`Builtin`] is also what
//! `tests/nvim_conformance.rs`'s `run_in_vimcode` is built on, so the
//! Neovim-oracle suite and the plain (non-oracle) corpus share one
//! key-sending and `setup`-parsing implementation.
//!
//! No fixtures are loaded from disk yet — generating `tests/corpus/*.toml`
//! and an nvim-RPC-backed `VimDriver` are later children of #2253/#2120.

use std::collections::HashMap;

use vimcode_core::{Cursor, Engine, Mode, RegType, Settings};

use super::engine_with;

// ── Fixture format ──────────────────────────────────────────────────────────

/// A zero-based buffer position. `col` counts `char`s (Unicode scalar
/// values) — never bytes, and never a display/virtual column. See
/// `tests/corpus/README.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// One selection range: `anchor` is the fixed end, `head` is where the
/// cursor sits (the end that moves). A plain cursor is `anchor == head`;
/// Visual modes set a real, distinct `anchor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
}

impl Selection {
    /// A plain cursor: `anchor` and `head` at the same position.
    pub fn cursor(pos: Pos) -> Self {
        Self {
            anchor: pos,
            head: pos,
        }
    }

    /// True for a plain cursor (no open Visual-mode range).
    pub fn is_cursor(&self) -> bool {
        self.anchor == self.head
    }
}

/// What a fixture asserts after `keys` runs. `regs` and `effects` are
/// asserted only when `Some` — see `tests/corpus/README.md`.
#[derive(Debug, Clone, Default)]
pub struct Expect {
    pub lines: Vec<String>,
    pub selections: Vec<Selection>,
    pub mode: String,
    pub regs: Option<HashMap<char, (String, RegType)>>,
    /// Side-effect assertions that aren't buffer/selection/mode/register
    /// state (a status message, a mark, …). Shape not yet fixed — the
    /// child that first needs one defines it, alongside the runner that
    /// reads `expect` at all.
    pub effects: Option<HashMap<String, String>>,
}

/// One engine-neutral Vim-behaviour case: initial buffer and selection
/// state, an optional `setup` snippet (the same `vim.o.<name>=<value>` /
/// `vim.keymap.set(...)` subset [`apply_setup`] parses), the `keys` to
/// send, and what running them should produce. See
/// `tests/corpus/README.md` for the full format. No `*.toml` fixture files
/// exist yet, and nothing reads `expect` — generating fixtures and the
/// runner that asserts on `expect` are later children.
#[derive(Debug, Clone, Default)]
pub struct Fixture {
    pub label: String,
    pub lines: Vec<String>,
    /// The starting selection(s) — today always exactly one. A `head`
    /// distinct from its `anchor` starts [`Builtin`] in char-wise Visual
    /// mode; author `keys` from Normal mode instead when a specific Visual
    /// sub-mode (`V`, `<C-v>`) matters.
    pub selections: Vec<Selection>,
    pub keys: String,
    pub setup: String,
    pub expect: Expect,
}

// ── Driver trait ─────────────────────────────────────────────────────────

/// An engine-neutral way to run a [`Fixture`] and read back its result.
/// [`Builtin`] is the only implementation today; a Neovim-RPC-backed one
/// (so the same fixtures run against a real oracle) is a later child.
pub trait VimDriver {
    /// Build the driver's buffer/selection/`setup` state from `fixture`,
    /// without sending `fixture.keys` yet.
    fn from_fixture(fixture: &Fixture) -> Self
    where
        Self: Sized;

    /// Feed a raw Vim-notation key sequence (`<Esc>`, `<C-x>`, literal
    /// characters) — the same grammar `fixture.keys` uses.
    fn feed_keys(&mut self, keys: &str);

    /// The buffer's lines, one `String` per line.
    fn lines(&self) -> Vec<String>;

    /// The current selection(s) — a plain cursor is one element with
    /// `anchor == head`.
    fn selections(&self) -> Vec<Selection>;

    /// The current mode, as one of the lowercase names documented in
    /// `tests/corpus/README.md` (`"normal"`, `"insert"`, `"visual"`, …).
    fn mode(&self) -> String;

    /// Every register currently holding a value: `(text, type)`.
    fn regs(&self) -> HashMap<char, (String, RegType)>;

    /// Build from `fixture`, send `fixture.keys`, and return the driver
    /// ready for its `lines`/`selections`/`mode`/`regs` to be read.
    fn run(fixture: &Fixture) -> Self
    where
        Self: Sized,
    {
        let mut driver = Self::from_fixture(fixture);
        driver.feed_keys(&fixture.keys);
        driver
    }
}

// ── Builtin: run a fixture through vimcode's own Engine ─────────────────

/// Runs a [`Fixture`] through vimcode's own [`Engine`].
pub struct Builtin {
    engine: Engine,
}

impl Builtin {
    /// Wrap an already-configured engine. Lets a caller with its own
    /// calibration needs outside the generic fixture format — such as
    /// `tests/nvim_conformance.rs`'s `run_in_vimcode`, which pins
    /// `shiftwidth`/`expandtab`/`tabstop`/`wrap`/viewport dims to match its
    /// Neovim oracle before any `setup` runs — build the engine itself and
    /// still get [`VimDriver::feed_keys`]/read-back for free.
    pub fn from_engine(engine: Engine) -> Self {
        Self { engine }
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }
}

impl VimDriver for Builtin {
    fn from_fixture(fixture: &Fixture) -> Self {
        let text = fixture.lines.join("\n");
        let mut engine = engine_with(&text);
        if !fixture.setup.trim().is_empty() {
            if let Err(why) = apply_setup(&mut engine.settings, &fixture.setup) {
                panic!("fixture {:?}: bad `setup` — {why}", fixture.label);
            }
            engine.rebuild_user_keymaps();
        }
        apply_selection(&mut engine, &fixture.selections);
        Self { engine }
    }

    fn feed_keys(&mut self, keys: &str) {
        send_keys(&mut self.engine, keys);
    }

    fn lines(&self) -> Vec<String> {
        buffer_lines(&self.engine)
    }

    fn selections(&self) -> Vec<Selection> {
        read_selection(&self.engine)
    }

    fn mode(&self) -> String {
        mode_name(self.engine.mode).to_string()
    }

    fn regs(&self) -> HashMap<char, (String, RegType)> {
        self.engine.registers.clone()
    }
}

/// Place the engine's cursor — and, for an open selection, its Visual
/// anchor and mode — at `selections`' one entry.
fn apply_selection(engine: &mut Engine, selections: &[Selection]) {
    let Some(sel) = selections.first() else {
        return;
    };
    engine.view_mut().cursor = Cursor {
        line: sel.head.line,
        col: sel.head.col,
    };
    if sel.anchor != sel.head {
        engine.visual_anchor = Some(Cursor {
            line: sel.anchor.line,
            col: sel.anchor.col,
        });
        engine.mode = Mode::Visual;
    }
}

fn buffer_lines(engine: &Engine) -> Vec<String> {
    let text = engine.buffer().to_string();
    if text.is_empty() {
        return vec![String::new()];
    }
    text.split('\n').map(str::to_string).collect()
}

fn read_selection(engine: &Engine) -> Vec<Selection> {
    let cursor = *engine.cursor();
    let head = Pos::new(cursor.line, cursor.col);
    let anchor = match engine.mode {
        Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
            let a = engine.visual_anchor.unwrap_or(cursor);
            Pos::new(a.line, a.col)
        }
        _ => head,
    };
    vec![Selection { anchor, head }]
}

/// The fixture format's mode names, documented in `tests/corpus/README.md`.
/// Lowercase and spelled out (`"visual_line"`, not Neovim's `"V"`) since the
/// format is shared with the engine-neutral VS Code-mode corpus and makes no
/// attempt to mirror `nvim_get_mode()`'s own short codes.
fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Normal => "normal",
        Mode::Insert => "insert",
        Mode::Replace => "replace",
        Mode::Command => "command",
        Mode::Search => "search",
        Mode::Visual => "visual",
        Mode::VisualLine => "visual_line",
        Mode::VisualBlock => "visual_block",
    }
}

// ── Key-sequence tokenizing + sending ────────────────────────────────────
//
// Shared by `Builtin` here and by `tests/nvim_conformance.rs` (`send_keys`,
// `send_keys_multi`, `apply_setup` itself, and the oracle-side
// `nvim_key_tokens`, which renders `tokenize_keys`' output back out for
// `nvim_input` instead of mapping it onto vimcode key names).

/// Drain the macro playback queue — the UI pumps this every frame, so a
/// harness that doesn't will see `@a` do nothing at all.
pub fn pump(engine: &mut Engine) {
    let mut n = 0;
    while !engine.macro_playback_queue.is_empty() && n < 100_000 {
        engine.advance_macro_playback();
        n += 1;
    }
}

pub fn press_char(engine: &mut Engine, ch: char) {
    engine.handle_key(&ch.to_string(), Some(ch), false);
    pump(engine);
}

pub fn press_special(engine: &mut Engine, name: &str) {
    engine.handle_key(name, None, false);
    pump(engine);
}

pub fn press_ctrl(engine: &mut Engine, ch: char) {
    engine.handle_key(&ch.to_string(), Some(ch), true);
    pump(engine);
}

/// One tokenized unit of a Vim-style key sequence, in vimcode's own key
/// names (`<Esc>` already mapped to `"Escape"`, etc).
pub enum KeyUnit {
    Char(char),
    Special(String),
    Ctrl(char),
}

/// One token of a key sequence, still in **Neovim's** notation.
///
/// Deliberately distinct from [`KeyUnit`], which has already been
/// translated into vimcode's key names (`<Esc>` → `"Escape"`) and so cannot
/// be turned back into something `nvim_input` understands.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyToken {
    /// A literal character.
    Char(char),
    /// An angle-bracket key, *without* its brackets: `Esc`, `C-d`, `CR`, …
    Angle(String),
}

/// Split a Vim-style key sequence into tokens, without sending them
/// anywhere or renaming anything.
///
/// This is the single place a fixture's `keys` string is given meaning:
/// [`parse_keys`] maps these onto vimcode key names for the engine side,
/// and `nvim_key_tokens` (in `tests/nvim_conformance.rs`) renders them
/// straight back out for the oracle side, so the two sides cannot disagree
/// about where one keystroke ends and the next begins.
pub fn tokenize_keys(keys: &str) -> Vec<KeyToken> {
    let mut tokens = Vec::new();
    let mut chars = keys.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let rest: String = chars.clone().collect();
            let has_closing = rest.contains('>');
            let starts_special = chars
                .peek()
                .map(|&c| c.is_ascii_uppercase() || c == 'C')
                .unwrap_or(false);
            if has_closing && starts_special {
                let name: String = chars.by_ref().take_while(|&c| c != '>').collect();
                tokens.push(KeyToken::Angle(name));
            } else {
                tokens.push(KeyToken::Char('<'));
            }
        } else {
            tokens.push(KeyToken::Char(ch));
        }
    }
    tokens
}

/// Tokenize a key sequence (`<Esc>`, `<CR>`, `<C-x>`, named keys, and
/// literal characters) into discrete units, without sending them anywhere.
/// Shared by `send_keys` and `tests/nvim_conformance.rs`'s `send_keys_multi`
/// so the two harnesses can never drift on what a given `keys` string
/// means, and sharing its scanner with the oracle via [`tokenize_keys`].
pub fn parse_keys(keys: &str) -> Vec<KeyUnit> {
    tokenize_keys(keys)
        .into_iter()
        .map(|token| match token {
            KeyToken::Char(c) => KeyUnit::Char(c),
            KeyToken::Angle(name) => match name.as_str() {
                "Esc" => KeyUnit::Special("Escape".to_string()),
                "CR" | "Enter" => KeyUnit::Special("Return".to_string()),
                "BS" => KeyUnit::Special("BackSpace".to_string()),
                "Tab" => KeyUnit::Special("Tab".to_string()),
                "Del" | "Delete" => KeyUnit::Special("Delete".to_string()),
                "Up" => KeyUnit::Special("Up".to_string()),
                "Down" => KeyUnit::Special("Down".to_string()),
                "Left" => KeyUnit::Special("Left".to_string()),
                "Right" => KeyUnit::Special("Right".to_string()),
                "Home" => KeyUnit::Special("Home".to_string()),
                "End" => KeyUnit::Special("End".to_string()),
                n if n.starts_with("C-") => KeyUnit::Ctrl(n.chars().nth(2).unwrap()),
                other => KeyUnit::Special(other.to_string()),
            },
        })
        .collect()
}

/// Parse and send a key sequence to the engine.
/// Supports `<Esc>`, `<CR>`, `<C-x>`, named keys, and literal characters.
pub fn send_keys(engine: &mut Engine, keys: &str) {
    for unit in parse_keys(keys) {
        match unit {
            KeyUnit::Char(c) => press_char(engine, c),
            KeyUnit::Special(name) => press_special(engine, &name),
            KeyUnit::Ctrl(c) => press_ctrl(engine, c),
        }
    }
}

// ── `setup` parsing ───────────────────────────────────────────────────────

/// Strip one layer of matching Lua string quotes, if present.
fn unquote_lua(value: &str) -> Option<&str> {
    for q in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(q) {
            return inner.strip_suffix(q);
        }
    }
    Some(value)
}

fn parse_lua_bool(name: &str, value: &str) -> Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "'{name}' expects a Lua boolean, got {other:?} — extend apply_setup if a \
             non-boolean form is now needed"
        )),
    }
}

/// Scan a Lua options-table fragment (e.g. `{ remap = true }` or
/// `{ noremap = true, silent = true }`) for an exact `key = true` /
/// `key=true` assignment. A raw substring test would also match inside
/// `noremap = true`, which would flip `remap` on for the opposite option
/// name. Scanning comma-separated key=value segments and matching `key` as
/// a whole token (not a substring) avoids that.
fn has_true_opt(inner: &str, key: &str) -> bool {
    inner.split(',').any(|part| {
        let part = part
            .trim()
            .trim_start_matches('{')
            .trim_end_matches('}')
            .trim();
        match part.strip_prefix(key) {
            Some(rest) => {
                let rest = rest.trim_start();
                rest.strip_prefix('=')
                    .map(|v| v.trim_start().starts_with("true"))
                    .unwrap_or(false)
            }
            None => false,
        }
    })
}

/// Parse and apply one `vim.keymap.set('mode', 'lhs', 'rhs' [, {remap =
/// true}])` setup statement onto vimcode's [`Settings::keymaps`].
///
/// Real Neovim's `vim.keymap.set` defaults to **non-recursive** —
/// `opts.remap` defaults to `false`, the opposite of legacy `:map`'s
/// default — so a call with no options table is stored `noremap`; only an
/// explicit `remap = true` makes it recursive (vimcode's `noremap = false`).
/// Getting this default backwards would make every case using the plain
/// 3-argument form compare vimcode's `noremap` against Neovim's `map`,
/// silently.
fn apply_keymap_set(settings: &mut Settings, stmt: &str, inner: &str) -> Result<(), String> {
    let remap = has_true_opt(inner, "remap");
    // "'i', 'jk', '<Esc>'".split('\'') → ["", "i", ", ", "jk", ", ", "<Esc>", ""],
    // so the three string arguments sit at indices 1, 3, 5.
    let quoted: Vec<&str> = inner.split('\'').collect();
    if quoted.len() < 6 {
        return Err(format!(
            "unparseable vim.keymap.set(...) args in {stmt:?} — expected \
             vim.keymap.set('mode', 'lhs', 'rhs') with single-quoted string args"
        ));
    }
    let (mode, lhs, rhs) = (quoted[1], quoted[3], quoted[5]);
    if mode.chars().count() != 1 {
        return Err(format!(
            "vim.keymap.set mode {mode:?} must be a single letter (from {stmt:?}) — \
             a table of modes is not supported here"
        ));
    }
    let bang = if remap { "" } else { "!" };
    settings.keymaps.push(format!("{mode}{bang} {lhs} {rhs}"));
    Ok(())
}

/// Apply a fixture's `setup` snippet (a narrow, hand-parsed subset of Lua —
/// see the format's `tests/corpus/README.md`) to vimcode's [`Settings`].
///
/// **No Lua interpreter is involved, and none must be introduced.** Only
/// `vim.o.<name>=<value>` (one per line), `vim.g.mapleader = ...`, and
/// `vim.keymap.set(...)` are parsed; each maps onto a `Settings` field.
///
/// Anything unrecognised or unparseable is an `Err`, never a silent
/// fallback to defaults — a `setup` naming an option this function doesn't
/// map is a loud failure telling you to extend it, not a case that silently
/// runs at vimcode's defaults.
pub fn apply_setup(settings: &mut Settings, setup: &str) -> Result<(), String> {
    for raw in setup.lines() {
        let stmt = raw.trim();
        if stmt.is_empty() {
            continue;
        }
        // The `:map` family needs two statement shapes
        // `vim.o.<name>=<value>` can't express — a mapping definition, and
        // (for `<leader>` cases) the leader itself.
        if let Some(value) = stmt.strip_prefix("vim.g.mapleader") {
            let value = value.trim().strip_prefix('=').ok_or_else(|| {
                format!("unparseable setup statement {stmt:?} — expected `vim.g.mapleader = value`")
            })?;
            let value = unquote_lua(value.trim())
                .ok_or_else(|| format!("unterminated string in setup statement {stmt:?}"))?;
            let ch = value.chars().next().ok_or_else(|| {
                format!(
                    "'vim.g.mapleader' must be a single character, got {value:?} (from {stmt:?})"
                )
            })?;
            settings.leader = ch;
            continue;
        }
        if let Some(inner) = stmt
            .strip_prefix("vim.keymap.set(")
            .and_then(|s| s.strip_suffix(')'))
        {
            apply_keymap_set(settings, stmt, inner)?;
            continue;
        }
        let body = stmt.strip_prefix("vim.o.").ok_or_else(|| {
            format!("unsupported setup statement {stmt:?} — only `vim.o.<name>=<value>` is parsed")
        })?;
        let (name, value) = body.split_once('=').ok_or_else(|| {
            format!("unparseable setup statement {stmt:?} — expected `name=value`")
        })?;
        let name = name.trim();
        let raw_value = value.trim();
        let value = unquote_lua(raw_value)
            .ok_or_else(|| format!("unterminated string in setup statement {stmt:?}"))?;
        match name {
            "autoindent" | "ai" => settings.auto_indent = parse_lua_bool(name, value)?,
            "startofline" | "sol" => settings.startofline = parse_lua_bool(name, value)?,
            "joinspaces" | "js" => settings.joinspaces = parse_lua_bool(name, value)?,
            "smarttab" | "sta" => settings.smarttab = parse_lua_bool(name, value)?,
            "nrformats" | "nf" => {
                settings.nrformats = value
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            // 'completeopt' has no vimcode counterpart and deliberately maps
            // to nothing: vimcode's `<C-n>`/`<C-p>` insert the match inline
            // with no popup menu, which is exactly what `completeopt=""`
            // makes Neovim do. The empty value is therefore a *recognised*
            // no-op, not a skip — and only the empty value, since any
            // non-empty `completeopt` (`menuone`, `noselect`, …) genuinely
            // changes Neovim's behaviour and would need real handling here.
            "completeopt" | "cot" if value.is_empty() => {}
            "completeopt" | "cot" => {
                return Err(format!(
                    "'completeopt' is only handled as the empty string (vimcode has no popup \
                     menu); {raw_value:?} would change the oracle's behaviour and needs real \
                     handling in apply_setup"
                ));
            }
            "foldmethod" | "fdm" => {
                if !matches!(value, "manual" | "indent" | "marker") {
                    return Err(format!(
                        "'foldmethod' only 'manual'/'indent'/'marker' are modeled in \
                         apply_setup; {raw_value:?} needs real handling there"
                    ));
                }
                settings.foldmethod = value.to_string();
            }
            "foldlevel" | "fdl" => {
                settings.foldlevel = value.parse::<usize>().map_err(|_| {
                    format!("'foldlevel' expects a non-negative integer, got {raw_value:?}")
                })?;
            }
            "foldmarker" | "fmr" => {
                settings.foldmarker = value.to_string();
            }
            "foldnestmax" | "fdn" => {
                settings.foldnestmax = value.parse::<usize>().map_err(|_| {
                    format!("'foldnestmax' expects a positive integer, got {raw_value:?}")
                })?;
            }
            "wrapscan" | "ws" => settings.wrapscan = parse_lua_bool(name, value)?,
            "shiftround" | "sr" => settings.shiftround = parse_lua_bool(name, value)?,
            "gdefault" | "gd" => settings.gdefault = parse_lua_bool(name, value)?,
            "softtabstop" | "sts" => {
                settings.softtabstop = value
                    .parse::<i32>()
                    .map_err(|_| format!("'softtabstop' expects an integer, got {raw_value:?}"))?;
            }
            "virtualedit" | "ve" => {
                settings.virtualedit = value.to_string();
            }
            "iskeyword" | "isk" => {
                settings.iskeyword = value.to_string();
            }
            "hidden" | "hid" => settings.hidden = parse_lua_bool(name, value)?,
            "magic" => settings.magic = parse_lua_bool(name, value)?,
            "smartindent" | "si" => settings.smartindent = parse_lua_bool(name, value)?,
            "cindent" | "cin" => settings.cindent = parse_lua_bool(name, value)?,
            "showmatch" | "sm" => settings.showmatch = parse_lua_bool(name, value)?,
            "whichwrap" | "ww" => settings.whichwrap = value.to_string(),
            "backspace" | "bs" => settings.backspace = value.to_string(),
            "scrolljump" | "sj" => {
                settings.scrolljump = value.parse::<usize>().map_err(|_| {
                    format!("'scrolljump' expects a non-negative integer, got {raw_value:?}")
                })?;
            }
            "sidescrolloff" | "siso" => {
                settings.sidescrolloff = value.parse::<usize>().map_err(|_| {
                    format!("'sidescrolloff' expects a non-negative integer, got {raw_value:?}")
                })?;
            }
            // The six horizontal-scroll z-commands only do anything
            // with 'wrap' off — with it on they're documented no-ops (the
            // line soft-wraps to another screen row instead of scrolling).
            "wrap" | "wr" => settings.wrap = parse_lua_bool(name, value)?,
            other => {
                return Err(format!(
                    "no vimcode Settings mapping for option '{other}' (from {stmt:?}) — add one \
                     to apply_setup rather than letting the case run with vimcode defaults"
                ));
            }
        }
    }
    Ok(())
}

// ── Tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-trips a fixture with a multi-byte line and a Visual selection
    /// through [`Builtin`]: build from the fixture, send `keys`, and read
    /// back lines/selections/mode. `é` and `日` are both one `char` each
    /// but take more than one byte in UTF-8, so a driver that used byte
    /// offsets anywhere in this path would misplace the anchor/head.
    #[test]
    fn builtin_round_trips_multibyte_line_and_visual_selection() {
        let fixture = Fixture {
            label: "self-test:multibyte-visual".to_string(),
            lines: vec!["café 日本語 end".to_string()],
            // Start the cursor on 'f' (col 3, 0-based char index) with no
            // open selection (anchor == head).
            selections: vec![Selection::cursor(Pos::new(0, 3))],
            // `v` opens char-wise Visual at the cursor, `3l` extends the
            // head three chars right, landing on the space before "日本語".
            keys: "v3l".to_string(),
            setup: String::new(),
            expect: Expect::default(),
        };

        let driver = Builtin::run(&fixture);

        assert_eq!(driver.lines(), vec!["café 日本語 end".to_string()]);
        assert_eq!(driver.mode(), "visual");

        let selections = driver.selections();
        assert_eq!(selections.len(), 1);
        let sel = selections[0];
        assert!(!sel.is_cursor(), "expected an open Visual selection");
        assert_eq!(sel.anchor, Pos::new(0, 3));
        assert_eq!(sel.head, Pos::new(0, 6));
    }

    /// `from_fixture` alone (no `keys` sent) must not touch Insert-mode
    /// state — a plain cursor fixture should leave the engine in Normal
    /// mode with `anchor == head`.
    #[test]
    fn builtin_from_fixture_plain_cursor_stays_normal_mode() {
        let fixture = Fixture {
            label: "self-test:plain-cursor".to_string(),
            lines: vec!["hello world".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 6))],
            keys: String::new(),
            setup: String::new(),
            expect: Expect::default(),
        };

        let driver = Builtin::from_fixture(&fixture);

        assert_eq!(driver.mode(), "normal");
        let selections = driver.selections();
        assert_eq!(selections, vec![Selection::cursor(Pos::new(0, 6))]);
    }

    /// `setup` lines apply before any keys run, exactly like
    /// `tests/nvim_conformance.rs`'s own harness.
    #[test]
    fn builtin_applies_setup_before_keys() {
        let fixture = Fixture {
            label: "self-test:setup".to_string(),
            lines: vec!["a\tb".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 0))],
            keys: String::new(),
            setup: "vim.o.wrap=false".to_string(),
            expect: Expect::default(),
        };

        let driver = Builtin::from_fixture(&fixture);
        assert!(!driver.engine().settings.wrap);
    }

    /// A fixture's `expect` is a plain data description of the end state —
    /// this is what a later runner will compare `Builtin`'s (and, once it
    /// exists, an nvim-backed driver's) read-back against.
    #[test]
    fn builtin_output_matches_fixture_expect() {
        let fixture = Fixture {
            label: "self-test:expect".to_string(),
            lines: vec!["one two".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 0))],
            keys: "dw".to_string(),
            setup: String::new(),
            expect: Expect {
                lines: vec!["two".to_string()],
                selections: vec![Selection::cursor(Pos::new(0, 0))],
                mode: "normal".to_string(),
                regs: Some(HashMap::from([(
                    '"',
                    ("one ".to_string(), RegType::Charwise),
                )])),
                effects: None,
            },
        };

        let driver = Builtin::run(&fixture);

        assert_eq!(driver.lines(), fixture.expect.lines);
        assert_eq!(driver.selections(), fixture.expect.selections);
        assert_eq!(driver.mode(), fixture.expect.mode);
        let regs = driver.regs();
        for (name, expected) in fixture.expect.regs.as_ref().unwrap() {
            assert_eq!(regs.get(name), Some(expected));
        }
    }
}
