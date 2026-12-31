use super::*;
use crate::core::local_history;

/// Stable `quadraui::WidgetId` strings for the SC action-button toolbar,
/// in button-index order: 0=Commit, 1=Push, 2=Pull, 3=Sync. Shared by the
/// `render::sc_button_toolbar` adapter and the click/hover hit-test so the
/// id↔index mapping has a single source of truth.
pub const SC_BUTTON_IDS: [&str; 4] = ["sc:commit", "sc:push", "sc:pull", "sc:sync"];

// ─── SC panel section indices ─────────────────────────────────────────────
//
// The SC panel's sections are addressed positionally by call sites throughout
// the codebase. Section indices are absolute into the `Sidebar`'s
// section list — they do not shift when a section is hidden.
// `Sidebar::set_section_visible` keeps indices stable and simply
// skips invisible sections when rendering and when cycling focus.

/// Merge Changes — unmerged (conflicted) paths. Only visible when the
/// working tree actually has a conflict.
pub const SC_SECTION_MERGE: usize = 0;
/// Staged Changes — index-side changes.
pub const SC_SECTION_STAGED: usize = 1;
/// Changes — working-tree (unstaged + untracked) changes.
pub const SC_SECTION_CHANGES: usize = 2;
/// Worktrees — only visible when there are linked worktrees.
pub const SC_SECTION_WORKTREES: usize = 3;
/// Recent Commits.
pub const SC_SECTION_LOG: usize = 4;
/// Number of SC panel sections (the width of `Engine::sc_sections_expanded`).
pub const SC_SECTION_COUNT: usize = 5;

pub enum ScKeyResult {
    Consumed,
    Unfocused,
    /// h/Left from the SC panel moved focus to the activity bar at the Git row.
    FocusActivityBar,
}

impl Engine {
    // ─── Source Control ────────────────────────────────────────────────────────

    /// Refresh SC panel synchronously: re-run `git status`, `git worktree
    /// list`, `git rev-list --count` (ahead/behind), and `git log -20`.
    /// Four subprocesses — on a non-trivial workspace this takes ~1 s.
    /// Use [`sc_refresh_async`] from the GUI poll loops to avoid blocking
    /// the main thread; call this variant only from places that already
    /// expect the refresh to have completed before returning (e.g. right
    /// after a stage/unstage where the sidebar must reflect the new
    /// state immediately).
    pub fn sc_refresh(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        self.sc_file_statuses = git::status_detailed(&dir);
        self.sc_worktrees = git::worktree_list(&dir);
        let (ahead, behind) = git::ahead_behind(&dir);
        self.sc_ahead = ahead;
        self.sc_behind = behind;
        self.sc_log = git::git_log(&dir, 20);
        self.invalidate_explorer_indicators();
    }

    /// Spawn a background thread that runs the same four `git`
    /// subprocesses as [`sc_refresh`] and delivers the snapshot back
    /// via `sc_refresh_rx`. Subsequent calls are no-ops while a
    /// previous refresh is still in flight, so the main thread can
    /// call this as often as a polling loop wants without stacking
    /// up threads. The UI poll loop should call [`poll_sc_refresh`]
    /// each tick to drain the channel and apply the snapshot.
    pub fn sc_refresh_async(&mut self) {
        if self.sc_refresh_in_flight {
            return;
        }
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.sc_refresh_rx = Some(rx);
        self.sc_refresh_in_flight = true;
        std::thread::spawn(move || {
            let statuses = git::status_detailed(&dir);
            let worktrees = git::worktree_list(&dir);
            let (ahead, behind) = git::ahead_behind(&dir);
            let log = git::git_log(&dir, 20);
            let _ = tx.send((statuses, worktrees, ahead, behind, log));
        });
    }

    /// Check whether the background `sc_refresh_async` thread has
    /// delivered a snapshot and, if so, apply it to the engine state.
    /// Returns `true` only when the applied snapshot actually differs
    /// from what was already cached, so the UI redraws exactly when
    /// there is new content to show.
    pub fn poll_sc_refresh(&mut self) -> bool {
        let Some(ref rx) = self.sc_refresh_rx else {
            return false;
        };
        let result = rx.try_recv();
        match result {
            Ok((statuses, worktrees, ahead, behind, log)) => {
                self.sc_refresh_rx = None;
                self.sc_refresh_in_flight = false;
                let changed = statuses != self.sc_file_statuses
                    || worktrees != self.sc_worktrees
                    || ahead != self.sc_ahead
                    || behind != self.sc_behind
                    || log != self.sc_log;
                self.sc_file_statuses = statuses;
                self.sc_worktrees = worktrees;
                self.sc_ahead = ahead;
                self.sc_behind = behind;
                self.sc_log = log;
                if changed {
                    self.invalidate_explorer_indicators();
                }
                changed
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // Thread dropped the tx without sending — treat as done.
                self.sc_refresh_rx = None;
                self.sc_refresh_in_flight = false;
                false
            }
        }
    }

    /// Files shown in SC section `section`, in panel order.
    ///
    /// The three file sections partition `sc_file_statuses` cleanly:
    /// a conflicted path always carries `staged == unstaged == None`
    /// (see [`git::FileStatus::unmerged`]), so it appears in Merge
    /// Changes and nowhere else.
    pub fn sc_section_files(&self, section: usize) -> Vec<git::FileStatus> {
        self.sc_file_statuses
            .iter()
            .filter(|f| match section {
                SC_SECTION_MERGE => f.is_unmerged(),
                SC_SECTION_STAGED => f.staged.is_some(),
                SC_SECTION_CHANGES => f.unstaged.is_some(),
                _ => false,
            })
            .cloned()
            .collect()
    }

    /// Number of files in SC section `section`.
    pub fn sc_section_file_count(&self, section: usize) -> usize {
        self.sc_file_statuses
            .iter()
            .filter(|f| match section {
                SC_SECTION_MERGE => f.is_unmerged(),
                SC_SECTION_STAGED => f.staged.is_some(),
                SC_SECTION_CHANGES => f.unstaged.is_some(),
                _ => false,
            })
            .count()
    }

    /// True when the working tree has at least one merge conflict — the
    /// condition that makes the Merge Changes section visible. A
    /// conflict-free repo therefore still renders exactly two file
    /// sections, matching VS Code.
    pub fn sc_has_conflicts(&self) -> bool {
        self.sc_file_statuses.iter().any(|f| f.is_unmerged())
    }

