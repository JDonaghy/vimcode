//! Engine-neutral Vim-conformance fixture format and driver trait.
//!
//! The full format is documented in `tests/corpus/README.md`; this module
//! defines its in-memory shape ([`Fixture`], [`Pos`], [`Selection`]) and the
//! [`VimDriver`] trait a corpus runner drives, plus two implementations:
//!
//! * [`Builtin`] runs a fixture through vimcode's own [`Engine`]. It is also
//!   what `tests/nvim_conformance.rs`'s `run_in_vimcode` is built on, so the
//!   Neovim-oracle suite and the plain (non-oracle) corpus share one
//!   key-sending and `setup`-parsing implementation.
//! * [`Nvim`] runs a fixture through a real `nvim --embed`, over the same
//!   [`NvimRpc`] msgpack-RPC transport `oracle_probe` uses — converting this
//!   format's `char` columns to/from Neovim's own byte columns at its own
//!   edge (`char_col_to_byte`/`byte_col_to_char`), so the same `Fixture` can
//!   be run against either driver and compared.
//!
//! `tests/corpus/*.toml` is generated through [`Nvim`] by
//! `tests/nvim_conformance.rs`'s `export_vim_corpus`, and loaded and
//! asserted against [`Builtin`] by `tests/vim_corpus.rs`.

use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};

use rmpv::Value;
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
/// `tests/corpus/README.md` for the full format; `tests/vim_corpus.rs`
/// loads `tests/corpus/*.toml` into this shape and asserts on `expect`.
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
/// Implemented by [`Builtin`] (vimcode's own `Engine`) and [`Nvim`] (a real
/// `nvim --embed`).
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
        // Mirror the window [`Nvim`] gets from its attached UI: `UI_WIDTH`
        // columns, and `UI_HEIGHT` minus the status and command lines. A
        // fixture's screen-relative keys (`H`/`M`/`L`, `<C-d>`, `zt`, `zh`, …)
        // only mean the same thing on both drivers when the windows agree.
        engine.set_viewport_lines(UI_HEIGHT as usize - 2);
        engine.set_viewport_cols(UI_WIDTH as usize);
        // Neovim computes an indent/marker fold hierarchy as soon as the
        // buffer loads, with no explicit `zf`.
        if matches!(engine.settings.foldmethod.as_str(), "indent" | "marker") {
            engine.apply_foldlevel(engine.settings.foldlevel);
        }
        apply_selection(&mut engine, &fixture.selections);
        // `nvim_win_set_cursor` scrolls the window to show the cursor; a raw
        // engine cursor write does not.
        engine.ensure_cursor_visible();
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

/// Send a modifier-carrying named key (`<C-Left>` is `("Left", true)`,
/// `<S-Left>` is `("Shift_Left", false)`).
pub fn press_special_ctrl(engine: &mut Engine, name: &str, ctrl: bool) {
    engine.handle_key(name, None, ctrl);
    pump(engine);
}

/// One tokenized unit of a Vim-style key sequence, in vimcode's own key
/// names (`<Esc>` already mapped to `"Escape"`, etc).
pub enum KeyUnit {
    Char(char),
    Special(String),
    Ctrl(char),
    /// A named key carrying a modifier, in vimcode's key names: `<C-Left>`
    /// is `{ name: "Left", ctrl: true }`, `<S-Right>` is
    /// `{ name: "Shift_Right", ctrl: false }`, `<C-S-Left>` is
    /// `{ name: "Shift_Left", ctrl: true }`.
    ModifiedSpecial {
        name: String,
        ctrl: bool,
    },
}

/// Map a modifier-prefixed arrow/Home/End key name (`C-Left`, `S-Right`,
/// `C-S-Left`, `C-Home`, …) onto vimcode's `(key_name, ctrl)` pair, the
/// same spelling `render::key_decode::engine_key_from_ui` produces for the
/// real keystroke. `None` for anything else (`C-d`, plain `Left`, …).
pub fn modified_special_key(name: &str) -> Option<(String, bool)> {
    let (ctrl, rest) = match name.strip_prefix("C-") {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    let (shift, base) = match rest.strip_prefix("S-") {
        Some(base) => (true, base),
        None => (false, rest),
    };
    if !ctrl && !shift {
        return None;
    }
    match base {
        "Left" | "Right" | "Up" | "Down" | "Home" | "End" => {}
        _ => return None,
    }
    if shift {
        Some((format!("Shift_{base}"), ctrl))
    } else {
        Some((base.to_string(), ctrl))
    }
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
            if rest.starts_with("lt>") {
                // `<lt>` is a literal `<`, as in Vim key notation.
                chars.nth(2);
                tokens.push(KeyToken::Char('<'));
                continue;
            }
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
                n if modified_special_key(n).is_some() => {
                    let (name, ctrl) = modified_special_key(n).unwrap();
                    KeyUnit::ModifiedSpecial { name, ctrl }
                }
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
            KeyUnit::ModifiedSpecial { name, ctrl } => press_special_ctrl(engine, &name, ctrl),
        }
    }
}

/// Render each [`tokenize_keys`] token the way `nvim_input` wants to receive
/// it, one keystroke per string. Shared by [`Nvim`]'s own `feed_keys` and
/// `tests/nvim_conformance.rs`'s `oracle_probe`, so the oracle and the
/// generic corpus runner cannot disagree about where one keystroke ends.
///
/// A literal `<` becomes `<lt>`: fed on its own it would otherwise look to
/// nvim like the start of an unfinished key name and hang the case waiting
/// for the rest of it. The corpus really does contain bare `<` — `<<`
/// (shift left) is two of them.
pub fn nvim_key_tokens(keys: &str) -> Vec<String> {
    tokenize_keys(keys)
        .into_iter()
        .map(|t| match t {
            KeyToken::Char('<') => "<lt>".to_string(),
            KeyToken::Char(c) => c.to_string(),
            KeyToken::Angle(name) => format!("<{name}>"),
        })
        .collect()
}

// ── Quadraui: run a fixture through quadraui_vim::VimEngine ─────────────

/// Maps a [`KeyUnit`] (already in vimcode's own key-notation vocabulary)
/// onto a `quadraui_text::Key` + `Modifiers` pair. Lives beside [`KeyUnit`]
/// rather than in `src/core/vim_bridge.rs`: this is key-*notation*
/// translation (the same job [`parse_keys`] does for the engine side), not
/// engine glue, and every other driver in this file does its own key
/// translation right here too ([`send_keys`] for [`Builtin`], the oracle's
/// own `nvim_key_tokens` above).
///
/// `<C-[>` maps straight to `Escape`: that's a terminal-layer convention
/// (Ctrl clears the top three bits of an ASCII letter; `[` is `0x5B`, Esc is
/// `0x1B`), not a `quadraui_vim` grammar rule, so it belongs in this
/// notation layer the same way `parse_keys` already folds `<Esc>` itself
/// into one token.
fn quadraui_key(unit: KeyUnit) -> (quadraui_text::Key, quadraui_text::Modifiers) {
    use quadraui_text::{Key, Modifiers, NamedKey};

    fn named(name: &str) -> Option<NamedKey> {
        Some(match name {
            "Escape" => NamedKey::Escape,
            "Return" => NamedKey::Enter,
            "BackSpace" => NamedKey::Backspace,
            "Tab" => NamedKey::Tab,
            "Delete" => NamedKey::Delete,
            "Up" => NamedKey::Up,
            "Down" => NamedKey::Down,
            "Left" => NamedKey::Left,
            "Right" => NamedKey::Right,
            "Home" => NamedKey::Home,
            "End" => NamedKey::End,
            _ => return None,
        })
    }

    match unit {
        KeyUnit::Char(c) => (Key::Char(c), Modifiers::default()),
        KeyUnit::Special(name) => match named(&name) {
            Some(key) => (Key::Named(key), Modifiers::default()),
            // Not one of this corpus's named keys — pass the first
            // character through literally rather than panicking, so an
            // unanticipated fixture still runs (and, if it matters,
            // mismatches loudly instead of aborting the whole suite).
            None => (
                Key::Char(name.chars().next().unwrap_or(' ')),
                Modifiers::default(),
            ),
        },
        KeyUnit::Ctrl('[') => (Key::Named(NamedKey::Escape), Modifiers::default()),
        KeyUnit::Ctrl(c) => (
            Key::Char(c),
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        ),
        KeyUnit::ModifiedSpecial { name, ctrl } => {
            let (shift, base) = match name.strip_prefix("Shift_") {
                Some(base) => (true, base),
                None => (false, name.as_str()),
            };
            let key = named(base).unwrap_or(NamedKey::Left);
            (
                Key::Named(key),
                Modifiers {
                    ctrl,
                    shift,
                    ..Modifiers::default()
                },
            )
        }
    }
}

