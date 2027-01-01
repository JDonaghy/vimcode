//! Integrated-terminal engine operations (panes, tabs, mouse, selection).
//!
//! ## Design note: why terminal selection does *not* use
//! `quadraui::dispatch::TextRegion` / `DragTarget::TextSelection`
//!
//! #564 asked whether the integrated terminal's click-drag text selection
//! should be re-routed through quadraui's generic selectable-region
//! pipeline (`Backend::register_text_region` +
//! `dispatch::{dispatch_click, dispatch_mouse_drag}` +
//! `DragTarget::TextSelection` + `UiEvent::TextSelectionChanged` /
//! `TextCopied`, as demoed in `examples/common/selection_app.rs`). After
//! reviewing that pipeline against what's already here, the answer is no —
//! this pane already delegates the exact same responsibility to a
//! **better-fitted** quadraui abstraction:
//!
//! - Selection state is [`TermSelection`], a re-export of
//!   `quadraui::terminal_engine::TerminalSelection` — already a
//!   quadraui-owned type, not a bespoke vimcode one.
//! - The forward-vs-select gate (`mouse_reporting_enabled` /
//!   `should_forward_mouse` / `forward_mouse`) is entirely inside
//!   `quadraui::terminal_engine::TerminalSession` — this file only calls
//!   it, per the doc comments below.
//! - Selection highlight painting and text extraction
//!   (`selected_text()`/`build_rows()`) are done in quadraui's
//!   `terminal_engine`, using **display-row** coordinates that already
//!   account for scrollback (`scroll_offset`) — both backends reach them
//!   only through the `Terminal` widget's `draw_dyn` paint, so there is zero paint code
//!   here or in `src/gtk/` / `src/tui_main/` for this.
//!
//! The generic `TextRegion` mechanism models a *fixed-bounds, currently
//! painted* rectangle of `lines: Vec<String>` with anchor/focus expressed
//! as screen `Point`s — it has no notion of scrollback. Routing terminal
//! selection through it would mean translating `Point` anchor/focus back
//! into `TerminalSelection`'s row/col space on every drag update (the
//! `Point` round-trip `text_selection_line_range` produces would need to be
//! re-mapped through `scroll_offset` anyway), for no behavioral gain — it
//! would only add an indirection layer around a type that already fits.
//! Confirming this isn't a vimcode-only view: quadraui's own canonical
//! terminal reference (`examples/common/terminal_app.rs`, cited below as
//! the gold standard these methods mirror) does not use `TextRegion` for
//! terminal selection either — it only uses the generic dispatch pipeline
//! for its scrollbar drag, and leaves PTY forwarding / local selection to
//! `TerminalSession` directly, exactly as this file does.
//!
//! `TextRegion` *is* the right tool where a panel is a plain, non-scrolling
//! text surface unrelated to a PTY (see `selection_app.rs`); the doc
//! comment on [`Backend::cancel_text_selection_drag`] in quadraui even
//! covers the composability case of such a panel sitting *next to* an
//! embedded terminal. That's not this pane's situation — the terminal's
//! own screen is the selectable surface, and it already has a
//! purpose-built quadraui type for that. See also
//! `docs/QUADRAUI_GUIDE.md` § "Terminal selection stays on
//! `TerminalSelection`, not `TextRegion`".
//!
//! No quadraui-side gap exists here, so no quadraui issue was filed for
//! this half of #508's follow-up work. #565 (routing the *editor's*
//! visual-selection drag-origin arbitration through `DragTarget`) is a
//! different, still-open question — that one is about document-model
//! drag state across split windows, not terminal cell selection, and is
//! unaffected by this note.

use super::*;
use crate::core::terminal::{ExtTerminalState, TermSelection};

impl Engine {
    // ── Integrated Terminal ────────────────────────────────────────────────

    /// Get a reference to the active terminal session, if any.
    pub fn active_terminal(&self) -> Option<&TerminalSession> {
        self.terminal_panes
            .get(self.terminal_active)
            .map(|s| &s.session)
    }

    /// Get a mutable reference to the active terminal session, if any.
    pub fn active_terminal_mut(&mut self) -> Option<&mut TerminalSession> {
        self.terminal_panes
            .get_mut(self.terminal_active)
            .map(|s| &mut s.session)
    }

    /// Open the terminal panel. If no panes exist, create the first one.
    /// If panes already exist, just show/focus the panel.
    pub fn open_terminal(&mut self, cols: u16, rows: u16) {
        if self.terminal_panes.is_empty() {
            self.terminal_new_tab(cols, rows);
        } else {
            self.terminal_open = true;
            self.terminal_has_focus = true;
        }
    }

    /// Create a new terminal tab (always spawns a fresh shell in the editor's CWD).
    pub fn terminal_new_tab(&mut self, cols: u16, rows: u16) {
        self.terminal_new_tab_at(cols, rows, None);
    }

    /// Create a new terminal tab, optionally at a specific working directory.
    /// If `dir` is None, uses the editor's CWD.
    pub fn terminal_new_tab_at(&mut self, cols: u16, rows: u16, dir: Option<&Path>) {
        let shell = default_shell();
        let cwd = dir.unwrap_or(&self.cwd).to_path_buf();
        let history_cap = self.settings.terminal_scrollback_lines;
        match TerminalSession::spawn(cols, rows, &shell, &cwd, history_cap) {
            Ok(sess) => {
                self.terminal_panes.push(TerminalSlot {
                    session: sess,
                    install_ctx: None,
                    acp_auth_pending: false,
                    install_finalized: false,
                    ext_terminal: None,
                });
                self.terminal_active = self.terminal_panes.len() - 1;
                self.terminal_open = true;
                self.terminal_has_focus = true;
            }
            Err(e) => self.message = format!("terminal: failed to open PTY: {e}"),
        }
    }

    /// Run a command in a new terminal pane (visible to the user).
    /// Used for extension installs so the user can see progress, errors, and enter
    /// sudo passwords. `poll_terminal` finalizes the install as soon as
    /// the wrapper records the command's exit code — it does not wait for the
    /// pane's shell to exit, so the "Installing…" spinner resolves even if the
    /// user never notices the pane or presses Enter at its "Press Enter to
    /// close…" prompt. The prompt itself stays, so the output remains readable;
    /// pressing Enter afterwards just closes the pane and is a no-op for the
    /// install (`TerminalSlot::install_finalized` guards against a second
    /// finalize on that later shell-exit path).
    ///
    /// Spawns an interactive shell via the quadraui `TerminalSession` primitive, then
    /// immediately injects the wrapped command into the PTY so the shell executes it.
    /// The wrapper still ends with `exit` / `Exit` so the shell process eventually
    /// exits after Enter, closing the pane and removing its `TerminalSlot`.
    pub fn terminal_run_command(&mut self, command: &str, cols: u16, rows: u16) {
        let cwd = self.cwd.clone();
        let history_cap = self.settings.terminal_scrollback_lines;
        // Extract install context set by ext_install_from_registry.
        let ctx = self.pending_install_context.take();
        let shell = default_shell();
        let is_powershell =
            shell.to_lowercase().contains("powershell") || shell.to_lowercase().contains("pwsh");
        // Build a wrapper script that runs the command, shows the exit status, waits
        // for Enter, then exits the shell so `TerminalSession::is_exited()` fires and
        // `poll_terminal` can call `finalize_install_from_terminal`. Keyed by the
        // install's `install_key` so the wrapper can hand the command's real exit
        // status back across the PTY boundary — falls back to a shared
        // "adhoc" key for terminal runs with no install context, whose exit code
        // nothing reads.
        let install_key = ctx.as_ref().map_or("adhoc", |c| c.install_key.as_str());
        // `install_key` is deterministic per extension
        // (`format!("ext:{ext_name}:lsp")`), so a leftover scratch file from an
        // earlier attempt under the same key (pane closed in the narrow window
        // after the wrapper wrote it but before this run started, or a crash)
        // would otherwise be mistaken by `poll_terminal`'s very first idle tick
        // for *this* run's result — finalizing immediately with a stale exit
        // code and permanently discarding the real outcome once it lands.
        // Deleting any stale file before the new wrapper is even injected
        // guarantees `poll_terminal` never observes a code that didn't come
        // from this attempt.
        invalidate_install_exit_code(install_key);
        let wrapped = build_terminal_install_wrapper(command, is_powershell, install_key);
        // A tty's canonical-mode line discipline caps a single input line at 1024
        // bytes on macOS (4096 on Linux). The full wrapped script starting with
        // `command` can exceed that (e.g. combined rust/cpp install with both
        // `rustup component add rust-analyzer` and a codelldb install command).
        // Anything past the cap — including the trailing newline — is silently
        // dropped before the shell ever sees it, leaving the pane stuck at a
        // half-typed prompt. Instead, write the full script to a temp file and
        // type only a short `sh '<path>'` / `& '<path>'` launcher, whose length
        // depends only on the temp-dir path, not on `command`.
        let script_path = install_script_path(install_key, is_powershell);
        if let Err(e) = std::fs::write(&script_path, &wrapped) {
            self.message = format!("terminal: failed to write install script: {e}");
            return;
        }
        let launch_line = build_terminal_install_launch_line(&script_path, is_powershell);
        match TerminalSession::spawn(cols, rows, &shell, &cwd, history_cap) {
            Ok(mut sess) => {
                // Inject the short launcher line immediately.  The PTY master writer is
                // ready as soon as `spawn` returns — the kernel PTY subsystem buffers
                // the bytes and the shell reads them from its stdin when it starts
                // processing input, so there is no race between this write and the
                // shell's readiness.
                sess.write_input(launch_line.as_bytes());
                self.terminal_panes.push(TerminalSlot {
                    session: sess,
                    install_ctx: ctx,
                    acp_auth_pending: false,
                    install_finalized: false,
                    ext_terminal: None,
                });
                self.terminal_active = self.terminal_panes.len() - 1;
                self.terminal_open = true;
                self.terminal_has_focus = true;
            }
            Err(e) => self.message = format!("terminal: failed to run command: {e}"),
        }
    }

    /// Launch the ACP agent's command plus the chosen auth method's `args`
    /// as an interactive process in a visible terminal pane, for a
    /// `type: "terminal"` auth method (ACP-6). The terminal auth
    /// process is not the `authenticate` RPC — the client must run the
    /// adapter attached to a real TTY so its CLI can drive an interactive
    /// login (browser OAuth, device code prompt, etc.), then re-initialize
    /// once it exits. The command is resolved through `acp_resolve_agent_launch`
    /// (the active profile if configured, else the legacy `acp_agent_command`)
    /// to ensure terminal-auth always launches the same agent the AI panel
    /// actually spawned.
    ///
    /// Running the resolved command bare is wrong: the reference Claude ACP
    /// adapter starts its NDJSON server and waits on stdin when given no
    /// arguments, even on a real TTY — no login flow runs, and the pane sits
    /// idle. What selects which login this method performs is `login_args`,
    /// taken from the chosen [`crate::core::acp::AcpAuthMethod::args`] the
    /// agent advertised (e.g. `["--cli", "auth", "login", "--claudeai"]`)
    /// and appended after the resolved command — vimcode has no agent-specific
    /// knowledge of these args' meaning and only forwards what the agent says
    /// this method needs.
    ///
    /// `TerminalSession::spawn` takes a shell path, not argv — spawn the
    /// user's interactive shell in the profile's `cwd`, then inject the
    /// command plus `login_args` and its `env` as PTY input
    /// (`build_acp_auth_wrapper`), reusing the same pattern as `terminal_run_command`
    /// rather than inventing a second one. `login_args` are shell-quoted
    /// (`quote_shell_arg`) since they come off the wire, not the operator's
    /// keyboard, and must be safe from shell metacharacter interpretation.
    pub fn acp_launch_terminal_login(&mut self, method_name: &str, login_args: &[String]) {
        // Route through the same registry-aware resolver the
        // NDJSON transport path uses (`ai_send_message_via_acp`), not
        // `settings.acp_agent_command` directly — that field is empty
        // whenever the agent came from `settings.acp_agents`, which made
        // this path fail with "No ACP agent command configured" even
        // though the very auth-method dialog it is answering only exists
        // because a registry agent just spawned successfully.
        let (_argv, cwd, env, agent_cmd) = self.acp_resolve_agent_launch();
        let agent_cmd = agent_cmd.trim().to_string();
        if agent_cmd.is_empty() {
            self.message = "No ACP agent command configured".to_string();
            return;
        }
        let history_cap = self.settings.terminal_scrollback_lines;
        let shell = default_shell();
        let is_powershell =
            shell.to_lowercase().contains("powershell") || shell.to_lowercase().contains("pwsh");
        let agent_cmd = if login_args.is_empty() {
            agent_cmd
        } else {
            let quoted_args: Vec<String> = login_args
                .iter()
                .map(|a| quote_shell_arg(a, is_powershell))
                .collect();
            format!("{agent_cmd} {}", quoted_args.join(" "))
        };
        let wrapped = build_acp_auth_wrapper(&agent_cmd, &env, is_powershell);
        // Reuse an already-open pane's dimensions if one exists (the most
        // recently painted size); otherwise fall back to a conventional
        // default — no viewport is available from this call site (invoked
        // from `process_dialog_result`, not a backend's resize/layout
        // path), and the pane can still be resized later like any other.
        let (cols, rows) = self
            .terminal_panes
            .first()
            .map(|slot| (slot.session.cols(), slot.session.rows()))
            .unwrap_or((80, 24));
        match TerminalSession::spawn(cols, rows, &shell, &cwd, history_cap) {
            Ok(mut sess) => {
                sess.write_input(wrapped.as_bytes());
                self.terminal_panes.push(TerminalSlot {
                    session: sess,
                    install_ctx: None,
                    acp_auth_pending: true,
                    install_finalized: false,
                    ext_terminal: None,
                });
                self.terminal_active = self.terminal_panes.len() - 1;
                self.terminal_open = true;
                self.terminal_has_focus = true;
                self.message =
                    format!("Complete {method_name} sign-in in the terminal panel\u{2026}");
            }
            Err(e) => {
                self.message = format!("ACP terminal auth failed to start: {e}");
            }
        }
    }

    /// Close the active terminal tab. If it was the last tab, close the panel.
    /// Closing either pane while in split mode also exits split view.
    pub fn terminal_close_active_tab(&mut self) {
        if self.terminal_panes.is_empty() {
            return;
        }
        // Closing the pane before an ACP terminal-auth login
        // process exits on its own is "abandoned", not "succeeded" —
        // `acp_finish_terminal_login(None)` must run *before* the pane is
        // removed below reports it, matching `poll_terminal`'s exit-path
        // handling of the same field.
        let was_acp_auth = self
            .terminal_panes
            .get(self.terminal_active)
            .is_some_and(|s| s.acp_auth_pending);
        let ext_handle_id = self
            .terminal_panes
            .get(self.terminal_active)
            .and_then(|s| s.ext_terminal.as_ref())
            .map(|e| e.handle_id);
        // Exiting split mode before removing the pane keeps tab indices sane.
        self.terminal_split = false;
        self.terminal_panes.remove(self.terminal_active);
        // The user closed this tab directly (not through `handle:close()` or
        // the exited-session sweep above) — drop the `plugin_terminals`
        // liveness entry here too so it can't outlive the pane it describes.
        if let Some(handle_id) = ext_handle_id {
            self.plugin_terminals.remove(&handle_id);
            if let Some(pm) = self.plugin_manager.clone() {
                pm.remove_terminal_callbacks(handle_id);
            }
        }
        if was_acp_auth {
            self.acp_finish_terminal_login(None);
        }
        if self.terminal_panes.is_empty() {
            self.terminal_open = false;
            self.terminal_has_focus = false;
            self.terminal_active = 0;
        } else {
            self.terminal_active = self.terminal_active.min(self.terminal_panes.len() - 1);
        }
    }

    /// Enable horizontal split view.
    /// Ensures at least two panes exist (creates a second if needed), resizes both to
    /// `half_cols`, then sets focus to the right pane (index 1).
    pub fn terminal_open_split(&mut self, half_cols: u16, rows: u16) {
        let history_cap = self.settings.terminal_scrollback_lines;
        if self.terminal_panes.is_empty() {
            // Create two fresh panes.
            let shell = default_shell();
            let cwd = self.cwd.clone();
            for _ in 0..2 {
                match TerminalSession::spawn(half_cols, rows, &shell, &cwd, history_cap) {
                    Ok(sess) => {
                        self.terminal_panes.push(TerminalSlot {
                            session: sess,
                            install_ctx: None,
                            acp_auth_pending: false,
                            install_finalized: false,
                            ext_terminal: None,
                        });
                    }
                    Err(e) => {
                        self.message = format!("terminal: failed to open PTY: {e}");
                        return;
                    }
                }
            }
            self.terminal_open = true;
            self.terminal_has_focus = true;
        } else if self.terminal_panes.len() == 1 {
            // Resize existing pane to half-width, then spawn a second.
            self.terminal_panes[0].session.resize(half_cols, rows);
            let shell = default_shell();
            let cwd = self.cwd.clone();
            match TerminalSession::spawn(half_cols, rows, &shell, &cwd, history_cap) {
                Ok(sess) => {
                    self.terminal_panes.push(TerminalSlot {
                        session: sess,
                        install_ctx: None,
                        acp_auth_pending: false,
                        install_finalized: false,
                        ext_terminal: None,
                    });
                }
                Err(e) => {
                    self.message = format!("terminal: failed to open PTY: {e}");
                    return;
                }
            }
        } else {
            // Two or more panes exist — resize the first two to half-width.
            self.terminal_panes[0].session.resize(half_cols, rows);
            self.terminal_panes[1].session.resize(half_cols, rows);
        }
        self.terminal_split = true;
        self.terminal_active = 1; // right pane gets focus
    }