    /// Stage or unstage the currently selected SC item.
    /// If the cursor is on a section header (idx == usize::MAX):
    ///   - STAGED header → unstage all
    ///   - CHANGES header → stage all
    ///   - MERGE CHANGES header → nothing (see below)
    ///
    /// **staging a conflicted file from the panel**: `git add` on a
    /// conflicted path is exactly how git marks the conflict resolved, so
    /// this stays allowed, but only as a *deliberate* per-file action taken
    /// from the Merge Changes section (and it reports "Marked resolved: …"
    /// so the user knows that is what happened). The header-level bulk
    /// "stage all" is deliberately **not** wired up for Merge Changes:
    /// before this fix conflicted files were mislabelled into the ordinary
    /// staged/unstaged sections and a bulk stage silently marked every
    /// conflict resolved with the markers still in the files.
    pub fn sc_stage_selected(&mut self) {
        let (section, idx) = self.sc_selected_from_sidebar_system();
        // Section header: bulk operation
        if idx == usize::MAX {
            match section {
                SC_SECTION_STAGED => self.sc_unstage_all(),
                SC_SECTION_CHANGES => self.sc_stage_all(),
                SC_SECTION_MERGE => {
                    self.message = "Merge Changes: stage a conflicted file individually to \
                                    mark it resolved"
                        .to_string();
                }
                _ => {}
            }
            return;
        }
        // Use git repo root so paths from `git status` (relative to git root) work
        // correctly even when cwd is a sub-directory.
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let files = self.sc_section_files(section);
        match section {
            SC_SECTION_STAGED => {
                // Staged section: unstage the selected file
                if let Some(f) = files.get(idx) {
                    let path = f.path.clone();
                    match git::unstage_path(&dir, &path) {
                        Ok(()) => {}
                        Err(e) => self.message = format!("unstage: {e}"),
                    }
                }
            }
            SC_SECTION_CHANGES => {
                // Unstaged/untracked section: stage the selected file
                if let Some(f) = files.get(idx) {
                    let path = f.path.clone();
                    match git::stage_path(&dir, &path) {
                        Ok(()) => {}
                        Err(e) => self.message = format!("stage: {e}"),
                    }
                }
            }
            SC_SECTION_MERGE => {
                // Conflicted file: `git add` marks it resolved. Deliberate
                // and explicitly reported — see this function's doc.
                if let Some(f) = files.get(idx) {
                    let path = f.path.clone();
                    match git::stage_path(&dir, &path) {
                        Ok(()) => self.message = format!("Marked resolved: {path}"),
                        Err(e) => self.message = format!("resolve: {e}"),
                    }
                }
            }
            _ => {}
        }
        self.sc_refresh();
    }

    /// Stage all unstaged/untracked files, excluding conflicted paths.
    pub fn sc_stage_all(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let paths: Vec<String> = self
            .sc_file_statuses
            .iter()
            .filter(|f| f.unstaged.is_some() && !f.is_unmerged())
            .map(|f| f.path.clone())
            .collect();
        if paths.is_empty() {
            if self.sc_has_conflicts() {
                self.message =
                    "Nothing to stage — resolve the conflicts in Merge Changes first".to_string();
            }
        } else if let Err(e) = git::stage_paths(&dir, &paths) {
            self.message = format!("stage all: {e}");
        }
        self.sc_refresh();
    }

    /// Unstage all staged files.
    pub fn sc_unstage_all(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let _ = git::unstage_all(&dir);
        self.sc_refresh();
    }

    /// Whether a discard/revert should try to save a copy to local
    /// history first: the setting is on, storage is available on this
    /// build, and at least one entry is actually kept
    /// (`'localhistorymaxentries'` isn't `0`). When this is `false`, a
    /// capture attempt would always be a no-op, so callers skip it
    /// entirely — including the second, "can't be recovered"
    /// confirmation, which only makes sense when a copy was possible.
    pub(crate) fn local_history_active(&self) -> bool {
        let cfg = self.local_history_config();
        cfg.enabled && cfg.dir.is_some() && cfg.max_entries > 0
    }

    /// Copy the current on-disk text of every path in `abs_paths` into
    /// local history with [`local_history::Reason::BeforeDiscard`],
    /// before it is discarded or reverted. Returns the paths (as given)
    /// whose capture failed: too large for `'localhistorymaxfilesize'`,
    /// not valid UTF-8, or a write error. A path that doesn't currently
    /// exist on disk has nothing to capture and is silently skipped, not
    /// reported as a failure. Call only behind [`Self::local_history_active`]
    /// — otherwise every path would be reported as failed.
    ///
    /// When `commit` is `false`, this only checks capturability (size,
    /// UTF-8) and never writes to the store — used for the first pass, so
    /// a user who cancels the second "can't be recovered" dialog never
    /// finds the *capturable* files already written to history while
    /// nothing was actually discarded. Call again with `commit: true`
    /// (once the check came back empty, or the user chose "Discard
    /// Anyway") to actually persist the ones that can be captured.
    pub(crate) fn capture_before_discard(
        &self,
        abs_paths: &[PathBuf],
        commit: bool,
    ) -> Vec<PathBuf> {
        let cfg = self.local_history_config();
        let mut failed = Vec::new();
        for path in abs_paths {
            let Ok(metadata) = std::fs::metadata(path) else {
                // Doesn't exist (or isn't readable) — nothing to capture.
                continue;
            };
            if metadata.len() > cfg.max_file_size {
                failed.push(path.clone());
                continue;
            }
            if !commit {
                // UTF-8 check only — no need to read the content twice
                // when the commit pass will read it again right after.
                if std::fs::read_to_string(path).is_err() {
                    failed.push(path.clone());
                }
                continue;
            }
            let Ok(content) = std::fs::read_to_string(path) else {
                failed.push(path.clone());
                continue;
            };
            if local_history::record(&cfg, path, &content, local_history::Reason::BeforeDiscard)
                .is_err()
            {
                failed.push(path.clone());
            }
        }
        failed
    }