/// Map `quadraui_vim::Mode` onto this format's own mode names ([`mode_name`]'s
/// spellings). `quadraui_vim` has no Command-line/Search mode of its own —
/// `:`/`/`/`?` are collected a key at a time without ever leaving
/// `Mode::Normal` (see that crate's module doc) — so a fixture that expects
/// `"command"`/`"search"` mid-entry can only ever mismatch against this
/// driver; that is a real, listed deviation, not a bug in this mapping.
fn quadraui_mode_name(mode: quadraui_vim::Mode) -> &'static str {
    match mode {
        quadraui_vim::Mode::Normal => "normal",
        quadraui_vim::Mode::Insert => "insert",
        quadraui_vim::Mode::Replace => "replace",
        quadraui_vim::Mode::Visual(quadraui_vim::VisualKind::Char) => "visual",
        quadraui_vim::Mode::Visual(quadraui_vim::VisualKind::Line) => "visual_line",
        quadraui_vim::Mode::Visual(quadraui_vim::VisualKind::Block) => "visual_block",
        // `VisualKind` is `#[non_exhaustive]` — a future kind falls back to
        // plain `"visual"`.
        quadraui_vim::Mode::Visual(_) => "visual",
        // `Mode` itself is also `#[non_exhaustive]` — a future mode falls
        // back to `"normal"` rather than failing to compile.
        _ => "normal",
    }
}

/// Runs a [`Fixture`] through `quadraui_vim::VimEngine`, driving vimcode's
/// own [`Engine`] via `src/core/vim_bridge.rs` — the measurement
/// `tests/vim_corpus.rs` reports side by side with [`Builtin`] to show how
/// much of the corpus the shared engine already matches.
pub struct Quadraui {
    engine: Engine,
    vim: quadraui_vim::VimEngine,
    /// Whether an undo group opened by a previous keystroke (an Insert/
    /// Replace session, a `.`/macro replay still in progress) is still
    /// open — see `vim_bridge::feed_key`'s own doc comment.
    session_open: bool,
}

impl VimDriver for Quadraui {
    fn from_fixture(fixture: &Fixture) -> Self {
        let text = fixture.lines.join("\n");
        let mut engine = engine_with(&text);
        if !fixture.setup.trim().is_empty() {
            if let Err(why) = apply_setup(&mut engine.settings, &fixture.setup) {
                panic!("fixture {:?}: bad `setup` — {why}", fixture.label);
            }
            engine.rebuild_user_keymaps();
        }
        // Mirror [`Builtin::from_fixture`]'s own window/fold setup exactly,
        // so a screen-relative key (`H`/`M`/`L`, `<C-d>`, `zt`, …) means the
        // same thing on both drivers.
        engine.set_viewport_lines(UI_HEIGHT as usize - 2);
        engine.set_viewport_cols(UI_WIDTH as usize);
        if matches!(engine.settings.foldmethod.as_str(), "indent" | "marker") {
            engine.apply_foldlevel(engine.settings.foldlevel);
        }
        apply_selection(&mut engine, &fixture.selections);
        engine.ensure_cursor_visible();

        // Read the selection/mode straight back off `engine` rather than
        // re-deriving it from `fixture.selections` a second time, so this
        // driver's starting `VimEngine` state can never drift from what
        // `apply_selection` actually wrote (e.g. its own Visual-mode rule).
        let sel = read_selection(&engine)
            .into_iter()
            .next()
            .unwrap_or_else(|| Selection::cursor(Pos::default()));
        let q_pos = |p: Pos| quadraui_text::Pos::new(p.line, p.col);
        let selections = quadraui_text::Selections::single(quadraui_text::Selection::new(
            q_pos(sel.anchor),
            q_pos(sel.head),
        ));
        let mode = if sel.anchor == sel.head {
            quadraui_vim::Mode::Normal
        } else {
            quadraui_vim::Mode::Visual(quadraui_vim::VisualKind::Char)
        };
        let vim = quadraui_vim::VimEngine::from_state(mode, selections);
        Self {
            engine,
            vim,
            session_open: false,
        }
    }

    fn feed_keys(&mut self, keys: &str) {
        for unit in parse_keys(keys) {
            let (key, mods) = quadraui_key(unit);
            vimcode_core::core::vim_bridge::feed_key(
                &mut self.engine,
                &mut self.vim,
                &mut self.session_open,
                key,
                mods,
            );
        }
    }

    fn lines(&self) -> Vec<String> {
        buffer_lines(&self.engine)
    }

    fn selections(&self) -> Vec<Selection> {
        self.vim
            .selections()
            .iter()
            .map(|s| Selection {
                anchor: Pos::new(s.anchor.line, s.anchor.col),
                head: Pos::new(s.head.line, s.head.col),
            })
            .collect()
    }

    fn mode(&self) -> String {
        quadraui_mode_name(self.vim.mode()).to_string()
    }

    fn regs(&self) -> HashMap<char, (String, RegType)> {
        self.engine.registers.clone()
    }
}

// ── Byte↔char conversion at the nvim edge ────────────────────────────────
//
// Neovim's own APIs (`nvim_win_get_cursor`/`nvim_win_set_cursor`, `getpos`,
// register/mark reads) report columns as **byte** offsets into a line, never
// `char` counts. Every position this module hands out — [`Pos::col`], this
// format's whole convention per `tests/corpus/README.md` — is a `char`
// count. These two functions are the single place that boundary is
// crossed, in each direction, so [`Nvim`] (and anything else that talks to
// a real Neovim) never does the conversion ad hoc at a call site.

/// Convert a 0-based **char** column into the 0-based **byte** offset
/// `nvim_win_set_cursor` (and friends) expect, by measuring the UTF-8 byte
/// length of `line`'s first `char_col` characters. The inverse of
/// [`byte_col_to_char`].
pub fn char_col_to_byte(line: &str, char_col: usize) -> usize {
    line.chars().take(char_col).map(char::len_utf8).sum()
}

/// Convert a 0-based **byte** offset, as `nvim_win_get_cursor` (and friends)
/// report it, into this format's 0-based **char** column, by counting the
/// `char`s in `line`'s first `byte_col` bytes. The inverse of
/// [`char_col_to_byte`].
///
/// A `byte_col` that does not land on a `char` boundary, or that runs past
/// the end of `line`, is clamped to the whole line's `char` count rather
/// than panicking — callers pass values Neovim itself just reported, so a
/// mismatch here is this function being conservative, not Neovim being
/// wrong.
pub fn byte_col_to_char(line: &str, byte_col: usize) -> usize {
    line.as_bytes()
        .get(..byte_col)
        .and_then(|prefix| std::str::from_utf8(prefix).ok())
        .map(|prefix| prefix.chars().count())
        .unwrap_or_else(|| line.chars().count())
}

/// Map Neovim's register-type code (`:h getregtype()`) onto [`RegType`].
/// `"v"` is charwise, `"V"` linewise, and blockwise starts with `'\x16'`
/// (Ctrl-V) followed by the register's remembered width, which
/// [`RegType::Blockwise`] itself carries none of — so only the leading byte
/// matters here.
pub fn nvim_reg_type(code: &str) -> RegType {
    match code.chars().next() {
        Some('V') => RegType::Linewise,
        Some('\u{16}') => RegType::Blockwise,
        _ => RegType::Charwise,
    }
}