    /// Close split pane view and return to single-pane / tab view.
    /// Panes are kept alive as regular tabs; `full_cols` is used to resize the
    /// active pane back to the full panel width.
    pub fn terminal_close_split(&mut self, full_cols: u16, rows: u16) {
        self.terminal_split = false;
        self.terminal_split_left_cols = 0;
        // Resize whatever is now the active pane to full width.
        if let Some(slot) = self.terminal_panes.get_mut(self.terminal_active) {
            slot.session.resize(full_cols, rows);
        }
    }

    /// Toggle split mode on/off. `full_cols` = total panel width (each pane gets half).
    pub fn terminal_toggle_split(&mut self, full_cols: u16, rows: u16) {
        if self.terminal_split {
            self.terminal_close_split(full_cols, rows);
        } else {
            self.terminal_open_split(full_cols / 2, rows);
        }
    }

    /// Switch keyboard focus between the two split panes (left ↔ right).
    /// No-op when not in split mode.
    pub fn terminal_split_switch_focus(&mut self) {
        if self.terminal_split && self.terminal_panes.len() >= 2 {
            self.terminal_active = 1 - self.terminal_active;
        }
    }

    /// Update the visual divider position during a drag (no PTY resize yet).
    /// Backends call this on every drag event; finalize with `terminal_split_finalize_drag`.
    pub fn terminal_split_set_drag_cols(&mut self, left_cols: u16) {
        self.terminal_split_left_cols = left_cols;
    }

    /// Commit a drag resize: resize both PTY panes to the new sizes.
    /// Clears `terminal_split_left_cols` so PTY cols become authoritative again.
    pub fn terminal_split_finalize_drag(&mut self, left_cols: u16, right_cols: u16, rows: u16) {
        self.terminal_split_left_cols = 0;
        if self.terminal_panes.len() >= 2 {
            self.terminal_panes[0].session.resize(left_cols, rows);
            self.terminal_panes[1].session.resize(right_cols, rows);
        }
    }

    /// Switch to the terminal tab at the given index (clamped to valid range).
    pub fn terminal_switch_tab(&mut self, idx: usize) {
        if !self.terminal_panes.is_empty() {
            self.terminal_active = idx.min(self.terminal_panes.len() - 1);
        }
    }

    /// Hide the terminal panel but keep all PTY panes running.
    pub fn close_terminal(&mut self) {
        self.terminal_maximized = false;
        self.terminal_open = false;
        self.terminal_has_focus = false;
    }

    /// Resolve which zone of the bottom panel contains the click y-coordinate
    /// using the geometry cached at paint time. Returns `None` if the panel
    /// isn't currently painted or `y` is above the panel top. `y` is in the
    /// caller's unit (pixels for GTK, character rows for TUI) — must match
    /// what the backend wrote into [`BottomPanelGeometry`] at paint time.
    pub fn resolve_bottom_panel_zone(&self, y: f64) -> Option<BottomPanelZone> {
        let g = (*self.bottom_panel_geometry.borrow())?;
        if y < g.top_y || y >= g.top_y + g.height {
            return None;
        }
        let rel = y - g.top_y;
        let zone = if rel < g.toolbar_y {
            BottomPanelZone::TabBar
        } else if rel < g.content_y {
            BottomPanelZone::Toolbar
        } else if g.content_row_h > 0.0 {
            BottomPanelZone::Content {
                row_offset: ((rel - g.content_y) / g.content_row_h) as u16,
            }
        } else {
            BottomPanelZone::Content { row_offset: 0 }
        };
        Some(zone)
    }

    /// Handle a mouse-button press on a non-split terminal pane.
    ///
    /// **Forwarding first**: when the child process has enabled SGR mouse
    /// reporting (`mouse_reporting_enabled()`) the click is forwarded as an
    /// SGR-1006 `Press` byte sequence and the function returns `true`.  In
    /// that case no local selection is started — the inner app owns the
    /// pointer.
    ///
    /// **Local fallback**: when forwarding returns `false` (ordinary shell on
    /// the primary screen) the function focuses the terminal, resets any
    /// scrollback offset, and starts a zero-length selection at `(col, row)`
    /// (0-based cells within the pane).
    ///
    /// Backends call this for every left- (or right-) click in the content
    /// area, passing the cell coordinates they already had to translate from
    /// their native pixel / cell space.  The forwarding policy lives entirely
    /// here — no backend-specific branching needed.
    ///
    /// Returns `true` when the event was forwarded to the child process.
    ///
    /// # Gold standard
    /// Mirrors `examples/common/terminal_app.rs` `UiEvent::MouseDown` arm
    /// — zero backend-specific code.
    pub fn handle_terminal_pane_press(
        &mut self,
        col: u16,
        row: u16,
        button: quadraui::MouseButton,
        mods: quadraui::Modifiers,
    ) -> bool {
        use quadraui::terminal_engine::TerminalMouseKind;
        // A real click into the pane is a focus grant away from the
        // explorer — see `toggle_terminal`'s matching comment.
        self.explorer_resolve_pending_edit();
        self.terminal_has_focus = true;
        self.terminal_scroll_reset();
        // Try to forward to the child first.  `forward_mouse` checks
        // `should_forward_mouse(Press)` which is gated on
        // `mouse_reporting_enabled()` only (not alt-screen — clicks are
        // only forwarded when the child explicitly asked for them).
        let forwarded = if let Some(term) = self.active_terminal_mut() {
            term.forward_mouse(TerminalMouseKind::Press, button, col, row, mods)
        } else {
            false
        };
        if !forwarded {
            // Local selection start.
            if let Some(term) = self.active_terminal_mut() {
                term.selection = Some(TermSelection {
                    start_row: row,
                    start_col: col,
                    end_row: row,
                    end_col: col,
                });
            }
        }
        forwarded
    }

    /// Backward-compat wrapper: press with left button and no modifiers.
    ///
    /// Callers that don't have button/modifier info (e.g. split-click
    /// helpers) use this.  New code should prefer
    /// [`handle_terminal_pane_press`](Self::handle_terminal_pane_press).
    #[allow(dead_code)]
    pub fn handle_terminal_pane_click(&mut self, col: u16, row: u16) {
        self.handle_terminal_pane_press(
            col,
            row,
            quadraui::MouseButton::Left,
            quadraui::Modifiers::default(),
        );
    }

    /// Update the active pane's selection endpoint during a mouse drag.
    ///
    /// **Forwarding first**: when the child has mouse reporting enabled the
    /// drag is forwarded as a `Move` (button-held) event.  The inner app
    /// sees the live pointer position and can act on it (e.g. select text
    /// inside a nested vim).
    ///
    /// **Local fallback**: when forwarding returns `false` the endpoint of
    /// the in-progress selection is extended to `(col, row)`.
    ///
    /// Both TUI and GTK call this with their pane-relative cell coordinates
    /// — no backend-specific branching.
    ///
    /// # Gold standard
    /// Mirrors the `UiEvent::MouseMoved { buttons: left, .. }` arm of
    /// `examples/common/terminal_app.rs`.
    pub fn handle_terminal_pane_drag(&mut self, col: u16, row: u16) {
        use quadraui::terminal_engine::TerminalMouseKind;
        let forwarded = if let Some(term) = self.active_terminal_mut() {
            term.forward_mouse(
                TerminalMouseKind::Move,
                quadraui::MouseButton::Left,
                col,
                row,
                quadraui::Modifiers::default(),
            )
        } else {
            false
        };
        if !forwarded {
            if let Some(term) = self.active_terminal_mut() {
                if let Some(ref mut sel) = term.selection {
                    sel.end_row = row;
                    sel.end_col = col;
                }
            }
        }
    }

    /// Handle a mouse-button release over the terminal content area.
    ///
    /// Forwards the release to the child when it has mouse reporting enabled
    /// (matches `UiEvent::MouseUp` in `terminal_app.rs`), then auto-copies
    /// any live selection to the clipboard via the engine's `clipboard_write`
    /// callback.
    ///
    /// Returns `true` when text was copied to the clipboard.
    ///
    /// Currently both backends call [`Self::terminal_autocopy_selection`]
    /// directly from their general mouse-release handler rather than routing
    /// through this method (doing so would incorrectly forward releases that
    /// originate outside the terminal panel to the child process).  This
    /// method is infrastructure for a future terminal-specific release handler
    /// that can safely pass the coordinates and button through.
    #[allow(dead_code)]
    pub fn handle_terminal_pane_release(
        &mut self,
        col: u16,
        row: u16,
        button: quadraui::MouseButton,
    ) -> bool {
        use quadraui::terminal_engine::TerminalMouseKind;
        // Forward release to child when it owns the pointer.
        if let Some(term) = self.active_terminal_mut() {
            term.forward_mouse(
                TerminalMouseKind::Release,
                button,
                col,
                row,
                quadraui::Modifiers::default(),
            );
        }
        // Auto-copy selection to clipboard.
        self.terminal_autocopy_selection()
    }

    /// Copy the active pane's current text selection to the clipboard via
    /// the engine's `clipboard_write` callback.
    ///
    /// Called from [`handle_terminal_pane_release`] and by each backend on
    /// mouse-up when the terminal has focus.  Returns `true` when text was
    /// copied.
    pub fn terminal_autocopy_selection(&mut self) -> bool {
        if !self.terminal_has_focus {
            return false;
        }
        let text = self.active_terminal().and_then(|t| t.selected_text());
        if let Some(ref text) = text {
            if let Some(ref cb) = self.clipboard_write {
                let _ = cb(text);
                return true;
            }
        }
        false
    }

    /// Handle a click on the terminal content area using a
    /// `TerminalSplitHit` from the cached layout. Sets pane focus,
    /// starts selection or forwards press, or signals a divider drag.
    /// Returns `true` if the caller should start a split-divider drag.
    ///
    /// `button` and `mods` are forwarded to
    /// [`handle_terminal_pane_press`](Self::handle_terminal_pane_press)
    /// for the pane-hit branches.
    pub fn handle_terminal_split_click(
        &mut self,
        hit: quadraui::TerminalSplitHit,
        button: quadraui::MouseButton,
        mods: quadraui::Modifiers,
    ) -> bool {
        use quadraui::TerminalSplitHit;
        self.terminal_has_focus = true;
        match hit {
            TerminalSplitHit::Divider => true,
            TerminalSplitHit::LeftPane { col, row } => {
                self.terminal_active = 0;
                self.handle_terminal_pane_press(col, row, button, mods);
                false
            }
            TerminalSplitHit::RightPane { col, row } => {
                self.terminal_active = 1;
                self.handle_terminal_pane_press(col, row, button, mods);
                false
            }
            TerminalSplitHit::Scrollbar | TerminalSplitHit::Outside => false,
        }
    }

    /// Dispatch a click on the bottom panel tab bar using cached hit data
    /// from the last paint (`TabBarLayout::hit_test`). Returns `true` if the
    /// click was consumed (tab switch or panel close).
    pub fn handle_bottom_tab_bar_click(&mut self, click_x: f64) -> bool {
        enum Action {
            Close,
            Switch(BottomPanelKind),
            None,
        }
        let action = {
            let hits = self.bottom_tab_bar_hits.borrow();
            let Some(ref hits) = *hits else {
                return false;
            };
            let rel_x = click_x - hits.origin_x;
            match hits.layout.hit_test(rel_x as f32, 0.0) {
                quadraui::TabBarHit::RightSegment(id) if id.as_str() == "bottom_tab:close" => {
                    Action::Close
                }
                quadraui::TabBarHit::Tab(idx) => {
                    // Mirrors `build_bottom_panel_tab_bar`'s left-to-right
                    // order exactly: Problems, Output, Debug Console,
                    // Terminal. The two must stay in lockstep.
                    let mut kinds = vec![BottomPanelKind::Problems, BottomPanelKind::Output];
                    if !self.dap_output_lines.is_empty() {
                        kinds.push(BottomPanelKind::DebugOutput);
                    }
                    if self.terminal_open {
                        kinds.push(BottomPanelKind::Terminal);
                    }
                    kinds.get(idx).cloned().map_or(Action::None, Action::Switch)
                }
                _ => Action::None,
            }
        };
        match action {
            Action::Close => {
                self.bottom_panel_open = false;
                self.close_terminal();
                true
            }
            Action::Switch(kind) => {
                self.bottom_panel_kind = kind;
                true
            }
            Action::None => false,
        }
    }

    /// Resolve a terminal toolbar click to an action using cached hit data.
    /// Both TUI (cell columns) and GTK (pixel positions) pass screen-absolute
    /// coordinates; each arm shifts by its own cached `origin_x` before
    /// hit-testing its bar-relative `layout` (both `StatusBarLayout` and
    /// `TabBarLayout` share that bar-relative convention).
    pub fn resolve_terminal_toolbar_click(&self, click_x: f64) -> TerminalToolbarAction {
        let hits = self.terminal_toolbar_hits.borrow();
        let Some(ref hits) = *hits else {
            return TerminalToolbarAction::None;
        };
        match hits {
            TerminalToolbarHits::FindBar { layout, origin_x } => {
                let rel_x = click_x - origin_x;
                match layout.hit_test(rel_x as f32, 0.0) {
                    quadraui::StatusBarHit::Segment(id)
                        if id.as_str() == "term_toolbar:find_close" =>
                    {
                        TerminalToolbarAction::CloseFindBar
                    }
                    _ => TerminalToolbarAction::None,
                }
            }
            TerminalToolbarHits::TabStrip { layout, origin_x } => {
                let rel_x = click_x - origin_x;
                match layout.hit_test(rel_x as f32, 0.0) {
                    quadraui::TabBarHit::RightSegment(id) => match id.as_str() {
                        "term_toolbar:add" => TerminalToolbarAction::AddTab,
                        "term_toolbar:split" => TerminalToolbarAction::ToggleSplit,
                        "term_toolbar:maximize" => TerminalToolbarAction::ToggleMaximize,
                        "term_toolbar:close" => TerminalToolbarAction::CloseTab,
                        _ => TerminalToolbarAction::StartResize,
                    },
                    quadraui::TabBarHit::Tab(idx) => TerminalToolbarAction::SwitchTab(idx),
                    _ => TerminalToolbarAction::StartResize,
                }
            }
        }
    }

    /// Execute a terminal toolbar action. Returns `false` for `StartResize`
    /// (backend-local drag state) and `None`; returns `true` for all other
    /// actions handled internally.
    pub fn execute_terminal_toolbar_action(
        &mut self,
        action: TerminalToolbarAction,
        ctx: UiEventContext,
    ) -> bool {
        match action {
            TerminalToolbarAction::SwitchTab(idx) => self.terminal_switch_tab(idx),
            TerminalToolbarAction::CloseTab => self.terminal_close_active_tab(),
            TerminalToolbarAction::ToggleMaximize => {
                self.toggle_terminal_maximize();
                let effective = self.effective_terminal_panel_rows(ctx.terminal_max_rows);
                if self.terminal_panes.is_empty() {
                    self.terminal_new_tab(ctx.terminal_cols, effective);
                } else {
                    self.terminal_resize(ctx.terminal_cols, effective);
                }
            }
            TerminalToolbarAction::ToggleSplit => {
                let rows = self.session.terminal_panel_rows;
                self.terminal_toggle_split(ctx.terminal_cols, rows);
            }
            TerminalToolbarAction::AddTab => {
                let rows = self.session.terminal_panel_rows;
                self.terminal_new_tab(ctx.terminal_cols, rows);
            }
            TerminalToolbarAction::CloseFindBar => {
                self.terminal_find_active = false;
            }
            TerminalToolbarAction::StartResize | TerminalToolbarAction::None => return false,
        }
        true
    }

    /// Toggle "terminal maximized" state.
    ///
    /// This only flips `terminal_maximized`; the stored user-preferred panel
    /// height (`session.terminal_panel_rows`) is left untouched. Each
    /// backend's layout code is responsible for asking
    /// [`Engine::effective_terminal_panel_rows`] on every frame, so window
    /// resizes automatically re-derive the maximized panel size without any
    /// re-trigger from the keybinding / click handlers.
    ///
    /// Opens the terminal panel if it's not already visible, and grabs focus
    /// on maximize.
    pub fn toggle_terminal_maximize(&mut self) {
        if self.terminal_maximized {
            self.terminal_maximized = false;
        } else {
            self.terminal_open = true;
            self.terminal_has_focus = true;
            self.terminal_maximized = true;
        }
    }

    /// Return the effective content-row count for the terminal panel: either
    /// the maximized target (backend-computed `max_target_rows`) when the
    /// maximize flag is set, or the user-preferred `session.terminal_panel_rows`.
    ///
    /// Backends call this **every frame** during layout, after they've
    /// computed how many rows the panel could take given current window
    /// dimensions. That's what makes window-resize handling automatic.
    pub fn effective_terminal_panel_rows(&self, max_target_rows: u16) -> u16 {
        if self.terminal_maximized {
            max_target_rows.max(self.session.terminal_panel_rows).max(5)
        } else {
            self.session.terminal_panel_rows
        }
    }

