use super::*;
use crate::core::buffer_manager::ReloadOutcome;
use crate::core::local_history::{self, LocalHistoryConfig};

/// `(mark char, absolute character offset)` pairs — see
/// `Engine::snapshot_marks_as_offsets` / `restore_marks_from_offsets`.
type MarkOffsets = Vec<(char, usize)>;

/// Outcome of checking a prospective move for a destination conflict —
/// computed by the "Confirm Move"/"Move file" dialog handlers *before*
/// calling `Engine::move_file`, so a file conflict can be routed to the
/// "Confirm Replace" dialog instead of `move_file` simply failing.
pub(crate) enum MoveConflict {
    /// The resolved destination holds a distinct file — offer Replace/Cancel.
    File(PathBuf),
    /// The resolved destination holds a folder — always refused, never
    /// replaced or merged.
    Folder(PathBuf),
}

/// Consecutive `Same` lines a windowed re-diff (`Engine::diff_splice_window`)
/// requires on each side of an edit before trusting that boundary: deep
/// enough that `merge_short_same_runs`'s threshold (1) and quadraui's own
/// 3-line hunk context can never reach past it.
const DIFF_INCREMENTAL_CONTEXT: usize = 16;

/// Lines searched outward for such a run before giving up on the windowed
/// path and falling back to a full recompute — bounds the search itself to
/// a constant independent of file size.
const DIFF_INCREMENTAL_MAX_RADIUS: usize = 4096;

/// Nearest line at or before `at` that starts a run of at least
/// [`DIFF_INCREMENTAL_CONTEXT`] consecutive `Same` lines, searching no
/// further than [`DIFF_INCREMENTAL_MAX_RADIUS`] lines back.
fn diff_anchor_before(da: &[DiffLine], at: usize) -> Option<usize> {
    if da.is_empty() {
        return None;
    }
    let at = at.min(da.len() - 1);
    let floor = at.saturating_sub(DIFF_INCREMENTAL_MAX_RADIUS);
    let mut run = 0usize;
    let mut line = at;
    loop {
        if da[line] == DiffLine::Same {
            run += 1;
            if run >= DIFF_INCREMENTAL_CONTEXT {
                return Some(line);
            }
        } else {
            run = 0;
        }
        if line == floor {
            return None;
        }
        line -= 1;
    }
}

/// Mirror of [`diff_anchor_before`], searching forward from `at`.
fn diff_anchor_after(da: &[DiffLine], at: usize) -> Option<usize> {
    if da.is_empty() {
        return None;
    }
    let at = at.min(da.len() - 1);
    let ceil = (at + DIFF_INCREMENTAL_MAX_RADIUS).min(da.len() - 1);
    let mut run = 0usize;
    let mut line = at;
    loop {
        if da[line] == DiffLine::Same {
            run += 1;
            if run >= DIFF_INCREMENTAL_CONTEXT {
                return Some(line);
            }
        } else {
            run = 0;
        }
        if line == ceil {
            return None;
        }
        line += 1;
    }
}

/// `source_line -> aligned row` index for `aligned` (`usize::MAX` where a
/// line has no row), kept in sync with it by `Engine::diff_line_to_row`.
fn diff_build_line_to_row(aligned: &[AlignedDiffEntry], len_lines: usize) -> Vec<usize> {
    let mut rows = vec![usize::MAX; len_lines];
    for (row, entry) in aligned.iter().enumerate() {
        if let Some(line) = entry.source_line {
            if line < rows.len() {
                rows[line] = row;
            }
        }
    }
    rows
}

impl Engine {
    // =======================================================================
    // Buffer operations
    // =======================================================================

    pub fn update_syntax(&mut self) {
        self.active_buffer_state_mut().update_syntax();
    }

    /// Mark syntax as stale without doing any parsing work. Call on every
    /// keystroke in insert mode — the idle handler debounces the actual re-parse.
    #[allow(dead_code)]
    pub fn mark_syntax_stale(&mut self) {
        self.active_buffer_state_mut().mark_syntax_stale();
    }

    /// Full re-parse + highlight extraction if syntax is stale.
    /// Called on insert mode exit (Escape) where we need full highlights.
    pub fn refresh_syntax_if_stale(&mut self) {
        self.active_buffer_state_mut().refresh_syntax_if_stale();
    }

    /// Re-parse + extract highlights only for the visible viewport.
    /// Available for future use (e.g. background-thread refresh).
    #[allow(dead_code)]
    pub fn refresh_syntax_visible(&mut self) {
        let scroll_top = self.view().scroll_top;
        let visible = self.view().viewport_lines;
        self.active_buffer_state_mut()
            .refresh_syntax_visible(scroll_top, visible);
    }

    /// Debounced syntax refresh for insert mode. Returns true if a refresh
    /// was performed (caller should redraw). Call from the event loop idle path.
    /// Refreshes highlights after 150ms of no keystrokes, preventing stale
    /// byte offsets from causing wrong colors during typing.
    pub fn tick_syntax_debounce(&mut self) -> bool {
        let bs = self.active_buffer_state();
        if !bs.syntax_stale {
            return false;
        }
        if let Some(since) = bs.syntax_stale_since {
            if since.elapsed() >= std::time::Duration::from_millis(150) {
                self.active_buffer_state_mut().refresh_syntax_if_stale();
                return true;
            }
        }
        false
    }

    // =======================================================================
    // Undo/Redo operations
    // =======================================================================

    /// Start a new undo group for the active buffer.
    pub fn start_undo_group(&mut self) {
        let cursor = *self.cursor();
        self.start_undo_group_at(cursor);
    }

    /// Like [`start_undo_group`](Self::start_undo_group), but records an
    /// explicit `cursor_before` instead of the engine's current cursor.
    ///
    /// Vim restores the cursor to the position of the *first* change an undo
    /// group reverts, which is not always where the (real, on-screen) cursor
    /// happened to be when the group started — e.g. a Visual delete restores
    /// to the start of the selection even though the cursor was sitting at
    /// the end of it when `d` was pressed. Callers use this to record
    /// that "correct" position without disturbing the actual view cursor.
    pub fn start_undo_group_at(&mut self, cursor: Cursor) {
        // Save line state before modification (for U command)
        self.save_line_for_undo();
        self.active_buffer_state_mut().start_undo_group(cursor);
        self.undo_group_buffer = Some(self.active_buffer_id());
    }

    /// Finish the current undo group for the active buffer, committing it
    /// as a new undo-tree node (see [`BufferState::finish_undo_group`]) if
    /// it actually changed anything — a no-op call must not touch the tree
    /// at all.
    pub fn finish_undo_group(&mut self) {
        let cursor = self.view().cursor;
        let committed = self.active_buffer_state_mut().finish_undo_group(cursor);
        self.undo_group_buffer = None;
        // `:undojoin`: fold the group that just committed back into
        // whatever undo step preceded it. Consumed unconditionally — even a
        // no-op `finish_undo_group` call means "the change `:undojoin` was
        // waiting for already happened, or never will", so the mark
        // shouldn't linger and silently join some *later*, unrelated change.
        if let Some(mark) = self.pending_undojoin.take() {
            if committed {
                self.active_buffer_state_mut().merge_undo_since(mark);
            }
        }
    }

    /// Reconcile a stale undo group against a buffer focus change that
    /// happened by any route (window focus, editor-group focus, tab switch,
    /// a different file opening in the current window) since the group was
    /// opened. Call this before handling anything that could extend an open
    /// group onto the wrong buffer — currently the top of every keystroke.
    ///
    /// If `undo_group_buffer` names a buffer other than the one that's
    /// active now, that group is stale: close it on the buffer it actually
    /// belongs to (a no-op if nothing was typed into it, matching
    /// `finish_undo_group`'s own no-op behavior) using that buffer's own
    /// window's cursor, not the now-active window's. If Insert/Replace mode
    /// is still active, open a fresh group on the buffer that's active now,
    /// so typing right after the focus change becomes its own undoable
    /// change instead of silently landing with no open group at all.
    pub(crate) fn reconcile_undo_group_for_focus_change(&mut self) {
        let Some(stale_buffer) = self.undo_group_buffer else {
            return;
        };
        let active_buffer = self.active_buffer_id();
        if stale_buffer == active_buffer {
            return;
        }
        let cursor = self
            .windows
            .values()
            .find(|w| w.buffer_id == stale_buffer)
            .map(|w| w.view.cursor)
            .unwrap_or_default();
        if let Some(state) = self.buffer_manager.get_mut(stale_buffer) {
            state.finish_undo_group(cursor);
        }
        self.undo_group_buffer = None;
        if matches!(self.mode, Mode::Insert | Mode::Replace) {
            self.start_undo_group();
        }
    }

