use super::*;
use crate::core::settings::ExplorerAction;

/// A window's own `View::viewport_lines`/`viewport_cols` are content-space —
/// chrome (each window's own status line) already subtracted, per
/// `Engine::set_viewport_lines`'s doc. `WindowLayout`'s ratio tree, by
/// contrast, divides *raw* axis space — a Horizontal split's two windows'
/// raw row counts sum to the tree's full axis size, each then losing one row
/// to its own status line for display; a Vertical split's two windows' raw
/// column counts sum to the tree's axis size *minus one* (the reserved
/// divider column), not the full size. Vertical splits have no equivalent
/// *per-window* row/column chrome column here — the divider column is a
/// cost the *split* pays once, not each window individually — so a single
/// window's own `raw_axis_extent` still round-trips through `viewport_cols`
/// unchanged; only the *pair's* total is one column short of the bounds
/// width. Used by `split_active_window_for_buffer` and `resize_window_split`
/// to convert between the two spaces when recovering or redistributing a
/// split's axis size.
fn raw_axis_extent(view: &View, direction: SplitDirection) -> f64 {
    match direction {
        SplitDirection::Horizontal => view.viewport_lines as f64 + 1.0,
        SplitDirection::Vertical => view.viewport_cols as f64,
    }
}

/// Inverse of [`raw_axis_extent`] — writes a raw axis size back into a
/// window's content-space viewport field.
fn set_raw_axis_extent(view: &mut View, direction: SplitDirection, raw: f64) {
    let raw_rounded = raw.round().max(1.0) as usize;
    match direction {
        SplitDirection::Horizontal => view.viewport_lines = raw_rounded.saturating_sub(1),
        SplitDirection::Vertical => view.viewport_cols = raw_rounded,
    }
}

/// The current raw axis size (see [`raw_axis_extent`]) a `WindowLayout`
/// subtree occupies along `direction`, read straight from the leaf
/// windows' own currently-tracked content sizes — used by
/// `Engine::resize_window_split` to recover a split's total axis
/// size without reintroducing integer-rounding error (see that function's
/// doc for why `leaf_size / share` can't be trusted for this).
fn subtree_raw_extent(
    layout: &WindowLayout,
    direction: SplitDirection,
    windows: &std::collections::HashMap<WindowId, Window>,
) -> f64 {
    match layout {
        WindowLayout::Leaf(id) => windows
            .get(id)
            .map(|w| raw_axis_extent(&w.view, direction))
            .unwrap_or(0.0),
        WindowLayout::Split {
            direction: split_dir,
            first,
            second,
            ..
        } => {
            if *split_dir == direction {
                // Stacked along the resize axis: the two children's own
                // extents add up to the whole.
                subtree_raw_extent(first, direction, windows)
                    + subtree_raw_extent(second, direction, windows)
            } else {
                // Side-by-side relative to `direction`: both children share
                // the same extent along it, so either one is representative
                // (fall back to the other if the first subtree is somehow
                // empty, e.g. a window not yet in `windows`).
                let f = subtree_raw_extent(first, direction, windows);
                if f > 0.0 {
                    f
                } else {
                    subtree_raw_extent(second, direction, windows)
                }
            }
        }
    }
}

/// Compute the split's new first-child raw size after an absolute
/// `[count]` lines/columns resize, given that split's *current* first-child
/// raw size (see [`subtree_raw_extent`]) and whether the active window is
/// the first or second child. Stays entirely in integer-valued raw
/// space — see `resize_window_split`'s doc for why converting through a
/// continuous ratio delta instead reintroduces a rounding tie.
fn resize_new_first_raw(first_raw: f64, is_first: bool, increase: bool, count: usize) -> f64 {
    let signed_count = if increase {
        count as f64
    } else {
        -(count as f64)
    };
    // Active window is the first child → growing it grows `first_raw`
    // directly; the second child → growing it *shrinks* `first_raw` (the
    // axis size is fixed, so the second child eats into the first's share).
    if is_first {
        first_raw + signed_count
    } else {
        first_raw - signed_count
    }
}

/// Convert an absolute `[count]` lines/columns resize into the ratio delta
/// to apply to a split, given that split's current total `axis_size` (see
/// [`subtree_raw_extent`]) and whether the active window is the split's
/// first child — Neovim moves the window *boundary* by `[count]`
/// screen lines/columns, not by some fraction of the split. Used only by
/// the editor-group fallback in `resize_window_split`, whose `axis_size` is
/// itself already approximate — see that function's doc.
fn resize_delta_ratio(is_first: bool, increase: bool, count: usize, axis_size: f64) -> f64 {
    if count == 0 || axis_size <= 0.0 {
        return 0.0;
    }
    let magnitude = count as f64 / axis_size;
    let signed = if increase { magnitude } else { -magnitude };
    // Active window is the first child → increasing its share makes it
    // bigger; the second child → the opposite.
    if is_first {
        signed
    } else {
        -signed
    }
}

/// Neovim's `'winminheight'`/`'winminwidth'` floor — the smallest raw axis
/// size (see [`raw_axis_extent`]) a window may be shrunk to — used by
/// `Engine::maximize_window_split` to shrink the *other* window down
/// to its real floor instead of applying a fixed 0.9/0.1 ratio. Neither
/// setting is wired up as a real `Settings` field yet (both are
/// `NotImplemented` in `tests/nvim_conformance.rs`'s settings table), so this
/// hardcodes their shared Neovim default of 1 (one content row for height,
/// one column for width) rather than reading a field that doesn't exist —
/// once those settings land, this should read them instead.
fn min_raw_extent(direction: SplitDirection) -> f64 {
    match direction {
        // 1 content row, plus the 1-row status-line chrome `raw_axis_extent`
        // always adds back for Horizontal splits.
        SplitDirection::Horizontal => 2.0,
        // 1 column; Vertical splits have no per-window chrome column here,
        // so it round-trips as-is.
        SplitDirection::Vertical => 1.0,
    }
}