    /// Toggle the integrated terminal:
    /// - If open and focused → close (hide)
    /// - If open but unfocused → give focus
    /// - If not open → signal UI to open (UI calls terminal_new_tab with correct dimensions)
    ///
    /// Also closes the debug output bottom panel if it is the only thing keeping
    /// the bottom panel visible (no terminal running).
    pub fn toggle_terminal(&mut self) {
        // Every branch below except the first (closing an already-focused
        // terminal) moves keyboard focus onto the terminal, off the
        // explorer, exactly as switching sidebar panels does — resolve any
        // open inline edit first, the same way `clear_sidebar_focus` does
        // for that case, so the box doesn't sit open and unreachable once
        // the terminal has focus instead. Calling it unconditionally (even
        // for the close branch, where no focus changes hands) is harmless:
        // a no-op when nothing is open.
        self.explorer_resolve_pending_edit();
        if self.terminal_open && self.terminal_has_focus {
            self.close_terminal();
            // Also close debug output panel if no terminal remains
            if self.bottom_panel_open && !self.terminal_open {
                self.bottom_panel_open = false;
            }
        } else if self.terminal_open {
            self.terminal_has_focus = true;
        } else if self.bottom_panel_open {
            // No terminal but debug output panel is open — close it
            self.bottom_panel_open = false;
        } else {
            // Signal UI to call terminal_new_tab with correct dimensions
            self.terminal_open = true;
            self.terminal_has_focus = true;
        }
    }

    /// Drain PTY output from all sessions and update VT100 screens.
    /// Returns true if a redraw is needed.
    /// Exited sessions are automatically removed; closes the panel when the last one exits.
    ///
    /// Install panes finalize as soon as the command's exit-code scratch
    /// file appears (below), not only when the shell itself exits — the wrapper
    /// (`build_terminal_install_wrapper`) blocks on "Press Enter to close…"
    /// *after* the command finishes and *after* it has written that file, so
    /// waiting for `is_exited()` alone left the "Installing…" spinner stuck
    /// until the user noticed the pane and pressed Enter. The pane itself still
    /// stays open with its prompt so the user can read the output; `install_ctx`
    /// is only taken (and the slot removed) once the shell actually exits.
    pub fn poll_terminal(&mut self) -> bool {
        let mut got_data = false;
        for slot in &mut self.terminal_panes {
            got_data |= slot.session.poll();
        }
        // Deliver output/exit for any `vimcode.terminal.open` pane before the
        // exit-removal pass below can prune it — see `poll_ext_terminals`'s doc.
        got_data |= self.poll_ext_terminals();
        // Finalize any install pane whose command has already recorded its exit
        // status, ahead of the shell-exit loop below. Collected into a separate
        // Vec first because `finalize_install_from_terminal` takes `&mut self`
        // and can't run while `terminal_panes` is borrowed by the scan. Skips
        // the scan (and its allocation) entirely when there are no unfinalized
        // install panes at all — the common case for plain terminal tabs.
        if self
            .terminal_panes
            .iter()
            .any(|slot| slot.install_ctx.is_some() && !slot.install_finalized)
        {
            let mut newly_finalized: Vec<(usize, InstallContext)> = Vec::new();
            for (i, slot) in self.terminal_panes.iter().enumerate() {
                if slot.install_finalized {
                    continue;
                }
                if let Some(ctx) = &slot.install_ctx {
                    if install_exit_code_ready(&ctx.install_key) {
                        newly_finalized.push((i, ctx.clone()));
                    }
                }
            }
            for (i, ctx) in newly_finalized {
                if let Some(slot) = self.terminal_panes.get_mut(i) {
                    slot.install_finalized = true;
                }
                self.finalize_install_from_terminal(&ctx);
            }
        }
        // Remove exited sessions in reverse order (preserves earlier indices during removal).
        // For install panes that weren't already finalized above (e.g. the pane was
        // closed before the command wrote its exit code), finalize before removing.
        let mut i = self.terminal_panes.len();
        while i > 0 {
            i -= 1;
            if self.terminal_panes[i].session.is_exited() {
                let ctx = self.terminal_panes[i].install_ctx.take();
                let already_finalized = self.terminal_panes[i].install_finalized;
                let was_acp_auth = self.terminal_panes[i].acp_auth_pending;
                let exit_code = self.terminal_panes[i].session.exit_code();
                let ext_handle_id = self.terminal_panes[i]
                    .ext_terminal
                    .as_ref()
                    .map(|e| e.handle_id);
                if let Some(ctx) = ctx {
                    if !already_finalized {
                        self.finalize_install_from_terminal(&ctx);
                    }
                }
                self.terminal_panes.remove(i);
                // The pane is gone (the shell itself exited, e.g. the user
                // typed `exit`), not just the wrapped command — drop its
                // `plugin_terminals` liveness entry here too, mirroring
                // `ext_terminal_close`, so a stale entry can never outlive
                // the pane it describes and collide with a re-minted handle
                // id after a `set_plugin_manager` reload.
                if let Some(handle_id) = ext_handle_id {
                    self.plugin_terminals.remove(&handle_id);
                    if let Some(pm) = self.plugin_manager.clone() {
                        pm.remove_terminal_callbacks(handle_id);
                    }
                }
                // Call after `remove` so `acp_finish_terminal_login`
                // (which may itself touch `terminal_panes` indirectly via
                // `acp_launch_terminal_login` on a later retry) never sees
                // the just-exited pane still present.
                if was_acp_auth {
                    self.acp_finish_terminal_login(exit_code);
                }
                if self.terminal_active > i {
                    self.terminal_active = self.terminal_active.saturating_sub(1);
                }
            }
        }
        if self.terminal_panes.is_empty() {
            self.terminal_open = false;
            self.terminal_has_focus = false;
            self.terminal_active = 0;
            self.terminal_split = false;
        } else {
            self.terminal_active = self.terminal_active.min(self.terminal_panes.len() - 1);
            // If a pane exited while in split and we're down to one, exit split.
            if self.terminal_split && self.terminal_panes.len() < 2 {
                self.terminal_split = false;
            }
        }
        // Keep find matches fresh if new terminal output arrived while find is active.
        if got_data && self.terminal_find_active {
            self.terminal_find_update_matches();
        }
        got_data
    }

    /// Called by `poll_terminal` when the install command's exit code is
    /// available (either immediately after it exits, or when the pane's shell
    /// exits if finalization was deferred). Checks the recorded exit status
    /// and, if it succeeded, whether the binary is now resolvable via
    /// `binary_on_path`, registering the LSP/DAP server if so.
    fn finalize_install_from_terminal(&mut self, ctx: &InstallContext) {
        self.lsp_installing.remove(&ctx.install_key);
        // Clear the "Installing …" spinner notification.
        self.notify_done_by_kind(&NotificationKind::LspInstall, None);

        let ext_name = &ctx.ext_name;

        // The wrapper script records the install command's exit status to a scratch
        // file because a PTY only tells us the shell exited, not what the command
        // it ran returned. A non-zero code indicates failure upfront rather than
        // surfacing later as a confusing "binary not found on PATH".
        if let Some(code) = read_install_exit_code(&ctx.install_key) {
            crate::core::lsp_manager::install_log(&format!(
                "[ext-install] '{ext_name}' install (key={}) exited with code {code}",
                ctx.install_key
            ));
            if code != 0 {
                self.message = format!(
                    "Install for '{ext_name}' failed (exit {code}) — see the terminal output"
                );
                return;
            }
        }

        let manifest = self
            .ext_available_manifests()
            .into_iter()
            .find(|m| m.name == *ext_name);
        let manifest = match manifest {
            Some(m) => m,
            None => return,
        };

        // A manifest can declare both an LSP server and a DAP adapter, and a
        // successful LSP install followed by an unresolved DAP binary must not
        // erase the LSP success message — collect outcomes so both are reported
        // to the user.
        let mut outcomes: Vec<String> = Vec::new();

        // Check if LSP binary is now resolvable and register it.
        if !manifest.lsp.binary.is_empty() {
            let all_lsp: Vec<&str> = std::iter::once(manifest.lsp.binary.as_str())
                .chain(manifest.lsp.fallback_binaries.iter().map(|s| s.as_str()))
                .filter(|b| !b.is_empty())
                .collect();
            if let Some(bin) = all_lsp.iter().copied().find(|b| binary_on_path(b)) {
                self.ensure_lsp_manager();
                for lsp_lang in &manifest.language_ids {
                    let config = lsp::LspServerConfig {
                        command: bin.to_string(),
                        args: manifest.lsp.args.clone(),
                        languages: vec![lsp_lang.clone()],
                        ..Default::default()
                    };
                    if let Some(mgr) = &mut self.lsp_manager {
                        mgr.add_registry_entry(config);
                        mgr.ensure_server_for_language(lsp_lang);
                    }
                    self.lsp_reopen_buffers_for_language(lsp_lang);
                }
                outcomes.push(format!(
                    "LSP server for '{ext_name}' installed and started ({bin})"
                ));
            } else {
                outcomes.push(format!(
                    "Install for '{ext_name}' finished but LSP binary '{}' was not found — looked in {}",
                    manifest.lsp.binary,
                    crate::core::lsp_manager::probed_tool_dirs_description(&manifest.lsp.binary)
                ));
            }
        }

        // Check if DAP binary is now resolvable.
        if !manifest.dap.adapter.is_empty() && !manifest.dap.binary.is_empty() {
            if binary_on_path(&manifest.dap.binary) {
                outcomes.push(format!(
                    "DAP adapter for '{ext_name}' installed — press F5 to debug"
                ));
            } else {
                outcomes.push(format!(
                    "Install for '{ext_name}' finished but DAP binary '{}' was not found — looked in {}",
                    manifest.dap.binary,
                    crate::core::lsp_manager::probed_tool_dirs_description(&manifest.dap.binary)
                ));
            }
        }

        if !outcomes.is_empty() {
            self.message = outcomes.join(" | ");
        }
    }

    /// Send raw bytes to the active pane's PTY stdin.
    pub fn terminal_write(&mut self, data: &[u8]) {
        if let Some(term) = self.active_terminal_mut() {
            term.write_input(data);
        }
    }

    /// Paste `text` into the active pane's PTY, then poll it so the echo
    /// lands in the frame the caller is about to paint.
    ///
    /// Delegates the bracketed-paste decision to quadraui's
    /// `TerminalSession::paste`, which wraps in `ESC[200~ … ESC[201~` only
    /// when the child has actually enabled DEC private mode 2004. This avoids
    /// leaking literal `[200~` bytes into programs that do not strip them.
    pub fn terminal_paste(&mut self, text: &str) {
        if let Some(term) = self.active_terminal_mut() {
            term.paste(text);
        }
        self.poll_terminal();
    }

    /// Resize all terminal panes (shared panel height).
    pub fn terminal_resize(&mut self, cols: u16, rows: u16) {
        for slot in &mut self.terminal_panes {
            slot.session.resize(cols, rows);
        }
    }

    /// Return selected terminal text from the active pane for clipboard copy.
    ///
    /// Currently unreached (no caller after backend refactors), but kept as
    /// part of `vimcode_core`'s public surface for use by terminal-copy bindings.
    #[allow(dead_code)]
    pub fn terminal_copy_selection(&mut self) -> Option<String> {
        self.active_terminal()?.selected_text()
    }

    /// Scroll the active pane's scrollback view up (away from live output).
    pub fn terminal_scroll_up(&mut self, rows: usize) {
        if let Some(term) = self.active_terminal_mut() {
            term.scroll_up(rows);
        }
    }

    /// Scroll the active pane's scrollback view down (toward live output).
    pub fn terminal_scroll_down(&mut self, rows: usize) {
        if let Some(term) = self.active_terminal_mut() {
            term.scroll_down(rows);
        }
    }

    /// Route a scroll-wheel notch from a raw `UiEvent::Scroll` delta.
    ///
    /// Both the TUI and GTK backends emit `UiEvent::Scroll { delta, .. }`
    /// through `quadraui::dispatch_scroll`, where the canonical sign is:
    ///
    /// - `delta_y < 0` → scroll **up** into history
    /// - `delta_y > 0` → scroll **down** toward the live view
    ///
    /// This matches the convention in `examples/common/terminal_app.rs` and
    /// the GTK `EventControllerScroll` / TUI `crossterm::ScrollUp` (which
    /// vimcode maps to `delta_y = -1.0`).
    ///
    /// A step of `ceil(|delta_y| × 3)` rows mirrors the example app (3 rows
    /// per notch).  The forward-vs-scroll policy is delegated to
    /// [`terminal_wheel`](Self::terminal_wheel) which calls
    /// `TerminalSession::forward_mouse` / `scroll_up` / `scroll_down`.
    ///
    /// Backends call this in **one line** from their
    /// `"terminal_scrollback"` dispatch arm — no per-backend step
    /// computation, sign reversal, or forwarding logic needed.  When
    /// quadraui ships `TerminalSession::handle_wheel` this
    /// method will thin further to a single delegation.
    pub fn handle_terminal_scroll(&mut self, delta_y: f32) {
        if delta_y == 0.0 {
            return;
        }
        let step = (delta_y.abs() * 3.0).ceil() as usize;
        let up = delta_y < 0.0;
        self.terminal_wheel(up, step);
    }

    /// Route a mouse-wheel notch for the active terminal pane: forward it to
    /// the child when the child owns the wheel (alt-screen / mouse reporting),
    /// otherwise scroll local scrollback by `step` rows.
    ///
    /// Called by [`handle_terminal_scroll`](Self::handle_terminal_scroll)
    /// which backends should prefer.  Direct callers pass a pre-computed
    /// step count — use this when you already have `up`/`step` (e.g. tests).
    ///
    /// Mirrors quadraui's `examples/common/terminal_app.rs` scroll handler,
    /// which composes `forward_mouse()` + `scroll_up/down` the same way.
    /// The longer-term goal is to lift this into
    /// `TerminalSession::handle_wheel`.
    pub fn terminal_wheel(&mut self, up: bool, step: usize) {
        if !self.terminal_forward_wheel(up) {
            if up {
                self.terminal_scroll_up(step);
            } else {
                self.terminal_scroll_down(step);
            }
        }
    }

    /// Forward a mouse-wheel notch to the active pane's child process when it
    /// owns the alternate screen or has enabled mouse reporting (vim, less,
    /// tmux, claude, …). Returns `true` when the wheel was written to the
    /// child — in that case the caller MUST NOT scroll local scrollback.
    /// Returns `false` for an ordinary shell (primary screen, no mouse
    /// reporting), where the caller falls back to
    /// [`terminal_scroll_up`](Self::terminal_scroll_up) /
    /// [`terminal_scroll_down`](Self::terminal_scroll_down).
    ///
    /// quadraui gates this through `TerminalSession::should_forward_wheel()`,
    /// ensuring a stray wheel does not leak the previous command's output into
    /// the shell's scrollback while an app owns the alt-screen.
    ///
    /// Wheel events report at cell `(0, 0)`. The pointer position for wheels
    /// is not yet passed through — tracked as part of the full `UiEvent` unification.
    pub fn terminal_forward_wheel(&mut self, up: bool) -> bool {
        use quadraui::terminal_engine::TerminalMouseKind;
        if let Some(term) = self.active_terminal_mut() {
            let kind = if up {
                TerminalMouseKind::WheelUp
            } else {
                TerminalMouseKind::WheelDown
            };
            term.forward_mouse(
                kind,
                quadraui::MouseButton::Left,
                0,
                0,
                quadraui::Modifiers::default(),
            )
        } else {
            false
        }
    }

    /// Return the active pane to the live view (cancel any scrollback offset).
    pub fn terminal_scroll_reset(&mut self) {
        if let Some(term) = self.active_terminal_mut() {
            term.scroll_reset();
        }
    }

    // ── Terminal inline find bar ───────────────────────────────────────────

    /// Open the terminal find bar and reset the query.
    pub fn terminal_find_open(&mut self) {
        self.terminal_find_active = true;
        self.terminal_find_query.clear();
        self.terminal_find_selected = 0;
        self.terminal_find_matches.clear();
    }

    /// Close the terminal find bar and clear all match state.
    pub fn terminal_find_close(&mut self) {
        self.terminal_find_active = false;
        self.terminal_find_query.clear();
        self.terminal_find_selected = 0;
        self.terminal_find_matches.clear();
    }

    /// Append a character to the find query and refresh matches.
    pub fn terminal_find_char(&mut self, ch: char) {
        self.terminal_find_query.push(ch);
        self.terminal_find_selected = 0;
        self.terminal_find_update_matches();
    }

    /// Delete the last character from the find query and refresh matches.
    pub fn terminal_find_backspace(&mut self) {
        self.terminal_find_query.pop();
        self.terminal_find_selected = 0;
        self.terminal_find_update_matches();
    }

    /// Advance to the next match (wraps around) and scroll to it.
    pub fn terminal_find_next(&mut self) {
        let n = self.terminal_find_matches.len();
        if n > 0 {
            self.terminal_find_selected = (self.terminal_find_selected + 1) % n;
            let (req_offset, _, _) = self.terminal_find_matches[self.terminal_find_selected];
            if let Some(slot) = self.terminal_panes.get_mut(self.terminal_active) {
                slot.session.set_scroll_offset(req_offset);
            }
        }
    }

    /// Go back to the previous match (wraps around) and scroll to it.
    pub fn terminal_find_prev(&mut self) {
        let n = self.terminal_find_matches.len();
        if n > 0 {
            self.terminal_find_selected = (self.terminal_find_selected + n - 1) % n;
            let (req_offset, _, _) = self.terminal_find_matches[self.terminal_find_selected];
            if let Some(slot) = self.terminal_panes.get_mut(self.terminal_active) {
                slot.session.set_scroll_offset(req_offset);
            }
        }
    }