    /// Display paths for `paths` (absolute), for the "can't be recovered"
    /// dialog body: relative to `self.cwd` when possible (same as
    /// [`Self::local_history_hint_path`]), so that e.g. `a/mod.rs` and
    /// `b/mod.rs` aren't both flattened to the indistinguishable `mod.rs`.
    fn display_names(&self, paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| self.local_history_hint_path(p))
            .collect()
    }

    /// `:LocalHistory {path}` argument for `abs_path`: relative to
    /// `self.cwd` when possible, so it resolves the same way
    /// `open_local_history_picker`'s own argument parsing does even when
    /// `self.cwd` sits below the repo root; the absolute path otherwise.
    fn local_history_hint_path(&self, abs_path: &Path) -> String {
        abs_path
            .strip_prefix(&self.cwd)
            .unwrap_or(abs_path)
            .display()
            .to_string()
    }

    /// Post-discard status message for the repo-relative `discarded`
    /// paths: names the file(s) and, for those a copy was actually kept
    /// of, how to get the work back via `:LocalHistory`. `uncaptured`
    /// holds the absolute paths whose copy could not be saved (the user
    /// discarded them via "Discard Anyway"); they get no restore hint.
    /// Empty when nothing was discarded, so a no-op discard-all doesn't
    /// clobber an unrelated status message.
    fn discard_result_message(
        &self,
        dir: &Path,
        discarded: &[String],
        uncaptured: &[PathBuf],
    ) -> String {
        let Some(first) = discarded.first() else {
            return String::new();
        };
        let active = self.local_history_active();
        let is_captured = |p: &String| active && !uncaptured.contains(&dir.join(p));
        match discarded.len() {
            1 => {
                let name = first.rsplit('/').next().unwrap_or(first);
                if is_captured(first) {
                    let hint = self.local_history_hint_path(&dir.join(first));
                    format!("Discarded {name} (:LocalHistory {hint} to restore)")
                } else {
                    format!("Discarded {name}")
                }
            }
            n => {
                let lost: Vec<String> = discarded
                    .iter()
                    .filter(|p| !is_captured(p))
                    .map(|p| self.local_history_hint_path(&dir.join(p)))
                    .collect();
                if !active || lost.len() == n {
                    format!("Discarded {n} files")
                } else if lost.is_empty() {
                    format!("Discarded {n} files (restore each with :LocalHistory {{path}})")
                } else {
                    format!(
                        "Discarded {n} files (restore each with :LocalHistory {{path}}; no copy kept of: {})",
                        lost.join(", ")
                    )
                }
            }
        }
    }

    /// Second confirmation shown when one or more files about to be
    /// discarded could not be copied to local history — `names` are
    /// their display names. Cancelling leaves everything untouched;
    /// confirming resumes the original discard via `pending_sc_discard_force`.
    fn show_discard_uncapturable_dialog(&mut self, names: &[String]) {
        self.show_dialog(
            "confirm_sc_discard_uncapturable",
            "Discard Changes",
            vec![
                format!("Could not save a copy of: {}.", names.join(", ")),
                "These changes cannot be recovered if you discard them.".to_string(),
            ],
            vec![
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
                DialogButton {
                    label: "Discard Anyway".into(),
                    hotkey: 'd',
                    action: "discard".into(),
                },
            ],
        );
    }

    /// Discard all unstaged working-tree changes (called after dialog
    /// confirmation, or after the second "can't be recovered"
    /// confirmation via `pending_sc_discard_force`).
    ///
    /// Conflicted paths are excluded — resolving a conflict is an explicit,
    /// per-file action from the Merge Changes section.
    pub fn sc_discard_all_unstaged(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let paths: Vec<String> = self
            .sc_file_statuses
            .iter()
            .filter(|f| {
                !f.is_unmerged() && matches!(f.unstaged, Some(k) if k != git::StatusKind::Untracked)
            })
            .map(|f| f.path.clone())
            .collect();
        let forced = matches!(&self.pending_sc_discard_force, Some(p) if p.is_empty());
        if forced {
            self.pending_sc_discard_force = None;
        }
        let mut uncaptured = Vec::new();
        if self.local_history_active() {
            let abs_paths: Vec<PathBuf> = paths.iter().map(|p| dir.join(p)).collect();
            // Check-only pass first: a cancel on the second dialog must
            // leave no history entries behind, not just skip the
            // uncapturable ones.
            let failed = self.capture_before_discard(&abs_paths, false);
            if !failed.is_empty() && !forced {
                self.pending_sc_discard_force = Some(String::new());
                let names = self.display_names(&failed);
                self.show_discard_uncapturable_dialog(&names);
                return;
            }
            uncaptured = self.capture_before_discard(&abs_paths, true);
        }
        match git::discard_paths(&dir, &paths) {
            Ok(()) => {
                if !paths.is_empty() {
                    self.message = self.discard_result_message(&dir, &paths, &uncaptured);
                }
            }
            Err(e) => self.message = format!("discard all: {e}"),
        }
        // Reload buffers whose files were just discarded, since the editor
        // would otherwise show stale rope contents and `git_diff` hunks —
        // but only those: a buffer with unsaved edits to a file
        // that wasn't in `paths` must be left alone.
        self.reload_discarded_buffers_from_disk(&dir, &paths);
        self.sc_refresh();
    }

    /// Show a confirmation dialog before discarding all unstaged changes.
    pub fn sc_confirm_discard_all(&mut self) {
        // A stale force flag left behind by a second-confirmation dialog
        // that didn't go through Cancel or "Discard Anyway" (e.g. replaced
        // by another dialog) must not silently skip this discard's own
        // uncapturable-files check.
        self.pending_sc_discard_force = None;
        self.pending_sc_discard = Some(String::new()); // empty = all
        let second_line = if self.local_history_active() {
            "A copy will be kept in local history.".to_string()
        } else {
            "This cannot be undone.".to_string()
        };
        self.show_dialog(
            "confirm_sc_discard",
            "Discard Changes",
            vec!["Discard ALL unstaged changes?".to_string(), second_line],
            vec![
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
                DialogButton {
                    label: "Discard All".into(),
                    hotkey: 'd',
                    action: "discard".into(),
                },
            ],
        );
    }

    /// Run `git pull` and show the result as a status message.
    pub fn sc_pull(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        match git::pull(&dir) {
            Ok(msg) => {
                self.message = if msg.is_empty() {
                    "Already up to date.".to_string()
                } else {
                    msg
                };
            }
            Err(e) => {
                if git::is_ssh_auth_error(&e) {
                    self.sc_show_passphrase_dialog("pull");
                } else {
                    self.message = format!("pull: {}", e);
                }
            }
        }
        self.sc_refresh();
    }

    /// Run `git fetch` and show the result as a status message.
    pub fn sc_fetch(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        match git::fetch(&dir) {
            Ok(msg) => {
                self.message = if msg.is_empty() {
                    "Fetched.".to_string()
                } else {
                    msg
                };
            }
            Err(e) => {
                if git::is_ssh_auth_error(&e) {
                    self.sc_show_passphrase_dialog("fetch");
                } else {
                    self.message = format!("fetch: {}", e);
                }
            }
        }
        self.sc_refresh();
    }

    /// Run `git push` and show the result as a status message.
    pub fn sc_push(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        match git::push(&dir) {
            Ok(msg) => {
                self.message = if msg.is_empty() {
                    "Pushed.".to_string()
                } else {
                    msg
                };
            }
            Err(e) => {
                if git::is_ssh_auth_error(&e) {
                    self.sc_show_passphrase_dialog("push");
                } else {
                    self.message = format!("push: {}", e);
                }
            }
        }
        self.sc_refresh();
    }

    /// Show an SSH passphrase dialog for a failed remote git operation.
    pub(crate) fn sc_show_passphrase_dialog(&mut self, op: &str) {
        self.pending_git_remote_op = Some(op.to_string());
        let mut dialog = Dialog {
            tag: "ssh_passphrase".to_string(),
            title: "SSH Key Passphrase".to_string(),
            body: vec!["Enter passphrase for SSH key (leave empty if none):".to_string()],
            buttons: vec![
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
                DialogButton {
                    label: "OK".into(),
                    hotkey: '\0',
                    action: "ok".into(),
                },
            ],
            selected: 1,
            input: Some(DialogInput {
                label: "Passphrase".into(),
                value: String::new(),
                is_password: true,
            }),
        };
        // Suppress hotkeys — input dialog uses printable chars for typing.
        dialog.buttons[0].hotkey = '\0';
        dialog.buttons[1].hotkey = '\0';
        self.dialog = Some(dialog);
    }

    /// Commit all staged changes with the current commit message.
    pub fn sc_do_commit(&mut self) {
        let msg = self.sc_commit_message.trim().to_string();
        if msg.is_empty() {
            self.message = "Commit message is empty".to_string();
            return;
        }
        let dir = self.cwd.clone();
        match git::commit(&dir, &msg) {
            Ok(out) => {
                // Use first line only — multi-line output would corrupt the status bar
                let first_line = out.lines().next().unwrap_or("Committed.");
                self.message = first_line.to_string();
                self.sc_commit_message.clear();
                self.sc_commit_cursor = 0;
                self.sc_commit_input_active = false;
            }
            Err(e) => self.message = format!("commit: {}", e),
        }
        self.sc_refresh();
    }

    /// Handle a key when the commit message input row is active.
    pub fn handle_sc_commit_input_key(
        &mut self,
        key: &str,
        ctrl: bool,
        unicode: Option<char>,
    ) -> bool {
        // Clamp cursor in case message was modified externally.
        let len = self.sc_commit_message.len();
        if self.sc_commit_cursor > len {
            self.sc_commit_cursor = len;
        }

        match key {
            "Return" | "KP_Enter" => {
                if ctrl {
                    self.sc_do_commit();
                } else {
                    self.sc_commit_message.insert(self.sc_commit_cursor, '\n');
                    self.sc_commit_cursor += 1;
                }
                true
            }
            "Escape" => {
                self.sc_commit_input_active = false;
                true
            }
            "BackSpace" => {
                if self.sc_commit_cursor > 0 {
                    // Find the previous char boundary.
                    let prev = self.sc_commit_message[..self.sc_commit_cursor]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.sc_commit_message.remove(prev);
                    self.sc_commit_cursor = prev;
                }
                true
            }
            "Delete" => {
                if self.sc_commit_cursor < self.sc_commit_message.len() {
                    self.sc_commit_message.remove(self.sc_commit_cursor);
                }
                true
            }
            "Left" => {
                if self.sc_commit_cursor > 0 {
                    let prev = self.sc_commit_message[..self.sc_commit_cursor]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.sc_commit_cursor = prev;
                }
                true
            }
            "Right" => {
                if self.sc_commit_cursor < self.sc_commit_message.len() {
                    let ch = self.sc_commit_message[self.sc_commit_cursor..]
                        .chars()
                        .next()
                        .unwrap();
                    self.sc_commit_cursor += ch.len_utf8();
                }
                true
            }
            "Home" => {
                // Move to start of current line.
                let before = &self.sc_commit_message[..self.sc_commit_cursor];
                self.sc_commit_cursor = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
                true
            }
            "End" => {
                // Move to end of current line.
                let after = &self.sc_commit_message[self.sc_commit_cursor..];
                self.sc_commit_cursor += after.find('\n').unwrap_or(after.len());
                true
            }
            "Up" => {
                // Move cursor up one line (same column if possible).
                let before = &self.sc_commit_message[..self.sc_commit_cursor];
                let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
                let col = self.sc_commit_cursor - line_start;
                if line_start > 0 {
                    // There is a previous line.
                    let prev_line_end = line_start - 1; // the '\n'
                    let prev_before = &self.sc_commit_message[..prev_line_end];
                    let prev_line_start = prev_before.rfind('\n').map(|i| i + 1).unwrap_or(0);
                    let prev_line_len = prev_line_end - prev_line_start;
                    self.sc_commit_cursor = prev_line_start + col.min(prev_line_len);
                }
                true
            }
            "Down" => {
                // Move cursor down one line (same column if possible).
                let before = &self.sc_commit_message[..self.sc_commit_cursor];
                let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
                let col = self.sc_commit_cursor - line_start;
                let after = &self.sc_commit_message[self.sc_commit_cursor..];
                if let Some(nl) = after.find('\n') {
                    let next_line_start = self.sc_commit_cursor + nl + 1;
                    let rest = &self.sc_commit_message[next_line_start..];
                    let next_line_len = rest.find('\n').unwrap_or(rest.len());
                    self.sc_commit_cursor = next_line_start + col.min(next_line_len);
                }
                true
            }
            _ => {
                if ctrl {
                    // Ctrl+V paste from system clipboard.
                    if unicode == Some('v') || unicode == Some('V') || key == "v" {
                        if let Some(text) = self.clipboard_read.as_ref().and_then(|cb| cb().ok()) {
                            self.sc_commit_message
                                .insert_str(self.sc_commit_cursor, &text);
                            self.sc_commit_cursor += text.len();
                            return true;
                        }
                    }
                    // Ctrl+A = select all / move to start, Ctrl+E = move to end
                    if unicode == Some('a') || key == "a" {
                        self.sc_commit_cursor = 0;
                        return true;
                    }
                    if unicode == Some('e') || key == "e" {
                        self.sc_commit_cursor = self.sc_commit_message.len();
                        return true;
                    }
                    false
                } else if let Some(ch) = unicode {
                    self.sc_commit_message.insert(self.sc_commit_cursor, ch);
                    self.sc_commit_cursor += ch.len_utf8();
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Activate an SC action button by index: 0=Commit, 1=Push, 2=Pull, 3=Sync.
    pub fn sc_activate_button(&mut self, idx: usize) {
        match idx {
            0 => self.sc_do_commit(),
            1 => self.sc_push(),
            2 => self.sc_pull(),
            3 => self.sc_sync(),
            _ => {}
        }
    }

    /// Pull, then push (VSCode-style "Sync Changes").
    pub fn sc_sync(&mut self) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        match git::pull(&dir) {
            Ok(_) => match git::push(&dir) {
                Ok(msg) => {
                    self.message = format!("sync: {}", msg.lines().next().unwrap_or("done"));
                }
                Err(e) => {
                    self.message = format!("sync push failed: {}", e.lines().next().unwrap_or(&e));
                }
            },
            Err(e) => {
                self.message = format!("sync pull failed: {}", e.lines().next().unwrap_or(&e));
            }
        }
        self.sc_refresh();
    }

    /// Handle a key when a button row button has keyboard focus.
    pub(crate) fn handle_sc_button_key(&mut self, key: &str, btn: usize) -> bool {
        match key {
            "h" | "Left" => {
                self.sc_button_focused = Some(btn.saturating_sub(1));
                true
            }
            "l" | "Right" => {
                self.sc_button_focused = Some((btn + 1).min(3));
                true
            }
            "Return" | "Enter" | " " => {
                self.sc_activate_button(btn);
                true
            }
            // Drop back to file list without leaving the panel.
            "j" | "k" | "Tab" | "Escape" => {
                self.sc_button_focused = None;
                true
            }
            // Fully exit SC panel.
            "q" => {
                self.sc_set_focus(false);
                true
            }
            _ => true,
        }
    }

    /// Discard working-tree changes for the selected unstaged file
    /// (called after dialog confirmation, or after the second "can't be
    /// recovered" confirmation via `pending_sc_discard_force`).
    pub fn sc_discard_file(&mut self, path: &str) {
        let dir = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let forced = matches!(&self.pending_sc_discard_force, Some(p) if p == path);
        if forced {
            self.pending_sc_discard_force = None;
        }
        let mut uncaptured = Vec::new();
        if self.local_history_active() {
            let abs_path = dir.join(path);
            let failed = self.capture_before_discard(std::slice::from_ref(&abs_path), false);
            if !failed.is_empty() && !forced {
                self.pending_sc_discard_force = Some(path.to_string());
                let names = self.display_names(&failed);
                self.show_discard_uncapturable_dialog(&names);
                return;
            }
            uncaptured = self.capture_before_discard(std::slice::from_ref(&abs_path), true);
        }
        match git::discard_path(&dir, path) {
            Ok(()) => {
                // If this file is currently open in a buffer,
                // reload from disk so the editor reflects the post-
                // discard state. Without the reload, the buffer keeps
                // the pre-discard content + stale git_diff hunks and
                // the diff-peek popup offers to stage changes that no
                // longer exist. Mirrors the pattern in
                // `Engine::diff_peek_revert`.
                if let Some(bid) = self.buffer_manager.find_by_path(path) {
                    self.reload_buffer_from_disk(bid);
                }
                self.message = self.discard_result_message(
                    &dir,
                    std::slice::from_ref(&path.to_string()),
                    &uncaptured,
                );
            }
            Err(e) => self.message = format!("discard: {e}"),
        }
        self.sc_refresh();
    }

    /// Reload a single buffer's contents from disk — through the undo
    /// tree like any other reload, so `u` can bring a discarded change
    /// back instead of it vanishing the moment the watcher or this panel
    /// notices the file changed — and refresh its git-diff cache.
    /// Silent no-op if the buffer has no file path or the read fails (the
    /// caller typically logs its own message).
    fn reload_buffer_from_disk(&mut self, bid: crate::core::engine::BufferId) {
        let undoreload = self.settings.undoreload;
        let local_history = self.local_history_config();
        let Some(state) = self.buffer_manager.get_mut(bid) else {
            return;
        };
        if state.reload_from_disk(undoreload, &local_history).is_err() {
            return;
        }
        self.refresh_git_diff(bid);
        // Notify the LSP that the buffer contents changed so it updates its
        // internal model and cached diagnostics. Also send `didSave` since
        // servers configured with `check on save` won't re-run diagnostics
        // until they see a save; discarding from disk is effectively a save.
        self.lsp_dirty_buffers.insert(bid, true);
        // Also send `didSave`: rust-analyzer (and other servers
        // configured with `check on save`) won't re-run diagnostics
        // until they see a save. Discard IS effectively a save
        // from disk's perspective, so synthesising one here makes
        // the stale-error clear immediately instead of waiting for
        // the user's next real save.
        self.lsp_did_save(bid);
    }

    /// Reload every open buffer whose file path is in `discarded_paths`
    /// (repo-relative, as [`git::discard_paths`] takes them) from disk +
    /// refresh git diffs. Used after discard-all. A buffer whose file was
    /// not actually discarded — e.g. unsaved edits to an unrelated file —
    /// is left untouched.
    fn reload_discarded_buffers_from_disk(&mut self, repo_dir: &Path, discarded_paths: &[String]) {
        let discarded_abs: Vec<PathBuf> =
            discarded_paths.iter().map(|p| repo_dir.join(p)).collect();
        let ids: Vec<_> = self.buffer_manager.list();
        for bid in ids {
            let Some(path) = self
                .buffer_manager
                .get(bid)
                .and_then(|s| s.file_path.clone())
            else {
                continue;
            };
            let canonical = path.canonicalize().unwrap_or(path);
            let discarded = discarded_abs
                .iter()
                .any(|d| d.canonicalize().unwrap_or_else(|_| d.clone()) == canonical);
            if discarded {
                self.reload_buffer_from_disk(bid);
            }
        }
    }

    /// Show a confirmation dialog before discarding changes for the selected file.
    pub fn sc_confirm_discard_selected(&mut self) {
        let (section, idx) = self.sc_selected_from_sidebar_system();
        // Only the Changes section: discarding a *conflicted* file is not
        // offered here — it would throw away the merge in progress.
        if section != SC_SECTION_CHANGES || idx == usize::MAX {
            return;
        }
        // A stale force flag left behind by a second-confirmation dialog
        // that didn't go through Cancel or "Discard Anyway" (e.g. replaced
        // by another dialog) must not silently skip this discard's own
        // uncapturable-files check.
        self.pending_sc_discard_force = None;
        let unstaged = self.sc_section_files(SC_SECTION_CHANGES);
        if let Some(f) = unstaged.get(idx) {
            let name = f.path.rsplit('/').next().unwrap_or(&f.path);
            self.pending_sc_discard = Some(f.path.clone());
            let second_line = if self.local_history_active() {
                "A copy will be kept in local history.".to_string()
            } else {
                "This cannot be undone.".to_string()
            };
            self.show_dialog(
                "confirm_sc_discard",
                "Discard Changes",
                vec![format!("Discard changes to '{name}'?"), second_line],
                vec![
                    DialogButton {
                        label: "Cancel".into(),
                        hotkey: '\0',
                        action: "cancel".into(),
                    },
                    DialogButton {
                        label: "Discard".into(),
                        hotkey: 'd',
                        action: "discard".into(),
                    },
                ],
            );
        }
    }

    /// Switch to the selected worktree's directory.
    pub fn sc_switch_worktree(&mut self, idx: usize) {
        if let Some(wt) = self.sc_worktrees.get(idx) {
            let path = wt.path.clone();
            self.open_folder(&path);
        }
    }

    /// Handle a key press when the Source Control panel has focus.
    /// Returns true if the key was consumed.
    pub fn handle_sc_key(&mut self, key: &str, ctrl: bool, unicode: Option<char>) -> bool {
        // Help dialog: any key closes it.
        if self.sc_help_open {
            self.sc_help_open = false;
            return true;
        }
        // Branch picker popup.
        if self.sc_branch_picker_open {
            return self.handle_sc_branch_picker_key(key, ctrl, unicode);
        }
        // Branch create input.
        if self.sc_branch_create_mode {
            return self.handle_sc_branch_create_key(key, unicode);
        }
        // If commit input is active, delegate to the input handler.
        if self.sc_commit_input_active {
            return self.handle_sc_commit_input_key(key, ctrl, unicode);
        }
        // If a button is focused, delegate to the button handler.
        if let Some(btn) = self.sc_button_focused {
            return self.handle_sc_button_key(key, btn);
        }
        let flat_len = self.sc_flat_len();
        match key {
            "j" | "Down" => {
                if flat_len > 0 {
                    self.sc_selected = (self.sc_selected + 1).min(flat_len - 1);
                }
                true
            }
            "k" | "Up" => {
                self.sc_selected = self.sc_selected.saturating_sub(1);
                true
            }
            "s" => {
                self.sc_stage_selected();
                true
            }
            "S" => {
                self.sc_stage_all();
                true
            }
            "d" => {
                self.sc_confirm_discard_selected();
                true
            }
            "D" => {
                self.sc_confirm_discard_all();
                true
            }
            "c" => {
                self.sc_commit_input_active = true;
                true
            }
            "C" => {
                // Commit immediately if there's a message, otherwise enter input mode.
                if self.sc_commit_message.trim().is_empty() {
                    self.sc_commit_input_active = true;
                } else {
                    self.sc_do_commit();
                }
                true
            }
            "p" => {
                self.sc_pull();
                true
            }
            "P" => {
                self.sc_push();
                true
            }
            "f" => {
                self.sc_fetch();
                true
            }
            "Tab" => {
                let (section, idx) = self.sc_flat_to_section_idx(self.sc_selected);
                if idx == usize::MAX {
                    // On a section header: toggle expand/collapse.
                    if section < SC_SECTION_COUNT {
                        self.sc_sections_expanded[section] = !self.sc_sections_expanded[section];
                    }
                } else {
                    // On a file/item row: enter button row.
                    self.sc_button_focused = Some(0);
                }
                true
            }
            "Return" | "Enter" => {
                let (section, idx) = self.sc_flat_to_section_idx(self.sc_selected);
                if section == SC_SECTION_WORKTREES {
                    // Worktree: switch and keep panel focus.
                    self.sc_switch_worktree(idx);
                } else if section == SC_SECTION_LOG && idx != usize::MAX {
                    // Log entry: show the commit hash + message in the status bar.
                    if let Some(entry) = self.sc_log.get(idx) {
                        self.message = format!("{} {}", entry.hash, entry.message);
                    }
                } else if idx != usize::MAX {
                    // File row: open in editor, keep SC panel focus so the user
                    // can continue navigating / staging without re-clicking.
                    // (Press q / Escape to return focus to the editor.)
                    self.sc_open_section_file(section, idx);
                }
                // Header rows (idx == usize::MAX): no action for Enter.
                true
            }
            "q" | "Escape" => {
                self.sc_set_focus(false);
                true
            }
            "r" => {
                self.sc_refresh();
                true
            }
            "b" => {
                self.sc_open_branch_picker();
                true
            }
            "B" => {
                self.sc_open_branch_create();
                true
            }
            "?" => {
                self.sc_help_open = true;
                true
            }
            _ => false,
        }
    }

    // ── Branch picker ─────────────────────────────────────────────────

    pub(crate) fn sc_open_branch_picker(&mut self) {
        let root = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        self.sc_branch_picker_branches = git::list_branches(&root);
        self.sc_branch_picker_query.clear();
        self.sc_branch_picker_selected = 0;
        self.sc_branch_picker_open = true;
    }

    pub(crate) fn sc_close_branch_picker(&mut self) {
        self.sc_branch_picker_open = false;
        self.sc_branch_picker_query.clear();
        self.sc_branch_picker_branches.clear();
        self.sc_branch_picker_selected = 0;
    }

    pub fn sc_branch_picker_filtered(&self) -> Vec<(usize, i32)> {
        let q = self.sc_branch_picker_query.to_lowercase();
        let mut results: Vec<(usize, i32)> = self
            .sc_branch_picker_branches
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                quadraui::text_util::fuzzy_score(&b.name.to_lowercase(), &q).map(|(s, _)| (i, s))
            })
            .collect();
        results.sort_by_key(|b| std::cmp::Reverse(b.1));
        results.truncate(50);
        results
    }

    pub(crate) fn sc_branch_picker_confirm(&mut self) {
        let filtered = self.sc_branch_picker_filtered();
        if let Some(&(idx, _)) = filtered.get(self.sc_branch_picker_selected) {
            let branch = self.sc_branch_picker_branches[idx].name.clone();
            let root = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
            // Strip "remotes/origin/" prefix for remote branches.
            let name = branch.strip_prefix("remotes/origin/").unwrap_or(&branch);
            match git::checkout_branch(&root, name) {
                Ok(()) => {
                    self.message = format!("Switched to {name}");
                    self.sc_refresh();
                }
                Err(e) => self.message = format!("Switch failed: {e}"),
            }
        }
        self.sc_close_branch_picker();
    }

    pub(crate) fn handle_sc_branch_picker_key(
        &mut self,
        key: &str,
        ctrl: bool,
        unicode: Option<char>,
    ) -> bool {
        match key {
            "Escape" | "q" => {
                self.sc_close_branch_picker();
            }
            "Return" | "Enter" => {
                self.sc_branch_picker_confirm();
            }
            "Up" | "k" => {
                self.sc_branch_picker_selected = self.sc_branch_picker_selected.saturating_sub(1);
            }
            "Down" | "j" => {
                let count = self.sc_branch_picker_filtered().len();
                if count > 0 {
                    self.sc_branch_picker_selected =
                        (self.sc_branch_picker_selected + 1).min(count - 1);
                }
            }
            "BackSpace" => {
                self.sc_branch_picker_query.pop();
                self.sc_branch_picker_selected = 0;
            }
            _ => {
                if ctrl {
                    return true;
                }
                if let Some(ch) = unicode {
                    if !ch.is_control() {
                        self.sc_branch_picker_query.push(ch);
                        self.sc_branch_picker_selected = 0;
                    }
                }
            }
        }
        true
    }

    // ── Branch create ────────────────────────────────────────────────

    pub(crate) fn sc_open_branch_create(&mut self) {
        self.sc_branch_create_mode = true;
        self.sc_branch_create_input.clear();
    }

    pub(crate) fn sc_branch_create_confirm(&mut self) {
        let name = self.sc_branch_create_input.trim().to_string();
        if name.is_empty() {
            self.message = "Branch name cannot be empty".to_string();
            self.sc_branch_create_mode = false;
            return;
        }
        let root = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        match git::create_branch(&root, &name) {
            Ok(()) => {
                self.message = format!("Created and switched to {name}");
                self.sc_refresh();
            }
            Err(e) => self.message = format!("Create branch failed: {e}"),
        }
        self.sc_branch_create_mode = false;
        self.sc_branch_create_input.clear();
    }

    pub(crate) fn handle_sc_branch_create_key(&mut self, key: &str, unicode: Option<char>) -> bool {
        match key {
            "Escape" => {
                self.sc_branch_create_mode = false;
                self.sc_branch_create_input.clear();
            }
            "Return" | "Enter" => {
                self.sc_branch_create_confirm();
            }
            "BackSpace" => {
                self.sc_branch_create_input.pop();
            }
            _ => {
                if let Some(ch) = unicode {
                    if !ch.is_control() {
                        self.sc_branch_create_input.push(ch);
                    }
                }
            }
        }
        true
    }

    /// The SC panel's sections **in painted order**, as `(section_index,
    /// item_count)` pairs, with hidden sections omitted.
    ///
    /// MERGE CHANGES appears only when the working tree has a conflict;
    /// WORKTREES only when there are linked worktrees. The returned indices
    /// are the absolute `SC_SECTION_*` values, which do not shift when a
    /// section is hidden — the same contract `Sidebar::set_section_visible`
    /// keeps on the rendering side.
    pub fn sc_visible_sections(&self) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::with_capacity(SC_SECTION_COUNT);
        let merge_count = self.sc_section_file_count(SC_SECTION_MERGE);
        if merge_count > 0 {
            out.push((SC_SECTION_MERGE, merge_count));
        }
        out.push((
            SC_SECTION_STAGED,
            self.sc_section_file_count(SC_SECTION_STAGED),
        ));
        out.push((
            SC_SECTION_CHANGES,
            self.sc_section_file_count(SC_SECTION_CHANGES),
        ));
        if self.sc_worktrees.len() > 1 {
            out.push((SC_SECTION_WORKTREES, self.sc_worktrees.len()));
        }
        out.push((SC_SECTION_LOG, self.sc_log.len()));
        out
    }

    /// Number of visible flat rows across all sections.
    pub fn sc_flat_len(&self) -> usize {
        self.sc_visible_sections()
            .iter()
            .map(|&(section, count)| {
                1 + if self.sc_sections_expanded[section] {
                    count
                } else {
                    0
                }
            })
            .sum()
    }

    /// Map a visual row index (0=panel header, 1=commit input, 2+=sections)
    /// to `Some((flat_idx, is_section_header))`, or `None` if the row is
    /// outside the section area.
    ///
    /// `empty_section_hint`: if `true`, expanded sections with 0 items show
    /// an extra visual "(no changes)" row that has no flat-index entry (TUI
    /// behaviour). Set `false` for the GTK backend which skips that row.
    pub fn sc_visual_row_to_flat(
        &self,
        visual_row: usize,
        empty_section_hint: bool,
    ) -> Option<(usize, bool)> {
        if visual_row < 3 {
            // Rows 0 (header), 1 (commit input), 2 (button row) are not selectable.
            return None;
        }
        let mut row = 3usize; // sections start after header + commit + button rows
        let mut flat = 0usize;

        for (section, count) in self.sc_visible_sections() {
            // Section header row
            if row == visual_row {
                return Some((flat, true));
            }
            row += 1;
            flat += 1;

            if self.sc_sections_expanded[section] {
                if count == 0 && empty_section_hint {
                    // TUI renders a "(no changes)" hint row; skip it without
                    // advancing the flat index.
                    row += 1;
                } else {
                    for _ in 0..count {
                        if row == visual_row {
                            return Some((flat, false));
                        }
                        row += 1;
                        flat += 1;
                    }
                }
            }
        }
        None
    }

    /// Map a flat index to (section_idx, item_idx_within_section).
    /// `section_idx` is one of the `SC_SECTION_*` constants
    /// (0=merge, 1=staged, 2=changes, 3=worktrees, 4=log).
    /// Header rows are represented as item_idx = usize::MAX.
    pub fn sc_flat_to_section_idx(&self, flat: usize) -> (usize, usize) {
        let mut pos = 0usize;
        let mut last = SC_SECTION_LOG;
        for (section, count) in self.sc_visible_sections() {
            last = section;
            if flat == pos {
                return (section, usize::MAX);
            }
            pos += 1;
            if self.sc_sections_expanded[section] {
                if flat < pos + count {
                    return (section, flat - pos);
                }
                pos += count;
            }
        }
        (last, usize::MAX) // fallback: past the end → last section's header
    }

    // ─── Sidebar integration ───────────────────────────────────

    /// Set SC panel keyboard focus on both the engine flag and the
    /// Sidebar. Backends should call this instead of setting
    /// `sc_has_focus` directly to keep the two in sync.
    pub fn sc_set_focus(&mut self, focused: bool) {
        self.sc_has_focus = focused;
        self.sc_sidebar.borrow_mut().sidebar.has_focus = focused;
        if !focused {
            self.sc_button_focused = None;
        }
    }

    /// Stable `quadraui::WidgetId` for SC action button `idx`
    /// (0=Commit, 1=Push, 2=Pull, 3=Sync), or `None` if out of range.
    pub fn sc_button_id(idx: usize) -> Option<quadraui::WidgetId> {
        SC_BUTTON_IDS.get(idx).map(|s| quadraui::WidgetId::new(*s))
    }

    /// Inverse of [`Self::sc_button_id`] — map a toolbar `WidgetId` back to
    /// its button index.
    pub fn sc_button_index(id: &quadraui::WidgetId) -> Option<usize> {
        SC_BUTTON_IDS.iter().position(|s| *s == id.as_str())
    }

    /// Resolve which SC button (if any) sits under absolute point `(x, y)`,
    /// using the `SidebarPanelLayout` cached at paint time.
    /// Returns `None` for clicks in the toolbar's empty gutter, the content
    /// area, or outside the panel.
    pub fn sc_button_hit(&self, x: f32, y: f32) -> Option<usize> {
        let layout = self.sc_panel_layout.borrow();
        match layout.as_ref()?.hit_test(x, y) {
            quadraui::SidebarPanelHit::ToolbarButton(id) => Self::sc_button_index(&id),
            _ => None,
        }
    }

    /// Map a content-local row index (row 0 = first section header) to a
    /// flat `(index, is_header)` pair for the SC panel sections area.
    ///
    /// This is the content-coordinate variant of [`Self::sc_visual_row_to_flat`]:
    /// callers that receive content-local y from `SidebarPanelLayout::hit_test`
    /// use this function directly instead of offsetting by 3.
    pub fn sc_content_row_to_flat(
        &self,
        content_row: usize,
        empty_section_hint: bool,
    ) -> Option<(usize, bool)> {
        // content_row 0 == first section header == visual_row 3 in
        // sc_visual_row_to_flat's coordinate system.
        self.sc_visual_row_to_flat(content_row + 3, empty_section_hint)
    }

    /// Read the active section index and selected item index from the
    /// Sidebar. Returns `(section, item_idx)` where section is one of
    /// the `SC_SECTION_*` constants (0=merge, 1=staged, 2=changes,
    /// 3=worktrees, 4=log). Returns `(SC_SECTION_STAGED, usize::MAX)` if
    /// nothing is selected — Merge Changes is never the implicit default,
    /// since its actions resolve conflicts.
    pub fn sc_selected_from_sidebar_system(&self) -> (usize, usize) {
        let host = self.sc_sidebar.borrow();
        let section = host.sidebar.active_section.unwrap_or(SC_SECTION_STAGED);
        let idx = host
            .sidebar
            .tree(section)
            .and_then(|t| t.selected_path.as_ref())
            .and_then(|p| p.first().copied())
            .map(|v| v as usize)
            .unwrap_or(usize::MAX);
        (section, idx)
    }

    /// Feed a navigation key through the Sidebar (using the layout
    /// cached during the previous render frame) and dispatch the result.
    fn sc_sidebar_navigate(&mut self, key: quadraui::Key) {
        let rect = self.sc_sidebar_body_rect.get();
        let ev = quadraui::UiEvent::KeyPressed {
            key,
            modifiers: quadraui::Modifiers::default(),
            repeat: false,
        };
        let handled = self.sc_sidebar.borrow_mut().handle_cached(&ev, rect);
        self.dispatch_sc_sidebar_event(handled);
    }

    /// Handle a SidebarAction produced by the Sidebar after a
    /// navigation key or mouse click.
    pub fn dispatch_sc_sidebar_event(
        &mut self,
        handled: quadraui::Handled<Vec<quadraui::SidebarAction>>,
    ) -> bool {
        let actions = match handled {
            quadraui::Handled::Event(actions) => actions,
            quadraui::Handled::Consumed => return true,
            quadraui::Handled::Ignored => return false,
        };
        for action in actions {
            // A header click's collapse is a `CollapseChanged` the host has
            // already applied, so `HeaderActivated` and every other
            // write-back need nothing more here.
            if let quadraui::SidebarAction::RowActivated { section, .. } = action {
                self.sc_activate_row(section);
            }
        }
        true
    }

    /// Activate the selected row in the given section (equivalent to
    /// pressing Enter).
    fn sc_activate_row(&mut self, section: usize) {
        let (_, idx) = self.sc_selected_from_sidebar_system();
        if idx == usize::MAX {
            return;
        }
        match section {
            SC_SECTION_WORKTREES => self.sc_switch_worktree(idx),
            SC_SECTION_LOG => {
                if let Some(entry) = self.sc_log.get(idx) {
                    self.message = format!("{} {}", entry.hash, entry.message);
                }
            }
            SC_SECTION_MERGE | SC_SECTION_STAGED | SC_SECTION_CHANGES => {
                self.sc_open_section_file(section, idx)
            }
            _ => {}
        }
    }

    /// Open file `idx` of SC file section `section` in the editor: a diff
    /// split when the file has a HEAD version, a plain open otherwise.
    ///
    /// Shared by `handle_sc_key`'s Enter arm and [`Self::sc_activate_row`]
    /// so the two cannot drift. Conflicted files (Merge Changes) always
    /// take the plain-open path — the useful view of a conflict is the
    /// working-tree file *with* its conflict markers, not a diff of it
    /// against HEAD.
    fn sc_open_section_file(&mut self, section: usize, idx: usize) {
        let files = self.sc_section_files(section);
        let Some(f) = files.get(idx) else {
            return;
        };
        // Use the git repo root to resolve the path so that git-relative
        // paths work even when cwd is a sub-dir.
        let git_root = git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
        let path = git_root.join(&f.path);
        if !path.exists() {
            self.message = format!("SC: file not found: {}", path.display());
            return;
        }
        // For files with a HEAD version, open diff split. For
        // untracked/new/conflicted files, open normally.
        let is_new = f.is_unmerged()
            || matches!(f.unstaged, Some(git::StatusKind::Untracked))
            || matches!(f.staged, Some(git::StatusKind::Added));
        let has_head = !is_new && git::show_file_at_ref(&git_root, "HEAD", &f.path).is_some();
        if has_head {
            self.cmd_git_diff_split(&path);
        } else {
            let _ = self.open_file_with_mode(&path, crate::core::OpenMode::Permanent);
        }
        self.sc_set_focus(false);
    }

    /// Handle domain-specific action keys (stage, discard, commit, etc.)
    /// that are NOT navigation. Returns true if consumed.
    pub fn dispatch_sc_action_key(&mut self, key: &str) -> bool {
        match key {
            "s" => {
                self.sc_stage_selected();
                true
            }
            "S" => {
                self.sc_stage_all();
                true
            }
            "d" => {
                self.sc_confirm_discard_selected();
                true
            }
            "D" => {
                self.sc_confirm_discard_all();
                true
            }
            "c" => {
                self.sc_commit_input_active = true;
                true
            }
            "C" => {
                if self.sc_commit_message.trim().is_empty() {
                    self.sc_commit_input_active = true;
                } else {
                    self.sc_do_commit();
                }
                true
            }
            "p" => {
                self.sc_pull();
                true
            }
            "P" => {
                self.sc_push();
                true
            }
            "f" => {
                self.sc_fetch();
                true
            }
            "r" => {
                self.sc_refresh();
                true
            }
            "b" => {
                self.sc_open_branch_picker();
                true
            }
            "B" => {
                self.sc_open_branch_create();
                true
            }
            "?" => {
                self.sc_help_open = true;
                true
            }
            _ => false,
        }
    }

    /// Unified key dispatch for the SC panel. Both TUI and GTK call this
    /// single method — no per-backend key→action mapping needed.
    pub fn dispatch_sc_sidebar_key_unified(
        &mut self,
        key: &str,
        ctrl: bool,
        unicode: Option<char>,
    ) -> ScKeyResult {
        use quadraui::{Key, NamedKey};

        // h/Left: move focus to the activity bar (Git row) when not in a sub-mode.
        if (key == "h" || key == "Left")
            && !ctrl
            && !self.sc_help_open
            && !self.sc_branch_picker_open
            && !self.sc_branch_create_mode
            && !self.sc_commit_input_active
            && self.sc_button_focused.is_none()
        {
            self.sc_set_focus(false);
            self.activity_bar_focus_in_at(4);
            return ScKeyResult::FocusActivityBar;
        }

        if self.sc_help_open {
            self.sc_help_open = false;
            return ScKeyResult::Consumed;
        }
        if self.sc_branch_picker_open {
            self.handle_sc_branch_picker_key(key, ctrl, unicode);
            return ScKeyResult::Consumed;
        }
        if self.sc_branch_create_mode {
            self.handle_sc_branch_create_key(key, unicode);
            return ScKeyResult::Consumed;
        }
        if self.sc_commit_input_active {
            self.handle_sc_commit_input_key(key, ctrl, unicode);
            return ScKeyResult::Consumed;
        }
        if let Some(btn) = self.sc_button_focused {
            self.handle_sc_button_key(key, btn);
            if !self.sc_has_focus {
                return ScKeyResult::Unfocused;
            }
            return ScKeyResult::Consumed;
        }

        // Navigation keys → feed through Sidebar.
        let nav_key = match key {
            "j" | "Down" => Some(Key::Named(NamedKey::Down)),
            "k" | "Up" => Some(Key::Named(NamedKey::Up)),
            "Home" => Some(Key::Named(NamedKey::Home)),
            "End" => Some(Key::Named(NamedKey::End)),
            "Page_Up" => Some(Key::Named(NamedKey::PageUp)),
            "Page_Down" => Some(Key::Named(NamedKey::PageDown)),
            "Tab" => Some(Key::Named(NamedKey::Tab)),
            // "ISO_Left_Tab" is the spelling for Shift+Tab; "BackTab" is kept
            // for compatibility with older code.
            "BackTab" | "ISO_Left_Tab" => Some(Key::Named(NamedKey::BackTab)),
            _ => None,
        };
        if let Some(k) = nav_key {
            self.sc_sidebar_navigate(k);
            return ScKeyResult::Consumed;
        }

        // Domain action keys.
        match key {
            "Escape" | "q" => {
                self.sc_set_focus(false);
                ScKeyResult::Unfocused
            }
            "Return" | "Enter" => {
                let (section, _) = self.sc_selected_from_sidebar_system();
                self.sc_activate_row(section);
                if !self.sc_has_focus {
                    ScKeyResult::Unfocused
                } else {
                    ScKeyResult::Consumed
                }
            }
            _ => {
                self.dispatch_sc_action_key(key);
                ScKeyResult::Consumed
            }
        }
    }

    /// Handle a mouse/scroll UiEvent by feeding it through the
    /// Sidebar (using the layout cached during the previous
    /// render frame) and dispatching the result.
    pub fn handle_sc_sidebar_ui_event(&mut self, event: quadraui::UiEvent) -> bool {
        let rect = self.sc_sidebar_body_rect.get();
        let handled = self.sc_sidebar.borrow_mut().handle_cached(&event, rect);
        self.dispatch_sc_sidebar_event(handled)
    }
}

