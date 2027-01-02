//! Glue letting `quadraui_vim::VimEngine` drive this crate's own [`Engine`]
//! — its rope buffer (through [`Engine::insert_with_undo`]/
//! [`Engine::delete_with_undo`]) and its registers (through
//! `Engine.registers`, serving `+`/`*` from the real clipboard the same way
//! [`Engine::get_register_content`] already does).
//!
//! Two consumers: `tests/common/vim_driver.rs`'s `Quadraui` driver, which
//! drives a live `Engine` through [`feed_key`] to measure how much of the
//! Neovim-recorded corpus (`tests/vim_corpus.rs`) the shared engine already
//! matches; and `settings.vim_engine = "shadow"` (the bottom half of this
//! file), which runs the shared engine on a snapshot beside the built-in
//! one and records where they differ, never applying its effects.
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
use quadraui_vim::{default_display_width, HostContext, HostHooks};

use super::engine::{Engine, RegType};

/// [`quadraui_text::TextBuffer`] over an [`Engine`]'s rope, so
/// `quadraui_vim::VimEngine` can edit it through the same
/// [`Engine::insert_with_undo`]/[`Engine::delete_with_undo`] path every
/// other edit in this crate goes through (undo tree, mark shifting, dirty
/// tracking).
pub struct EngineTextBuffer<'a> {
    engine: &'a mut Engine,
    /// Set the first time [`Self::apply`] actually inserts or deletes text —
    /// never for a call that only reads the buffer. [`Engine::vscode_live_key`]
    /// reads this after a key to tell a real edit (VS Code's "changed",
    /// which should mark the buffer dirty and re-trigger completion) apart
    /// from a pure cursor/selection move an engine consumed but never wrote
    /// through, since `quadraui_text::Effect` carries no "I edited" variant
    /// of its own to check instead (see its `KeyOutcome::Consumed` doc).
    wrote: bool,
}

impl<'a> EngineTextBuffer<'a> {
    pub fn new(engine: &'a mut Engine) -> Self {
        Self {
            engine,
            wrote: false,
        }
    }

    /// Whether [`Self::apply`] actually inserted or deleted text since this
    /// buffer was built.
    pub fn wrote(&self) -> bool {
        self.wrote
    }

