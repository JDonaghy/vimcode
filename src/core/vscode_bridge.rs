//! Glue letting `quadraui_edit::EditEngine` run alongside this crate's own
//! VS Code-mode dispatch (`handle_vscode_key`, `src/core/engine/vscode.rs`)
//! on a snapshot of the buffer/selection, recording every difference —
//! never applying the shared engine's own edits. The VS Code-mode sibling
//! of [`crate::core::vim_bridge`]'s Vim shadow mode.
//!
//! Two installers: [`Engine::vscode_shadow_install`], which
//! `tests/vscode_mode.rs` and `tests/vscode_keybinding_parity.rs` call (from
//! their shared `vscode_mode()` test helper) so every existing test in both
//! suites also drives this comparison, unmodified, and marks the installed
//! [`VscodeShadow`] `forced` so it keeps comparing regardless of the
//! setting; and `settings.vscode_engine = "shadow"`
//! (`src/core/engine/keys.rs`, gated through
//! [`Engine::vscode_shadow_active`]), which lazily installs the same
//! default [`VscodeShadow`] (`forced = false`) the first time a key is
//! eligible, the same way `settings.vim_engine = "shadow"` does for
//! [`crate::core::vim_bridge::VimShadow`] — and stops comparing and logging
//! the moment the setting is set back to `builtin`.
//!
//! ## Why only a slice of each key is compared
//!
//! Unlike `quadraui_vim::VimEngine`, `quadraui_edit::EditEngine` owns no
//! mode of its own: every call is handed the host's live
//! `quadraui_text::Selections` by reference and moves it in place — which
//! matches vimcode's own VS Code mode well, since `Engine::mode` there is
//! always `Insert` or `Visual`, never a Vim mode. But vimcode's VS Code
//! dispatch is a much bigger surface than this engine's grammar: most of
//! its `Ctrl+...` chords open a panel, picker or dialog (`Ctrl+P`, `Ctrl+B`,
//! `Ctrl+,`, ...) that has no buffer-editing meaning at all — VS Code's own
//! "workbench" commands, which stay in vimcode regardless of how far this
//! engine grows. [`vscode_shadow_skip_reason`] below is the list of states
//! and keys this first integration does not attempt to compare:
//!
//! - every workbench chord (picker/dialog/panel open, format, quit, ...)
//! - clipboard (`Ctrl+C`/`Ctrl+X`/`Ctrl+V`): comparing it needs the
//!   `Effect::ClipboardSet`/`ClipboardGet` handshake wired up, later work
//! - vimcode's own multi-cursor model (`View::extra_cursors`, a bare
//!   `Vec<Cursor>`), which has no direct mapping onto
//!   `quadraui_text::Selections` (each of its selections carries its own
//!   anchor/head) — any key that leaves either side with more than one
//!   cursor active is skipped, before or after
//! - an *inclusive*-end selection (`Ctrl+D`, `Ctrl+L`: vimcode's own
//!   `visual_end_exclusive == false`) — `quadraui_text::Selection::range`
//!   is always exclusive, so only a selection created by `Shift+...`
//!   (`visual_end_exclusive == true`) maps onto it directly
//! - auto-pairs (`Ctrl+K` chord excepted — see below): typing or deleting a
//!   bracket/quote character that vimcode's `settings.auto_pairs()` (on by
//!   default in VS Code mode) special-cases, which this engine's plain
//!   `Key::Char`/`Backspace` arms don't
//!
//! A `Ctrl+K` chord is skipped outright (both its prefix key and whatever
//! follows): this engine tracks its own `pending_ctrl_k` bit internally,
//! and letting it see a `Ctrl+K` this bridge never resolves would leave
//! that bit set for every call after, silently skewing every later
//! comparison in the same test.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use quadraui_text::{Pos as QPos, Selection, Selections};

use super::engine::Engine;
use super::mode::Mode;
use super::vim_bridge::RopeTextBuffer;

/// Builds the [`quadraui_edit::HostContext`] this engine's grammar reads
/// from `engine.settings` — the same direct, field-for-field mapping
/// [`crate::core::vim_bridge::host_context`] uses for `quadraui_vim`.
/// `language_id`/`comment_overrides` stay at `Default`'s empty values: VS
/// Code mode's own `Ctrl+/` reads vimcode's tree-sitter-backed
/// `toggle_comment` rather than a per-language table, so there is no
/// existing setting to map here yet — any comment-toggle difference this
/// leaves unaccounted for shows up as a recorded difference instead.
pub fn host_context(engine: &Engine) -> quadraui_edit::HostContext {
    let mut ctx = quadraui_edit::HostContext::default();
    ctx.viewport_rows = engine.view().viewport_lines;
    ctx.indent_size = engine.effective_shift_width();
    ctx.insert_spaces = engine.settings.expand_tab;
    ctx
}