/// Map Neovim's `nvim_get_mode().mode` short code onto this format's own
/// mode names ([`mode_name`]'s spellings, documented in
/// `tests/corpus/README.md`).
///
/// Only the leading letter is inspected: the pending-operator/select-mode
/// suffixes `nvim_get_mode()` can append (`"no"`, `"ic"`, `"Rv"`, `"vs"`, …)
/// distinguish states this format's `Mode` enum has no separate variant
/// for. `cmdtype` (`vim.fn.getcmdtype()`'s return) disambiguates the one
/// code that is genuinely ambiguous on its own: Neovim reports `"c"` for
/// both `:`-command-line and `/`/`?`-search editing, which this format
/// splits into `"command"` and `"search"`.
pub fn nvim_mode_name(raw: &str, cmdtype: &str) -> String {
    let name = match raw.chars().next() {
        Some('n') => "normal",
        Some('i') => "insert",
        Some('R') => "replace",
        Some('v') => "visual",
        Some('V') => "visual_line",
        Some('\u{16}') => "visual_block",
        Some('c') if matches!(cmdtype, "/" | "?") => "search",
        Some('c') => "command",
        _ => return raw.to_string(),
    };
    name.to_string()
}

// ── Nvim RPC transport ───────────────────────────────────────────────────
//
// The oracle transport: `nvim --embed` over msgpack-RPC, UI attached.
//
// This replaced `nvim --headless -l script.lua`. See
// `tests/nvim_conformance.rs`'s module docs for the measurements; the short
// version is that `-l` attaches no UI, so no redraw ever runs, so
// `w_topline`/`w_botline`/`w_empty_rows` are never re-validated and any
// window-relative read afterwards answers against stale state.

/// The terminal geometry the oracle attaches.
///
/// 80x24 is the screen a `nvim --headless` process already assumed, so the
/// **window** height the corpus mirrors — `nvim_win_get_height`, 22 once the
/// status line and the command line are taken off — is unchanged by the
/// transport swap. Every case reads `rows` back out of nvim rather than
/// assuming it (and `tests/nvim_conformance.rs`'s `run_in_vimcode` mirrors
/// that value via `set_viewport_lines`), so the two sides cannot drift even
/// if a future Neovim changes what it subtracts.
pub const UI_WIDTH: u64 = 80;
pub const UI_HEIGHT: u64 = 24;

/// How long the oracle will wait for one request to be answered before the
/// case is declared broken.
///
/// This is a stall detector, not a performance budget: every answer is
/// produced by a local process in microseconds, so anything near this bound
/// means nvim is wedged. Without it a wedged oracle is an indefinite hang in
/// CI; with it, the case reports as `NvimBroke`, which is already a hard
/// failure on a CI lane.
pub const RPC_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a keystroke's post-redraw barrier waits before concluding that
/// nvim is part-way through a command and cannot answer (see
/// [`NvimRpc::type_key`]), and equally the slice length between prompt checks
/// in [`NvimRpc::request_pumped`].
///
/// Generous against the thing it races: nvim is a local process answering a
/// one-line `nvim_eval` in tens of microseconds, and a machine loaded enough
/// to miss 250ms would fail the surrounding test suite on its own.
pub const RPC_KEY_BARRIER: std::time::Duration = std::time::Duration::from_millis(50);

/// How long [`NvimRpc::settle_message`] waits for the command the probe's keys
/// started to *finish*, before giving up and reporting whatever echo-area text
/// has arrived so far.
///
/// Deliberately its own constant rather than either neighbour above:
///
/// * [`RPC_KEY_BARRIER`] (50ms) is far too short. It is sized for "has this
///   keystroke been consumed", where timing out is a legitimate answer
///   ("nvim is mid-command"); reading `last_message` right after one of those
///   timeouts is exactly the truncation bug this constant exists to fix.
/// * [`RPC_STALL_TIMEOUT`] (30s) is too long, because a message case *may*
///   legitimately leave nvim part-way through a command, where no deferred
///   request will ever be answered. Blocking the full stall timeout on one of
///   those would make a correct case cost 30 seconds.
///
/// Five seconds is three orders of magnitude above the sub-millisecond a local
/// nvim takes to format even the ~19KB `:digraphs` table, so no amount of load
/// that leaves the rest of the suite viable can reach it; and a case that
/// genuinely parks nvim mid-command costs five seconds once, not a hang.
pub const MESSAGE_SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Fold one `msg_show` UI notification into the echo-area text accumulated so
/// far, honouring the event's own `append` flag.
///
/// `parts` is the event exactly as it arrives on the wire — `["msg_show",
/// [args…], [args…], …]`, one trailing array per batched call, the same
/// batching `win_viewport` uses (see [`NvimRpc::absorb_notification`]). Each
/// call's args, confirmed against this suite's own oracle via
/// `vim.fn.api_info().ui_events` on nvim 0.12.5, are:
///
/// ```text
/// [kind, content, replace_last, history, append, id, trigger]
/// ```
/// `content` is an array of `[attr_id, text, hl_id]` triples — one per
/// *highlight run*, not one per line, so a multi-line listing's own `\n`s are
/// already inside the triples' text (`:digraphs` arrives as ~2,700 triples).
///
/// **`append` is load-bearing.** Neovim accumulates a message's chunks in `msg_ext_chunks`
/// and emits them on the next `ui_flush()`, which normally lands after the
/// whole command has finished — so nearly every case in `CASES_MESSAGE`
/// arrives as a single `msg_show` with `append = false`, and "last write
/// wins" was indistinguishable from correct. But a command whose output is
/// long enough to hit a `ui_flush()` *part-way through* (via the periodic
/// `os_breakcheck` on the output path) emits its message split across several
/// `msg_show` calls, every one after the first carrying `append = true`,
/// meaning "this continues the message the previous call started" rather than
/// "this is a new message". Whether that split happens is a function of how
/// busy the machine is, so the biggest message in the suite — the
/// ~19KB `:digraphs` table — passes on an idle box and reports a *truncated*
/// table under load.
///
/// `replace_last = true` ("replace the most recent `msg_show`") and the
/// default `append = false` both mean "start over", which is precisely
/// `engine.message`'s own last-write-wins model on the vimcode side; only
/// `append` needs to concatenate. `id`/`trigger` are ignored: within one
/// probe there is never more than one message in flight for them to
/// disambiguate.
pub fn fold_msg_show(last: &mut String, parts: &[Value]) {
    for call in parts.iter().skip(1) {
        let Value::Array(args) = call else { continue };
        let Some(Value::Array(content)) = args.get(1) else {
            continue;
        };
        let mut text = String::new();
        for chunk in content {
            let Value::Array(chunk) = chunk else { continue };
            if let Some(t) = chunk.get(1).and_then(Value::as_str) {
                text.push_str(t);
            }
        }
        if args.get(4).and_then(Value::as_bool).unwrap_or(false) {
            last.push_str(&text);
        } else {
            *last = text;
        }
    }
}

/// A minimal synchronous msgpack-RPC client for one `nvim --embed` process.
///
/// msgpack-RPC has exactly three frame shapes and this speaks all three:
/// request `[0, id, method, params]`, response `[1, id, error, result]`,
/// notification `[2, method, params]`. With a UI attached nvim streams
/// `redraw` notifications continuously; draining them is not incidental
/// bookkeeping, it is what keeps nvim's stdout from filling and deadlocking
/// the case.
///
/// Frames are read on a dedicated thread into a channel rather than straight
/// off the pipe so that every wait can carry a deadline. A blocking `read` on
/// a pipe has no portable timeout, and "the suite hangs forever" is a far
/// worse failure mode on a CI lane than "this case reports broken".
pub struct NvimRpc {
    child: Child,
    /// Private `$XDG_RUNTIME_DIR` for the child's server socket. Held for
    /// the child's lifetime so the directory — and the `nvim.<pid>.0` socket inside
    /// it — is removed on drop regardless of how `child` exits; see
    /// [`super::IsolatedNvimRuntimeDir`].
    _runtime_dir: super::IsolatedNvimRuntimeDir,
    stdin: ChildStdin,
    frames: std::sync::mpsc::Receiver<Result<Value, String>>,
    next_id: u64,
    /// Responses that arrived while a *different* request was being awaited.
    /// Needed because [`NvimRpc::request_pumped`] interleaves prompt probes
    /// with the wait for a long-running request; without this, the probe's
    /// read loop would throw away the very answer it is waiting for.
    responses: std::collections::HashMap<u64, Result<Value, String>>,
    /// 1-indexed `w_topline`, straight from the UI protocol's own
    /// `win_viewport` event — the value nvim computed *during a redraw*, which
    /// is a number a `-l` script could never observe.
    topline: i64,
    /// The text of the most recent `msg_show` UI event, cleared on
    /// `msg_clear` — only populated when [`NvimRpc::spawn`] requested the
    /// `ext_messages` capability.
    ///
    /// Concatenating every content triple's text in order mirrors
    /// `engine.message`'s own "last write wins, no highlight spans" model on
    /// the vimcode side exactly.
    pub last_message: String,
    /// How long [`NvimRpc::type_key`]'s post-keystroke barrier waits.
    /// [`RPC_KEY_BARRIER`] for every real probe; a field rather than a
    /// constant read so a harness self-test can force the worst case this
    /// barrier has (`Duration::ZERO` — "the barrier always times out", which
    /// is what a loaded machine produces intermittently) and prove
    /// [`NvimRpc::settle_message`] still captures the whole message.
    pub key_barrier: std::time::Duration,
}