    /// `pos`'s absolute char offset into the rope, or `None` if `pos` names
    /// a line or column past the buffer's current content (one-past-the-end
    /// column on an existing line is valid, matching cursor-placement
    /// convention).
    ///
    /// The start of the line after a final newline is valid too. The buffer
    /// does not count that line ([`crate::core::buffer::Buffer::len_lines`]),
    /// but it is where the shared engine types after inserting a newline at
    /// the end of the last line (`o`, `A<CR>`), or after emptying the last
    /// line (a completion replacing the word that was all of it).
    fn pos_to_char(&self, pos: QPos) -> Option<usize> {
        let content = &self.engine.buffer().content;
        if pos.line == self.line_count()
            && pos.col == 0
            && content.len_chars() > 0
            && content.char(content.len_chars() - 1) == '\n'
        {
            return Some(content.len_chars());
        }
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
                self.wrote = true;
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
                self.wrote = true;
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

/// The [`HostHooks`] [`host_context`] installs: vimcode's own folds,
/// auto-indent, abbreviations and `Ctrl-N`/`Ctrl-P` word completion,
/// captured from the [`Engine`] when the context is built. [`feed_key`] and
/// the shadow engine build a fresh context for every key, so a fold `zc`
/// closes or an `:iabbrev` defines is seen by the very next key.
#[derive(Debug)]
struct VimcodeHooks {
    /// The active window's closed folds, queried through
    /// [`View::enclosing_closed_fold`](crate::core::view::View::enclosing_closed_fold).
    folds: crate::core::view::View,
    indent: super::engine::NewlineIndentRules,
    /// Insert-mode abbreviations (`:iabbrev`/`:abbreviate`): `lhs` → `rhs`.
    abbrevs: Vec<(String, String)>,
    /// `'iskeyword'` for the ASCII range; any other character is a keyword
    /// character when it is alphanumeric.
    ascii_keyword: [bool; 128],
    /// The completion popup state this key starts from, and what it leaves.
    completion: std::cell::RefCell<CompletionState>,
}

/// The slice of the engine's completion popup (`completion_candidates`,
/// `completion_idx`, `completion_start_col`) the completion hook reads and
/// updates. `ran` records whether the hook was called during the key, so
/// [`feed_key`] knows to keep the popup open.
#[derive(Debug, Default, Clone)]
struct CompletionState {
    candidates: Vec<String>,
    idx: Option<usize>,
    start_col: usize,
    ran: bool,
}

impl VimcodeHooks {
    fn new(engine: &Engine) -> Self {
        let mut folds = crate::core::view::View::new();
        folds.folds = engine.view().folds.clone();
        let mut ascii_keyword = [false; 128];
        for (i, slot) in ascii_keyword.iter_mut().enumerate() {
            *slot = engine.settings.is_keyword_char(i as u8 as char);
        }
        let abbrevs = engine
            .user_abbrevs
            .iter()
            .filter(|a| matches!(a.mode.as_str(), "i" | "a"))
            .map(|a| (a.lhs.clone(), a.rhs.clone()))
            .collect();
        let completion = CompletionState {
            candidates: engine
                .completion_candidates
                .iter()
                .map(|c| c.insert_text.clone())
                .collect(),
            idx: engine.completion_idx,
            start_col: engine.completion_start_col,
            ran: false,
        };
        Self {
            folds,
            indent: engine.newline_indent_rules(),
            abbrevs,
            ascii_keyword,
            completion: std::cell::RefCell::new(completion),
        }
    }

    fn is_word_char(&self, c: char) -> bool {
        match self.ascii_keyword.get(c as usize) {
            Some(&kw) => kw,
            None => c.is_alphanumeric(),
        }
    }
}

impl HostHooks for VimcodeHooks {
    /// The outermost closed fold containing `pos`. An open fold is not
    /// reported: the engine treats any range it gets back as one line.
    fn fold_query(&self, pos: QPos) -> Option<quadraui_text::Range> {
        let fold = self.folds.enclosing_closed_fold(pos.line)?;
        Some(quadraui_text::Range::new(
            QPos::new(fold.start, 0),
            QPos::new(fold.end, 0),
        ))
    }

    fn autoindent(&self, line: &str) -> Option<String> {
        Some(self.indent.indent_after(line))
    }

    fn abbrev_lookup(&self, word: &str) -> Option<String> {
        self.abbrevs
            .iter()
            .find(|(lhs, _)| lhs == word)
            .map(|(_, rhs)| rhs.clone())
    }

    /// `Ctrl-N`/`Ctrl-P`: the first (last) keyword in the buffer extending
    /// the word before the cursor, or the next (previous) one when the popup
    /// is already open — the same candidates and order as the built-in
    /// engine's own `Ctrl-N`/`Ctrl-P`. Any other trigger (`Ctrl-X{sub}`) is
    /// declined.
    fn completion_trigger(
        &self,
        buf: &mut dyn TextBuffer,
        pos: QPos,
        trigger: &str,
    ) -> Option<QPos> {
        let next = match trigger {
            "completion.next" => true,
            "completion.prev" => false,
            _ => return None,
        };
        let mut state = self.completion.borrow_mut();
        state.ran = true;
        let line: Vec<char> = buf.line(pos.line)?.chars().collect();
        let col = pos.col.min(line.len());
        let idx = match state.idx {
            Some(cur) if !state.candidates.is_empty() => {
                let len = state.candidates.len();
                if next {
                    (cur + 1) % len
                } else {
                    (cur + len - 1) % len
                }
            }
            _ => {
                let mut start = col;
                while start > 0 && self.is_word_char(line[start - 1]) {
                    start -= 1;
                }
                let prefix: String = line[start..col].iter().collect();
                let line_count = buf.line_count();
                let mut cursor_abs = 0;
                let lines: Vec<Vec<char>> = (0..line_count)
                    .map(|i| {
                        let mut chars: Vec<char> =
                            buf.line(i).unwrap_or_default().chars().collect();
                        if i + 1 < line_count {
                            chars.push('\n');
                        }
                        if i < pos.line {
                            cursor_abs += chars.len();
                        }
                        chars
                    })
                    .collect();
                cursor_abs += col;
                let candidates = super::engine::word_completions_in_lines(
                    lines.into_iter(),
                    cursor_abs,
                    &prefix,
                    |c| self.is_word_char(c),
                );
                if candidates.is_empty() {
                    // Consumed with nothing inserted, as the built-in
                    // engine's "No completions" does.
                    return Some(pos);
                }
                state.start_col = start;
                state.candidates = candidates;
                if next {
                    0
                } else {
                    state.candidates.len() - 1
                }
            }
        };
        state.idx = Some(idx);
        let from = QPos::new(pos.line, state.start_col.min(col));
        if from != QPos::new(pos.line, col) {
            buf.apply(Edit::delete(quadraui_text::Range::new(
                from,
                QPos::new(pos.line, col),
            )))
            .ok()?;
        }
        let text = state.candidates[idx].clone();
        buf.apply(Edit::insert(from, text.clone())).ok()?;
        Some(QPos::new(pos.line, from.col + text.chars().count()))
    }
}

/// Builds the [`HostContext`] `quadraui_vim::VimEngine`'s grammar reads from
/// `engine.settings` — the direct field-for-field mapping, with no
/// quadraui-side option this crate doesn't already have a setting for —
/// plus the [`VimcodeHooks`] over `engine`'s folds, indent rules,
/// abbreviations and completion popup as they are right now.
pub fn host_context(engine: &Engine) -> HostContext {
    host_context_with_hooks(engine).0
}

fn host_context_with_hooks(engine: &Engine) -> (HostContext, std::rc::Rc<VimcodeHooks>) {
    let settings = &engine.settings;
    // `HostContext` is `#[non_exhaustive]`, so a downstream crate (this one)
    // can't build it with a struct literal at all, even a full one — start
    // from its `Default` (which is `quadraui_vim`'s own, Neovim-matching
    // set of values) and overwrite the fields this crate has a real
    // setting for.
    let hooks = std::rc::Rc::new(VimcodeHooks::new(engine));
    let mut ctx = HostContext::default();
    ctx.shiftwidth = settings.shift_width as usize;
    ctx.shiftround = settings.shiftround;
    ctx.tabstop = settings.tabstop as usize;
    ctx.expandtab = settings.expand_tab;
    // 'smartindent' and 'cindent' indent a new line on their own, so any of
    // the three turns on the hook that supplies the indent.
    ctx.autoindent = settings.auto_indent || settings.smartindent || settings.cindent;
    ctx.smarttab = settings.smarttab;
    ctx.softtabstop = engine.effective_softtabstop();
    ctx.textwidth = settings.textwidth;
    ctx.iskeyword = settings.iskeyword.clone();
    ctx.whichwrap = settings.whichwrap.clone();
    ctx.startofline = settings.startofline;
    ctx.joinspaces = settings.joinspaces;
    ctx.viewport_rows = engine.view().viewport_lines;
    ctx.window_width = engine.view().viewport_cols;
    ctx.wrap = settings.wrap;
    ctx.linebreak = settings.linebreak;
    ctx.display_width = default_display_width;
    ctx.hooks = Some(hooks.clone());
    ctx.nrformats = settings.nrformats.clone();
    ctx.ignorecase = settings.ignorecase;
    ctx.smartcase = settings.smartcase;
    ctx.wrapscan = settings.wrapscan;
    ctx.smarttab = settings.smarttab;
    // A negative `'softtabstop'` means "use `'shiftwidth'`".
    ctx.softtabstop = if settings.softtabstop < 0 {
        settings.shift_width as usize
    } else {
        settings.softtabstop as usize
    };
    (ctx, hooks)
}

/// Writes the completion popup state the hook left back to `engine`, or
/// closes the popup when the key was not a completion key.
fn store_completion(engine: &mut Engine, hooks: &VimcodeHooks) {
    let state = hooks.completion.borrow();
    if state.ran && state.idx.is_some() {
        engine.completion_candidates = state
            .candidates
            .iter()
            .cloned()
            .map(crate::core::completion::CompletionCandidate::plain)
            .collect();
        engine.completion_idx = state.idx;
        engine.completion_start_col = state.start_col;
    } else if !state.ran && engine.completion_idx.is_some() {
        engine.completion_idx = None;
        engine.completion_candidates.clear();
    }
}

/// vimcode's `(key_name, unicode, ctrl)` spelling of a `quadraui_text` key,
/// as [`Engine::handle_key`] takes it.
fn engine_key(
    key: &quadraui_text::Key,
    mods: quadraui_text::Modifiers,
) -> Option<(String, Option<char>, bool)> {
    use quadraui_text::{Key, NamedKey};
    match key {
        Key::Char(c) => Some((c.to_string(), Some(*c), mods.ctrl)),
        Key::Named(named) => {
            let name = match named {
                NamedKey::Escape => "Escape",
                NamedKey::Enter => "Return",
                NamedKey::Backspace => "BackSpace",
                NamedKey::Tab => "Tab",
                NamedKey::Delete => "Delete",
                NamedKey::Up => "Up",
                NamedKey::Down => "Down",
                NamedKey::Left => "Left",
                NamedKey::Right => "Right",
                NamedKey::Home => "Home",
                NamedKey::End => "End",
                _ => return None,
            };
            let name = if mods.shift {
                format!("Shift_{name}")
            } else {
                name.to_string()
            };
            Some((name, None, mods.ctrl))
        }
        _ => None,
    }
}

/// The `:`-commands [`feed_key`] runs through [`Engine::execute_command`]:
/// the ones defining the abbreviations, folds and options its hooks and
/// [`host_context`] read back (`:iabbrev`, `:fold`, `:foldclose`, `:set`).
/// Every other command line is left unrun.
fn is_host_ex_command(cmd: &str) -> bool {
    let cmd = cmd.trim_start_matches([' ', ':']);
    // The command name follows an optional range (`%`, `2,4`, `'<,'>`).
    let name_start = cmd
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(cmd.len());
    let name: String = cmd[name_start..]
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    const ABBREV: &[&str] = &[
        "ab",
        "abbreviate",
        "ia",
        "iabbrev",
        "ca",
        "cabbrev",
        "norea",
        "noreabbrev",
        "inorea",
        "inoreabbrev",
        "cnorea",
        "cnoreabbrev",
        "una",
        "unabbreviate",
        "iuna",
        "iunabbrev",
        "cuna",
        "cunabbrev",
        "abc",
        "abclear",
        "iabc",
        "iabclear",
        "cabc",
        "cabclear",
    ];
    const FOLD: &[&str] = &[
        "fo",
        "fold",
        "foldc",
        "foldclose",
        "foldo",
        "foldopen",
        "foldd",
        "folddoopen",
        "folddoc",
        "folddoclosed",
    ];
    const OPTION: &[&str] = &["se", "set", "setl", "setlocal"];
    ABBREV.contains(&name.as_str())
        || FOLD.contains(&name.as_str())
        || OPTION.contains(&name.as_str())
}

/// A chord the shared engine has no binding for that vimcode's own Normal
/// mode runs instead: the fold commands (`zf`, `zo`, `zc`, `za`, `zR`,
/// `zM`, `zd`, …) and fold motions (`[z`, `]z`), with any count typed
/// before them.
fn is_host_chord(keys: &[(quadraui_text::Key, quadraui_text::Modifiers)]) -> bool {
    use quadraui_text::Key;
    // `z<Esc>` is a cancelled chord, not a command.
    if keys
        .last()
        .is_some_and(|(k, _)| *k == Key::Named(quadraui_text::NamedKey::Escape))
    {
        return false;
    }
    let mut command = keys
        .iter()
        .map(|(k, _)| k)
        .skip_while(|k| matches!(k, Key::Char('0'..='9')));
    match command.next() {
        Some(Key::Char('z')) => true,
        Some(Key::Char('[' | ']')) => command.next() == Some(&Key::Char('z')),
        _ => false,
    }
}

impl Engine {
    /// True while vimcode's own Normal mode is part-way through a chord
    /// [`feed_key`] handed it (`zf` waiting for its motion): the following
    /// keys go to it rather than to the shared engine until it is done.
    fn bridge_host_chord_pending(&self) -> bool {
        self.mode == Mode::Normal && !self.shadow_builtin_idle()
    }

    fn bridge_press(&mut self, key: &quadraui_text::Key, mods: quadraui_text::Modifiers) {
        if let Some((name, unicode, ctrl)) = engine_key(key, mods) {
            self.handle_key(&name, unicode, ctrl);
        }
    }
}

/// Moves `vim`'s cursor to `engine`'s, after vimcode's own Normal mode ran a
/// command that may have moved it.
fn adopt_engine_cursor(engine: &Engine, vim: &mut quadraui_vim::VimEngine) {
    let cursor = engine.view().cursor;
    let pos = QPos::new(cursor.line, cursor.col);
    vim.set_selections(quadraui_text::Selections::single(
        quadraui_text::Selection::new(pos, pos),
    ));
}

/// Moves `engine`'s cursor to `vim`'s primary cursor, before vimcode's own
/// Normal mode runs a command from there.
fn place_engine_cursor(engine: &mut Engine, vim: &quadraui_vim::VimEngine) {
    let head = vim.selections().primary().head;
    engine.view_mut().cursor.line = head.line;
    engine.view_mut().cursor.col = head.col;
    engine.mode = Mode::Normal;
}

/// [`quadraui_text::Effect::JumpLinewise`]: a global mark's jump
/// (`` `A ``/`'A`) crossing into a document other than the one `vim` was
/// just driving. `vim` has no buffer for that document, so it can resolve
/// neither the position's clamping nor its first non-blank column itself
/// — see the effect's own doc comment — leaving that to the host, here.
///
/// `file` is one of this bridge's own [`Engine::active_buffer_id`]s (set
/// every key via [`VimEngine::set_document_id`](quadraui_vim::VimEngine::set_document_id),
/// since vimcode has no other editor-wide document-id registry); an id
/// naming a buffer that has since closed, or a string this bridge never
/// produced, leaves the active buffer unchanged. `pos`'s line is clamped
/// to the (possibly new) active buffer and moved to first non-blank,
/// matching Vim's `'{mark}` (`:h linewise`).
fn bridge_jump_linewise(engine: &mut Engine, file: Option<String>, pos: QPos) {
    if let Some(id) = file {
        if let Ok(target) = id.parse::<usize>().map(super::buffer::BufferId) {
            if engine.buffer_manager.get(target).is_some() {
                engine.active_window_mut().buffer_id = target;
            }
        }
    }
    let line = pos.line.min(engine.buffer().len_lines().saturating_sub(1));
    let col = engine.first_non_blank_col(line);
    engine.view_mut().cursor.line = line;
    engine.view_mut().cursor.col = col;
}

/// Drives one key through `vim` against `engine`'s own buffer/registers,
/// keeping `*session_open` in sync with whichever undo group is currently
/// open — see this module's doc comment for why the group must be opened
/// *before* dispatch rather than after.
///
/// The [`HostContext`] is rebuilt from `engine` for every key, so the hooks
/// see live fold/abbreviation/completion state. A chord the shared engine
/// reports [`quadraui_text::KeyOutcome::Unhandled`] that
/// is a fold command is replayed into vimcode's own Normal mode, which keeps
/// any following keys (`zf`'s motion) until the command completes; an
/// [`quadraui_text::Effect::ExCommand`] runs through
/// [`Engine::execute_command`].
pub fn feed_key(
    engine: &mut Engine,
    vim: &mut quadraui_vim::VimEngine,
    session_open: &mut bool,
    key: quadraui_text::Key,
    mods: quadraui_text::Modifiers,
) {
    if !*session_open && engine.bridge_host_chord_pending() {
        engine.bridge_press(&key, mods);
        if !engine.bridge_host_chord_pending() {
            adopt_engine_cursor(engine, vim);
        }
        return;
    }
    if let Some(chord) = zf_chord(vim, &key, mods) {
        // `quadraui_vim` parses `zf{motion}` itself, as an operator that
        // discards its argument, rather than reporting it unhandled: cancel
        // the pending `z` and hand the chord to vimcode's own `zf`.
        feed_key(
            engine,
            vim,
            session_open,
            quadraui_text::Key::Named(quadraui_text::NamedKey::Escape),
            quadraui_text::Modifiers::default(),
        );
        run_host_chord(engine, vim, &chord);
        return;
    }
    // `VimEngine::document_id` is how its own mark table and jump list
    // tell one document from another (`Effect::JumpLinewise` below);
    // vimcode has no other editor-wide document-id registry, so each
    // buffer's own `BufferId` stands in for one. Left unset (`None`) as
    // long as `engine` has only ever opened one buffer — `quadraui_vim`'s
    // own jump-list startup entry is permanently tagged `None` (it
    // predates any document identity), so a single-document session
    // (every corpus fixture; vimcode's own normal editing) must keep
    // reading `None` back on `Ctrl-O`/`Ctrl-I` rather than a concrete id
    // that entry can never match. Only once a second buffer actually
    // exists does every key start tagging the active one by id, so a
    // mark set before and after that point is told apart correctly.
    if engine.buffer_manager.iter().count() > 1 {
        vim.set_document_id(Some(engine.active_buffer_id().0.to_string()));
    }
    let (ctx, hooks) = host_context_with_hooks(engine);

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
        vim.handle_key_mod_with_registers(&mut buf, &ctx, &mut reg_store, key, mods)
    };

    engine.registers = registers;
    engine.clipboard_read = clipboard_read;
    engine.clipboard_write = clipboard_write;
    store_completion(engine, &hooks);

    let mut saw_begin = false;
    let mut saw_end = false;
    let mut ex_commands = Vec::new();
    let mut crossed_document = false;
    for effect in effects {
        match effect {
            quadraui_text::Effect::UndoGroupBegin => saw_begin = true,
            quadraui_text::Effect::UndoGroupEnd => saw_end = true,
            quadraui_text::Effect::Undo { count } => {
                for _ in 0..count {
                    engine.undo();
                }
            }
            quadraui_text::Effect::Redo { count } => {
                for _ in 0..count {
                    engine.redo();
                }
            }
            quadraui_text::Effect::ExCommand(cmd) if is_host_ex_command(&cmd) => {
                ex_commands.push(cmd)
            }
            quadraui_text::Effect::JumpLinewise { file, pos } => {
                bridge_jump_linewise(engine, file, pos);
                crossed_document = true;
            }
            // `ClipboardGet`/`ClipboardSet`/`Message`/`ModeChanged`/
            // `HostCommand`/`Jump`: not wired — `+`/`*` already go through
            // the live clipboard inside `EngineRegisterStore` above, and
            // nothing here interprets a message/exact jump or a bare host
            // keychord. Corpus fixtures that need one of these land in
            // `tests/corpus/known_deviations/quadraui/`.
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

    if *session_open || vim.mode() != quadraui_vim::Mode::Normal {
        return;
    }
    if crossed_document {
        // `jump_to_mark` left `vim`'s own selection at its pre-jump
        // position — it has no buffer for the document `engine` just
        // switched to. Resync it to the position `bridge_jump_linewise`
        // placed `engine`'s cursor at.
        adopt_engine_cursor(engine, vim);
    }
    if !ex_commands.is_empty() {
        place_engine_cursor(engine, vim);
        for cmd in ex_commands {
            engine.execute_command(&cmd);
        }
        engine.mode = Mode::Normal;
        adopt_engine_cursor(engine, vim);
    }
    if let quadraui_text::KeyOutcome::Unhandled(chord) = vim.last_key_outcome() {
        if is_host_chord(&chord) {
            run_host_chord(engine, vim, &chord);
        }
    }
}

/// Replays `chord` into vimcode's own Normal mode from `vim`'s cursor. A
/// chord still waiting for more keys (`zf` for its motion) keeps receiving
/// them through [`feed_key`] until it completes.
fn run_host_chord(
    engine: &mut Engine,
    vim: &mut quadraui_vim::VimEngine,
    chord: &[(quadraui_text::Key, quadraui_text::Modifiers)],
) {
    place_engine_cursor(engine, vim);
    for (k, m) in chord {
        engine.bridge_press(k, *m);
    }
    if !engine.bridge_host_chord_pending() {
        adopt_engine_cursor(engine, vim);
    }
}

/// The whole `[count]zf` chord when `key` is the `f` completing it in
/// Normal mode, given the keys `vim` is still holding.
fn zf_chord(
    vim: &quadraui_vim::VimEngine,
    key: &quadraui_text::Key,
    mods: quadraui_text::Modifiers,
) -> Option<Vec<(quadraui_text::Key, quadraui_text::Modifiers)>> {
    if *key != quadraui_text::Key::Char('f')
        || mods.ctrl
        || vim.mode() != quadraui_vim::Mode::Normal
        || !vim.has_pending_normal_input()
    {
        return None;
    }
    let pending = vim.pending_keys();
    let (last, count) = pending.split_last()?;
    let is_count = count
        .iter()
        .all(|(k, _)| matches!(k, quadraui_text::Key::Char('0'..='9')));
    if last.0 != quadraui_text::Key::Char('z') || !is_count {
        return None;
    }
    let mut chord = pending.to_vec();
    chord.push((key.clone(), mods));
    Some(chord)
}

// ── Shadow (differential) mode ──────────────────────────────────────────
//
// With `settings.vim_engine = "shadow"` the built-in engine stays the only
// one that ever touches the editor. Before each eligible key reaches it,
// [`Engine::vim_shadow_before_key`] snapshots the buffer (a `Rope` clone,
// O(1)), cursor, mode and registers and runs the shared engine on that
// snapshot; [`Engine::vim_shadow_after_key`] then compares the built-in
// engine's result against the shared engine's. The shared engine's effects
// are never applied — no edits, clipboard writes, messages or host commands
// reach the editor.
//
// After a difference or a skipped key the shadow engine is resynchronised
// from the built-in one, so one bug is recorded once rather than cascading
// through every following key.
//
// ## Turning a log entry into a corpus fixture
//
// Each line of `<data dir>/vim_shadow/differences.jsonl` is one difference:
// `before` is the state the key ran from and `key_seq_tail` the keys that
// led up to it (the last one is the key that differed). To reproduce it:
//
// 1. Copy `before.lines` into a new `[[case]]`'s `lines`, and
//    `before.cursor`/`before.anchor` into its `selections` (anchor equals
//    head outside Visual mode). If `before.mode` is not `normal`, prefix
//    `keys` with whatever enters that mode (`i`, `v`, …) and adjust the
//    starting cursor to match.
// 2. Put the differing key (and as much of the preceding `key_seq_tail` as
//    the difference needs — usually the pending operator/count) in `keys`.
// 3. Fill `expect` from Neovim, not from either log side: run
//    `tests/nvim_conformance.rs`'s `export_vim_corpus` (or record it by
//    hand), since `builtin_after` is only what vimcode did.
// 4. Add the case to the matching `tests/corpus/<area>.toml`. If the shared
//    engine is the one that's wrong, list the label in
//    `tests/corpus/known_deviations/quadraui/<area>.txt` (and `shadow/`)
//    and file the bug on quadraui; if vimcode is wrong, list it under
//    `builtin/` and fix it here.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::core::mode::Mode;

/// [`quadraui_text::TextBuffer`] over an owned `Rope` snapshot — what the
/// shadow engine edits instead of the live buffer.
pub struct RopeTextBuffer {
    rope: ropey::Rope,
    edited: bool,
}

impl RopeTextBuffer {
    pub fn new(rope: ropey::Rope) -> Self {
        Self {
            rope,
            edited: false,
        }
    }

    pub fn rope(&self) -> &ropey::Rope {
        &self.rope
    }

    /// Whether any edit has been applied since [`RopeTextBuffer::new`].
    pub fn edited(&self) -> bool {
        self.edited
    }

    fn pos_to_char(&self, pos: QPos) -> Option<usize> {
        if pos.line >= self.line_count() || pos.col > self.line_len(pos.line) {
            return None;
        }
        Some(self.rope.line_to_char(pos.line) + pos.col)
    }
}

impl TextBuffer for RopeTextBuffer {
    fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    fn line(&self, index: usize) -> Option<Cow<'_, str>> {
        if index >= self.line_count() {
            return None;
        }
        let mut text = self.rope.line(index).to_string();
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
                self.rope.insert(at, &text);
                self.edited = true;
                Ok(())
            }
            Edit::Delete { range } => {
                let start = self
                    .pos_to_char(range.start)
                    .ok_or(EditError::RangeOutOfBounds(range))?;
                let end = self
                    .pos_to_char(range.end)
                    .ok_or(EditError::RangeOutOfBounds(range))?;
                if start < end {
                    self.rope.remove(start..end);
                    self.edited = true;
                }
                Ok(())
            }
            other => Err(EditError::PosOutOfBounds(match other {
                Edit::Insert { pos, .. } => pos,
                _ => QPos::default(),
            })),
        }
    }
}