    /// Return to Normal mode from any mode, performing any necessary cleanup
    /// (finish undo group if in Insert, clear pending state, etc.).
    /// Call this when a UI action (dialog, overlay) takes control outside the
    /// normal keypress flow so the editor doesn't unexpectedly stay in Insert mode.
    pub fn escape_to_normal(&mut self) {
        match self.mode {
            Mode::Insert => {
                self.finish_undo_group();
                self.mode = Mode::Normal;
                self.clamp_cursor_col();
                self.lsp_signature_help = None;
                // Refresh stale syntax highlights deferred from insert mode.
                self.refresh_syntax_if_stale();
            }
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
                self.mode = Mode::Normal;
            }
            _ => {}
        }
        self.pending_key = None;
        self.pending_find_operator = None;
        self.count = None;
    }

    /// Insert text with undo recording.
    pub fn insert_with_undo(&mut self, pos: usize, text: &str) {
        // Snapshot before the edit — `char_to_line` needs the pre-insert
        // buffer to know which line `pos` falls on.
        let at_line = if text.contains('\n') {
            Some(self.buffer().content.char_to_line(pos))
        } else {
            None
        };
        // Whether `pos` sits exactly at the start of `at_line` (column 0) —
        // a whole-line insertion (`O`, a linewise `P`/`:put` landing above
        // the cursor line, …). When it does, the ENTIRE original content of
        // `at_line` — including any mark sitting exactly on that line —
        // slides down by the inserted line count, not just marks strictly
        // below it.
        let at_line_start = at_line.is_some_and(|l| pos == self.buffer().line_to_char(l));
        self.active_buffer_state_mut().record_insert(pos, text);
        self.buffer_mut().insert(pos, text);
        if let Some(at_line) = at_line {
            let inserted_lines = text.matches('\n').count();
            self.shift_marks_for_line_insert(at_line, inserted_lines, at_line_start);
        }
    }

    /// Delete a range with undo recording.
    pub fn delete_with_undo(&mut self, start: usize, end: usize) {
        // Capture the text being deleted before deleting
        let deleted_text: String = self.buffer().content.slice(start..end).chars().collect();
        // A whole-line-consuming delete (`dd`, `:d`, …) always starts exactly
        // at a line boundary — see `shift_marks_for_line_delete` for why that
        // matters and why a mid-line splice (e.g. `J`'s newline removal,
        // handled separately with precise column tracking) must NOT go
        // through this path.
        let at_line = if !self.suppress_mark_line_adjust && deleted_text.contains('\n') {
            Some(self.buffer().content.char_to_line(start))
        } else {
            None
        };
        self.active_buffer_state_mut()
            .record_delete(start, &deleted_text);
        self.buffer_mut().delete_range(start, end);
        if let Some(at_line) = at_line {
            let removed_lines = deleted_text.matches('\n').count();
            self.shift_marks_for_line_delete(at_line, removed_lines);
        }
    }

    /// Shift every mark strictly below `at_line` down by `line_count` —
    /// real Vim's rule for a full-line insertion (`O`, `o`, `:put`, …): a
    /// mark's column is left alone (Vim never re-derives it from an edit
    /// elsewhere on the line), only its line number moves.
    pub(crate) fn shift_marks_for_line_insert(
        &mut self,
        at_line: usize,
        line_count: usize,
        at_line_start: bool,
    ) {
        if line_count == 0 {
            return;
        }
        // A whole-line insertion (`at_line_start`) pushes `at_line`'s own
        // original content down too, so a mark sitting exactly on `at_line`
        // must shift with it — otherwise it silently points at the new,
        // inserted (blank) line instead.
        let shifts = |line: usize| line > at_line || (at_line_start && line == at_line);
        let buffer_id = self.active_window().buffer_id;
        if let Some(bm) = self.marks.get_mut(&buffer_id) {
            for cursor in bm.values_mut() {
                if shifts(cursor.line) {
                    cursor.line += line_count;
                }
            }
        }
        let file = self.active_buffer_state().file_path.clone();
        for (f, line, _) in self.global_marks.values_mut() {
            if *f == file && shifts(*line) {
                *line += line_count;
            }
        }
        // Plugin decoration marks (`vimcode.decor.set_mark`) follow
        // the same full-line-insertion rule as the vim marks just above.
        self.decor
            .shift_insert(buffer_id, at_line, line_count, at_line_start);
    }

    /// Shift/remove marks for a full-line deletion covering `[at_line,
    /// at_line + line_count)`. A mark inside the removed range is unset
    /// rather than left dangling on whatever line happens to have slid into
    /// its old slot; a mark below the range shifts up.
    pub(crate) fn shift_marks_for_line_delete(&mut self, at_line: usize, line_count: usize) {
        if line_count == 0 {
            return;
        }
        let buffer_id = self.active_window().buffer_id;
        if let Some(bm) = self.marks.get_mut(&buffer_id) {
            bm.retain(|_, cursor| !(cursor.line >= at_line && cursor.line < at_line + line_count));
            for cursor in bm.values_mut() {
                if cursor.line >= at_line + line_count {
                    cursor.line -= line_count;
                }
            }
        }
        let file = self.active_buffer_state().file_path.clone();
        self.global_marks.retain(|_, (f, line, _)| {
            !(*f == file && *line >= at_line && *line < at_line + line_count)
        });
        for (f, line, _) in self.global_marks.values_mut() {
            if *f == file && *line >= at_line + line_count {
                *line -= line_count;
            }
        }
        // Same full-line-deletion rule for plugin decoration marks.
        self.decor.shift_delete(buffer_id, at_line, line_count);
    }

    /// Read every local mark (active buffer) and global mark (pointing at
    /// the active buffer's file) as an absolute character offset, using the
    /// buffer as it exists *right now* — call before mutating it. Paired
    /// with `restore_marks_from_offsets`, used by `join_lines` for its
    /// precise column-aware mark fixup.
    pub(crate) fn snapshot_marks_as_offsets(&self) -> (MarkOffsets, MarkOffsets) {
        let buffer_id = self.active_window().buffer_id;
        let local = self
            .marks
            .get(&buffer_id)
            .map(|m| {
                m.iter()
                    .map(|(&ch, c)| (ch, self.buffer().line_to_char(c.line) + c.col))
                    .collect()
            })
            .unwrap_or_default();
        let file = self.active_buffer_state().file_path.clone();
        let global = self
            .global_marks
            .iter()
            .filter(|(_, (f, _, _))| *f == file)
            .map(|(&ch, &(_, line, col))| (ch, self.buffer().line_to_char(line) + col))
            .collect();
        (local, global)
    }

    /// Write back offsets captured by `snapshot_marks_as_offsets`, splicing
    /// them through an edit that removes `del_len` chars at `pos` and
    /// inserts `ins_len` chars there, then re-deriving (line, col) from the
    /// buffer as it exists *after* the edit. An offset that landed strictly
    /// inside the removed span collapses to `pos` (no test exercises this;
    /// join only ever removes whitespace, never a marked position).
    pub(crate) fn restore_marks_from_offsets(
        &mut self,
        local: MarkOffsets,
        global: MarkOffsets,
        pos: usize,
        del_len: usize,
        ins_len: usize,
    ) {
        let splice = |o: usize| -> usize {
            if o < pos {
                o
            } else if o < pos + del_len {
                pos
            } else {
                o + ins_len - del_len
            }
        };
        let new_local: Vec<(char, Cursor)> = local
            .into_iter()
            .map(|(ch, off)| {
                let new_off = splice(off);
                let line = self.buffer().content.char_to_line(new_off);
                let col = new_off - self.buffer().line_to_char(line);
                (ch, Cursor { line, col })
            })
            .collect();
        let new_global: Vec<(char, usize, usize)> = global
            .into_iter()
            .map(|(ch, off)| {
                let new_off = splice(off);
                let line = self.buffer().content.char_to_line(new_off);
                let col = new_off - self.buffer().line_to_char(line);
                (ch, line, col)
            })
            .collect();
        if !new_local.is_empty() {
            let buffer_id = self.active_window().buffer_id;
            let bm = self.marks.entry(buffer_id).or_default();
            for (ch, cursor) in new_local {
                bm.insert(ch, cursor);
            }
        }
        if !new_global.is_empty() {
            let file = self.active_buffer_state().file_path.clone();
            for (ch, line, col) in new_global {
                self.global_marks.insert(ch, (file.clone(), line, col));
            }
        }
    }

    /// Perform undo on the active buffer. Returns true if undo was performed.
    pub fn undo(&mut self) -> bool {
        let old_text = self.buffer().to_string();
        if let Some(cursor) = self.active_buffer_state_mut().undo() {
            self.view_mut().cursor = cursor;
            self.clamp_cursor_col();
            let at_saved = self.active_buffer_state().is_at_saved_state();
            self.set_dirty(!at_saved);
            let active_id = self.active_buffer_id();
            self.lsp_dirty_buffers.insert(active_id, true);
            self.swap_mark_dirty();
            self.shift_decor_across_undo_nav(&old_text);
            // An undo swaps in an entire prior buffer snapshot, so any
            // open completion popup's `completion_candidates` (computed from
            // the pre-undo text, e.g. the whole word the user was mid-typing)
            // is now stale — nothing else re-triggers completion on an undo,
            // so without this the popup rides along showing text that no
            // longer exists in the buffer until the next keystroke happens
            // to dismiss or refresh it.
            self.dismiss_completion();
            true
        } else {
            self.message = "Already at oldest change".to_string();
            false
        }
    }

    /// Perform redo on the active buffer. Returns true if redo was performed.
    pub fn redo(&mut self) -> bool {
        let old_text = self.buffer().to_string();
        if let Some(cursor) = self.active_buffer_state_mut().redo() {
            self.view_mut().cursor = cursor;
            self.clamp_cursor_col();
            let at_saved = self.active_buffer_state().is_at_saved_state();
            self.set_dirty(!at_saved);
            let active_id = self.active_buffer_id();
            self.lsp_dirty_buffers.insert(active_id, true);
            self.swap_mark_dirty();
            self.shift_decor_across_undo_nav(&old_text);
            // See the matching comment in `undo` above — a redo swaps
            // in a different buffer snapshot too, so the same staleness
            // applies.
            self.dismiss_completion();
            true
        } else {
            self.message = "Already at newest change".to_string();
            false
        }
    }

    /// Relocate `self.decor`'s marks across an undo-tree jump that replaced
    /// the *entire* buffer text in one step (`undo`/`redo`/`g_earlier`/
    /// `g_later`/`:earlier`/`:later` all swap a full `UndoNode::text`
    /// snapshot rather than applying a per-edit insert/delete, so there's no
    /// `shift_marks_for_line_insert`/`_delete`-style line/count to hook —
    /// see `BufferState::undo`/`redo` in `buffer_manager.rs`). Called with
    /// the buffer's text from *before* the jump; reads the text *after* off
    /// `self.buffer()` directly, since by the time this runs the swap has
    /// already happened.
    fn shift_decor_across_undo_nav(&mut self, old_text: &str) {
        let buffer_id = self.active_window().buffer_id;
        let new_text = self.buffer().to_string();
        self.decor
            .shift_for_text_replace(buffer_id, old_text, &new_text);
    }

    /// Apply the side effects common to every undo-tree navigation that
    /// lands the buffer on a specific state: move the view cursor, mark
    /// dirty, flag LSP/swap, and report `#position/total` the way Vim's
    /// `g-`/`g+`/`:undolist` do. `label` is `"g-"`/`"g+"`/`"earlier"`/`"later"`.
    fn report_undo_nav(&mut self, cursor: Cursor, label: &str) {
        self.view_mut().cursor = cursor;
        self.clamp_cursor_col();
        self.set_dirty(true);
        let active_id = self.active_buffer_id();
        self.lsp_dirty_buffers.insert(active_id, true);
        self.swap_mark_dirty();
        let (pos, total) = self.active_buffer_state().undo_position();
        self.message = format!("{total} change(s); {label} #{pos}/{total}");
    }

    /// Navigate to an earlier buffer state chronologically (`g-`) — unlike
    /// plain `u`, this crosses into a branch a prior `u` + new edit
    /// abandoned.
    pub fn g_earlier(&mut self) -> bool {
        let old_text = self.buffer().to_string();
        match self.active_buffer_state_mut().undo_older() {
            Some(cursor) => {
                self.report_undo_nav(cursor, "g-");
                self.shift_decor_across_undo_nav(&old_text);
                true
            }
            None => false,
        }
    }

    /// Navigate to a later buffer state chronologically (`g+`).
    pub fn g_later(&mut self) -> bool {
        let old_text = self.buffer().to_string();
        match self.active_buffer_state_mut().undo_newer() {
            Some(cursor) => {
                self.report_undo_nav(cursor, "g+");
                self.shift_decor_across_undo_nav(&old_text);
                true
            }
            None => false,
        }
    }

    /// `:earlier {count}` / `:earlier {N}[smhd]`. `spec` is either a
    /// plain count (steps, like `count` repeated `g-` presses) or a
    /// `{N}[smhd]` time offset (seconds/minutes/hours/days) — see `:h
    /// :earlier`. Returns an error message for a malformed `spec`.
    pub fn ex_earlier(&mut self, spec: &str) -> Result<(), String> {
        self.ex_earlier_later(spec, true)
    }

    /// `:later {count}` / `:later {N}[smhd]` — see [`Self::ex_earlier`].
    pub fn ex_later(&mut self, spec: &str) -> Result<(), String> {
        self.ex_earlier_later(spec, false)
    }

    fn ex_earlier_later(&mut self, spec: &str, earlier: bool) -> Result<(), String> {
        let spec = spec.trim();
        let label = if earlier { "earlier" } else { "later" };
        let old_text = self.buffer().to_string();
        if let Some(cutoff) = parse_undo_time_spec(spec) {
            let bs = self.active_buffer_state_mut();
            let result = if earlier {
                bs.undo_at_or_before(cutoff)
            } else {
                bs.undo_at_or_after(cutoff)
            };
            match result {
                Some(cursor) => {
                    self.report_undo_nav(cursor, label);
                    self.shift_decor_across_undo_nav(&old_text);
                }
                None => self.message = "Already at oldest change".to_string(),
            }
            return Ok(());
        }
        let count: usize = if spec.is_empty() {
            1
        } else {
            spec.parse()
                .map_err(|_| format!("E475: Invalid argument: {spec}"))?
        };
        // Step directly via `undo_older`/`undo_newer` rather than delegating
        // to `g_earlier`/`g_later` — those hardcode the `"g-"`/`"g+"` label
        // in their own `report_undo_nav` call, which would make `:earlier`/
        // `:later` print a `g-`/`g+` status message instead of using
        // `label` (computed above from the ex command actually invoked).
        let mut last_cursor = None;
        for _ in 0..count {
            let bs = self.active_buffer_state_mut();
            let stepped = if earlier {
                bs.undo_older()
            } else {
                bs.undo_newer()
            };
            match stepped {
                Some(cursor) => last_cursor = Some(cursor),
                None => break,
            }
        }
        match last_cursor {
            Some(cursor) => {
                self.report_undo_nav(cursor, label);
                self.shift_decor_across_undo_nav(&old_text);
            }
            None => {
                self.message = if earlier {
                    "Already at oldest change".to_string()
                } else {
                    "Already at newest change".to_string()
                };
            }
        }
        Ok(())
    }

    /// Check if undo is available.
    #[allow(dead_code)]
    pub fn can_undo(&self) -> bool {
        self.active_buffer_state().can_undo()
    }

    /// Check if redo is available.
    #[allow(dead_code)]
    pub fn can_redo(&self) -> bool {
        self.active_buffer_state().can_redo()
    }

    /// Undo all changes on the current line (U command). Returns true if undo was performed.
    #[allow(dead_code)]
    pub fn undo_line(&mut self) -> bool {
        let current_line = self.view().cursor.line;
        let cursor = self.view().cursor;

        if let Some(restored_cursor) = self
            .active_buffer_state_mut()
            .undo_line(current_line, cursor)
        {
            self.view_mut().cursor = restored_cursor;
            self.clamp_cursor_col();
            self.message = "Line restored".to_string();
            true
        } else {
            // Silently do nothing — no "no changes" message, matching the behaviour of u
            // when there's nothing to undo (which shows "Already at oldest change" only once).
            false
        }
    }

    /// Save the current line state before modification (for U command)
    pub fn save_line_for_undo(&mut self) {
        let current_line = self.view().cursor.line;
        self.active_buffer_state_mut()
            .save_line_for_undo(current_line);
    }

    /// The local-history settings for one save or reload, as
    /// [`BufferState::save`] / [`BufferState::reload_from_disk`] take them.
    pub(crate) fn local_history_config(&self) -> LocalHistoryConfig {
        LocalHistoryConfig {
            enabled: self.settings.localhistory,
            max_entries: self.settings.localhistorymaxentries,
            max_file_size: (self.settings.localhistorymaxfilesize as u64).saturating_mul(1024),
            dir: local_history::default_dir(),
        }
    }

    /// Replace the text of the buffer showing `target` with the local-history
    /// entry stored in `entry_file`, as one undoable, unsaved change — the
    /// `:LocalHistory` picker's confirm action. Opens `target` first when it
    /// isn't the active buffer; a file that no longer exists on disk opens
    /// as an empty new-file buffer, so the restored text can be saved back
    /// to its old path. Nothing is written to disk.
    pub(crate) fn restore_local_history(&mut self, target: &Path, entry_file: &Path) {
        let Some(text) = local_history::read_content(entry_file) else {
            self.message = "Local history entry could not be read".to_string();
            return;
        };
        let key = local_history::canonical_key(target);
        let active_matches = self
            .active_buffer_state()
            .file_path
            .as_deref()
            .is_some_and(|p| local_history::canonical_key(p) == key);
        if !active_matches {
            self.open_file_in_tab(target);
            let opened = self
                .active_buffer_state()
                .file_path
                .as_deref()
                .is_some_and(|p| local_history::canonical_key(p) == key);
            if !opened {
                return;
            }
        }
        self.escape_to_normal();
        let buf_id = self.active_buffer_id();
        if self.buffer().to_string() == text {
            self.message = "Buffer already matches that version".to_string();
            return;
        }
        self.start_undo_group_at(Cursor::default());
        let len = self.buffer().len_chars();
        if len > 0 {
            self.delete_with_undo(0, len);
        }
        if !text.is_empty() {
            self.insert_with_undo(0, &text);
        }
        self.view_mut().cursor = Cursor::default();
        self.finish_undo_group();
        let state = self.active_buffer_state_mut();
        state.dirty = true;
        state.update_syntax();
        self.lsp_dirty_buffers.insert(buf_id, true);
        self.clamp_views_to_buffer(buf_id);
        self.message = "Restored from local history (u to undo, :w to keep)".to_string();
    }

    /// Save the active buffer to its file.
    pub fn save(&mut self) -> Result<(), String> {
        // Keymaps scratch buffer: save content back to settings instead of disk
        if self.active_buffer_state().is_keymaps_buf {
            return self.save_keymaps_buffer();
        }
        // Registries scratch buffer: save content back to settings
        if self.active_buffer_state().is_registries_buf {
            return self.save_registries_buffer();
        }
        // Provider document buffer: push title/body back through
        // the bound provider's write command instead of disk.
        if self.active_buffer_state().tool_document.is_some() {
            return self.save_tool_document_buffer();
        }
        // Review verdict composer buffer: report the verdict
        // through the bound provider's verdict command instead of disk.
        if self.active_buffer_state().review_verdict.is_some() {
            return self.save_review_verdict_buffer();
        }
        // Plugin-owned write: a plugin claimed this buffer's writes via
        // `vimcode.buffer.set_write_handler` (the oil.nvim pattern — a scratch
        // buffer whose ":w" means "apply my edits", not "write these lines to
        // a file"). The plugin owns persistence entirely; the normal disk-write
        // path below never runs.
        let active_id = self.active_buffer_id();
        if self
            .plugin_manager
            .as_ref()
            .is_some_and(|pm| pm.has_write_handler(active_id.0 as i64))
        {
            return self.run_plugin_write_handler(active_id);
        }

        // Promote preview on save
        self.preview_tab_promote(active_id);
        let state = self.active_buffer_state_mut();
        if let Some(ref path) = state.file_path.clone() {
            let path_str = path.to_string_lossy().into_owned();
            // BufWritePre fires *before* the write — unlike `save`/
            // `BufWrite` below, which both fire after (kept exactly as-is
            // for back-compat: shipped extensions rely on "the file is
            // already on disk" at that point).
            self.plugin_event("BufWritePre", &path_str);
            let local_history = self.local_history_config();
            let state = self.active_buffer_state_mut();
            match state.save(&local_history) {
                Ok(line_count) => {
                    let rel = self.copy_relative_path(path);
                    self.message = format!("\"{}\" {}L written", rel, line_count);
                    // Refresh git diff after save
                    let id = self.active_buffer_id();
                    self.refresh_git_diff(id);
                    self.compute_diff();
                    self.lsp_did_save(id);
                    // Delete swap file — content is safely on disk now.
                    self.swap_delete_for_buffer(id);
                    self.swap_write_needed.remove(&id);
                    self.plugin_event("save", &path_str);
                    self.plugin_event("BufWrite", &path_str);
                    Ok(())
                }
                Err(e) => {
                    self.message = format!("Error writing {}: {}", path.display(), e);
                    Err(self.message.clone())
                }
            }
        } else {
            self.message = "No file name".to_string();
            Err(self.message.clone())
        }
    }

    /// Run a plugin's `vimcode.buffer.set_write_handler` callback instead of
    /// writing `buf_id` to disk. Fires `BufWritePre` first, same as
    /// the normal disk-write path, so a `BufWritePre` hook sees the same
    /// "about to be written" moment either way. On success, clears `dirty`
    /// (there is no `vim.bo.modified`-equivalent Lua setter yet for the
    /// callback to do this itself) and leaves `self.message` for the
    /// callback to set via `vimcode.message`.
    fn run_plugin_write_handler(&mut self, buf_id: BufferId) -> Result<(), String> {
        let path_str = self
            .buffer_manager
            .get(buf_id)
            .and_then(|s| s.file_path.clone())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.plugin_event("BufWritePre", &path_str);
        let ctx = self.make_plugin_ctx(false);
        let Some((found, ctx)) =
            self.with_plugin_dispatch(|pm| pm.call_write_handler(buf_id.0 as i64, ctx))
        else {
            self.message = "no live editor for plugin write handler".to_string();
            return Err(self.message.clone());
        };
        self.apply_plugin_ctx(ctx);
        if found {
            if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                state.dirty = false;
            }
            Ok(())
        } else {
            self.message = "plugin write handler vanished".to_string();
            Err(self.message.clone())
        }
    }

    /// Save `buffer_id`'s current content back to its file path, refreshing
    /// the same secondary state a normal `:w` on the active buffer does
    /// (git diff, LSP `didSave`, swap-file cleanup, `save`/`BufWrite`
    /// plugin events) — but parameterized by buffer id instead of assuming
    /// the active buffer/window, so a background write can drive it without
    /// switching windows first.
    ///
    /// Deliberately a thin sibling of [`Self::save`] rather than a
    /// refactor of it: `save()` also handles the keymaps/registries scratch
    /// buffers and writes into `self.message`, neither of which apply to a
    /// background write a caller wants to report through its own channel.
    pub(crate) fn save_buffer_by_id(&mut self, buffer_id: BufferId) -> Result<(), String> {
        let path = self
            .buffer_manager
            .get(buffer_id)
            .and_then(|s| s.file_path.clone())
            .ok_or_else(|| "no file name".to_string())?;
        let local_history = self.local_history_config();
        let state = self
            .buffer_manager
            .get_mut(buffer_id)
            .ok_or_else(|| "buffer no longer exists".to_string())?;
        state
            .save(&local_history)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        self.refresh_git_diff(buffer_id);
        self.lsp_did_save(buffer_id);
        self.swap_delete_for_buffer(buffer_id);
        self.swap_write_needed.remove(&buffer_id);
        let path_str = path.to_string_lossy().into_owned();
        self.plugin_event("save", &path_str);
        self.plugin_event("BufWrite", &path_str);
        Ok(())
    }

    /// Check all open buffers for external file modifications.
    ///
    /// For each buffer with a file path, compare the on-disk mtime against the
    /// stored mtime.  If the file has changed:
    /// - Clean buffers with `autoread` enabled: silently reload.
    /// - Dirty buffers (or `autoread` disabled): show a one-time warning.
    ///
    /// Call this from the UI backend on window focus gain or periodic tick.
    /// Returns `true` if any buffer was reloaded or a warning was shown.
    /// Pull every window showing `buf_id` back inside the buffer's current
    /// extent (cursor, extra cursors and scroll), after its text was replaced.
    pub(crate) fn clamp_views_to_buffer(&mut self, buf_id: BufferId) {
        let Some(state) = self.buffer_manager.get(buf_id) else {
            return;
        };
        let last_line = state.buffer.len_lines().saturating_sub(1);
        let line_len: Vec<usize> = (0..=last_line)
            .map(|l| state.buffer.line_len_chars(l))
            .collect();
        let clamp = |c: &mut Cursor| {
            c.line = c.line.min(last_line);
            let len = line_len[c.line];
            let has_nl = len > 0 && c.line < last_line;
            let max_col = if has_nl { len - 1 } else { len }.saturating_sub(1);
            c.col = c.col.min(max_col);
        };
        for w in self.windows.values_mut().filter(|w| w.buffer_id == buf_id) {
            clamp(&mut w.view.cursor);
            w.view.extra_cursors.iter_mut().for_each(clamp);
            w.view.scroll_top = w.view.scroll_top.min(last_line);
        }
    }

    pub fn check_file_changes(&mut self) -> bool {
        if !self.settings.autoread {
            return false;
        }
        let mut any_changed = false;

        // Collect buffer IDs and paths first to avoid borrow conflicts.
        let to_check: Vec<(BufferId, PathBuf, bool, bool, Option<std::time::SystemTime>)> = self
            .buffer_manager
            .iter()
            .filter_map(|(id, state)| {
                let path = state.file_path.as_ref()?.clone();
                Some((
                    *id,
                    path,
                    state.dirty,
                    state.file_change_warned,
                    state.file_mtime,
                ))
            })
            .collect();

        for (buf_id, path, is_dirty, already_warned, stored_mtime) in to_check {
            let disk_mtime = match std::fs::metadata(&path).and_then(|m| m.modified()) {
                Ok(t) => t,
                Err(_) => continue, // file deleted or inaccessible — ignore
            };

            let changed = match stored_mtime {
                Some(prev) => disk_mtime != prev,
                None => false, // no stored mtime (e.g. new buffer) — skip
            };

            if !changed {
                continue;
            }

            if is_dirty {
                // Buffer has unsaved changes — warn (once per external modification).
                if !already_warned {
                    if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                        state.file_change_warned = true;
                    }
                    let name = path.display();
                    self.message = format!(
                        "W12: Warning: File \"{}\" has changed since editing started. Use :e! to reload.",
                        name
                    );
                    any_changed = true;
                }
            } else {
                // Buffer is clean — silently reload.
                any_changed |= self.reload_changed_buffer(buf_id);
            }
        }
        any_changed
    }

    /// Replace a buffer's text with what is on disk, as one undoable step,
    /// and bring everything that depends on the text back in line with it:
    /// cursors and scroll in every window, the git gutter, the LSP server.
    /// Every reload goes through here, whatever asked for it.
    pub(crate) fn reload_buffer_from_disk(
        &mut self,
        buf_id: BufferId,
    ) -> std::io::Result<ReloadOutcome> {
        let undoreload = self.settings.undoreload;
        let local_history = self.local_history_config();
        let Some(state) = self.buffer_manager.get_mut(buf_id) else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        let outcome = state.reload_from_disk(undoreload, &local_history)?;
        self.clamp_views_to_buffer(buf_id);
        self.refresh_git_diff(buf_id);
        // semantic_tokens (which override tree-sitter for Rust) must be
        // refreshed against the new content. lsp_flush_changes clears the
        // cached tokens, sends notify_did_change, and re-requests them.
        self.lsp_dirty_buffers.insert(buf_id, true);
        Ok(outcome)
    }

    /// Reload a buffer because something outside vimcode changed its file,
    /// and say so. Returns `true` if the text changed: when the disk already
    /// matches the buffer (a bare `touch`, or vimcode's own save) nothing is
    /// reported.
    fn reload_changed_buffer(&mut self, buf_id: BufferId) -> bool {
        let hint = match self.reload_buffer_from_disk(buf_id) {
            Ok(ReloadOutcome::Replaced) => " (u to restore)",
            Ok(ReloadOutcome::ReplacedNoUndo) => "",
            Ok(ReloadOutcome::Unchanged) | Err(_) => return false,
        };
        let name = self
            .buffer_manager
            .get(buf_id)
            .and_then(|s| s.file_path.as_deref()?.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.message = format!("\"{}\" reloaded from disk{}", name, hint);
        true
    }

    /// Save the current buffer, optionally requesting LSP formatting first.
    ///
    /// When `format_on_save` is enabled and an LSP server supports formatting,
    /// this sends a formatting request and defers the actual disk save until the
    /// formatting response arrives (handled in `poll_lsp`).
    pub fn save_with_format(&mut self, quit_after: bool) -> Result<(), String> {
        // Check if we should format first.
        if self.settings.format_on_save && self.settings.lsp_enabled {
            self.ensure_lsp_manager();
            if let Some((path, _, _)) = self.lsp_cursor_position() {
                let tab_size = self.settings.tabstop as u32;
                let insert_spaces = self.settings.expand_tab;
                if let Some(mgr) = &mut self.lsp_manager {
                    if let Some(id) = mgr.request_formatting(&path, tab_size, insert_spaces) {
                        self.lsp_pending_formatting = Some(id);
                        self.format_on_save_pending = Some(self.active_buffer_id());
                        self.quit_after_format_save = quit_after;
                        self.message = "Formatting...".to_string();
                        return Ok(());
                    }
                }
            }
        }
        // No format-on-save — save immediately.
        let result = self.save();
        if quit_after && result.is_ok() {
            // Caller checks EngineAction — handled at call site.
        }
        result
    }

    // =======================================================================
    // Git integration
    // =======================================================================

    /// Refresh git diff markers and structured hunks for the given buffer.
    pub(crate) fn refresh_git_diff(&mut self, buffer_id: BufferId) {
        if let Some(path) = self
            .buffer_manager
            .get(buffer_id)
            .and_then(|s| s.file_path.clone())
        {
            let diff = git::compute_file_diff(&path);
            let hunks = git::compute_file_diff_hunks(&path);
            if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                state.git_diff = diff;
                state.diff_hunks = hunks;
            }
        }
    }

    // ─── Markdown Preview ─────────────────────────────────────────────────

    /// Open a read-only markdown preview buffer with the given content (vsplit).
    /// Returns the preview buffer ID.
    #[allow(dead_code)]
    pub fn open_markdown_preview(&mut self, content: &str, title: &str) -> BufferId {
        use crate::core::markdown::render_markdown;
        let rendered = render_markdown(content);
        let text = rendered.lines.join("\n");

        let buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&text).into();
            state.read_only = true;
            state.md_rendered = Some(rendered);
        }

        // Open in vsplit, then redirect new window to the preview buffer.
        // Reset cursor/scroll so the inherited view doesn't carry an
        // out-of-bounds cursor from the (potentially longer) source buffer.
        self.split_window(crate::core::window::SplitDirection::Vertical, None);
        {
            let win = self.active_window_mut();
            win.buffer_id = buf_id;
            win.view.cursor = crate::core::cursor::Cursor::default();
            win.view.scroll_top = 0;
            win.view.scroll_left = 0;
        }
        self.message = format!("[Preview] {title}");
        buf_id
    }

    /// Open a live-linked markdown preview of the active buffer (must be .md).
    pub fn open_markdown_preview_linked(&mut self) {
        use crate::core::markdown::render_markdown;
        let source_id = self.active_buffer_id();
        let source_win = self.active_window_id();
        let content = self.buffer().to_string();
        let title = self.active_buffer_state().display_name();

        let rendered = render_markdown(&content);
        let text = rendered.lines.join("\n");

        let buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&text).into();
            state.read_only = true;
            state.md_rendered = Some(rendered);
        }

        self.split_window(crate::core::window::SplitDirection::Vertical, None);
        let preview_win = self.active_window_id();
        // Reset cursor/scroll for the preview window (inherits original view).
        {
            let win = self.active_window_mut();
            win.buffer_id = buf_id;
            win.view.cursor = crate::core::cursor::Cursor::default();
            win.view.scroll_top = 0;
            win.view.scroll_left = 0;
        }
        self.md_preview_links.insert(buf_id, source_id);
        self.scroll_bind_pairs.push((source_win, preview_win));
        self.message = format!("[Preview] {title}");
    }

    /// Open a markdown preview in a new tab (not a vsplit). Used for extension
    /// READMEs and other standalone rendered markdown content.
    pub fn open_markdown_preview_in_tab(&mut self, content: &str, title: &str) -> BufferId {
        use crate::core::markdown::render_markdown;
        let rendered = render_markdown(content);
        let text = rendered.lines.join("\n");

        let buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&text).into();
            state.read_only = true;
            state.md_rendered = Some(rendered);
            state.scratch_name = Some(title.to_string());
        }

        // Open in a new tab (like open_file_in_tab).
        let window_id = self.new_window_id();
        let window = Window::new(window_id, buf_id);
        self.windows.insert(window_id, window);

        let tab_id = self.new_tab_id();
        let tab = Tab::new(tab_id, window_id);
        self.active_group_mut().tabs.push(tab);
        self.active_group_mut().active_tab = self.active_group().tabs.len() - 1;

        self.message = format!("[README] {title}");
        buf_id
    }

    /// Refresh any live markdown preview linked to the active source buffer.
    pub fn refresh_md_previews(&mut self) {
        use crate::core::markdown::render_markdown;
        let source_id = self.active_buffer_id();
        let content = match self.buffer_manager.get(source_id) {
            Some(s) => s.buffer.to_string(),
            None => return,
        };

        // Collect preview buf IDs linked to this source.
        let preview_ids: Vec<BufferId> = self
            .md_preview_links
            .iter()
            .filter(|(_, &src)| src == source_id)
            .map(|(&prev, _)| prev)
            .collect();

        if preview_ids.is_empty() {
            return;
        }

        let rendered = render_markdown(&content);
        let text = rendered.lines.join("\n");

        for prev_id in preview_ids {
            if let Some(state) = self.buffer_manager.get_mut(prev_id) {
                state.buffer.content = ropey::Rope::from_str(&text).into();
                state.md_rendered = Some(rendered.clone());
            }
        }
    }

    // =========================================================================
    // Netrw — in-buffer directory browser
    // =========================================================================

    /// Build a directory listing string for netrw.
    ///
    /// `exclude` is `Settings::explorer_exclude` — entries hidden regardless
    /// of `show_hidden`, so the netrw listing doesn't start with a
    /// `.git/` row now that `show_hidden_files` defaults on.
    pub(crate) fn netrw_build_listing(dir: &Path, show_hidden: bool, exclude: &[String]) -> String {
        let mut lines = Vec::new();
        lines.push(format!("\" {}/", dir.display()));
        lines.push("../".to_string());

        let entries = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) => {
                lines.push(format!("Error reading directory: {}", e));
                return lines.join("\n") + "\n";
            }
        };

        let mut dirs = Vec::new();
        let mut files = Vec::new();

        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if super::explorer_ops::explorer_is_excluded(&name, exclude) {
                continue;
            }
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                dirs.push(format!("{}/", name));
            } else {
                files.push(name);
            }
        }

        dirs.sort();
        files.sort();

        for d in dirs {
            lines.push(d);
        }
        for f in files {
            lines.push(f);
        }

        lines.join("\n") + "\n"
    }

    /// Open a netrw directory listing. Optionally split first.
    pub(crate) fn cmd_explore(
        &mut self,
        arg: Option<&str>,
        split: Option<SplitDirection>,
    ) -> EngineAction {
        // Resolve target directory
        let dir = if let Some(a) = arg {
            let p = Path::new(a);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.cwd.join(p)
            }
        } else if let Some(fp) = self.file_path().map(|p| p.to_path_buf()) {
            fp.parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| self.cwd.clone())
        } else {
            self.cwd.clone()
        };

        if !dir.is_dir() {
            self.message = format!("Not a directory: {}", dir.display());
            return EngineAction::Error;
        }

        // Split first if requested
        if let Some(direction) = split {
            self.split_window(direction, None);
        }

        // Create netrw buffer
        let listing = Self::netrw_build_listing(
            &dir,
            self.settings.show_hidden_files,
            &self.settings.explorer_exclude,
        );
        let buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&listing).into();
            state.read_only = true;
            state.netrw_dir = Some(dir);
        }

        // Point active window at the netrw buffer
        self.active_window_mut().buffer_id = buf_id;
        self.view_mut().cursor.line = 1; // skip header, land on ../
        self.view_mut().cursor.col = 0;

        EngineAction::None
    }

    /// Get the filesystem path for the entry at the cursor in a netrw buffer.
    pub(crate) fn netrw_entry_at_cursor(&self) -> Option<PathBuf> {
        let netrw_dir = self.active_buffer_state().netrw_dir.as_ref()?;
        let line_idx = self.cursor().line;
        if line_idx == 0 {
            return None; // header line
        }
        let line_text: String = self.buffer().content.line(line_idx).chars().collect();
        let entry = line_text.trim_end_matches('\n').trim();
        if entry.is_empty() {
            return None;
        }
        if entry == "../" {
            netrw_dir.parent().map(|p| p.to_path_buf())
        } else {
            Some(netrw_dir.join(entry))
        }
    }

    /// Activate (open) the netrw entry at cursor.
    pub(crate) fn netrw_activate_entry(&mut self) -> EngineAction {
        let path = match self.netrw_entry_at_cursor() {
            Some(p) => p,
            None => return EngineAction::None, // header line — no-op
        };

        if path.is_dir() {
            // Navigate into directory — reuse current buffer
            let listing = Self::netrw_build_listing(
                &path,
                self.settings.show_hidden_files,
                &self.settings.explorer_exclude,
            );
            let buf_id = self.active_buffer_id();
            if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                state.read_only = false; // temporarily allow write
                state.buffer.content = ropey::Rope::from_str(&listing).into();
                state.read_only = true;
                state.netrw_dir = Some(path);
            }
            self.view_mut().cursor.line = 1;
            self.view_mut().cursor.col = 0;
            self.view_mut().scroll_top = 0;
            EngineAction::None
        } else {
            // File — open in current window (replacing netrw buffer)
            let netrw_buf_id = self.active_buffer_id();
            let buf_id = match self.buffer_manager.open_file(&path) {
                Ok(id) => id,
                Err(e) => {
                    self.message = format!("Error: {}", e);
                    return EngineAction::Error;
                }
            };
            self.buffer_manager
                .apply_language_map(buf_id, &self.settings.language_map);
            self.buffer_manager.alternate_buffer = Some(netrw_buf_id);
            self.switch_window_buffer(buf_id);
            // Remove the netrw buffer if it's no longer shown in any window
            let still_used = self.windows.values().any(|w| w.buffer_id == netrw_buf_id);
            if !still_used {
                self.buffer_manager.remove(netrw_buf_id);
            }
            self.message = format!("\"{}\"", path.display());
            self.lsp_did_open(buf_id);
            EngineAction::None
        }
    }

    /// Navigate to parent directory in netrw.
    pub(crate) fn netrw_go_parent(&mut self) -> EngineAction {
        let netrw_dir = match self.active_buffer_state().netrw_dir.clone() {
            Some(d) => d,
            None => return EngineAction::None,
        };
        let parent = match netrw_dir.parent() {
            Some(p) => p.to_path_buf(),
            None => return EngineAction::None, // already at root
        };
        let listing = Self::netrw_build_listing(
            &parent,
            self.settings.show_hidden_files,
            &self.settings.explorer_exclude,
        );
        let buf_id = self.active_buffer_id();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.read_only = false;
            state.buffer.content = ropey::Rope::from_str(&listing).into();
            state.read_only = true;
            state.netrw_dir = Some(parent);
        }
        self.view_mut().cursor.line = 1;
        self.view_mut().cursor.col = 0;
        self.view_mut().scroll_top = 0;
        EngineAction::None
    }

    /// Open the git diff for the current file in a vertical split.
    pub(crate) fn cmd_git_diff(&mut self) -> EngineAction {
        // Ensure editor receives keys after opening diff.
        self.sc_has_focus = false;
        let path = match self.file_path().map(|p| p.to_path_buf()) {
            Some(p) => p,
            None => {
                self.message = "No file".to_string();
                return EngineAction::Error;
            }
        };
        match git::file_diff_text(&path) {
            Some(text) => {
                let buf_id = self.buffer_manager.create();
                if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                    state.buffer.content = ropey::Rope::from_str(&text).into();
                    state.source_file = Some(path.clone());
                }
                // Split vertically; the new window (now active) shares the original buffer.
                // Redirect it to the diff buffer without touching the original.
                // Reset cursor/scroll: the diff output is not the same length
                // as the original source file, so the inherited cursor may be
                // out of bounds.
                self.split_window(SplitDirection::Vertical, None);
                {
                    let win = self.active_window_mut();
                    win.buffer_id = buf_id;
                    win.view.cursor = crate::core::cursor::Cursor::default();
                    win.view.scroll_top = 0;
                    win.view.scroll_left = 0;
                }
                self.message = format!("Git diff: {}", path.display());
                EngineAction::None
            }
            None => {
                self.message = "No changes (clean working tree)".to_string();
                EngineAction::None
            }
        }
    }

    /// Open a VSCode-style side-by-side diff: HEAD (read-only) on the left,
    /// working copy (editable) on the right, with LCS diff coloring.
    ///
    /// If a diff split is already active, closes it first to avoid
    /// accumulating splits on repeated invocations.
    /// Clear `diff_label` on both buffers of a diff window pair.
    pub(crate) fn clear_diff_labels(&mut self, win_a: WindowId, win_b: WindowId) {
        for wid in [win_a, win_b] {
            if let Some(buf_id) = self.windows.get(&wid).map(|w| w.buffer_id) {
                if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                    state.diff_label = None;
                }
            }
        }
    }

    pub fn cmd_git_diff_split(&mut self, path: &Path) -> EngineAction {
        // Ensure editor receives keys after opening diff.
        self.sc_has_focus = false;
        // If a diff split is already active, tear it down first.
        if let Some((left_win, right_win)) = self.diff_window_pair.take() {
            self.diff_results.clear();
            self.clear_all_diff_alignment();
            self.scroll_bind_pairs
                .retain(|&(a, b)| !(a == left_win && b == right_win));
            // Clear the diff label on the working copy buffer.
            if let Some(right_buf) = self.windows.get(&right_win).map(|w| w.buffer_id) {
                if let Some(state) = self.buffer_manager.get_mut(right_buf) {
                    state.diff_label = None;
                }
            }
            // Close the HEAD (left) window + its scratch buffer.
            if self.windows.contains_key(&left_win) {
                let left_buf = self.windows[&left_win].buffer_id;
                self.windows.remove(&left_win);
                self.forget_closed_panel_window(left_win);
                self.prune_jump_list_windows(&[left_win]);
                // Remove from layout.
                let tab = self.active_tab_mut();
                if let Some(new_layout) = tab.layout.remove(left_win) {
                    tab.layout = new_layout;
                }
                // Delete the scratch buffer if nothing else references it.
                let still_used = self.windows.values().any(|w| w.buffer_id == left_buf);
                if !still_used {
                    let _ = self.buffer_manager.delete(left_buf, true);
                }
            }
            // Make sure we're focused on a valid window.
            if !self
                .active_tab()
                .layout
                .window_ids()
                .contains(&self.active_tab().active_window)
            {
                if let Some(first) = self.active_tab().layout.window_ids().first().copied() {
                    self.active_tab_mut().focus_window(first);
                }
            }
        }

        let repo_root = match git::find_repo_root(path) {
            Some(r) => r,
            None => {
                self.message = "Not in a git repository".to_string();
                return EngineAction::Error;
            }
        };
        let rel_path = match path.strip_prefix(&repo_root) {
            Ok(r) => r.to_string_lossy().to_string(),
            Err(_) => {
                self.message = "Cannot compute relative path".to_string();
                return EngineAction::Error;
            }
        };
        let head_content = match git::show_file_at_ref(&repo_root, "HEAD", &rel_path) {
            Some(c) => c,
            None => {
                self.message = "File has no HEAD version (untracked?)".to_string();
                return EngineAction::Error;
            }
        };

        // Open working copy in a new tab.
        self.new_tab(Some(path));
        let right_win = self.active_window_id();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());

        // Label the working copy tab.
        let right_buf_id = self.active_window().buffer_id;
        if let Some(state) = self.buffer_manager.get_mut(right_buf_id) {
            state.diff_label = Some(format!("{file_name} (Working Tree)"));
        }

        // Create scratch buffer with HEAD content.
        let head_buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(head_buf_id) {
            state.buffer.content = ropey::Rope::from_str(&head_content).into();
            state.read_only = true;
            state.scratch_name = Some(format!("{file_name} (HEAD)"));
            // Set syntax highlighting to match the file type.
            if let Some(syn) = crate::core::syntax::Syntax::new_from_path_with_overrides(
                path.to_str(),
                Some(&self.highlight_overrides),
            ) {
                state.syntax = Some(syn);
            }
            state.update_syntax();
        }

        // Split: new window (left) gets HEAD buffer.
        // Reset cursor/scroll on left_win: it inherits the view from right_win,
        // but HEAD content may differ in length (lines added/removed since HEAD).
        self.split_window(SplitDirection::Vertical, None);
        let left_win = self.active_window_id();
        {
            let win = self.active_window_mut();
            win.buffer_id = head_buf_id;
            win.view.cursor = crate::core::cursor::Cursor::default();
            win.view.scroll_top = 0;
            win.view.scroll_left = 0;
        }

        // Focus the right (working copy) window.
        let tab = self.active_tab_mut();
        tab.focus_window(right_win);

        // Bind scroll and set up diff.
        self.scroll_bind_pairs.push((left_win, right_win));
        self.diff_window_pair = Some((left_win, right_win));
        self.compute_diff();
        self.diff_unchanged_hidden = true;
        self.diff_apply_folds();
        self.diff_jump_to_first_change(left_win, right_win);

        // Refresh git diff on working copy for gutter markers.
        let right_buf_id = self
            .windows
            .get(&right_win)
            .map(|w| w.buffer_id)
            .unwrap_or(head_buf_id);
        self.refresh_git_diff(right_buf_id);

        self.message = format!("Diff split: {}", path.display());
        EngineAction::None
    }

    /// Resolve the currently selected SC item and, for files with a HEAD
    /// version, kick off a background `git show` so the sidebar can repaint
    /// the selection highlight without blocking. For untracked/new files,
    /// worktree switches and log entries the action runs inline.
    /// Returns `true` if the action was fully handled synchronously (the
    /// caller should give focus back to the editor), `false` if a background
    /// diff was requested (the caller should keep SC focus and poll later).
    /// Poll for a completed background diff request. Returns `true` when
    /// new results arrived and a redraw is needed.
    pub fn poll_sc_diff(&mut self) -> bool {
        let (abs_path, head_content) = match self.sc_diff_rx {
            Some(ref rx) => match rx.try_recv() {
                Ok(r) => r,
                Err(_) => return false,
            },
            None => return false,
        };
        self.sc_diff_rx = None;
        let right_win = match self.sc_diff_pending_win.take() {
            Some(w) => w,
            None => return false,
        };

        // If the pre-opened window was closed before the thread finished, bail.
        if !self.windows.contains_key(&right_win) {
            return false;
        }

        if head_content.is_empty() {
            // No HEAD version — the tab is already open, nothing more to do.
            return true;
        }

        // Add the HEAD split to the already-open tab.
        self.sc_apply_diff_split(right_win, &abs_path, &head_content);
        // Restore SC panel focus so the user can keep navigating.
        self.sc_has_focus = true;
        true
    }

    /// Add the HEAD side of a diff split to a tab that already has the
    /// working copy open in `right_win`.
    pub(crate) fn sc_apply_diff_split(
        &mut self,
        right_win: WindowId,
        path: &Path,
        head_content: &str,
    ) {
        // Tear down any existing diff split.
        if let Some((left_win, old_right)) = self.diff_window_pair.take() {
            self.diff_results.clear();
            self.clear_all_diff_alignment();
            self.scroll_bind_pairs
                .retain(|&(a, b)| !(a == left_win && b == old_right));
            self.clear_diff_labels(left_win, old_right);
            if self.windows.contains_key(&left_win) {
                let left_buf = self.windows[&left_win].buffer_id;
                self.windows.remove(&left_win);
                self.forget_closed_panel_window(left_win);
                self.prune_jump_list_windows(&[left_win]);
                let tab = self.active_tab_mut();
                if let Some(new_layout) = tab.layout.remove(left_win) {
                    tab.layout = new_layout;
                }
                let still_used = self.windows.values().any(|w| w.buffer_id == left_buf);
                if !still_used {
                    let _ = self.buffer_manager.delete(left_buf, true);
                }
            }
            if !self
                .active_tab()
                .layout
                .window_ids()
                .contains(&self.active_tab().active_window)
            {
                if let Some(first) = self.active_tab().layout.window_ids().first().copied() {
                    self.active_tab_mut().focus_window(first);
                }
            }
        }

        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());

        // Ensure the right_win's tab is active so the split lands there.
        // Find the group+tab containing right_win and activate them.
        let target = self.editor_groups.iter().find_map(|(&gid, group)| {
            group
                .tabs
                .iter()
                .enumerate()
                .find(|(_, tab)| tab.layout.window_ids().contains(&right_win))
                .map(|(ti, _)| (gid, ti))
        });
        if let Some((gid, ti)) = target {
            self.active_group = gid;
            self.active_group_mut().active_tab = ti;
            self.active_tab_mut().focus_window(right_win);
        }

        // Create scratch buffer with HEAD content.
        let head_buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(head_buf_id) {
            state.buffer.content = ropey::Rope::from_str(head_content).into();
            state.read_only = true;
            state.scratch_name = Some(format!("{file_name} (HEAD)"));
            if let Some(syn) = crate::core::syntax::Syntax::new_from_path_with_overrides(
                path.to_str(),
                Some(&self.highlight_overrides),
            ) {
                state.syntax = Some(syn);
            }
            state.update_syntax();
        }

        // Split: new window (left) gets HEAD buffer.
        // Reset cursor/scroll for the same reason as cmd_diffsplit above.
        self.split_window(SplitDirection::Vertical, None);
        let left_win = self.active_window_id();
        {
            let win = self.active_window_mut();
            win.buffer_id = head_buf_id;
            win.view.cursor = crate::core::cursor::Cursor::default();
            win.view.scroll_top = 0;
            win.view.scroll_left = 0;
        }

        // Focus the right (working copy) window.
        let tab = self.active_tab_mut();
        tab.focus_window(right_win);

        // Bind scroll and set up diff.
        self.scroll_bind_pairs.push((left_win, right_win));
        self.diff_window_pair = Some((left_win, right_win));
        self.compute_diff();
        self.diff_unchanged_hidden = true;
        self.diff_apply_folds();
        self.diff_jump_to_first_change(left_win, right_win);

        let right_buf_id = self
            .windows
            .get(&right_win)
            .map(|w| w.buffer_id)
            .unwrap_or(head_buf_id);
        self.refresh_git_diff(right_buf_id);
        self.message = format!("Diff split: {}", path.display());
    }

    /// Open a side-by-side diff for a file at a specific commit vs its parent.
    /// Both sides are read-only scratch buffers showing `hash~1` (left) and `hash` (right).
    pub fn open_commit_file_diff(&mut self, hash: &str, rel_path: &str) {
        let git_root = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let file_name = std::path::Path::new(rel_path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| rel_path.to_string());
        let short = &hash[..hash.len().min(8)];

        // Fetch "after" (the commit) and "before" (parent commit)
        let after = git::show_file_at_ref(&git_root, hash, rel_path).unwrap_or_default();
        let parent_ref = format!("{hash}~1");
        let before = git::show_file_at_ref(&git_root, &parent_ref, rel_path).unwrap_or_default();

        // If both are empty, nothing to show
        if after.is_empty() && before.is_empty() {
            self.message = format!("No content for {rel_path} at {short}");
            return;
        }

        // Create "after" buffer (right pane)
        let right_buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(right_buf_id) {
            state.buffer.content = ropey::Rope::from_str(&after).into();
            state.read_only = true;
            state.scratch_name = Some(format!("{file_name} ({short})"));
            state.diff_label = Some(format!("{file_name} ({short})"));
            if let Some(syn) = crate::core::syntax::Syntax::new_from_path_with_overrides(
                Some(rel_path),
                Some(&self.highlight_overrides),
            ) {
                state.syntax = Some(syn);
                state.update_syntax();
            }
        }

        // Open in a new tab
        self.new_tab(None);
        let right_win = self.active_window_id();
        self.active_window_mut().buffer_id = right_buf_id;
        self.active_window_mut().view.cursor = crate::core::cursor::Cursor::default();

        // Create "before" buffer (left pane)
        let left_buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(left_buf_id) {
            state.buffer.content = ropey::Rope::from_str(&before).into();
            state.read_only = true;
            state.scratch_name = Some(format!("{file_name} ({short}~1)"));
            if let Some(syn) = crate::core::syntax::Syntax::new_from_path_with_overrides(
                Some(rel_path),
                Some(&self.highlight_overrides),
            ) {
                state.syntax = Some(syn);
                state.update_syntax();
            }
        }

        // Split vertically — new window (left) gets the "before" buffer.
        // Reset cursor/scroll so the inherited view is valid for left_buf_id.
        self.split_window(SplitDirection::Vertical, None);
        let left_win = self.active_window_id();
        {
            let win = self.active_window_mut();
            win.buffer_id = left_buf_id;
            win.view.cursor = crate::core::cursor::Cursor::default();
            win.view.scroll_top = 0;
            win.view.scroll_left = 0;
        }

        // Focus the right (after) window
        self.active_tab_mut().focus_window(right_win);

        // Bind scroll and compute diff
        self.scroll_bind_pairs.push((left_win, right_win));
        self.diff_window_pair = Some((left_win, right_win));
        self.compute_diff();
        self.diff_unchanged_hidden = true;
        self.diff_apply_folds();
        self.diff_jump_to_first_change(left_win, right_win);
        self.message = format!("Diff: {} @ {}", rel_path, short);
    }

    /// Jump to the next changed region below the cursor.
    /// When the buffer has outstanding in-buffer agent-review hunks:
    /// navigates those exclusively. Otherwise, on real files:
    /// uses `git_diff` markers. On diff buffers: searches for `@@`
    /// headers. In two-window diff mode: uses `diff_results` for
    /// navigation.
    pub fn jump_next_hunk(&mut self) {
        if let Some((a, b)) = self.diff_window_pair {
            let active = self.active_window_id();
            if active == a || active == b {
                self.diff_jump_next();
                return;
            }
        }
        let cur = self.view().cursor.line;
        let bid = self.active_window().buffer_id;
        let git_diff = &self.buffer_manager.get(bid).map(|s| &s.git_diff);
        let has_git = git_diff.is_some_and(|d| !d.is_empty());

        if self.has_inline_review_hunks(bid) {
            // Outstanding agent hunks take priority over the raw
            // `git diff HEAD` markers: for any git-tracked file the agent
            // just edited, `git_diff` is non-empty too (it's the union of
            // *every* uncommitted turn's changes against HEAD), so an
            // unconditional `if has_git` would own `]c`/`[c` and make the
            // in-buffer review navigation unreachable in the ordinary case
            // this feature targets. The in-buffer review hunks are scoped
            // to the *current* outstanding checkpoint and are the more
            // precise source of truth while a review is active, so once
            // this buffer has any (`has_inline_review_hunks`), review
            // navigation owns `]c`/`[c` for it exclusively — falling
            // through to `has_git` here would silently mix two sources
            // that can disagree about hunk boundaries.
            if let Some(line) = self.next_inline_review_hunk_line(bid, cur) {
                self.view_mut().cursor.line = line;
                self.view_mut().cursor.col = 0;
                self.scroll_cursor_center();
            } else {
                self.message = "No more hunks".to_string();
            }
        } else if has_git {
            // Navigate using git_diff markers on real files.
            let gd = self.buffer_manager.get(bid).unwrap();
            let total = gd.git_diff.len();
            // Skip past the current changed region, then find the next one.
            let mut i = cur + 1;
            // Skip lines that are part of the same changed region as the cursor.
            while i < total
                && gd.git_diff.get(cur).copied().flatten().is_some()
                && gd.git_diff.get(i).copied().flatten().is_some()
            {
                i += 1;
            }
            // Find the next changed line.
            while i < total {
                if gd.git_diff[i].is_some() {
                    self.view_mut().cursor.line = i;
                    self.view_mut().cursor.col = 0;
                    self.scroll_cursor_center();
                    return;
                }
                i += 1;
            }
            self.message = "No more hunks".to_string();
        } else {
            // Fallback: search for @@ headers in diff buffers.
            let start = cur + 1;
            let total = self.buffer().len_lines();
            for i in start..total {
                let line: String = self.buffer().content.line(i).chars().collect();
                if line.starts_with("@@") {
                    self.view_mut().cursor.line = i;
                    self.view_mut().cursor.col = 0;
                    return;
                }
            }
            self.message = "No more hunks".to_string();
        }
    }

    /// Whether `bid` has any outstanding in-buffer review hunks
    /// (`Engine::acp_inline_review_hunks`) right now. `]c`/`[c`
    /// (`jump_next_hunk`/`jump_prev_hunk`) gate on this *before* looking at
    /// `git_diff` — see the comment in `jump_next_hunk` for why the two
    /// sources can't just be tried in fallback order.
    fn has_inline_review_hunks(&self, bid: BufferId) -> bool {
        let Some(path) = self
            .buffer_manager
            .get(bid)
            .and_then(|s| s.file_path.clone())
        else {
            return false;
        };
        !self
            .acp_inline_review_hunks(&path.to_string_lossy())
            .is_empty()
    }

    /// `]c`/`[c` fallback: the 0-based buffer line of the first
    /// in-buffer-review hunk (`Engine::acp_inline_review_hunks`) whose
    /// right-side start is strictly after/before `cur` — `None` when this
    /// buffer has no file path, no outstanding hunks, or no hunk on the
    /// requested side.
    fn next_inline_review_hunk_line(&self, bid: BufferId, cur: usize) -> Option<usize> {
        let path = self.buffer_manager.get(bid)?.file_path.clone()?;
        let hunks = self.acp_inline_review_hunks(&path.to_string_lossy());
        hunks
            .iter()
            .map(|h| h.right_start.saturating_sub(1))
            .filter(|&start| start > cur)
            .min()
    }

    /// The previous-direction twin of [`Self::next_inline_review_hunk_
    /// line`].
    fn prev_inline_review_hunk_line(&self, bid: BufferId, cur: usize) -> Option<usize> {
        let path = self.buffer_manager.get(bid)?.file_path.clone()?;
        let hunks = self.acp_inline_review_hunks(&path.to_string_lossy());
        hunks
            .iter()
            .map(|h| h.right_start.saturating_sub(1))
            .filter(|&start| start < cur)
            .max()
    }

    /// Jump to the previous changed region above the cursor.
    /// When the buffer has outstanding in-buffer agent-review hunks:
    /// navigates those exclusively. Otherwise, on real files:
    /// uses `git_diff` markers. On diff buffers: searches for `@@`
    /// headers. In two-window diff mode: uses `diff_results` for
    /// navigation.
    pub fn jump_prev_hunk(&mut self) {
        if let Some((a, b)) = self.diff_window_pair {
            let active = self.active_window_id();
            if active == a || active == b {
                self.diff_jump_prev();
                return;
            }
        }
        let cur = self.view().cursor.line;
        let bid = self.active_window().buffer_id;
        let git_diff = &self.buffer_manager.get(bid).map(|s| &s.git_diff);
        let has_git = git_diff.is_some_and(|d| !d.is_empty());

        if self.has_inline_review_hunks(bid) {
            // See the matching comment in `jump_next_hunk`: outstanding
            // in-buffer review hunks own `]c`/`[c` exclusively rather than
            // falling through to the raw `git_diff` markers.
            if let Some(line) = self.prev_inline_review_hunk_line(bid, cur) {
                self.view_mut().cursor.line = line;
                self.view_mut().cursor.col = 0;
                self.scroll_cursor_center();
            } else {
                self.message = "No more hunks".to_string();
            }
        } else if has_git {
            let gd = self.buffer_manager.get(bid).unwrap();
            // Skip backwards past the current changed region.
            let mut i = cur.saturating_sub(1);
            while i > 0
                && gd.git_diff.get(cur).copied().flatten().is_some()
                && gd.git_diff.get(i).copied().flatten().is_some()
            {
                i -= 1;
            }
            // Find the previous changed line.
            loop {
                if gd.git_diff.get(i).copied().flatten().is_some() {
                    // Walk backwards to the start of this changed region.
                    while i > 0 && gd.git_diff.get(i - 1).copied().flatten().is_some() {
                        i -= 1;
                    }
                    self.view_mut().cursor.line = i;
                    self.view_mut().cursor.col = 0;
                    self.scroll_cursor_center();
                    return;
                }
                if i == 0 {
                    break;
                }
                i -= 1;
            }
            self.message = "No more hunks".to_string();
        } else {
            for i in (0..cur).rev() {
                let line: String = self.buffer().content.line(i).chars().collect();
                if line.starts_with("@@") {
                    self.view_mut().cursor.line = i;
                    self.view_mut().cursor.col = 0;
                    return;
                }
            }
            self.message = "No more hunks".to_string();
        }
    }

    /// Toggle inline git blame annotations for the current buffer.
    pub fn toggle_inline_blame(&mut self) {
        if self.blame_annotations_active {
            self.line_annotations.clear();
            self.blame_annotations_active = false;
            self.editor_hover_content.clear();
            self.blame_rx = None;
            self.message = "Inline blame off".to_string();
            return;
        }
        let file = match self.file_path() {
            Some(p) => p.to_path_buf(),
            None => {
                self.message = "No file".to_string();
                return;
            }
        };
        let repo_root = match crate::core::git::find_repo_root(&file) {
            Some(r) => r,
            None => {
                self.message = "Not a git repository".to_string();
                return;
            }
        };
        // Get buffer contents for unsaved changes.
        let bid = self.active_window().buffer_id;
        let buf_content = if self
            .buffer_manager
            .get(bid)
            .map(|s| s.dirty)
            .unwrap_or(false)
        {
            self.buffer_manager.get(bid).map(|s| {
                let rope = &s.buffer.content;
                let mut text = String::new();
                for i in 0..rope.len_lines() {
                    text.push_str(&rope.line(i).to_string());
                }
                text
            })
        } else {
            None
        };
        // Spawn blame on a background thread to avoid blocking the UI.
        let (tx, rx) = std::sync::mpsc::channel();
        let repo = repo_root.clone();
        let f = file.clone();
        std::thread::spawn(move || {
            let entries =
                crate::core::git::blame_file_structured(&repo, &f, buf_content.as_deref());
            let _ = tx.send(entries);
        });
        self.blame_rx = Some(rx);
        self.message = "Loading blame…".to_string();
    }

    /// Poll for async blame results. Call from backend event loops.
    /// Returns true if blame data was applied (triggers redraw).
    pub fn poll_blame(&mut self) -> bool {
        let entries = match self.blame_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            Some(e) => e,
            None => return false,
        };
        self.blame_rx = None;
        if entries.is_empty() {
            self.message = "git blame returned no data".to_string();
            return true;
        }
        // Find repo root for commit URL generation.
        let repo_root = self
            .file_path()
            .and_then(|p| crate::core::git::find_repo_root(p));
        self.line_annotations.clear();
        self.editor_hover_content.clear();
        for (i, info) in entries.iter().enumerate() {
            if info.not_committed {
                self.line_annotations.insert(i, "Not committed".to_string());
            } else {
                self.line_annotations.insert(
                    i,
                    format!("{}, {} — {}", info.author, info.relative_date, info.message),
                );
                // Build GitLens-style rich hover markdown.
                let hash = &info.hash;
                let url = repo_root
                    .as_ref()
                    .map(|r| crate::core::git::commit_url(r, hash))
                    .unwrap_or(None);
                let abs_date = crate::core::git::epoch_to_absolute(info.timestamp, info.tz_offset);
                let hash_link = if let Some(ref u) = url {
                    format!("[`{}`]({})", hash, u)
                } else {
                    format!("`{}`", hash)
                };
                let md = format!(
                    "**{}**, {} ({})\n\n{}\n\n---\n\n{}",
                    info.author, info.relative_date, abs_date, info.message, hash_link
                );
                self.editor_hover_content.insert(i, md);
            }
        }
        self.blame_annotations_active = true;
        self.message = format!("Inline blame on ({} lines)", entries.len());
        true
    }

    /// Open the diff peek popup for the hunk under the cursor on the current buffer.
    pub fn open_diff_peek(&mut self) {
        let bid = self.active_window().buffer_id;
        let cursor_line = self.view().cursor.line;
        let hunks = match self.buffer_manager.get(bid) {
            Some(s) => s.diff_hunks.clone(),
            None => {
                self.message = "No diff data".to_string();
                return;
            }
        };
        if hunks.is_empty() {
            self.message = "No changes in this file".to_string();
            return;
        }
        let idx = match git::hunk_for_line(&hunks, cursor_line) {
            Some(i) => i,
            None => {
                self.message = "No hunk at cursor".to_string();
                return;
            }
        };
        let h = &hunks[idx];
        self.diff_peek = Some(DiffPeekState {
            hunk_index: idx,
            anchor_line: cursor_line,
            hunk_lines: h.hunk.lines.clone(),
            file_header: h.file_header.clone(),
            hunk: h.hunk.clone(),
        });
    }

    /// Close the diff peek popup.
    pub fn close_diff_peek(&mut self) {
        self.diff_peek = None;
    }

    /// Revert the hunk shown in the diff peek popup.
    pub(crate) fn diff_peek_revert(&mut self) {
        let peek = match self.diff_peek.take() {
            Some(p) => p,
            None => return,
        };
        let bid = self.active_window().buffer_id;
        let path = match self
            .buffer_manager
            .get(bid)
            .and_then(|s| s.file_path.clone())
        {
            Some(p) => p,
            None => {
                self.message = "No file path".to_string();
                return;
            }
        };
        let dir = match path.parent() {
            Some(d) => d.to_path_buf(),
            None => return,
        };
        // Best-effort: copy the on-disk text about to be thrown away into
        // local history before reverting, same as a Source Control
        // discard (`Engine::sc_discard_file`). A capture failure never
        // blocks the revert here — there is no confirmation dialog on
        // this path to redirect to.
        if self.local_history_active() {
            let _ = self.capture_before_discard(std::slice::from_ref(&path), true);
        }
        match git::revert_hunk(&dir, &peek.file_header, &peek.hunk) {
            Ok(()) => {
                // Reload buffer contents from disk, through the undo tree
                // like any other reload, so `u` can bring the hunk back
                // rather than swapping `buffer.content` directly.
                let _ = self.reload_buffer_from_disk(bid);
                self.compute_diff();
                self.message = "Hunk reverted".to_string();
            }
            Err(e) => {
                self.message = format!("Revert failed: {e}");
            }
        }
    }

    /// Stage the hunk shown in the diff peek popup.
    pub(crate) fn diff_peek_stage(&mut self) {
        let peek = match self.diff_peek.take() {
            Some(p) => p,
            None => return,
        };
        let bid = self.active_window().buffer_id;
        let path = match self
            .buffer_manager
            .get(bid)
            .and_then(|s| s.file_path.clone())
        {
            Some(p) => p,
            None => {
                self.message = "No file path".to_string();
                return;
            }
        };
        let dir = match git::find_repo_root(&path) {
            Some(d) => d,
            None => {
                self.message = "Not a git repository".to_string();
                return;
            }
        };
        match git::stage_hunk(&dir, &peek.file_header, &peek.hunk) {
            Ok(()) => {
                self.refresh_git_diff(bid);
                self.compute_diff();
                self.message = format!("Hunk {} staged", peek.hunk_index + 1);
            }
            Err(e) => {
                self.message = format!("Stage failed: {e}");
            }
        }
    }

    /// Handle a keypress while the diff peek popup is open.
    /// Returns true if the key was consumed, false to pass through.
    pub(crate) fn handle_diff_peek_key(&mut self, key_name: &str, unicode: Option<char>) -> bool {
        match key_name {
            "Escape" | "q" => {
                self.close_diff_peek();
                true
            }
            _ => match unicode {
                Some('s') => {
                    self.diff_peek_stage();
                    true
                }
                Some('r') => {
                    self.diff_peek_revert();
                    true
                }
                _ => {
                    // Any other key closes the popup and falls through.
                    self.close_diff_peek();
                    false
                }
            },
        }
    }

    /// Stage the hunk under the cursor using `git apply --cached`.
    pub(crate) fn cmd_git_stage_hunk(&mut self) -> EngineAction {
        let source_file = match self.active_buffer_state().source_file.clone() {
            Some(p) => p,
            None => {
                self.message = "Not a diff buffer (use :Gdiff first)".to_string();
                return EngineAction::None;
            }
        };
        let repo_dir = match git::find_repo_root(&source_file) {
            Some(d) => d,
            None => {
                self.message = "Not a git repository".to_string();
                return EngineAction::Error;
            }
        };
        let diff_text: String = self.buffer().content.chars().collect();
        let cursor_line = self.view().cursor.line;
        let (file_header, hunks) = git::parse_diff_hunks(&diff_text);
        if hunks.is_empty() {
            self.message = "No hunks in buffer".to_string();
            return EngineAction::None;
        }
        // Find which hunk the cursor is in by walking line positions.
        let header_lines = if file_header.is_empty() {
            0
        } else {
            file_header.lines().count()
        };
        let mut pos = header_lines;
        let mut target = hunks.len() - 1; // default: last hunk
        for (i, hunk) in hunks.iter().enumerate() {
            let end = pos + 1 + hunk.lines.len(); // +1 for @@ line
            if cursor_line < end {
                target = i;
                break;
            }
            pos = end;
        }
        let hunk = hunks[target].clone();
        match git::stage_hunk(&repo_dir, &file_header, &hunk) {
            Ok(()) => {
                // Refresh gutter markers on the source buffer if it is open.
                let source_buf_id = self.buffer_manager.list().into_iter().find(|&id| {
                    self.buffer_manager
                        .get(id)
                        .and_then(|s| s.file_path.as_deref())
                        == Some(source_file.as_path())
                });
                if let Some(id) = source_buf_id {
                    self.refresh_git_diff(id);
                }
                self.message = format!("Hunk {} staged", target + 1);
                EngineAction::None
            }
            Err(e) => {
                self.message = format!("Stage hunk failed: {e}");
                EngineAction::Error
            }
        }
    }

    /// Helper: resolve the git repo dir from either the current file's directory or cwd.
    pub(crate) fn git_dir(&self) -> PathBuf {
        self.file_path()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// Open `git status` output in a new read-only buffer (vertical split).
    pub(crate) fn cmd_git_status(&mut self) -> EngineAction {
        let dir = self.git_dir();
        match git::status_text(&dir) {
            Some(text) => {
                let buf_id = self.buffer_manager.create();
                if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                    state.buffer.content = ropey::Rope::from_str(&text).into();
                }
                self.split_window(SplitDirection::Vertical, None);
                // Reset view so a stale cursor from the original buffer does
                // not go out-of-bounds in the (typically shorter) status text.
                {
                    let win = self.active_window_mut();
                    win.buffer_id = buf_id;
                    win.view.cursor = crate::core::cursor::Cursor::default();
                    win.view.scroll_top = 0;
                    win.view.scroll_left = 0;
                }
                self.message = "Git status".to_string();
                EngineAction::None
            }
            None => {
                self.message = "Not a git repository".to_string();
                EngineAction::Error
            }
        }
    }

    /// Open help text for `topic` in a new read-only vertical split.
    pub(crate) fn cmd_help(&mut self, topic: &str) -> EngineAction {
        let text = match topic {
            "" | "topics" => concat!(
                "VimCode Help\n",
                "=============\n",
                "\n",
                "Available topics:\n",
                "  :help explorer    File explorer sidebar keys\n",
                "  :help keys        Normal mode key reference\n",
                "  :help commands    Command mode reference\n",
                "\n",
                "Type :help <topic> for details.\n",
            )
            .to_string(),
            "explorer" => concat!(
                "Explorer Sidebar\n",
                "================\n",
                "\n",
                "Toggle & Focus:\n",
                "  Ctrl-B            Toggle sidebar visibility\n",
                "  Ctrl-Shift-E      Focus the sidebar (or toggle)\n",
                "\n",
                "Navigation:\n",
                "  j / k             Move selection down / up\n",
                "  Enter             Open file / toggle directory\n",
                "  Esc               Return focus to editor\n",
                "\n",
                "Explorer Mode (press ? to toggle):\n",
                "  a                 New file — type name, Enter to create\n",
                "  A                 New directory — type name, Enter to create\n",
                "  r                 Rename — type new name, Enter to confirm\n",
                "  M                 Move — type destination dir, Enter to confirm\n",
                "  D                 Delete — y to confirm, n to cancel\n",
                "\n",
                "The activity bar (left edge) also provides clickable icons\n",
                "for the explorer, search panel, and settings.\n",
                "\n",
                "Keys are configurable via settings.json under \"explorer_keys\".\n",
                "Example: { \"explorer_keys\": { \"delete\": \"x\", \"rename\": \"R\" } }\n",
            )
            .to_string(),
            "keys" => concat!(
                "Normal Mode Keys\n",
                "================\n",
                "\n",
                "Motion:\n",
                "  h/j/k/l           Left / Down / Up / Right\n",
                "  w/W/b/B/e/E       Word motions\n",
                "  0/^/$              Line start / first non-blank / line end\n",
                "  gg/G              Top / bottom of file\n",
                "  %                 Matching bracket\n",
                "  f/F/t/T + char    Find char on line\n",
                "  {/}               Paragraph up / down\n",
                "  Ctrl-D/Ctrl-U     Half-page down / up\n",
                "  Ctrl-F/Ctrl-B     Full-page down / up\n",
                "\n",
                "Editing:\n",
                "  i/a/o/O           Insert mode (before/after/below/above)\n",
                "  d/c/y + motion    Delete / change / yank with motion\n",
                "  dd/cc/yy          Line-wise delete / change / yank\n",
                "  x/X               Delete char / backspace\n",
                "  p/P               Paste after / before\n",
                "  u / Ctrl-R        Undo / redo\n",
                "  . (dot)           Repeat last change\n",
                "  J                 Join lines\n",
                "  ~ / g~            Toggle case\n",
                "  >> / <<           Indent / dedent\n",
                "\n",
                "Search:\n",
                "  / / ?             Search forward / backward\n",
                "  n/N               Next / previous match\n",
                "  * / #             Search word under cursor fwd / back\n",
                "\n",
                "Other:\n",
                "  :                 Enter command mode\n",
                "  v/V               Visual char / line mode\n",
                "  Ctrl-P / <leader>sf  Fuzzy file finder\n",
                "  Ctrl-Shift-F / <leader>sg  Live grep\n",
                "  Ctrl-Shift-P / <leader>sp  Command palette\n",
                "  gd                Go to definition (LSP)\n",
                "  K                 Hover info (LSP)\n",
                "  ]d / [d           Next / prev diagnostic\n",
                "  ]c / [c           Next / prev hunk\n",
                "  Ctrl-O / Ctrl-I   Jump list back / forward\n",
                "  zz / zt / zb      Scroll cursor center / top / bottom\n",
                "  q<reg> / @<reg>   Record / play macro\n",
            )
            .to_string(),
            "commands" => concat!(
                "Command Mode\n",
                "============\n",
                "\n",
                "File:\n",
                "  :w                Save\n",
                "  :q / :q!          Quit / force quit\n",
                "  :wq / :x          Save and quit\n",
                "  :e <file>         Edit file\n",
                "  :saveas <file>    Save as\n",
                "\n",
                "Buffers & Windows:\n",
                "  :ls / :buffers    List buffers\n",
                "  :bn / :bp / :b#   Next / prev / alternate buffer\n",
                "  :bd               Delete buffer\n",
                "  :split / :vsplit  Horizontal / vertical split\n",
                "  :close / :only    Close window / close others\n",
                "  :tabnew / :tabc   New tab / close tab\n",
                "\n",
                "Search & Replace:\n",
                "  :s/pat/rep/flags  Substitute (current line)\n",
                "  :%s/pat/rep/g     Substitute (all lines)\n",
                "  :grep <pattern>   Grep into quickfix\n",
                "\n",
                "Git:\n",
                "  :Gdiff / :Gd      Git diff in vsplit\n",
                "  :Gstatus / :Gs    Git status\n",
                "  :Gblame / :Gb     Git blame\n",
                "  :Gadd             Stage current file\n",
                "\n",
                "Other:\n",
                "  :set              Show settings\n",
                "  :set <opt>=<val>  Change setting\n",
                "  :norm <keys>      Run normal keys on range\n",
                "  :help <topic>     Show help\n",
                "  :N                Jump to line N\n",
            )
            .to_string(),
            _ => {
                self.message = format!("No help for '{}'. Try :help topics", topic);
                return EngineAction::None;
            }
        };
        let buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&text).into();
        }
        self.split_window(SplitDirection::Vertical, None);
        // Reset cursor/scroll: the new window inherited the previous window's
        // view, but the help buffer is short. Without this reset, update_bracket_match
        // and render code call ropey line_to_char with an out-of-bounds index.
        {
            let win = self.active_window_mut();
            win.buffer_id = buf_id;
            win.view.cursor = crate::core::cursor::Cursor::default();
            win.view.scroll_top = 0;
            win.view.scroll_left = 0;
        }
        self.message = if topic.is_empty() {
            "Help".to_string()
        } else {
            format!("Help: {}", topic)
        };
        EngineAction::None
    }

    /// Stage the current file (`:Gadd`) or all changes (`:Gadd!`).
    pub(crate) fn cmd_git_add(&mut self, all: bool) -> EngineAction {
        let dir = self.git_dir();
        let result = if all {
            git::stage_all(&dir)
        } else {
            match self.file_path().map(|p| p.to_path_buf()) {
                Some(path) => git::stage_file(&path),
                None => Err("No file to stage".to_string()),
            }
        };
        match result {
            Ok(()) => {
                // Refresh git diff markers for all open buffers.
                let ids: Vec<_> = self.buffer_manager.list();
                for id in ids {
                    self.refresh_git_diff(id);
                }
                // Update branch (in case this was first commit)
                self.git_branch = git::current_branch(&dir);
                let label = if all { "all files" } else { "current file" };
                self.message = format!("Staged {}", label);
                EngineAction::None
            }
            Err(e) => {
                self.message = e;
                EngineAction::Error
            }
        }
    }

    /// Commit staged changes with the given message (`:Gcommit <msg>`).
    pub(crate) fn cmd_git_commit(&mut self, message: &str) -> EngineAction {
        let dir = self.git_dir();
        match git::commit(&dir, message) {
            Ok(summary) => {
                // Update branch name (in case first commit on new branch).
                self.git_branch = git::current_branch(&dir);
                // Refresh diffs (committed changes are no longer "modified").
                let ids: Vec<_> = self.buffer_manager.list();
                for id in ids {
                    self.refresh_git_diff(id);
                }
                self.message = summary;
                EngineAction::None
            }
            Err(e) => {
                self.message = e;
                EngineAction::Error
            }
        }
    }

    /// Push current branch to remote (`:Gpush`).
    pub(crate) fn cmd_git_push(&mut self) -> EngineAction {
        let dir = self.git_dir();
        match git::push(&dir) {
            Ok(summary) => {
                self.message = if summary.is_empty() {
                    "Pushed".to_string()
                } else {
                    summary
                };
                EngineAction::None
            }
            Err(e) => {
                self.message = e;
                EngineAction::Error
            }
        }
    }

    /// Finalize review edits: commit + push (`:GFinalize [message]`).
    /// See `Engine::finalize_review_edits` for the actual git work and its
    /// safety semantics; this wrapper just supplies the default commit
    /// message and turns the result into a status message + `EngineAction`.
    pub(crate) fn cmd_git_finalize_review(&mut self, message: Option<&str>) -> EngineAction {
        let message = message.filter(|m| !m.is_empty()).unwrap_or("Review edits");
        match self.finalize_review_edits(message) {
            Ok(summary) => {
                self.message = summary;
                EngineAction::None
            }
            Err(e) => {
                self.message = e;
                EngineAction::Error
            }
        }
    }

    /// Open `git blame` for the current file in a vertical split.
    pub(crate) fn cmd_git_blame(&mut self) -> EngineAction {
        let path = match self.file_path().map(|p| p.to_path_buf()) {
            Some(p) => p,
            None => {
                self.message = "No file".to_string();
                return EngineAction::Error;
            }
        };
        match git::blame_text(&path) {
            Some(text) => {
                let buf_id = self.buffer_manager.create();
                if let Some(state) = self.buffer_manager.get_mut(buf_id) {
                    state.buffer.content = ropey::Rope::from_str(&text).into();
                }
                let source_win = self.active_window_id();
                self.split_window(SplitDirection::Vertical, None);
                let blame_win = self.active_window_id();
                // Reset cursor/scroll: blame output line count matches the
                // source file, but cursor may still be beyond the visible
                // portion after the view copy.  Start at the top.
                {
                    let win = self.active_window_mut();
                    win.buffer_id = buf_id;
                    win.view.cursor = crate::core::cursor::Cursor::default();
                    win.view.scroll_top = 0;
                    win.view.scroll_left = 0;
                }
                self.scroll_bind_pairs.push((source_win, blame_win));
                self.message = format!("Git blame: {}", path.display());
                EngineAction::None
            }
            None => {
                self.message =
                    "No blame info (file not committed or not in a git repo)".to_string();
                EngineAction::Error
            }
        }
    }

    // =======================================================================
    // File rename / move
    // =======================================================================

    /// The error `rename_file` returns, and `handle_explorer_edit_confirmed`
    /// recognises, when `new_name` is already taken by a different
    /// filesystem entry than the one being renamed.
    pub(crate) fn rename_conflict_message(new_name: &str) -> String {
        format!("'{}' already exists", new_name)
    }

    /// Whether `new_path` is occupied by a filesystem entry distinct from
    /// `old_path`.
    ///
    /// Compares the *entries* at each path (see `same_filesystem_entry`,
    /// which never follows symlinks on either platform) rather than the
    /// files they resolve to. Canonicalizing both sides would conflate a
    /// symlink with the file it points at: renaming a symlink onto its own
    /// target would then look like a case-only rename of "the same file",
    /// and `fs::rename` would silently replace the target's contents with
    /// the symlink. Comparing entry identity still lets a case-only rename
    /// through on a case-insensitive filesystem, because looking up
    /// `new_path` there resolves to the very same directory entry as
    /// `old_path`.
    ///
    /// Uses `symlink_metadata` rather than `Path::exists` so a broken
    /// symlink at `new_path` is treated as occupied instead of "not there".
    ///
    /// This check runs immediately before the `fs::rename` call, but the two
    /// are not atomic: a check-then-rename race is possible if something
    /// else creates or removes `new_path` in between. Closing that race
    /// would need a platform no-replace rename primitive (e.g. Linux's
    /// `renameat2(RENAME_NOREPLACE)` or Windows' `MoveFileExW` without
    /// `MOVEFILE_REPLACE_EXISTING`), which this function does not use.
    fn rename_destination_occupied(old_path: &Path, new_path: &Path) -> bool {
        if new_path.symlink_metadata().is_err() {
            // No entry at all at `new_path` (not even a broken symlink).
            return false;
        }
        if old_path.symlink_metadata().is_err() {
            // `old_path` vanished underneath us; treat the destination as
            // occupied rather than risk replacing it.
            return true;
        }
        !Self::same_filesystem_entry(old_path, new_path)
    }

    /// Whether `a` and `b` are the same filesystem entry (same device/volume
    /// and same file id), as opposed to two distinct entries that merely
    /// point at or contain equal data. Neither side follows symlinks, so a
    /// symlink is its own entry distinct from whatever it points at. Returns
    /// `false` (not the same entry) if identity cannot be determined for
    /// either side, so callers that treat "not the same" as "occupied" never
    /// replace a file on doubt.
    #[cfg(unix)]
    fn same_filesystem_entry(a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        match (a.symlink_metadata(), b.symlink_metadata()) {
            (Ok(a_meta), Ok(b_meta)) => {
                a_meta.dev() == b_meta.dev() && a_meta.ino() == b_meta.ino()
            }
            _ => false,
        }
    }

    /// Windows counterpart of the unix `(dev, ino)` identity check above.
    ///
    /// `std::os::windows::fs::MetadataExt::{volume_serial_number,file_index}`
    /// would give the same (volume, file id) pair directly from `Metadata`,
    /// but both are gated behind the nightly-only `windows_by_handle`
    /// feature, unavailable on the stable toolchain `rust-toolchain.toml`
    /// pins this crate to. `same_file::Handle` gets there on stable by
    /// opening a `HANDLE` and calling `GetFileInformationByHandle` itself.
    ///
    /// `same_file::Handle::from_path`/`is_same_file` follow symlinks, which
    /// is wrong here (see `rename_destination_occupied`'s doc comment), so
    /// each path is opened directly via `CreateFile` with
    /// `FILE_FLAG_BACKUP_SEMANTICS` (required to open a directory at all)
    /// and `FILE_FLAG_OPEN_REPARSE_POINT` (stops the open itself from
    /// following a symlink/reparse point), then compared via
    /// `Handle::from_file`. Both handles are kept open for the comparison;
    /// closing one and reopening by path would reintroduce a race where the
    /// entry changes in between.
    #[cfg(windows)]
    fn same_filesystem_entry(a: &Path, b: &Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

        fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
        }

        let (Ok(a_file), Ok(b_file)) = (open_no_follow(a), open_no_follow(b)) else {
            return false;
        };
        match (
            same_file::Handle::from_file(a_file),
            same_file::Handle::from_file(b_file),
        ) {
            (Ok(a_handle), Ok(b_handle)) => a_handle == b_handle,
            _ => false,
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn same_filesystem_entry(_a: &Path, _b: &Path) -> bool {
        false
    }

    /// Rename or move a single file / directory within the filesystem.
    ///
    /// `new_name` is the bare name (no path separators).  The new location is
    /// built as `old_path.parent() / new_name`.
    ///
    /// Refuses when `new_name` is already taken by a different filesystem
    /// entry rather than silently replacing it (see
    /// `rename_destination_occupied`).
    ///
    /// Any open buffer under `old_path` — itself, or (for a folder) a
    /// descendant — is relocated to the corresponding path under `new_path`
    /// in place, via `relocate_buffers_under`, so the editor never shows a
    /// stale path.
    pub fn rename_file(&mut self, old_path: &Path, new_name: &str) -> Result<(), String> {
        if new_name.is_empty() {
            return Err("Name cannot be empty".to_string());
        }
        if new_name.contains('/') || new_name.contains('\\') {
            return Err("Name must not contain path separators".to_string());
        }
        let parent = old_path
            .parent()
            .ok_or_else(|| "Cannot rename root".to_string())?;
        let new_path = parent.join(new_name);
        if Self::rename_destination_occupied(old_path, &new_path) {
            return Err(Self::rename_conflict_message(new_name));
        }
        std::fs::rename(old_path, &new_path).map_err(|e| format!("Rename failed: {}", e))?;

        self.relocate_buffers_under(old_path, &new_path);
        Ok(())
    }

    /// Update every open buffer whose path falls under `old_root` — either
    /// `old_root` itself (a single-file rename/move) or a descendant of it
    /// (a folder rename/move) — to the corresponding path under `new_root`,
    /// after the filesystem entry has already been renamed/moved.
    ///
    /// Relocates everything a stale path would break: `file_path` and
    /// `canonical_path` (so the tab label and save target follow), git
    /// status (`refresh_git_diff`), the file-watch subscription, the open
    /// LSP document (close at the old URI, reopen at the new one — see
    /// `lsp_notify_file_renamed`), and the swap file (deleted at the old
    /// location, recreated at the new one so a crash right after the
    /// rename doesn't lose work). Buffer content and dirty state are left
    /// untouched throughout, so unsaved edits ride along unchanged.
    fn relocate_buffers_under(&mut self, old_root: &Path, new_root: &Path) {
        let affected: Vec<(BufferId, PathBuf, Option<PathBuf>, PathBuf)> = self
            .buffer_manager
            .list()
            .into_iter()
            .filter_map(|id| {
                let state = self.buffer_manager.get(id)?;
                let old_path = state.file_path.clone()?;
                let rel = old_path.strip_prefix(old_root).ok()?;
                let new_path = if rel.as_os_str().is_empty() {
                    new_root.to_path_buf()
                } else {
                    new_root.join(rel)
                };
                Some((id, old_path, state.canonical_path.clone(), new_path))
            })
            .collect();

        for (id, old_path, old_canonical, new_path) in affected {
            // Delete the swap file and drop the watch *before* flipping
            // `file_path`/`canonical_path` below — both `swap_delete_for_buffer`
            // and `unwatch_file` key off the buffer's path as it stands right
            // now (the old one).
            //
            // `unwatch_file` re-canonicalizes its argument, which would fail
            // now that `old_path` has already been renamed on disk and fall
            // back to the argument as given — so pass the *pre-rename*
            // canonical path directly when there is one, to match what
            // `watch_file` actually registered (symlink-resolved) rather
            // than `old_path` verbatim.
            self.swap_delete_for_buffer(id);
            self.unwatch_file(old_canonical.as_deref().unwrap_or(&old_path));

            if let Some(state) = self.buffer_manager.get_mut(id) {
                state.file_path = Some(new_path.clone());
                state.canonical_path = new_path.canonicalize().ok();
            }
            self.refresh_git_diff(id);
            self.watch_file(&new_path);
            self.lsp_notify_file_renamed(id, &old_path, old_canonical.as_deref());
            // Recreate immediately (rather than waiting for the next
            // `tick_swap_files`) so the swap file tracks the buffer's new
            // location right away, no matter how soon a crash follows.
            self.swap_create_for_buffer(id);
        }
    }

    /// `path`'s file name, falling back to the full path when it has none
    /// (e.g. root). Used by the move-conflict messages to name the
    /// offending entry without the full, potentially very long, path.
    fn display_name(path: &Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string())
    }

    /// The error `move_file` returns, and the "Confirm Move"/"Move file"
    /// dialog handlers recognise, when the resolved destination already
    /// holds a file distinct from `src`. Distinct from
    /// `move_folder_conflict_message` because this case is eligible for the
    /// "Confirm Replace" dialog rather than a flat refusal.
    ///
    /// Names just `final_dest`'s file name, not the full path — same as
    /// `rename_conflict_message` — so the message stays short enough to
    /// render in full on the status line regardless of how deep the
    /// destination directory is.
    pub(crate) fn move_conflict_message(final_dest: &Path) -> String {
        format!("'{}' already exists", Self::display_name(final_dest))
    }

    /// The error `move_file` returns when the resolved destination already
    /// holds a folder. Always refused: a folder is never replaced or merged
    /// by a move, regardless of what the "Confirm Replace" dialog would
    /// otherwise offer for a file.
    pub(crate) fn move_folder_conflict_message(final_dest: &Path) -> String {
        format!(
            "'{}' is a folder and cannot be replaced",
            Self::display_name(final_dest)
        )
    }

    /// Resolve the literal path `move_file` would rename `src` to: inside
    /// `dest` under `src`'s current name when `dest` is an existing
    /// directory (drag-and-drop, "move into folder"), or `dest` itself
    /// otherwise (a combined rename + move, e.g. the move-file dialog).
    pub(crate) fn resolve_move_destination(src: &Path, dest: &Path) -> Result<PathBuf, String> {
        if dest.is_dir() {
            let file_name = src
                .file_name()
                .ok_or_else(|| "Cannot determine file name".to_string())?;
            Ok(dest.join(file_name))
        } else {
            let parent = dest
                .parent()
                .ok_or_else(|| "Invalid destination path".to_string())?;
            if !parent.is_dir() {
                return Err(format!("'{}' is not a directory", parent.display()));
            }
            Ok(dest.to_path_buf())
        }
    }

    /// Whether moving/renaming `src` onto `final_dest` (as `move_file`
    /// resolves it) would replace a distinct filesystem entry rather than
    /// hitting `src` itself (a case-only rename, hard link, etc. — see
    /// `rename_destination_occupied`'s identity comparison). `Some(is_dir)`
    /// tells the caller whether the blocking entry is a folder (always
    /// refused outright) or a file (eligible for the "Confirm Replace"
    /// dialog).
    fn move_destination_conflict(src: &Path, final_dest: &Path) -> Option<bool> {
        if !Self::rename_destination_occupied(src, final_dest) {
            return None;
        }
        Some(final_dest.is_dir())
    }

    /// Check whether moving `src` to `dest` would conflict with an existing,
    /// distinct filesystem entry, without performing the move. Returns
    /// `None` when `resolve_move_destination` itself fails (not a conflict —
    /// `move_file` will report that error directly) or there's no entry in
    /// the way.
    pub(crate) fn move_conflict(src: &Path, dest: &Path) -> Option<MoveConflict> {
        let final_dest = Self::resolve_move_destination(src, dest).ok()?;
        match Self::move_destination_conflict(src, &final_dest) {
            Some(true) => Some(MoveConflict::Folder(final_dest)),
            Some(false) => Some(MoveConflict::File(final_dest)),
            None => None,
        }
    }

    /// Show a confirmation dialog before moving a file/folder.
    ///
    /// Stores the pending move and displays a Yes/No dialog.  The actual
    /// `move_file()` call happens when the user confirms via the dialog.
    pub fn confirm_move_file(&mut self, src: &Path, dest: &Path) {
        // Suppress dialog when source is already in the destination directory
        // (e.g. accidental micro-drag in the explorer tree).
        if let Some(parent) = src.parent() {
            if parent == dest {
                return;
            }
        }
        let src_name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| src.to_string_lossy().to_string());
        let dest_display = dest.to_string_lossy().to_string();
        self.pending_move = Some((src.to_path_buf(), dest.to_path_buf()));
        self.show_dialog(
            "confirm_move",
            "Confirm Move",
            vec![format!("Move '{}' to '{}'?", src_name, dest_display)],
            vec![
                DialogButton {
                    label: "Yes".into(),
                    hotkey: 'y',
                    action: "yes".into(),
                },
                DialogButton {
                    label: "No".into(),
                    hotkey: 'n',
                    action: "no".into(),
                },
            ],
        );
    }

    /// Show a confirmation dialog before deleting a file/folder.
    ///
    /// Stores the pending delete path and displays a Yes/No dialog.  The actual
    /// deletion happens when the user confirms via the dialog
    /// (`Engine::process_dialog_action`'s `"confirm_delete"` arm), which
    /// moves the path to the platform trash and closes every buffer open
    /// under it.
    ///
    /// For a folder, the dialog body also lists every buffer open under
    /// `path` that would be closed, flagging the dirty ones — so a folder
    /// delete can never silently orphan an unsaved buffer. Confirming here
    /// is still a single Delete/Cancel choice (no separate "are you sure
    /// about the unsaved changes" step): the listing itself is the warning.
    pub fn confirm_delete_file(&mut self, path: &Path) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let is_dir = path.is_dir();
        let item_type = if is_dir { "folder" } else { "file" };
        self.pending_delete = Some(path.to_path_buf());
        let mut body = vec![format!("Move {} '{}' to trash?", item_type, name)];
        if is_dir {
            let affected: Vec<(String, bool)> = self
                .buffer_manager
                .list()
                .into_iter()
                .filter_map(|id| {
                    let state = self.buffer_manager.get(id)?;
                    let p = state.file_path.as_ref()?;
                    if !p.starts_with(path) {
                        return None;
                    }
                    let fname = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| p.to_string_lossy().to_string());
                    Some((fname, state.dirty))
                })
                .collect();
            if !affected.is_empty() {
                let dirty_count = affected.iter().filter(|(_, dirty)| *dirty).count();
                body.push(format!(
                    "{} open buffer{} under this folder will be closed{}:",
                    affected.len(),
                    if affected.len() == 1 { "" } else { "s" },
                    if dirty_count > 0 {
                        format!(" ({} with unsaved changes)", dirty_count)
                    } else {
                        String::new()
                    }
                ));
                for (fname, dirty) in &affected {
                    body.push(if *dirty {
                        format!("  {} (modified)", fname)
                    } else {
                        format!("  {}", fname)
                    });
                }
            }
        }
        self.show_dialog(
            "confirm_delete",
            "Confirm Delete",
            body,
            vec![
                DialogButton {
                    label: "Delete".into(),
                    hotkey: 'd',
                    action: "delete".into(),
                },
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
            ],
        );
    }

    /// Show the "Confirm Replace" dialog when a move would otherwise
    /// silently overwrite an existing file at `final_dest`.
    ///
    /// Stores `(src, dest)` — `dest` as originally passed to `move_file`,
    /// not the resolved `final_dest` — so confirming re-resolves and moves
    /// exactly as the original request would have. Replace/Cancel, with
    /// Cancel selected by default so a stray Enter can't destroy data.
    pub(crate) fn confirm_replace_file(&mut self, src: PathBuf, dest: PathBuf, final_dest: &Path) {
        let name = final_dest
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| final_dest.to_string_lossy().to_string());
        self.pending_replace = Some((src, dest));
        self.show_dialog(
            "confirm_replace",
            "Confirm Replace",
            vec![format!("'{}' already exists. Replace it?", name)],
            vec![
                DialogButton {
                    label: "Replace".into(),
                    hotkey: 'r',
                    action: "replace".into(),
                },
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
            ],
        );
        if let Some(ref mut dlg) = self.dialog {
            dlg.selected = 1; // Cancel is the default.
        }
    }

    /// Show a dialog with text input for moving a file to a new location.
    ///
    /// The dialog pre-fills the input with the file's current relative path.
    pub fn start_move_file_dialog(&mut self, src: &Path, project_root: &Path) {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| src.to_string_lossy().to_string());
        let prefill = src
            .strip_prefix(project_root)
            .unwrap_or(src)
            .to_string_lossy()
            .to_string();
        self.pending_move = Some((src.to_path_buf(), PathBuf::new())); // dest filled on confirm
        self.show_dialog(
            "move_file_input",
            &format!("Move '{}'", name),
            vec!["Enter destination path:".into()],
            vec![
                DialogButton {
                    label: "Move".into(),
                    hotkey: '\0',
                    action: "move".into(),
                },
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
            ],
        );
        // Set up the text input field with pre-filled path
        if let Some(ref mut dlg) = self.dialog {
            dlg.input = Some(DialogInput {
                label: "Destination: ".into(),
                value: prefill,
                is_password: false,
            });
        }
    }

    /// Move `src` into `dest_dir` (a directory).
    ///
    /// The filename is preserved.  Any open buffer under `src` — itself, or
    /// (for a folder) a descendant — is relocated to point at the new
    /// location, via `relocate_buffers_under`.
    ///
    /// Refuses when the resolved destination is already taken by a
    /// different filesystem entry rather than silently replacing it (see
    /// `move_destination_conflict`) — a folder destination is refused
    /// outright, a file destination with the error `move_conflict_message`
    /// returns so callers can offer the "Confirm Replace" dialog instead.
    /// Callers that want to pre-empt that error and show the dialog before
    /// even attempting the move should check `move_conflict` first.
    pub fn move_file(&mut self, src: &Path, dest: &Path) -> Result<(), String> {
        let final_dest = Self::resolve_move_destination(src, dest)?;
        // Prevent moving a directory into its own subtree.
        if src.is_dir() {
            let canon_src = src.canonicalize().unwrap_or_else(|_| src.to_path_buf());
            let dest_parent = final_dest
                .parent()
                .and_then(|p| p.canonicalize().ok())
                .unwrap_or_else(|| final_dest.clone());
            if dest_parent.starts_with(&canon_src) {
                return Err("Cannot move a folder into its own subtree".to_string());
            }
        }

        // Prevent no-op moves (same location).
        if final_dest == src
            || src
                .canonicalize()
                .ok()
                .zip(final_dest.parent().and_then(|p| p.canonicalize().ok()))
                .is_some_and(|(cs, cd)| {
                    cs.parent() == Some(cd.as_path()) && cs.file_name() == final_dest.file_name()
                })
        {
            return Ok(());
        }

        if let Some(is_dir) = Self::move_destination_conflict(src, &final_dest) {
            return Err(if is_dir {
                Self::move_folder_conflict_message(&final_dest)
            } else {
                Self::move_conflict_message(&final_dest)
            });
        }

        std::fs::rename(src, &final_dest).map_err(|e| format!("Move failed: {}", e))?;

        self.relocate_buffers_under(src, &final_dest);
        Ok(())
    }

    // =======================================================================
    // Two-way diff
    // =======================================================================

    /// Mark the current window as a diff participant (public for UI backends).
    ///
    /// - First call: remembers the window id in `diff_window_pair` (left side).
    /// - Second call: sets both windows and runs `compute_diff()`.
    /// - If diff is already active, resets and re-runs.
    pub fn cmd_diffthis(&mut self) -> EngineAction {
        let win = self.active_window_id();
        match self.diff_window_pair {
            None => {
                // First window: store it as the left side.
                self.diff_window_pair = Some((win, win)); // placeholder; right == left means "waiting"
                self.message = "DiffThis: select second window with :diffthis".to_string();
            }
            Some((a, b)) if a == b && a != win => {
                // Second window chosen: activate diff.
                self.diff_window_pair = Some((a, win));
                self.scroll_bind_pairs.push((a, win));
                self.compute_diff();
                self.diff_unchanged_hidden = true;
                self.diff_apply_folds();
                self.diff_jump_to_first_change(a, win);
                self.message = "Diff active".to_string();
            }
            Some(_) => {
                self.message = "Diff already active. Use :diffoff to reset.".to_string();
            }
        }
        EngineAction::None
    }

    /// Disable diff mode and clear all diff state.
    pub fn cmd_diffoff(&mut self) -> EngineAction {
        // Clear folds and scroll bindings on both diff windows.
        if let Some((a, b)) = self.diff_window_pair {
            if let Some(w) = self.windows.get_mut(&a) {
                w.view.open_all_folds();
            }
            if let Some(w) = self.windows.get_mut(&b) {
                w.view.open_all_folds();
            }
            self.scroll_bind_pairs
                .retain(|&(x, y)| !((x == a && y == b) || (x == b && y == a)));
            self.clear_diff_labels(a, b);
        }
        self.diff_window_pair = None;
        self.diff_results.clear();
        self.clear_all_diff_alignment();
        self.diff_unchanged_hidden = false;
        self.message = "Diff off".to_string();
        EngineAction::None
    }

    /// Open `path` in a new vertical split and immediately diff it against the
    /// current window.  Public for use by UI backends.
    pub fn cmd_diffsplit(&mut self, path: &Path) -> EngineAction {
        let left_win = self.active_window_id();
        self.split_window(SplitDirection::Vertical, Some(path));
        let right_win = self.active_window_id();
        self.scroll_bind_pairs.push((left_win, right_win));
        self.diff_window_pair = Some((left_win, right_win));
        self.compute_diff();
        self.diff_unchanged_hidden = true;
        self.diff_apply_folds();
        self.diff_jump_to_first_change(left_win, right_win);
        self.message = format!("Diff: {}", path.display());
        EngineAction::None
    }

    /// Internal: compute the diff between the two diff windows (via
    /// `quadraui::compute_hunks`) and store results in `self.diff_results`
    /// / `self.diff_aligned`.
    pub(crate) fn compute_diff(&mut self) {
        self.compute_diff_inner(true);
    }

    /// `compute_diff`; `apply_folds` controls whether hidden-unchanged folds
    /// are rebuilt from scratch at the end.
    fn compute_diff_inner(&mut self, apply_folds: bool) {
        let (a_win, b_win) = match self.diff_window_pair {
            Some(pair) => pair,
            None => return,
        };
        // NOTE: raw `content.lines()` (ropey's `Rope::lines()`) yields one
        // MORE element than `Buffer::len_lines()` whenever the buffer ends
        // in '\n' — ropey treats a trailing '\n' as starting a new, empty
        // final line, but that phantom empty line is not a "real" line anywhere
        // else in the engine (window rendering, cursor bounds, etc. all key off
        // `buffer.len_lines()`). We must `.take(len_lines())` here so
        // `a_lines`/`b_lines` — and therefore the `a_len`/`b_len` passed to
        // `diff_state_from_hunks` below — match the same logical line count.
        let a_lines: Vec<String> = {
            if let Some(w) = self.windows.get(&a_win) {
                if let Some(s) = self.buffer_manager.get(w.buffer_id) {
                    s.buffer
                        .content
                        .lines()
                        .take(s.buffer.len_lines())
                        .map(|l| l.to_string())
                        .collect()
                } else {
                    vec![]
                }
            } else {
                vec![]
            }
        };
        let b_lines: Vec<String> = {
            if let Some(w) = self.windows.get(&b_win) {
                if let Some(s) = self.buffer_manager.get(w.buffer_id) {
                    s.buffer
                        .content
                        .lines()
                        .take(s.buffer.len_lines())
                        .map(|l| l.to_string())
                        .collect()
                } else {
                    vec![]
                }
            } else {
                vec![]
            }
        };
        // `content.lines()` yields each line WITH its trailing '\n' already
        // included (unlike `str::lines()`), so concatenating with no
        // separator reproduces the buffer's logical text (the last line's
        // own trailing '\n', if the buffer has one, is still included).
        // `compute_hunks` then re-splits on '\n' internally to reproduce the
        // same line partition — critical for `diff_state_from_hunks` below,
        // which indexes hunk rows against `a_lines`/`b_lines`. But
        // `str::split('\n')` (used inside `compute_hunks`) yields one extra
        // trailing empty-string element whenever the text it's given ends in
        // '\n'. Since the concatenation above still carries that final '\n'
        // when the buffer has one, we strip exactly one trailing '\n' here
        // — mirroring the same adjustment `Buffer::len_lines()` already
        // makes — so `compute_hunks`'s re-split partition matches
        // `a_lines.len()` / `b_lines.len()` exactly, with no phantom row.
        let a_text = a_lines.concat();
        let b_text = b_lines.concat();
        let a_text = a_text.strip_suffix('\n').unwrap_or(&a_text);
        let b_text = b_text.strip_suffix('\n').unwrap_or(&b_text);
        let hunks = quadraui::compute_hunks(a_text, b_text);
        let (mut da, mut db, aligned_a, aligned_b) =
            diff_state_from_hunks(&hunks, a_lines.len(), b_lines.len());
        // Post-process: short runs of Same lines sandwiched between changes
        // (blank lines, common braces, shared imports) fragment what the user
        // perceives as a single edit.  Re-classify runs of up to N Same lines
        // so the coloured block stays contiguous. This is a vimcode-owned
        // visual preference layered on top of quadraui's hunk classification,
        // not a re-implementation of the diff algorithm itself.
        merge_short_same_runs(&mut da, DiffLine::Removed);
        merge_short_same_runs(&mut db, DiffLine::Added);

        self.diff_lines_recomputed
            .set(self.diff_lines_recomputed.get() + a_lines.len() + b_lines.len());
        self.diff_line_to_row
            .insert(a_win, diff_build_line_to_row(&aligned_a, a_lines.len()));
        self.diff_line_to_row
            .insert(b_win, diff_build_line_to_row(&aligned_b, b_lines.len()));
        self.diff_aligned.insert(a_win, aligned_a);
        self.diff_aligned.insert(b_win, aligned_b);
        self.diff_aligned_rev += 1;

        self.diff_results.insert(a_win, da);
        self.diff_results.insert(b_win, db);
        self.diff_pane_snapshot = self.diff_pane_signature(a_win, b_win);
        // This full recompute just incorporated every edit either buffer
        // carried, so any dirty range still pending describes text this
        // diff already reflects. Clear both: an unconsumed `Dirty::Lines`
        // left behind would otherwise collapse to `Unknown` the moment the
        // next edit lands (`Buffer::mark_dirty`), forcing an unnecessary
        // full recompute instead of a windowed one for that next edit.
        for win in [a_win, b_win] {
            if let Some(bid) = self.windows.get(&win).map(|w| w.buffer_id) {
                if let Some(bs) = self.buffer_manager.get_mut(bid) {
                    bs.buffer.take_dirty();
                }
            }
        }
        // Re-apply folds if unchanged sections are hidden.
        if apply_folds && self.diff_unchanged_hidden {
            self.diff_apply_folds();
        }
    }

    /// O(1) signature of the two diff panes: each pane's buffer id and the
    /// text revision of that buffer. Differs from an earlier signature
    /// exactly when a pane shows other text than it did then.
    pub(crate) fn diff_pane_signature(
        &self,
        a_win: WindowId,
        b_win: WindowId,
    ) -> Option<DiffPaneSignature> {
        let side = |win: WindowId| {
            let bid = self.windows.get(&win)?.buffer_id;
            Some((bid, self.buffer_manager.get(bid)?.buffer.content.revision()))
        };
        Some((side(a_win)?, side(b_win)?))
    }

    /// `refresh_diff_if_pair_changed`, reporting whether the diff was
    /// recomputed (so the caller repaints).
    pub(crate) fn refresh_diff_after_external_edit(&mut self) -> bool {
        let before = self.diff_pane_snapshot;
        self.refresh_diff_if_pair_changed();
        self.diff_pane_snapshot != before
    }

    /// Recomputes the diff when the text of either diff pane changed since
    /// the last `compute_diff`. Costs O(1) when nothing changed, so it is
    /// safe to call after every key, command and idle tick. When exactly one
    /// pane changed by a single line-count-stable edit, only a window around
    /// it is re-diffed (`try_diff_incremental`); otherwise this falls back
    /// to a full recompute. Folds hiding unchanged sections are rebuilt only
    /// when their layout changed, and never close over a pane's cursor line.
    pub(crate) fn refresh_diff_if_pair_changed(&mut self) {
        let Some((a_win, b_win)) = self.diff_window_pair else {
            return;
        };
        if a_win == b_win {
            return;
        }
        let Some(signature) = self.diff_pane_signature(a_win, b_win) else {
            return;
        };
        // No prior snapshot to compare against (the diff was just opened,
        // or a window in the pair briefly had no buffer) — fall back to a
        // full compute rather than silently doing nothing, which would
        // leave the panes showing a stale or empty diff forever.
        let Some(old_signature) = self.diff_pane_snapshot else {
            self.compute_diff_inner(false);
            if self.diff_unchanged_hidden {
                self.diff_refold_keeping_cursor_visible();
            }
            return;
        };
        if old_signature == signature {
            return;
        }
        if !self.try_diff_incremental(a_win, b_win, old_signature, signature) {
            self.compute_diff_inner(false);
        }
        if self.diff_unchanged_hidden {
            self.diff_refold_keeping_cursor_visible();
        }
    }

    /// Attempts the windowed recompute `refresh_diff_if_pair_changed`
    /// documents: true when it succeeded and the caller need not fall back
    /// to a full `compute_diff_inner`.
    fn try_diff_incremental(
        &mut self,
        a_win: WindowId,
        b_win: WindowId,
        old: DiffPaneSignature,
        new: DiffPaneSignature,
    ) -> bool {
        let (edited_win, edited_is_a, old_revision, new_revision) =
            match (old.0 != new.0, old.1 != new.1) {
                (true, false) => (a_win, true, old.0 .1, new.0 .1),
                (false, true) => (b_win, false, old.1 .1, new.1 .1),
                // Both sides changed in the same tick, or neither did (the
                // caller already checked the signature differs) — no single
                // buffer's dirty range covers what moved.
                _ => return false,
            };
        let Some(edited_bid) = self.windows.get(&edited_win).map(|w| w.buffer_id) else {
            return false;
        };
        let Some(dirty) = self
            .buffer_manager
            .get_mut(edited_bid)
            .map(|bs| bs.buffer.take_dirty())
        else {
            return false;
        };
        let Dirty::Lines(DirtyLines {
            start,
            end,
            line_count_changed: false,
            pre_revision,
            post_revision,
        }) = dirty
        else {
            return false;
        };
        // The dirty record must describe *exactly* the transition between
        // the diff's last-known state and its current one: nothing else may
        // have touched this buffer's text before or after this edit. A
        // whole-content swap or a direct `Rope` edit through `TrackedRope`'s
        // `DerefMut` bumps the revision without going through
        // `mark_dirty`, so it would otherwise leave a stale `start`/`end`
        // looking exactly as trustworthy as a fresh one — see
        // `DirtyLines`'s doc comment.
        if pre_revision != old_revision || post_revision != new_revision {
            return false;
        }
        self.diff_splice_window(a_win, b_win, edited_is_a, start, end)
    }

    /// Re-diffs a window of `edited_win` around `[start, end]` against the
    /// corresponding window of `other_win` (whose text is unchanged since
    /// the last compute) and splices the result over the stale span,
    /// leaving everything outside the window untouched.
    ///
    /// The window's boundary lines are each the deep end of a run of
    /// [`DIFF_INCREMENTAL_CONTEXT`] consecutive `Same` lines in the *old*
    /// per-line result (`diff_anchor_before`/`diff_anchor_after`) — lines
    /// whose text is unchanged on both sides, by construction, since only
    /// `[start, end]` changed. A run that deep inside two otherwise-matching
    /// windows cannot be read any other way by a longest-common-subsequence
    /// diff, so the re-diffed window reproduces the exact same boundary
    /// classification the full diff would have, *and* this is still
    /// verified afterwards (`boundary_ok` below) rather than assumed: if the
    /// edit's effect reached past the anchors anyway (an adversarial or
    /// unexpectedly repetitive file), this returns `false` and the caller
    /// falls back to a correct, full recompute instead of trusting a bad
    /// splice.
    fn diff_splice_window(
        &mut self,
        a_win: WindowId,
        b_win: WindowId,
        edited_is_a: bool,
        start: usize,
        end: usize,
    ) -> bool {
        let (edited_win, other_win) = if edited_is_a {
            (a_win, b_win)
        } else {
            (b_win, a_win)
        };
        let Some(edited_bid) = self.windows.get(&edited_win).map(|w| w.buffer_id) else {
            return false;
        };
        let Some(other_bid) = self.windows.get(&other_win).map(|w| w.buffer_id) else {
            return false;
        };
        let Some(edited_len) = self
            .buffer_manager
            .get(edited_bid)
            .map(|bs| bs.buffer.len_lines())
        else {
            return false;
        };
        if end >= edited_len {
            return false;
        }
        let Some(da) = self.diff_results.get(&edited_win) else {
            return false;
        };
        if da.len() != edited_len {
            return false;
        }
        // Search strictly outside `[start, end]`: a boundary line at `start`
        // or `end` itself was part of the edit, so its *old* classification
        // in `da` is not guaranteed to still hold for the new text even if
        // it happens to read `Same` — only lines genuinely untouched by the
        // edit may count toward the anchor run.
        let (Some(lo), Some(hi)) = (
            diff_anchor_before(da, start.saturating_sub(1)),
            diff_anchor_after(da, end + 1),
        ) else {
            return false;
        };
        let Some(line_to_row) = self.diff_line_to_row.get(&edited_win) else {
            return false;
        };
        if hi >= line_to_row.len() {
            return false;
        }
        let (r_lo, r_hi) = (line_to_row[lo], line_to_row[hi]);
        if r_lo == usize::MAX || r_hi == usize::MAX || r_lo > r_hi {
            return false;
        }
        let Some(aligned_other) = self.diff_aligned.get(&other_win) else {
            return false;
        };
        if r_hi >= aligned_other.len() {
            return false;
        }
        let (Some(y_lo), Some(y_hi)) = (
            aligned_other[r_lo].source_line,
            aligned_other[r_hi].source_line,
        ) else {
            return false;
        };
        if y_lo > y_hi {
            return false;
        }
        let Some(edited_text) = self.diff_window_text(edited_bid, lo, hi) else {
            return false;
        };
        let Some(other_text) = self.diff_window_text(other_bid, y_lo, y_hi) else {
            return false;
        };

        self.diff_lines_recomputed
            .set(self.diff_lines_recomputed.get() + (hi - lo + 1) + (y_hi - y_lo + 1));
        let hunks = quadraui::compute_hunks(&edited_text, &other_text);
        let (mut sub_edited, mut sub_other, aligned_sub_edited, aligned_sub_other) =
            diff_state_from_hunks(&hunks, hi - lo + 1, y_hi - y_lo + 1);
        let (fill_edited, fill_other) = if edited_is_a {
            (DiffLine::Removed, DiffLine::Added)
        } else {
            (DiffLine::Added, DiffLine::Removed)
        };
        merge_short_same_runs(&mut sub_edited, fill_edited);
        merge_short_same_runs(&mut sub_other, fill_other);

        let boundary_ok = aligned_sub_edited.len() == r_hi - r_lo + 1
            && sub_edited.first() == Some(&DiffLine::Same)
            && sub_edited.last() == Some(&DiffLine::Same)
            && sub_other.first() == Some(&DiffLine::Same)
            && sub_other.last() == Some(&DiffLine::Same)
            && aligned_sub_edited.first().and_then(|e| e.source_line) == Some(0)
            && aligned_sub_other.first().and_then(|e| e.source_line) == Some(0);
        if !boundary_ok {
            return false;
        }

        // Same length as the span they replace, so nothing outside
        // [lo, hi] / [y_lo, y_hi] / [r_lo, r_hi] ever moves.
        if let Some(full) = self.diff_results.get_mut(&edited_win) {
            full[lo..=hi].copy_from_slice(&sub_edited);
        }
        if let Some(full) = self.diff_results.get_mut(&other_win) {
            full[y_lo..=y_hi].copy_from_slice(&sub_other);
        }
        if let Some(full) = self.diff_aligned.get_mut(&edited_win) {
            for (k, e) in aligned_sub_edited.iter().enumerate() {
                full[r_lo + k] = AlignedDiffEntry {
                    source_line: e.source_line.map(|l| l + lo),
                };
            }
        }
        if let Some(full) = self.diff_aligned.get_mut(&other_win) {
            for (k, e) in aligned_sub_other.iter().enumerate() {
                full[r_lo + k] = AlignedDiffEntry {
                    source_line: e.source_line.map(|l| l + y_lo),
                };
            }
        }
        Self::diff_patch_line_to_row(
            self.diff_line_to_row.get_mut(&edited_win),
            lo,
            hi,
            r_lo,
            &aligned_sub_edited,
        );
        Self::diff_patch_line_to_row(
            self.diff_line_to_row.get_mut(&other_win),
            y_lo,
            y_hi,
            r_lo,
            &aligned_sub_other,
        );

        self.diff_aligned_rev += 1;
        self.diff_pane_snapshot = self.diff_pane_signature(a_win, b_win);
        true
    }

    /// Rewrites `rows[window_start..=window_end]` from `aligned`'s local
    /// `source_line`s (offset by `row_base`), clearing a line the new
    /// window has no row for.
    fn diff_patch_line_to_row(
        rows: Option<&mut Vec<usize>>,
        window_start: usize,
        window_end: usize,
        row_base: usize,
        aligned: &[AlignedDiffEntry],
    ) {
        let Some(rows) = rows else { return };
        for line in window_start..=window_end {
            if line < rows.len() {
                rows[line] = usize::MAX;
            }
        }
        for (k, e) in aligned.iter().enumerate() {
            if let Some(local) = e.source_line {
                let line = window_start + local;
                if line < rows.len() {
                    rows[line] = row_base + k;
                }
            }
        }
    }

    /// Text of lines `[lo, hi]` (inclusive) of buffer `bid`, in the same
    /// newline-joined form `compute_diff_inner` builds for the whole file —
    /// see its doc comment for why exactly one trailing `\n` is stripped.
    /// Seeks directly by char index (`O(log n)`), so this costs the window's
    /// own size, not its position in the file.
    fn diff_window_text(&self, bid: BufferId, lo: usize, hi: usize) -> Option<String> {
        let bs = self.buffer_manager.get(bid)?;
        if hi >= bs.buffer.len_lines() {
            return None;
        }
        let content = &bs.buffer.content;
        let start_char = content.line_to_char(lo);
        let end_char = content.line_to_char(hi + 1);
        let text = content.slice(start_char..end_char).to_string();
        Some(text.strip_suffix('\n').map(str::to_string).unwrap_or(text))
    }

    /// Jump both diff windows to the first changed line, or reset to top if
    /// there are no changes.
    pub(crate) fn diff_jump_to_first_change(&mut self, left_win: WindowId, right_win: WindowId) {
        let first_change = self
            .diff_results
            .get(&right_win)
            .and_then(|d| d.iter().position(|s| *s != DiffLine::Same));
        if let Some(line) = first_change {
            for win_id in [left_win, right_win] {
                if let Some(w) = self.windows.get_mut(&win_id) {
                    w.view.cursor.line = line;
                    w.view.cursor.col = 0;
                    w.view.scroll_top = line.saturating_sub(3);
                }
            }
        } else {
            for win_id in [left_win, right_win] {
                if let Some(w) = self.windows.get_mut(&win_id) {
                    w.view.cursor.line = 0;
                    w.view.cursor.col = 0;
                    w.view.scroll_top = 0;
                }
            }
        }
    }

    /// Returns true if the editor is currently in a two-window diff view and
    /// at least one of the diff windows belongs to the active group.
    pub fn is_in_diff_view(&self) -> bool {
        if let Some((a, b)) = self.diff_window_pair {
            if a == b {
                return false;
            }
            // Check all groups so the toolbar appears on every group
            // that contains a diff window, not just the active one.
            for group in self.editor_groups.values() {
                let win_ids = group.active_tab().layout.window_ids();
                if win_ids.contains(&a) || win_ids.contains(&b) {
                    return true;
                }
            }
            false
        } else {
            false
        }
    }

    /// Collects contiguous runs of non-`DiffLine::Same` lines for a given window
    /// as `(start_line, end_line)` inclusive pairs.
    pub fn diff_change_regions(&self, win_id: WindowId) -> Vec<(usize, usize)> {
        let results = match self.diff_results.get(&win_id) {
            Some(r) => r,
            None => return vec![],
        };
        let mut regions = Vec::new();
        let mut i = 0;
        while i < results.len() {
            if results[i] != DiffLine::Same {
                let start = i;
                while i < results.len() && results[i] != DiffLine::Same {
                    i += 1;
                }
                regions.push((start, i - 1));
            } else {
                i += 1;
            }
        }
        regions
    }

    /// Jump to the next change region in the diff view.
    pub(crate) fn diff_jump_next(&mut self) {
        let win_id = self.active_window_id();
        let regions = self.diff_change_regions(win_id);
        if regions.is_empty() {
            self.message = "No changes in diff".to_string();
            return;
        }
        let cur = self.view().cursor.line;
        // Find first region starting past cursor.
        let (target, region_idx, wrapped) = if let Some((i, &(start, _))) =
            regions.iter().enumerate().find(|&(_, &(s, _))| s > cur)
        {
            (start, i, false)
        } else {
            (regions[0].0, 0, true)
        };
        self.view_mut().cursor.line = target;
        self.view_mut().cursor.col = 0;
        self.scroll_cursor_center();
        if wrapped {
            self.message = "Wrapped to first change".to_string();
        }
        // Move partner window's cursor to the corresponding change region.
        self.diff_sync_partner_cursor(win_id, region_idx);
    }

    /// Jump to the previous change region in the diff view.
    pub(crate) fn diff_jump_prev(&mut self) {
        let win_id = self.active_window_id();
        let regions = self.diff_change_regions(win_id);
        if regions.is_empty() {
            self.message = "No changes in diff".to_string();
            return;
        }
        let cur = self.view().cursor.line;
        // Find last region ending before cursor.
        let (target, region_idx, wrapped) = if let Some((i, &(start, _))) = regions
            .iter()
            .enumerate()
            .rev()
            .find(|&(_, &(_, e))| e < cur)
        {
            (start, i, false)
        } else {
            let last_idx = regions.len() - 1;
            (regions[last_idx].0, last_idx, true)
        };
        self.view_mut().cursor.line = target;
        self.view_mut().cursor.col = 0;
        self.scroll_cursor_center();
        if wrapped {
            self.message = "Wrapped to last change".to_string();
        }
        // Move partner window's cursor to the corresponding change region.
        self.diff_sync_partner_cursor(win_id, region_idx);
    }

    /// Move the partner diff window's cursor to the change region at `region_idx`.
    pub(crate) fn diff_sync_partner_cursor(&mut self, active_win: WindowId, region_idx: usize) {
        let (a, b) = match self.diff_window_pair {
            Some(pair) => pair,
            None => return,
        };
        let partner = if active_win == a {
            b
        } else if active_win == b {
            a
        } else {
            return;
        };
        let partner_regions = self.diff_change_regions(partner);
        if let Some(&(start, _)) = partner_regions.get(region_idx) {
            if let Some(w) = self.windows.get_mut(&partner) {
                w.view.cursor.line = start;
                w.view.cursor.col = 0;
            }
        }
        // Sync scroll so both windows are aligned.
        self.sync_scroll_binds();
    }

    /// Toggle hiding of unchanged sections in the diff view using folds.
    pub fn diff_toggle_hide_unchanged(&mut self) {
        if self.diff_window_pair.is_none() {
            self.message = "Not in diff mode".to_string();
            return;
        }
        self.diff_unchanged_hidden = !self.diff_unchanged_hidden;
        if self.diff_unchanged_hidden {
            self.diff_apply_folds();
            // Check if any folds were actually created.
            let has_folds = if let Some((a, b)) = self.diff_window_pair {
                let af = self
                    .windows
                    .get(&a)
                    .map(|w| !w.view.folds.is_empty())
                    .unwrap_or(false);
                let bf = self
                    .windows
                    .get(&b)
                    .map(|w| !w.view.folds.is_empty())
                    .unwrap_or(false);
                af || bf
            } else {
                false
            };
            if has_folds {
                self.message = "Unchanged sections hidden".to_string();
            } else {
                self.diff_unchanged_hidden = false;
                self.message = "All lines are near changes — nothing to hide".to_string();
            }
        } else {
            // Open all folds on both diff windows.
            if let Some((a, b)) = self.diff_window_pair {
                if let Some(w) = self.windows.get_mut(&a) {
                    w.view.open_all_folds();
                }
                if let Some(w) = self.windows.get_mut(&b) {
                    w.view.open_all_folds();
                }
            }
            self.message = "Unchanged sections visible".to_string();
        }
    }

    /// Fold regions (buffer-line ranges to close) that hide the unchanged
    /// sections of each diff window, or `None` when there is nothing to hide.
    ///
    /// Uses the aligned diff sequences (same length on both sides) so that
    /// fold regions correspond correctly even when the two buffers have
    /// different line counts due to insertions/deletions.
    fn diff_fold_layout(&self) -> Option<Vec<(WindowId, FoldRanges)>> {
        let (a_win, b_win) = self.diff_window_pair?;
        let aligned_a = self.diff_aligned.get(&a_win).cloned().unwrap_or_default();
        let aligned_b = self.diff_aligned.get(&b_win).cloned().unwrap_or_default();
        let a_results = self.diff_results.get(&a_win).cloned().unwrap_or_default();
        let b_results = self.diff_results.get(&b_win).cloned().unwrap_or_default();
        let visual_rows = aligned_a.len().max(aligned_b.len());
        if visual_rows == 0 {
            return None;
        }

        // Build a per-visual-row "changed" flag: true if either side has a
        // non-Same line or a padding filler at that row.
        let mut changed = vec![false; visual_rows];
        for (row, entry) in aligned_a.iter().enumerate() {
            match entry.source_line {
                Some(line) if line < a_results.len() && a_results[line] != DiffLine::Same => {
                    changed[row] = true;
                }
                None => changed[row] = true, // padding
                _ => {}
            }
        }
        for (row, entry) in aligned_b.iter().enumerate() {
            match entry.source_line {
                Some(line) if line < b_results.len() && b_results[line] != DiffLine::Same => {
                    changed[row] = true;
                }
                None => changed[row] = true,
                _ => {}
            }
        }

        // Mark context lines around changes as visible.
        let mut visible = vec![false; visual_rows];
        for (row, &is_changed) in changed.iter().enumerate() {
            if is_changed {
                let ctx_start = row.saturating_sub(DIFF_CONTEXT_LINES);
                let ctx_end = (row + DIFF_CONTEXT_LINES).min(visual_rows - 1);
                for v in visible.iter_mut().take(ctx_end + 1).skip(ctx_start) {
                    *v = true;
                }
            }
        }

        if visible.iter().all(|&v| v) {
            return None; // nothing to fold
        }

        // For each window, translate visible visual rows to buffer lines,
        // then fold the buffer lines that are not visible.
        let mut layout = Vec::new();
        for (win_id, aligned) in [(a_win, &aligned_a), (b_win, &aligned_b)] {
            let buf_lines = if let Some(w) = self.windows.get(&win_id) {
                self.buffer_manager
                    .get(w.buffer_id)
                    .map(|bs| bs.buffer.len_lines())
                    .unwrap_or(0)
            } else {
                continue;
            };
            if buf_lines == 0 {
                continue;
            }

            // Mark which buffer lines should be visible.
            let mut buf_visible = vec![false; buf_lines];
            for (row, entry) in aligned.iter().enumerate() {
                if row < visible.len() && visible[row] {
                    if let Some(line) = entry.source_line {
                        if line < buf_lines {
                            buf_visible[line] = true;
                        }
                    }
                }
            }

            // Collect contiguous invisible runs as fold regions.
            let mut folds = Vec::new();
            let mut i = 0;
            while i < buf_lines {
                if !buf_visible[i] {
                    let start = i;
                    while i < buf_lines && !buf_visible[i] {
                        i += 1;
                    }
                    folds.push((start, i - 1));
                } else {
                    i += 1;
                }
            }

            layout.push((win_id, folds));
        }
        Some(layout)
    }

    /// Apply folds to hide unchanged sections in both diff windows.
    pub(crate) fn diff_apply_folds(&mut self) {
        let Some(layout) = self.diff_fold_layout() else {
            return;
        };
        for (win_id, folds) in layout {
            if let Some(w) = self.windows.get_mut(&win_id) {
                w.view.open_all_folds();
                for &(start, end) in &folds {
                    w.view.close_fold(start, end);
                }
            }
            self.diff_fold_applied.insert(win_id, folds);
        }
    }

    /// Re-hides unchanged sections after the diff was recomputed from edited
    /// text. A window whose fold layout is unchanged keeps its folds exactly
    /// as the user left them (opened folds stay open). Otherwise its folds are
    /// rebuilt, except regions the user had opened and any region containing
    /// the window's cursor line, which stay open so the text being edited never disappears.
    fn diff_refold_keeping_cursor_visible(&mut self) {
        let layout = self.diff_fold_layout();
        let windows: Vec<WindowId> = self
            .diff_window_pair
            .map(|(a, b)| vec![a, b])
            .unwrap_or_default();
        for win_id in windows {
            let folds = layout
                .as_ref()
                .and_then(|l| l.iter().find(|(w, _)| *w == win_id))
                .map(|(_, f)| f.clone())
                .unwrap_or_default();
            if self.diff_fold_applied.get(&win_id) == Some(&folds) {
                continue;
            }
            let previously_applied = self.diff_fold_applied.get(&win_id);
            if let Some(w) = self.windows.get_mut(&win_id) {
                let cursor_line = w.view.cursor.line;
                // Regions the user opened since they were applied stay open.
                let opened_by_user: Vec<(usize, usize)> = previously_applied
                    .map(|prev| {
                        prev.iter()
                            .copied()
                            .filter(|&(start, end)| {
                                !w.view
                                    .folds
                                    .iter()
                                    .any(|f| f.start == start && f.end == end)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                w.view.open_all_folds();
                for &(start, end) in &folds {
                    if !(start..=end).contains(&cursor_line)
                        && !opened_by_user.contains(&(start, end))
                    {
                        w.view.close_fold(start, end);
                    }
                }
            }
            self.diff_fold_applied.insert(win_id, folds);
        }
    }

    /// Helper: extract change regions from a diff results array (no self needed).
    #[allow(dead_code)]
    pub(crate) fn change_regions_from_results(results: &[DiffLine]) -> Vec<(usize, usize)> {
        let mut regions = Vec::new();
        let mut i = 0;
        while i < results.len() {
            if results[i] != DiffLine::Same {
                let start = i;
                while i < results.len() && results[i] != DiffLine::Same {
                    i += 1;
                }
                regions.push((start, i - 1));
            } else {
                i += 1;
            }
        }
        regions
    }

    /// Returns `(current_1based, total)` for the diff toolbar label, or `None`
    /// if not in diff view or no changes exist.
    /// Count unified diff hunks by walking both windows' diff results in
    /// parallel.  A hunk is any contiguous region where at least one side
    /// has non-Same lines.  Returns the hunk regions for the *active* window
    /// alongside the unified total.
    pub fn diff_unified_regions(&self) -> (Vec<(usize, usize)>, usize) {
        let (a_win, b_win) = match self.diff_window_pair {
            Some(pair) => pair,
            None => return (vec![], 0),
        };
        let active = self.active_window_id();
        let other = if active == a_win { b_win } else { a_win };

        let active_regions = self.diff_change_regions(active);
        let other_regions = self.diff_change_regions(other);

        // Build a unified count by merging both sides' regions based on
        // matching Same-line positions.  The two sides have the same number
        // of Same lines (by construction of the diff), so we use the Same
        // lines as synchronisation points.
        //
        // Simple approach: use the side with more regions as the total.
        // This works because each logical change produces a region on at
        // least one side, and the side with more regions has the correct
        // count (the other side just merges adjacent hunks due to missing
        // Removed/Added lines).
        let total = active_regions.len().max(other_regions.len());
        (active_regions, total)
    }

    pub fn diff_current_change_index(&self) -> Option<(usize, usize)> {
        let (regions, total) = self.diff_unified_regions();
        if total == 0 {
            return None;
        }
        let cur = self.view().cursor.line;
        // Find which region the cursor is in or closest after.
        for (i, &(start, end)) in regions.iter().enumerate() {
            if cur >= start && cur <= end {
                return Some((i + 1, total));
            }
            if start > cur {
                return Some((i + 1, total));
            }
        }
        // Cursor is past all regions on the active side — show total.
        Some((total, total))
    }

    // =======================================================================
    // Preview mode
    // =======================================================================

    /// Refresh the cached `preview_buffer_id` mirror from `preview_tab`,
    /// the single source of truth for which buffer, if any, is currently
    /// the preview. Call after every `preview_tab` mutation.
    pub(super) fn sync_preview_buffer_id(&mut self) {
        self.preview_buffer_id = self
            .preview_tab
            .docs
            .iter()
            .find(|d| self.preview_tab.is_preview(&d.id))
            .and_then(|d| d.id.parse::<usize>().ok())
            .map(BufferId);
    }

    /// Promote `buffer_id` out of preview into a permanent tab via the
    /// shared preview tier, then sync buffer/tab state to match. A no-op
    /// when `buffer_id` isn't currently the preview.
    pub(super) fn preview_tab_promote(&mut self, buffer_id: BufferId) {
        if self.preview_tab.promote(buffer_id.to_string()).is_some() {
            if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                state.preview = false;
            }
        }
        self.sync_preview_buffer_id();
    }

    /// Open a file in the current window with the given mode.
    ///
    /// - `Preview`: Replaces any existing preview buffer. The tab shows italic/dimmed.
    /// - `Permanent`: Opens the file as a normal, persistent buffer.
    ///
    /// If the file is already open as a permanent buffer, just switches to it regardless of mode.
    ///
    /// Neovim treats landing on a different buffer this way as jump-worthy
    /// regardless of line — records a jumplist entry for the
    /// pre-switch position. See [`Engine::open_file_for_jump_recovery`] for
    /// the one caller (jumplist navigation's own recovery fallback) that
    /// must NOT record another jump while replaying one.
    pub fn open_file_with_mode(&mut self, path: &Path, mode: OpenMode) -> Result<(), String> {
        self.open_file_with_mode_impl(path, mode, true)
    }

    /// [`Engine::apply_jump_list_entry`]'s fallback when the recorded pane no
    /// longer exists: opens `path` into the current window without pushing a
    /// new jumplist entry. This call *is* jumplist navigation, not a
    /// jump-worthy event in its own right — recording here would corrupt the
    /// list a `<C-o>`/`<C-i>` walk is trying to replay.
    pub(crate) fn open_file_for_jump_recovery(&mut self, path: &Path) -> Result<(), String> {
        self.open_file_with_mode_impl(path, OpenMode::Permanent, false)
    }

    fn open_file_with_mode_impl(
        &mut self,
        path: &Path,
        mode: OpenMode,
        record_jump: bool,
    ) -> Result<(), String> {
        // End any open Insert session before this file becomes active — the
        // same cleanup `Esc` performs. Needed even when the reuse-pristine
        // branch below ends up keeping the same `BufferId` (renaming the
        // still-pristine startup scratch buffer in place):
        // `switch_window_buffer`'s own `current_id != buffer_id` guard
        // wouldn't see that case as a change at all, since the id never
        // changes.
        self.escape_to_normal();
        // Check which buffers exist before opening (to detect reuse vs creation)
        let existing_ids: Vec<_> = self.buffer_manager.list();
        let current = self.active_buffer_id();

        // Neovim's `:edit` (and anything else routed through this fn — gf,
        // jumplist navigation, panel/git/DAP opens, CLI startup) renames the
        // still-pristine startup scratch buffer in place instead of leaving
        // it behind as a numbered phantom -- but only when this
        // would otherwise *create* a brand-new buffer. If `path` is already
        // open under a different id, switching to that existing buffer wins
        // and the pristine buffer is left untouched (verified against real
        // Neovim: `:new` then `:edit <already-open-file>` leaves the fresh
        // scratch buffer behind as an orphaned "[No Name]").
        let reuse_pristine =
            self.is_pristine_scratch_buffer(current) && !self.buffer_manager.is_path_open(path);

        let buffer_id = if reuse_pristine {
            self.buffer_manager
                .reopen_buffer(current, path)
                .map_err(|e| format!("Error: {}", e))?;
            current
        } else {
            self.buffer_manager
                .open_file(path)
                .map_err(|e| format!("Error: {}", e))?
        };
        self.buffer_manager
            .apply_language_map(buffer_id, &self.settings.language_map);

        let already_existed = !reuse_pristine && existing_ids.contains(&buffer_id);
        let is_already_permanent = already_existed
            && self
                .buffer_manager
                .get(buffer_id)
                .is_some_and(|s| !s.preview);

        // Record the pre-switch position before anything below moves the
        // active buffer out from under it — only when this call actually
        // lands on a different buffer, since a same-file `:e` reload is not
        // "another file" (and would otherwise dedupe away via
        // `append_jump_list_entry`'s top-entry check anyway, but not before
        // stamping a possibly-stale `''` mark). Also skip when leaving a
        // still-pristine scratch buffer -- real Neovim doesn't record that
        // either (`is_pristine_scratch_buffer`'s doc comment). `reuse_pristine`
        // implies `current == buffer_id`, so this condition is already false
        // in that case; spelled out via `is_pristine_scratch_buffer` (not
        // `reuse_pristine`) so the jump-skip still applies when `path` was
        // already open elsewhere and we didn't reuse.
        if record_jump && current != buffer_id && !self.is_pristine_scratch_buffer(current) {
            self.push_jump_location();
        }

        // If buffer already exists as permanent, just switch to it
        if is_already_permanent && !self.preview_tab.is_preview(buffer_id.to_string()) {
            if current != buffer_id {
                self.buffer_manager.alternate_buffer = Some(current);
            }
            self.switch_window_buffer(buffer_id);
            self.message = format!("\"{}\"", path.display());
            self.explorer_reveal_path(path);
            return Ok(());
        }

        match mode {
            OpenMode::Preview => {
                // Ask the shared preview tier to open/replace
                // the preview slot; it tells us which old preview buffer, if
                // any, was displaced so we can unload it.
                let label = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let events = self
                    .preview_tab
                    .open_preview(WorkspaceDoc::new(buffer_id.to_string(), label));
                for ev in &events {
                    if let WorkspaceEvent::Closed { id, .. } = ev {
                        if let Ok(raw) = id.parse::<usize>() {
                            let old_id = BufferId(raw);
                            if old_id != buffer_id {
                                let _ = self.delete_buffer(old_id, true);
                            }
                        }
                    }
                }
                // Mark as preview
                if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                    state.preview = true;
                }
                self.sync_preview_buffer_id();
            }
            OpenMode::Permanent => {
                // If it was a preview, promote it
                self.preview_tab_promote(buffer_id);
            }
        }

        if current != buffer_id {
            self.buffer_manager.alternate_buffer = Some(current);
        }
        self.switch_window_buffer(buffer_id);
        self.refresh_git_diff(buffer_id);
        self.message = format!("\"{}\"", path.display());
        self.lsp_did_open(buffer_id);
        // Watch the file for external changes
        self.watch_file(path);
        self.explorer_reveal_path(path);
        Ok(())
    }
}

// ─── File watching ──────────────────────────────────────────────────────

impl Engine {
    /// Initialize the file watcher. Called once from `Engine::new()`.
    pub(crate) fn init_file_watcher(&mut self) {
        use notify::{RecommendedWatcher, Watcher};

        let (tx, rx) = std::sync::mpsc::channel();
        match RecommendedWatcher::new(tx, notify::Config::default()) {
            Ok(watcher) => {
                self.file_watcher = Some(watcher);
                self.file_watcher_rx = Some(rx);
            }
            Err(_) => {
                // File watching unavailable — not fatal
            }
        }
    }

    /// Replace the OS file watcher with a channel the test feeds, so an
    /// outcome does not depend on how quickly the OS delivers events.
    #[cfg(test)]
    pub(crate) fn file_watcher_from_channel(
        &mut self,
    ) -> std::sync::mpsc::Sender<notify::Result<notify::Event>> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.file_watcher = None;
        self.file_watcher_rx = Some(rx);
        tx
    }

    /// Add a file to the watch list.
    pub(crate) fn watch_file(&mut self, path: &Path) {
        use notify::{RecursiveMode, Watcher};

        if let Some(ref mut watcher) = self.file_watcher {
            let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            let _ = watcher.watch(&canonical, RecursiveMode::NonRecursive);
        }
    }

    /// Remove a file from the watch list.
    pub(crate) fn unwatch_file(&mut self, path: &Path) {
        use notify::Watcher;

        if let Some(ref mut watcher) = self.file_watcher {
            let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            let _ = watcher.unwatch(&canonical);
        }
    }

    /// Re-read the current git branch if enough time has passed since the last
    /// check. Catches external branch changes (e.g. `git checkout` in a shell).
    /// Returns `true` if the branch changed (so the caller can redraw).
    /// Called from the backend's tick function.
    pub fn tick_git_branch(&mut self) -> bool {
        let now = std::time::Instant::now();
        let should_check = match self.last_git_branch_check {
            None => true,
            Some(prev) => now.duration_since(prev) >= std::time::Duration::from_secs(2),
        };
        if !should_check {
            return false;
        }
        self.last_git_branch_check = Some(now);
        let dir = self.git_dir();
        let fresh = crate::core::git::current_branch(&dir);
        if fresh != self.git_branch {
            self.git_branch = fresh.clone();
            // Notify plugins (e.g. git-insights panel) so they can refresh.
            // Arg is the new branch name, or empty string if detached/not a repo.
            let arg = fresh.unwrap_or_default();
            self.plugin_event("git_branch_changed", &arg);
            true
        } else {
            false
        }
    }

    /// Poll the file watcher: reload (or offer to reload) open buffers
    /// changed on disk, and feed entries created, removed or renamed in the
    /// explorer's folders to its live refresh. Returns `true` when a redraw
    /// is needed. Called from the backend's tick function.
    pub fn tick_file_watcher(&mut self) -> bool {
        use notify::event::ModifyKind;
        use notify::EventKind;

        let mut modified_paths: Vec<PathBuf> = Vec::new();
        let mut listing_changes: Vec<PathBuf> = Vec::new();
        if let Some(ref rx) = self.file_watcher_rx {
            while let Ok(event) = rx.try_recv() {
                let Ok(event) = event else { continue };
                // Content and metadata changes never alter a folder listing.
                let lists = !matches!(
                    event.kind,
                    EventKind::Access(_)
                        | EventKind::Modify(ModifyKind::Data(_))
                        | EventKind::Modify(ModifyKind::Metadata(_))
                );
                let reloads = matches!(event.kind, EventKind::Modify(_) | EventKind::Create(_));
                for path in event.paths {
                    if lists {
                        listing_changes.push(path.clone());
                    }
                    if reloads {
                        let canonical = path.canonicalize().unwrap_or(path);
                        if !self.file_watcher_pending.contains(&canonical)
                            && !modified_paths.contains(&canonical)
                        {
                            modified_paths.push(canonical);
                        }
                    }
                }
            }
        }
        for path in &listing_changes {
            self.explorer_note_fs_change(path);
        }
        let mut redraw = false;

        for path in modified_paths {
            // Only prompt for files we have open
            let has_buffer = self.buffer_manager.list().iter().any(|&bid| {
                self.buffer_manager
                    .get(bid)
                    .and_then(|s| s.file_path.as_deref())
                    .map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()))
                    == Some(path.clone())
            });

            if !has_buffer {
                continue;
            }

            // Check if the buffer is dirty — if so, show a dialog; if not, auto-reload
            let is_dirty = self.buffer_manager.list().iter().any(|&bid| {
                self.buffer_manager
                    .get(bid)
                    .filter(|s| {
                        s.file_path
                            .as_deref()
                            .map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()))
                            == Some(path.clone())
                    })
                    .is_some_and(|s| s.dirty)
            });

            if is_dirty && self.disk_matches_last_sync(&path) {
                // The event is the echo of vimcode's own save, and typing
                // has already resumed: nothing outside touched the file.
                continue;
            }
            if is_dirty {
                // Mark as pending so we don't show multiple dialogs
                self.file_watcher_pending.insert(path.clone());
                let display = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().to_string());
                self.show_dialog(
                    "file_changed",
                    "File Changed",
                    vec![format!(
                        "\"{}\" has been changed outside the editor.",
                        display
                    )],
                    vec![
                        DialogButton {
                            label: "Reload".to_string(),
                            action: format!("file_reload:{}", path.display()),
                            hotkey: 'r',
                        },
                        DialogButton {
                            label: "Keep".to_string(),
                            action: format!("file_keep:{}", path.display()),
                            hotkey: 'k',
                        },
                    ],
                );
            } else {
                // Auto-reload non-dirty buffers
                self.reload_file_from_disk(&path);
            }
            redraw = true;
        }
        redraw |= self.explorer_tick_watch();
        redraw
    }

    /// Whether `canonical`'s modification time is still the one recorded
    /// when its buffer last read or wrote the file.
    fn disk_matches_last_sync(&self, canonical: &Path) -> bool {
        let Ok(on_disk) = std::fs::metadata(canonical).and_then(|m| m.modified()) else {
            return false;
        };
        self.buffer_manager.iter().any(|(_, s)| {
            s.file_mtime == Some(on_disk)
                && s.file_path
                    .as_deref()
                    .is_some_and(|p| p.canonicalize().is_ok_and(|c| c == canonical))
        })
    }

    /// Reload a buffer's content from disk.
    fn reload_file_from_disk(&mut self, path: &Path) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let bid = self.buffer_manager.list().iter().find_map(|&bid| {
            let s = self.buffer_manager.get(bid)?;
            let fp = s.file_path.as_deref()?;
            if fp.canonicalize().unwrap_or_else(|_| fp.to_path_buf()) == canonical {
                Some(bid)
            } else {
                None
            }
        });

        if let Some(bid) = bid {
            self.reload_changed_buffer(bid);
        }
        self.file_watcher_pending.remove(&canonical);
    }

    /// Handle file watcher dialog responses.
    pub(crate) fn handle_file_watcher_action(&mut self, action: &str) {
        if let Some(path_str) = action.strip_prefix("file_reload:") {
            let path = PathBuf::from(path_str);
            self.reload_file_from_disk(&path);
        } else if let Some(path_str) = action.strip_prefix("file_keep:") {
            let path = PathBuf::from(path_str);
            let canonical = path.canonicalize().unwrap_or(path);
            self.file_watcher_pending.remove(&canonical);
        }
    }
}