impl Engine {
    /// How long the tab switcher stays open with no cycling keystroke
    /// before an idle tick (`Engine::tick_tab_switcher_timeout`) ends the
    /// cycle and closes it — named so every call site and test reads the
    /// same duration instead of a bare literal.
    pub const TAB_SWITCHER_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1000);

    // =======================================================================
    // Window operations
    // =======================================================================

    /// Create a new window ID.
    pub(crate) fn new_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_window_id);
        self.next_window_id += 1;
        id
    }

    /// Create a new tab ID.
    pub(crate) fn new_tab_id(&mut self) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        id
    }

    /// Split the active window in the given direction.
    pub fn split_window(&mut self, direction: SplitDirection, file_path: Option<&Path>) {
        // Respect splitbelow / splitright. new_first=true means the new
        // window goes first (top / left).
        let new_first = match direction {
            SplitDirection::Horizontal => !self.settings.splitbelow,
            SplitDirection::Vertical => !self.settings.splitright,
        };
        self.split_window_with_new_first(direction, file_path, new_first);
    }

    /// Split the active window with an explicit `new_first` placement,
    /// ignoring splitbelow/splitright. Used by UI actions like
    /// "Open to the Side" whose label commits to a specific side
    /// regardless of the user's vim defaults.
    pub fn split_window_with_new_first(
        &mut self,
        direction: SplitDirection,
        file_path: Option<&Path>,
        new_first: bool,
    ) {
        // Opening a file into a split focuses the new window, so end any
        // open Insert session on the window being left first — the same
        // cleanup `Esc` performs — before it stops being active. A
        // file-less split (duplicating the current buffer) keeps editing
        // the same buffer, so it's left alone.
        if file_path.is_some() {
            self.escape_to_normal();
        }
        let current_buffer_id = self.active_buffer_id();

        let new_buffer_id = if let Some(path) = file_path {
            match self.buffer_manager.open_file(path) {
                Ok(id) => {
                    self.buffer_manager
                        .apply_language_map(id, &self.settings.language_map);
                    id
                }
                Err(e) => {
                    self.message = format!("Error: {}", e);
                    return;
                }
            }
        } else {
            current_buffer_id
        };

        // Opening a file into a split is jump-worthy in Neovim regardless
        // of line -- record the pre-switch position while `self`
        // still points at the window being left. Skip when leaving a
        // still-pristine scratch buffer, which real Neovim doesn't record
        // either (`is_pristine_scratch_buffer`'s doc comment), and skip
        // when the "new" buffer is actually the same one already open
        // (e.g. `:split <currently-open-path>`, which `buffer_manager`
        // dedups by canonical path) -- a same-file reload is not "another
        // file" in Neovim either (see `open_file_with_mode_impl`).
        if file_path.is_some()
            && new_buffer_id != current_buffer_id
            && !self.is_pristine_scratch_buffer(current_buffer_id)
        {
            self.push_jump_location();
        }

        self.split_active_window_for_buffer(new_buffer_id, direction, new_first);

        if file_path.is_some() {
            self.message = String::new();
            self.lsp_did_open(new_buffer_id);
        }
    }

    /// Split the active window, inserting a fresh [`Window`] for
    /// `buffer_id` as `direction`'s sibling (`new_first` picks which side)
    /// of the window being left. Shared by `split_window_with_new_first`
    /// (file/current-buffer splits, `<C-w>s`/`<C-w>v`/`:split`) and
    /// `Engine::open_plugin_ui_split` (`vimcode.ui.open(tree, {placement =
    /// "split"})`) — both need the same "new window, `split_at`, give both
    /// siblings an accurate initial viewport size" dance (see the inline
    /// comment below for why the sizing matters); only how `buffer_id`
    /// itself was produced differs between the two callers.
    pub(crate) fn split_active_window_for_buffer(
        &mut self,
        buffer_id: BufferId,
        direction: SplitDirection,
        new_first: bool,
    ) {
        let current_window_id = self.active_window_id();
        let new_window_id = self.new_window_id();
        let mut new_window = Window::new(new_window_id, buffer_id);

        if buffer_id == self.active_buffer_id() {
            new_window.view = self.active_window().view.clone();
        }

        self.windows.insert(new_window_id, new_window);

        let tab = self.active_tab_mut();
        tab.layout
            .split_at(current_window_id, direction, new_window_id, new_first);
        tab.focus_window(new_window_id);

        // `WindowLayout::split_at` always starts a fresh split at an
        // exact 0.5 ratio; give both new sibling windows an immediately
        // accurate viewport size for the split axis (round-tripped through
        // `raw_axis_extent`/`set_raw_axis_extent`, mirroring the rounding
        // `calculate_rects` — via quadraui's `SplitTree` — uses) rather than
        // leaving both holding the old, undivided size until the next
        // repaint's `set_viewport_for_window` sync corrects it.
        // `resize_window_split` needs an accurate *current* size the moment
        // a resize follows a split in the same breath (e.g.
        // `<C-w>s5<C-w>-`), and nothing else refreshes it in between.
        let total_raw = self
            .windows
            .get(&current_window_id)
            .map(|w| raw_axis_extent(&w.view, direction))
            .unwrap_or(0.0);
        if total_raw > 0.0 {
            // A fresh `Vertical` split reserves one screen column for
            // the divider bar itself, matching `WindowLayout::layout_snapped`
            // (a fresh 80-column `<C-w>v` gives `40`/`39`, not `40`/`40`) —
            // `content_total` is what the 0.5 split actually divides.
            // `Horizontal` reserves nothing (each window's own status line
            // already supplies the visual separation), so it round-trips
            // unchanged.
            let content_total = match direction {
                SplitDirection::Vertical => (total_raw - 1.0).max(0.0),
                SplitDirection::Horizontal => total_raw,
            };
            let first_raw = (content_total * 0.5).round();
            let second_raw = (content_total - first_raw).max(0.0);
            let (new_raw, old_raw) = if new_first {
                (first_raw, second_raw)
            } else {
                (second_raw, first_raw)
            };
            if let Some(w) = self.windows.get_mut(&current_window_id) {
                set_raw_axis_extent(&mut w.view, direction, old_raw);
            }
            if let Some(w) = self.windows.get_mut(&new_window_id) {
                set_raw_axis_extent(&mut w.view, direction, new_raw);
            }
        }
    }

    /// Close the active window. Returns true if the window was closed.
    pub fn close_window(&mut self) -> bool {
        let is_single_tab = self.active_group().tabs.len() == 1;
        let is_single_window = self.active_tab().layout.is_single_window();

        // Can't close the last window in the last tab of the last group
        if is_single_window && is_single_tab && self.group_layout.is_single_group() {
            self.message = "Cannot close last window".to_string();
            return false;
        }

        let window_id = self.active_tab().active_window;

        // If this is the last window in the tab, close the tab
        if is_single_window {
            return self.close_tab();
        }

        // Closing either pane of a diff pair ends the diff; the partner stays
        // open as an ordinary window.
        if let Some((a, b)) = self.diff_window_pair {
            if a == window_id || b == window_id {
                self.cmd_diffoff();
                self.message.clear();
            }
        }

        // Remove window from layout
        let tab = self.active_tab_mut();
        if let Some(new_layout) = tab.layout.remove(window_id) {
            tab.layout = new_layout;
            // Set new active window
            if let Some(new_active) = tab.layout.window_ids().first().copied() {
                tab.focus_window(new_active);
            }
        }

        // Remove window from windows map and any scroll-bind pairs that referenced it.
        let closed_buf_id = self.windows.get(&window_id).map(|w| w.buffer_id);
        self.windows.remove(&window_id);
        // Keep `QuickfixList::open`/`has_focus` honest if `window_id`
        // was itself a quickfix/location-list panel window closed via this
        // generic path (e.g. `CTRL-W q`) rather than `qf_close`.
        self.forget_closed_panel_window(window_id);
        // CTRL-W window-close drops the window's location list — it
        // has no meaning once the window it was scoped to is gone.
        self.location_lists.remove(&window_id);
        self.prune_jump_list_windows(&[window_id]);
        self.scroll_bind_pairs
            .retain(|&(a, b)| a != window_id && b != window_id);
        // Closing an ordinary (non-diff) window can orphan a scratch
        // buffer — e.g. the command-line window (`q:`/`q/`/`q?`) — with no
        // other window left referencing it. `close_tab()` evicts unreferenced
        // buffers via `remove_tab_raw`, but this generic single-window-removal
        // path had no equivalent sweep, so such scratch buffers leaked into
        // `buffer_manager` forever (visible in `:ls`, cycled by `:bn`/`:bp`).
        // Mirror the diff-window-pair cleanup below: delete the buffer only
        // if it's an unlisted scratch buffer and no window still uses it.
        if let Some(buf_id) = closed_buf_id {
            let still_used = self.windows.values().any(|w| w.buffer_id == buf_id);
            if !still_used {
                if let Some(state) = self.buffer_manager.get(buf_id) {
                    if state.scratch_name.is_some() {
                        let _ = self.buffer_manager.delete(buf_id, true);
                    }
                }
            }
        }
        // Ensure the active window is still valid after removal.
        self.repair_active_window();
        true
    }

    // ─── Quickfix/location-list panel windows ─────────────────────────────
    //
    // `qf_open`/`qf_window` (`src/core/engine/picker.rs`) call these to make
    // the quickfix/location-list panel a real `WindowLayout` leaf instead of
    // the sidebar/terminal-style overlay it used to be — so `winnr("$")`
    // grows and `CTRL-W` navigation reaches it, matching Neovim. Mechanics
    // live here, alongside `close_window`/`split_window_with_new_first`;
    // `QuickfixList`-level bookkeeping (`open`/`has_focus`/`items`) stays in
    // `picker.rs`.

    /// Open (or reuse) the real split window that shows a quickfix/
    /// location-list panel's content. `target` is `qf_get`'s own `win` shape
    /// (`None` = global quickfix, `Some(owner)` = window `owner`'s location
    /// list); `lines` is the panel's current formatted content. Returns the
    /// window's id.
    ///
    /// If `target` already has a real window *in the active tab*, this just
    /// refreshes its buffer text and returns the existing id — `:copen`
    /// twice in a row must not open a second window. ("In the active tab"
    /// because `qf_panel_windows` is a single engine-wide map with no
    /// per-tab awareness — a known, deliberately out-of-scope simplification
    /// for re-running `:copen` from a *different* tab than the one the panel
    /// was opened in opens a second, independently-tracked window rather than
    /// reusing the first.)
    pub(crate) fn qf_ensure_panel_window(
        &mut self,
        target: Option<WindowId>,
        lines: &[String],
        scratch_name: &'static str,
    ) -> WindowId {
        if let Some(&win_id) = self.qf_panel_windows.get(&target) {
            if self.active_tab().layout.window_ids().contains(&win_id) {
                self.qf_refresh_panel_window(win_id, lines);
                return win_id;
            }
            // Stale (closed through some other path, or lives in a
            // different tab — see this method's doc) — recreate below.
            self.qf_panel_windows.remove(&target);
        }

        let buf_id = self.buffer_manager.create();
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&lines.join("\n")).into();
            state.dirty = false;
            state.scratch_name = Some(scratch_name.to_string());
        }
        let win_id = self.new_window_id();
        self.windows.insert(win_id, Window::new(win_id, buf_id));

        // Real Vim's default quickfix/location-list window height (`:h
        // copen`), confirmed against a live oracle.
        const QF_DEFAULT_ROWS: f64 = 10.0;

        match target {
            None => {
                // The global quickfix window spans the *entire* tabpage,
                // full width, at the bottom (`:h copen`) — confirmed against
                // a live oracle: `:vsplit` then `:copen` still puts the
                // quickfix window across the full width beneath both vsplit
                // panes, not nested inside whichever was active. `wrap_full`
                // (not `split_at`) is what gives it that shape.
                let total_raw = self
                    .windows
                    .get(&self.active_window_id())
                    .map(|w| raw_axis_extent(&w.view, SplitDirection::Horizontal))
                    .unwrap_or(0.0);
                let ratio = if total_raw > QF_DEFAULT_ROWS {
                    (total_raw - QF_DEFAULT_ROWS) / total_raw
                } else {
                    0.5
                };
                let tab = self.active_tab_mut();
                tab.layout
                    .wrap_full(SplitDirection::Horizontal, win_id, false, ratio);
                tab.focus_window(win_id);
            }
            Some(owner) => {
                // A location-list window is scoped to its owner window's
                // own subtree — an ordinary split, same shape as the
                // command-line window — not a full-tab wrap.
                // Confirmed against a live oracle.
                let total_raw = self
                    .windows
                    .get(&owner)
                    .map(|w| raw_axis_extent(&w.view, SplitDirection::Horizontal))
                    .unwrap_or(0.0);
                let tab = self.active_tab_mut();
                tab.layout
                    .split_at(owner, SplitDirection::Horizontal, win_id, false);
                tab.focus_window(win_id);
                if total_raw > 1.0 {
                    let qf_raw = QF_DEFAULT_ROWS.min(total_raw - 1.0).max(1.0);
                    let owner_raw = (total_raw - qf_raw).max(1.0);
                    if let Some(w) = self.windows.get_mut(&owner) {
                        set_raw_axis_extent(&mut w.view, SplitDirection::Horizontal, owner_raw);
                    }
                    if let Some(w) = self.windows.get_mut(&win_id) {
                        set_raw_axis_extent(&mut w.view, SplitDirection::Horizontal, qf_raw);
                    }
                }
            }
        }

        self.qf_panel_windows.insert(target, win_id);
        win_id
    }

    /// Overwrite an already-open panel window's buffer text — called
    /// whenever the underlying `QuickfixList`'s items change while its
    /// window is open (`:grep` re-run, `:colder`/`:cnewer`, ...), so the
    /// window stays live the way Neovim's own quickfix buffer does.
    pub(crate) fn qf_refresh_panel_window(&mut self, win_id: WindowId, lines: &[String]) {
        let Some(window) = self.windows.get(&win_id) else {
            return;
        };
        let buf_id = window.buffer_id;
        if let Some(state) = self.buffer_manager.get_mut(buf_id) {
            state.buffer.content = ropey::Rope::from_str(&lines.join("\n")).into();
            state.dirty = false;
        }
    }

    /// Move a panel window's own cursor to line `selected` (clamped to the
    /// buffer's line count) — keeps the window's visible cursor row in sync
    /// with `QuickfixList::selected` the way a real Neovim quickfix window's
    /// cursor always sits on the current entry.
    pub(crate) fn qf_set_panel_cursor(&mut self, win_id: WindowId, selected: usize) {
        let Some(window) = self.windows.get(&win_id) else {
            return;
        };
        let buf_id = window.buffer_id;
        let len_lines = self
            .buffer_manager
            .get(buf_id)
            .map(|s| s.buffer.content.len_lines())
            .unwrap_or(1);
        let line = selected.min(len_lines.saturating_sub(1));
        if let Some(w) = self.windows.get_mut(&win_id) {
            w.view.cursor.line = line;
            w.view.cursor.col = 0;
        }
    }

    /// Close the real split window for `target` (see
    /// [`Self::qf_ensure_panel_window`]), restoring focus to whichever
    /// window was active *before* the panel was opened (`Tab::prev_window`)
    /// when the panel window was itself the active one — confirmed against a
    /// live oracle: `:cclose` returns to the window that was current
    /// before `:copen`, not simply "the first window in the layout" the way
    /// the generic `close_window`'s fallback does. A no-op if `target` has
    /// no real window (the common case — most `:cclose`/`:lclose` calls
    /// target an already-closed or never-opened panel).
    ///
    /// `target`'s panel window can be a different *tab* than
    /// whichever one is currently active — e.g. `:copen` in tab 1
    /// (auto-focusing the panel there), `:tabnew` to tab 2, then `:cclose`
    /// from tab 2. `qf_panel_windows` has no per-tab scoping, so this must
    /// look up the (group, tab) that actually contains `win_id` via
    /// `find_window_tab` and mutate *that* tab's layout/`active_window` —
    /// never blindly `self.active_tab_mut()`, which would silently no-op
    /// against the wrong tab's layout and leave the owning tab's
    /// `active_window` dangling (a later panic in `Engine::active_window`
    /// once that tab becomes active again).
    pub(crate) fn qf_close_panel_window(&mut self, target: Option<WindowId>) {
        let Some(win_id) = self.qf_panel_windows.remove(&target) else {
            return;
        };
        if !self.windows.contains_key(&win_id) {
            return;
        }
        let Some((group_id, tab_idx)) = self.find_window_tab(win_id) else {
            // Not in any tab's layout (shouldn't happen for a live panel
            // window, but stay defensive rather than mutate the wrong tab).
            self.windows.remove(&win_id);
            self.location_lists.remove(&win_id);
            self.prune_jump_list_windows(&[win_id]);
            self.scroll_bind_pairs
                .retain(|&(a, b)| a != win_id && b != win_id);
            return;
        };
        let tab_ref = &self.editor_groups[&group_id].tabs[tab_idx];
        let was_active = tab_ref.active_window == win_id;
        let prev = tab_ref.prev_window;
        {
            let tab = &mut self.editor_groups.get_mut(&group_id).unwrap().tabs[tab_idx];
            if let Some(new_layout) = tab.layout.remove(win_id) {
                tab.layout = new_layout;
            }
        }
        if was_active {
            let ids = self.editor_groups[&group_id].tabs[tab_idx]
                .layout
                .window_ids();
            let restore = prev
                .filter(|p| ids.contains(p))
                .or_else(|| ids.first().copied());
            if let Some(id) = restore {
                self.editor_groups.get_mut(&group_id).unwrap().tabs[tab_idx].focus_window(id);
            }
        }
        let buf_id = self.windows.get(&win_id).map(|w| w.buffer_id);
        self.windows.remove(&win_id);
        // `target`'s `qf_panel_windows` entry is already gone (removed
        // above) — no `forget_closed_panel_window` call needed here, unlike
        // the generic window-close paths, since the caller (`Engine::
        // qf_close`) sets `list.open`/`has_focus` itself right after this
        // returns.
        self.location_lists.remove(&win_id);
        self.prune_jump_list_windows(&[win_id]);
        self.scroll_bind_pairs
            .retain(|&(a, b)| a != win_id && b != win_id);
        if let Some(buf_id) = buf_id {
            let still_used = self.windows.values().any(|w| w.buffer_id == buf_id);
            if !still_used {
                let _ = self.buffer_manager.delete(buf_id, true);
            }
        }
        self.repair_window_in_tab(group_id, tab_idx);
    }

    /// Close all windows except the active one in the current tab.
    pub fn close_other_windows(&mut self) {
        let active_window_id = self.active_window_id();
        let tab = self.active_tab_mut();

        // Get all window IDs except active
        let windows_to_close: Vec<WindowId> = tab
            .layout
            .window_ids()
            .into_iter()
            .filter(|&id| id != active_window_id)
            .collect();

        // Reset layout to single window
        tab.layout = WindowLayout::leaf(active_window_id);

        // Removing either pane of a diff pair ends the diff, opening the
        // survivor's folds. A survivor outside the pair may be a split of a
        // diff pane that copied its unchanged-line folds, so it opens too.
        if let Some((a, b)) = self.diff_window_pair {
            if windows_to_close.contains(&a) || windows_to_close.contains(&b) {
                let hidden = self.diff_unchanged_hidden;
                self.cmd_diffoff();
                if hidden {
                    if let Some(w) = self.windows.get_mut(&active_window_id) {
                        w.view.open_all_folds();
                    }
                }
            }
        }

        // Remove closed windows and any scroll-bind pairs referencing them.
        self.prune_jump_list_windows(&windows_to_close);
        for id in windows_to_close {
            self.windows.remove(&id);
            self.forget_closed_panel_window(id);
            self.location_lists.remove(&id);
            self.scroll_bind_pairs.retain(|&(a, b)| a != id && b != id);
        }

        self.message = String::new();
    }

    /// Move focus to the next window in the current tab.
    pub fn focus_next_window(&mut self) {
        let old = self.active_window_id();
        self.active_tab_mut().cycle_next_window();
        self.fire_win_focus_change(old, self.active_window_id());
    }

    /// Move focus to the previous window in the current tab.
    pub fn focus_prev_window(&mut self) {
        let old = self.active_window_id();
        self.active_tab_mut().cycle_prev_window();
        self.fire_win_focus_change(old, self.active_window_id());
    }

    /// Move focus to a window in the given direction.
    /// Sets `window_nav_overflow` to `Some(false)` when trying to go left past
    /// the first window, or `Some(true)` when trying to go right past the last.
    pub fn focus_window_direction(&mut self, _direction: SplitDirection, forward: bool) {
        let win_ids = self.active_tab().window_ids();
        let current = self.active_tab().active_window;
        let at_boundary = if forward {
            win_ids.last() == Some(&current)
        } else {
            win_ids.first() == Some(&current)
        };

        if at_boundary {
            // Try to move to adjacent editor group
            let group_ids = self.group_layout.group_ids();
            let cur_idx = group_ids.iter().position(|&id| id == self.active_group);
            let adjacent = cur_idx.and_then(|idx| {
                if forward {
                    group_ids.get(idx + 1).copied()
                } else {
                    idx.checked_sub(1).map(|i| group_ids[i])
                }
            });
            if let Some(next_group) = adjacent {
                let old = self.active_window_id();
                self.prev_active_group = Some(self.active_group);
                self.active_group = next_group;
                self.tab_mru_touch();
                self.fire_win_focus_change(old, self.active_window_id());
            } else {
                // No adjacent group → signal overflow to TUI/GTK
                self.window_nav_overflow = Some(forward);
            }
        } else if forward {
            self.focus_next_window();
        } else {
            self.focus_prev_window();
        }
    }

    /// Switch `active_group` to whichever group owns `window_id`.
    ///
    /// Does **not** make `window_id` itself the active window within that
    /// group — a group's own `active_window` is a separate field (the intra-
    /// group vim-split pane, e.g. after `:vsplit`), untouched here. Most
    /// callers pair this with something that also sets `active_window` as a
    /// side effect (`set_cursor_for_window`, `Engine::mouse_click`); a caller
    /// that wants "become the active pane" with no other side effect (no
    /// cursor move, no scroll) wants [`Self::activate_window`] instead.
    pub(crate) fn focus_group_for_window(&mut self, window_id: WindowId) {
        for (&gid, group) in &self.editor_groups {
            for (ti, tab) in group.tabs.iter().enumerate() {
                if tab.window_ids().contains(&window_id) {
                    let changed = gid != self.active_group;
                    if changed {
                        self.prev_active_group = Some(self.active_group);
                    }
                    self.active_group = gid;
                    if let Some(g) = self.editor_groups.get_mut(&gid) {
                        g.active_tab = ti;
                    }
                    if changed {
                        self.tab_mru_touch();
                    }
                    return;
                }
            }
        }
    }

    /// Make `window_id` the active window — switches `active_group` first
    /// via [`Self::focus_group_for_window`] (a no-op if it's already
    /// active), then points that group's own `active_window` at it, without
    /// touching cursor or scroll position.
    ///
    /// The minimap's own thumb-drag press needs exactly this — a
    /// press on a background pane's strip must focus that pane like any
    /// other click, but a press *inside* the viewport-highlight band must
    /// not also jump/centre the view (that's `apply_minimap_click`'s job,
    /// reserved for a press on the bare track). Every existing "make this
    /// window active" call site bundles that with a cursor move
    /// (`set_cursor_for_window`) or a buffer click
    /// (`Engine::mouse_click`); this is the first that needs the activation
    /// alone.
    pub(crate) fn activate_window(&mut self, window_id: WindowId) {
        let old = self.active_window_id();
        self.focus_group_for_window(window_id);
        if self.windows.contains_key(&window_id) {
            self.active_tab_mut().focus_window(window_id);
        }
        self.fire_win_focus_change(old, self.active_window_id());
    }

    /// The window occupying the screen's top-left (`last == false`) or
    /// bottom-right (`last == true`) corner — the target of `CTRL-W t` /
    /// `CTRL-W b`.
    ///
    /// Vimcode's screen has *two* nested layout levels where Vim has
    /// one. The outer level is `group_layout` (VSCode-style editor groups);
    /// each group's active tab then owns its own `WindowLayout` of vim
    /// splits. "Corner window" therefore means: first/last group in
    /// `group_layout` order, then first/last window inside that group's
    /// active tab. Looking at only one level gets a no-op in the other
    /// level's common case — walking only `group_layout` never moves with a
    /// single group (a plain `<C-w>s` split), and walking only the active
    /// tab never leaves the current group when several groups exist.
    pub(crate) fn corner_window(&self, last: bool) -> Option<WindowId> {
        let group_ids = self.group_layout.group_ids();
        let gid = if last {
            *group_ids.last()?
        } else {
            *group_ids.first()?
        };
        let group = self.editor_groups.get(&gid)?;
        let tab = group.tabs.get(group.active_tab)?;
        let win_ids = tab.window_ids();
        if last {
            win_ids.last().copied()
        } else {
            win_ids.first().copied()
        }
    }

    /// Set cursor position for a specific window and make it active.
    /// Clamps line and col to valid buffer positions.
    pub fn set_cursor_for_window(&mut self, window_id: WindowId, line: usize, col: usize) {
        // Make the window active
        if self.windows.contains_key(&window_id) {
            let old = self.active_window_id();
            self.active_tab_mut().focus_window(window_id);
            self.fire_win_focus_change(old, self.active_window_id());

            // Get buffer and clamp line
            let buffer = self.buffer();
            let max_line = buffer.content.len_lines().saturating_sub(1);
            let clamped_line = line.min(max_line);

            // Get max col for this line (excludes newline).
            // In insert/replace mode the cursor can sit one past the last char
            // (between the last char and the newline), matching Vim behavior.
            let mut max_col = self.get_max_cursor_col(clamped_line);
            if matches!(self.mode, Mode::Insert | Mode::Replace) {
                let line_len = self.buffer().line_len_chars(clamped_line);
                let has_newline =
                    self.buffer().content.line(clamped_line).chars().last() == Some('\n');
                if has_newline && line_len > 1 {
                    max_col = line_len - 1; // one past last char, before newline
                } else if !has_newline {
                    max_col = line_len; // last line with no trailing newline
                }
            }
            let clamped_col = col.min(max_col);

            // Set cursor position
            let view = self.view_mut();
            view.cursor.line = clamped_line;
            view.cursor.col = clamped_col;
        }
    }

    // =======================================================================
    // Tab operations
    // =======================================================================

    /// Create a new tab with an optional file.
    pub fn new_tab(&mut self, file_path: Option<&Path>) {
        // Opening a file into a new tab moves the active buffer onto it —
        // end any open Insert session on the tab being left first, the
        // same cleanup `Esc` performs. A file-less new tab (a fresh scratch
        // buffer, e.g. `:tabnew` with no argument) isn't "opening a file"
        // and keeps carrying Insert across the switch, matching plain
        // window/tab focus changes elsewhere in the engine.
        if file_path.is_some() {
            self.escape_to_normal();
        }
        let current_buffer_id = self.active_buffer_id();
        let buffer_id = if let Some(path) = file_path {
            match self.buffer_manager.open_file(path) {
                Ok(id) => {
                    self.buffer_manager
                        .apply_language_map(id, &self.settings.language_map);
                    id
                }
                Err(e) => {
                    self.message = format!("Error: {}", e);
                    return;
                }
            }
        } else {
            self.buffer_manager.create()
        };

        // Opening a file into a new tab is jump-worthy in Neovim regardless
        // of line -- record the pre-switch position while `self`
        // still points at the tab/window being left. Skip when leaving a
        // still-pristine scratch buffer, which real Neovim doesn't record
        // either (`is_pristine_scratch_buffer`'s doc comment), and skip
        // when the "new" buffer is actually the same one already open
        // (e.g. `:tabnew <currently-open-path>`, which `buffer_manager`
        // dedups by canonical path) -- a same-file reload is not "another
        // file" in Neovim either (see `open_file_with_mode_impl`).
        if file_path.is_some()
            && buffer_id != current_buffer_id
            && !self.is_pristine_scratch_buffer(current_buffer_id)
        {
            self.push_jump_location();
        }

        let window_id = self.new_window_id();
        let window = Window::new(window_id, buffer_id);
        self.windows.insert(window_id, window);

        let tab_id = self.new_tab_id();
        let tab = Tab::new(tab_id, window_id);
        self.active_group_mut().tabs.push(tab);
        self.active_group_mut().active_tab = self.active_group().tabs.len() - 1;
        self.tab_mru_touch();
        self.ensure_active_tab_visible();

        if file_path.is_some() {
            self.message = String::new();
            self.lsp_did_open(buffer_id);
            self.swap_check_on_open(buffer_id);
        }
    }

    /// Remove tab `tab_idx` from `group_id`: tears down its windows, cleans
    /// up orphaned buffers, and strips it from nav history and the MRU
    /// stack. Does **not** decide or touch `active_tab` / global focus —
    /// callers own that policy. Returns the `TabId` that was removed.
    fn remove_tab_raw(&mut self, group_id: GroupId, tab_idx: usize) -> TabId {
        // Collect the buffer IDs of windows being closed so we can clean them
        // up from the buffer manager if nothing else references them.
        let window_ids: Vec<WindowId> = self.editor_groups[&group_id].tabs[tab_idx].window_ids();
        let closed_buffer_ids: Vec<BufferId> = window_ids
            .iter()
            .filter_map(|wid| self.windows.get(wid).map(|w| w.buffer_id))
            .collect();

        self.prune_jump_list_windows(&window_ids);

        // Remove all windows in this tab
        for window_id in &window_ids {
            self.windows.remove(window_id);
            self.forget_closed_panel_window(*window_id);
            self.location_lists.remove(window_id);
            self.scroll_bind_pairs
                .retain(|&(a, b)| a != *window_id && b != *window_id);
            if let Some((a, b)) = self.diff_window_pair {
                if a == *window_id || b == *window_id {
                    self.clear_diff_labels(a, b);
                    self.diff_window_pair = None;
                    self.diff_results.clear();
                    self.clear_all_diff_alignment();
                }
            }
        }

        let closed_tab_id = self.editor_groups[&group_id].tabs[tab_idx].id;
        self.editor_groups
            .get_mut(&group_id)
            .unwrap()
            .tabs
            .remove(tab_idx);

        // Remove the closed tab from nav history.
        self.tab_nav_history
            .retain(|&(g, t)| !(g == group_id && t == closed_tab_id));
        if self.tab_nav_index >= self.tab_nav_history.len() {
            self.tab_nav_index = self.tab_nav_history.len().saturating_sub(1);
        }

        // Remove the closed tab from MRU. No index fixup needed — entries
        // are keyed by TabId, so removing one tab never repoints another.
        self.tab_mru
            .retain(|&(g, t)| !(g == group_id && t == closed_tab_id));

        // Remove any buffers that are no longer referenced by any window.
        // This prevents orphaned dirty buffers from falsely triggering `:qa`
        // unsaved-changes prompts after the user discards a tab.
        let still_referenced: std::collections::HashSet<BufferId> =
            self.windows.values().map(|w| w.buffer_id).collect();
        for buf_id in closed_buffer_ids {
            if !still_referenced.contains(&buf_id) {
                // Delete swap file before removing the buffer.
                self.swap_delete_for_buffer(buf_id);
                self.swap_write_needed.remove(&buf_id);
                let _ = self.buffer_manager.delete(buf_id, true /* force */);
                // Clean up markdown preview link.
                self.md_preview_links.remove(&buf_id);
            }
        }

        closed_tab_id
    }

    /// Determine which tab should become active in `group_id` after closing
    /// `closed_tab_id`. Reads the MRU stack for the most recently used tab
    /// that still exists in the group (other than the one being closed) and
    /// returns `None` when the MRU has nothing usable, so the caller can
    /// fall back to positional adjacency.
    pub(crate) fn successor_tab_after_close(
        &self,
        group_id: GroupId,
        closed_tab_id: TabId,
    ) -> Option<TabId> {
        let group = self.editor_groups.get(&group_id)?;
        self.tab_mru.iter().find_map(|&(g, tid)| {
            (g == group_id && tid != closed_tab_id && group.tabs.iter().any(|t| t.id == tid))
                .then_some(tid)
        })
    }

    /// Remove `tab_idx` from `group_id` for a cross-group move (drag,
    /// `:tabm`-style move, or split-out), leaving `group_id`'s `active_tab`
    /// pointing at the right remaining tab.
    ///
    /// Mirrors `close_tab`'s successor policy: if the removed tab was the
    /// group's active one, the group falls back to its most-recently-used
    /// remaining tab (`successor_tab_after_close`), or positional adjacency
    /// if the MRU has nothing usable. If the removed tab was **not** active,
    /// the active index is shifted left by one when the removed tab sat to
    /// its left, and left untouched otherwise — so the group keeps showing
    /// the same tab regardless of where the removed one sat.
    ///
    /// Does not touch `tab_mru` / `tab_nav_history` — the moved tab keeps
    /// its entries there, which callers rekey to the destination group via
    /// `rekey_tab_group` once the tab lands. Panics if `tab_idx` is out of
    /// bounds or `group_id` doesn't exist; callers must check first.
    fn remove_tab_for_move(&mut self, group_id: GroupId, tab_idx: usize) -> Tab {
        let group = self
            .editor_groups
            .get(&group_id)
            .expect("remove_tab_for_move: group must exist");
        let was_active = tab_idx == group.active_tab;
        let removed_tab_id = group.tabs[tab_idx].id;
        let successor = was_active
            .then(|| self.successor_tab_after_close(group_id, removed_tab_id))
            .flatten();

        let g = self
            .editor_groups
            .get_mut(&group_id)
            .expect("remove_tab_for_move: group must exist");
        let tab = g.tabs.remove(tab_idx);
        let tabs_len = g.tabs.len();
        if was_active {
            let new_idx = successor
                .and_then(|tid| g.tabs.iter().position(|t| t.id == tid))
                .unwrap_or_else(|| tab_idx.min(tabs_len.saturating_sub(1)));
            g.active_tab = new_idx;
        } else if tab_idx < g.active_tab {
            g.active_tab -= 1;
        }
        tab
    }

    /// Rewrite every `tab_mru` / `tab_nav_history` entry for `tab_id` that
    /// still names `old_group` so it names `new_group` instead. Called after
    /// a cross-group tab move so the tab keeps its place in the recent-tabs
    /// list and in back/forward history under its new group, instead of the
    /// entry silently going stale.
    fn rekey_tab_group(&mut self, tab_id: TabId, old_group: GroupId, new_group: GroupId) {
        for entry in self.tab_mru.iter_mut() {
            if *entry == (old_group, tab_id) {
                *entry = (new_group, tab_id);
            }
        }
        for entry in self.tab_nav_history.iter_mut() {
            if *entry == (old_group, tab_id) {
                *entry = (new_group, tab_id);
            }
        }
    }

    /// Close the current tab. Returns true if closed.
    pub fn close_tab(&mut self) -> bool {
        if self.active_group().tabs.len() <= 1 {
            // If there is a second group, close this group instead of erroring.
            if !self.group_layout.is_single_group() {
                self.close_editor_group();
                return true;
            }
            self.message = "Cannot close last tab".to_string();
            return false;
        }

        let group_id = self.active_group;
        let active_tab_idx = self.active_group().active_tab;
        let closed_tab_id = self.active_group().tabs[active_tab_idx].id;

        // Decide the successor before mutating the tab list: MRU-first,
        // falling back to whatever adjacency shifts into the closed slot.
        let successor = self.successor_tab_after_close(group_id, closed_tab_id);

        self.remove_tab_raw(group_id, active_tab_idx);

        let tabs_len = self.active_group().tabs.len();
        let new_idx = successor
            .and_then(|tid| self.active_group().tabs.iter().position(|t| t.id == tid))
            .unwrap_or_else(|| active_tab_idx.min(tabs_len.saturating_sub(1)));
        self.active_group_mut().active_tab = new_idx;

        self.tab_mru_touch();
        // Ensure the new active tab's window state is consistent.
        self.repair_active_window();
        self.ensure_active_tab_visible();

        true
    }

    /// Close a specific tab by group and index. Used for right-click "Close"
    /// on a tab bar entry.
    ///
    /// Closing a tab that is **not** the group's active tab never changes
    /// `active_tab` or steals global focus — it just removes the tab
    /// in place. Closing a group's own active tab picks a successor the same
    /// way `close_tab` does, but only moves global focus to `group_id` when
    /// that group was already focused.
    pub fn close_tab_at(&mut self, group_id: GroupId, tab_idx: usize) -> bool {
        let Some(group) = self.editor_groups.get(&group_id) else {
            return false;
        };
        if tab_idx >= group.tabs.len() {
            return false;
        }

        if tab_idx == group.active_tab {
            if group_id == self.active_group {
                return self.close_tab();
            }
            return self.close_active_tab_of_background_group(group_id);
        }

        // Closing a background tab: remove it in place. Active tab index,
        // MRU order, and global focus are all left untouched aside from the
        // index shift needed to keep `active_tab` pointing at the same tab.
        self.remove_tab_raw(group_id, tab_idx);
        if let Some(g) = self.editor_groups.get_mut(&group_id) {
            if tab_idx < g.active_tab {
                g.active_tab -= 1;
            }
        }
        if group_id == self.active_group {
            self.ensure_active_tab_visible();
        }
        true
    }

    /// Close the active tab of a group that is not the globally focused
    /// group, without moving focus there. Mirrors `close_tab`'s successor
    /// policy and last-tab-in-group handling, scoped to `group_id`.
    fn close_active_tab_of_background_group(&mut self, group_id: GroupId) -> bool {
        let Some(group) = self.editor_groups.get(&group_id) else {
            return false;
        };
        let active_tab_idx = group.active_tab;

        if group.tabs.len() <= 1 {
            if self.group_layout.is_single_group() {
                return false;
            }
            // Remove the whole (unfocused) group; global focus is untouched.
            if let Some(g) = self.editor_groups.get(&group_id) {
                let window_ids: Vec<WindowId> =
                    g.tabs.iter().flat_map(|t| t.window_ids()).collect();
                self.prune_jump_list_windows(&window_ids);
                for wid in window_ids {
                    self.windows.remove(&wid);
                    self.forget_closed_panel_window(wid);
                }
            }
            self.editor_groups.remove(&group_id);
            self.group_layout.remove(group_id);
            self.tab_mru.retain(|&(g, _)| g != group_id);
            self.tab_nav_history.retain(|&(g, _)| g != group_id);
            if self.tab_nav_index >= self.tab_nav_history.len() {
                self.tab_nav_index = self.tab_nav_history.len().saturating_sub(1);
            }
            return true;
        }

        let closed_tab_id = group.tabs[active_tab_idx].id;
        let successor = self.successor_tab_after_close(group_id, closed_tab_id);

        self.remove_tab_raw(group_id, active_tab_idx);

        let tabs_len = self.editor_groups[&group_id].tabs.len();
        let new_idx = successor
            .and_then(|tid| {
                self.editor_groups[&group_id]
                    .tabs
                    .iter()
                    .position(|t| t.id == tid)
            })
            .unwrap_or_else(|| active_tab_idx.min(tabs_len.saturating_sub(1)));
        self.editor_groups.get_mut(&group_id).unwrap().active_tab = new_idx;
        true
    }

    /// Close all tabs in the current group except the active one.
    pub fn close_other_tabs(&mut self) {
        let active_tab_idx = self.active_group().active_tab;
        let tabs_len = self.active_group().tabs.len();
        if tabs_len <= 1 {
            return;
        }
        // Close tabs from highest index to lowest, skipping active.
        for i in (0..tabs_len).rev() {
            if i == active_tab_idx {
                continue;
            }
            // Set active to the tab we want to close, then close it.
            self.active_group_mut().active_tab = i;
            self.close_tab();
            // After closing, the active_tab might have shifted.
        }
        // Ensure the originally active tab (now the only one) is selected.
        // Each `close_tab()` call already ran the MRU-successor logic for
        // the *intermediate* tabs this loop temporarily made active — those
        // entries get overwritten below. The final `tab_mru_touch()` call MUST
        // stay after this `active_tab = 0` assignment; reordering them would
        // leave the front of the MRU stack pointing at a tab this function
        // never intended to keep active.
        self.active_group_mut().active_tab = 0;
        self.tab_mru_touch();
        self.repair_active_window();
    }

    /// Close all tabs to the right of the active tab.
    pub fn close_tabs_to_right(&mut self) {
        let active_tab_idx = self.active_group().active_tab;
        let tabs_len = self.active_group().tabs.len();
        if active_tab_idx >= tabs_len - 1 {
            return;
        }
        // Close from rightmost inward.
        for i in (active_tab_idx + 1..tabs_len).rev() {
            self.active_group_mut().active_tab = i;
            self.close_tab();
        }
        // As in `close_other_tabs`: this `tab_mru_touch()` must stay after
        // pinning `active_tab` back to the original tab, so it overwrites
        // whatever transient MRU entries the loop's intermediate closes
        // wrote for tabs that were never meant to end up active.
        self.active_group_mut().active_tab = active_tab_idx;
        self.tab_mru_touch();
        self.repair_active_window();
    }

    /// Close all tabs to the left of the active tab.
    pub fn close_tabs_to_left(&mut self) {
        let active_tab_idx = self.active_group().active_tab;
        if active_tab_idx == 0 {
            return;
        }
        // Close from index 0 up to (not including) active.
        // Each close at index 0 shifts everything left.
        for _ in 0..active_tab_idx {
            self.active_group_mut().active_tab = 0;
            self.close_tab();
        }
        // See `close_other_tabs`: pin-then-touch ordering is load-bearing.
        self.active_group_mut().active_tab = 0;
        self.tab_mru_touch();
        self.repair_active_window();
    }

    /// Close all non-dirty tabs except the active one.
    pub fn close_saved_tabs(&mut self) {
        let active_tab_idx = self.active_group().active_tab;
        let tabs_len = self.active_group().tabs.len();
        if tabs_len <= 1 {
            return;
        }
        // Collect indices of non-dirty, non-active tabs.
        let mut to_close = Vec::new();
        for i in 0..tabs_len {
            if i == active_tab_idx {
                continue;
            }
            // Check if the tab's primary buffer is dirty.
            let tab = &self.active_group().tabs[i];
            let wid = tab.active_window;
            if let Some(w) = self.windows.get(&wid) {
                if let Some(bs) = self.buffer_manager.get(w.buffer_id) {
                    if bs.dirty {
                        continue;
                    }
                }
            }
            to_close.push(i);
        }
        // Close from highest index to lowest.
        for i in to_close.into_iter().rev() {
            self.active_group_mut().active_tab = i;
            self.close_tab();
        }
        // Recalculate the active tab (original one shifted down by removed tabs below it).
        // See `close_other_tabs`: this `tab_mru_touch()` must stay after the
        // active-tab recalculation above, so it overwrites the transient MRU
        // entries the loop's intermediate closes wrote along the way.
        let remaining = self.active_group().tabs.len();
        if self.active_group().active_tab >= remaining {
            self.active_group_mut().active_tab = remaining.saturating_sub(1);
        }
        self.tab_mru_touch();
        self.repair_active_window();
    }

    /// Get the file path of a tab's primary window buffer.
    pub fn tab_file_path(&self, group_id: GroupId, tab_idx: usize) -> Option<PathBuf> {
        let group = self.editor_groups.get(&group_id)?;
        let tab = group.tabs.get(tab_idx)?;
        let wid = tab.active_window;
        let w = self.windows.get(&wid)?;
        let bs = self.buffer_manager.get(w.buffer_id)?;
        bs.file_path.clone()
    }

    /// Resolve the "open_terminal"/"find_in_folder" target directory for
    /// an explorer row: `target` itself when it is already a directory,
    /// its parent otherwise (falling back to `self.cwd` for a target with
    /// no parent). Shared by
    /// [`crate::render::apply_explorer_context_action`] (the context
    /// menu's click/confirm path) and `Self::dispatch_explorer_menu_shortcut`
    /// (`core/engine/explorer_ops.rs`, the keyboard path), so a folder
    /// scope computed one way can't diverge from the other.
    pub fn explorer_action_dir(&self, target: &Path, is_dir: bool) -> PathBuf {
        if is_dir {
            target.to_path_buf()
        } else {
            target.parent().unwrap_or(&self.cwd).to_path_buf()
        }
    }

    /// Open the system file manager at the given path's parent directory,
    /// with it selected. Queues a [`PendingPlatformAction::Reveal`] for the
    /// runner to carry out through `PlatformServices::reveal_in_file_manager`
    /// — see `Engine::pending_platform_actions`'s doc for why this
    /// can't shell out directly from here. That method takes the target
    /// path itself (not its parent) and resolves the parent-and-select
    /// itself on every platform that supports it.
    pub fn reveal_in_file_manager(&mut self, path: &Path) {
        self.pending_platform_actions
            .push(PendingPlatformAction::Reveal(path.to_path_buf()));
    }

    /// Open a path with the platform's default handler for it (the
    /// associated application for a file, the default file manager for a
    /// directory). Queues a [`PendingPlatformAction::OpenPath`] — see
    /// `reveal_in_file_manager`'s doc for why this can't shell out directly.
    pub fn open_path(&mut self, path: &Path) {
        self.pending_platform_actions
            .push(PendingPlatformAction::OpenPath(path.to_path_buf()));
    }

    /// Send a desktop notification via `PlatformServices::send_notification`.
    /// Queues a [`PendingPlatformAction::Notify`] — see
    /// `reveal_in_file_manager`'s doc for why this can't shell out directly.
    /// `urgent` maps to `quadraui::Notification::urgent`, a hint backends may
    /// use to request the notification stay visible or interrupt do-not-
    /// disturb.
    pub fn send_notification(&mut self, title: String, body: String, urgent: bool) {
        self.pending_platform_actions
            .push(PendingPlatformAction::Notify {
                title,
                body,
                urgent,
            });
    }

    /// Return the path relative to cwd.
    pub fn copy_relative_path(&self, path: &Path) -> String {
        let clean_path = crate::core::paths::strip_unc_prefix(path);
        let clean_cwd = crate::core::paths::strip_unc_prefix(&self.cwd);
        clean_path
            .strip_prefix(clean_cwd.as_ref())
            .unwrap_or(&clean_path)
            .to_string_lossy()
            .into_owned()
    }

    /// Copy `path` (or, when `relative`, [`Self::copy_relative_path`]'s
    /// form of it) to the system clipboard and confirm via `self.message`
    /// — the shared body behind every "Copy Path"/"Copy Relative Path"
    /// entry point (a clicked/confirmed context-menu row, and the
    /// explorer's own `Ctrl+Alt+C`/`Ctrl+Shift+Alt+C` keyboard shortcuts),
    /// so all of them report the copy identically.
    pub fn explorer_copy_path(&mut self, path: &Path, relative: bool) {
        let text = if relative {
            self.copy_relative_path(path)
        } else {
            path.to_string_lossy().into_owned()
        };
        if let Some(ref cb) = self.clipboard_write {
            let _ = cb(&text);
        }
        self.message = format!("Copied: {text}");
    }

    // ── Context menu methods ─────────────────────────────────────────────────

    /// Open a context menu for a tab.
    pub fn open_tab_context_menu(&mut self, group_id: GroupId, tab_idx: usize, x: u16, y: u16) {
        let group = match self.editor_groups.get(&group_id) {
            Some(g) => g,
            None => return,
        };
        let tabs_len = group.tabs.len();
        if tab_idx >= tabs_len {
            return;
        }

        let has_file = self.tab_file_path(group_id, tab_idx).is_some();

        let items = vec![
            ContextMenuItem {
                label: "Close".into(),
                action: "close".into(),
                shortcut: "Ctrl+W".into(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Close Others".into(),
                action: "close_others".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: tabs_len > 1,
            },
            ContextMenuItem {
                label: "Close to the Right".into(),
                action: "close_right".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: tab_idx < tabs_len - 1,
            },
            ContextMenuItem {
                label: "Close Saved".into(),
                action: "close_saved".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: true,
            },
            ContextMenuItem {
                label: "Copy Path".into(),
                action: "copy_path".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: has_file,
            },
            ContextMenuItem {
                label: "Copy Relative Path".into(),
                action: "copy_relative_path".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: has_file,
            },
            ContextMenuItem {
                label: "Reveal in File Explorer".into(),
                action: "reveal".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: has_file,
            },
            ContextMenuItem {
                label: "Split Right".into(),
                action: "split_right".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Split Down".into(),
                action: "split_down".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: true,
            },
            ContextMenuItem {
                label: "Split Right to New Group".into(),
                action: "group_split_right".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Split Down to New Group".into(),
                action: "group_split_down".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
        ];

        // Select the first enabled item.
        let selected = items.iter().position(|i| i.enabled).unwrap_or(0);

        self.context_menu = Some(ContextMenuState {
            target: ContextMenuTarget::Tab { group_id, tab_idx },
            items,
            selected,
            screen_x: x,
            screen_y: y,
            trigger_height: 0.0,
        });
    }

    /// Open the editor action menu ("..." button) for a tab bar group.
    pub fn open_editor_action_menu(
        &mut self,
        group_id: GroupId,
        x: u16,
        y: u16,
        trigger_height: f32,
    ) {
        let group = match self.editor_groups.get(&group_id) {
            Some(g) => g,
            None => return,
        };
        let tabs_len = group.tabs.len();
        let active_tab = group.active_tab;
        let has_file = self.tab_file_path(group_id, active_tab).is_some();
        let wrap_label = if self.settings.wrap {
            "Word Wrap: Off"
        } else {
            "Word Wrap: On"
        };

        let items = vec![
            ContextMenuItem {
                label: "Close All".into(),
                action: "close_all".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Close Others".into(),
                action: "close_others".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: tabs_len > 1,
            },
            ContextMenuItem {
                label: "Close Saved".into(),
                action: "close_saved".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Close to the Right".into(),
                action: "close_right".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: active_tab < tabs_len.saturating_sub(1),
            },
            ContextMenuItem {
                label: "Close to the Left".into(),
                action: "close_left".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: active_tab > 0,
            },
            ContextMenuItem {
                label: wrap_label.into(),
                action: "toggle_wrap".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Change Language Mode".into(),
                action: "change_language".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Reveal in File Explorer".into(),
                action: "reveal".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: has_file,
            },
        ];

        let selected = items.iter().position(|i| i.enabled).unwrap_or(0);
        self.context_menu = Some(ContextMenuState {
            target: ContextMenuTarget::EditorActionMenu { group_id },
            items,
            selected,
            screen_x: x,
            screen_y: y,
            trigger_height,
        });
    }

    /// Close all tabs in the active group.
    pub fn close_all_tabs(&mut self) {
        let tabs_len = self.active_group().tabs.len();
        for _ in 0..tabs_len {
            self.active_group_mut().active_tab = 0;
            self.close_tab();
        }
    }

    /// Open a context menu for an explorer file/directory. `path` is the
    /// row the menu was opened on — every confirmed action (including
    /// `new_file`/`new_folder`/`rename`, via
    /// [`crate::render::apply_explorer_context_action`]) acts on this same
    /// row, never whatever happens to be selected elsewhere in the tree.
    pub fn open_explorer_context_menu(&mut self, path: PathBuf, is_dir: bool, x: u16, y: u16) {
        use crate::core::settings::explorer_menu_shortcut as shortcut_for;
        // The workspace root (the tree's own depth-0 row) offers no
        // Rename or Delete — there is nothing above it to rename it
        // relative to, and deleting it would delete the open workspace
        // out from under the app.
        let is_root = is_dir && path == self.cwd;
        let mut items = vec![];
        if is_dir {
            // Folder context menu (matches VSCode folder menu)
            items.push(ContextMenuItem {
                label: "New File...".into(),
                action: "new_file".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "New Folder...".into(),
                action: "new_folder".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Open Containing Folder".into(),
                action: "reveal".into(),
                shortcut: shortcut_for("reveal").into(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Open in Integrated Terminal".into(),
                action: "open_terminal".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Find in Folder...".into(),
                action: "find_in_folder".into(),
                shortcut: shortcut_for("find_in_folder").into(),
                separator_after: true,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Copy Path".into(),
                action: "copy_path".into(),
                shortcut: shortcut_for("copy_path").into(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Copy Relative Path".into(),
                action: "copy_relative_path".into(),
                shortcut: shortcut_for("copy_relative_path").into(),
                separator_after: true,
                enabled: true,
            });
            if !is_root {
                items.push(ContextMenuItem {
                    label: "Rename...".into(),
                    action: "rename".into(),
                    shortcut: shortcut_for("rename").into(),
                    separator_after: false,
                    enabled: true,
                });
                items.push(ContextMenuItem {
                    label: "Delete".into(),
                    action: "delete".into(),
                    shortcut: shortcut_for("delete").into(),
                    separator_after: false,
                    enabled: true,
                });
            }
        } else {
            // File context menu (matches VSCode file menu)
            items.push(ContextMenuItem {
                label: "Open to the Side".into(),
                action: "open_side".into(),
                shortcut: shortcut_for("open_side").into(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Open to the Side (vsplit)".into(),
                action: "open_side_vsplit".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Open Containing Folder".into(),
                action: "reveal".into(),
                shortcut: shortcut_for("reveal").into(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Open in Integrated Terminal".into(),
                action: "open_terminal".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            });
            if self.diff_selected_file.is_some() {
                let sel_name = self
                    .diff_selected_file
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "file".into());
                items.push(ContextMenuItem {
                    label: format!("Compare with '{sel_name}'"),
                    action: "diff_with_selected".into(),
                    shortcut: String::new(),
                    separator_after: false,
                    enabled: true,
                });
                items.push(ContextMenuItem {
                    label: "Select for Compare".into(),
                    action: "select_for_diff".into(),
                    shortcut: String::new(),
                    separator_after: true,
                    enabled: true,
                });
            } else {
                items.push(ContextMenuItem {
                    label: "Select for Compare".into(),
                    action: "select_for_diff".into(),
                    shortcut: String::new(),
                    separator_after: true,
                    enabled: true,
                });
            }
            items.push(ContextMenuItem {
                label: "Copy Path".into(),
                action: "copy_path".into(),
                shortcut: shortcut_for("copy_path").into(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Copy Relative Path".into(),
                action: "copy_relative_path".into(),
                shortcut: shortcut_for("copy_relative_path").into(),
                separator_after: true,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Rename...".into(),
                action: "rename".into(),
                shortcut: shortcut_for("rename").into(),
                separator_after: false,
                enabled: true,
            });
            items.push(ContextMenuItem {
                label: "Delete".into(),
                action: "delete".into(),
                shortcut: shortcut_for("delete").into(),
                separator_after: false,
                enabled: true,
            });
        }

        let target = if is_dir {
            ContextMenuTarget::ExplorerDir { path }
        } else {
            ContextMenuTarget::ExplorerFile { path }
        };

        self.context_menu = Some(ContextMenuState {
            target,
            items,
            selected: 0,
            screen_x: x,
            screen_y: y,
            trigger_height: 0.0,
        });
    }

    /// Open the Explorer header's "..." overflow menu — the
    /// dropdown twin of the view-actions toolbar row's own four buttons
    /// (New File / New Folder / Refresh Explorer / Collapse Folders in
    /// Explorer), triggered from the overflow button rather than a
    /// right-clicked row. `x`/`y` are the button's position in character
    /// cells (mirrors `open_editor_action_menu`'s contract) and
    /// `trigger_height` the button row's height in `line_height` units, so
    /// the popup opens flush below the button rather than anchored to the
    /// cursor.
    pub fn open_explorer_overflow_menu(&mut self, x: u16, y: u16, trigger_height: f32) {
        let items = vec![
            ContextMenuItem {
                label: "New File...".into(),
                action: "new_file".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "New Folder...".into(),
                action: "new_folder".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: true,
            },
            ContextMenuItem {
                label: "Refresh Explorer".into(),
                action: "refresh_explorer".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
            ContextMenuItem {
                label: "Collapse Folders in Explorer".into(),
                action: "collapse_all".into(),
                shortcut: String::new(),
                separator_after: false,
                enabled: true,
            },
        ];
        self.context_menu = Some(ContextMenuState {
            target: ContextMenuTarget::ExplorerPanel,
            items,
            selected: 0,
            screen_x: x,
            screen_y: y,
            trigger_height,
        });
    }

    /// Open a context menu for the editor area (right-click on buffer text).
    pub fn open_editor_context_menu(&mut self, x: u16, y: u16) {
        let has_file = self.file_path().is_some();
        let has_lsp = self.lsp_manager.is_some();
        let has_selection = matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        );
        let vsc = self.is_vscode_mode();
        let items = vec![
            ContextMenuItem {
                label: "Go to Definition".into(),
                action: "goto_definition".into(),
                // `gd` is Vim's local-declaration motion, not this LSP
                // command (:h gd). The Vim-mode key for LSP go-to-definition
                // is the tag-jump `Ctrl-]` (see `keys.rs` "bracketright").
                shortcut: if vsc { "F12" } else { "Ctrl+]" }.into(),
                separator_after: false,
                enabled: has_lsp,
            },
            ContextMenuItem {
                label: "Go to References".into(),
                action: "goto_references".into(),
                shortcut: if vsc { "Shift+F12" } else { "gr" }.into(),
                separator_after: false,
                enabled: has_lsp,
            },
            ContextMenuItem {
                label: "Rename Symbol".into(),
                action: "rename_symbol".into(),
                shortcut: if vsc { "F2" } else { "<leader>rn" }.into(),
                separator_after: true,
                enabled: has_lsp,
            },
            ContextMenuItem {
                label: "Open Changes".into(),
                action: "open_changes".into(),
                shortcut: "gD".into(),
                separator_after: true,
                enabled: has_file,
            },
            ContextMenuItem {
                label: "Cut".into(),
                action: "cut".into(),
                shortcut: if vsc { "Ctrl+X" } else { "" }.into(),
                separator_after: false,
                enabled: has_selection,
            },
            ContextMenuItem {
                label: "Copy".into(),
                action: "copy".into(),
                shortcut: if vsc { "Ctrl+C" } else { "" }.into(),
                separator_after: false,
                enabled: has_selection,
            },
            ContextMenuItem {
                label: "Paste".into(),
                action: "paste".into(),
                shortcut: if vsc { "Ctrl+V" } else { "" }.into(),
                separator_after: true,
                enabled: true,
            },
            ContextMenuItem {
                label: "Open to the Side (vsplit)".into(),
                action: "open_side_vsplit".into(),
                shortcut: String::new(),
                separator_after: true,
                enabled: has_file,
            },
            ContextMenuItem {
                label: "Command Palette".into(),
                action: "command_palette".into(),
                shortcut: "F1".into(),
                separator_after: false,
                enabled: true,
            },
        ];
        let selected = items.iter().position(|i| i.enabled).unwrap_or(0);
        self.context_menu = Some(ContextMenuState {
            target: ContextMenuTarget::Editor,
            items,
            selected,
            screen_x: x,
            screen_y: y,
            trigger_height: 0.0,
        });
    }

    /// Close the context menu without executing any action.
    pub fn close_context_menu(&mut self) {
        self.context_menu = None;
    }

    /// Return the (path, is_dir) of the current context menu target, if any.
    pub fn context_menu_target_path(&self) -> Option<(PathBuf, bool)> {
        self.context_menu.as_ref().and_then(|cm| match &cm.target {
            ContextMenuTarget::ExplorerFile { path } => Some((path.clone(), false)),
            ContextMenuTarget::ExplorerDir { path } => Some((path.clone(), true)),
            _ => None,
        })
    }

    /// Confirm the currently selected context menu item. Returns the action string.
    pub fn context_menu_confirm(&mut self) -> Option<String> {
        let menu = self.context_menu.take()?;
        let item = menu.items.get(menu.selected)?;
        if !item.enabled {
            return None;
        }
        let action = item.action.clone();

        match &menu.target {
            ContextMenuTarget::Tab { group_id, tab_idx } => {
                let group_id = *group_id;
                let tab_idx = *tab_idx;
                match action.as_str() {
                    "close" => {
                        self.close_tab_at(group_id, tab_idx);
                    }
                    "close_others" => {
                        // Focus the target tab first, then close others.
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.close_other_tabs();
                    }
                    "close_right" => {
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.close_tabs_to_right();
                    }
                    "close_saved" => {
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.close_saved_tabs();
                    }
                    "copy_path" => {
                        if let Some(path) = self.tab_file_path(group_id, tab_idx) {
                            let text = path.to_string_lossy().into_owned();
                            if let Some(ref cb) = self.clipboard_write {
                                let _ = cb(&text);
                            }
                            self.message = format!("Copied: {text}");
                        }
                    }
                    "copy_relative_path" => {
                        if let Some(path) = self.tab_file_path(group_id, tab_idx) {
                            let text = self.copy_relative_path(&path);
                            if let Some(ref cb) = self.clipboard_write {
                                let _ = cb(&text);
                            }
                            self.message = format!("Copied: {text}");
                        }
                    }
                    "reveal" => {
                        if let Some(path) = self.tab_file_path(group_id, tab_idx) {
                            self.reveal_in_file_manager(&path);
                        }
                    }
                    "split_right" => {
                        // Focus the target tab, then split.
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.split_window(SplitDirection::Vertical, None);
                    }
                    "split_down" => {
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.split_window(SplitDirection::Horizontal, None);
                    }
                    "group_split_right" => {
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.open_editor_group(SplitDirection::Vertical);
                    }
                    "group_split_down" => {
                        self.active_group = group_id;
                        if let Some(g) = self.editor_groups.get_mut(&group_id) {
                            if tab_idx < g.tabs.len() {
                                g.active_tab = tab_idx;
                            }
                        }
                        self.open_editor_group(SplitDirection::Horizontal);
                    }
                    _ => {}
                }
            }
            ContextMenuTarget::ExplorerFile { path } | ContextMenuTarget::ExplorerDir { path } => {
                match action.as_str() {
                    "copy_path" => self.explorer_copy_path(path, false),
                    "copy_relative_path" => self.explorer_copy_path(path, true),
                    "reveal" => {
                        self.reveal_in_file_manager(path);
                    }
                    "select_for_diff" => {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.display().to_string());
                        self.diff_selected_file = Some(path.clone());
                        self.message = format!(
                            "Selected '{name}' for compare. Right-click another file to compare."
                        );
                    }
                    "diff_with_selected" => {
                        if let Some(left_path) = self.diff_selected_file.take() {
                            self.open_file_in_tab(&left_path);
                            self.cmd_diffthis();
                            self.cmd_diffsplit(path);
                        } else {
                            self.message =
                                "No file selected for compare. Use 'Select for Compare' first."
                                    .to_string();
                        }
                    }
                    "open_side" => {
                        self.open_editor_group(crate::core::window::SplitDirection::Vertical);
                        let _ = self.open_file_with_mode(path, OpenMode::Permanent);
                    }
                    "open_side_vsplit" => {
                        // "Open to the Side" always places the target on the
                        // right, regardless of splitright. Split first
                        // with new_first=false, then load the target file into
                        // the new (right, now-active) window.
                        self.split_window_with_new_first(SplitDirection::Vertical, None, false);
                        let _ = self.open_file_with_mode(path, OpenMode::Permanent);
                    }
                    // new_file, new_folder, rename, delete are handled by the UI backend
                    // since they involve sidebar prompts. Return the action string.
                    _ => {}
                }
            }
            // Unlike the per-row menu above, every action here is
            // fully resolved in-engine — there is no right-clicked row to
            // set as the selection first, so `dispatch_explorer_crud`'s own
            // "fall back to the current selection, or `cwd`" behaviour is
            // already correct with no backend plumbing needed.
            ContextMenuTarget::ExplorerPanel => match action.as_str() {
                "new_file" => {
                    self.dispatch_explorer_crud(ExplorerAction::NewFile);
                }
                "new_folder" => {
                    self.dispatch_explorer_crud(ExplorerAction::NewFolder);
                }
                "refresh_explorer" => {
                    self.explorer_needs_refresh = true;
                }
                "collapse_all" => {
                    self.explorer_collapse_all();
                }
                _ => {}
            },
            ContextMenuTarget::Editor => match action.as_str() {
                "goto_definition" => {
                    self.lsp_request_definition();
                }
                "goto_references" => {
                    self.lsp_request_references();
                }
                "rename_symbol" => {
                    // Enter command mode with :Rename pre-filled for user to type new name.
                    self.mode = Mode::Command;
                    self.command_buffer = "Rename ".to_string();
                }
                "open_changes" => {
                    self.open_diff_peek();
                }
                "cut" => {
                    // Yank selection to clipboard, then delete.
                    if matches!(
                        self.mode,
                        Mode::Visual | Mode::VisualLine | Mode::VisualBlock
                    ) {
                        self.yank_visual_selection();
                        // Copy yanked text to system clipboard.
                        if let Some((ref text, _)) = self.registers.get(&'"') {
                            let text = text.clone();
                            if let Some(ref cb) = self.clipboard_write {
                                let _ = cb(&text);
                            }
                        }
                        let mut changed = false;
                        self.delete_visual_selection(&mut changed);
                    }
                }
                "copy" => {
                    if matches!(
                        self.mode,
                        Mode::Visual | Mode::VisualLine | Mode::VisualBlock
                    ) {
                        self.yank_visual_selection();
                        if let Some((ref text, _)) = self.registers.get(&'"') {
                            let text = text.clone();
                            if let Some(ref cb) = self.clipboard_write {
                                let _ = cb(&text);
                            }
                        }
                        self.mode = Mode::Normal;
                    }
                }
                "paste" => {
                    if let Some(ref cb_read) = self.clipboard_read {
                        if let Ok(text) = cb_read() {
                            if !text.is_empty() {
                                self.registers.insert('"', (text, RegType::Charwise));
                                let mut changed = false;
                                self.paste_after(1, &mut changed);
                            }
                        }
                    }
                }
                "open_side_vsplit" => {
                    if let Some(path) = self.file_path().map(|p| p.to_path_buf()) {
                        self.split_window_with_new_first(SplitDirection::Vertical, None, false);
                        let _ = self.open_file_with_mode(&path, OpenMode::Permanent);
                    }
                }
                "command_palette" => {
                    self.open_picker(PickerSource::Commands);
                }
                _ => {}
            },
            ContextMenuTarget::EditorActionMenu { group_id } => {
                let group_id = *group_id;
                self.active_group = group_id;
                match action.as_str() {
                    "close_all" => {
                        self.close_all_tabs();
                    }
                    "close_others" => {
                        self.close_other_tabs();
                    }
                    "close_saved" => {
                        self.close_saved_tabs();
                    }
                    "close_right" => {
                        self.close_tabs_to_right();
                    }
                    "close_left" => {
                        self.close_tabs_to_left();
                    }
                    "toggle_wrap" => {
                        self.settings.wrap = !self.settings.wrap;
                        self.message = format!(
                            "Word wrap {}",
                            if self.settings.wrap { "on" } else { "off" }
                        );
                    }
                    "change_language" => {
                        self.open_picker(PickerSource::Languages);
                    }
                    "reveal" => {
                        if let Some(path) = self.file_path().map(|p| p.to_path_buf()) {
                            self.reveal_in_file_manager(&path);
                        }
                    }
                    _ => {}
                }
            }
            ContextMenuTarget::ExtPanel {
                panel_name,
                section,
                item_id,
                index,
            } => {
                // Confirming a menu entry is just another panel action, so it
                // goes out in the same canonical 5-field format
                // `panel_select`/`panel_double_click`/etc. use —
                // `vimcode.panel.parse_event` decodes it identically on the
                // Lua side, with `key` carrying the chosen menu item's id
                // (the same `id` the plugin passed to
                // `vimcode.panel.set_context_menu`) rather than a pressed
                // key name — see `Engine::handle_ext_panel_key`'s
                // `panel_action` doc comment for the shared-slot convention
                // plugin authors should follow to tell the two sources apart.
                let arg = format!(
                    "{}|{}|{}|{}|{}",
                    panel_name, section, item_id, action, index
                );
                self.plugin_event("panel_action", &arg);
            }
            ContextMenuTarget::Board { card_id } => {
                // `action` is one of the provider-declared action
                // names `open_board_context_menu` populated the menu from
                // for this exact card/stage, so it's already known-valid —
                // `run_board_action_by_name` re-resolving it (rather than
                // this call site caching the argv) keeps the menu-vs-run
                // lookup as the single source of truth.
                let card_id = *card_id;
                self.run_board_action_by_name(&action, card_id);
            }
        }

        Some(action)
    }

    /// Handle keyboard input for the context menu popup.
    /// Returns true if the key was consumed.
    pub fn handle_context_menu_key(&mut self, key_name: &str) -> (bool, Option<String>) {
        if self.context_menu.is_none() {
            return (false, None);
        }

        match key_name {
            "j" | "Down" => {
                if let Some(ref mut menu) = self.context_menu {
                    // Move to next enabled item.
                    let len = menu.items.len();
                    let mut next = (menu.selected + 1) % len;
                    let start = next;
                    loop {
                        if menu.items[next].enabled {
                            break;
                        }
                        next = (next + 1) % len;
                        if next == start {
                            break;
                        }
                    }
                    menu.selected = next;
                }
                (true, None)
            }
            "k" | "Up" => {
                if let Some(ref mut menu) = self.context_menu {
                    let len = menu.items.len();
                    let mut prev = if menu.selected == 0 {
                        len - 1
                    } else {
                        menu.selected - 1
                    };
                    let start = prev;
                    loop {
                        if menu.items[prev].enabled {
                            break;
                        }
                        prev = if prev == 0 { len - 1 } else { prev - 1 };
                        if prev == start {
                            break;
                        }
                    }
                    menu.selected = prev;
                }
                (true, None)
            }
            "Return" | "l" => {
                let action = self.context_menu_confirm();
                (true, action)
            }
            "Escape" | "q" | "h" => {
                self.close_context_menu();
                (true, None)
            }
            _ => {
                self.close_context_menu();
                (true, None)
            }
        }
    }

    /// Record the current (group, tab_id) as the most recently used tab.
    pub fn tab_mru_touch(&mut self) {
        let entry = (self.active_group, self.active_tab().id);
        self.tab_mru.retain(|e| *e != entry);
        self.tab_mru.insert(0, entry);
    }

    /// Record the current tab in the back/forward navigation history.
    /// Only call this on explicit user navigation actions (goto_tab, next/prev tab,
    /// tab switcher confirm, open file). NOT called on new_tab, close_tab, or session restore.
    /// Skipped when navigating via back/forward to avoid polluting the stack.
    pub(crate) fn tab_nav_push(&mut self) {
        if self.tab_nav_navigating {
            return;
        }
        let tab_id = self.active_tab().id;
        let entry = (self.active_group, tab_id);

        // Consecutive duplicate suppression.
        if self.tab_nav_history.last() == Some(&entry)
            && self.tab_nav_index == self.tab_nav_history.len().saturating_sub(1)
        {
            return;
        }

        // Truncate forward history when navigating to a new tab.
        if self.tab_nav_index + 1 < self.tab_nav_history.len() {
            self.tab_nav_history.truncate(self.tab_nav_index + 1);
        }

        self.tab_nav_history.push(entry);

        // Bound at 100 entries.
        if self.tab_nav_history.len() > 100 {
            self.tab_nav_history.remove(0);
        }

        self.tab_nav_index = self.tab_nav_history.len().saturating_sub(1);
    }

    /// Navigate backward in tab history (across all editor groups).
    pub fn tab_nav_back(&mut self) {
        if self.tab_nav_index == 0 {
            return;
        }
        self.tab_nav_index -= 1;
        let (group_id, tab_id) = self.tab_nav_history[self.tab_nav_index];
        self.tab_nav_switch_to(group_id, tab_id);
    }

    /// Navigate forward in tab history (across all editor groups).
    pub fn tab_nav_forward(&mut self) {
        if self.tab_nav_index + 1 >= self.tab_nav_history.len() {
            return;
        }
        self.tab_nav_index += 1;
        let (group_id, tab_id) = self.tab_nav_history[self.tab_nav_index];
        self.tab_nav_switch_to(group_id, tab_id);
    }

    /// Switch to a specific group+tab by TabId, used by back/forward nav.
    fn tab_nav_switch_to(&mut self, group_id: GroupId, tab_id: TabId) {
        // Find the group and tab index for this TabId.
        if let Some(group) = self.editor_groups.get(&group_id) {
            if let Some(idx) = group.tabs.iter().position(|t| t.id == tab_id) {
                self.tab_nav_navigating = true;
                self.active_group = group_id;
                self.active_group_mut().active_tab = idx;
                self.line_annotations.clear();
                self.blame_annotations_active = false;
                self.tab_mru_touch(); // update MRU but skip nav push (navigating=true)
                self.lsp_ensure_active_buffer();
                self.ensure_active_tab_visible();
                self.explorer_reveal_active_file();
                self.tab_nav_navigating = false;
                return;
            }
        }
        // Tab or group no longer exists — remove stale entries.
        self.tab_nav_history
            .retain(|&(g, t)| !(g == group_id && t == tab_id));
        if self.tab_nav_index >= self.tab_nav_history.len() {
            self.tab_nav_index = self.tab_nav_history.len().saturating_sub(1);
        }
    }

    // =======================================================================
    // Jump list pane lookup
    // =======================================================================

    /// Find where a jump-list entry's pane now lives. Returns the
    /// `(GroupId, tab index)` to activate, or `None` when the window itself
    /// no longer exists (its tab or split was closed).
    ///
    /// Tolerates a tab that moved to a different editor group since the
    /// jump was recorded by falling back to a search across all groups.
    pub(crate) fn locate_jump_pane(
        &self,
        group_id: GroupId,
        tab_id: TabId,
        window_id: WindowId,
    ) -> Option<(GroupId, usize)> {
        if !self.windows.contains_key(&window_id) {
            return None;
        }
        let tab_has_window = |group: &EditorGroup| {
            group
                .tabs
                .iter()
                .position(|t| t.id == tab_id && t.window_ids().contains(&window_id))
        };
        if let Some(group) = self.editor_groups.get(&group_id) {
            if let Some(idx) = tab_has_window(group) {
                return Some((group_id, idx));
            }
        }
        for (&gid, group) in &self.editor_groups {
            if let Some(idx) = tab_has_window(group) {
                return Some((gid, idx));
            }
        }
        None
    }

    /// Whether `window_id`'s *current* buffer still matches the file a
    /// jump-list entry was recorded against.
    ///
    /// `locate_jump_pane` only proves the window still exists and still
    /// belongs to the recorded tab — it says nothing about what the window
    /// is showing *now*. `open_file_with_mode` (the path used by `:e`, `gf`,
    /// the explorer/fuzzy-finder, …) replaces a window's buffer **in
    /// place**, keeping the same `WindowId`. So a window matching on id/tab
    /// alone can easily be showing a different file than the one the jump
    /// remembers — most commonly the single-window, no-splits-no-tabs case:
    /// jump inside file A, open file B into that same pane, then `Ctrl-O`.
    /// Without this check the entry would silently apply file A's
    /// remembered line/col onto file B's buffer.
    pub(crate) fn jump_pane_buffer_matches(
        &self,
        window_id: WindowId,
        file: &Option<std::path::PathBuf>,
    ) -> bool {
        let current = self
            .windows
            .get(&window_id)
            .and_then(|w| self.buffer_manager.get(w.buffer_id))
            .and_then(|s| s.file_path.as_ref());
        current == file.as_ref()
    }

    /// Switch to a specific pane (group/tab/window) located by
    /// `locate_jump_pane`. Mirrors `tab_nav_switch_to`, but also focuses the
    /// exact window (split) the jump was recorded in, not just the tab.
    pub(crate) fn switch_to_jump_pane(
        &mut self,
        group_id: GroupId,
        tab_idx: usize,
        window_id: WindowId,
    ) {
        self.active_group = group_id;
        self.active_group_mut().active_tab = tab_idx;
        self.active_tab_mut().focus_window(window_id);
        self.line_annotations.clear();
        self.blame_annotations_active = false;
        self.tab_mru_touch();
        self.lsp_ensure_active_buffer();
        self.ensure_active_tab_visible();
        self.explorer_reveal_active_file();
    }

    /// Drop jump-list entries whose window was just closed, re-clamping
    /// `jump_list_pos` so it keeps pointing at the same logical entry (or
    /// the nearest one) — mirrors the `tab_nav_history`/`tab_mru`
    /// retain-and-clamp pattern used for tab close. Called from every path
    /// that removes windows from `self.windows` (split close, tab close,
    /// group close) so `Ctrl-O`/`Ctrl-I` skip dead entries instead of
    /// reopening a closed file or panicking.
    pub(crate) fn prune_jump_list_windows(&mut self, removed: &[WindowId]) {
        if removed.is_empty() || self.jump_list.is_empty() {
            return;
        }
        let removed_set: std::collections::HashSet<WindowId> = removed.iter().copied().collect();
        let old_pos = self.jump_list_pos;
        let mut removed_before_pos = 0usize;
        let mut kept = Vec::with_capacity(self.jump_list.len());
        for (i, entry) in self.jump_list.iter().enumerate() {
            if removed_set.contains(&entry.window_id) {
                if i < old_pos {
                    removed_before_pos += 1;
                }
                continue;
            }
            kept.push(entry.clone());
        }
        self.jump_list = kept;
        self.jump_list_pos = old_pos
            .saturating_sub(removed_before_pos)
            .min(self.jump_list.len());
    }

    /// Whether back navigation is available (across all editor groups).
    pub fn tab_nav_can_go_back(&self) -> bool {
        self.tab_nav_index > 0
    }

    /// Whether forward navigation is available (across all editor groups).
    pub fn tab_nav_can_go_forward(&self) -> bool {
        self.tab_nav_index + 1 < self.tab_nav_history.len()
    }

    /// Switch to the next tab.
    pub fn next_tab(&mut self) {
        let tabs_len = self.active_group().tabs.len();
        if !self.active_group().tabs.is_empty() {
            self.active_group_mut().active_tab = (self.active_group().active_tab + 1) % tabs_len;
            self.line_annotations.clear();
            self.blame_annotations_active = false;
            self.tab_mru_touch();
            self.tab_nav_push();
            self.lsp_ensure_active_buffer();
            self.ensure_active_tab_visible();
        }
    }

    /// Switch to the previous tab.
    pub fn prev_tab(&mut self) {
        if !self.active_group().tabs.is_empty() {
            let at = self.active_group().active_tab;
            let tabs_len = self.active_group().tabs.len();
            self.active_group_mut().active_tab = if at == 0 { tabs_len - 1 } else { at - 1 };
            self.line_annotations.clear();
            self.blame_annotations_active = false;
            self.tab_mru_touch();
            self.tab_nav_push();
            self.lsp_ensure_active_buffer();
            self.ensure_active_tab_visible();
        }
    }

    /// Jump to the last-accessed tab (g<Tab> / :tablast-accessed).
    /// Uses the MRU list: index 0 is current, index 1 is previous.
    /// Calling again toggles back (Vim behaviour).
    pub fn goto_last_accessed_tab(&mut self) {
        // Prune stale entries
        self.tab_mru.retain(|&(g, tid)| {
            self.editor_groups
                .get(&g)
                .is_some_and(|grp| grp.tabs.iter().any(|t| t.id == tid))
        });
        // Ensure current is at index 0
        let current = (self.active_group, self.active_tab().id);
        if self.tab_mru.first() != Some(&current) {
            self.tab_mru.retain(|e| *e != current);
            self.tab_mru.insert(0, current);
        }
        if self.tab_mru.len() < 2 {
            return; // No previous tab to jump to
        }
        let (group_id, tab_id) = self.tab_mru[1];
        let tab_idx = self
            .editor_groups
            .get(&group_id)
            .and_then(|g| g.tabs.iter().position(|t| t.id == tab_id));
        if let Some(tab_idx) = tab_idx {
            self.active_group = group_id;
            self.active_group_mut().active_tab = tab_idx;
            self.line_annotations.clear();
            self.blame_annotations_active = false;
            self.tab_mru_touch();
            self.tab_nav_push();
            self.lsp_ensure_active_buffer();
            self.ensure_active_tab_visible();
        }
    }

    /// Build a clean MRU list: only include entries for tabs that still
    /// exist, force the current tab to the front, and append any tab not
    /// yet tracked (e.g. from before MRU tracking started). Shared by
    /// `open_tab_switcher` and `tab_switcher_cycle`'s cold-start.
    fn rebuild_tab_mru_with_current_first(&mut self) {
        self.tab_mru.retain(|&(g, tid)| {
            self.editor_groups
                .get(&g)
                .is_some_and(|grp| grp.tabs.iter().any(|t| t.id == tid))
        });
        let current = (self.active_group, self.active_tab().id);
        if self.tab_mru.first() != Some(&current) {
            self.tab_mru.retain(|e| *e != current);
            self.tab_mru.insert(0, current);
        }
        for (&gid, group) in &self.editor_groups {
            for tab in &group.tabs {
                if !self.tab_mru.contains(&(gid, tab.id)) {
                    self.tab_mru.push((gid, tab.id));
                }
            }
        }
    }

    /// Open the tab switcher popup, pre-selecting the second MRU entry,
    /// without switching the active tab yet — the `:TabSwitcher`/`:tabs`
    /// Ex commands' entry point, which highlights a row rather than
    /// landing on it immediately the way Ctrl+Tab does.
    ///
    /// Still arms the same cycle-end bookkeeping `tab_switcher_cycle`'s
    /// cold start does (`tab_switcher_origin`, `tab_switcher_deadline`),
    /// so the popup this opens behaves identically to one opened by
    /// Ctrl+Tab for every key that can follow it: `Tab`/`Shift-Tab`
    /// cycle-and-switch through `tab_switcher_cycle` (the first press
    /// lands on the highlighted row, since `tab_switcher_landed` is still
    /// `false`; later presses step on from it), `Escape` restores `tab_switcher_origin` via
    /// `tab_switcher_cancel`, the idle timeout ends it via
    /// `tick_tab_switcher_timeout`, and `Enter` switches to the
    /// highlighted row and commits it via `tab_switcher_goto_selected` +
    /// `tab_switcher_end_cycle` (`keys.rs`'s `"Return"` arm).
    pub fn open_tab_switcher(&mut self) {
        // Opening a modal dismisses passive overlays (LSP hover) so
        // they don't render behind it.
        self.dismiss_editor_hover();
        self.rebuild_tab_mru_with_current_first();
        if self.tab_mru.len() <= 1 {
            return; // Nothing to switch to
        }
        self.tab_switcher_origin = Some((self.active_group, self.active_tab().id));
        self.tab_switcher_open = true;
        self.tab_switcher_selected = 1; // Start on the second item (previous tab)
        self.tab_switcher_landed = false;
        self.tab_switcher_deadline = Some(std::time::Instant::now() + Self::TAB_SWITCHER_TIMEOUT);
    }

    /// Open the tab switcher if not already open, then cycle the selection
    /// and immediately switch the editor to land on it.
    ///
    /// The single implementation behind every entry point that cycles the
    /// MRU list: Ctrl+Tab/Ctrl+Shift+Tab, Alt+t/Alt+Shift+t while the
    /// switcher is already open (`render::route_alt_key`'s own
    /// `AltBase::Char('t')` arm — Alt+T is also the "Terminal" menu
    /// mnemonic, so it can only continue a cycle something else started,
    /// never open one cold), and the "Go: Previous/Next Recently Used
    /// Tab" palette commands/Ex commands.
    ///
    /// Landing is provisional while the popup stays open: it switches
    /// `active_group`/the group's `active_tab` so the editor underneath the
    /// popup always reflects the highlighted row, but it does not touch
    /// `tab_mru` or `tab_nav_history` — a tab only passed over while
    /// cycling must never be marked used. The cycle's *end* (`Enter`, any
    /// other key, a mouse click, or the idle timeout —
    /// `tick_tab_switcher_timeout`) commits the landed tab exactly once,
    /// via `tab_switcher_end_cycle`. `Escape` instead discards the cycle
    /// via `tab_switcher_cancel`, snapping back to `tab_switcher_origin`.
    ///
    /// `forward`: true = next (Ctrl+Tab, Alt+t), false = previous
    /// (Ctrl+Shift+Tab, Alt+Shift+t).
    pub fn tab_switcher_cycle(&mut self, forward: bool) {
        if !self.tab_switcher_open {
            self.dismiss_editor_hover();
            self.rebuild_tab_mru_with_current_first();
            if self.tab_mru.len() <= 1 {
                return; // Nothing to switch to
            }
            self.tab_switcher_origin = Some((self.active_group, self.active_tab().id));
            self.tab_switcher_open = true;
            self.tab_switcher_selected = if forward { 1 } else { self.tab_mru.len() - 1 };
        } else if !self.tab_switcher_landed {
            // Opened by `open_tab_switcher`, which highlighted a row without
            // switching: the first cycling key lands on that row rather
            // than stepping past it.
        } else {
            let len = self.tab_mru.len();
            if len == 0 {
                return;
            }
            if forward {
                self.tab_switcher_selected = (self.tab_switcher_selected + 1) % len;
            } else {
                self.tab_switcher_selected = if self.tab_switcher_selected == 0 {
                    len - 1
                } else {
                    self.tab_switcher_selected - 1
                };
            }
        }
        self.tab_switcher_goto_selected();
        self.tab_switcher_landed = true;
        self.tab_switcher_deadline = Some(std::time::Instant::now() + Self::TAB_SWITCHER_TIMEOUT);
    }

    /// Switch `active_group`/the group's `active_tab` to the current
    /// `tab_switcher_selected` entry, without touching `tab_mru` or
    /// `tab_nav_history` — the tabs a cycle passes over must never be
    /// recorded as used. A selected entry whose tab was closed by other
    /// means mid-cycle is a silent no-op rather than a panic.
    ///
    /// `pub`, not private: `keys.rs`'s `"Return"`/catch-all arms and
    /// `app::mouse_tabs`'s click-anywhere-ends-the-cycle arm call this
    /// directly before ending the cycle — see their own docs for why.
    pub fn tab_switcher_goto_selected(&mut self) {
        let idx = self.tab_switcher_selected;
        let Some(&(group_id, tab_id)) = self.tab_mru.get(idx) else {
            return;
        };
        let Some(tab_idx) = self
            .editor_groups
            .get(&group_id)
            .and_then(|g| g.tabs.iter().position(|t| t.id == tab_id))
        else {
            return;
        };
        if group_id != self.active_group || tab_idx != self.active_group().active_tab {
            // Switching tabs moves the active buffer out from under any
            // open Insert session — end it first, the same cleanup `Esc`
            // performs, mirroring `goto_tab`'s own call. Without this,
            // Ctrl+Tab mid-Insert switched buffers on every press while
            // leaving the engine in `Mode::Insert`, now pointed at a
            // buffer the session never started typing into.
            self.escape_to_normal();
        }
        self.active_group = group_id;
        self.active_group_mut().active_tab = tab_idx;
        self.line_annotations.clear();
        self.blame_annotations_active = false;
        self.lsp_ensure_active_buffer();
        self.ensure_active_tab_visible();
    }

    /// End the tab switcher cycle, committing the tab it landed on: touches
    /// `tab_mru` and pushes navigation history exactly once, then closes
    /// the popup. Called by `Enter`, any other key, a mouse click, and the
    /// idle timeout (`tick_tab_switcher_timeout`) — every way the cycle can
    /// end other than `Escape`, which calls `tab_switcher_cancel` instead.
    /// A no-op if the switcher isn't open.
    pub fn tab_switcher_end_cycle(&mut self) {
        if !self.tab_switcher_open {
            return;
        }
        self.tab_switcher_open = false;
        self.tab_switcher_deadline = None;
        self.tab_switcher_origin = None;
        self.tab_mru_touch();
        self.tab_nav_push();
        self.explorer_reveal_active_file();
    }

    /// Cancel the tab switcher cycle (`Escape`), restoring the tab, group
    /// and cursor position the cycle started from. The MRU order and
    /// navigation history are left exactly as they were before the cycle
    /// opened. A no-op if the switcher isn't open; if the origin tab was
    /// itself closed mid-cycle, this just closes the popup and leaves the
    /// editor on wherever the cycle last landed, rather than panicking.
    pub fn tab_switcher_cancel(&mut self) {
        if !self.tab_switcher_open {
            return;
        }
        if let Some((group_id, tab_id)) = self.tab_switcher_origin.take() {
            if let Some(tab_idx) = self
                .editor_groups
                .get(&group_id)
                .and_then(|g| g.tabs.iter().position(|t| t.id == tab_id))
            {
                self.active_group = group_id;
                self.active_group_mut().active_tab = tab_idx;
                self.line_annotations.clear();
                self.blame_annotations_active = false;
                self.lsp_ensure_active_buffer();
                self.ensure_active_tab_visible();
            }
        }
        self.tab_switcher_open = false;
        self.tab_switcher_deadline = None;
    }

    /// Idle-tick companion to [`Self::tab_switcher_cycle`]: if about
    /// [`Self::TAB_SWITCHER_TIMEOUT`] passes with no further cycling
    /// keystroke, end the cycle the same way any other key would. Returns
    /// `true` if a redraw is needed.
    pub fn tick_tab_switcher_timeout(&mut self) -> bool {
        let Some(deadline) = self.tab_switcher_deadline else {
            return false;
        };
        if std::time::Instant::now() < deadline {
            return false;
        }
        self.tab_switcher_end_cycle();
        true
    }

    /// Set `active_group` to the group that owns the given window.
    ///
    /// When this actually switches the active group (as opposed to a click
    /// landing back inside the already-active group), reveal the new
    /// group's active file in the Explorer — the same auto-reveal
    /// `goto_tab` performs for a tab-bar click. This is the only
    /// non-test caller of this function other than `src/click.rs`'s
    /// `ScreenZone::Window` arm, which runs it unconditionally before
    /// resolving which sub-zone (gutter, text area, status row, minimap,
    /// scrollbar) was actually clicked — so every one of those pane-body
    /// click paths gets the reveal here, without needing a reveal call at
    /// each of their own call sites, and a click that lands back inside
    /// the already-active group's pane never disturbs an Explorer
    /// selection/scroll position the user set by hand.
    pub fn activate_group_for_window(&mut self, window_id: WindowId) {
        for (&gid, group) in &self.editor_groups {
            if group
                .tabs
                .iter()
                .any(|t| t.window_ids().contains(&window_id))
            {
                let changed = self.active_group != gid;
                self.active_group = gid;
                if changed {
                    self.explorer_reveal_active_file();
                    self.tab_mru_touch();
                }
                return;
            }
        }
    }

    /// Handle a click on a tab bar hit region.
    /// `group_id` identifies which group's tab bar was clicked.
    /// Returns `true` if a close-dirty-tab confirmation is needed.
    pub fn handle_tab_bar_click(&mut self, group_id: GroupId, target: TabBarClickTarget) -> bool {
        self.active_group = group_id;
        match target {
            TabBarClickTarget::Tab(idx) => {
                self.goto_tab(idx);
                self.lsp_ensure_active_buffer();
            }
            TabBarClickTarget::CloseTab(idx) => {
                if let Some(g) = self.editor_groups.get_mut(&group_id) {
                    g.active_tab = idx;
                }
                self.line_annotations.clear();
                // Only prompt when closing this tab would remove the last
                // view of the buffer — another view can still save it, so
                // silently closing this one loses nothing. A tab can
                // own more than one window (an in-tab split on the same
                // buffer), and `close_tab` destroys all of them together, so
                // the whole set of the tab's windows — not just the
                // currently-focused one — must be excluded when looking for
                // a surviving view.
                if self.dirty() {
                    let buf_id = self.active_buffer_id();
                    let closing_windows: Vec<WindowId> = self
                        .editor_groups
                        .get(&group_id)
                        .and_then(|g| g.tabs.get(idx))
                        .map(|t| t.window_ids())
                        .unwrap_or_default();
                    if !self.buffer_has_views_outside(buf_id, &closing_windows) {
                        return true; // Caller should show confirmation
                    }
                }
                self.close_tab();
            }
            TabBarClickTarget::SplitRight => {
                self.open_editor_group(SplitDirection::Vertical);
            }
            TabBarClickTarget::SplitDown => {
                self.open_editor_group(SplitDirection::Horizontal);
            }
            TabBarClickTarget::ActionMenu => {
                // Caller handles this — needs screen coordinates
            }
            TabBarClickTarget::DiffPrev => {
                if self.windows.contains_key(&self.active_window_id()) {
                    self.jump_prev_hunk();
                }
            }
            TabBarClickTarget::DiffNext => {
                if self.windows.contains_key(&self.active_window_id()) {
                    self.jump_next_hunk();
                }
            }
            TabBarClickTarget::DiffToggle => {
                self.diff_toggle_hide_unchanged();
            }
        }
        false
    }

    /// Get display info for each MRU entry: (filename, path, is_dirty).
    pub fn tab_switcher_items(&self) -> Vec<(String, String, bool)> {
        self.tab_mru
            .iter()
            .filter_map(|&(gid, tab_id)| {
                let group = self.editor_groups.get(&gid)?;
                let tab = group.tabs.iter().find(|t| t.id == tab_id)?;
                let win = self.windows.get(&tab.active_window)?;
                let state = self.buffer_manager.get(win.buffer_id)?;
                let name = state.display_name();
                let path = state
                    .file_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                Some((name, path, state.dirty))
            })
            .collect()
    }

    /// Switch to a specific tab (0-indexed).
    pub fn goto_tab(&mut self, index: usize) {
        if index < self.active_group().tabs.len() {
            if index != self.active_group().active_tab {
                // Switching tabs (e.g. a tab-bar click) moves the active
                // buffer out from under any open Insert session — end it
                // first, the same cleanup `Esc` performs, so the tab this
                // lands on always starts in Normal mode.
                self.escape_to_normal();
            }
            self.active_group_mut().active_tab = index;
            self.line_annotations.clear();
            self.blame_annotations_active = false;
            // Clicking a preview tab promotes it to permanent (VSCode behavior).
            let buf_id = self.active_buffer_id();
            self.preview_tab_promote(buf_id);
            self.tab_mru_touch();
            self.tab_nav_push();
            self.lsp_ensure_active_buffer();
            self.ensure_active_tab_visible();
            self.explorer_reveal_active_file();
        }
    }

    /// Compute the display width (in columns) of a single tab at index `i`
    /// in the given group.  Matches the TUI render format:
    /// `" N: name " + close(2) + separator(1)`.
    fn tab_display_width(&self, group: &EditorGroup, i: usize) -> usize {
        let tab = &group.tabs[i];
        let window_id = tab.active_window;
        let name_len = if let Some(window) = self.windows.get(&window_id) {
            if let Some(state) = self.buffer_manager.get(window.buffer_id) {
                // " N: display_name "
                let dn = state.display_name();
                // leading space + digits + ": " + name + trailing space
                // Uses cell width, not `.chars().count()`, so double-width
                // glyphs (CJK, many emoji) in the buffer name are accounted
                // for correctly.
                1 + (i + 1).to_string().len() + 2 + quadraui::tui::display_width(&dn) + 1
            } else {
                // " N: [No Name] "
                1 + (i + 1).to_string().len() + 2 + 9 + 1
            }
        } else {
            1 + (i + 1).to_string().len() + 2 + 9 + 1
        };
        name_len + 2 // +1 close button + 1 separator
    }

    /// Adjust `tab_scroll_offset` on the active group so that the active tab
    /// is visible in the tab bar, while showing as many tabs as possible.
    ///
    /// The fit algorithm itself (try offset 0 first, else walk backwards
    /// from the active tab accumulating widths) is
    /// `quadraui::TabBar::fit_active_scroll_offset` — this is the
    /// char-cell-measured, backend-agnostic caller of it that keeps engine
    /// state internally consistent even before any backend has painted a
    /// frame — the engine carries its own copy of this algorithm, hardcoded to
    /// `tab_display_width`'s char-cell estimate; GTK/Win-GUI compute their own
    /// pixel-accurate offset via the same quadraui helper and write it back
    /// through `set_tab_scroll_offset` instead of relying on this method.
    pub(crate) fn ensure_active_tab_visible(&mut self) {
        let group = match self.editor_groups.get(&self.active_group) {
            Some(g) => g,
            None => return,
        };
        let active = group.active_tab;
        let width = group.tab_bar_width;
        let tab_count = group.tabs.len();

        let offset = quadraui::TabBar::fit_active_scroll_offset(active, tab_count, width, |i| {
            self.tab_display_width(group, i)
        });

        self.editor_groups
            .get_mut(&self.active_group)
            .unwrap()
            .tab_scroll_offset = offset;
    }

    /// Called by the renderer to report the available tab bar width in
    /// character columns for a given group.
    pub fn set_tab_visible_count(&mut self, group_id: GroupId, width_cols: usize) {
        if let Some(g) = self.editor_groups.get_mut(&group_id) {
            if width_cols > 0 {
                g.tab_bar_width = width_cols;
            }
        }
    }

    /// Re-run `ensure_active_tab_visible` logic for every editor group.
    /// Called after the renderer reports updated tab bar widths (e.g. after
    /// a terminal resize) so that no group's active tab is off-screen.
    pub fn ensure_all_groups_tabs_visible(&mut self) {
        let group_ids: Vec<GroupId> = self.editor_groups.keys().copied().collect();
        let saved = self.active_group;
        for gid in group_ids {
            self.active_group = gid;
            self.ensure_active_tab_visible();
        }
        self.active_group = saved;
    }

    /// Write a backend-computed `tab_scroll_offset` for `group_id`. Returns
    /// `true` if the value actually changed — backend uses this to decide
    /// whether to re-paint (pass 2) so the corrected offset reaches the
    /// screen.
    ///
    /// Use this when the backend's per-tab measurement differs from
    /// `tab_display_width` (which is char-cell based and tuned for TUI).
    /// GTK / Win-GUI / macOS have pixel-based padding that doesn't map to
    /// char units, so they compute their own offset via
    /// `quadraui::TabBar::fit_active_scroll_offset` and write it here.
    #[allow(dead_code)]
    pub fn set_tab_scroll_offset(&mut self, group_id: GroupId, offset: usize) -> bool {
        if let Some(g) = self.editor_groups.get_mut(&group_id) {
            if g.tab_scroll_offset != offset {
                g.tab_scroll_offset = offset;
                return true;
            }
        }
        false
    }

    /// Apply per-group tab bar widths (in char-cells) measured by the most
    /// recent draw, then re-check that every group's active tab is on-screen.
    /// Returns `true` iff any group's `tab_scroll_offset` actually changed as
    /// a result — when true, the calling backend should trigger one more
    /// draw cycle so the corrected scroll offset reaches the screen.
    ///
    /// **This is the single contract every UI backend must call after each
    /// completed paint** to maintain the "active tab visible" invariant.
    /// Skipping it after a draw is a bug — the active tab may land off-screen
    /// after layout changes (window resize, sidebar toggle, new file open)
    /// and stay there until something else triggers a draw.
    ///
    /// Where each backend calls it:
    /// - **TUI** (`tui_main/shell_app.rs`'s `tick`): drains
    ///   `tab_visible_counts`, populated by the same frame's `TabBars` rung
    ///   in `render_content`. Setting `Reaction::Redraw` is the async
    ///   twin of the "schedule one more draw" GTK does below — quadraui's
    ///   TUI runner is a synchronous per-frame loop, so there is no separate
    ///   idle handle to defer through.
    /// - **GTK** (`App::handle_poll_tick`, `src/app.rs`): drains the GTK
    ///   twin, `App::tab_visible_counts`, same cadence. If the call
    ///   returns true, `self.draw_needed.set(true)` schedules the next
    ///   `tick_dispatch` to return `Reaction::Redraw`.
    ///
    /// The return value is based purely on `tab_scroll_offset` changes
    /// (the one piece of state a width correction can actually move) rather
    /// than raw `tab_bar_width` changes, which may wobble by a sub-pixel
    /// rounding unit without affecting what the next paint draws.
    pub fn post_draw_apply_widths(&mut self, widths: &[(GroupId, usize)]) -> bool {
        for &(gid, width) in widths {
            self.set_tab_visible_count(gid, width);
        }
        let scrolls_before: std::collections::HashMap<GroupId, usize> = self
            .editor_groups
            .iter()
            .map(|(&gid, g)| (gid, g.tab_scroll_offset))
            .collect();
        self.ensure_all_groups_tabs_visible();
        self.editor_groups
            .iter()
            .any(|(gid, g)| scrolls_before.get(gid) != Some(&g.tab_scroll_offset))
    }

    // =======================================================================
    // Editor group management (VSCode-style split panes)
    // =======================================================================

    /// Split the active editor group in the given direction.
    /// The new group opens a view of the current buffer.
    pub fn open_editor_group(&mut self, direction: SplitDirection) {
        let buf_id = self.active_buffer_id();
        let new_window_id = self.new_window_id();
        let mut new_window = Window::new(new_window_id, buf_id);
        // Copy view state for visual continuity.
        if let Some(src) = self.windows.get(&self.active_window_id()) {
            new_window.view = src.view.clone();
        }
        self.windows.insert(new_window_id, new_window);
        let tab_id = self.new_tab_id();
        let tab = Tab::new(tab_id, new_window_id);
        let new_id = self.new_group_id();
        self.editor_groups.insert(new_id, EditorGroup::new(tab));
        self.group_layout
            .split_at(self.active_group, direction, new_id, false);
        self.prev_active_group = Some(self.active_group);
        self.active_group = new_id;
        self.tab_mru_touch();
        self.message = "Editor split".to_string();
    }

    /// Close the currently focused editor group.
    /// All windows in the closing group are removed; sibling is promoted.
    pub fn close_editor_group(&mut self) {
        if self.group_layout.is_single_group() {
            return;
        }
        let closing = self.active_group;
        // Collect window IDs before modifying groups
        if let Some(group) = self.editor_groups.get(&closing) {
            let window_ids: Vec<WindowId> =
                group.tabs.iter().flat_map(|t| t.window_ids()).collect();
            self.prune_jump_list_windows(&window_ids);
            for wid in window_ids {
                self.windows.remove(&wid);
                self.forget_closed_panel_window(wid);
            }
        }
        self.editor_groups.remove(&closing);
        self.group_layout.remove(closing);

        // Strip every tab that lived in the closed group from nav history
        // and the MRU stack, the same way `remove_tab_raw` does per-tab for
        // `close_tab`/`close_tab_at` — otherwise a stale entry keyed by a
        // now-gone `(GroupId, TabId)` pair lingers until something else
        // happens to evict it.
        self.tab_nav_history.retain(|&(g, _)| g != closing);
        if self.tab_nav_index >= self.tab_nav_history.len() {
            self.tab_nav_index = self.tab_nav_history.len().saturating_sub(1);
        }
        self.tab_mru.retain(|&(g, _)| g != closing);

        self.active_group = self.group_layout.group_ids()[0];
        self.tab_mru_touch();
        // Ensure the new active group's window state is consistent.
        self.repair_active_window();
    }

    /// Move focus to the next editor group (wraps around).
    pub fn focus_other_group(&mut self) {
        if let Some(next) = self.group_layout.next_group(self.active_group) {
            self.active_group = next;
            self.tab_mru_touch();
        }
    }

    /// Move the current tab from the active group to the next group.
    ///
    /// Uses `remove_tab_for_move` for the source-side successor/index
    /// logic and `rekey_tab_group` to carry the moved tab's `tab_mru` /
    /// `tab_nav_history` entries to its new group, then marks it as the
    /// most recently used tab since the move focuses it.
    pub fn move_tab_to_other_group(&mut self) {
        if self.group_layout.is_single_group() {
            return;
        }
        let src = self.active_group;
        if self.active_group().tabs.len() <= 1 {
            self.message = "Cannot move last tab out of group".to_string();
            return;
        }
        let idx = self.active_group().active_tab;
        let tab = self.remove_tab_for_move(src, idx);
        let tab_id = tab.id;
        let other = self.group_layout.next_group(src).unwrap_or(src);
        if let Some(other_group) = self.editor_groups.get_mut(&other) {
            other_group.tabs.push(tab);
            other_group.active_tab = other_group.tabs.len() - 1;
        }
        self.rekey_tab_group(tab_id, src, other);
        self.active_group = other;
        self.tab_mru_touch();
    }

    /// Adjust the group split ratio of the parent split containing the active group.
    /// Positive delta expands the active group (shrinks its sibling).
    pub fn group_resize(&mut self, delta: f64) {
        if let Some((split_index, _dir, is_first)) =
            self.group_layout.parent_split_of(self.active_group)
        {
            // If active group is first child, increase ratio expands it.
            // If second child, decrease ratio expands it.
            let adjusted = if is_first { delta } else { -delta };
            self.group_layout
                .adjust_ratio_at_index(split_index, adjusted);
        }
    }

    // --- Tab drag-and-drop ---

    /// Begin dragging a tab from the given group.
    /// Move a tab from one group to another (appends at end).
    pub fn move_tab_to_target_group(
        &mut self,
        src_group: GroupId,
        tab_idx: usize,
        target_group: GroupId,
    ) {
        self.move_tab_to_target_group_at(src_group, tab_idx, target_group, usize::MAX);
    }

    /// Move a tab from one group to another at a specific insertion index.
    ///
    /// Uses `remove_tab_for_move` for the source-side successor/index
    /// logic and `rekey_tab_group` to carry the moved tab's `tab_mru` /
    /// `tab_nav_history` entries to its new group, then marks it as the
    /// most recently used tab since the move focuses it.
    pub fn move_tab_to_target_group_at(
        &mut self,
        src_group: GroupId,
        tab_idx: usize,
        target_group: GroupId,
        insert_at: usize,
    ) {
        if src_group == target_group {
            return;
        }
        if !self
            .editor_groups
            .get(&src_group)
            .is_some_and(|g| tab_idx < g.tabs.len())
        {
            return;
        }
        let tab = self.remove_tab_for_move(src_group, tab_idx);
        let tab_id = tab.id;
        // Insert into target
        if let Some(tg) = self.editor_groups.get_mut(&target_group) {
            let idx = insert_at.min(tg.tabs.len());
            tg.tabs.insert(idx, tab);
            tg.active_tab = idx;
        }
        self.rekey_tab_group(tab_id, src_group, target_group);
        self.active_group = target_group;
        self.tab_mru_touch();
        // If source group is now empty, close it
        if self
            .editor_groups
            .get(&src_group)
            .is_some_and(|g| g.tabs.is_empty())
        {
            self.close_group_by_id(src_group);
        }
    }

    /// Move a tab out of its group into a new split adjacent to `target_group`.
    ///
    /// Uses `remove_tab_for_move` for the source-side successor/index
    /// logic and `rekey_tab_group` to carry the moved tab's `tab_mru` /
    /// `tab_nav_history` entries to its new group, then marks it as the
    /// most recently used tab since the move focuses it.
    pub fn move_tab_to_new_split(
        &mut self,
        src_group: GroupId,
        tab_idx: usize,
        target_group: GroupId,
        direction: SplitDirection,
        new_first: bool,
    ) {
        if !self
            .editor_groups
            .get(&src_group)
            .is_some_and(|g| tab_idx < g.tabs.len())
        {
            return;
        }
        // Remove tab from source
        let tab = self.remove_tab_for_move(src_group, tab_idx);
        let tab_id = tab.id;
        // Create new group with the removed tab
        let new_id = self.new_group_id();
        self.editor_groups.insert(new_id, EditorGroup::new(tab));
        self.group_layout
            .split_at(target_group, direction, new_id, new_first);
        self.rekey_tab_group(tab_id, src_group, new_id);
        self.prev_active_group = Some(self.active_group);
        self.active_group = new_id;
        self.tab_mru_touch();
        // If source group is now empty, close it
        if self
            .editor_groups
            .get(&src_group)
            .is_some_and(|g| g.tabs.is_empty())
        {
            self.close_group_by_id(src_group);
        }
    }

    /// Apply a resolved tab-drag [`DropZone`] to the engine.
    ///
    /// This is the single, backend-agnostic entry point for committing a tab
    /// drag-and-drop. Both the GTK and TUI backends resolve the drop zone via
    /// `quadraui::compose::resolve_tab_drop` (through `render::resolve_tab_drop_zone`)
    /// and then call this method, so the mutation semantics live in
    /// exactly one place. `source_gid` / `source_tab_idx` identify the dragged
    /// tab, captured when the drag started.
    pub fn apply_tab_drop_zone(
        &mut self,
        source_gid: GroupId,
        source_tab_idx: usize,
        zone: crate::core::window::DropZone,
    ) {
        use crate::core::window::DropZone;
        match zone {
            DropZone::Center(target) => {
                if target != source_gid {
                    self.move_tab_to_target_group(source_gid, source_tab_idx, target);
                }
            }
            DropZone::Split(target, direction, new_first) => {
                self.move_tab_to_new_split(
                    source_gid,
                    source_tab_idx,
                    target,
                    direction,
                    new_first,
                );
            }
            DropZone::TabReorder(group_id, to_idx) => {
                if group_id == source_gid {
                    self.reorder_tab_in_group(group_id, source_tab_idx, to_idx);
                } else {
                    self.move_tab_to_target_group_at(source_gid, source_tab_idx, group_id, to_idx);
                }
            }
            DropZone::None => {}
        }
    }

    /// Reorder a tab within its group.
    ///
    /// No `tab_mru` fixup is needed here: the MRU stack is keyed by `TabId`,
    /// and reordering never changes a tab's id — only its position
    /// in `tabs`, which the MRU doesn't track.
    pub fn reorder_tab_in_group(&mut self, group_id: GroupId, from_idx: usize, to_idx: usize) {
        if let Some(g) = self.editor_groups.get_mut(&group_id) {
            if from_idx >= g.tabs.len() {
                return;
            }
            let to = to_idx.min(g.tabs.len().saturating_sub(1));
            if from_idx == to {
                return;
            }
            let tab = g.tabs.remove(from_idx);
            g.tabs.insert(to, tab);
            g.active_tab = to;
        }
    }

    /// Close a specific editor group by ID (removes windows, promotes sibling).
    pub fn close_group_by_id(&mut self, group_id: GroupId) {
        if self.group_layout.is_single_group() {
            return;
        }
        if let Some(group) = self.editor_groups.get(&group_id) {
            let window_ids: Vec<WindowId> =
                group.tabs.iter().flat_map(|t| t.window_ids()).collect();
            self.prune_jump_list_windows(&window_ids);
            for wid in window_ids {
                self.windows.remove(&wid);
                self.forget_closed_panel_window(wid);
            }
        }
        self.editor_groups.remove(&group_id);
        self.group_layout.remove(group_id);
        // Drop any entries still pointing at the removed group. Any tab
        // that survived the close (e.g. one a caller already moved
        // elsewhere before closing the now-empty source) is already
        // rekeyed to its new group, so this only discards entries for
        // tabs that have no surviving reference anywhere else.
        self.tab_mru.retain(|&(g, _)| g != group_id);
        self.tab_nav_history.retain(|&(g, _)| g != group_id);
        if self.tab_nav_index >= self.tab_nav_history.len() {
            self.tab_nav_index = self.tab_nav_history.len().saturating_sub(1);
        }
        if self.active_group == group_id {
            self.active_group = self.group_layout.group_ids()[0];
            self.tab_mru_touch();
        }
    }

    /// Compute window rectangles for all editor groups, and return group dividers.
    ///
    /// `content_bounds` is the full editor content area (excluding status/command bars).
    /// `tab_bar_height` is subtracted from each group's usable height for the window area.
    pub fn calculate_group_window_rects(
        &self,
        content_bounds: WindowRect,
        tab_bar_height: f64,
    ) -> (Vec<(WindowId, WindowRect)>, Vec<GroupDivider>) {
        let mut group_rects = self
            .group_layout
            .calculate_group_rects(content_bounds, tab_bar_height);
        self.adjust_group_rects_for_hidden_tabs(&mut group_rects, tab_bar_height);
        let mut all_rects: Vec<(WindowId, WindowRect)> = Vec::new();
        for (gid, rect) in &group_rects {
            if let Some(group) = self.editor_groups.get(gid) {
                all_rects.extend(group.active_tab().layout.calculate_rects(*rect));
            }
        }
        let dividers = self.group_layout.dividers(content_bounds, &mut 0);
        (all_rects, dividers)
    }

    /// Compute window-split dividers (`:split`/`:vsplit` boundaries) for every
    /// editor group's active tab, one independent `WindowLayout` tree per
    /// group.
    ///
    /// Derives each group's bounds from the bounding box of its own entries
    /// in `window_rects` (rather than re-deriving them from
    /// `group_layout.calculate_group_rects` with a fresh tab-bar-height
    /// guess) so divider positions always agree exactly with whatever
    /// `window_rects` the caller is already using/rendering.
    pub fn calculate_window_dividers(
        &self,
        window_rects: &[(WindowId, WindowRect)],
    ) -> Vec<WindowDivider> {
        let mut out = Vec::new();
        for gid in self.group_layout.group_ids() {
            let Some(group) = self.editor_groups.get(&gid) else {
                continue;
            };
            let tab = group.active_tab();
            let ids = tab.layout.window_ids();
            let mut min_x = f64::MAX;
            let mut min_y = f64::MAX;
            let mut max_x = f64::MIN;
            let mut max_y = f64::MIN;
            for (wid, rect) in window_rects {
                if ids.contains(wid) {
                    min_x = min_x.min(rect.x);
                    min_y = min_y.min(rect.y);
                    max_x = max_x.max(rect.x + rect.width);
                    max_y = max_y.max(rect.y + rect.height);
                }
            }
            if min_x == f64::MAX {
                continue; // group has no rendered windows (shouldn't happen)
            }
            let bounds = WindowRect::new(min_x, min_y, max_x - min_x, max_y - min_y);
            let mut counter = 0;
            out.extend(
                tab.layout
                    .dividers(bounds, &mut counter)
                    .into_iter()
                    .map(|d| WindowDivider::from_group_divider(gid, d)),
            );
        }
        out
    }

    /// Open a file from the explorer: switch to an existing tab that shows it,
    /// or create a new tab when no tab currently displays it.
    ///
    /// This is the correct handler for sidebar file clicks — it never replaces
    /// the current tab's contents.
    /// Open `path` into a *specific* window, replacing its buffer in place —
    /// unlike [`Engine::open_file_in_tab`], this never creates a new tab or
    /// window. Used by location-list jumps (`qf_jump` in
    /// `src/core/engine/picker.rs`), which must stay in the window that owns
    /// the list rather than scattering each entry across new tabs the way
    /// the window-agnostic global quickfix list does.
    pub fn open_file_in_window(&mut self, window_id: WindowId, path: &Path) {
        // End any open Insert session on whichever buffer is active now,
        // before the window being navigated (possibly the active one)
        // starts showing a different file — matches `Esc`'s cleanup so the
        // newly opened file always starts in Normal mode.
        self.escape_to_normal();
        let buffer_id = match self.buffer_manager.open_file(path) {
            Ok(id) => id,
            Err(e) => {
                self.message = format!("Error: {}", e);
                return;
            }
        };
        self.buffer_manager
            .apply_language_map(buffer_id, &self.settings.language_map);
        let view = self.restore_file_position(buffer_id);
        if let Some(w) = self.windows.get_mut(&window_id) {
            w.buffer_id = buffer_id;
            w.view = view;
        }
        self.refresh_git_diff(buffer_id);
        if self.dialog.is_none() {
            self.message = format!("\"{}\"", path.display());
        }
        self.lsp_did_open(buffer_id);
        self.explorer_reveal_path(path);
    }

    pub fn open_file_in_tab(&mut self, path: &Path) {
        // End any open Insert session on the buffer/window being left —
        // whether this reuses an existing tab, switches to one already
        // showing this file, or opens a brand-new tab — before it stops
        // being the active buffer, so the file this lands on always starts
        // in Normal mode.
        self.escape_to_normal();
        // Clear per-buffer virtual text annotations when switching files.
        self.line_annotations.clear();
        self.blame_annotations_active = false;
        let buffer_id = match self.buffer_manager.open_file(path) {
            Ok(id) => id,
            Err(e) => {
                self.message = format!("Error: {}", e);
                return;
            }
        };
        self.buffer_manager
            .apply_language_map(buffer_id, &self.settings.language_map);

        // If this buffer is the current preview, just promote it in-place.
        if self.preview_tab.is_preview(buffer_id.to_string()) {
            self.preview_tab_promote(buffer_id);
            self.refresh_git_diff(buffer_id);
            self.message = format!("\"{}\"", path.display());
            self.lsp_did_open(buffer_id);
            self.explorer_reveal_path(path);
            return;
        }

        // Switch to any existing tab whose active window already shows this buffer.
        let found = self
            .active_group()
            .tabs
            .iter()
            .enumerate()
            .find(|(_, tab)| {
                self.windows
                    .get(&tab.active_window)
                    .is_some_and(|w| w.buffer_id == buffer_id)
            })
            .map(|(idx, _)| idx);
        if let Some(tab_idx) = found {
            self.active_group_mut().active_tab = tab_idx;
            self.tab_mru_touch();
            self.tab_nav_push();
            self.ensure_active_tab_visible();
            self.refresh_git_diff(buffer_id);
            self.message = format!("\"{}\"", path.display());
            self.lsp_did_open(buffer_id);
            self.explorer_reveal_path(path);
            return;
        }

        // No existing tab shows this file — open it in a new tab.
        let window_id = self.new_window_id();
        let window = Window::new(window_id, buffer_id);
        self.windows.insert(window_id, window);

        let tab_id = self.new_tab_id();
        let tab = Tab::new(tab_id, window_id);
        self.active_group_mut().tabs.push(tab);
        self.active_group_mut().active_tab = self.active_group().tabs.len() - 1;
        self.tab_mru_touch();
        self.tab_nav_push();
        self.ensure_active_tab_visible();

        // Restore saved cursor/scroll position.
        let view = self.restore_file_position(buffer_id);
        if let Some(w) = self.windows.get_mut(&window_id) {
            w.view = view;
        }

        self.refresh_git_diff(buffer_id);
        // Don't overwrite a pending dialog message.
        if self.dialog.is_none() {
            self.message = format!("\"{}\"", path.display());
        }
        self.lsp_did_open(buffer_id);
        self.explorer_reveal_path(path);

        // Swap file check: detect stale swaps and offer recovery.
        self.swap_check_on_open(buffer_id);
    }

    /// Open a file from the sidebar via single-click (preview mode).
    ///
    /// Behaviour mirrors VSCode:
    /// - If the file is already shown in any tab, just switch to that tab.
    /// - If there is an existing preview tab, replace it with this file.
    /// - Otherwise open a new preview tab.
    ///
    /// A preview buffer is marked italic/dimmed and is replaced by the next
    /// single-click. Double-clicking (or editing/saving) promotes it to
    /// permanent.
    pub fn open_file_preview(&mut self, path: &Path) {
        // End any open Insert session before this single-click preview
        // takes over the active buffer, the same cleanup `Esc` performs.
        self.escape_to_normal();
        let buffer_id = match self.buffer_manager.open_file(path) {
            Ok(id) => id,
            Err(e) => {
                self.message = format!("Error: {}", e);
                return;
            }
        };
        self.buffer_manager
            .apply_language_map(buffer_id, &self.settings.language_map);

        // Already shown in any tab? Just switch to it (permanent or current preview).
        let found = self
            .active_group()
            .tabs
            .iter()
            .enumerate()
            .find(|(_, tab)| {
                self.windows
                    .get(&tab.active_window)
                    .is_some_and(|w| w.buffer_id == buffer_id)
            })
            .map(|(idx, _)| idx);
        if let Some(tab_idx) = found {
            self.active_group_mut().active_tab = tab_idx;
            self.ensure_active_tab_visible();
            self.refresh_git_diff(buffer_id);
            self.message = format!("\"{}\"", path.display());
            self.lsp_did_open(buffer_id);
            self.explorer_reveal_path(path);
            return;
        }

        // Ask the shared preview tier whether this reuses the
        // existing preview slot or needs a new one; it hands back the old
        // preview's id (if any) via a `Closed` event so we can unload it.
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let events = self
            .preview_tab
            .open_preview(WorkspaceDoc::new(buffer_id.to_string(), label));
        let mut old_buf_id = None;
        for ev in &events {
            if let WorkspaceEvent::Closed { id, .. } = ev {
                if let Ok(raw) = id.parse::<usize>() {
                    old_buf_id = Some(BufferId(raw));
                }
            }
        }

        // Find the tab/window currently showing the old preview buffer, if any.
        let preview_slot = old_buf_id.and_then(|old_id| {
            self.active_group()
                .tabs
                .iter()
                .enumerate()
                .find_map(|(idx, tab)| {
                    let win_id = tab.active_window;
                    self.windows
                        .get(&win_id)
                        .is_some_and(|w| w.buffer_id == old_id)
                        .then_some((idx, win_id, old_id))
                })
        });

        if let Some((tab_idx, win_id, old_buf_id)) = preview_slot {
            // Reuse the existing preview tab: close old preview buffer and
            // point the window at the new one.
            let _ = self.delete_buffer(old_buf_id, true);
            if let Some(w) = self.windows.get_mut(&win_id) {
                w.buffer_id = buffer_id;
            }
            if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                state.preview = true;
            }
            self.active_group_mut().active_tab = tab_idx;
            let view = self.restore_file_position(buffer_id);
            if let Some(w) = self.windows.get_mut(&win_id) {
                w.view = view;
            }
        } else {
            // No preview tab yet — open a new one.
            let window_id = self.new_window_id();
            let window = Window::new(window_id, buffer_id);
            self.windows.insert(window_id, window);
            let tab_id = self.new_tab_id();
            let tab = Tab::new(tab_id, window_id);
            self.active_group_mut().tabs.push(tab);
            self.active_group_mut().active_tab = self.active_group().tabs.len() - 1;
            if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                state.preview = true;
            }
            let view = self.restore_file_position(buffer_id);
            if let Some(w) = self.windows.get_mut(&window_id) {
                w.view = view;
            }
        }
        self.sync_preview_buffer_id();

        self.ensure_active_tab_visible();
        self.refresh_git_diff(buffer_id);
        self.message = format!("\"{}\"", path.display());
        self.lsp_did_open(buffer_id);
        self.explorer_reveal_path(path);
    }

    // =======================================================================
    // Buffer navigation
    // =======================================================================

    /// Switch the current window to the next buffer.
    pub fn next_buffer(&mut self) {
        let current = self.active_buffer_id();
        if let Some(next) = self.buffer_manager.next_buffer(current) {
            self.buffer_manager.alternate_buffer = Some(current);
            self.switch_window_buffer(next);
        }
    }

    /// Switch the current window to the previous buffer.
    pub fn prev_buffer(&mut self) {
        let current = self.active_buffer_id();
        if let Some(prev) = self.buffer_manager.prev_buffer(current) {
            self.buffer_manager.alternate_buffer = Some(current);
            self.switch_window_buffer(prev);
        }
    }

    /// Switch the current window to the alternate buffer.
    pub fn alternate_buffer(&mut self) {
        if let Some(alt) = self.buffer_manager.alternate_buffer {
            let current = self.active_buffer_id();
            self.buffer_manager.alternate_buffer = Some(current);
            self.switch_window_buffer(alt);
        } else {
            self.message = "No alternate buffer".to_string();
        }
    }

    /// Switch the current window to a buffer by number (1-indexed).
    pub fn goto_buffer(&mut self, num: usize) {
        if let Some(id) = self.buffer_manager.get_by_number(num) {
            let current = self.active_buffer_id();
            if id != current {
                self.buffer_manager.alternate_buffer = Some(current);
                self.switch_window_buffer(id);
            }
        } else {
            self.message = format!("Buffer {} does not exist", num);
        }
    }

    /// Switch the current window to a different buffer.
    pub(crate) fn switch_window_buffer(&mut self, buffer_id: BufferId) {
        if self.buffer_manager.get(buffer_id).is_none() {
            return;
        }

        // Save current buffer's cursor/scroll position before switching
        let current_id = self.active_window().buffer_id;
        if current_id != buffer_id {
            // Leaving this buffer for a different one — end any open Insert
            // session on it first (commits its undo group, clamps the
            // cursor the way `Esc` would) so the newly active buffer always
            // starts in Normal mode instead of inheriting a stale Insert.
            self.escape_to_normal();
            if let Some(path) = self
                .buffer_manager
                .get(current_id)
                .and_then(|s| s.file_path.as_deref())
                .map(|p| p.to_path_buf())
            {
                let view = &self.active_window().view;
                self.session.save_file_position(
                    &path,
                    view.cursor.line,
                    view.cursor.col,
                    view.scroll_top,
                );
            }
        }

        // Switch to the new buffer
        self.active_window_mut().buffer_id = buffer_id;

        // Restore saved position, clamped to actual buffer bounds
        let new_view = self.restore_file_position(buffer_id);
        self.active_window_mut().view = new_view;

        self.search_matches.clear();
        self.search_index = None;
    }

    /// Build a View restoring the saved position for a buffer, or return View::new().
    pub(crate) fn restore_file_position(&self, buffer_id: BufferId) -> View {
        let path = match self
            .buffer_manager
            .get(buffer_id)
            .and_then(|s| s.file_path.as_deref())
            .map(|p| p.to_path_buf())
        {
            Some(p) => p,
            None => return View::new(),
        };

        let pos = match self.session.get_file_position(&path) {
            Some(p) => p,
            None => return View::new(),
        };

        let buf = self.buffer_manager.get(buffer_id).unwrap();
        let max_line = buf.buffer.len_lines().saturating_sub(1);
        let line = pos.line.min(max_line);
        let line_len = buf.buffer.line_len_chars(line);
        let max_col = line_len.saturating_sub(1);
        let col = pos.col.min(max_col);
        let scroll_top = pos.scroll_top.min(max_line);

        View {
            cursor: Cursor { line, col },
            scroll_top,
            ..View::new()
        }
    }

    /// Return the absolute paths of buffers currently shown in at least one window.
    /// Orphaned buffers (closed via :q but not yet freed) are intentionally excluded so
    /// that files the user explicitly closed are not restored on the next startup.
    #[allow(dead_code)]
    pub fn open_file_paths(&self) -> Vec<std::path::PathBuf> {
        let in_window: std::collections::HashSet<BufferId> =
            self.windows.values().map(|w| w.buffer_id).collect();
        self.buffer_manager
            .list()
            .into_iter()
            .filter(|id| in_window.contains(id))
            .filter_map(|id| {
                self.buffer_manager
                    .get(id)
                    .and_then(|s| s.file_path.clone())
            })
            .collect()
    }

    /// Snapshot the current open-file list and active file into session state, ready for saving.
    /// Only populates `session.active_file` (for file_positions); open_files are saved
    /// exclusively in per-workspace sessions to prevent cross-workspace bleed.
    pub fn collect_session_open_files(&mut self) {
        // Do NOT write open_files to the global session — they belong in the
        // per-workspace session only. This prevents files from workspace A
        // appearing in workspace B.
        self.session.open_files.clear();
        self.session.active_file = self
            .buffer_manager
            .get(self.active_buffer_id())
            .and_then(|s| s.file_path.clone());
    }

    /// Save the active file's cursor/scroll position, snapshot the open-file
    /// list, save the per-workspace session (if any), then persist the
    /// global session file.
    ///
    /// Shared by both backends — `App::save_session_and_exit` (`app.rs`) and
    /// `tui_main`'s `save_session` free function have backend-specific
    /// geometry capture and cleanup epilogues (GTK has a live window handle;
    /// TUI's quit path runs cleanup/shutdown separately) so they remain at
    /// each call site rather than becoming parameters here.
    pub fn save_session_state(&mut self) {
        let buffer_id = self.active_buffer_id();
        if let Some(path) = self
            .buffer_manager
            .get(buffer_id)
            .and_then(|s| s.file_path.as_deref())
            .map(|p| p.to_path_buf())
        {
            let view = self.active_window().view.clone();
            self.session.save_file_position(
                &path,
                view.cursor.line,
                view.cursor.col,
                view.scroll_top,
            );
        }
        self.collect_session_open_files();
        if let Some(ref root) = self.workspace_root.clone() {
            self.save_session_for_workspace(root);
        }
        let _ = self.session.save();
    }

    /// Minimum interval between two workspace-session autosave checks.
    pub(crate) const SESSION_AUTOSAVE_INTERVAL: std::time::Duration =
        std::time::Duration::from_secs(3);

    /// Keep the per-workspace session current while running, so a crash
    /// restores the layout from seconds ago rather than from the last clean
    /// exit. Called from [`Engine::poll_idle`].
    ///
    /// Debounced: at most once per [`Engine::SESSION_AUTOSAVE_INTERVAL`] the
    /// workspace session snapshot is rebuilt and compared to the last one
    /// flushed. Any tab open/close/switch, group focus/split/close or file
    /// open changes the snapshot and so marks the session dirty; only then
    /// is it written (via the same atomic write as
    /// [`Engine::save_session_for_workspace`]). Returns `true` when a flush
    /// happened. No-op in the no-workspace state.
    pub(crate) fn tick_session_autosave(&mut self) -> bool {
        if self.session_autosave_last_check.elapsed() < Self::SESSION_AUTOSAVE_INTERVAL {
            return false;
        }
        self.session_autosave_last_check = std::time::Instant::now();
        let Some(root) = self.workspace_root.clone() else {
            return false;
        };
        let snapshot = self.workspace_session_snapshot();
        let Ok(json) = serde_json::to_string(&snapshot) else {
            return false;
        };
        if let Some((flushed_root, flushed_json)) = &self.session_last_flushed {
            if *flushed_root == root && *flushed_json == json {
                return false;
            }
        }
        snapshot.save_for_workspace(&root).ok();
        self.session_last_flushed = Some((root, json));
        true
    }

    /// The workspace session as last written by
    /// [`Engine::tick_session_autosave`], or `None` before the first flush.
    #[cfg(test)]
    pub(crate) fn last_flushed_workspace_session(&self) -> Option<SessionState> {
        self.session_last_flushed
            .as_ref()
            .and_then(|(_, json)| serde_json::from_str(json).ok())
    }

    /// Test seam: force the next [`Engine::tick_session_autosave`] call
    /// (including the one inside [`Engine::poll_idle`]) to treat the
    /// debounce interval as already elapsed, regardless of wall-clock time,
    /// so a driver test can advance past it deterministically without a
    /// real sleep.
    #[cfg(test)]
    pub(crate) fn force_session_autosave_due(&mut self) {
        self.session_autosave_last_check = std::time::Instant::now()
            .checked_sub(Self::SESSION_AUTOSAVE_INTERVAL * 2)
            .unwrap_or_else(std::time::Instant::now);
    }

    /// Restore open files from session state (called at startup when no CLI file is given).
    /// Each file gets its own tab; the previously-active file's tab is focused.
    /// Skips files that no longer exist. Removes the initial empty scratch buffer.
    ///
    /// No-op in the no-workspace state ([`Engine::has_no_workspace`]): that
    /// state must not restore any previous session, regardless of which
    /// per-workspace session file `self.cwd` happens to key into.
    pub fn restore_session_files(&mut self) {
        if self.has_no_workspace() {
            return;
        }
        // Prefer per-workspace session if one exists for cwd
        let ws_session = SessionState::load_for_workspace(&self.cwd.clone());
        self.apply_saved_sidebar_width(&ws_session);

        // Merge workspace file positions into current session.
        if !ws_session.open_files.is_empty() || ws_session.group_layout.is_some() {
            for (k, v) in ws_session.file_positions.clone() {
                self.session.file_positions.entry(k).or_insert(v);
            }
        }

        // New tree format takes priority if present.
        if let Some(ref tree_layout) = ws_session.group_layout {
            self.restore_session_from_tree(
                tree_layout,
                &ws_session.active_file,
                ws_session.active_group,
            );
            self.explorer_reveal_active_file();
            return;
        }

        // Fall back to old flat-field format.
        let paths_g1 = if !ws_session.open_files.is_empty() {
            ws_session.open_files_group1.clone()
        } else {
            vec![]
        };
        let saved_active_group = if !ws_session.open_files.is_empty() {
            ws_session.active_group
        } else {
            0
        };
        let saved_split_dir = if !ws_session.open_files.is_empty() {
            ws_session.group_split_direction
        } else {
            0u8
        };
        let saved_split_ratio = if !ws_session.open_files.is_empty() {
            ws_session.group_split_ratio
        } else {
            0.5
        };
        let (paths, active) = if !ws_session.open_files.is_empty() {
            (ws_session.open_files, ws_session.active_file)
        } else {
            // No workspace session for this directory — start with empty editor.
            // Do NOT fall back to the global session's open_files: that would
            // bleed files from a different workspace into the current one.
            (vec![], None)
        };

        if paths.is_empty() {
            return;
        }

        let initial_id = self.active_buffer_id();
        let mut any_opened = false;
        let mut first = true;
        // `open_file_with_mode` may itself reuse `initial_id` in place for
        // the first file if it's still the pristine startup scratch buffer
        // — in which case it's no longer an empty scratch buffer to
        // clean up below, it *is* one of the restored file buffers.
        let mut initial_id_reused = false;

        for path in &paths {
            if !path.exists() {
                continue;
            }
            if first {
                // Reuse the initial window for the first file.
                if self.open_file_with_mode(path, OpenMode::Permanent).is_ok() {
                    any_opened = true;
                    first = false;
                    initial_id_reused = self.active_buffer_id() == initial_id;
                }
            } else {
                // Each subsequent file gets its own tab.
                self.new_tab(Some(path));
                let buf_id = self.active_buffer_id();
                let view = self.restore_file_position(buf_id);
                let win_id = self.active_tab().active_window;
                if let Some(window) = self.windows.get_mut(&win_id) {
                    window.view = view;
                }
                any_opened = true;
            }
        }

        if !any_opened {
            return;
        }

        // Remove the initial empty scratch buffer now that real files are
        // open -- unless `open_file_with_mode` already renamed it in place
        // for the first file, in which case deleting it here would
        // delete that file's buffer too.
        if !initial_id_reused {
            let _ = self.delete_buffer(initial_id, true);
        }

        // Switch focus to the tab showing the previously-active file.
        if let Some(ref ap) = active {
            if let Ok(canonical_ap) = ap.canonicalize() {
                let tab_idx = self.active_group().tabs.iter().position(|t| {
                    self.windows
                        .get(&t.active_window)
                        .and_then(|w| self.buffer_manager.get(w.buffer_id))
                        .and_then(|s| s.file_path.as_ref())
                        .and_then(|p| p.canonicalize().ok())
                        .is_some_and(|p| p == canonical_ap)
                });
                if let Some(idx) = tab_idx {
                    self.active_group_mut().active_tab = idx;
                }
            }
        }

        // Restore editor group 1 if it was open (old flat-field format).
        let valid_g1: Vec<PathBuf> = paths_g1.into_iter().filter(|p| p.exists()).collect();
        if !valid_g1.is_empty() {
            let direction = if saved_split_dir == 1 {
                SplitDirection::Horizontal
            } else {
                SplitDirection::Vertical
            };
            self.open_editor_group(direction);
            // Set saved ratio on the root split (split_index 0).
            self.group_layout.set_ratio_at_index(0, saved_split_ratio);
            // open_editor_group switches to new group — open files there
            let mut first_g1 = true;
            for path in &valid_g1 {
                if first_g1 {
                    let _ = self.open_file_with_mode(path, OpenMode::Permanent);
                    first_g1 = false;
                } else {
                    self.new_tab(Some(path));
                }
            }
            // Restore active group: clamp to valid range
            let ids = self.group_layout.group_ids();
            if saved_active_group < ids.len() {
                self.active_group = ids[saved_active_group];
            }
        }

        // Seed nav history with just the active tab — arrows are greyed out
        // (can't go back from index 0) but the first manual switch will record
        // destination while this entry serves as the origin.
        self.tab_nav_history.clear();
        let seed_tab_id = self.active_tab().id;
        self.tab_nav_history.push((self.active_group, seed_tab_id));
        self.tab_nav_index = 0;

        // Check all restored buffers for stale swap files.
        self.swap_check_all_buffers();
        self.explorer_reveal_active_file();
    }

    /// Restore session from the recursive tree format.
    ///
    /// `active_group` is the saved index (in leaf order) of the group that
    /// was focused when the session was written.
    pub(crate) fn restore_session_from_tree(
        &mut self,
        tree_layout: &SessionGroupLayout,
        active_file: &Option<PathBuf>,
        active_group: usize,
    ) {
        let initial_id = self.active_buffer_id();
        let initial_group = self.active_group;

        // Reconstruct the full group layout tree, creating groups/windows/buffers.
        // Each leaf's own saved `active_tab` is applied here, so every
        // group — not just the focused one — restores on the tab that was
        // active in it, not tab 0.
        let new_layout = self.restore_session_group_layout(tree_layout);

        // Remove the initial scratch group and its buffer.
        self.editor_groups.remove(&initial_group);
        let _ = self.delete_buffer(initial_id, true);

        // Install the new layout.
        self.group_layout = new_layout;
        let ids = self.group_layout.group_ids();
        // Focus the group that was saved as active, by its leaf-order
        // index -- not by which group happens to list `active_file` first.
        // A file open in two groups must not always hand focus to whichever
        // one comes first in the tree.
        self.active_group = ids
            .get(active_group)
            .copied()
            .unwrap_or_else(|| ids.first().copied().unwrap_or(GroupId(0)));

        // Session files written before each leaf tracked its own
        // `active_tab` default every group's active tab to its first tab.
        // Use the previously-active file to correct the *focused* group's
        // active tab in that case; it's a no-op for a session that already
        // has an accurate per-leaf `active_tab`, since that tab is exactly
        // the one holding `active_file`.
        if let Some(ref ap) = active_file {
            if let Ok(canonical_ap) = ap.canonicalize() {
                if let Some(group) = self.editor_groups.get(&self.active_group) {
                    let tab_idx = group.tabs.iter().position(|tab| {
                        self.windows
                            .get(&tab.active_window)
                            .and_then(|w| self.buffer_manager.get(w.buffer_id))
                            .and_then(|s| s.file_path.as_ref())
                            .and_then(|p| p.canonicalize().ok())
                            .is_some_and(|p| p == canonical_ap)
                    });
                    if let Some(idx) = tab_idx {
                        if let Some(group) = self.editor_groups.get_mut(&self.active_group) {
                            group.active_tab = idx;
                        }
                    }
                }
            }
        }

        // Notify LSP only for the active buffer — other buffers will get
        // lsp_did_open when the user actually switches to their tab.
        let active_bid = self.active_buffer_id();
        let has_file = self
            .buffer_manager
            .get(active_bid)
            .and_then(|s| s.file_path.as_ref())
            .is_some();
        if has_file {
            self.lsp_did_open(active_bid);
        }

        // Seed nav history with just the active tab — arrows greyed out until
        // the user manually switches tabs (matches VSCode behavior).
        self.tab_nav_history.clear();
        let seed_tab_id = self.active_tab().id;
        self.tab_nav_history.push((self.active_group, seed_tab_id));
        self.tab_nav_index = 0;

        // Check all restored buffers for stale swap files.
        self.swap_check_all_buffers();
    }

    /// Delete a buffer. Returns error if buffer is shown in any window or is dirty.
    pub fn delete_buffer(&mut self, id: BufferId, force: bool) -> Result<(), String> {
        // Check if buffer is shown in any window
        let in_use: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|(_, w)| w.buffer_id == id)
            .map(|(wid, _)| *wid)
            .collect();

        if !in_use.is_empty() && self.buffer_manager.len() > 1 {
            // Switch those windows to another buffer
            let alt = self
                .buffer_manager
                .list()
                .into_iter()
                .find(|&bid| bid != id);

            if let Some(alt_id) = alt {
                // Swapping the buffer out from under either pane of a diff
                // pair ends the diff, exactly as closing that pane does.
                if let Some((a, b)) = self.diff_window_pair {
                    if in_use.iter().any(|&wid| wid == a || wid == b) {
                        self.cmd_diffoff();
                        self.message.clear();
                    }
                }
                for wid in in_use {
                    if let Some(window) = self.windows.get_mut(&wid) {
                        window.buffer_id = alt_id;
                        window.view = View::new();
                    }
                }
            }
        }

        // Drop the deleted buffer from the shared preview tier — clears its
        // preview flag if it held one, and stops its doc entry from lingering.
        self.preview_tab.close(id.to_string());
        self.sync_preview_buffer_id();

        self.lsp_did_close(id);
        self.buffer_manager.delete(id, force)
    }

    /// Get the list of buffers for :ls display.
    pub fn list_buffers(&self) -> String {
        let active = self.active_buffer_id();
        let alternate = self.buffer_manager.alternate_buffer;
        let active_window = self.active_window_id();

        let mut lines = Vec::new();
        for (i, id) in self.buffer_manager.list().iter().enumerate() {
            let state = self.buffer_manager.get(*id).unwrap();
            let num = i + 1;
            let active_flag = if *id == active { "%a" } else { "  " };
            let alt_flag = if Some(*id) == alternate { "#" } else { " " };
            let dirty_flag = if state.dirty { "+" } else { " " };
            let name = state.display_name();
            let preview_flag = if state.preview { " [Preview]" } else { "" };
            // Neovim's `:ls`/`:buffers` appends `line N` (the cursor
            // line of whichever window is showing this buffer) for every
            // buffer that's currently in a window — verified against a live
            // `nvim --headless -u NONE` `msg_show` event. Not shown for a
            // buffer with no window at all. Prefer the active window's own
            // cursor when it's showing this buffer (the common case, and
            // what a single-window fixture always hits); otherwise fall
            // back to the first window found displaying it.
            let line_suffix = self
                .windows
                .get(&active_window)
                .filter(|w| w.buffer_id == *id)
                .or_else(|| self.windows.values().find(|w| w.buffer_id == *id))
                .map(|w| format!("line {}", w.view.cursor.line + 1))
                .unwrap_or_default();
            lines.push(
                format!(
                    "{:3} {}{}{} \"{}\"{}{}{}",
                    num,
                    active_flag,
                    alt_flag,
                    dirty_flag,
                    name,
                    preview_flag,
                    if line_suffix.is_empty() { "" } else { "  " },
                    line_suffix,
                )
                .trim_end()
                .to_string(),
            );
        }
        lines.join("\n")
    }
}

// ─── Additional methods (extracted from mod.rs) ─────────────────────────

impl Engine {
    // =======================================================================
    // Window resize (CTRL-W +/-/</>=/|/_)
    // =======================================================================

    /// Resize the active window's parent split by an absolute `[count]`
    /// lines (Horizontal) or columns (Vertical) — matching Neovim's own
    /// `CTRL-W -`/`+`/`<`/`>`, which move the window *boundary* by
    /// `[count]` screen lines/columns, not by some fraction of the split.
    /// `direction`: which split direction to look for (Horizontal for +/-, Vertical for </>).
    /// `increase`: true = make active window/group bigger, false = smaller.
    ///
    /// Works in the same *integer* raw-line/column space Neovim uses: reads
    /// both child subtrees' current sizes (`subtree_raw_extent`), adds or
    /// subtracts `count` from whichever side the active window is on, and
    /// converts back to a ratio at the very end. This avoids rounding ties:
    /// `WindowLayout`'s `ratio` field is a continuous ideal fraction, but
    /// the two windows' *actual* rendered sizes are already integers rounded
    /// away from that ideal. Anchoring the arithmetic on the already-integer
    /// current sizes means the result is only ever `count` away from an
    /// already-resolved integer, never a fresh tie.
    ///
    /// `[count]` converts against `axis_size = first_raw + second_raw`
    /// (`subtree_raw_extent`'s own doc), the sum of both children's *actual*
    /// current content widths — which, thanks to the divider column being
    /// reserved consistently, already equals the split's content width (raw
    /// axis size minus one for Vertical), never the raw bounds width.
    ///
    /// Tries the active *window*'s split within its tab's `WindowLayout`
    /// first (vim `:split`/`:vsplit` panes). Falls back to the active
    /// editor-group's parent split (`Ctrl-W e`/`E` layouts, a separate,
    /// pre-existing, already-tested feature) when the active tab has no
    /// window split in the requested direction, matching vim's "operate on
    /// the current window, or whatever's locally splittable" convention.
    pub(crate) fn resize_window_split(
        &mut self,
        direction: SplitDirection,
        increase: bool,
        count: usize,
    ) {
        let active_window = self.active_window_id();
        if let Some((split_idx, split_dir, is_first)) =
            self.active_tab().layout.parent_split_of(active_window)
        {
            if split_dir == direction {
                let sizes =
                    self.active_tab()
                        .layout
                        .children_at_index(split_idx)
                        .map(|(first, second)| {
                            (
                                subtree_raw_extent(first, direction, &self.windows),
                                subtree_raw_extent(second, direction, &self.windows),
                            )
                        });
                if let Some((first_raw, second_raw)) = sizes {
                    let axis_size = first_raw + second_raw;
                    if axis_size > 0.0 {
                        let new_first_raw =
                            resize_new_first_raw(first_raw, is_first, increase, count);
                        let new_ratio = (new_first_raw / axis_size).clamp(0.1, 0.9);
                        self.active_tab_mut()
                            .layout
                            .set_ratio_at_index(split_idx, new_ratio);
                    }
                }
                return;
            }
        }
        if let Some((split_idx, split_dir, is_first)) =
            self.group_layout.parent_split_of(self.active_group)
        {
            if split_dir == direction {
                if let Some(ratio) = self.group_layout.ratio_at_index(split_idx) {
                    let share = if is_first { ratio } else { 1.0 - ratio };
                    let axis_size = if share > 0.0 {
                        raw_axis_extent(self.view(), direction) / share
                    } else {
                        0.0
                    };
                    let delta = resize_delta_ratio(is_first, increase, count, axis_size);
                    self.group_layout.adjust_ratio_at_index(split_idx, delta);
                }
            }
        }
    }

    /// Equalize split ratios to 0.5. Prefers the active tab's window splits
    /// (vim `:split`/`:vsplit`) when any exist, falling back to editor-group
    /// splits otherwise — see `resize_window_split`'s doc for why.
    pub(crate) fn equalize_splits(&mut self) {
        if self.active_tab().layout.is_single_window() {
            self.group_layout.set_all_ratios(0.5);
        } else {
            self.active_tab_mut().layout.set_all_ratios(0.5);
        }
    }

    /// Maximize window in a given direction (CTRL-W _ for height, CTRL-W | for width).
    /// Same window-split-first, group-split-fallback preference as
    /// `resize_window_split`.
    ///
    /// Shrinks the *other* window down to its `'winminheight'`/`'winminwidth'`
    /// floor ([`min_raw_extent`]) and gives everything else to the active
    /// window, matching Neovim. Works in the same integer raw-line/column
    /// space as `resize_window_split` for the same reason — see that
    /// function's doc for why `axis_size` here is already the divider-reserved
    /// content width for `Vertical` splits and needs no separate adjustment.
    pub(crate) fn maximize_window_split(&mut self, direction: SplitDirection) {
        let active_window = self.active_window_id();
        if let Some((split_idx, split_dir, is_first)) =
            self.active_tab().layout.parent_split_of(active_window)
        {
            if split_dir == direction {
                let sizes =
                    self.active_tab()
                        .layout
                        .children_at_index(split_idx)
                        .map(|(first, second)| {
                            (
                                subtree_raw_extent(first, direction, &self.windows),
                                subtree_raw_extent(second, direction, &self.windows),
                            )
                        });
                if let Some((first_raw, second_raw)) = sizes {
                    let axis_size = first_raw + second_raw;
                    if axis_size > 0.0 {
                        let other_min_raw = min_raw_extent(direction).min(axis_size);
                        let new_first_raw = if is_first {
                            axis_size - other_min_raw
                        } else {
                            other_min_raw
                        };
                        let new_ratio = (new_first_raw / axis_size).clamp(0.0, 1.0);
                        // Use the size-derived bound, not the generic
                        // 0.1..0.9 per-step-resize clamp `set_ratio_at_index`
                        // applies by default — that clamp would silently
                        // re-widen the other window straight back out past
                        // its real floor.
                        self.active_tab_mut()
                            .layout
                            .set_ratio_at_index_bounded(split_idx, new_ratio, 0.0, 1.0);
                    }
                }
                return;
            }
        }
        if let Some((split_idx, split_dir, is_first)) =
            self.group_layout.parent_split_of(self.active_group)
        {
            if split_dir == direction {
                if let Some(ratio) = self.group_layout.ratio_at_index(split_idx) {
                    let share = if is_first { ratio } else { 1.0 - ratio };
                    let axis_size = if share > 0.0 {
                        raw_axis_extent(self.view(), direction) / share
                    } else {
                        0.0
                    };
                    if axis_size > 0.0 {
                        let other_min_raw = min_raw_extent(direction).min(axis_size);
                        let new_first_raw = if is_first {
                            axis_size - other_min_raw
                        } else {
                            other_min_raw
                        };
                        let new_ratio = (new_first_raw / axis_size).clamp(0.0, 1.0);
                        self.group_layout
                            .set_ratio_at_index_bounded(split_idx, new_ratio, 0.0, 1.0);
                    }
                }
            }
        }
    }

    /// Execute a window command by character (`:wincmd {char}` and Ctrl-W {char}).
    pub(crate) fn execute_wincmd(&mut self, ch: char, count: usize) -> EngineAction {
        match ch {
            // Focus
            'h' => self.focus_window_direction(SplitDirection::Vertical, false),
            'j' => self.focus_window_direction(SplitDirection::Horizontal, true),
            'k' => self.focus_window_direction(SplitDirection::Horizontal, false),
            'l' => self.focus_window_direction(SplitDirection::Vertical, true),
            // `w` and `W` — `w` calls `focus_next_window`, `W` calls
            'w' => self.focus_next_window(),
            'W' => self.focus_prev_window(),
            // Real Vim's "previously active window" is tab/split
            // scoped — `Tab::prev_window`, updated at every focus-changing
            // call site (see `Tab::focus_window`). Prefer that; a window
            // that's since been closed or moved out of this tab reads back
            // as `None`/stale, so re-validate against the *current* tab
            // layout rather than reviving a dead id. Only when there's no
            // usable window-level target (single-window tab) does `p` fall
            // back to the pre-existing VSCode-style editor-group toggle.
            'p' => {
                let win_target = self.active_tab().prev_window.filter(|&w| {
                    w != self.active_tab().active_window
                        && self.windows.contains_key(&w)
                        && self.active_tab().layout.window_ids().contains(&w)
                });
                if let Some(prev) = win_target {
                    self.activate_window(prev);
                } else if let Some(prev) = self.prev_active_group {
                    if self.editor_groups.contains_key(&prev) {
                        let cur = self.active_group;
                        self.active_group = prev;
                        self.prev_active_group = Some(cur);
                        self.tab_mru_touch();
                    }
                }
            }
            // `t`/`b` ("go to top-left"/"bottom-right window") walk
            // both levels of the layout — outer group tree first, then
            // that group's own window tree, naming the corner *window* of
            // the whole screen. See [`Self::corner_window`].
            't' => {
                if let Some(first) = self.corner_window(false) {
                    self.activate_window(first);
                }
            }
            'b' => {
                if let Some(last) = self.corner_window(true) {
                    self.activate_window(last);
                }
            }
            // Move
            'H' => self.move_window_to_edge(SplitDirection::Vertical, false),
            'J' => self.move_window_to_edge(SplitDirection::Horizontal, true),
            'K' => self.move_window_to_edge(SplitDirection::Horizontal, false),
            'L' => self.move_window_to_edge(SplitDirection::Vertical, true),
            'T' => self.move_window_to_new_group(),
            'x' => self.exchange_windows(),
            'r' => self.rotate_windows(true),
            'R' => self.rotate_windows(false),
            // Split / Close
            's' | 'S' => self.split_window(SplitDirection::Horizontal, None),
            'v' | 'V' => self.split_window(SplitDirection::Vertical, None),
            'c' | 'C' => {
                self.close_window();
            }
            'q' => {
                self.close_window();
            }
            'o' | 'O' => self.close_other_windows(),
            'n' => {
                let _ = self.execute_command("new");
            }
            // Editor groups
            'e' => self.open_editor_group(SplitDirection::Vertical),
            'E' => self.open_editor_group(SplitDirection::Horizontal),
            // Resize (count-aware)
            '+' => self.resize_window_split(SplitDirection::Horizontal, true, count),
            '-' => self.resize_window_split(SplitDirection::Horizontal, false, count),
            '>' => self.resize_window_split(SplitDirection::Vertical, true, count),
            '<' => self.resize_window_split(SplitDirection::Vertical, false, count),
            '=' => self.equalize_splits(),
            '_' => self.maximize_window_split(SplitDirection::Horizontal),
            '|' => self.maximize_window_split(SplitDirection::Vertical),
            // Composite
            'f' => {
                if let Some(path) = self.file_path_under_cursor() {
                    let abs_path = self.resolve_path_arg(&path.to_string_lossy());
                    self.split_window(SplitDirection::Horizontal, None);
                    return EngineAction::OpenFile(abs_path);
                } else {
                    self.message = "No file path under cursor".to_string();
                }
            }
            'd' => {
                self.split_window(SplitDirection::Horizontal, None);
                self.push_jump_location();
                self.lsp_request_definition();
            }
            _ => {
                self.message = format!("Unknown wincmd: {}", ch);
            }
        }
        EngineAction::None
    }

    /// Ctrl-W H/J/K/L: move current window to far edge.
    /// Creates a new editor group at the edge of the entire layout.
    pub(crate) fn move_window_to_edge(&mut self, direction: SplitDirection, forward: bool) {
        // Only meaningful with multiple groups
        let groups = self.group_layout.group_ids();
        if groups.len() <= 1 {
            // With a single group, split the group layout at the root
            let buf_id = self.active_buffer_id();
            let view_clone = self.view().clone();
            // Close current window if possible
            let could_close = self.close_window();
            if !could_close {
                return; // Last window, can't move
            }
            // Create new group at the edge
            let new_win_id = self.new_window_id();
            let mut new_win = Window::new(new_win_id, buf_id);
            new_win.view = view_clone;
            self.windows.insert(new_win_id, new_win);
            let tab = Tab::new(self.new_tab_id(), new_win_id);
            let new_gid = self.new_group_id();
            self.editor_groups.insert(new_gid, EditorGroup::new(tab));
            // Wrap the existing layout in a split with the new group at the desired edge
            let old_layout =
                std::mem::replace(&mut self.group_layout, GroupLayout::leaf(GroupId(0)));
            self.group_layout = if forward {
                GroupLayout::Split {
                    direction,
                    ratio: 0.5,
                    first: Box::new(old_layout),
                    second: Box::new(GroupLayout::leaf(new_gid)),
                }
            } else {
                GroupLayout::Split {
                    direction,
                    ratio: 0.5,
                    first: Box::new(GroupLayout::leaf(new_gid)),
                    second: Box::new(old_layout),
                }
            };
            self.prev_active_group = Some(self.active_group);
            self.active_group = new_gid;
            return;
        }
        // Multiple groups: remove window, create new group at edge
        let buf_id = self.active_buffer_id();
        let view_clone = self.view().clone();
        let could_close = self.close_window();
        if !could_close {
            return;
        }
        let new_win_id = self.new_window_id();
        let mut new_win = Window::new(new_win_id, buf_id);
        new_win.view = view_clone;
        self.windows.insert(new_win_id, new_win);
        let tab = Tab::new(self.new_tab_id(), new_win_id);
        let new_gid = self.new_group_id();
        self.editor_groups.insert(new_gid, EditorGroup::new(tab));
        let old_layout = std::mem::replace(&mut self.group_layout, GroupLayout::leaf(GroupId(0)));
        self.group_layout = if forward {
            GroupLayout::Split {
                direction,
                ratio: 0.5,
                first: Box::new(old_layout),
                second: Box::new(GroupLayout::leaf(new_gid)),
            }
        } else {
            GroupLayout::Split {
                direction,
                ratio: 0.5,
                first: Box::new(GroupLayout::leaf(new_gid)),
                second: Box::new(old_layout),
            }
        };
        self.prev_active_group = Some(self.active_group);
        self.active_group = new_gid;
    }

    /// Ctrl-W T: move current window to a new editor group.
    pub(crate) fn move_window_to_new_group(&mut self) {
        // Only meaningful with multiple windows in the current tab
        let tab = self.active_tab();
        if tab.layout.is_single_window() && self.active_group().tabs.len() == 1 {
            self.message = "Already the only window".to_string();
            return;
        }
        let buf_id = self.active_buffer_id();
        let view_clone = self.view().clone();
        let could_close = self.close_window();
        if !could_close {
            return;
        }
        // Open a new editor group with that buffer
        let new_win_id = self.new_window_id();
        let mut new_win = Window::new(new_win_id, buf_id);
        new_win.view = view_clone;
        self.windows.insert(new_win_id, new_win);
        let tab = Tab::new(self.new_tab_id(), new_win_id);
        let new_gid = self.new_group_id();
        self.editor_groups.insert(new_gid, EditorGroup::new(tab));
        self.group_layout
            .split_at(self.active_group, SplitDirection::Vertical, new_gid, false);
        self.prev_active_group = Some(self.active_group);
        self.active_group = new_gid;
    }

    /// Ctrl-W x: exchange current window with next window in the same tab.
    pub(crate) fn exchange_windows(&mut self) {
        let tab = self.active_tab();
        let ids = tab.layout.window_ids();
        if ids.len() < 2 {
            return;
        }
        let current_id = tab.active_window;
        let current_idx = ids.iter().position(|&id| id == current_id).unwrap_or(0);
        let next_idx = (current_idx + 1) % ids.len();
        let next_id = ids[next_idx];
        // Swap buffer_id and view between the two windows
        let current_buf = self.windows[&current_id].buffer_id;
        let current_view = self.windows[&current_id].view.clone();
        let next_buf = self.windows[&next_id].buffer_id;
        let next_view = self.windows[&next_id].view.clone();
        if let Some(w) = self.windows.get_mut(&current_id) {
            w.buffer_id = next_buf;
            w.view = next_view;
        }
        if let Some(w) = self.windows.get_mut(&next_id) {
            w.buffer_id = current_buf;
            w.view = current_view;
        }
    }

    /// Ctrl-W r/R: rotate windows in the current tab.
    /// `forward=true` rotates downward/rightward, `forward=false` rotates upward/leftward.
    ///
    /// Rotates window *identity* through the fixed tree slots, not
    /// each slot's content: Neovim's CTRL-W r/R moves which window (buffer +
    /// view + `winid`) occupies each screen position, so a window that was
    /// focused before the rotate stays focused after it, just in its new
    /// position. `Tab::active_window` is a `WindowId`, and no `WindowId`
    /// here ever changes which `Window` (`self.windows[id]`) it names — only
    /// which tree leaf holds it — so leaving `active_window` untouched is
    /// exactly "focus follows the window it was on".
    pub(crate) fn rotate_windows(&mut self, forward: bool) {
        let tab = self.active_tab();
        let mut ids = tab.layout.window_ids();
        if ids.len() < 2 {
            return;
        }
        if forward {
            // Last window moves to the first slot; every other window
            // shifts down/right by one slot.
            let last = ids.pop().unwrap();
            ids.insert(0, last);
        } else {
            // First window moves to the last slot; every other window
            // shifts up/left by one slot.
            let first = ids.remove(0);
            ids.push(first);
        }
        self.active_tab_mut().layout.set_window_ids_in_order(&ids);
    }

    /// Jump to end of C-style comment block (]*  or  ]/).
    pub(crate) fn jump_comment_end(&mut self) {
        let total = self.buffer().len_lines();
        let start = self.view().cursor.line + 1;
        for line_idx in start..total {
            let line: String = self.buffer().content.line(line_idx).chars().collect();
            let trimmed = line.trim();
            if trimmed.contains("*/") {
                self.view_mut().cursor.line = line_idx;
                // Position cursor on the '/' of '*/' — Neovim lands on the
                // *last* character of the closing marker, the mirror image
                // of `[*`/`[/` landing on the first character of `/*`.
                if let Some(pos) = line.find("*/") {
                    let col = line[..pos].chars().count() + 1;
                    self.view_mut().cursor.col = col;
                } else {
                    self.view_mut().cursor.col = 0;
                }
                self.clamp_cursor_col();
                return;
            }
        }
    }

    /// Jump to start of C-style comment block ([*  or  [/).
    pub(crate) fn jump_comment_start(&mut self) {
        let cursor_line = self.view().cursor.line;
        if cursor_line == 0 {
            return;
        }
        for line_idx in (0..cursor_line).rev() {
            let line: String = self.buffer().content.line(line_idx).chars().collect();
            let trimmed = line.trim();
            if trimmed.contains("/*") {
                self.view_mut().cursor.line = line_idx;
                // Position cursor at the '/' of '/*'
                if let Some(pos) = line.find("/*") {
                    let col = line[..pos].chars().count();
                    self.view_mut().cursor.col = col;
                } else {
                    self.view_mut().cursor.col = 0;
                }
                self.clamp_cursor_col();
                return;
            }
        }
    }

    /// Jump forward to next unmatched `#else` or `#endif` (`]#`).
    /// Uses depth tracking: `#if`/`#ifdef`/`#ifndef` increase depth,
    /// `#endif` decreases depth, `#else`/`#elif` match at depth 0.
    pub(crate) fn jump_preproc_forward(&mut self) {
        let total = self.buffer().len_lines();
        let start = self.view().cursor.line + 1;
        let mut depth: i32 = 0;
        for line_idx in start..total {
            let line: String = self.buffer().content.line(line_idx).chars().collect();
            let trimmed = line.trim();
            if let Some(directive) = Self::preproc_directive(trimmed) {
                match directive {
                    PreprocKind::If => depth += 1,
                    PreprocKind::ElseElif => {
                        if depth == 0 {
                            self.view_mut().cursor.line = line_idx;
                            self.view_mut().cursor.col = 0;
                            self.clamp_cursor_col();
                            return;
                        }
                    }
                    PreprocKind::Endif => {
                        if depth == 0 {
                            self.view_mut().cursor.line = line_idx;
                            self.view_mut().cursor.col = 0;
                            self.clamp_cursor_col();
                            return;
                        }
                        depth -= 1;
                    }
                }
            }
        }
    }

    /// Jump backward to previous unmatched `#if` or `#else` (`[#`).
    /// Uses depth tracking: `#endif` increases depth,
    /// `#if`/`#ifdef`/`#ifndef` decrease depth, `#else`/`#elif` match at depth 0.
    pub(crate) fn jump_preproc_backward(&mut self) {
        let cursor_line = self.view().cursor.line;
        if cursor_line == 0 {
            return;
        }
        let mut depth: i32 = 0;
        for line_idx in (0..cursor_line).rev() {
            let line: String = self.buffer().content.line(line_idx).chars().collect();
            let trimmed = line.trim();
            if let Some(directive) = Self::preproc_directive(trimmed) {
                match directive {
                    PreprocKind::Endif => depth += 1,
                    PreprocKind::ElseElif => {
                        if depth == 0 {
                            self.view_mut().cursor.line = line_idx;
                            self.view_mut().cursor.col = 0;
                            self.clamp_cursor_col();
                            return;
                        }
                    }
                    PreprocKind::If => {
                        if depth == 0 {
                            self.view_mut().cursor.line = line_idx;
                            self.view_mut().cursor.col = 0;
                            self.clamp_cursor_col();
                            return;
                        }
                        depth -= 1;
                    }
                }
            }
        }
    }

    /// Classify a trimmed line as a preprocessor directive kind.
    pub(crate) fn preproc_directive(trimmed: &str) -> Option<PreprocKind> {
        if !trimmed.starts_with('#') {
            return None;
        }
        // Strip '#' and optional whitespace after it
        let after_hash = trimmed[1..].trim_start();
        if after_hash.starts_with("ifdef")
            || after_hash.starts_with("ifndef")
            || after_hash.starts_with("if ")
            || after_hash.starts_with("if\t")
            || after_hash == "if"
        {
            Some(PreprocKind::If)
        } else if after_hash.starts_with("else") || after_hash.starts_with("elif") {
            Some(PreprocKind::ElseElif)
        } else if after_hash.starts_with("endif") {
            Some(PreprocKind::Endif)
        } else {
            None
        }
    }

    /// `do` (diff obtain): in a diff view, replace the current line in the active
    /// window with the corresponding line from the other diff window.
    pub(crate) fn diff_obtain(&mut self, changed: &mut bool) {
        let (a_win, b_win) = match self.diff_window_pair {
            Some(pair) => pair,
            None => {
                self.message = "Not in diff mode".to_string();
                return;
            }
        };
        let active = self.active_window_id();
        let other = if active == a_win {
            b_win
        } else if active == b_win {
            a_win
        } else {
            self.message = "Current window is not part of a diff".to_string();
            return;
        };
        let cursor_line = self.view().cursor.line;
        // Get the diff status for the active window
        let diff_status = self
            .diff_results
            .get(&active)
            .and_then(|v| v.get(cursor_line))
            .cloned();
        match diff_status {
            Some(DiffLine::Same) => {
                self.message = "Line is the same in both files".to_string();
            }
            Some(DiffLine::Added) | Some(DiffLine::Removed) | Some(DiffLine::Padding) | None => {
                // Get the corresponding line from the other window
                // For simplicity, use the same line number from the other buffer
                if let Some(other_win) = self.windows.get(&other) {
                    let other_buf_id = other_win.buffer_id;
                    if let Some(other_state) = self.buffer_manager.get(other_buf_id) {
                        if cursor_line < other_state.buffer.len_lines() {
                            let other_line: String = other_state
                                .buffer
                                .content
                                .line(cursor_line)
                                .chars()
                                .collect();
                            // Replace the current line
                            let line_start = self.buffer().line_to_char(cursor_line);
                            let line_end = if cursor_line + 1 < self.buffer().len_lines() {
                                self.buffer().line_to_char(cursor_line + 1)
                            } else {
                                self.buffer().len_chars()
                            };
                            self.start_undo_group();
                            self.delete_with_undo(line_start, line_end);
                            self.insert_with_undo(line_start, &other_line);
                            self.finish_undo_group();
                            self.view_mut().cursor.col = 0;
                            self.clamp_cursor_col();
                            *changed = true;
                            self.compute_diff();
                        } else {
                            self.message = "No corresponding line in other file".to_string();
                        }
                    }
                }
            }
        }
    }

    /// `dp` (diff put): in a diff view, replace the corresponding line in the
    /// other diff window with the current line from the active window.
    pub(crate) fn diff_put(&mut self, changed: &mut bool) {
        let (a_win, b_win) = match self.diff_window_pair {
            Some(pair) => pair,
            None => {
                self.message = "Not in diff mode".to_string();
                return;
            }
        };
        let active = self.active_window_id();
        let other = if active == a_win {
            b_win
        } else if active == b_win {
            a_win
        } else {
            self.message = "Current window is not part of a diff".to_string();
            return;
        };
        let cursor_line = self.view().cursor.line;
        // Get the current line from the active buffer
        let current_line: String = self.buffer().content.line(cursor_line).chars().collect();
        // Replace the corresponding line in the other buffer
        if let Some(other_win) = self.windows.get(&other) {
            let other_buf_id = other_win.buffer_id;
            if let Some(other_state) = self.buffer_manager.get_mut(other_buf_id) {
                if cursor_line < other_state.buffer.len_lines() {
                    let line_start = other_state.buffer.line_to_char(cursor_line);
                    let line_end = if cursor_line + 1 < other_state.buffer.len_lines() {
                        other_state.buffer.line_to_char(cursor_line + 1)
                    } else {
                        other_state.buffer.len_chars()
                    };
                    other_state.buffer.delete_range(line_start, line_end);
                    other_state.buffer.insert(line_start, &current_line);
                    other_state.dirty = true;
                    *changed = true;
                    self.compute_diff();
                } else {
                    // Other buffer is shorter — append the line
                    let end = other_state.buffer.len_chars();
                    let needs_newline = end > 0 && other_state.buffer.content.char(end - 1) != '\n';
                    if needs_newline {
                        other_state.buffer.insert(end, "\n");
                    }
                    let end = other_state.buffer.len_chars();
                    other_state.buffer.insert(end, &current_line);
                    other_state.dirty = true;
                    *changed = true;
                    self.compute_diff();
                }
            }
        }
    }

    /// Apply an operator in blockwise mode (rectangle region).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_blockwise_operator(
        &mut self,
        operator: char,
        start_line: usize,
        end_line: usize,
        left_col: usize,
        right_col: usize,
        changed: &mut bool,
    ) {
        match operator {
            'd' => {
                // Delete the block region
                self.start_undo_group();
                let mut deleted_text = String::new();
                // Process lines in reverse to keep indices stable
                for line_idx in (start_line..=end_line).rev() {
                    let line_start = self.buffer().line_to_char(line_idx);
                    let line_len = self.buffer().line_len_chars(line_idx);
                    let text_len = if line_len > 0
                        && self.buffer().content.char(line_start + line_len - 1) == '\n'
                    {
                        line_len - 1
                    } else {
                        line_len
                    };
                    let from = left_col.min(text_len);
                    let to = (right_col + 1).min(text_len);
                    if from < to {
                        let del: String = self
                            .buffer()
                            .content
                            .slice((line_start + from)..(line_start + to))
                            .chars()
                            .collect();
                        deleted_text = del + "\n" + &deleted_text;
                        self.delete_with_undo(line_start + from, line_start + to);
                    }
                }
                let reg = self.active_register();
                self.set_delete_register(reg, deleted_text, false);
                self.clear_selected_register();
                self.view_mut().cursor.line = start_line;
                self.view_mut().cursor.col = left_col;
                self.clamp_cursor_col();
                self.finish_undo_group();
                *changed = true;
            }
            'y' => {
                // Yank the block region
                let mut yanked = String::new();
                for line_idx in start_line..=end_line {
                    let line_start = self.buffer().line_to_char(line_idx);
                    let line_len = self.buffer().line_len_chars(line_idx);
                    let text_len = if line_len > 0
                        && self.buffer().content.char(line_start + line_len - 1) == '\n'
                    {
                        line_len - 1
                    } else {
                        line_len
                    };
                    let from = left_col.min(text_len);
                    let to = (right_col + 1).min(text_len);
                    if from < to {
                        let chunk: String = self
                            .buffer()
                            .content
                            .slice((line_start + from)..(line_start + to))
                            .chars()
                            .collect();
                        yanked.push_str(&chunk);
                    }
                    yanked.push('\n');
                }
                let reg = self.active_register();
                self.set_yank_register(reg, yanked, false);
                self.clear_selected_register();
            }
            _ => {
                // For other operators (c, ~, u, U, etc.), fall back to charwise
                let start = self.buffer().line_to_char(start_line) + left_col;
                let end_char = self.buffer().line_to_char(end_line) + right_col + 1;
                let max = self.buffer().len_chars();
                self.apply_charwise_operator(operator, start, end_char.min(max), changed);
            }
        }
    }

    /// Try to parse and execute a range filter command like `1,5!sort` or `.!cmd`.
    /// Returns Some(action) if it matched, None otherwise.
    pub(crate) fn try_execute_filter_command(&mut self, cmd: &str) -> Option<EngineAction> {
        // Match patterns: N,M!cmd  or  .!cmd  or  .,.+N!cmd
        // Split on '!' — if there's a range before and a command after, it's a filter.
        let bang_pos = cmd.find('!')?;
        let range_str = &cmd[..bang_pos];
        let filter_cmd = cmd[bang_pos + 1..].trim();
        if filter_cmd.is_empty() || range_str.is_empty() {
            return None;
        }
        // Parse the range. Support: N,M  .,.+N  N  .  %
        let (start_line, end_line) = self.parse_simple_range(range_str)?;
        // Extract the text from the range
        let total_lines = self.buffer().len_lines();
        let start = start_line.min(total_lines.saturating_sub(1));
        let end = end_line.min(total_lines.saturating_sub(1));
        let mut lines_text = String::new();
        for i in start..=end {
            let line: String = self.buffer().content.line(i).chars().collect();
            lines_text.push_str(&line);
        }
        // Pipe through the command
        #[cfg(not(test))]
        let result = {
            use std::io::Write;
            let mut child = match crate::core::terminal::shell_cmd(filter_cmd)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    self.message = format!("Filter error: {}", e);
                    return Some(EngineAction::None);
                }
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(lines_text.as_bytes());
            }
            match child.wait_with_output() {
                Ok(output) => {
                    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    if !stderr.is_empty() && stdout.is_empty() {
                        self.message = format!("Filter error: {}", stderr.trim());
                        return Some(EngineAction::None);
                    }
                    let line_ending = self
                        .buffer_manager
                        .get(self.active_buffer_id())
                        .map(|s| s.line_ending)
                        .unwrap_or(crate::core::buffer_manager::LineEnding::LF);
                    filter_output_for_buffer(&stdout, line_ending)
                }
                Err(e) => {
                    self.message = format!("Filter error: {}", e);
                    return Some(EngineAction::None);
                }
            }
        };
        #[cfg(test)]
        let result = lines_text.clone(); // No-op in tests

        // Replace the range with the result
        let range_start = self.buffer().line_to_char(start);
        let range_end = if end + 1 < total_lines {
            self.buffer().line_to_char(end + 1)
        } else {
            self.buffer().len_chars()
        };
        self.start_undo_group();
        self.delete_with_undo(range_start, range_end);
        self.insert_with_undo(range_start, &result);
        self.finish_undo_group();
        self.view_mut().cursor.line = start;
        self.view_mut().cursor.col = 0;
        let line_count = result.lines().count();
        self.message = format!("{} lines filtered", line_count);
        Some(EngineAction::None)
    }

    /// Parse a simple line range like "1,5", ".", ".,.+3", "%".
    /// Returns 0-indexed (start_line, end_line).
    pub(crate) fn parse_simple_range(&self, range: &str) -> Option<(usize, usize)> {
        let current_line = self.view().cursor.line;
        let last_line = self.buffer().len_lines().saturating_sub(1);

        if range == "%" {
            return Some((0, last_line));
        }
        if range == "." {
            return Some((current_line, current_line));
        }

        if let Some((left, right)) = range.split_once(',') {
            let start = self.parse_line_addr(left.trim(), current_line, last_line)?;
            let end = self.parse_line_addr(right.trim(), current_line, last_line)?;
            Some((start, end))
        } else {
            let line = self.parse_line_addr(range.trim(), current_line, last_line)?;
            Some((line, line))
        }
    }

    /// Parse a single line address: number (1-indexed), ".", "$", ".+N", ".-N".
    pub(crate) fn parse_line_addr(&self, addr: &str, current: usize, last: usize) -> Option<usize> {
        if addr == "." {
            return Some(current);
        }
        if addr == "$" {
            return Some(last);
        }
        if let Some(offset) = addr.strip_prefix(".+") {
            let n: usize = offset.parse().ok()?;
            return Some((current + n).min(last));
        }
        if let Some(offset) = addr.strip_prefix(".-") {
            let n: usize = offset.parse().ok()?;
            return Some(current.saturating_sub(n));
        }
        // Plain number (1-indexed)
        let n: usize = addr.parse().ok()?;
        if n == 0 {
            return None;
        }
        Some((n - 1).min(last))
    }
}