/// [`quadraui_text::RegisterStore`] over a snapshot of `Engine.registers`.
/// `+`/`*` are read from the live clipboard (a read has no side effect) but
/// written only into the snapshot — the shadow engine never writes the
/// clipboard.
pub struct SnapshotRegisters<'a> {
    pub registers: HashMap<char, (String, RegType)>,
    pub clipboard_read: &'a Option<Box<dyn Fn() -> Result<String, String>>>,
}

impl<'a> RegisterStore for SnapshotRegisters<'a> {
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

/// The engine shadow mode runs beside the built-in one. Implemented by
/// `quadraui_vim::VimEngine`; a test can install a wrapper (see
/// [`Engine::vim_shadow_install`]) to inject a known difference.
pub trait ShadowEngine {
    /// Runs one key against the snapshot. The returned effects are
    /// inspected (to decide whether the key needs a host) but never applied.
    fn handle_key(
        &mut self,
        buf: &mut RopeTextBuffer,
        ctx: &HostContext,
        regs: &mut SnapshotRegisters<'_>,
        key: quadraui_text::Key,
        mods: quadraui_text::Modifiers,
    ) -> Vec<quadraui_text::Effect>;

    fn mode(&self) -> quadraui_vim::Mode;

    fn selections(&self) -> quadraui_text::Selections;