// ─── Additional methods (extracted from mod.rs) ─────────────────────────

impl Engine {
    // ─── Workspace / Open Folder ──────────────────────────────────────────────

    /// Open a folder as the new working directory.  Clears all buffers/tabs,
    /// resets the explorer root, and loads any per-project session state.
    pub fn open_folder(&mut self, path: &Path) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

        // Opening a folder — a directory launch's own first call into
        // this method, or a later explicit switch (Open Folder, a recent
        // workspace, ...) — consumes any still-set file-argument launch
        // force: see `file_argument_startup`'s own doc for why leaving it
        // set here would otherwise pin a *later* `sync_app_shell_sidebar_
        // visibility()` call (e.g. `Engine::open_recent_workspace`'s own,
        // right after this method returns) to re-derive the sidebar
        // hidden regardless of the new workspace's own settings/session.
        // A no-op for the directory-launch call, since the flag is never
        // set on that path in the first place.
        self.file_argument_startup = false;

        // Save current per-workspace session before switching
        if let Some(ref root) = self.workspace_root.clone() {
            self.save_session_for_workspace(root);
        }

        // Restore user settings baseline before applying any new folder overlay
        if let Some(base) = self.base_settings.take() {
            self.settings = *base;
        }

        // Check if the new folder has a per-folder settings file to apply as overlay
        let folder_settings_path = canonical.join(".vimcode").join("settings.json");
        if folder_settings_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&folder_settings_path) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(obj) = json.as_object() {
                        // Save baseline before overlay
                        self.base_settings = Some(Box::new(self.settings.clone()));
                        for (key, value) in obj {
                            let arg = match value {
                                serde_json::Value::Bool(b) => {
                                    if *b {
                                        key.clone()
                                    } else {
                                        format!("no{}", key)
                                    }
                                }
                                serde_json::Value::Number(n) => format!("{}={}", key, n),
                                serde_json::Value::String(s) => format!("{}={}", key, s),
                                _ => continue,
                            };
                            self.settings.parse_set_option(&arg).ok();
                        }
                    }
                }
            }
        }

        // Delete swap files for all current buffers before discarding them.
        self.cleanup_all_swaps();

        // Clear all existing buffers and tabs, reset to single empty window
        self.buffer_manager = crate::core::buffer_manager::BufferManager::new();
        let buffer_id = self.buffer_manager.create();
        let window_id = crate::core::window::WindowId(self.next_window_id);
        self.next_window_id += 1;
        let window = crate::core::window::Window::new(window_id, buffer_id);
        self.windows.clear();
        self.windows.insert(window_id, window);
        let tab = crate::core::tab::Tab::new(crate::core::tab::TabId(self.next_tab_id), window_id);
        self.next_tab_id += 1;
        self.editor_groups.clear();
        let gid = GroupId(0);
        self.editor_groups.insert(gid, EditorGroup::new(tab));
        self.active_group = gid;
        self.group_layout = GroupLayout::leaf(gid);
        self.next_group_id = 1;
        self.mode = Mode::Normal;

        // Update cwd + workspace root + process working directory
        self.cwd = canonical.clone();
        self.workspace_root = Some(canonical.clone());
        #[cfg(test)]
        let move_process_cwd = !crate::test_cwd::process_chdir_suppressed();
        #[cfg(not(test))]
        let move_process_cwd = true;
        if move_process_cwd {
            let _ = std::env::set_current_dir(&canonical);
        }

        // Reset explorer state for the new workspace. The old
        // workspace's `explorer_expanded` paths don't apply here, and the
        // new root needs to be in the set so `build_explorer_rows` shows
        // top-level entries instead of just the collapsed root.
        self.explorer_expanded.clear();
        self.explorer_expanded.insert(canonical.clone());

        // Rebuild `explorer_rows` against the new root right away. Without
        // this, the cache built by `Engine::new_from_state`'s startup-time
        // `explorer_rebuild_rows()` call still reflects whatever directory
        // the process happened to start in, and nothing else repaints the
        // sidebar before the first frame — the Explorer shows that stale
        // root until some other path (e.g. opening a file) rebuilds it.
        self.explorer_rebuild_rows();

        // Update git branch
        self.git_branch = git::current_branch(&canonical);

        // Load per-project session (restores open files + positions)
        let ws_session = SessionState::load_for_workspace(&canonical);
        self.apply_saved_sidebar_width(&ws_session);
        // Restore open files from session
        let open_files: Vec<PathBuf> = ws_session.open_files.clone();
        let active_file = ws_session.active_file.clone();
        // Merge relevant session fields
        self.session.file_positions = ws_session.file_positions;
        // Add to recent workspaces in global session
        self.session.add_recent_workspace(&canonical);

        // Re-open session files
        for fp in &open_files {
            self.open_file_in_tab(fp);
        }
        // Focus the previously active file
        if let Some(ref af) = active_file {
            self.open_file_in_tab(af);
        }

        self.message = format!("Opened folder: {}", canonical.display());
    }

    /// Open `path` as the new workspace from a recent-workspaces entry
    /// (the welcome panel's recent list, or the `:AiSessions`-style recent
    /// workspace picker): switches via [`Engine::open_folder`], then focuses
    /// the explorer on the active file so its row renders with the focused
    /// selection background (inactive_selected_bg is too close to surface_bg
    /// to read in GTK), re-reveals the active file (`open_file_in_tab`
    /// already did it once during session restore, but the
    /// `explorer_needs_refresh` below triggers a backend rebuild that can
    /// desync the cached row index, so the re-reveal is not redundant), and
    /// asks the backends to refresh.
    ///
    /// `open_folder` leaves `self.app_shell`'s sidebar visibility (and
    /// `self.session.explorer_visible`) exactly as they were before the
    /// switch — it never calls [`Self::sync_app_shell_sidebar_visibility`]
    /// itself. Called from the no-workspace state, that stale value is
    /// `false` (`derived_sidebar_visible` forces it off while
    /// `has_no_workspace()`), so claiming `explorer_has_focus` without first
    /// forcing the sidebar on would land keyboard focus on a sidebar that
    /// isn't actually painted — every key then silently swallows
    /// (`handle_key`'s `explorer_has_focus` intercept) with no visible focus
    /// indicator. Setting `session.explorer_visible` and re-deriving before
    /// claiming focus keeps the two in agreement.
    pub fn open_recent_workspace(&mut self, path: &Path) {
        self.open_folder(path);
        self.session.explorer_visible = true;
        self.sync_app_shell_sidebar_visibility();
        self.explorer_has_focus = true;
        self.explorer_reveal_active_file();
        self.explorer_needs_refresh = true;
    }

    /// Move the welcome panel's keyboard focus to the next widget below
    /// (`OpenFolderButton` -> `RecentItem(0)` -> `RecentItem(1)` -> ...),
    /// clamped at the last recent-workspaces row. No-op with no recents.
    ///
    /// Also clamps an *existing* `RecentItem` focus back to
    /// `OpenFolderButton` when `recent_workspaces` is empty: that combination
    /// is otherwise a dead state — `paint_welcome_panel` returns before
    /// building the list, so the button loses its highlight and Enter does
    /// nothing (`welcome_activate_focus`'s `checked_sub` yields `None`).
    pub fn welcome_focus_down(&mut self) {
        if self.session.recent_workspaces.is_empty() {
            self.welcome_focus = WelcomeFocus::OpenFolderButton;
            return;
        }
        let last = self.session.recent_workspaces.len().saturating_sub(1);
        self.welcome_focus = match self.welcome_focus {
            WelcomeFocus::OpenFolderButton => WelcomeFocus::RecentItem(0),
            WelcomeFocus::RecentItem(i) => {
                WelcomeFocus::RecentItem(i.min(last).saturating_add(1).min(last))
            }
        };
    }

    /// Move the welcome panel's keyboard focus to the widget above,
    /// clamped at the "Open Folder" button. Same empty-list clamp as
    /// [`Self::welcome_focus_down`].
    pub fn welcome_focus_up(&mut self) {
        if self.session.recent_workspaces.is_empty() {
            self.welcome_focus = WelcomeFocus::OpenFolderButton;
            return;
        }
        self.welcome_focus = match self.welcome_focus {
            WelcomeFocus::OpenFolderButton => WelcomeFocus::OpenFolderButton,
            WelcomeFocus::RecentItem(0) => WelcomeFocus::OpenFolderButton,
            WelcomeFocus::RecentItem(i) => WelcomeFocus::RecentItem(i - 1),
        };
    }

    /// Activate whatever `welcome_focus` currently points at: the Open
    /// Folder button yields an action the UI layer must dispatch (shows the
    /// native folder picker); a recent-workspace row is opened directly, no
    /// picker involved.
    pub fn welcome_activate_focus(&mut self) -> EngineAction {
        match self.welcome_focus {
            WelcomeFocus::OpenFolderButton => EngineAction::OpenFolderDialog,
            WelcomeFocus::RecentItem(i) => {
                // Most-recently-opened first, mirroring the `.rev()` the
                // welcome panel's paint side lists recent workspaces in.
                let recents = &self.session.recent_workspaces;
                if let Some(path) = recents
                    .len()
                    .checked_sub(1 + i)
                    .map(|idx| recents[idx].clone())
                {
                    self.open_recent_workspace(&path);
                }
                EngineAction::None
            }
        }
    }

    /// Parse and load a `.vimcode-workspace` JSON file.
    pub fn open_workspace(&mut self, ws_path: &Path) {
        let content = match std::fs::read_to_string(ws_path) {
            Ok(c) => c,
            Err(e) => {
                self.message = format!("Cannot read workspace: {}", e);
                return;
            }
        };
        let json: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                self.message = format!("Invalid workspace JSON: {}", e);
                return;
            }
        };

        // Resolve folder path relative to workspace file
        let ws_dir = ws_path.parent().unwrap_or(Path::new("."));
        let folder_rel = json
            .get("folders")
            .and_then(|f| f.as_array())
            .and_then(|a| a.first())
            .and_then(|e| e.get("path"))
            .and_then(|p| p.as_str())
            .unwrap_or(".");
        let folder_path = ws_dir.join(folder_rel);
        self.workspace_file = Some(ws_path.to_path_buf());

        // Apply any settings overrides from workspace
        if let Some(settings_obj) = json.get("settings").and_then(|s| s.as_object()) {
            // Save baseline settings before applying workspace overlay (once only)
            if self.base_settings.is_none() {
                self.base_settings = Some(Box::new(self.settings.clone()));
            }
            for (key, value) in settings_obj {
                let arg = match value {
                    serde_json::Value::Bool(b) => {
                        if *b {
                            key.clone()
                        } else {
                            format!("no{}", key)
                        }
                    }
                    serde_json::Value::Number(n) => format!("{}={}", key, n),
                    serde_json::Value::String(s) => format!("{}={}", key, s),
                    _ => continue,
                };
                self.settings.parse_set_option(&arg).ok();
            }
        }

        self.open_folder(&folder_path);
        self.message = format!("Workspace loaded: {}", ws_path.display());
    }

    /// Write a `.vimcode-workspace` file at the given path with the current folder.
    /// Open or create a workspace in the directory of the currently active file.
    /// If a `.vimcode-workspace` file already exists there, open it; otherwise
    /// create one and then open the folder.
    pub fn open_workspace_from_file(&mut self) {
        let buf_id = self.active_window().buffer_id;
        let dir = self
            .buffer_manager
            .get(buf_id)
            .and_then(|bs| bs.file_path.as_ref())
            .and_then(|fp| fp.parent())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.cwd.clone());
        let ws_path = dir.join(".vimcode-workspace");
        if ws_path.exists() {
            self.open_workspace(&ws_path);
        } else {
            self.save_workspace_as(&ws_path);
            self.open_folder(&dir);
        }
    }

    pub fn save_workspace_as(&mut self, ws_path: &Path) {
        let folder_path = if let Some(parent) = ws_path.parent() {
            // Make folder path relative to workspace file location
            let canonical_cwd = self.cwd.canonicalize().unwrap_or_else(|_| self.cwd.clone());
            let canonical_parent = parent
                .canonicalize()
                .unwrap_or_else(|_| parent.to_path_buf());
            if canonical_cwd == canonical_parent {
                ".".to_string()
            } else {
                canonical_cwd.to_string_lossy().into_owned()
            }
        } else {
            ".".to_string()
        };

        let ws = serde_json::json!({
            "version": 1,
            "folders": [{"path": folder_path}],
            "settings": {}
        });
        match std::fs::write(
            ws_path,
            serde_json::to_string_pretty(&ws).unwrap_or_default(),
        ) {
            Ok(()) => {
                self.workspace_file = Some(ws_path.to_path_buf());
                self.message = format!("Workspace saved: {}", ws_path.display());
            }
            Err(e) => {
                self.message = format!("Cannot save workspace: {}", e);
            }
        }
    }

    /// Apply a loaded per-workspace [`SessionState`]'s saved sidebar width
    /// onto the shadow `self.app_shell`, clamped to the shared Alt-resize
    /// rung's range — or, when the workspace never saved one, reset the
    /// shadow to [`Self::default_sidebar_width_lh`] instead of leaving
    /// whichever width is already sitting there. Called from both
    /// workspace-restore sites — [`Engine::open_folder`] (an explicit "Open
    /// Folder"/recent-workspace switch, which can run mid-session with a
    /// different workspace's width still sitting in the shadow) and
    /// [`Engine::restore_session_files`] (startup with no CLI file argument,
    /// which reads a per-workspace session independently rather than going
    /// through `open_folder`) — so a saved width is honoured, or a missing
    /// one reset, on every path that can restore a workspace at all.
    ///
    /// The `None` branch deliberately leaves [`Self::sidebar_width_restored_lh`]
    /// `None` rather than setting it to the just-applied default: `App::
    /// shell_config`'s own `None` branch already falls back to `self.units.
    /// sidebar_width_lh` directly (the correct default at startup, before
    /// this field has ever been corrected away from its construction-time
    /// placeholder — see that field's own doc), and setting `Some(default)`
    /// here would instead pin `shell_config` to whatever this method
    /// resolved the default to at the time it ran.
    ///
    /// `set_sidebar_width` clamps against `self.app_shell`'s own
    /// `min_sidebar_width`/`max_sidebar_width` (quadraui defaults,
    /// 8.0..800.0), which is wider than the shared Alt-resize rung's
    /// `render::ALT_SIDEBAR_WIDTH_MIN`/`MAX` (15..150) every backend's
    /// `ShellConfig` is actually built with — clamp a saved width to that
    /// narrower, shared range explicitly first so a width saved outside it
    /// (a hand-edited session file, or a future narrower rung) can never
    /// push the editor area off-screen on reopen.
    pub(crate) fn apply_saved_sidebar_width(&mut self, ws_session: &SessionState) {
        match ws_session.sidebar_width_lh {
            Some(width) => {
                let clamped = width.clamp(
                    crate::render::ALT_SIDEBAR_WIDTH_MIN as f32,
                    crate::render::ALT_SIDEBAR_WIDTH_MAX as f32,
                );
                self.app_shell.set_sidebar_width(clamped);
                self.sidebar_width_restored_lh = Some(clamped);
            }
            None => {
                self.app_shell
                    .set_sidebar_width(self.default_sidebar_width_lh);
                self.sidebar_width_restored_lh = None;
            }
        }
    }

    /// Save per-workspace session state (open files, cursor positions).
    pub fn save_session_for_workspace(&self, root: &Path) {
        self.workspace_session_snapshot()
            .save_for_workspace(root)
            .ok();
    }

    /// Build the per-workspace session (open files per group, group layout,
    /// active file and group, cursor positions, sidebar width) exactly as
    /// [`Engine::save_session_for_workspace`] persists it.
    pub(crate) fn workspace_session_snapshot(&self) -> SessionState {
        let mut ws_session = SessionState::default();

        // Collect open file paths per group (by iterating each group's tabs).
        let files_for_group = |group: &EditorGroup| -> Vec<PathBuf> {
            let mut files: Vec<PathBuf> = Vec::new();
            for tab in &group.tabs {
                if let Some(window) = self.windows.get(&tab.active_window) {
                    if let Some(bs) = self.buffer_manager.get(window.buffer_id) {
                        if let Some(ref fp) = bs.file_path {
                            if !files.contains(fp) {
                                files.push(fp.clone());
                            }
                        }
                    }
                }
            }
            files
        };

        let group_ids = self.group_layout.group_ids();
        if let Some(gid) = group_ids.first() {
            if let Some(group) = self.editor_groups.get(gid) {
                ws_session.open_files = files_for_group(group);
            }
        }
        if group_ids.len() >= 2 {
            if let Some(group) = self.editor_groups.get(&group_ids[1]) {
                ws_session.open_files_group1 = files_for_group(group);
            }
        }
        ws_session.active_file = self.file_path().cloned();
        ws_session.file_positions = self.session.file_positions.clone();
        // Save active_group as index position in leaf order for backward compat
        ws_session.active_group = group_ids
            .iter()
            .position(|&id| id == self.active_group)
            .unwrap_or(0);
        // For backward-compat, extract direction and ratio from root split
        // (old format only supported a single split).
        if let GroupLayout::Split {
            direction, ratio, ..
        } = &self.group_layout
        {
            ws_session.group_split_direction = match direction {
                SplitDirection::Vertical => 0,
                SplitDirection::Horizontal => 1,
            };
            ws_session.group_split_ratio = *ratio;
        }
        // Save the full recursive tree layout (new format).
        ws_session.group_layout = Some(self.build_session_group_layout(&self.group_layout));
        // `self.app_shell` is the shadow `ShellView` every backend's resize
        // path (mouse drag via `sync_shell_event_shadow`, Alt-resize via
        // `App::handle_key_press`) keeps mirrored to the real, live width —
        // see those call sites' own docs. Saving its current value here is
        // what makes a resize survive a restart at all. This is also why
        // `App::shell_config` corrects the shadow away from its
        // construction-time placeholder up front: a workspace that is never
        // resized before this runs must still save its real per-backend
        // default, not that placeholder.
        ws_session.sidebar_width_lh = Some(self.app_shell.sidebar_width());
        ws_session
    }

    /// Recursively convert the engine's GroupLayout tree into a SessionGroupLayout
    /// for serialization, collecting each leaf group's open file paths.
    pub(crate) fn build_session_group_layout(&self, layout: &GroupLayout) -> SessionGroupLayout {
        match layout {
            GroupLayout::Leaf(gid) => {
                let (files, active_tab) = self
                    .editor_groups
                    .get(gid)
                    .map(|group| {
                        let mut files: Vec<PathBuf> = Vec::new();
                        let mut active_tab = 0usize;
                        for (ti, tab) in group.tabs.iter().enumerate() {
                            if let Some(window) = self.windows.get(&tab.active_window) {
                                if let Some(bs) = self.buffer_manager.get(window.buffer_id) {
                                    if let Some(ref fp) = bs.file_path {
                                        if !files.contains(fp) {
                                            files.push(fp.clone());
                                        }
                                        if ti == group.active_tab {
                                            active_tab = files.len().saturating_sub(1);
                                        }
                                    }
                                }
                            }
                        }
                        (files, active_tab)
                    })
                    .unwrap_or_default();
                SessionGroupLayout::Leaf { files, active_tab }
            }
            GroupLayout::Split {
                direction,
                ratio,
                first,
                second,
            } => SessionGroupLayout::Split {
                direction: match direction {
                    SplitDirection::Vertical => 0,
                    SplitDirection::Horizontal => 1,
                },
                ratio: *ratio,
                first: Box::new(self.build_session_group_layout(first)),
                second: Box::new(self.build_session_group_layout(second)),
            },
        }
    }

    /// Recursively restore groups from a SessionGroupLayout tree.
    /// Returns the reconstructed GroupLayout tree.
    pub(crate) fn restore_session_group_layout(
        &mut self,
        session_layout: &SessionGroupLayout,
    ) -> GroupLayout {
        match session_layout {
            SessionGroupLayout::Leaf { files, active_tab } => {
                let gid = self.new_group_id();
                // Create the group with the first file (or a scratch tab if no files).
                // Keep each surviving file's original index so a saved
                // `active_tab` (an index into the unfiltered `files` list)
                // still lands on the right tab when an earlier file no
                // longer exists.
                let valid: Vec<(usize, &PathBuf)> = files
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.exists())
                    .collect();
                if valid.is_empty() {
                    // Empty group: create a fresh scratch buffer (don't rely on active_group chain).
                    let wid = self.new_window_id();
                    let buf_id = self.buffer_manager.create();
                    let w = Window::new(wid, buf_id);
                    self.windows.insert(wid, w);
                    let tid = self.new_tab_id();
                    let tab = Tab::new(tid, wid);
                    self.editor_groups.insert(gid, EditorGroup::new(tab));
                } else {
                    // Open files in this group's tabs.
                    let mut first = true;
                    let mut restored_active_tab = 0usize;
                    for (new_idx, (orig_idx, path)) in valid.iter().enumerate() {
                        let wid = self.new_window_id();
                        let buf_id = self
                            .buffer_manager
                            .open_file(path)
                            .unwrap_or_else(|_| self.buffer_manager.create());
                        let mut w = Window::new(wid, buf_id);
                        let view = self.restore_file_position(buf_id);
                        w.view = view;
                        self.windows.insert(wid, w);
                        let tid = self.new_tab_id();
                        let tab = Tab::new(tid, wid);
                        if first {
                            self.editor_groups.insert(gid, EditorGroup::new(tab));
                            first = false;
                        } else if let Some(group) = self.editor_groups.get_mut(&gid) {
                            group.tabs.push(tab);
                        }
                        if *orig_idx == *active_tab {
                            restored_active_tab = new_idx;
                        }
                    }
                    if let Some(group) = self.editor_groups.get_mut(&gid) {
                        group.active_tab = restored_active_tab.min(group.tabs.len() - 1);
                    }
                }
                GroupLayout::Leaf(gid)
            }
            SessionGroupLayout::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let dir = if *direction == 1 {
                    SplitDirection::Horizontal
                } else {
                    SplitDirection::Vertical
                };
                let first_layout = self.restore_session_group_layout(first);
                let second_layout = self.restore_session_group_layout(second);
                GroupLayout::Split {
                    direction: dir,
                    ratio: *ratio,
                    first: Box::new(first_layout),
                    second: Box::new(second_layout),
                }
            }
        }
    }
}

