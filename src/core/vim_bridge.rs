//! Glue letting `quadraui_vim::VimEngine` drive this crate's own [`Engine`]
//! — its rope buffer (through [`Engine::insert_with_undo`]/
//! [`Engine::delete_with_undo`]) and its registers (through
//! `Engine.registers`, serving `+`/`*` from the real clipboard the same way
//! [`Engine::get_register_content`] already does).
//!
//! Test-only reach: nothing in `src/core/` dispatches a real keystroke
//! through this yet (gated `cfg(any(test, feature = "test-support"))`, the
//! same posture as `tui_main::testing`/`gtk::testing`). `tests/common/
//! vim_driver.rs`'s `Quadraui` driver is what actually uses it, to measure
//! how much of the Neovim-recorded corpus (`tests/vim_corpus.rs`) the shared
//! engine already matches before any production call site delegates to it.
//!
//! ## Undo grouping
//!
//! `VimEngine` returns `quadraui_text::Effect::UndoGroupBegin`/`UndoGroupEnd`
//! bracketing an edit, but the edit itself lands on [`EngineTextBuffer`]
//! *during* the same call that produces those effects — by the time a caller
//! sees `UndoGroupBegin` in the returned list, `Engine::insert_with_undo`/
//! `delete_with_undo` have already run. Vimcode's own undo tree only records
//! an edit into whichever group is open *at the time of the edit*
//! ([`crate::core::buffer_manager::BufferState::record_insert`]/
//! `record_delete` are no-ops with no group open), so [`feed_key`] opens a
//! group *before* dispatching every key — reusing the still-open one while a
//! multi-key session (an Insert run, say) is in progress — and closes it
//! only once `UndoGroupEnd` actually comes back, mirroring the one-group-at-
//! a-time nesting `VimEngine`'s own module doc describes.

use std::borrow::Cow;

use quadraui_text::{Edit, EditError, Pos as QPos, RegisterStore, TextBuffer};
use quadraui_vim::{default_autoindent, default_display_width, HostContext};

use super::engine::{Engine, RegType};

/// [`quadraui_text::TextBuffer`] over an [`Engine`]'s rope, so
/// `quadraui_vim::VimEngine` can edit it through the same
/// [`Engine::insert_with_undo`]/[`Engine::delete_with_undo`] path every
/// other edit in this crate goes through (undo tree, mark shifting, dirty
/// tracking).
pub struct EngineTextBuffer<'a> {
    engine: &'a mut Engine,
}

impl<'a> EngineTextBuffer<'a> {
    pub fn new(engine: &'a mut Engine) -> Self {
        Self { engine }
    }

    /// `pos`'s absolute char offset into the rope, or `None` if `pos` names
    /// a line or column past the buffer's current content (one-past-the-end
    /// column on an existing line is valid, matching cursor-placement
    /// convention).
    fn pos_to_char(&self, pos: QPos) -> Option<usize> {
        if pos.line >= self.line_count() {
            return None;
        }
        if pos.col > self.line_len(pos.line) {
            return None;
        }
        Some(self.engine.buffer().line_to_char(pos.line) + pos.col)
    }
}

impl<'a> TextBuffer for EngineTextBuffer<'a> {
    fn line_count(&self) -> usize {
        self.engine.buffer().len_lines()
    }

    fn line(&self, index: usize) -> Option<Cow<'_, str>> {
        if index >= self.line_count() {
            return None;
        }
        let mut text = self.engine.buffer().content.line(index).to_string();
        if text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
        Some(Cow::Owned(text))
    }

    fn apply(&mut self, edit: Edit) -> Result<(), EditError> {
        match edit {
            Edit::Insert { pos, text } => {
                let at = self
                    .pos_to_char(pos)
                    .ok_or(EditError::PosOutOfBounds(pos))?;
                self.engine.insert_with_undo(at, &text);
                Ok(())
            }
            Edit::Delete { range } => {
                let start = self
                    .pos_to_char(range.start)
                    .ok_or(EditError::RangeOutOfBounds(range))?;
                let end = self
                    .pos_to_char(range.end)
                    .ok_or(EditError::RangeOutOfBounds(range))?;
                self.engine.delete_with_undo(start, end);
                Ok(())
            }
            // `Edit` is `#[non_exhaustive]` in `quadraui-text`: a future
            // variant must not silently corrupt the buffer, so it is
            // reported the same way an out-of-bounds position is rather
            // than panicking or being ignored.
            other => Err(EditError::PosOutOfBounds(match other {
                Edit::Insert { pos, .. } => pos,
                _ => QPos::default(),
            })),
        }
    }
}

