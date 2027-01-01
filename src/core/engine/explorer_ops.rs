use super::*;
use crate::core::settings::ExplorerAction;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorerKeyResult {
    Consumed,
    Unfocused,
    FocusToolbar,
    Ignored,
}

/// Shortest gap between two rebuilds caused by filesystem events, so a
/// burst (a branch switch, a build) costs a few rebuilds per second at most.
const EXPLORER_FS_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(200);

/// How often folders without an OS watch are re-read.
const EXPLORER_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// How often open buffers are checked for having been deleted on disk when
/// no filesystem event prompts an earlier check.
const DELETED_FILE_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// Live-refresh state for the explorer tree.
///
/// The workspace root and every expanded folder get a non-recursive OS
/// watch (never a recursive one: large repositories exhaust OS watch
/// limits). A folder whose watch cannot be created is polled instead.
/// Events only mark the tree dirty; the rows are rebuilt at most once per
/// [`EXPLORER_FS_DEBOUNCE`] and replace the painted tree only when they
/// differ from what is shown.
#[derive(Debug, Default)]
pub struct ExplorerWatchState {
    /// Never create OS watches for explorer folders; poll them instead.
    pub force_poll: bool,
    /// How many times an external change actually replaced the rows.
    pub refresh_count: u64,
    /// Watched folders: the path as it appears in the rows, and its
    /// canonical form (what OS events report).
    watched: HashMap<PathBuf, PathBuf>,
    /// Folders that could not be watched and are polled instead.
    polled: HashSet<PathBuf>,
    /// A filesystem event touched a visible folder since the last rebuild.
    dirty: bool,
    last_refresh: Option<std::time::Instant>,
    last_poll: Option<std::time::Instant>,
    /// Open buffers whose file is missing on disk.
    deleted_buffers: HashSet<BufferId>,
    /// A filesystem event arrived; check open buffers for deletion on the
    /// next tick rather than waiting for the periodic check.
    deleted_check_pending: bool,
    last_deleted_check: Option<std::time::Instant>,
}

impl ExplorerWatchState {
    /// Whether a change at `path` can alter a watched or polled folder's
    /// listing: `path` is a direct child of one, or is one.
    fn covers(&self, path: &Path) -> bool {
        let known = |p: &Path| {
            self.watched.contains_key(p)
                || self.polled.contains(p)
                || self.watched.values().any(|c| c == p)
        };
        if known(path) {
            return true;
        }
        let Some(parent) = path.parent() else {
            return false;
        };
        if known(parent) {
            return true;
        }
        parent.canonicalize().is_ok_and(|c| known(&c))
    }
}

impl Engine {
    /// Deliver one filesystem event for `path` as if the OS watcher had
    /// reported it — the same entry point the watcher's own events take.
    pub fn explorer_inject_fs_event(&mut self, path: &Path) {
        self.explorer_note_fs_change(path);
    }

    /// Record that `path` was created, removed or renamed on disk.
    pub(crate) fn explorer_note_fs_change(&mut self, path: &Path) {
        self.explorer_watch.deleted_check_pending = true;
        if let Some(name) = path.file_name() {
            if explorer_is_excluded(&name.to_string_lossy(), &self.settings.explorer_exclude) {
                return;
            }
        }
        if self.explorer_watch.covers(path) {
            self.explorer_watch.dirty = true;
        }
    }

    /// Whether the open buffer `id`'s file has been deleted on disk.
    pub fn buffer_deleted_on_disk(&self, id: BufferId) -> bool {
        self.explorer_watch.deleted_buffers.contains(&id)
    }

    /// Add and remove OS watches so that exactly the root and the expanded
    /// folders currently in the rows are watched (or polled). Run by every
    /// rebuild, so expanding, collapsing, changing workspace and a watched
    /// folder disappearing all update the watch set.
    fn explorer_sync_watches(&mut self) {
        use notify::{RecursiveMode, Watcher};

        let desired: HashSet<PathBuf> = self
            .explorer_rows
            .iter()
            .filter(|r| r.is_dir && r.is_expanded && !r.is_placeholder)
            .map(|r| r.path.clone())
            .collect();

        let stale: Vec<PathBuf> = self
            .explorer_watch
            .watched
            .keys()
            .filter(|p| !desired.contains(*p))
            .cloned()
            .collect();
        for path in stale {
            if let Some(canonical) = self.explorer_watch.watched.remove(&path) {
                if let Some(watcher) = self.file_watcher.as_mut() {
                    let _ = watcher.unwatch(&canonical);
                }
            }
        }
        self.explorer_watch.polled.retain(|p| desired.contains(p));

        for path in desired {
            if self.explorer_watch.watched.contains_key(&path)
                || self.explorer_watch.polled.contains(&path)
            {
                continue;
            }
            let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
            let watched = !self.explorer_watch.force_poll
                && self
                    .file_watcher
                    .as_mut()
                    .is_some_and(|w| w.watch(&canonical, RecursiveMode::NonRecursive).is_ok());
            if watched {
                self.explorer_watch.watched.insert(path, canonical);
                // Anything that changed between reading this folder and
                // watching it is picked up by one more rebuild.
                self.explorer_watch.dirty = true;
            } else {
                self.explorer_watch.polled.insert(path);
            }
        }
    }

    /// Keep the explorer in step with the filesystem: sync watches, poll
    /// unwatched folders, and rebuild the rows when something changed.
    /// Returns `true` when the painted tree or a tab's label changed.
    pub(crate) fn explorer_tick_watch(&mut self) -> bool {
        let now = std::time::Instant::now();

        if !self.explorer_watch.polled.is_empty()
            && self
                .explorer_watch
                .last_poll
                .is_none_or(|t| now.duration_since(t) >= EXPLORER_POLL_INTERVAL)
        {
            self.explorer_watch.last_poll = Some(now);
            self.explorer_watch.dirty = true;
            self.explorer_watch.deleted_check_pending = true;
        }

        let mut redraw = self.tick_deleted_buffers(now);

        if self.explorer_watch.dirty
            && self
                .explorer_watch
                .last_refresh
                .is_none_or(|t| now.duration_since(t) >= EXPLORER_FS_DEBOUNCE)
        {
            self.explorer_watch.dirty = false;
            self.explorer_watch.last_refresh = Some(now);
            let before = self.explorer_rows.clone();
            self.explorer_rebuild_rows();
            if self.explorer_rows != before {
                self.explorer_watch.refresh_count += 1;
                redraw = true;
            }
        }
        redraw
    }

    /// Mark open buffers whose file was deleted on disk, and clear the mark
    /// when the file reappears. The buffer and its text are never touched.
    fn tick_deleted_buffers(&mut self, now: std::time::Instant) -> bool {
        let due = self.explorer_watch.deleted_check_pending
            || self
                .explorer_watch
                .last_deleted_check
                .is_none_or(|t| now.duration_since(t) >= DELETED_FILE_CHECK_INTERVAL);
        if !due {
            return false;
        }
        self.explorer_watch.deleted_check_pending = false;
        self.explorer_watch.last_deleted_check = Some(now);

        let mut changed = false;
        let mut reappeared: Vec<PathBuf> = Vec::new();
        let mut live: HashSet<BufferId> = HashSet::new();
        let candidates: Vec<(BufferId, PathBuf)> = self
            .buffer_manager
            .iter()
            .filter(|(_, s)| s.file_mtime.is_some())
            .filter_map(|(id, s)| Some((*id, s.file_path.clone()?)))
            .collect();
        for (id, path) in candidates {
            live.insert(id);
            let missing = matches!(
                std::fs::symlink_metadata(&path),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            );
            if missing {
                changed |= self.explorer_watch.deleted_buffers.insert(id);
            } else if self.explorer_watch.deleted_buffers.remove(&id) {
                changed = true;
                reappeared.push(path);
            }
        }
        self.explorer_watch
            .deleted_buffers
            .retain(|id| live.contains(id));
        for path in reappeared {
            // A recreated file is a new inode; the old watch died with it.
            self.watch_file(&path);
        }
        changed
    }