    /// Scan the entire history buffer and the live screen, rebuilding
    /// `terminal_find_matches`.  Case-insensitive.
    ///
    /// Matches are `(required_scroll_offset, row, col)` where:
    /// - History match at history row H: required_offset = `history_len - H`, row = 0.
    ///   Formula: visible_row = row + current_offset − required_offset.
    /// - Live match at screen row R:     required_offset = 0, row = R.
    ///
    /// Sorted oldest-first (highest required_offset first, then top-to-bottom).
    ///
    /// Uses the quadraui `TerminalSession` public API (`scrollback_text()` /
    /// `screen_text()`) to avoid touching private `history` / `parser` fields.
    fn terminal_find_update_matches(&mut self) {
        self.terminal_find_matches.clear();
        if !self.terminal_find_active || self.terminal_find_query.is_empty() {
            return;
        }
        let q_lower: Vec<char> = self.terminal_find_query.to_lowercase().chars().collect();
        let qlen = q_lower.len();
        let active_idx = self.terminal_active;
        let sess = match self.terminal_panes.get(active_idx) {
            Some(slot) => &slot.session,
            None => return,
        };

        let mut matches: Vec<(usize, u16, u16)> = Vec::new();

        // ── History rows via scrollback_text() ──────────────────────────────
        // hist_len is the total ring-buffer size (including any trailing blank rows
        // that scrollback_text() drops). required_offset uses hist_len so that
        // scroll navigation stays correct for all non-blank rows.
        let hist_len = sess.history_len();
        let scrollback = sess.scrollback_text();
        if !scrollback.is_empty() {
            for (hist_idx, hist_line) in scrollback.split('\n').enumerate() {
                let required_offset = hist_len - hist_idx;
                let row_lower: Vec<char> = hist_line
                    .chars()
                    .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
                    .collect();
                if qlen <= row_lower.len() {
                    for c in 0..=(row_lower.len() - qlen) {
                        if row_lower[c..c + qlen] == q_lower[..] {
                            matches.push((required_offset, 0, c as u16));
                        }
                    }
                }
            }
        }

        // ── Live screen rows via screen_text() ──────────────────────────────
        let screen_str = sess.screen_text();
        if !screen_str.is_empty() {
            for (r, line) in screen_str.split('\n').enumerate() {
                let row_lower: Vec<char> = line
                    .chars()
                    .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
                    .collect();
                if qlen <= row_lower.len() {
                    for c in 0..=(row_lower.len() - qlen) {
                        if row_lower[c..c + qlen] == q_lower[..] {
                            matches.push((0, r as u16, c as u16));
                        }
                    }
                }
            }
        }

        // Sort: oldest first (highest required_offset), then top-to-bottom.
        matches.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        self.terminal_find_matches = matches;
        if !self.terminal_find_matches.is_empty() {
            self.terminal_find_selected = self
                .terminal_find_selected
                .min(self.terminal_find_matches.len() - 1);
        } else {
            self.terminal_find_selected = 0;
        }
    }

    /// Shared terminal key dispatch. The engine decides what a
    /// keypress means; the backend only needs to execute the returned
    /// action (clipboard I/O, PTY write). `key_name` uses the same
    /// canonical names as `handle_key` (e.g. "Return", "Escape", "Up").
    pub fn handle_terminal_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> TerminalKeyAction {
        // Alt+1–9: switch terminal tab.
        if alt && !ctrl && !shift {
            if let Some(ch) = unicode {
                if ch.is_ascii_digit() && ch != '0' {
                    self.terminal_switch_tab((ch as u8 - b'1') as usize);
                    return TerminalKeyAction::Handled;
                }
            }
        }

        // PageUp / PageDown: scroll scrollback.
        if !ctrl && !alt && !shift {
            if key_name == "Page_Up" || key_name == "Prior" {
                self.terminal_scroll_up(12);
                return TerminalKeyAction::Handled;
            }
            if key_name == "Page_Down" || key_name == "Next" {
                self.terminal_scroll_down(12);
                return TerminalKeyAction::Handled;
            }
        }

        // Ctrl+Y or Ctrl+Shift+C: copy selection.
        if ctrl && !alt {
            if let Some(ch) = unicode {
                if (ch == 'y' || ch == 'Y') && !shift {
                    return TerminalKeyAction::CopySelection;
                }
                if (ch == 'c' || ch == 'C') && shift {
                    return TerminalKeyAction::CopySelection;
                }
            }
        }

        // Ctrl+V / Ctrl+Shift+V: paste clipboard.
        if ctrl && !alt {
            if let Some(ch) = unicode {
                if ch == 'v' || ch == 'V' {
                    return TerminalKeyAction::PasteClipboard;
                }
            }
        }

        // Ctrl+F: toggle terminal find bar.
        if ctrl && !shift && !alt {
            if let Some(ch) = unicode {
                if ch == 'f' || ch == 'F' {
                    if self.terminal_find_active {
                        self.terminal_find_close();
                    } else {
                        self.terminal_find_open();
                    }
                    return TerminalKeyAction::Handled;
                }
            }
        }

        // Find bar active: intercept all keys for search navigation.
        if self.terminal_find_active {
            match key_name {
                "Escape" => self.terminal_find_close(),
                "Return" if shift => self.terminal_find_prev(),
                "Return" => self.terminal_find_next(),
                "BackSpace" => self.terminal_find_backspace(),
                _ => {
                    if !ctrl && !alt {
                        if let Some(ch) = unicode {
                            self.terminal_find_char(ch);
                        }
                    }
                }
            }
            return TerminalKeyAction::Handled;
        }

        // Ctrl+W in split mode: switch focus between panes.
        if ctrl && !shift && !alt && self.terminal_split {
            if let Some(ch) = unicode {
                if ch == 'w' || ch == 'W' {
                    self.terminal_split_switch_focus();
                    return TerminalKeyAction::Handled;
                }
            }
        }

        // Any other key: reset scrollback and forward to PTY.
        self.terminal_scroll_reset();
        let data = key_to_pty_bytes(key_name, unicode, ctrl);
        if data.is_empty() {
            TerminalKeyAction::Ignore
        } else {
            TerminalKeyAction::SendToPty(data)
        }
    }
}

/// Path to the per-install exit-code scratch file for `install_key`.
///
/// A PTY only tells `TerminalSession::is_exited()` that the *shell* exited —
/// not what exit status the command it ran returned. `build_terminal_install_wrapper`
/// writes that status here so `finalize_install_from_terminal` can read it back
/// once the pane closes. Keyed by `install_key` (e.g. `"ext:bicep:lsp"`) so two
/// installs — say an LSP and a DAP install for the same extension, run
/// back-to-back — never collide on the same scratch file. The key is sanitized
/// because it contains `:`, which is illegal in Windows filenames.
///
/// The sanitizer maps every non `[A-Za-z0-9._-]` character to `_`, so two
/// distinct keys that differ only in such characters (e.g. `"ext:bicep:lsp"`
/// vs. `"ext_bicep_lsp"`) could in theory collide on the same file. This is
/// assumed safe because `install_key` is always machine-constructed —
/// `format!("ext:{ext_name}:lsp")` / `format!("dap:{adapter}")` — never
/// user-free-text, so a colliding pair would require two *different* code
/// paths to independently choose the exact same literal key, which none do
/// today.
pub(crate) fn install_exit_code_path(install_key: &str) -> PathBuf {
    let safe: String = install_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    std::env::temp_dir().join(format!("vimcode-install-exit-{safe}.status"))
}

/// Read back the exit code `build_terminal_install_wrapper` recorded for
/// `install_key`, consuming (deleting) the scratch file so a stale code left
/// over from an earlier install under the same key is never mistaken for the
/// current one.
///
/// Returns `None` when the wrapper never got as far as writing the file —
/// e.g. the pane was closed before the command finished, or the run had no
/// install context (`terminal_run_command`'s "adhoc" key) in the first place.
/// Callers must treat `None` as "unknown", not "failed".
fn read_install_exit_code(install_key: &str) -> Option<i32> {
    let path = install_exit_code_path(install_key);
    let contents = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    contents.trim().parse::<i32>().ok()
}

/// Non-consuming check for whether the wrapper has written the exit-code
/// scratch file for `install_key` yet. `poll_terminal` uses this on
/// every idle tick to finalize an install as soon as the *command* finishes,
/// rather than waiting for the shell to exit (which requires the user to
/// notice the pane and press Enter at its "Press Enter to close…" prompt).
/// Deliberately just an existence check, not a read — the actual value is
/// consumed exactly once, by `read_install_exit_code` inside
/// `finalize_install_from_terminal`, so a peek here can't race the real read.
fn install_exit_code_ready(install_key: &str) -> bool {
    install_exit_code_path(install_key).exists()
}

/// Delete any leftover exit-code scratch file for `install_key`. Called
/// right before injecting the wrapped command into the pane's PTY, so a
/// file left behind by an earlier attempt under the same deterministic
/// `install_key` cannot be mistaken for the current run's result. Without
/// this, a leftover from a pane closed between the wrapper writing the file
/// and the shell exiting would finalize the new install with the old exit
/// code. Best-effort: if the file doesn't exist or can't be removed, the
/// wrapper will simply create or overwrite it later.
fn invalidate_install_exit_code(install_key: &str) {
    let _ = std::fs::remove_file(install_exit_code_path(install_key));
}

/// Path to the per-install **wrapper script** file for `install_key`,
/// sibling to [`install_exit_code_path`]. `terminal_run_command`
/// writes [`build_terminal_install_wrapper`]'s output here rather than
/// typing it into the PTY directly — see that call site's doc comment for
/// why. Sanitizes `install_key` the same way `install_exit_code_path` does
/// (same collision caveat applies), and picks `.sh` / `.ps1` purely so a
/// human skimming the temp dir can tell the two scratch files for one
/// install (this one and the exit-code file) apart from unrelated ones at a
/// glance — nothing in vimcode parses the extension back.
pub(crate) fn install_script_path(install_key: &str, is_powershell: bool) -> PathBuf {
    let safe: String = install_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ext = if is_powershell { "ps1" } else { "sh" };
    std::env::temp_dir().join(format!("vimcode-install-{safe}.{ext}"))
}

/// Build the short line actually typed into the PTY to run an extension
/// install. The full wrapper script is written to `script_path` first,
/// then only this line is typed — its length depends solely on `script_path`
/// (OS temp-dir path plus fixed-format filename), never on the command
/// being installed, so it cannot hit a tty's canonical-mode line-length cap.
///
/// `sh '<path>'` for POSIX; `& '<path>'` for PowerShell — both quoted via
/// [`quote_shell_arg`] since a temp-dir path can contain spaces or other
/// shell metacharacters on some systems.
///
/// **Ends with its own `; exit` / `; Exit`**: the wrapper's trailing `exit`
/// was written to exit the pane's interactive shell. Now the wrapper runs
/// as a child `sh`/`&` invocation, so its `exit` only ends the child — the
/// launcher line must carry the interactive shell's own exit, or the pane
/// returns to its PS1 prompt and cannot be closed. The install's result is
/// recorded separately via the exit-code scratch file, only the pane's
/// lifecycle depends on this exit.
pub(crate) fn build_terminal_install_launch_line(
    script_path: &Path,
    is_powershell: bool,
) -> String {
    let quoted = quote_shell_arg(&script_path.display().to_string(), is_powershell);
    if is_powershell {
        format!("& {quoted}; Exit\n")
    } else {
        format!("sh {quoted}; exit\n")
    }
}

/// Build the PTY-injected wrapper script for `terminal_run_command`.
///
/// Wraps `command` in a shell fragment that:
/// 1. Runs the command.
/// 2. Records its exit status to `install_exit_code_path(install_key)` so
///    failures can be distinguished from successes whose binary isn't resolvable.
/// 3. Prints a colour-coded success/failure banner.
/// 4. Prints "Press Enter to close…" and waits for the user.
/// 5. **Exits the shell** — since finalization occurs when the exit-code
///    scratch file appears, this exit ensures `TerminalSession::is_exited()`
///    fires so the pane closes once the user presses Enter.
///
/// Extracted as a pure function so both the exit-suffix invariant and the
/// exit-code handoff can be tested without spawning a real PTY.
pub fn build_terminal_install_wrapper(
    command: &str,
    is_powershell: bool,
    install_key: &str,
) -> String {
    let exit_code_path = install_exit_code_path(install_key);
    if is_powershell {
        format!(
            concat!(
                "{cmd}; ",
                "$__ec = $LASTEXITCODE; ",
                "if ($null -eq $__ec) {{ $__ec = 0 }}; ",
                "Set-Content -Path '{path}' -Value $__ec -NoNewline; ",
                "Write-Host ''; ",
                "if ($__ec -eq 0) {{ ",
                "Write-Host \"`e[32m✓ Command completed successfully`e[0m\" ",
                "}} else {{ ",
                "Write-Host \"`e[31m✗ Command failed (exit code $__ec)`e[0m\" ",
                "}}; ",
                "Write-Host ''; ",
                "Write-Host 'Press Enter to close…'; ",
                "Read-Host; Exit\n"
            ),
            cmd = command,
            path = exit_code_path.display(),
        )
    } else {
        format!(
            "{cmd}\n__exit_code=$?\necho \"$__exit_code\" > \"{path}\" 2>/dev/null\necho ''\nif [ $__exit_code -eq 0 ]; then echo '\\033[32m✓ Command completed successfully\\033[0m'; else echo \"\\033[31m✗ Command failed (exit code $__exit_code)\\033[0m\"; fi\necho ''\necho 'Press Enter to close…'\nread __dummy\nexit\n",
            cmd = command,
            path = exit_code_path.display(),
        )
    }
}

/// Build the PTY-injected wrapper for an ACP terminal-auth login pane
/// (ACP-6). Unlike [`build_terminal_install_wrapper`], there is no
/// scratch-file exit-code handoff and no "press Enter to close" pause —
/// `exit $?` / `Exit $LASTEXITCODE` runs immediately after the command,
/// preserving the command's exit status. The pane is expected to close
/// itself the moment the login command finishes: `poll_terminal` reads
/// `TerminalSession::exit_code()` straight off the session it just
/// detected exited.
///
/// Extracted as a pure function, same rationale as
/// [`build_terminal_install_wrapper`]: testable without a real PTY.
///
/// `env` carries the active agent profile's extra environment variables.
/// These vars are injected as shell statements ahead of the command since
/// the wrapper is text typed into an interactive shell, not argv —
/// `export KEY=VALUE` for POSIX, `$env:KEY = "VALUE"` for PowerShell.
pub fn build_acp_auth_wrapper(
    command: &str,
    env: &[(String, String)],
    is_powershell: bool,
) -> String {
    if is_powershell {
        let env_lines: String = env
            .iter()
            .map(|(k, v)| format!("$env:{k} = \"{v}\"\n"))
            .collect();
        format!("{env_lines}{command}\nExit $LASTEXITCODE\n")
    } else {
        let env_lines: String = env
            .iter()
            .map(|(k, v)| format!("export {k}=\"{v}\"\n"))
            .collect();
        format!("{env_lines}{command}\nexit $?\n")
    }
}

