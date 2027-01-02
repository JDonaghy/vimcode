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

use super::engine::{Engine, EngineAction};
use super::mode::Mode;
use super::vim_bridge::RopeTextBuffer;

/// Builds the [`quadraui_edit::HostContext`] this engine's grammar reads
/// from `engine.settings` — the same direct, field-for-field mapping
/// [`crate::core::vim_bridge::host_context`] uses for `quadraui_vim`.
/// `language_id`/`comment_overrides`/`enter_rule`/`undo_stop_pause` stay at
/// `Default`'s empty values: VS Code mode's own `Ctrl+/` reads vimcode's
/// tree-sitter-backed `toggle_comment` rather than a per-language table,
/// there is no host-specific `Enter` rule yet (the built-in bracket rule
/// covers what vimcode itself does today), and vimcode has no setting for a
/// typing-pause undo stop — any difference those leave unaccounted for
/// shows up as a recorded difference in shadow mode instead. `platform`
/// also stays `Default` (`WindowsLinux`) on every OS: the macOS GUI backend
/// already remaps `Cmd` to `Ctrl` and VS Code's Mac-only motions before a
/// key ever reaches `handle_vscode_key` (see that file's own module doc),
/// so this bridge never needs to see a Mac-native chord either.
pub fn host_context(engine: &Engine) -> quadraui_edit::HostContext {
    let mut ctx = quadraui_edit::HostContext::default();
    ctx.viewport_rows = engine.view().viewport_lines;
    ctx.indent_size = engine.effective_shift_width();
    ctx.tab_size = engine.settings.tabstop as usize;
    ctx.insert_spaces = engine.settings.expand_tab;
    let auto_pairs = engine.settings.auto_pairs();
    ctx.auto_closing_brackets = auto_pairs;
    ctx.auto_closing_quotes = auto_pairs;
    ctx.auto_closing_overtype = auto_pairs;
    ctx.auto_closing_delete = auto_pairs;
    ctx.auto_surround = auto_pairs;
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
pub(crate) fn vscode_key(
    key_name: &str,
    unicode: Option<char>,
    ctrl: bool,
) -> Option<(quadraui_text::Key, quadraui_text::Modifiers, String)> {
    use quadraui_text::{Key, Modifiers, NamedKey};
    // `ISO_Left_Tab`: the X11/terminal spelling of Shift+Tab, sent as its own
    // named key rather than `"Tab"` with a `"Shift_"` prefix (see
    // `handle_vscode_key`'s own `"ISO_Left_Tab"` arm) — mapped to this
    // engine's `Tab` with `shift` forced on, matching its `Shift+Tab`/
    // `BackTab` outdent binding.
    let (alt, shift, base) = if key_name == "ISO_Left_Tab" {
        (false, true, "Tab")
    } else if let Some(rest) = key_name.strip_prefix("Alt_Shift_") {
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
    let mods = Modifiers::NONE
        .with_shift(shift)
        .with_ctrl(ctrl)
        .with_alt(alt);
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
    let char_mods = mods.with_shift(mods.shift || (ctrl && c.is_uppercase()));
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
/// Whether a dialog, picker, menu, completion popup or the `Ctrl+K` chord's
/// second key is open — every state both [`vscode_shadow_skip_reason`] and
/// [`vscode_live_skip_reason`] decline to act through regardless of the key,
/// since `handle_vscode_key` itself delegates to one of these overlays'
/// dedicated handler before reaching either engine's own dispatch.
fn vscode_overlay_active(engine: &Engine) -> bool {
    engine.dialog.is_some()
        || engine.context_menu.is_some()
        || engine.tab_switcher_open
        || engine.find_replace_open
        || engine.picker_open
        || engine.breadcrumb_focus
        || engine.completion_idx.is_some()
        || engine.lsp_completion_active
        || engine.vscode_pending_ctrl_k
}

fn vscode_shadow_skip_reason(
    engine: &Engine,
    key_name: &str,
    unicode: Option<char>,
    ctrl: bool,
) -> Option<&'static str> {
    if vscode_overlay_active(engine) {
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

/// Why `key_name` must not reach the live `quadraui_edit::EditEngine`
/// (`settings.vscode_engine = "quadraui"`, [`Engine::vscode_live_key`]) this
/// time — the live-mode analogue of [`vscode_shadow_skip_reason`], but much
/// shorter: most of what that function excludes (every workbench chord,
/// the line-shaping/comment/bracket-jump/expand-selection commands,
/// `Ctrl+Z`/`Ctrl+Y`) is now implemented by `EditEngine` itself and simply
/// comes back [`quadraui_text::KeyOutcome::Unhandled`] through
/// [`Engine::vscode_live_key`]'s own post-dispatch check when it isn't — no
/// skip needed for those. Only the handful of states where letting the key
/// reach `EditEngine` at all would be actively wrong stay here:
///
/// - every overlay state [`vscode_overlay_active`] lists, plus `Ctrl+K`
///   (bare, or with `Shift`/`Alt` also held — the `base_key` stripping
///   below catches those too, harmlessly, since none of them are bindings
///   of their own): this engine would set its *own* internal pending-chord
///   bit instead of vimcode's `vscode_pending_ctrl_k`, which
///   `handle_vscode_key`'s own `Ctrl+K` dispatch (reached only on the
///   *next* key, after this function's insertion point) reads — two
///   independent pending-chord bits would desync instantly. Skipping the
///   first key this way also means this engine's own `pending_ctrl_k`
///   never turns on through this path, so its second-key continuation
///   branch can never fire either.
/// - `Mode::Command` — `handle_vscode_key` itself already returns before
///   reaching this function's call site whenever that's true, but this
///   function is also a standalone test seam, so it checks independently.
/// - a user keymap (`:nnoremap`) — already matched and returned above the
///   undo-grouping block `handle_vscode_key` inserts live dispatch after.
/// - multi-cursor (`extra_cursors`) — vimcode's own model, with no mapping
///   onto `quadraui_text::Selections` this first integration builds (see
///   this module's own top doc); a multi-cursor key falls through to
///   `builtin`'s own match arms unchanged, same as every other skip here.
///   This covers a key that only *acts* on an already-existing multi-cursor
///   (checked above); a key that *creates* one — `EditEngine`'s own
///   `Ctrl+D`/`Ctrl+Shift+L` (add next occurrence / select all
///   occurrences) and `Ctrl+Alt+Up`/`Down` (add cursor above/below) — is
///   skipped below instead, by name, since `extra_cursors` is still empty
///   at the time this function runs for it.
/// - clipboard (`Ctrl+C`/`Ctrl+X`/`Ctrl+V`): `EditEngine` answers these
///   with `Effect::ClipboardGet`/`Effect::ClipboardSet` for the host to
///   carry out out-of-band; wiring that handshake is later work, so these
///   stay on `builtin`'s own, already-host-wired `vscode_copy`/
///   `vscode_cut`/`vscode_paste` instead of silently dropping a cut
///   selection's text.
/// - `Ctrl+G` (go to line): `EditEngine` answers this with
///   `Effect::HostCommand(CommandId::GO_TO_LINE, ..)` rather than editing
///   anything, but nothing in [`Engine::vscode_live_key`] turns that effect
///   into `builtin`'s own `vscode_goto_line` (which opens the real
///   `Mode::Command` prompt) — skipped here so `builtin`'s own `"g"` arm
///   still runs.
/// - `Ctrl+D`/`Ctrl+Shift+L` (add next occurrence / select all
///   occurrences) and `Ctrl+Alt+Up`/`Down` (add cursor above/below):
///   `EditEngine` implements all four itself, by growing `sel` to more
///   than one selection — but [`Engine::vscode_live_key`] only ever writes
///   `sel.primary()` back onto the view cursor/anchor, so the rest would
///   simply vanish instead of landing in `view.extra_cursors` the way
///   `builtin`'s own `vscode_ctrl_d`/`vscode_select_all_occurrences`/
///   `vscode_add_cursor_above`/`_below` do.
/// - `Ctrl+Enter`/`Ctrl+Shift+Enter` (insert line below/above): `EditEngine`
///   leaves the cursor on the new blank line; `builtin`'s own
///   `vscode_insert_line_below`/`_above` (`src/core/engine/vscode.rs`)
///   leaves it on the original line instead — a genuine, untracked
///   behaviour difference (not a representability gap like the above),
///   skipped here until it is settled against VS Code's own convention
///   and one side is made to match the other.
/// - `Ctrl+A` (select all): the same `line_count()` trailing-newline
///   convention gap [`vscode_shadow_skip_reason`] already calls out for
///   `Ctrl+End`/`Ctrl+A` (its own `"line_shaping"` reason) — `EditEngine`'s
///   `doc_end()` lands one line short of `builtin`'s own `doc_end()` for a
///   buffer ending in `\n`, so a selection built from it silently drops
///   that trailing newline from the copy/cut text. `Ctrl+End` reaches
///   `EditEngine` too (it is a plain motion, not a chord), but with no
///   selection built from it there is nothing to drop — only the
///   selection-building `Ctrl+A` needs the skip.
fn vscode_live_skip_reason(engine: &Engine, key_name: &str, ctrl: bool) -> Option<&'static str> {
    if vscode_overlay_active(engine) {
        return Some("overlay");
    }
    if engine.mode == Mode::Command {
        return Some("command_mode");
    }
    if !engine.user_keymaps.is_empty() {
        return Some("mapping");
    }
    if !engine.view().extra_cursors.is_empty() {
        return Some("multicursor");
    }
    let base_key = key_name
        .strip_prefix("Shift_")
        .or_else(|| key_name.strip_prefix("Alt_Shift_"))
        .or_else(|| key_name.strip_prefix("Alt_"))
        .unwrap_or(key_name);
    if ctrl && matches!(base_key, "k" | "c" | "x" | "v") {
        return Some("clipboard_or_chord");
    }
    if ctrl && matches!(key_name, "g" | "d" | "L" | "a") {
        return Some("workbench_or_multicursor_create");
    }
    if ctrl && matches!(key_name, "Alt_Up" | "Alt_Down") {
        return Some("multicursor_create");
    }
    if ctrl && base_key == "Return" {
        return Some("line_insert_cursor_convention");
    }
    None
}

impl Engine {
    /// `settings.vscode_engine = "quadraui"`'s entry point — called from
    /// `handle_vscode_key` (`src/core/engine/vscode.rs`) right after its
    /// own `try_user_keymap` check and undo-grouping setup. Translates
    /// `key_name`/`unicode`/`ctrl` the same way
    /// [`Engine::vscode_shadow_before_key`] does, runs it through the
    /// persistent `self.vscode_live` [`quadraui_edit::EditEngine`] against
    /// the *live* buffer via [`super::vim_bridge::EngineTextBuffer`] (the
    /// same wrapper `crate::core::vim_bridge::feed_key` already uses to
    /// drive `quadraui_vim::VimEngine` against a real `Engine`), and writes
    /// the resulting primary selection back onto the view cursor /
    /// `visual_anchor`.
    ///
    /// Returns `None` — meaning the caller must fall through to its own
    /// `builtin` match arms for this key, exactly as `settings.vscode_engine
    /// = "builtin"` itself would — for every state [`vscode_live_skip_reason`]
    /// lists, a key this engine's grammar has no spelling for at all
    /// ([`vscode_key`] returning `None`), and a key whose
    /// [`quadraui_edit::EditEngine::last_key_outcome`] comes back anything
    /// other than [`quadraui_text::KeyOutcome::Consumed`] (every workbench
    /// chord, completion, the viewport, …) — the engine makes no edit at
    /// all for a key it doesn't consume (every effect-or-nothing-returning
    /// arm in its own dispatch returns before touching the buffer or
    /// selection), so there is nothing to undo before falling through.
    ///
    /// `*changed` is set only for a key that actually wrote to the buffer
    /// (an insert, delete, undo or redo) — never for a `Consumed` motion
    /// like a plain or Shift+arrow, matching `builtin`'s own match arms,
    /// which likewise never set `changed` for those.
    pub(crate) fn vscode_live_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        changed: &mut bool,
    ) -> Option<EngineAction> {
        if vscode_live_skip_reason(self, key_name, ctrl).is_some() {
            return None;
        }
        let (key, mods, _label) = vscode_key(key_name, unicode, ctrl)?;

        let cursor = *self.cursor();
        let anchor = self.visual_anchor.unwrap_or(cursor);
        let ctx = host_context(self);
        let mut sel = Selections::single(Selection::new(to_qpos(anchor), to_qpos(cursor)));

        let mut live = std::mem::replace(&mut self.vscode_live, quadraui_edit::EditEngine::new());
        let (effects, wrote) = {
            let mut buf = super::vim_bridge::EngineTextBuffer::new(self);
            let effects = live.handle_key(key, mods, &mut buf, &mut sel, &ctx);
            (effects, buf.wrote())
        };
        let outcome = live.last_key_outcome();
        self.vscode_live = live;

        if !matches!(outcome, quadraui_text::KeyOutcome::Consumed) {
            return None;
        }

        // `Ctrl+Z`/`Ctrl+Y`: the engine keeps no undo history of its own —
        // every call above returned before touching `sel`, so it is still
        // exactly the pre-key cursor/anchor and must not be written back.
        for effect in &effects {
            match effect {
                quadraui_text::Effect::Undo { count } => {
                    self.vscode_clear_selection();
                    for _ in 0..*count {
                        self.undo();
                    }
                    self.refresh_md_previews();
                    *changed = true;
                    return Some(EngineAction::None);
                }
                quadraui_text::Effect::Redo { count } => {
                    self.vscode_clear_selection();
                    for _ in 0..*count {
                        self.redo();
                    }
                    self.refresh_md_previews();
                    *changed = true;
                    return Some(EngineAction::None);
                }
                _ => {}
            }
        }

        for effect in &effects {
            if let quadraui_text::Effect::Message(msg) = effect {
                self.message = msg.clone();
            }
            // `UndoGroupBegin`/`UndoGroupEnd`: no-op — `handle_vscode_key`'s
            // own grouping (run just before this call, in
            // `src/core/engine/vscode.rs`) already owns vimcode's undo
            // tree; this engine's burst tracking is purely internal
            // bookkeeping on top of that. `ModeChanged`/`Jump`/
            // `JumpLinewise`/`ExCommand`/`ClipboardGet`/`ClipboardSet`: no
            // binding this function lets through emits any of these
            // (`vscode_live_skip_reason` keeps clipboard keys off this path
            // entirely). `HostCommand`: the one binding that emits it
            // (`Ctrl+G`'s `GO_TO_LINE`) is skipped too, so `builtin`'s own
            // `"g"` arm opens the real prompt instead of this falling
            // through to here with nothing to act on it.
        }

        let primary = *sel.primary();
        self.view_mut().cursor = super::Cursor {
            line: primary.head.line,
            col: primary.head.col,
        };
        if primary.is_cursor() {
            self.visual_anchor = None;
            // Mirrors `vscode_clear_selection`/`vscode_extend_selection`
            // (`src/core/engine/vscode.rs`): `self.mode` and
            // `visual_anchor` are kept in lockstep everywhere else in VS
            // Code mode, and `get_visual_selection_text`
            // (`src/core/engine/visual.rs`) branches on `self.mode`
            // specifically — leaving it at `Insert` here would make
            // `builtin`'s own `Ctrl+C`/`Ctrl+X` (still dispatched after
            // this call, since clipboard keys are skipped above) see no
            // selection at all despite `visual_anchor` being set.
            self.mode = Mode::Insert;
        } else {
            self.visual_anchor = Some(super::Cursor {
                line: primary.anchor.line,
                col: primary.anchor.col,
            });
            self.visual_end_exclusive = true;
            self.mode = Mode::Visual;
        }
        // Only a real edit (`wrote`) marks the buffer changed — a pure
        // cursor/selection move (arrows, Shift+arrows, Home/End, …) this
        // engine still reports `Consumed` for must leave `changed` false,
        // matching `builtin`'s own match arms, none of which set `changed`
        // for a motion-only key either. `handle_vscode_key`'s `if changed`
        // block right after this call (`src/core/engine/vscode.rs`) is what
        // runs `set_dirty`/`preview_tab_promote`/the LSP-dirty mark/
        // `run_search` on that flag, so getting this wrong here marks the
        // buffer modified, promotes a preview tab and sends a spurious LSP
        // `didChange` on every arrow key.
        if wrote {
            *changed = true;
            // Mirrors `builtin`'s own typed-char and `BackSpace` arms
            // (`src/core/engine/vscode.rs`), which both re-run completion
            // after an edit so the popup tracks the new prefix instead of
            // never opening (insert) or going stale (delete).
            self.trigger_completion(false);
        }
        Some(EngineAction::None)
    }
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
        engine.execute_command("set vscode_engine=quadraui");
        assert_eq!(
            engine.settings.vscode_engine,
            crate::core::settings::VscodeEngineKind::Quadraui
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

    // ── `vscode_engine = "quadraui"`: the live engine actually edits ────

    fn live_engine(text: &str) -> Engine {
        let mut e = test_engine(text);
        e.settings.vscode_engine = crate::core::settings::VscodeEngineKind::Quadraui;
        e
    }

    #[test]
    fn live_engine_types_a_character() {
        let mut engine = live_engine("ab");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("X", Some('X'), false);
        assert_eq!(engine.buffer().content.to_string(), "aXb");
        assert_eq!(
            engine.view().cursor,
            crate::core::Cursor { line: 0, col: 2 }
        );
    }

    /// The headline behaviour a real `EditEngine` buys over `builtin`:
    /// `Enter` inside an empty `{}` pair splits it across three lines with
    /// the inner line indented, VS Code's own `IndentAction::IndentOutdent`
    /// — exactly the divergence `shadow_records_a_real_difference` (above)
    /// only *logs* under `vscode_engine = "shadow"`. `builtin` itself still
    /// only ever breaks the line once, leaving `}` at column 0 (see that
    /// test) — `render_content_paints_vscode_shadow_report_via_shell_app`
    /// (`src/tui_main/app_on_tui_tests.rs`) pins that `builtin` behaviour
    /// down so a future change to this file can't silently start splitting
    /// brace pairs there too.
    #[test]
    fn live_engine_splits_empty_brace_pair_on_enter() {
        let mut engine = live_engine("{}");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("Return", None, false);
        assert_eq!(engine.buffer().content.to_string(), "{\n    \n}");
        assert_eq!(
            engine.view().cursor,
            crate::core::Cursor { line: 1, col: 4 }
        );
    }

    /// A pure cursor motion (`EditEngine` reports `Consumed` for it, but
    /// never writes through `EngineTextBuffer`) must not mark the buffer
    /// dirty, promote a preview tab or queue an LSP `didChange` — exactly
    /// what `builtin`'s own match arms do for the same keys. Regression
    /// test for the bug where `vscode_live_key` set `*changed = true`
    /// unconditionally on every `Consumed` outcome.
    #[test]
    fn live_engine_arrow_key_leaves_the_buffer_clean() {
        let mut engine = live_engine("hello\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.set_dirty(false);
        engine.handle_key("Right", None, false);
        assert_eq!(
            engine.view().cursor,
            crate::core::Cursor { line: 0, col: 2 }
        );
        assert!(
            !engine.active_buffer_state().dirty,
            "an arrow key must not dirty the buffer"
        );
    }

    /// Same as above for Shift+Right (keyboard selection extension): a
    /// selection-only change is not a buffer edit either.
    #[test]
    fn live_engine_shift_arrow_extends_selection_without_dirtying() {
        let mut engine = live_engine("hello\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 0 };
        engine.set_dirty(false);
        engine.handle_key("Shift_Right", None, false);
        assert_eq!(
            engine.visual_anchor,
            Some(crate::core::Cursor { line: 0, col: 0 })
        );
        assert!(
            !engine.active_buffer_state().dirty,
            "Shift+Right must not dirty the buffer"
        );
    }

    /// `Ctrl+D`/`Ctrl+Alt+Up`/`Down` create more than one selection inside
    /// `EditEngine` itself, but [`Engine::vscode_live_key`] only ever
    /// writes the primary selection back onto vimcode's own
    /// `view.extra_cursors` model — so these must be skipped outright and
    /// fall through to `builtin`'s own multi-cursor implementation instead
    /// of silently losing every selection past the first.
    #[test]
    fn live_engine_ctrl_d_falls_through_to_builtins_multicursor() {
        let mut engine = live_engine("hello world hello\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("d", Some('d'), true);
        assert!(engine.visual_anchor.is_some());
        assert_eq!(engine.mode, Mode::Visual);
        assert_eq!(engine.cursor().col, 4);
    }

    #[test]
    fn live_engine_ctrl_alt_down_falls_through_to_builtins_multicursor() {
        let mut engine = live_engine("aaa\nbbb\nccc\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("Alt_Down", None, true);
        assert_eq!(engine.view().extra_cursors.len(), 1);
        assert_eq!(
            engine.view().extra_cursors[0],
            crate::core::Cursor { line: 1, col: 1 }
        );
    }

    /// `Ctrl+G` (go to line): `EditEngine` answers with
    /// `Effect::HostCommand(GO_TO_LINE, ..)` rather than opening anything —
    /// `vscode_live_key` has nothing to turn that into, so this key must
    /// fall through to `builtin`'s own `vscode_goto_line`, which opens the
    /// real `Mode::Command` prompt.
    #[test]
    fn live_engine_ctrl_g_falls_through_to_builtins_goto_line() {
        let mut engine = live_engine("aaa\nbbb\nccc\n");
        engine.handle_key("g", Some('g'), true);
        assert_eq!(engine.mode, Mode::Command);
    }

    /// A live-handled selection (`Shift+Right`, extending through
    /// `EditEngine`) must leave `self.mode` in lockstep with
    /// `visual_anchor`, exactly like `builtin`'s own
    /// `vscode_extend_selection`/`vscode_clear_selection`/`vscode_select_all`
    /// — `get_visual_selection_text` (`src/core/engine/visual.rs`)
    /// branches on `self.mode`, so leaving it at `Insert` here would make a
    /// following `Ctrl+C` (still `builtin`'s own, since clipboard keys are
    /// skipped) see no selection at all and copy nothing.
    #[test]
    fn live_engine_shift_right_then_ctrl_c_copies_the_selection() {
        let mut engine = live_engine("hello world\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 0 };
        for _ in 0..5 {
            engine.handle_key("Shift_Right", None, false);
        }
        assert_eq!(engine.mode, Mode::Visual);
        engine.handle_key("c", Some('c'), true);
        let (text, _) = engine
            .get_register_content('+')
            .expect("Ctrl+C must populate the clipboard register");
        assert_eq!(text, "hello");
    }

    /// `Ctrl+V` (paste) is skipped by [`vscode_live_skip_reason`]
    /// (`Effect::ClipboardGet` needs a host round-trip this bridge doesn't
    /// wire up yet) and must still reach `builtin`'s own, already-wired
    /// `vscode_paste` under `vscode_engine = "quadraui"`.
    #[test]
    fn live_engine_ctrl_v_still_pastes_through_builtin() {
        let mut engine = live_engine("hello\n");
        engine.set_register_typed('+', "X".to_string(), crate::RegType::Charwise);
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 5 };
        engine.handle_key("v", Some('v'), true);
        assert_eq!(engine.buffer().content.to_string(), "helloX\n");
    }

    /// A typed character that `EditEngine` itself edits the buffer with
    /// must still re-trigger the completion popup, exactly like
    /// `builtin`'s own typed-char arm (`src/core/engine/vscode.rs`) does —
    /// otherwise the popup never opens while typing under
    /// `vscode_engine = "quadraui"`.
    #[test]
    fn live_engine_typed_char_triggers_completion() {
        let mut engine = live_engine("hel\nhello\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 3 };
        engine.handle_key("l", Some('l'), false);
        assert_eq!(engine.buffer().content.to_string(), "hell\nhello\n");
        assert!(
            engine
                .completion_candidates
                .iter()
                .any(|c| c.insert_text == "hello"),
            "typing should have re-triggered completion with `hello` as a candidate: {:?}",
            engine.completion_candidates
        );
    }

    /// Deleting text through `EditEngine` (`BackSpace`) must re-trigger
    /// completion the same way, matching `builtin`'s own `BackSpace` arm.
    #[test]
    fn live_engine_backspace_triggers_completion() {
        let mut engine = live_engine("hellx\nhello\n");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 5 };
        engine.handle_key("BackSpace", None, false);
        assert_eq!(engine.buffer().content.to_string(), "hell\nhello\n");
        assert!(
            engine
                .completion_candidates
                .iter()
                .any(|c| c.insert_text == "hello"),
            "backspacing should have re-triggered completion: {:?}",
            engine.completion_candidates
        );
    }

    /// A live edit still lands through `Engine::insert_with_undo`, so
    /// `builtin`'s own undo tree (not some separate history the shared
    /// engine would have to keep itself — it keeps none, see this module's
    /// own top doc) reverts it.
    #[test]
    fn live_engine_ctrl_z_undoes_a_live_edit() {
        let mut engine = live_engine("ab");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 1 };
        engine.handle_key("X", Some('X'), false);
        assert_eq!(engine.buffer().content.to_string(), "aXb");
        engine.handle_key("z", Some('z'), true);
        assert_eq!(engine.buffer().content.to_string(), "ab");
    }

    /// `Tab` reads `HostContext::indent_size`/`insert_spaces` from
    /// `Engine::effective_shift_width`/`settings.expand_tab` (via
    /// `host_context`) — VS Code's `editor.indentSize`, distinct from
    /// `editor.tabSize` (`settings.tabstop`, `HostContext::tab_size`) that
    /// `builtin`'s own `Tab` arm uses instead; the two only happen to
    /// agree when a user sets `shiftwidth`/`tabstop` to the same value.
    #[test]
    fn live_engine_tab_inserts_spaces_per_settings() {
        let mut engine = live_engine("");
        engine.settings.expand_tab = true;
        engine.settings.shift_width = 2;
        engine.handle_key("Tab", None, false);
        assert_eq!(engine.buffer().content.to_string(), "  ");
        assert_eq!(
            engine.view().cursor,
            crate::core::Cursor { line: 0, col: 2 }
        );
    }

    /// Multi-cursor state (vimcode's own `extra_cursors`, with no mapping
    /// onto `quadraui_text::Selections` this integration builds — see
    /// [`vscode_live_skip_reason`]) falls all the way through to
    /// `builtin`'s own multi-cursor `BackSpace` arm, unchanged, even with
    /// `vscode_engine = "quadraui"` set.
    #[test]
    fn live_engine_falls_through_to_builtin_for_multicursor() {
        let mut engine = live_engine("hello\nhello");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 5 };
        engine
            .view_mut()
            .extra_cursors
            .push(crate::core::Cursor { line: 1, col: 5 });
        engine.handle_key("BackSpace", None, false);
        assert_eq!(engine.buffer().content.to_string(), "hell\nhell");
    }

    /// `Ctrl+C`/`Ctrl+X`/`Ctrl+V` stay on `builtin`'s own, already-wired
    /// clipboard implementation — `vscode_live_key` declines them outright
    /// ([`vscode_live_skip_reason`]) rather than dropping
    /// `Effect::ClipboardSet`'s text on the floor.
    #[test]
    fn live_engine_skips_clipboard_keys() {
        let engine = live_engine("hello");
        assert_eq!(
            vscode_live_skip_reason(&engine, "c", true),
            Some("clipboard_or_chord")
        );
        assert_eq!(
            vscode_live_skip_reason(&engine, "x", true),
            Some("clipboard_or_chord")
        );
        assert_eq!(
            vscode_live_skip_reason(&engine, "v", true),
            Some("clipboard_or_chord")
        );
    }

    /// `Ctrl+G`/`Ctrl+D`/`Ctrl+Shift+L`/`Ctrl+Alt+Up`/`Down`/`Ctrl+Enter`/
    /// `Ctrl+Shift+Enter`/`Ctrl+A`: see this function's own doc for why
    /// each must stay on `builtin`.
    #[test]
    fn live_engine_skips_workbench_and_multicursor_create_keys() {
        let engine = live_engine("hello");
        for (key_name, ctrl) in [
            ("g", true),
            ("d", true),
            ("L", true),
            ("Alt_Up", true),
            ("Alt_Down", true),
            ("Return", true),
            ("Shift_Return", true),
            ("a", true),
        ] {
            assert!(
                vscode_live_skip_reason(&engine, key_name, ctrl).is_some(),
                "{key_name:?} (ctrl={ctrl}) should be skipped"
            );
        }
    }

    /// A bare `Ctrl+K` must never reach `EditEngine`: it would set that
    /// engine's own internal chord bit with no way for `handle_vscode_key`'s
    /// `vscode_pending_ctrl_k`-gated dispatch to ever see it.
    #[test]
    fn live_engine_skips_ctrl_k_chord_prefix() {
        let engine = live_engine("hello");
        assert_eq!(
            vscode_live_skip_reason(&engine, "k", true),
            Some("clipboard_or_chord")
        );
    }

    /// A key outside this engine's grammar entirely (a workbench chord
    /// like `Ctrl+P`) makes no edit and leaves `builtin`'s own dispatch to
    /// run it — demonstrated here via the F1 command-palette key, which
    /// `vscode_key` has no spelling for at all.
    #[test]
    fn live_engine_falls_through_for_an_unbound_key() {
        let mut engine = live_engine("hello");
        engine.view_mut().cursor = crate::core::Cursor { line: 0, col: 0 };
        engine.handle_key("F1", None, false);
        // `builtin`'s own `"F1"` arm opens the command palette.
        assert!(engine.picker_open);
        assert_eq!(engine.buffer().content.to_string(), "hello");
    }
}