/// The closing character for an auto-pair opener/self-pairing quote, same
/// table as `src/core/engine/mod.rs`'s own (private) `auto_pair_closer` —
/// duplicated rather than shared since that one isn't `pub(crate)` and this
/// module only needs it for one narrow skip check, not the full auto-pair
/// behaviour.
fn auto_pair_closer(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

/// Whether `c` is one of the six characters `settings.auto_pairs()` treats
/// specially (either as an opener or a closer) — the set this bridge skips
/// a plain typed character for, since this engine's `Key::Char` arm always
/// inserts exactly `c`.
fn is_pair_char(c: char) -> bool {
    matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`')
}

/// Translates one `Engine::handle_key`/`handle_vscode_key` triple into this
/// engine's own `Key`/`Modifiers`, plus a human-readable label for the
/// difference report. `None` for a key this engine's grammar has no
/// spelling for at all (a plain function key, say) — distinct from a key it
/// *does* understand but this bridge chooses not to compare (see
/// [`vscode_shadow_skip_reason`]).
///
/// Mirrors how `handle_vscode_key` (`src/core/engine/vscode.rs`) itself
/// decodes a keystroke: `Alt`/`Shift` are folded into `key_name` as a
/// prefix (`"Alt_Up"`, `"Shift_Right"`, `"Alt_Shift_Down"`), `ctrl` is a
/// separate flag carried alongside, and `unicode` is the already-resolved
/// character for a plain typed key (so `Shift+a` arrives as `unicode =
/// Some('A')`, `key_name` not one of the named keys below, same as this
/// engine's own `Key::Char` catch-all expects).
fn vscode_key(
    key_name: &str,
    unicode: Option<char>,
    ctrl: bool,
) -> Option<(quadraui_text::Key, quadraui_text::Modifiers, String)> {
    use quadraui_text::{Key, Modifiers, NamedKey};
    let (alt, shift, base) = if let Some(rest) = key_name.strip_prefix("Alt_Shift_") {
        (true, true, rest)
    } else if let Some(rest) = key_name.strip_prefix("Alt_") {
        (true, false, rest)
    } else if let Some(rest) = key_name.strip_prefix("Shift_") {
        (false, true, rest)
    } else {
        (false, false, key_name)
    };
    let named = match base {
        "Escape" => Some(NamedKey::Escape),
        "Return" => Some(NamedKey::Enter),
        "BackSpace" => Some(NamedKey::Backspace),
        "Delete" => Some(NamedKey::Delete),
        "Tab" => Some(NamedKey::Tab),
        "Up" => Some(NamedKey::Up),
        "Down" => Some(NamedKey::Down),
        "Left" => Some(NamedKey::Left),
        "Right" => Some(NamedKey::Right),
        "Home" => Some(NamedKey::Home),
        "End" => Some(NamedKey::End),
        "Page_Up" => Some(NamedKey::PageUp),
        "Page_Down" => Some(NamedKey::PageDown),
        _ => None,
    };
    let mods = Modifiers {
        shift,
        ctrl,
        alt,
        cmd: false,
    };
    if let Some(key) = named {
        return Some((Key::Named(key), mods, key_name.to_string()));
    }
    if alt {
        // Every `Alt_...` spelling this engine's grammar understands is a
        // named key (line move/copy, handled above); a plain-char Alt chord
        // has no equivalent here.
        return None;
    }
    let c = unicode?;
    if c.is_control() {
        return None;
    }
    // vimcode's own `ctrl`-chord arms tell `Ctrl+l` apart from `Ctrl+Shift+l`
    // by the *case* of the resolved character rather than a `"Shift_"`
    // prefix (there is no such prefix on a bare letter) — matched here so
    // e.g. `Ctrl+Shift+L` (select-all-occurrences) isn't mistranslated as
    // the plain `Ctrl+l` (select-line) this engine's own `Key::Char('l') |
    // Key::Char('L')` arm would otherwise run for either case.
    let char_mods = Modifiers {
        shift: mods.shift || (ctrl && c.is_uppercase()),
        ..mods
    };
    let label = if ctrl {
        format!("C-{c}")
    } else {
        c.to_string()
    };
    Some((Key::Char(c), char_mods, label))
}

fn to_qpos(cursor: super::Cursor) -> QPos {
    QPos::new(cursor.line, cursor.col)
}

/// Why `key_name` must not be shadowed this time — see this module's own
/// doc for the full list and reasoning. Checked *before* dispatch, against
/// the engine's state at that point.
fn vscode_shadow_skip_reason(
    engine: &Engine,
    key_name: &str,
    unicode: Option<char>,
    ctrl: bool,
) -> Option<&'static str> {
    if engine.dialog.is_some()
        || engine.context_menu.is_some()
        || engine.tab_switcher_open
        || engine.find_replace_open
        || engine.picker_open
        || engine.breadcrumb_focus
        || engine.completion_idx.is_some()
        || engine.lsp_completion_active
        || engine.vscode_pending_ctrl_k
    {
        return Some("overlay");
    }
    if !engine.user_keymaps.is_empty() {
        return Some("mapping");
    }
    if engine.mode == Mode::Command {
        return Some("command_mode");
    }
    if !engine.view().extra_cursors.is_empty() {
        return Some("multicursor");
    }
    if engine.visual_anchor.is_some() && !engine.visual_end_exclusive {
        return Some("inclusive_selection");
    }
    let base_key = key_name
        .strip_prefix("Shift_")
        .or_else(|| key_name.strip_prefix("Alt_Shift_"))
        .or_else(|| key_name.strip_prefix("Alt_"))
        .unwrap_or(key_name);
    if ctrl {
        if matches!(
            base_key,
            "k" | "q"
                | "p"
                | "P"
                | "f"
                | "h"
                | "b"
                | "j"
                | "grave"
                | "`"
                | "comma"
                | ","
                | "g"
                | "bracketleft"
                | "bracketright"
                | "["
                | "]"
        ) {
            return Some("workbench");
        }
        if matches!(base_key, "c" | "x" | "v") {
            return Some("clipboard");
        }
        // `Ctrl+Z`/`Ctrl+Y`: this engine keeps no undo history of its own
        // (see its own module doc — "later work on top of this same
        // loop"), so there is nothing to compare against vimcode's real
        // `Engine::undo`/`redo`.
        if matches!(base_key, "z" | "y") {
            return Some("undo_redo");
        }
        // `Ctrl+Shift+K` (delete line): the resolved character's case
        // carries the Shift bit here (no `"Shift_"` prefix on a bare
        // letter), so this is `key_name == "K"` specifically, not the
        // already-handled `Ctrl+K` chord prefix (`"k"`).
        if key_name == "K" {
            return Some("line_shaping");
        }
        // `Ctrl+End`/`Ctrl+Shift+End` and `Ctrl+A` (select all) both land on
        // this engine's own `doc_end()` — same `line_count()`
        // trailing-newline convention gap as the comment above, just
        // reached through a motion/selection command instead of a
        // line-shaping one.
        if base_key == "End" || base_key == "a" {
            return Some("line_shaping");
        }
    }
    if matches!(key_name, "F1" | "F10" | "ISO_Left_Tab") {
        return Some("workbench");
    }
    // `Alt+Up`/`Alt+Down` (move line) and `Shift+Alt+Up`/`Shift+Alt+Down`
    // (copy line): both sides check "is this the buffer's last line" to
    // decide whether to no-op, but disagree on what that means for a
    // buffer ending in `\n` — `Engine::buffer().len_lines()` (vimcode's own
    // convention) subtracts the trailing empty line a bare `\n` produces;
    // `quadraui_text::TextBuffer::line_count()` (this bridge's
    // `RopeTextBuffer`, and `quadraui-text`'s own reference `VecBuffer`)
    // does not. That gap is real and worth reporting on its own, but it
    // would swamp every near-bottom-of-buffer line move with a false
    // "difference" that has nothing to do with this engine's own grammar,
    // so the whole family is skipped here instead.
    if matches!(
        key_name,
        "Alt_Up" | "Alt_Down" | "Alt_Shift_Up" | "Alt_Shift_Down"
    ) && !ctrl
    {
        return Some("line_shaping");
    }
    // `Alt+Left`/`Alt+Right`: vimcode's own jump-list back/forward
    // (`Engine::jump_list_back`/`jump_list_forward`), a workbench-level
    // navigation history with no buffer-editing meaning — this engine has
    // no jump list at all, and (with neither `ctrl` nor its own `Alt+Up`/
    // `Alt+Down` guard matching) its generic `Key::Named(NamedKey::Left)`
    // arm would otherwise run a plain char-left move instead.
    if matches!(key_name, "Alt_Left" | "Alt_Right") {
        return Some("workbench");
    }
    if engine.settings.auto_pairs() && engine.visual_anchor.is_none() && !ctrl {
        if let Some(c) = unicode {
            if base_key == key_name && is_pair_char(c) {
                return Some("autopairs");
            }
        }
        if key_name == "BackSpace" {
            let cur = *engine.cursor();
            if cur.col > 0 {
                let char_idx = engine.buffer().line_to_char(cur.line) + cur.col;
                let prev = engine.buffer().content.char(char_idx - 1);
                if char_idx < engine.buffer().len_chars() {
                    let next = engine.buffer().content.char(char_idx);
                    if auto_pair_closer(prev) == Some(next) {
                        return Some("autopairs");
                    }
                }
            }
        }
    }
    None
}

/// One key in flight between [`Engine::vscode_shadow_before_key`] and
/// [`Engine::vscode_shadow_after_key`].
struct Inflight {
    label: String,
    /// The built-in engine's text/cursor/anchor just before dispatch — the
    /// log entry's `"before"` field if this key ends up a difference.
    before_text: ropey::Rope,
    before_cursor: super::Cursor,
    before_anchor: super::Cursor,
    /// `Ok`: the shared engine's own resulting text + primary selection.
    /// `Err`: why comparison must be skipped, discovered only once the
    /// shared engine's own call returned (a host effect it can't act on).
    outcome: Result<(ropey::Rope, Selection), &'static str>,
}

/// One side's text + cursor + anchor, as logged.
fn state_json(text: &ropey::Rope, cursor: QPos, anchor: QPos) -> serde_json::Value {
    let text = text.to_string();
    let lines: Vec<&str> = text.split('\n').collect();
    serde_json::json!({
        "lines": lines,
        "cursor": { "line": cursor.line, "col": cursor.col },
        "anchor": { "line": anchor.line, "col": anchor.col },
    })
}

/// Per-key counts, same shape as `vim_bridge::ShadowKeyCounts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VscodeShadowKeyCounts {
    pub compared: usize,
    pub differences: usize,
    pub skipped: usize,
}