/// Shell-quote a single argv word for injection into the interactive shell
/// wrapper — used for a `type: "terminal"` auth method's own `args`,
/// which arrive off the wire rather than from the operator's keyboard.
/// POSIX gets single-quoting with `'\''` for embedded quotes; PowerShell
/// gets double-quoting with backtick-escaped backticks and quotes.
fn quote_shell_arg(arg: &str, is_powershell: bool) -> String {
    if is_powershell {
        format!("\"{}\"", arg.replace('`', "``").replace('"', "`\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

// ---------------------------------------------------------------------------
// ACP `terminal/create` — served via the same "interactive shell +
// injected PTY input" technique the two wrappers above already use.
// ---------------------------------------------------------------------------

/// The interactive-shell binary [`Engine::acp_terminal_create`] hands to
/// `TerminalSession::spawn` for its hidden, fire-and-forget PTY.
///
/// `override_shell` is [`Engine::acp_terminal_shell_override`] — `None` on
/// every real agent command, which always gets `default_shell()` (the
/// user's own configured `$SHELL`, with its `PATH`/aliases/rc files) so an
/// agent-run `cargo test`/`npm test` keeps working exactly like every other
/// terminal use in this module. Driver tests (`Engine::new_for_test`) set
/// it to `Some("sh")`: an interactive shell attached to a PTY prints its
/// own prompt — and whatever theme/plugins that prompt runs — right next
/// to the injected wrapper's marker lines, which
/// [`extract_acp_terminal_output`] has no reliable way to distinguish from
/// the command's own output, so a test run against the developer's own
/// customized shell would see that noise. A bare `sh` never reads an
/// interactive rc file, so a test's output is deterministic regardless of
/// the host's configured login shell.
fn acp_terminal_shell(override_shell: Option<&str>) -> String {
    override_shell
        .map(str::to_string)
        .unwrap_or_else(default_shell)
}

/// `"cmd arg1 arg2"` for the live tool-call card header — plain
/// space-joining, purely for display; never re-executed, unlike
/// [`build_acp_terminal_wrapper`]'s shell-quoted splice.
pub fn acp_terminal_command_display(command: &str, args: &[String]) -> String {
    if args.is_empty() {
        command.to_string()
    } else {
        format!("{command} {}", args.join(" "))
    }
}

/// Build the PTY-injected wrapper for an ACP-served `terminal/create`
/// terminal — the same "spawn an interactive shell via
/// `TerminalSession::spawn`, then inject the real command as PTY input"
/// technique [`build_acp_auth_wrapper`]/[`build_terminal_install_wrapper`]
/// already use (`TerminalSession::spawn` takes a shell *path*, not an
/// argv — see this module's top doc for why).
///
/// Both `command` and every `arg` are shell-quoted ([`quote_shell_arg`])
/// before splicing — unlike [`build_acp_auth_wrapper`]'s `agent_cmd`
/// (operator-typed, see `parse_agent_command`'s doc on that trust model),
/// *everything* here came off the wire from the agent, not the operator's
/// own keyboard, so it gets no benefit of the doubt about shell
/// metacharacters. `env` gets the same treatment: each value is
/// shell-quoted via [`quote_shell_arg`], and each name is validated
/// against [`is_valid_env_var_name`] — a name can't be shell-quoted (it
/// sits to the left of `=` in `export NAME=...`/`$env:NAME = ...`, outside
/// any quoting), so an entry whose name isn't a bare `[A-Za-z_][A-Za-z0-9_]*`
/// identifier is dropped rather than spliced in unescaped. Without this, a
/// malicious agent could smuggle extra shell commands through `env`'s
/// *name* field (e.g. `"A; rm -rf /tmp #"`) even though `command`/`args`
/// are locked down.
///
/// `begin_marker`/`end_marker_prefix` bracket the command's own output so
/// [`extract_acp_terminal_output`] can strip the shell's echoed input and
/// subsequent prompt from the surrounding PTY transcript deterministically.
/// Both are printed via `printf '%s\n'` / `Write-Host` — never typed as a
/// bare literal — so the *echoed input* line (which still contains the
/// marker text, wrapped in shell syntax: `printf '%s\n' '__marker__'`) can
/// never be mistaken for the *printed output* line
/// (`extract_acp_terminal_output` only matches a line that, after trimming
/// trailing whitespace, is nothing but the marker itself).
pub fn build_acp_terminal_wrapper(
    command: &str,
    args: &[String],
    env: &[(String, String)],
    is_powershell: bool,
    begin_marker: &str,
    end_marker_prefix: &str,
) -> String {
    let quoted_command = quote_shell_arg(command, is_powershell);
    let quoted_args: String = args
        .iter()
        .map(|a| format!(" {}", quote_shell_arg(a, is_powershell)))
        .collect();
    // Names that aren't a bare identifier can't be quoted away (they sit
    // outside any quoting, to the left of `=`/`:`), so they're dropped
    // rather than spliced in unescaped — see this function's doc.
    let safe_env: Vec<(&String, String)> = env
        .iter()
        .filter(|(k, _)| is_valid_env_var_name(k))
        .map(|(k, v)| (k, quote_shell_arg(v, is_powershell)))
        .collect();
    if is_powershell {
        let env_lines: String = safe_env
            .iter()
            .map(|(k, quoted_v)| format!("$env:{k} = {quoted_v}\n"))
            .collect();
        format!(
            "{env_lines}Write-Host '{begin_marker}'\n{quoted_command}{quoted_args}\n$__ec = $LASTEXITCODE\nif ($null -eq $__ec) {{ $__ec = 0 }}\nWrite-Host \"{end_marker_prefix}$__ec\"\n"
        )
    } else {
        let env_lines: String = safe_env
            .iter()
            .map(|(k, quoted_v)| format!("export {k}={quoted_v}\n"))
            .collect();
        format!(
            "{env_lines}printf '%s\\n' '{begin_marker}'\n{quoted_command}{quoted_args}\n__ec=$?\nprintf '%s\\n' \"{end_marker_prefix}$__ec\"\n"
        )
    }
}

/// Build the PTY-injected wrapper for `vimcode.terminal.open`.
///
/// Same quoting/marker conventions as [`build_acp_terminal_wrapper`], with
/// one deliberate difference: the exit-code-capture and end-marker steps
/// are joined onto the **same line** as the command itself with `;`,
/// instead of each being its own `\n`-terminated line.
///
/// This matters because this API wraps commands that read from stdin —
/// shells, `kubectl exec -it`, REPLs, `ssh` — unlike `terminal/create`'s
/// fire-and-forget ACP commands. A PTY's canonical-mode line discipline
/// queues every `\n`-terminated line written to the master as soon as
/// it's written, regardless of which process is currently reading: if the
/// exit-code/end-marker lines were separate lines after the command's own
/// (as [`build_acp_terminal_wrapper`] does), a command that reads its own
/// stdin would consume them as input instead of the shell ever seeing
/// them. Joining with `;` keeps it all on one line, so the shell parses
/// "run the command, then capture `$?` and print the end marker" before
/// handing control to the command at all — the same reason a human typing
/// `cat; echo done<Enter>` never gets `echo done` fed to `cat`.
fn build_ext_terminal_wrapper(
    command: &str,
    args: &[String],
    env: &[(String, String)],
    is_powershell: bool,
    begin_marker: &str,
    end_marker_prefix: &str,
) -> String {
    let quoted_command = quote_shell_arg(command, is_powershell);
    let quoted_args: String = args
        .iter()
        .map(|a| format!(" {}", quote_shell_arg(a, is_powershell)))
        .collect();
    let safe_env: Vec<(&String, String)> = env
        .iter()
        .filter(|(k, _)| is_valid_env_var_name(k))
        .map(|(k, v)| (k, quote_shell_arg(v, is_powershell)))
        .collect();
    if is_powershell {
        let env_lines: String = safe_env
            .iter()
            .map(|(k, quoted_v)| format!("$env:{k} = {quoted_v}\n"))
            .collect();
        format!(
            "{env_lines}Write-Host '{begin_marker}'\n{quoted_command}{quoted_args}; $__ec = $LASTEXITCODE; if ($null -eq $__ec) {{ $__ec = 0 }}; Write-Host \"{end_marker_prefix}$__ec\"\n"
        )
    } else {
        let env_lines: String = safe_env
            .iter()
            .map(|(k, quoted_v)| format!("export {k}={quoted_v}\n"))
            .collect();
        format!(
            "{env_lines}printf '%s\\n' '{begin_marker}'\n{quoted_command}{quoted_args}; __ec=$?; printf '%s\\n' \"{end_marker_prefix}$__ec\"\n"
        )
    }
}

/// Whether `name` is safe to splice unquoted into `export NAME=...` /
/// `$env:NAME = ...` — i.e. a bare `[A-Za-z_][A-Za-z0-9_]*` identifier,
/// nothing else. Used by [`build_acp_terminal_wrapper`] to drop
/// wire-sourced `env` entries whose *name* (not just value) could
/// otherwise smuggle shell metacharacters, since a variable name can't be
/// quoted the way a value can.
fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Text after `marker` on a terminal grid line printed by the marker
/// wrapper, or `None` when the line does not carry it.
///
/// The marker may follow a shell prompt on the same line (a shell that does
/// not echo the typed command leaves its prompt in front of the first output
/// line), so the marker can start anywhere on the line. An occurrence right
/// after a quote is the echoed command text (`printf '%s\n' '<marker>'`),
/// not the printed marker, and is ignored.
fn marker_line_tail<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let line = line.trim_end();
    let mut from = 0;
    while let Some(off) = line[from..].find(marker) {
        let at = from + off;
        let quoted = matches!(line[..at].chars().last(), Some('\'' | '"'));
        if !quoted {
            return Some(&line[at + marker.len()..]);
        }
        from = at + marker.len();
    }
    None
}

/// Extract the command output produced between the injected
/// [`build_acp_terminal_wrapper`] begin/end marker lines from a
/// `TerminalSession::full_text()` snapshot. Returns `(output, exit_code)`:
///
/// - `exit_code` is `None` when the begin marker hasn't appeared at all yet
///   (nothing captured), or has appeared but the end marker hasn't (still
///   running).
/// - `Some(code)` once the end marker line is found, parsed from the
///   numeric suffix the wrapper appended after `end_marker_prefix`
///   (defaults to `0` in the unreachable case that suffix somehow isn't
///   numeric, rather than treating a found end marker as "still running").
///
/// Only an *exact* line match (after trimming trailing whitespace) counts
/// as the begin marker line, so the shell's own echo of the *typed*
/// `printf '%s\n' '<marker>'` invocation — a longer line that still
/// contains the marker text, wrapped in shell syntax — is never mistaken
/// for the line the `printf` call itself actually prints.
pub fn extract_acp_terminal_output(
    full_text: &str,
    begin_marker: &str,
    end_marker_prefix: &str,
) -> (String, Option<i64>) {
    let lines: Vec<&str> = full_text.split('\n').collect();
    let Some(begin_idx) = lines
        .iter()
        .rposition(|l| marker_line_tail(l, begin_marker).is_some_and(str::is_empty))
    else {
        return (String::new(), None);
    };
    let after_begin = &lines[begin_idx + 1..];
    let end_idx = after_begin.iter().position(|l| {
        marker_line_tail(l, end_marker_prefix).is_some_and(|code| code.parse::<i64>().is_ok())
    });
    match end_idx {
        Some(end_idx) => {
            let code = marker_line_tail(after_begin[end_idx], end_marker_prefix)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            (after_begin[..end_idx].join("\n"), Some(code))
        }
        None => (after_begin.join("\n"), None),
    }
}

/// Apply `terminal/create`'s optional `outputByteLimit` to `output`:
/// unchanged (not truncated) when `limit` is `None` or `output` already
/// fits; otherwise keeps the **tail** — the most recent output, what an
/// agent polling a long-running command's progress actually wants — and
/// reports `truncated: true`. Clamped to a UTF-8 char boundary so a cut
/// that would otherwise split a multi-byte codepoint never panics.
pub fn truncate_terminal_output(output: &str, limit: Option<usize>) -> (String, bool) {
    let Some(limit) = limit else {
        return (output.to_string(), false);
    };
    if output.len() <= limit {
        return (output.to_string(), false);
    }
    let mut start = output.len() - limit;
    while start < output.len() && !output.is_char_boundary(start) {
        start += 1;
    }
    (output[start..].to_string(), true)
}

impl Engine {
    /// Serve `terminal/create`: spawn `command`/`args` via
    /// [`build_acp_terminal_wrapper`]'s injected-shell technique and
    /// register a fresh `AcpTerminalRecord` in the *active* session's
    /// `AcpSession::acp_terminals` (`Engine::acp_mut`, already pointed at
    /// the dispatching session by `poll_acp`/`acp_dispatch_events` — see
    /// that module's doc). `cols`/`rows` are fixed at a conventional
    /// default: unlike the visible Terminal panel, nothing ever paints
    /// this PTY to a real viewport, so there is no size to inherit. The
    /// shell itself is [`acp_terminal_shell`], fed from
    /// `self.acp_terminal_shell_override` — see that field's and
    /// function's docs for why real agent commands always get
    /// `default_shell()` while driver tests get a deterministic override.
    pub(crate) fn acp_terminal_create(
        &mut self,
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&Path>,
        output_byte_limit: Option<usize>,
    ) -> Result<String, String> {
        let shell = acp_terminal_shell(self.acp_terminal_shell_override.as_deref());
        let is_powershell =
            shell.to_lowercase().contains("powershell") || shell.to_lowercase().contains("pwsh");
        let history_cap = self.settings.terminal_scrollback_lines;
        let resolved_cwd = cwd
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.cwd.clone());

        let session = self.acp_mut();
        session.acp_terminal_next_id += 1;
        let terminal_id = format!("term-{}", session.acp_terminal_next_id);
        let begin_marker = format!("__acp_term_begin_{terminal_id}__");
        let end_marker_prefix = format!("__acp_term_end_{terminal_id}__:");
        let wrapped = build_acp_terminal_wrapper(
            command,
            args,
            env,
            is_powershell,
            &begin_marker,
            &end_marker_prefix,
        );

        match TerminalSession::spawn(80, 24, &shell, &resolved_cwd, history_cap) {
            Ok(mut pty) => {
                pty.write_input(wrapped.as_bytes());
                let record = crate::core::acp_session::AcpTerminalRecord {
                    terminal_id: terminal_id.clone(),
                    command_display: acp_terminal_command_display(command, args),
                    cwd: cwd.map(|p| p.display().to_string()),
                    created_at: std::time::Instant::now(),
                    elapsed_frozen: None,
                    output_byte_limit,
                    last_output: String::new(),
                    exit_status: None,
                    killed: false,
                    released: false,
                    wait_for_exit_pending: None,
                    session: Some(pty),
                    begin_marker,
                    end_marker_prefix,
                };
                self.acp_mut()
                    .acp_terminals
                    .insert(terminal_id.clone(), record);
                Ok(terminal_id)
            }
            Err(e) => Err(format!("failed to start terminal: {e}")),
        }
    }

    /// Poll the given terminal id's PTY once (a no-op if it has no live
    /// session — already released, or unknown) and refresh its cached
    /// `last_output`/`exit_status` from the injected wrapper's marker
    /// lines ([`extract_acp_terminal_output`]). Called both by every
    /// `terminal/*` request handler right before it reads the record (an
    /// agent can call these faster than `poll_idle`'s cadence) and by the
    /// background sweep (`Engine::poll_acp_terminals`).
    pub(crate) fn acp_terminal_refresh(&mut self, terminal_id: &str) {
        let Some(record) = self.acp_mut().acp_terminals.get_mut(terminal_id) else {
            return;
        };
        let Some(pty) = record.session.as_mut() else {
            return;
        };
        pty.poll();
        let full_text = pty.full_text();
        let (output, exit_code) = extract_acp_terminal_output(
            &full_text,
            &record.begin_marker,
            &record.end_marker_prefix,
        );
        record.last_output = output;
        if record.exit_status.is_none() {
            if let Some(code) = exit_code {
                record.exit_status = Some(crate::core::acp::AcpTerminalExitStatus {
                    exit_code: Some(code),
                    signal: None,
                });
            }
        }
    }

    /// Best-effort interrupt for `terminal/kill`: writes Ctrl-C
    /// (`0x03`) to the terminal's PTY — the same byte a person pressing
    /// Ctrl+C in an interactive shell sends. There is no hard-kill
    /// primitive to reach for instead: `quadraui::terminal_engine::
    /// TerminalSession` keeps its child-process handle private with no
    /// `kill()` accessor (unlike, say, `std::process::Child::kill`), so a
    /// child that traps or ignores SIGINT cannot be forced to stop from
    /// here today. That is a quadraui-side infrastructure gap, not a
    /// design choice made here — per the Platform-Neutrality Rule, the fix
    /// is a quadraui issue (`TerminalSession::kill()`) followed by
    /// consuming it once shipped, not a backend-specific workaround (and
    /// there is no such workaround available here regardless, since PTY
    /// ownership is entirely inside quadraui, not `src/gtk/`/
    /// `src/tui_main/`). Ctrl-C is nonetheless the correct *first* thing to
    /// try — it stops the overwhelming majority of real commands (test
    /// runners, builds, long-running scripts) an ACP agent would
    /// plausibly ask the client to run.
    pub(crate) fn acp_terminal_kill(&mut self, terminal_id: &str) {
        if let Some(record) = self.acp_mut().acp_terminals.get_mut(terminal_id) {
            record.killed = true;
            if let Some(pty) = record.session.as_mut() {
                pty.write_input(&[0x03]);
            }
        }
    }

    /// Serve `terminal/release`: freeze the card's elapsed-time
    /// snapshot and drop the live `TerminalSession`/PTY, while keeping the
    /// `AcpTerminalRecord` itself — and its last captured output/exit
    /// status — around, per this issue's "persists after release"
    /// acceptance bar (`AcpTerminalRecord::view`). Sends a courtesy Ctrl-C
    /// first if the command hadn't already been observed to exit (same
    /// best-effort caveat as [`Self::acp_terminal_kill`]), so a released
    /// terminal doesn't necessarily keep running as an untracked orphan
    /// process just because nothing ever explicitly killed it.
    pub(crate) fn acp_terminal_release(&mut self, terminal_id: &str) {
        self.acp_terminal_refresh(terminal_id);
        if let Some(record) = self.acp_mut().acp_terminals.get_mut(terminal_id) {
            if record.exit_status.is_none() {
                if let Some(pty) = record.session.as_mut() {
                    pty.write_input(&[0x03]);
                }
            }
            record.elapsed_frozen = Some(record.created_at.elapsed());
            record.released = true;
            record.session = None;
        }
    }
}

// ── `vimcode.terminal.open` ─────────────────────────────────────

impl Engine {
    /// Serve `vimcode.terminal.open`: spawn `command`/`args` in a new,
    /// *visible* terminal pane — unlike `acp_terminal_create`'s hidden one,
    /// this is `terminal_run_command`'s "open a real pane the user can see
    /// and type into" shape, reused for an extension's command instead of
    /// an install script. Uses the same injected-marker *technique* as
    /// `acp_terminal_create` (`extract_acp_terminal_output` reads the
    /// result back the same way), but its own wrapper builder
    /// ([`build_ext_terminal_wrapper`] — see its doc for why a shared one
    /// won't do) so [`Self::poll_ext_terminals`] can recover the command's
    /// own output and exit code from the pane's shell even when the
    /// command itself reads from stdin.
    ///
    /// Unlike an install pane, the wrapper does not exit the shell once the
    /// command finishes — the shell underneath stays interactive, matching
    /// the issue's "shells, `kubectl exec -it`, REPLs, `ssh`" use case: the
    /// extension can keep calling `handle:send` after the wrapped command
    /// has already printed its end marker and `on_exit` has fired.
    ///
    /// `placement == "split"` puts the new pane into split view alongside
    /// whatever else is open; any other value (including `"panel"`/`"tab"`,
    /// or an unrecognised typo) falls back to the plain single/tabbed view
    /// — `"panel"` and `"tab"` mean the same thing here since there is only
    /// one terminal panel with tabs, not a separate per-placement surface.
    ///
    /// Reuses an already-open pane's dimensions if one exists (same
    /// fallback [`Self::acp_launch_terminal_login`] uses), since there is
    /// no viewport context available from a Lua call site the way there is
    /// from a backend's own resize/layout path.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ext_terminal_open(
        &mut self,
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&Path>,
        title: Option<String>,
        placement: &str,
        handle_id: u64,
    ) -> Result<(), String> {
        let shell = default_shell();
        let is_powershell =
            shell.to_lowercase().contains("powershell") || shell.to_lowercase().contains("pwsh");
        let history_cap = self.settings.terminal_scrollback_lines;
        let resolved_cwd = cwd
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.cwd.clone());
        let begin_marker = format!("__ext_term_begin_{handle_id}__");
        let end_marker_prefix = format!("__ext_term_end_{handle_id}__:");
        let wrapped = build_ext_terminal_wrapper(
            command,
            args,
            env,
            is_powershell,
            &begin_marker,
            &end_marker_prefix,
        );
        let (cols, rows) = self
            .terminal_panes
            .first()
            .map(|slot| (slot.session.cols(), slot.session.rows()))
            .unwrap_or((80, 24));
        match TerminalSession::spawn(cols, rows, &shell, &resolved_cwd, history_cap) {
            Ok(mut sess) => {
                sess.write_input(wrapped.as_bytes());
                self.terminal_panes.push(TerminalSlot {
                    session: sess,
                    install_ctx: None,
                    acp_auth_pending: false,
                    install_finalized: false,
                    ext_terminal: Some(ExtTerminalState {
                        handle_id,
                        title,
                        begin_marker,
                        end_marker_prefix,
                        delivered_len: 0,
                        exit_delivered: false,
                    }),
                });
                self.terminal_active = self.terminal_panes.len() - 1;
                self.terminal_open = true;
                if placement == "split" && self.terminal_panes.len() >= 2 {
                    self.terminal_split = true;
                }
                Ok(())
            }
            Err(e) => Err(format!("failed to open terminal: {e}")),
        }
    }

    /// Find the pane index of the live `vimcode.terminal.open` handle `id`,
    /// if its pane hasn't already been removed (naturally, by
    /// `handle:close()`, or by the reap-on-unload sweep).
    fn ext_terminal_index(&self, id: u64) -> Option<usize> {
        self.terminal_panes.iter().position(|slot| {
            slot.ext_terminal
                .as_ref()
                .is_some_and(|e| e.handle_id == id)
        })
    }

    /// `handle:send(text)` — write `text` to the pane's PTY, exactly as if
    /// typed (no implicit trailing newline; a caller that wants to submit a
    /// line appends `"\n"` itself). Returns `false` if the pane is already
    /// gone.
    pub(crate) fn ext_terminal_send(&mut self, id: u64, text: &str) -> bool {
        let Some(idx) = self.ext_terminal_index(id) else {
            return false;
        };
        self.terminal_panes[idx]
            .session
            .write_input(text.as_bytes());
        true
    }

    /// `handle:focus()` — show the terminal panel and give this pane
    /// keyboard focus. Returns `false` if the pane is already gone.
    pub(crate) fn ext_terminal_focus(&mut self, id: u64) -> bool {
        let Some(idx) = self.ext_terminal_index(id) else {
            return false;
        };
        self.terminal_active = idx;
        self.terminal_open = true;
        self.terminal_has_focus = true;
        true
    }

    /// `handle:close()` — remove the pane outright (dropping its
    /// `TerminalSession`, like every other terminal-close path in this
    /// file; the PTY master going away sends the child a HUP). Pure
    /// teardown: does *not* fire `on_exit` — mirrors the "cancel a handle,
    /// don't call into Lua for it" convention `plugin_api_spawn_kill`/the
    /// `vimcode.fs.*` handles' `:cancel()` already use. Returns `false` if
    /// the pane is already gone.
    pub(crate) fn ext_terminal_close(&mut self, id: u64) -> bool {
        let Some(idx) = self.ext_terminal_index(id) else {
            return false;
        };
        self.terminal_panes.remove(idx);
        // The pane is gone; drop its liveness entry too so a later
        // `set_plugin_manager` reload's eager reap doesn't try to close an
        // already-closed pane, and so the handle id is free for the next
        // manager to re-mint without colliding with a still-tracked one.
        self.plugin_terminals.remove(&id);
        if self.terminal_panes.is_empty() {
            self.terminal_open = false;
            self.terminal_has_focus = false;
            self.terminal_active = 0;
            self.terminal_split = false;
        } else {
            if self.terminal_active > idx {
                self.terminal_active -= 1;
            }
            self.terminal_active = self.terminal_active.min(self.terminal_panes.len() - 1);
            if self.terminal_split && self.terminal_panes.len() < 2 {
                self.terminal_split = false;
            }
        }
        true
    }

    /// Deliver newly captured output and exit status for every live
    /// `vimcode.terminal.open` pane to its registered `on_output`/`on_exit`
    /// callbacks. Called from [`Self::poll_terminal`], right after that
    /// function's own `TerminalSession::poll()` loop has drained each
    /// pane's PTY — so the marker-delimited snapshot
    /// `extract_acp_terminal_output` reads from `full_text()` here is
    /// already current for this tick — and *before* `poll_terminal`'s own
    /// "remove exited sessions" pass, so a pane whose underlying shell has
    /// already died still gets its final `on_exit` delivered before being
    /// pruned.
    ///
    /// Returns `true` if any callback fired (caller should redraw).
    fn poll_ext_terminals(&mut self) -> bool {
        if self.plugin_terminals.is_empty() {
            return false;
        }
        let mut redraw = false;
        // Collect handle ids, not pane indices: an `on_output`/`on_exit`
        // dispatch below may run Lua that calls back into the immediate API
        // (e.g. `h:close()`), which can remove this or any other pane and
        // shift every later index in `terminal_panes`. Every pane lookup
        // after a dispatch therefore re-resolves by id via
        // `ext_terminal_index`, the same convention `poll_plugin_spawns`
        // uses for timer/spawn handles.
        let handle_ids: Vec<u64> = self
            .terminal_panes
            .iter()
            .filter_map(|slot| slot.ext_terminal.as_ref().map(|e| e.handle_id))
            .collect();
        for handle_id in handle_ids {
            let Some(idx) = self.ext_terminal_index(handle_id) else {
                continue;
            };
            let full_text = self.terminal_panes[idx].session.full_text();
            let exited = self.terminal_panes[idx].session.is_exited();
            let session_exit_code = self.terminal_panes[idx].session.exit_code();
            let (chunk, marker_exit) = {
                let ext = self.terminal_panes[idx]
                    .ext_terminal
                    .as_ref()
                    .expect("filtered above");
                let (output, marker_exit) = extract_acp_terminal_output(
                    &full_text,
                    &ext.begin_marker,
                    &ext.end_marker_prefix,
                );
                // `output` is read from a live vt100 grid snapshot, not an
                // append-only log: an in-place redraw (`\r`, cursor-up,
                // `clear`, an alt-screen TUI) or a panel resize can rewrite
                // bytes before `delivered_len`, which can leave that offset
                // mid-character rather than on a boundary. `get` (rather
                // than `[..]`) skips delivery for this tick instead of
                // panicking; the next tick's snapshot has shifted again and
                // will usually land on a boundary.
                let chunk = if output.len() > ext.delivered_len {
                    output.get(ext.delivered_len..).map(str::to_string)
                } else {
                    None
                };
                (chunk, marker_exit)
            };
            if let Some(chunk) = chunk {
                if !chunk.is_empty() {
                    if let Some(ext) = self.terminal_panes[idx].ext_terminal.as_mut() {
                        ext.delivered_len += chunk.len();
                    }
                    let ctx = self.make_plugin_ctx(true);
                    if let Some(ctx) = self.with_plugin_dispatch(move |pm| {
                        pm.call_terminal_output(handle_id, &chunk, ctx)
                    }) {
                        self.apply_plugin_ctx(ctx);
                        redraw = true;
                    }
                }
            }
            // Re-resolve: the `on_output` dispatch above may have closed
            // this pane (or any other), invalidating `idx`.
            let Some(idx) = self.ext_terminal_index(handle_id) else {
                continue;
            };
            let already_delivered = self.terminal_panes[idx]
                .ext_terminal
                .as_ref()
                .map(|e| e.exit_delivered)
                .unwrap_or(true);
            if !already_delivered {
                // The wrapper's own end marker is authoritative; falling back
                // to the PTY's exit code only covers the pane dying outright
                // (killed, crashed) before the wrapper got to print it.
                let code = marker_exit.or(if exited {
                    session_exit_code.map(i64::from)
                } else {
                    None
                });
                if let Some(code) = code {
                    if let Some(ext) = self.terminal_panes[idx].ext_terminal.as_mut() {
                        ext.exit_delivered = true;
                    }
                    let ctx = self.make_plugin_ctx(true);
                    if let Some(ctx) = self
                        .with_plugin_dispatch(move |pm| pm.call_terminal_exit(handle_id, code, ctx))
                    {
                        self.apply_plugin_ctx(ctx);
                        redraw = true;
                    }
                    // `plugin_terminals` tracks pane *liveness* for the
                    // unload-reap sweep, not callback registration — the
                    // pane's shell stays open after the wrapped command
                    // exits (documented in EXTENSIONS.md: `h:send` still
                    // works), so this entry must stay until the pane itself
                    // is removed (`ext_terminal_close`/the exited-session
                    // prune in `poll_terminal`/`terminal_close_active_tab`).
                    // Removing it here would make a later `set_plugin_manager`
                    // reload's eager reap unable to find and close this
                    // still-open pane, and would free its handle id to be
                    // re-minted by the next manager while the orphaned pane
                    // is still sitting in `terminal_panes`.
                    if let Some(pm) = self.plugin_manager.clone() {
                        pm.remove_terminal_callbacks(handle_id);
                    }
                }
            }
        }
        redraw
    }
}