impl NvimRpc {
    /// Spawn nvim, attach a UI, and wait until it will answer API calls.
    ///
    /// `--headless` alongside `--embed` is deliberate. On its own, `--embed`
    /// makes nvim pause startup until a UI attaches, which sounds like the
    /// stronger guarantee but in practice races: the fixture lands mid-startup
    /// on roughly one spawn in five under a 16-way parallel run. `--headless
    /// --embed` starts immediately, `nvim_ui_attach` below gives the window a
    /// real screen anyway (this is the same pairing Neovim's own UI test
    /// harness uses), and the one thing it costs — the intro screen arriving
    /// as scrolled message output, so the first buffer modification hits a
    /// `hit-enter` prompt — is deterministic rather than intermittent, and is
    /// handled by [`NvimRpc::wait_until_ready`].
    ///
    /// `capture_messages` requests the `ext_messages` UI capability on top of
    /// the `ext_linegrid` every case already needs. Opt-in, not
    /// unconditional: none of the buffer/cursor-comparing cases read
    /// `last_message`, so there is no reason to widen what every one of
    /// those 1,400+ spawns has to negotiate and this harness has to decode.
    ///
    /// `cwd`, when given, becomes the spawned process's working directory:
    /// the window-layout harness (`run_win_in_neovim`) opens real
    /// files by path and needs relative-path resolution (`fnameescape`,
    /// swap-file naming were it not for `-n`) to agree with vimcode's own
    /// `Engine::cwd` for that probe. The buffer/cursor harnesses never open a
    /// real file — every one of their probes lives entirely in the unnamed
    /// buffer — so they pass `None` and inherit the test binary's own cwd,
    /// unchanged from before this parameter existed.
    pub fn spawn(capture_messages: bool, cwd: Option<&std::path::Path>) -> Option<Self> {
        let runtime_dir = super::IsolatedNvimRuntimeDir::new("embed");
        let mut command = Command::new("nvim");
        command
            .arg("--headless")
            .arg("--embed")
            .arg("-u")
            .arg("NONE")
            .arg("-i")
            .arg("NONE")
            // `-n`: no swap file. Not hygiene — load-bearing. Every case
            // modifies the unnamed buffer, which makes nvim write a swap file
            // named after the *working directory*; a few hundred concurrent
            // cases exhaust the `.saa`..`.svz` suffix space and the next one
            // stops on `E326: Too many swap files found`, an error message,
            // which under an attached UI is a `hit-enter` prompt that blocks
            // every deferred API call until it is answered. The `-l` oracle
            // never hit this because it never redrew.
            .arg("-n")
            // Isolates the child's `nvim.<pid>.0` server socket to a
            // directory this harness owns and removes — see
            // `IsolatedNvimRuntimeDir`. Every case below kills the child
            // rather than quitting it cleanly, which otherwise leaves that
            // socket behind in the real `$XDG_RUNTIME_DIR`.
            .env("XDG_RUNTIME_DIR", runtime_dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Deliberately discarded rather than piped-and-ignored: an unread
            // pipe fills and blocks nvim. Anything that matters comes back as
            // an RPC error instead.
            .stderr(Stdio::null());
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }
        let mut child = command.spawn().ok()?;
        let stdin = child.stdin.take()?;
        let mut stdout = BufReader::new(child.stdout.take()?);
        let (tx, frames) = std::sync::mpsc::channel();
        std::thread::spawn(move || loop {
            match rmpv::decode::read_value(&mut stdout) {
                Ok(value) => {
                    if tx.send(Ok(value)).is_err() {
                        return; // the case finished; nobody is listening
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            }
        });
        let mut rpc = NvimRpc {
            child,
            _runtime_dir: runtime_dir,
            stdin,
            frames,
            next_id: 0,
            responses: std::collections::HashMap::new(),
            topline: 1,
            last_message: String::new(),
            key_barrier: RPC_KEY_BARRIER,
        };
        let mut caps = vec![(Value::from("ext_linegrid"), Value::Boolean(true))];
        if capture_messages {
            caps.push((Value::from("ext_messages"), Value::Boolean(true)));
        }
        rpc.request(
            "nvim_ui_attach",
            vec![
                Value::from(UI_WIDTH),
                Value::from(UI_HEIGHT),
                Value::Map(caps),
            ],
        )
        .ok()?;
        rpc.wait_until_ready().ok()?;
        Some(rpc)
    }

    /// Next frame, or `Ok(None)` if `deadline` passes first. An error here is
    /// always fatal for the case: the reader thread only reports one when the
    /// pipe breaks.
    fn next_frame_by(&mut self, deadline: std::time::Instant) -> Result<Option<Value>, String> {
        let window = deadline.saturating_duration_since(std::time::Instant::now());
        match self.frames.recv_timeout(window) {
            Ok(Ok(value)) => Ok(Some(value)),
            Ok(Err(e)) => Err(format!("oracle stdout: {e}")),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err("oracle stdout closed".to_string())
            }
        }
    }

    /// Fold a `redraw` notification into the one piece of UI state this
    /// harness keeps. Everything else about the screen is discarded.
    fn absorb_notification(&mut self, frame: &[Value]) {
        if frame.get(1).and_then(Value::as_str) != Some("redraw") {
            return;
        }
        let Some(Value::Array(events)) = frame.get(2) else {
            return;
        };
        for event in events {
            let Value::Array(parts) = event else { continue };
            // `["win_viewport", [grid, win, topline, botline, ...], ...]` —
            // one trailing array per batched call, so take the last.
            if parts.first().and_then(Value::as_str) == Some("win_viewport") {
                if let Some(Value::Array(args)) = parts.iter().skip(1).next_back() {
                    if let Some(top) = args.get(2).and_then(Value::as_i64) {
                        self.topline = top + 1; // the event is 0-indexed
                    }
                }
            }
            // `msg_show`/`msg_clear` only ever arrive when `spawn` requested
            // the `ext_messages` capability — see `last_message`'s
            // own doc comment for the wire shape and why this concatenation
            // is right.
            match parts.first().and_then(Value::as_str) {
                Some("msg_show") => fold_msg_show(&mut self.last_message, parts),
                Some("msg_clear") => self.last_message.clear(),
                _ => {}
            }
        }
    }

    /// Write a request and return its id, without waiting for the answer.
    fn send(&mut self, method: &str, params: Vec<Value>) -> Result<u64, String> {
        self.next_id += 1;
        let id = self.next_id;
        let msg = Value::Array(vec![
            Value::from(0u64),
            Value::from(id),
            Value::from(method),
            Value::Array(params),
        ]);
        rmpv::encode::write_value(&mut self.stdin, &msg).map_err(|e| e.to_string())?;
        self.stdin.flush().map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Read frames until `id` is answered or `deadline` passes, absorbing
    /// redraws and stashing any other request's answer on the way.
    fn await_response(
        &mut self,
        method: &str,
        id: u64,
        deadline: std::time::Instant,
    ) -> Result<Option<Value>, String> {
        if let Some(done) = self.responses.remove(&id) {
            return done.map(Some).map_err(|e| format!("{method}: {e}"));
        }
        loop {
            let frame = match self.next_frame_by(deadline)? {
                Some(frame) => frame,
                None => return Ok(None),
            };
            let arr = match frame {
                Value::Array(a) => a,
                other => return Err(format!("msgpack-rpc frame is not an array: {other}")),
            };
            match arr.first().and_then(Value::as_u64) {
                Some(2) => self.absorb_notification(&arr),
                Some(1) => {
                    let Some(other_id) = arr.get(1).and_then(Value::as_u64) else {
                        return Err("msgpack-rpc response with no id".to_string());
                    };
                    let err = arr.get(2).cloned().unwrap_or(Value::Nil);
                    let answer = if err.is_nil() {
                        Ok(arr.into_iter().nth(3).unwrap_or(Value::Nil))
                    } else {
                        Err(err.to_string())
                    };
                    if other_id == id {
                        return answer.map(Some).map_err(|e| format!("{method}: {e}"));
                    }
                    self.responses.insert(other_id, answer);
                }
                // nvim calling *us*. Nothing we attach asks for this, but an
                // unmatched request arm would be the wrong way to find out —
                // this is a `Some(0)` frame we must not try to decode as a
                // response.
                Some(0) => {}
                _ => return Err(format!("msgpack-rpc frame with no leading tag: {arr:?}")),
            }
        }
    }

    /// Send a request and wait up to `window` for the answer.
    ///
    /// Bounded, unlike [`NvimRpc::request`]: a caller that treats a timeout as
    /// a legitimate answer (e.g. [`NvimRpc::type_key`], where it means "nvim is
    /// mid-command") uses this directly; [`NvimRpc::request`] is for a caller
    /// that would rather fail the whole case than get back `None`.
    ///
    /// Stashes any *other* request's answer that arrives while waiting — see
    /// [`NvimRpc::await_response`] and the `responses` field it reads from.
    fn request_bounded(
        &mut self,
        method: &str,
        params: Vec<Value>,
        window: std::time::Duration,
    ) -> Result<Option<Value>, String> {
        let id = self.send(method, params)?;
        self.await_response(method, id, std::time::Instant::now() + window)
    }

    fn request(&mut self, method: &str, params: Vec<Value>) -> Result<Value, String> {
        self.request_bounded(method, params, RPC_STALL_TIMEOUT)?
            .ok_or_else(|| format!("{method}: no response within the stall timeout"))
    }

    /// Send a request, and keep answering `hit-enter` / `-- More --` prompts
    /// until it comes back.
    ///
    /// Neovim serves **no** deferred API call while one of those prompts is
    /// up, so without this a single over-long message turns into a 30-second
    /// stall and a broken case. That is not hypothetical: with a UI attached,
    /// the intro screen alone puts nvim there as soon as the buffer is first
    /// modified, so the fixture install needs it every single time.
    ///
    /// Only `r` (hit-enter) and `rm` (more) are answered — never `r?`, the
    /// `:confirm` query, whose answer is a real editing decision that belongs
    /// to the case's own keystrokes. Pressing `<CR>` at the two that *are*
    /// answered changes no buffer, cursor or register: it dismisses output.
    pub fn request_pumped(&mut self, method: &str, params: Vec<Value>) -> Result<Value, String> {
        let id = self.send(method, params)?;
        let give_up = std::time::Instant::now() + RPC_STALL_TIMEOUT;
        // Start with a short slice and back off. The common case — the
        // fixture install, which hits the startup prompt every single time —
        // is then ~1ms of waiting rather than a fixed quarter-second per case,
        // which is worth roughly half this suite's wall clock.
        let mut slice = std::time::Duration::from_millis(1);
        while std::time::Instant::now() < give_up {
            let until = std::time::Instant::now() + slice;
            if let Some(answer) = self.await_response(method, id, until)? {
                return Ok(answer);
            }
            self.dismiss_message_prompt()?;
            slice = (slice * 2).min(RPC_KEY_BARRIER);
        }
        Err(format!("{method}: no response within the stall timeout"))
    }

    /// If nvim is parked on a message prompt, press `<CR>`. Returns whether it
    /// did.
    ///
    /// `nvim_get_mode` and `nvim_input` are two of the few API calls Neovim
    /// marks "fast", i.e. served even while it is blocked — which is the only
    /// reason this is observable and fixable from the client side at all.
    fn dismiss_message_prompt(&mut self) -> Result<bool, String> {
        let Some(mode) = self.request_bounded("nvim_get_mode", Vec::new(), RPC_KEY_BARRIER)? else {
            return Ok(false);
        };
        let Value::Map(entries) = mode else {
            return Ok(false);
        };
        let get = |key: &str| {
            entries
                .iter()
                .find(|(k, _)| k.as_str() == Some(key))
                .map(|(_, v)| v.clone())
        };
        let blocking = get("blocking").and_then(|v| v.as_bool()).unwrap_or(false);
        let mode = get("mode")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if blocking && (mode == "r" || mode == "rm") {
            self.request_bounded("nvim_input", vec![Value::from("<CR>")], RPC_KEY_BARRIER)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Block until nvim will actually answer an API request, dismissing the
    /// startup prompt described on [`NvimRpc::spawn`] if one is in the way.
    fn wait_until_ready(&mut self) -> Result<(), String> {
        self.request_pumped("nvim_eval", vec![Value::from("1")])?;
        Ok(())
    }

    /// Type one key, then wait for nvim to come back to a state where it has
    /// re-validated the window. Returns that window's top line.
    ///
    /// Three choices here are load-bearing and none of them is the obvious one:
    ///
    /// * **`nvim_input`, not `nvim_feedkeys`.** `feedkeys(.., "x")` runs
    ///   nvim's `exec_normal` machinery, which force-`<Esc>`s an incomplete
    ///   command the moment typeahead drains — so feeding `dw` one key at a
    ///   time that way would cancel the `d` before its motion ever arrived.
    ///   `nvim_input` goes through the real input path, where a half-finished
    ///   command simply waits, exactly as it does for a human. It is also what
    ///   puts the keys through the **main loop**, whose `normal_check()` runs
    ///   `update_topline()` / `validate_cursor()` / `update_screen()` between
    ///   commands. `exec_normal` never returns to that loop, which is the
    ///   whole reason the old `-l` oracle could not see a chained `<C-d>`
    ///   correctly.
    ///
    /// * **The barrier is a deferred request, not a redraw notification.**
    ///   `nvim_eval` is served only from a safe point, so its answer is proof
    ///   that the key was consumed *and* that the redraw on the way back to
    ///   idle ran; `line('w0')` is then read from the freshly-validated
    ///   `w_topline`. Waiting on the UI's `flush` event instead looks tempting
    ///   and is wrong twice over: `remote_ui_flush()` emits nothing when a
    ///   keystroke changed nothing on screen (so the wait can hang forever),
    ///   and the flush that *does* arrive is the one `display_showcmd()`
    ///   emits when the key is read, i.e. **before** the command it starts has
    ///   run. Both were measured the hard way.
    ///
    /// * **The wait is bounded, and timing out is not an error.** nvim cannot
    ///   serve a deferred request while it is part-way through a Normal-mode
    ///   command, so every key that leaves a count or an operator pending —
    ///   the `3` of `3<C-e>`, the `2` of `25jH`, the `d` of `dw` — would
    ///   otherwise hang the case forever. A timeout here *is* the answer "nvim
    ///   is waiting for the rest of this command", and a command that has not
    ///   run yet has no window state to re-validate; the previous key's
    ///   topline (kept current from the UI's own `win_viewport` events)
    ///   stands.
    pub fn type_key(&mut self, key: &str) -> Result<i64, String> {
        let mut rest = key;
        while !rest.is_empty() {
            let written = self
                .request("nvim_input", vec![Value::from(rest)])?
                .as_u64()
                .ok_or_else(|| "nvim_input did not return a byte count".to_string())?
                as usize;
            if written == 0 {
                return Err(format!("nvim_input refused to consume {rest:?}"));
            }
            rest = rest
                .get(written..)
                .ok_or_else(|| "nvim_input split a multi-byte key".to_string())?;
        }
        if let Some(w0) = self.request_bounded(
            "nvim_eval",
            vec![Value::from("line('w0')")],
            self.key_barrier,
        )? {
            self.topline = w0
                .as_i64()
                .ok_or_else(|| format!("line('w0') was not an integer: {w0}"))?;
        }
        Ok(self.topline)
    }

    /// Block until the command the probe's keys started has **finished**, so
    /// that every `msg_show` it emits has been folded into `last_message`
    /// before a caller reads it.
    ///
    /// This fixes the intermittent `:digraphs` truncation where the message
    /// is read before all chunks have arrived. [`type_key`](NvimRpc::type_key)'s
    /// barrier cannot stand in for this, by design: it is bounded at
    /// [`RPC_KEY_BARRIER`] and *timing out is a legitimate answer* there
    /// ("nvim is part-way through a command"), which is precisely the state a
    /// key that starts a long listing leaves nvim in. So for the suite's biggest
    /// message — the ~19KB `:digraphs` table — the last key's barrier expires
    /// mid-command and the probe reads a half-arrived table unless this method
    /// waits for completion.
    ///
    /// Why one deferred request is enough, with no "has it stopped growing?"
    /// polling: `nvim_eval` is served only from a safe point, i.e. after the
    /// command returned to the main loop and the redraw carrying its final
    /// `msg_show` ran — and frames are *ordered* on nvim's stdout, so by the
    /// time this request's response is decoded, every notification nvim wrote
    /// before it has already been read and folded by
    /// [`await_response`](NvimRpc::await_response).
    ///
    /// Timing out is not an error, matching `type_key`'s posture: a case that
    /// deliberately leaves nvim mid-command has no completed message to wait
    /// for, and whatever was captured is still the right answer to compare.
    pub fn settle_message(&mut self) -> Result<(), String> {
        self.request_bounded("nvim_eval", vec![Value::from("1")], MESSAGE_SETTLE_TIMEOUT)?;
        Ok(())
    }
}

impl Drop for NvimRpc {
    fn drop(&mut self) {
        // Not `:qa!` over RPC: a case can leave nvim mid-command, mid-prompt
        // or in Insert mode, where that would need its own escaping dance for
        // no benefit. The process is disposable — and killing it closes the
        // pipe, which is what retires the reader thread. Killing it rather
        // than quitting it cleanly is also exactly why every spawn in this
        // file points `XDG_RUNTIME_DIR` at a private `IsolatedNvimRuntimeDir`
        // instead of the real one: a killed nvim never removes its own
        // `nvim.<pid>.0` server socket, so without that redirection this
        // would leak one into the real `$XDG_RUNTIME_DIR` on every case.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ── Nvim: run a Fixture through a real Neovim over msgpack-RPC ──────────

/// One register's contents, named exactly the way the dump script's JSON
/// does (`vim.fn.getreg`/`vim.fn.getreginfo`'s own shape) — not yet resolved
/// to [`RegType`]; [`Nvim::dump`] does that via [`nvim_reg_type`].
#[derive(serde::Deserialize)]
struct NvimRegDump {
    text: String,
    #[serde(rename = "type")]
    ty: String,
}

/// [`Nvim::dump`]'s JSON shape, exactly as `vim.fn.json_encode` produced
/// it — nothing here has crossed the byte↔char or Neovim-mode-code
/// boundaries yet.
#[derive(serde::Deserialize)]
struct NvimDumpRaw {
    buf: Vec<String>,
    /// 1-based, matching `nvim_win_get_cursor`'s own convention.
    line: usize,
    /// 0-based **byte** offset on `line`.
    col_byte: usize,
    /// The Visual-mode anchor's line (`getpos('v')`), 1-based — equal to
    /// `line` outside Visual mode, since the dump script only reads `'v'`
    /// when a Visual mode is active (see that script's own comment: the
    /// mark is stale, not absent, once Visual mode is left).
    anchor_line: usize,
    /// 0-based **byte** offset on `anchor_line`.
    anchor_col_byte: usize,
    /// `nvim_get_mode().mode`'s raw short code.
    mode: String,
    /// `vim.fn.getcmdtype()` — disambiguates `mode == "c"`; see
    /// [`nvim_mode_name`].
    cmdtype: String,
    #[serde(default)]
    regs: HashMap<String, NvimRegDump>,
}

/// Runs a [`Fixture`] through a real `nvim --embed`, over the same
/// [`NvimRpc`] transport `tests/nvim_conformance.rs`'s `oracle_probe` uses.
///
/// Every position this format hands out is a `char` column
/// (`tests/corpus/README.md`); Neovim's own APIs are byte-addressed. This
/// driver converts at its own edge — [`char_col_to_byte`] going in
/// ([`VimDriver::from_fixture`]'s cursor/anchor placement),
/// [`byte_col_to_char`] coming out ([`Nvim::dump`]) — so nothing outside
/// this `impl` block ever sees a Neovim byte offset.
pub struct Nvim {
    // `RefCell`, not a plain field: `VimDriver::lines`/`selections`/
    // `mode`/`regs` all take `&self` (mirroring `Builtin`, which only ever
    // reads engine state), but every one of them is actually an RPC round
    // trip to a live process, which needs `&mut` access to `NvimRpc`'s own
    // socket/id bookkeeping.
    rpc: std::cell::RefCell<NvimRpc>,
}

/// [`Nvim::dump`]'s result, already converted: `char` columns, this
/// format's own mode name, [`RegType`]-resolved registers.
struct NvimState {
    lines: Vec<String>,
    selection: Selection,
    mode: String,
    regs: HashMap<char, (String, RegType)>,
}

impl Nvim {
    /// Escape a fixture line for a double-quoted Lua string literal.
    fn lua_escape(line: &str) -> String {
        line.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\t', "\\t")
    }

    /// Place the cursor — and, for an open selection, enter char-wise
    /// Visual at the anchor first — exactly like [`Builtin`]'s own
    /// `apply_selection`: a `head` distinct from its `anchor` starts the
    /// case in char-wise Visual mode, per `tests/corpus/README.md`.
    fn place_selection(lua: &mut String, lines: &[String], sel: &Selection) {
        let line_text = |l: usize| lines.get(l).map(String::as_str).unwrap_or("");
        if sel.anchor != sel.head {
            let anchor_byte = char_col_to_byte(line_text(sel.anchor.line), sel.anchor.col);
            lua.push_str(&format!(
                "vim.api.nvim_win_set_cursor(0, {{{}, {}}})\n",
                sel.anchor.line + 1,
                anchor_byte
            ));
            lua.push_str("vim.cmd('normal! v')\n");
        }
        let head_byte = char_col_to_byte(line_text(sel.head.line), sel.head.col);
        lua.push_str(&format!(
            "vim.api.nvim_win_set_cursor(0, {{{}, {}}})\n",
            sel.head.line + 1,
            head_byte
        ));
    }

    /// Read back the fixture's current lines, cursor/anchor, mode and
    /// registers in one RPC round trip.
    ///
    /// The Visual anchor comes from `getpos('v')` — valid *while* a Visual
    /// mode is active ("the other end is the cursor", `:h getpos()`), unlike
    /// the `'<`/`'>` marks, which only update on *leaving* Visual mode. The
    /// dump script only reads it when `nvim_get_mode().mode` starts `v`/`V`/
    /// Ctrl-V, so a stale mark from a previous Visual session never leaks in
    /// as a phantom anchor once the case is back in Normal mode.
    fn dump(&self) -> NvimState {
        let script = "local buf = vim.api.nvim_buf_get_lines(0, 0, -1, false)\n\
            local pos = vim.api.nvim_win_get_cursor(0)\n\
            local mode_info = vim.api.nvim_get_mode()\n\
            local m1 = mode_info.mode:sub(1, 1)\n\
            local anchor_line, anchor_col = pos[1], pos[2]\n\
            if m1 == 'v' or m1 == 'V' or string.byte(mode_info.mode, 1) == 22 then\n\
                local v = vim.fn.getpos('v')\n\
                anchor_line, anchor_col = v[2], v[3] - 1\n\
            end\n\
            local reg_names = {'\"', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '-',\n\
                'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o',\n\
                'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z'}\n\
            local regs = {}\n\
            for _, name in ipairs(reg_names) do\n\
                local info = vim.fn.getreginfo(name)\n\
                if next(info) ~= nil then\n\
                    local text = vim.fn.getreg(name)\n\
                    -- A recorded macro holds Neovim's internal key codes\n\
                    -- (`\\x80`-prefixed), which `json_encode` rejects as\n\
                    -- invalid UTF-8; `keytrans` renders them as `<...>`\n\
                    -- notation instead.\n\
                    if not pcall(vim.fn.json_encode, text) then text = vim.fn.keytrans(text) end\n\
                    regs[name] = {text = text, type = info.regtype}\n\
                end\n\
            end\n\
            if next(regs) == nil then regs = vim.empty_dict() end\n\
            return vim.fn.json_encode({buf = buf, line = pos[1], col_byte = pos[2], \
            anchor_line = anchor_line, anchor_col_byte = anchor_col, \
            mode = mode_info.mode, cmdtype = vim.fn.getcmdtype(), regs = regs})";
        let json = self
            .rpc
            .borrow_mut()
            .request_pumped(
                "nvim_exec_lua",
                vec![Value::from(script), Value::Array(Vec::new())],
            )
            .expect("VimDriver::Nvim: dump failed — nvim RPC error");
        let json = json
            .as_str()
            .expect("VimDriver::Nvim: dump did not return a string");
        let raw: NvimDumpRaw =
            serde_json::from_str(json).expect("VimDriver::Nvim: dump JSON did not parse");
        let head_line = raw
            .buf
            .get(raw.line.saturating_sub(1))
            .map(String::as_str)
            .unwrap_or("");
        let head = Pos::new(
            raw.line.saturating_sub(1),
            byte_col_to_char(head_line, raw.col_byte),
        );
        let anchor_line_text = raw
            .buf
            .get(raw.anchor_line.saturating_sub(1))
            .map(String::as_str)
            .unwrap_or("");
        let anchor = Pos::new(
            raw.anchor_line.saturating_sub(1),
            byte_col_to_char(anchor_line_text, raw.anchor_col_byte),
        );
        let mode = nvim_mode_name(&raw.mode, &raw.cmdtype);
        let regs = raw
            .regs
            .into_iter()
            .filter_map(|(name, reg)| {
                name.chars()
                    .next()
                    .map(|c| (c, (reg.text, nvim_reg_type(&reg.ty))))
            })
            .collect();
        NvimState {
            lines: raw.buf,
            selection: Selection { anchor, head },
            mode,
            regs,
        }
    }
}

impl VimDriver for Nvim {
    fn from_fixture(fixture: &Fixture) -> Self {
        let rpc = NvimRpc::spawn(false, None).expect(
            "VimDriver::Nvim::from_fixture: could not spawn `nvim --embed` — is `nvim` on PATH?",
        );
        let mut lua = String::new();
        // Same default-mappings/`'inccommand'` reasoning as
        // `tests/nvim_conformance.rs`'s `oracle_probe` — this corpus
        // measures vimcode against Vim, not against Neovim's own
        // interactive defaults.
        lua.push_str("vim.cmd('mapclear')\nvim.cmd('mapclear!')\n");
        lua.push_str("vim.o.inccommand = ''\n");
        lua.push_str("vim.o.compatible = false\n");
        // `fixture.setup` is already real Lua/nvim-API statements — the same
        // narrow subset `apply_setup` parses for `Builtin` is, line for
        // line, what a real Neovim accepts, so there is no second parser
        // here: it is spliced in verbatim.
        lua.push_str(&fixture.setup);
        lua.push('\n');
        lua.push_str("vim.o.undolevels = -1\n");
        lua.push_str("vim.api.nvim_buf_set_lines(0, 0, -1, false, {");
        for (i, line) in fixture.lines.iter().enumerate() {
            if i > 0 {
                lua.push_str(", ");
            }
            lua.push('"');
            lua.push_str(&Self::lua_escape(line));
            lua.push('"');
        }
        lua.push_str("})\n");
        lua.push_str("vim.o.undolevels = 1000\n");
        if let Some(sel) = fixture.selections.first() {
            Self::place_selection(&mut lua, &fixture.lines, sel);
        }
        let driver = Self {
            rpc: std::cell::RefCell::new(rpc),
        };
        driver
            .rpc
            .borrow_mut()
            .request_pumped(
                "nvim_exec_lua",
                vec![Value::from(lua.as_str()), Value::Array(Vec::new())],
            )
            .expect("VimDriver::Nvim::from_fixture: fixture install failed");
        driver
    }

    fn feed_keys(&mut self, keys: &str) {
        for key in nvim_key_tokens(keys) {
            self.rpc
                .borrow_mut()
                .type_key(&key)
                .expect("VimDriver::Nvim::feed_keys: nvim_input failed");
        }
    }

    fn lines(&self) -> Vec<String> {
        self.dump().lines
    }

    fn selections(&self) -> Vec<Selection> {
        vec![self.dump().selection]
    }

    fn mode(&self) -> String {
        self.dump().mode
    }

    fn regs(&self) -> HashMap<char, (String, RegType)> {
        self.dump().regs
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
            "expandtab" | "et" => settings.expand_tab = parse_lua_bool(name, value)?,
            "shiftwidth" | "sw" => {
                settings.shift_width = value.parse::<u8>().map_err(|_| {
                    format!("'shiftwidth' expects an integer 0-255, got {raw_value:?}")
                })?;
            }
            "tabstop" | "ts" => {
                settings.tabstop = value.parse::<u8>().map_err(|_| {
                    format!("'tabstop' expects an integer 0-255, got {raw_value:?}")
                })?;
            }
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

    /// The [`Quadraui`] twin of [`builtin_output_matches_fixture_expect`] —
    /// `quadraui_vim::VimEngine`, driving this crate's own `Engine` through
    /// `src/core/vim_bridge.rs`, runs the exact same simple `dw` fixture and
    /// reads back the same lines/selection/mode/register shape.
    #[test]
    fn quadraui_output_matches_fixture_expect() {
        let fixture = Fixture {
            label: "self-test:quadraui-expect".to_string(),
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

        let driver = Quadraui::run(&fixture);

        assert_eq!(driver.lines(), fixture.expect.lines);
        assert_eq!(driver.selections(), fixture.expect.selections);
        assert_eq!(driver.mode(), fixture.expect.mode);
        let regs = driver.regs();
        for (name, expected) in fixture.expect.regs.as_ref().unwrap() {
            assert_eq!(regs.get(name), Some(expected));
        }
    }

    /// [`Quadraui::from_fixture`] starts char-wise Visual mode when the
    /// fixture's `head` is distinct from its `anchor`, the same rule
    /// [`Builtin`]'s own `apply_selection` uses — and a multi-byte line
    /// doesn't misplace the anchor/head here either (see
    /// [`builtin_round_trips_multibyte_line_and_visual_selection`] for why
    /// that specifically needs checking).
    #[test]
    fn quadraui_round_trips_multibyte_line_and_visual_selection() {
        let fixture = Fixture {
            label: "self-test:quadraui-multibyte-visual".to_string(),
            lines: vec!["café 日本語 end".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 3))],
            keys: "v3l".to_string(),
            setup: String::new(),
            expect: Expect::default(),
        };

        let driver = Quadraui::run(&fixture);

        assert_eq!(driver.lines(), vec!["café 日本語 end".to_string()]);
        assert_eq!(driver.mode(), "visual");

        let selections = driver.selections();
        assert_eq!(selections.len(), 1);
        let sel = selections[0];
        assert!(!sel.is_cursor(), "expected an open Visual selection");
        assert_eq!(sel.anchor, Pos::new(0, 3));
        assert_eq!(sel.head, Pos::new(0, 6));
    }

    /// An insert session spanning several keys (`i`, typed text, `<Esc>`)
    /// undoes as a single step through [`Quadraui`] too — the driver-level
    /// twin of `src/core/vim_bridge.rs`'s own
    /// `feed_key_types_a_character_in_insert_mode_as_one_undo_group` unit
    /// test, run through the actual [`VimDriver`] surface this issue adds.
    #[test]
    fn quadraui_insert_session_undoes_as_one_step() {
        let fixture = Fixture {
            label: "self-test:quadraui-insert-undo".to_string(),
            lines: vec!["ab".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 0))],
            keys: "ihi<Esc>u".to_string(),
            setup: String::new(),
            expect: Expect::default(),
        };

        let driver = Quadraui::run(&fixture);

        assert_eq!(driver.lines(), vec!["ab".to_string()]);
    }

    /// A closed fold is one line to the shared engine through
    /// `vim_bridge`'s `fold_query` hook: `j`/`k` step over it, and `dd` on
    /// its header deletes every line inside it. The fold is made by `zfj`,
    /// which `vim_bridge::feed_key` hands to vimcode's own fold operator.
    #[test]
    fn quadraui_motions_treat_a_closed_fold_as_one_line() {
        let lines: Vec<String> = ["one", "two", "three", "four", "five"]
            .iter()
            .map(|l| l.to_string())
            .collect();
        let run = |keys: &str| {
            Quadraui::run(&Fixture {
                label: format!("self-test:quadraui-fold {keys}"),
                lines: lines.clone(),
                selections: vec![Selection::cursor(Pos::new(1, 0))],
                keys: keys.to_string(),
                setup: String::new(),
                expect: Expect::default(),
            })
        };

        // `zfj` folds lines 1-2; `j` from the fold lands on line 3.
        let down = run("zfjj");
        assert_eq!(down.selections(), vec![Selection::cursor(Pos::new(3, 0))]);

        // `k` from line 3 lands on the fold's header, not inside it.
        let up = run("zfjjk");
        assert_eq!(up.selections(), vec![Selection::cursor(Pos::new(1, 0))]);

        // `k` from above the fold and back down skips it the other way.
        let over = run("zfjkjj");
        assert_eq!(over.selections(), vec![Selection::cursor(Pos::new(3, 0))]);

        // `dd` on the closed fold deletes both of its lines.
        let deleted = run("zfjdd");
        assert_eq!(deleted.lines(), vec!["one", "four", "five"]);

        // Opened again with `zo`, the same lines are stepped through one by one.
        let opened = run("zfjzoj");
        assert_eq!(opened.selections(), vec![Selection::cursor(Pos::new(2, 0))]);
    }

    /// Insert-mode host hooks through [`Quadraui`]: `<CR>` takes its indent
    /// from vimcode's `'smartindent'` rules, `:iabbrev` expands, and
    /// `Ctrl-N` completes a word from the buffer — each repeated by `.`.
    #[test]
    fn quadraui_insert_hooks_reach_vimcode_logic() {
        let run = |lines: &[&str], keys: &str, setup: &str| {
            Quadraui::run(&Fixture {
                label: format!("self-test:quadraui-hooks {keys}"),
                lines: lines.iter().map(|l| l.to_string()).collect(),
                selections: vec![Selection::cursor(Pos::new(0, 0))],
                keys: keys.to_string(),
                setup: setup.to_string(),
                expect: Expect::default(),
            })
        };

        let indent = run(
            &["if x {"],
            "A<CR>y<Esc>",
            "vim.o.smartindent=true\nvim.o.shiftwidth=4\nvim.o.expandtab=true",
        );
        assert_eq!(indent.lines(), vec!["if x {", "    y"]);

        let abbrev = run(&[""], ":iabbrev teh the<CR>iteh <Esc>", "");
        assert_eq!(abbrev.lines(), vec!["the "]);

        let completed = run(&["foobar", "f"], "jA<C-n><Esc>", "");
        assert_eq!(completed.lines(), vec!["foobar", "foobar"]);
        assert_eq!(
            completed.selections(),
            vec![Selection::cursor(Pos::new(1, 5))]
        );

        // `.` replays the completion as part of the insert session.
        let repeated = run(&["foobar", "f", "f"], "jA<C-n><Esc>j.", "");
        assert_eq!(repeated.lines(), vec!["foobar", "foobar", "foobar"]);
    }

    /// [`char_col_to_byte`]/[`byte_col_to_char`] round-trip every char
    /// column of a line, on the three multi-byte shapes
    /// `tests/corpus/README.md`'s byte→char rule calls out: a 2-byte
    /// Latin-1 accented char (`é`), two 3-byte CJK chars (`日本`), and a
    /// 4-byte astral-plane emoji.
    #[test]
    fn byte_char_conversion_round_trips_on_accented_cjk_and_emoji_lines() {
        for line in ["café end", "日本語 end", "😀 end"] {
            let char_len = line.chars().count();
            for col in 0..=char_len {
                let byte = char_col_to_byte(line, col);
                assert_eq!(
                    byte_col_to_char(line, byte),
                    col,
                    "line {line:?}: char col {col} -> byte {byte} -> char must round-trip"
                );
            }
        }
    }

    /// [`Nvim`]'s own [`VimDriver`] round-trips this format's char columns
    /// through Neovim's byte-addressed APIs on the same three shapes: start
    /// the cursor right after the multi-byte run, send `l`, and the char
    /// column read back must be where this format's own char counting says
    /// it should land — never where a stray byte offset would put it.
    /// Skips (rather than failing) when `nvim` is not on `PATH`, matching
    /// every other live-nvim self-test in this suite.
    #[test]
    fn nvim_driver_round_trips_char_columns_on_multibyte_lines() {
        if std::process::Command::new("nvim")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("SKIP: nvim is not available on PATH");
            return;
        }

        let cases: &[(&str, usize, usize)] = &[
            ("café end", 4, 5),   // char col 4 is the space after "café"
            ("日本語 end", 3, 4), // char col 3 is the space after "日本語"
            ("😀 end", 1, 2),     // char col 1 is the space after the emoji
        ];

        for &(line, start_col, want_col) in cases {
            let fixture = Fixture {
                label: format!("self-test:nvim-byte-char:{line}"),
                lines: vec![line.to_string()],
                selections: vec![Selection::cursor(Pos::new(0, start_col))],
                keys: "l".to_string(),
                setup: String::new(),
                expect: Expect::default(),
            };

            let mut driver = Nvim::from_fixture(&fixture);
            driver.feed_keys(&fixture.keys);

            assert_eq!(
                driver.lines(),
                vec![line.to_string()],
                "line {line:?} must survive the round trip unedited"
            );
            let selections = driver.selections();
            assert_eq!(selections.len(), 1);
            assert_eq!(
                selections[0].head,
                Pos::new(0, want_col),
                "line {line:?}: starting at char col {start_col} then `l` should land on \
                 char col {want_col}, not a byte-offset-confused one"
            );
        }
    }

    /// A register recorded with `q` holds Neovim's internal `\x80`-prefixed
    /// key codes, which are not valid UTF-8. [`Nvim`]'s state dump must still
    /// succeed and report that register (as `keytrans` notation) rather than
    /// failing the whole read-back. Skips when `nvim` is not on `PATH`.
    #[test]
    fn nvim_driver_reads_back_a_recorded_macro_register() {
        if std::process::Command::new("nvim")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("SKIP: nvim is not available on PATH");
            return;
        }

        let fixture = Fixture {
            label: "self-test:nvim-macro-register".to_string(),
            lines: vec!["a,b".to_string(), "c,d".to_string()],
            selections: vec![Selection::cursor(Pos::new(0, 0))],
            keys: "qa0f,xjq".to_string(),
            setup: String::new(),
            expect: Expect::default(),
        };
        let mut driver = Nvim::from_fixture(&fixture);
        driver.feed_keys(&fixture.keys);

        assert_eq!(driver.lines(), vec!["ab".to_string(), "c,d".to_string()]);
        assert_eq!(driver.mode(), "normal");
        let regs = driver.regs();
        let (text, _) = regs
            .get(&'a')
            .unwrap_or_else(|| panic!("register a missing from the dump: {regs:?}"));
        assert!(
            text.starts_with("0f,") && text.ends_with("xj"),
            "register a should hold the recorded keys, got {text:?}"
        );
    }
}