/// [`quadraui_text::RegisterStore`] over `Engine.registers`, reading/writing
/// `+`/`*` through the same clipboard callbacks
/// [`Engine::get_register_content`]/[`Engine::set_yank_register_typed`] use
/// (taken out of the live `Engine` by the caller — see [`feed_key`] — rather
/// than borrowed from it, since a `VimEngine` call needs this and
/// [`EngineTextBuffer`] mutably at once).
pub struct EngineRegisterStore<'a> {
    pub registers: &'a mut std::collections::HashMap<char, (String, RegType)>,
    pub clipboard_read: &'a Option<Box<dyn Fn() -> Result<String, String>>>,
    // Same shape as `Engine::clipboard_write` itself (`src/core/engine/mod.rs`),
    // which carries the identical `#[allow]` for the identical reason.
    #[allow(clippy::type_complexity)]
    pub clipboard_write: &'a Option<Box<dyn Fn(&str) -> Result<(), String>>>,
}

impl<'a> RegisterStore for EngineRegisterStore<'a> {
    fn get_register(&self, name: char) -> Option<(String, bool)> {
        if matches!(name, '+' | '*') {
            if let Some(read) = self.clipboard_read.as_ref() {
                if let Ok(text) = read() {
                    return Some((text, false));
                }
            }
        }
        self.registers
            .get(&name)
            .map(|(text, ty)| (text.clone(), ty.is_linewise()))
    }

    fn set_register(&mut self, name: char, text: String, linewise: bool) {
        if matches!(name, '+' | '*') {
            if let Some(write) = self.clipboard_write.as_ref() {
                let _ = write(&text);
            }
        }
        self.registers
            .insert(name, (text, RegType::from_linewise(linewise)));
    }

    fn set_register_blockwise(&mut self, name: char, text: String) {
        self.registers.insert(name, (text, RegType::Blockwise));
    }

    fn is_register_blockwise(&self, name: char) -> bool {
        self.registers
            .get(&name)
            .is_some_and(|(_, ty)| matches!(ty, RegType::Blockwise))
    }
}

/// Builds the [`HostContext`] `quadraui_vim::VimEngine`'s grammar reads from
/// `engine.settings` — the direct field-for-field mapping, with no
/// quadraui-side option this crate doesn't already have a setting for.
pub fn host_context(engine: &Engine) -> HostContext {
    let settings = &engine.settings;
    // `HostContext` is `#[non_exhaustive]`, so a downstream crate (this one)
    // can't build it with a struct literal at all, even a full one — start
    // from its `Default` (which is `quadraui_vim`'s own, Neovim-matching
    // set of values) and overwrite the fields this crate has a real
    // setting for.
    let mut ctx = HostContext::default();
    ctx.shiftwidth = settings.shift_width as usize;
    ctx.shiftround = settings.shiftround;
    ctx.tabstop = settings.tabstop as usize;
    ctx.expandtab = settings.expand_tab;
    ctx.iskeyword = settings.iskeyword.clone();
    ctx.whichwrap = settings.whichwrap.clone();
    ctx.startofline = settings.startofline;
    ctx.joinspaces = settings.joinspaces;
    ctx.viewport_rows = engine.view().viewport_lines;
    ctx.display_width = default_display_width;
    ctx.autoindent = Some(default_autoindent);
    ctx.nrformats = settings.nrformats.clone();
    ctx.ignorecase = settings.ignorecase;
    ctx.smartcase = settings.smartcase;
    ctx.wrapscan = settings.wrapscan;
    // `fold_query`/`abbrev_lookup`/`register_lookup` stay at `Default`'s
    // `None`: folding, `:iabbrev`, and a live `Ctrl-R{reg}` register lookup
    // in Insert mode all need a host hook `quadraui_vim` can call back
    // into, which is out of scope for this first, read-only integration —
    // see `tests/corpus/known_deviations/quadraui/` for the fixtures that
    // exercise them.
    ctx
}