    /// Adopts `mode`/`selections` from the built-in engine.
    fn resync(&mut self, mode: quadraui_vim::Mode, selections: quadraui_text::Selections);

    fn set_scroll_top(&mut self, scroll_top: usize);

    /// How the last key resolved — [`quadraui_text::KeyOutcome::Unhandled`]
    /// for a chord the host runs itself (a fold command).
    fn last_key_outcome(&self) -> quadraui_text::KeyOutcome {
        quadraui_text::KeyOutcome::Consumed
    }
}

impl ShadowEngine for quadraui_vim::VimEngine {
    fn handle_key(
        &mut self,
        buf: &mut RopeTextBuffer,
        ctx: &HostContext,
        regs: &mut SnapshotRegisters<'_>,
        key: quadraui_text::Key,
        mods: quadraui_text::Modifiers,
    ) -> Vec<quadraui_text::Effect> {
        self.handle_key_mod_with_registers(buf, ctx, regs, key, mods)
    }

    fn mode(&self) -> quadraui_vim::Mode {
        quadraui_vim::VimEngine::mode(self)
    }

    fn selections(&self) -> quadraui_text::Selections {
        quadraui_vim::VimEngine::selections(self).clone()
    }

    fn resync(&mut self, mode: quadraui_vim::Mode, selections: quadraui_text::Selections) {
        if quadraui_vim::VimEngine::mode(self) == mode && !self.has_pending_normal_input() {
            // Same mode: keep `.`/marks/search state, move only the cursor.
            self.set_selections(selections);
        } else {
            let scroll_top = self.scroll_top();
            *self = quadraui_vim::VimEngine::from_state(mode, selections);
            self.set_scroll_top(scroll_top);
        }
    }