/// Parse a `:earlier`/`:later` time-offset argument (`:h :earlier`):
/// `{count}[smhd]` for seconds/minutes/hours/days ago, e.g. `5m` = 5 minutes
/// ago, `2d` = 2 days ago. Returns `None` for a plain count (no unit suffix)
/// or a malformed spec — callers fall back to (or error on) the plain-count
/// form in that case.
fn parse_undo_time_spec(spec: &str) -> Option<std::time::SystemTime> {
    let last = spec.chars().last()?;
    let unit_secs: u64 = match last {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        _ => return None,
    };
    let count: u64 = spec[..spec.len() - 1].parse().ok()?;
    let ago = std::time::Duration::from_secs(count * unit_secs);
    Some(std::time::SystemTime::now() - ago)
}

#[cfg(test)]
mod netrw_build_listing_tests {
    use super::Engine;

    /// `netrw_build_listing`'s `exclude` parameter must hide
    /// `.git`/etc. regardless of `show_hidden` — a user browsing a project
    /// root with `:Explore` (netrw) now shows dotfiles by default, but the
    /// listing must not lead with a `.git/` row.
    #[test]
    fn hides_excluded_entries_even_when_show_hidden_is_true() {
        let dir = std::env::temp_dir().join(format!(
            "vc1545_netrw_listing_{:?}",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".dotfile"), b"").unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("plain.txt"), b"").unwrap();