    pub fn explorer_rebuild_rows(&mut self) {
        let old_rows = std::mem::take(&mut self.explorer_rows);
        let (old_selected, old_scroll) = {
            let tree = self.explorer_tree.borrow();
            (
                tree.selected_path()
                    .and_then(|p| p.first())
                    .map(|&i| i as usize),
                tree.scroll_offset(),
            )
        };
        let root = self.cwd.clone();
        self.explorer_rows = build_explorer_rows(
            &root,
            &self.explorer_expanded,
            self.settings.show_hidden_files,
            self.settings.explorer_sort_case_insensitive,
            &self.settings.explorer_exclude,
        );
        if let Some((parent_dir, is_folder)) = self.explorer_new_entry_pending.clone() {
            match self
                .explorer_rows
                .iter()
                .position(|r| r.is_dir && r.path == parent_dir)
            {
                Some(parent_idx) => {
                    let insert_at = parent_idx + 1;
                    self.explorer_rows.insert(
                        insert_at,
                        ExplorerRow {
                            depth: self.explorer_rows[parent_idx].depth + 1,
                            name: String::new(),
                            // A sentinel, never a real target: every call
                            // site that could act on a row's `path` checks
                            // `is_placeholder` first instead of this value.
                            path: parent_dir.join("__new__"),
                            is_dir: is_folder,
                            is_expanded: false,
                            is_placeholder: true,
                        },
                    );
                }
                None => {
                    // The parent directory this entry was going to be
                    // created in doesn't resolve to a row (deleted,
                    // collapsed by a filter change, ...) — cancel instead
                    // of silently inserting the placeholder at the
                    // workspace root.
                    self.explorer_new_entry_pending = None;
                    self.message =
                        "New entry cancelled: its folder doesn't exist anymore".to_string();
                    self.explorer_tree.borrow_mut().cancel_editing();
                }
            }
        }
        self.explorer_resync_edit_path();
        self.explorer_sync_watches();

        // Keep the selection and the top visible row on the same paths; a
        // row that is gone resolves to its nearest remaining neighbour.
        let new_index: HashMap<(&Path, bool), usize> = self
            .explorer_rows
            .iter()
            .enumerate()
            .map(|(i, r)| ((r.path.as_path(), r.is_placeholder), i))
            .collect();
        let relocate = |old: usize| -> Option<usize> {
            let lookup = |i: usize| {
                old_rows
                    .get(i)
                    .and_then(|r| new_index.get(&(r.path.as_path(), r.is_placeholder)))
                    .copied()
            };
            (0..old_rows.len())
                .find_map(|d| lookup(old + d).or_else(|| lookup(old.checked_sub(d)?)))
        };
        let new_selected = old_selected
            .filter(|&i| i < old_rows.len())
            .and_then(relocate);
        let new_scroll = (old_scroll > 0 && old_scroll < old_rows.len())
            .then(|| relocate(old_scroll))
            .flatten();
        drop(new_index);

        let mut tree = self.explorer_tree.borrow_mut();
        if !tree.is_editing() {
            if let Some(idx) = new_selected {
                tree.set_selected_path(Some(vec![idx as u16]));
            }
        }
        if let Some(offset) = new_scroll {
            if offset != old_scroll {
                tree.set_scroll_offset(offset);
            }
        }
        // Indexed against the rows just built, not the host's copy (which
        // only catches up at the next paint).
        let selected = tree
            .selected_path()
            .and_then(|p| p.first())
            .map(|&i| i as usize);
        match selected {
            Some(idx) if idx >= self.explorer_rows.len() && !self.explorer_rows.is_empty() => {
                tree.set_selected_path(Some(vec![(self.explorer_rows.len() - 1) as u16]));
            }
            None if !self.explorer_rows.is_empty() => {
                tree.set_selected_path(Some(vec![0]));
            }
            _ => {}
        }
    }

    /// Re-point the open inline edit (if any) at whichever row index its
    /// identity — the placeholder row for a pending New File/Folder, or the
    /// real path for a rename — now occupies, after rows were just rebuilt.
    /// The edit is keyed by that identity, not by row index, so an entry
    /// inserted or removed above it mid-edit can never make a commit land
    /// on the wrong file.
    ///
    /// The `None` arm below is rename-only in practice: the caller (this
    /// function's own `explorer_rebuild_rows`) always inserts the
    /// placeholder row for a still-pending new entry before reaching here,
    /// or has already cleared `explorer_new_entry_pending` itself (with its
    /// own message) when the parent directory is gone — so a pending new
    /// entry's placeholder is always found. Only a rename's real path can
    /// legitimately resolve to nothing (the file was deleted out from under
    /// the edit), which is what the message below describes.
    fn explorer_resync_edit_path(&mut self) {
        if self.explorer_new_entry_pending.is_none() && self.explorer_rename_target.is_none() {
            return;
        }
        let idx = if self.explorer_new_entry_pending.is_some() {
            self.explorer_rows.iter().position(|r| r.is_placeholder)
        } else {
            let target = self.explorer_rename_target.as_ref().unwrap();
            self.explorer_rows.iter().position(|r| &r.path == target)
        };
        match idx {
            Some(idx) => {
                self.explorer_tree
                    .borrow_mut()
                    .update_edit_path(vec![idx as u16]);
            }
            None => {
                debug_assert!(
                    self.explorer_new_entry_pending.is_none(),
                    "a still-pending new entry's placeholder row must always \
                     be found -- see this function's doc"
                );
                self.explorer_new_entry_pending = None;
                self.explorer_rename_target = None;
                self.message = "Edit cancelled: the renamed file no longer exists".to_string();
                self.explorer_tree.borrow_mut().cancel_editing();
            }
        }
    }

    pub fn explorer_toggle_dir(&mut self, idx: usize) {
        if idx >= self.explorer_rows.len() || !self.explorer_rows[idx].is_dir {
            return;
        }
        let path = self.explorer_rows[idx].path.clone();
        if self.explorer_expanded.contains(&path) {
            self.explorer_expanded.remove(&path);
        } else {
            self.explorer_expanded.insert(path);
        }
        self.explorer_rebuild_rows();
    }

    pub fn explorer_reveal_active_file(&mut self) {
        // Prefer the canonicalized path (cached at open time by
        // `BufferState::with_file`) over the raw `file_path`: a file opened
        // via a relative CLI argument or a symlinked path keeps that raw
        // spelling in `file_path` forever, which `explorer_reveal_path`
        // would otherwise have to re-resolve from scratch every call.
        let state = self.active_buffer_state();
        let path = state
            .canonical_path
            .clone()
            .or_else(|| state.file_path.clone());
        if let Some(path) = path {
            self.explorer_reveal_path(&path);
        }
    }

    /// Collapse every expanded directory except the workspace root.
    /// The root row stays expanded — its immediate children remain visible —
    /// only *nested* expansions reset, so the whole tree doesn't vanish under
    /// one row.
    pub fn explorer_collapse_all(&mut self) {
        let root = self.cwd.clone();
        self.explorer_expanded.clear();
        self.explorer_expanded.insert(root);
        self.explorer_rebuild_rows();
    }

    /// Expand every ancestor of `target`, rebuild the flattened row list,
    /// select `target`'s row and scroll it into view. Every call site is an
    /// automatic "the active file/workspace changed" trigger (no distinct
    /// explicit "reveal" user command exists), so a no-op here when
    /// `explorer_auto_reveal` is off — VS Code's `explorer.autoReveal` —
    /// is sufficient to suppress all of them, with nothing to special-case.
    ///
    /// `target` is not assumed to already be absolute or canonical: the
    /// single most common real-world call path (`cd myrepo && vimcode
    /// src/main.rs`) hands this a path relative to `self.cwd`, and other
    /// callers may hand in a differently-spelled-but-equivalent absolute
    /// path (a symlinked launch path, `/tmp` vs `/private/tmp` on macOS). A
    /// literal `PathBuf` comparison against `self.cwd`/`explorer_rows`
    /// (which are always absolute, built by walking `self.cwd`) would
    /// silently fail to expand or select anything in either case, so this
    /// resolves `target` to an absolute path relative to `self.cwd` first,
    /// then additionally tries the canonicalized (symlink-resolved) form —
    /// falling back to the plain absolute join whenever canonicalization
    /// fails, e.g. the path doesn't exist on disk yet or this is a
    /// synthetic path in a test — so the common case never touches the
    /// filesystem and still works.
    pub fn explorer_reveal_path(&mut self, target: &Path) {
        if !self.settings.explorer_auto_reveal {
            return;
        }
        let root = self.cwd.clone();
        let absolute_target = if target.is_absolute() {
            target.to_path_buf()
        } else {
            root.join(target)
        };
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        let canonical_target = absolute_target
            .canonicalize()
            .unwrap_or_else(|_| absolute_target.clone());
        let rel = canonical_target
            .strip_prefix(&canonical_root)
            .ok()
            .or_else(|| absolute_target.strip_prefix(&root).ok());
        if let Some(rel) = rel {
            self.explorer_expanded.insert(root.clone());
            let mut accum = root.clone();
            for component in rel.parent().into_iter().flat_map(|p| p.components()) {
                accum.push(component);
                self.explorer_expanded.insert(accum.clone());
            }
        }
        self.explorer_rebuild_rows();
        let idx = rel
            .and_then(|rel| {
                self.explorer_rows
                    .iter()
                    .position(|r| r.path == root.join(rel))
            })
            .or_else(|| {
                self.explorer_rows
                    .iter()
                    .position(|r| r.path == absolute_target)
            });
        if let Some(idx) = idx {
            let mut tree = self.explorer_tree.borrow_mut();
            tree.set_selected_path(Some(vec![idx as u16]));
            tree.scroll_to_visible(idx, self.explorer_viewport_rows.get());
        }
    }

    pub fn explorer_activate_selected(&mut self) {
        let idx = match self.explorer_tree.borrow().selected_row_index() {
            Some(i) => i,
            None => return,
        };
        if idx >= self.explorer_rows.len() {
            return;
        }
        if self.explorer_rows[idx].is_dir {
            self.explorer_toggle_dir(idx);
        } else {
            let path = self.explorer_rows[idx].path.clone();
            self.open_file_in_tab(&path);
            self.explorer_has_focus = false;
        }
    }

    pub fn explorer_scroll(&mut self, delta: isize) {
        let viewport = self.explorer_viewport_rows.get();
        self.explorer_tree.borrow_mut().scroll_by(delta, viewport);
    }

    /// Handle a tree event originating from a mouse press.
    /// A left click toggles dirs / previews files; a double-click opens.
    /// Returns `true` if the event was consumed.
    pub fn handle_explorer_mouse_event(&mut self, event: quadraui::TreeEvent) -> bool {
        match event {
            quadraui::TreeEvent::RowClicked {
                ref path,
                button: quadraui::MouseButton::Left,
                ..
            } => {
                let idx = path[0] as usize;
                let Some(idx) = self.explorer_resolve_edit_before_acting_on(idx) else {
                    return true;
                };
                if self.explorer_rows[idx].is_dir {
                    self.explorer_toggle_dir(idx);
                } else {
                    let file_path = self.explorer_rows[idx].path.clone();
                    self.open_file_preview(&file_path);
                }
                true
            }
            other => self.dispatch_explorer_tree_event(other),
        }
    }