    fn set_scroll_top(&mut self, scroll_top: usize) {
        quadraui_vim::VimEngine::set_scroll_top(self, scroll_top);
    }

    fn last_key_outcome(&self) -> quadraui_text::KeyOutcome {
        quadraui_vim::VimEngine::last_key_outcome(self)
    }
}

/// Registers compared between the two engines. The read-only registers
/// (`.`, `:`, `/`, `%`, `#`) and the clipboard registers are host state the
/// shared engine doesn't own; the small-delete register `-` is left out
/// because the built-in engine doesn't maintain it, which would otherwise
/// make every small delete a difference.
fn compared_register(name: char) -> bool {
    name == '"' || name.is_ascii_digit() || name.is_ascii_lowercase()
}

/// Per-key counts in a [`ShadowReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShadowKeyCounts {
    pub compared: usize,
    pub differences: usize,
    pub skipped: usize,
}

/// What `:VimShadowReport` summarises.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShadowReport {
    pub compared: usize,
    pub differences: usize,
    pub skipped: usize,
    /// JSON-line entries actually written (or held, with no log file).
    pub logged: usize,
    /// Differences not logged because of the rate limit.
    pub rate_limited: usize,
    pub by_key: BTreeMap<String, ShadowKeyCounts>,
    pub skip_reasons: BTreeMap<String, usize>,
}