        let exclude = crate::core::settings::Settings::default().explorer_exclude;
        let listing = Engine::netrw_build_listing(&dir, true, &exclude);

        assert!(
            listing.contains(".dotfile"),
            "dotfiles must show when show_hidden is true; got:\n{listing}"
        );
        assert!(
            listing.contains("plain.txt"),
            "ordinary files must always show; got:\n{listing}"
        );
        assert!(
            !listing.lines().any(|l| l == ".git/"),
            "'.git' must stay hidden via explorer_exclude even with \
             show_hidden true; got:\n{listing}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without `show_hidden`, ordinary dotfiles are still hidden by the
    /// pre-existing `show_hidden` gate — `exclude` only ever narrows the
    /// listing further, it never widens it.
    #[test]
    fn show_hidden_false_still_hides_ordinary_dotfiles() {
        let dir = std::env::temp_dir().join(format!(
            "vc1545_netrw_listing_nohidden_{:?}",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".dotfile"), b"").unwrap();
        std::fs::write(dir.join("plain.txt"), b"").unwrap();

        let exclude = crate::core::settings::Settings::default().explorer_exclude;
        let listing = Engine::netrw_build_listing(&dir, false, &exclude);

        assert!(
            !listing.contains(".dotfile"),
            "dotfiles must stay hidden when show_hidden is false; got:\n{listing}"
        );
        assert!(
            listing.contains("plain.txt"),
            "ordinary files must always show; got:\n{listing}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod sidebar_width_restore_tests {
    use super::{Engine, SessionState};
    use crate::test_cwd::CwdGuard;

    /// Writes `width` as the per-workspace saved sidebar width for `dir`.
    /// `SessionState::save_for_workspace` is a no-op under `#[cfg(test)]`
    /// (see its own doc), so — matching the established pattern in
    /// `core::engine::tests::test_startup_without_session_restore_ignores_
    /// workspace_session` — this writes the fixture session file directly.
    fn write_saved_sidebar_width(dir: &std::path::Path, width: f32) {
        let mut ws_session = SessionState::default();
        ws_session.sidebar_width_lh = Some(width);
        let path = SessionState::session_path_for_workspace(dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&ws_session).unwrap()).unwrap();
    }

    #[test]
    fn open_folder_applies_a_saved_width_within_range() {
        let _cwd = CwdGuard::new();
        let dir = crate::harness::scratch_dir("vc2227_sidebar_width_in_range");
        std::fs::create_dir_all(&dir).unwrap();
        write_saved_sidebar_width(&dir, 42.0);

        let mut engine = Engine::new();
        engine.open_folder(&dir);

        assert_eq!(
            engine.app_shell.sidebar_width(),
            42.0,
            "an in-range saved width must be applied verbatim on open_folder"
        );
    }

    #[test]
    fn open_folder_clamps_an_out_of_range_saved_width() {
        let _cwd = CwdGuard::new();
        let dir = crate::harness::scratch_dir("vc2227_sidebar_width_too_wide");
        std::fs::create_dir_all(&dir).unwrap();
        write_saved_sidebar_width(&dir, 9999.0);

        let mut engine = Engine::new();
        engine.open_folder(&dir);

        assert_eq!(
            engine.app_shell.sidebar_width(),
            crate::render::ALT_SIDEBAR_WIDTH_MAX as f32,
            "a saved width outside the shared Alt-resize range must be \
             clamped on open, never pushing the editor area off-screen"
        );
    }

    /// Switching (mid-session) to a workspace that never saved a sidebar
    /// width must reset to the shared default, not inherit whichever width
    /// another workspace already left the shadow at — otherwise widening A
    /// and then opening an unrelated, never-resized B would leave B visually
    /// wide too.
    #[test]
    fn open_folder_resets_to_the_default_without_a_saved_session() {
        let _cwd = CwdGuard::new();
        let dir = crate::harness::scratch_dir("vc2227_sidebar_width_no_session");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(SessionState::session_path_for_workspace(&dir));

        let mut engine = Engine::new();
        engine.default_sidebar_width_lh = 20.0;
        engine.app_shell.set_sidebar_width(77.0);
        engine.open_folder(&dir);

        assert_eq!(
            engine.app_shell.sidebar_width(),
            20.0,
            "a workspace with no saved width must reset to the per-backend \
             default, not keep whatever width a previously open workspace \
             left the shell at"
        );
        assert_eq!(
            engine.sidebar_width_restored_lh, None,
            "resetting to the default is not the same as a session \
             restoring one — `App::shell_config`'s own `None` branch still \
             needs to tell the two apart at startup"
        );
    }

    /// Same contract as `open_folder_applies_a_saved_width_within_range`,
    /// but through [`Engine::restore_session_files`] — the startup path a
    /// no-CLI-argument launch (`cd workspace && vimcode`) takes instead of
    /// [`Engine::open_folder`]. Reads `self.cwd` directly rather than
    /// chdir-ing, so no [`CwdGuard`] is needed here.
    #[test]
    fn restore_session_files_applies_a_saved_width() {
        let dir = crate::harness::scratch_dir("vc2227_sidebar_width_restore_session_files");
        std::fs::create_dir_all(&dir).unwrap();
        write_saved_sidebar_width(&dir, 42.0);

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.workspace_root = Some(dir);
        engine.restore_session_files();

        assert_eq!(
            engine.app_shell.sidebar_width(),
            42.0,
            "a saved width must also be applied on the no-CLI-argument \
             startup path, not just an explicit open_folder"
        );
    }
}

#[cfg(test)]
mod same_filesystem_entry_tests {
    use super::Engine;

    #[test]
    fn same_path_is_the_same_entry() {
        let dir = crate::harness::scratch_dir("vc2369_same_path");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "contents").unwrap();

        assert!(
            Engine::same_filesystem_entry(&file, &file),
            "a path compared against itself must be the same entry"
        );
    }

    #[test]
    fn two_different_files_with_equal_contents_are_not_the_same_entry() {
        let dir = crate::harness::scratch_dir("vc2369_equal_contents");
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "same contents").unwrap();
        std::fs::write(&b, "same contents").unwrap();

        assert!(
            !Engine::same_filesystem_entry(&a, &b),
            "two distinct files must not be the same entry even when \
             their contents happen to match"
        );
    }