    pub fn dispatch_explorer_tree_event(&mut self, event: quadraui::TreeEvent) -> bool {
        use quadraui::TreeEvent;
        match event {
            TreeEvent::RowDoubleClicked { ref path } | TreeEvent::RowActivated { ref path } => {
                let idx = path[0] as usize;
                let Some(idx) = self.explorer_resolve_edit_before_acting_on(idx) else {
                    return true;
                };
                if self.explorer_rows[idx].is_dir {
                    self.explorer_toggle_dir(idx);
                } else {
                    let file_path = self.explorer_rows[idx].path.clone();
                    self.open_file_in_tab(&file_path);
                    self.explorer_has_focus = false;
                }
                true
            }
            // A chevron-zone click resolves to `RowToggleExpand`, a distinct
            // event from the `RowDoubleClicked` a label-zone double-click
            // produces. `explorer_toggle_dir` flips expanded -> collapsed and
            // back, so one click here toggles either direction, matching the
            // label's one-click arity both ways.
            TreeEvent::RowToggleExpand { ref path } => {
                let idx = path[0] as usize;
                if let Some(idx) = self.explorer_resolve_edit_before_acting_on(idx) {
                    if self.explorer_rows[idx].is_dir {
                        self.explorer_toggle_dir(idx);
                    }
                }
                true
            }
            TreeEvent::RowRenameCommitted { ref text, .. } => {
                self.explorer_finish_edit(text, true);
                true
            }
            TreeEvent::RowRenameCancelled { .. } => {
                self.explorer_cancel_pending_edit();
                true
            }
            // Selection, scroll, rename keystrokes, other buttons and context
            // menus: the tree host has already stored what they changed.
            _ => true,
        }
    }

    /// Whether `idx` is the row index an inline edit is currently open on —
    /// the placeholder row for a pending New File/Folder, or the row whose
    /// path matches `explorer_rename_target`. Out of range is never "the
    /// edited row".
    fn explorer_row_is_being_edited(&self, idx: usize) -> bool {
        let Some(row) = self.explorer_rows.get(idx) else {
            return false;
        };
        if row.is_placeholder {
            return self.explorer_new_entry_pending.is_some();
        }
        self.explorer_rename_target.as_deref() == Some(row.path.as_path())
    }

    /// A click/activation/toggle landed on row `idx`. If an inline edit is
    /// open on a *different* row, resolve it first (commit a valid name,
    /// cancel an empty or already-existing one) — "clicking elsewhere
    /// commits or cancels, then the click does its normal job" — and
    /// re-locate `idx`'s own path in case resolving shuffled the rows.
    /// Returns `None` when there is nothing left for the caller to act on:
    /// `idx` was out of range, the click landed on the row *being* edited
    /// (stays in edit, no further action), or the clicked path doesn't
    /// exist after resolving. Otherwise returns the (possibly new) index
    /// of the row the caller should act on — guaranteed in range and not a
    /// placeholder.
    fn explorer_resolve_edit_before_acting_on(&mut self, idx: usize) -> Option<usize> {
        if idx >= self.explorer_rows.len() || self.explorer_row_is_being_edited(idx) {
            return None;
        }
        if self.explorer_rows[idx].is_placeholder {
            // Can't happen alongside `explorer_row_is_being_edited` being
            // false for a placeholder row (that only holds while a new
            // entry is pending, which makes every placeholder row "the
            // edited row") — guarded anyway since a placeholder must never
            // be acted on.
            return None;
        }
        if self.explorer_tree.borrow().is_editing() {
            let target_path = self.explorer_rows[idx].path.clone();
            self.explorer_resolve_pending_edit();
            return self
                .explorer_rows
                .iter()
                .position(|r| r.path == target_path && !r.is_placeholder);
        }
        Some(idx)
    }

    /// Resolve whatever inline edit is open — a pending New File/Folder
    /// name, or an in-progress rename — exactly as a valid Enter would:
    /// commits a valid, non-conflicting name, and cancels (with a message)
    /// an empty or already-existing one. A no-op when nothing is open.
    /// Called whenever explorer focus is about to move to anything else
    /// (another row, the editor, another sidebar panel, the terminal),
    /// so losing focus resolves the box instead of leaving it open.
    pub fn explorer_resolve_pending_edit(&mut self) {
        if self.explorer_new_entry_pending.is_none() && self.explorer_rename_target.is_none() {
            return;
        }
        let text = self
            .explorer_tree
            .borrow()
            .editing_text()
            .unwrap_or_default()
            .to_string();
        self.explorer_finish_edit(&text, false);
        self.explorer_tree.borrow_mut().cancel_editing();
    }