impl ShadowReport {
    /// The `:VimShadowReport` text: totals, then one row per key with a
    /// difference or skip, most differences first.
    pub fn render(&self) -> String {
        let mut lines = vec![format!(
            "vim shadow: {} compared, {} differences ({} logged, {} rate-limited), {} skipped",
            self.compared, self.differences, self.logged, self.rate_limited, self.skipped
        )];
        let mut rows: Vec<(&String, &ShadowKeyCounts)> = self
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

/// One side's state, as compared and logged.
#[derive(Debug, Clone)]
struct ShadowState {
    text: ropey::Rope,
    /// The built-in buffer's text revision this text was taken at (`0`:
    /// edited by the shadow engine) — equal revisions mean equal text
    /// without comparing it.
    revision: u64,
    anchor: QPos,
    head: QPos,
    mode: &'static str,
    registers: BTreeMap<char, (String, RegType)>,
}

impl ShadowState {
    /// Equal state. Trailing newlines are ignored: the built-in engine keeps
    /// a final `\n` after a linewise put at the end of the buffer where the
    /// shared engine doesn't, the same representation quirk
    /// `tests/vim_corpus.rs` tolerates.
    fn matches(&self, other: &ShadowState) -> bool {
        self.anchor == other.anchor
            && self.head == other.head
            && self.mode == other.mode
            && self.registers == other.registers
            && (self.revision == other.revision
                || self.text == other.text
                || self.text.to_string().trim_end_matches('\n')
                    == other.text.to_string().trim_end_matches('\n'))
    }

    fn to_json(&self) -> serde_json::Value {
        let regs: serde_json::Map<String, serde_json::Value> = self
            .registers
            .iter()
            .map(|(name, (text, ty))| {
                let ty = match ty {
                    RegType::Charwise => "charwise",
                    RegType::Linewise => "linewise",
                    RegType::Blockwise => "blockwise",
                };
                (
                    name.to_string(),
                    serde_json::json!({ "text": text, "type": ty }),
                )
            })
            .collect();
        let text = self.text.to_string();
        let lines: Vec<&str> = text.split('\n').collect();
        serde_json::json!({
            "lines": lines,
            "cursor": { "line": self.head.line, "col": self.head.col },
            "anchor": { "line": self.anchor.line, "col": self.anchor.col },
            "mode": self.mode,
            "registers": regs,
        })
    }
}

fn compared_registers(
    regs: &HashMap<char, (String, RegType)>,
) -> BTreeMap<char, (String, RegType)> {
    regs.iter()
        .filter(|(name, _)| compared_register(**name))
        .map(|(name, value)| (*name, value.clone()))
        .collect()
}

fn quadraui_mode(mode: Mode) -> Option<quadraui_vim::Mode> {
    use quadraui_vim::VisualKind;
    Some(match mode {
        Mode::Normal => quadraui_vim::Mode::Normal,
        Mode::Insert => quadraui_vim::Mode::Insert,
        Mode::Replace => quadraui_vim::Mode::Replace,
        Mode::Visual => quadraui_vim::Mode::Visual(VisualKind::Char),
        Mode::VisualLine => quadraui_vim::Mode::Visual(VisualKind::Line),
        Mode::VisualBlock => quadraui_vim::Mode::Visual(VisualKind::Block),
        Mode::Command | Mode::Search => return None,
    })
}

fn quadraui_mode_name(mode: quadraui_vim::Mode) -> &'static str {
    use quadraui_vim::VisualKind;
    match mode {
        quadraui_vim::Mode::Normal => "normal",
        quadraui_vim::Mode::Insert => "insert",
        quadraui_vim::Mode::Replace => "replace",
        quadraui_vim::Mode::Visual(VisualKind::Line) => "visual_line",
        quadraui_vim::Mode::Visual(VisualKind::Block) => "visual_block",
        quadraui_vim::Mode::Visual(_) => "visual",
        _ => "other",
    }
}

/// Translates an [`Engine::handle_key`] triple into a `quadraui_text` key,
/// plus its Vim-notation label for the report. `None` for a key the shared
/// engine has no spelling for.
pub fn shadow_key(
    key_name: &str,
    unicode: Option<char>,
    ctrl: bool,
) -> Option<(quadraui_text::Key, quadraui_text::Modifiers, String)> {
    use quadraui_text::{Key, Modifiers, NamedKey};
    let (shift, base) = match key_name.strip_prefix("Shift_") {
        Some(base) => (true, base),
        None => (false, key_name),
    };
    let named = match base {
        "Escape" => Some((NamedKey::Escape, "Esc")),
        "Return" | "KP_Enter" => Some((NamedKey::Enter, "CR")),
        "BackSpace" => Some((NamedKey::Backspace, "BS")),
        "Tab" => Some((NamedKey::Tab, "Tab")),
        "Delete" => Some((NamedKey::Delete, "Del")),
        "Up" => Some((NamedKey::Up, "Up")),
        "Down" => Some((NamedKey::Down, "Down")),
        "Left" => Some((NamedKey::Left, "Left")),
        "Right" => Some((NamedKey::Right, "Right")),
        "Home" => Some((NamedKey::Home, "Home")),
        "End" => Some((NamedKey::End, "End")),
        _ => None,
    };
    let mods = Modifiers::NONE.with_ctrl(ctrl).with_shift(shift);
    if let Some((key, label)) = named {
        let prefix = match (ctrl, shift) {
            (true, true) => "C-S-",
            (true, false) => "C-",
            (false, true) => "S-",
            (false, false) => "",
        };
        return Some((Key::Named(key), mods, format!("<{prefix}{label}>")));
    }
    if shift {
        return None;
    }
    let c = unicode?;
    if ctrl {
        if c == '[' {
            return Some((
                Key::Named(NamedKey::Escape),
                Modifiers::default(),
                "<Esc>".to_string(),
            ));
        }
        return Some((Key::Char(c), mods, format!("<C-{c}>")));
    }
    if c.is_control() {
        return None;
    }
    let label = if c == '<' {
        "<lt>".to_string()
    } else {
        c.to_string()
    };
    Some((Key::Char(c), Modifiers::default(), label))
}

/// The shadow engine's own key in flight between
/// [`Engine::vim_shadow_before_key`] and [`Engine::vim_shadow_after_key`].
struct Inflight {
    label: String,
    before: ShadowState,
    /// `Some(reason)` when the key is skipped rather than compared.
    outcome: Result<ShadowState, &'static str>,
}

/// Most entries written to the log in any one [`LOG_WINDOW`].
const LOG_BURST: usize = 10;
const LOG_WINDOW: Duration = Duration::from_secs(60);
/// Most entries written in one editor session.
const LOG_SESSION_CAP: usize = 500;
/// Keys kept for a log entry's `key_seq_tail`.
const KEY_TAIL_LEN: usize = 16;

/// Shadow-mode state owned by an [`Engine`] while `vim_engine = "shadow"`.
pub struct VimShadow {
    engine: Box<dyn ShadowEngine>,
    needs_resync: bool,
    last_buffer: Option<crate::core::buffer::BufferId>,
    key_tail: VecDeque<String>,
    inflight: Option<Inflight>,
    in_key: bool,
    /// The built-in engine is on the `:`/`/`/`?` command line, entered by a
    /// key the shadow engine also saw: keep feeding it the line (which it
    /// collects without leaving its own mode) and compare once the built-in
    /// engine is back in a Vim mode.
    in_cmdline: bool,
    report: ShadowReport,
    log_path: Option<PathBuf>,
    log_window: VecDeque<Instant>,
    /// Entries kept in memory (the same JSON written to `log_path`), capped
    /// like the file — what a test without a log file reads back.
    entries: Vec<serde_json::Value>,
}

impl VimShadow {
    fn new(engine: Box<dyn ShadowEngine>) -> Self {
        // Integration tests suppress disk saves; they never write the log
        // unless they point it at a directory themselves.
        let log_path = (!crate::core::session::saves_suppressed()).then(|| {
            crate::core::paths::vimcode_data_dir()
                .join("vim_shadow")
                .join("differences.jsonl")
        });
        Self {
            engine,
            needs_resync: true,
            last_buffer: None,
            key_tail: VecDeque::new(),
            inflight: None,
            in_key: false,
            in_cmdline: false,
            report: ShadowReport::default(),
            log_path,
            log_window: VecDeque::new(),
            entries: Vec::new(),
        }
    }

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
        self.needs_resync = true;
        self.in_cmdline = false;
    }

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
            return;
        }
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
}