/// Drives one key through `vim` against `engine`'s own buffer/registers,
/// keeping `*session_open` in sync with whichever undo group is currently
/// open — see this module's doc comment for why the group must be opened
/// *before* dispatch rather than after.
pub fn feed_key(
    engine: &mut Engine,
    vim: &mut quadraui_vim::VimEngine,
    ctx: &HostContext,
    session_open: &mut bool,
    key: quadraui_text::Key,
    mods: quadraui_text::Modifiers,
) {
    if !*session_open {
        engine.start_undo_group();
    }

    // Registers and the clipboard callbacks are taken out of `engine` for
    // the duration of the call: `EngineTextBuffer` below needs the whole
    // `&mut Engine`, which would otherwise alias `EngineRegisterStore`'s own
    // borrow of `engine.registers` — the same `std::mem::take`-and-restore
    // trick `VimEngine::handle_key_mod` uses for its own default register
    // store.
    let mut registers = std::mem::take(&mut engine.registers);
    let clipboard_read = std::mem::take(&mut engine.clipboard_read);
    let clipboard_write = std::mem::take(&mut engine.clipboard_write);
    let mut reg_store = EngineRegisterStore {
        registers: &mut registers,
        clipboard_read: &clipboard_read,
        clipboard_write: &clipboard_write,
    };

    let effects = {
        let mut buf = EngineTextBuffer::new(engine);
        vim.handle_key_mod_with_registers(&mut buf, ctx, &mut reg_store, key, mods)
    };

    engine.registers = registers;
    engine.clipboard_read = clipboard_read;
    engine.clipboard_write = clipboard_write;

    let mut saw_begin = false;
    let mut saw_end = false;
    for effect in &effects {
        match effect {
            quadraui_text::Effect::UndoGroupBegin => saw_begin = true,
            quadraui_text::Effect::UndoGroupEnd => saw_end = true,
            quadraui_text::Effect::Undo { count } => {
                for _ in 0..*count {
                    engine.undo();
                }
            }
            quadraui_text::Effect::Redo { count } => {
                for _ in 0..*count {
                    engine.redo();
                }
            }
            // `ClipboardGet`/`ClipboardSet`/`Message`/`ModeChanged`/
            // `HostCommand`/`Jump`: not yet wired — `+`/`*` already go
            // through the live clipboard inside `EngineRegisterStore`
            // above, and nothing in this first integration interprets a
            // `:`-command or a message/jump. Corpus fixtures that need one
            // of these land in `tests/corpus/known_deviations/quadraui/`.
            _ => {}
        }
    }
    if saw_end {
        engine.finish_undo_group();
        *session_open = false;
    } else if saw_begin {
        *session_open = true;
    } else if !*session_open {
        // A plain motion (no edit at all) still opened an empty group above
        // — close it now so it can't merge into the *next* keystroke's.
        engine.finish_undo_group();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quadraui_text::{Key, Modifiers, NamedKey, Range as QRange};

    fn test_engine(text: &str) -> Engine {
        crate::core::session::suppress_disk_saves();
        crate::core::session::suppress_disk_loads();
        let mut e = Engine::new();
        e.settings = crate::core::settings::Settings::default();
        e.mode = crate::core::mode::Mode::Normal;
        if !text.is_empty() {
            e.buffer_mut().insert(0, text);
        }
        e
    }

    #[test]
    fn text_buffer_line_has_no_trailing_newline() {
        let mut engine = test_engine("abc\ndef");
        let buf = EngineTextBuffer::new(&mut engine);
        assert_eq!(buf.line(0).as_deref(), Some("abc"));
        assert_eq!(buf.line(1).as_deref(), Some("def"));
        assert_eq!(buf.line(2), None);
    }

    #[test]
    fn text_buffer_apply_insert_goes_through_insert_with_undo() {
        let mut engine = test_engine("ab");
        {
            let mut buf = EngineTextBuffer::new(&mut engine);
            buf.apply(Edit::insert(QPos::new(0, 1), "X")).unwrap();
        }
        assert_eq!(engine.buffer().to_string(), "aXb");
    }

    #[test]
    fn text_buffer_apply_delete_goes_through_delete_with_undo() {
        let mut engine = test_engine("abc");
        {
            let mut buf = EngineTextBuffer::new(&mut engine);
            buf.apply(Edit::delete(QRange::new(QPos::new(0, 0), QPos::new(0, 1))))
                .unwrap();
        }
        assert_eq!(engine.buffer().to_string(), "bc");
    }

    #[test]
    fn text_buffer_apply_rejects_an_out_of_bounds_position() {
        let mut engine = test_engine("ab");
        let mut buf = EngineTextBuffer::new(&mut engine);
        let err = buf.apply(Edit::insert(QPos::new(5, 0), "X")).unwrap_err();
        assert!(matches!(err, EditError::PosOutOfBounds(_)));
    }

    #[test]
    fn register_store_reads_and_writes_a_named_register() {
        let mut registers = std::collections::HashMap::new();
        let clipboard_read: Option<Box<dyn Fn() -> Result<String, String>>> = None;
        let clipboard_write: Option<Box<dyn Fn(&str) -> Result<(), String>>> = None;
        let mut store = EngineRegisterStore {
            registers: &mut registers,
            clipboard_read: &clipboard_read,
            clipboard_write: &clipboard_write,
        };
        assert_eq!(store.get_register('a'), None);
        store.set_register('a', "hi".to_string(), true);
        assert_eq!(store.get_register('a'), Some(("hi".to_string(), true)));
    }

    #[test]
    fn register_store_serves_plus_from_the_clipboard_when_set() {
        let mut registers = std::collections::HashMap::new();
        let clipboard_read: Option<Box<dyn Fn() -> Result<String, String>>> =
            Some(Box::new(|| Ok("from clipboard".to_string())));
        let clipboard_write: Option<Box<dyn Fn(&str) -> Result<(), String>>> = None;
        let store = EngineRegisterStore {
            registers: &mut registers,
            clipboard_read: &clipboard_read,
            clipboard_write: &clipboard_write,
        };
        assert_eq!(
            store.get_register('+'),
            Some(("from clipboard".to_string(), false))
        );
    }

    #[test]
    fn host_context_mirrors_engine_settings() {
        let mut engine = test_engine("");
        engine.settings.shift_width = 2;
        engine.settings.expand_tab = true;
        let ctx = host_context(&engine);
        assert_eq!(ctx.shiftwidth, 2);
        assert!(ctx.expandtab);
    }

    #[test]
    fn feed_key_types_a_character_in_insert_mode_as_one_undo_group() {
        let mut engine = test_engine("");
        let ctx = host_context(&engine);
        let mut vim = quadraui_vim::VimEngine::new();
        let mut session_open = false;
        feed_key(
            &mut engine,
            &mut vim,
            &ctx,
            &mut session_open,
            Key::Char('i'),
            Modifiers::default(),
        );
        assert!(session_open, "entering Insert keeps the undo group open");
        feed_key(
            &mut engine,
            &mut vim,
            &ctx,
            &mut session_open,
            Key::Char('h'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &ctx,
            &mut session_open,
            Key::Char('i'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &ctx,
            &mut session_open,
            Key::Named(NamedKey::Escape),
            Modifiers::default(),
        );
        assert!(!session_open, "Escape closes the undo group");
        assert_eq!(engine.buffer().to_string(), "hi");
        assert!(engine.undo(), "the whole insert session undoes as one step");
        assert_eq!(engine.buffer().to_string(), "");
    }
}
