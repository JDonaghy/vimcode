//! Glue letting `quadraui_edit::EditEngine` run alongside this crate's own
//! VS Code-mode dispatch (`handle_vscode_key`, `src/core/engine/vscode.rs`)
//! on a snapshot of the buffer/selection, recording every difference —
//! never applying the shared engine's own edits. The VS Code-mode sibling
//! of [`crate::core::vim_bridge`]'s Vim shadow mode, but test-only: nothing
//! installs [`VscodeShadow`] except [`Engine::vscode_shadow_install`],
//! which only `tests/vscode_mode.rs` and `tests/vscode_keybinding_parity.rs`
//! call (from their shared `vscode_mode()` test helper), so every existing
//! test in both suites now also drives this comparison, unmodified.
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
    /// `Ok`: the shared engine's own resulting text + primary selection.
    /// `Err`: why comparison must be skipped, discovered only once the
    /// shared engine's own call returned (a host effect it can't act on).
    outcome: Result<(ropey::Rope, Selection), &'static str>,
}

/// Per-key counts, same shape as `vim_bridge::ShadowKeyCounts`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VscodeShadowKeyCounts {
    pub compared: usize,
    pub differences: usize,
    pub skipped: usize,
}

/// What a test reads back after driving keys through a
/// [`VscodeShadow`]-installed [`Engine`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VscodeShadowReport {
    pub compared: usize,
    pub differences: usize,
    pub skipped: usize,
    pub by_key: std::collections::BTreeMap<String, VscodeShadowKeyCounts>,
    pub skip_reasons: std::collections::BTreeMap<String, usize>,
    /// One human-readable line per recorded difference, in order.
    pub diffs: Vec<String>,
}

/// Shadow-mode state owned by an [`Engine`] once a test installs it via
/// [`Engine::vscode_shadow_install`].
pub struct VscodeShadow {
    engine: quadraui_edit::EditEngine,
    report: VscodeShadowReport,
    inflight: Option<Inflight>,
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
    /// Installs a fresh [`VscodeShadow`] — the only way one is ever
    /// created; called only by `tests/vscode_mode.rs`'s and
    /// `tests/vscode_keybinding_parity.rs`'s shared `vscode_mode()` test
    /// helper, never by production code.
    pub fn vscode_shadow_install(&mut self) {
        self.vscode_shadow = Some(Box::new(VscodeShadow {
            engine: quadraui_edit::EditEngine::new(),
            report: VscodeShadowReport::default(),
            inflight: None,
        }));
    }

    /// Shadow-mode counters, `None` before [`Engine::vscode_shadow_install`].
    pub fn vscode_shadow_report(&self) -> Option<VscodeShadowReport> {
        self.vscode_shadow.as_ref().map(|s| s.report.clone())
    }

    /// Shadow-mode hook run before [`Engine::handle_key`] dispatches a key,
    /// gated by the caller on `self.vscode_shadow.is_some()`. Returns
    /// whether [`Engine::vscode_shadow_after_key`] must run after it.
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
            None => return false,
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
        let mut selections = Selections::single(Selection::new(to_qpos(anchor), to_qpos(cursor)));
        let ctx = host_context(self);
        let mut buf = RopeTextBuffer::new((*self.buffer().content).clone());
        let effects = shadow
            .engine
            .handle_key(key, mods, &mut buf, &mut selections, &ctx);
        let outcome = if effects.iter().all(effect_is_comparable) {
            Ok((buf_into_rope(buf), *selections.primary()))
        } else {
            Err("host_effect")
        };
        shadow.inflight = Some(Inflight { label, outcome });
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
        shadow.report.differences += 1;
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
}