impl Engine {
    /// The built-in engine's state as the shadow compares it.
    fn shadow_state(&self, mode: &'static str) -> ShadowState {
        let cursor = *self.cursor();
        let visual = matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        );
        let anchor = if visual {
            self.visual_anchor.unwrap_or(cursor)
        } else {
            cursor
        };
        ShadowState {
            text: (*self.buffer().content).clone(),
            revision: self.buffer().content.revision(),
            anchor: QPos::new(anchor.line, anchor.col),
            head: QPos::new(cursor.line, cursor.col),
            mode,
            registers: compared_registers(&self.registers),
        }
    }

    /// True while the built-in engine is between commands — nothing a
    /// [`ShadowEngine::resync`] would lose is pending.
    fn shadow_builtin_idle(&self) -> bool {
        self.pending_key.is_none()
            && self.pending_operator.is_none()
            && self.pending_find_operator.is_none()
            && self.pending_text_object.is_none()
            && self.count.is_none()
            && self.operator_count.is_none()
            && self.selected_register.is_none()
            && self.keymap_buf.is_empty()
    }

    /// True when a panel other than the text editor itself currently holds
    /// keyboard focus, mirroring every intercept `handle_key_dispatch`
    /// (`src/core/engine/keys.rs`) checks *before* falling through to
    /// Normal/Insert/Visual-mode buffer editing: quickfix / location-list
    /// panels (both the legacy `has_focus` flag and a real `WindowLayout`
    /// leaf via `qf_panel_target`), the debug sidebar, an extension panel
    /// (whether or not its input field is active), Source Control, Settings,
    /// Explorer, Search, and a plugin-UI view occupying the active editor
    /// tab. Any key sent while one of these holds focus never reaches the
    /// shared engine's view of "the editor", so shadowing it would compare
    /// the shared engine's edit of the buffer against a built-in engine that
    /// never touched it — a false difference, not a real one.
    fn panel_has_keyboard_focus(&self) -> bool {
        let active_window = self.active_window_id();
        let loc_has_focus = self
            .location_lists
            .get(&active_window)
            .is_some_and(|l| l.has_focus);
        self.quickfix.has_focus
            || loc_has_focus
            || self.qf_panel_target(active_window).is_some()
            || self.dap_sidebar_has_focus
            || self.ext_panel_has_focus
            || self.sc_has_focus
            || self.settings_has_focus
            || self.explorer_has_focus
            || self.search_has_focus
            || (self.mode == Mode::Normal
                && !self.ext_panel_has_focus
                && self.active_plugin_view_tab().is_some())
    }

    /// Why the key must not be shadowed, if it mustn't: it is routed to a
    /// panel/overlay instead of the editor, or to something the shared
    /// engine has no equivalent of (user mappings, macro replay).
    /// Completion, abbreviations and auto-indent are compared: the shared
    /// engine reaches vimcode's own through [`VimcodeHooks`].
    fn shadow_skip_reason(
        &self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> Option<&'static str> {
        if self.dialog.is_some()
            || self.context_menu.is_some()
            || self.tab_switcher_open
            || self.find_replace_open
            || self.picker_open
            || self.breadcrumb_focus
            || self.diff_peek.is_some()
            || self.change_review.is_some()
            || self.editor_hover_has_focus
            || self.confirm_sub.is_some()
            || self.spell_suggestions.is_some()
            || self.expr_register_pending.is_some()
            || self.panel_has_keyboard_focus()
        {
            return Some("overlay");
        }
        if self.has_no_workspace()
            && self.mode == Mode::Normal
            && !ctrl
            && matches!(key_name, "j" | "k" | "Down" | "Up" | "Return" | "KP_Enter")
        {
            return Some("overlay");
        }
        if self.keymap_replaying || !self.macro_playback_queue.is_empty() {
            return Some("replay");
        }
        if !self.user_keymaps.is_empty() {
            let encoded = super::engine::encode_keypress(key_name, unicode, ctrl);
            if !self.keymap_buf.is_empty()
                || self
                    .user_keymaps
                    .iter()
                    .any(|km| km.keys.contains(&encoded))
            {
                return Some("mapping");
            }
        }
        None
    }

    /// Shadow-mode hook run before [`Engine::handle_key`] dispatches a key.
    /// Returns whether [`Engine::vim_shadow_after_key`] must run after it.
    pub(crate) fn vim_shadow_before_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> bool {
        if self.is_vscode_mode() {
            return false;
        }
        let mut shadow = match self.vim_shadow.take() {
            Some(shadow) => shadow,
            None => Box::new(VimShadow::new(Box::new(quadraui_vim::VimEngine::new()))),
        };
        // A key the built-in engine feeds itself (`.`, a mapping's rhs, a
        // macro) belongs to the outer key's comparison.
        if shadow.in_key {
            self.vim_shadow = Some(shadow);
            return false;
        }
        let run = self.vim_shadow_prepare(&mut shadow, key_name, unicode, ctrl);
        shadow.in_key = run;
        self.vim_shadow = Some(shadow);
        run
    }

    fn vim_shadow_prepare(
        &mut self,
        shadow: &mut VimShadow,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> bool {
        let translated = shadow_key(key_name, unicode, ctrl);
        if let Some((_, _, label)) = &translated {
            shadow.key_tail.push_back(label.clone());
            while shadow.key_tail.len() > KEY_TAIL_LEN {
                shadow.key_tail.pop_front();
            }
        }
        let cmdline = match self.mode {
            Mode::Command => Some("command"),
            Mode::Search => Some("search"),
            _ => None,
        };
        if cmdline.is_some() && !shadow.in_cmdline {
            // A command line the shadow engine never saw open.
            shadow.needs_resync = true;
            return false;
        }
        let Some((key, mods, label)) = translated else {
            shadow.skip("<unknown>", "untranslatable");
            return false;
        };
        let before = match (cmdline, quadraui_mode(self.mode)) {
            (Some(name), _) => self.shadow_state(name),
            (None, Some(q_mode)) => self.shadow_state(quadraui_mode_name(q_mode)),
            (None, None) => return false,
        };
        let skip = |reason| Inflight {
            label: label.clone(),
            before: before.clone(),
            outcome: Err(reason),
        };
        if let Some(reason) = self.shadow_skip_reason(key_name, unicode, ctrl) {
            shadow.inflight = Some(skip(reason));
            return true;
        }

        if let Some(q_mode) = quadraui_mode(self.mode) {
            let selections = quadraui_text::Selections::single(quadraui_text::Selection::new(
                before.anchor,
                before.head,
            ));
            let buffer = Some(self.active_buffer_id());
            let drifted = shadow.last_buffer != buffer
                || shadow.engine.mode() != q_mode
                || *shadow.engine.selections().primary() != *selections.primary();
            if shadow.needs_resync || drifted {
                if !self.shadow_builtin_idle() {
                    shadow.inflight = Some(skip("resync"));
                    return true;
                }
                shadow.engine.resync(q_mode, selections);
                shadow.needs_resync = false;
                shadow.last_buffer = buffer;
            }
        }
        shadow.engine.set_scroll_top(self.view().scroll_top);

        let ctx = host_context(self);
        let mut buf = RopeTextBuffer::new(before.text.clone());
        let mut regs = SnapshotRegisters {
            registers: self.registers.clone(),
            clipboard_read: &self.clipboard_read,
        };
        let effects = shadow
            .engine
            .handle_key(&mut buf, &ctx, &mut regs, key, mods);
        let host_effect = effects.iter().any(|e| {
            matches!(
                e,
                quadraui_text::Effect::HostCommand(..)
                    | quadraui_text::Effect::ExCommand(..)
                    | quadraui_text::Effect::Jump { .. }
                    | quadraui_text::Effect::JumpLinewise { .. }
                    | quadraui_text::Effect::Undo { .. }
                    | quadraui_text::Effect::Redo { .. }
                    | quadraui_text::Effect::ClipboardGet
            )
        });
        if host_effect {
            shadow.inflight = Some(skip("host_effect"));
            return true;
        }
        // A fold chord the shared engine leaves to its host: what it does
        // is the built-in engine's own fold command, so there is nothing
        // to compare until the chord completes and the engines resync.
        if let quadraui_text::KeyOutcome::Unhandled(chord) = shadow.engine.last_key_outcome() {
            if is_host_chord(&chord) {
                shadow.inflight = Some(skip("host_chord"));
                return true;
            }
        }
        let sel = *shadow.engine.selections().primary();
        let crate_after = ShadowState {
            revision: if buf.edited() { 0 } else { before.revision },
            text: buf.rope,
            anchor: sel.anchor,
            head: sel.head,
            mode: quadraui_mode_name(shadow.engine.mode()),
            registers: compared_registers(&regs.registers),
        };
        shadow.inflight = Some(Inflight {
            label,
            before,
            outcome: Ok(crate_after),
        });
        true
    }

    /// Shadow-mode hook run after [`Engine::handle_key`] dispatched a key
    /// that [`Engine::vim_shadow_before_key`] prepared.
    pub(crate) fn vim_shadow_after_key(&mut self) {
        let Some(mut shadow) = self.vim_shadow.take() else {
            return;
        };
        shadow.in_key = false;
        if let Some(inflight) = shadow.inflight.take() {
            self.vim_shadow_compare(&mut shadow, inflight);
        }
        self.vim_shadow = Some(shadow);
    }

    fn vim_shadow_compare(&mut self, shadow: &mut VimShadow, inflight: Inflight) {
        let label = inflight.label;
        let crate_after = match inflight.outcome {
            Ok(after) => after,
            Err(reason) => {
                shadow.skip(&label, reason);
                return;
            }
        };
        let Some(q_mode) = quadraui_mode(self.mode) else {
            // Still on the command line: nothing to compare until it is
            // submitted or abandoned.
            shadow.in_cmdline = true;
            return;
        };
        shadow.in_cmdline = false;
        if !self.macro_playback_queue.is_empty() {
            shadow.skip(&label, "replay");
            return;
        }
        let builtin_after = self.shadow_state(quadraui_mode_name(q_mode));
        shadow.report.compared += 1;
        shadow
            .report
            .by_key
            .entry(label.clone())
            .or_default()
            .compared += 1;
        if builtin_after.matches(&crate_after) {
            return;
        }
        shadow.report.by_key.entry(label).or_default().differences += 1;
        let tail: Vec<&str> = shadow.key_tail.iter().map(String::as_str).collect();
        let entry = serde_json::json!({
            "key_seq_tail": tail.concat(),
            "before": inflight.before.to_json(),
            "builtin_after": builtin_after.to_json(),
            "crate_after": crate_after.to_json(),
        });
        shadow.record_difference(entry);
        shadow.needs_resync = true;
    }

    /// Replaces the shadow engine (and resets the report) — how a test
    /// injects a known difference.
    pub fn vim_shadow_install(&mut self, engine: Box<dyn ShadowEngine>) {
        self.vim_shadow = Some(Box::new(VimShadow::new(engine)));
    }

    /// Points the difference log at `path` (`None`: keep entries in memory
    /// only).
    pub fn vim_shadow_set_log_path(&mut self, path: Option<PathBuf>) {
        let shadow = self.vim_shadow.get_or_insert_with(|| {
            Box::new(VimShadow::new(Box::new(quadraui_vim::VimEngine::new())))
        });
        shadow.log_path = path;
    }

    /// Shadow-mode counters, `None` before the first shadowed key.
    pub fn vim_shadow_report(&self) -> Option<ShadowReport> {
        self.vim_shadow.as_ref().map(|s| s.report.clone())
    }

    /// The logged difference entries (subject to the rate limit), as JSON.
    pub fn vim_shadow_entries(&self) -> &[serde_json::Value] {
        self.vim_shadow
            .as_ref()
            .map(|s| s.entries.as_slice())
            .unwrap_or(&[])
    }

    /// `:VimShadowReport`.
    pub(crate) fn ex_vim_shadow_report(&mut self) {
        self.message = match self.vim_shadow_report() {
            Some(report) => report.render(),
            None if self.settings.vim_engine == crate::core::settings::VimEngineKind::Shadow => {
                "vim shadow: no keys shadowed yet".to_string()
            }
            None => "vim shadow: off (:set vim_engine=shadow)".to_string(),
        };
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
    fn fold_query_reports_only_a_closed_fold_and_reads_it_live() {
        let mut engine = test_engine("a\nb\nc\nd");
        let ctx = host_context(&engine);
        let hooks = ctx.hooks.clone().unwrap();
        assert_eq!(hooks.fold_query(QPos::new(1, 0)), None);
        engine.view_mut().close_fold(1, 2);
        let hooks = host_context(&engine).hooks.unwrap();
        assert_eq!(
            hooks.fold_query(QPos::new(2, 0)),
            Some(QRange::new(QPos::new(1, 0), QPos::new(2, 0)))
        );
        assert_eq!(hooks.fold_query(QPos::new(3, 0)), None);
    }

    #[test]
    fn only_abbreviation_fold_and_option_commands_are_forwarded() {
        assert!(is_host_ex_command("iabbrev teh the"));
        assert!(is_host_ex_command("2,3fold"));
        assert!(is_host_ex_command("set ts=8"));
        assert!(!is_host_ex_command("%s/a/b/"));
        assert!(!is_host_ex_command("q"));
    }

    #[test]
    fn fold_chords_and_fold_motions_go_to_the_host() {
        let k = |c| (Key::Char(c), Modifiers::default());
        assert!(is_host_chord(&[k('z'), k('o')]));
        assert!(is_host_chord(&[k('3'), k('z'), k('F')]));
        assert!(is_host_chord(&[k('['), k('z')]));
        assert!(!is_host_chord(&[k('g'), k('t')]));
        assert!(!is_host_chord(&[
            k('z'),
            (Key::Named(NamedKey::Escape), Modifiers::default())
        ]));
    }

    #[test]
    fn feed_key_types_a_character_in_insert_mode_as_one_undo_group() {
        let mut engine = test_engine("");
        let mut vim = quadraui_vim::VimEngine::new();
        let mut session_open = false;
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('i'),
            Modifiers::default(),
        );
        assert!(session_open, "entering Insert keeps the undo group open");
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('h'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('i'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Named(NamedKey::Escape),
            Modifiers::default(),
        );
        assert!(!session_open, "Escape closes the undo group");
        assert_eq!(engine.buffer().to_string(), "hi");
        assert!(engine.undo(), "the whole insert session undoes as one step");
        assert_eq!(engine.buffer().to_string(), "");
    }

    #[test]
    fn gj_steps_into_a_wrapped_lines_second_screen_segment() {
        let mut engine = test_engine("0123456789abcdefghij");
        engine.settings.wrap = true;
        engine.view_mut().viewport_cols = 10;
        let mut vim = quadraui_vim::VimEngine::new();
        let mut session_open = false;
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('g'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('j'),
            Modifiers::default(),
        );
        let head = vim.selections().primary().head;
        assert_eq!(
            (head.line, head.col),
            (0, 10),
            "gj steps into the line's second 10-column screen segment \
             instead of leaving a 20-column line that fits in the default \
             80-column window untouched"
        );
    }

    #[test]
    fn bridge_jump_linewise_switches_buffers_and_lands_on_first_non_blank() {
        let mut engine = test_engine("one\n   two\nthree");
        let buf1 = engine.active_buffer_id();
        let buf2 = engine.buffer_manager.create();
        engine
            .buffer_manager
            .get_mut(buf2)
            .unwrap()
            .buffer
            .insert(0, "x\ny");
        let mut vim = quadraui_vim::VimEngine::new();
        let mut session_open = false;

        // Move to line 1 ("   two") and set global mark `A` there, while
        // `engine.buffer_manager` already has two buffers so `feed_key`
        // tags every key with its own document id.
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('j'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('m'),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('A'),
            Modifiers::default(),
        );

        // Switch to the second buffer, as if a window had navigated away
        // from the document the mark was just set in.
        engine.active_window_mut().buffer_id = buf2;
        engine.view_mut().cursor.line = 1;
        engine.view_mut().cursor.col = 0;
        adopt_engine_cursor(&engine, &mut vim);

        // `'A`: linewise jump to the global mark — crosses back to `buf1`
        // since `vim` has no buffer of its own for it.
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('\''),
            Modifiers::default(),
        );
        feed_key(
            &mut engine,
            &mut vim,
            &mut session_open,
            Key::Char('A'),
            Modifiers::default(),
        );

        assert_eq!(
            engine.active_buffer_id(),
            buf1,
            "the jump switches the active window back to the mark's own buffer"
        );
        assert_eq!(
            (engine.view().cursor.line, engine.view().cursor.col),
            (1, 3),
            "linewise: lands on the first non-blank of the mark's line, not its exact column"
        );
        let head = vim.selections().primary().head;
        assert_eq!(
            (head.line, head.col),
            (1, 3),
            "vim's own selection is resynced to where the host landed"
        );
    }
}