/// What `:VscodeShadowReport` summarises, and what a test reads back after
/// driving keys through a [`VscodeShadow`]-installed [`Engine`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VscodeShadowReport {
    pub compared: usize,
    pub differences: usize,
    pub skipped: usize,
    /// JSON-line entries actually written (or held, with no log file).
    pub logged: usize,
    /// Differences not logged because of the rate limit.
    pub rate_limited: usize,
    pub by_key: std::collections::BTreeMap<String, VscodeShadowKeyCounts>,
    pub skip_reasons: std::collections::BTreeMap<String, usize>,
    /// One human-readable line per recorded difference, in order.
    pub diffs: Vec<String>,
}

impl VscodeShadowReport {
    /// The `:VscodeShadowReport` text: totals, then one row per key with a
    /// difference or skip, most differences first. Mirrors
    /// `vim_bridge::ShadowReport::render`.
    pub fn render(&self) -> String {
        let mut lines = vec![format!(
            "vscode shadow: {} compared, {} differences ({} logged, {} rate-limited), {} skipped",
            self.compared, self.differences, self.logged, self.rate_limited, self.skipped
        )];
        let mut rows: Vec<(&String, &VscodeShadowKeyCounts)> = self
            .by_key
            .iter()
            .filter(|(_, c)| c.differences > 0 || c.skipped > 0)
            .collect();
        rows.sort_by(|a, b| b.1.differences.cmp(&a.1.differences).then(a.0.cmp(b.0)));
        if !rows.is_empty() {
            lines.push(format!(
                "{:<10} {:>9} {:>11} {:>8}",
                "key", "compared", "differences", "skipped"
            ));
            for (key, c) in rows {
                lines.push(format!(
                    "{:<10} {:>9} {:>11} {:>8}",
                    key, c.compared, c.differences, c.skipped
                ));
            }
        }
        if !self.skip_reasons.is_empty() {
            let reasons: Vec<String> = self
                .skip_reasons
                .iter()
                .map(|(r, n)| format!("{r}={n}"))
                .collect();
            lines.push(format!("skips: {}", reasons.join(" ")));
        }
        lines.join("\n")
    }
}

