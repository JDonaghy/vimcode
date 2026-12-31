use super::*;

pub enum SearchInputAction {
    Consumed,
    StartSearch,
    StartReplace,
    Unfocused,
    Ignored,
}

pub enum SearchKeyResult {
    Consumed,
    Unfocused,
}

/// Find word boundaries around char position `pos` in `text`.
/// Returns `(start, end)` where `start..end` is the word range.
/// A "word" character is alphanumeric or underscore.
/// If `pos` is not on a word character, returns `(pos, pos)`.
/// Used by TUI/GTK/Win-GUI backends for double-click word select in find/replace.
#[allow(dead_code)]
pub fn find_word_boundaries(text: &str, pos: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    if pos >= chars.len() {
        return (chars.len(), chars.len());
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if !is_word(chars[pos]) {
        return (pos, pos);
    }
    let start = (0..=pos)
        .rev()
        .take_while(|&i| is_word(chars[i]))
        .last()
        .unwrap_or(pos);
    let end = (pos..chars.len())
        .take_while(|&i| is_word(chars[i]))
        .last()
        .map(|i| i + 1)
        .unwrap_or(pos);
    (start, end)
}

impl Engine {
    // =======================================================================
    // Cursor helpers (delegating to buffer/view)
    // =======================================================================

    pub(crate) fn get_max_cursor_col(&self, line_idx: usize) -> usize {
        let buffer = self.buffer();
        let len = buffer.line_len_chars(line_idx);
        if len == 0 {
            return 0;
        }

        let line = buffer.content.line(line_idx);
        let ends_with_newline = line.chars().last() == Some('\n');

        if ends_with_newline {
            if len > 1 {
                len - 2
            } else {
                0
            }
        } else {
            len.saturating_sub(1)
        }
    }

    pub fn clamp_cursor_col(&mut self) {
        let line = self.view().cursor.line;
        let max_col = self.get_max_cursor_col(line);
        let view = self.view_mut();
        if view.cursor.col > max_col {
            view.cursor.col = max_col;
        }
    }

    /// Ensure the cursor is visible within the viewport, adjusting scroll_top.
    ///
    /// `view.viewport_lines` is updated by the backends on the next
    /// draw pass, but engine-side operations (e.g. `qf_jump`)
    /// may call this synchronously BEFORE the next draw — at which
    /// point the cached `viewport_lines` reflects the previous chrome
    /// configuration. If a panel (quickfix, terminal, debug output,
    /// wildmenu, debug toolbar) just opened, the cursor can be
    /// positioned into what used to be the visible area but is now
    /// hidden behind the new panel. Compute an effective viewport
    /// that subtracts the currently-visible bottom chrome here.
    pub(crate) fn effective_viewport_lines(&self) -> usize {
        let cached = self.view().viewport_lines;
        let bottom_chrome = self.bottom_chrome_rows_since_last_draw();
        cached.saturating_sub(bottom_chrome)
    }

    /// Rows of bottom-of-editor chrome that may have been added since
    /// the last draw refreshed `view.viewport_lines`. Used to keep
    /// `ensure_cursor_visible` from scrolling the cursor into a newly
    /// opened quickfix / terminal / wildmenu panel's area.
    ///
    /// Backends are the source of truth for chrome heights and
    /// normally keep `viewport_lines` fresh — this helper is the
    /// safety-net for the "state changed in the current tick, draw
    /// hasn't happened yet" window.
    fn bottom_chrome_rows_since_last_draw(&self) -> usize {
        // Quickfix panel. Fixed 6-row height in both backends when open.
        let qf = if self.quickfix.open && !self.quickfix.items.is_empty() {
            6
        } else {
            0
        };
        // Terminal / bottom panel. `effective_terminal_panel_rows` +
        // 2 (1 for the tab bar, 1 for the panel header) matches what
        // both backends reserve.
        let term = if self.terminal_open || self.bottom_panel_open {
            // `0` as the `target` argument gives the current effective
            // size — we're not in a maximize transition here, just
            // reading the steady-state row count.
            self.effective_terminal_panel_rows(0).saturating_add(2) as usize
        } else {
            0
        };
        // Wildmenu row (command-line Tab-complete).
        let wildmenu = if !self.wildmenu_items.is_empty() {
            1
        } else {
            0
        };
        // Debug toolbar row (F5 / F6 / F9 / F10 / F11 buttons).
        let dbg = if self.debug_toolbar_visible { 1 } else { 0 };
        qf + term + wildmenu + dbg
    }

    /// Ensure the cursor is visible within the viewport, adjusting scroll_top.
    pub fn ensure_cursor_visible(&mut self) {
        let diff_rows = self.diff_row_scroll_active(self.active_window_id());
        if self.settings.wrap && self.view().viewport_cols > 0 && !diff_rows {
            self.ensure_cursor_visible_wrap();
        } else {
            let scrolloff = self.settings.scrolloff;
            let viewport_lines = self.effective_viewport_lines();
            let cursor_line = self.view().cursor.line;
            let scroll_top = self.view().scroll_top;
            // `:h 'scrolljump'`: the minimum number of lines to
            // scroll when the cursor moves off the top/bottom edge.
            // When `scrolljump` is `1` (its default), this collapses to
            // jumping exactly the minimal amount — `jumped` and `minimal`
            // are then never more than one line apart in the direction
            // that matters, so `min`/`max` always pick `minimal`. `.max(1)`
            // treats a stored `0` (Neovim accepts it) the same as `1`,
            // since a zero-line "minimum jump" is not a real constraint.
            let sj = self.settings.scrolljump.max(1);
            if diff_rows && self.ensure_cursor_visible_diff_rows() {
                // Vertical position handled in painted rows.
            } else if cursor_line < scroll_top + scrolloff {
                let minimal = cursor_line.saturating_sub(scrolloff);
                let jumped = scroll_top.saturating_sub(sj);
                self.view_mut().scroll_top = jumped.min(minimal);
            } else if viewport_lines > 0
                && cursor_line + scrolloff + 1 > scroll_top + viewport_lines
            {
                let minimal = cursor_line + scrolloff + 1 - viewport_lines;
                let jumped = scroll_top + sj;
                self.view_mut().scroll_top = jumped.max(minimal);
            }

            // Horizontal: keep cursor within the visible column range,
            // respecting 'sidescrolloff' (the horizontal counterpart of
            // 'scrolloff' above). Prefer paint-time viewport_cols (exact)
            // over the resize handler's approximate value.
            let wid = self.active_window_id();
            let viewport_cols = self
                .paint_viewport_cols
                .borrow()
                .get(&wid)
                .copied()
                .unwrap_or(self.view().viewport_cols);
            let cursor_col = self.view().cursor.col;
            let scroll_left = self.view().scroll_left;
            let sso = self.settings.sidescrolloff;
            if viewport_cols > 0 {
                if cursor_col < scroll_left + sso {
                    self.view_mut().scroll_left = cursor_col.saturating_sub(sso);
                } else if cursor_col + sso + 1 > scroll_left + viewport_cols {
                    self.view_mut().scroll_left = cursor_col + sso + 1 - viewport_cols;
                }
            }
        }
    }

    /// Buffer line `line`'s text with its trailing newline stripped — the
    /// input `engine_visual_rows_for_line` expects. Kept as text rather
    /// than just a length so `engine_visual_rows_for_line` can honour
    /// `'linebreak'`, which needs the actual characters to find a word
    /// boundary, not just a char count.
    fn wrap_line_text(&self, line: usize) -> String {
        // Strip only the EOL (the painter wraps the same EOL-stripped text,
        // see `render.rs`'s `wrap_text_len`) — the buffer's final line has
        // none, and blindly dropping the last char there would cut a real
        // one off.
        let text = self.buffer().content.line(line).to_string();
        text.trim_end_matches(['\n', '\r']).to_string()
    }

    /// Sum of visual rows occupied by buffer lines `[start, end)`. Used by
    /// `ensure_cursor_visible_wrap` to measure `'scrolloff'` margins in
    /// visual rows rather than buffer lines.
    fn visual_rows_for_range(&self, start: usize, end: usize, viewport_cols: usize) -> usize {
        if start >= end {
            return 0;
        }
        let linebreak = self.settings.linebreak;
        (start..end)
            .map(|r| engine_visual_rows_for_line(&self.wrap_line_text(r), viewport_cols, linebreak))
            .sum()
    }

    /// Wrap-aware scroll-to-cursor. Counts visual rows (accounting for
    /// soft-wrapped buffer lines) to determine when to adjust `scroll_top`,
    /// honoring `'scrolloff'` — the `'wrap'`-off counterpart above
    /// (`ensure_cursor_visible`) does this in buffer lines; here the margin
    /// has to be counted in *visual* rows instead, since a single wrapped
    /// buffer line can span more than one screen row.
    pub(crate) fn ensure_cursor_visible_wrap(&mut self) {
        // Prefer the paint-time column count (exact — the width the painter
        // actually wrapped each line at) over the resize handler's
        // approximate `view.viewport_cols`, same as the horizontal branch of
        // `ensure_cursor_visible` above. Counting visual rows at a width even
        // one column off the painted one miscounts every line whose wrap
        // point lands near the edge, drifting the scroll so the cursor's
        // line can end up below the viewport.
        let wid = self.active_window_id();
        let viewport_cols = self
            .paint_viewport_cols
            .borrow()
            .get(&wid)
            .copied()
            .filter(|&c| c > 0)
            .unwrap_or(self.view().viewport_cols);
        // Use effective viewport (accounts for bottom chrome like
        // the quickfix panel that may have opened in the current tick).
        let viewport_lines = self.effective_viewport_lines();
        let cursor_line = self.view().cursor.line;
        let cursor_col = self.view().cursor.col;
        let scroll_top = self.view().scroll_top;
        let total_lines = self.buffer().len_lines();
        let scrolloff = self.settings.scrolloff;

        // Only ever called with viewport_cols > 0 (see `ensure_cursor_visible`'s
        // guard), so `cursor_col / viewport_cols` below is safe.
        let cursor_seg = cursor_col / viewport_cols;

        // How many visual rows of margin the buffer can actually supply
        // above/below the cursor — same clamping Vim does: no margin is
        // forced within `scrolloff` rows of the start/end of the file.
        let rows_above_cursor =
            cursor_seg + self.visual_rows_for_range(0, cursor_line, viewport_cols);
        let top_margin = scrolloff.min(rows_above_cursor);

        let linebreak = self.settings.linebreak;
        let cursor_line_segs = engine_visual_rows_for_line(
            &self.wrap_line_text(cursor_line),
            viewport_cols,
            linebreak,
        );
        let rows_below_cursor = cursor_line_segs.saturating_sub(cursor_seg + 1)
            + self.visual_rows_for_range(cursor_line + 1, total_lines, viewport_cols);
        let bottom_margin = scrolloff.min(rows_below_cursor);

        // Visual rows currently visible above the cursor's segment, i.e.
        // from `scroll_top` up to (but not including) the cursor's own
        // segment. Zero when the cursor has scrolled entirely above
        // `scroll_top` (handled uniformly by the branch below).
        let visible_rows_above = if cursor_line >= scroll_top {
            self.visual_rows_for_range(scroll_top, cursor_line, viewport_cols) + cursor_seg
        } else {
            0
        };

        if cursor_line < scroll_top || visible_rows_above < top_margin {
            // Scroll up: walk backward from the cursor to find the
            // closest scroll_top that leaves `top_margin` visual rows
            // above the cursor's segment (or reaches buffer start).
            let mut rows_used = cursor_seg;
            let mut new_scroll_top = cursor_line;
            if rows_used < top_margin && cursor_line > 0 {
                for r in (0..cursor_line).rev() {
                    if rows_used >= top_margin {
                        break;
                    }
                    rows_used += engine_visual_rows_for_line(
                        &self.wrap_line_text(r),
                        viewport_cols,
                        linebreak,
                    );
                    new_scroll_top = r;
                }
            }
            self.view_mut().scroll_top = new_scroll_top;
            return;
        }

        if viewport_lines == 0 {
            return;
        }

        // Count visual rows from scroll_top up to and including the cursor's
        // visual row within cursor_line.
        let mut visual_rows: usize = 0;
        for r in scroll_top..=cursor_line {
            if r < cursor_line {
                visual_rows +=
                    engine_visual_rows_for_line(&self.wrap_line_text(r), viewport_cols, linebreak);
            } else {
                // Partial count: only up to the cursor's visual segment.
                visual_rows += cursor_seg + 1;
            }
        }

        // If cursor plus its `bottom_margin` rows of scrolloff fit within
        // the viewport, nothing to adjust.
        if visual_rows + bottom_margin <= viewport_lines {
            return;
        }

        // Cursor (or its scrolloff margin) is below the viewport — walk
        // backwards from cursor_line to find the new scroll_top that
        // leaves `bottom_margin` visual rows free below the cursor.
        let target_rows = viewport_lines.saturating_sub(bottom_margin);
        let mut rows_used = cursor_seg + 1;
        let mut new_scroll_top = cursor_line;
        if rows_used < target_rows && cursor_line > 0 {
            for r in (0..cursor_line).rev() {
                let vrows =
                    engine_visual_rows_for_line(&self.wrap_line_text(r), viewport_cols, linebreak);
                if rows_used + vrows > target_rows {
                    break;
                }
                rows_used += vrows;
                new_scroll_top = r;
            }
        }
        // Clamp scroll_top to valid range.
        new_scroll_top = new_scroll_top.min(total_lines.saturating_sub(1));
        self.view_mut().scroll_top = new_scroll_top;
    }

    /// Move cursor down by one visual row (within the same wrapped line if
    /// possible, otherwise to the next buffer line).  Used by `gj`.
    pub(crate) fn move_visual_down(&mut self) {
        let vp = self.view().viewport_cols.max(1);
        let cursor_line = self.view().cursor.line;
        let cursor_col = self.view().cursor.col;
        let total_lines = self.buffer().len_lines();
        let line_len = self
            .buffer()
            .content
            .line(cursor_line)
            .len_chars()
            .saturating_sub(1);
        let visual_col = cursor_col % vp;

        if cursor_col + vp < line_len {
            // Advance within the same buffer line (to the next wrapped segment).
            self.view_mut().cursor.col = cursor_col + vp;
        } else if cursor_line + 1 < total_lines {
            // Move to the next buffer line, keeping the same visual column offset.
            let next_len = self
                .buffer()
                .content
                .line(cursor_line + 1)
                .len_chars()
                .saturating_sub(1);
            self.view_mut().cursor.line = cursor_line + 1;
            self.view_mut().cursor.col = visual_col.min(next_len.saturating_sub(1));
        }
        self.clamp_cursor_col();
        self.ensure_cursor_visible();
    }

    /// Move cursor up by one visual row (within the same wrapped line if
    /// possible, otherwise to the previous buffer line).  Used by `gk`.
    pub(crate) fn move_visual_up(&mut self) {
        let vp = self.view().viewport_cols.max(1);
        let cursor_line = self.view().cursor.line;
        let cursor_col = self.view().cursor.col;
        let visual_col = cursor_col % vp;

        if cursor_col >= vp {
            // Move up within the same buffer line (to the previous wrapped segment).
            self.view_mut().cursor.col = cursor_col - vp;
        } else if cursor_line > 0 {
            // Move to the previous buffer line's last visual segment.
            let prev_len = self
                .buffer()
                .content
                .line(cursor_line - 1)
                .len_chars()
                .saturating_sub(1);
            let last_seg_start = (prev_len / vp) * vp;
            let target_col = (last_seg_start + visual_col).min(prev_len.saturating_sub(1));
            self.view_mut().cursor.line = cursor_line - 1;
            self.view_mut().cursor.col = target_col;
        }
        self.clamp_cursor_col();
        self.ensure_cursor_visible();
    }

    /// Move cursor to the start of the current screen line (`g0` / `g<Home>`).
    /// When wrap is off, equivalent to `0`.
    pub(crate) fn move_screen_line_start(&mut self) {
        if !self.settings.wrap {
            self.view_mut().cursor.col = 0;
        } else {
            let vp = self.view().viewport_cols.max(1);
            let col = self.view().cursor.col;
            self.view_mut().cursor.col = (col / vp) * vp;
        }
        self.ensure_cursor_visible();
    }

    /// Move cursor to the first non-blank character on the current screen line (`g^`).
    /// When wrap is off, equivalent to `^`.
    pub(crate) fn move_screen_line_first_non_blank(&mut self) {
        if !self.settings.wrap {
            let line = self.view().cursor.line;
            let fnb = self.first_non_blank_col(line);
            self.view_mut().cursor.col = fnb;
        } else {
            let vp = self.view().viewport_cols.max(1);
            let col = self.view().cursor.col;
            let seg_start = (col / vp) * vp;
            let line = self.view().cursor.line;
            let line_start = self.buffer().line_to_char(line);
            let line_len = self.buffer().line_len_chars(line);
            let seg_end = (seg_start + vp).min(line_len);
            let mut target = seg_start;
            for i in seg_start..seg_end {
                let ch = self.buffer().content.char(line_start + i);
                if ch != ' ' && ch != '\t' && ch != '\n' && ch != '\r' {
                    target = i;
                    break;
                }
            }
            self.view_mut().cursor.col = target;
        }
        self.ensure_cursor_visible();
    }

    /// Move cursor to the end of the current screen line (`g$` / `g<End>`).
    /// When wrap is off, equivalent to `$`.
    pub(crate) fn move_screen_line_end(&mut self) {
        let line = self.view().cursor.line;
        // `get_max_cursor_col` (what plain `$` uses) is the
        // newline-safe way to find the line's last real column — a raw
        // `.len_chars().saturating_sub(1)` assumes every line ends with
        // `\n`, which the buffer's last line does not when the source file
        // itself has no trailing newline, undercounting that line's length
        // by one and landing `g$`/`g<End>` one column short of Neovim there.
        let max_col = self.get_max_cursor_col(line);
        let line_len = max_col + 1;
        if !self.settings.wrap {
            self.view_mut().cursor.col = max_col;
        } else {
            let vp = self.view().viewport_cols.max(1);
            let col = self.view().cursor.col;
            let seg_start = (col / vp) * vp;
            let seg_end = (seg_start + vp).min(line_len);
            self.view_mut().cursor.col = seg_end.saturating_sub(1);
        }
        self.clamp_cursor_col();
        self.ensure_cursor_visible();
    }

    /// Mirror the active window's scroll position onto its scroll-bound
    /// partners. Called after every key that may move the cursor or scroll.
    /// To sync from a window other than the active one (wheel over an
    /// unfocused pane, scrollbar drag), use [`Self::sync_scroll_binds_from`].
    pub fn sync_scroll_binds(&mut self) {
        let active_id = self.active_window_id();
        self.sync_scroll_binds_from(active_id);
    }

    /// Overwrite the scroll position of every window scroll-bound to
    /// `source_id` with `source_id`'s own, leaving `source_id` untouched.
    /// Does nothing when no windows are scroll-bound or `source_id` is not an
    /// open window.
    ///
    /// In aligned-diff mode, also stamps `view.aligned_top` on both panes
    /// to a single shared aligned-row index so the render starts both
    /// panes at exactly the same row. Without this, scrolling past a
    /// hunk drifts the panes by `(adds − removes)` rows of every prior
    /// hunk because `scroll_top` (a buffer line) cannot identify a
    /// padding row uniquely.
    pub fn sync_scroll_binds_from(&mut self, source_id: WindowId) {
        if self.scroll_bind_pairs.is_empty() || !self.windows.contains_key(&source_id) {
            return;
        }
        let source_win = &self.windows[&source_id];
        let source_scroll = source_win.view.scroll_top;
        let source_buf_id = source_win.buffer_id;
        let source_lines = self
            .buffer_manager
            .get(source_buf_id)
            .map(|s| s.buffer.len_lines())
            .unwrap_or(1)
            .max(1);

        // The source pane's aligned-row index: its pinned row while that
        // still matches scroll_top, else derived from scroll_top.
        let source_top = self.diff_top_row_and_sub(source_id);
        let source_aligned_top: Option<usize> = source_top.map(|(row, _)| row);
        let source_sub = source_top.map_or(0, |(_, sub)| sub);

        // Stamp the source's aligned_top up front; mirror onto partners below.
        if let Some(w) = self.windows.get_mut(&source_id) {
            w.view.aligned_top = source_aligned_top;
            w.view.aligned_top_sub = source_sub;
        }

        let pairs = self.scroll_bind_pairs.clone();
        let mut pulled = Vec::new();
        for (a, b) in pairs {
            let partner = if a == source_id {
                Some(b)
            } else if b == source_id {
                Some(a)
            } else {
                None
            };
            if let Some(pid) = partner {
                let partner_buf_id = self.windows.get(&pid).map(|w| w.buffer_id);
                let is_md_pair = partner_buf_id.is_some_and(|pb| {
                    self.md_preview_links.contains_key(&pb)
                        || self.md_preview_links.contains_key(&source_buf_id)
                });
                // Compute partner's target (line + aligned_top) ahead of
                // taking a mutable borrow on the partner window.
                let partner_aligned_target: Option<(usize, usize)> =
                    match (source_aligned_top, self.diff_aligned.get(&pid)) {
                        (Some(k), Some(partner_aligned)) if !partner_aligned.is_empty() => {
                            let line = if k < partner_aligned.len() {
                                partner_aligned[k..]
                                    .iter()
                                    .find_map(|e| e.source_line)
                                    .or_else(|| {
                                        partner_aligned[..k]
                                            .iter()
                                            .rev()
                                            .find_map(|e| e.source_line)
                                    })
                                    .unwrap_or(0)
                            } else {
                                partner_aligned
                                    .last()
                                    .and_then(|e| e.source_line)
                                    .unwrap_or(0)
                            };
                            Some((k, line))
                        }
                        _ => None,
                    };
                if let Some(w) = self.windows.get_mut(&pid) {
                    if is_md_pair {
                        // Proportional scroll: map source position to preview position.
                        let partner_lines = partner_buf_id
                            .and_then(|id| self.buffer_manager.get(id))
                            .map(|s| s.buffer.len_lines())
                            .unwrap_or(1)
                            .max(1);
                        let ratio = source_scroll as f64 / source_lines as f64;
                        w.view.scroll_top = ((ratio * partner_lines as f64).round() as usize)
                            .min(partner_lines.saturating_sub(1));
                        w.view.aligned_top = None;
                    } else if let Some((aligned_top, partner_line)) = partner_aligned_target {
                        w.view.scroll_top = partner_line;
                        w.view.aligned_top = Some(aligned_top);
                        pulled.push(pid);
                        w.view.aligned_top_sub = source_sub;
                    } else {
                        w.view.scroll_top = source_scroll;
                        w.view.aligned_top = None;
                    }
                }
            }
        }
        for pid in pulled {
            self.diff_keep_cursor_painted(pid);
        }
    }

    // =======================================================================
    // Project search
    // =======================================================================

    /// Run a project-wide search synchronously (blocks until complete).
    ///
    /// Prefer `start_project_search` + `poll_project_search` for UI use.
    /// Used directly in tests.
    #[allow(dead_code)]
    pub fn run_project_search(&mut self, root: &Path) {
        let query = self.project_search_query.clone();
        if query.is_empty() {
            self.project_search_results.clear();
            self.message = "Search query is empty".to_string();
            return;
        }
        let opts = self.project_search_options.clone();
        match project_search::search_in_project(root, &query, &opts) {
            Ok(results) => self.apply_search_results(results, &query),
            Err(e) => {
                self.project_search_results.clear();
                self.message = format!("Invalid regex: {}", e.0);
            }
        }
    }

    /// Spawn a background thread to search `root` for `self.project_search_query`.
    ///
    /// Call `poll_project_search` on each UI tick to collect results.
    pub fn start_project_search(&mut self, root: PathBuf) {
        let query = self.project_search_query.clone();
        if query.is_empty() {
            self.project_search_results.clear();
            self.message = "Search query is empty".to_string();
            return;
        }
        self.project_search_running = true;
        self.notify(
            NotificationKind::ProjectSearch,
            &format!("Searching for \"{query}\"…"),
        );
        self.message = format!("Searching for \"{}\"…", query);
        let opts = self.project_search_options.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        self.project_search_receiver = Some(rx);
        std::thread::spawn(move || {
            let result = project_search::search_in_project(&root, &query, &opts);
            let _ = tx.send(result);
        });
    }

    /// Check whether the background search thread has finished and, if so, store results.
    ///
    /// Returns `true` when new results have just arrived (UI should redraw).
    pub fn poll_project_search(&mut self) -> bool {
        let result = match self.project_search_receiver {
            Some(ref rx) => match rx.try_recv() {
                Ok(r) => r,
                Err(_) => return false,
            },
            None => return false,
        };
        let query = self.project_search_query.clone();
        self.project_search_receiver = None;
        self.project_search_running = false;
        self.notify_done_by_kind(&NotificationKind::ProjectSearch, Some("Search complete"));
        match result {
            Ok(results) => self.apply_search_results(results, &query),
            Err(e) => {
                self.project_search_results.clear();
                self.message = format!("Invalid regex: {}", e.0);
            }
        }
        true
    }

    /// Store search results and update the status message. Called by both sync and async paths.
    pub(crate) fn apply_search_results(&mut self, results: Vec<ProjectMatch>, query: &str) {
        let capped = results.len() >= 10_000;
        let file_count = {
            let mut files: Vec<&std::path::Path> =
                results.iter().map(|m| m.file.as_path()).collect();
            files.sort();
            files.dedup();
            files.len()
        };
        let status = if results.is_empty() {
            format!("No results for \"{}\"", query)
        } else {
            format!(
                "{} match{} in {} file{}{}",
                results.len(),
                if results.len() == 1 { "" } else { "es" },
                file_count,
                if file_count == 1 { "" } else { "s" },
                if capped { " (capped at 10000)" } else { "" }
            )
        };
        self.message = status.clone();
        self.project_search_status = status;
        self.project_search_results = results;
        self.search_collapsed_files.borrow_mut().clear();
        if let Some(tree) = self.search_sidebar.borrow_mut().sidebar.tree_mut(1) {
            tree.selected_path = None;
        }
    }

    /// Toggle case-sensitive project search and re-run if a query exists.
    pub fn toggle_project_search_case(&mut self) {
        self.project_search_options.case_sensitive = !self.project_search_options.case_sensitive;
        self.rerun_project_search_if_active();
    }

    /// Toggle whole-word project search and re-run if a query exists.
    pub fn toggle_project_search_whole_word(&mut self) {
        self.project_search_options.whole_word = !self.project_search_options.whole_word;
        self.rerun_project_search_if_active();
    }

    /// Toggle regex project search and re-run if a query exists.
    pub fn toggle_project_search_regex(&mut self) {
        self.project_search_options.use_regex = !self.project_search_options.use_regex;
        self.rerun_project_search_if_active();
    }

    fn rerun_project_search_if_active(&mut self) {
        if !self.project_search_query.is_empty() && !self.project_search_results.is_empty() {
            let root = self.cwd.clone();
            self.start_project_search(root);
        }
    }

    pub fn handle_search_input_key(
        &mut self,
        key: &str,
        unicode: Option<char>,
    ) -> SearchInputAction {
        let focus = self.search_panel_form_focus.borrow().clone();
        let is_replace = focus.as_deref() == Some("search:replace");
        let is_query = focus.as_deref() == Some("search:query");

        match key {
            "Return" => {
                if is_replace {
                    let cwd = self.cwd.clone();
                    self.start_project_replace(cwd);
                    return SearchInputAction::StartReplace;
                }
                let cwd = self.cwd.clone();
                self.start_project_search(cwd);
                SearchInputAction::StartSearch
            }
            "BackSpace" => {
                self.search_input_backspace(is_replace);
                SearchInputAction::Consumed
            }
            "Delete" => {
                self.search_input_delete(is_replace);
                SearchInputAction::Consumed
            }
            "Left" | "Right" | "Home" | "End" => {
                self.search_input_move_caret(is_replace, key);
                SearchInputAction::Consumed
            }
            // "ISO_Left_Tab" is TUI's (and GTK's) `render::engine_key_from_ui`
            // spelling for Shift+Tab; "BackTab" is kept for compatibility.
            "Tab" | "BackTab" | "ISO_Left_Tab" => {
                if is_query {
                    self.search_panel_form_focus
                        .replace(Some("search:replace".to_string()));
                } else {
                    self.search_panel_form_focus
                        .replace(Some("search:query".to_string()));
                }
                SearchInputAction::Consumed
            }
            "Escape" => {
                self.search_panel_form_focus.replace(None);
                SearchInputAction::Unfocused
            }
            _ => {
                if let Some(ch) = unicode {
                    let target_replace = if !is_query && !is_replace {
                        self.search_panel_form_focus
                            .replace(Some("search:query".to_string()));
                        false
                    } else {
                        is_replace
                    };
                    self.search_input_insert_char(target_replace, ch);
                    SearchInputAction::Consumed
                } else {
                    SearchInputAction::Ignored
                }
            }
        }
    }

    pub fn search_input_insert_char(&mut self, is_replace: bool, ch: char) {
        let (text, caret) = if is_replace {
            (&mut self.project_replace_text, &self.replace_text_caret)
        } else {
            (&mut self.project_search_query, &self.search_query_caret)
        };
        let pos = caret.get().min(text.len());
        text.insert(pos, ch);
        caret.set(pos + ch.len_utf8());
    }

    pub fn search_input_backspace(&mut self, is_replace: bool) {
        let (text, caret) = if is_replace {
            (&mut self.project_replace_text, &self.replace_text_caret)
        } else {
            (&mut self.project_search_query, &self.search_query_caret)
        };
        let pos = caret.get().min(text.len());
        if pos == 0 {
            return;
        }
        let prev = text[..pos]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        text.remove(prev);
        caret.set(prev);
    }

    pub fn search_input_delete(&mut self, is_replace: bool) {
        let (text, caret) = if is_replace {
            (&mut self.project_replace_text, &self.replace_text_caret)
        } else {
            (&mut self.project_search_query, &self.search_query_caret)
        };
        let pos = caret.get().min(text.len());
        if pos < text.len() {
            text.remove(pos);
        }
    }

    pub fn search_input_move_caret(&mut self, is_replace: bool, key: &str) {
        let (text, caret) = if is_replace {
            (&mut self.project_replace_text, &self.replace_text_caret)
        } else {
            (&mut self.project_search_query, &self.search_query_caret)
        };
        let pos = caret.get().min(text.len());
        match key {
            "Left" => {
                let prev = text[..pos]
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                caret.set(prev);
            }
            "Right" => {
                let next = text[pos..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| pos + i)
                    .unwrap_or(text.len());
                caret.set(next);
            }
            "Home" => caret.set(0),
            "End" => caret.set(text.len()),
            _ => {}
        }
    }

    pub fn search_input_paste(&mut self, is_replace: bool, clip: &str) {
        let line = clip.lines().next().unwrap_or("");
        for ch in line.chars() {
            if !ch.is_control() {
                self.search_input_insert_char(is_replace, ch);
            }
        }
    }

    /// Handle a click on a search-panel form element (toggle, button) by widget ID.
    pub fn handle_search_form_hit(&mut self, id: &str) {
        match id {
            "search:case" => self.toggle_project_search_case(),
            "search:word" => self.toggle_project_search_whole_word(),
            "search:regex" => self.toggle_project_search_regex(),
            "search:find_next" => {
                let root = self.cwd.clone();
                self.start_project_search(root);
            }
            "search:replace_all" => {
                if self.project_search_results.is_empty() {
                    self.message = "No search results to replace".to_string();
                    return;
                }
                let query = self.project_search_query.clone();
                let replace = self.project_replace_text.clone();
                let file_count = {
                    let mut files: Vec<&std::path::Path> = self
                        .project_search_results
                        .iter()
                        .map(|m| m.file.as_path())
                        .collect();
                    files.sort();
                    files.dedup();
                    files.len()
                };
                let match_count = self.project_search_results.len();
                let replace_display = if replace.is_empty() {
                    "(empty string)".to_string()
                } else {
                    format!("\"{}\"", replace)
                };
                self.show_dialog(
                    "search_replace_all",
                    "Replace All",
                    vec![format!(
                        "Replace {} occurrence{} of \"{}\" with {} across {} file{}?",
                        match_count,
                        if match_count == 1 { "" } else { "s" },
                        query,
                        replace_display,
                        file_count,
                        if file_count == 1 { "" } else { "s" },
                    )],
                    vec![
                        DialogButton {
                            label: "Cancel".to_string(),
                            hotkey: 'c',
                            action: "cancel".to_string(),
                        },
                        DialogButton {
                            label: "Replace All".to_string(),
                            hotkey: 'r',
                            action: "replace".to_string(),
                        },
                    ],
                );
            }
            "search:replace_next" => {
                if let Some(idx) = self.search_selected_result_idx() {
                    self.open_search_result(idx);
                }
            }
            "search:buttons" => {
                let root = self.cwd.clone();
                self.start_project_search(root);
            }
            "search:toggles" => {}
            "search:query" => {
                self.search_panel_form_focus
                    .replace(Some("search:query".to_string()));
            }
            "search:replace" => {
                self.search_panel_form_focus
                    .replace(Some("search:replace".to_string()));
            }
            _ => {}
        }
    }

    /// Map a tree path (file_idx, match_within_file) back to a flat result index.
    fn tree_path_to_result_idx(&self, file_idx: usize, match_idx: usize) -> Option<usize> {
        let mut current_file: usize = 0;
        let mut last_file: Option<&std::path::Path> = None;
        let mut match_within: usize = 0;

        for (i, m) in self.project_search_results.iter().enumerate() {
            if last_file != Some(m.file.as_path()) {
                if last_file.is_some() {
                    current_file += 1;
                }
                last_file = Some(m.file.as_path());
                match_within = 0;
            }
            if current_file == file_idx && match_within == match_idx {
                return Some(i);
            }
            match_within += 1;
        }
        None
    }

    /// Set search panel focus state. Both backends call this when
    /// activating/deactivating the search panel.
    pub fn search_set_focus(&mut self, focused: bool) {
        self.search_has_focus = focused;
        if focused {
            if matches!(
                self.mode,
                Mode::Visual | Mode::VisualLine | Mode::VisualBlock
            ) {
                if let Some((text, _)) = self.get_visual_selection_text() {
                    let first_line = text.lines().next().unwrap_or("").to_string();
                    if !first_line.is_empty() {
                        self.project_search_query = first_line;
                        self.search_query_caret.set(self.project_search_query.len());
                    }
                }
                self.mode = Mode::Normal;
                self.visual_anchor = None;
            }
            self.search_panel_form_focus
                .replace(Some("search:query".to_string()));
            self.search_sidebar.borrow_mut().sidebar.active_section = Some(0);
        }
    }

    /// Switch the search panel from form input to results navigation.
    /// Called when search results arrive.
    pub fn search_switch_to_results(&mut self) {
        if self.search_has_focus && !self.project_search_results.is_empty() {
            self.search_panel_form_focus.replace(None);
            self.search_sidebar.borrow_mut().sidebar.active_section = Some(1);
        }
    }

    /// Open the file at the given result index and jump to the match line.
    pub(crate) fn open_search_result(&mut self, result_idx: usize) {
        if let Some(m) = self.project_search_results.get(result_idx) {
            let path = m.file.clone();
            let line = m.line;
            self.open_file_in_tab(&path);
            let wid = self.active_window_id();
            self.set_cursor_for_window(wid, line, 0);
            self.ensure_cursor_visible();
        }
    }

    // =======================================================================
    // Sidebar unified dispatch
    // =======================================================================

    pub fn dispatch_search_sidebar_key_unified(
        &mut self,
        key: &str,
        ctrl: bool,
        alt: bool,
        unicode: Option<char>,
    ) -> SearchKeyResult {
        // Alt shortcuts work in both form and results mode.
        if alt {
            match key {
                "c" => {
                    self.toggle_project_search_case();
                    return SearchKeyResult::Consumed;
                }
                "w" => {
                    self.toggle_project_search_whole_word();
                    return SearchKeyResult::Consumed;
                }
                "r" => {
                    self.toggle_project_search_regex();
                    return SearchKeyResult::Consumed;
                }
                "h" => {
                    let root = self.cwd.clone();
                    self.start_project_replace(root);
                    return SearchKeyResult::Consumed;
                }
                _ => {}
            }
        }

        if ctrl && key == "b" {
            self.search_has_focus = false;
            return SearchKeyResult::Unfocused;
        }

        let active = self.search_sidebar.borrow().sidebar.active_section;
        let form_active = active == Some(0);

        if form_active {
            let action = self.handle_search_input_key(key, unicode);
            if let SearchInputAction::Unfocused = action {
                self.search_panel_form_focus.replace(None);
                self.search_sidebar.borrow_mut().sidebar.active_section = Some(1);
            }
            return SearchKeyResult::Consumed;
        }

        // Results section active — navigation + domain keys.
        use quadraui::{Key, NamedKey};
        let nav_key = match key {
            "j" | "Down" => Some(Key::Named(NamedKey::Down)),
            "k" | "Up" => Some(Key::Named(NamedKey::Up)),
            "Home" => Some(Key::Named(NamedKey::Home)),
            "End" => Some(Key::Named(NamedKey::End)),
            "Page_Up" => Some(Key::Named(NamedKey::PageUp)),
            "Page_Down" => Some(Key::Named(NamedKey::PageDown)),
            _ => None,
        };
        if let Some(k) = nav_key {
            self.search_sidebar_navigate(k);
            return SearchKeyResult::Consumed;
        }

        match key {
            "Return" | "Enter" => {
                if let Some(idx) = self.search_selected_result_idx() {
                    self.open_search_result(idx);
                    self.search_has_focus = false;
                    return SearchKeyResult::Unfocused;
                }
                SearchKeyResult::Consumed
            }
            "Tab" => {
                self.search_panel_form_focus
                    .replace(Some("search:query".to_string()));
                self.search_sidebar.borrow_mut().sidebar.active_section = Some(0);
                SearchKeyResult::Consumed
            }
            "Escape" | "q" => {
                self.search_has_focus = false;
                SearchKeyResult::Unfocused
            }
            "h" | "Left" => {
                self.search_has_focus = false;
                SearchKeyResult::Unfocused
            }
            _ => {
                if let Some(ch) = unicode {
                    if !ctrl {
                        self.search_panel_form_focus
                            .replace(Some("search:query".to_string()));
                        self.search_input_insert_char(false, ch);
                        self.search_sidebar.borrow_mut().sidebar.active_section = Some(0);
                        return SearchKeyResult::Consumed;
                    }
                }
                SearchKeyResult::Consumed
            }
        }
    }

    fn search_sidebar_navigate(&mut self, key: quadraui::Key) {
        let rect = self.search_sidebar_body_rect.get();
        let ev = quadraui::UiEvent::KeyPressed {
            key,
            modifiers: quadraui::Modifiers::default(),
            repeat: false,
        };
        let handled = self.search_sidebar.borrow_mut().handle_cached(&ev, rect);
        self.dispatch_search_sidebar_event(handled);
    }

    pub fn dispatch_search_sidebar_event(
        &mut self,
        handled: quadraui::Handled<Vec<quadraui::SidebarAction>>,
    ) -> bool {
        let actions = match handled {
            quadraui::Handled::Event(actions) => actions,
            quadraui::Handled::Consumed => return true,
            quadraui::Handled::Ignored => return false,
        };
        for action in actions {
            self.dispatch_search_sidebar_action(action);
        }
        true
    }

    fn dispatch_search_sidebar_action(&mut self, action: quadraui::SidebarAction) {
        use quadraui::SidebarAction;
        match action {
            SidebarAction::RowActivated { .. } => {
                if let Some(idx) = self.search_selected_result_idx() {
                    self.open_search_result(idx);
                    self.search_has_focus = false;
                }
            }
            SidebarAction::Form { event, .. } => {
                use quadraui::FormEvent;
                match event {
                    FormEvent::ButtonClicked { id } => {
                        self.handle_search_form_hit(id.as_str());
                    }
                    FormEvent::FocusChanged { id } => {
                        let id_str = id.as_str();
                        if id_str == "search:query" || id_str == "search:replace" {
                            self.search_panel_form_focus
                                .replace(Some(id_str.to_string()));
                            self.search_sidebar.borrow_mut().sidebar.active_section = Some(0);
                        }
                    }
                    FormEvent::ToggleChanged { id, .. } => {
                        self.handle_search_form_hit(id.as_str());
                    }
                    _ => {}
                }
            }
            SidebarAction::RowSelected { section, path } => {
                self.search_panel_form_focus.replace(None);
                if section == 1 && path.len() == 1 {
                    let fi = path[0] as usize;
                    let mut collapsed = self.search_collapsed_files.borrow_mut();
                    if collapsed.contains(&fi) {
                        collapsed.remove(&fi);
                    } else {
                        collapsed.insert(fi);
                    }
                }
            }
            SidebarAction::HeaderActivated { section } => {
                let mut host = self.search_sidebar.borrow_mut();
                if let Some(s) = host.sidebar.sections.get_mut(section) {
                    s.collapsed = !s.collapsed;
                }
            }
            _ => {}
        }
    }

    pub fn handle_search_sidebar_ui_event(&mut self, event: quadraui::UiEvent) -> bool {
        let rect = self.search_sidebar_body_rect.get();
        let handled = self.search_sidebar.borrow_mut().handle_cached(&event, rect);
        self.dispatch_search_sidebar_event(handled)
    }

    pub fn search_selected_result_idx(&self) -> Option<usize> {
        let host = self.search_sidebar.borrow();
        let path = host.sidebar.tree(1)?.selected_path.as_ref()?;
        if path.len() >= 2 {
            self.tree_path_to_result_idx(path[0] as usize, path[1] as usize)
        } else {
            None
        }
    }

    // =======================================================================
    // Project replace
    // =======================================================================

    /// Collect canonical paths of all dirty (unsaved) buffers.
    pub(crate) fn dirty_buffer_paths(&self) -> std::collections::HashSet<PathBuf> {
        let mut paths = std::collections::HashSet::new();
        for id in self.buffer_manager.list() {
            if let Some(state) = self.buffer_manager.get(id) {
                if state.dirty {
                    if let Some(ref p) = state.file_path {
                        let canonical = p.canonicalize().unwrap_or_else(|_| p.clone());
                        paths.insert(canonical);
                    }
                }
            }
        }
        paths
    }

    /// Run a project-wide replace synchronously (blocks until complete).
    /// Used directly in tests.
    #[allow(dead_code)]
    pub fn run_project_replace(&mut self, root: &Path) {
        let query = self.project_search_query.clone();
        let replacement = self.project_replace_text.clone();
        if query.is_empty() {
            self.message = "Search query is empty".to_string();
            return;
        }
        let opts = self.project_search_options.clone();
        let skip = self.dirty_buffer_paths();
        match project_search::replace_in_project(root, &query, &replacement, &opts, &skip) {
            Ok(rr) => self.apply_replace_result(rr),
            Err(e) => {
                self.message = format!("Invalid regex: {}", e.0);
            }
        }
    }

    /// Spawn a background thread to replace across `root`.
    ///
    /// Call `poll_project_replace` on each UI tick to collect results.
    pub fn start_project_replace(&mut self, root: PathBuf) {
        let query = self.project_search_query.clone();
        let replacement = self.project_replace_text.clone();
        if query.is_empty() {
            self.message = "Search query is empty".to_string();
            return;
        }
        self.project_replace_running = true;
        self.notify(
            NotificationKind::ProjectReplace,
            &format!("Replacing \"{query}\" → \"{replacement}\"…"),
        );
        self.message = format!("Replacing \"{}\" → \"{}\"…", query, replacement);
        let opts = self.project_search_options.clone();
        let skip = self.dirty_buffer_paths();
        let (tx, rx) = std::sync::mpsc::channel();
        self.project_replace_receiver = Some(rx);
        std::thread::spawn(move || {
            let result =
                project_search::replace_in_project(&root, &query, &replacement, &opts, &skip);
            let _ = tx.send(result);
        });
    }

    /// Check whether the background replace thread has finished.
    ///
    /// Returns `true` when the replace has just completed (UI should redraw).
    pub fn poll_project_replace(&mut self) -> bool {
        let result = match self.project_replace_receiver {
            Some(ref rx) => match rx.try_recv() {
                Ok(r) => r,
                Err(_) => return false,
            },
            None => return false,
        };
        self.project_replace_receiver = None;
        self.project_replace_running = false;
        self.notify_done_by_kind(&NotificationKind::ProjectReplace, Some("Replace complete"));
        match result {
            Ok(rr) => self.apply_replace_result(rr),
            Err(e) => {
                self.message = format!("Replace error: {}", e.0);
            }
        }
        true
    }

    /// Apply a completed replace result: reload modified buffers, update status.
    pub(crate) fn apply_replace_result(&mut self, rr: ReplaceResult) {
        // Reload open buffers for modified files.
        for modified_path in &rr.modified_files {
            let canonical = modified_path
                .canonicalize()
                .unwrap_or_else(|_| modified_path.clone());
            // Find the buffer for this file and reload its content from disk.
            let buf_id = self.buffer_manager.list().into_iter().find(|&id| {
                self.buffer_manager.get(id).is_some_and(|s| {
                    s.file_path.as_ref().is_some_and(|p| {
                        p.canonicalize().unwrap_or_else(|_| p.clone()) == canonical
                    })
                })
            });
            if let Some(id) = buf_id {
                // Reload through the undo tree like any other reload —
                // `BufferState::reload_from_disk` reads `state.file_path`,
                // which `canonical` above already matched to this same
                // `modified_path`, so `u` can bring the pre-replace text
                // back as one ordinary undo step.
                let undoreload = self.settings.undoreload;
                let local_history = self.local_history_config();
                if let Some(state) = self.buffer_manager.get_mut(id) {
                    let _ = state.reload_from_disk(undoreload, &local_history);
                }
                self.refresh_git_diff(id);
            }
        }

        // Build status message.
        let mut msg = format!(
            "Replaced {} occurrence{} in {} file{}",
            rr.replacement_count,
            if rr.replacement_count == 1 { "" } else { "s" },
            rr.file_count,
            if rr.file_count == 1 { "" } else { "s" },
        );
        if !rr.skipped_files.is_empty() {
            msg.push_str(&format!(
                " ({} file{} skipped — unsaved changes)",
                rr.skipped_files.len(),
                if rr.skipped_files.len() == 1 { "" } else { "s" },
            ));
        }
        self.message = msg;

        // Clear stale search results since files have changed.
        self.project_search_results.clear();
        if let Some(tree) = self.search_sidebar.borrow_mut().sidebar.tree_mut(1) {
            tree.selected_path = None;
        }
    }
}

// ─── Additional methods (extracted from mod.rs) ─────────────────────────

impl Engine {
    // =======================================================================
    // Search word under cursor (* / #)
    // =======================================================================

    /// Extract the word under the cursor. Returns None if cursor is not on a word char.
    pub(crate) fn word_under_cursor(&self) -> Option<String> {
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let line_content: String = self.buffer().content.line(line).chars().collect();
        let chars: Vec<char> = line_content.chars().collect();

        if col >= chars.len() {
            return None;
        }
        if !self.is_word_char(chars[col]) {
            return None;
        }

        // Find start of word
        let start = (0..=col)
            .rev()
            .take_while(|&i| self.is_word_char(chars[i]))
            .last()
            .unwrap_or(col);
        // Find end of word (exclusive)
        let end = (col..chars.len())
            .take_while(|&i| self.is_word_char(chars[i]))
            .last()
            .map(|i| i + 1)
            .unwrap_or(col + 1);

        Some(chars[start..end].iter().collect())
    }

    /// Find the "word nearest the cursor" that `*` / `#` / `g*` / `g#` act on.
    ///
    /// Vim (`nv_ident`) does *not* require the cursor to already sit on a
    /// keyword: when it does not, it scans forward on the current line for the
    /// first keyword character. Returns `(word, start_col)`; the caller moves
    /// the cursor to `start_col` before searching, exactly as Vim does, so that
    /// `*` finds the *next* occurrence rather than re-finding this one.
    pub(crate) fn star_word_under_cursor(&self) -> Option<(String, usize)> {
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let line_content: String = self.buffer().content.line(line).chars().collect();
        let chars: Vec<char> = line_content.chars().collect();

        let mut i = col;
        while i < chars.len() && !self.is_word_char(chars[i]) {
            i += 1;
        }
        if i >= chars.len() {
            return None;
        }
        let start = (0..=i)
            .rev()
            .take_while(|&j| self.is_word_char(chars[j]))
            .last()
            .unwrap_or(i);
        let end = (i..chars.len())
            .take_while(|&j| self.is_word_char(chars[j]))
            .last()
            .map(|j| j + 1)
            .unwrap_or(i + 1);

        Some((chars[start..end].iter().collect(), start))
    }

    /// Shared body of `*` / `#` (`whole_word`) and `g*` / `g#` (not).
    ///
    /// The pattern is built as a real Vim pattern (`\<word\>`) and stored in
    /// `search_query`, so `n`, `N` and a later `:s//repl/` all reuse it — that
    /// is what `:h :s%5C%5C` calls "the last search pattern".
    pub(crate) fn search_word_under_cursor_generic(&mut self, forward: bool, whole_word: bool) {
        let Some((word, start_col)) = self.star_word_under_cursor() else {
            self.message = "E348: No string under cursor".to_string();
            return;
        };

        // Vim places the cursor on the start of the identified word first.
        self.view_mut().cursor.col = start_col;

        let escaped = crate::core::vim_regex::escape_vim_literal(&word, self.settings.magic);
        self.search_query = if whole_word {
            format!("\\<{}\\>", escaped)
        } else {
            escaped
        };
        self.search_offset.clear();
        // `:h 'smartcase'` — the option applies only to a *typed* pattern.
        self.search_smartcase_applies = false;
        self.search_direction = if forward {
            SearchDirection::Forward
        } else {
            SearchDirection::Backward
        };

        self.run_search();
        if self.search_matches.is_empty() {
            self.message = format!("E486: Pattern not found: {}", word);
            return;
        }

        if forward {
            self.search_next();
        } else {
            self.search_prev();
        }
    }

    /// Search forward (`*`) or backward (`#`) for the whole word under the cursor.
    pub(crate) fn search_word_under_cursor(&mut self, forward: bool) {
        self.search_word_under_cursor_generic(forward, true);
    }

    /// `gd` — go to local declaration (`:h gd`).
    ///
    /// This is a pure motion: it does not touch the language server. Vim's
    /// documented algorithm is:
    ///   1. Search backward for the start of the current function, exactly
    ///      like `[[` (a line whose first character is `{`). If none is
    ///      found, start at line 1.
    ///   2. If one *was* found, keep walking further back until a blank
    ///      line is found (skips attributes/doc-comments above the brace).
    ///   3. From that position, search forward for the first whole-word
    ///      match of the identifier under the cursor, like `*`.
    ///
    /// After `gd` lands, `n` repeats the same search forward (`:h gd`), so
    /// this seeds `search_query`/`search_direction` exactly like `*` does.
    pub(crate) fn cmd_gd(&mut self) {
        self.take_count(); // no count variant of `gd` is implemented; discard cleanly
        let Some((word, _start_col)) = self.star_word_under_cursor() else {
            self.message = "E349: No identifier under cursor".to_string();
            return;
        };

        let cur_line = self.view().cursor.line;

        // Step 1: search backward, like `[[`, for a line starting with `{`.
        let func_brace_line = (0..cur_line).rev().find(|&line| {
            self.buffer().line_len_chars(line) > 0
                && self.buffer().content.char(self.buffer().line_to_char(line)) == '{'
        });

        // Step 2: if found, keep going back to the nearest blank line above it.
        let search_start_line = match func_brace_line {
            Some(brace_line) => {
                let mut line = brace_line;
                while line > 0 {
                    let prev = line - 1;
                    let is_blank = self
                        .buffer()
                        .content
                        .line(prev)
                        .chars()
                        .all(|c| c.is_whitespace());
                    if is_blank {
                        break;
                    }
                    line = prev;
                }
                line
            }
            None => 0,
        };

        // Step 3: search forward for the first whole-word match.
        let total_lines = self.buffer().len_lines();
        for line in search_start_line..total_lines {
            let line_content: String = self.buffer().content.line(line).chars().collect();
            if let Some(col) = self.find_whole_word_col(&line_content, &word) {
                self.push_jump_location();
                self.view_mut().cursor.line = line;
                self.view_mut().cursor.col = col;

                // Seed the search register so `n` continues forward from here.
                let escaped =
                    crate::core::vim_regex::escape_vim_literal(&word, self.settings.magic);
                self.search_query = format!("\\<{}\\>", escaped);
                self.search_offset.clear();
                self.search_smartcase_applies = false;
                self.search_direction = SearchDirection::Forward;
                self.run_search();
                let cursor_char = self.buffer().line_to_char(line) + col;
                self.search_index = self
                    .search_matches
                    .iter()
                    .position(|(start, _)| *start == cursor_char);
                return;
            }
        }
        self.message = format!("E387: Match not found for {}", word);
    }

    /// First whole-word (`\<word\>`) match of `word` in `line`; returns the
    /// (char) column of the match start.
    fn find_whole_word_col(&self, line: &str, word: &str) -> Option<usize> {
        let chars: Vec<char> = line.chars().collect();
        let wchars: Vec<char> = word.chars().collect();
        if wchars.is_empty() || chars.len() < wchars.len() {
            return None;
        }
        'outer: for start in 0..=(chars.len() - wchars.len()) {
            for (i, &wc) in wchars.iter().enumerate() {
                if chars[start + i] != wc {
                    continue 'outer;
                }
            }
            let before_ok = start == 0 || !self.is_word_char(chars[start - 1]);
            let end = start + wchars.len();
            let after_ok = end >= chars.len() || !self.is_word_char(chars[end]);
            if before_ok && after_ok {
                return Some(start);
            }
        }
        None
    }

    // ===================================================================
    // Find/Replace overlay (Ctrl+F)
    // ===================================================================

    /// Open the find/replace overlay.
    pub fn open_find_replace(&mut self) {
        let had_selection = self.visual_anchor.is_some()
            && matches!(
                self.mode,
                Mode::Visual | Mode::VisualLine | Mode::VisualBlock
            );

        // Capture selection BEFORE clearing visual mode
        let sel_text = if had_selection {
            self.get_visual_selection_text().map(|(t, _)| t)
        } else {
            None
        };
        let sel_range = if had_selection {
            self.get_visual_selection_range().map(|(start, end)| {
                let start_char = self.buffer().line_to_char(start.line) + start.col;
                let end_line_start = self.buffer().line_to_char(end.line);
                // Match `sel_text` above: the end bound follows
                // `visual_end_exclusive`, not a hardcoded inclusive `+1`
                // — otherwise replace-in-selection ranges
                // disagree with the text that was actually captured.
                let end_char = if self.visual_end_exclusive {
                    end_line_start + end.col
                } else {
                    end_line_start + end.col + 1
                };
                (start.line, end.line, start_char, end_char)
            })
        } else {
            None
        };

        // Keep visual selection visible while find/replace is open (like `:` in visual mode).
        // Don't clear visual_anchor — build_selection() will render the highlight.
        // Freeze the cursor position so the selection doesn't change as search moves the cursor.
        if had_selection {
            self.find_replace_visual_end = Some(*self.cursor());
            self.command_from_visual = Some(self.mode);
            self.mode = Mode::Normal;
        }

        // If already open and no new selection, just refocus
        if self.find_replace_open && !had_selection {
            self.find_replace_focus = 0;
            self.find_replace_cursor = self.find_replace_query.chars().count();
            return;
        }

        self.find_replace_open = true;
        self.find_replace_focus = 0;

        if let Some((start_line, end_line, start_char, end_char)) = sel_range {
            // Save selection range for "find in selection"
            self.find_replace_selection_range = Some((start_char, end_char));

            if start_line == end_line {
                // Single-line: populate the find box with the selected text
                if let Some(text) = &sel_text {
                    let trimmed = text.trim_end_matches('\n').to_string();
                    if !trimmed.is_empty() {
                        self.find_replace_query = trimmed;
                    }
                }
            } else {
                // Multi-line: auto-enable "find in selection", don't populate query
                self.find_replace_options.in_selection = true;
            }
        } else if !self.find_replace_open || self.find_replace_query.is_empty() {
            // No selection — pre-fill from last search query (only on first open)
            if !self.search_query.is_empty() {
                self.find_replace_query = self.search_query.clone();
            }
            self.find_replace_selection_range = None;
            self.find_replace_options.in_selection = false;
        }

        self.find_replace_cursor = self.find_replace_query.chars().count();
        self.find_replace_sel_anchor = None;
        self.run_find_replace_search();
    }

    /// Close the find/replace overlay, preserving search state for n/N.
    pub fn close_find_replace(&mut self) {
        self.find_replace_open = false;
        self.find_replace_options.in_selection = false;
        self.find_replace_selection_range = None;
        // Clear visual selection that was preserved while overlay was open
        if self.command_from_visual.is_some() {
            self.visual_anchor = None;
            self.command_from_visual = None;
            self.find_replace_visual_end = None;
        }
    }

    /// Run a search using the find/replace overlay's query and options.
    /// This populates `search_query`, `search_matches`, and `search_index`
    /// so that existing highlighting and n/N navigation work.
    pub fn run_find_replace_search(&mut self) {
        self.search_query = self.find_replace_query.clone();
        self.search_direction = SearchDirection::Forward;
        self.search_matches.clear();
        self.search_index = None;

        if self.search_query.is_empty() {
            return;
        }

        let text = self.buffer().to_string();
        let query = self.search_query.clone();
        let opts = &self.find_replace_options;

        if opts.use_regex {
            // Use regex crate for regex search (multiline so ^ and $ match line boundaries)
            let mut flags = String::from("(?m");
            if !opts.case_sensitive {
                flags.push('i');
            }
            flags.push(')');
            let pattern = format!("{}{}", flags, query);
            if let Ok(re) = regex::Regex::new(&pattern) {
                for m in re.find_iter(&text) {
                    let start_char = self.buffer().content.byte_to_char(m.start());
                    let end_char = self.buffer().content.byte_to_char(m.end());
                    self.search_matches.push((start_char, end_char));
                }
            }
        } else {
            // Plain text search
            let case_insensitive = !opts.case_sensitive;
            let (search_text, search_query) = if case_insensitive {
                (text.to_lowercase(), query.to_lowercase())
            } else {
                (text.clone(), query.clone())
            };

            let mut byte_pos = 0;
            while let Some(found) = search_text[byte_pos..].find(&search_query) {
                let start_byte = byte_pos + found;
                let end_byte = start_byte + search_query.len();

                // Whole word check
                if opts.whole_word {
                    let before_ok = start_byte == 0 || {
                        let c = text[..start_byte].chars().last().unwrap_or(' ');
                        !self.is_word_char(c)
                    };
                    let after_ok = end_byte >= text.len() || {
                        let c = text[end_byte..].chars().next().unwrap_or(' ');
                        !self.is_word_char(c)
                    };
                    if !before_ok || !after_ok {
                        byte_pos = start_byte + 1;
                        continue;
                    }
                }

                let start_char = self.buffer().content.byte_to_char(start_byte);
                let end_char = self.buffer().content.byte_to_char(end_byte);
                self.search_matches.push((start_char, end_char));
                byte_pos = start_byte + 1;
            }
        }

        // Filter to selection range if "find in selection" is active
        if self.find_replace_options.in_selection {
            if let Some((sel_start, sel_end)) = self.find_replace_selection_range {
                self.search_matches
                    .retain(|(s, e)| *s >= sel_start && *e <= sel_end);
            }
        }

        // Set search_index to nearest match from cursor
        if !self.search_matches.is_empty() {
            let cursor_char = {
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                self.buffer().line_to_char(line) + col
            };
            let idx = self
                .search_matches
                .iter()
                .position(|(start, _)| *start >= cursor_char)
                .unwrap_or(0);
            self.search_index = Some(idx);
        }
    }

    /// Make sure `search_matches` holds the *overlay's* match set before
    /// navigating, returning false when there is nothing to navigate to.
    ///
    /// `search_next`/`search_prev` rebuild an empty match set with
    /// `run_search`, which scans the whole buffer under vim-regex rules and
    /// knows nothing about the overlay's options or its find-in-selection
    /// bound. Rebuilding here with [`Self::run_find_replace_search`] keeps
    /// navigation inside the selection — and keeps an empty scoped result
    /// empty, rather than letting the fallback repopulate out-of-selection
    /// matches.
    fn ensure_find_replace_matches(&mut self) -> bool {
        if !self.search_matches.is_empty() {
            return true;
        }
        if self.find_replace_query.is_empty() {
            return false;
        }
        self.run_find_replace_search();
        if self.search_matches.is_empty() {
            self.message = format!("Pattern not found: {}", self.find_replace_query);
            return false;
        }
        true
    }

    /// Navigate to the next match in the find/replace overlay.
    pub fn find_replace_next(&mut self) {
        if self.ensure_find_replace_matches() {
            self.search_next();
        }
    }

    /// Navigate to the previous match in the find/replace overlay.
    pub fn find_replace_prev(&mut self) {
        if self.ensure_find_replace_matches() {
            self.search_prev();
        }
    }

    /// Replace the current match and advance to the next.
    pub fn find_replace_replace_current(&mut self) {
        let idx = match self.search_index {
            Some(i) => i,
            None => return,
        };
        let (start_char, end_char) = match self.search_matches.get(idx) {
            Some(&pair) => pair,
            None => return,
        };

        let replacement = self.find_replace_replacement.clone();
        let repl_len = replacement.chars().count();
        self.start_undo_group();
        self.delete_with_undo(start_char, end_char);
        self.insert_with_undo(start_char, &replacement);
        self.finish_undo_group();

        // Move cursor past the replacement so next search finds the next match
        let new_pos = start_char + repl_len;
        let total_chars = self.buffer().len_chars();
        let clamped = new_pos.min(total_chars.saturating_sub(1));
        let line = self.buffer().content.char_to_line(clamped);
        let line_start = self.buffer().line_to_char(line);
        self.view_mut().cursor.line = line;
        self.view_mut().cursor.col = clamped - line_start;

        // Re-run search and advance to next match
        self.run_find_replace_search();
    }

    /// Replace all matches in the buffer (respects "find in selection" range).
    pub fn find_replace_replace_all(&mut self) {
        if self.search_matches.is_empty() {
            return;
        }

        let replacement = self.find_replace_replacement.clone();
        let query = self.find_replace_query.clone();

        let flags = if self.find_replace_options.case_sensitive {
            "g"
        } else {
            "gi"
        };

        // Determine line range: selection range or entire buffer
        let (start_line, end_line) = if self.find_replace_options.in_selection {
            if let Some((sel_start, sel_end)) = self.find_replace_selection_range {
                let sl = self.buffer().content.char_to_line(sel_start);
                let el = self
                    .buffer()
                    .content
                    .char_to_line(sel_end.min(self.buffer().len_chars().saturating_sub(1)));
                (sl, el)
            } else {
                (0, self.buffer().len_lines().saturating_sub(1))
            }
        } else {
            (0, self.buffer().len_lines().saturating_sub(1))
        };

        match self.replace_in_range(Some((start_line, end_line)), &query, &replacement, flags) {
            Ok(count) => {
                self.message = format!("{} replacement(s) made", count);
            }
            Err(e) => {
                self.message = format!("Replace error: {}", e);
            }
        }

        // Re-run search to update highlights
        self.run_find_replace_search();
    }

    /// Toggle case-sensitive search and re-run.
    pub fn toggle_find_replace_case(&mut self) {
        self.find_replace_options.case_sensitive = !self.find_replace_options.case_sensitive;
        self.run_find_replace_search();
    }

    /// Toggle whole-word search and re-run.
    pub fn toggle_find_replace_whole_word(&mut self) {
        self.find_replace_options.whole_word = !self.find_replace_options.whole_word;
        self.run_find_replace_search();
    }

    /// Toggle regex search and re-run.
    pub fn toggle_find_replace_regex(&mut self) {
        self.find_replace_options.use_regex = !self.find_replace_options.use_regex;
        self.run_find_replace_search();
    }

    /// Toggle preserve-case replacement.
    pub fn toggle_find_replace_preserve_case(&mut self) {
        self.find_replace_options.preserve_case = !self.find_replace_options.preserve_case;
    }

    /// Toggle find-in-selection mode and re-run.
    pub fn toggle_find_replace_in_selection(&mut self) {
        self.find_replace_options.in_selection = !self.find_replace_options.in_selection;
        self.run_find_replace_search();
    }

    /// Dispatch a find/replace click target to the appropriate engine method.
    /// Backends resolve native coordinates → `FindReplaceClickTarget`, then call this.
    pub fn handle_find_replace_click(&mut self, target: FindReplaceClickTarget) {
        use FindReplaceClickTarget::*;
        match target {
            Chevron => {
                self.find_replace_show_replace = !self.find_replace_show_replace;
            }
            FindInput(pos) => {
                self.find_replace_focus = 0;
                self.find_replace_cursor = pos.min(self.find_replace_query.chars().count());
                self.find_replace_sel_anchor = Some(self.find_replace_cursor);
            }
            ReplaceInput(pos) => {
                self.find_replace_focus = 1;
                self.find_replace_cursor = pos.min(self.find_replace_replacement.chars().count());
                self.find_replace_sel_anchor = Some(self.find_replace_cursor);
            }
            ToggleCase => self.toggle_find_replace_case(),
            ToggleWholeWord => self.toggle_find_replace_whole_word(),
            ToggleRegex => self.toggle_find_replace_regex(),
            PrevMatch => self.find_replace_prev(),
            NextMatch => self.find_replace_next(),
            ToggleInSelection => self.toggle_find_replace_in_selection(),
            Close => self.close_find_replace(),
            TogglePreserveCase => self.toggle_find_replace_preserve_case(),
            ReplaceCurrent => self.find_replace_replace_current(),
            ReplaceAll => self.find_replace_replace_all(),
        }
    }

    /// Get the selected range in the focused input field, if any.
    /// Returns (start, end) as char offsets where start < end.
    fn fr_input_selection(&self) -> Option<(usize, usize)> {
        let anchor = self.find_replace_sel_anchor?;
        let cursor = self.find_replace_cursor;
        if anchor == cursor {
            return None;
        }
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    /// Delete the selected text in the focused input field.
    /// Returns true if something was deleted.
    fn fr_delete_selection(&mut self) -> bool {
        let (start, end) = match self.fr_input_selection() {
            Some(r) => r,
            None => return false,
        };
        let field = if self.find_replace_focus == 0 {
            &mut self.find_replace_query
        } else {
            &mut self.find_replace_replacement
        };
        let start_byte = field
            .char_indices()
            .nth(start)
            .map(|(i, _)| i)
            .unwrap_or(field.len());
        let end_byte = field
            .char_indices()
            .nth(end)
            .map(|(i, _)| i)
            .unwrap_or(field.len());
        field.replace_range(start_byte..end_byte, "");
        self.find_replace_cursor = start;
        self.find_replace_sel_anchor = None;
        true
    }

    /// Paste already-resolved clipboard text into the focused find/replace
    /// field (query or replacement), replacing the selection if any.
    ///
    /// Shared by [`handle_find_replace_key`]'s own Ctrl+V arm (which reads
    /// `self.clipboard_read` itself) and [`Engine::route_paste`] (`keys.rs`)
    /// — the latter is the one real backends actually reach for Ctrl+V.
    ///
    /// [`handle_find_replace_key`]: Self::handle_find_replace_key
    pub(crate) fn find_replace_paste(&mut self, clip: &str) {
        let paste = clip.lines().next().unwrap_or("").to_string();
        self.fr_delete_selection(); // remove selected text first
        let (field, is_find) = if self.find_replace_focus == 0 {
            (&mut self.find_replace_query, true)
        } else {
            (&mut self.find_replace_replacement, false)
        };
        let byte_idx = field
            .char_indices()
            .nth(self.find_replace_cursor)
            .map(|(i, _)| i)
            .unwrap_or(field.len());
        field.insert_str(byte_idx, &paste);
        self.find_replace_cursor += paste.chars().count();
        if is_find {
            self.run_find_replace_search();
        }
    }

    /// Handle a key press in the find/replace overlay.
    pub(crate) fn handle_find_replace_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        shift: bool,
    ) {
        match key_name {
            "Escape" => {
                self.close_find_replace();
            }
            "Return" => {
                if ctrl && self.find_replace_focus == 1 {
                    // Ctrl+Enter in replace field → replace all
                    self.find_replace_replace_all();
                } else {
                    self.find_replace_next();
                }
            }
            "Up" => {
                self.find_replace_prev();
            }
            "Down" => {
                self.find_replace_next();
            }
            "Tab" | "ISO_Left_Tab" => {
                if !self.find_replace_show_replace {
                    self.find_replace_show_replace = true;
                }
                self.find_replace_focus = if self.find_replace_focus == 0 { 1 } else { 0 };
                // Update cursor to the focused field's length
                let len = if self.find_replace_focus == 0 {
                    self.find_replace_query.len()
                } else {
                    self.find_replace_replacement.len()
                };
                self.find_replace_cursor = len;
            }
            "BackSpace" => {
                let is_find = self.find_replace_focus == 0;
                if self.fr_delete_selection() {
                    // Deleted selected text
                } else if self.find_replace_cursor > 0 {
                    let field = if is_find {
                        &mut self.find_replace_query
                    } else {
                        &mut self.find_replace_replacement
                    };
                    let byte_idx = field
                        .char_indices()
                        .nth(self.find_replace_cursor - 1)
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    let next_byte = field
                        .char_indices()
                        .nth(self.find_replace_cursor)
                        .map(|(i, _)| i)
                        .unwrap_or(field.len());
                    field.replace_range(byte_idx..next_byte, "");
                    self.find_replace_cursor -= 1;
                }
                if is_find {
                    self.run_find_replace_search();
                }
            }
            "Delete" => {
                let (field, is_find) = if self.find_replace_focus == 0 {
                    (&mut self.find_replace_query, true)
                } else {
                    (&mut self.find_replace_replacement, false)
                };
                let char_len = field.chars().count();
                if self.find_replace_cursor < char_len {
                    let byte_idx = field
                        .char_indices()
                        .nth(self.find_replace_cursor)
                        .map(|(i, _)| i)
                        .unwrap_or(field.len());
                    let next_byte = field
                        .char_indices()
                        .nth(self.find_replace_cursor + 1)
                        .map(|(i, _)| i)
                        .unwrap_or(field.len());
                    field.replace_range(byte_idx..next_byte, "");
                    if is_find {
                        self.run_find_replace_search();
                    }
                }
            }
            "Left" => {
                self.find_replace_sel_anchor = None;
                if self.find_replace_cursor > 0 {
                    self.find_replace_cursor -= 1;
                }
            }
            "Right" => {
                self.find_replace_sel_anchor = None;
                let len = if self.find_replace_focus == 0 {
                    self.find_replace_query.chars().count()
                } else {
                    self.find_replace_replacement.chars().count()
                };
                if self.find_replace_cursor < len {
                    self.find_replace_cursor += 1;
                }
            }
            "Home" => {
                self.find_replace_sel_anchor = None;
                self.find_replace_cursor = 0;
            }
            "End" => {
                self.find_replace_sel_anchor = None;
                self.find_replace_cursor = if self.find_replace_focus == 0 {
                    self.find_replace_query.chars().count()
                } else {
                    self.find_replace_replacement.chars().count()
                };
            }
            _ => {
                // Alt+key toggles
                if key_name == "c" && !ctrl && unicode == Some('c') {
                    // check for alt below
                }
                // Handle Alt+C/W/R toggles
                if !ctrl {
                    match key_name {
                        "c" if unicode.is_none() || shift => {
                            // Alt+C — toggle case
                            self.toggle_find_replace_case();
                            return;
                        }
                        "w" if unicode.is_none() || shift => {
                            self.toggle_find_replace_whole_word();
                            return;
                        }
                        "r" if unicode.is_none() || shift => {
                            self.toggle_find_replace_regex();
                            return;
                        }
                        _ => {}
                    }
                }

                // Ctrl+Z: pass through to engine undo
                if ctrl && key_name == "z" {
                    self.undo();
                    self.run_find_replace_search();
                    return;
                }

                // Ctrl+A: select all text in the focused field
                if ctrl && key_name == "a" {
                    let len = if self.find_replace_focus == 0 {
                        self.find_replace_query.chars().count()
                    } else {
                        self.find_replace_replacement.chars().count()
                    };
                    self.find_replace_sel_anchor = Some(0);
                    self.find_replace_cursor = len;
                    return;
                }

                // Ctrl+V paste (replaces selection if any)
                if ctrl && key_name == "v" {
                    if let Some(clip) = self.clipboard_read.as_ref().and_then(|cb| cb().ok()) {
                        self.find_replace_paste(&clip);
                    }
                    return;
                }

                // Ctrl+Shift+H — replace current match
                if ctrl && shift && key_name == "h" {
                    self.find_replace_replace_current();
                    return;
                }

                // Ctrl+H — toggle replace row visibility
                if ctrl && !shift && key_name == "h" {
                    self.find_replace_show_replace = !self.find_replace_show_replace;
                    if self.find_replace_show_replace && self.find_replace_focus == 0 {
                        // Optionally switch focus to replace
                    }
                    return;
                }

                // Printable character insertion (replaces selection if any)
                if let Some(ch) = unicode {
                    if !ctrl && !ch.is_control() {
                        self.fr_delete_selection(); // remove selected text first
                        let (field, is_find) = if self.find_replace_focus == 0 {
                            (&mut self.find_replace_query, true)
                        } else {
                            (&mut self.find_replace_replacement, false)
                        };
                        let byte_idx = field
                            .char_indices()
                            .nth(self.find_replace_cursor)
                            .map(|(i, _)| i)
                            .unwrap_or(field.len());
                        field.insert(byte_idx, ch);
                        self.find_replace_cursor += 1;
                        self.find_replace_sel_anchor = None;
                        if is_find {
                            self.run_find_replace_search();
                        }
                    }
                }
            }
        }
    }
}