    #[test]
    fn two_different_directories_are_not_the_same_entry() {
        let dir = crate::harness::scratch_dir("vc2369_two_dirs");
        let a = dir.join("a_dir");
        let b = dir.join("b_dir");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        assert!(
            !Engine::same_filesystem_entry(&a, &b),
            "two distinct directories must not be the same entry"
        );
    }

    #[test]
    fn a_directory_is_the_same_entry_as_itself() {
        let dir = crate::harness::scratch_dir("vc2369_dir_self");
        std::fs::create_dir_all(&dir).unwrap();

        assert!(
            Engine::same_filesystem_entry(&dir, &dir),
            "a directory compared against itself must be the same entry"
        );
    }

    #[test]
    fn nonexistent_paths_are_not_the_same_entry() {
        let dir = crate::harness::scratch_dir("vc2369_missing");
        let missing_a = dir.join("missing_a");
        let missing_b = dir.join("missing_b");

        assert!(
            !Engine::same_filesystem_entry(&missing_a, &missing_b),
            "identity cannot be determined for paths that don't exist, so \
             this must report false (not the same entry) rather than \
             guess — callers that treat that as \"occupied\" then refuse \
             to replace on doubt"
        );
    }

    /// A symlink is its own filesystem entry distinct from the file it
    /// points at, in both directions — renaming a file onto a symlink to
    /// it (or vice versa) must be refused, not treated as identity.
    /// Unix-only: symlinks on Windows need `SeCreateSymbolicLinkPrivilege`,
    /// which isn't available in CI.
    #[cfg(unix)]
    #[test]
    fn a_file_and_a_symlink_to_it_are_not_the_same_entry_either_direction() {
        let dir = crate::harness::scratch_dir("vc2369_symlink_identity");
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.txt");
        std::fs::write(&real, "real-contents").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(
            !Engine::same_filesystem_entry(&real, &link),
            "the real file must not be the same entry as a symlink to it"
        );
        assert!(
            !Engine::same_filesystem_entry(&link, &real),
            "the comparison must be symmetric: the symlink must not be \
             the same entry as the file it points at either"
        );
    }
}
