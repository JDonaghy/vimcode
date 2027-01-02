use super::buffers::MoveConflict;
use super::*;

/// Extract the first non-empty line of LSP server stderr (trimmed) and cap
/// it at 100 display columns for the status-bar failure message.
///
/// `stderr` is arbitrary, uncontrolled subprocess output. Byte-indexed
/// slicing can land mid-codepoint in multibyte UTF-8 characters and panic.
/// `quadraui::truncate_to_width` always cuts on a char boundary.
fn lsp_stderr_snippet(stderr: &str) -> &str {
    let snippet = stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .trim();
    quadraui::tui::truncate_to_width(snippet, 100)
}

impl Engine {
    // ─── Dialog system ─────────────────────────────────────────────────

    /// Show a modal dialog.
    pub fn show_dialog(
        &mut self,
        tag: &str,
        title: &str,
        body: Vec<String>,
        buttons: Vec<DialogButton>,
    ) {
        // A still-open `session/request_permission` dialog
        // getting replaced by an unrelated one must still produce exactly
        // one reply — a parked ACP request must never silently hang just
        // because some other event (e.g. a file-changed-on-disk prompt)
        // opened a different dialog over it. `acp_handle_permission_request`
        // itself already clears this before opening its *own* new dialog,
        // so this is a no-op on that path; it only fires for a genuinely
        // unrelated caller.
        self.acp_cancel_pending_permission();

        // Opening a dialog is a "user is now focused on this modal"
        // event — dismiss any passive overlays (LSP hover) so they
        // don't render behind the dialog.
        self.dismiss_editor_hover();

        self.dialog = Some(Dialog {
            title: title.to_string(),
            body,
            buttons,
            selected: 0,
            tag: tag.to_string(),
            input: None,
        });
    }

    /// Show the quit-with-unsaved-changes confirm dialog.
    pub fn show_quit_confirm(&mut self) {
        self.show_dialog(
            "quit_unsaved",
            "Unsaved Changes",
            vec![
                "You have unsaved changes.".to_string(),
                "Do you want to save before quitting?".to_string(),
            ],
            vec![
                DialogButton {
                    label: "Save All & Quit".into(),
                    hotkey: 's',
                    action: "save_quit".into(),
                },
                DialogButton {
                    label: "Quit Without Saving".into(),
                    hotkey: 'q',
                    action: "discard_quit".into(),
                },
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
            ],
        );
    }

    /// Show the close-tab-with-unsaved-changes confirm dialog.
    pub fn show_close_tab_confirm(&mut self) {
        self.show_dialog(
            "close_tab_confirm",
            "Unsaved Changes",
            vec!["This file has unsaved changes.".to_string()],
            vec![
                DialogButton {
                    label: "Save & Close".into(),
                    hotkey: 's',
                    action: "save_close".into(),
                },
                DialogButton {
                    label: "Discard & Close".into(),
                    hotkey: 'd',
                    action: "discard".into(),
                },
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
            ],
        );
    }

    /// `:CheckNerdFonts` — paint a sample row of a few
    /// file-type glyphs next to their ASCII fallbacks and let the user say
    /// which one actually rendered.
    ///
    /// There is no reliable way to detect terminal glyph support from
    /// inside the terminal (a CSI-6n cursor-advance probe measures width
    /// handling, not whether a real glyph painted — a tofu box still
    /// advances the cursor the same as a glyph would). So instead of
    /// guessing, this asks the one oracle that actually knows: the user,
    /// once, with both variants on screen at the same time. The answer is
    /// persisted as an explicit `use_nerd_fonts` override (`Some(_)`),
    /// which always wins over the backend-derived default and survives
    /// restarts — see [`crate::core::settings::Settings::use_nerd_fonts`].
    ///
    /// Reads `Icon::nerd`/`Icon::fallback` directly rather than going
    /// through `Icon::s()` so both variants show regardless of the
    /// thread-local `use_nerd_fonts` flag currently in effect.
    pub fn show_check_nerd_fonts_dialog(&mut self) {
        let sample = [
            crate::icons::FILE_RUST,
            crate::icons::FILE_PYTHON,
            crate::icons::FILE_JS,
            crate::icons::FILE_JSON,
        ];
        let nerd_row: String = sample
            .iter()
            .map(|i| i.nerd)
            .collect::<Vec<_>>()
            .join("   ");
        let fallback_row: String = sample
            .iter()
            .map(|i| i.fallback)
            .collect::<Vec<_>>()
            .join("   ");
        self.show_dialog(
            "check_nerd_fonts",
            "Check Nerd Fonts",
            vec![
                "Do the top row's icons look like distinct file-type glyphs".to_string(),
                "(not boxes, question marks, or blank cells)?".to_string(),
                String::new(),
                format!("Nerd Font:  {nerd_row}"),
                format!("Fallback:   {fallback_row}"),
            ],
            vec![
                DialogButton {
                    label: "Nerd Font row looks right".into(),
                    hotkey: 'n',
                    action: "enable".into(),
                },
                DialogButton {
                    label: "Fallback row looks right".into(),
                    hotkey: 'f',
                    action: "disable".into(),
                },
                DialogButton {
                    label: "Cancel".into(),
                    hotkey: '\0',
                    action: "cancel".into(),
                },
            ],
        );
    }

    /// Convenience: show an error dialog with a single OK button.
    #[allow(dead_code)]
    pub fn show_error_dialog(&mut self, title: &str, message: &str) {
        self.show_dialog(
            "error",
            title,
            vec![message.to_string()],
            vec![DialogButton {
                label: "OK".into(),
                hotkey: 'o',
                action: "ok".into(),
            }],
        );
    }

    /// Click a dialog button by index.  Returns the `EngineAction` from
    /// processing the dialog result, or `None` if the index is out of range.
    pub fn dialog_click_button(&mut self, idx: usize) -> EngineAction {
        let (tag, action, input_value) = {
            let dialog = match self.dialog.as_ref() {
                Some(d) => d,
                None => return EngineAction::None,
            };
            let btn = match dialog.buttons.get(idx) {
                Some(b) => b,
                None => return EngineAction::None,
            };
            let iv = dialog.input.as_ref().map(|i| i.value.clone());
            (dialog.tag.clone(), btn.action.clone(), iv)
        };
        self.dialog = None;
        self.process_dialog_result(&tag, &action, input_value.as_deref())
    }

    /// Cancel the currently-open dialog — the same outcome as pressing
    /// Escape on the in-canvas dialog (`handle_dialog_key`'s `"Escape"`
    /// arm): looks up the dialog's tag, clears it, and runs
    /// `process_dialog_result(tag, "cancel", ..)`, the single function that
    /// owns what "cancel" means for a given dialog tag.
    ///
    /// Used by the GTK native-message-dialog path when
    /// `PlatformServices::show_message_dialog` returns `None` — the native
    /// alert was dismissed (Escape, close box) without a button choice, the
    /// same event the in-canvas dialog's Escape key produces. Returns
    /// `EngineAction::None` if no dialog is open.
    pub fn dialog_cancel(&mut self) -> EngineAction {
        let (tag, input_value) = match self.dialog.as_ref() {
            Some(d) => (d.tag.clone(), d.input.as_ref().map(|i| i.value.clone())),
            None => return EngineAction::None,
        };
        self.dialog = None;
        self.process_dialog_result(&tag, "cancel", input_value.as_deref())
    }