/// Most entries written to the log in any one [`LOG_WINDOW`]. Same budget
/// as `vim_bridge::LOG_BURST`.
const LOG_BURST: usize = 10;
const LOG_WINDOW: Duration = Duration::from_secs(60);
/// Most entries written in one editor session.
const LOG_SESSION_CAP: usize = 500;

/// Shadow-mode state owned by an [`Engine`] while `vscode_engine = "shadow"`
/// (or a test installed it directly via [`Engine::vscode_shadow_install`]).
pub struct VscodeShadow {
    engine: quadraui_edit::EditEngine,
    report: VscodeShadowReport,
    inflight: Option<Inflight>,
    log_path: Option<PathBuf>,
    log_window: VecDeque<Instant>,
    /// Entries kept in memory (the same JSON written to `log_path`), capped
    /// like the file — what a test without a log file reads back.
    entries: Vec<serde_json::Value>,
    /// Set only by [`Engine::vscode_shadow_install`] — keeps this instance
    /// shadowing regardless of `settings.vscode_engine`, the override a test
    /// relies on. A lazily installed instance (`settings.vscode_engine =
    /// "shadow"`) leaves this `false`, so switching the setting back to
    /// `builtin` stops comparisons and logging immediately instead of this
    /// instance outliving the setting that created it.
    forced: bool,
}

impl VscodeShadow {
    fn new() -> Self {
        // Integration tests suppress disk saves; they never write the log
        // unless they point it at a directory themselves.
        let log_path = (!crate::core::session::saves_suppressed()).then(|| {
            crate::core::paths::vimcode_data_dir()
                .join("vscode_shadow")
                .join("differences.jsonl")
        });
        Self {
            engine: quadraui_edit::EditEngine::new(),
            report: VscodeShadowReport::default(),
            inflight: None,
            log_path,
            log_window: VecDeque::new(),
            entries: Vec::new(),
            forced: false,
        }
    }

    /// Logs one difference (subject to the rate limit) and resynchronises
    /// the shared engine so the same root cause cannot be logged again on
    /// every following key: a fresh [`quadraui_edit::EditEngine`] carries
    /// none of the small internal state (`pending_ctrl_k`, the per-selection
    /// vertical-motion goal column) the diverged one just left behind, and
    /// every key already rebuilds its buffer/selection input fresh from the
    /// built-in engine (see [`Engine::vscode_shadow_prepare`]), so nothing
    /// else needs resetting.
    fn record_difference(&mut self, entry: serde_json::Value) {
        self.report.differences += 1;
        let now = Instant::now();
        while self
            .log_window
            .front()
            .is_some_and(|t| now.duration_since(*t) > LOG_WINDOW)
        {
            self.log_window.pop_front();
        }
        if self.log_window.len() >= LOG_BURST || self.report.logged >= LOG_SESSION_CAP {
            self.report.rate_limited += 1;
        } else {
            self.log_window.push_back(now);
            self.report.logged += 1;
            if let Some(path) = &self.log_path {
                use std::io::Write;
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(file, "{entry}");
                }
            }
            self.entries.push(entry);
        }
        self.engine = quadraui_edit::EditEngine::new();
    }
}