    /// Common tail of every way an inline edit session ends other than
    /// Escape: an explicit Enter (`keep_open_on_conflict = true`, so an
    /// already-existing name leaves the box open with a message instead of
    /// discarding what the user typed), or losing focus / starting another
    /// edit (`keep_open_on_conflict = false`, which cancels outright).
    fn explorer_finish_edit(&mut self, new_text: &str, keep_open_on_conflict: bool) {
        let new_text = new_text.trim();
        if new_text.is_empty() {
            self.explorer_cancel_pending_edit();
            return;
        }

        if let Some((parent_dir, is_folder)) = self.explorer_new_entry_pending.clone() {
            let target = parent_dir.join(new_text);
            if target.exists() {
                self.message = format!("'{}' already exists", new_text);
                if keep_open_on_conflict {
                    self.explorer_rebuild_rows();
                    self.explorer_reopen_new_entry_edit(new_text, is_folder);
                } else {
                    self.explorer_cancel_pending_edit();
                }
                return;
            }
            self.explorer_new_entry_pending = None;
            if is_folder {
                let created = match std::fs::create_dir_all(&target) {
                    Ok(_) => {
                        self.message = format!("Created folder: {}", new_text);
                        true
                    }
                    Err(e) => {
                        self.message = format!("Error creating folder: {}", e);
                        false
                    }
                };
                self.explorer_rebuild_rows();
                if created {
                    self.explorer_select_row_at_path(&target);
                }
            } else if let Err(e) = target
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|_| std::fs::File::create(&target).map(|_| ()))
            {
                self.message = format!("Error creating file: {}", e);
                self.explorer_rebuild_rows();
            } else {
                self.message = format!("Created: {}", new_text);
                self.explorer_rebuild_rows();
                self.explorer_select_row_at_path(&target);
                self.open_file_in_tab(&target);
                self.explorer_has_focus = false;
            }
        } else if let Some(old_path) = self.explorer_rename_target.clone() {
            match self.rename_file(&old_path, new_text) {
                Ok(()) => {
                    self.explorer_rename_target = None;
                    self.message = format!("Renamed to '{}'", new_text);
                    self.explorer_rebuild_rows();
                    self.explorer_select_row_at_path(&old_path.with_file_name(new_text));
                }
                Err(e) if e == Self::rename_conflict_message(new_text) => {
                    self.message = e;
                    if keep_open_on_conflict {
                        // Keep the rename box open with what the user typed
                        // instead of discarding the edit session, so they
                        // can pick a different name without restarting
                        // rename. `explorer_rename_target` stays armed at
                        // `old_path` (the rename failed, so that row is
                        // still there under its old name) — no row-index
                        // bookkeeping needed.
                        self.explorer_rebuild_rows();
                        self.explorer_reopen_rename_edit(&old_path, new_text);
                    } else {
                        self.explorer_rename_target = None;
                        self.explorer_rebuild_rows();
                    }
                }
                Err(e) => {
                    self.explorer_rename_target = None;
                    self.message = e;
                    self.explorer_rebuild_rows();
                }
            }
        }
    }

    /// Select the row whose path is `path` and scroll it into view. A no-op
    /// when no row has that path. Rebuilds keep the selection on the same
    /// path, so an entry that vimcode itself just created or renamed needs
    /// this to become the selection instead of a neighbour.
    fn explorer_select_row_at_path(&mut self, path: &Path) {
        let Some(idx) = self
            .explorer_rows
            .iter()
            .position(|r| !r.is_placeholder && r.path == path)
        else {
            return;
        };
        let mut tree = self.explorer_tree.borrow_mut();
        if tree.is_editing() {
            return;
        }
        tree.set_selected_path(Some(vec![idx as u16]));
        tree.scroll_to_visible(idx, self.explorer_viewport_rows.get());
    }

    /// Re-open the inline edit box for a pending New File/Folder at its
    /// current row index, with `text` and the caret at its end — used after
    /// a name-already-exists conflict on Enter, once rows have already been
    /// rebuilt (so the placeholder row is definitely present).
    fn explorer_reopen_new_entry_edit(&mut self, text: &str, is_folder: bool) {
        let Some(idx) = self.explorer_rows.iter().position(|r| r.is_placeholder) else {
            return;
        };
        let placeholder = if is_folder {
            "New folder name..."
        } else {
            "New file name..."
        };
        let mut tree = self.explorer_tree.borrow_mut();
        tree.set_selected_path(Some(vec![idx as u16]));
        tree.start_editing(
            vec![idx as u16],
            text.to_string(),
            text.len(),
            None,
            Some(placeholder.to_string()),
        );
    }

    /// Re-open the inline rename box for `old_path` at its current row
    /// index, with `text` and the caret at its end — used after a
    /// name-already-exists conflict on Enter, once rows have already been
    /// rebuilt. A no-op if `old_path` doesn't resolve to any row.
    fn explorer_reopen_rename_edit(&mut self, old_path: &Path, text: &str) {
        let Some(idx) = self.explorer_rows.iter().position(|r| r.path == old_path) else {
            return;
        };
        self.explorer_tree.borrow_mut().start_editing(
            vec![idx as u16],
            text.to_string(),
            text.len(),
            None,
            None,
        );
    }

    /// Clear whatever inline edit's identity fields are set and rebuild
    /// rows so a placeholder row (if any) disappears. Leaves `self.message`
    /// alone — callers that want a message set it before calling this.
    fn explorer_cancel_pending_edit(&mut self) {
        self.explorer_new_entry_pending = None;
        self.explorer_rename_target = None;
        self.explorer_rebuild_rows();
    }

    pub fn dispatch_explorer_key(
        &mut self,
        key_name: &str,
        chr: Option<char>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> ExplorerKeyResult {
        if self.explorer_tree.borrow().is_editing() {
            if let Some(event) = self.dispatch_explorer_edit_key(key_name, chr, ctrl) {
                self.dispatch_explorer_tree_event(event);
            }
            return ExplorerKeyResult::Consumed;
        }

        // The explorer context menu's own advertised shortcuts
        // (`Engine::open_explorer_context_menu`) — checked ahead of the
        // plain-navigation table below since none of them collide with a
        // nav key (`j`/`k`/plain `Return`/…), so this never changes what
        // those already did.
        if let Some(result) = self.dispatch_explorer_menu_shortcut(key_name, chr, ctrl, shift, alt)
        {
            return result;
        }

        let viewport = self.explorer_viewport_rows.get();

        match key_name {
            "j" | "Down" => {
                self.explorer_tree
                    .borrow_mut()
                    .move_selection_by(1, viewport);
                ExplorerKeyResult::Consumed
            }
            "k" | "Up" => {
                self.explorer_tree
                    .borrow_mut()
                    .move_selection_by(-1, viewport);
                ExplorerKeyResult::Consumed
            }
            "Home" => {
                self.explorer_tree
                    .borrow_mut()
                    .move_selection_to_edge(quadraui::Edge::Start, viewport);
                ExplorerKeyResult::Consumed
            }
            "End" => {
                self.explorer_tree
                    .borrow_mut()
                    .move_selection_to_edge(quadraui::Edge::End, viewport);
                ExplorerKeyResult::Consumed
            }
            "Page_Up" | "PageUp" => {
                let step = viewport.saturating_sub(1).max(1) as isize;
                self.explorer_tree
                    .borrow_mut()
                    .move_selection_by(-step, viewport);
                ExplorerKeyResult::Consumed
            }
            "Page_Down" | "PageDown" => {
                let step = viewport.saturating_sub(1).max(1) as isize;
                self.explorer_tree
                    .borrow_mut()
                    .move_selection_by(step, viewport);
                ExplorerKeyResult::Consumed
            }
            "Return" | "KP_Enter" | "l" | "Right" => {
                self.explorer_activate_selected();
                if self.explorer_has_focus {
                    ExplorerKeyResult::Consumed
                } else {
                    ExplorerKeyResult::Unfocused
                }
            }
            "h" | "Left" => self.explorer_collapse_or_parent(),
            "Escape" | "q" => {
                self.explorer_has_focus = false;
                ExplorerKeyResult::Unfocused
            }
            _ => {
                if !ctrl {
                    if let Some(c) = chr {
                        if let Some(action) = self.settings.explorer_keys.resolve(c) {
                            return self.dispatch_explorer_crud(action);
                        }
                    }
                }
                ExplorerKeyResult::Ignored
            }
        }
    }

    /// The explorer tree's selection, as a `(path, is_dir)` pair — `None`
    /// when nothing is selected or the selected row is the inline-edit
    /// placeholder. The target every keyboard-only explorer action below
    /// acts on, exactly like `Engine::dispatch_explorer_crud`'s own
    /// selected-row fallback.
    fn explorer_selected_target(&self) -> Option<(PathBuf, bool)> {
        let idx = self
            .explorer_tree
            .borrow()
            .selected_row_index()
            .unwrap_or(0);
        self.explorer_rows
            .get(idx)
            .filter(|r| !r.is_placeholder)
            .map(|r| (r.path.clone(), r.is_dir))
    }

    /// Resolve a named-key or modifier-chord shortcut the explorer context
    /// menu advertises (`EXPLORER_MENU_SHORTCUTS`,
    /// `Engine::open_explorer_context_menu`) against the selected row, for
    /// when the explorer *tree* itself — not its context menu — has
    /// keyboard focus. `Some(_)` means the key was one of these and is
    /// fully handled; `None` lets the caller's own nav/CRUD table have it.
    ///
    /// Kept in sync with `crate::core::settings::EXPLORER_MENU_SHORTCUTS`
    /// by `tests::every_explorer_menu_shortcut_has_a_working_handler`,
    /// which drives each table row's exact chord through a live engine and
    /// checks the advertised action actually happened.
    fn dispatch_explorer_menu_shortcut(
        &mut self,
        key_name: &str,
        chr: Option<char>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> Option<ExplorerKeyResult> {
        // F2 — Rename; Delete — Delete. Plain named keys, no modifier.
        if !ctrl && !alt {
            match key_name {
                "F2" => return Some(self.dispatch_explorer_crud(ExplorerAction::Rename)),
                "Delete" => return Some(self.dispatch_explorer_crud(ExplorerAction::Delete)),
                _ => {}
            }
        }
        // Ctrl+Enter — open the selected file to the side. A no-op on a
        // directory, same as the menu's own "Open to the Side" row (file
        // rows only).
        if ctrl && !alt && key_name == "Return" {
            if let Some((path, false)) = self.explorer_selected_target() {
                self.open_editor_group(crate::core::window::SplitDirection::Vertical);
                let _ = self.open_file_with_mode(&path, crate::core::OpenMode::Permanent);
            }
            return Some(ExplorerKeyResult::Consumed);
        }
        let is_c = chr.is_some_and(|c| c.eq_ignore_ascii_case(&'c'));
        let is_r = chr.is_some_and(|c| c.eq_ignore_ascii_case(&'r'));
        let is_f = chr.is_some_and(|c| c.eq_ignore_ascii_case(&'f'));
        // Ctrl+Alt+R — reveal in the system file manager.
        if ctrl && alt && !shift && is_r {
            if let Some((path, _)) = self.explorer_selected_target() {
                self.reveal_in_file_manager(&path);
            }
            return Some(ExplorerKeyResult::Consumed);
        }
        // Shift+Alt+F — live-grep scoped to the target (its own folder, or
        // a file's parent).
        if !ctrl && alt && shift && is_f {
            if let Some((path, is_dir)) = self.explorer_selected_target() {
                let dir = self.explorer_action_dir(&path, is_dir);
                self.open_grep_picker_scoped(&dir);
            }
            return Some(ExplorerKeyResult::Consumed);
        }
        // Ctrl+Alt+C — copy the absolute path; Ctrl+Shift+Alt+C — copy the
        // cwd-relative path.
        if ctrl && alt && is_c {
            if let Some((path, _)) = self.explorer_selected_target() {
                self.explorer_copy_path(&path, shift);
            }
            return Some(ExplorerKeyResult::Consumed);
        }
        None
    }

    fn dispatch_explorer_edit_key(
        &mut self,
        key_name: &str,
        chr: Option<char>,
        ctrl: bool,
    ) -> Option<quadraui::TreeEvent> {
        use quadraui::{Key, Modifiers, NamedKey};

        let modifiers = Modifiers {
            ctrl,
            shift: false,
            alt: false,
            cmd: false,
        };
        let named = match key_name {
            "Return" | "KP_Enter" => Some(NamedKey::Enter),
            "Escape" => Some(NamedKey::Escape),
            "BackSpace" => Some(NamedKey::Backspace),
            "Delete" => Some(NamedKey::Delete),
            "Left" => Some(NamedKey::Left),
            "Right" => Some(NamedKey::Right),
            "Home" => Some(NamedKey::Home),
            "End" => Some(NamedKey::End),
            _ => None,
        };
        let mut tree = self.explorer_tree.borrow_mut();
        if let Some(named) = named {
            return tree.rename_key(&Key::Named(named), modifiers);
        }
        let c = chr?;
        if ctrl {
            return tree.rename_key(&Key::Char(c), modifiers);
        }
        if c.is_control() {
            return None;
        }
        tree.rename_insert(&c.to_string())
    }

    fn explorer_collapse_or_parent(&mut self) -> ExplorerKeyResult {
        let selected_idx = self.explorer_tree.borrow().selected_row_index();
        let idx = match selected_idx {
            Some(i) => i,
            None => {
                self.explorer_has_focus = false;
                self.activity_bar_focus_in_at(1);
                return ExplorerKeyResult::FocusToolbar;
            }
        };
        if idx >= self.explorer_rows.len() {
            self.explorer_has_focus = false;
            self.activity_bar_focus_in_at(1);
            return ExplorerKeyResult::FocusToolbar;
        }
        if self.explorer_rows[idx].is_dir && self.explorer_rows[idx].is_expanded {
            self.explorer_toggle_dir(idx);
            ExplorerKeyResult::Consumed
        } else {
            let target_depth = self.explorer_rows[idx].depth;
            if target_depth > 0 {
                let parent_idx = self.explorer_rows[..idx]
                    .iter()
                    .rposition(|r| r.depth < target_depth);
                if let Some(pi) = parent_idx {
                    let viewport = self.explorer_viewport_rows.get();
                    let mut tree = self.explorer_tree.borrow_mut();
                    tree.set_selected_path(Some(vec![pi as u16]));
                    tree.scroll_to_visible(pi, viewport);
                }
                ExplorerKeyResult::Consumed
            } else {
                self.explorer_has_focus = false;
                self.activity_bar_focus_in_at(1);
                ExplorerKeyResult::FocusToolbar
            }
        }
    }

    /// [`Self::dispatch_explorer_crud_on`] with no explicit target — acts
    /// on the tree's current selection, exactly as every caller of this
    /// name always has (a keyboard shortcut, the toolbar, the
    /// `ExplorerPanel` menu's own "New File"/"New Folder" rows, none of
    /// which have any row but the selection to go on).
    pub fn dispatch_explorer_crud(&mut self, action: ExplorerAction) -> ExplorerKeyResult {
        self.dispatch_explorer_crud_on(action, None)
    }

    /// Run an explorer CRUD action against `explicit_target` (the row a
    /// context menu was opened on) when given, instead of the tree's
    /// current selection — so a confirmed menu action always acts on the
    /// row the menu itself was opened on, even when a *different* row is
    /// selected (right-clicking empty space opens the menu for the
    /// workspace root; right-clicking a row never changes the selection).
    /// `None` preserves the old selected-row behaviour
    /// ([`Self::dispatch_explorer_crud`]'s only caller-visible contract).
    ///
    /// Rename and Delete are no-ops on the workspace root (`self.cwd`,
    /// the tree's own depth-0 row) — `open_explorer_context_menu` already
    /// omits both from the root's menu, but a keyboard shortcut
    /// (`F2`/`Delete`, or a single-letter `explorer_keys` binding) can
    /// still reach here with the root selected, so the guard lives here
    /// too rather than only in the menu.
    pub fn dispatch_explorer_crud_on(
        &mut self,
        action: ExplorerAction,
        explicit_target: Option<(PathBuf, bool)>,
    ) -> ExplorerKeyResult {
        // Starting a New File, New Folder or Rename while one is already
        // open first resolves the open one, exactly like a click elsewhere
        // would — never stacks a second edit session on top of the first.
        self.explorer_resolve_pending_edit();

        let idx = self
            .explorer_tree
            .borrow()
            .selected_row_index()
            .unwrap_or(0);
        let selected_row = self.explorer_rows.get(idx).filter(|r| !r.is_placeholder);

        // `target_row` is `(path, is_dir, row_index)` — `explicit_target`
        // when given (its row index is looked up fresh, since the
        // right-clicked row need not be the selected one), the selection
        // otherwise.
        let target_row: Option<(PathBuf, bool, usize)> = match explicit_target {
            Some((path, is_dir)) => {
                let row_idx = self
                    .explorer_rows
                    .iter()
                    .position(|r| !r.is_placeholder && r.path == path)
                    .unwrap_or(idx);
                Some((path, is_dir, row_idx))
            }
            None => selected_row.map(|r| (r.path.clone(), r.is_dir, idx)),
        };
        let cwd = self.cwd.clone();

        match action {
            ExplorerAction::NewFile | ExplorerAction::NewFolder => {
                let target_dir = match &target_row {
                    Some((path, true, _)) => path.clone(),
                    Some((path, false, _)) => path.parent().unwrap_or(&self.cwd).to_path_buf(),
                    None => self.cwd.clone(),
                };
                let is_folder = action == ExplorerAction::NewFolder;
                self.explorer_expanded.insert(target_dir.clone());
                self.explorer_new_entry_pending = Some((target_dir, is_folder));
                self.explorer_rebuild_rows();
                let insert_idx = self
                    .explorer_rows
                    .iter()
                    .position(|r| r.is_placeholder)
                    .unwrap_or(0);
                let tree_path = vec![insert_idx as u16];
                let placeholder = if is_folder {
                    "New folder name..."
                } else {
                    "New file name..."
                };
                let viewport = self.explorer_viewport_rows.get();
                let mut tree = self.explorer_tree.borrow_mut();
                tree.set_selected_path(Some(tree_path.clone()));
                // Expanding a previously-collapsed target folder can push
                // the new placeholder row below the visible viewport —
                // scroll it into view before focusing the edit box, so a
                // deep/collapsed target's name box is never off-screen.
                tree.scroll_to_visible(insert_idx, viewport);
                tree.start_editing(
                    tree_path,
                    String::new(),
                    0,
                    None,
                    Some(placeholder.to_string()),
                );
                drop(tree);
                // Starting the inline edit must grant engine-level explorer
                // focus regardless of what had focus a moment before — on
                // TUI, `route_focus_key` gates every panel arm (including
                // `Explorer`) on `sidebar_band_focused`, and a prior click
                // into the editor (`src/app/mouse_tabs.rs`'s
                // `clear_sidebar_focus`) can leave this flag stale-false
                // even while the explorer tree is visibly mid-edit.
                self.explorer_has_focus = true;
            }
            ExplorerAction::Delete => {
                if let Some((path, _, _)) = target_row {
                    if path != cwd {
                        self.confirm_delete_file(&path);
                    }
                }
            }
            ExplorerAction::Rename => {
                if let Some((target_path, _, row_idx)) = target_row {
                    if target_path != cwd {
                        let name = target_path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let stem_end = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
                        let tree_path = vec![row_idx as u16];
                        self.explorer_rename_target = Some(target_path);
                        self.explorer_tree.borrow_mut().start_editing(
                            tree_path,
                            name,
                            stem_end,
                            Some(0),
                            None,
                        );
                        // Same stale-focus hazard as the `NewFile`/`NewFolder`
                        // arm above — see its comment.
                        self.explorer_has_focus = true;
                    }
                }
            }
            ExplorerAction::MoveFile => {
                if let Some((path, _, _)) = target_row {
                    let root = self.cwd.clone();
                    self.start_move_file_dialog(&path, &root);
                }
            }
        }
        ExplorerKeyResult::Consumed
    }

    /// Activate a view-actions toolbar button by index: 0=New File,
    /// 1=New Folder, 2=Refresh, 3=Collapse All. Index 4 (the "..."
    /// overflow button) is deliberately not handled here — unlike the
    /// other four, it needs the click's pixel position to anchor the popup
    /// (see `Engine::open_explorer_overflow_menu`), so the caller
    /// (`render::explorer_toolbar_click_at`) opens it directly instead of
    /// routing through this index-only dispatch.
    pub fn explorer_activate_toolbar_action(&mut self, idx: usize) {
        match idx {
            0 => {
                self.dispatch_explorer_crud(ExplorerAction::NewFile);
            }
            1 => {
                self.dispatch_explorer_crud(ExplorerAction::NewFolder);
            }
            2 => self.explorer_needs_refresh = true,
            3 => self.explorer_collapse_all(),
            _ => {}
        }
    }
}

/// Stable `quadraui::WidgetId` strings for the Explorer header's
/// view-actions toolbar row — mirrors `source_control.rs`'s
/// `SC_BUTTON_IDS` convention. Index 4 is the "..." overflow menu button.
pub const EXPLORER_TOOLBAR_ACTION_IDS: [&str; 5] = [
    "explorer:new_file",
    "explorer:new_folder",
    "explorer:refresh",
    "explorer:collapse_all",
    "explorer:overflow",
];

impl Engine {
    /// Stable `quadraui::WidgetId` for Explorer toolbar button `idx`, or
    /// `None` if out of range.
    pub fn explorer_toolbar_action_id(idx: usize) -> Option<quadraui::WidgetId> {
        EXPLORER_TOOLBAR_ACTION_IDS
            .get(idx)
            .map(|s| quadraui::WidgetId::new(*s))
    }

    /// Inverse of [`Self::explorer_toolbar_action_id`].
    pub fn explorer_toolbar_action_index(id: &quadraui::WidgetId) -> Option<usize> {
        EXPLORER_TOOLBAR_ACTION_IDS
            .iter()
            .position(|s| *s == id.as_str())
    }
}

pub fn build_explorer_rows(
    root: &Path,
    expanded: &HashSet<PathBuf>,
    show_hidden: bool,
    case_insensitive: bool,
    exclude: &[String],
) -> Vec<ExplorerRow> {
    let mut out = Vec::new();
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| root.to_string_lossy().to_string());
    let root_expanded = expanded.contains(root);
    out.push(ExplorerRow {
        depth: 0,
        name: root_name.to_uppercase(),
        path: root.to_path_buf(),
        is_dir: true,
        is_expanded: root_expanded,
        is_placeholder: false,
    });
    if root_expanded {
        collect_explorer_rows(
            root,
            1,
            expanded,
            show_hidden,
            case_insensitive,
            exclude,
            &mut out,
        );
    }
    out
}