    /// Handle a key press when a dialog is open.
    /// Returns `Some((tag, action))` when the dialog is dismissed, `None` to keep it open.
    pub(crate) fn handle_dialog_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
    ) -> Option<(String, String)> {
        let dialog = self.dialog.as_mut()?;
        let has_input = dialog.input.is_some();

        // TUI sends key_name="" with the char in unicode; GTK sends key_name="r".
        let effective = if !key_name.is_empty() {
            key_name.to_string()
        } else {
            unicode.map(|c| c.to_string()).unwrap_or_default()
        };

        match effective.as_str() {
            "Escape" => {
                let tag = dialog.tag.clone();
                self.dialog = None;
                Some((tag, "cancel".to_string()))
            }
            "Return" => {
                let tag = dialog.tag.clone();
                let action = dialog
                    .buttons
                    .get(dialog.selected)
                    .map(|b| b.action.clone())
                    .unwrap_or_else(|| "cancel".to_string());
                self.dialog = None;
                Some((tag, action))
            }
            "BackSpace" if has_input => {
                if let Some(ref mut input) = dialog.input {
                    input.value.pop();
                }
                None
            }
            // Accept "Tab", "Shift_Tab", "ISO_Left_Tab", and "BackTab" for
            // backward button cycling across TUI backends.
            "Tab" | "Shift_Tab" | "ISO_Left_Tab" | "BackTab" => {
                let len = dialog.buttons.len();
                if len > 0 {
                    let go_back =
                        matches!(effective.as_str(), "Shift_Tab" | "ISO_Left_Tab" | "BackTab");
                    if go_back {
                        dialog.selected = if dialog.selected > 0 {
                            dialog.selected - 1
                        } else {
                            len - 1
                        };
                    } else {
                        dialog.selected = (dialog.selected + 1) % len;
                    }
                }
                None
            }
            "Left" | "h" | "Up" | "k" if !has_input => {
                let len = dialog.buttons.len();
                if len > 0 {
                    dialog.selected = if dialog.selected > 0 {
                        dialog.selected - 1
                    } else {
                        len - 1
                    };
                }
                None
            }
            "Right" | "l" | "Down" | "j" if !has_input => {
                let len = dialog.buttons.len();
                if len > 0 {
                    dialog.selected = (dialog.selected + 1) % len;
                }
                None
            }
            _ => {
                // When dialog has a text input, printable chars go there.
                if has_input {
                    if let Some(ch) = unicode {
                        if let Some(ref mut input) = dialog.input {
                            input.value.push(ch);
                        }
                    }
                    return None;
                }
                // Only single-character keys can be dialog hotkeys.
                // Multi-character key names — modifier keys ("Shift_L",
                // "Control_R"), function keys ("F5"), named keys
                // ("Delete"), GDK nav keys ("ISO_Left_Tab") — are NOT
                // hotkey characters.  Without this guard the first letter
                // of e.g. "Shift_L" is 'S', which would accidentally fire
                // a "Save" button whose hotkey is 's'.
                if effective.chars().count() != 1 {
                    return None;
                }
                // Check hotkeys (case-insensitive).
                let ch = effective
                    .chars()
                    .next()
                    .unwrap_or('\0')
                    .to_ascii_lowercase();
                for btn in &dialog.buttons {
                    if btn.hotkey == ch {
                        let tag = dialog.tag.clone();
                        let action = btn.action.clone();
                        self.dialog = None;
                        return Some((tag, action));
                    }
                }
                None
            }
        }
    }

    /// Dispatch a dialog result to the appropriate handler.
    pub(crate) fn process_dialog_result(
        &mut self,
        tag: &str,
        action: &str,
        input_value: Option<&str>,
    ) -> EngineAction {
        match tag {
            "swap_recovery" => self.process_swap_dialog_action(action),
            "confirm_board_action" => {
                // A provider-declared action the provider marked
                // `confirm` — `Engine::run_board_action_by_name` stashed
                // the already-resolved argv/label here rather than
                // dispatching immediately.
                if action == "yes" {
                    if let Some(pending) = self.pending_board_action.take() {
                        self.dispatch_board_action_command(pending.argv, pending.label);
                    }
                } else {
                    self.pending_board_action = None;
                }
                EngineAction::None
            }
            "confirm_move" => {
                if action == "yes" {
                    if let Some((src, dest)) = self.pending_move.take() {
                        match Self::move_conflict(&src, &dest) {
                            Some(MoveConflict::Folder(final_dest)) => {
                                self.message = Self::move_folder_conflict_message(&final_dest);
                            }
                            Some(MoveConflict::File(final_dest)) => {
                                self.confirm_replace_file(src, dest, &final_dest);
                            }
                            None => match self.move_file(&src, &dest) {
                                Ok(()) => {
                                    let name = src
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string())
                                        .unwrap_or_default();
                                    self.message =
                                        format!("Moved '{}' to '{}'", name, dest.display());
                                    self.explorer_needs_refresh = true;
                                }
                                Err(e) => {
                                    self.message = e;
                                }
                            },
                        }
                    }
                } else {
                    self.pending_move = None;
                }
                EngineAction::None
            }
            "confirm_replace" => {
                if action == "replace" {
                    if let Some((src, dest)) = self.pending_replace.take() {
                        if let Ok(final_dest) = Self::resolve_move_destination(&src, &dest) {
                            self.pending_platform_actions.push(
                                PendingPlatformAction::ReplaceViaTrash {
                                    old_dest: final_dest,
                                    src,
                                    dest,
                                },
                            );
                        }
                    }
                } else {
                    self.pending_replace = None;
                }
                EngineAction::None
            }
            "confirm_delete" => {
                if action == "delete" {
                    if let Some(path) = self.pending_delete.take() {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        if !path.exists() {
                            self.message = format!("'{}' does not exist", name);
                        } else {
                            let is_dir = path.is_dir();
                            // Close every open buffer under `path` *before*
                            // queuing the trash move, so none is left
                            // pointing at a path that's about to vanish.
                            // `confirm_delete_file` already listed any dirty
                            // ones in the dialog the user just confirmed, so
                            // `force: true` here is safe.
                            let affected: Vec<BufferId> = self
                                .buffer_manager
                                .list()
                                .into_iter()
                                .filter(|&id| {
                                    self.buffer_manager
                                        .get(id)
                                        .and_then(|s| s.file_path.as_ref())
                                        .is_some_and(|p| {
                                            if is_dir {
                                                p.starts_with(&path)
                                            } else {
                                                p == &path
                                            }
                                        })
                                })
                                .collect();
                            // If every remaining buffer is under `path`,
                            // deleting them all would leave `BufferManager`
                            // empty while windows still exist --
                            // `active_buffer_state()` and friends unwrap the
                            // active window's buffer, so that panics on the
                            // next paint. Create a fresh scratch buffer and
                            // re-point any window showing one of the
                            // about-to-vanish buffers at it first, exactly
                            // like a session restore clears its initial
                            // scratch buffer only once real content exists.
                            if affected.len() >= self.buffer_manager.list().len() {
                                let scratch_id = self.buffer_manager.create();
                                let affected_set: std::collections::HashSet<BufferId> =
                                    affected.iter().copied().collect();
                                for window in self.windows.values_mut() {
                                    if affected_set.contains(&window.buffer_id) {
                                        window.buffer_id = scratch_id;
                                        window.view = View::new();
                                    }
                                }
                            }
                            for buffer_id in affected {
                                let _ = self.delete_buffer(buffer_id, true);
                            }
                            // The actual filesystem move needs the
                            // runner-owned `backend`'s `PlatformServices` —
                            // see `PendingPlatformAction`'s doc.
                            self.pending_platform_actions
                                .push(PendingPlatformAction::MoveToTrash { path, is_dir });
                        }
                    }
                } else {
                    self.pending_delete = None;
                }
                EngineAction::None
            }
            "move_file_input" => {
                if action == "move" {
                    if let Some((src, _)) = self.pending_move.take() {
                        let dest_str = input_value.unwrap_or("").trim();
                        if !dest_str.is_empty() {
                            let dest = if std::path::Path::new(dest_str).is_absolute() {
                                PathBuf::from(dest_str)
                            } else {
                                self.cwd.join(dest_str)
                            };
                            match Self::move_conflict(&src, &dest) {
                                Some(MoveConflict::Folder(final_dest)) => {
                                    self.message = Self::move_folder_conflict_message(&final_dest);
                                }
                                Some(MoveConflict::File(final_dest)) => {
                                    self.confirm_replace_file(src, dest, &final_dest);
                                }
                                None => match self.move_file(&src, &dest) {
                                    Ok(()) => {
                                        let name = src
                                            .file_name()
                                            .map(|n| n.to_string_lossy().to_string())
                                            .unwrap_or_default();
                                        let final_dest = if dest.is_dir() {
                                            dest.join(src.file_name().unwrap_or_default())
                                        } else {
                                            dest.clone()
                                        };
                                        self.message = format!(
                                            "Moved '{}' to '{}'",
                                            name,
                                            final_dest.display()
                                        );
                                        self.explorer_needs_refresh = true;
                                    }
                                    Err(e) => {
                                        self.message = e;
                                    }
                                },
                            }
                        }
                    }
                } else {
                    self.pending_move = None;
                }
                EngineAction::None
            }
            "confirm_sc_discard" => {
                if let Some(path) = self.pending_sc_discard.take() {
                    if action == "discard" {
                        if path.is_empty() {
                            self.sc_discard_all_unstaged();
                        } else {
                            self.sc_discard_file(&path);
                        }
                    }
                }
                EngineAction::None
            }
            // Second confirmation: one or more affected files couldn't be
            // copied to local history (see `Engine::capture_before_discard`).
            // Confirming resumes the same discard via
            // `pending_sc_discard_force`; cancelling drops it untouched.
            "confirm_sc_discard_uncapturable" => {
                if action == "discard" {
                    if let Some(path) = self.pending_sc_discard_force.clone() {
                        if path.is_empty() {
                            self.sc_discard_all_unstaged();
                        } else {
                            self.sc_discard_file(&path);
                        }
                    }
                } else {
                    self.pending_sc_discard_force = None;
                }
                EngineAction::None
            }
            "search_replace_all" => {
                if action == "replace" {
                    let root = self.cwd.clone();
                    self.start_project_replace(root);
                }
                EngineAction::None
            }
            "ext_remove" => {
                if let Some(name) = self.pending_ext_remove.take() {
                    match action {
                        "remove" | "keep_tools" => self.ext_remove(&name, false),
                        "remove_all" => self.ext_remove(&name, true),
                        _ => {} // cancel — do nothing
                    }
                }
                EngineAction::None
            }
            "ssh_passphrase" => {
                if action == "ok" {
                    let passphrase = input_value.unwrap_or("");
                    if let Some(op) = self.pending_git_remote_op.take() {
                        let dir =
                            git::find_repo_root(&self.cwd).unwrap_or_else(|| self.cwd.clone());
                        let result = match op.as_str() {
                            "push" => git::push_with_passphrase(&dir, passphrase),
                            "pull" => git::pull_with_passphrase(&dir, passphrase),
                            "fetch" => git::fetch_with_passphrase(&dir, passphrase),
                            _ => Err(format!("unknown git op: {}", op)),
                        };
                        match result {
                            Ok(msg) => {
                                let default_msg = match op.as_str() {
                                    "push" => "Pushed.",
                                    "pull" => "Already up to date.",
                                    "fetch" => "Fetched.",
                                    _ => "Done.",
                                };
                                self.message = if msg.is_empty() {
                                    default_msg.to_string()
                                } else {
                                    msg
                                };
                            }
                            Err(e) => self.message = format!("{}: {}", op, e),
                        }
                        self.sc_refresh();
                    }
                } else {
                    self.pending_git_remote_op = None;
                }
                EngineAction::None
            }
            "review_comment" => {
                // `Engine::change_review_start_comment` opened this
                // dialog and recorded which comment it's for in
                // `self.review_comment_target`; the resolution logic all
                // lives on that method's sibling so it can be unit-tested
                // directly without round-tripping a `Dialog`.
                self.apply_review_comment_dialog_result(action, input_value);
                EngineAction::None
            }
            tag if tag.starts_with("open_ext_url:") => {
                // Extension-provided link — user confirmed "Open".
                if action == "open" {
                    let url = &tag["open_ext_url:".len()..];
                    if is_safe_url(url) {
                        return EngineAction::OpenUrl(url.to_string());
                    }
                }
                EngineAction::None
            }
            "code_actions" => {
                if let Some(idx_str) = action.strip_prefix("apply_") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        if let Some(ca) = self.pending_code_action_choices.get(idx).cloned() {
                            self.pending_code_action_choices.clear();
                            if let Some(edit) = ca.edit {
                                let errors = self.apply_workspace_edit(edit);
                                self.message = if errors.is_empty() {
                                    format!("Applied: {}", ca.title)
                                } else {
                                    format!("Applied: {} (errors: {})", ca.title, errors.join("; "))
                                };
                            } else {
                                self.message = format!("No edit available for '{}'", ca.title);
                            }
                        }
                    }
                } else {
                    self.pending_code_action_choices.clear();
                }
                EngineAction::None
            }
            "close_tab_confirm" => {
                match action {
                    "save_close" => {
                        self.escape_to_normal();
                        let _ = self.save();
                        return self.execute_command("quit");
                    }
                    "discard" => {
                        self.escape_to_normal();
                        return self.execute_command("quit!");
                    }
                    _ => {} // cancel — do nothing
                }
                EngineAction::None
            }
            "quit_unsaved" => match action {
                "save_quit" => {
                    self.save_all_dirty();
                    EngineAction::SaveQuit
                }
                "discard_quit" => EngineAction::Quit,
                _ => EngineAction::None, // cancel
            },
            "file_changed" => {
                self.handle_file_watcher_action(action);
                EngineAction::None
            }
            "crash_report" => {
                if action == "report" {
                    if let Some(report) = self.pending_crash_report.take() {
                        self.open_url(&crate::core::swap::crash_report_issue_url(&report));
                    }
                } else {
                    self.pending_crash_report = None;
                }
                EngineAction::None
            }
            "acp_permission" => {
                // The one function that turns a dialog
                // dismissal into the ACP reply. `dialog_click_button`/
                // `handle_dialog_key`/`dialog_cancel` have already cleared
                // `self.dialog` by the time this runs — only
                // `acp_pending_permission` still needs draining, and taking
                // it here (rather than in the branches below) guarantees
                // every branch — including a stray "acp_permission" result
                // for a request that's somehow already gone — produces at
                // most one reply.
                let Some((request_id, req)) = self.acp_mut().pending_permission.take() else {
                    return EngineAction::None;
                };
                if self.acp().client.is_none() {
                    return EngineAction::None;
                }
                if action == "cancel" {
                    if let Some(client) = self.acp().client.as_ref() {
                        client.respond_to_client_request(
                            request_id,
                            Ok(crate::core::acp::permission_outcome_cancelled()),
                        );
                    }
                    return EngineAction::None;
                }
                // Otherwise `action` is the option_id of the button the
                // human clicked/hotkeyed (`acp_handle_permission_request`
                // built each `DialogButton::action` from `option_id`).
                //
                // Each `client.respond_to_client_request` call below
                // re-borrows `self.acp().client` immediately before use,
                // rather than holding one `client` reference across the
                // `remembered_decisions` mutation in between — the two now
                // live in the same `AcpSession` behind `Engine::acp_sessions`,
                // and unlike separate top-level `Engine` fields, a
                // `Vec` index can't be borrow-split field-by-field, so an
                // in-flight `&AcpClient` borrowed via `self.acp()` would
                // conflict with the `self.acp_mut()` mutation.
                match req.options.iter().find(|o| o.option_id == action) {
                    Some(opt) => {
                        if opt.kind == "allow_always" {
                            self.acp_mut()
                                .remembered_decisions
                                .insert(req.tool_call.kind.clone(), true);
                        } else if opt.kind == "reject_always" {
                            self.acp_mut()
                                .remembered_decisions
                                .insert(req.tool_call.kind.clone(), false);
                        }
                        if let Some(client) = self.acp().client.as_ref() {
                            client.respond_to_client_request(
                                request_id,
                                Ok(crate::core::acp::permission_outcome_selected(
                                    &opt.option_id,
                                )),
                            );
                        }
                    }
                    None => {
                        // Shouldn't happen — every dialog button's action
                        // is one of `req.options`' ids — but never leave
                        // the request unanswered on an unrecognized action.
                        if let Some(client) = self.acp().client.as_ref() {
                            client.respond_to_client_request(
                                request_id,
                                Ok(crate::core::acp::permission_outcome_cancelled()),
                            );
                        }
                    }
                }
                EngineAction::None
            }
            "acp_auth_choice" => {
                // "cancel" (Escape) and the "Continue without
                // auth" button both mean the same thing — the human
                // declined to pick a method, so proceed to `session/new`
                // unauthenticated and let the agent itself accept or
                // reject it. An agent advertising `authMethods` doesn't
                // necessarily mean auth is *required* right now.
                if action == "cancel" || action == "acp_auth_skip" {
                    self.acp_mut().authenticated = true;
                    self.acp_begin_session();
                    return EngineAction::None;
                }
                let Some(method) = self
                    .acp_mut()
                    .auth_methods
                    .iter()
                    .find(|m| m.id == action)
                    .cloned()
                else {
                    // Shouldn't happen — every dialog button's action is
                    // either "acp_auth_skip" or one of `acp_auth_methods`'
                    // own ids — but never strand the handshake on an
                    // unrecognized action; fall back to unauthenticated
                    // the same as an explicit skip.
                    self.acp_mut().authenticated = true;
                    self.acp_begin_session();
                    return EngineAction::None;
                };
                match method.kind {
                    crate::core::acp::AcpAuthMethodKind::Agent => {
                        if let Some(client) = self.acp_mut().client.as_mut() {
                            client.authenticate(&method.id);
                            self.message = format!("Authenticating via {}\u{2026}", method.name);
                        }
                    }
                    crate::core::acp::AcpAuthMethodKind::Terminal => {
                        self.acp_launch_terminal_login(&method.name, &method.args);
                    }
                }
                EngineAction::None
            }
            "check_nerd_fonts" => {
                if let Some(enabled) = match action {
                    "enable" => Some(true),
                    "disable" => Some(false),
                    _ => None, // cancel — leave the setting untouched
                } {
                    self.settings.use_nerd_fonts = Some(enabled);
                    crate::icons::set_nerd_fonts(enabled);
                    let state = if enabled { "enabled" } else { "disabled" };
                    self.message = if let Err(e) = self.settings.save() {
                        format!("Nerd Fonts {state} but failed to save: {e}")
                    } else {
                        format!("Nerd Fonts {state} and saved to settings.")
                    };
                }
                EngineAction::None
            }
            _ => EngineAction::None,
        }
    }

    /// Mark the active buffer as needing a swap write.
    pub fn swap_mark_dirty(&mut self) {
        if self.settings.swap_file {
            let id = self.active_buffer_id();
            self.swap_write_needed.insert(id);
        }
    }

    /// Periodically write swap files for dirty buffers.
    /// Called from both GTK and TUI event loops (~20 Hz).  The method only
    /// does real work when `updatetime` milliseconds have elapsed.
    pub fn tick_swap_files(&mut self) {
        if !self.settings.swap_file || self.swap_write_needed.is_empty() {
            return;
        }
        let elapsed = self.swap_last_write.elapsed().as_millis() as u32;
        if elapsed < self.settings.updatetime {
            return;
        }
        let buf_ids: Vec<BufferId> = self.swap_write_needed.drain().collect();
        for buf_id in buf_ids {
            self.swap_create_for_buffer(buf_id);
        }
        self.swap_last_write = std::time::Instant::now();
    }

    /// Delete the swap file for a single buffer.
    pub(crate) fn swap_delete_for_buffer(&self, buf_id: BufferId) {
        let state = match self.buffer_manager.get(buf_id) {
            Some(s) => s,
            None => return,
        };
        let canonical = match &state.canonical_path {
            Some(p) => p,
            None => return,
        };
        let swap_path = crate::core::swap::swap_path_for(canonical);
        crate::core::swap::delete_swap(&swap_path);
    }

    /// Delete swap files for ALL open buffers.  Called on clean shutdown.
    pub fn cleanup_all_swaps(&self) {
        for buf_id in self.buffer_manager.list() {
            self.swap_delete_for_buffer(buf_id);
        }
    }

    /// Emergency flush: write swap files for ALL dirty buffers immediately.
    /// Called from panic handlers to preserve unsaved work before crashing.
    /// Bypasses the `updatetime` debounce and `swap_write_needed` set.
    pub fn emergency_swap_flush(&self) {
        for buf_id in self.buffer_manager.list() {
            let is_dirty = self
                .buffer_manager
                .get(buf_id)
                .map(|s| s.dirty)
                .unwrap_or(false);
            if is_dirty {
                self.swap_create_for_buffer(buf_id);
            }
        }
    }

    /// Check all open buffers for stale swap files.
    /// Called after session restore to catch any crashed sessions.
    /// Check all open buffers for stale swap files.
    /// Called after session restore and after each swap recovery dialog.
    /// Only the first stale swap triggers a recovery dialog — remaining
    /// buffers are left alone so the next dialog dismissal re-scans them.
    pub fn swap_check_all_buffers(&mut self) {
        if !self.settings.swap_file {
            return;
        }
        let buf_ids = self.buffer_manager.list();
        for buf_id in buf_ids {
            if self.pending_swap_recovery.is_some() {
                // Already showing a recovery dialog — don't touch remaining
                // buffers so their stale swaps survive for the next re-scan.
                break;
            }
            self.swap_check_on_open(buf_id);
        }
        // Also scan the swap directory for orphaned swaps (files that
        // aren't in the restored session).
        self.swap_scan_stale();
    }

    /// If the previous run left a crash log, show a dialog offering to file
    /// it as a GitHub issue. Called once from `Engine::startup_inner` — see
    /// that function's `offer_crash_report_if_pending` call for why it's
    /// gated on `load_ambient_state` the same way `plugin_init`/
    /// `ext_refresh_quiet` are.
    ///
    /// `swap_check_all_buffers`/`swap_scan_stale` (run earlier in the same
    /// startup, via `restore_session_files`) already recovered any unsaved
    /// buffer content into swap files, so this dialog is purely about
    /// reporting the crash itself — it does not touch swap recovery state.
    pub fn offer_crash_report_if_pending(&mut self) {
        let Some(report) = crate::core::swap::take_crash_report() else {
            return;
        };
        self.pending_crash_report = Some(report);
        self.show_dialog(
            "crash_report",
            "VimCode Crashed Last Time",
            vec![
                "VimCode didn't exit cleanly on its last run.".to_string(),
                "Any unsaved changes were recovered from swap files.".to_string(),
                "Report this crash on GitHub?".to_string(),
            ],
            vec![
                DialogButton {
                    label: "Report on GitHub".to_string(),
                    hotkey: 'r',
                    action: "report".to_string(),
                },
                DialogButton {
                    label: "Dismiss".to_string(),
                    hotkey: 'd',
                    action: "dismiss".to_string(),
                },
            ],
        );
    }

    /// Re-check open buffers for stale swaps after a recovery dialog is dismissed.
    /// Unlike `swap_check_all_buffers`, this does NOT scan for orphaned swaps.
    pub(crate) fn swap_recheck_open_buffers(&mut self) {
        if !self.settings.swap_file {
            return;
        }
        let buf_ids = self.buffer_manager.list();
        for buf_id in buf_ids {
            if self.pending_swap_recovery.is_some() {
                break;
            }
            self.swap_check_on_open(buf_id);
        }
    }

    /// Scan the swap directory for stale swap files with dead PIDs that
    /// don't correspond to any currently-open buffer.  Opens the first
    /// orphaned file in a new tab and offers recovery.
    pub(crate) fn swap_scan_stale(&mut self) {
        if !self.settings.swap_file || self.pending_swap_recovery.is_some() {
            return;
        }
        let stale = crate::core::swap::find_stale_swaps();
        // Collect canonical paths of all currently-open buffers.
        let open_paths: std::collections::HashSet<PathBuf> = self
            .buffer_manager
            .list()
            .into_iter()
            .filter_map(|id| {
                self.buffer_manager
                    .get(id)
                    .and_then(|s| s.canonical_path.clone())
            })
            .collect();
        for (header, swap_path) in stale {
            if open_paths.contains(&header.file_path) {
                // Already handled by swap_check_all_buffers above.
                continue;
            }
            // The file from this stale swap isn't open — open it and offer recovery.
            if !header.file_path.exists() {
                // Original file is gone — the swap is the only remaining
                // copy of its last saved content. Open an empty buffer at
                // the missing path and offer the same Recover/Delete/Abort
                // choice `swap_check_on_open` offers when the file still
                // exists, instead of silently discarding that content.
                let Some((_, content)) = crate::core::swap::read_swap(&swap_path) else {
                    // Malformed swap file — nothing left to recover.
                    crate::core::swap::delete_swap(&swap_path);
                    continue;
                };
                self.open_file_in_tab(&header.file_path);
                let buffer_id = self.active_buffer_id();
                let fname = header
                    .file_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                self.pending_swap_recovery = Some(SwapRecovery {
                    swap_path: swap_path.clone(),
                    recovered_content: content,
                    buffer_id,
                    orphan: true,
                });
                self.show_dialog(
                    "swap_recovery",
                    "Swap File Found",
                    vec![
                        format!("\"{}\" no longer exists on disk,", fname),
                        "but a swap file with its last saved content was found.".to_string(),
                        format!("Original PID: {} (no longer running)", header.pid),
                    ],
                    vec![
                        DialogButton {
                            label: "Recover".into(),
                            hotkey: 'r',
                            action: "recover".into(),
                        },
                        DialogButton {
                            label: "Delete swap".into(),
                            hotkey: 'd',
                            action: "delete".into(),
                        },
                        DialogButton {
                            label: "Abort".into(),
                            hotkey: 'a',
                            action: "abort".into(),
                        },
                    ],
                );
                return;
            }
            // Open the file in a new tab.  `open_file_in_tab` calls
            // `swap_check_on_open` internally, which will detect the
            // stale swap and set `pending_swap_recovery` for us.
            self.open_file_in_tab(&header.file_path);
            if self.pending_swap_recovery.is_some() {
                return;
            }
        }
    }

    /// Accept the current ghost text by inserting it at the cursor.
    pub fn ai_accept_ghost(&mut self) {
        if let Some(ghost) = self.ai_ghost_text.take() {
            if !ghost.is_empty() {
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let char_idx = self.buffer().line_to_char(line) + col;
                let char_count = ghost.chars().count();
                self.insert_with_undo(char_idx, &ghost);
                self.view_mut().cursor.col += char_count;
            }
        }
        self.ai_ghost_clear();
    }

    /// Show the next ghost text alternative (Alt+]).
    pub fn ai_ghost_next_alt(&mut self) {
        if self.ai_ghost_alternatives.is_empty() {
            return;
        }
        self.ai_ghost_alt_idx = (self.ai_ghost_alt_idx + 1) % self.ai_ghost_alternatives.len();
        self.ai_ghost_text = Some(self.ai_ghost_alternatives[self.ai_ghost_alt_idx].clone());
    }

    /// Show the previous ghost text alternative (Alt+[).
    pub fn ai_ghost_prev_alt(&mut self) {
        if self.ai_ghost_alternatives.is_empty() {
            return;
        }
        let len = self.ai_ghost_alternatives.len();
        self.ai_ghost_alt_idx = (self.ai_ghost_alt_idx + len - 1) % len;
        self.ai_ghost_text = Some(self.ai_ghost_alternatives[self.ai_ghost_alt_idx].clone());
    }

    /// Re-send didOpen for all open buffers that match a given language ID.
    /// Called after a new server is detected/started mid-session.
    pub(crate) fn lsp_reopen_buffers_for_language(&mut self, lang_id: &str) {
        let buffers: Vec<(PathBuf, String)> = self
            .buffer_manager
            .list()
            .iter()
            .filter_map(|&bid| {
                let s = self.buffer_manager.get(bid)?;
                if s.lsp_language_id.as_deref() == Some(lang_id) {
                    let path = s.file_path.as_ref()?.clone();
                    Some((path, s.buffer.to_string()))
                } else {
                    None
                }
            })
            .collect();
        if let Some(mgr) = &mut self.lsp_manager {
            for (path, text) in buffers {
                let _ = mgr.notify_did_open(&path, &text);
            }
        }
    }

    /// Notify LSP that a file was saved.
    pub(crate) fn lsp_did_save(&mut self, buffer_id: BufferId) {
        if !self.settings.lsp_enabled {
            return;
        }
        let (path, text) = {
            let state = match self.buffer_manager.get(buffer_id) {
                Some(s) => s,
                None => return,
            };
            let path = match &state.file_path {
                Some(p) => p.clone(),
                None => return,
            };
            if state.lsp_language_id.is_none() {
                return;
            }
            (path, state.buffer.to_string())
        };
        if let Some(mgr) = &mut self.lsp_manager {
            mgr.notify_did_save(&path, &text);
        }
        // Also flush any pending didChange
        self.lsp_dirty_buffers.remove(&buffer_id);
    }

    /// Re-filter all stored diagnostics using the current extension manifests'
    /// `ignore_error_sources`. Called when the registry updates (the initial
    /// cache may lack the field, so diagnostics stored before the fetch need
    /// retroactive filtering).
    pub(crate) fn refilter_diagnostics(&mut self) {
        let ignored: HashSet<String> = self
            .ext_available_manifests()
            .iter()
            .flat_map(|m| m.lsp.ignore_error_sources.clone())
            .collect();
        if ignored.is_empty() {
            return;
        }
        for diagnostics in self.lsp_diagnostics.values_mut() {
            diagnostics.retain(|d| {
                if d.severity != DiagnosticSeverity::Error {
                    return true;
                }
                !d.source.as_deref().is_some_and(|s| ignored.contains(s))
            });
        }
    }

    /// Notify LSP that a file was closed.
    pub(crate) fn lsp_did_close(&mut self, buffer_id: BufferId) {
        let (notify_path, key_path) = match self.buffer_manager.get(buffer_id) {
            Some(s) => {
                let notify = match &s.file_path {
                    Some(p) => p.clone(),
                    None => return,
                };
                // Lsp_diagnostics is keyed by the URI-derived canonical
                // path (insertions in the Diagnostics handler use uri_to_path).
                // Removing by the buffer's original `file_path` is a no-op
                // when that path was relative, leaving stale diagnostics in
                // the gutter. canonical_path is cached at file-open time.
                let key = s.canonical_path.clone().unwrap_or_else(|| notify.clone());
                (notify, key)
            }
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            mgr.notify_did_close(&notify_path);
        }
        self.lsp_diagnostics.remove(&key_path);
        self.invalidate_explorer_indicators();
    }

    /// Flush any pending didChange notifications (called from UI poll loop).
    /// Request semantic tokens for a file from the LSP server.
    /// Multiple requests can be in flight simultaneously; responses are matched by request ID.
    pub fn lsp_request_semantic_tokens(&mut self, path: &Path) {
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(req_id) = mgr.request_semantic_tokens(path) {
                self.lsp_pending_semantic_tokens
                    .insert(req_id, path.to_path_buf());
            }
        }
    }

    pub fn lsp_flush_changes(&mut self) {
        if self.lsp_manager.is_none() {
            return;
        }
        let dirty: Vec<BufferId> = self.lsp_dirty_buffers.keys().copied().collect();
        for buffer_id in dirty {
            self.lsp_dirty_buffers.remove(&buffer_id);
            // `notify_path` is what we pass to LSP calls (path_to_uri canonicalizes
            // internally). `key_path` is the canonical path used to key our own
            // HashMaps (lsp_diagnostics, lsp_code_actions) — they're populated by
            // handlers that decode the URI back via uri_to_path, which always yields
            // the canonical absolute path. Removing by a relative `file_path` is a
            // no-op, so stale gutter markers persist after git discard / revert.
            let (notify_path, key_path, text) = {
                let state = match self.buffer_manager.get(buffer_id) {
                    Some(s) => s,
                    None => continue,
                };
                let notify = match &state.file_path {
                    Some(p) => p.clone(),
                    None => continue,
                };
                if state.lsp_language_id.is_none() {
                    continue;
                }
                let key = state
                    .canonical_path
                    .clone()
                    .unwrap_or_else(|| notify.clone());
                (notify, key, state.buffer.to_string())
            };
            // Clear stale position-based data immediately — line numbers from
            // the previous buffer state would highlight/annotate wrong lines.
            // Also reset the received flag so the indicator briefly returns
            // to `Initializing` until the re-requested tokens arrive.
            if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                state.semantic_tokens.clear();
                state.semantic_tokens_received = false;
            }
            self.lsp_diagnostics.remove(&key_path);
            self.invalidate_explorer_indicators();
            self.lsp_code_actions.remove(&key_path);
            self.lsp_code_action_last_line = None;
            if let Some(mgr) = &mut self.lsp_manager {
                mgr.notify_did_change(&notify_path, &text);
            }
            // Re-request semantic tokens after the server processes the change.
            self.lsp_request_semantic_tokens(&notify_path);
        }
    }

    /// Install `diagnostics` for `path`, replacing whatever was there, and
    /// fire `DiagnosticChanged` with the path so a plugin watching diagnostics
    /// (`vimcode.diagnostics.get`) can react without polling. Kept as its own
    /// method so a test can inject a diagnostic set and observe the event fire
    /// without needing a live `lsp_manager`.
    pub fn set_diagnostics_for_path(&mut self, path: PathBuf, diagnostics: Vec<Diagnostic>) {
        let path_str = path.to_string_lossy().to_string();
        self.lsp_diagnostics.insert(path, diagnostics);
        self.invalidate_explorer_indicators();
        self.plugin_event("DiagnosticChanged", &path_str);
    }

    /// Poll LSP for events. Called every frame from the UI event loop.
    /// Returns true if a redraw is needed.
    pub fn poll_lsp(&mut self) -> bool {
        let events = match &mut self.lsp_manager {
            Some(mgr) => mgr.poll_events(),
            None => return false,
        };
        if events.is_empty() {
            return false;
        }

        // Pre-compute canonical paths for visible buffers (once, not per-event).
        let visible_paths: Vec<PathBuf> = self
            .windows
            .values()
            .filter_map(|w| {
                self.buffer_manager
                    .get(w.buffer_id)?
                    .file_path
                    .as_ref()
                    .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
            })
            .collect();

        // Pre-compute ignored diagnostic error sources (once per poll batch).
        // Extensions can declare sources whose error-severity diagnostics should
        // be suppressed (e.g. "rust-analyzer" — its native type-check produces
        // false positives; real errors come from "rustc" via cargo check).
        let ignored_error_sources: HashSet<String> = self
            .ext_available_manifests()
            .iter()
            .flat_map(|m| m.lsp.ignore_error_sources.clone())
            .collect();

        let mut redraw = false;
        for event in events {
            match event {
                LspEvent::Initialized(server_id, ..) => {
                    // Mark server as responsive — initialization handshake is
                    // sufficient proof for servers that don't support semantic
                    // tokens (e.g. marksman).
                    if let Some(mgr) = self.lsp_manager.as_mut() {
                        mgr.mark_server_responded(server_id);
                    }
                    // Server is ready — re-open any already-open buffers
                    let buffers: Vec<(PathBuf, String)> = self
                        .buffer_manager
                        .list()
                        .iter()
                        .filter_map(|&bid| {
                            let s = self.buffer_manager.get(bid)?;
                            let p = s.file_path.as_ref()?.clone();
                            if s.lsp_language_id.is_some() {
                                Some((p, s.buffer.to_string()))
                            } else {
                                None
                            }
                        })
                        .collect();
                    if let Some(mgr) = &mut self.lsp_manager {
                        for (path, text) in &buffers {
                            let _ = mgr.notify_did_open(path, text);
                        }
                    }
                    // Request semantic tokens for all reopened buffers.
                    for (path, _) in &buffers {
                        self.lsp_request_semantic_tokens(path);
                    }
                }
                LspEvent::Diagnostics {
                    path, diagnostics, ..
                } => {
                    // Only redraw if diagnostics affect a currently visible buffer.
                    if !redraw && visible_paths.contains(&path) {
                        redraw = true;
                    }
                    // Filter out error-severity diagnostics from ignored sources
                    // (e.g. rust-analyzer native errors — real errors come from rustc).
                    let filtered = if ignored_error_sources.is_empty() {
                        diagnostics
                    } else {
                        diagnostics
                            .into_iter()
                            .filter(|d| {
                                if d.severity != DiagnosticSeverity::Error {
                                    return true; // keep non-errors from all sources
                                }
                                // Drop errors from ignored sources
                                !d.source
                                    .as_deref()
                                    .is_some_and(|s| ignored_error_sources.contains(s))
                            })
                            .collect()
                    };
                    self.set_diagnostics_for_path(path, filtered);
                }
                LspEvent::CompletionResponse {
                    request_id, items, ..
                } => {
                    if self.lsp_pending_completion == Some(request_id) {
                        // Popup completion response — populate display-only popup
                        self.lsp_pending_completion = None;
                        // Only show completion if still in Insert mode (or VSCode mode).
                        // The user may have pressed Escape between the request and response.
                        let in_insert = self.mode == Mode::Insert || self.is_vscode_mode();
                        if in_insert && !items.is_empty() {
                            let (cur_prefix, _) = self.completion_prefix_at_cursor();
                            let lsp_cands: Vec<String> = items
                                .iter()
                                .filter_map(|item| {
                                    let text = item.insert_text.as_deref().unwrap_or(&item.label);
                                    text.starts_with(&cur_prefix).then(|| text.to_string())
                                })
                                .collect();
                            if !lsp_cands.is_empty() {
                                self.completion_start_col =
                                    self.view().cursor.col - cur_prefix.chars().count();
                                // Merge into existing candidates instead
                                // of replacing — fresh LSP fetches at narrower
                                // prefixes can return a smaller set than the
                                // previous response, and items the user already
                                // saw shouldn't silently disappear. The narrow
                                // step in `trigger_completion` already pruned
                                // anything that no longer matches the prefix,
                                // so existing candidates are still valid.
                                for cand in lsp_cands {
                                    if !self
                                        .completion_candidates
                                        .iter()
                                        .any(|c| c.insert_text == cand)
                                    {
                                        self.completion_candidates
                                            .push(CompletionCandidate::plain(cand));
                                    }
                                }
                                if self.completion_idx.is_none() {
                                    self.completion_idx = Some(0);
                                }
                                self.completion_display_only = true;
                                self.completion_filter_prefix = cur_prefix;
                                redraw = true;
                            }
                        }
                    }
                    // else: stale response (request already superseded) — ignore
                }
                LspEvent::DefinitionResponse {
                    server_id,
                    locations,
                    ..
                } => {
                    if let Some(mgr) = self.lsp_manager.as_mut() {
                        mgr.mark_server_responded(server_id);
                    }
                    self.lsp_pending_definition = None;
                    self.message.clear();
                    if let Some(loc) = locations.first() {
                        let path = loc.path.clone();
                        let line = loc.range.start.line as usize;
                        // Open the file and jump
                        if path
                            != self
                                .buffer_manager
                                .get(self.active_buffer_id())
                                .and_then(|s| s.file_path.clone())
                                .unwrap_or_default()
                        {
                            let _ = self.open_file_with_mode(&path, OpenMode::Permanent);
                        }
                        // Jump to line/col
                        self.view_mut().cursor.line = line;
                        let line_text: String = self.buffer().content.line(line).chars().collect();
                        let col = lsp::utf16_offset_to_char(&line_text, loc.range.start.character);
                        self.view_mut().cursor.col = col;
                        self.ensure_cursor_visible();
                        redraw = true;
                    } else {
                        self.message = "No definition found".to_string();
                    }
                }
                LspEvent::HoverResponse {
                    server_id,
                    contents,
                    ..
                } => {
                    if let Some(mgr) = self.lsp_manager.as_mut() {
                        mgr.mark_server_responded(server_id);
                    }
                    self.lsp_pending_hover = None;
                    // Treat empty/whitespace-only hover as "no hover".
                    let text = contents.filter(|t| !t.trim().is_empty());
                    if let Some(text) = text {
                        self.lsp_hover_null_pos = None;
                        // Cancel "Loading..." auto-dismiss since we got real content.
                        self.editor_hover_dismiss_at = None;
                        if self.editor_hover.is_some() || self.editor_hover_has_focus {
                            // Popup already visible (keyboard hover or has diagnostics) — update it.
                            self.update_editor_hover_with_lsp(&text);
                        } else if let Some((line, col)) = self.lsp_hover_request_pos {
                            // Mouse hover: no popup yet — create one at the request position.
                            self.show_editor_hover(
                                line,
                                col,
                                &text,
                                EditorHoverSource::Lsp,
                                false,
                                true,
                            );
                        } else {
                            self.lsp_hover_text = Some(text);
                        }
                        redraw = true;
                    } else {
                        // LSP returned no hover — remember position to suppress re-requests.
                        if let Some(pos) = self.lsp_hover_request_pos.take() {
                            self.lsp_hover_null_pos = Some(pos);
                        }
                        if self.editor_hover.is_some()
                            && self
                                .editor_hover
                                .as_ref()
                                .is_some_and(|h| matches!(h.source, EditorHoverSource::Lsp))
                        {
                            // Dismiss "Loading..." popup (only if LSP-sourced)
                            self.dismiss_editor_hover();
                            redraw = true;
                        }
                    }
                }
                LspEvent::ServerExited {
                    server_id,
                    stderr,
                    was_initialized,
                } => {
                    let desc = self
                        .lsp_manager
                        .as_mut()
                        .map(|mgr| mgr.handle_server_exited(server_id))
                        .unwrap_or_else(|| format!("server {}", server_id));
                    if was_initialized {
                        self.message = format!("LSP {} exited", desc);
                    } else {
                        let snippet = lsp_stderr_snippet(&stderr);
                        self.message = format!("LSP {} failed to start: {}", desc, snippet);
                    }
                    redraw = true;
                }
                LspEvent::RegistryLookup { lang_id, .. } => {
                    // Mason registry lookups are no longer used. Ignore stale events.
                    self.lsp_lookup_in_flight.remove(&lang_id);
                }
                LspEvent::InstallComplete {
                    lang_id,
                    success,
                    output,
                } => {
                    self.lsp_installing.remove(&lang_id);
                    // Mark any matching LSP install notification as done.
                    self.notify_done_by_kind(
                        &NotificationKind::LspInstall,
                        if success {
                            Some("Install complete")
                        } else {
                            Some("Install failed")
                        },
                    );
                    // preLaunchTask completion: resume debug session after build task.
                    if let Some(task_label) = lang_id.strip_prefix("dap_task:") {
                        // Append task output to Debug Output panel.
                        for line in output.lines() {
                            self.dap_output_lines.push(line.to_string());
                        }
                        if success {
                            self.dap_output_lines.push(format!(
                                "[dap] Pre-launch task '{task_label}' completed successfully"
                            ));
                            self.dap_pre_launch_done = true;
                            // Resume the debug session with the stored language.
                            if let Some(lang) = self.dap_deferred_lang.take() {
                                self.dap_start_debug(&lang);
                            }
                        } else {
                            self.dap_output_lines
                                .push(format!("[dap] Pre-launch task '{task_label}' FAILED"));
                            self.message =
                                format!("Pre-launch task '{task_label}' failed — debug aborted");
                            self.dap_session_active = false;
                            self.debug_toolbar_visible = false;
                            self.dap_deferred_lang = None;
                        }
                        redraw = true;
                    } else if let Some(adapter_name) = lang_id.strip_prefix("dap:") {
                        if success {
                            self.message = format!(
                                "DAP adapter '{adapter_name}' installed — press F5 to debug"
                            );
                        } else {
                            let short =
                                output.lines().next().unwrap_or("unknown error").to_string();
                            self.message =
                                format!("DAP install failed for '{adapter_name}': {short}");
                        }
                        redraw = true;
                    } else if success {
                        // LSP install (from :ExtInstall): look up binary from extension manifest
                        // lang_id format is "ext:{ext_name}:lsp"
                        let ext_name = lang_id
                            .strip_prefix("ext:")
                            .and_then(|s| s.strip_suffix(":lsp"))
                            .unwrap_or(&lang_id);
                        let binary = self
                            .ext_available_manifests()
                            .into_iter()
                            .find(|m| m.name == ext_name)
                            .map(|m| m.lsp.binary.clone())
                            .unwrap_or_default();
                        if !binary.is_empty() {
                            // Register the binary so future files auto-start the server.
                            // Use the manifest's args (e.g. ["--stdio"]) so the
                            // server actually communicates correctly.
                            let manifest_args = self
                                .ext_available_manifests()
                                .into_iter()
                                .find(|m| m.name == ext_name)
                                .map(|m| m.lsp.args.clone())
                                .unwrap_or_default();
                            for lsp_lang in self
                                .ext_available_manifests()
                                .into_iter()
                                .find(|m| m.name == ext_name)
                                .map(|m| m.language_ids.clone())
                                .unwrap_or_default()
                            {
                                let config = lsp::LspServerConfig {
                                    command: binary.clone(),
                                    args: manifest_args.clone(),
                                    languages: vec![lsp_lang.clone()],
                                    ..Default::default()
                                };
                                if let Some(mgr) = &mut self.lsp_manager {
                                    mgr.add_registry_entry(config);
                                    mgr.ensure_server_for_language(&lsp_lang);
                                }
                                self.lsp_reopen_buffers_for_language(&lsp_lang);
                            }
                            self.message = format!(
                                "LSP server for '{ext_name}' installed and started ({binary})"
                            );
                            redraw = true;
                        } else {
                            self.message = format!(
                                "LSP for '{ext_name}' installed — reopen a file to activate"
                            );
                        }
                    } else {
                        let short = output.lines().next().unwrap_or("unknown error").to_string();
                        self.message = format!("LSP install failed: {short}");
                    }
                }
                LspEvent::ReferencesResponse { locations, .. } => {
                    self.lsp_pending_references = None;
                    if locations.is_empty() {
                        self.message = "No references found".to_string();
                    } else if locations.len() == 1 {
                        // Single result — jump directly like gd
                        let loc = &locations[0];
                        let path = loc.path.clone();
                        let line = loc.range.start.line as usize;
                        if path
                            != self
                                .buffer_manager
                                .get(self.active_buffer_id())
                                .and_then(|s| s.file_path.clone())
                                .unwrap_or_default()
                        {
                            let _ = self.open_file_with_mode(&path, OpenMode::Permanent);
                        }
                        self.view_mut().cursor.line = line;
                        let line_text: String = self.buffer().content.line(line).chars().collect();
                        let col = lsp::utf16_offset_to_char(&line_text, loc.range.start.character);
                        self.view_mut().cursor.col = col;
                        self.ensure_cursor_visible();
                    } else {
                        // Multiple results — populate the quickfix window.
                        // `qf_set_list` also snapshots whatever quickfix list
                        // was there before onto the `:colder`/`:cnewer` stack,
                        // same as `:grep`.
                        let n = locations.len();
                        let items = locations
                            .into_iter()
                            .map(|l| ProjectMatch {
                                file: l.path,
                                line: l.range.start.line as usize,
                                col: l.range.start.character as usize,
                                line_text: String::new(),
                            })
                            .collect();
                        // Focus the panel — Neovim convention for `gr` (Find References) is to
                        // land the user in the quickfix so j/k/Enter drive the result list
                        // without a follow-up `:copen`. `qf_set_list` already focuses whenever
                        // the new list is non-empty, which always holds here.
                        self.qf_set_list(None, items);
                        self.message = format!("{n} references found");
                    }
                    redraw = true;
                }
                LspEvent::ImplementationResponse { locations, .. } => {
                    self.lsp_pending_implementation = None;
                    self.message.clear();
                    if let Some(loc) = locations.first() {
                        let path = loc.path.clone();
                        let line = loc.range.start.line as usize;
                        if path
                            != self
                                .buffer_manager
                                .get(self.active_buffer_id())
                                .and_then(|s| s.file_path.clone())
                                .unwrap_or_default()
                        {
                            let _ = self.open_file_with_mode(&path, OpenMode::Permanent);
                        }
                        self.view_mut().cursor.line = line;
                        let line_text: String = self.buffer().content.line(line).chars().collect();
                        let col = lsp::utf16_offset_to_char(&line_text, loc.range.start.character);
                        self.view_mut().cursor.col = col;
                        self.ensure_cursor_visible();
                        redraw = true;
                    } else {
                        self.message = "No implementation found".to_string();
                    }
                }
                LspEvent::TypeDefinitionResponse { locations, .. } => {
                    self.lsp_pending_type_definition = None;
                    self.message.clear();
                    if let Some(loc) = locations.first() {
                        let path = loc.path.clone();
                        let line = loc.range.start.line as usize;
                        if path
                            != self
                                .buffer_manager
                                .get(self.active_buffer_id())
                                .and_then(|s| s.file_path.clone())
                                .unwrap_or_default()
                        {
                            let _ = self.open_file_with_mode(&path, OpenMode::Permanent);
                        }
                        self.view_mut().cursor.line = line;
                        let line_text: String = self.buffer().content.line(line).chars().collect();
                        let col = lsp::utf16_offset_to_char(&line_text, loc.range.start.character);
                        self.view_mut().cursor.col = col;
                        self.ensure_cursor_visible();
                        redraw = true;
                    } else {
                        self.message = "No type definition found".to_string();
                    }
                }
                LspEvent::SignatureHelpResponse {
                    request_id,
                    label,
                    params,
                    active_param,
                    ..
                } => {
                    if self.lsp_pending_signature == Some(request_id) {
                        self.lsp_pending_signature = None;
                        if !label.is_empty() {
                            self.lsp_signature_help = Some(SignatureHelpData {
                                label,
                                params,
                                active_param,
                            });
                        }
                        redraw = true;
                    }
                }
                LspEvent::FormattingResponse {
                    request_id, edits, ..
                } => {
                    if self.lsp_pending_formatting == Some(request_id) {
                        self.lsp_pending_formatting = None;
                        let buffer_id = self.active_buffer_id();
                        let had_edits = !edits.is_empty();
                        if had_edits {
                            self.apply_lsp_edits(buffer_id, edits);
                            // Mark buffer dirty so lsp_flush_changes sends didChange
                            // and re-requests semantic tokens on the next poll tick.
                            self.lsp_dirty_buffers.insert(buffer_id, true);
                        }
                        // If this was a format-on-save, perform the actual save now.
                        if self.format_on_save_pending.take() == Some(buffer_id) {
                            let _ = self.save();
                            if self.quit_after_format_save {
                                self.quit_after_format_save = false;
                                self.format_save_quit_ready = true;
                            }
                        } else if had_edits {
                            self.message = "Buffer formatted".to_string();
                        } else {
                            self.message = "No formatting changes".to_string();
                        }
                        redraw = true;
                    }
                }
                LspEvent::RenameResponse {
                    request_id,
                    workspace_edit,
                    error_message,
                    ..
                } => {
                    if self.lsp_pending_rename == Some(request_id) {
                        self.lsp_pending_rename = None;
                        let n = workspace_edit.changes.len();
                        if n > 0 {
                            let errors = self.apply_workspace_edit(workspace_edit);
                            self.message = if errors.is_empty() {
                                format!("Renamed in {n} file(s)")
                            } else {
                                format!("Renamed in {n} file(s) with errors: {}", errors.join("; "))
                            };
                        } else if let Some(err) = error_message {
                            self.message = format!("Rename failed: {err}");
                        } else {
                            self.message = "Rename: no changes returned by server".to_string();
                        }
                        redraw = true;
                    }
                }
                LspEvent::SemanticTokensResponse {
                    server_id,
                    request_id,
                    raw_data,
                } => {
                    if let Some(path) = self.lsp_pending_semantic_tokens.remove(&request_id) {
                        // Decode using the cached legend for this server.
                        // If the legend is missing (server restart, cache miss), keep
                        // existing tokens rather than silently replacing with empty.
                        if let Some(decoded) = self
                            .lsp_manager
                            .as_ref()
                            .and_then(|mgr| mgr.semantic_legend_for_server(server_id))
                            .map(|legend| lsp::decode_semantic_tokens(&raw_data, legend))
                        {
                            // Store on the matching buffer.
                            for &bid in self.buffer_manager.list().iter() {
                                if let Some(state) = self.buffer_manager.get_mut(bid) {
                                    if state.file_path.as_deref() == Some(path.as_path()) {
                                        state.semantic_tokens = decoded;
                                        // Record receipt even when the
                                        // server returns zero tokens. The
                                        // LSP status indicator uses this to
                                        // distinguish "haven't responded
                                        // yet" from "responded empty".
                                        state.semantic_tokens_received = true;
                                        redraw = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                LspEvent::CodeActionResponse {
                    request_id,
                    actions,
                    ..
                } => {
                    if self.lsp_pending_code_action == Some(request_id) {
                        self.lsp_pending_code_action = None;
                        let show_popup = self.lsp_show_code_action_popup_pending;
                        self.lsp_show_code_action_popup_pending = false;
                        if let Some((path, line)) = self.lsp_code_action_request_ctx.take() {
                            self.lsp_code_actions
                                .entry(path)
                                .or_default()
                                .insert(line, actions.clone());
                            if show_popup {
                                if actions.is_empty() {
                                    self.message = "No code actions available".to_string();
                                } else {
                                    self.show_code_actions_hover(line, actions);
                                }
                            }
                            redraw = true;
                        }
                    }
                }
                LspEvent::DocumentSymbolResponse {
                    request_id,
                    symbols,
                    ..
                } => {
                    if self.lsp_pending_document_symbols == Some(request_id) {
                        self.lsp_pending_document_symbols = None;
                        if self.picker_open && self.picker_source == PickerSource::CommandCenter {
                            self.picker_populate_document_symbols(symbols);
                            redraw = true;
                        }
                    }
                }
                LspEvent::WorkspaceSymbolResponse {
                    request_id,
                    symbols,
                    ..
                } => {
                    if self.lsp_pending_workspace_symbols == Some(request_id) {
                        self.lsp_pending_workspace_symbols = None;
                        if self.picker_open && self.picker_source == PickerSource::CommandCenter {
                            self.picker_populate_workspace_symbols(symbols);
                            redraw = true;
                        }
                    } else if self.lsp_pending_ai_mention_symbols == Some(request_id) {
                        // `@symbol` mention completion's own
                        // request — distinct pending-id field from the
                        // Command Center picker's above, so the two can
                        // never steal each other's response.
                        self.lsp_pending_ai_mention_symbols = None;
                        self.ai_mention_symbol_cache = symbols;
                        redraw = true;
                    }
                }
                LspEvent::WorkProgressBegin {
                    server_id,
                    token,
                    title,
                    message,
                    percentage,
                } => {
                    // Only request a redraw if the snapshot this
                    // feeds (the status-bar segment) actually changed — a
                    // server that repeats an identical begin payload for a
                    // token it already reported must not force a full
                    // repaint every time it does. See
                    // `LspManager::work_progress_begin`'s own doc.
                    if let Some(mgr) = self.lsp_manager.as_mut() {
                        if mgr.work_progress_begin(server_id, token, title, message, percentage) {
                            redraw = true;
                        }
                    }
                }
                LspEvent::WorkProgressReport {
                    server_id,
                    token,
                    message,
                    percentage,
                } => {
                    // Ditto — only the message/percentage actually
                    // changing warrants a redraw of the status segment.
                    if let Some(mgr) = self.lsp_manager.as_mut() {
                        if mgr.work_progress_report(server_id, &token, message, percentage) {
                            redraw = true;
                        }
                    }
                }
                LspEvent::WorkProgressEnd { server_id, token } => {
                    // Ditto — a stray `end` for a token already gone
                    // (or already ended) changes nothing on screen.
                    if let Some(mgr) = self.lsp_manager.as_mut() {
                        if mgr.work_progress_end(server_id, &token) {
                            redraw = true;
                        }
                    }
                }
            }
        }
        redraw
    }

    /// Request LSP completion at cursor position.
    pub(crate) fn lsp_request_completion(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_completion(&path, line, col_utf16) {
                self.lsp_pending_completion = Some(id);
            }
        }
    }

    /// Request LSP go-to-definition at cursor position.
    pub fn lsp_request_definition(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_definition(&path, line, col_utf16) {
                self.lsp_pending_definition = Some(id);
                self.message = "Jumping to definition...".to_string();
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Return which LSP navigation commands are available for the current buffer.
    /// Returns a list of (label, keybind, command_url) triples.
    pub(crate) fn lsp_goto_links(&self) -> Vec<(&'static str, &'static str, &'static str)> {
        let mut result = Vec::new();
        if !self.settings.lsp_enabled {
            return result;
        }
        let Some(path) = self.active_buffer_path() else {
            return result;
        };
        let Some(mgr) = &self.lsp_manager else {
            return result;
        };
        if mgr.server_supports(&path, "definitionProvider") {
            // `gd` is Vim's local-declaration motion, not this LSP command
            // (:h gd) — the tag-jump `Ctrl-]` is what invokes the server.
            result.push(("Definition", "Ctrl+]", "command:definition"));
        }
        if mgr.server_supports(&path, "typeDefinitionProvider") {
            result.push(("Type Definition", "gy", "command:type_definition"));
        }
        if mgr.server_supports(&path, "implementationProvider") {
            result.push(("Implementations", "gi", "command:implementation"));
        }
        if mgr.server_supports(&path, "referencesProvider") {
            result.push(("References", "gr", "command:references"));
        }
        result
    }

    // Link extraction from hover markdown is now in
    // `core::markdown::hover_markdown_structure` — hover popups use
    // quadraui's `render_markdown_to_styled`, which resolves link ranges itself.

    /// Execute an LSP navigation command from a hover popup link.
    /// Moves the cursor to the given position before invoking the LSP request.
    pub fn execute_hover_goto(&mut self, command: &str) {
        // Get the anchor position from the hover popup before dismissing it.
        let (line, col) = if let Some(hover) = &self.editor_hover {
            (hover.anchor_line, hover.anchor_col)
        } else {
            return;
        };
        self.dismiss_editor_hover();
        // Move cursor to the hover anchor position.
        let view = self.view_mut();
        view.cursor.line = line;
        view.cursor.col = col;
        self.push_jump_location();
        match command {
            "command:definition" => self.lsp_request_definition(),
            "command:type_definition" => self.lsp_request_type_definition(),
            "command:implementation" => self.lsp_request_implementation(),
            "command:references" => self.lsp_request_references(),
            _ => {
                // Try dispatching as a command URI to plugin commands.
                self.execute_command_uri(command);
            }
        }
    }

    /// Decode percent-encoded characters in a string (e.g. `%20` → space).
    pub fn percent_decode(input: &str) -> String {
        let mut result = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    result.push((hi << 4 | lo) as char);
                    i += 3;
                    continue;
                }
            }
            result.push(bytes[i] as char);
            i += 1;
        }
        result
    }

    /// Execute a `command:Name` or `command:Name?args` URI.
    /// Returns `true` if a matching command was found and executed.
    pub fn execute_command_uri(&mut self, url: &str) -> bool {
        let rest = match url.strip_prefix("command:") {
            Some(r) => r,
            None => return false,
        };
        if rest.is_empty() {
            return false;
        }
        let (cmd_name, cmd_args) = match rest.split_once('?') {
            Some((name, args)) => (name, Self::percent_decode(args)),
            None => (rest, String::new()),
        };
        if cmd_name.is_empty() {
            return false;
        }
        self.plugin_run_command(cmd_name, &cmd_args)
    }

    /// Request LSP hover at cursor position.
    /// Request LSP hover at a specific buffer position (not necessarily the cursor).
    pub(crate) fn lsp_request_hover_at(&mut self, line: usize, col: usize) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let Some(state) = self.buffer_manager.get(self.active_buffer_id()) else {
            return;
        };
        let Some(path) = state.file_path.as_ref().cloned() else {
            return;
        };
        let line_text: String = state.buffer.content.line(line).chars().collect();
        let col_utf16 = lsp::char_to_utf16_offset(&line_text, col);
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_hover(&path, line as u32, col_utf16) {
                self.lsp_pending_hover = Some(id);
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Request code actions at the exact cursor position.
    /// Called proactively after cursor settles (150ms debounce) and on-demand via `<leader>ca`.
    pub fn lsp_request_code_actions_for_line(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        // Don't send if a request is already in flight.
        if self.lsp_pending_code_action.is_some() {
            return;
        }
        self.ensure_lsp_manager();
        let Some((path, lsp_line, col_utf16)) = self.lsp_cursor_position() else {
            return;
        };
        let line = lsp_line as usize;
        // Clear stale cache for this line — actions depend on exact column.
        if let Some(line_map) = self.lsp_code_actions.get_mut(&path) {
            line_map.remove(&line);
        }
        // Build diagnostics JSON for lines touching the cursor line.
        let diags_json = self.diagnostics_json_for_line(&path, line);
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_code_action(&path, lsp_line, col_utf16, diags_json) {
                self.lsp_pending_code_action = Some(id);
                self.lsp_code_action_last_line = Some((path.clone(), line));
                self.lsp_code_action_request_ctx = Some((path, line));
            }
        }
    }

    /// Build a JSON array of diagnostics touching a specific line (for code action context).
    ///
    /// Uses the canonical key `Engine::lsp_diagnostics` is stored under;
    /// a raw path lookup would miss when the buffer was opened through a non-canonical path.
    pub(crate) fn diagnostics_json_for_line(&self, _path: &Path, line: usize) -> serde_json::Value {
        let diags = match self
            .active_buffer_diagnostics_key()
            .and_then(|key| self.lsp_diagnostics.get(&key))
        {
            Some(d) => d,
            None => return serde_json::json!([]),
        };
        let arr: Vec<serde_json::Value> = diags
            .iter()
            .filter(|d| {
                let start = d.range.start.line as usize;
                let end = d.range.end.line as usize;
                line >= start && line <= end
            })
            .map(|d| {
                serde_json::json!({
                    "range": {
                        "start": { "line": d.range.start.line, "character": d.range.start.character },
                        "end": { "line": d.range.end.line, "character": d.range.end.character }
                    },
                    "severity": d.severity as i32,
                    "message": d.message
                })
            })
            .collect();
        serde_json::Value::Array(arr)
    }

    #[allow(dead_code)]
    pub fn has_code_actions_on_line(&self, line: usize) -> bool {
        let Some(path) = self.active_buffer_path() else {
            return false;
        };
        self.lsp_code_actions
            .get(&path)
            .and_then(|m| m.get(&line))
            .is_some_and(|v| !v.is_empty())
    }

    /// Show code actions for the current line in an editor hover popup.
    /// If cached actions exist, shows immediately. Otherwise fires an LSP request
    /// and `lsp_show_code_action_popup_pending` causes the response handler to
    /// display the popup when results arrive.
    pub fn show_code_actions_popup(&mut self) {
        if self.active_buffer_path().is_none() {
            return;
        }
        // Always make a fresh request — code actions depend on exact cursor column.
        self.lsp_show_code_action_popup_pending = true;
        self.lsp_request_code_actions_for_line();
        if self.lsp_pending_code_action.is_none() {
            self.lsp_show_code_action_popup_pending = false;
            self.message = "No code actions available".to_string();
        }
    }

    pub(crate) fn show_code_actions_hover(&mut self, _line: usize, actions: Vec<lsp::CodeAction>) {
        let buttons: Vec<DialogButton> = actions
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let kind_str = a
                    .kind
                    .as_deref()
                    .map(|k| format!(" ({})", k))
                    .unwrap_or_default();
                DialogButton {
                    label: format!("{}{}", a.title, kind_str),
                    hotkey: '\0', // no single-key hotkey
                    action: format!("apply_{}", i),
                }
            })
            .collect();
        self.pending_code_action_choices = actions;
        self.show_dialog("code_actions", "Code Actions", vec![], buttons);
    }

    /// Request LSP find-references at cursor position.
    pub fn lsp_request_references(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_references(&path, line, col_utf16) {
                self.lsp_pending_references = Some(id);
                self.message = "Finding references...".to_string();
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Request LSP go-to-implementation at cursor position.
    pub(crate) fn lsp_request_implementation(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_implementation(&path, line, col_utf16) {
                self.lsp_pending_implementation = Some(id);
                self.message = "Finding implementation...".to_string();
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Request LSP go-to-type-definition at cursor position.
    pub(crate) fn lsp_request_type_definition(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_type_definition(&path, line, col_utf16) {
                self.lsp_pending_type_definition = Some(id);
                self.message = "Finding type definition...".to_string();
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Request LSP signature help at cursor position (triggered in insert mode).
    pub(crate) fn lsp_request_signature_help(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        // Signature help fires from `handle_insert_key` (`(` / `,` keystrokes)
        // BEFORE `handle_key` reaches the line that marks the buffer dirty,
        // and well before the UI loop's normal `lsp_flush_changes` poll. So
        // the LSP server's view of the buffer is stale at this point: the
        // request would point past a character the server doesn't yet know
        // about, and rust-analyzer would respond with no signatures.
        // Mark the active buffer dirty ourselves and flush synchronously so
        // the server sees the current text + cursor position together.
        let active_id = self.active_buffer_id();
        self.lsp_dirty_buffers.insert(active_id, true);
        self.lsp_flush_changes();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_signature_help(&path, line, col_utf16) {
                self.lsp_pending_signature = Some(id);
            }
        }
    }

    /// Request LSP formatting for the current buffer.
    pub fn lsp_format_current(&mut self) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, _line, _col) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        let tab_size = self.settings.tabstop as u32;
        let insert_spaces = self.settings.expand_tab;
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_formatting(&path, tab_size, insert_spaces) {
                self.lsp_pending_formatting = Some(id);
                self.message = "Formatting...".to_string();
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Request LSP rename of the symbol at cursor.
    pub(crate) fn lsp_request_rename(&mut self, new_name: &str) {
        if !self.settings.lsp_enabled {
            return;
        }
        self.ensure_lsp_manager();
        let (path, line, col_utf16) = match self.lsp_cursor_position() {
            Some(v) => v,
            None => return,
        };
        let new_name = new_name.to_string();
        if let Some(mgr) = &mut self.lsp_manager {
            if let Some(id) = mgr.request_rename(&path, line, col_utf16, &new_name) {
                self.lsp_pending_rename = Some(id);
                self.message = format!("Renaming to '{new_name}'...");
            } else if mgr.is_server_initializing(&path) {
                self.message = "LSP server initializing...".to_string();
            } else {
                self.message = "No LSP server for this file".to_string();
            }
        }
    }

    /// Apply a list of LSP text edits to a buffer as a single undo group.
    /// Edits must be applied in reverse order (last first) to preserve offsets.
    pub(crate) fn apply_lsp_edits(&mut self, buffer_id: BufferId, mut edits: Vec<FormattingEdit>) {
        if edits.is_empty() {
            return;
        }
        // Sort in reverse start order so applying one edit doesn't shift others
        edits.sort_by(|a, b| {
            b.range
                .start
                .line
                .cmp(&a.range.start.line)
                .then(b.range.start.character.cmp(&a.range.start.character))
        });
        // Start undo group on the target buffer (not necessarily the active buffer).
        let cursor = self
            .windows
            .values()
            .find(|w| w.buffer_id == buffer_id)
            .map(|w| w.view.cursor)
            .unwrap_or_default();
        if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
            state.start_undo_group(cursor);
        }
        for edit in &edits {
            let state = match self.buffer_manager.get(buffer_id) {
                Some(s) => s,
                None => break,
            };
            let content = state.buffer.content.clone();
            let total_lines = content.len_lines();
            let start_line = (edit.range.start.line as usize).min(total_lines.saturating_sub(1));
            let end_line = (edit.range.end.line as usize).min(total_lines.saturating_sub(1));

            let start_line_text: String = content.line(start_line).chars().collect();
            let end_line_text: String = content.line(end_line).chars().collect();

            let start_char =
                lsp::utf16_offset_to_char(&start_line_text, edit.range.start.character);
            let end_char = lsp::utf16_offset_to_char(&end_line_text, edit.range.end.character);

            let start_offset = content.line_to_char(start_line) + start_char;
            let end_offset = content.line_to_char(end_line) + end_char;

            if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
                if end_offset > start_offset {
                    let deleted: String = state
                        .buffer
                        .content
                        .slice(start_offset..end_offset)
                        .chars()
                        .collect();
                    state.buffer.content.remove(start_offset..end_offset);
                    state.record_delete(start_offset, &deleted);
                }
                if !edit.new_text.is_empty() {
                    state.buffer.content.insert(start_offset, &edit.new_text);
                    state.record_insert(start_offset, &edit.new_text);
                }
                state.dirty = true;
            }
        }
        if let Some(state) = self.buffer_manager.get_mut(buffer_id) {
            // Not necessarily the active buffer/window, so there's no engine
            // view cursor to read for "after" — reuse the same position the
            // group started at (LSP edits don't move the caller's cursor).
            state.finish_undo_group(cursor);
            // Clear stale semantic tokens immediately — positions are now wrong.
            state.semantic_tokens.clear();
        }
        // Mark buffer dirty so the next LSP flush sends didChange + re-requests tokens.
        self.lsp_dirty_buffers.insert(buffer_id, true);
    }

    /// Apply a workspace-wide rename edit. Returns one error message per
    /// file this couldn't be applied to (empty on full success).
    ///
    /// For an already-open file, this delegates to [`Self::apply_lsp_edits`]
    /// (undo-grouped, UTF-16-aware). For a closed file, this first opens it
    /// into a buffer (which canonicalizes the path), then applies edits through
    /// the same undo-grouped path an already-open file gets, rather than a raw
    /// disk write. This ensures consistency when a buffer is open under a
    /// differently-spelled but equal path.
    pub(crate) fn apply_workspace_edit(&mut self, we: WorkspaceEdit) -> Vec<String> {
        let mut errors = Vec::new();
        for file_edit in we.changes {
            // Try to find an already-open buffer for this path.
            let buffer_id = self.buffer_manager.list().into_iter().find(|&bid| {
                self.buffer_manager
                    .get(bid)
                    .and_then(|s| s.file_path.as_deref())
                    .map(|p| p == file_edit.path)
                    .unwrap_or(false)
            });

            let buffer_id = match buffer_id {
                Some(bid) => bid,
                None => match self.buffer_manager.open_file(&file_edit.path) {
                    Ok(bid) => bid,
                    Err(e) => {
                        errors.push(format!("{}: {e}", file_edit.path.display()));
                        continue;
                    }
                },
            };
            self.apply_lsp_edits(buffer_id, file_edit.edits);
        }
        errors
    }

    /// Get the cursor's file path, line, and UTF-16 column for LSP requests.
    pub(crate) fn lsp_cursor_position(&self) -> Option<(PathBuf, u32, u32)> {
        let state = self.buffer_manager.get(self.active_buffer_id())?;
        let path = state.file_path.as_ref()?.clone();
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let line_text: String = state.buffer.content.line(line).chars().collect();
        let col_utf16 = lsp::char_to_utf16_offset(&line_text, col);
        Some((path, line as u32, col_utf16))
    }

    /// Jump to the next diagnostic in the current buffer.
    pub fn jump_next_diagnostic(&mut self) {
        let path = self
            .buffer_manager
            .get(self.active_buffer_id())
            .and_then(|s| s.file_path.as_ref())
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()));
        let path = match path {
            Some(p) => p,
            None => return,
        };
        let diags = match self.lsp_diagnostics.get(&path) {
            Some(d) if !d.is_empty() => d,
            _ => {
                self.message = "No diagnostics".to_string();
                return;
            }
        };
        let cur_line = self.view().cursor.line as u32;
        let cur_char = self.view().cursor.col as u32;

        // Find the first diagnostic after the current cursor position
        let next = diags.iter().find(|d| {
            d.range.start.line > cur_line
                || (d.range.start.line == cur_line && d.range.start.character > cur_char)
        });
        let diag = next.unwrap_or(&diags[0]).clone();

        let line = diag.range.start.line as usize;
        self.view_mut().cursor.line = line;
        let line_text: String = self.buffer().content.line(line).chars().collect();
        self.view_mut().cursor.col =
            lsp::utf16_offset_to_char(&line_text, diag.range.start.character);
        self.message = format!("{}: {}", diag.severity.symbol(), diag.message);
    }

    /// Jump to the previous diagnostic in the current buffer.
    pub fn jump_prev_diagnostic(&mut self) {
        let path = self
            .buffer_manager
            .get(self.active_buffer_id())
            .and_then(|s| s.file_path.as_ref())
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()));
        let path = match path {
            Some(p) => p,
            None => return,
        };
        let diags = match self.lsp_diagnostics.get(&path) {
            Some(d) if !d.is_empty() => d,
            _ => {
                self.message = "No diagnostics".to_string();
                return;
            }
        };
        let cur_line = self.view().cursor.line as u32;
        let cur_char = self.view().cursor.col as u32;

        // Find the last diagnostic before the current cursor position
        let prev = diags.iter().rev().find(|d| {
            d.range.start.line < cur_line
                || (d.range.start.line == cur_line && d.range.start.character < cur_char)
        });
        let diag = prev.unwrap_or(diags.last().unwrap()).clone();

        let line = diag.range.start.line as usize;
        self.view_mut().cursor.line = line;
        let line_text: String = self.buffer().content.line(line).chars().collect();
        self.view_mut().cursor.col =
            lsp::utf16_offset_to_char(&line_text, diag.range.start.character);
        self.message = format!("{}: {}", diag.severity.symbol(), diag.message);
    }

    /// Shut down all LSP servers (called on quit).
    pub fn lsp_shutdown(&mut self) {
        if let Some(mgr) = &mut self.lsp_manager {
            mgr.shutdown_all();
        }
        self.lsp_manager = None;
    }

    /// Get diagnostic counts for the current buffer (for status bar).
    pub fn diagnostic_counts(&self) -> (usize, usize) {
        let path = self
            .buffer_manager
            .get(self.active_buffer_id())
            .and_then(|s| s.file_path.as_ref())
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()));
        let path = match path {
            Some(p) => p,
            None => return (0, 0),
        };
        let diags = match self.lsp_diagnostics.get(&path) {
            Some(d) => d,
            None => return (0, 0),
        };
        let errors = diags
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .count();
        let warnings = diags
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Warning)
            .count();
        (errors, warnings)
    }

    /// Flatten every diagnostic currently known across *all* buffers into
    /// quickfix items, for the status bar's "Problems" counter —
    /// clicking it opens this workspace-wide list, matching VS Code's
    /// Problems panel (which is workspace-wide even though the status bar
    /// counter itself, [`Self::diagnostic_counts`], stays scoped to the
    /// active buffer). Sorted by severity (errors first) and then by file
    /// and line, so the most actionable entries land at the top regardless
    /// of which file each buffer happened to report diagnostics for first.
    pub fn diagnostics_as_quickfix_items(&self) -> Vec<ProjectMatch> {
        let mut items: Vec<(DiagnosticSeverity, ProjectMatch)> = self
            .lsp_diagnostics
            .iter()
            .flat_map(|(path, diags)| {
                diags.iter().map(move |d| {
                    (
                        d.severity,
                        ProjectMatch {
                            file: path.clone(),
                            line: d.range.start.line as usize,
                            col: d.range.start.character as usize,
                            line_text: format!("{}: {}", d.severity.symbol(), d.message),
                        },
                    )
                })
            })
            .collect();
        items.sort_by(|(sev_a, a), (sev_b, b)| {
            sev_a
                .cmp(sev_b)
                .then_with(|| a.file.cmp(&b.file))
                .then_with(|| a.line.cmp(&b.line))
        });
        items.into_iter().map(|(_, m)| m).collect()
    }
}