/// A filter command's stdout, re-ended to match the buffer it replaces.
///
/// Windows tools (`sort.exe`, anything run through `cmd /C`) end their
/// output lines with `\r\n` even when fed `\n` lines; inserted verbatim
/// into an LF buffer that leaves a stray `\r` on every filtered line. The
/// buffer's own rope holds `\r\n` only for a CRLF buffer, so the output is
/// normalised to LF and then converted to the buffer's line ending.
fn filter_output_for_buffer(
    stdout: &str,
    line_ending: crate::core::buffer_manager::LineEnding,
) -> String {
    let lf = stdout.replace("\r\n", "\n");
    match line_ending {
        crate::core::buffer_manager::LineEnding::LF => lf,
        crate::core::buffer_manager::LineEnding::Crlf => lf.replace('\n', "\r\n"),
    }
}

#[cfg(test)]
mod filter_output_tests {
    use super::filter_output_for_buffer;
    use crate::core::buffer_manager::LineEnding;

    #[test]
    fn crlf_output_into_an_lf_buffer_loses_the_carriage_returns() {
        assert_eq!(
            filter_output_for_buffer("apple\r\nbanana\r\n", LineEnding::LF),
            "apple\nbanana\n"
        );
    }

    #[test]
    fn lf_output_into_a_crlf_buffer_gains_them() {
        assert_eq!(
            filter_output_for_buffer("apple\nbanana\n", LineEnding::Crlf),
            "apple\r\nbanana\r\n"
        );
        assert_eq!(
            filter_output_for_buffer("apple\r\nbanana\r\n", LineEnding::Crlf),
            "apple\r\nbanana\r\n"
        );
    }

    #[test]
    fn lf_output_into_an_lf_buffer_is_unchanged() {
        assert_eq!(filter_output_for_buffer("a\nb\n", LineEnding::LF), "a\nb\n");
    }
}