/// A single `**/name` (or bare `name`) glob from `Settings::explorer_exclude`
/// matched against an entry's bare file name — see that field's doc for why
/// only this form is supported. `name` may itself contain `*`/`?` wildcards
/// (e.g. `**/*.pyc`), matched case-sensitively via
/// [`explorer_glob_matches`].
///
/// Shared by every file-listing surface, not just the explorer tree: the
/// quick-open file picker ([`Engine::picker_populate_files`]), the ext-panel
/// `@file` completion walk and the netrw directory listing all filter through
/// this, so flipping `show_hidden_files` on by default can't leak
/// `.git/` internals into any of them.
///
/// [`Engine::picker_populate_files`]: super::Engine
pub(crate) fn explorer_is_excluded(entry_name: &str, exclude: &[String]) -> bool {
    exclude.iter().any(|pattern| {
        let pattern = pattern.strip_prefix("**/").unwrap_or(pattern.as_str());
        // A pattern with further internal `/` isn't a bare name and can
        // never match here (see the doc above) — skip it rather than
        // matching against a path segment it wasn't written for.
        if pattern.contains('/') {
            return false;
        }
        explorer_glob_matches(pattern, entry_name)
    })
}

/// [`explorer_is_excluded`] adapted for an `ignore::WalkBuilder` walk, for use
/// as a `filter_entry` predicate: excluded *directories* are pruned instead of
/// descended into and discarded.
///
/// The walk root (`depth() == 0`) is never excluded — otherwise opening a
/// project directory that happens to be named `.git` would yield an entirely
/// empty file list.
pub(crate) fn walk_entry_is_excluded(entry: &ignore::DirEntry, exclude: &[String]) -> bool {
    if entry.depth() == 0 {
        return false;
    }
    explorer_is_excluded(&entry.file_name().to_string_lossy(), exclude)
}