#[cfg(test)]
mod lsp_stderr_snippet_tests {
    use super::lsp_stderr_snippet;

    /// Truncating a line where a two-byte UTF-8 character straddles byte
    /// offset 100 must not panic when creating the status message.
    /// Regression test: byte-indexed slicing on arbitrary LSP subprocess
    /// stderr can land mid-codepoint and panic.
    #[test]
    fn multibyte_char_straddling_byte_100_does_not_panic() {
        // 99 ASCII bytes, then 'é' (2 UTF-8 bytes) spanning bytes 99..101,
        // so a slice at byte offset 100 lands mid-codepoint.
        let mut stderr = "a".repeat(99);
        stderr.push('é');
        stderr.push_str("more trailing text past the truncation point");

        let snippet = lsp_stderr_snippet(&stderr);

        // Must be valid UTF-8 (guaranteed by type) and capped in display
        // width, not silently unbounded.
        assert!(quadraui::tui::display_width(snippet) <= 100);
    }

    #[test]
    fn short_stderr_is_returned_unchanged() {
        let stderr = "connection refused\n";
        assert_eq!(lsp_stderr_snippet(stderr), "connection refused");
    }

    #[test]
    fn finds_first_non_empty_line() {
        let stderr = "\n   \nreal error here\nsecond line\n";
        assert_eq!(lsp_stderr_snippet(stderr), "real error here");
    }