impl Drop for VscodeShadow {
    /// Prints this instance's own summary to stderr as the `Engine` that
    /// owned it drops — every test in `tests/vscode_mode.rs`/
    /// `tests/vscode_keybinding_parity.rs` builds its own short-lived
    /// `Engine`, so running either suite with `--test-threads=1
    /// -- --nocapture` lists every recorded difference across the whole
    /// run without any test needing to read `vscode_shadow_report()`
    /// itself.
    fn drop(&mut self) {
        if self.report.differences == 0 && self.report.diffs.is_empty() {
            return;
        }
        eprintln!(
            "vscode shadow: {} compared, {} differences, {} skipped",
            self.report.compared, self.report.differences, self.report.skipped
        );
        for diff in &self.report.diffs {
            eprintln!("  {diff}");
        }
    }
}

impl VscodeShadow {
    fn skip(&mut self, label: &str, reason: &'static str) {
        self.report.skipped += 1;
        self.report
            .by_key
            .entry(label.to_string())
            .or_default()
            .skipped += 1;
        *self
            .report
            .skip_reasons
            .entry(reason.to_string())
            .or_default() += 1;
    }
}

/// Whether the comparison can still represent the state after `effect`
/// without the host acting on it. Undo-group brackets, messages and mode
/// names leave the buffer text and primary selection that
/// [`Engine::vscode_shadow_compare`] checks exactly as the engine left them;
/// a clipboard round trip, an undo/redo request, a jump or a forwarded
/// command needs the host to finish the key, so the key is skipped instead.
fn effect_is_comparable(effect: &quadraui_text::Effect) -> bool {
    use quadraui_text::Effect;
    matches!(
        effect,
        Effect::UndoGroupBegin | Effect::UndoGroupEnd | Effect::Message(_) | Effect::ModeChanged(_)
    )
}

impl Engine {
    /// Installs a fresh [`VscodeShadow`], unconditionally and with
    /// [`VscodeShadow::forced`] set — how a test forces shadowing on
    /// regardless of `settings.vscode_engine`, and keeps it on even if the
    /// test later toggles the setting. Called by `tests/vscode_mode.rs`'s
    /// and `tests/vscode_keybinding_parity.rs`'s shared `vscode_mode()` test
    /// helper; production code instead relies on
    /// [`Engine::vscode_shadow_before_key`]'s own lazy install once
    /// `settings.vscode_engine = "shadow"`, which leaves `forced` `false` so
    /// setting it back to `builtin` turns shadowing off again.
    pub fn vscode_shadow_install(&mut self) {
        let mut shadow = VscodeShadow::new();
        shadow.forced = true;
        self.vscode_shadow = Some(Box::new(shadow));
    }

    /// Whether [`Engine::handle_key`] must run the shadow hooks this key:
    /// either a test forced shadowing on ([`VscodeShadow::forced`]), or
    /// `settings.vscode_engine = "shadow"`. Checked instead of
    /// `self.vscode_shadow.is_some()` alone, so that flipping the setting
    /// back to `builtin` actually stops a lazily installed shadow from
    /// comparing and logging every further key.
    pub(crate) fn vscode_shadow_active(&self) -> bool {
        self.vscode_shadow.as_deref().is_some_and(|s| s.forced)
            || self.settings.vscode_engine == crate::core::settings::VscodeEngineKind::Shadow
    }

    /// Points the difference log at `path` (`None`: keep entries in memory
    /// only).
    pub fn vscode_shadow_set_log_path(&mut self, path: Option<PathBuf>) {
        let shadow = self
            .vscode_shadow
            .get_or_insert_with(|| Box::new(VscodeShadow::new()));
        shadow.log_path = path;
    }

    /// Shadow-mode counters, `None` before the first shadowed key.
    pub fn vscode_shadow_report(&self) -> Option<VscodeShadowReport> {
        self.vscode_shadow.as_ref().map(|s| s.report.clone())
    }

    /// The logged difference entries (subject to the rate limit), as JSON.
    pub fn vscode_shadow_entries(&self) -> &[serde_json::Value] {
        self.vscode_shadow
            .as_ref()
            .map(|s| s.entries.as_slice())
            .unwrap_or(&[])
    }

    /// `:VscodeShadowReport`. Reports "off" once shadowing is inactive
    /// ([`Engine::vscode_shadow_active`] is false) even if a now-dormant
    /// [`VscodeShadow`] from an earlier `settings.vscode_engine = "shadow"`
    /// is still sitting in `self.vscode_shadow` — it stopped comparing and
    /// logging the moment the setting flipped back to `builtin`, so its
    /// stale counts must not be printed as if still live.
    pub(crate) fn ex_vscode_shadow_report(&mut self) {
        self.message = if !self.vscode_shadow_active() {
            "vscode shadow: off (:set vscode_engine=shadow)".to_string()
        } else {
            match self.vscode_shadow_report() {
                Some(report) => report.render(),
                None => "vscode shadow: no keys shadowed yet".to_string(),
            }
        };
    }