/// Anchored `*`/`?` glob match, e.g. `explorer_glob_matches("*.pyc", "a.pyc")`.
/// `*` matches any run of characters (including none), `?` matches exactly
/// one. No other glob syntax (character classes, brace expansion, `**`) is
/// recognized — deliberately minimal, since every default
/// `explorer_exclude` entry is a plain literal name.
///
/// This is a naive recursive backtracking matcher with textbook exponential
/// worst-case behaviour on adversarial patterns with many `*`s (e.g.
/// `"*a*a*a*a*b"` against a matching-prefix string with no trailing `b`).
/// `explorer_exclude` is user-configurable via `:set`, so a pathological
/// (if implausible) hand-entered pattern could stall directory listing.
/// Accepted for now given the trust boundary (local settings, not external
/// input) and the small size of every shipped default pattern; if this ever
/// grows beyond the current handful of literal globs, add a length/segment-
/// count guard or switch to a linear (e.g. two-pointer) matcher instead of
/// widening the recursion.
fn explorer_glob_matches(pattern: &str, name: &str) -> bool {
    fn matches(pattern: &[char], name: &[char]) -> bool {
        match pattern.first() {
            None => name.is_empty(),
            Some('*') => {
                matches(&pattern[1..], name) || (!name.is_empty() && matches(pattern, &name[1..]))
            }
            Some('?') => !name.is_empty() && matches(&pattern[1..], &name[1..]),
            Some(c) => name.first() == Some(c) && matches(&pattern[1..], &name[1..]),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    matches(&pattern, &name)
}

/// Ordering used to sort explorer entries: directories before files, then by
/// name (respecting `case_insensitive`). Takes the directory-ness and name
/// already resolved rather than a filesystem handle, so it never touches the
/// filesystem and is a total order by construction -- see `collect_explorer_rows`
/// for why that matters.
fn explorer_entry_cmp(
    a_is_dir: bool,
    a_name: &std::ffi::OsStr,
    b_is_dir: bool,
    b_name: &std::ffi::OsStr,
    case_insensitive: bool,
) -> std::cmp::Ordering {
    match (a_is_dir, b_is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => {
            if case_insensitive {
                let an = a_name.to_string_lossy().to_lowercase();
                let bn = b_name.to_string_lossy().to_lowercase();
                an.cmp(&bn)
            } else {
                a_name.cmp(b_name)
            }
        }
    }
}

fn collect_explorer_rows(
    dir: &Path,
    depth: usize,
    expanded: &HashSet<PathBuf>,
    show_hidden: bool,
    case_insensitive: bool,
    exclude: &[String],
    out: &mut Vec<ExplorerRow>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    // Decorate-sort-undecorate: resolve each entry's directory-ness exactly once,
    // before sorting, rather than inside the comparator. `DirEntry::path().is_dir()`
    // issues a fresh `stat()` (following symlinks) on every call, so calling it from
    // the comparator re-stats the same entries repeatedly over the life of the sort.
    // If the directory mutates concurrently -- or an entry disappears, which
    // `is_dir()` silently reports as `false` -- the same entry can answer `true`
    // early in the sort and `false` later, breaking the total order `sort_by`
    // requires and panicking. Precomputing the key makes the comparator pure
    // and total by construction, and this also reuses the same value for the row's
    // `is_dir` below instead of stat-ing again.
    let mut entries: Vec<(bool, std::fs::DirEntry)> = entries
        .filter_map(|e| e.ok())
        .map(|entry| {
            let is_dir = entry.path().is_dir();
            (is_dir, entry)
        })
        .collect();
    entries.sort_by(|(ad, a), (bd, b)| {
        explorer_entry_cmp(*ad, &a.file_name(), *bd, &b.file_name(), case_insensitive)
    });
    for (is_dir, entry) in entries {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && !show_hidden {
            continue;
        }
        if explorer_is_excluded(&name, exclude) {
            continue;
        }
        let is_expanded = is_dir && expanded.contains(&path);
        out.push(ExplorerRow {
            depth,
            name,
            path: path.clone(),
            is_dir,
            is_expanded,
            is_placeholder: false,
        });
        if is_expanded {
            collect_explorer_rows(
                &path,
                depth + 1,
                expanded,
                show_hidden,
                case_insensitive,
                exclude,
                out,
            );
        }
    }
}

#[cfg(test)]
mod explorer_sort_tests {
    use super::explorer_entry_cmp;
    use std::cmp::Ordering;
    use std::ffi::OsStr;

    // `explorer_entry_cmp` is the pure key comparator extracted from
    // `collect_explorer_rows`'s sort. Because it takes an already-resolved
    // `is_dir` bool instead of re-stat-ing the filesystem, it is total and
    // transitive by construction. Testing the comparator directly against
    // precomputed entries verifies this totality.

    #[derive(Clone, Copy)]
    struct Entry<'a> {
        is_dir: bool,
        name: &'a str,
    }

    fn cmp(a: Entry, b: Entry, case_insensitive: bool) -> Ordering {
        explorer_entry_cmp(
            a.is_dir,
            OsStr::new(a.name),
            b.is_dir,
            OsStr::new(b.name),
            case_insensitive,
        )
    }

    #[test]
    fn dirs_sort_before_files_regardless_of_name() {
        let dir = Entry {
            is_dir: true,
            name: "zzz",
        };
        let file = Entry {
            is_dir: false,
            name: "aaa",
        };
        assert_eq!(cmp(dir, file, false), Ordering::Less);
        assert_eq!(cmp(file, dir, false), Ordering::Greater);
    }

    #[test]
    fn same_kind_sorts_by_name() {
        let a = Entry {
            is_dir: false,
            name: "alpha.txt",
        };
        let b = Entry {
            is_dir: false,
            name: "beta.rs",
        };
        assert_eq!(cmp(a, b, false), Ordering::Less);
        assert_eq!(cmp(b, a, false), Ordering::Greater);
    }

    #[test]
    fn case_insensitive_flag_is_respected() {
        let upper = Entry {
            is_dir: false,
            name: "Beta.rs",
        };
        let lower = Entry {
            is_dir: false,
            name: "alpha.txt",
        };
        // Case-sensitive: uppercase 'B' (0x42) sorts before lowercase 'a' (0x61).
        assert_eq!(cmp(upper, lower, false), Ordering::Less);
        // Case-insensitive: "alpha" < "beta" alphabetically.
        assert_eq!(cmp(upper, lower, true), Ordering::Greater);
    }

    #[test]
    fn comparator_is_reflexive_and_total_over_a_fixture_set() {
        // The same entry, asked twice, must always answer consistently -- the
        // exact property the old fs-querying comparator violated when a
        // directory disappeared or changed kind mid-sort.
        let entries = [
            Entry {
                is_dir: true,
                name: "subdir",
            },
            Entry {
                is_dir: true,
                name: "another",
            },
            Entry {
                is_dir: false,
                name: "alpha.txt",
            },
            Entry {
                is_dir: false,
                name: "beta.rs",
            },
            Entry {
                is_dir: false,
                name: ".hidden",
            },
        ];

        for &a in &entries {
            // Reflexivity: an entry compares equal to itself.
            assert_eq!(cmp(a, a, false), Ordering::Equal);
            for &b in &entries {
                // Antisymmetry: swapping arguments reverses the ordering.
                assert_eq!(cmp(a, b, false), cmp(b, a, false).reverse());
                for &c in &entries {
                    // Transitivity: a<=b and b<=c implies a<=c.
                    if cmp(a, b, false) != Ordering::Greater
                        && cmp(b, c, false) != Ordering::Greater
                    {
                        assert_ne!(
                            cmp(a, c, false),
                            Ordering::Greater,
                            "transitivity violated for {:?}/{:?}/{:?}",
                            a.name,
                            b.name,
                            c.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn sorting_a_fixture_set_never_panics_and_is_stable_on_repeat() {
        // A direct stand-in for the original panic: run the real `sort_by`
        // (which detects and panics on non-total comparators) over a fixture
        // set repeatedly and assert the resulting order never changes, i.e.
        // the comparator behaves as a pure, total order across repeated calls
        // rather than drifting the way a live fs-stat comparator could.
        let mut entries = vec![
            Entry {
                is_dir: true,
                name: "subdir",
            },
            Entry {
                is_dir: true,
                name: "another",
            },
            Entry {
                is_dir: false,
                name: "alpha.txt",
            },
            Entry {
                is_dir: false,
                name: "beta.rs",
            },
        ];
        entries.sort_by(|a, b| cmp(*a, *b, false));
        let first_pass: Vec<&str> = entries.iter().map(|e| e.name).collect();

        for _ in 0..50 {
            entries.sort_by(|a, b| cmp(*a, *b, false));
            let this_pass: Vec<&str> = entries.iter().map(|e| e.name).collect();
            assert_eq!(this_pass, first_pass);
        }

        assert_eq!(
            first_pass,
            vec!["another", "subdir", "alpha.txt", "beta.rs"]
        );
    }
}

#[cfg(test)]
mod explorer_exclude_tests {
    use super::{build_explorer_rows, explorer_glob_matches, explorer_is_excluded};
    use std::collections::HashSet;

    #[test]
    fn glob_matches_literal_name() {
        assert!(explorer_glob_matches(".git", ".git"));
        assert!(!explorer_glob_matches(".git", ".gitignore"));
    }

    #[test]
    fn glob_matches_star_and_question_wildcards() {
        assert!(explorer_glob_matches("*.pyc", "foo.pyc"));
        assert!(explorer_glob_matches("*.pyc", ".pyc"));
        assert!(!explorer_glob_matches("*.pyc", "foo.pyx"));
        assert!(explorer_glob_matches("a?c", "abc"));
        assert!(!explorer_glob_matches("a?c", "ac"));
    }

    #[test]
    fn is_excluded_strips_the_leading_doublestar_slash() {
        let patterns = vec!["**/.git".to_string(), "**/Thumbs.db".to_string()];
        assert!(explorer_is_excluded(".git", &patterns));
        assert!(explorer_is_excluded("Thumbs.db", &patterns));
        assert!(!explorer_is_excluded(".gitignore", &patterns));
    }

    #[test]
    fn is_excluded_never_matches_a_pattern_with_further_internal_slashes() {
        // Documented limitation (see `explorer_is_excluded`'s doc): a
        // pattern that isn't a bare `**/name` never matches, rather than
        // matching against a path segment it wasn't written for.
        let patterns = vec!["**/sub/dir".to_string()];
        assert!(!explorer_is_excluded("dir", &patterns));
    }

    #[test]
    fn build_explorer_rows_shows_dotfiles_but_hides_excluded_names() {
        let dir = std::env::temp_dir().join(format!(
            "vc1545_explorer_ops_unit_{:?}",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".dotfile"), b"").unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join("plain.txt"), b"").unwrap();

        let mut expanded = HashSet::new();
        expanded.insert(dir.clone());
        let exclude = crate::core::settings::Settings::default().explorer_exclude;
        let rows = build_explorer_rows(&dir, &expanded, true, true, &exclude);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();

        assert!(
            names.contains(&".dotfile"),
            "dotfiles must show when show_hidden is true; got {names:?}"
        );
        assert!(
            names.contains(&"plain.txt"),
            "ordinary files must always show; got {names:?}"
        );
        assert!(
            !names.contains(&".git"),
            "'.git' must stay hidden via explorer_exclude even with show_hidden true; \
             got {names:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Asserts directly that the tree's first row is the workspace root name.
    /// Tests [`build_explorer_rows`], which every backend's `explorer_rows`
    /// field comes from via `Engine::explorer_rebuild_rows`. Backend-neutral
    /// by construction.
    #[test]
    fn build_explorer_rows_first_row_is_the_workspace_root_name() {
        let dir = std::env::temp_dir().join(format!(
            "vc1693_workspace_root_row_{:?}",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sibling.txt"), b"").unwrap();

        // Root collapsed (not in `expanded`): the workspace row must still
        // be the one and only row, not an empty list.
        let collapsed = build_explorer_rows(&dir, &HashSet::new(), false, false, &[]);
        let expected_name = dir.file_name().unwrap().to_string_lossy().to_uppercase();
        assert_eq!(
            collapsed.len(),
            1,
            "a collapsed root must paint exactly one row (itself), not its \
             children too; got {collapsed:?}"
        );
        assert_eq!(collapsed[0].depth, 0, "the workspace row is depth 0");
        assert!(collapsed[0].is_dir, "the workspace row is a directory");
        assert!(
            !collapsed[0].is_expanded,
            "a root not in `expanded` must paint as collapsed"
        );
        assert_eq!(
            collapsed[0].name, expected_name,
            "the workspace row's name must be the directory's own basename"
        );

        // Root expanded: still row 0, and real children now nest at depth 1.
        let mut expanded = HashSet::new();
        expanded.insert(dir.clone());
        let rows = build_explorer_rows(&dir, &expanded, false, false, &[]);
        assert_eq!(
            rows[0].depth, 0,
            "the workspace row stays row 0 once expanded"
        );
        assert_eq!(rows[0].name, expected_name);
        assert!(rows[0].is_expanded);
        assert!(
            rows.iter().skip(1).all(|r| r.depth >= 1),
            "every row below the workspace root must nest at least one \
             level deeper; got {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.name == "sibling.txt" && r.depth == 1),
            "the workspace root's direct child must nest at depth 1; got {rows:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `walk_entry_is_excluded`'s `depth() == 0` root exemption: a project
    /// directory literally named `.git` must not exclude itself — only a
    /// *nested* `.git` entry is pruned.
    #[test]
    fn walk_entry_is_excluded_exempts_only_the_walk_root() {
        use super::walk_entry_is_excluded;

        let dir = std::env::temp_dir().join(format!(
            "vc1545_walk_root_exempt_{:?}",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        // The walk root itself is named `.git` — matches a real project
        // directory checked out under that name.
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join(".git").join(".git")).unwrap();

        let exclude = crate::core::settings::Settings::default().explorer_exclude;
        let walk_root = dir.join(".git");
        let entries: Vec<ignore::DirEntry> = ignore::WalkBuilder::new(&walk_root)
            .hidden(false)
            .build()
            .filter_map(|e| e.ok())
            .collect();

        let root_entry = entries
            .iter()
            .find(|e| e.depth() == 0)
            .expect("walk must yield the root entry");
        assert_eq!(root_entry.file_name(), ".git");
        assert!(
            !walk_entry_is_excluded(root_entry, &exclude),
            "the walk root must never exclude itself, even when named '.git' \
             — otherwise a project directory named '.git' would list empty"
        );

        let nested_entry = entries
            .iter()
            .find(|e| e.depth() > 0 && e.file_name() == ".git")
            .expect("walk must yield the nested '.git' entry");
        assert!(
            walk_entry_is_excluded(nested_entry, &exclude),
            "a nested '.git' entry (depth > 0) must still be excluded"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod new_file_nested_path_tests {
    use super::*;

    /// New File with a name containing a path separator (typed as
    /// `nested/made.txt` into the tree's inline edit) must create the
    /// intermediate directory rather than failing with "No such file or
    /// directory" — `File::create` alone never creates parent
    /// directories.
    ///
    /// Drives `explorer_finish_edit` directly (private to this
    /// module) rather than through a `TreeController` event, the same
    /// way `explorer_exclude_tests` above reaches other private helpers
    /// in this file.
    #[test]
    fn new_file_with_nested_path_creates_parent_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2207_new_file_nested_path_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut engine = Engine::new_for_test();
        engine.explorer_new_entry_pending = Some((dir.clone(), false));
        engine.explorer_finish_edit("nested/made.txt", true);

        assert!(
            dir.join("nested").join("made.txt").exists(),
            "the nested file must be created, with its parent directory, \
             not fail silently; message was {:?}",
            engine.message
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod resync_and_placeholder_identity_tests {
    use super::*;

    /// `TreeHost::selected_row_index`/`explorer_rebuild_rows`'s own
    /// out-of-range clamp match each selected path against the tree host's
    /// *own* row cache (`TreeHost::set_rows`, normally kept in sync every
    /// frame by `render::populate_explorer_tree_controller`), not against
    /// `Engine::explorer_rows` directly. A bare engine test never paints a
    /// frame, so that cache stays empty and every selection looks
    /// out-of-range -- silently resetting to row 0 on every rebuild.
    /// Priming it once with `count` generously-sized dummy rows (indexed
    /// `[0]..[count]`, content irrelevant) keeps that clamp a no-op for the
    /// rest of the test, the same way a real paint cycle would.
    fn prime_tree_row_cache(engine: &Engine, count: usize) {
        let rows: Vec<quadraui::TreeRow> = (0..count)
            .map(|i| quadraui::TreeRow {
                path: vec![i as u16],
                indent: 0,
                icon: None,
                text: quadraui::StyledText::plain(String::new()),
                badge: None,
                is_expanded: None,
                decoration: Default::default(),
                edit: None,
            })
            .collect();
        engine.explorer_tree.borrow_mut().set_rows(rows);
    }

    /// An inline rename must stay pointed at the file it was opened on even
    /// when a row is inserted above it mid-edit (a sibling created on disk
    /// while the box is open, then a rebuild): `explorer_resync_edit_path`
    /// re-locates the edit by the renamed path's identity, not by its row
    /// index, and re-points the tree host's own selection/edit state
    /// (`TreeHost::update_edit_path`) to match.
    #[test]
    fn rename_edit_resyncs_to_correct_row_when_a_row_is_inserted_above_it() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2352_resync_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("bbb_target2352");
        std::fs::write(&target, "TARGET2352_CONTENT").unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        let before_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == target)
            .expect("the target file must have its own row");

        prime_tree_row_cache(&engine, 10);
        engine.explorer_rename_target = Some(target.clone());
        engine.explorer_tree.borrow_mut().start_editing(
            vec![before_idx as u16],
            "bbb_target2352".to_string(),
            "bbb_target2352".len(),
            None,
            None,
        );

        // A sibling that sorts before the target is created on disk, then
        // rows are rebuilt -- exactly what an auto-reveal or any other
        // rebuild trigger does while the rename box stays open.
        std::fs::write(dir.join("aaa_above2352"), "").unwrap();
        engine.explorer_rebuild_rows();

        let after_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == target)
            .expect("the target file must still have its own row");
        assert_ne!(
            before_idx, after_idx,
            "precondition: the inserted sibling must have actually shifted \
             the target's row index, or this test proves nothing"
        );
        assert_eq!(
            engine.explorer_rename_target.as_deref(),
            Some(target.as_path()),
            "the rename's identity must survive the rebuild"
        );
        assert!(
            engine.explorer_tree.borrow().is_editing(),
            "the rename must still be open after the rebuild"
        );
        assert_eq!(
            engine.explorer_tree.borrow().selected_path(),
            Some(&vec![after_idx as u16]),
            "the tree host's own edit/selection path must be re-pointed at \
             the target's new row index, not left at its stale one"
        );

        // Committing now must rename the real target, not whatever row
        // happens to sit at the stale pre-rebuild index.
        engine.explorer_finish_edit("renamed2352", true);
        assert!(
            dir.join("renamed2352").is_file(),
            "the target must be renamed to the committed name"
        );
        assert!(
            !dir.join("bbb_target2352").exists(),
            "the target's old name must no longer exist"
        );
        assert!(
            dir.join("aaa_above2352").exists(),
            "the unrelated sibling inserted above the target must be \
             untouched by the rename"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pending New File box open elsewhere in the same folder inserts a
    /// placeholder row whose `path` is the same sentinel (`<dir>/__new__`)
    /// a *real* file literally named `__new__` would have. Deleting the
    /// real file must target its own row — guarded by `is_placeholder`,
    /// not by path equality — never the placeholder's.
    #[test]
    fn delete_action_targets_the_real_row_even_when_a_placeholder_shares_its_sentinel_path() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2352_delete_real_dunder_new_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real_dunder_new = dir.join("__new__");
        std::fs::write(&real_dunder_new, "REAL_DUNDER_NEW_CONTENT").unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        prime_tree_row_cache(&engine, 10);

        // Open (and leave open) a New File box elsewhere in the folder --
        // its placeholder row's `path` is the exact same sentinel path as
        // the real file above.
        engine.explorer_new_entry_pending = Some((dir.clone(), false));
        engine.explorer_rebuild_rows();
        let placeholder_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.is_placeholder)
            .expect("the pending New File must have inserted a placeholder row");
        assert_eq!(
            engine.explorer_rows[placeholder_idx].path, real_dunder_new,
            "precondition: the placeholder's sentinel path collides with \
             the real file's path, or this test proves nothing"
        );

        let real_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == real_dunder_new && !r.is_placeholder)
            .expect("the real file must have its own, non-placeholder row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![real_idx as u16]));

        engine.dispatch_explorer_crud(ExplorerAction::Delete);

        assert_eq!(
            engine.pending_delete.as_deref(),
            Some(real_dunder_new.as_path()),
            "Delete must target the real file's own path, not the \
             placeholder's"
        );
        // Starting Delete resolves the still-open, empty New File box first
        // (`dispatch_explorer_crud`'s own doc), discarding it rather than
        // creating a file literally named `__new__`.
        assert!(
            engine.explorer_new_entry_pending.is_none(),
            "the pending New File box must have been resolved before acting \
             on Delete"
        );
        assert!(
            real_dunder_new.exists(),
            "confirm_delete_file only stages the deletion (`pending_delete`) \
             -- the real file itself must still exist on disk until a \
             confirmation actually runs"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod issue_2354_explorer_menu_shortcut_tests {
    use super::*;

    /// See `resync_and_placeholder_identity_tests::prime_tree_row_cache`'s
    /// own doc — duplicated here rather than shared across sibling test
    /// modules (Rust test-`mod`s are private to each other).
    fn prime_tree_row_cache(engine: &Engine, count: usize) {
        let rows: Vec<quadraui::TreeRow> = (0..count)
            .map(|i| quadraui::TreeRow {
                path: vec![i as u16],
                indent: 0,
                icon: None,
                text: quadraui::StyledText::plain(String::new()),
                badge: None,
                is_expanded: None,
                decoration: Default::default(),
                edit: None,
            })
            .collect();
        engine.explorer_tree.borrow_mut().set_rows(rows);
    }

    /// One scratch directory containing one extensionless file (so a
    /// rename's stem pre-selection covers the whole name — see
    /// `explorer_inline_edit_paste`'s identical fixture doc in
    /// `tui_main/app_on_tui_tests.rs`), with the explorer open, populated,
    /// focused, and that file selected.
    fn engine_with_one_file_selected(tag: &str) -> (Engine, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2354_shortcut_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("target");
        std::fs::write(&file, "hi").unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        prime_tree_row_cache(&engine, engine.explorer_rows.len());
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == file)
            .expect("the file must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![idx as u16]));
        engine.explorer_has_focus = true;
        (engine, file)
    }

    /// Every row `crate::core::settings::EXPLORER_MENU_SHORTCUTS` lists
    /// must both (a) resolve to a real `Engine::dispatch_explorer_menu_shortcut`
    /// arm and (b) actually run the action the menu names, against the
    /// selected file — not just return `Consumed` without doing anything.
    /// This test parses each row's own shortcut text into the
    /// modifiers/key it describes and drives it directly, so a table row
    /// added without a matching dispatch arm (or with one that claims the
    /// chord but does the wrong thing) fails here immediately.
    #[test]
    fn every_explorer_menu_shortcut_has_a_working_handler() {
        for (action, shortcut) in crate::core::settings::EXPLORER_MENU_SHORTCUTS {
            let (mut engine, file) = engine_with_one_file_selected(action);
            let (key_name, chr, ctrl, shift, alt): (&str, Option<char>, bool, bool, bool) =
                match *shortcut {
                    "F2" => ("F2", None, false, false, false),
                    "Delete" => ("Delete", None, false, false, false),
                    "Ctrl+Enter" => ("Return", None, true, false, false),
                    "Ctrl+Alt+R" => ("", Some('r'), true, false, true),
                    "Shift+Alt+F" => ("", Some('F'), false, true, true),
                    "Ctrl+Alt+C" => ("", Some('c'), true, false, true),
                    "Ctrl+Shift+Alt+C" => ("", Some('c'), true, true, true),
                    other => panic!(
                        "EXPLORER_MENU_SHORTCUTS lists {action:?} -> {other:?}, which \
                         this test's parser doesn't recognise -- add a case here (and \
                         a matching arm in `Engine::dispatch_explorer_menu_shortcut`) \
                         before shipping it"
                    ),
                };

            let result = engine.dispatch_explorer_menu_shortcut(key_name, chr, ctrl, shift, alt);
            assert_eq!(
                result,
                Some(ExplorerKeyResult::Consumed),
                "the menu advertises {shortcut:?} for {action:?}, but no \
                 `dispatch_explorer_menu_shortcut` arm claimed it"
            );

            match *action {
                "open_side" => assert_eq!(
                    engine.editor_groups.len(),
                    2,
                    "{action}: {shortcut} must open a second editor group"
                ),
                "reveal" => assert!(
                    engine.pending_platform_actions.iter().any(|a| matches!(
                        a,
                        crate::core::engine::PendingPlatformAction::Reveal(p) if p == &file
                    )),
                    "{action}: {shortcut} must queue a Reveal for the selected file"
                ),
                "find_in_folder" => assert!(
                    engine.picker_open,
                    "{action}: {shortcut} must open the scoped grep picker"
                ),
                "copy_path" => assert_eq!(
                    engine.message,
                    format!("Copied: {}", file.display()),
                    "{action}: {shortcut} must copy the absolute path"
                ),
                "copy_relative_path" => assert_eq!(
                    engine.message,
                    format!("Copied: {}", engine.copy_relative_path(&file)),
                    "{action}: {shortcut} must copy the cwd-relative path"
                ),
                "rename" => assert_eq!(
                    engine.explorer_rename_target.as_deref(),
                    Some(file.as_path()),
                    "{action}: {shortcut} must start renaming the selected file"
                ),
                "delete" => assert_eq!(
                    engine.pending_delete.as_deref(),
                    Some(file.as_path()),
                    "{action}: {shortcut} must stage the selected file for deletion"
                ),
                other => panic!(
                    "EXPLORER_MENU_SHORTCUTS lists an action ({other:?}) this test \
                     doesn't know how to verify -- add a case above before shipping it"
                ),
            }

            let _ = std::fs::remove_dir_all(file.parent().unwrap());
        }
    }

    /// `dispatch_explorer_crud_on`'s `explicit_target` must win over the
    /// tree's own selection for New File/New Folder/Rename — the fix for
    /// the context menu acting on whatever row happened to be selected
    /// instead of the row it was opened on (right-clicking empty space
    /// opens the workspace root's menu without moving the selection off
    /// whatever row it was already on).
    #[test]
    fn dispatch_explorer_crud_on_uses_the_explicit_target_not_the_stale_selection() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2354_explicit_target_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        prime_tree_row_cache(&engine, engine.explorer_rows.len());
        let sub_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == sub)
            .expect("'sub' must have its own row");
        // The tree's selection stays on "sub" -- exactly what an
        // empty-space right-click (`render::route_tree_empty_space_context_menu`)
        // leaves it at, since it never touches the selection.
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![sub_idx as u16]));

        engine.dispatch_explorer_crud_on(ExplorerAction::NewFile, Some((dir.clone(), true)));
        engine.explorer_finish_edit("made.txt", true);

        assert!(
            dir.join("made.txt").is_file(),
            "New File must land in the explicit target (the workspace \
             root the menu was opened on), not the stale selection"
        );
        assert!(
            !sub.join("made.txt").exists(),
            "New File must not land inside the stale selection ('sub')"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rename and Delete must be no-ops on the workspace root — both via
    /// the tree's own selection (a keyboard shortcut can reach the root
    /// row even though the menu itself never offers either there).
    #[test]
    fn rename_and_delete_are_no_ops_on_the_workspace_root() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2354_root_noop_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_rebuild_rows();
        prime_tree_row_cache(&engine, engine.explorer_rows.len());
        // Row 0 is always the workspace root (`build_explorer_rows`).
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![0]));

        engine.dispatch_explorer_crud(ExplorerAction::Rename);
        assert!(
            engine.explorer_rename_target.is_none(),
            "Rename must be a no-op on the workspace root"
        );
        assert!(
            !engine.explorer_tree.borrow().is_editing(),
            "Rename must not open an inline edit box for the workspace root"
        );

        engine.dispatch_explorer_crud(ExplorerAction::Delete);
        assert!(
            engine.pending_delete.is_none(),
            "Delete must be a no-op on the workspace root"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