    #[test]
    fn falls_back_when_all_lines_empty() {
        let stderr = "\n   \n\t\n";
        assert_eq!(lsp_stderr_snippet(stderr), "no output");
    }
}

#[cfg(test)]
mod diagnostics_json_for_line_tests {
    use super::*;

    /// `Engine::lsp_diagnostics` is keyed by the canonical absolute
    /// path, so `diagnostics_json_for_line` — which fed diagnostic
    /// context to LSP code-action requests — must look diagnostics up
    /// through `active_buffer_diagnostics_key()`, the same key the gutter
    /// and hover lookups use, not through the raw `file_path` a buffer was
    /// opened with. Opens the file through a `..` segment so the two paths
    /// differ on every platform, not just macOS's symlinked temp dir.
    #[test]
    fn finds_diagnostics_for_a_non_canonical_buffer_path() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_1373_diag_json_{:?}",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("dk1373.txt");
        std::fs::write(&file, "one\ntwo\nthree\n").unwrap();

        let via_dotdot = dir.join("sub").join("..").join("dk1373.txt");
        let canonical = via_dotdot.canonicalize().unwrap();
        assert_ne!(
            via_dotdot, canonical,
            "test setup sanity: the open path must differ from the \
             canonical one, otherwise this test cannot reach the bug"
        );