#[cfg(test)]
mod poll_sc_refresh_tests {
    //! Direct coverage for [`Engine::poll_sc_refresh`]'s change-detection.
    //! The method returns `false` when a snapshot arrives but is unchanged,
    //! so the UI redraws only when there is actual new content — this
    //! prevents unnecessary redraws every ~2 seconds when the Explorer/Git
    //! sidebar is visible and the repository is idle.
    use crate::core::engine::Engine;
    use crate::core::git::{FileStatus, GitLogEntry, StatusKind, WorktreeEntry};

    fn send_snapshot(
        engine: &mut Engine,
        statuses: Vec<FileStatus>,
        worktrees: Vec<WorktreeEntry>,
        ahead: u32,
        behind: u32,
        log: Vec<GitLogEntry>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send((statuses, worktrees, ahead, behind, log));
        engine.sc_refresh_rx = Some(rx);
        engine.sc_refresh_in_flight = true;
    }

    #[test]
    fn poll_sc_refresh_returns_false_when_snapshot_is_unchanged() {
        let mut engine = Engine::new_for_test();
        let statuses = vec![FileStatus {
            path: "src/main.rs".to_string(),
            staged: None,
            unstaged: Some(StatusKind::Modified),
            unmerged: None,
        }];
        let log = vec![GitLogEntry {
            hash: "abc1234".to_string(),
            message: "initial commit".to_string(),
        }];

        // First arrival: the cache starts empty, so this is always a real
        // change — establishes the baseline the second poll compares
        // against.
        send_snapshot(&mut engine, statuses.clone(), vec![], 0, 0, log.clone());
        assert!(
            engine.poll_sc_refresh(),
            "first snapshot must report changed — the cache started empty"
        );

        // Second arrival: byte-for-byte identical snapshot, exactly what a
        // quiescent repo's `git status`/`log`/`worktree list` produces on
        // every one of `render::run_shared_tick_chores`'s 2s re-polls while
        // nothing on disk has actually changed.
        send_snapshot(&mut engine, statuses, vec![], 0, 0, log);
        assert!(
            !engine.poll_sc_refresh(),
            "an idle repo's unchanged snapshot must not report a redraw-worthy change \
             — this is the exact decision behind #1650's idle SGR-reset/cursor-hide burst"
        );
    }

    #[test]
    fn poll_sc_refresh_returns_true_when_snapshot_changes() {
        let mut engine = Engine::new_for_test();
        let statuses = vec![FileStatus {
            path: "src/lib.rs".to_string(),
            staged: None,
            unstaged: Some(StatusKind::Modified),
            unmerged: None,
        }];
        send_snapshot(&mut engine, statuses.clone(), vec![], 0, 0, vec![]);
        assert!(
            engine.poll_sc_refresh(),
            "precondition: the engine's default cache is empty, so a non-empty \
             first snapshot must register as changed"
        );

        // A second file is modified — a real change the sidebar must
        // repaint to show, on top of the one already applied above.
        let mut next = statuses;
        next.push(FileStatus {
            path: "src/main.rs".to_string(),
            staged: None,
            unstaged: Some(StatusKind::Modified),
            unmerged: None,
        });
        send_snapshot(&mut engine, next, vec![], 0, 0, vec![]);
        assert!(
            engine.poll_sc_refresh(),
            "a genuinely different snapshot must still report changed"
        );
    }
}