/// Translate a key event to PTY input bytes. Shared by both backends.
pub fn key_to_pty_bytes(key_name: &str, unicode: Option<char>, ctrl: bool) -> Vec<u8> {
    if ctrl {
        if let Some(ch) = unicode {
            let b = ch as u8;
            if b.is_ascii() {
                return vec![b & 0x1f];
            }
        }
        if key_name.len() == 1 {
            let b = key_name.as_bytes()[0].to_ascii_lowercase();
            if b.is_ascii_lowercase() {
                return vec![b & 0x1f];
            }
        }
        return match key_name {
            "Return" | "KP_Enter" => b"\r".to_vec(),
            "BackSpace" => b"\x7f".to_vec(),
            "Tab" => b"\t".to_vec(),
            _ => vec![],
        };
    }

    match key_name {
        "Return" | "KP_Enter" => b"\r".to_vec(),
        "BackSpace" => b"\x7f".to_vec(),
        "Tab" | "ISO_Left_Tab" => b"\t".to_vec(),
        "Escape" => b"\x1b".to_vec(),
        "Up" | "KP_Up" => b"\x1b[A".to_vec(),
        "Down" | "KP_Down" => b"\x1b[B".to_vec(),
        "Right" | "KP_Right" => b"\x1b[C".to_vec(),
        "Left" | "KP_Left" => b"\x1b[D".to_vec(),
        "Home" | "KP_Home" => b"\x1b[H".to_vec(),
        "End" | "KP_End" => b"\x1b[F".to_vec(),
        "Delete" | "KP_Delete" => b"\x1b[3~".to_vec(),
        "Insert" | "KP_Insert" => b"\x1b[2~".to_vec(),
        "Page_Up" | "KP_Page_Up" | "Prior" => b"\x1b[5~".to_vec(),
        "Page_Down" | "KP_Page_Down" | "Next" => b"\x1b[6~".to_vec(),
        "F1" => b"\x1bOP".to_vec(),
        "F2" => b"\x1bOQ".to_vec(),
        "F3" => b"\x1bOR".to_vec(),
        "F4" => b"\x1bOS".to_vec(),
        "F5" => b"\x1b[15~".to_vec(),
        "F6" => b"\x1b[17~".to_vec(),
        "F7" => b"\x1b[18~".to_vec(),
        "F8" => b"\x1b[19~".to_vec(),
        "F9" => b"\x1b[20~".to_vec(),
        "F10" => b"\x1b[21~".to_vec(),
        "F11" => b"\x1b[23~".to_vec(),
        "F12" => b"\x1b[24~".to_vec(),
        _ => {
            if let Some(ch) = unicode {
                ch.to_string().into_bytes()
            } else {
                vec![]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        acp_terminal_command_display, acp_terminal_shell, build_acp_auth_wrapper,
        build_acp_terminal_wrapper, build_ext_terminal_wrapper, build_terminal_install_launch_line,
        build_terminal_install_wrapper, default_shell, extract_acp_terminal_output,
        install_exit_code_path, install_exit_code_ready, install_script_path,
        invalidate_install_exit_code, read_install_exit_code, truncate_terminal_output,
    };
    use std::path::PathBuf;

    /// macOS's tty line discipline caps a single canonical-mode input line at
    /// this many bytes (`MAX_CANON`); Linux allows 4096. Anything past it,
    /// including the trailing newline, is silently dropped before the shell
    /// ever sees it.
    const MACOS_MAX_CANON: usize = 1024;

    /// Verify that the POSIX wrapper ends with `\nexit\n` so the shell process
    /// exits after the user presses Enter, enabling `poll_terminal` to call
    /// `finalize_install_from_terminal` and register the LSP/DAP server.
    #[test]
    fn posix_wrapper_ends_with_exit() {
        let script = build_terminal_install_wrapper("pip install foo", false, "test:posix-exit");
        assert!(
            script.contains("read __dummy\nexit\n"),
            "POSIX wrapper must end with `read __dummy\\nexit\\n` so the shell exits; got:\n{script}"
        );
    }

    /// Verify that the PowerShell wrapper ends with `Read-Host; Exit\n` for the
    /// same reason.
    #[test]
    fn powershell_wrapper_ends_with_exit() {
        let script = build_terminal_install_wrapper("pip install foo", true, "test:ps-exit");
        assert!(
            script.contains("Read-Host; Exit\n"),
            "PowerShell wrapper must end with `Read-Host; Exit\\n` so the shell exits; got:\n{script}"
        );
    }

    /// The wrapper's trailing `exit` now runs in a child `sh`/`&` invocation,
    /// so it no longer ends the pane's interactive shell — the launcher line
    /// must carry the exit itself, or `TerminalSession::is_exited()` never
    /// fires and the pane returns to its PS1 prompt. Dropping the exit suffix
    /// makes this test fail while `posix_wrapper_ends_with_exit` passes,
    /// covering the gap.
    #[test]
    fn install_launch_line_exits_the_pane_shell_after_the_script_returns() {
        let posix = build_terminal_install_launch_line(
            &PathBuf::from("/tmp/vimcode-install-test.sh"),
            false,
        );
        assert_eq!(
            posix, "sh '/tmp/vimcode-install-test.sh'; exit\n",
            "POSIX launcher must run the script and then exit the pane's \
             own interactive shell"
        );
        let ps = build_terminal_install_launch_line(
            &PathBuf::from("C:\\Temp\\vimcode-install-test.ps1"),
            true,
        );
        assert_eq!(
            ps, "& \"C:\\Temp\\vimcode-install-test.ps1\"; Exit\n",
            "PowerShell launcher must run the script and then exit the \
             pane's own shell"
        );
    }

    /// The command appears verbatim at the start of both wrapper flavours.
    #[test]
    fn wrapper_contains_command() {
        let cmd = "cargo install my-tool";
        let posix = build_terminal_install_wrapper(cmd, false, "test:contains-cmd-sh");
        let ps = build_terminal_install_wrapper(cmd, true, "test:contains-cmd-ps");
        assert!(
            posix.starts_with(cmd),
            "POSIX wrapper must start with the command"
        );
        assert!(
            ps.starts_with(cmd),
            "PowerShell wrapper must start with the command"
        );
    }

    /// The line actually typed into the PTY for an extension install
    /// must stay under the tty canonical-mode cap regardless of how long the
    /// command being installed is — reproducing the real rust/cpp DAP
    /// install shape (`rustup component add rust-analyzer ; <codelldb
    /// install command>`, which is itself well over 1024 bytes on macOS) and
    /// a synthetic command several times longer still, for both shell
    /// flavours and several `install_key` lengths. Against unfixed
    /// `develop` — which typed `build_terminal_install_wrapper`'s full
    /// output (starting with `command` verbatim) directly into the PTY —
    /// this same assertion fails for the long commands below; the fix
    /// routes the command through a temp script file instead and types only
    /// a short `sh '<path>'` / `& '<path>'` launcher line, whose length
    /// never depends on `command` at all.
    #[test]
    fn install_launch_line_stays_under_tty_canon_cap_for_every_command_length() {
        let codelldb_macos_like = "curl -fSL 'https://github.com/vadimcn/codelldb/releases/latest/download/codelldb-darwin-arm64.vsix' -o /tmp/vimcode-codelldb.vsix && unzip -o /tmp/vimcode-codelldb.vsix 'extension/adapter/codelldb' 'extension/adapter/scripts/*' 'extension/lldb/bin/*' 'extension/lldb/lib/liblldb.dylib' 'extension/lldb/lib/libpython312.dylib' 'extension/lldb/lib/python3.12/*' 'extension/lldb/lib/lldb-python/*' -d /tmp/vimcode-codelldb && mkdir -p \"$HOME/.local/bin\" \"$HOME/.local/lldb/bin\" \"$HOME/.local/lldb/lib\" \"$HOME/.local/bin/scripts\" && cp /tmp/vimcode-codelldb/extension/adapter/codelldb \"$HOME/.local/bin/codelldb\" && cp -r /tmp/vimcode-codelldb/extension/adapter/scripts/. \"$HOME/.local/bin/scripts/\" && cp -r /tmp/vimcode-codelldb/extension/lldb/bin/. \"$HOME/.local/lldb/bin/\" && cp /tmp/vimcode-codelldb/extension/lldb/lib/liblldb.dylib \"$HOME/.local/lldb/lib/liblldb.dylib\" && cp /tmp/vimcode-codelldb/extension/lldb/lib/libpython312.dylib \"$HOME/.local/lldb/lib/libpython312.dylib\" && cp -r /tmp/vimcode-codelldb/extension/lldb/lib/python3.12 \"$HOME/.local/lldb/lib/\" && cp -r /tmp/vimcode-codelldb/extension/lldb/lib/lldb-python/lldb \"$HOME/.local/lldb/lib/python3.12/\" && chmod +x \"$HOME/.local/bin/codelldb\" \"$HOME/.local/lldb/bin/\"*";
        let rust_combined = format!("rustup component add rust-analyzer ; {codelldb_macos_like}");
        assert!(
            rust_combined.len() > MACOS_MAX_CANON,
            "test fixture should reproduce a command longer than the macOS \
             canon cap, otherwise it isn't exercising the bug: {} bytes",
            rust_combined.len()
        );
        let synthetic_huge = "x".repeat(10_000);

        for (label, command) in [
            (
                "rust+cpp codelldb install (real shape)",
                rust_combined.as_str(),
            ),
            ("synthetic 10k-byte command", synthetic_huge.as_str()),
        ] {
            for is_powershell in [false, true] {
                for install_key in ["dap:codelldb", "ext:some-quite-long-extension-name:lsp"] {
                    let _wrapped =
                        build_terminal_install_wrapper(command, is_powershell, install_key);
                    let script_path = install_script_path(install_key, is_powershell);
                    let launch_line =
                        build_terminal_install_launch_line(&script_path, is_powershell);
                    assert!(
                        launch_line.len() < MACOS_MAX_CANON,
                        "{label} (is_powershell={is_powershell}, key={install_key}): \
                         PTY-typed launch line is {} bytes, must stay under the \
                         {MACOS_MAX_CANON}-byte macOS tty canon cap; got:\n{launch_line}",
                        launch_line.len()
                    );
                }
            }
        }
    }

    /// Unlike the install wrapper, the ACP auth-login wrapper
    /// must end with `exit $?` / `Exit $LASTEXITCODE` *immediately* after
    /// the command — no scratch-file write, no "press Enter" pause — so
    /// the outer shell's own exit status is the login command's exit
    /// status directly.
    #[test]
    fn acp_auth_wrapper_posix_ends_with_bare_exit_of_command_status() {
        let script = build_acp_auth_wrapper("sh login.sh", &[], false);
        assert_eq!(
            script, "sh login.sh\nexit $?\n",
            "POSIX ACP auth wrapper must be exactly the command followed by \
             `exit $?`, nothing else; got:\n{script}"
        );
    }

    #[test]
    fn acp_auth_wrapper_powershell_ends_with_bare_exit_of_last_exit_code() {
        let script = build_acp_auth_wrapper("sh login.sh", &[], true);
        assert_eq!(
            script, "sh login.sh\nExit $LASTEXITCODE\n",
            "PowerShell ACP auth wrapper must be exactly the command \
             followed by `Exit $LASTEXITCODE`, nothing else; got:\n{script}"
        );
    }

    /// A registry profile's `env` must reach the terminal-auth
    /// login pane, not just the NDJSON transport's `spawn_with_env` — the
    /// wrapper injects it as `export KEY=VALUE` ahead of the command since
    /// the whole thing is typed into an interactive POSIX shell.
    #[test]
    fn acp_auth_wrapper_posix_exports_env_before_command() {
        let env = vec![("FOO".to_string(), "bar".to_string())];
        let script = build_acp_auth_wrapper("sh login.sh", &env, false);
        assert_eq!(
            script, "export FOO=\"bar\"\nsh login.sh\nexit $?\n",
            "POSIX ACP auth wrapper must export env vars ahead of the \
             command; got:\n{script}"
        );
    }

    /// Same as above, PowerShell flavour (`$env:KEY = "VALUE"`).
    #[test]
    fn acp_auth_wrapper_powershell_sets_env_before_command() {
        let env = vec![("FOO".to_string(), "bar".to_string())];
        let script = build_acp_auth_wrapper("sh login.sh", &env, true);
        assert_eq!(
            script, "$env:FOO = \"bar\"\nsh login.sh\nExit $LASTEXITCODE\n",
            "PowerShell ACP auth wrapper must set env vars ahead of the \
             command; got:\n{script}"
        );
    }

    /// The POSIX wrapper must write the command's `$?` to the scratch
    /// file `finalize_install_from_terminal` reads back via
    /// `read_install_exit_code`, using the exact path `install_exit_code_path`
    /// computes for the same key — otherwise the writer and reader would silently
    /// disagree on where the handoff lives.
    #[test]
    fn posix_wrapper_writes_exit_code_to_expected_path() {
        let key = "test:posix-writes-exit-code";
        let script = build_terminal_install_wrapper("false", false, key);
        let expected_path = install_exit_code_path(key);
        assert!(
            script.contains(&format!(
                "__exit_code=$?\necho \"$__exit_code\" > \"{}\"",
                expected_path.display()
            )),
            "POSIX wrapper must record $? to the install_exit_code_path for its key; got:\n{script}"
        );
    }

    /// Same handoff, PowerShell flavour — `$LASTEXITCODE` written via
    /// `Set-Content` to the same path `install_exit_code_path` computes.
    #[test]
    fn powershell_wrapper_writes_exit_code_to_expected_path() {
        let key = "test:ps-writes-exit-code";
        let script = build_terminal_install_wrapper("exit 1", true, key);
        let expected_path = install_exit_code_path(key);
        assert!(
            script.contains(&format!(
                "Set-Content -Path '{}' -Value $__ec",
                expected_path.display()
            )),
            "PowerShell wrapper must record $LASTEXITCODE to the install_exit_code_path for its key; got:\n{script}"
        );
    }

    /// `install_key` values contain `:` (e.g. `"ext:bicep:lsp"`), which is
    /// illegal in Windows filenames — confirm the sanitized path never contains
    /// it, and that two different keys never collide on the same file.
    #[test]
    fn install_exit_code_path_sanitizes_key_and_avoids_collisions() {
        let lsp_path = install_exit_code_path("ext:bicep:lsp");
        let dap_path = install_exit_code_path("dap:bicep");
        // Only the file name is derived from the key; the temp-dir prefix is
        // the OS's own (`C:\...` on Windows, which legitimately has a `:`).
        let file_name = lsp_path.file_name().unwrap().to_string_lossy();
        assert!(!file_name.contains(':'), "{file_name}");
        assert_ne!(lsp_path, dap_path);
    }

    /// A wrapper-recorded non-zero exit code must round-trip through
    /// `read_install_exit_code`, and reading must consume (delete) the scratch
    /// file so a stale code cannot leak into a later install reusing the same key.
    #[test]
    fn read_install_exit_code_round_trips_and_consumes_file() {
        let key = "test:round-trip-nonzero";
        let path = install_exit_code_path(key);
        std::fs::write(&path, "1").unwrap();
        assert_eq!(read_install_exit_code(key), Some(1));
        assert!(
            !path.exists(),
            "reading the exit code must delete the scratch file"
        );
        // A second read with nothing written finds nothing — never a stale hit.
        assert_eq!(read_install_exit_code(key), None);
    }

    /// A key that was never written (e.g. the pane was closed before the wrapper's
    /// exit-code line ran) must read back `None`, not `Some(0)` — callers rely on
    /// `None` meaning "unknown" so they fall through to the binary-lookup path
    /// instead of claiming success or failure they can't actually back up.
    #[test]
    fn read_install_exit_code_is_none_when_never_written() {
        let key = "test:never-written-exit-code";
        assert_eq!(read_install_exit_code(key), None);
    }

    /// `install_exit_code_ready` is `poll_terminal`'s eager-finalize
    /// gate — it must be false before the wrapper has written anything, and
    /// true once the scratch file exists, without consuming it (unlike
    /// `read_install_exit_code`, a second `_ready` check right after must
    /// still see it).
    #[test]
    fn install_exit_code_ready_reflects_scratch_file_existence_without_consuming() {
        let key = "test:ready-reflects-existence";
        let path = install_exit_code_path(key);
        let _ = std::fs::remove_file(&path);

        assert!(
            !install_exit_code_ready(key),
            "must be false before the wrapper has written anything"
        );

        std::fs::write(&path, "0").unwrap();
        assert!(
            install_exit_code_ready(key),
            "must be true once the scratch file exists"
        );
        assert!(
            install_exit_code_ready(key),
            "checking readiness must not consume the file, unlike read_install_exit_code"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// A leftover scratch file from an
    /// earlier attempt under the same `install_key` (e.g. the pane was closed
    /// in the narrow window after the wrapper wrote it but before the shell
    /// exited, or the app crashed) must not survive into a new attempt —
    /// `terminal_run_command` calls `invalidate_install_exit_code` right
    /// before injecting the new wrapper, and this confirms it actually clears
    /// both `install_exit_code_ready` and a subsequent `read_install_exit_code`.
    #[test]
    fn invalidate_install_exit_code_clears_stale_leftover_file() {
        let key = "test:invalidate-clears-stale-leftover";
        let path = install_exit_code_path(key);
        // Simulate a leftover from an earlier, never-finalized attempt.
        std::fs::write(&path, "1").unwrap();
        assert!(install_exit_code_ready(key), "setup: file must exist");

        invalidate_install_exit_code(key);

        assert!(
            !install_exit_code_ready(key),
            "a stale leftover must not be observed as ready after invalidation"
        );
        assert_eq!(
            read_install_exit_code(key),
            None,
            "a stale leftover must not be readable as a real exit code after invalidation"
        );
    }

    /// Calling `invalidate_install_exit_code` when no file exists yet (the
    /// common case — most installs are the extension's first attempt) must be
    /// a harmless no-op, not a panic.
    #[test]
    fn invalidate_install_exit_code_is_noop_when_nothing_to_invalidate() {
        let key = "test:invalidate-noop-when-absent";
        let path = install_exit_code_path(key);
        let _ = std::fs::remove_file(&path);

        invalidate_install_exit_code(key); // must not panic

        assert!(!install_exit_code_ready(key));
    }

    // -----------------------------------------------------------------------
    // One shared tool lookup — install-time check, finalize, and server
    // launch all agree on where a tool lives.
    // -----------------------------------------------------------------------
    //
    // Before this fix, `binary_on_path` (install-time checks + finalize) only
    // walked `PATH`, while `lsp_manager::resolve_command` (server launch) also
    // probed `~/.local/bin` and friends. A binary a desktop-launched vimcode
    // installed into `~/.local/bin` would resolve for server launch but read
    // as "not found on PATH" for the install check that decides whether to
    // register it — so a *successful* install never got its server started.
    // `binary_on_path` now delegates straight to `resolve_command`, so driving
    // it (and `finalize_install_from_terminal`, which calls it) with a fake
    // `$HOME/.local/bin` binary and a `PATH` that deliberately excludes it
    // proves the two are the same lookup now.
    use super::{binary_on_path, Engine, InstallContext};
    use crate::core::extensions::{ExtensionManifest, LspConfig};

    /// Create a fake `$HOME/.local/bin/<binary_name>` executable and return
    /// `(home_dir, binary_path)`. Caller is responsible for cleanup.
    ///
    /// On Unix it is a `#!/bin/sh` script that prints and exits. Windows
    /// cannot spawn a shebang script, so there it is a copy of the system's
    /// `hostname.exe` (also prints and exits) named `<binary_name>.exe`, which
    /// `resolve_command`'s `.exe` probe finds the same way it finds a real
    /// Windows language server.
    fn fake_home_with_local_bin_binary(tag: &str, binary_name: &str) -> (PathBuf, PathBuf) {
        let home = std::env::temp_dir().join(format!(
            "vimcode_test_home_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let local_bin = home.join(".local").join("bin");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&local_bin).unwrap();
        #[cfg(windows)]
        let binary_path = {
            let path = local_bin.join(format!("{binary_name}.exe"));
            let system_root =
                std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            let hostname = PathBuf::from(system_root)
                .join("System32")
                .join("hostname.exe");
            std::fs::copy(&hostname, &path).unwrap();
            path
        };
        #[cfg(not(windows))]
        let binary_path = local_bin.join(binary_name);
        #[cfg(not(windows))]
        std::fs::write(&binary_path, "#!/bin/sh\necho fake\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (home, binary_path)
    }

    /// A binary present only in a fake `~/.local/bin` (not on `PATH`) must be
    /// found by the shared install-time check (`binary_on_path`).
    #[test]
    fn binary_on_path_finds_binary_in_local_bin_when_not_on_path() {
        let binary_name = "vimcode-test-fake-lsp-1344-check";
        let (home, _binary_path) = fake_home_with_local_bin_binary("check", binary_name);

        // Thread-local home override (not process-global `set_var`) to avoid
        // cross-test corruption. No `PATH` guard is needed: every binary name
        // is a `vimcode-test-…` literal that cannot exist on a real `PATH`, so
        // the fake `~/.local/bin` probe is the only way any can resolve.
        let _home_guard = crate::core::paths::set_test_home(&home);

        assert!(
            binary_on_path(binary_name),
            "binary_on_path should find {binary_name} via ~/.local/bin even though PATH excludes it"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// A fake `~/.local/bin` binary driven through `finalize_install_from_terminal`
    /// end-to-end must register and start an LSP server for the extension's
    /// language, not report "not found on PATH".
    #[test]
    fn finalize_install_from_terminal_registers_server_for_binary_in_local_bin() {
        let binary_name = "vimcode-test-fake-lsp-1344-finalize";
        let (home, _binary_path) = fake_home_with_local_bin_binary("finalize", binary_name);

        // Thread-local home override (not process-global `set_var`) to avoid
        // cross-test corruption. No `PATH` guard is needed: every binary name
        // is a `vimcode-test-…` literal that cannot exist on a real `PATH`, so
        // the fake `~/.local/bin` probe is the only way any can resolve.
        let _home_guard = crate::core::paths::set_test_home(&home);

        let mut engine = Engine::new();
        let ext_name = "vimcode-test-ext-1344".to_string();
        let language_id = "vimcode-test-lang-1344".to_string();
        engine.ext_registry = Some(vec![ExtensionManifest {
            name: ext_name.clone(),
            display_name: ext_name.clone(),
            language_ids: vec![language_id.clone()],
            lsp: LspConfig {
                binary: binary_name.to_string(),
                ..Default::default()
            },
            ..Default::default()
        }]);
        // Mirrors what `ext_install_from_registry` does before ever launching
        // the install terminal — without this, `ensure_lsp_manager` wouldn't
        // treat the extension as installed and would skip it entirely.
        engine
            .extension_state
            .mark_installed_version(&ext_name, "0.0.1");

        let ctx = InstallContext {
            ext_name: ext_name.clone(),
            install_key: "test:finalize-local-bin".to_string(),
        };
        engine.finalize_install_from_terminal(&ctx);

        assert!(
            engine.message.contains("installed and started"),
            "finalize should report the server as installed and started, not \
             'not found'; got: {}",
            engine.message
        );
        let mgr = engine
            .lsp_manager
            .as_ref()
            .expect("finalize should have initialized the LSP manager");
        assert!(
            mgr.server_id_for_language(&language_id).is_some(),
            "finalize should have registered and started a server for the \
             extension's language"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// A non-zero recorded exit code must be reported as an install failure,
    /// even if the binary is findable, and must not claim "not found on PATH".
    #[test]
    fn finalize_install_from_terminal_reports_failure_for_nonzero_exit_code() {
        // Deliberately give the binary a `~/.local/bin` home so it WOULD
        // resolve if finalize fell through to the binary-lookup path — this
        // proves failure reporting takes priority over a coincidentally
        // resolvable binary, not merely that lookup was skipped because the
        // binary happened to be absent.
        let binary_name = "vimcode-test-fake-lsp-1344-failure";
        let (home, _binary_path) = fake_home_with_local_bin_binary("failure", binary_name);

        // Thread-local home override (not process-global `set_var`) to avoid
        // cross-test corruption. No `PATH` guard is needed: every binary name
        // is a `vimcode-test-…` literal that cannot exist on a real `PATH`, so
        // the fake `~/.local/bin` probe is the only way any can resolve.
        let _home_guard = crate::core::paths::set_test_home(&home);

        let mut engine = Engine::new();
        let ext_name = "vimcode-test-ext-1344-failure".to_string();
        engine.ext_registry = Some(vec![ExtensionManifest {
            name: ext_name.clone(),
            display_name: ext_name.clone(),
            language_ids: vec!["vimcode-test-lang-1344-failure".to_string()],
            lsp: LspConfig {
                binary: binary_name.to_string(),
                ..Default::default()
            },
            ..Default::default()
        }]);
        engine
            .extension_state
            .mark_installed_version(&ext_name, "0.0.1");

        let install_key = "test:finalize-nonzero-exit".to_string();
        // Simulate the wrapper script having recorded a failed install.
        std::fs::write(install_exit_code_path(&install_key), "3").unwrap();

        let ctx = InstallContext {
            ext_name: ext_name.clone(),
            install_key,
        };
        engine.finalize_install_from_terminal(&ctx);

        assert!(
            engine.message.contains("failed") && engine.message.contains("exit 3"),
            "finalize should report the recorded non-zero exit code as a \
             failure; got: {}",
            engine.message
        );
        assert!(
            !engine.message.to_lowercase().contains("not found"),
            "a failed install must not be reported as 'not found on PATH' — \
             that points at the wrong problem; got: {}",
            engine.message
        );
        assert!(
            engine.lsp_manager.is_none(),
            "a failed install must not register/start a server; lsp_manager \
             should still be uninitialized"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    /// A manifest with both an LSP server and a DAP adapter must not have a
    /// successful LSP install message erased by a DAP binary that isn't
    /// resolvable. This test covers the exact `Engine::message` value
    /// `finalize_install_from_terminal` produces at the unit level.
    #[test]
    fn finalize_install_from_terminal_keeps_lsp_success_alongside_dap_not_found() {
        // LSP binary resolvable via the fake `~/.local/bin`; DAP binary never
        // placed anywhere, so it stays unresolvable.
        let lsp_binary_name = "vimcode-test-fake-lsp-1344-combined-unit";
        let (home, _binary_path) =
            fake_home_with_local_bin_binary("combined-unit", lsp_binary_name);

        // Thread-local home override (not process-global `set_var`) to avoid
        // cross-test corruption. No `PATH` guard is needed: every binary name
        // is a `vimcode-test-…` literal that cannot exist on a real `PATH`, so
        // the fake `~/.local/bin` probe is the only way any can resolve.
        let _home_guard = crate::core::paths::set_test_home(&home);

        let mut engine = Engine::new();
        let ext_name = "vimcode-test-ext-1344-combined-unit".to_string();
        let language_id = "vimcode-test-lang-1344-combined-unit".to_string();
        engine.ext_registry = Some(vec![ExtensionManifest {
            name: ext_name.clone(),
            display_name: ext_name.clone(),
            language_ids: vec![language_id],
            lsp: LspConfig {
                binary: lsp_binary_name.to_string(),
                ..Default::default()
            },
            dap: crate::core::extensions::DapConfig {
                adapter: "vimcode-test-dap-adapter-1344-combined-unit".to_string(),
                binary: "vimcode-test-nonexistent-dap-binary-1344-combined-unit".to_string(),
                ..Default::default()
            },
            ..Default::default()
        }]);
        engine
            .extension_state
            .mark_installed_version(&ext_name, "0.0.1");

        let ctx = InstallContext {
            ext_name: ext_name.clone(),
            install_key: "test:finalize-combined-unit".to_string(),
        };
        engine.finalize_install_from_terminal(&ctx);

        assert!(
            engine.message.contains("installed and started"),
            "the LSP success outcome must be present in the combined \
             message, not overwritten by the DAP outcome; got: {}",
            engine.message
        );
        assert!(
            engine.message.contains("was not found"),
            "the DAP not-found outcome must also be present in the combined \
             message; got: {}",
            engine.message
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    // ── ACP `terminal/create` helpers ────────────────────────────────────

    #[test]
    fn acp_terminal_command_display_joins_args_with_spaces_and_bare_for_no_args() {
        assert_eq!(acp_terminal_command_display("echo", &[]), "echo");
        assert_eq!(
            acp_terminal_command_display("echo", &["hello".to_string(), "world".to_string()]),
            "echo hello world"
        );
    }

    /// With no override (every real agent command — see the field's doc
    /// on `Engine::acp_terminal_shell_override`), the hidden ACP terminal
    /// must spawn the exact same shell as every other terminal use in
    /// this module, so an agent-run `cargo test`/`npm test` sees the
    /// user's own `PATH`/aliases/rc files.
    #[test]
    fn acp_terminal_shell_falls_back_to_default_shell_with_no_override() {
        assert_eq!(acp_terminal_shell(None), default_shell());
    }

    /// With an override set (driver tests, via `Engine::new_for_test`),
    /// the hidden ACP terminal's shell must be exactly the override —
    /// never `default_shell()`/`$SHELL` — so a customized interactive
    /// login shell (zsh theme, fish greeting, …) on the machine running
    /// the test can never leak its own prompt into the marker-delimited
    /// output `extract_acp_terminal_output` parses.
    #[test]
    fn acp_terminal_shell_honours_an_override_when_set() {
        assert_eq!(acp_terminal_shell(Some("sh")), "sh");
    }

    #[test]
    fn build_acp_terminal_wrapper_shell_quotes_command_and_args_and_env() {
        let script = build_acp_terminal_wrapper(
            "echo",
            &["hello world".to_string()],
            &[("FOO".to_string(), "bar".to_string())],
            false,
            "__begin__",
            "__end__:",
        );
        assert!(
            script.contains("export FOO='bar'\n"),
            "env must be exported before the command, value shell-quoted; \
             got:\n{script}"
        );
        assert!(
            script.contains("printf '%s\\n' '__begin__'\n"),
            "the begin marker must be printed via printf, not typed bare; \
             got:\n{script}"
        );
        assert!(
            script.contains("'echo' 'hello world'"),
            "command and args must both be shell-quoted; got:\n{script}"
        );
        assert!(
            script.contains("printf '%s\\n' \"__end__:$__ec\"\n"),
            "the end marker must be printed with the command's exit code \
             appended; got:\n{script}"
        );
    }

    #[test]
    fn build_acp_terminal_wrapper_powershell_flavour_uses_write_host_and_lastexitcode() {
        let script = build_acp_terminal_wrapper(
            "echo",
            &["hi".to_string()],
            &[],
            true,
            "__begin__",
            "__end__:",
        );
        assert!(script.contains("Write-Host '__begin__'\n"));
        assert!(script.contains("$__ec = $LASTEXITCODE"));
        assert!(script.contains("Write-Host \"__end__:$__ec\"\n"));
    }

    // ── `vimcode.terminal.open` wrapper ───────────────────────────

    /// The defining difference from [`build_acp_terminal_wrapper`]: the
    /// command, exit-code capture and end marker must all land on one
    /// `\n`-terminated line (joined with `;`), not three separate lines —
    /// see [`build_ext_terminal_wrapper`]'s doc for why a stdin-reading
    /// command would otherwise consume the trailing lines as its own
    /// input.
    #[test]
    fn build_ext_terminal_wrapper_posix_joins_command_and_epilogue_on_one_line() {
        let script = build_ext_terminal_wrapper(
            "cat",
            &[],
            &[("FOO".to_string(), "bar".to_string())],
            false,
            "__begin__",
            "__end__:",
        );
        assert!(
            script.contains("export FOO='bar'\n"),
            "env must still be exported on its own preceding line; got:\n{script}"
        );
        assert!(
            script.contains("printf '%s\\n' '__begin__'\n"),
            "the begin marker must still be printed on its own preceding \
             line (nothing queued yet for the command to steal); got:\n{script}"
        );
        assert!(
            script.contains("'cat'; __ec=$?; printf '%s\\n' \"__end__:$__ec\"\n"),
            "the command, exit-code capture and end marker must all be on \
             one `;`-joined line; got:\n{script}"
        );
        assert_eq!(
            script.matches('\n').count(),
            3,
            "exactly 3 lines total (env export, begin marker, the joined \
             command+epilogue line) — any more means the epilogue split \
             back onto its own line; got:\n{script}"
        );
    }

    #[test]
    fn build_ext_terminal_wrapper_powershell_joins_command_and_epilogue_on_one_line() {
        let script = build_ext_terminal_wrapper(
            "echo",
            &["hi".to_string()],
            &[],
            true,
            "__begin__",
            "__end__:",
        );
        assert!(script.contains("Write-Host '__begin__'\n"));
        assert!(script.contains(
            "\"echo\" \"hi\"; $__ec = $LASTEXITCODE; if ($null -eq $__ec) { $__ec = 0 }; \
             Write-Host \"__end__:$__ec\"\n"
        ));
        assert_eq!(
            script.matches('\n').count(),
            2,
            "exactly 2 lines total (begin marker, the joined \
             command+epilogue line); got:\n{script}"
        );
    }

    // ── ACP `terminal/create` env injection hardening ────────────────────

    #[test]
    fn build_acp_terminal_wrapper_shell_quotes_env_values_posix() {
        // A bare `"` breakout: the pre-fix template spliced the value
        // straight into `export FOO="{v}"` — an unescaped `"` in the value
        // closes that string early, turning `; rm -rf /tmp/pwned #` into a
        // second, executed shell statement (the trailing `#` comments out
        // the leftover closing quote). This is a regression test for that
        // exact exploit, not just a "does it contain quotes" check.
        let script = build_acp_terminal_wrapper(
            "echo",
            &[],
            &[("FOO".to_string(), "bar\"; rm -rf /tmp/pwned #".to_string())],
            false,
            "__begin__",
            "__end__:",
        );
        assert!(
            !script
                .lines()
                .any(|l| l.trim_start().starts_with("rm -rf /tmp/pwned")),
            "the malicious suffix must never appear as its own shell \
             statement/line; got:\n{script}"
        );
        assert!(
            script.contains("export FOO='bar\"; rm -rf /tmp/pwned #'\n"),
            "the value must be shell-quoted the same way command/args are \
             (single-quoted, so the embedded `\"` and `;` stay part of the \
             string rather than starting a new shell statement); \
             got:\n{script}"
        );
    }

    #[test]
    fn build_acp_terminal_wrapper_drops_env_entries_with_unsafe_names_posix() {
        let script = build_acp_terminal_wrapper(
            "echo",
            &[],
            &[
                ("A; rm -rf /tmp/pwned #".to_string(), "x".to_string()),
                ("SAFE_NAME".to_string(), "y".to_string()),
            ],
            false,
            "__begin__",
            "__end__:",
        );
        assert!(
            !script.contains("A; rm -rf /tmp/pwned #"),
            "a malicious `env` *name* must not be spliced in unescaped \
             (a name can't be shell-quoted like a value can) — the whole \
             entry must be dropped; got:\n{script}"
        );
        assert!(
            script.contains("export SAFE_NAME='y'\n"),
            "a well-formed env entry alongside a malicious one must still \
             be exported; got:\n{script}"
        );
    }

    #[test]
    fn build_acp_terminal_wrapper_shell_quotes_env_values_and_drops_unsafe_names_powershell() {
        let script = build_acp_terminal_wrapper(
            "echo",
            &[],
            &[
                (
                    "FOO".to_string(),
                    "bar\"; Remove-Item -Recurse C:\\pwned #".to_string(),
                ),
                (
                    "A; Remove-Item -Recurse C:\\pwned #".to_string(),
                    "x".to_string(),
                ),
            ],
            true,
            "__begin__",
            "__end__:",
        );
        assert!(
            script.contains("$env:FOO = \"bar`\"; Remove-Item -Recurse C:\\pwned #\"\n"),
            "the value's embedded double-quote must be backtick-escaped so \
             it stays part of the string, not close the quoting early; \
             got:\n{script}"
        );
        assert!(
            !script.contains("A; Remove-Item -Recurse C:\\pwned #"),
            "a malicious `env` *name* must be dropped entirely, not \
             spliced in unescaped; got:\n{script}"
        );
    }

    #[test]
    fn extract_acp_terminal_output_accepts_markers_after_a_shell_prompt() {
        let full_text = "printf '%s\\n' '__begin__'\n'/usr/bin/cat'; __ec=$?; printf '%s\\n' \"__end__:$__ec\"\n$ __begin__\n$ hello\n__end__:0\n$";
        let (output, exit_code) = extract_acp_terminal_output(full_text, "__begin__", "__end__:");
        assert_eq!(output, "$ hello");
        assert_eq!(exit_code, Some(0));
    }

    #[test]
    fn extract_acp_terminal_output_ignores_the_echoed_command_text() {
        let full_text = "printf '%s\\n' '__begin__'\nprintf '%s\\n' \"__end__:$__ec\"\n";
        let (output, exit_code) = extract_acp_terminal_output(full_text, "__begin__", "__end__:");
        assert_eq!(output, "");
        assert_eq!(exit_code, None);
    }

    #[test]
    fn extract_acp_terminal_output_returns_none_before_the_begin_marker_appears() {
        let full_text = "some unrelated prompt text\n";
        let (output, exit_code) = extract_acp_terminal_output(full_text, "__begin__", "__end__:");
        assert_eq!(output, "");
        assert_eq!(exit_code, None);
    }

    #[test]
    fn extract_acp_terminal_output_is_running_when_only_the_begin_marker_has_appeared() {
        // The echoed *typed* command line (containing the marker text
        // wrapped in shell syntax) must not be mistaken for the marker
        // line itself — only the exact standalone line counts.
        let full_text = "printf '%s\\n' '__begin__'\n__begin__\nhello\nworld\n";
        let (output, exit_code) = extract_acp_terminal_output(full_text, "__begin__", "__end__:");
        assert_eq!(output, "hello\nworld\n");
        assert_eq!(exit_code, None, "no end marker yet -> still running");
    }

    #[test]
    fn extract_acp_terminal_output_stops_at_the_end_marker_and_parses_its_exit_code() {
        let full_text = "printf '%s\\n' '__begin__'\n__begin__\nhello\n__end__:0\n$ ";
        let (output, exit_code) = extract_acp_terminal_output(full_text, "__begin__", "__end__:");
        assert_eq!(output, "hello");
        assert_eq!(
            exit_code,
            Some(0),
            "the trailing shell prompt after the end marker must be excluded"
        );
    }

    #[test]
    fn extract_acp_terminal_output_parses_a_nonzero_exit_code() {
        let full_text = "__begin__\noutput\n__end__:7\n";
        let (_, exit_code) = extract_acp_terminal_output(full_text, "__begin__", "__end__:");
        assert_eq!(exit_code, Some(7));
    }

    #[test]
    fn truncate_terminal_output_is_a_no_op_without_a_limit_or_under_it() {
        assert_eq!(
            truncate_terminal_output("hello", None),
            ("hello".to_string(), false)
        );
        assert_eq!(
            truncate_terminal_output("hello", Some(10)),
            ("hello".to_string(), false)
        );
    }

    #[test]
    fn truncate_terminal_output_keeps_the_tail_and_reports_truncated() {
        let (out, truncated) = truncate_terminal_output("0123456789", Some(4));
        assert_eq!(out, "6789");
        assert!(truncated);
    }

    #[test]
    fn truncate_terminal_output_never_splits_a_multibyte_char_boundary() {
        // "héllo" is 6 bytes (é is 2 bytes) — a byte-4 cut lands mid-é;
        // the function must round up to the next char boundary instead of
        // panicking.
        let (out, truncated) = truncate_terminal_output("héllo", Some(4));
        assert!(out.is_char_boundary(0));
        assert!(truncated);
        // Whatever it kept must itself be valid UTF-8 (would already have
        // panicked in the `&output[start..]` slice above otherwise), and
        // must be a genuine suffix of the source string.
        assert!("héllo".ends_with(&out));
    }
}

#[cfg(test)]
mod terminal_focus_resolves_explorer_edit_tests {
    use crate::core::Engine;

    /// Giving the terminal focus through `toggle_terminal` must resolve a
    /// still-open explorer inline edit first, exactly as switching sidebar
    /// panels does (`clear_sidebar_focus`) — otherwise the box is left open
    /// and unreachable once keyboard focus has moved to the terminal.
    #[test]
    fn toggle_terminal_resolves_pending_explorer_edit() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2352_terminal_toggle_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.explorer_new_entry_pending = Some((dir.clone(), false));
        engine.explorer_rebuild_rows();
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.is_placeholder)
            .expect("the pending New File must have inserted a placeholder row");
        engine.explorer_tree.borrow_mut().start_editing(
            vec![idx as u16],
            "fromterminal2352".to_string(),
            "fromterminal2352".len(),
            None,
            None,
        );

        engine.toggle_terminal();

        assert!(
            engine.explorer_new_entry_pending.is_none(),
            "toggling the terminal must resolve the open New File box"
        );
        assert!(
            !engine.explorer_tree.borrow().is_editing(),
            "the tree host's own edit session must also be closed"
        );
        assert!(
            dir.join("fromterminal2352").is_file(),
            "the typed name must have been committed to disk, exactly as a \
             valid Enter would"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real mouse click into an existing terminal pane
    /// (`handle_terminal_pane_press`) grants the terminal focus the same
    /// way `toggle_terminal` does, and must resolve a still-open explorer
    /// inline edit the same way.
    #[test]
    fn terminal_pane_press_resolves_pending_explorer_edit() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2352_terminal_press_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("rnold2352term");
        std::fs::write(&old, "RN_OLD_2352_TERM").unwrap();

        let mut engine = Engine::new_for_test();
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.explorer_rename_target = Some(old.clone());
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == old)
            .expect("the renamed-from file must have its own row");
        engine.explorer_tree.borrow_mut().start_editing(
            vec![idx as u16],
            "renamedfromterminal2352".to_string(),
            "renamedfromterminal2352".len(),
            None,
            None,
        );

        engine.handle_terminal_pane_press(
            0,
            0,
            quadraui::MouseButton::Left,
            quadraui::Modifiers::default(),
        );

        assert!(
            engine.explorer_rename_target.is_none(),
            "clicking into the terminal pane must resolve the open rename"
        );
        assert!(
            dir.join("renamedfromterminal2352").is_file(),
            "the typed replacement name must have been committed to disk"
        );
        assert!(
            !old.exists(),
            "the old name must no longer exist after the committed rename"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