        let mut engine = Engine::new_for_test();
        engine
            .open_file_with_mode(&via_dotdot, OpenMode::Permanent)
            .unwrap();

        engine.lsp_diagnostics.insert(
            canonical,
            vec![Diagnostic {
                range: lsp::LspRange {
                    start: lsp::LspPosition {
                        line: 1,
                        character: 0,
                    },
                    end: lsp::LspPosition {
                        line: 1,
                        character: 3,
                    },
                },
                severity: DiagnosticSeverity::Error,
                message: "non-canonical code-action diagnostic".to_string(),
                source: None,
                code: None,
            }],
        );

        let json = engine.diagnostics_json_for_line(&via_dotdot, 1);
        let arr = json.as_array().expect("expected a JSON array");
        assert_eq!(
            arr.len(),
            1,
            "diagnostic on line 1 must be found through the canonical key \
             even though the buffer was opened via a non-canonical path \
             ({via_dotdot:?}); json: {json:?}"
        );
        assert_eq!(arr[0]["message"], "non-canonical code-action diagnostic");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod swap_scan_stale_orphan_tests {
    use super::*;
    use std::io::Write as _;

    /// An orphaned swap — the swap file exists but its original file no
    /// longer does, e.g. a restart after the containing folder was
    /// deleted — must offer recovery into a new buffer at the missing
    /// path, never be silently discarded.
    ///
    /// **Verified RED against unfixed `develop`:** before this fix,
    /// `swap_scan_stale`'s `!header.file_path.exists()` branch called
    /// `crate::core::swap::delete_swap` and `continue`d with no dialog at
    /// all — `pending_swap_recovery` stayed `None` and the swap file (the
    /// only remaining copy of the content) was gone before this assertion
    /// could even run.
    #[test]
    fn orphaned_swap_offers_recovery_instead_of_silent_delete() {
        let home = std::env::temp_dir().join(format!(
            "vimcode_test_orphan_swap_recovery_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let _guard = crate::core::paths::set_test_home(&home);

        let missing_file = home.join("deleted_project").join("gone.txt");
        let swap_path = crate::core::swap::swap_path_for(&missing_file);
        std::fs::create_dir_all(swap_path.parent().unwrap()).unwrap();

        // Write the swap file directly — `crate::core::swap::write_swap`
        // is a no-op under `cfg(test)`, same reasoning as
        // `swap::tests::test_swap_roundtrip`.
        let mut f = std::fs::File::create(&swap_path).unwrap();
        writeln!(f, "VIMCODE_SWAP_V1").unwrap();
        writeln!(f, "path: {}", missing_file.display()).unwrap();
        writeln!(f, "pid: 999999999").unwrap(); // a definitely-dead PID
        writeln!(f, "modified: 2026-01-01T00:00:00Z").unwrap();
        writeln!(f, "---").unwrap();
        f.write_all(b"recovered content\n").unwrap();
        drop(f);

        let mut e = Engine::new_for_test();
        e.settings.swap_file = true;
        e.swap_scan_stale();

        assert!(
            e.pending_swap_recovery.is_some(),
            "an orphaned swap (original file missing) must open a \
             recovery dialog, not be silently discarded"
        );
        assert!(
            swap_path.exists(),
            "the swap file itself must not be deleted before the user \
             chooses Recover/Delete/Abort"
        );
        let dlg = e.dialog.as_ref().expect("recovery dialog must be shown");
        assert_eq!(dlg.tag, "swap_recovery");
        assert!(
            dlg.body.iter().any(|l| l.contains("gone.txt")),
            "dialog must name the missing file; body: {:?}",
            dlg.body
        );

        let recovery = e.pending_swap_recovery.as_ref().unwrap();
        assert_eq!(recovery.recovered_content, "recovered content\n");

        let _ = std::fs::remove_dir_all(&home);
    }

    /// Choosing "Recover" on an orphaned swap must populate the new
    /// buffer with the swap's content and mark it dirty, so the user can
    /// save it back to the path it was recovered from.
    #[test]
    fn recovering_an_orphaned_swap_populates_the_new_buffer() {
        let home = std::env::temp_dir().join(format!(
            "vimcode_test_orphan_swap_recover_action_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let _guard = crate::core::paths::set_test_home(&home);

        let missing_file = home.join("recovered.txt");
        let swap_path = crate::core::swap::swap_path_for(&missing_file);
        std::fs::create_dir_all(swap_path.parent().unwrap()).unwrap();

        let mut f = std::fs::File::create(&swap_path).unwrap();
        writeln!(f, "VIMCODE_SWAP_V1").unwrap();
        writeln!(f, "path: {}", missing_file.display()).unwrap();
        writeln!(f, "pid: 999999999").unwrap();
        writeln!(f, "modified: 2026-01-01T00:00:00Z").unwrap();
        writeln!(f, "---").unwrap();
        f.write_all(b"the last saved content\n").unwrap();
        drop(f);

        let mut e = Engine::new_for_test();
        e.settings.swap_file = true;
        e.swap_scan_stale();
        assert!(e.pending_swap_recovery.is_some());

        let result = e.process_swap_dialog_action("recover");
        assert!(matches!(result, EngineAction::None));
        assert!(e.pending_swap_recovery.is_none());

        let buffer_id = e.active_buffer_id();
        let state = e.buffer_manager.get(buffer_id).unwrap();
        assert_eq!(state.buffer.to_string(), "the last saved content\n");
        assert!(
            state.dirty,
            "a recovered buffer must be marked dirty so the user is \
             prompted to save it back to the missing path"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// Abort/cancel on an orphaned swap's recovery dialog must leave the
    /// swap file on disk — it is the only remaining copy of the file's
    /// last saved content, so a reflexive Escape (which maps straight to
    /// `"cancel"`) must not be able to discard it. This is the same
    /// "Abort" semantics Vim itself gives an orphaned swap.
    #[test]
    fn aborting_an_orphaned_swap_recovery_keeps_the_swap_file() {
        let home = std::env::temp_dir().join(format!(
            "vimcode_test_orphan_swap_abort_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let _guard = crate::core::paths::set_test_home(&home);

        let missing_file = home.join("deleted_project").join("gone.txt");
        let swap_path = crate::core::swap::swap_path_for(&missing_file);
        std::fs::create_dir_all(swap_path.parent().unwrap()).unwrap();

        let mut f = std::fs::File::create(&swap_path).unwrap();
        writeln!(f, "VIMCODE_SWAP_V1").unwrap();
        writeln!(f, "path: {}", missing_file.display()).unwrap();
        writeln!(f, "pid: 999999999").unwrap();
        writeln!(f, "modified: 2026-01-01T00:00:00Z").unwrap();
        writeln!(f, "---").unwrap();
        f.write_all(b"recovered content\n").unwrap();
        drop(f);

        let mut e = Engine::new_for_test();
        e.settings.swap_file = true;
        e.swap_scan_stale();
        assert!(e.pending_swap_recovery.is_some());

        let result = e.process_swap_dialog_action("abort");
        assert!(matches!(result, EngineAction::None));
        assert!(
            e.pending_swap_recovery.is_none(),
            "the dialog must still be dismissed"
        );
        assert!(
            swap_path.exists(),
            "Abort on an orphaned swap must leave the swap file on disk \
             instead of deleting the only remaining copy of its content"
        );

        let _ = std::fs::remove_dir_all(&home);
    }
}

#[cfg(test)]
mod confirm_delete_folder_buffer_guard_tests {
    use super::*;

    /// Deleting a folder that holds the *only* open buffer must not leave
    /// `BufferManager` empty — `active_buffer_state()` and friends unwrap
    /// the active window's buffer, so an empty manager panics on the very
    /// next paint. This is exactly the state a restored session is in
    /// once `restore_session`/`restore_session_from_tree` drop the
    /// startup scratch buffer in favor of the one real file that was open.
    #[test]
    fn deleting_folder_with_only_open_buffer_leaves_a_usable_buffer() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2207_delete_only_buffer_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let inner = dir.join("note.txt");
        std::fs::write(&inner, "hello\n").unwrap();

        let mut e = Engine::new_for_test();
        let scratch_id = e.active_buffer_id();
        e.open_file_in_tab(&inner);
        // Simulate a restored session, which has already dropped its
        // startup scratch buffer once the real file was open -- leaving
        // exactly one buffer, shown in one window, before the delete.
        let _ = e.delete_buffer(scratch_id, true);
        assert_eq!(
            e.buffer_manager.list().len(),
            1,
            "test setup sanity: exactly one buffer must be open"
        );

        e.pending_delete = Some(dir.clone());
        let result = e.process_dialog_result("confirm_delete", "delete", None);
        assert!(matches!(result, EngineAction::None));

        assert!(
            !e.buffer_manager.list().is_empty(),
            "deleting the folder holding the only open buffer must leave \
             a fresh buffer behind, never an empty BufferManager"
        );
        // Every window must reference a buffer that still exists --
        // otherwise the very next paint unwraps a dangling id and panics.
        for window in e.windows.values() {
            assert!(
                e.buffer_manager.get(window.buffer_id).is_some(),
                "window {:?} still points at a deleted buffer",
                window.buffer_id
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