    /// Shadow-mode hook run before [`Engine::handle_key`] dispatches a key.
    /// Returns whether [`Engine::vscode_shadow_after_key`] must run after
    /// it. Lazily installs a default [`VscodeShadow`] the first time this is
    /// reached with none installed yet — the caller
    /// (`src/core/engine/keys.rs`) only calls this once
    /// [`Engine::vscode_shadow_active`] is true (a test's forced install, or
    /// `settings.vscode_engine == Shadow`), mirroring
    /// `Engine::vim_shadow_before_key`.
    pub(crate) fn vscode_shadow_before_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> bool {
        if !self.is_vscode_mode() {
            return false;
        }
        let mut shadow = match self.vscode_shadow.take() {
            Some(shadow) => shadow,
            None => Box::new(VscodeShadow::new()),
        };
        let run = self.vscode_shadow_prepare(&mut shadow, key_name, unicode, ctrl);
        self.vscode_shadow = Some(shadow);
        run
    }

    fn vscode_shadow_prepare(
        &mut self,
        shadow: &mut VscodeShadow,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> bool {
        if let Some(reason) = vscode_shadow_skip_reason(self, key_name, unicode, ctrl) {
            shadow.skip(key_name, reason);
            return false;
        }
        let Some((key, mods, label)) = vscode_key(key_name, unicode, ctrl) else {
            shadow.skip(key_name, "untranslatable");
            return false;
        };
        let cursor = *self.cursor();
        let anchor = self.visual_anchor.unwrap_or(cursor);
        let before_text = (*self.buffer().content).clone();
        let mut selections = Selections::single(Selection::new(to_qpos(anchor), to_qpos(cursor)));
        let ctx = host_context(self);
        let mut buf = RopeTextBuffer::new(before_text.clone());
        let effects = shadow
            .engine
            .handle_key(key, mods, &mut buf, &mut selections, &ctx);
        let outcome = if effects.iter().all(effect_is_comparable) {
            Ok((buf_into_rope(buf), *selections.primary()))
        } else {
            Err("host_effect")
        };
        shadow.inflight = Some(Inflight {
            label,
            before_text,
            before_cursor: cursor,
            before_anchor: anchor,
            outcome,
        });
        true
    }

    /// Shadow-mode hook run after [`Engine::handle_key`] dispatched a key
    /// that [`Engine::vscode_shadow_before_key`] prepared.
    pub(crate) fn vscode_shadow_after_key(&mut self) {
        let Some(mut shadow) = self.vscode_shadow.take() else {
            return;
        };
        if let Some(inflight) = shadow.inflight.take() {
            self.vscode_shadow_compare(&mut shadow, inflight);
        }
        self.vscode_shadow = Some(shadow);
    }

    fn vscode_shadow_compare(&mut self, shadow: &mut VscodeShadow, inflight: Inflight) {
        let label = inflight.label;
        let (edit_text, edit_sel) = match inflight.outcome {
            Ok(v) => v,
            Err(reason) => {
                shadow.skip(&label, reason);
                return;
            }
        };
        if self.mode == Mode::Command || !self.view().extra_cursors.is_empty() {
            shadow.skip(&label, "builtin_diverged");
            return;
        }
        let builtin_cursor = *self.cursor();
        let builtin_anchor = match self.visual_anchor {
            None => builtin_cursor,
            Some(a) if self.visual_end_exclusive => a,
            // This key turned an exclusive selection into an inclusive one
            // (or vice versa) — not a shape `edit_sel` can represent.
            Some(_) => {
                shadow.skip(&label, "builtin_diverged");
                return;
            }
        };
        let builtin_text = (*self.buffer().content).clone();
        shadow.report.compared += 1;
        shadow
            .report
            .by_key
            .entry(label.clone())
            .or_default()
            .compared += 1;
        let text_matches = builtin_text == edit_text
            || builtin_text.to_string().trim_end_matches('\n')
                == edit_text.to_string().trim_end_matches('\n');
        let sel_matches =
            to_qpos(builtin_anchor) == edit_sel.anchor && to_qpos(builtin_cursor) == edit_sel.head;
        if text_matches && sel_matches {
            return;
        }
        shadow
            .report
            .by_key
            .entry(label.clone())
            .or_default()
            .differences += 1;
        shadow.report.diffs.push(format!(
            "{label}: builtin cursor={builtin_cursor:?} anchor={builtin_anchor:?} text={builtin_text:?} \
             | edit_engine head={:?} anchor={:?} text={edit_text:?}",
            edit_sel.head, edit_sel.anchor,
        ));
        let entry = serde_json::json!({
            "key": label,
            "before": state_json(
                &inflight.before_text,
                to_qpos(inflight.before_cursor),
                to_qpos(inflight.before_anchor),
            ),
            "builtin_after": state_json(&builtin_text, to_qpos(builtin_cursor), to_qpos(builtin_anchor)),
            "edit_after": state_json(&edit_text, edit_sel.head, edit_sel.anchor),
        });
        shadow.record_difference(entry);
    }
}

/// Takes `buf`'s own `Rope` out, consuming it — `RopeTextBuffer` exposes
/// only a borrowed accessor (`rope()`), since `vim_bridge`'s own callers
/// never needed to take ownership; cloning the small `Rope` here costs the
/// same O(1) structural share `vim_bridge.rs`'s own doc comment describes.
fn buf_into_rope(buf: RopeTextBuffer) -> ropey::Rope {
    buf.rope().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::mode::Mode;

    fn test_engine(text: &str) -> Engine {
        crate::core::session::suppress_disk_saves();
        crate::core::session::suppress_disk_loads();
        let mut e = Engine::new();
        e.settings = crate::core::settings::Settings::default();
        e.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        e.mode = Mode::Insert;
        e.visual_anchor = None;
        if !text.is_empty() {
            e.buffer_mut().insert(0, text);
        }
        e
    }

    #[test]
    fn host_context_mirrors_engine_settings() {
        let mut engine = test_engine("");
        engine.settings.expand_tab = true;
        let ctx = host_context(&engine);
        assert!(ctx.insert_spaces);
    }

    #[test]
    fn vscode_key_translates_a_plain_character() {
        let (key, mods, label) = vscode_key("a", Some('a'), false).unwrap();
        assert_eq!(key, quadraui_text::Key::Char('a'));
        assert!(!mods.ctrl && !mods.shift && !mods.alt);
        assert_eq!(label, "a");
    }

    #[test]
    fn vscode_key_translates_ctrl_shift_right_as_a_word_extend() {
        let (key, mods, _) = vscode_key("Shift_Right", None, true).unwrap();
        assert_eq!(
            key,
            quadraui_text::Key::Named(quadraui_text::NamedKey::Right)
        );
        assert!(mods.ctrl && mods.shift);
    }

    #[test]
    fn vscode_key_has_no_spelling_for_a_function_key() {
        assert!(vscode_key("F1", None, false).is_none());
    }

    #[test]
    fn shadow_skip_reason_flags_a_workbench_chord() {
        let engine = test_engine("hello");
        assert_eq!(
            vscode_shadow_skip_reason(&engine, "p", None, true),
            Some("workbench")
        );
    }

    #[test]
    fn shadow_skip_reason_flags_clipboard() {
        let engine = test_engine("hello");
        assert_eq!(
            vscode_shadow_skip_reason(&engine, "c", None, true),
            Some("clipboard")
        );
    }

    #[test]
    fn shadow_skip_reason_allows_a_plain_motion() {
        let engine = test_engine("hello");
        assert_eq!(
            vscode_shadow_skip_reason(&engine, "Right", None, false),
            None
        );
    }

    #[test]
    fn shadow_compares_a_plain_character_insert() {
        let mut engine = test_engine("ab");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.vscode_shadow_install();
        let before = engine.vscode_shadow_before_key("X", Some('X'), false);
        assert!(before);
        engine.insert_with_undo(1, "X");
        engine.view_mut().cursor.col = 2;
        engine.vscode_shadow_after_key();
        let report = engine.vscode_shadow_report().unwrap();
        assert_eq!(report.compared, 1);
        assert_eq!(report.differences, 0, "{:?}", report.diffs);
    }

    #[test]
    fn shadow_records_a_real_difference() {
        // `Return` between an empty `{}` pair: `EditEngine` splits the pair
        // across three lines (`{`, an indented blank line, `}`), while
        // vimcode's VS Code mode (auto-indent off by default) breaks the
        // line once and leaves `}` at its start — a known, expected gap this
        // bridge's comparison surfaces rather than fixes.
        let mut engine = test_engine("{}");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.vscode_shadow_install();
        engine.handle_key("Return", None, false);
        assert_eq!(engine.buffer().content.to_string(), "{\n}");
        let report = engine.vscode_shadow_report().unwrap();
        assert_eq!(report.compared, 1, "{report:?}");
        assert_eq!(report.differences, 1, "{:?}", report.diffs);
    }

    #[test]
    fn shadow_compares_typing_through_handle_key() {
        let mut engine = test_engine("ab");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.vscode_shadow_install();
        engine.handle_key("X", Some('X'), false);
        assert_eq!(engine.buffer().content.to_string(), "aXb");
        let report = engine.vscode_shadow_report().unwrap();
        assert_eq!(report.compared, 1, "{report:?}");
        assert_eq!(report.skipped, 0, "{report:?}");
        assert_eq!(report.differences, 0, "{:?}", report.diffs);
    }

    #[test]
    fn shadow_skips_multicursor_state() {
        let mut engine = test_engine("hello");
        engine
            .view_mut()
            .extra_cursors
            .push(crate::core::Cursor { line: 0, col: 2 });
        engine.vscode_shadow_install();
        let before = engine.vscode_shadow_before_key("Right", None, false);
        assert!(!before);
        let report = engine.vscode_shadow_report().unwrap();
        assert_eq!(report.skipped, 1);
        assert_eq!(*report.skip_reasons.get("multicursor").unwrap(), 1);
    }

    #[test]
    fn vscode_engine_is_a_set_option() {
        let mut engine = test_engine("");
        engine.execute_command("set vscode_engine=shadow");
        assert_eq!(
            engine.settings.vscode_engine,
            crate::core::settings::VscodeEngineKind::Shadow
        );
        engine.execute_command("set vscode_engine=builtin");
        assert_eq!(
            engine.settings.vscode_engine,
            crate::core::settings::VscodeEngineKind::Builtin
        );
    }

    #[test]
    fn default_builtin_engine_runs_no_vscode_shadow() {
        let mut engine = test_engine("hello");
        assert_eq!(
            engine.settings.vscode_engine,
            crate::core::settings::VscodeEngineKind::Builtin
        );
        engine.handle_key("Right", None, false);
        assert!(engine.vscode_shadow_report().is_none());
        engine.execute_command("VscodeShadowReport");
        assert!(engine.message.contains("off"), "{}", engine.message);
    }

    /// `vscode_engine = "shadow"` lazily installs a shadow the first time a
    /// key is eligible — no explicit `vscode_shadow_install()` call needed —
    /// and a real divergence (`EditEngine` splits an empty `{}` pair across
    /// three lines on `<CR>`; vimcode's own VS Code mode breaks the line
    /// once) produces exactly one log entry with the documented fields.
    #[test]
    fn stub_difference_logs_exactly_one_entry() {
        let dir =
            std::env::temp_dir().join(format!("vimcode-vscode-shadow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("differences.jsonl");

        let mut engine = test_engine("{}");
        engine.settings.vscode_engine = crate::core::settings::VscodeEngineKind::Shadow;
        engine.vscode_shadow_set_log_path(Some(log.clone()));
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("Return", None, false);
        assert_eq!(engine.buffer().content.to_string(), "{\n}");

        let report = engine.vscode_shadow_report().expect("shadow report");
        assert_eq!(report.compared, 1, "{report:?}");
        assert_eq!(report.differences, 1, "{report:?}");

        let text = std::fs::read_to_string(&log).expect("log written");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "exactly one entry: {text}");
        let entry: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(entry["key"], "Return");
        assert_eq!(entry["before"]["lines"][0], "{}");
        assert_eq!(entry["builtin_after"]["lines"][0], "{");
        assert_eq!(entry["builtin_after"]["lines"][1], "}");
        assert_eq!(entry["edit_after"]["lines"][0], "{");
        assert_eq!(engine.vscode_shadow_entries().len(), 1);

        // Running another, unrelated key afterwards still compares cleanly —
        // the difference above didn't leave the shadow engine's own
        // internal state (reset in `VscodeShadow::record_difference`)
        // pointed at a divergence that would re-log on every further key.
        engine.handle_key("Right", None, false);
        let report = engine.vscode_shadow_report().unwrap();
        assert_eq!(report.differences, 1, "{report:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Switching `vscode_engine` from `"shadow"` back to `"builtin"` must
    /// stop comparisons and logging immediately, even though the
    /// `VscodeShadow` the first key lazily installed is still sitting in
    /// `engine.vscode_shadow` (it is only dropped, not reinstalled, on a
    /// setting change) — the bug this regression test pins down.
    #[test]
    fn switching_back_to_builtin_stops_shadow_logging() {
        let dir =
            std::env::temp_dir().join(format!("vimcode-vscode-shadow-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("differences.jsonl");

        let mut engine = test_engine("{}\n{}");
        engine.settings.vscode_engine = crate::core::settings::VscodeEngineKind::Shadow;
        engine.vscode_shadow_set_log_path(Some(log.clone()));
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("Return", None, false);

        let report = engine.vscode_shadow_report().expect("shadow report");
        assert_eq!(report.compared, 1, "{report:?}");
        assert_eq!(report.differences, 1, "{report:?}");
        assert_eq!(engine.vscode_shadow_entries().len(), 1);

        engine.execute_command("set vscode_engine=builtin");
        assert_eq!(
            engine.settings.vscode_engine,
            crate::core::settings::VscodeEngineKind::Builtin
        );

        // The untouched second `{}` pair, now on line 2 after the first
        // `Return` split line 0 in two — pressing `Return` inside it would
        // diverge exactly the same way the first key did, if this key were
        // still being compared at all.
        assert_eq!(engine.buffer().content.to_string(), "{\n}\n{}");
        engine.view_mut().cursor = crate::core::Cursor { line: 2, col: 1 };
        engine.handle_key("Return", None, false);

        let report = engine.vscode_shadow_report().expect("shadow report");
        assert_eq!(report.compared, 1, "no new comparison: {report:?}");
        assert_eq!(report.differences, 1, "no new difference: {report:?}");
        assert_eq!(
            engine.vscode_shadow_entries().len(),
            1,
            "no new entry in memory"
        );

        let text = std::fs::read_to_string(&log).expect("log written");
        assert_eq!(text.lines().count(), 1, "no new entry logged: {text}");

        engine.execute_command("VscodeShadowReport");
        assert!(engine.message.contains("off"), "{}", engine.message);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vscode_shadow_report_summarises_counts_by_key() {
        let mut engine = test_engine("{}");
        engine.vscode_shadow_install();
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("Return", None, false);
        engine.execute_command("VscodeShadowReport");
        let msg = engine.message.clone();
        assert!(
            msg.contains("1 compared, 1 differences"),
            "report message: {msg}"
        );
        assert!(
            msg.lines()
                .any(|l| l.split_whitespace().collect::<Vec<_>>() == ["Return", "1", "1", "0"]),
            "per-key row for `Return`: {msg}"
        );
    }
}
