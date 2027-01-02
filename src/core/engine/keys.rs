use super::*;

impl Engine {
    // =======================================================================
    // Key handling
    // =======================================================================

    /// Decide whether `curswant` (the Normal-mode vertical-motion
    /// desired column tracked in `self.curswant`) survives this keystroke.
    ///
    /// Must run before `self.pending_key` / `self.pending_operator` /
    /// `self.pending_find_operator` / `self.pending_text_object` are consumed
    /// by dispatch, since the classification reads them as they stood when
    /// this keystroke arrived.
    ///
    /// Preserved (left untouched) for:
    ///  - digits accumulating a count — they don't move the cursor at all;
    ///  - `j` / `k` themselves;
    ///  - `<C-d>` / `<C-u>` / `<C-f>` / `<C-b>` / `<C-e>` / `<C-y>` — Vim
    ///    documents these as curswant-preserving alongside `j`/`k`, and
    ///    `scroll_and_move_by`/`page_down`/`page_up` read/reapply `curswant`
    ///    just like a plain vertical motion does.
    ///  - `G` / `H` / `M` / `L` — the other single-key `'startofline'`
    ///    commands.
    ///  - the bare, not-yet-resolved `g` keystroke that *starts* a `g`-
    ///    sequence, and `gg`'s own second keystroke — `gg` is the fifth
    ///    `'startofline'` command. This is safe even though most
    ///    `g`-sequences (`ge`, `g_`, `gJ`, `gv`, …) don't want `curswant`
    ///    preserved at all: the first `g` keystroke is a pure "arm
    ///    `pending_key`" no-op that never moves the cursor, so preserving
    ///    across it changes nothing by itself — and every *other* second
    ///    keystroke besides `g` still falls through to the unconditional
    ///    reset below (`pending_key.is_some()` is true for it, and the
    ///    `gg`-specific escape above only matches `unicode == Some('g')`).
    ///
    /// Reset to `None` for everything else, including `$` (its own handler
    /// sets `Some(CURSWANT_EOL)` immediately afterward, so the reset here
    /// just guarantees a clean slate for keys that don't).
    fn update_curswant_for_key(&mut self, unicode: Option<char>, ctrl: bool) {
        if !matches!(
            self.mode,
            Mode::Normal | Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            self.latch_visual_block_want();
            self.curswant = None;
            return;
        }
        // `gg`'s second keystroke must escape the generic
        // "any pending multi-key sequence resets curswant" rule below —
        // `gg` is one of Vim's documented `'startofline'` commands
        // (alongside `G`/`H`/`M`/`L`/the `<C-d>` family), so with the
        // default `'nostartofline'` it has to honor the *remembered*
        // column exactly like `j`/`k`, not whatever the first `g`
        // keystroke's dispatch already clamped the actual column to.
        // Every other two-key `g`-sequence (`ge`, `g_`, `gJ`, …) still
        // falls through to the reset below, unaffected.
        if self.pending_key == Some('g') && unicode == Some('g') && !ctrl {
            return;
        }
        if self.pending_operator.is_some()
            || self.pending_find_operator.is_some()
            || self.pending_text_object.is_some()
            || self.pending_key.is_some()
        {
            self.latch_visual_block_want();
            self.curswant = None;
            return;
        }
        if let Some(ch) = unicode {
            if ctrl {
                if matches!(ch, 'd' | 'u' | 'f' | 'b' | 'e' | 'y') {
                    return;
                }
            } else if matches!(ch, 'j' | 'k' | 'G' | 'H' | 'M' | 'L' | 'g') {
                // `G`/`H`/`M`/`L` are the other single-key
                // `'startofline'` commands, and `g` here is the bare
                // first keystroke arming `pending_key` for a `g`-sequence
                // (including `gg` itself) — see the doc comment above.
                return;
            } else if ch.is_ascii_digit() && (ch != '0' || self.count.is_some()) {
                return; // count digit in progress; cursor hasn't moved
            }
        }
        self.latch_visual_block_want();
        self.curswant = None;
    }

    /// Copy the current wanted column into `visual_block_want` before
    /// `curswant` is dropped, so a Visual-Block operator keystroke (`y`, `d`,
    /// `I`, …) still knows which column the block's moving edge is on after
    /// `j`/`k` clamped the cursor onto a shorter line.
    ///
    /// `self.curswant` is a **display** column (`:h curswant`), but every
    /// `visual_block_want` reader (`visual_block_cols` and everything built
    /// on it) still works in char columns on the cursor's own line — so this
    /// converts back via `col_for_vcol_unclamped` before latching (unclamped,
    /// so a wanted column past a short line's end survives). `CURSWANT_EOL`
    /// is a sentinel,
    /// not a real column, and passes through unconverted.
    fn latch_visual_block_want(&mut self) {
        if self.mode == Mode::VisualBlock {
            let line = self.view().cursor.line;
            let col = self.view().cursor.col;
            let want = match self.curswant {
                Some(CURSWANT_EOL) => CURSWANT_EOL,
                Some(display_col) => self.col_for_vcol_unclamped(line, display_col),
                None => col,
            };
            self.visual_block_want = Some(want);
        } else {
            self.visual_block_want = None;
        }
    }

    /// Process a key event and return an action the UI should perform.
    pub fn handle_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> EngineAction {
        let shadowed = self.settings.vim_engine == crate::core::settings::VimEngineKind::Shadow
            && self.vim_shadow_before_key(key_name, unicode, ctrl);
        let vscode_shadowed =
            self.vscode_shadow_active() && self.vscode_shadow_before_key(key_name, unicode, ctrl);
        let action = self.handle_key_dispatch(key_name, unicode, ctrl);
        if shadowed {
            self.vim_shadow_after_key();
        }
        if vscode_shadowed {
            self.vscode_shadow_after_key();
        }
        self.refresh_diff_if_pair_changed();
        action
    }

    fn handle_key_dispatch(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> EngineAction {
        // Migrate a still-open undo group onto whichever buffer is active
        // now, if focus moved to a different buffer since the group was
        // opened (window focus, editor-group focus, tab switch, a file
        // opening in the current window — by mouse or by command). Must run
        // before anything below extends the group onto this keystroke's
        // buffer.
        self.reconcile_undo_group_for_focus_change();

        // Decide whether this keystroke should drop the remembered
        // `curswant` (Normal-mode vertical-motion desired column) before any
        // of the pending-state fields it inspects get consumed below.
        self.update_curswant_for_key(unicode, ctrl);

        // Reset the per-keystroke failure flag — set by a Normal-mode
        // command below that couldn't complete, and read once, right after
        // this call returns, by `advance_macro_playback`.
        self.command_failed = false;

        // `:s///c` confirm-loop prompt intercepts all keys while a match is
        // pending an answer — highest priority, same as the other modal-input
        // interceptions below, since none of Normal/Insert/Command-mode dispatch
        // makes sense mid-prompt. A loop whose buffer is no longer active
        // (the user clicked into another window) is aborted first, and the
        // key falls through to normal dispatch for the focused window.
        self.abort_confirm_sub_if_stale();
        if self.confirm_sub.is_some() {
            return self.handle_confirm_sub_key(key_name, unicode, ctrl);
        }

        // Spell suggestion selection intercepts all keys.
        if self.spell_suggestions.is_some() {
            self.handle_spell_suggestion_key(key_name, unicode);
            return EngineAction::None;
        }

        // Expression register (`"=` in Normal mode, `<C-r>=` in Insert mode)
        // intercepts all keys until the terminating `<CR>`/`<Esc>` — it's a
        // mini command-line, entered from (and returning to) whichever mode
        // triggered it, so it can't be handled as part of the mode-specific
        // dispatch below.
        if self.expr_register_pending.is_some() {
            return self.handle_expr_register_key(key_name, unicode);
        }

        // Clear message on any keypress (unless we're in command/search mode
        // or a dialog is open)
        if self.mode != Mode::Command && self.mode != Mode::Search && self.dialog.is_none() {
            self.message.clear();
        }
        // Dismiss LSP hover popup on any keypress
        self.lsp_hover_text = None;
        // Dismiss editor hover popup and dwell on any keypress (unless it has focus)
        if !self.editor_hover_has_focus {
            self.editor_hover = None;
            self.editor_hover_dwell = None;
        }
        // Dismiss panel hover popup on any keypress (immediate, no delay)
        self.dismiss_panel_hover_now();

        // Record keystroke if macro recording is active
        // Skip recording the 'q' that stops recording
        if self.macro_recording.is_some() {
            let is_stop_q =
                self.mode == Mode::Normal && unicode == Some('q') && self.pending_key.is_none();

            if !is_stop_q {
                // Encode the keystroke for recording
                let encoded = self.encode_key_for_macro(key_name, unicode, ctrl);
                for ch in encoded.chars() {
                    self.recording_buffer.push(ch);
                }
            }
        }

        // Modal dialog intercepts all keys.
        if self.dialog.is_some() {
            // Capture the input value before the dialog key handler clears it.
            let input_value = self
                .dialog
                .as_ref()
                .and_then(|d| d.input.as_ref())
                .map(|i| i.value.clone());
            if let Some((tag, action)) = self.handle_dialog_key(key_name, unicode) {
                return self.process_dialog_result(&tag, &action, input_value.as_deref());
            }
            return EngineAction::None;
        }

        // Context menu intercepts all keys when open.
        if self.context_menu.is_some() {
            let (consumed, _action) = self.handle_context_menu_key(key_name);
            if consumed {
                return EngineAction::None;
            }
        }

        // Ctrl+Tab / Ctrl+Shift+Tab: open (or continue) the MRU tab-switcher
        // cycle, switching immediately rather than waiting for Enter. Both
        // chords, and every other entry point (plain Tab/Shift-Tab while
        // already cycling below, Alt+t/Alt+Shift+t continuing a cycle
        // already open via `render::route_alt_key`, and the "Go:
        // Previous/Next Recently Used Tab" palette/Ex commands) share the
        // one `tab_switcher_cycle` implementation.
        if ctrl && key_name == "Tab" {
            self.tab_switcher_cycle(true);
            return EngineAction::None;
        }
        if ctrl && key_name == "ISO_Left_Tab" {
            self.tab_switcher_cycle(false);
            return EngineAction::None;
        }

        // Tab switcher intercepts all keys when open.
        if self.tab_switcher_open {
            match key_name {
                // Plain Tab/Shift-Tab (ctrl already released, but the chord
                // is still a deliberate cycling key) keeps cycling.
                "Tab" => {
                    self.tab_switcher_cycle(true);
                    return EngineAction::None;
                }
                "ISO_Left_Tab" => {
                    self.tab_switcher_cycle(false);
                    return EngineAction::None;
                }
                "Escape" => {
                    self.tab_switcher_cancel();
                    return EngineAction::None;
                }
                "Return" => {
                    // `tab_switcher_goto_selected` is a no-op if Ctrl+Tab
                    // already landed on this row (the common case); it is
                    // load-bearing for `:tabs`/`:TabSwitcher`, whose
                    // `open_tab_switcher` only highlights the row without
                    // switching — without this call, Enter there closed
                    // the popup and left the editor on whichever tab was
                    // active before it opened.
                    self.tab_switcher_goto_selected();
                    self.tab_switcher_end_cycle();
                    return EngineAction::None;
                }
                // Bare modifier keys (GTK/TUI report Ctrl/Shift/Alt release
                // as their own key event) must not end the cycle — the
                // chord that opened it is still physically held.
                "Control_L" | "Control_R" | "Shift_L" | "Shift_R" | "Alt_L" | "Alt_R"
                | "Super_L" | "Super_R" | "Meta_L" | "Meta_R" | "ISO_Level3_Shift" => {
                    return EngineAction::None;
                }
                _ => {
                    // Any other key lands on the highlighted row (see the
                    // "Return" arm just above for why this call is not a
                    // no-op) and ends the cycle, committing it, but is NOT
                    // consumed — it falls through to act normally in the
                    // tab the cycle just landed on.
                    self.tab_switcher_goto_selected();
                    self.tab_switcher_end_cycle();
                }
            }
        }

        // Find/replace overlay intercepts all keys when open.
        if self.find_replace_open {
            self.handle_find_replace_key(key_name, unicode, ctrl, false);
            return EngineAction::None;
        }

        // Unified picker intercepts all keys when open.
        if self.picker_open {
            return self.handle_picker_key(key_name, unicode, ctrl);
        }

        // Breadcrumb focus mode intercepts keys when active.
        if self.breadcrumb_focus {
            return self.handle_breadcrumb_key(key_name, unicode, ctrl);
        }

        // Diff peek popup intercepts keys when open.
        if self.diff_peek.is_some() && self.handle_diff_peek_key(key_name, unicode) {
            return EngineAction::None;
        }

        // Change-review surface intercepts all keys while open — same "modal
        // overlay owns the keyboard" policy as diff peek above.
        if self.change_review.is_some() && self.handle_change_review_key(key_name, unicode) {
            return EngineAction::None;
        }

        // Welcome panel (no open workspace) intercepts j/k/Enter to move and
        // activate `welcome_focus` — the keyboard twin of
        // `welcome_panel_click_target`'s mouse hit-testing. Every other key
        // falls through unclaimed (there's no buffer worth editing yet).
        //
        // Gated on `Mode::Normal`, `!ctrl` and no pending operator — mirrors
        // the plugin-view-tab intercept below. The status/command line stays
        // visible and usable in the no-workspace state
        // (`EditorOp::Welcome`'s doc, `frame_editor_band.rs`), so once a
        // fallthrough `:` or `/` has switched into `Mode::Command` /
        // `Mode::Search`, every subsequent keystroke (including `j`/`k`/
        // `Return`) belongs to that command line, not the welcome panel.
        // Excluding `ctrl` also keeps this from shadowing `Ctrl+J`/`Ctrl+K`
        // chords (VSCode-mode `Ctrl+K`, user keymaps) that are dispatched
        // further below.
        if self.has_no_workspace()
            && self.mode == Mode::Normal
            && !ctrl
            && self.pending_operator.is_none()
        {
            let logical_key = if key_name.is_empty() {
                unicode.map(|c| c.to_string()).unwrap_or_default()
            } else {
                key_name.to_string()
            };
            match logical_key.as_str() {
                "j" | "Down" => {
                    self.welcome_focus_down();
                    return EngineAction::None;
                }
                "k" | "Up" => {
                    self.welcome_focus_up();
                    return EngineAction::None;
                }
                "Return" | "KP_Enter" => {
                    return self.welcome_activate_focus();
                }
                _ => {}
            }
        }

        // Editor hover popup intercepts keys when it has focus.
        if self.editor_hover_has_focus {
            // Use unicode char for printable keys (TUI sends key_name="" for them)
            let hover_key = if key_name.is_empty() {
                unicode.map(|c| c.to_string()).unwrap_or_default()
            } else {
                key_name.to_string()
            };
            self.handle_editor_hover_key(&hover_key, ctrl);
            return EngineAction::None;
        }

        // Quickfix / active window's location-list panel intercepts all keys
        // while it has focus. Two ways that can be true: the legacy
        // `has_focus` flag (still how any caller that flips `open`/`has_focus`
        // directly without a real window signals it — see `Engine::qf_open`),
        // or the active window simply *being* the panel's own real
        // `WindowLayout` leaf, the same way any other Neovim window has
        // focus by being current, with no separate flag at all.
        // `qf_panel_target` resolves that second case; at most one of the
        // three can name a *different* target than the others in practice
        // (`qf_open`/`qf_close` keep them in lock-step), so any one being
        // `Some`/`true` is enough to intercept.
        let panel_target = self.qf_panel_target(self.active_window_id());
        let loc_has_focus = self
            .location_lists
            .get(&self.active_window_id())
            .is_some_and(|l| l.has_focus);

        // When the active window *is* a quickfix/location-list
        // panel's own real `WindowLayout` leaf, `CTRL-W` must be able to
        // leave it exactly the way it can enter it — a real Neovim quickfix
        // window is an ordinary window as far as `CTRL-W` navigation is
        // concerned, even though the block below intercepts everything else
        // (j/k/Enter/Escape/q/...) as panel-specific navigation. Handle the
        // chord here, before that catch-all, using the same `pending_key`
        // sentinel and `execute_wincmd` dispatch `handle_normal_key` uses for
        // every other window — otherwise `qf_handle_key`'s `_ => None`
        // fallback silently swallows it and the panel becomes a one-way
        // door (enterable, not leaveable). Scoped to `panel_target.is_some()`
        // (a *real* window) rather than the legacy `has_focus`-only overlay
        // case, which has no `WindowLayout` leaf for `CTRL-W` to reach.
        if panel_target.is_some() {
            if ctrl && (key_name == "w" || unicode == Some('w')) {
                self.pending_key = Some('\x17');
                return EngineAction::None;
            }
            if self.pending_key == Some('\x17') {
                self.pending_key = None;
                // Clear the legacy `has_focus` flag for whichever list this
                // panel window serves *before* dispatching: the sub-command
                // below can move focus off the panel (or close it outright)
                // without going through `qf_close`/`Engine::mouse_click` —
                // otherwise the only two places that clear it — which is
                // exactly what left it stale and swallowing every
                // subsequent keystroke system-wide even after focus had
                // genuinely moved elsewhere. Harmless when
                // the sub-command keeps focus in the panel (e.g. a resize):
                // the intercept check below re-derives from `panel_target`
                // independently, using whichever window ends up active.
                match panel_target {
                    Some(None) => self.quickfix.has_focus = false,
                    Some(Some(owner)) => {
                        if let Some(list) = self.location_lists.get_mut(&owner) {
                            list.has_focus = false;
                        }
                    }
                    None => {}
                }
                if let Some(ch) = unicode {
                    let count = self.take_count().max(1);
                    return self.execute_wincmd(ch, count);
                }
                match key_name {
                    "Left" => self.focus_window_direction(SplitDirection::Vertical, false),
                    "Down" => self.focus_window_direction(SplitDirection::Horizontal, true),
                    "Up" => self.focus_window_direction(SplitDirection::Horizontal, false),
                    "Right" => self.focus_window_direction(SplitDirection::Vertical, true),
                    _ => {}
                }
                return EngineAction::None;
            }
        }

        if self.quickfix.has_focus || loc_has_focus || panel_target.is_some() {
            // TUI sends printable keys as `key_name=""` + `unicode=Some(c)`;
            // GTK sends `key_name="j"`. Normalise so `j`/`k`/`q` close and
            // navigate consistently across backends (mirrors the pattern
            // used for editor-hover key routing).
            let qf_key = if key_name.is_empty() {
                unicode.map(|c| c.to_string()).unwrap_or_default()
            } else {
                key_name.to_string()
            };
            let win = match panel_target {
                Some(target) => target,
                None if loc_has_focus => Some(self.active_window_id()),
                None => None,
            };
            return self.qf_handle_key(win, &qf_key, ctrl);
        }

        // Debug sidebar intercepts all keys when it has focus
        // (TUI and GTK route through Sidebar directly),
        // EXCEPT debug F-keys which must always reach the engine.
        if self.dap_sidebar_has_focus {
            if !ctrl && matches!(key_name, "F5" | "F9" | "F10" | "F11") {
                // Fall through to the global F-key handler below.
            } else {
                return EngineAction::None;
            }
        }

        // Extension panel input field intercepts keys when active.
        if self.ext_panel_has_focus && self.ext_panel_input_active {
            self.handle_ext_panel_input_key(key_name, ctrl, unicode);
            return EngineAction::None;
        }

        // Extension panel intercepts all keys when it has focus.
        if self.ext_panel_has_focus {
            self.handle_ext_panel_key(key_name, ctrl, unicode);
            return EngineAction::None;
        }

        // Source Control panel intercepts all keys when it has focus.
        if self.sc_has_focus {
            self.handle_sc_key(key_name, ctrl, unicode);
            return EngineAction::None;
        }

        // Settings panel intercepts all keys when it has focus.
        if self.settings_has_focus {
            self.handle_settings_key(key_name, ctrl, unicode);
            return EngineAction::None;
        }

        // Explorer and Search panels intercept all keys when focused.
        // Key handling is done by the UI backend; engine just blocks normal processing.
        if self.explorer_has_focus || self.search_has_focus {
            return EngineAction::None;
        }

        // The active window may be hosting a `vimcode.ui.open` view as an
        // editor-area tab (`Engine::open_plugin_ui_tab`) rather than a text
        // buffer — route keys through `handle_plugin_view_key` instead of
        // falling into Insert/Normal/Visual-mode buffer editing below.
        // Gated on `!self.ext_panel_has_focus`: the sidebar already claimed
        // every key above when it has focus, and only one of the two
        // surfaces can hold keyboard focus at a time.
        //
        // Only a key the view actually claims is consumed here (mirrors
        // `handle_ext_panel_key`'s own fallthrough for the sidebar) — while a
        // `Text`/`Password`/`TextArea` field is focused that is *every* key
        // (typing must never leak into buffer editing), but with a
        // `Button`/`Toggle`/no field focused, an unrecognised key (`:`, `gt`,
        // `<C-w>`, …) falls through to ordinary vim dispatch below — the
        // scratch buffer backing the tab is `read_only`, so nothing there can
        // be corrupted, and this is what lets `:tabclose` (or any other
        // window-management command) close a plugin-view tab exactly like any
        // other tab.
        //
        // Gated on `Mode::Normal` too, not just `!ext_panel_has_focus`: once a
        // fallthrough `:` above has switched into `Mode::Command` (or a
        // fallthrough `/` into `Mode::Search`, or `i`/`a`/… into
        // `Mode::Insert`), every subsequent keystroke belongs to *that*
        // mode's own editor, not the view — without this a command like
        // `:g/pat/d` would have its leading `g` swallowed as "jump to first
        // field" instead of reaching the command line, since the active
        // window is still the same plugin-view tab for the whole time the
        // user is typing it.
        if !self.ext_panel_has_focus && self.mode == Mode::Normal {
            if let Some(view_name) = self.active_plugin_view_tab() {
                if self.handle_plugin_view_key(&view_name, key_name, ctrl, unicode) {
                    return EngineAction::None;
                }
            }
        }

        // Ctrl-S: save in any mode (does not change mode) — except right
        // after `<C-x>` in Insert mode, where `<C-x><C-s>` is the
        // spelling-suggestion completion sub-mode (`:h i_CTRL-X_CTRL-S`),
        // not save.
        if ctrl && key_name == "s" && !(self.mode == Mode::Insert && self.insert_ctrl_x_pending) {
            if let Err(e) = self.save_with_format(false) {
                self.message = format!("Save failed: {}", e);
            }
            return EngineAction::None;
        }

        // VSCode mode: all keys go through the vscode handler, which internally
        // delegates to handle_command_key() / handle_search_key() when those overlays
        // are open (e.g. after F1 opens the command bar).
        if self.is_vscode_mode() {
            return self.handle_vscode_key(key_name, unicode, ctrl);
        }

        let mut changed = false;
        let mut action = EngineAction::None;
        let was_normal = matches!(self.mode, Mode::Normal);

        // User-defined keymaps from settings (checked before built-in handlers).
        // Skip in Command/Search modes where input goes to the command line,
        // and skip when a panel has focus (those already intercepted above).
        if !matches!(self.mode, Mode::Command | Mode::Search) && !self.user_keymaps.is_empty() {
            if let Some(km_action) = self.try_user_keymap(key_name, unicode, ctrl, &mut changed) {
                if changed {
                    self.set_dirty(true);
                }
                return km_action;
            }
        }

        // Safety: dismiss completion popup if it's visible outside Insert mode.
        // This can happen if a late-arriving LSP response set it after mode change.
        if self.completion_idx.is_some() && self.mode != Mode::Insert && !self.is_vscode_mode() {
            self.dismiss_completion();
        }

        // `insert_last_key_char` (Vim's `lastc`) is only meaningful *within* one
        // Insert session, so any key handled outside Insert mode — including the
        // `i`/`a`/`A`/`o` that enters it, and the Normal-mode command run by
        // `<C-o>` — clears it. Without this, `A<C-d>` on a line that already
        // ends in a literal '0' would be mistaken for `:h i_0_CTRL-D`.
        if self.mode != Mode::Insert {
            self.insert_last_key_char = None;
        }

        // Capture cursor position before dispatching (used by cursor_move hook below).
        let pre_cursor_line = self.cursor().line;
        let pre_cursor_col = self.cursor().col;
        let pre_mode = self.mode;

        // Debug F-keys work from any mode (global debugger commands).
        if !ctrl {
            match key_name {
                "F5" => {
                    let cmd = if self.dap_session_active {
                        "continue"
                    } else {
                        "debug"
                    };
                    let _ = self.execute_command(cmd);
                    return EngineAction::None;
                }
                "F9" => {
                    let _ = self.execute_command("brkpt");
                    return EngineAction::None;
                }
                "F10" => {
                    let _ = self.execute_command("stepover");
                    return EngineAction::None;
                }
                "F11" => {
                    let _ = self.execute_command("stepin");
                    return EngineAction::None;
                }
                _ => {}
            }
        }

        // Ctrl+F: open find/replace from any mode (Visual captures the selection)
        // — except right after `<C-x>` in Insert mode, where `<C-x><C-f>` is
        // filename completion (`:h i_CTRL-X_CTRL-F`), not find/replace.
        if ctrl
            && key_name == "f"
            && self.settings.ctrl_f_action() == "find"
            && matches!(
                self.mode,
                Mode::Visual | Mode::VisualLine | Mode::VisualBlock | Mode::Insert
            )
            && !(self.mode == Mode::Insert && self.insert_ctrl_x_pending)
        {
            self.open_find_replace();
            return EngineAction::None;
        }

        // --- dot-repeat bookkeeping: snapshot state before dispatch ---
        // `was_neutral`/`is_repeat_trigger` are computed from state as it was
        // *before* this key is dispatched (matches Vim: `.` itself is never
        // part of the thing it repeats).
        let dot_was_neutral = self.is_dot_repeat_neutral();
        let dot_insert_cursor_key = matches!(pre_mode, Mode::Insert | Mode::Replace)
            && unicode.is_none()
            && matches!(
                key_name,
                "Left"
                    | "Right"
                    | "Shift_Left"
                    | "Shift_Right"
                    | "Up"
                    | "Down"
                    | "Home"
                    | "End"
                    | "Page_Up"
                    | "Page_Down"
            )
            && !self.insert_completion_intercepts_key(key_name, ctrl);
        let dot_is_repeat_trigger =
            pre_mode == Mode::Normal && !ctrl && unicode == Some('.') && dot_was_neutral;
        // Use the undo stack (not the `changed` out-param) as the "did this
        // keystroke actually edit the buffer" signal: it's already the
        // established, DRY source of truth for that question in this codebase
        // (see `BufferState::has_unsaved_changes`), and unlike `changed` it
        // can't be missed by a handler that forgets to set the out-param.
        let dot_pre_undo_len = self.active_buffer_state().undo_commit_count();

        // A count typed immediately before this `.` (the "2" of "2.") was
        // buffered into `dot_scratch` as a *pending* count-prefix — by
        // design, since at digit-typing time the recorder can't yet know
        // whether a real command or a `.` trigger follows (see
        // `record_dot_keystroke`). If a `.` trigger follows, that count is
        // consumed below as `.`'s override count (`self.count`/
        // `take_count()`), not as part of a new dot-repeat candidate — but
        // because `.` itself skips `record_dot_keystroke` (see the call site
        // below), that stale prefix would otherwise survive untouched and
        // get folded into the *nested* `handle_key` calls that
        // `repeat_last_change`'s replay performs (`replay_dot_keys`),
        // corrupting `last_dot_count` for every later bare `.`. Discard it
        // here: a `.` keystroke never itself contributes to a new dot-repeat
        // candidate, so whatever was pending before it is fully spent once
        // `.` has consumed it as an override.
        if dot_is_repeat_trigger {
            self.dot_scratch.clear();
            self.dot_scratch_any_change = false;
        }

        match self.mode {
            Mode::Normal => {
                // Was this keystroke the *start* of a brand-new command (not
                // continuing an operator like `y`, a pending single-char
                // command like `r`, or a register prefix like `"a`)? Needed
                // below to tell a genuinely bare `$`/`p` apart from one that
                // merely happens to be the *last* keystroke of a longer
                // command (`y$`, `r p`, `"ap`) — those must not trigger the
                // bare-`$`/bare-`p` cursor special-casing.
                let ctrl_o_key_starts_new_command = self.pending_key.is_none()
                    && self.pending_operator.is_none()
                    && self.selected_register.is_none();
                action = self.handle_normal_key(key_name, unicode, ctrl, &mut changed);
                // Ctrl-O auto-return: after one Normal command, return to Insert.
                // Only if we're still in Normal mode (the command didn't change mode itself)
                // and no pending key/operator is waiting for more input.
                if self.insert_ctrl_o_active {
                    if self.mode == Mode::Normal
                        && self.pending_key.is_none()
                        && self.pending_operator.is_none()
                        // A count digit alone (`2` of `2w`) isn't a complete
                        // command yet — without this a lone digit already satisfies the two
                        // checks above and returns to Insert before the motion it prefixes
                        // ever runs.
                        && self.count.is_none()
                    {
                        self.mode = Mode::Insert;
                        self.start_undo_group();
                        self.insert_ctrl_o_active = false;
                        // `:h i_CTRL-O`: a bare `$` sets Vim's sticky
                        // "end of line" want-column, so resuming Insert
                        // afterwards appends past the last character
                        // instead of inserting before it. Gated on
                        // `ctrl_o_key_starts_new_command` so a `$` that's
                        // merely the *motion half* of a longer command
                        // (`y$`) doesn't also get this cursor shift.
                        if ctrl_o_key_starts_new_command && !ctrl && unicode == Some('$') {
                            let line = self.view().cursor.line;
                            self.view_mut().cursor.col = self.get_line_len_for_insert(line);
                        } else if ctrl_o_key_starts_new_command && !ctrl && unicode == Some('p') {
                            // `p` leaves the cursor ON the last pasted character in Normal mode;
                            // resuming Insert via <C-o> continues typing *after* it instead.
                            // Same gate: a `p` that's the replacement char of `r` or the command
                            // after a `"a`-style register prefix isn't the bare `p` command and
                            // must not shift the cursor.
                            let line = self.view().cursor.line;
                            let max_col = self.get_line_len_for_insert(line);
                            self.view_mut().cursor.col = (self.view().cursor.col + 1).min(max_col);
                        }
                    } else if self.mode != Mode::Normal && self.mode != Mode::Command {
                        // Command changed mode (e.g. entered Insert via i/a/o) — clear flag.
                        // Mode::Command is exempt: `<C-o>:s/a/b/<CR>` is still one command
                        // spanning several keystrokes — see the `Mode::Command` arm below,
                        // which resumes Insert once the ex-command actually runs.
                        self.insert_ctrl_o_active = false;
                    }
                    // If pending_key/operator is set, keep flag active for next iteration
                }
            }
            Mode::Insert => {
                self.handle_insert_key(key_name, unicode, ctrl, &mut changed);
            }
            Mode::Replace => {
                self.handle_replace_key(key_name, unicode, ctrl, &mut changed);
            }
            Mode::Command => {
                action = self.handle_command_key(key_name, unicode, ctrl);
                // Ctrl-O auto-return, continued: an ex-command entered via
                // `<C-o>:` counts as the one command <C-o> promised, so
                // resume Insert once it has run (mode is back to Normal) —
                // see the `Mode::Normal` arm above for the common case.
                if self.insert_ctrl_o_active && self.mode == Mode::Normal {
                    self.mode = Mode::Insert;
                    self.start_undo_group();
                    self.insert_ctrl_o_active = false;
                }
            }
            Mode::Search => {
                self.handle_search_key(key_name, unicode, ctrl, &mut changed);
            }
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
                // Save pre-call visual state for 'gv' support
                let pre_mode = self.mode;
                let pre_anchor = self.visual_anchor;
                let pre_cursor = self.view().cursor;
                action = self.handle_visual_key(key_name, unicode, ctrl, &mut changed);
                // If we just left visual mode, record the selection for gv and '< / '>
                if !matches!(
                    self.mode,
                    Mode::Visual | Mode::VisualLine | Mode::VisualBlock
                ) && !std::mem::take(&mut self.last_visual_locked)
                {
                    self.last_visual_mode = pre_mode;
                    self.last_visual_anchor = pre_anchor;
                    self.last_visual_cursor = Some(pre_cursor);
                    // Save '< and '> marks (sorted)
                    if let Some(anchor) = pre_anchor {
                        let (start, end) =
                            if (anchor.line, anchor.col) <= (pre_cursor.line, pre_cursor.col) {
                                (anchor, pre_cursor)
                            } else {
                                (pre_cursor, anchor)
                            };
                        self.visual_mark_start = Some((start.line, start.col));
                        self.visual_mark_end = Some((end.line, end.col));
                    }
                }
            }
        }

        // --- dot-repeat bookkeeping: fold this keystroke into the candidate
        // recording (or finalize/discard it), now that dispatch has run.
        // Excluded: Command/Search mode (ex-commands aren't dot-repeatable —
        // `&`/`g&` cover `:s` repeat separately) and the `.` keystroke itself
        // (it replays a command, it isn't one — see `dot_is_repeat_trigger`).
        if !matches!(pre_mode, Mode::Command | Mode::Search) && !dot_is_repeat_trigger {
            if matches!(self.mode, Mode::Command | Mode::Search) {
                self.dot_scratch.clear();
                self.dot_scratch_any_change = false;
                // `record_dot_keystroke` — which normally clears this on the
                // return to neutral — is skipped on this path, so an `@…`
                // span that ends by opening `:`/`/` must release the flag here
                // or every later command would be dropped from the candidate.
                self.dot_skip_command = false;
            } else {
                let dot_did_change =
                    self.active_buffer_state().undo_commit_count() != dot_pre_undo_len;
                if dot_insert_cursor_key && self.mode != Mode::Normal {
                    self.restart_dot_insert_at_cursor_key();
                } else {
                    self.record_dot_keystroke(
                        key_name,
                        unicode,
                        ctrl,
                        dot_was_neutral,
                        dot_did_change,
                    );
                }
            }
        }

        // Track where insert mode was entered (for Ctrl-U boundary, and
        // 'backspace''s "start" token)
        if !matches!(pre_mode, Mode::Insert) && self.mode == Mode::Insert {
            self.insert_enter_col = self.view().cursor.col;
            self.insert_enter_line = self.view().cursor.line;
        }

        if changed {
            let _t0 = std::time::Instant::now();

            // Track last edit position for '. mark and change list
            let cur = self.view().cursor;
            self.last_edit_pos = Some((cur.line, cur.col));
            self.push_change_location(cur.line, cur.col);

            // A normal-mode buffer modification (paste, delete, replace…) invalidates
            // any extra-cursor positions — clear them so stale cursors don't appear.
            if was_normal && !self.view().extra_cursors.is_empty() {
                self.view_mut().extra_cursors.clear();
            }
            self.set_dirty(true);

            // TextChanged (any mode but Insert/Replace) or
            // TextChangedI (while typing). `plugin_event` itself is the cheap
            // gate — it bails out before building any context when no hook
            // is registered for the event name, so this costs one HashMap
            // lookup on every keystroke that changes the buffer when no
            // plugin subscribes.
            let text_changed_event = if matches!(self.mode, Mode::Insert | Mode::Replace) {
                "TextChangedI"
            } else {
                "TextChanged"
            };
            let text_changed_buf = self.active_buffer_id().0.to_string();
            self.plugin_event(text_changed_event, &text_changed_buf);

            let t1 = std::time::Instant::now();
            // Always do a full re-parse + highlight extraction so byte
            // offsets stay correct.  Tree-sitter incremental parsing is fast
            // enough for interactive use; deferring caused garbled colors
            // because stale byte offsets produced partial-word highlighting.
            self.update_syntax();
            let t2 = std::time::Instant::now();

            // Auto-promote preview buffer on text modification
            let active_id = self.active_buffer_id();
            self.preview_tab_promote(active_id);
            // Mark buffer as needing an LSP didChange (debounced)
            self.lsp_dirty_buffers.insert(active_id, true);

            let t3 = std::time::Instant::now();
            // Live-refresh any linked markdown preview.
            self.refresh_md_previews();
            let t4 = std::time::Instant::now();

            // Mark swap file as needing a write.
            self.swap_mark_dirty();

            let t5 = std::time::Instant::now();
            // Refresh search highlights so they track the new buffer content.
            if !self.search_matches.is_empty() {
                self.run_search();
            }
            let t6 = std::time::Instant::now();

            // Log timing for performance profiling (only when total > 10ms)
            let total = t6.duration_since(_t0);
            if total.as_millis() > 10 {
                self.perf_log = Some(format!(
                    "PERF handle_key changed: syntax={:.1}ms md_preview={:.1}ms search={:.1}ms total={:.1}ms",
                    t2.duration_since(t1).as_secs_f64() * 1000.0,
                    t4.duration_since(t3).as_secs_f64() * 1000.0,
                    t6.duration_since(t5).as_secs_f64() * 1000.0,
                    total.as_secs_f64() * 1000.0,
                ));
            }
        }

        self.ensure_cursor_visible();
        self.sync_scroll_binds();
        self.update_bracket_match();

        // Mark cursor_move as pending when the cursor position changed.
        // The actual plugin hook + code action request are fired by the backend
        // after a debounce delay (idle poll), avoiding expensive work on every
        // keystroke during rapid navigation (e.g. holding j/k).
        if !matches!(self.mode, Mode::Command | Mode::Search | Mode::Insert) {
            let (cur_line, cur_col) = {
                let cur = self.cursor();
                (cur.line, cur.col)
            };
            if cur_line != pre_cursor_line || cur_col != pre_cursor_col {
                self.cursor_move_pending = Some(std::time::Instant::now());
            }
        }

        // CursorMoved/CursorMovedI debounce — independent of the
        // legacy Normal-mode-only tracking just above, which must keep its
        // exact firing scope. Covers every mode a cursor motion makes sense
        // in, including Insert (typing moves the cursor every keystroke,
        // hence CursorMovedI).
        if !matches!(self.mode, Mode::Command | Mode::Search) {
            let cur = self.cursor();
            if cur.line != pre_cursor_line || cur.col != pre_cursor_col {
                self.cursor_moved_event_pending = Some(std::time::Instant::now());
            }
        }

        action
    }

    /// Handle one keystroke while the `"=`/`<C-r>=` expression prompt is
    /// open (`self.expr_register_pending.is_some()`). `<CR>` evaluates the
    /// accumulated text and stores the result in the `=` register; the
    /// Insert-mode variant (`from_insert`) also inserts it at the cursor,
    /// "as if typed" like any other `<C-r>` register paste. `<Esc>` cancels
    /// without touching the `=` register, matching `i_CTRL-R_CTRL-R`'s
    /// abort behavior.
    fn handle_expr_register_key(&mut self, key_name: &str, unicode: Option<char>) -> EngineAction {
        let Some((from_insert, mut buf)) = self.expr_register_pending.take() else {
            return EngineAction::None;
        };
        match key_name {
            "Return" => match Engine::eval_expr_register(&buf) {
                Ok(result) => {
                    self.registers
                        .insert('=', (result.clone(), RegType::Charwise));
                    if from_insert {
                        self.insert_register_content_at_cursor(&result);
                    }
                }
                Err(e) => {
                    self.message = format!("E15: Invalid expression: {}", e);
                }
            },
            "Escape" => {
                // Cancelled — leave the `=` register untouched and drop back
                // into whichever mode triggered the prompt with no side effects.
            }
            "BackSpace" => {
                buf.pop();
                self.expr_register_pending = Some((from_insert, buf));
            }
            _ => {
                if let Some(ch) = unicode {
                    buf.push(ch);
                    self.expr_register_pending = Some((from_insert, buf));
                }
            }
        }
        EngineAction::None
    }

    /// Decode a sequence from the macro playback queue.
    /// Returns (key_name, unicode, ctrl) tuple and the number of characters consumed.
    pub(crate) fn decode_macro_sequence(&self) -> Option<(String, Option<char>, bool, usize)> {
        self.decode_key_from_queue(&self.macro_playback_queue)
    }

    /// Decode the *next* keystroke at the front of an encoded key-notation
    /// queue (same notation as macro recording: bracketed `<...>` sequences,
    /// the raw `\x1b` escape byte, or a literal character). Returns
    /// `(key_name, unicode, ctrl, chars_consumed)`. Shared by macro playback
    /// (`decode_macro_sequence`, over `self.macro_playback_queue`) and
    /// dot-repeat replay (`replay_dot_keys`, over a private local queue) so
    /// the two mechanisms can't interleave or clobber each other's state.
    pub(crate) fn decode_key_from_queue(
        &self,
        queue: &VecDeque<char>,
    ) -> Option<(String, Option<char>, bool, usize)> {
        let first_char = *queue.front()?;

        // Check for angle-bracket notation (e.g., <Left>, <C-D>)
        if first_char == '<' {
            // Collect characters until we find '>'
            let mut sequence = String::new();

            for (i, &ch) in queue.iter().enumerate() {
                sequence.push(ch);
                if ch == '>' {
                    // Found complete sequence
                    let len = i + 1;

                    // Parse the sequence
                    if let Some((key_name, unicode, ctrl)) = self.parse_key_sequence(&sequence) {
                        return Some((key_name, unicode, ctrl, len));
                    } else {
                        // Invalid sequence, treat '<' as literal
                        return Some(("".to_string(), Some('<'), false, 1));
                    }
                }
            }

            // No closing '>', treat '<' as literal
            return Some(("".to_string(), Some('<'), false, 1));
        }

        // Handle ESC
        if first_char == '\x1b' {
            return Some(("Escape".to_string(), None, false, 1));
        }

        // Regular character
        Some(("".to_string(), Some(first_char), false, 1))
    }

    /// Parse a key sequence like "<Left>", "<C-D>", "<CR>", etc.
    pub(crate) fn parse_key_sequence(&self, seq: &str) -> Option<(String, Option<char>, bool)> {
        if !seq.starts_with('<') || !seq.ends_with('>') {
            return None;
        }

        let inner = &seq[1..seq.len() - 1];

        // Check for Ctrl combinations: <C-X>
        if inner.starts_with("C-") && inner.len() == 3 {
            let ch = inner.chars().nth(2).unwrap().to_lowercase().next().unwrap();
            return Some((ch.to_string(), Some(ch), true));
        }

        // Modified arrow/Home/End keys: <C-Left>, <S-Right>, <C-S-Left>, …
        // Shift is carried in the key name (`Shift_Left`), Ctrl as the flag.
        {
            let (ctrl, rest) = match inner.strip_prefix("C-") {
                Some(rest) => (true, rest),
                None => (false, inner),
            };
            let (shift, base) = match rest.strip_prefix("S-") {
                Some(base) => (true, base),
                None => (false, rest),
            };
            if (ctrl || shift) && matches!(base, "Left" | "Right" | "Up" | "Down" | "Home" | "End")
            {
                let name = if shift {
                    format!("Shift_{base}")
                } else {
                    base.to_string()
                };
                return Some((name, None, ctrl));
            }
        }

        // Special keys
        match inner {
            "lt" => Some((String::new(), Some('<'), false)),
            "CR" => Some(("Return".to_string(), None, false)),
            "Tab" => Some(("Tab".to_string(), None, false)),
            "S-Tab" => Some(("ISO_Left_Tab".to_string(), None, false)),
            "BS" => Some(("BackSpace".to_string(), None, false)),
            "Del" => Some(("Delete".to_string(), None, false)),
            "Left" => Some(("Left".to_string(), None, false)),
            "Right" => Some(("Right".to_string(), None, false)),
            "Up" => Some(("Up".to_string(), None, false)),
            "Down" => Some(("Down".to_string(), None, false)),
            "Home" => Some(("Home".to_string(), None, false)),
            "End" => Some(("End".to_string(), None, false)),
            "PageUp" => Some(("Page_Up".to_string(), None, false)),
            "PageDown" => Some(("Page_Down".to_string(), None, false)),
            _ => None,
        }
    }

    /// Advance macro playback by processing the next keystroke in the queue.
    /// Returns true if there are more keys to process.
    pub fn advance_macro_playback(&mut self) -> (bool, EngineAction) {
        // A paste recorded mid-macro is a `<Paste:HEX>` token (see
        // `paste_in_insert_mode`/`encode_paste_token`), not a key — handle it
        // before the generic key decode below, which would otherwise treat
        // its leading `<` as a literal character.
        if let Some(text) = Self::take_paste_token(&mut self.macro_playback_queue) {
            self.paste_in_insert_mode(&text);
            return (!self.macro_playback_queue.is_empty(), EngineAction::None);
        }

        // Decode the next key sequence
        if let Some((key_name, unicode, ctrl, consume_count)) = self.decode_macro_sequence() {
            // Remove consumed characters from queue
            for _ in 0..consume_count {
                self.macro_playback_queue.pop_front();
            }

            self.macro_recursion_depth += 1;
            let action = self.handle_key(&key_name, unicode, ctrl);
            self.macro_recursion_depth -= 1;

            // Check if we hit recursion limit
            if self.macro_recursion_depth >= MAX_MACRO_RECURSION {
                self.macro_playback_queue.clear();
                self.message = "Macro recursion limit reached".to_string();
                return (false, EngineAction::Error);
            }

            // A command inside the macro failed (`f{char}` not found, `j`/`k`
            // already at a buffer edge, …): real Vim aborts the rest of this
            // macro invocation *and* any outstanding repeat count right here.
            // This is also what makes a self-referential recursive macro
            // terminate at EOF instead of spinning to `MAX_MACRO_RECURSION` — the
            // trailing `@a` that would re-queue another pass is still sitting
            // unexpanded at the front of the queue when the failure happens, so
            // clearing here discards it before it ever runs.
            if self.command_failed {
                self.macro_playback_queue.clear();
            }

            (!self.macro_playback_queue.is_empty(), action)
        } else {
            (false, EngineAction::None)
        }
    }

    pub(crate) fn handle_normal_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        changed: &mut bool,
    ) -> EngineAction {
        // Read-only guard: block keys that would enter Insert/Replace mode.
        if self.active_buffer_state().read_only {
            let blocked = matches!(
                unicode,
                Some('i' | 'a' | 'o' | 'O' | 'I' | 'A' | 's' | 'S' | 'c' | 'C' | 'R')
            );
            if blocked && self.pending_key.is_none() && self.pending_operator.is_none() {
                self.message = "Buffer is read-only".to_string();
                return EngineAction::None;
            }
        }

        // Netrw: Enter opens entry, - goes to parent directory
        if self.active_buffer_state().netrw_dir.is_some() {
            if key_name == "Return" || key_name == "KP_Enter" {
                return self.netrw_activate_entry();
            }
            if unicode == Some('-') && self.pending_key.is_none() && self.pending_operator.is_none()
            {
                return self.netrw_go_parent();
            }
        }

        // Command-line window: Enter executes, q closes
        if self.active_buffer_state().is_cmdline_buf {
            if key_name == "Return" || key_name == "KP_Enter" {
                return self.cmdline_window_execute();
            }
            if unicode == Some('q') && self.pending_key.is_none() {
                // The cmdline window is a split in the current tab,
                // not a whole tab — close just the window.
                self.close_window();
                return EngineAction::None;
            }
        }

        // If leader mode is active, route all keypresses there first.
        if self.leader_partial.is_some() {
            return self.handle_leader_key(unicode);
        }

        // Detect leader keypress (non-ctrl, no pending key/operator/find, matches configured leader char).
        if !ctrl
            && self.pending_key.is_none()
            && self.pending_operator.is_none()
            && self.pending_find_operator.is_none()
            && self.pending_text_object.is_none()
            && unicode == Some(self.settings.leader)
        {
            self.leader_partial = Some(String::new());
            return EngineAction::None;
        }

        // Handle Ctrl combinations first
        if ctrl {
            match key_name {
                "d" => {
                    // <C-d>: half-page down. An explicit count SETS the
                    // sticky 'scroll' value (replacing, not multiplying, any
                    // previous one); a bare <C-d> reuses it.
                    let explicit = self.count.take();
                    if let Some(n) = explicit {
                        self.scroll_value = Some(n.max(1));
                    }
                    let amount = self.effective_scroll() as isize;
                    self.scroll_and_move_by(amount);
                    return EngineAction::None;
                }
                "u" => {
                    // <C-u>: half-page up, mirrors <C-d>.
                    let explicit = self.count.take();
                    if let Some(n) = explicit {
                        self.scroll_value = Some(n.max(1));
                    }
                    let amount = self.effective_scroll() as isize;
                    self.scroll_and_move_by(-amount);
                    return EngineAction::None;
                }
                "r" => {
                    // Ctrl-R: Redo
                    self.redo();
                    self.refresh_md_previews();
                    return EngineAction::None;
                }
                "f" => {
                    if self.settings.ctrl_f_action() == "find" {
                        // Open find/replace overlay
                        self.open_find_replace();
                        return EngineAction::None;
                    }
                    // <C-f>: full page(s) forward, 2-line overlap.
                    let count = self.take_count();
                    for _ in 0..count {
                        self.page_down();
                    }
                    return EngineAction::None;
                }
                "b" => {
                    // <C-b>: full page(s) backward, mirrors <C-f>.
                    let count = self.take_count();
                    for _ in 0..count {
                        self.page_up();
                    }
                    return EngineAction::None;
                }
                "w" => {
                    // Ctrl-W prefix for window commands
                    self.pending_key = Some('\x17'); // Ctrl-W marker
                    return EngineAction::None;
                }
                "v" => {
                    if self.pending_operator.is_some() {
                        // Ctrl-V with pending operator: force blockwise motion
                        self.force_motion_mode = Some('\x16');
                        return EngineAction::None;
                    }
                    // Ctrl-V: Enter visual block mode
                    self.mode = Mode::VisualBlock;
                    self.visual_anchor = Some(self.view().cursor);
                    return EngineAction::None;
                }
                "o" => {
                    // Ctrl-O: jump list back, `N<C-o>` repeats N times.
                    let count = self.take_count().max(1);
                    for _ in 0..count {
                        self.jump_list_back();
                    }
                    return EngineAction::None;
                }
                "i" => {
                    // Ctrl-I: Jump list forward (same as Tab in many terminals)
                    let count = self.take_count().max(1);
                    for _ in 0..count {
                        self.jump_list_forward();
                    }
                    return EngineAction::None;
                }
                "p" => {
                    // Ctrl-P: Open unified file picker
                    self.open_picker(PickerSource::Files);
                    return EngineAction::None;
                }
                "P" => {
                    // Ctrl-Shift-P: Open command palette
                    self.open_picker(PickerSource::Commands);
                    return EngineAction::None;
                }
                "g" => {
                    // Ctrl-G: show file info (Vim compat).
                    //
                    // Verified against a live `nvim --headless -u
                    // NONE` `msg_show` event that Neovim's default
                    // `'ruler'` — on, unlike classic Vim's `'noruler'`
                    // default (`settings.ruler`'s own doc comment) — makes
                    // CTRL-G print `"name" [flags] N line(s) --pct%--`
                    // instead of this command's un-conditional `line L of N
                    // ... col C` form. `:h CTRL-G`: "the cursor position
                    // (unless the 'ruler' option is set)" — with 'ruler' on,
                    // the position is already in the ruler, so CTRL-G leaves
                    // it out.
                    let name = self
                        .file_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "[No Name]".to_string());
                    let modified = if self.dirty() { " [Modified]" } else { "" };
                    let total = self.buffer().len_lines();
                    let cur_line = self.view().cursor.line + 1;
                    let col = self.view().cursor.col + 1;
                    let pct = (cur_line * 100).checked_div(total).unwrap_or(0);
                    self.message = if self.settings.ruler {
                        let noun = if total == 1 { "line" } else { "lines" };
                        format!("\"{name}\"{modified} {total} {noun} --{pct}%--")
                    } else {
                        format!(
                            "\"{name}\"{modified} line {cur_line} of {total} --{pct}%-- col {col}"
                        )
                    };
                    return EngineAction::None;
                }
                "e" => {
                    // Ctrl-E: scroll down one line (fold-aware). The cursor
                    // only moves if the scroll pushed it out of view — and
                    // then only as far as 'scrolloff' requires.
                    let count = self.take_count();
                    self.scroll_viewport_with_cursor(1, count);
                    return EngineAction::None;
                }
                "y" => {
                    // Ctrl-Y: scroll up one line (fold-aware); mirrors <C-e>.
                    let count = self.take_count();
                    self.scroll_viewport_with_cursor(-1, count);
                    return EngineAction::None;
                }
                "a" => {
                    // Ctrl-A: increment number under cursor
                    let count = self.take_count();
                    self.increment_number_at_cursor(count as i64, &mut false);
                    return EngineAction::None;
                }
                "x" => {
                    // Ctrl-X: decrement number under cursor
                    let count = self.take_count();
                    self.increment_number_at_cursor(-(count as i64), &mut false);
                    return EngineAction::None;
                }
                "6" | "^" => {
                    // Ctrl-^ (Ctrl-6): edit alternate file. Some backends report this
                    // combo as the base key ("6", physical Ctrl+6) and some as the shifted
                    // glyph Ctrl+Shift+6 actually types ("^") — Neovim's own `<C-^>`
                    // termcode decodes to the same control byte either way (`:h CTRL-^`),
                    // so both spellings dispatch here rather than only one silently doing
                    // nothing. Takes priority over Ctrl+6 focus group.
                    self.alternate_buffer();
                    return EngineAction::None;
                }
                "l" => {
                    // Ctrl-L: redraw screen (no-op in VimCode, just clear message)
                    self.message.clear();
                    return EngineAction::None;
                }
                "bracketright" | "]" => {
                    // Ctrl-]: tag jump → LSP go-to-definition
                    self.push_jump_location();
                    self.lsp_request_definition();
                    return EngineAction::None;
                }
                "backslash" | "\\" => {
                    // Ctrl+\: Split editor group to the right (VSCode style).
                    // TUI maps the raw '\' to "backslash"; the GTK ShellApp key
                    // path forwards the raw char "\\". Accept both so the split
                    // fires on every backend (mirrors the "bracketright" | "]"
                    // dual-match above).
                    self.open_editor_group(SplitDirection::Vertical);
                    return EngineAction::None;
                }
                "1" | "2" | "3" | "4" | "5" | "7" | "8" | "9" => {
                    // Ctrl+N: Focus group N (1-indexed)
                    let n: usize = key_name.parse().unwrap_or(1);
                    if let Some(gid) = self.group_layout.nth_leaf(n - 1) {
                        self.active_group = gid;
                    }
                    return EngineAction::None;
                }
                _ => {}
            }
        }

        // Handle pending multi-key sequences (gg, dd, Ctrl-W x, gt, r, f, t, m, etc.)
        // MUST come before count accumulation: pending keys like 'r' expect the next
        // character verbatim, including digits (e.g. r1 replaces with '1', not a count).
        if let Some(pending) = self.pending_key.take() {
            return self.handle_pending_key(pending, key_name, unicode, changed);
        }

        // Handle count accumulation (digits 1-9, and 0 when count already exists)
        if let Some(ch) = unicode {
            match ch {
                '1'..='9' => {
                    let digit = ch.to_digit(10).unwrap() as usize;
                    let new_count = self.count.unwrap_or(0) * 10 + digit;
                    if new_count > 10_000 {
                        self.count = Some(10_000);
                        self.message = "Count limited to 10,000".to_string();
                    } else {
                        self.count = Some(new_count);
                    }
                    return EngineAction::None;
                }
                '0' if self.count.is_some() => {
                    // Accumulate: 10, 20, 100, etc.
                    let new_count = self.count.unwrap() * 10;
                    if new_count > 10_000 {
                        self.count = Some(10_000);
                        self.message = "Count limited to 10,000".to_string();
                    } else {
                        self.count = Some(new_count);
                    }
                    return EngineAction::None;
                }
                // Fall through to handle '0' as "go to column 0" below
                _ => {}
            }
        }

        // Handle pending find operator (dfx, dtx, dFx, dTx — waiting for target char)
        if let Some((op, find_type)) = self.pending_find_operator.take() {
            if let Some(target) = unicode {
                self.apply_operator_find_char(op, find_type, target, changed);
            } else {
                self.count = None;
            }
            return EngineAction::None;
        }

        // Handle pending operator + motion (dw, cw, etc.)
        if let Some(op) = self.pending_operator.take() {
            return self.handle_operator_motion(op, key_name, unicode, changed);
        }

        // In normal mode, check the unicode char for vim keys
        match unicode {
            Some('h') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_left_whichwrap('h');
                }
            }
            Some('j') => {
                let count = self.take_count();
                for _ in 0..count {
                    if !self.move_down() {
                        // Already at the last line: a macro/`:normal` playing this back must
                        // stop here. This is what makes a self-referential macro terminate at
                        // EOF instead of spinning forever.
                        self.command_failed = true;
                        break;
                    }
                }
            }
            Some('k') => {
                let count = self.take_count();
                for _ in 0..count {
                    if !self.move_up() {
                        self.command_failed = true;
                        break;
                    }
                }
            }
            Some('l') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_right_whichwrap('l');
                }
            }
            Some('i') => {
                self.insert_repeat_count = self.take_count();
                self.start_undo_group();
                self.insert_text_buffer.clear();
                // Unlike `a`/`A`/`I` (which all recompute the target column from the
                // line's content), plain single-cursor `i` inserts at whatever column
                // the cursor already holds. Real Vim's main loop revalidates the cursor
                // against the Normal-mode end-of-line column before dispatching every
                // command; vimcode has no equivalent per-keystroke revalidation, so
                // if the cursor is ever sitting one column past the last char while
                // still nominally in Normal mode, `i` would insert there instead of at
                // the last valid column — which then lets `<C-w>` delete one word too
                // many. Gated on `extra_cursors.is_empty()`: vimcode's VSCode-style
                // multi-cursor mode has no Vim oracle and deliberately allows a cursor
                // to sit at end-of-line (see
                // `test_multi_cursor_tab_advances_to_each_cursors_own_next_tabstop`),
                // so this clamp must not touch that path.
                if self.view().extra_cursors.is_empty() {
                    self.clamp_cursor_col();
                }
                self.set_mode(Mode::Insert);
            }
            Some('a') => {
                self.insert_repeat_count = self.take_count();
                self.start_undo_group();
                self.insert_text_buffer.clear();
                let max_col = self.get_max_cursor_col(self.view().cursor.line);
                if self.view().cursor.col < max_col {
                    self.view_mut().cursor.col += 1;
                } else {
                    let line = self.view().cursor.line;
                    let insert_max = self.get_line_len_for_insert(line);
                    self.view_mut().cursor.col = insert_max;
                }
                self.set_mode(Mode::Insert);
            }
            Some('A') => {
                self.insert_repeat_count = self.take_count();
                self.insert_text_buffer.clear();
                let line = self.view().cursor.line;
                self.view_mut().cursor.col = self.get_line_len_for_insert(line);
                // Undo group must start AFTER the cursor moves to the append
                // position: `cursor_before` is what `u` restores to (clamped
                // back into the line), and Vim restores to where the insert
                // began, not to the pre-`A` cursor position.
                self.start_undo_group();
                self.set_mode(Mode::Insert);
            }
            Some('I') => {
                self.insert_repeat_count = self.take_count();
                self.start_undo_group();
                self.insert_text_buffer.clear();
                let line = self.view().cursor.line;
                let line_start = self.buffer().line_to_char(line);
                let line_len = self.buffer().line_len_chars(line);
                let mut col = 0;
                for i in 0..line_len {
                    let ch = self.buffer().content.char(line_start + i);
                    if ch != ' ' && ch != '\t' {
                        break;
                    }
                    col = i + 1;
                }
                self.view_mut().cursor.col = col;
                self.mode = Mode::Insert;
            }
            Some('o') => {
                let count = self.take_count();
                self.insert_open_count = count;
                self.start_undo_group();
                let line = self.view().cursor.line;
                let indent = self.smart_indent_for_newline(line);
                let indent_len = indent.len();
                self.insert_open_indent = indent.clone();
                let line_end =
                    self.buffer().line_to_char(line) + self.buffer().line_len_chars(line);
                let line_content = self.buffer().content.line(line);
                let insert_pos = if self.buffer().line_len_chars(line) > 0 {
                    let len = line_content.len_chars();
                    let last = line_content.char(len - 1);
                    if last == '\n' {
                        // Check for \r\n (CRLF) — skip both chars
                        if len >= 2 && line_content.char(len - 2) == '\r' {
                            line_end - 2
                        } else {
                            line_end - 1
                        }
                    } else if last == '\r' {
                        // Lone \r line ending — insert before it
                        line_end - 1
                    } else {
                        line_end
                    }
                } else {
                    line_end
                };
                // Open one new line (count is handled on Escape via insert_open_count)
                let text = format!("\n{}", indent);
                self.insert_with_undo(insert_pos, &text);
                self.insert_text_buffer.clear();
                self.view_mut().cursor.line += 1;
                self.view_mut().cursor.col = indent_len;
                // `o` opens a brand-new line containing nothing but the auto-indent,
                // so it's always "untouched" at this point — mirrors the `<CR>` path's
                // tracking so a bare `<Esc>` removes the indent again instead of
                // leaving a whitespace-only line (`:h 'autoindent'`).
                self.insert_indent_only_line = if !indent.is_empty() {
                    Some(self.view().cursor.line)
                } else {
                    None
                };
                self.mode = Mode::Insert;
                self.count = None; // Clear count when entering insert mode
                *changed = true;
            }
            Some('O') => {
                let count = self.take_count();
                self.insert_open_count = count;
                self.start_undo_group();
                let line = self.view().cursor.line;
                let indent = if self.settings.auto_indent {
                    self.get_line_indent_str(line)
                } else {
                    String::new()
                };
                let indent_len = indent.len();
                self.insert_open_indent = indent.clone();
                let line_start = self.buffer().line_to_char(line);
                // Open one new line above (count is handled on Escape via insert_open_count)
                let text = format!("{}\n", indent);
                self.insert_with_undo(line_start, &text);
                self.insert_text_buffer.clear();
                self.view_mut().cursor.col = indent_len;
                // Same tracking as `o` above, on the new (now-current) line.
                self.insert_indent_only_line = if !indent.is_empty() {
                    Some(self.view().cursor.line)
                } else {
                    None
                };
                self.mode = Mode::Insert;
                self.count = None; // Clear count when entering insert mode
                *changed = true;
            }
            Some('0') => self.view_mut().cursor.col = 0,
            Some('^') => {
                // ^ : first non-blank character of line
                let line = self.view().cursor.line;
                self.view_mut().cursor.col = self.first_non_blank_col(line);
            }
            Some('+') => {
                // + : first non-blank of next line (count supported)
                let count = self.take_count();
                let max_line = self.buffer().len_lines().saturating_sub(1);
                let target = (self.view().cursor.line + count).min(max_line);
                self.view_mut().cursor.line = target;
                self.view_mut().cursor.col = self.first_non_blank_col(target);
            }
            Some('-') => {
                // - : first non-blank of previous line (count supported)
                let count = self.take_count();
                let target = self.view().cursor.line.saturating_sub(count);
                self.view_mut().cursor.line = target;
                self.view_mut().cursor.col = self.first_non_blank_col(target);
            }
            Some('_') => {
                // _ : first non-blank of N-1 lines down (1_ = current line)
                let count = self.take_count();
                let max_line = self.buffer().len_lines().saturating_sub(1);
                let target = (self.view().cursor.line + count - 1).min(max_line);
                self.view_mut().cursor.line = target;
                self.view_mut().cursor.col = self.first_non_blank_col(target);
            }
            Some('|') => {
                // | : go to column N (1-indexed, default 1)
                let count = self.take_count();
                let target_col = count.saturating_sub(1);
                let line = self.view().cursor.line;
                let max_col = self.get_max_cursor_col(line);
                self.view_mut().cursor.col = target_col.min(max_col);
            }
            Some('&') => {
                // & : repeat last :s on the current line, without its flags
                if let Some((pattern, replacement, _flags)) = self.last_substitute.clone() {
                    let line = self.view().cursor.line as isize;
                    self.run_substitute(Some((line, line)), &pattern, Some(&replacement), "");
                    *changed = true;
                } else {
                    self.message = "E33: No previous substitute regular expression".to_string();
                }
            }
            Some('$') => {
                // Vim: a count moves down (count - 1) lines first, THEN to the
                // end of THAT line — `2$` is not "end of the current line".
                let count = self.take_count();
                let max_line = self.buffer().len_lines().saturating_sub(1);
                let line = (self.view().cursor.line + count - 1).min(max_line);
                self.view_mut().cursor.line = line;
                // `$` itself still lands on the last character even under
                // `'virtualedit'` "all"/"onemore" (verified against `nvim
                // --headless`: `$` alone stays put, only a *subsequent*
                // motion like `l` goes past it) — the bonus column belongs
                // to `move_right`, not here.
                self.view_mut().cursor.col = self.get_max_cursor_col(line);
                self.curswant = Some(CURSWANT_EOL);
            }
            Some('x') => {
                let count = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                // `line_len_chars` counts the trailing '\n' as part of the line,
                // so an empty line (content just "\n") reports len 1 — exclude
                // the newline itself so `x` on an empty line is a no-op instead
                // of deleting the newline and joining with the next line.
                let raw_line_len = self.buffer().line_len_chars(line);
                let has_newline = raw_line_len > 0
                    && self.buffer().content.line(line).chars().last() == Some('\n');
                let content_len = if has_newline {
                    raw_line_len - 1
                } else {
                    raw_line_len
                };
                if content_len > col {
                    let char_idx = self.buffer().line_to_char(line) + col;
                    // Calculate how many chars we can actually delete
                    let line_end = self.buffer().line_to_char(line) + content_len;
                    // Counted in cursor cells, not raw codepoints:
                    // `x` on a combining-mark cluster deletes the whole
                    // cluster as one cell, matching `nvim`.
                    let to_delete = self.cluster_chars_len(char_idx, count, line_end);

                    if to_delete > 0 && char_idx < self.buffer().len_chars() {
                        // Save deleted chars to register (characterwise)
                        let deleted_chars: String = self
                            .buffer()
                            .content
                            .slice(char_idx..char_idx + to_delete)
                            .chars()
                            .collect();
                        let reg = self.active_register();
                        self.set_delete_register(reg, deleted_chars, false);
                        self.clear_selected_register();

                        self.start_undo_group();
                        self.delete_with_undo(char_idx, char_idx + to_delete);
                        self.finish_undo_group();
                        self.clamp_cursor_col();
                        *changed = true;
                    }
                }
            }
            Some('X') => {
                // X: delete character(s) before cursor (like Backspace in normal mode)
                let count = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                if col > 0 {
                    let to_delete = count.min(col);
                    let line_start = self.buffer().line_to_char(line);
                    let char_idx = line_start + col - to_delete;
                    let deleted_chars: String = self
                        .buffer()
                        .content
                        .slice(char_idx..char_idx + to_delete)
                        .chars()
                        .collect();
                    let reg = self.active_register();
                    self.set_delete_register(reg, deleted_chars, false);
                    self.clear_selected_register();

                    self.start_undo_group();
                    self.delete_with_undo(char_idx, char_idx + to_delete);
                    self.finish_undo_group();
                    self.view_mut().cursor.col = col - to_delete;
                    *changed = true;
                }
            }
            Some('w') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_word_forward();
                }
            }
            Some('W') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_bigword_forward();
                }
            }
            Some('b') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_word_backward();
                }
            }
            Some('B') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_bigword_backward();
                }
            }
            Some('e') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_word_end();
                }
            }
            Some('E') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_bigword_end();
                }
            }
            Some('H') => {
                // H: jump to line [count] from top of visible screen, kept
                // at least 'scrolloff' lines from the top.
                let count = self.take_count().max(1);
                let target = self.screen_top_target(count);
                self.push_jump_location();
                self.land_line_jump_cursor(target);
            }
            Some('M') => {
                // M: jump to the middle of the lines actually visible.
                // Unlike H/L, M ignores 'scrolloff' — and its count
                // (`:h M`), but the count must still be consumed or it leaks
                // into the next command.
                let _ = self.take_count();
                let mid = self.middle_visible_line();
                self.push_jump_location();
                self.land_line_jump_cursor(mid);
            }
            Some('L') => {
                // L: jump to line [count] from bottom of visible screen,
                // kept at least 'scrolloff' lines from the bottom.
                let count = self.take_count().max(1);
                let target = self.screen_bottom_target(count);
                self.push_jump_location();
                self.land_line_jump_cursor(target);
            }
            Some('R') => {
                // R: enter Replace mode
                self.start_undo_group();
                self.insert_text_buffer.clear();
                self.replace_overwritten.clear();
                self.replace_repeat_count = self.take_count().max(1);
                self.mode = Mode::Replace;
                self.count = None;
            }
            Some('(') => {
                // (: backward sentence. Only pushes a jump when the sentence start
                // lands on a different line — verified against real Neovim, same rule
                // as `%`.
                let count = self.take_count();
                let pre_cursor = self.view().cursor;
                for _ in 0..count {
                    self.move_sentence_backward();
                }
                self.record_jump_from(pre_cursor);
            }
            Some(')') => {
                // ): forward sentence — see `(` above for the same-line gate.
                let count = self.take_count();
                let pre_cursor = self.view().cursor;
                for _ in 0..count {
                    self.move_sentence_forward();
                }
                self.record_jump_from(pre_cursor);
            }
            Some('f') => {
                self.pending_key = Some('f');
            }
            Some('F') => {
                self.pending_key = Some('F');
            }
            Some('t') => {
                self.pending_key = Some('t');
            }
            Some('T') => {
                self.pending_key = Some('T');
            }
            Some('r') => {
                self.pending_key = Some('r');
            }
            Some(';') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.repeat_find(false);
                }
            }
            Some(',') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.repeat_find(true);
                }
            }
            Some('{') => {
                let count = self.take_count();
                self.push_jump_location();
                for _ in 0..count {
                    self.move_paragraph_backward();
                }
            }
            Some('}') => {
                let count = self.take_count();
                self.push_jump_location();
                for _ in 0..count {
                    self.move_paragraph_forward();
                }
            }
            Some('d') => {
                // 'd' can be both operator (dw) and motion (dd)
                // Save count as operator_count so 2d3w = 6w (count multiplication)
                self.operator_count = self.count.take();
                self.pending_operator = Some('d');
            }
            Some('D') => {
                let count = self.take_count();
                self.start_undo_group();
                // D with count deletes from cursor to end of line, then (count-1) full lines below
                self.delete_to_end_of_line_with_count(count, changed);
                self.finish_undo_group();
            }
            Some('c') => {
                // 'c' operator (change) - delete then enter insert mode
                self.operator_count = self.count.take();
                self.pending_operator = Some('c');
            }
            Some('C') => {
                // C: delete from cursor to end of line, enter insert mode.
                // Save cursor col before delete — clamp_cursor_col will pull
                // it left, but for C we need to insert at the original position.
                let count = self.take_count();
                let saved_col = self.view().cursor.col;
                self.start_undo_group();
                self.delete_to_end_of_line_with_count(count, changed);
                self.view_mut().cursor.col = saved_col;
                self.insert_text_buffer.clear();
                self.mode = Mode::Insert;
                self.count = None;
                // Don't finish_undo_group here - let insert mode do it
            }
            Some('s') => {
                // s: substitute char (delete char under cursor, enter insert mode)
                let count = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let max_col = self.get_max_cursor_col(line);
                if max_col > 0 || self.buffer().line_len_chars(line) > 0 {
                    let char_idx = self.buffer().line_to_char(line) + col;
                    let line_end =
                        self.buffer().line_to_char(line) + self.buffer().line_len_chars(line);
                    let available = line_end - char_idx;
                    let to_delete = count.min(available);

                    if to_delete > 0 && char_idx < self.buffer().len_chars() {
                        let deleted_chars: String = self
                            .buffer()
                            .content
                            .slice(char_idx..char_idx + to_delete)
                            .chars()
                            .collect();
                        let reg = self.active_register();
                        self.set_delete_register(reg, deleted_chars, false);
                        self.clear_selected_register();

                        self.start_undo_group();
                        self.delete_with_undo(char_idx, char_idx + to_delete);
                        *changed = true;
                    } else {
                        self.start_undo_group();
                    }
                } else {
                    self.start_undo_group();
                }
                self.insert_text_buffer.clear();
                self.mode = Mode::Insert;
                self.count = None;
            }
            Some('S') => {
                // S: substitute line (delete entire line content, enter insert mode)
                // With auto_indent, preserve the leading whitespace (Vim behavior).
                let count = self.take_count();
                let start_line = self.view().cursor.line;
                let _end_line = (start_line + count).min(self.buffer().len_lines());

                // Capture indent before deletion
                let indent = if self.settings.auto_indent {
                    self.get_line_indent_str(start_line)
                } else {
                    String::new()
                };

                self.start_undo_group();

                // Delete content of lines but keep one line structure
                for i in 0..count {
                    let line_idx = start_line + i;
                    if line_idx >= self.buffer().len_lines() {
                        break;
                    }

                    let line_start = self.buffer().line_to_char(line_idx);
                    let line_len = self.buffer().line_len_chars(line_idx);
                    let line_content = self.buffer().content.line(line_idx);

                    // Calculate what to delete (exclude trailing newline)
                    let delete_end = if line_content.chars().last() == Some('\n') && line_len > 0 {
                        line_start + line_len - 1
                    } else {
                        line_start + line_len
                    };

                    if line_start < delete_end {
                        let deleted: String = self
                            .buffer()
                            .content
                            .slice(line_start..delete_end)
                            .chars()
                            .collect();
                        // `S` register content is linewise (`:h registers`) — same as `cc`:
                        // even though the buffer edit only clears the line's content and
                        // leaves the newline in place, a subsequent `P` must paste the yanked
                        // text back as a whole line above the cursor, not inline.
                        let reg = self.active_register();
                        self.set_delete_register(reg, format!("{}\n", deleted), true);
                        self.clear_selected_register();

                        self.delete_with_undo(line_start, delete_end);
                        *changed = true;
                        break; // After first deletion, line indices change
                    }
                }

                // Re-insert preserved indent
                if !indent.is_empty() {
                    let line_start = self.buffer().line_to_char(start_line);
                    self.insert_with_undo(line_start, &indent);
                }

                self.view_mut().cursor.col = indent.len();
                self.insert_text_buffer.clear();
                self.mode = Mode::Insert;
                self.count = None;
            }
            Some('K') => {
                // K: Show editor hover popup at cursor (diagnostics + LSP hover)
                self.trigger_editor_hover_at_cursor();
            }
            Some('g') => {
                self.pending_key = Some('g');
            }
            Some(']') => {
                self.pending_key = Some(']');
            }
            Some('[') => {
                self.pending_key = Some('[');
            }
            Some('z') => {
                // Fold + scroll commands
                self.pending_key = Some('z');
                self.message =
                    "z: a/o/c=fold  M=closeAll  R=openAll  d/D=del  f=create  j/k=nav  z/t/b=scroll  h/l=hscroll"
                        .to_string();
            }
            Some('m') => {
                // Set mark: m{a-z}
                self.pending_key = Some('m');
            }
            Some('\'') => {
                // Jump to mark line: '{a-z}
                self.pending_key = Some('\'');
            }
            Some('`') => {
                // Jump to exact mark position: `{a-z}
                self.pending_key = Some('`');
            }
            Some('G') => {
                self.push_jump_location();
                let target_line = if self.peek_count().is_some() {
                    // Count provided: go to line N (1-indexed)
                    let count = self.take_count();
                    (count - 1).min(self.buffer().len_lines().saturating_sub(1))
                } else {
                    // No count: go to last line
                    self.buffer().len_lines().saturating_sub(1)
                };
                self.land_line_jump_cursor(target_line);
            }
            Some('~') => {
                // Toggle case of char(s) under cursor
                let count = self.take_count();
                self.toggle_case_at_cursor(count, changed);
            }
            Some('J') => {
                // Join lines
                let count = self.take_count().max(1);
                self.push_jump_location();
                self.join_lines(count, changed);
            }
            Some('*') => {
                // Search forward for word under cursor
                let count = self.take_count();
                self.push_jump_location();
                self.search_word_under_cursor(true);
                for _ in 1..count {
                    self.search_next();
                }
            }
            Some('#') => {
                // Search backward for word under cursor
                let count = self.take_count();
                self.push_jump_location();
                self.search_word_under_cursor(false);
                for _ in 1..count {
                    self.search_prev();
                }
            }
            Some('>') => {
                // > operator: set pending for >>
                self.operator_count = self.count.take();
                self.pending_operator = Some('>');
            }
            Some('<') => {
                // < operator: set pending for <<
                self.operator_count = self.count.take();
                self.pending_operator = Some('<');
            }
            Some('=') => {
                // = operator: auto-indent (== indents current line)
                self.operator_count = self.count.take();
                self.pending_operator = Some('=');
            }
            Some('!') => {
                // ! operator: filter through external command
                self.operator_count = self.count.take();
                self.pending_operator = Some('!');
            }
            Some('u') => {
                // `[count]u` undoes `count` changes (`:h u`), not just one —
                // stop early if we run out of history rather than looping
                // past the oldest change.
                let count = self.take_count();
                for _ in 0..count {
                    if !self.undo() {
                        break;
                    }
                }
                self.refresh_md_previews();
            }
            Some('U') => {
                *changed = self.undo_line();
            }
            Some('.') => {
                // Repeat last change. A count given here *replaces* the
                // original command's count (`:h .`) — so we must distinguish
                // "no count typed" from "count of 1 typed", which is why we
                // peek before consuming rather than trusting `take_count()`'s
                // 1-as-sentinel default.
                let override_count = self.peek_count();
                self.take_count();
                self.repeat_last_change(override_count, changed);
            }
            Some('y') => {
                self.operator_count = self.count.take();
                self.pending_operator = Some('y');
            }
            Some('Y') => {
                let count = self.take_count();
                self.yank_lines(count);
            }
            Some('p') => {
                let count = self.take_count();
                self.paste_after(count, changed);
            }
            Some('P') => {
                let count = self.take_count();
                self.paste_before(count, changed);
            }
            Some('q') => {
                // If already recording, stop recording
                if self.macro_recording.is_some() {
                    self.stop_macro_recording();
                    return EngineAction::None;
                }

                // Otherwise, start pending key for register selection
                self.pending_key = Some('q');
            }
            Some('@') => {
                // Start pending key for register selection (@ + register)
                // @@ is handled in handle_pending_key
                self.pending_key = Some('@');
            }
            Some('"') => {
                self.pending_key = Some('"');
            }
            Some('n') => {
                let count = self.take_count();
                self.push_jump_location();
                for _ in 0..count {
                    match self.search_direction {
                        SearchDirection::Forward => self.search_next(),
                        SearchDirection::Backward => self.search_prev(),
                    }
                }
            }
            Some('N') => {
                let count = self.take_count();
                self.push_jump_location();
                for _ in 0..count {
                    match self.search_direction {
                        SearchDirection::Forward => self.search_prev(),
                        SearchDirection::Backward => self.search_next(),
                    }
                }
            }
            Some('v') => {
                self.set_mode(Mode::Visual);
                self.visual_anchor = Some(self.view().cursor);
            }
            Some('V') => {
                let count = self.take_count();
                self.set_mode(Mode::VisualLine);
                self.visual_anchor = Some(self.view().cursor);
                // Count extends selection: 2V selects 2 lines (current + 1 below)
                if count > 1 {
                    let target = (self.view().cursor.line + count - 1)
                        .min(self.buffer().len_lines().saturating_sub(1));
                    self.view_mut().cursor.line = target;
                }
            }
            Some('%') => {
                let pre_line = self.view().cursor.line;
                let is_bracket_match = self.peek_count().is_none();
                if !is_bracket_match {
                    // N% — go to N% of file
                    let pct = self.take_count().min(100);
                    let total = self.buffer().len_lines();
                    let target = if total == 0 {
                        0
                    } else {
                        ((total.saturating_sub(1)) * pct) / 100
                    };
                    self.push_jump_location();
                    self.view_mut().cursor.line = target;
                    let fnb = self.first_non_blank_col(target);
                    self.view_mut().cursor.col = fnb;
                    // `N%` scrolls like any other jump — minimally, via the
                    // `ensure_cursor_visible()` call `handle_key` already makes after
                    // dispatch: verified against real interactive Neovim — a 50%-of-60-lines
                    // jump lands the target line at the *bottom* of the window, not
                    // centered.
                } else {
                    // `%` always moves the `` ` `` pcmark, but only appends to the
                    // persistent jumplist when the matched bracket is on a DIFFERENT line
                    // — verified against real Neovim: `getjumplist()` stays empty for a
                    // same-line match, yet `` `` `` still returns to the pre-`%` column.
                    let pre_cursor = self.view().cursor;
                    self.move_to_matching_bracket();
                    self.record_jump_from(pre_cursor);
                }
                // Center viewport when a matched bracket is far from the
                // current view, so it's clearly visible (like search `n`).
                // Only applies to bracket matching — `N%` (above) uses the
                // normal minimal-scroll jump behavior instead.
                let post_line = self.view().cursor.line;
                let vp = self.view().viewport_lines;
                if is_bracket_match && vp > 0 && pre_line.abs_diff(post_line) > vp / 2 {
                    self.scroll_cursor_center();
                }
            }
            Some(':') => {
                self.mode = Mode::Command;
                self.command_buffer.clear();
                self.command_cursor = 0;
                // A count typed before `:` pre-fills the command line with a
                // range of that many lines starting at the cursor
                // (`:h cmdline-ranges`): `3:` -> `:.,.+2`, `1:` -> `:.,.`.
                if let Some(n) = self.count.take() {
                    self.command_buffer = if n > 1 {
                        format!(".,.+{}", n - 1)
                    } else {
                        ".,.".to_string()
                    };
                    self.command_cursor = self.command_buffer.chars().count();
                }
                // `.take()` above already leaves `self.count` as `None`
                // whether or not a count was present.
            }
            Some('/') => {
                self.mode = Mode::Search;
                self.command_buffer.clear();
                self.command_cursor = 0;
                self.search_direction = SearchDirection::Forward;
                self.search_start_cursor = Some(self.view().cursor);
                // `3/foo` jumps to the third match — keep the count for submit.
                self.search_pending_count = self.take_count();
            }
            Some('?') => {
                self.mode = Mode::Search;
                self.command_buffer.clear();
                self.command_cursor = 0;
                self.search_direction = SearchDirection::Backward;
                self.search_start_cursor = Some(self.view().cursor);
                // `3?foo` jumps to the third match backwards.
                self.search_pending_count = self.take_count();
            }
            _ => match key_name {
                "Escape" => {
                    // Clear count, pending key, and any extra cursors in normal mode
                    self.count = None;
                    self.operator_count = None;
                    self.pending_key = None;
                    self.view_mut().extra_cursors.clear();
                    // Clear search highlights (like :noh)
                    if !self.search_matches.is_empty() {
                        self.search_matches.clear();
                        self.search_index = None;
                    }
                }
                "Return" | "KP_Enter" => {
                    // <CR> as a motion: identical to `+` — first non-blank of
                    // the line `count` lines down (:help <CR>).
                    let count = self.take_count();
                    let max_line = self.buffer().len_lines().saturating_sub(1);
                    let target = (self.view().cursor.line + count).min(max_line);
                    self.view_mut().cursor.line = target;
                    self.view_mut().cursor.col = self.first_non_blank_col(target);
                }
                "Left" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_left_whichwrap('<');
                    }
                }
                "Down" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_down();
                    }
                }
                "Up" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_up();
                    }
                }
                "Right" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_right_whichwrap('>');
                    }
                }
                // `:h 'whichwrap'`: `<BS>`/`<Space>` as Normal-mode motions
                // (`b`/`s` tokens — the *default* `'whichwrap'` value, so these wrap
                // into the previous/next line out of the box).
                "BackSpace" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_left_whichwrap('b');
                    }
                }
                // Both spellings: real key events use "Space" (see
                // `tui_main::shell_app`'s `Key::Char(' ')` mapping) but
                // `encode_keypress`/`decode_keypress` and existing tests
                // also use lowercase "space" interchangeably.
                "space" | "Space" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_right_whichwrap('s');
                    }
                }
                "Home" => self.view_mut().cursor.col = 0,
                "End" => {
                    let line = self.view().cursor.line;
                    self.view_mut().cursor.col = self.get_max_cursor_col(line);
                }
                // Tab = Ctrl-I in terminals (same byte 0x09); both advance the jump list
                "Tab" => self.jump_list_forward(),
                // F1: open command palette
                "F1" => {
                    self.open_picker(PickerSource::Commands);
                    return EngineAction::None;
                }
                // F5/F9/F10/F11 handled globally before mode dispatch.
                "F6" => {
                    let _ = self.execute_command("pause");
                }
                _ => {}
            },
        }
        EngineAction::None
    }

    pub(crate) fn handle_pending_key(
        &mut self,
        pending: char,
        key_name: &str,
        unicode: Option<char>,
        changed: &mut bool,
    ) -> EngineAction {
        match pending {
            'g' => match unicode {
                Some('g') => {
                    if let Some(op) = self.pending_operator.take() {
                        // dgg/ygg/cgg/zfgg etc: linewise operator to target line
                        self.operator_count = None;
                        let count = self.count.take();
                        let target_line = count
                            .map(|n| {
                                n.saturating_sub(1)
                                    .min(self.buffer().len_lines().saturating_sub(1))
                            })
                            .unwrap_or(0);
                        let current_line = self.view().cursor.line;
                        let (start, end) = if target_line <= current_line {
                            (target_line, current_line)
                        } else {
                            (current_line, target_line)
                        };
                        if op == 'Z' {
                            // zfgg: fold from cursor to target
                            if end > start {
                                self.cmd_fold_create(start, end);
                            }
                        } else {
                            self.apply_linewise_operator(op, start, end, changed);
                        }
                    } else {
                        self.push_jump_location();
                        let target_line = if self.peek_count().is_some() {
                            let count = self.take_count();
                            (count - 1).min(self.buffer().len_lines().saturating_sub(1))
                        } else {
                            0
                        };
                        // `gg`, like `G`/`H`/`M`/`L`, is `curswant`-preserving (see
                        // `land_line_jump_cursor`'s own doc comment). `'startofline'`
                        // (`Settings::startofline`) is OFF by default (Neovim's default; Vim's
                        // is ON), so out of the box `gg` never jumps to column 0/first-non-blank;
                        // it keeps the remembered desired column (clamped to the target line's
                        // length), and that column survives even an intervening jump through a
                        // shorter line.
                        self.land_line_jump_cursor(target_line);
                    }
                }
                Some('e') => {
                    if let Some(op) = self.pending_operator.take() {
                        // dge: delete backward to end of previous word (charwise)
                        let count = self.take_count();
                        let start_pos = self.buffer().line_to_char(self.view().cursor.line)
                            + self.view().cursor.col;
                        for _ in 0..count {
                            self.move_word_end_backward();
                        }
                        let end_pos = self.buffer().line_to_char(self.view().cursor.line)
                            + self.view().cursor.col;
                        if end_pos < start_pos {
                            // Include the character at end_pos: ge is naturally
                            // inclusive of its landing character (:help ge), so
                            // `v`-forcing must shrink this range, not grow it
                            self.apply_charwise_operator_inclusive(
                                op,
                                end_pos,
                                start_pos + 1,
                                changed,
                            );
                        }
                    } else {
                        let count = self.take_count();
                        for _ in 0..count {
                            self.move_word_end_backward();
                        }
                    }
                }
                Some('E') => {
                    if let Some(op) = self.pending_operator.take() {
                        // dgE: delete backward to end of previous WORD (charwise)
                        let count = self.take_count();
                        let start_pos = self.buffer().line_to_char(self.view().cursor.line)
                            + self.view().cursor.col;
                        for _ in 0..count {
                            self.move_bigword_end_backward();
                        }
                        let end_pos = self.buffer().line_to_char(self.view().cursor.line)
                            + self.view().cursor.col;
                        if end_pos < start_pos {
                            // gE is naturally inclusive too (:help gE), same as
                            // ge above.
                            self.apply_charwise_operator_inclusive(
                                op,
                                end_pos,
                                start_pos + 1,
                                changed,
                            );
                        }
                    } else {
                        let count = self.take_count();
                        for _ in 0..count {
                            self.move_bigword_end_backward();
                        }
                    }
                }
                Some('_') => {
                    // g_: last non-blank character of line (count: Nth line below)
                    if let Some(op) = self.pending_operator.take() {
                        // dg_: delete to the last non-blank character. This arm now handles
                        // `pending_operator`.
                        let count = self.take_count();
                        let start_cursor = self.view().cursor;
                        let start_pos =
                            self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
                        let line = (start_cursor.line + count - 1)
                            .min(self.buffer().len_lines().saturating_sub(1));
                        let end_pos =
                            self.buffer().line_to_char(line) + self.last_non_blank_col(line);
                        // g_ is inclusive of its landing character (:help
                        // g_); swap the endpoints when the cursor starts past
                        // the last non-blank (e.g. sitting in trailing
                        // whitespace), same as the `ge`/`gE` arms above. In
                        // that swapped case `lo` is `end_pos`, not
                        // `start_pos` — the cursor must land on `lo`, not
                        // unconditionally back on `start_cursor`, or a `dg_`
                        // from mid-trailing-whitespace leaves the cursor one
                        // column right of where Neovim puts it.
                        let (lo, hi) = if end_pos >= start_pos {
                            (start_pos, end_pos)
                        } else {
                            (end_pos, start_pos)
                        };
                        let lo_line = self.buffer().content.char_to_line(lo);
                        let lo_col = lo - self.buffer().line_to_char(lo_line);
                        self.view_mut().cursor = Cursor {
                            line: lo_line,
                            col: lo_col,
                        };
                        let hi = (hi + 1).min(self.buffer().len_chars());
                        self.apply_charwise_operator_inclusive(op, lo, hi, changed);
                    } else {
                        let count = self.take_count();
                        let line = (self.view().cursor.line + count - 1)
                            .min(self.buffer().len_lines().saturating_sub(1));
                        self.view_mut().cursor.line = line;
                        self.view_mut().cursor.col = self.last_non_blank_col(line);
                    }
                }
                Some('*') => {
                    // g*: forward search for word under cursor (no word boundaries)
                    let count = self.take_count();
                    self.push_jump_location();
                    self.search_word_under_cursor_partial(true);
                    for _ in 1..count {
                        self.search_next();
                    }
                }
                Some('#') => {
                    // g#: backward search for word under cursor (no word boundaries)
                    let count = self.take_count();
                    self.push_jump_location();
                    self.search_word_under_cursor_partial(false);
                    for _ in 1..count {
                        self.search_prev();
                    }
                }
                Some('J') => {
                    // gJ: join lines without inserting space
                    let count = self.take_count().max(1);
                    self.push_jump_location();
                    self.join_lines_no_space(count, changed);
                }
                Some('f') => {
                    // gf: open file path under cursor
                    if let Some(path) = self.file_path_under_cursor() {
                        let abs_path = self.resolve_path_arg(&path.to_string_lossy());
                        return EngineAction::OpenFile(abs_path);
                    } else {
                        self.message = "No file path under cursor".to_string();
                    }
                }
                Some('F') => {
                    // gF: open file under cursor + jump to line number
                    if let Some((path, line_num)) = self.file_path_and_line_under_cursor() {
                        let abs_path = self.resolve_path_arg(&path.to_string_lossy());
                        match self.open_file_with_mode(
                            &abs_path,
                            crate::core::engine::OpenMode::Permanent,
                        ) {
                            Ok(()) => {
                                if let Some(n) = line_num {
                                    let target = n.saturating_sub(1); // 1-based → 0-based
                                    let max = self.buffer().len_lines().saturating_sub(1);
                                    self.view_mut().cursor.line = target.min(max);
                                    let fnb = self.first_non_blank_col(target.min(max));
                                    self.view_mut().cursor.col = fnb;
                                    self.scroll_cursor_center();
                                }
                            }
                            Err(e) => self.message = e,
                        }
                    } else {
                        self.message = "No file path under cursor".to_string();
                    }
                }
                Some('t') => {
                    if let Some(n) = self.count {
                        // Ngt → go to tab N (1-based, like Vim)
                        // Clamp to last tab if N exceeds tab count.
                        let total = self.active_group().tabs.len();
                        let idx = if n >= total {
                            total.saturating_sub(1)
                        } else {
                            n.saturating_sub(1)
                        };
                        self.goto_tab(idx);
                        self.count = None;
                    } else {
                        self.next_tab();
                    }
                }
                Some('T') => {
                    self.prev_tab();
                }
                Some('\t') => {
                    // g<Tab>: jump to last-accessed tab
                    self.goto_last_accessed_tab();
                }
                None if key_name == "Tab" => {
                    // g<Tab> via feed_keys (unicode is None for special keys)
                    self.goto_last_accessed_tab();
                }
                Some('s') => {
                    return self.cmd_git_stage_hunk();
                }
                Some('d') => {
                    // gd: go to local declaration — pure motion, no LSP
                    // involved (:h gd). See `Engine::cmd_gd`.
                    self.cmd_gd();
                }
                Some('D') => {
                    self.open_diff_peek();
                }
                Some('h') => {
                    // gh: show editor hover popup at cursor position
                    self.trigger_editor_hover_at_cursor();
                }
                Some('r') => {
                    self.push_jump_location();
                    self.lsp_request_references();
                }
                Some('i') => {
                    // gi: go to last insert position and enter Insert mode
                    if let Some((line, col)) = self.last_insert_pos {
                        let max_line = self.buffer().len_lines().saturating_sub(1);
                        let target_line = line.min(max_line);
                        self.view_mut().cursor.line = target_line;
                        let line_len = self.buffer().line_len_chars(target_line);
                        let max_col = if line_len > 0 { line_len - 1 } else { 0 };
                        self.view_mut().cursor.col = col.min(max_col);
                        // Undo group must start after the cursor moves to the
                        // last-insert position: `cursor_before` is what `u`
                        // restores to, and that must be the `gi` target, not
                        // wherever Normal mode left the cursor.
                        self.start_undo_group();
                        self.mode = Mode::Insert;
                        self.insert_text_buffer.clear();
                    } else {
                        // No previous insert position: just enter Insert mode
                        self.start_undo_group();
                        self.mode = Mode::Insert;
                        self.insert_text_buffer.clear();
                    }
                }
                Some('y') => {
                    self.push_jump_location();
                    self.lsp_request_type_definition();
                }
                Some('j') => {
                    // gj: move down one visual row (stays in wrapped line when possible)
                    let count = self.take_count().max(1);
                    for _ in 0..count {
                        self.move_visual_down();
                    }
                }
                Some('k') => {
                    // gk: move up one visual row (stays in wrapped line when possible)
                    let count = self.take_count().max(1);
                    for _ in 0..count {
                        self.move_visual_up();
                    }
                }
                Some('0') => {
                    // g0: start of screen line
                    self.move_screen_line_start();
                }
                Some('^') => {
                    // g^: first non-blank on screen line
                    self.move_screen_line_first_non_blank();
                }
                Some('$') => {
                    // g$: end of screen line
                    self.move_screen_line_end();
                }
                Some('~') => {
                    if self.pending_operator == Some('~') {
                        // g~g~: doubled operator — apply linewise (same as g~~)
                        let count = self.take_count();
                        let mut changed = false;
                        self.apply_linewise_operator(
                            '~',
                            self.view().cursor.line,
                            self.view().cursor.line + count.max(1) - 1,
                            &mut changed,
                        );
                        self.pending_operator = None;
                    } else {
                        // g~{motion}: toggle case operator
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('~');
                    }
                }
                Some('u') => {
                    if self.pending_operator == Some('u') {
                        // gugu: doubled operator — apply linewise (same as guu)
                        let count = self.take_count();
                        let mut changed = false;
                        self.apply_linewise_operator(
                            'u',
                            self.view().cursor.line,
                            self.view().cursor.line + count.max(1) - 1,
                            &mut changed,
                        );
                        self.pending_operator = None;
                    } else {
                        // gu{motion}: lowercase operator
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('u');
                    }
                }
                Some('U') => {
                    if self.pending_operator == Some('U') {
                        // gUgU: doubled operator — apply linewise (same as gUU)
                        let count = self.take_count();
                        let mut changed = false;
                        self.apply_linewise_operator(
                            'U',
                            self.view().cursor.line,
                            self.view().cursor.line + count.max(1) - 1,
                            &mut changed,
                        );
                        self.pending_operator = None;
                    } else {
                        // gU{motion}: uppercase operator
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('U');
                    }
                }
                Some('n') => {
                    // gn: enter visual mode selecting next search match
                    // If an operator was saved (cgn), apply it; otherwise just select
                    let op = self.pending_operator.take();
                    self.cmd_gn(op, false, changed);
                }
                Some('N') => {
                    // gN: enter visual mode selecting previous search match
                    let op = self.pending_operator.take();
                    self.cmd_gn(op, true, changed);
                }
                Some('p') => {
                    // gp: paste after, leave cursor after pasted text
                    let count = self.take_count();
                    self.paste_after_cursor_after(count, changed);
                }
                Some('P') => {
                    // gP: paste before, leave cursor after pasted text
                    let count = self.take_count();
                    self.paste_before_cursor_after(count, changed);
                }
                Some('v') => {
                    // gv: reselect last visual selection
                    if let (Some(anchor), Some(cursor)) =
                        (self.last_visual_anchor, self.last_visual_cursor)
                    {
                        let mode = self.last_visual_mode;
                        self.mode = mode;
                        self.visual_anchor = Some(anchor);
                        self.view_mut().cursor = cursor;
                    }
                }
                Some(';') => {
                    // g;: jump to previous change position
                    if self.change_list.is_empty() {
                        self.message = "Change list is empty".to_string();
                    } else if self.change_list_pos == 0 {
                        self.message = "Already at oldest change".to_string();
                    } else {
                        self.change_list_pos -= 1;
                        let (line, col) = self.change_list[self.change_list_pos];
                        let max_line = self.buffer().len_lines().saturating_sub(1);
                        self.view_mut().cursor.line = line.min(max_line);
                        self.view_mut().cursor.col = col;
                        self.clamp_cursor_col();
                    }
                }
                Some(',') => {
                    // g,: jump to next (newer) change position. Symmetric with g; above:
                    // g; decrements-then-looks-up, so g, must increment-then-look-up too,
                    // or it just re-visits the entry the last g; already landed on instead
                    // of advancing past it.
                    if self.change_list.is_empty() {
                        self.message = "Change list is empty".to_string();
                    } else if self.change_list_pos + 1 >= self.change_list.len() {
                        self.message = "Already at newest change".to_string();
                    } else {
                        self.change_list_pos += 1;
                        let (line, col) = self.change_list[self.change_list_pos];
                        let max_line = self.buffer().len_lines().saturating_sub(1);
                        self.view_mut().cursor.line = line.min(max_line);
                        self.view_mut().cursor.col = col;
                        self.clamp_cursor_col();
                    }
                }
                Some('m') => {
                    // gm: go to middle of screen line. The count is ignored,
                    // but it must still be CONSUMED or it leaks into the next
                    // command.
                    self.take_count();
                    let vp_cols = self.view().viewport_cols;
                    let mid = vp_cols / 2;
                    self.view_mut().cursor.col = mid;
                    self.clamp_cursor_col();
                }
                Some('M') => {
                    // gM: go to the character `count` percent into the line, defaulting to
                    // 50 — i.e. the middle (`:h gM`). The count is no longer ignored.
                    let pct = self.peek_count().filter(|n| *n <= 100).unwrap_or(50);
                    self.take_count();
                    let line = self.view().cursor.line;
                    let len = self.line_text_len(line);
                    self.view_mut().cursor.col = len * pct / 100;
                    self.clamp_cursor_col();
                }
                Some('a') => {
                    // ga: print ASCII value of character under cursor
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let char_idx = self.buffer().line_to_char(line) + col;
                    if char_idx < self.buffer().content.len_chars() {
                        let ch = self.buffer().content.char(char_idx);
                        let code = ch as u32;
                        // Neovim spells this "Octal", not "Oct" —
                        // verified against a live `nvim --headless -u NONE`
                        // `msg_show` event for `ga`.
                        self.message = format!(
                            "<{}>  {},  Hex {:02x},  Octal {:03o}",
                            ch, code, code, code
                        );
                    }
                }
                Some('8') => {
                    // g8: print UTF-8 byte sequence of character under cursor
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let char_idx = self.buffer().line_to_char(line) + col;
                    if char_idx < self.buffer().content.len_chars() {
                        let ch = self.buffer().content.char(char_idx);
                        let mut buf = [0u8; 4];
                        let encoded = ch.encode_utf8(&mut buf);
                        let hex: Vec<String> =
                            encoded.bytes().map(|b| format!("{:02x}", b)).collect();
                        self.message = hex.join(" ");
                    }
                }
                Some('I') => {
                    // gI: insert at column 0 (unlike I which goes to first non-blank)
                    self.view_mut().cursor.col = 0;
                    self.mode = Mode::Insert;
                    self.insert_text_buffer.clear();
                    self.start_undo_group();
                }
                Some('&') => {
                    // g&: repeat last substitution on all lines, keeping flags
                    if let Some((pat, rep, flags)) = self.last_substitute.clone() {
                        let last = self.buffer().len_lines().saturating_sub(1) as isize;
                        self.run_substitute(Some((0, last)), &pat, Some(&rep), &flags);
                        *changed = true;
                    } else {
                        self.message = "E33: No previous substitute regular expression".to_string();
                    }
                }
                Some('+') => {
                    // g+: go to newer text state (chronological)
                    let count = self.take_count();
                    for _ in 0..count {
                        if !self.g_later() {
                            break;
                        }
                    }
                    *changed = true;
                }
                Some('-') => {
                    // g-: go to older text state (chronological)
                    let count = self.take_count();
                    for _ in 0..count {
                        if !self.g_earlier() {
                            break;
                        }
                    }
                    *changed = true;
                }
                Some('o') => {
                    // go: go to byte N in the buffer (1-indexed, like Vim)
                    let byte_n = self.take_count().saturating_sub(1);
                    let char_offset = self.buffer().content.try_byte_to_char(byte_n).unwrap_or(0);
                    let line = self.buffer().content.char_to_line(char_offset);
                    let line_start = self.buffer().line_to_char(line);
                    self.view_mut().cursor.line = line;
                    self.view_mut().cursor.col = char_offset - line_start;
                    self.clamp_cursor_col();
                }
                Some('x') => {
                    // gx: open the word/URL under cursor externally. No `is_safe_url`
                    // gate here, deliberately: `word_under_cursor` only ever returns a run
                    // of `'iskeyword'` characters — with the default `'iskeyword'`, `:` and
                    // `/` are never keyword characters, so a scheme like `https://…` can
                    // never survive that tokenizer intact, and an `is_safe_url` check here
                    // would reject every input and make `gx` permanently inert.
                    if let Some(word) = self.word_under_cursor() {
                        self.message = format!("Opening: {}", word);
                        self.pending_platform_actions
                            .push(PendingPlatformAction::OpenUrl(word));
                    }
                }
                Some('\'') => {
                    // g': jump to mark line WITHOUT adding to jump list
                    self.pending_key = Some('\x07'); // sentinel for g' handler
                }
                Some('`') => {
                    // g`: jump to mark position WITHOUT adding to jump list
                    self.pending_key = Some('\x08'); // sentinel for g` handler
                }
                Some('q') => {
                    if self.pending_operator == Some('q') {
                        // gqgq: doubled operator — same as gqq.
                        self.pending_operator = None;
                        let count = self.take_count().max(1);
                        let line = self.view().cursor.line;
                        self.format_lines(line, line + count - 1, changed);
                    } else {
                        // gq{motion}: format text operator
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('q');
                    }
                }
                Some('w') => {
                    if self.pending_operator == Some('Q') {
                        // gwgw: doubled operator — same as gww; `gw` keeps the
                        // cursor where it was.
                        self.pending_operator = None;
                        let count = self.take_count().max(1);
                        let line = self.view().cursor.line;
                        let saved = self.view().cursor;
                        self.format_lines(line, line + count - 1, changed);
                        self.view_mut().cursor = saved;
                        self.clamp_cursor_col();
                    } else {
                        // gw{motion}: format text, keep cursor
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('Q');
                    }
                }
                Some('R') => {
                    // gR: enter Virtual Replace mode (tab-aware overwrite)
                    self.start_undo_group();
                    self.insert_text_buffer.clear();
                    self.replace_overwritten.clear();
                    self.replace_repeat_count = self.take_count().max(1);
                    self.virtual_replace = true;
                    self.mode = Mode::Replace;
                    self.count = None;
                }
                Some('?') => {
                    if self.pending_operator == Some('R') {
                        // g?g?: doubled operator — same as g??.
                        self.pending_operator = None;
                        let count = self.take_count().max(1);
                        let line = self.view().cursor.line;
                        self.apply_linewise_operator('R', line, line + count - 1, changed);
                    } else {
                        // g?{motion}: ROT13 encode operator
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('R');
                    }
                }
                Some('@') => {
                    // g@{motion}: call user-defined operatorfunc
                    self.operator_count = self.count.take();
                    self.pending_operator = Some('@');
                }
                Some('c') => {
                    // gc: commentary — wait for next key (gcc = current line)
                    self.pending_key = Some('\x03'); // sentinel for gc handler
                }
                None if key_name == "Home" => {
                    // g<Home>: same as g0
                    self.move_screen_line_start();
                }
                None if key_name == "End" => {
                    // g<End>: same as g$
                    self.move_screen_line_end();
                }
                _ => {}
            },
            // gc pending: gcc toggles comment on current line (count-aware)
            '\x03' => {
                if let Some('c') = unicode {
                    let count = self.take_count().max(1);
                    let line = self.view().cursor.line + 1; // 1-indexed
                    self.toggle_comment(line, line + count - 1);
                    *changed = true;
                }
            }
            ']' => match unicode {
                Some('c') => self.jump_next_hunk(),
                Some('d') => self.jump_next_diagnostic(),
                Some('s') => self.jump_next_spell_error(),
                Some('p') => {
                    // ]p: paste after with indent matching current line
                    let count = self.take_count();
                    for _ in 0..count {
                        self.paste_after_adjusted_indent(changed);
                    }
                }
                Some(']') => {
                    // ]]: jump to next section ('{' in column 0)
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_section_forward(false);
                    }
                }
                Some('[') => {
                    // ][: jump to next section end ('}' in column 0)
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_section_forward(true);
                    }
                }
                Some('m') => {
                    // ]m: jump to next method start
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_method_start_forward();
                    }
                }
                Some('M') => {
                    // ]M: jump to next method end
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_method_end_forward();
                    }
                }
                Some('}') => {
                    // ]}: jump to next unmatched '}'
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_unmatched_forward('{', '}');
                    }
                }
                Some(')') => {
                    // ]): jump to next unmatched ')'
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_unmatched_forward('(', ')');
                    }
                }
                Some('z') => {
                    // ]z: move to end of current open fold. Uses the *defined* fold
                    // hierarchy (open or closed), not just closed folds — otherwise this
                    // never finds the open fold it's specifically documented to move within
                    // (`:h ]z`).
                    let line = self.view().cursor.line;
                    if let Some(end) = self.view().enclosing_fold_def(line).map(|f| f.end) {
                        self.view_mut().cursor.line = end;
                        self.view_mut().cursor.col = 0;
                        self.clamp_cursor_col();
                    }
                }
                Some('*') | Some('/') => {
                    // ]* / ]/: jump to end of comment block (/* ... */)
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_comment_end();
                    }
                }
                Some('#') => {
                    // ]#: jump to next unmatched #else or #endif
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_preproc_forward();
                    }
                }
                _ => {}
            },
            '[' => match unicode {
                Some('c') => self.jump_prev_hunk(),
                Some('d') => self.jump_prev_diagnostic(),
                Some('s') => self.jump_prev_spell_error(),
                Some('p') => {
                    // [p: paste before with indent matching current line
                    let count = self.take_count();
                    for _ in 0..count {
                        self.paste_before_adjusted_indent(changed);
                    }
                }
                Some('[') => {
                    // [[: jump to previous section ('{' in column 0)
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_section_backward(false);
                    }
                }
                Some(']') => {
                    // []: jump to previous section end ('}' in column 0)
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_section_backward(true);
                    }
                }
                Some('m') => {
                    // [m: jump to previous method start
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_method_start_backward();
                    }
                }
                Some('M') => {
                    // [M: jump to previous method end
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_method_end_backward();
                    }
                }
                Some('{') => {
                    // [{: jump to previous unmatched '{'
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_unmatched_backward('{', '}');
                    }
                }
                Some('(') => {
                    // [(: jump to previous unmatched '('
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_unmatched_backward('(', ')');
                    }
                }
                Some('z') => {
                    // [z: move to start of current open fold — see the `]z`
                    // comment above for why this uses `enclosing_fold_def`
                    // rather than `folds`.
                    let line = self.view().cursor.line;
                    if let Some(start) = self.view().enclosing_fold_def(line).map(|f| f.start) {
                        self.view_mut().cursor.line = start;
                        self.view_mut().cursor.col = 0;
                        self.clamp_cursor_col();
                    }
                }
                Some('*') | Some('/') => {
                    // [* / [/: jump to start of comment block (/* ... */)
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_comment_start();
                    }
                }
                Some('#') => {
                    // [#: jump to previous unmatched #if or #else
                    let count = self.take_count();
                    for _ in 0..count {
                        self.jump_preproc_backward();
                    }
                }
                _ => {}
            },
            'd'
                // This should not be reached - 'd' is now handled as pending_operator
                // But keep for backward compatibility during transition
                if unicode == Some('d') => {
                    let count = self.take_count();
                    self.start_undo_group();
                    self.delete_lines(count, changed);
                    self.finish_undo_group();
                }
            '"' => {
                // Register selection: "x sets selected_register for next operation.
                // Uppercase A-Z appends to lowercase register. `_` is the black
                // hole (reads/writes go nowhere — `:h quote_`); `.`, `/`, `%`,
                // `#`, `:`, `-` are the read-mostly special registers (`:h
                // registers`); `=` opens the expression-register prompt.
                if let Some(ch) = unicode {
                    if ch == '=' {
                        self.selected_register = Some('=');
                        self.expr_register_pending = Some((false, String::new()));
                    } else if ch.is_ascii_lowercase()
                        || ch.is_ascii_uppercase()
                        || ch == '"'
                        || ch == '+'
                        || ch == '*'
                        || ch == '_'
                        || ch == '.'
                        || ch == '/'
                        || ch == '%'
                        || ch == '#'
                        || ch == ':'
                        || ch == '-'
                        || ch.is_ascii_digit()
                    {
                        self.selected_register = Some(ch);
                    }
                }
            }
            'q' => {
                // Macro recording: q<register>, or command-line window: q: / q/ / q?
                if let Some(ch) = unicode {
                    if ch == ':' {
                        self.open_cmdline_window(false);
                    } else if ch == '/' || ch == '?' {
                        self.open_cmdline_window(true);
                    } else if ch.is_ascii_lowercase() {
                        self.start_macro_recording(ch);
                    } else if ch.is_ascii_uppercase() {
                        // qA: append to register "a" instead of overwriting it (`:h q`).
                        self.start_macro_recording_append(ch.to_ascii_lowercase());
                    } else {
                        self.message = "Invalid register for macro".to_string();
                    }
                }
            }
            '@' => {
                // Macro playback: @<register> or @@ or @:
                if let Some(ch) = unicode {
                    if ch == '@' {
                        // @@ - repeat last macro
                        if let Some(last_reg) = self.last_macro_register {
                            let count = self.take_count();
                            let _ = self.play_macro_with_count(last_reg, count);
                        } else {
                            self.message = "No previous macro".to_string();
                        }
                    } else if ch == ':' {
                        // @: - repeat last ex command
                        if let Some(last_cmd) = self.last_ex_command.clone() {
                            let count = self.take_count();
                            for _ in 0..count {
                                let _ = self.execute_command(&last_cmd);
                            }
                        } else {
                            self.message = "No previous command".to_string();
                        }
                    } else if ch.is_ascii_lowercase() {
                        let count = self.take_count();
                        let _ = self.play_macro_with_count(ch, count);
                    } else if ch.is_ascii_uppercase() {
                        // @Q plays the same register as @q: register names
                        // read case-insensitively (`:h quote_alpha`) — only
                        // *writing* (`qA`, `"Ayy`) distinguishes upper from
                        // lower as overwrite-vs-append.
                        let count = self.take_count();
                        let _ = self.play_macro_with_count(ch.to_ascii_lowercase(), count);
                    } else {
                        self.message = "Invalid register for macro playback".to_string();
                    }
                }
            }
            'f' | 'F' | 't' | 'T' => {
                // Character find motions
                if let Some(target) = unicode {
                    let count = self.take_count();
                    let mut found = true;
                    for _ in 0..count {
                        if !self.find_char(pending, target) {
                            found = false;
                            break;
                        }
                    }
                    // Remember this find for ; and , repeat
                    self.last_find = Some((pending, target));
                    // Target not found on the line: a macro/`:normal` playing this back
                    // must stop here rather than continue on as if it succeeded.
                    if !found {
                        self.command_failed = true;
                    }
                }
            }
            'r' => {
                // Replace character: r followed by a character replaces char under cursor.
                // Special case: Return/Enter replaces with newline (splits line).
                let replacement = unicode.or(match key_name {
                    "Return" | "KP_Enter" => Some('\n'),
                    "Tab" => Some('\t'),
                    _ => None,
                });
                if let Some(replacement) = replacement {
                    let count = self.take_count();
                    self.start_undo_group();
                    self.replace_chars(replacement, count, changed);
                    self.finish_undo_group();
                }
            }
            '\x17' => {
                // Ctrl-W prefix — delegate to execute_wincmd
                if let Some(ch) = unicode {
                    let count = self.take_count().max(1);
                    return self.execute_wincmd(ch, count);
                } else {
                    // Arrow key fallback for special keys
                    match key_name {
                        "Left" => self.focus_window_direction(SplitDirection::Vertical, false),
                        "Down" => self.focus_window_direction(SplitDirection::Horizontal, true),
                        "Up" => self.focus_window_direction(SplitDirection::Horizontal, false),
                        "Right" => self.focus_window_direction(SplitDirection::Vertical, true),
                        _ => {}
                    }
                }
            }
            'm' => {
                // Set mark: m{a-z} (local) or m{A-Z} (global)
                if let Some(ch) = unicode {
                    if ch.is_ascii_lowercase() {
                        let buffer_id = self.active_window().buffer_id;
                        let cursor = self.view().cursor;
                        self.marks.entry(buffer_id).or_default().insert(ch, cursor);
                        self.message = format!("Mark '{}' set", ch);
                    } else if ch.is_ascii_uppercase() {
                        let file = self.active_buffer_state().file_path.clone();
                        let line = self.view().cursor.line;
                        let col = self.view().cursor.col;
                        self.global_marks.insert(ch, (file, line, col));
                        self.message = format!("Mark '{}' set", ch);
                    } else {
                        self.message = "Marks must be a letter (a-z or A-Z)".to_string();
                    }
                }
            }
            '\'' => {
                // d'{mark} / y'{mark} / c'{mark}: linewise operator to mark
                if let Some(op) = self.pending_operator.take() {
                    if let Some(ch) = unicode {
                        let target_line = if ch.is_ascii_lowercase() {
                            let buffer_id = self.active_window().buffer_id;
                            self.marks
                                .get(&buffer_id)
                                .and_then(|m| m.get(&ch))
                                .map(|c| c.line)
                        } else if ch.is_ascii_uppercase() {
                            self.global_marks.get(&ch).map(|&(_, line, _)| line)
                        } else {
                            None
                        };
                        if let Some(target) = target_line {
                            let current = self.view().cursor.line;
                            let (start, end) = if current <= target {
                                (current, target)
                            } else {
                                (target, current)
                            };
                            self.apply_linewise_operator(op, start, end, changed);
                        } else {
                            self.message = format!("Mark '{}' not set", ch);
                        }
                    }
                    return EngineAction::None;
                }
                // Jump to mark line: '{a-z|A-Z|'|.|<|>}
                if let Some(ch) = unicode {
                    match ch {
                        '\'' => {
                            // '' jumps to the position before the last jump — and IS ITSELF a
                            // jump, so it toggles: read the target before `push_jump_location`
                            // overwrites `last_jump_pos` with where we're jumping FROM.
                            if let Some((line, _)) = self.last_jump_pos {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                self.push_jump_location();
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous jump position".to_string();
                            }
                        }
                        '^' => {
                            // '^ / `^: position where Insert mode was last
                            // left, RAW column (may be one past the last
                            // char — clamped like any other mark jump).
                            if let Some((line, col)) = self.last_insert_pos {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous insert position".to_string();
                            }
                        }
                        '.' => {
                            // '. jump to last edit position
                            if let Some((line, _)) = self.last_edit_pos {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous edit position".to_string();
                            }
                        }
                        '[' => {
                            // '[ jump to start of last change
                            if let Some((line, _)) = self.last_change_start {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous change".to_string();
                            }
                        }
                        ']' => {
                            // '] jump to end of last change
                            if let Some((line, _)) = self.last_change_end {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous change".to_string();
                            }
                        }
                        '<' => {
                            // '< jump to start of last visual selection
                            if let Some((line, _)) = self.visual_mark_start {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous visual selection".to_string();
                            }
                        }
                        '>' => {
                            // '> jump to end of last visual selection
                            if let Some((line, _)) = self.visual_mark_end {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous visual selection".to_string();
                            }
                        }
                        _ if ch.is_ascii_lowercase() => {
                            let buffer_id = self.active_window().buffer_id;
                            let target = self
                                .marks
                                .get(&buffer_id)
                                .and_then(|m| m.get(&ch))
                                .map(|c| c.line);
                            if let Some(target) = target {
                                // Mark jumps always move the pcmark, but only
                                // append to the jumplist when they actually
                                // change line (#806, "jump:'a C-o").
                                let pre_cursor = self.view().cursor;
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                                self.record_jump_from(pre_cursor);
                            } else {
                                self.message = format!("Mark '{}' not set", ch);
                            }
                        }
                        _ if ch.is_ascii_uppercase() => {
                            if let Some(&(_, line, _)) = self.global_marks.get(&ch) {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target = line.min(max_line);
                                let pre_cursor = self.view().cursor;
                                self.view_mut().cursor.line = target;
                                self.view_mut().cursor.col = self.first_non_blank_col(target);
                                self.clamp_cursor_col();
                                self.record_jump_from(pre_cursor);
                            } else {
                                self.message = format!("Mark '{}' not set", ch);
                            }
                        }
                        _ => {
                            self.message = "Marks must be a letter or special char".to_string();
                        }
                    }
                }
            }
            '`' => {
                // d`{mark} / y`{mark} / c`{mark}: charwise (exclusive) operator
                // to the exact mark position.
                if let Some(op) = self.pending_operator.take() {
                    if let Some(ch) = unicode {
                        let target: Option<(usize, usize)> = match ch {
                            '`' => self.last_jump_pos,
                            '.' => self.last_edit_pos,
                            '<' => self.visual_mark_start,
                            '>' => self.visual_mark_end,
                            _ if ch.is_ascii_lowercase() => {
                                let buffer_id = self.active_window().buffer_id;
                                self.marks
                                    .get(&buffer_id)
                                    .and_then(|m| m.get(&ch))
                                    .map(|c| (c.line, c.col))
                            }
                            _ if ch.is_ascii_uppercase() => self
                                .global_marks
                                .get(&ch)
                                .map(|&(_, line, col)| (line, col)),
                            _ => None,
                        };
                        if let Some((target_line, target_col)) = target {
                            let max_line = self.buffer().len_lines().saturating_sub(1);
                            let target_line = target_line.min(max_line);
                            let target_col =
                                target_col.min(self.buffer().line_len_chars(target_line));
                            let cur = self.view().cursor;
                            let cur_pos = self.buffer().line_to_char(cur.line) + cur.col;
                            let tgt_pos = self.buffer().line_to_char(target_line) + target_col;
                            if cur_pos > tgt_pos {
                                self.view_mut().cursor = Cursor {
                                    line: target_line,
                                    col: target_col,
                                };
                            }
                            let (lo, hi) = if cur_pos <= tgt_pos {
                                (cur_pos, tgt_pos)
                            } else {
                                (tgt_pos, cur_pos)
                            };
                            self.apply_operator_exclusive_range(op, lo, hi, changed);
                        } else {
                            self.message = format!("Mark `{}` not set", ch);
                        }
                    }
                    return EngineAction::None;
                }
                // Jump to exact mark position: `{a-z|A-Z|`|.|<|>}
                if let Some(ch) = unicode {
                    match ch {
                        '`' => {
                            // `` jumps to the exact position before the last jump — and toggles,
                            // same as ''.
                            if let Some((line, col)) = self.last_jump_pos {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                let target_line = line.min(max_line);
                                self.push_jump_location();
                                self.view_mut().cursor.line = target_line;
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous jump position".to_string();
                            }
                        }
                        '^' => {
                            if let Some((line, col)) = self.last_insert_pos {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous insert position".to_string();
                            }
                        }
                        '.' => {
                            if let Some((line, col)) = self.last_edit_pos {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous edit position".to_string();
                            }
                        }
                        '<' => {
                            if let Some((line, col)) = self.visual_mark_start {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous visual selection".to_string();
                            }
                        }
                        '>' => {
                            if let Some((line, col)) = self.visual_mark_end {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous visual selection".to_string();
                            }
                        }
                        '[' => {
                            // `` `[ ``: jump to the exact start of the last change/yank (sibling
                            // of `'[` above, which lands on first-non-blank instead of the exact
                            // column — `:h '[`).
                            if let Some((line, col)) = self.last_change_start {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous change".to_string();
                            }
                        }
                        ']' => {
                            // `` `] ``: jump to the exact end of the last
                            // change/yank.
                            if let Some((line, col)) = self.last_change_end {
                                let max_line = self.buffer().len_lines().saturating_sub(1);
                                self.view_mut().cursor.line = line.min(max_line);
                                self.view_mut().cursor.col = col;
                                self.clamp_cursor_col();
                            } else {
                                self.message = "No previous change".to_string();
                            }
                        }
                        _ if ch.is_ascii_lowercase() => {
                            let buffer_id = self.active_window().buffer_id;
                            let target = self.marks.get(&buffer_id).and_then(|m| m.get(&ch)).copied();
                            if let Some(mark_cursor) = target {
                                let pre_cursor = self.view().cursor;
                                self.view_mut().cursor = mark_cursor;
                                self.clamp_cursor_col();
                                self.record_jump_from(pre_cursor);
                            } else {
                                self.message = format!("Mark `{}` not set", ch);
                            }
                        }
                        _ if ch.is_ascii_uppercase() => {
                            // `` `A ``: exact position, across files if the mark was set in a
                            // different one.
                            let pre_cursor = self.view().cursor;
                            if let Some(((target_line, target_col), switched)) =
                                self.resolve_global_mark(ch, true)
                            {
                                self.view_mut().cursor.line = target_line;
                                self.view_mut().cursor.col = target_col;
                                self.clamp_cursor_col();
                                if !switched {
                                    self.record_jump_from(pre_cursor);
                                }
                            } else {
                                self.message = format!("Mark `{}` not set", ch);
                            }
                        }
                        _ => {
                            self.message = "Marks must be a letter or special char".to_string();
                        }
                    }
                }
            }
            '\x07' => {
                // g': jump to mark line WITHOUT adding to jump list. Like `'{mark}`,
                // lands on the first non-blank.
                if let Some(ch) = unicode {
                    if ch.is_ascii_lowercase() {
                        let buffer_id = self.active_window().buffer_id;
                        let target_line = self
                            .marks
                            .get(&buffer_id)
                            .and_then(|m| m.get(&ch))
                            .map(|c| c.line);
                        if let Some(target_line) = target_line {
                            self.view_mut().cursor.line = target_line;
                            self.view_mut().cursor.col = self.first_non_blank_col(target_line);
                            self.clamp_cursor_col();
                        } else {
                            self.message = format!("Mark '{}' not set", ch);
                        }
                    } else if ch.is_ascii_uppercase() {
                        // g'A: across files if the mark was set in a
                        // different one, same fix as `` `A `` above but
                        // never recording a jump.
                        if let Some(((target_line, _), _)) = self.resolve_global_mark(ch, false) {
                            self.view_mut().cursor.line = target_line;
                            self.view_mut().cursor.col = self.first_non_blank_col(target_line);
                            self.clamp_cursor_col();
                        } else {
                            self.message = format!("Mark '{}' not set", ch);
                        }
                    }
                }
            }
            '\x08' => {
                // g`: jump to mark position WITHOUT adding to jump list
                if let Some(ch) = unicode {
                    if ch.is_ascii_lowercase() {
                        let buffer_id = self.active_window().buffer_id;
                        if let Some(buffer_marks) = self.marks.get(&buffer_id) {
                            if let Some(mark_cursor) = buffer_marks.get(&ch) {
                                self.view_mut().cursor = *mark_cursor;
                                self.clamp_cursor_col();
                            } else {
                                self.message = format!("Mark `{}` not set", ch);
                            }
                        } else {
                            self.message = format!("Mark `{}` not set", ch);
                        }
                    } else if ch.is_ascii_uppercase() {
                        // g`A: across files if the mark was set in a
                        // different one, never recording a jump.
                        if let Some(((target_line, target_col), _)) =
                            self.resolve_global_mark(ch, false)
                        {
                            self.view_mut().cursor.line = target_line;
                            self.view_mut().cursor.col = target_col;
                            self.clamp_cursor_col();
                        } else {
                            self.message = format!("Mark `{}` not set", ch);
                        }
                    }
                }
            }
            'z' => {
                // Scroll position + fold commands
                match unicode {
                    // Scroll: cursor position
                    Some('z') => self.scroll_cursor_center(),
                    Some('t') => self.scroll_cursor_top(),
                    Some('b') => self.scroll_cursor_bottom(),
                    // Scroll + first non-blank
                    Some('.') => self.scroll_cursor_center_first_nonblank(),
                    Some('-') => self.scroll_cursor_bottom_first_nonblank(),
                    // Horizontal scroll
                    Some('h') => {
                        let count = self.take_count();
                        self.scroll_left_by(count);
                    }
                    Some('l') => {
                        let count = self.take_count();
                        self.scroll_right_by(count);
                    }
                    Some('H') => self.scroll_left_half_screen(),
                    Some('L') => self.scroll_right_half_screen(),
                    Some('e') => {
                        // ze: scroll so cursor is at right edge of screen
                        let col = self.view().cursor.col;
                        let vp_cols = self.view().viewport_cols;
                        self.view_mut().scroll_left = col.saturating_sub(vp_cols.saturating_sub(1));
                    }
                    Some('s') => {
                        // zs: scroll so cursor is at left edge of screen
                        let col = self.view().cursor.col;
                        self.view_mut().scroll_left = col;
                    }
                    // Fold: basic
                    Some('a') => self.cmd_fold_toggle(),
                    Some('o') => self.cmd_fold_open(),
                    Some('c') => self.cmd_fold_close(),
                    Some('R') => {
                        self.view_mut().open_all_folds();
                        if self.diff_unchanged_hidden {
                            self.diff_unchanged_hidden = false;
                        }
                    }
                    Some('M') => self.cmd_fold_close_all(),
                    // Fold: recursive
                    Some('A') => self.cmd_fold_toggle_recursive(),
                    Some('O') => self.cmd_fold_open_recursive(),
                    Some('C') => self.cmd_fold_close_recursive(),
                    // Fold: delete
                    Some('d') => self.cmd_fold_delete(),
                    Some('D') => self.cmd_fold_delete_recursive(),
                    // Fold: create (zf{motion})
                    Some('f') => {
                        self.operator_count = self.count.take();
                        self.pending_operator = Some('Z');
                    }
                    Some('F') => {
                        // zF: create fold covering `count` lines total from the cursor
                        // (default 1, i.e. no-op — there is nothing to hide). Folds `count`
                        // lines, not `count + 1` (off-by-one fixed from earlier behavior).
                        let count = self.take_count();
                        let line = self.view().cursor.line;
                        let total = self.buffer().len_lines();
                        let end = (line + count.saturating_sub(1)).min(total.saturating_sub(1));
                        if end > line {
                            self.cmd_fold_create(line, end);
                        }
                    }
                    // Fold: utilities
                    Some('v') => self.cmd_fold_open_cursor_visible(),
                    Some('x') => self.cmd_fold_recompute(),
                    // Fold: navigation
                    Some('j') => self.cmd_fold_move_next(),
                    Some('k') => self.cmd_fold_move_prev(),
                    // Spell checking
                    Some('=') => self.spell_show_suggestions(),
                    Some('g') => self.spell_add_good_word(),
                    Some('w') => self.spell_mark_wrong(),
                    _ => {
                        // z<CR> — scroll cursor to top + first non-blank
                        if key_name == "Return" {
                            self.scroll_cursor_top_first_nonblank();
                        }
                    }
                }
            }
            _ => {}
        }
        // Try plugin normal-mode keymaps as a fallback
        self.plugin_run_keymap("n", key_name);
        EngineAction::None
    }

    pub(crate) fn handle_operator_motion(
        &mut self,
        operator: char,
        _key_name: &str,
        unicode: Option<char>,
        changed: &mut bool,
    ) -> EngineAction {
        // Handle 'Z' sentinel for zf{motion} — fold creation operator.
        if operator == 'Z' {
            // zf{a/i}{object} (e.g. `zfap`) — same `i`/`a` text-object
            // grammar as any other operator. This branch always
            // returns before reaching the shared `pending_text_object`
            // dispatch further down in this function, so both halves of
            // that grammar (setting it, then consuming it on the next key)
            // have to be handled right here rather than relying on falling
            // through — a version that only set `pending_text_object` and
            // relied on the shared block silently never fired it, because
            // the very next keypress re-enters this function with
            // `operator == 'Z'` and hits this `if` again first.
            if let Some(modifier) = self.pending_text_object.take() {
                if let Some(obj_type) = unicode {
                    self.apply_fold_text_object(modifier, obj_type);
                }
                return EngineAction::None;
            }
            if unicode == Some('i') || unicode == Some('a') {
                self.pending_text_object = unicode;
                self.pending_operator = Some('Z');
                return EngineAction::None;
            }
            let cursor_line = self.view().cursor.line;
            let total = self.buffer().len_lines();
            let target = match unicode {
                Some('j') => {
                    let count = self.take_count();
                    Some((cursor_line + count).min(total.saturating_sub(1)))
                }
                Some('k') => {
                    let count = self.take_count();
                    Some(cursor_line.saturating_sub(count))
                }
                Some('G') => {
                    self.operator_count = None;
                    let count = self.count.take();
                    Some(
                        count
                            .map(|n| n.saturating_sub(1).min(total.saturating_sub(1)))
                            .unwrap_or_else(|| total.saturating_sub(1)),
                    )
                }
                Some('}') => {
                    let count = self.take_count();
                    let saved = self.view().cursor;
                    for _ in 0..count {
                        self.move_paragraph_forward();
                    }
                    let target = self.view().cursor.line;
                    self.view_mut().cursor = saved;
                    Some(target)
                }
                Some('{') => {
                    let count = self.take_count();
                    let saved = self.view().cursor;
                    for _ in 0..count {
                        self.move_paragraph_backward();
                    }
                    let target = self.view().cursor.line;
                    self.view_mut().cursor = saved;
                    Some(target)
                }
                Some('g') => {
                    // zfg -> wait for 'g' to complete (zfgg)
                    self.pending_key = Some('g');
                    self.pending_operator = Some('Z');
                    return EngineAction::None;
                }
                _ => None,
            };
            if let Some(target_line) = target {
                let start = cursor_line.min(target_line);
                let end = cursor_line.max(target_line);
                if end > start {
                    self.cmd_fold_create(start, end);
                }
            }
            return EngineAction::None;
        }

        // Handle 'g' motion for operator + g{x} (cgn/dgn, dgg, dge, etc.)
        if unicode == Some('g') {
            // Re-set pending_key = 'g' and pending_operator = operator so next key
            // is handled by handle_pending_key('g') which checks pending_operator.
            self.pending_key = Some('g');
            self.pending_operator = Some(operator);
            return EngineAction::None;
        }

        // Handle force motion mode: v/V/CTRL-V while operator is pending.
        // Sets force_motion_mode and re-queues the operator for the next keystroke.
        if unicode == Some('v') || unicode == Some('V') {
            self.force_motion_mode = Some(unicode.unwrap());
            self.pending_operator = Some(operator);
            return EngineAction::None;
        }

        // Handle case-transform operators (~=toggle, u=lower, U=upper)
        if operator == '~' || operator == 'u' || operator == 'U' {
            // Doubled operator (g~~, guu, gUU) = apply to current line
            let is_doubled = match operator {
                '~' => unicode == Some('~'),
                'u' => unicode == Some('u'),
                'U' => unicode == Some('U'),
                _ => false,
            };
            if is_doubled {
                let count = self.take_count();
                let line = self.view().cursor.line;
                let num_lines = self.buffer().len_lines();
                for i in 0..count {
                    let ln = line + i;
                    if ln >= num_lines {
                        break;
                    }
                    let line_start = self.buffer().line_to_char(ln);
                    let line_len = self.buffer().line_len_chars(ln);
                    // Exclude trailing newline
                    let line_end = line_start
                        + if self.buffer().content.line(ln).chars().last() == Some('\n') {
                            line_len.saturating_sub(1)
                        } else {
                            line_len
                        };
                    if line_start < line_end {
                        self.apply_case_range(line_start, line_end, operator, changed);
                    }
                }
                // Doubled case operators land on the first non-blank of the
                // FIRST line, not the last one touched (#807, `op:3guu`).
                self.move_cursor_to_first_non_blank(line);
            } else if unicode == Some('i') || unicode == Some('a') {
                // Text object: g~iw, guaw, etc.
                self.pending_text_object = unicode;
                self.pending_operator = Some(operator);
            } else if unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                self.pending_find_operator = Some((operator, unicode.unwrap()));
            } else if unicode.is_some() {
                // Fall through to common motion dispatch below
            } else {
                // Cancel (e.g. <Esc>) — a pending count must not survive to
                // leak into the next, unrelated command (misc:2d then Esc).
                self.count = None;
                self.operator_count = None;
                return EngineAction::None;
            }
            if is_doubled
                || unicode == Some('i')
                || unicode == Some('a')
                || unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                return EngineAction::None;
            }
            // Fall through to the common motion match block below
        }

        // Handle indent/dedent operators (>> and <<)
        if operator == '>' || operator == '<' {
            let is_doubled = (operator == '>' && unicode == Some('>'))
                || (operator == '<' && unicode == Some('<'));
            if is_doubled {
                let count = self.take_count();
                let line = self.view().cursor.line;
                // `{count}>>`/`{count}<<`'s count works like a downward
                // linewise motion of `count - 1` lines from the cursor: it
                // clamps at the buffer's end the same way `j` does when
                // there's still *some* room to move (confirmed against
                // Neovim: `5>>` on a 2-line buffer shifts both lines, not an
                // error, "misc:5>>") -- but it aborts the whole command,
                // shifting nothing, when the cursor is already sitting on
                // the very last line and asks for more than one line,
                // because then that motion can't move at all (confirmed
                // against Neovim: `2>>` on a one-line buffer, or on the last
                // line of any buffer, shifts nothing; #1003 "dot:>> 2.").
                let last_line = self.buffer().len_lines().saturating_sub(1);
                if count > 1 && line >= last_line {
                    return EngineAction::None;
                }
                if operator == '>' {
                    self.indent_lines(line, count, changed, true);
                } else {
                    self.dedent_lines(line, count, changed, true);
                }
                return EngineAction::None;
            }
            if unicode == Some('i') || unicode == Some('a') {
                self.pending_text_object = unicode;
                self.pending_operator = Some(operator);
                return EngineAction::None;
            }
            if unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                self.pending_find_operator = Some((operator, unicode.unwrap()));
                return EngineAction::None;
            }
            // Fall through to common motion match block below
        }

        // Handle filter operator (!)
        // Vim drops into command mode with `:.,.+N!` pre-filled after resolving the motion.
        if operator == '!' {
            // !! = filter current line(s)
            if unicode == Some('!') {
                let count = self.take_count();
                let line = self.view().cursor.line;
                let end_line = (line + count - 1).min(self.buffer().len_lines().saturating_sub(1));
                // Switch to command mode with range pre-filled
                self.mode = Mode::Command;
                if line == end_line {
                    self.command_buffer = ".!".to_string();
                } else {
                    self.command_buffer = format!(".,{}!", end_line + 1);
                }
                self.command_cursor = self.command_buffer.chars().count();
                return EngineAction::None;
            }
            if unicode == Some('i') || unicode == Some('a') {
                self.pending_text_object = unicode;
                self.pending_operator = Some(operator);
                return EngineAction::None;
            }
            if unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                self.pending_find_operator = Some((operator, unicode.unwrap()));
                return EngineAction::None;
            }
            // Fall through to common motion match block below
        }

        // Handle auto-indent operator (=)
        if operator == '=' {
            if unicode == Some('=') {
                let count = self.take_count();
                let line = self.view().cursor.line;
                self.auto_indent_lines(line, count, changed);
                return EngineAction::None;
            }
            if unicode == Some('i') || unicode == Some('a') {
                self.pending_text_object = unicode;
                self.pending_operator = Some(operator);
                return EngineAction::None;
            }
            if unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                self.pending_find_operator = Some((operator, unicode.unwrap()));
                return EngineAction::None;
            }
            // Fall through to common motion match block below
        }

        // Handle gq (format text) and gw (format text, keep cursor) operators
        // 'q' = gq, 'Q' = gw
        if operator == 'q' || operator == 'Q' {
            let keep_cursor = operator == 'Q';
            // gqq / gww = format current line(s)
            if (operator == 'q' && unicode == Some('q'))
                || (operator == 'Q' && unicode == Some('w'))
            {
                let count = self.take_count();
                let line = self.view().cursor.line;
                let saved_cursor = self.view().cursor;
                self.format_lines(line, line + count.saturating_sub(1), changed);
                if keep_cursor {
                    self.view_mut().cursor = saved_cursor;
                }
                return EngineAction::None;
            }
            if unicode == Some('i') || unicode == Some('a') {
                self.pending_text_object = unicode;
                self.pending_operator = Some(operator);
                return EngineAction::None;
            }
            if unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                self.pending_find_operator = Some((operator, unicode.unwrap()));
                return EngineAction::None;
            }
            // Fall through to common motion match block below
        }

        // Handle g? (ROT13 encode) operator — sentinel 'R'
        if operator == 'R' {
            // g?? = ROT13 current line(s)
            if unicode == Some('?') {
                let count = self.take_count();
                let line = self.view().cursor.line;
                let num_lines = self.buffer().len_lines();
                for i in 0..count {
                    let ln = line + i;
                    if ln >= num_lines {
                        break;
                    }
                    let line_start = self.buffer().line_to_char(ln);
                    let line_len = self.buffer().line_len_chars(ln);
                    let line_end = line_start
                        + if self.buffer().content.line(ln).chars().last() == Some('\n') {
                            line_len.saturating_sub(1)
                        } else {
                            line_len
                        };
                    if line_start < line_end {
                        self.apply_rot13_range(line_start, line_end, changed);
                    }
                }
                self.move_cursor_to_first_non_blank(line);
                return EngineAction::None;
            }
            if unicode == Some('i') || unicode == Some('a') {
                self.pending_text_object = unicode;
                self.pending_operator = Some(operator);
                return EngineAction::None;
            }
            if unicode == Some('f')
                || unicode == Some('t')
                || unicode == Some('F')
                || unicode == Some('T')
            {
                self.pending_find_operator = Some((operator, unicode.unwrap()));
                return EngineAction::None;
            }
            // Fall through to common motion match block below
        }

        // Check if we're waiting for a text object type (after 'i' or 'a').
        // `operator == 'Z'` never reaches here — see the comment where that
        // branch handles its own `pending_text_object` at the top of this
        // function.
        if let Some(modifier) = self.pending_text_object.take() {
            if let Some(obj_type) = unicode {
                self.apply_operator_text_object(operator, modifier, obj_type, changed);
            }
            return EngineAction::None;
        }

        // Check if the next character is a text object modifier ('i' or 'a')
        if unicode == Some('i') || unicode == Some('a') {
            self.pending_text_object = unicode;
            self.pending_operator = Some(operator); // Put the operator back!
            return EngineAction::None;
        }

        // Handle operator + motion combinations (dw, cw, db, cb, de, ce, etc.)
        match unicode {
            Some('y') if operator == 'y' => {
                // yy: yank current line(s)
                let count = self.take_count();
                self.yank_lines(count);
            }
            Some('o') if operator == 'd' => {
                // do: diff obtain — pull line from other diff window
                self.diff_obtain(changed);
            }
            Some('p') if operator == 'd' => {
                // dp: diff put — push line to other diff window
                self.diff_put(changed);
            }
            Some('d') if operator == 'd' => {
                // dd: delete line
                let count = self.take_count();
                self.start_undo_group();
                self.delete_lines(count, changed);
                self.finish_undo_group();
            }
            Some('c') if operator == 'c' => {
                // cc: change [count] lines (like S). With 'autoindent' on,
                // Vim preserves the leading indent of the first line instead
                // of dropping it.
                //
                // Unlike `[count]dd` (which aborts the whole command when
                // the count overruns the buffer, #882 "op:5dd from last
                // line"/"misc:2dd on last"), `[count]cc` just clamps to
                // however many lines exist — verified directly against the
                // oracle (#882, "misc:cc with count beyond": `5cc` on a
                // 2-line buffer changes both lines, it does not abort).
                let count = self.take_count();
                let start_line = self.view().cursor.line;

                let indent = if self.settings.auto_indent {
                    self.get_line_indent_str(start_line)
                } else {
                    String::new()
                };

                self.start_undo_group();

                let num_lines = self.buffer().len_lines();
                let end_line = (start_line + count.saturating_sub(1)).min(num_lines - 1);

                let line_start = self.buffer().line_to_char(start_line);
                let end_line_start = self.buffer().line_to_char(end_line);
                let end_line_len = self.buffer().line_len_chars(end_line);
                let end_line_content = self.buffer().content.line(end_line);
                // Delete through the last line's content, excluding its
                // trailing newline (if it has one) so exactly one newline is
                // left in place — either the boundary with the next
                // surviving line, or none at all if `end_line` was the last
                // line in the buffer.
                let delete_end =
                    if end_line_content.chars().last() == Some('\n') && end_line_len > 0 {
                        end_line_start + end_line_len - 1
                    } else {
                        end_line_start + end_line_len
                    };

                if line_start < delete_end {
                    let deleted: String = self
                        .buffer()
                        .content
                        .slice(line_start..delete_end)
                        .chars()
                        .collect();
                    // `cc` register content is linewise (`:h registers`)
                    // even though the buffer edit itself only clears the
                    // lines' content and leaves one newline in place —
                    // `"1p` after `cc` must paste back whole line(s)
                    // (#806, "reg:\"1 after cc").
                    let reg = self.active_register();
                    self.set_delete_register(reg, format!("{}\n", deleted), true);
                    self.clear_selected_register();

                    self.delete_with_undo(line_start, delete_end);
                    *changed = true;
                }

                // Re-insert preserved indent
                if !indent.is_empty() {
                    let line_start = self.buffer().line_to_char(start_line);
                    self.insert_with_undo(line_start, &indent);
                }

                self.view_mut().cursor.line = start_line;
                self.view_mut().cursor.col = indent.chars().count();
                self.insert_text_buffer.clear();
                self.mode = Mode::Insert;
                self.count = None;
            }
            Some('w') => {
                // dw: delete to start of next word
                // cw: special case — does NOT include trailing whitespace when
                //     cursor is in a word. Vim's `:help cw` says cw/cW only
                //     change up to end of the word, not across whitespace.
                let count = self.take_count();
                if operator == 'c' {
                    self.apply_cw_special(count, false, changed);
                } else {
                    self.apply_operator_with_motion(operator, 'w', count, changed);
                }
            }
            Some('W') => {
                // dW/cW: delete/change WORD forward
                let count = self.take_count();
                if operator == 'c' {
                    // cW: special case — stop at end of WORD, no trailing whitespace
                    self.apply_cw_special(count, true, changed);
                } else {
                    let start_cursor = self.view().cursor;
                    let start_pos =
                        self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
                    for _ in 0..count {
                        self.move_bigword_forward();
                    }
                    let end_cursor = self.view().cursor;
                    let mut end_pos = self.buffer().line_to_char(end_cursor.line) + end_cursor.col;
                    self.view_mut().cursor = start_cursor;
                    // Clamp at line boundary for forward W (like w)
                    if end_cursor.line > start_cursor.line {
                        let line_char_start = self.buffer().line_to_char(start_cursor.line);
                        let line_len = self.buffer().line_len_chars(start_cursor.line);
                        let has_nl = self.buffer().content.line(start_cursor.line).chars().last()
                            == Some('\n');
                        end_pos = if has_nl {
                            (line_char_start + line_len - 1).min(end_pos)
                        } else {
                            (line_char_start + line_len).min(end_pos)
                        };
                    }
                    if start_pos < end_pos {
                        self.apply_charwise_operator(operator, start_pos, end_pos, changed);
                    }
                }
            }
            Some('B') => {
                // dB: delete WORD backward
                let count = self.take_count();
                let start_cursor = self.view().cursor;
                let start_pos = self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
                for _ in 0..count {
                    self.move_bigword_backward();
                }
                let end_pos =
                    self.buffer().line_to_char(self.view().cursor.line) + self.view().cursor.col;
                if end_pos < start_pos {
                    self.apply_charwise_operator(operator, end_pos, start_pos, changed);
                }
            }
            Some('E') => {
                // dE: delete to end of WORD
                let count = self.take_count();
                let start_cursor = self.view().cursor;
                let start_pos = self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
                for _ in 0..count {
                    self.move_bigword_end();
                }
                let end_pos =
                    self.buffer().line_to_char(self.view().cursor.line) + self.view().cursor.col;
                self.view_mut().cursor = start_cursor;
                if end_pos >= start_pos {
                    let end = (end_pos + 1).min(self.buffer().len_chars());
                    // E is naturally inclusive of its landing character, same as e (`:help E`).
                    self.apply_charwise_operator_inclusive(operator, start_pos, end, changed);
                }
            }
            Some('b') => {
                // db/cb: delete/change back to start of word
                let count = self.take_count();
                self.apply_operator_with_motion(operator, 'b', count, changed);
            }
            Some('e') => {
                // de/ce: delete/change to end of word
                let count = self.take_count();
                self.apply_operator_with_motion(operator, 'e', count, changed);
            }
            Some('%') => {
                // d%/c%: delete/change to matching bracket
                self.apply_operator_bracket_motion(operator, changed);
            }
            Some('$') => {
                // y$/d$/c$: to end of current line (does not include the newline)
                let _ = self.take_count(); // count ignored for simplicity (same as D/C)
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let line_char_start = self.buffer().line_to_char(line);
                let line_len = self.buffer().line_len_chars(line);
                let has_newline = self.buffer().content.line(line).chars().last() == Some('\n');
                let line_end = if has_newline {
                    line_char_start + line_len - 1
                } else {
                    line_char_start + line_len
                };
                let start_pos = line_char_start + col;
                if start_pos >= line_end {
                    return EngineAction::None;
                }
                self.apply_charwise_operator_inclusive(operator, start_pos, line_end, changed);
            }
            Some('0') => {
                // y0/d0: from start of line to (not including) cursor
                let _ = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                if col == 0 {
                    return EngineAction::None;
                }
                let line_char_start = self.buffer().line_to_char(line);
                self.view_mut().cursor.col = 0;
                self.apply_charwise_operator(
                    operator,
                    line_char_start,
                    line_char_start + col,
                    changed,
                );
            }
            Some('^') => {
                // d^: delete to first non-blank char
                let _ = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let target = self.first_non_blank_col(line);
                if col == target {
                    return EngineAction::None;
                }
                let line_char_start = self.buffer().line_to_char(line);
                let (start, end) = if col > target {
                    (line_char_start + target, line_char_start + col)
                } else {
                    (line_char_start + col, line_char_start + target)
                };
                self.view_mut().cursor.col = target.min(col);
                self.apply_charwise_operator(operator, start, end, changed);
            }
            Some('h') => {
                // dh: delete count chars to the left
                let count = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let chars_to_delete = count.min(col);
                if chars_to_delete == 0 {
                    return EngineAction::None;
                }
                let line_char_start = self.buffer().line_to_char(line);
                let start = line_char_start + col - chars_to_delete;
                let end = line_char_start + col;
                self.view_mut().cursor.col = col - chars_to_delete;
                self.apply_charwise_operator(operator, start, end, changed);
            }
            Some('l') => {
                // dl: delete count chars to the right
                let count = self.take_count();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let line_len = self.buffer().line_len_chars(line);
                let has_nl = self.buffer().content.line(line).chars().last() == Some('\n');
                let max_col = if has_nl {
                    line_len.saturating_sub(1)
                } else {
                    line_len
                };
                let chars_to_delete = count.min(max_col.saturating_sub(col));
                if chars_to_delete == 0 {
                    return EngineAction::None;
                }
                let line_char_start = self.buffer().line_to_char(line);
                let start = line_char_start + col;
                let end = line_char_start + col + chars_to_delete;
                self.apply_charwise_operator(operator, start, end, changed);
            }
            Some('j') => {
                // dj: delete current line + count lines below (linewise).
                // Vim: if `j` cannot move at all (already on the last line), the
                // motion fails and the whole operator is a no-op — it does NOT
                // fall back to operating on just the current line.
                let count = self.take_count();
                let current_line = self.view().cursor.line;
                let last_line = self.buffer().len_lines().saturating_sub(1);
                if current_line >= last_line {
                    self.count = None;
                    return EngineAction::None;
                }
                let end_line = (current_line + count).min(last_line);
                self.apply_vertical_operator_motion(
                    operator,
                    count,
                    true,
                    (current_line, end_line),
                    changed,
                );
            }
            Some('k') => {
                // dk: delete current line + count lines above (linewise).
                // Vim: if `k` cannot move at all (already on the first line), the
                // motion fails and the whole operator is a no-op.
                let count = self.take_count();
                let current_line = self.view().cursor.line;
                if current_line == 0 {
                    self.count = None;
                    return EngineAction::None;
                }
                let start_line = current_line.saturating_sub(count);
                self.apply_vertical_operator_motion(
                    operator,
                    count,
                    false,
                    (start_line, current_line),
                    changed,
                );
            }
            Some('G') => {
                // dG: delete from current line to end (or to line N if count given)
                // G uses motion count as line number, not multiplied with operator count
                self.operator_count = None;
                let count = self.count.take();
                let current_line = self.view().cursor.line;
                let target_line = count
                    .map(|n| {
                        n.saturating_sub(1)
                            .min(self.buffer().len_lines().saturating_sub(1))
                    })
                    .unwrap_or_else(|| self.buffer().len_lines().saturating_sub(1));
                let (start, end) = if target_line >= current_line {
                    (current_line, target_line)
                } else {
                    (target_line, current_line)
                };
                self.apply_linewise_operator(operator, start, end, changed);
            }
            Some('{') => {
                // d{: delete backward to previous paragraph boundary (linewise).
                // { is exclusive: the destination (backward) is included but cursor
                // line is excluded.  Range: [target_line, cursor_line - 1].
                // Neovim example: "aaa\n\nbbb\nccc\nddd" cursor on ddd (line 4):
                //   d{ → "aaa\nddd" (deletes blank + bbb + ccc, keeps cursor line)
                let count = self.take_count();
                let cursor_line = self.view().cursor.line;
                for _ in 0..count {
                    self.move_paragraph_backward();
                }
                let target_line = self.view().cursor.line;
                if target_line < cursor_line {
                    self.apply_linewise_operator(
                        operator,
                        target_line,
                        cursor_line.saturating_sub(1),
                        changed,
                    );
                } else if target_line == cursor_line && target_line == 0 {
                    self.apply_linewise_operator(operator, cursor_line, cursor_line, changed);
                }
            }
            Some('}') => {
                // d}: delete forward to next paragraph boundary (linewise).
                // } is exclusive: cursor line is included but the destination
                // (the blank line } lands on) is excluded.
                // Range: [cursor_line, target_line - 1] when target is blank.
                // Neovim example: "line one\n\nline three" cursor on line one:
                //   d} → "\nline three" (deletes line one, keeps blank line)
                let count = self.take_count();
                let cursor_line = self.view().cursor.line;
                for _ in 0..count {
                    self.move_paragraph_forward();
                }
                let target_line = self.view().cursor.line;
                let last_line = self.buffer().len_lines().saturating_sub(1);
                // Exclude target blank line, unless } hit EOF (last line)
                let range_end = if target_line > cursor_line
                    && self.is_line_empty(target_line)
                    && target_line <= last_line
                {
                    target_line.saturating_sub(1)
                } else {
                    target_line
                };
                if cursor_line <= range_end {
                    self.apply_linewise_operator(operator, cursor_line, range_end, changed);
                }
            }
            Some('(') => {
                // d(: delete to previous sentence start (charwise)
                let count = self.take_count();
                let start_pos =
                    self.buffer().line_to_char(self.view().cursor.line) + self.view().cursor.col;
                for _ in 0..count {
                    self.move_sentence_backward();
                }
                let end_pos =
                    self.buffer().line_to_char(self.view().cursor.line) + self.view().cursor.col;
                if end_pos < start_pos {
                    self.apply_charwise_operator(operator, end_pos, start_pos, changed);
                }
            }
            Some(')') => {
                // d): delete to next sentence start (charwise)
                let count = self.take_count();
                let start_pos =
                    self.buffer().line_to_char(self.view().cursor.line) + self.view().cursor.col;
                for _ in 0..count {
                    self.move_sentence_forward();
                }
                let end_pos =
                    self.buffer().line_to_char(self.view().cursor.line) + self.view().cursor.col;
                if end_pos > start_pos {
                    self.view_mut().cursor.col = start_pos
                        - self
                            .buffer()
                            .line_to_char(self.buffer().content.char_to_line(start_pos));
                    self.view_mut().cursor.line = self.buffer().content.char_to_line(start_pos);
                    self.apply_charwise_operator(operator, start_pos, end_pos, changed);
                }
            }
            Some('H') => {
                // dH: delete from the current line to the [count]'th line from
                // the top of the screen (linewise). The count used to be
                // thrown away, making `d3H` behave as `dH`.
                let count = self.take_count().max(1);
                let current_line = self.view().cursor.line;
                let top = self.screen_top_target(count);
                let (s, e) = if top <= current_line {
                    (top, current_line)
                } else {
                    (current_line, top)
                };
                self.apply_linewise_operator(operator, s, e, changed);
            }
            Some('M') => {
                // dM: delete from current line to middle of screen (linewise).
                // `M` genuinely ignores its count, but must consume it.
                let _ = self.take_count();
                let current_line = self.view().cursor.line;
                let mid = self.middle_visible_line();
                let (s, e) = if mid <= current_line {
                    (mid, current_line)
                } else {
                    (current_line, mid)
                };
                self.apply_linewise_operator(operator, s, e, changed);
            }
            Some('L') => {
                // dL: delete from the current line to the [count]'th line from
                // the bottom of the screen (linewise) — see `dH`.
                let count = self.take_count().max(1);
                let current_line = self.view().cursor.line;
                let bot = self.screen_bottom_target(count);
                let (s, e) = if bot >= current_line {
                    (current_line, bot)
                } else {
                    (bot, current_line)
                };
                self.apply_linewise_operator(operator, s, e, changed);
            }
            Some('+') => {
                // d+: delete from current line through N lines down (linewise)
                let count = self.take_count();
                let current_line = self.view().cursor.line;
                let last_line = self.buffer().len_lines().saturating_sub(1);
                let end_line = (current_line + count).min(last_line);
                self.apply_linewise_operator(operator, current_line, end_line, changed);
            }
            Some('-') => {
                // d-: delete from current line through N lines up (linewise)
                let count = self.take_count();
                let current_line = self.view().cursor.line;
                let start_line = current_line.saturating_sub(count);
                self.apply_linewise_operator(operator, start_line, current_line, changed);
            }
            Some('_') => {
                // d_: delete from current line through N-1 lines down (linewise)
                let count = self.take_count();
                let current_line = self.view().cursor.line;
                let last_line = self.buffer().len_lines().saturating_sub(1);
                let end_line = (current_line + count - 1).min(last_line);
                self.apply_linewise_operator(operator, current_line, end_line, changed);
            }
            Some('|') => {
                // d|: delete from cursor to column N (charwise)
                let count = self.take_count();
                let target_col = count.saturating_sub(1);
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let max_col = self.get_max_cursor_col(line);
                let target = target_col.min(max_col);
                if target != col {
                    let line_start = self.buffer().line_to_char(line);
                    let (start, end) = if col > target {
                        (line_start + target, line_start + col)
                    } else {
                        (line_start + col, line_start + target)
                    };
                    self.view_mut().cursor.col = target.min(col);
                    self.apply_charwise_operator(operator, start, end, changed);
                }
            }
            Some(';') => {
                // d;: delete to next find repeat
                if let Some((find_type, target)) = self.last_find {
                    self.apply_operator_find_char(operator, find_type, target, changed);
                }
            }
            Some(',') => {
                // d,: delete to previous find repeat (reverse direction)
                if let Some((find_type, target)) = self.last_find {
                    let reversed = match find_type {
                        'f' => 'F',
                        'F' => 'f',
                        't' => 'T',
                        'T' => 't',
                        _ => find_type,
                    };
                    self.apply_operator_find_char(operator, reversed, target, changed);
                }
            }
            Some('f') | Some('t') | Some('F') | Some('T') => {
                // Deferred: need one more keystroke for the target char
                self.pending_find_operator = Some((operator, unicode.unwrap()));
            }
            Some('\'') => {
                // d'{mark}: linewise delete to mark — wait for mark char
                self.pending_key = Some('\'');
                self.pending_operator = Some(operator);
            }
            Some('`') => {
                // d`{mark}: charwise (exclusive) delete to exact mark position —
                // wait for mark char.
                self.pending_key = Some('`');
                self.pending_operator = Some(operator);
            }
            Some('/') | Some('?') => {
                // d/pat<CR>, c/pat, y/pat, d?pat, ...: enter Search mode but keep
                // the operator armed so `submit_search` can apply it once the
                // pattern is confirmed (see handle_search_key's "Return" arm).
                let count = self.take_count();
                self.pending_operator = Some(operator);
                self.mode = Mode::Search;
                self.command_buffer.clear();
                self.command_cursor = 0;
                self.search_direction = if unicode == Some('/') {
                    SearchDirection::Forward
                } else {
                    SearchDirection::Backward
                };
                self.search_start_cursor = Some(self.view().cursor);
                self.search_pending_count = count;
            }
            Some('n') | Some('N') => {
                // dn/dN, cn/cN, yn/yN: repeat the last search and operate over
                // the jump, the same way a fresh d/pat<CR> would.
                let count = self.take_count();
                let start_cursor = self.view().cursor;
                let forward = unicode == Some('n');
                for _ in 0..count {
                    let go_forward = if forward {
                        self.search_direction == SearchDirection::Forward
                    } else {
                        self.search_direction != SearchDirection::Forward
                    };
                    if go_forward {
                        self.search_next();
                    } else {
                        self.search_prev();
                    }
                }
                self.apply_operator_over_search_motion(operator, start_cursor, changed);
            }
            _ => {
                // Invalid motion - cancel operator. A pending count must not
                // survive to leak into the next, unrelated command.
                self.count = None;
                self.operator_count = None;
            }
        }
        EngineAction::None
    }

    /// Apply a case transform (toggle/lower/upper) over a char range in the buffer.
    pub(crate) fn apply_case_range(
        &mut self,
        start: usize,
        end: usize,
        op: char,
        changed: &mut bool,
    ) {
        if start >= end {
            return;
        }
        let original: String = self.buffer().content.slice(start..end).chars().collect();
        let transformed: String = original
            .chars()
            .map(|c| match op {
                '~' => {
                    if c.is_uppercase() {
                        c.to_lowercase().next().unwrap_or(c)
                    } else if c.is_lowercase() {
                        c.to_uppercase().next().unwrap_or(c)
                    } else {
                        c
                    }
                }
                'u' => c.to_lowercase().next().unwrap_or(c),
                'U' => c.to_uppercase().next().unwrap_or(c),
                _ => c,
            })
            .collect();
        if transformed != original {
            self.start_undo_group();
            self.delete_with_undo(start, end);
            self.insert_with_undo(start, &transformed);
            self.finish_undo_group();
            *changed = true;
        }
    }

    /// Park the cursor on the character at `pos`.
    pub(crate) fn move_cursor_to_range_start(&mut self, pos: usize) {
        let pos = pos.min(self.buffer().len_chars());
        let line = self.buffer().content.char_to_line(pos);
        self.view_mut().cursor.line = line;
        self.view_mut().cursor.col = pos - self.buffer().line_to_char(line);
        self.clamp_cursor_col();
    }

    /// Apply ROT13 encoding to a char range.
    pub(crate) fn apply_rot13_range(&mut self, start: usize, end: usize, changed: &mut bool) {
        if start >= end {
            return;
        }
        let original: String = self.buffer().content.slice(start..end).chars().collect();
        let transformed: String = original
            .chars()
            .map(|c| match c {
                'A'..='M' | 'a'..='m' => (c as u8 + 13) as char,
                'N'..='Z' | 'n'..='z' => (c as u8 - 13) as char,
                _ => c,
            })
            .collect();
        if transformed != original {
            self.start_undo_group();
            self.delete_with_undo(start, end);
            self.insert_with_undo(start, &transformed);
            self.finish_undo_group();
            *changed = true;
        }
    }

    /// Apply a charwise operator on a byte/char range [start..end), where
    /// the motion that produced the range is naturally *exclusive*
    /// (`end` is not itself included) — the common case.  See
    /// `apply_charwise_operator_kind` for `v`-forcing details.
    pub(crate) fn apply_charwise_operator(
        &mut self,
        operator: char,
        start: usize,
        end: usize,
        changed: &mut bool,
    ) {
        self.apply_charwise_operator_kind(operator, start, end, changed, false);
    }

    /// Apply a charwise operator on a byte/char range [start..end), where
    /// the motion that produced the range is naturally *inclusive* of its
    /// last character (`end` already points one past that character, e.g.
    /// `e`/`$`). See `apply_charwise_operator_kind`.
    pub(crate) fn apply_charwise_operator_inclusive(
        &mut self,
        operator: char,
        start: usize,
        end: usize,
        changed: &mut bool,
    ) {
        self.apply_charwise_operator_kind(operator, start, end, changed, true);
    }

    /// Apply a charwise operator on a byte/char range [start..end).
    ///
    /// `natural_inclusive` records whether, absent any `v` forcing, this
    /// range is inclusive of its last character (`e`, `E`, `ge`, `gE`, `$`,
    /// `f`/`t`, the `/pat/e` search offset, …) or exclusive (`w`, `b`, `F`/
    /// `T`, most others). Every caller of `apply_charwise_operator` /
    /// `apply_charwise_operator_inclusive` goes through this, so `v`-forcing
    /// applies uniformly — each call site must pick the flag that matches
    /// how its own range was built, or `v`-forcing will grow/shrink the
    /// range in the wrong direction. It exists so `v` forcing
    /// (`:help o_v`) has something to toggle: forcing a charwise motion with
    /// `v` flips inclusive <-> exclusive in place, without touching which
    /// characters were selected in the first place.
    pub(crate) fn apply_charwise_operator_kind(
        &mut self,
        operator: char,
        start: usize,
        end: usize,
        changed: &mut bool,
        natural_inclusive: bool,
    ) {
        // One-shot; consume unconditionally so it can never leak into a
        // later, unrelated command regardless of which branch below runs.
        let force_numbered = std::mem::take(&mut self.force_numbered_register);
        if start >= end {
            return;
        }
        // Force linewise mode: convert char range to line range and redirect
        if self.force_motion_mode == Some('V') {
            self.force_motion_mode = None;
            let start_line = self.buffer().content.char_to_line(start);
            let end_line = self
                .buffer()
                .content
                .char_to_line(end.saturating_sub(1).max(start));
            self.apply_linewise_operator(operator, start_line, end_line, changed);
            return;
        }
        // Force blockwise mode: apply operator as a block (rectangle)
        if self.force_motion_mode == Some('\x16') {
            self.force_motion_mode = None;
            let start_line = self.buffer().content.char_to_line(start);
            let start_line_char = self.buffer().line_to_char(start_line);
            let start_col = start - start_line_char;
            let end_char = end.saturating_sub(1).max(start);
            let end_line = self.buffer().content.char_to_line(end_char);
            let end_line_char = self.buffer().line_to_char(end_line);
            let end_col = end_char - end_line_char;
            let left_col = start_col.min(end_col);
            let right_col = start_col.max(end_col);
            self.apply_blockwise_operator(
                operator, start_line, end_line, left_col, right_col, changed,
            );
            return;
        }
        // Force charwise mode (`v`): the motion is already charwise, so
        // this just toggles inclusive <-> exclusive (:help o_v) by
        // shrinking or growing the range by one character.
        let (start, end) = if self.force_motion_mode == Some('v') {
            self.force_motion_mode = None;
            if natural_inclusive {
                (start, end.saturating_sub(1).max(start))
            } else {
                (start, (end + 1).min(self.buffer().len_chars()))
            }
        } else {
            self.force_motion_mode = None;
            (start, end)
        };
        if start >= end {
            return;
        }
        match operator {
            'y' => {
                let text: String = self.buffer().content.slice(start..end).chars().collect();
                let reg = self.active_register();
                self.set_yank_register(reg, text.clone(), false);
                self.clear_selected_register();
                // Record yank highlight
                let start_line = self.buffer().content.char_to_line(start);
                let start_line_char = self.buffer().line_to_char(start_line);
                let start_col = start - start_line_char;
                let end_char = end.saturating_sub(1).max(start);
                let end_line = self.buffer().content.char_to_line(end_char);
                let end_line_char = self.buffer().line_to_char(end_line);
                let end_col = end_char - end_line_char;
                self.record_yank_highlight(
                    Cursor {
                        line: start_line,
                        col: start_col,
                    },
                    Cursor {
                        line: end_line,
                        col: end_col,
                    },
                    false,
                );
            }
            'd' => {
                let text: String = self.buffer().content.slice(start..end).chars().collect();
                let reg = self.active_register();
                if force_numbered {
                    self.set_delete_register_special_motion(reg, text, false);
                } else {
                    self.set_delete_register(reg, text, false);
                }
                self.clear_selected_register();
                self.start_undo_group();
                self.delete_with_undo(start, end);
                self.clamp_cursor_col();
                self.finish_undo_group();
                *changed = true;
            }
            'c' => {
                let text: String = self.buffer().content.slice(start..end).chars().collect();
                let reg = self.active_register();
                if force_numbered {
                    self.set_delete_register_special_motion(reg, text, false);
                } else {
                    self.set_delete_register(reg, text, false);
                }
                self.clear_selected_register();
                self.start_undo_group();
                self.delete_with_undo(start, end);
                self.clamp_cursor_col_insert();
                self.mode = Mode::Insert;
                self.insert_text_buffer.clear();
                self.count = None;
                *changed = true;
            }
            '~' | 'u' | 'U' => {
                self.apply_case_range(start, end, operator, changed);
                // Like every other operator, `g~`/`gu`/`gU` leave the cursor
                // at the start of the region they changed.
                self.move_cursor_to_range_start(start);
            }
            'R' => {
                // g?: ROT13 encode
                self.apply_rot13_range(start, end, changed);
                self.move_cursor_to_range_start(start);
            }
            '>' | '<' | '=' => {
                // Indent/dedent/auto-indent: operate on full lines containing the range
                let start_line = self.buffer().content.char_to_line(start);
                let end_line = self
                    .buffer()
                    .content
                    .char_to_line(end.saturating_sub(1).max(start));
                let count = end_line - start_line + 1;
                if operator == '>' {
                    self.indent_lines(start_line, count, changed, true);
                } else if operator == '<' {
                    self.dedent_lines(start_line, count, changed, true);
                } else {
                    self.auto_indent_lines(start_line, count, changed);
                }
            }
            'q' | 'Q' => {
                // gq/gw: format lines containing the range
                let start_line = self.buffer().content.char_to_line(start);
                let end_line = self
                    .buffer()
                    .content
                    .char_to_line(end.saturating_sub(1).max(start));
                let saved = self.view().cursor;
                self.format_lines(start_line, end_line, changed);
                if operator == 'Q' {
                    self.view_mut().cursor = saved;
                    self.clamp_cursor_col();
                }
            }
            '!' => {
                // Filter: switch to command mode with range + !
                let start_line = self.buffer().content.char_to_line(start);
                let end_line = self
                    .buffer()
                    .content
                    .char_to_line(end.saturating_sub(1).max(start));
                self.mode = Mode::Command;
                self.command_buffer = format!("{},{}!", start_line + 1, end_line + 1);
                self.command_cursor = self.command_buffer.chars().count();
            }
            '@' => {
                // g@: call user-defined operatorfunc (charwise). #1623: set
                // '[ / '] to the motion's span first, so the callback can
                // query it via `vimcode.state.mark("[")` / `("]")` (matching
                // Neovim's own `operatorfunc` contract) instead of having to
                // re-derive the range from the cursor and motion type alone.
                let start_line = self.buffer().content.char_to_line(start);
                let start_col = start - self.buffer().line_to_char(start_line);
                let end_pos = end.saturating_sub(1).max(start);
                let end_line = self.buffer().content.char_to_line(end_pos);
                let end_col = end_pos - self.buffer().line_to_char(end_line);
                let buf_id = self.active_buffer_id();
                let marks = self.marks.entry(buf_id).or_default();
                marks.insert(
                    '[',
                    Cursor {
                        line: start_line,
                        col: start_col,
                    },
                );
                marks.insert(
                    ']',
                    Cursor {
                        line: end_line,
                        col: end_col,
                    },
                );
                self.view_mut().cursor.line = start_line;
                self.view_mut().cursor.col = start_col;
                self.plugin_run_operatorfunc("char");
            }
            _ => {}
        }
    }

    /// Apply a linewise operator on a range of lines [start_line..=end_line].
    pub(crate) fn apply_linewise_operator(
        &mut self,
        operator: char,
        start_line: usize,
        end_line: usize,
        changed: &mut bool,
    ) {
        // One-shot; a linewise delete already always lands in "1 via
        // `delete_lines`, so this flag is irrelevant here — just make sure it
        // can't leak into a later command when `apply_operator_exclusive_range`
        // redirected here instead of into `apply_charwise_operator`.
        self.force_numbered_register = false;
        if start_line > end_line {
            return;
        }
        // A linewise command that touches any part of a closed fold applies
        // to the fold's entire range (`:h fold-behavior`) — verified
        // against `nvim --headless`: `dd`/`yy` on a closed fold's header
        // remove/yank every line inside it, not just the header.
        let start_line = self
            .view()
            .enclosing_closed_fold(start_line)
            .map(|f| f.start)
            .unwrap_or(start_line);
        let end_line = self
            .view()
            .enclosing_closed_fold(end_line)
            .map(|f| f.end)
            .unwrap_or(end_line);
        // Force charwise mode: convert line range to char range and redirect
        if self.force_motion_mode == Some('v') {
            self.force_motion_mode = None;
            let start = self.buffer().line_to_char(start_line);
            let end = self
                .buffer()
                .line_to_char((end_line + 1).min(self.buffer().len_lines()));
            self.apply_charwise_operator(operator, start, end, changed);
            return;
        }
        // Force blockwise mode: convert to block using cursor column
        if self.force_motion_mode == Some('\x16') {
            self.force_motion_mode = None;
            let col = self.view().cursor.col;
            self.apply_blockwise_operator(operator, start_line, end_line, col, col, changed);
            return;
        }
        self.force_motion_mode = None;
        let count = end_line - start_line + 1;
        self.view_mut().cursor.line = start_line;
        // Real Vim leaves the cursor on its original column for `d`/`y` through this path
        // (verified against `nvim --headless`: `dj`/`y}` from col 2 land back on col 2, matching
        // plain `dd`'s own `delete_lines`). The operator arms below that need a specific column
        // (`c`, `~`/`u`/`U`/`R`, `@`) already set one explicitly, so they are unaffected.
        match operator {
            'y' => {
                self.yank_lines(count);
            }
            'd' => {
                self.start_undo_group();
                self.delete_lines(count, changed);
                self.finish_undo_group();
            }
            'c' => {
                // Delete lines content, enter insert mode (like cc on range)
                self.start_undo_group();
                // Delete the remaining lines below (count - 1)
                if count > 1 {
                    let next_line = start_line + 1;
                    let next_start = self.buffer().line_to_char(next_line);
                    let last_line = (start_line + count).min(self.buffer().len_lines());
                    let last_end = self.buffer().line_to_char(last_line);
                    if next_start < last_end {
                        let deleted: String = self
                            .buffer()
                            .content
                            .slice(next_start..last_end)
                            .chars()
                            .collect();
                        let reg = self.active_register();
                        self.set_delete_register(reg, deleted, true);
                        self.clear_selected_register();
                        self.delete_with_undo(next_start, last_end);
                    }
                }
                // Clear first line content
                let first_line_start = self.buffer().line_to_char(start_line);
                let first_line_len = self.buffer().line_len_chars(start_line);
                let first_has_nl =
                    self.buffer().content.line(start_line).chars().last() == Some('\n');
                let first_end = if first_has_nl && first_line_len > 0 {
                    first_line_start + first_line_len - 1
                } else {
                    first_line_start + first_line_len
                };
                if first_line_start < first_end {
                    self.delete_with_undo(first_line_start, first_end);
                }
                self.view_mut().cursor.col = 0;
                self.mode = Mode::Insert;
                self.insert_text_buffer.clear();
                self.count = None;
                *changed = true;
            }
            '>' => {
                self.indent_lines(start_line, count, changed, true);
            }
            '<' => {
                self.dedent_lines(start_line, count, changed, true);
            }
            '=' => {
                self.auto_indent_lines(start_line, count, changed);
            }
            '~' | 'u' | 'U' => {
                let start = self.buffer().line_to_char(start_line);
                let end = self
                    .buffer()
                    .line_to_char((end_line + 1).min(self.buffer().len_lines()));
                self.apply_case_range(start, end, operator, changed);
                // A *linewise* case operator lands on the first non-blank of
                // the first line it changed (#807, `op:g~~ cursor`, `op:gUU`).
                self.move_cursor_to_first_non_blank(start_line);
            }
            'R' => {
                // g?: ROT13 encode lines
                let start = self.buffer().line_to_char(start_line);
                let end = self
                    .buffer()
                    .line_to_char((end_line + 1).min(self.buffer().len_lines()));
                self.apply_rot13_range(start, end, changed);
                self.move_cursor_to_first_non_blank(start_line);
            }
            'q' => {
                // gq: format lines
                self.format_lines(start_line, end_line, changed);
            }
            'Q' => {
                // gw: format lines, keep cursor
                let saved = self.view().cursor;
                self.format_lines(start_line, end_line, changed);
                self.view_mut().cursor = saved;
                self.clamp_cursor_col();
            }
            '!' => {
                // Filter: switch to command mode with range + !
                self.mode = Mode::Command;
                self.command_buffer = format!("{},{}!", start_line + 1, end_line + 1);
                self.command_cursor = self.command_buffer.chars().count();
            }
            '@' => {
                // g@: call user-defined operatorfunc (linewise). #1623:
                // set '[ / '] to the motion's range first (see the charwise
                // '@' arm in `apply_charwise_operator` for why) — '[ at the
                // first line's start, '] at the last line's last column.
                let buf_id = self.active_buffer_id();
                let end_col = self.buffer().line_len_chars(end_line).saturating_sub(1);
                let marks = self.marks.entry(buf_id).or_default();
                marks.insert(
                    '[',
                    Cursor {
                        line: start_line,
                        col: 0,
                    },
                );
                marks.insert(
                    ']',
                    Cursor {
                        line: end_line,
                        col: end_col,
                    },
                );
                self.view_mut().cursor.line = start_line;
                self.view_mut().cursor.col = 0;
                self.plugin_run_operatorfunc("line");
            }
            _ => {}
        }
    }

    /// Apply an operator with a find-char motion (dfx, dtx, dFx, dTx).
    pub(crate) fn apply_operator_find_char(
        &mut self,
        operator: char,
        find_type: char,
        target: char,
        changed: &mut bool,
    ) {
        let count = self.take_count();
        let start_col = self.view().cursor.col;
        let line = self.view().cursor.line;
        let line_start = self.buffer().line_to_char(line);

        // Execute the find motion (repeat for count)
        let mut found = false;
        for _ in 0..count {
            if self.find_char(find_type, target) {
                found = true;
            } else {
                break;
            }
        }
        self.last_find = Some((find_type, target));

        if !found {
            return; // find_char found no match
        }
        let end_col = self.view().cursor.col;

        // Calculate range
        let (range_start, range_end) = if find_type == 'f' || find_type == 't' {
            // Forward: start_col..=end_col (inclusive of end for operators)
            (line_start + start_col, line_start + end_col + 1)
        } else {
            // Backward (F/T): end_col..start_col (exclusive of start — don't delete char under cursor)
            (line_start + end_col, line_start + start_col)
        };

        // Restore cursor to start of range for charwise operations
        self.view_mut().cursor.col = if find_type == 'F' || find_type == 'T' {
            end_col
        } else {
            start_col
        };

        // f/t are naturally inclusive of the found character (`range_end`
        // above already accounts for that with `+1`); F/T are naturally
        // exclusive of the cursor's original position (:help f, :help F).
        // This only matters when `v` forces the motion charwise-toggled
        // — otherwise it's a no-op.
        if find_type == 'f' || find_type == 't' {
            self.apply_charwise_operator_inclusive(operator, range_start, range_end, changed);
        } else {
            self.apply_charwise_operator(operator, range_start, range_end, changed);
        }
    }

    /// gn: find next (or prev if `backward`) search match, enter Visual mode selecting it.
    /// If `op` is Some('c'), delete the match and enter Insert (cgn).
    pub(crate) fn cmd_gn(&mut self, op: Option<char>, backward: bool, changed: &mut bool) {
        if self.search_matches.is_empty() {
            self.message = format!("Pattern not found: {}", self.search_query);
            return;
        }
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let cursor_char = self.buffer().line_to_char(line) + col;

        // `:h gn` / `:h gN` — "If the cursor is on the match, visually selects it." This applies
        // regardless of direction: a strict `<`/`>=` comparison against the cursor would otherwise
        // skip straight past the match the cursor is already sitting in.
        let on_match = self
            .search_matches
            .iter()
            .position(|&(start, end)| cursor_char >= start && cursor_char < end);

        // `:h gn`: "like the `n` command" — so it honours `'wrapscan'` the
        // same way `search_next`/`search_prev` do: off, and no match in the
        // requested direction, stay put with the matching E384/E385 message
        // instead of wrapping.
        let idx = if let Some(i) = on_match {
            i
        } else if backward {
            match self
                .search_matches
                .iter()
                .rposition(|(start, _)| *start < cursor_char)
            {
                Some(i) => i,
                None if self.settings.wrapscan => self.search_matches.len() - 1,
                None => {
                    self.message = format!(
                        "E384: search hit TOP without match for: {}",
                        self.search_query
                    );
                    return;
                }
            }
        } else {
            match self
                .search_matches
                .iter()
                .position(|(start, _)| *start >= cursor_char)
            {
                Some(i) => i,
                None if self.settings.wrapscan => 0,
                None => {
                    self.message = format!(
                        "E385: search hit BOTTOM without match for: {}",
                        self.search_query
                    );
                    return;
                }
            }
        };

        let (match_start, match_end) = self.search_matches[idx];

        // Convert char positions to line/col
        let start_line = self.buffer().content.char_to_line(match_start);
        let start_line_char = self.buffer().line_to_char(start_line);
        let start_col = match_start - start_line_char;

        let end_char = match_end.saturating_sub(1).max(match_start);
        let end_line = self.buffer().content.char_to_line(end_char);
        let end_line_char = self.buffer().line_to_char(end_line);
        let end_col = end_char - end_line_char;

        if let Some(op_char) = op {
            // Operator mode: delete the match, optionally enter Insert
            self.view_mut().cursor.line = start_line;
            self.view_mut().cursor.col = start_col;
            let delete_start = match_start;
            let delete_end = match_end;
            let deleted: String = self
                .buffer()
                .content
                .slice(delete_start..delete_end)
                .chars()
                .collect();
            let reg = self.active_register();
            self.set_delete_register(reg, deleted, false);
            self.start_undo_group();
            self.delete_with_undo(delete_start, delete_end);
            *changed = true;
            if op_char == 'c' {
                self.mode = Mode::Insert;
                self.insert_text_buffer.clear();
                // Don't finish_undo_group — let insert mode do it
            } else {
                self.finish_undo_group();
                self.clamp_cursor_col();
            }
        } else {
            // Select the match in Visual mode
            self.mode = Mode::Visual;
            self.visual_anchor = Some(Cursor {
                line: start_line,
                col: start_col,
            });
            self.view_mut().cursor.line = end_line;
            self.view_mut().cursor.col = end_col;
            self.search_index = Some(idx);
        }
    }

    /// Handle a key press while leader mode is active (after pressing the leader key).
    /// Handle keys while breadcrumb focus mode is active.
    /// h/l navigate segments, Enter opens scoped picker, Escape exits.
    fn handle_breadcrumb_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        _ctrl: bool,
    ) -> EngineAction {
        match (key_name, unicode) {
            (_, Some('h')) | ("Left", _) => {
                if self.breadcrumb_selected > 0 {
                    self.breadcrumb_selected -= 1;
                }
            }
            (_, Some('l')) | ("Right", _) => {
                if self.breadcrumb_selected + 1 < self.breadcrumb_segments.len() {
                    self.breadcrumb_selected += 1;
                }
            }
            ("Return", _) => {
                self.breadcrumb_focus = false;
                self.breadcrumb_open_scoped();
            }
            _ => {
                // Escape or any other key exits breadcrumb focus
                self.breadcrumb_focus = false;
            }
        }
        EngineAction::None
    }

    pub(crate) fn handle_leader_key(&mut self, unicode: Option<char>) -> EngineAction {
        let ch = match unicode {
            Some(c) => c,
            None => {
                // Non-unicode key (e.g. arrow) — cancel leader
                self.leader_partial = None;
                return EngineAction::None;
            }
        };
        let mut partial = self.leader_partial.take().unwrap_or_default();
        partial.push(ch);

        // All known built-in leader sequences
        const SEQUENCES: &[&str] = &[
            "b", "rn", "gf", "gF", "gi", "gb", "ca", "sb", "sf", "sg", "sk", "so", "sp", "sw",
            "ai", "ak", "ar",
        ];

        match partial.as_str() {
            "ai" => {
                // #1450 point 2: in Visual mode, stage the selection as the
                // next AI-panel attachment and focus the panel (see
                // `Engine::acp_attach_visual_selection_and_focus`'s doc).
                // Outside Visual mode there's no selection to attach, so
                // this just focuses the panel — the same fallback the
                // palette's plain `chat_open` action already has.
                //
                // This arm only ever runs to *enter* the panel — once
                // `ai_has_focus` is true, every keystroke (including this
                // same leader sequence typed again) routes straight to
                // `render::route_ai_chat_event` instead of reaching
                // `Engine::handle_key`'s dispatch ladder at all (see
                // `render::route_focus_key`'s doc), so there is no second
                // pass through here to toggle. The toggle-back-to-editor
                // half of `<leader>ai` lives in
                // `Engine::ai_leader_toggle_key`, called from
                // `render::route_ai_chat_event` itself.
                if matches!(
                    self.mode,
                    Mode::Visual | Mode::VisualLine | Mode::VisualBlock
                ) {
                    self.acp_attach_visual_selection_and_focus();
                } else {
                    self.ai_has_focus = true;
                    // This is a fresh entry into the panel, so
                    // any `<leader>ai` partial match left buffered from a
                    // previous session (this arm bypasses
                    // `clear_sidebar_focus`, unlike `focus_sidebar_panel`)
                    // must not carry over and wrongly complete against the
                    // very first characters of this new session's message.
                    self.ai_leader_toggle_pending.clear();
                }
            }
            "b" => {
                // Enter breadcrumb focus mode
                self.rebuild_breadcrumb_segments();
                if !self.breadcrumb_segments.is_empty() {
                    self.breadcrumb_focus = true;
                    self.breadcrumb_selected = self.breadcrumb_segments.len() - 1;
                } else {
                    self.message = "No breadcrumb segments".to_string();
                }
            }
            "rn" => {
                // LSP rename — enter command mode pre-filled with :Rename <word>
                let word = self.word_under_cursor().unwrap_or_default();
                self.mode = crate::core::Mode::Command;
                self.command_buffer = format!("Rename {word}");
                self.command_cursor = self.command_buffer.chars().count();
            }
            "gf" | "gF" => {
                // LSP format whole file
                self.lsp_format_current();
            }
            "gi" => {
                // LSP go to implementation
                self.push_jump_location();
                self.lsp_request_implementation();
            }
            "ca" => {
                // Show LSP code actions for the current line
                self.show_code_actions_popup();
            }
            "gb" => {
                // Toggle inline git blame
                self.toggle_inline_blame();
            }
            "ak" => {
                // In-buffer inline review — keep the agent hunk
                // under the cursor. Deliberately not bare `a`/`r` (those
                // are vim's own append/replace-char) — see `acp_turn_ops.
                // rs`'s "in-buffer inline review" section doc.
                self.acp_inline_review_keep_at_cursor();
            }
            "ar" => {
                // In-buffer inline review — revert the agent hunk
                // under the cursor to its pre-turn content.
                self.acp_inline_review_reject_at_cursor();
            }
            "sb" => {
                self.open_picker(PickerSource::Buffers);
            }
            "sf" => {
                self.open_picker(PickerSource::Files);
            }
            "sg" => {
                self.open_picker(PickerSource::Grep);
            }
            "sk" => {
                self.open_picker(PickerSource::Keybindings);
            }
            "so" => {
                // Document outline / symbol navigation
                self.open_picker(PickerSource::CommandCenter);
                self.picker_set_query("@");
                self.picker_filter();
                self.picker_load_preview();
            }
            "sp" => {
                self.open_picker(PickerSource::Commands);
            }
            "sw" => {
                // Grep word under cursor
                if let Some(word) = self.word_under_cursor() {
                    self.open_picker(PickerSource::Grep);
                    self.picker_set_query(word);
                    self.picker_filter();
                    self.picker_load_preview();
                } else {
                    self.open_picker(PickerSource::Grep);
                }
            }
            s => {
                // Check if this is a complete plugin keymap match
                let leader_key = format!("<leader>{s}");
                if self.plugin_run_keymap("n", &leader_key) {
                    return EngineAction::None;
                }

                // Check if partial is a prefix of a built-in sequence
                if SEQUENCES.iter().any(|seq| seq.starts_with(s)) {
                    self.leader_partial = Some(partial);
                    return EngineAction::None;
                }

                // Check if partial is a prefix of any plugin keymap
                let prefix = format!("<leader>{s}");
                let has_plugin_prefix = self
                    .plugin_manager
                    .as_ref()
                    .is_some_and(|pm| pm.has_keymap_prefix("n", &prefix));
                if has_plugin_prefix {
                    self.leader_partial = Some(partial);
                } else {
                    self.message = format!("Unknown leader sequence: <leader>{partial}");
                }
            }
        }
        EngineAction::None
    }

    /// Special `cw`/`cW` handler: change to end of word without including
    /// trailing whitespace.  Vim's `:help cw`: "When the cursor is in a word,
    /// `cw` and `cW` do not include the white space after a word."
    fn apply_cw_special(&mut self, count: usize, bigword: bool, changed: &mut bool) {
        let start_cursor = self.view().cursor;
        let start_pos = self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
        let total = self.buffer().len_chars();

        // On whitespace, `cw`/`cW` do NOT get the "like ce" special case —
        // they behave like a plain `dw`/`dW` (Vim: ":help cw" only special-cases
        // a start on a non-blank). That means only the whitespace run up to the
        // next word is consumed, not a jump into/through that next word.
        if start_pos < total {
            let ch = self.buffer().content.char(start_pos);
            if ch.is_whitespace() {
                if bigword {
                    let start_cursor = self.view().cursor;
                    let start_pos =
                        self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
                    for _ in 0..count {
                        self.move_bigword_forward();
                    }
                    let end_cursor = self.view().cursor;
                    let mut end_pos = self.buffer().line_to_char(end_cursor.line) + end_cursor.col;
                    self.view_mut().cursor = start_cursor;
                    if end_cursor.line > start_cursor.line {
                        let line_char_start = self.buffer().line_to_char(start_cursor.line);
                        let line_len = self.buffer().line_len_chars(start_cursor.line);
                        let has_nl = self.buffer().content.line(start_cursor.line).chars().last()
                            == Some('\n');
                        end_pos = if has_nl {
                            (line_char_start + line_len - 1).min(end_pos)
                        } else {
                            (line_char_start + line_len).min(end_pos)
                        };
                    }
                    if start_pos < end_pos {
                        self.apply_charwise_operator('c', start_pos, end_pos, changed);
                    }
                } else {
                    // Two edge cases the shared `dw` path
                    // (`apply_operator_with_motion`) gets wrong specifically
                    // for `cw`:
                    //
                    //  - A completely empty line: real `dw` deletes the
                    //    line's own newline and joins with the next line
                    //    (Neovim behavior, matched inside
                    //    `apply_operator_with_motion`) — but `cw` must NOT
                    //    join. There is nothing on the line to change, so
                    //    `cw` just enters insert mode on the (still empty)
                    //    line, like `s` does.
                    //  - Trailing whitespace at the very end of the buffer
                    //    (no following word and no further line to land
                    //    on): the shared `w`-motion clamps back onto the
                    //    same last character instead of advancing, which
                    //    turns into a no-op range — `cw` must still consume
                    //    that trailing whitespace and enter insert mode.
                    let line = start_cursor.line;
                    let line_len = self.buffer().line_len_chars(line);
                    let is_empty_line = line_len == 0
                        || (line_len == 1
                            && self.buffer().content.line(line).chars().next() == Some('\n'));
                    if is_empty_line {
                        self.start_undo_group();
                        self.insert_text_buffer.clear();
                        self.mode = Mode::Insert;
                        self.count = None;
                        return;
                    }
                    self.apply_operator_with_motion('c', 'w', count, changed);
                    if self.mode != Mode::Insert {
                        // The shared `w`-motion didn't move at all (ran off
                        // the end of the buffer while still inside the
                        // whitespace run under the cursor) — consume the
                        // remaining whitespace to the end of the buffer
                        // directly instead of leaving `cw` a no-op.
                        let total = self.buffer().len_chars();
                        if start_pos < total {
                            self.apply_charwise_operator('c', start_pos, total, changed);
                        }
                    }
                }
                return;
            }
        }

        // On a non-blank (word char or punctuation run): change up through the
        // end of the Nth run under the cursor, WITHOUT extending into trailing
        // whitespace or hopping onto a following word.  This deliberately does
        // NOT reuse the `e`/`E` motion (move_word_end) — that motion's "already
        // at the end of a word" rule jumps forward onto the *next* word when the
        // cursor sits on a short/lone punctuation run, which is wrong for `cw`.
        let mut end = start_pos;
        for i in 0..count {
            if end >= total {
                break;
            }
            if bigword {
                while end < total && !self.buffer().content.char(end).is_whitespace() {
                    end += 1;
                }
            } else if self.is_word_char(self.buffer().content.char(end)) {
                while end < total && self.is_word_char(self.buffer().content.char(end)) {
                    end += 1;
                }
            } else {
                // Punctuation run: scan to its end (stop at a word char or whitespace).
                while end < total {
                    let c = self.buffer().content.char(end);
                    if self.is_word_char(c) || c.is_whitespace() {
                        break;
                    }
                    end += 1;
                }
            }
            // Between words (not after last): skip whitespace to reach next word
            if i + 1 < count {
                while end < total && self.buffer().content.char(end).is_whitespace() {
                    end += 1;
                }
            }
        }

        if start_pos >= end {
            return;
        }

        self.apply_charwise_operator('c', start_pos, end, changed);
    }

    /// Shared body for the `j`/`k` operator-pending handlers (`dj`/`dk` and their `v`-forced
    /// charwise variants `dvj`/`dvk`).
    ///
    /// `j`/`k` are ordinarily linewise, so the un-forced case just uses the caller-computed
    /// whole-line `line_range`. But `:help o_v` says forcing a linewise motion charwise takes
    /// "the cursor position" as one end and "the position the motion would move the cursor to"
    /// as the other — the *exact* landing column, not the whole target line. Rather than
    /// reimplementing that column (curswant, folds via `is_line_hidden`, …), this runs the real
    /// `move_down`/`move_up` to find it, then rewinds the cursor before either operator applies.
    fn apply_vertical_operator_motion(
        &mut self,
        operator: char,
        count: usize,
        down: bool,
        line_range: (usize, usize),
        changed: &mut bool,
    ) {
        if self.force_motion_mode != Some('v') {
            self.apply_linewise_operator(operator, line_range.0, line_range.1, changed);
            return;
        }
        let start_cursor = self.view().cursor;
        let start_pos = self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
        let mut moved = false;
        for _ in 0..count {
            let did_move = if down {
                self.move_down()
            } else {
                self.move_up()
            };
            if !did_move {
                break;
            }
            moved = true;
        }
        if !moved {
            // Motion couldn't move at all: the whole operator is a no-op,
            // same as the un-forced case (checked by the callers before
            // they even get here, but a forced count-0 move can still
            // land here if a future caller stops checking that).
            self.view_mut().cursor = start_cursor;
            self.force_motion_mode = None;
            return;
        }
        let end_cursor = self.view().cursor;
        let end_pos = self.buffer().line_to_char(end_cursor.line) + end_cursor.col;
        self.view_mut().cursor = start_cursor;
        // This range is already the fully-resolved forced-exclusive
        // range; clear the force flag now so `apply_charwise_operator`'s
        // own `v`-toggle (meant for motions that are natively charwise)
        // does not fire a second time on top of it.
        self.force_motion_mode = None;
        let (lo, hi) = if start_pos <= end_pos {
            (start_pos, end_pos)
        } else {
            (end_pos, start_pos)
        };
        let lo_line = self.buffer().content.char_to_line(lo);
        self.view_mut().cursor.line = lo_line;
        self.view_mut().cursor.col = lo - self.buffer().line_to_char(lo_line);
        self.apply_charwise_operator(operator, lo, hi, changed);
    }

    pub(crate) fn apply_operator_with_motion(
        &mut self,
        operator: char,
        motion: char,
        count: usize,
        changed: &mut bool,
    ) {
        // Save cursor position
        let start_cursor = self.view().cursor;
        let start_pos = self.buffer().line_to_char(start_cursor.line) + start_cursor.col;

        // Execute motion to find end position.  Track the cursor as it stood
        // just before the FINAL step of a multi-count motion (`pre_final_cursor`)
        // — Vim's line-boundary clamp below only fires when that last single
        // word-step is the one that crosses onto a new line, not whenever the
        // motion crossed a line boundary at any point during a multi-count `2dw`
        // (":help word-motions": "the *last* word moved over is at the end of
        // a line").
        let mut pre_final_cursor = start_cursor;
        for i in 0..count {
            if i == count - 1 {
                pre_final_cursor = self.view().cursor;
            }
            match motion {
                'w' => self.move_word_forward(),
                'b' => self.move_word_backward(),
                'e' => self.move_word_end(),
                _ => return,
            }
        }

        let end_cursor = self.view().cursor;
        let end_pos = self.buffer().line_to_char(end_cursor.line) + end_cursor.col;

        // Restore cursor to start position
        self.view_mut().cursor = start_cursor;

        // Vim rule: 'w' operator motion does not cross line boundaries.
        // When the *final* word-step lands on the next line (col 0), clamp the
        // end to just before the newline on the line that step started from, so
        // dw/yw on the last word of a line does not delete/yank the newline
        // character.  A `2dw`/`3dw` whose final step stays on the same line
        // (even though earlier steps crossed a line boundary) is NOT clamped —
        // it continues across the line end, joining lines, as Vim does.
        // Exception: on an empty line (only '\n'), dw should delete the newline
        // and join with the next line (Neovim behavior).
        let end_pos = if motion == 'w' && end_cursor.line > pre_final_cursor.line {
            let line = pre_final_cursor.line;
            let line_char_start = self.buffer().line_to_char(line);
            let line_len = self.buffer().line_len_chars(line);
            let is_empty_line =
                line_len == 1 && self.buffer().content.line(line).chars().next() == Some('\n');
            if is_empty_line {
                // Empty line: dw deletes the newline (joins with next line)
                end_pos
            } else {
                let has_newline = self.buffer().content.line(line).chars().last() == Some('\n');
                if has_newline {
                    (line_char_start + line_len - 1).min(end_pos) // before the \n
                } else {
                    (line_char_start + line_len).min(end_pos)
                }
            }
        } else {
            end_pos
        };

        // Determine range to delete
        let (delete_start, delete_end) = match start_pos.cmp(&end_pos) {
            std::cmp::Ordering::Less => {
                // Forward motion: delete from start to end (inclusive for 'e', exclusive for 'w')
                if motion == 'e' {
                    // 'e' moves to end of word, so include that character
                    (start_pos, (end_pos + 1).min(self.buffer().len_chars()))
                } else {
                    // 'w' moves to start of next word (exclusive end).
                    // Exception: when the file has no trailing newline and the word
                    // is the last one, move_word_forward clamps to total_chars-1
                    // (the last char) instead of going past it.  The normal range
                    // [start, end_pos) would then miss that final character.
                    // Detect this by checking that end_pos is the last char and it
                    // is not a newline (if it were '\n', the existing line-boundary
                    // clamping has already handled things correctly) — AND that it
                    // was actually reached via that clamp rather than landing
                    // cleanly on the start of a fresh word/WORD (a genuine next-word
                    // landing is always immediately preceded by whitespace; a
                    // clamped position is not, since it's still inside the run the
                    // motion was scanning when it ran out of buffer — this matters
                    // for a multi-count `2dw`/`3dw` whose earlier steps already
                    // landed cleanly on a later line's word, e.g. "a b"/"c d").
                    let total = self.buffer().len_chars();
                    let landed_mid_run =
                        end_pos > 0 && !self.buffer().content.char(end_pos - 1).is_whitespace();
                    let end = if end_pos + 1 == total
                        && total > 0
                        && self.buffer().content.char(end_pos) != '\n'
                        && landed_mid_run
                    {
                        total
                    } else {
                        end_pos
                    };
                    (start_pos, end)
                }
            }
            std::cmp::Ordering::Greater => {
                // Backward motion (db): delete from end to start
                (end_pos, start_pos)
            }
            std::cmp::Ordering::Equal => {
                // No movement (e.g. single word on line, w clamps to end of word)
                return;
            }
        };

        if delete_start >= delete_end {
            return;
        }

        // For backward motion, move cursor to start of range
        if start_pos > end_pos {
            self.view_mut().cursor = end_cursor;
        }

        // `e` is naturally inclusive of its last character (`delete_end` above already accounts
        // for that with `+1`); `w`/`b` are naturally exclusive. This only matters when `v`
        // forces the motion charwise-toggled; otherwise it's a no-op.
        if motion == 'e' {
            self.apply_charwise_operator_inclusive(operator, delete_start, delete_end, changed);
        } else {
            self.apply_charwise_operator(operator, delete_start, delete_end, changed);
        }
    }

    /// Apply `operator` over an *exclusive* charwise range `[lo, hi)`,
    /// applying Vim's `:help exclusive-linewise` adjustment: an exclusive
    /// motion whose end lands exactly at column 1 of a line either becomes
    /// linewise (when the start was at or before the first non-blank of its
    /// line) or has its end pulled back to the end of the previous line
    /// (motion becomes inclusive of that line's last character).
    ///
    /// Shared by the operator-pending search motion (`d/pat`, `dn`) and mark
    /// motion (`` d`a ``) paths, both of which resolve to "delete everything
    /// between the original cursor and wherever the motion landed."
    pub(crate) fn apply_operator_exclusive_range(
        &mut self,
        operator: char,
        lo: usize,
        hi: usize,
        changed: &mut bool,
    ) {
        if lo >= hi {
            return;
        }
        let hi_line = self.buffer().content.char_to_line(hi);
        let hi_line_start = self.buffer().line_to_char(hi_line);
        if hi == hi_line_start && hi_line > 0 {
            let lo_line = self.buffer().content.char_to_line(lo);
            let lo_col = lo - self.buffer().line_to_char(lo_line);
            let lo_fnb_col = self.first_non_blank_col(lo_line);
            if lo_col <= lo_fnb_col {
                // Becomes linewise; the line the end landed on (col 1) is excluded.
                let end_line = (hi_line - 1).max(lo_line);
                self.apply_linewise_operator(operator, lo_line, end_line, changed);
                return;
            }
            // Stays charwise, but the end is pulled back to the end of the
            // previous line (inclusive of its last character).
            let prev_line = hi_line - 1;
            let prev_line_start = self.buffer().line_to_char(prev_line);
            let prev_line_len = self.buffer().line_len_chars(prev_line);
            let prev_has_nl = self.buffer().content.line(prev_line).chars().last() == Some('\n');
            // One past the last REAL character of `prev_line` — already the
            // correct exclusive-range end, since dropping the trailing
            // newline from the length lands exactly there.
            let prev_content_end = prev_line_start
                + if prev_has_nl {
                    prev_line_len.saturating_sub(1)
                } else {
                    prev_line_len
                };
            let new_hi = prev_content_end.min(self.buffer().len_chars()).max(lo + 1);
            self.apply_charwise_operator(operator, lo, new_hi, changed);
            return;
        }
        self.apply_charwise_operator(operator, lo, hi, changed);
    }

    /// Apply `operator` over the motion from `start_cursor` (the cursor
    /// position before a search) to wherever the engine's *current* cursor
    /// now sits (after `submit_search`/`search_next`/`search_prev` jumped it
    /// there) — the shared tail for `d/pat<CR>`, `c/pat`, `y/pat`, `dn`, `dN`.
    ///
    /// Linewise exactly when the active search offset is a line offset
    /// (`/pat/+1`, see `search_offset_is_linewise`); otherwise an exclusive
    /// charwise motion (see `apply_operator_exclusive_range`).
    pub(crate) fn apply_operator_over_search_motion(
        &mut self,
        operator: char,
        start_cursor: Cursor,
        changed: &mut bool,
    ) {
        let end_cursor = self.view().cursor;
        self.view_mut().cursor = start_cursor;

        if start_cursor.line == end_cursor.line && start_cursor.col == end_cursor.col {
            return;
        }

        let start_pos = self.buffer().line_to_char(start_cursor.line) + start_cursor.col;
        let end_pos = self.buffer().line_to_char(end_cursor.line) + end_cursor.col;

        if self.search_offset_is_linewise() {
            let (start_line, end_line) = if start_cursor.line <= end_cursor.line {
                (start_cursor.line, end_cursor.line)
            } else {
                (end_cursor.line, start_cursor.line)
            };
            self.apply_linewise_operator(operator, start_line, end_line, changed);
            return;
        }

        // A backward motion (`?`) puts the cursor at the earlier position
        // once the operator range is applied.
        if end_pos < start_pos {
            self.view_mut().cursor = end_cursor;
        }
        let (lo, hi) = if start_pos <= end_pos {
            (start_pos, end_pos)
        } else {
            (end_pos, start_pos)
        };

        // `d/pat<CR>`, `dn`, `dN`, … always land in "1 on delete, even when
        // the match is within one line (#806, "d/ goes to \"1", "dn goes to
        // \"1") — consumed by `apply_charwise_operator`/
        // `apply_operator_exclusive_range` just below.
        self.force_numbered_register = true;

        // `:help search-offset`: an `e[+-N]` offset (`/pat/e`) makes the
        // search motion INCLUSIVE of the last matched character — bypass the
        // exclusive-linewise adjustment entirely and just extend the range.
        if self.search_offset.trim().starts_with('e') {
            let hi = (hi + 1).min(self.buffer().len_chars());
            // The `e` search offset is naturally inclusive of the last
            // matched character (:help search-offset, #881 review).
            self.apply_charwise_operator_inclusive(operator, lo, hi, changed);
        } else {
            self.apply_operator_exclusive_range(operator, lo, hi, changed);
        }
    }

    pub(crate) fn apply_operator_bracket_motion(&mut self, operator: char, changed: &mut bool) {
        let start_line = self.view().cursor.line;
        let start_col = self.view().cursor.col;
        let start_pos = self.buffer().line_to_char(start_line) + start_col;

        if start_pos >= self.buffer().len_chars() {
            return;
        }

        let mut bracket_pos = start_pos;
        let mut current_char = self.buffer().content.char(bracket_pos);

        // Like plain `%` (see `search_forward_for_bracket`): if the cursor isn't
        // on a bracket, scan forward on the current line for the first one
        // before giving up.  The operated range still starts at the ORIGINAL
        // cursor position (`start_pos`), not at the found bracket — `%` is an
        // inclusive motion, so `d%` deletes from wherever the cursor was
        // through the matched bracket.
        if !matches!(current_char, '(' | ')' | '{' | '}' | '[' | ']') {
            let line_start = self.buffer().line_to_char(start_line);
            let line_len = self.buffer().line_len_chars(start_line);
            let total_chars = self.buffer().len_chars();
            let mut found = None;
            for i in start_col..line_len {
                let pos = line_start + i;
                if pos >= total_chars {
                    break;
                }
                let ch = self.buffer().content.char(pos);
                if ch == '\n' {
                    break;
                }
                if matches!(ch, '(' | ')' | '{' | '}' | '[' | ']') {
                    found = Some(pos);
                    break;
                }
            }
            match found {
                Some(pos) => {
                    bracket_pos = pos;
                    current_char = self.buffer().content.char(pos);
                }
                None => return,
            }
        }

        // Find matching bracket and determine search parameters
        let (is_opening, open_char, close_char) = match current_char {
            '(' => (true, '(', ')'),
            ')' => (false, '(', ')'),
            '{' => (true, '{', '}'),
            '}' => (false, '{', '}'),
            '[' => (true, '[', ']'),
            ']' => (false, '[', ']'),
            _ => unreachable!("current_char is guaranteed to be a bracket above"),
        };

        // Find the matching bracket position
        if let Some(match_pos) =
            self.find_matching_bracket(bracket_pos, open_char, close_char, is_opening)
        {
            // Determine range to delete (inclusive of both brackets)
            let (delete_start, delete_end) = if is_opening {
                (start_pos, match_pos + 1)
            } else {
                (match_pos, start_pos + 1)
            };

            // Save text to register
            let text: String = self
                .buffer()
                .content
                .slice(delete_start..delete_end)
                .chars()
                .collect();
            let reg = self.active_register();
            if operator == 'y' {
                self.set_yank_register(reg, text, false);
            } else {
                // `%` always goes to "1 even though the matched region is often less than a line.
                self.set_delete_register_special_motion(reg, text, false);
            }
            self.clear_selected_register();

            if operator == 'y' {
                // Yank only — move cursor to start of range, no deletion
                let start_line = self.buffer().content.char_to_line(delete_start);
                let start_line_char = self.buffer().line_to_char(start_line);
                let end_line = self
                    .buffer()
                    .content
                    .char_to_line((delete_end).saturating_sub(1));
                let end_line_char = self.buffer().line_to_char(end_line);
                self.view_mut().cursor.line = start_line;
                self.view_mut().cursor.col = delete_start - start_line_char;
                self.record_yank_highlight(
                    Cursor {
                        line: start_line,
                        col: delete_start - start_line_char,
                    },
                    Cursor {
                        line: end_line,
                        col: (delete_end - 1) - end_line_char,
                    },
                    false,
                );
            } else {
                // Delete or change
                self.start_undo_group();
                self.delete_with_undo(delete_start, delete_end);

                // Move cursor to start of deletion
                let new_line = self.buffer().content.char_to_line(delete_start);
                let line_start = self.buffer().line_to_char(new_line);
                self.view_mut().cursor.line = new_line;
                self.view_mut().cursor.col = delete_start - line_start;

                self.clamp_cursor_col();
                *changed = true;

                if operator == 'c' {
                    self.mode = Mode::Insert;
                    self.count = None;
                    // Don't finish_undo_group - let insert mode do it
                } else {
                    self.finish_undo_group();
                }
            }
        }
    }

    /// Does the currently pressed key match a configured key-binding string?
    ///
    /// Handles both forms used by mode-derived key settings (see
    /// `CompletionKeys::accept`): bracketed Vim-style bindings like `<C-y>`
    /// (parsed via [`crate::core::settings::parse_key_binding_named`]) and
    /// bare named keys like `Tab` (matched literally, no modifier).
    pub(crate) fn key_matches_binding(binding: &str, ctrl: bool, key_name: &str) -> bool {
        if let Some((b_ctrl, _b_shift, _b_alt, b_key)) =
            crate::core::settings::parse_key_binding_named(binding)
        {
            ctrl == b_ctrl && key_name.eq_ignore_ascii_case(&b_key)
        } else {
            !ctrl && key_name == binding
        }
    }

    /// Vim abandons a count-prefixed insert (`3ix`) as soon as the cursor is
    /// moved with an arrow/Home/End key during that insert: `3ix<Left>y<Esc>`
    /// yields `yxa`, not `yxyxyxa` (`:h i_<Left>` — "the count is not used
    /// after a cursor key"). Called from every insert-mode cursor movement,
    /// *after* the cursor has actually moved (see `split_insert_undo_group`,
    /// called alongside it, which needs the post-move position).
    fn cancel_insert_repeat_count(&mut self) {
        self.insert_repeat_count = 0;
    }

    /// Splits the undo group: moving the cursor with an arrow key during Insert mode starts a
    /// new change, so `u` after `ifoo<Left>bar<Esc>` undoes only "bar", not the whole insert.
    /// Must run *after* the cursor has moved, so the new group's saved cursor is the position
    /// the next edit will actually start from. `finish_undo_group`/`start_undo_group` are no-ops
    /// on an empty group, so this is free when nothing was typed yet.
    ///
    /// Also re-anchors the `'backspace'` `"start"` / Ctrl-U boundary (`insert_enter_line`/
    /// `insert_enter_col`) to the cursor's post-move position. This mirrors real Vim's
    /// `stop_arrow()` (`edit.c`), which resets `Insstart` on exactly these cursor-movement keys
    /// — confirmed against real Neovim 0.12.5: `:set backspace=indent,eol` (no `start`), enter
    /// Insert, type multi-line text, arrow onto a pre-existing line and BackSpace is refused
    /// outright even though that line is nowhere near the line Insert was originally entered on.
    /// Without this, `line != insert_enter_line` alone would wrongly treat *any* non-entry line
    /// — including one the user merely arrow-navigated to — as "typed this session".
    fn split_insert_undo_group(&mut self) {
        self.finish_undo_group();
        self.start_undo_group();
        self.insert_enter_line = self.view().cursor.line;
        self.insert_enter_col = self.view().cursor.col;
    }

    /// `:h 'autoindent'`: "If you do not type anything on the new line
    /// except <BS> or CTRL-D and then type <Esc>, CTRL-O or <CR>, the
    /// indent is deleted again." Only fires on the specific line
    /// `insert_indent_only_line` points at (set when `<CR>` last created an
    /// indent-only line and nothing but `<BS>`/`<C-d>` has touched it since —
    /// a plain "is this line blank" check would also strip a line the user
    /// deliberately emptied with `<C-u>`, which Vim does not do.
    /// Moves the cursor to column 0 when it strips.
    fn strip_blank_current_line_indent(&mut self, changed: &mut bool) {
        let line = self.view().cursor.line;
        if self.insert_indent_only_line.take() != Some(line) {
            return;
        }
        if !self.settings.auto_indent {
            return;
        }
        let line_start = self.buffer().line_to_char(line);
        let line_len = self.buffer().line_len_chars(line);
        let content_len =
            if line_len > 0 && self.buffer().content.char(line_start + line_len - 1) == '\n' {
                line_len - 1
            } else {
                line_len
            };
        if content_len == 0 {
            return;
        }
        let all_blank = (0..content_len)
            .all(|i| matches!(self.buffer().content.char(line_start + i), ' ' | '\t'));
        if all_blank {
            self.delete_with_undo(line_start, line_start + content_len);
            self.view_mut().cursor.col = 0;
            *changed = true;
        }
    }

    /// Expand any literal tabs in text about to be bulk-inserted (`<C-r>`
    /// register insertion), the same way a real `<Tab>` keypress would be
    /// expanded — `:h i_CTRL-R` inserts the register "as if typed", and that
    /// includes 'expandtab'. `start_col` is the column the first
    /// character lands at; each embedded `\n` resets the column to 0 for the
    /// next line.
    fn expand_tabs_for_insert(&self, content: &str, start_col: usize) -> String {
        if !self.settings.expand_tab || !content.contains('\t') {
            return content.to_string();
        }
        let ts = (self.settings.tabstop as usize).max(1);
        let mut out = String::with_capacity(content.len());
        let mut col = start_col;
        for ch in content.chars() {
            match ch {
                '\t' => {
                    let target = (col / ts + 1) * ts;
                    out.push_str(&" ".repeat(target - col));
                    col = target;
                }
                '\n' => {
                    out.push('\n');
                    col = 0;
                }
                c => {
                    out.push(c);
                    col += 1;
                }
            }
        }
        out
    }

    /// Insert register/expression content at the cursor "as if typed"
    /// (`:h i_CTRL-R`) — shared by plain `<C-r>{reg}` and the result of
    /// `<C-r>=expr<CR>`. Expands embedded tabs per 'expandtab' and
    /// advances the cursor line-by-line for a linewise (or otherwise
    /// multi-line) register instead of just adding the raw character count.
    fn insert_register_content_at_cursor(&mut self, content: &str) {
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let content = self.expand_tabs_for_insert(content, col);
        let char_idx = self.buffer().line_to_char(line) + col;
        self.insert_with_undo(char_idx, &content);
        let lines: Vec<&str> = content.split('\n').collect();
        if lines.len() > 1 {
            self.view_mut().cursor.line = line + lines.len() - 1;
            self.view_mut().cursor.col = lines.last().map_or(0, |l| l.chars().count());
        } else {
            self.view_mut().cursor.col = col + content.chars().count();
        }
    }

    /// Insert the character named by a `<C-v>{digits}` numeric sequence
    /// (`:h i_CTRL-V_digit`) at the cursor.
    fn insert_ctrl_v_char_value(&mut self, value: u32, changed: &mut bool) {
        let ch = char::from_u32(value).unwrap_or('\u{FFFD}');
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let char_idx = self.buffer().line_to_char(line) + col;
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.insert_with_undo(char_idx, s);
        self.insert_text_buffer.push(ch);
        self.view_mut().cursor.col += 1;
        *changed = true;
    }

    pub(crate) fn handle_insert_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        changed: &mut bool,
    ) {
        // `'showmatch'`: the flash from a previous key (if any) ends
        // as soon as another key arrives — matching real Vim, where the
        // momentary jump to the matching bracket lasts only until the next
        // key or `'matchtime'` elapses (`'matchtime'` itself is out of
        // scope; "ends on next key" is this fn's stand-in). Set again below
        // if *this* key is a closing bracket with a match.
        self.showmatch_flash = None;

        // ── Terminal ctrl-key aliases ─────────────────────────────────────────
        // In a real terminal, crossterm delivers `<C-h>` as ctrl+'h' (byte
        // 0x08), `<C-j>`/`<C-m>` as ctrl+'j'/'m' (bytes 0x0A/0x0D), and
        // `<C-c>`/`<C-[>` as ctrl+'c'/'bracketleft' — none of those are the
        // named keys (`BackSpace`/`Return`/`Escape`) the rest of this
        // function matches on, so without this they fell through to the
        // catch-all character-insert arm and typed the literal letter
        // instead of doing what Vim does with them. Remap to the canonical
        // name up front so every downstream check (undo grouping, autopair
        // backspace, autoindent CR, …) runs the real BackSpace/Return/Escape
        // path rather than a reimplementation of it.
        //
        // Both "bracketleft" (the crossterm/X11 keysym-style name) and "["
        // (the literal-character name `src/core/engine/vscode.rs` already
        // treats as its synonym elsewhere in this codebase) are accepted:
        // the nvim-conformance harness's own `press_ctrl('[')` sends the
        // literal "[" name, so matching only "bracketleft" would leave
        // `<C-[>` permanently unreachable through that harness.
        let (key_name, ctrl) = if ctrl {
            match key_name {
                "h" => ("BackSpace", false),
                "j" | "m" => ("Return", false),
                "c" | "bracketleft" | "[" => ("Escape", false),
                other => (other, true),
            }
        } else {
            (key_name, ctrl)
        };

        // Vim's `lastc` (`edit()` in edit.c): remember the character of the
        // key *before* this one so `<C-d>` can recognise the `0`/`^` signal
        // prefix (`:h i_0_CTRL-D`). Only a plain typed character counts — a
        // ctrl combo or a named key (`<BS>`, `<Left>`, …) sets it to `None`,
        // which is what makes `0<C-d><C-d>` dedent normally the second time.
        let prev_insert_key_char = self.insert_last_key_char;
        self.insert_last_key_char = if ctrl { None } else { unicode };

        // `:h 'autoindent'` exempts only <BS> and <C-d> from breaking a
        // freshly-created indent-only line's "untouched" status; every other
        // key (including a plain <C-u>, which has its own distinct
        // first-non-blank behavior above) clears it. <CR>/<Esc> consult and
        // clear the flag themselves via `strip_blank_current_line_indent`.
        if key_name != "BackSpace"
            && key_name != "Return"
            && key_name != "Escape"
            && !(ctrl && key_name == "d")
        {
            self.insert_indent_only_line = None;
        }
        // A run of <Down>/<Up> remembers its want-column; any other
        // key ends the run.
        if key_name != "Down" && key_name != "Up" {
            self.insert_vertical_want_col = None;
        }

        // ── Ctrl-X: completion submode dispatch (`:h i_CTRL-X`, #1160) ───────
        // Checked before Ctrl-K digraph entry below so `<C-x><C-k>`
        // (dictionary completion) isn't swallowed by the digraph-entry
        // trigger, which also fires on a bare `<C-k>`.
        if ctrl && key_name == "x" && !self.insert_ctrl_x_pending {
            self.insert_ctrl_x_pending = true;
            return;
        }
        if self.insert_ctrl_x_pending {
            self.insert_ctrl_x_pending = false;
            if ctrl {
                match key_name {
                    "n" => self.ctrl_x_keyword_completion(true, changed),
                    "p" => self.ctrl_x_keyword_completion(false, changed),
                    "l" => self.ctrl_x_line_completion(changed),
                    "f" => self.ctrl_x_filename_completion(changed),
                    "k" => self.ctrl_x_dictionary_completion(changed),
                    "s" => self.ctrl_x_spell_completion(changed),
                    "o" => {
                        // Omni completion: no separate omni source exists in
                        // vimcode, so this delegates to the same manual
                        // completion trigger Ctrl-Space uses (buffer words +
                        // async LSP candidates), matching `i_CTRL-X_CTRL-O`'s
                        // usual real-world behavior (LSP-backed omnifunc).
                        self.trigger_completion(true);
                    }
                    "t" => {
                        // Thesaurus: no `'thesaurus'` file is bundled or
                        // configurable yet.
                        self.message = "E756: No thesaurus file".to_string();
                    }
                    "bracketright" | "]" => {
                        // Tags: no ctags/tag-jump subsystem exists yet.
                        self.message = "E433: No tags file".to_string();
                    }
                    "i" => {
                        // Included files: no include-path resolution exists yet.
                        self.message = "E387: No included files".to_string();
                    }
                    "v" => {
                        // Command-line completion: not supported.
                        self.message = "Command-line completion not supported".to_string();
                    }
                    "e" => {
                        // `:h i_CTRL-X_CTRL-E`: "like using CTRL-E in Normal
                        // mode" — scroll the window down one line (fold-aware)
                        // without changing the selected completion match.
                        let count = self.take_count();
                        self.scroll_viewport_with_cursor(1, count);
                    }
                    "y" => {
                        // `:h i_CTRL-X_CTRL-Y`: mirrors Normal-mode Ctrl-Y —
                        // scroll the window up one line.
                        let count = self.take_count();
                        self.scroll_viewport_with_cursor(-1, count);
                    }
                    _ => {}
                }
            }
            return;
        }

        // Ctrl-K: digraph entry (`:h i_CTRL-K`). Checked after the Ctrl-X block above so
        // `<C-x><C-k>` reaches dictionary completion rather than digraph entry. Otherwise takes
        // priority over everything else so the two characters typed after `<C-k>` (often themselves
        // punctuation like `:`, `'`, `>`) aren't intercepted by an unrelated binding below.
        if ctrl && key_name == "k" && self.insert_ctrl_k_pending.is_none() {
            self.insert_ctrl_k_pending = Some(None);
            return;
        }
        if let Some(state) = self.insert_ctrl_k_pending {
            match state {
                None => {
                    // Waiting for the first of the two digraph characters.
                    self.insert_ctrl_k_pending = unicode.map(Some);
                }
                Some(c1) => {
                    self.insert_ctrl_k_pending = None;
                    if let Some(c2) = unicode {
                        self.insert_digraph(c1, c2, changed);
                    }
                }
            }
            return;
        }

        // ── Configured completion trigger (e.g. Ctrl-Space) ──────────────────
        {
            let trigger = self.settings.completion_keys.trigger.clone();
            if let Some((t_ctrl, _t_shift, _t_alt, t_ch)) =
                crate::core::settings::parse_key_binding(&trigger)
            {
                let key_char = key_name.chars().next().unwrap_or('\0');
                if ctrl == t_ctrl && (key_char == t_ch || (key_name == "space" && t_ch == ' ')) {
                    self.trigger_completion(true);
                    return;
                }
            } else if ctrl && key_name == "space" {
                // Fallback for default <C-Space> trigger
                self.trigger_completion(true);
                return;
            }
        }

        // ── Ctrl-N / Ctrl-P: word completion ─────────────────────────────────
        if ctrl && (key_name == "n" || key_name == "p") {
            let next = key_name == "n";
            if self.completion_display_only && self.completion_idx.is_some() {
                // Auto-popup is active: just cycle the index (don't insert)
                let len = self.completion_candidates.len();
                let cur = self.completion_idx.unwrap();
                let new_idx = if next {
                    (cur + 1) % len
                } else {
                    (cur + len - 1) % len
                };
                self.completion_idx = Some(new_idx);
                return;
            }
            if self.completion_idx.is_none() {
                let (prefix, start_col) = self.completion_prefix_at_cursor();
                let candidates = self.word_completions_for_prefix(&prefix);
                if candidates.is_empty() {
                    self.message = "No completions".to_string();
                    return;
                }
                self.completion_start_col = start_col;
                self.completion_candidates = candidates
                    .into_iter()
                    .map(CompletionCandidate::plain)
                    .collect();
                let idx = if next {
                    0
                } else {
                    self.completion_candidates.len() - 1
                };
                self.completion_idx = Some(idx);
                self.apply_completion_candidate(idx);
            } else {
                let len = self.completion_candidates.len();
                let cur = self.completion_idx.unwrap();
                let new_idx = if next {
                    (cur + 1) % len
                } else {
                    (cur + len - 1) % len
                };
                self.completion_idx = Some(new_idx);
                self.apply_completion_candidate(new_idx);
            }
            *changed = true;
            return;
        }

        // ── AI ghost text: accept with Tab; clear on any other key ───────────
        if self.ai_ghost_text.is_some() {
            if !ctrl && key_name == "Tab" {
                self.ai_accept_ghost();
                *changed = true;
                return;
            }
            // If the typed character matches the start of the ghost text,
            // consume it rather than clearing — avoids doubled characters
            // when the AI includes a character the user just typed (e.g.
            // typing `"` when ghost starts with `"PlayerObject":`).
            if let Some(ch) = unicode {
                if !ctrl {
                    let ghost_starts_with_ch =
                        self.ai_ghost_text.as_deref().and_then(|g| g.chars().next()) == Some(ch);
                    if ghost_starts_with_ch {
                        // Advance all alternatives past this character.
                        for alt in &mut self.ai_ghost_alternatives {
                            if alt.starts_with(ch) {
                                *alt = alt[ch.len_utf8()..].to_string();
                            } else {
                                alt.clear();
                            }
                        }
                        self.ai_ghost_text = self
                            .ai_ghost_alternatives
                            .get(self.ai_ghost_alt_idx)
                            .cloned();
                        if self.ai_ghost_text.as_deref() == Some("") {
                            self.ai_ghost_clear();
                        }
                        // Fall through — let the character be inserted normally.
                    } else {
                        self.ai_ghost_clear();
                    }
                } else {
                    self.ai_ghost_clear();
                }
            } else {
                // Non-printable key (arrow, backspace, etc.) — clear ghost.
                self.ai_ghost_clear();
            }
        }

        // ── Configured accept key: accept display-only popup OR fall through ──
        // The accept key is mode-derived (`completion_keys.accept(editor_mode)`
        // — see the field doc comment): Vim mode defaults to `<C-y>` so `<Tab>`
        // is left alone for indentation, matching Vim's own ins-completion-menu
        // where `i_CTRL-Y` accepts when the menu is visible and otherwise falls
        // through to its unrelated "insert char from line above" binding
        // (handled further down). Vscode mode defaults to `Tab`.
        if self.completion_display_only {
            if let Some(idx) = self.completion_idx {
                let accept_key = self
                    .settings
                    .completion_keys
                    .accept(self.settings.editor_mode);
                if Self::key_matches_binding(&accept_key, ctrl, key_name) {
                    self.apply_completion_candidate(idx);
                    self.dismiss_completion();
                    *changed = true;
                    return;
                }
            }
        }
        // No display-only popup, or key doesn't match the accept binding —
        // fall through to regular key handling (e.g. Tab indentation, or the
        // Ctrl+Y "insert char from line above" binding further down).

        // ── Down/Up: navigate completion popup if active ──────────────────────
        if !ctrl
            && (key_name == "Down" || key_name == "Up")
            && self.completion_display_only
            && self.completion_idx.is_some()
        {
            let next = key_name == "Down";
            let len = self.completion_candidates.len();
            let cur = self.completion_idx.unwrap();
            let new_idx = if next {
                (cur + 1) % len
            } else {
                (cur + len - 1) % len
            };
            self.completion_idx = Some(new_idx);
            return;
        }

        // Clear completion state on non-completion keys. Word characters
        // pass through — `trigger_completion` will either narrow (prefix
        // extension) or clear (new word) after the char is inserted. Any
        // non-word key (space, punctuation, navigation) means the user
        // has left the current word, so the popup should dismiss.
        let extends_word = unicode.is_some_and(|c| self.is_word_char(c)) && !ctrl;
        if self.completion_idx.is_some() && !extends_word {
            self.dismiss_completion();
        }

        // Ctrl+R: insert register content at cursor
        if ctrl && key_name == "r" {
            self.insert_ctrl_r_pending = true;
            return;
        }
        // When Ctrl+R pending, next char selects the register to insert. `=` doesn't paste
        // directly — it opens the expression prompt, same as `"=` in Normal mode.
        if self.insert_ctrl_r_pending {
            self.insert_ctrl_r_pending = false;
            if unicode == Some('=') {
                self.expr_register_pending = Some((true, String::new()));
                return;
            }
            if let Some(reg_char) = unicode {
                if let Some((content, _)) = self.get_register_content(reg_char) {
                    self.insert_register_content_at_cursor(&content);
                    *changed = true;
                }
            }
            return;
        }

        // Ctrl+U: delete entered characters back to insert-start column
        // (`:h i_CTRL-U`). If nothing has been typed on this line since
        // insert started (or a previous <C-u> already consumed it all),
        // Vim ignores the insert-start column entirely and deletes back to
        // the first non-blank instead — leaving autoindent alone unless the
        // indent is all there is before the cursor, in which case that goes
        // too.
        if ctrl && key_name == "u" {
            let line = self.view().cursor.line;
            let col = self.view().cursor.col;
            let del_to = if col > self.insert_enter_col {
                self.insert_enter_col
            } else {
                self.first_non_blank_col(line)
            };
            if col > del_to {
                let line_start = self.buffer().line_to_char(line);
                let from = line_start + del_to;
                let to = line_start + col;
                self.delete_with_undo(from, to);
                self.view_mut().cursor.col = del_to;
                *changed = true;
            }
            return;
        }

        // Ctrl+O: execute one normal-mode command then return to insert (`:h i_CTRL-O`). "If the
        // cursor was beyond the end of the line, it will be put on the last character" — clamp now,
        // before the one command runs, exactly like leaving insert mode via <Esc> does.
        if ctrl && key_name == "o" {
            self.finish_undo_group();
            self.mode = Mode::Normal;
            self.clamp_cursor_col();
            self.insert_ctrl_o_active = true;
            return;
        }

        // Ctrl+V: insert next character literally, or — when it's a digit, or one of o/O (octal),
        // x/X (hex), u (hex4), U (hex8) — accumulate the decimal/octal/hex/unicode value of a
        // character to insert instead (`:h i_CTRL-V_digit`).
        if ctrl && key_name == "v" {
            self.insert_ctrl_v_pending = true;
            return;
        }
        if let Some((base, max_digits, mut count, mut value)) = self.insert_ctrl_v_numeric {
            let digit = unicode.and_then(|ch| ch.to_digit(base));
            if let Some(d) = digit {
                value = value * base + d;
                count += 1;
                if count >= max_digits {
                    self.insert_ctrl_v_numeric = None;
                    self.insert_ctrl_v_char_value(value, changed);
                } else {
                    self.insert_ctrl_v_numeric = Some((base, max_digits, count, value));
                }
                return;
            }
            // A char that doesn't fit the mode ends the sequence early: use
            // whatever value was accumulated, then let this key fall
            // through and get handled normally below.
            self.insert_ctrl_v_numeric = None;
            if count > 0 {
                self.insert_ctrl_v_char_value(value, changed);
            }
        }
        if self.insert_ctrl_v_pending {
            self.insert_ctrl_v_pending = false;
            if let Some(ch) = unicode {
                let mode = match ch {
                    '0'..='9' => Some((10u32, 3u32)),
                    'o' | 'O' => Some((8, 3)),
                    'x' | 'X' => Some((16, 2)),
                    'u' => Some((16, 4)),
                    'U' => Some((16, 8)),
                    _ => None,
                };
                if let Some((base, max_digits)) = mode {
                    // A leading digit is itself the first digit of the
                    // value; o/O/x/X/u/U are mode prefixes, not digits.
                    let (count, value) = match ch.to_digit(10) {
                        Some(d) => (1, d),
                        None => (0, 0),
                    };
                    self.insert_ctrl_v_numeric = Some((base, max_digits, count, value));
                    return;
                }
            }
            // Insert the raw character regardless of what it is
            let literal = if let Some(ch) = unicode {
                Some(ch.to_string())
            } else if key_name == "Tab" {
                Some("\t".to_string())
            } else if key_name == "Return" {
                Some("\n".to_string())
            } else {
                None
            };
            if let Some(s) = literal {
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let char_idx = self.buffer().line_to_char(line) + col;
                self.insert_with_undo(char_idx, &s);
                self.insert_text_buffer.push_str(&s);
                if s == "\n" {
                    self.view_mut().cursor.line += 1;
                    self.view_mut().cursor.col = 0;
                } else {
                    self.view_mut().cursor.col += 1;
                }
                *changed = true;
            }
            return;
        }

        // Ctrl+W: delete word backward from cursor (`:h i_CTRL-W`). Respects
        // Vim's three word classes (blank / keyword / punctuation) so
        // "foo.bar" only loses "bar", not the whole run of non-blank chars
        // — and at column 1, joins with the previous line exactly
        // like BackSpace does, then keeps the joined cursor position.
        if ctrl && key_name == "w" {
            let line = self.view().cursor.line;
            let col = self.view().cursor.col;
            if col > 0 {
                let line_start = self.buffer().line_to_char(line);
                let char_idx = line_start + col;
                let line_text: String = self
                    .buffer()
                    .content
                    .slice(line_start..char_idx)
                    .chars()
                    .collect();
                let chars: Vec<char> = line_text.chars().collect();
                let mut i = chars.len();
                // Skip trailing blanks.
                while i > 0 && (chars[i - 1] == ' ' || chars[i - 1] == '\t') {
                    i -= 1;
                }
                // Skip one run of same-class (keyword vs. punctuation) chars.
                if i > 0 {
                    let is_word = self.is_word_char(chars[i - 1]);
                    while i > 0
                        && chars[i - 1] != ' '
                        && chars[i - 1] != '\t'
                        && self.is_word_char(chars[i - 1]) == is_word
                    {
                        i -= 1;
                    }
                }
                let delete_start = line_start + i;
                let delete_end = char_idx;
                if delete_start < delete_end {
                    self.delete_with_undo(delete_start, delete_end);
                    self.view_mut().cursor.col = i;
                    *changed = true;
                }
            } else if line > 0 && self.settings.backspace_allows("eol") {
                // At column 1: join with the previous line, same as BackSpace
                // — including the `'backspace'` `"eol"` gate.
                let prev_line_len = self.buffer().line_len_chars(line - 1);
                let new_col = prev_line_len.saturating_sub(1);
                let char_idx = self.buffer().line_to_char(line);
                self.delete_with_undo(char_idx - 1, char_idx);
                self.view_mut().cursor.line -= 1;
                self.view_mut().cursor.col = new_col;
                *changed = true;
            }
            return;
        }

        // Ctrl+T: indent current line by shiftwidth
        if ctrl && key_name == "t" {
            let line = self.view().cursor.line;
            let line_start = self.buffer().line_to_char(line);
            let sw = self.effective_shift_width();
            let indent = if self.settings.expand_tab {
                " ".repeat(sw)
            } else {
                "\t".to_string()
            };
            self.insert_with_undo(line_start, &indent);
            self.view_mut().cursor.col += indent.len();
            *changed = true;
            return;
        }

        // Ctrl+@ (Ctrl+2 / Ctrl+Space): insert prev text and stop insert
        if ctrl && (key_name == "2" || key_name == "space" || key_name == "at") {
            if !self.last_inserted_text.is_empty() {
                let text = self.last_inserted_text.clone();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let char_idx = self.buffer().line_to_char(line) + col;
                self.insert_with_undo(char_idx, &text);
                self.insert_text_buffer.push_str(&text);
                let lines: Vec<&str> = text.split('\n').collect();
                if lines.len() > 1 {
                    self.view_mut().cursor.line = line + lines.len() - 1;
                    self.view_mut().cursor.col = lines.last().map_or(0, |l| l.len());
                } else {
                    self.view_mut().cursor.col = col + text.chars().count();
                }
                *changed = true;
            }
            // Exit insert mode (stop insert)
            self.finish_undo_group();
            if !self.insert_text_buffer.is_empty() {
                self.last_inserted_text = self.insert_text_buffer.clone();
            }
            self.mode = Mode::Normal;
            self.clamp_cursor_col();
            self.view_mut().extra_cursors.clear();
            return;
        }

        // Ctrl+A: re-insert last inserted text
        if ctrl && key_name == "a" {
            if !self.last_inserted_text.is_empty() {
                let text = self.last_inserted_text.clone();
                let line = self.view().cursor.line;
                let col = self.view().cursor.col;
                let char_idx = self.buffer().line_to_char(line) + col;
                let char_count = text.chars().count();
                self.insert_with_undo(char_idx, &text);
                self.insert_text_buffer.push_str(&text);
                // Position cursor after the inserted text
                // Handle multi-line: find the last line of the insertion
                let lines: Vec<&str> = text.split('\n').collect();
                if lines.len() > 1 {
                    self.view_mut().cursor.line = line + lines.len() - 1;
                    self.view_mut().cursor.col = lines.last().map_or(0, |l| l.len());
                } else {
                    self.view_mut().cursor.col = col + char_count;
                }
                *changed = true;
            }
            return;
        }

        // Ctrl+G then subcommand: u = break undo, j/k = move line in insert mode
        if ctrl && key_name == "g" {
            self.insert_ctrl_g_pending = true;
            return;
        }
        if self.insert_ctrl_g_pending {
            self.insert_ctrl_g_pending = false;
            if let Some(ch) = unicode {
                match ch {
                    'u' => {
                        // CTRL-G u: break undo sequence (start new undo group)
                        self.finish_undo_group();
                        self.start_undo_group();
                    }
                    'j' | 'J' => {
                        // CTRL-G j: move cursor down one line in insert mode
                        let line = self.view().cursor.line;
                        if line + 1 < self.buffer().len_lines() {
                            self.view_mut().cursor.line = line + 1;
                            self.clamp_cursor_col();
                        }
                    }
                    'k' | 'K' => {
                        // CTRL-G k: move cursor up one line in insert mode
                        let line = self.view().cursor.line;
                        if line > 0 {
                            self.view_mut().cursor.line = line - 1;
                            self.clamp_cursor_col();
                        }
                    }
                    _ => {}
                }
            }
            return;
        }

        // Ctrl+E: insert character from line below cursor
        if ctrl && key_name == "e" {
            let line = self.view().cursor.line;
            let col = self.view().cursor.col;
            if line + 1 < self.buffer().len_lines() {
                let below_line = line + 1;
                let below_len = self.buffer().line_len_chars(below_line);
                let below_start = self.buffer().line_to_char(below_line);
                if col < below_len {
                    let ch = self.buffer().content.char(below_start + col);
                    if ch != '\n' {
                        let char_idx = self.buffer().line_to_char(line) + col;
                        let s = ch.to_string();
                        self.insert_with_undo(char_idx, &s);
                        self.insert_text_buffer.push_str(&s);
                        self.view_mut().cursor.col += 1;
                        *changed = true;
                    }
                }
            }
            return;
        }

        // Ctrl+Y: insert character from line above cursor
        if ctrl && key_name == "y" {
            let line = self.view().cursor.line;
            let col = self.view().cursor.col;
            if line > 0 {
                let above_line = line - 1;
                let above_len = self.buffer().line_len_chars(above_line);
                let above_start = self.buffer().line_to_char(above_line);
                if col < above_len {
                    let ch = self.buffer().content.char(above_start + col);
                    if ch != '\n' {
                        let char_idx = self.buffer().line_to_char(line) + col;
                        let s = ch.to_string();
                        self.insert_with_undo(char_idx, &s);
                        self.insert_text_buffer.push_str(&s);
                        self.view_mut().cursor.col += 1;
                        *changed = true;
                    }
                }
            }
            return;
        }

        // Ctrl+D: dedent current line by shiftwidth
        if ctrl && key_name == "d" {
            let line = self.view().cursor.line;
            let col = self.view().cursor.col;
            let line_start = self.buffer().line_to_char(line);
            // `:h i_0_CTRL-D` / `:h i_^_CTRL-D`: when the key typed immediately
            // before this `<C-d>` was a literal `0` or `^`, that character is
            // itself deleted and ALL indent on the line is removed (not just
            // one shiftwidth) — #804.
            //
            // The trigger is Vim's `lastc` — *the previous keystroke* — not the
            // buffer text before the cursor (`ins_shift()` in edit.c). The two
            // differ in both directions and the nvim oracle pins both:
            //   * `A0<C-d>` on `"    afoo"` DOES strip everything → `"afoo"`,
            //     even though non-blank text precedes the typed '0';
            //   * `A<C-d>` on `"    a0"` does NOT, even though a literal '0'
            //     sits right before the cursor, because no '0' was typed.
            let typed_signal_prefix =
                col > 0 && matches!(prev_insert_key_char, Some('0') | Some('^'));
            if typed_signal_prefix {
                let signal_idx = line_start + col - 1;
                self.delete_with_undo(signal_idx, signal_idx + 1);
                let line_start = self.buffer().line_to_char(line);
                let line_text: String = self.buffer().content.line(line).chars().collect();
                let indent_len = line_text
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .count();
                if indent_len > 0 {
                    self.delete_with_undo(line_start, line_start + indent_len);
                }
                self.view_mut().cursor.col = (col - 1).saturating_sub(indent_len);
                *changed = true;
                return;
            }
            let sw = self.effective_shift_width();
            // Count leading spaces
            let line_text: String = self.buffer().content.line(line).chars().take(sw).collect();
            let spaces = line_text.chars().take_while(|c| *c == ' ').count();
            let to_remove = spaces.min(sw);
            if to_remove > 0 {
                self.delete_with_undo(line_start, line_start + to_remove);
                self.view_mut().cursor.col = self.view().cursor.col.saturating_sub(to_remove);
                *changed = true;
            }
            return;
        }

        match key_name {
            "Escape" => {
                // Vim abbreviation expansion: <Esc> is one of the
                // trigger events, and must run before the autoindent-strip
                // below — it operates on the same "text before cursor" that
                // an abbreviation match consumes.
                if self.try_expand_insert_abbrev(0) {
                    *changed = true;
                }
                // `:h 'autoindent'` — leaving a line that's still nothing but
                // the auto-inserted indent removes that indent.
                self.strip_blank_current_line_indent(changed);
                // Apply visual block insert/append to the remaining lines.
                //
                // This runs BEFORE `finish_undo_group()` on purpose: with its
                // own start/finish pair the replicated rows became a *second*
                // undo step, so `<C-v>jjAx<Esc>u` undid only rows 2..n and
                // left row 1 changed (#807, `vb:jjAx then u`).
                let mut block_park = None;
                if let Some((start_line, end_line, col, is_append, virtual_end, park_col)) =
                    self.visual_block_insert_info.take()
                {
                    // A count on block `I`/`A` repeats the typed text on every
                    // row (`<C-v>j2Ix` → `xx`), so replicate the repeated form.
                    let reps = self.insert_repeat_count.max(1);
                    let text = self.insert_text_buffer.repeat(reps);
                    // `:h v_b_I`: a block insert whose text contains a line
                    // break is not replicated at all.
                    if !text.is_empty() && !text.contains('\n') {
                        for line in start_line..=end_line {
                            // The first line was already typed into.
                            if line == start_line {
                                continue;
                            }
                            if line >= self.buffer().len_lines() {
                                break;
                            }
                            let line_len_no_nl = self.line_text_len(line);
                            // In virtual-end mode (`$<C-v>...A`), the insert column is this
                            // specific line's own end — no padding needed, just append.
                            // Otherwise use the captured column and pad if the line is shorter.
                            let target_col = if virtual_end { line_len_no_nl } else { col };
                            // `I` skips a row too short to reach the block's
                            // column; only `A` pads it out with spaces
                            // (`:h v_b_I` vs `:h v_b_A`).
                            if !is_append && target_col > line_len_no_nl {
                                continue;
                            }
                            let insert_col = target_col.min(line_len_no_nl);
                            let pad = target_col.saturating_sub(line_len_no_nl);
                            let char_idx = self.buffer().line_to_char(line) + insert_col;
                            if pad > 0 {
                                let spaces = " ".repeat(pad);
                                self.insert_with_undo(char_idx, &spaces);
                            }
                            self.insert_with_undo(
                                self.buffer().line_to_char(line) + target_col,
                                &text,
                            );
                        }
                        // Vim leaves the cursor on the block's LEFT column,
                        // which for `A` is not the column it inserted at.
                        block_park = park_col.map(|c| (start_line, c));
                    }
                }
                self.finish_undo_group();
                // Record inserted text for the "." register and Ctrl-A/Ctrl-@
                // (`.` dot-repeat itself is handled generically by the
                // keystroke recorder wrapping `handle_key` — see
                // `record_dot_keystroke`/`finalize_dot_recording`).
                if !self.insert_text_buffer.is_empty() {
                    self.last_inserted_text = self.insert_text_buffer.clone();
                }
                // Repeat o/O insert for count > 1: duplicate typed text on new lines
                if self.insert_open_count > 1 && !self.insert_text_buffer.is_empty() {
                    let text = self.insert_text_buffer.clone();
                    let repeat = self.insert_open_count - 1;
                    self.start_undo_group();
                    for _ in 0..repeat {
                        let line = self.view().cursor.line;
                        let line_start = self.buffer().line_to_char(line);
                        let line_len = self.buffer().line_len_chars(line);
                        // Insert before the trailing newline
                        let insert_pos = line_start + line_len;
                        let has_nl =
                            line_len > 0 && self.buffer().content.char(insert_pos - 1) == '\n';
                        let insert_pos = if has_nl { insert_pos - 1 } else { insert_pos };
                        // Repeat the *indented* line, not just the typed
                        // text — `2ox<Esc>` on an indented line repeats
                        // "  x", not "x".
                        let new_line = format!("\n{}{}", self.insert_open_indent, text);
                        self.insert_with_undo(insert_pos, &new_line);
                        self.view_mut().cursor.line += 1;
                        self.view_mut().cursor.col =
                            self.insert_open_indent.chars().count() + text.chars().count();
                    }
                    self.finish_undo_group();
                }
                self.insert_open_count = 0;
                self.insert_open_indent.clear();
                // Repeat i/a/I/A insert for count > 1: duplicate typed text in
                // place (Vim behavior for `3ihello<Esc>`).
                if self.insert_repeat_count > 1 && !self.insert_text_buffer.is_empty() {
                    let repeated = self.insert_text_buffer.repeat(self.insert_repeat_count - 1);
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let char_idx = self.buffer().line_to_char(line) + col;
                    self.start_undo_group();
                    self.insert_with_undo(char_idx, &repeated);
                    self.finish_undo_group();
                    let newlines = repeated.matches('\n').count();
                    if newlines > 0 {
                        self.view_mut().cursor.line += newlines;
                        if let Some(last_nl) = repeated.rfind('\n') {
                            self.view_mut().cursor.col = repeated[last_nl + 1..].chars().count();
                        }
                    } else {
                        self.view_mut().cursor.col += repeated.chars().count();
                    }
                }
                self.insert_repeat_count = 0;
                // Track cursor pos for gi (insert at last insert position)
                let cur = self.view().cursor;
                self.last_insert_pos = Some((cur.line, cur.col));
                self.set_mode(Mode::Normal);
                // Vim moves cursor one left when leaving insert mode (unless at col 0)
                if self.view().cursor.col > 0 {
                    self.view_mut().cursor.col -= 1;
                }
                self.clamp_cursor_col();
                // A replicated block insert overrides that: the cursor goes to
                // the block's left column (see `block_park` above).
                if let Some((line, col)) = block_park {
                    self.view_mut().cursor.line = line;
                    self.view_mut().cursor.col = col;
                    self.clamp_cursor_col();
                }
                // `changed` (line ~708) pushes a `:changes`/`g;` entry on
                // every insert-mode keystroke, recorded *before* the
                // cursor-one-left adjustment just above — so it's left
                // pointing one column past where Neovim's own changelist
                // entry lands (confirmed against a live oracle, #1303).
                // Sync the list's tail entry to the now-final cursor
                // position, but only when this session actually inserted
                // text (`insert_text_buffer` non-empty, same proxy used for
                // `last_inserted_text` above) — an insert session with no
                // typing (e.g. bare `i<Esc>`) must not retouch whatever
                // change list entry happens to already be on this line.
                if !self.insert_text_buffer.is_empty() {
                    let cur = self.view().cursor;
                    if let Some(last) = self.change_list.last_mut() {
                        if last.0 == cur.line {
                            *last = (cur.line, cur.col);
                        }
                    }
                }
                // Dismiss signature help when leaving insert mode
                self.lsp_signature_help = None;
                // Collapse all extra cursors.
                self.view_mut().extra_cursors.clear();
                // Refresh stale syntax highlights deferred from insert mode.
                self.refresh_syntax_if_stale();
                // Refresh position-aware annotations (e.g. git blame) now that
                // we're back in Normal mode. cursor_move is suppressed during
                // Insert mode to avoid stale blame on uncommitted lines.
                self.fire_cursor_move_hook();
            }
            "BackSpace" => {
                if !self.view().extra_cursors.is_empty() {
                    // Multi-cursor BackSpace: delete before every eligible cursor.
                    if self.mc_backspace() {
                        *changed = true;
                    } else {
                        // All cursors at col==0 — do nothing in multi-cursor mode.
                    }
                } else {
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let char_idx = self.buffer().line_to_char(line) + col;
                    let line_start = self.buffer().line_to_char(line);
                    let leading_blanks = col > 0
                        && self.settings.expand_tab
                        && self.settings.smarttab
                        && (0..col).all(|i| self.buffer().content.char(line_start + i) == ' ');
                    // `:h 'softtabstop'`: with 'softtabstop' set (and
                    // 'expandtab' on), BackSpace over a run of spaces
                    // "feels like" deleting a tab — the cursor's absolute
                    // column is rounded down to the previous multiple of
                    // 'softtabstop' (clamped to the start of the contiguous
                    // blank run so it never eats non-blank text), wherever
                    // the run is on the line (not just at the front of it)
                    // — verified against `nvim --headless`. Distinct
                    // from the 'smarttab'-driven `leading_blanks` rule
                    // above: that one always uses 'shiftwidth' and only
                    // fires when *every* character before the cursor is
                    // blank; this one is driven purely by 'softtabstop' and
                    // only requires the character immediately before the
                    // cursor to be a space. Mirrors the same
                    // round-down-to-a-stop arithmetic the Tab-insert side
                    // uses, rather than capping the raw run length at `sts`
                    // — capping diverges from real Vim whenever the run
                    // doesn't start on a column that's itself a multiple of
                    // `sts` (e.g. an indent of 5 spaces with sts=2 removes
                    // only 1 space, not 2; a mid-line run of 2 spaces
                    // starting at column 1 with sts=2 removes only 1 space,
                    // not 2).
                    let sts = self.effective_softtabstop();
                    let sts_run_start = if !leading_blanks && sts > 0 && self.settings.expand_tab {
                        let mut n = 0usize;
                        while n < col && self.buffer().content.char(char_idx - 1 - n) == ' ' {
                            n += 1;
                        }
                        if n > 0 {
                            Some(col - n)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if leading_blanks {
                        // `:h smarttab`: with 'smarttab' on (checked above),
                        // backspacing within leading indentation removes a
                        // whole 'shiftwidth' worth of blanks (rounded to the
                        // previous stop), not one space at a time.
                        // Off, a plain one-character BackSpace applies here
                        // too, via the `col > 0` branch below.
                        let sw = self.effective_shift_width().max(1);
                        let new_col = ((col - 1) / sw) * sw;
                        self.delete_with_undo(line_start + new_col, char_idx);
                        self.view_mut().cursor.col = new_col;
                        *changed = true;
                    } else if let Some(run_start) = sts_run_start {
                        let new_col = run_start.max(((col - 1) / sts) * sts);
                        self.delete_with_undo(line_start + new_col, char_idx);
                        self.view_mut().cursor.col = new_col;
                        *changed = true;
                    } else if col > 0 {
                        // `:h 'backspace'`: without the `"start"` token,
                        // BackSpace refuses to delete at or before the
                        // position where the current Insert session began.
                        // This has to be its own `col > 0` arm
                        // rather than folded into the condition — falling
                        // through to `else if` here would hit the
                        // `line > 0` line-join branch below even though
                        // `col > 0`, which is wrong (it isn't the "at
                        // column 0" case at all, it's "blocked mid-line").
                        if self.backspace_may_delete_before(line, col) {
                            // Auto-pair backspace: delete both opener and closer
                            let prev_char = self.buffer().content.char(char_idx - 1);
                            let next_char_matches = if self.settings.auto_pairs()
                                && char_idx < self.buffer().len_chars()
                            {
                                let next = self.buffer().content.char(char_idx);
                                auto_pair_closer(prev_char) == Some(next)
                            } else {
                                false
                            };
                            if next_char_matches {
                                // Delete both the opener (before cursor) and closer (after cursor)
                                self.delete_with_undo(char_idx - 1, char_idx + 1);
                            } else {
                                self.delete_with_undo(char_idx - 1, char_idx);
                            }
                            self.view_mut().cursor.col -= 1;
                            *changed = true;
                        }
                    } else if line > 0 && self.settings.backspace_allows("eol") {
                        // `:h 'backspace'`: crossing into the previous line
                        // (joining it with this one) requires the `"eol"`
                        // token — gated here rather than earlier so every
                        // other BackSpace behavior (auto-pair, softtabstop,
                        // smarttab) stays available up to the true start of
                        // the line regardless of `'backspace'`.
                        let prev_line_len = self.buffer().line_len_chars(line - 1);
                        let new_col = if prev_line_len > 0 {
                            prev_line_len - 1
                        } else {
                            0
                        };
                        self.delete_with_undo(char_idx - 1, char_idx);
                        self.view_mut().cursor.line -= 1;
                        self.view_mut().cursor.col = new_col;
                        *changed = true;
                    }
                }
                if *changed {
                    self.trigger_completion(false);
                }
            }
            "Delete" => {
                if !self.view().extra_cursors.is_empty() {
                    if self.mc_delete_forward() {
                        *changed = true;
                    }
                } else {
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let char_idx = self.buffer().line_to_char(line) + col;
                    if char_idx < self.buffer().len_chars() {
                        self.delete_with_undo(char_idx, char_idx + 1);
                        *changed = true;
                    }
                }
            }
            "Return" => {
                if !self.view().extra_cursors.is_empty() {
                    self.mc_return();
                    self.insert_text_buffer.push('\n');
                    *changed = true;
                } else {
                    // Vim abbreviation expansion: <CR> is a trigger
                    // event, run before the newline split below so the split
                    // sees the expanded text (matches Vim, and lines up with
                    // the same ordering used for the <Esc> trigger above).
                    self.try_expand_insert_abbrev(0);
                    let line = self.view().cursor.line;
                    // Compute the new line's indent from the *current* line's
                    // content before any stripping below touches it — the
                    // second <CR> in `A<CR><CR>x` must still copy the first
                    // line's indent even though the (untouched, blank)
                    // intermediate line is about to be emptied out.
                    let indent = self.smart_indent_for_newline(line);
                    let indent_len = indent.len();
                    // `:h 'autoindent'`: pressing <CR> on a line that's
                    // nothing but the not-yet-typed-on autoindent removes
                    // that indent first.
                    self.strip_blank_current_line_indent(changed);
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let line_start = self.buffer().line_to_char(line);
                    let mut char_idx = line_start + col;
                    // With autoindent on, splitting a line strips leading
                    // blanks from the remainder that moves to the new line —
                    // it gets the freshly-computed indent instead, not the
                    // indent-plus-leftover-whitespace a naive split would
                    // produce (#804, "CR mid-line").
                    let line_len = self.buffer().line_len_chars(line);
                    let remainder_is_blank_only = if self.settings.auto_indent {
                        let mut end = col;
                        while end < line_len
                            && matches!(self.buffer().content.char(line_start + end), ' ' | '\t')
                        {
                            end += 1;
                        }
                        // `\n` (or EOF) right after the stripped run means
                        // nothing but blanks followed the cursor. Check this
                        // *before* deleting — afterwards the same buffer
                        // offset no longer points at the same character.
                        let blank_only =
                            end >= line_len || self.buffer().content.char(line_start + end) == '\n';
                        if end > col {
                            self.delete_with_undo(char_idx, line_start + end);
                        }
                        blank_only
                    } else {
                        col >= line_len
                    };
                    char_idx = self.buffer().line_to_char(line) + col;
                    let text = format!("\n{}", indent);
                    self.insert_with_undo(char_idx, &text);
                    self.insert_text_buffer.push('\n');
                    self.view_mut().cursor.line += 1;
                    self.view_mut().cursor.col = indent_len;
                    // Track the new line as "indent-only, untouched" so a
                    // following bare <CR>/<Esc> can remove that indent again
                    // (`:h 'autoindent'`, #804) — only when it truly has no
                    // other content.
                    self.insert_indent_only_line = if !indent.is_empty() && remainder_is_blank_only
                    {
                        Some(self.view().cursor.line)
                    } else {
                        None
                    };
                    *changed = true;
                }
            }
            "Tab" => {
                if !self.view().extra_cursors.is_empty() {
                    // Use the same next-tabstop/smarttab-aware
                    // calculation as the single-cursor path below, per
                    // cursor, instead of always inserting a fixed
                    // `tabstop`-width block of spaces.
                    // `insert_text_buffer` records one fragment per logical
                    // keystroke (it is replayed verbatim for dot-repeat and
                    // count-prefixed inserts), so push only the primary
                    // cursor's indent, once — never one fragment per cursor.
                    let primary_text = self.mc_insert_tab();
                    self.insert_text_buffer.push_str(&primary_text);
                    *changed = true;
                } else {
                    let line = self.view().cursor.line;
                    let col = self.view().cursor.col;
                    let char_idx = self.buffer().line_to_char(line) + col;
                    if self.settings.expand_tab {
                        // `:h smarttab`: with 'smarttab' on, in front of a
                        // line (nothing but blanks before the cursor) Tab
                        // advances using 'shiftwidth'; everywhere else — and
                        // always, with 'smarttab' off — it uses
                        // 'tabstop'. In both cases it advances to the *next*
                        // stop, not a fixed count of spaces.
                        let line_start = self.buffer().line_to_char(line);
                        let front_of_line = self.settings.smarttab
                            && (0..col).all(|i| {
                                matches!(self.buffer().content.char(line_start + i), ' ' | '\t')
                            });
                        // `:h 'softtabstop'`: when set (and not overridden by
                        // 'smarttab' at the front of the line, which always
                        // uses 'shiftwidth'), Tab advances to the next
                        // 'softtabstop' stop instead of 'tabstop'.
                        let sts = self.effective_softtabstop();
                        let stop = if front_of_line {
                            self.effective_shift_width().max(1)
                        } else if sts > 0 {
                            sts
                        } else {
                            (self.settings.tabstop as usize).max(1)
                        };
                        let target = (col / stop + 1) * stop;
                        let n = target - col;
                        let spaces = " ".repeat(n);
                        self.insert_with_undo(char_idx, &spaces);
                        self.insert_text_buffer.push_str(&spaces);
                        self.view_mut().cursor.col += n;
                    } else {
                        self.insert_with_undo(char_idx, "\t");
                        self.insert_text_buffer.push('\t');
                        self.view_mut().cursor.col += 1;
                    }
                    *changed = true;
                }
            }
            // `:h i_<S-Left>` / `:h i_<C-Left>`: one word back, like `b`.
            "Left" | "Shift_Left" if ctrl || key_name == "Shift_Left" => {
                self.cancel_insert_repeat_count();
                self.move_word_backward_insert();
                self.split_insert_undo_group();
            }
            // `:h i_<S-Right>` / `:h i_<C-Right>`: one word forward, like `w`.
            "Right" | "Shift_Right" if ctrl || key_name == "Shift_Right" => {
                self.cancel_insert_repeat_count();
                self.move_word_forward_insert();
                self.split_insert_undo_group();
            }
            "Left" => {
                self.cancel_insert_repeat_count();
                self.move_left_insert_whichwrap('[');
                self.split_insert_undo_group();
            }
            "Right" => {
                self.cancel_insert_repeat_count();
                self.move_right_insert_whichwrap(']');
                self.split_insert_undo_group();
            }
            "Up" => {
                self.cancel_insert_repeat_count();
                if self.view().cursor.line > 0 {
                    // Remember the column this vertical run started at
                    // — clamping to each intermediate line's length
                    // would otherwise lose it permanently, not just while
                    // passing through a short line.
                    let want = self
                        .insert_vertical_want_col
                        .unwrap_or(self.view().cursor.col);
                    self.view_mut().cursor.line -= 1;
                    let line = self.view().cursor.line;
                    self.view_mut().cursor.col = want.min(self.get_line_len_for_insert(line));
                    self.insert_vertical_want_col = Some(want);
                }
                self.split_insert_undo_group();
            }
            "Down" => {
                self.cancel_insert_repeat_count();
                let max_line = self.buffer().len_lines().saturating_sub(1);
                if self.view().cursor.line < max_line {
                    let want = self
                        .insert_vertical_want_col
                        .unwrap_or(self.view().cursor.col);
                    self.view_mut().cursor.line += 1;
                    let line = self.view().cursor.line;
                    self.view_mut().cursor.col = want.min(self.get_line_len_for_insert(line));
                    self.insert_vertical_want_col = Some(want);
                }
                self.split_insert_undo_group();
            }
            "Home" => {
                self.cancel_insert_repeat_count();
                self.view_mut().cursor.col = 0;
                self.split_insert_undo_group();
            }
            "End" => {
                self.cancel_insert_repeat_count();
                let line = self.view().cursor.line;
                self.view_mut().cursor.col = self.get_line_len_for_insert(line);
                self.split_insert_undo_group();
            }
            _ => {
                // Try plugin insert-mode keymaps first (for non-printable or special keys)
                if unicode.is_none() && self.plugin_run_keymap("i", key_name) {
                    // keymap handled it — skip default character insertion
                } else if ctrl {
                    // Catch-all: every ctrl combo this function knows
                    // how to handle has already matched an explicit arm above
                    // and returned. Anything reaching here is an unrecognised
                    // ctrl combo — Vim either ignores it or binds it to
                    // something we don't implement yet, but in no case does
                    // it insert the bare letter. Do nothing, rather than
                    // falling through to the character-insert branch below.
                } else if let Some(ch) = unicode {
                    if !self.view().extra_cursors.is_empty() {
                        // Multi-cursor character insert.
                        let mut buf = [0u8; 4];
                        let s = ch.encode_utf8(&mut buf).to_string();
                        self.mc_insert(&s);
                        self.insert_text_buffer.push(ch);
                        *changed = true;
                    } else {
                        let line = self.view().cursor.line;
                        let col = self.view().cursor.col;
                        let char_idx = self.buffer().line_to_char(line) + col;

                        // Auto-pairs: skip-over closing bracket/quote
                        let closing_pair = auto_pair_closer(ch);
                        if self.settings.auto_pairs()
                            && is_closing_pair(ch)
                            && char_idx < self.buffer().len_chars()
                            && self.buffer().content.char(char_idx) == ch
                        {
                            // Skip over the existing closing char
                            self.view_mut().cursor.col += 1;
                            self.insert_text_buffer.push(ch);
                            *changed = true;
                        } else if self.settings.auto_pairs() && closing_pair.is_some() {
                            let closer = closing_pair.unwrap();
                            // Smart context for quotes: only auto-pair if preceded by
                            // whitespace, bracket, or BOL
                            let should_pair = if is_quote_char(ch) {
                                if char_idx == 0 {
                                    true
                                } else {
                                    let prev = self.buffer().content.char(char_idx - 1);
                                    prev.is_whitespace()
                                        || matches!(prev, '(' | '[' | '{' | ',' | ';' | ':')
                                }
                            } else {
                                true
                            };
                            if should_pair {
                                let mut buf = [0u8; 4];
                                let open_s = ch.encode_utf8(&mut buf).to_string();
                                let mut buf2 = [0u8; 4];
                                let close_s = closer.encode_utf8(&mut buf2).to_string();
                                let pair = format!("{}{}", open_s, close_s);
                                self.insert_with_undo(char_idx, &pair);
                                self.insert_text_buffer.push(ch);
                                self.view_mut().cursor.col += 1;
                                *changed = true;
                            } else {
                                let mut buf = [0u8; 4];
                                let s = ch.encode_utf8(&mut buf);
                                self.insert_with_undo(char_idx, s);
                                self.insert_text_buffer.push(ch);
                                self.view_mut().cursor.col += 1;
                                *changed = true;
                            }
                        } else {
                            let mut buf = [0u8; 4];
                            let s = ch.encode_utf8(&mut buf);
                            self.insert_with_undo(char_idx, s);
                            self.insert_text_buffer.push(ch);
                            self.view_mut().cursor.col += 1;
                            *changed = true;
                        }
                    }
                    // Auto-outdent when typing a closing bracket as the
                    // first non-blank character on a line.
                    if matches!(ch, '}' | ')' | ']') {
                        let line = self.view().cursor.line;
                        if let Some(new_indent) = self.auto_outdent_for_closing(line) {
                            let old_indent = self.get_line_indent_str(line);
                            if new_indent != old_indent {
                                let line_start = self.buffer().line_to_char(line);
                                let old_len = old_indent.chars().count();
                                self.delete_with_undo(line_start, line_start + old_len);
                                if !new_indent.is_empty() {
                                    self.insert_with_undo(line_start, &new_indent);
                                }
                                let diff = old_len - new_indent.chars().count();
                                self.view_mut().cursor.col =
                                    self.view().cursor.col.saturating_sub(diff);
                            }
                        }
                    }
                    // `'smartindent'`/`'cindent'`: typing '#' as the
                    // first non-blank character on a line moves it to
                    // column 0.
                    if ch == '#' {
                        let line = self.view().cursor.line;
                        if let Some(new_indent) = self.auto_outdent_for_hash(line) {
                            let old_indent = self.get_line_indent_str(line);
                            if new_indent != old_indent {
                                let line_start = self.buffer().line_to_char(line);
                                let old_len = old_indent.chars().count();
                                self.delete_with_undo(line_start, line_start + old_len);
                                if !new_indent.is_empty() {
                                    self.insert_with_undo(line_start, &new_indent);
                                }
                                let diff = old_len - new_indent.chars().count();
                                self.view_mut().cursor.col =
                                    self.view().cursor.col.saturating_sub(diff);
                            }
                        }
                    }
                    // `'showmatch'`: briefly flag the matching
                    // opening bracket after typing a closer, reusing `%`'s
                    // own `find_matching_bracket` rather than reimplementing
                    // bracket search. This deliberately does not move
                    // `view.cursor` — only `showmatch_flash` — so it can
                    // never perturb where the *next* typed character lands;
                    // see that field's doc comment for the full rationale.
                    if self.settings.showmatch {
                        if let Some(open_char) = match ch {
                            ')' => Some('('),
                            ']' => Some('['),
                            '}' => Some('{'),
                            _ => None,
                        } {
                            let line = self.view().cursor.line;
                            let col = self.view().cursor.col;
                            if col > 0 {
                                let closer_pos = self.buffer().line_to_char(line) + col - 1;
                                if let Some(match_pos) =
                                    self.find_matching_bracket(closer_pos, open_char, ch, false)
                                {
                                    let match_line = self.buffer().content.char_to_line(match_pos);
                                    let match_col =
                                        match_pos - self.buffer().line_to_char(match_line);
                                    self.showmatch_flash = Some((match_line, match_col));
                                }
                            }
                        }
                    }
                    // Trigger signature help after '(' or ','
                    if ch == '(' || ch == ',' {
                        self.ensure_lsp_manager();
                        self.lsp_request_signature_help();
                    }
                    // Vim abbreviation expansion: any typed
                    // non-keyword character is a trigger — the character
                    // itself was already inserted above and stays put
                    // (`trailing = 1`), only the word/sequence before it may
                    // be replaced. A char inserted via literal `<C-v>{c}`
                    // (handled in its own early-return branch above, never
                    // reaching this match arm) deliberately does not reach
                    // here, which is what makes `<C-v>` suppress expansion.
                    if !is_word_char(ch) && self.try_expand_insert_abbrev(1) {
                        *changed = true;
                    }
                }
                if *changed {
                    self.trigger_completion(false);
                }
            }
        }
    }

    /// Bulk-insert `text` at the cursor in Insert mode.
    /// Unlike feeding each character through `handle_key()`, this inserts the
    /// entire string in one `insert_with_undo()` call and runs expensive
    /// post-processing (syntax reparse, bracket match, auto-completion, etc.)
    /// only once at the end.  This makes pasting large text instant instead of
    /// O(n) tree-sitter reparses.
    pub fn paste_in_insert_mode(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        // Dismiss AI ghost text and completion popup (same as regular insert keys).
        if self.ai_ghost_text.is_some() {
            self.ai_ghost_clear();
        }
        if self.completion_idx.is_some() {
            self.dismiss_completion();
        }

        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        let char_idx = self.buffer().line_to_char(line) + col;

        // Build the final string to insert.
        // Replace \r\n and \r with \n. Do NOT auto-indent — pasted text
        // already carries its own whitespace; adding indent causes a
        // cumulative staircase effect.
        let to_insert = text.replace("\r\n", "\n").replace('\r', "\n");

        self.insert_with_undo(char_idx, &to_insert);
        self.insert_text_buffer.push_str(&to_insert);
        self.record_dot_paste(&to_insert);

        // A paste edits the buffer directly instead of going through
        // `handle_key`, so the top-of-`handle_key_dispatch` recording hook
        // never sees it. Fold it into an active macro recording as the same
        // `<Paste:HEX>` token dot-repeat uses — `advance_macro_playback` and
        // `drain_macro_queue` turn it back into a `paste_in_insert_mode` call.
        if self.macro_recording.is_some() {
            self.recording_buffer
                .extend(Self::encode_paste_token(&to_insert).chars());
        }

        // Update cursor position: count newlines and find final line/col.
        let newlines = to_insert.chars().filter(|&c| c == '\n').count();
        if newlines > 0 {
            self.view_mut().cursor.line = line + newlines;
            let last_nl = to_insert.rfind('\n').unwrap();
            self.view_mut().cursor.col = to_insert[last_nl + 1..].chars().count();
        } else {
            self.view_mut().cursor.col = col + to_insert.chars().count();
        }

        // Run post-change bookkeeping once (normally done per-char in handle_key).
        let cur = self.view().cursor;
        self.last_edit_pos = Some((cur.line, cur.col));
        self.push_change_location(cur.line, cur.col);
        self.set_dirty(true);
        self.update_syntax();
        let active_id = self.active_buffer_id();
        self.preview_tab_promote(active_id);
        self.lsp_dirty_buffers.insert(active_id, true);
        self.refresh_md_previews();
        self.swap_mark_dirty();
        if !self.search_matches.is_empty() {
            self.run_search();
        }
        self.ensure_cursor_visible();
        self.sync_scroll_binds();
        self.update_bracket_match();
        self.trigger_completion(false);
    }

    /// Insert `text` at the current command-line cursor position and advance the cursor.
    /// Used by backends to paste clipboard content into the command line.
    pub fn command_insert_str(&mut self, text: &str) {
        let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
        self.command_buffer.insert_str(byte_off, text);
        self.command_cursor += text.chars().count();
    }

    /// Clear the wildmenu completion state.
    pub(crate) fn wildmenu_clear(&mut self) {
        self.wildmenu_items.clear();
        self.wildmenu_selected = None;
        self.wildmenu_original.clear();
        self.wildmenu_press = 0;
    }

    /// `<Tab>`/`<S-Tab>` completion for every `'wildmode'` configuration
    /// other than the bare default `"full"` (that legacy path stays in
    /// `handle_command_key`'s `"Tab"` arm unchanged — see
    /// `Settings::wildmode_is_plain_full`). Builds the candidate list on
    /// the first press of a round, then applies the flags active for each
    /// press per `Settings::wildmode_stage_at`.
    fn wildmode_tab_press(&mut self, is_backtab: bool) {
        if is_backtab {
            // `:h 'wildmode'` doesn't special-case Shift-Tab per stage —
            // it just cycles backwards through whatever list is already
            // showing, same as the legacy default path.
            if !self.wildmenu_items.is_empty() {
                match self.wildmenu_selected {
                    None | Some(0) => {
                        self.wildmenu_selected = Some(self.wildmenu_items.len() - 1);
                    }
                    Some(i) => self.wildmenu_selected = Some(i - 1),
                }
                if let Some(idx) = self.wildmenu_selected {
                    self.command_buffer = self.wildmenu_items[idx].clone();
                    self.command_cursor = self.command_buffer.chars().count();
                }
            }
            return;
        }

        if self.wildmenu_items.is_empty() {
            // Fresh completion round — compute candidates once; every
            // later press in this round reuses this list rather than
            // recomputing it (the typed prefix doesn't change while the
            // wildmenu is open, only which stage is applied to it).
            let partial = self.command_buffer.clone();
            let completions = self.complete_command(&partial);
            if completions.is_empty() {
                return;
            }
            if completions.len() == 1 {
                // Single match: auto-complete, no wildmenu, no stages.
                self.command_buffer = completions[0].clone();
                self.command_cursor = self.command_buffer.chars().count();
                return;
            }
            self.wildmenu_original = partial;
            self.wildmenu_items = completions;
            self.wildmenu_selected = None;
            self.wildmenu_press = 0;
        }

        let stage = self.settings.wildmode_stage_at(self.wildmenu_press);
        self.wildmenu_press += 1;
        self.apply_wildmode_stage(stage);
    }

    /// Apply one `'wildmode'` stage's flags to the already-populated
    /// `wildmenu_items`. `longest` takes priority over a
    /// co-occurring `full` on the same stage (`:h 'wildmode'`:
    /// `"longest:full"` "does not cycle through full matches").
    fn apply_wildmode_stage(&mut self, stage: crate::core::settings::WildmodeStage) {
        if stage.only_first {
            // `""` — complete the first match once; never cycle or list
            // further presses of this stage.
            self.command_buffer = self.wildmenu_items[0].clone();
            self.command_cursor = self.command_buffer.chars().count();
        } else if stage.longest {
            let common = Self::find_common_prefix(&self.wildmenu_items);
            if common.chars().count() > self.command_buffer.chars().count() {
                self.command_buffer = common;
                self.command_cursor = self.command_buffer.chars().count();
                self.wildmenu_selected = None;
            } else {
                // `:h 'wildmode'`: "If this doesn't extend the input, the
                // next 'wildmode' part is used" — apply it immediately,
                // within this same press, rather than waiting for another
                // keypress. Only recurse if the next stage would actually
                // do something different, to avoid looping forever on a
                // config that holds on a stuck "longest" stage.
                let next = self.settings.wildmode_stage_at(self.wildmenu_press);
                if next.only_first || next.full || (next.longest != stage.longest) {
                    self.wildmenu_press += 1;
                    self.apply_wildmode_stage(next);
                }
            }
        } else if stage.full {
            match self.wildmenu_selected {
                None => self.wildmenu_selected = Some(0),
                Some(i) if i + 1 >= self.wildmenu_items.len() => {
                    self.wildmenu_selected = Some(0);
                }
                Some(i) => self.wildmenu_selected = Some(i + 1),
            }
            if let Some(idx) = self.wildmenu_selected {
                self.command_buffer = self.wildmenu_items[idx].clone();
                self.command_cursor = self.command_buffer.chars().count();
                // If selected item ends with space, it takes an argument —
                // clear wildmenu so next Tab triggers argument completion.
                if self.command_buffer.ends_with(' ') {
                    self.wildmenu_clear();
                }
            }
        }
        // Else: `stage.list`-only (or an unwired flag alone, e.g. bare
        // "lastused") — the item list is already populated above; real
        // Vim's plain "list" doesn't touch the command line at all, so
        // there is nothing left to do.
    }

    pub(crate) fn handle_command_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> EngineAction {
        // --- Ctrl-R: activate / cycle reverse history search ---
        if ctrl && key_name == "r" {
            if self.history.command_history.is_empty() {
                return EngineAction::None;
            }
            if !self.history_search_active {
                // Enter history search: save current command buffer
                self.history_search_active = true;
                self.history_search_query = String::new();
                self.history_search_index = None;
                self.command_typing_buffer = self.command_buffer.clone();
            }
            // Find next (older) match from current index
            self.history_search_step(true);
            return EngineAction::None;
        }

        // --- Ctrl-G: cancel history search ---
        if ctrl && key_name == "g" && self.history_search_active {
            self.history_search_active = false;
            self.history_search_query.clear();
            self.history_search_index = None;
            self.command_buffer = self.command_typing_buffer.clone();
            self.command_cursor = self.command_buffer.chars().count();
            self.command_typing_buffer.clear();
            return EngineAction::None;
        }

        // --- Ctrl-A / Ctrl-E: move cursor to start/end of command line ---
        if ctrl && key_name == "a" && !self.history_search_active {
            self.command_cursor = 0;
            return EngineAction::None;
        }
        if ctrl && key_name == "e" && !self.history_search_active {
            self.command_cursor = self.command_buffer.chars().count();
            return EngineAction::None;
        }
        // --- Ctrl-K: kill to end of line ---
        if ctrl && key_name == "k" && !self.history_search_active {
            let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
            self.command_buffer.truncate(byte_off);
            return EngineAction::None;
        }
        // --- Ctrl-V: paste from clipboard ---
        if ctrl && key_name == "v" && !self.history_search_active {
            self.paste_clipboard_to_input();
            return EngineAction::None;
        }

        match key_name {
            "Escape" => {
                self.wildmenu_clear();
                if self.history_search_active {
                    // Cancel history search, restore original buffer
                    self.history_search_active = false;
                    self.history_search_query.clear();
                    self.history_search_index = None;
                    self.command_buffer = self.command_typing_buffer.clone();
                    self.command_cursor = self.command_buffer.chars().count();
                    self.command_typing_buffer.clear();
                } else {
                    self.mode = if self.is_vscode_mode() {
                        Mode::Insert
                    } else {
                        Mode::Normal
                    };
                    // Clear visual state if we came from visual mode
                    if self.command_from_visual.is_some() {
                        self.visual_anchor = None;
                        self.command_from_visual = None;
                    }
                    self.command_buffer.clear();
                    self.command_cursor = 0;
                    self.command_history_index = None;
                    self.command_typing_buffer.clear();
                }
                EngineAction::None
            }
            "Return" => {
                // Vim abbreviation expansion: <CR> is a trigger event
                // for `:cabbrev`/`:abbreviate` on the command line, run
                // before the buffer is captured so the expanded text is what
                // actually executes (`:cabbrev W w` then typing `:W<CR>`
                // must run `:w`).
                self.try_expand_command_abbrev(0);
                self.wildmenu_clear();
                self.mode = Mode::Normal;
                // If in history search, the matched command is already in command_buffer
                self.history_search_active = false;
                self.history_search_query.clear();
                self.history_search_index = None;

                let cmd = self.command_buffer.clone();
                self.command_buffer.clear();
                self.command_cursor = 0;
                self.history.add_command(&cmd);
                self.command_history_index = None;
                self.command_typing_buffer.clear();
                // Clear visual state before executing (anchor is still available
                // for `'<,'>` range resolution via get_visual_selection_range)
                let was_from_visual = self.command_from_visual.take();
                let _ = self.session.save();
                let _ = self.history.save();
                let result = self.execute_command(&cmd);
                // Clear visual anchor after execution
                if was_from_visual.is_some() {
                    self.visual_anchor = None;
                }
                // If still in VSCode mode after the command, return to Insert (EDIT) mode.
                // (If the command switched to Vim mode, is_vscode_mode() will be false,
                //  so mode stays Normal — which is correct.)
                if self.is_vscode_mode() {
                    self.mode = Mode::Insert;
                }
                result
            }
            "Left" => {
                if !self.history_search_active && self.command_cursor > 0 {
                    self.command_cursor -= 1;
                }
                EngineAction::None
            }
            "Right" => {
                if !self.history_search_active {
                    let len = self.command_buffer.chars().count();
                    if self.command_cursor < len {
                        self.command_cursor += 1;
                    }
                }
                EngineAction::None
            }
            "Home" => {
                if !self.history_search_active {
                    self.command_cursor = 0;
                }
                EngineAction::None
            }
            "End" => {
                if !self.history_search_active {
                    self.command_cursor = self.command_buffer.chars().count();
                }
                EngineAction::None
            }
            "Delete" => {
                if !self.history_search_active {
                    let len = self.command_buffer.chars().count();
                    if self.command_cursor < len {
                        let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
                        let next_off =
                            cmd_char_to_byte(&self.command_buffer, self.command_cursor + 1);
                        self.command_buffer.drain(byte_off..next_off);
                    }
                }
                EngineAction::None
            }
            "Up" => {
                // Exit history search first
                self.history_search_active = false;
                self.history_search_query.clear();
                self.history_search_index = None;

                if self.history.command_history.is_empty() {
                    return EngineAction::None;
                }
                if self.command_history_index.is_none() {
                    self.command_typing_buffer = self.command_buffer.clone();
                    self.command_history_index = Some(self.history.command_history.len() - 1);
                } else if let Some(idx) = self.command_history_index {
                    if idx > 0 {
                        self.command_history_index = Some(idx - 1);
                    }
                }
                if let Some(idx) = self.command_history_index {
                    if let Some(cmd) = self.history.command_history.get(idx) {
                        self.command_buffer = cmd.clone();
                        self.command_cursor = self.command_buffer.chars().count();
                    }
                }
                EngineAction::None
            }
            "Down" => {
                // Exit history search first
                self.history_search_active = false;
                self.history_search_query.clear();
                self.history_search_index = None;

                if self.command_history_index.is_none() {
                    return EngineAction::None;
                }
                let idx = self.command_history_index.unwrap();
                if idx + 1 >= self.history.command_history.len() {
                    self.command_buffer = self.command_typing_buffer.clone();
                    self.command_cursor = self.command_buffer.chars().count();
                    self.command_history_index = None;
                } else {
                    self.command_history_index = Some(idx + 1);
                    if let Some(cmd) = self.history.command_history.get(idx + 1) {
                        self.command_buffer = cmd.clone();
                        self.command_cursor = self.command_buffer.chars().count();
                    }
                }
                EngineAction::None
            }
            "Tab" | "ISO_Left_Tab" => {
                // Exit history search, then complete
                self.history_search_active = false;
                self.history_search_query.clear();
                self.history_search_index = None;

                let is_backtab = key_name == "ISO_Left_Tab";

                // `'wildmode'` != the bare default "full" drives a
                // genuinely different, stage-based completion sequence
                // — see `wildmode_tab_press` and
                // `Settings::wildmode_is_plain_full`'s doc comment for why
                // the default itself keeps this legacy path unchanged.
                if !self.settings.wildmode_is_plain_full() {
                    self.wildmode_tab_press(is_backtab);
                    return EngineAction::None;
                }

                if !self.wildmenu_items.is_empty() {
                    // Wildmenu already open — cycle through items
                    if is_backtab {
                        // Shift-Tab: cycle backwards
                        match self.wildmenu_selected {
                            None | Some(0) => {
                                self.wildmenu_selected = Some(self.wildmenu_items.len() - 1);
                            }
                            Some(i) => {
                                self.wildmenu_selected = Some(i - 1);
                            }
                        }
                    } else {
                        // Tab: cycle forwards
                        match self.wildmenu_selected {
                            None => {
                                self.wildmenu_selected = Some(0);
                            }
                            Some(i) if i + 1 >= self.wildmenu_items.len() => {
                                self.wildmenu_selected = Some(0);
                            }
                            Some(i) => {
                                self.wildmenu_selected = Some(i + 1);
                            }
                        }
                    }
                    // Update command buffer to selected item
                    if let Some(idx) = self.wildmenu_selected {
                        self.command_buffer = self.wildmenu_items[idx].clone();
                        self.command_cursor = self.command_buffer.chars().count();
                        // If selected item ends with space, it takes an argument —
                        // clear wildmenu so next Tab triggers argument completion.
                        if self.command_buffer.ends_with(' ') {
                            self.wildmenu_clear();
                        }
                    }
                } else {
                    // First Tab press — compute completions
                    let partial = self.command_buffer.clone();
                    let completions = self.complete_command(&partial);
                    if completions.is_empty() {
                        return EngineAction::None;
                    } else if completions.len() == 1 {
                        // Single match: auto-complete, no wildmenu
                        self.command_buffer = completions[0].clone();
                        self.command_cursor = self.command_buffer.chars().count();
                    } else {
                        // Multiple matches: expand common prefix & show wildmenu
                        let common = Self::find_common_prefix(&completions);
                        self.wildmenu_original = partial;
                        self.wildmenu_items = completions;
                        self.wildmenu_selected = None;
                        if common.len() > self.command_buffer.len() {
                            self.command_buffer = common;
                            self.command_cursor = self.command_buffer.chars().count();
                        }
                    }
                }
                EngineAction::None
            }
            "BackSpace" => {
                self.wildmenu_clear();
                if self.history_search_active {
                    // Remove last char from search query and re-search
                    self.history_search_query.pop();
                    self.history_search_index = None; // restart from most recent
                    self.history_search_step(false);
                } else {
                    self.command_history_index = None;
                    self.command_typing_buffer.clear();
                    if self.command_cursor > 0 {
                        self.command_cursor -= 1;
                        let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
                        let next_off =
                            cmd_char_to_byte(&self.command_buffer, self.command_cursor + 1);
                        self.command_buffer.drain(byte_off..next_off);
                    } else {
                        // Backspace at position 0 with empty buffer exits command mode.
                        // This matches Vim: you must press Backspace once on the empty
                        // line (not while there are still characters) to exit.
                        if self.command_buffer.is_empty() {
                            self.mode = Mode::Normal;
                        }
                    }
                }
                EngineAction::None
            }
            _ => {
                self.wildmenu_clear();
                if self.history_search_active {
                    // Append char to search query and find match
                    if let Some(ch) = unicode {
                        if !ch.is_control() {
                            self.history_search_query.push(ch);
                            self.history_search_index = None; // restart from most recent
                            self.history_search_step(false);
                        }
                    }
                } else {
                    self.command_history_index = None;
                    self.command_typing_buffer.clear();
                    if let Some(ch) = unicode {
                        if !ch.is_control() {
                            let byte_off =
                                cmd_char_to_byte(&self.command_buffer, self.command_cursor);
                            self.command_buffer.insert(byte_off, ch);
                            self.command_cursor += 1;
                            // Vim abbreviation expansion: any typed
                            // non-keyword character on the command line is a
                            // trigger for `:cabbrev`/`:abbreviate`, same rule
                            // as Insert mode.
                            if !is_word_char(ch) {
                                self.try_expand_command_abbrev(1);
                            }
                        }
                    } else {
                        // Try plugin command-mode keymaps for unhandled special keys
                        self.plugin_run_keymap("c", key_name);
                    }
                }
                EngineAction::None
            }
        }
    }

    /// Find a history match for the current `history_search_query`.
    /// If `next` is true, start searching one step older than `history_search_index`.
    /// Updates `command_buffer` with the match, or shows "no match" message.
    pub(crate) fn history_search_step(&mut self, next: bool) {
        let query = self.history_search_query.clone();
        let history = &self.history.command_history;
        if history.is_empty() {
            return;
        }

        // Determine start index: search from end (most recent) backwards
        let start = if next {
            // Step one older than current match
            match self.history_search_index {
                Some(0) => {
                    self.message = "(reverse-i-search): no more matches".to_string();
                    return;
                }
                Some(idx) => idx - 1,
                None => history.len() - 1,
            }
        } else {
            history.len() - 1
        };

        // Search backwards from start
        let found = (0..=start)
            .rev()
            .find(|&i| history[i].contains(query.as_str()));

        match found {
            Some(idx) => {
                self.history_search_index = Some(idx);
                self.command_buffer = history[idx].clone();
                self.command_cursor = self.command_buffer.chars().count();
                self.message.clear();
            }
            None => {
                self.message = format!("(reverse-i-search): no match for '{}'", query);
            }
        }
    }

    pub(crate) fn handle_search_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        changed: &mut bool,
    ) {
        // Ctrl-A / Ctrl-E: move cursor to start/end
        if ctrl && key_name == "a" {
            self.command_cursor = 0;
            return;
        }
        if ctrl && key_name == "e" {
            self.command_cursor = self.command_buffer.chars().count();
            return;
        }
        // Ctrl-K: kill to end of search query
        if ctrl && key_name == "k" {
            let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
            self.command_buffer.truncate(byte_off);
            if self.settings.incremental_search {
                self.perform_incremental_search();
            }
            return;
        }
        // Ctrl-V: paste from clipboard
        if ctrl && key_name == "v" {
            self.paste_clipboard_to_input();
            return;
        }
        match key_name {
            "Escape" => {
                // v/pat<Esc>: return to the visual sub-mode we came from
                // (selection anchor intact) instead of dropping to Normal.
                self.mode = self.visual_search_return.take().unwrap_or(Mode::Normal);
                self.command_buffer.clear();
                self.search_history_index = None;
                self.search_typing_buffer.clear();
                // Cancel any operator waiting on this search (d/pat<Esc>): a
                // pending count must not survive to leak into the next command.
                self.pending_operator = None;
                self.operator_count = None;

                // Restore cursor to original position (incremental search)
                if let Some(start_cursor) = self.search_start_cursor.take() {
                    self.view_mut().cursor = start_cursor;
                    // Clear search matches and query
                    self.search_matches.clear();
                    self.search_index = None;
                    self.search_query.clear();
                }
            }
            "Return" => {
                let visual_return = self.visual_search_return.take();
                self.mode = visual_return.unwrap_or(Mode::Normal);
                let query = self.command_buffer.clone();
                self.command_buffer.clear();

                // Restore the pre-search cursor so the submitted search starts
                // from where the user typed `/`, not from wherever incremental
                // search parked the cursor. `submit_search` then does all the
                // positioning (offset + `;` chaining + count), which keeps the
                // incsearch-on and incsearch-off paths identical.  Also doubles
                // as the operator's start position for `d/pat<CR>` etc.
                let mut operator_start = None;
                if let Some(start) = self.search_start_cursor.take() {
                    self.view_mut().cursor = start;
                    self.push_jump_location();
                    operator_start = Some(start);
                }

                if !query.is_empty() {
                    self.history.add_search(&query);
                    self.search_history_index = None;
                    self.search_typing_buffer.clear();

                    // Save session state
                    let _ = self.session.save();
                    let _ = self.history.save();
                }

                let count = self.search_pending_count.max(1);
                self.search_pending_count = 1;
                self.submit_search(&query, count);

                // d/pat<CR>, c/pat, y/pat: apply the armed operator over the
                // motion from the pre-search cursor to wherever the search
                // landed.  No match found → the operator fails (no-op), same
                // as Vim's "E486: Pattern not found" aborting the operator.
                if let Some(op) = self.pending_operator.take() {
                    if let Some(start) = operator_start {
                        if !self.search_matches.is_empty() {
                            self.apply_operator_over_search_motion(op, start, changed);
                        }
                    }
                }
            }
            "Up" => {
                // Cycle to previous search
                if self.history.search_history.is_empty() {
                    return;
                }

                // First Up press: save current typing
                if self.search_history_index.is_none() {
                    self.search_typing_buffer = self.command_buffer.clone();
                    self.search_history_index = Some(self.history.search_history.len() - 1);
                } else if let Some(idx) = self.search_history_index {
                    if idx > 0 {
                        self.search_history_index = Some(idx - 1);
                    }
                }

                // Load history entry
                if let Some(idx) = self.search_history_index {
                    if let Some(query) = self.history.search_history.get(idx) {
                        self.command_buffer = query.clone();
                        self.command_cursor = self.command_buffer.chars().count();
                    }
                }
            }
            "Down" => {
                // Cycle to next search (or back to typing buffer)
                if self.search_history_index.is_none() {
                    return;
                }

                let idx = self.search_history_index.unwrap();
                if idx + 1 >= self.history.search_history.len() {
                    // Reached end, restore typing buffer
                    self.command_buffer = self.search_typing_buffer.clone();
                    self.command_cursor = self.command_buffer.chars().count();
                    self.search_history_index = None;
                } else {
                    self.search_history_index = Some(idx + 1);
                    if let Some(query) = self.history.search_history.get(idx + 1) {
                        self.command_buffer = query.clone();
                        self.command_cursor = self.command_buffer.chars().count();
                    }
                }
            }
            "Left" => {
                if self.command_cursor > 0 {
                    self.command_cursor -= 1;
                }
            }
            "Right" => {
                let len = self.command_buffer.chars().count();
                if self.command_cursor < len {
                    self.command_cursor += 1;
                }
            }
            "Home" => {
                self.command_cursor = 0;
            }
            "End" => {
                self.command_cursor = self.command_buffer.chars().count();
            }
            "Delete" => {
                self.search_history_index = None;
                self.search_typing_buffer.clear();
                let len = self.command_buffer.chars().count();
                if self.command_cursor < len {
                    let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
                    let next_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor + 1);
                    self.command_buffer.drain(byte_off..next_off);
                    if self.settings.incremental_search {
                        self.perform_incremental_search();
                    }
                }
            }
            "BackSpace" => {
                // Reset history navigation when editing
                self.search_history_index = None;
                self.search_typing_buffer.clear();

                if self.command_cursor > 0 {
                    self.command_cursor -= 1;
                    let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
                    let next_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor + 1);
                    self.command_buffer.drain(byte_off..next_off);
                }
                if self.command_buffer.is_empty() {
                    self.mode = Mode::Normal;
                    // Restore cursor to original position
                    if let Some(start_cursor) = self.search_start_cursor.take() {
                        self.view_mut().cursor = start_cursor;
                        self.search_matches.clear();
                        self.search_index = None;
                        self.search_query.clear();
                    }
                } else if self.settings.incremental_search {
                    // Incremental search: update search as user types
                    self.perform_incremental_search();
                }
            }
            _ => {
                // Reset history navigation when typing
                self.search_history_index = None;
                self.search_typing_buffer.clear();

                if let Some(ch) = unicode {
                    if !ch.is_control() {
                        let byte_off = cmd_char_to_byte(&self.command_buffer, self.command_cursor);
                        self.command_buffer.insert(byte_off, ch);
                        self.command_cursor += 1;
                        // Incremental search: update search as user types
                        if self.settings.incremental_search {
                            self.perform_incremental_search();
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn handle_visual_key(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        changed: &mut bool,
    ) -> EngineAction {
        // Handle Escape to exit visual mode
        if key_name == "Escape" {
            self.mode = Mode::Normal;
            self.visual_anchor = None;
            self.visual_dollar = false;
            self.count = None; // Clear count on mode exit
            return EngineAction::None;
        }

        // Leader key in visual mode
        if self.leader_partial.is_some() {
            return self.handle_leader_key(unicode);
        }
        if !ctrl && self.pending_key.is_none() && unicode == Some(self.settings.leader) {
            self.leader_partial = Some(String::new());
            return EngineAction::None;
        }

        // Handle digit accumulation for count (same logic as normal mode)
        if let Some(ch) = unicode {
            if ch.is_ascii_digit() {
                let digit = ch.to_digit(10).unwrap() as usize;
                // Special case: '0' alone should NOT start count accumulation (reserved for column 0)
                // But '0' after a digit (like "10") should accumulate
                if digit == 0 && self.count.is_none() {
                    // Let '0' be handled as a motion command (go to column 0)
                } else {
                    // Accumulate digit into count
                    let current = self.count.unwrap_or(0);
                    let new_count = current * 10 + digit;
                    if new_count > 10000 {
                        self.message = "Count limited to 10,000".to_string();
                        self.count = Some(10000);
                    } else {
                        self.count = Some(new_count);
                    }
                    return EngineAction::None;
                }
            }
        }

        // Visual-mode <C-a> / <C-x>: increment every number in the selection by
        // the same amount (the `g` prefixed variants step by line — see the
        // `pending == 'g'` arm above).
        if ctrl && self.pending_key.is_none() && (key_name == "a" || key_name == "x") {
            let sign: i64 = if key_name == "a" { 1 } else { -1 };
            self.visual_addsub(sign, false, changed);
            return EngineAction::None;
        }

        // Handle Ctrl-V for visual block mode switching
        if ctrl && key_name == "v" {
            if self.mode == Mode::VisualBlock {
                // Exit to normal mode
                self.mode = Mode::Normal;
                self.visual_anchor = None;
                self.count = None;
            } else {
                // Switch to VisualBlock mode, preserve anchor
                self.mode = Mode::VisualBlock;
            }
            return EngineAction::None;
        }

        // Handle mode switching: v toggles to Visual, V toggles to VisualLine.
        // Skipped while a prefix key is pending, or the `v` of `gv` would
        // toggle Visual off instead of completing the command.
        if let Some(ch) = unicode.filter(|_| self.pending_key.is_none()) {
            match ch {
                'v' => {
                    if self.mode == Mode::Visual {
                        // Exit to normal mode
                        self.mode = Mode::Normal;
                        self.visual_anchor = None;
                        self.count = None; // Clear count on mode exit
                    } else {
                        // Switch to Visual mode, preserve anchor
                        self.mode = Mode::Visual;
                    }
                    return EngineAction::None;
                }
                'V' => {
                    if self.mode == Mode::VisualLine {
                        // Exit to normal mode
                        self.mode = Mode::Normal;
                        self.visual_anchor = None;
                        self.count = None; // Clear count on mode exit
                    } else {
                        // Switch to VisualLine mode, preserve anchor
                        self.mode = Mode::VisualLine;
                    }
                    return EngineAction::None;
                }
                _ => {}
            }
        }

        // Register selection: "x sets selected_register for next operation
        // Only trigger when no pending_key is active (i" / a" are text objects, not register)
        if !ctrl && unicode == Some('"') && self.pending_key.is_none() {
            self.pending_key = Some('"');
            return EngineAction::None;
        }

        // Handle text objects (iw, aw, i", a(, etc.) - set pending key
        // Skip when ctrl is held (Ctrl-A/Ctrl-I are not text objects)
        // Skip when pending_key is already set (e.g. "x register selection in progress)
        if !ctrl && self.pending_key.is_none() {
            if let Some(ch) = unicode {
                if ch == 'i' || ch == 'a' {
                    self.pending_key = Some(ch);
                    return EngineAction::None;
                }
            }
        }

        // Handle `` `{mark} `` — jump the cursor to the exact mark position,
        // extending the active Visual selection (the anchor is untouched).
        // Normal mode's backtick handling (the `pending == '`'` arm further
        // up in `handle_key`) only ever runs there; Visual mode fell through
        // to the catch-all and treated `` ` `` as a no-op, so `v\`ad` never
        // extended the selection.
        if !ctrl && self.pending_key.is_none() && unicode == Some('`') {
            self.pending_key = Some('`');
            return EngineAction::None;
        }

        // Handle operators: d (delete), y (yank), c (change), u (lowercase), U (uppercase)
        // Note: count is NOT applied to visual operators - they operate on the selection
        if let Some(ch) = unicode {
            match ch {
                'p' | 'P' if self.pending_key.is_none() => {
                    self.count = None;
                    self.paste_visual_selection(changed);
                    return EngineAction::None;
                }
                'd' | 'x' if !ctrl && self.pending_key.is_none() => {
                    self.count = None; // Clear count (not used for visual operators)
                    self.delete_visual_selection(changed);
                    return EngineAction::None;
                }
                'y' => {
                    self.count = None; // Clear count (not used for visual operators)
                    self.yank_visual_selection();
                    return EngineAction::None;
                }
                'c' | 's' if self.pending_key.is_none() => {
                    // `:h v_s` — `s` is a synonym for `c` in Visual mode.
                    self.count = None; // Clear count (not used for visual operators)
                    self.change_visual_selection(changed);
                    return EngineAction::None;
                }
                // Uppercase operators (`:h v_D`, `v_X`, `v_Y`, `v_C`, `v_S`,
                // `v_R`) act LINEWISE on the selected lines whatever the
                // current Visual mode is — except in Visual-Block, where `D`
                // and `C` instead extend the block to end-of-line.
                'D' | 'X' | 'Y' | 'C' | 'S' | 'R' if self.pending_key.is_none() => {
                    self.count = None;
                    if self.mode == Mode::VisualBlock && matches!(ch, 'D' | 'C' | 'X') {
                        self.visual_dollar = true;
                        if ch == 'C' {
                            self.change_visual_selection(changed);
                        } else {
                            self.delete_visual_selection(changed);
                        }
                    } else {
                        self.mode = Mode::VisualLine;
                        match ch {
                            'D' | 'X' => self.delete_visual_selection(changed),
                            'Y' => self.yank_visual_selection(),
                            _ => self.change_visual_selection(changed),
                        }
                    }
                    return EngineAction::None;
                }
                'u' if !ctrl && self.pending_key.is_none() => {
                    self.count = None; // Clear count (not used for visual operators)
                    self.lowercase_visual_selection(changed);
                    return EngineAction::None;
                }
                'U' if self.pending_key.is_none() => {
                    self.count = None; // Clear count (not used for visual operators)
                    self.uppercase_visual_selection(changed);
                    return EngineAction::None;
                }
                'J' if self.pending_key.is_none() => {
                    // Visual J: join all selected lines
                    self.count = None;
                    if let Some((start, end)) = self.get_visual_selection_range() {
                        let start_line = start.line;
                        let end_line = end.line;
                        let line_count = end_line - start_line + 1;
                        // Exit visual mode first
                        self.mode = Mode::Normal;
                        self.visual_anchor = None;
                        // Move cursor to start of selection, then join
                        self.view_mut().cursor.line = start_line;
                        self.view_mut().cursor.col = start.col;
                        if line_count > 1 {
                            self.join_lines(line_count, changed);
                        }
                    }
                    return EngineAction::None;
                }
                '>' | '<' => {
                    // Visual indent/dedent. A count is a SHIFT MULTIPLIER here,
                    // not a line count: `V3>` indents the selection by three
                    // 'shiftwidth's (`:h v_>`), it does not select 3 lines
                    // (#807 — the count used to be discarded entirely).
                    let shifts = self.take_count().max(1);
                    if self.mode == Mode::VisualBlock {
                        // A blockwise shift moves the BLOCK, not the line:
                        // `<C-v>j>` on `abc`/`def` from column 2 gives
                        // `a    bc`, inserting the shift at the block's left
                        // edge (`:h v_b_>`; #807).
                        self.block_shift(ch == '>', shifts, changed);
                        return EngineAction::None;
                    }
                    if let Some((start, end)) = self.get_visual_selection_range() {
                        let start_line = start.line;
                        let line_count = end.line - start_line + 1;
                        // Exit visual mode first
                        self.mode = Mode::Normal;
                        self.visual_anchor = None;
                        for _ in 0..shifts {
                            if ch == '>' {
                                self.indent_lines(start_line, line_count, changed, true);
                            } else {
                                self.dedent_lines(start_line, line_count, changed, true);
                            }
                        }
                        self.view_mut().cursor.line = start_line;
                    }
                    return EngineAction::None;
                }
                '=' if self.pending_key.is_none() => {
                    // Visual `=`: re-indent the selected lines (`:h v_=`).
                    self.count = None;
                    if let Some((start, end)) = self.get_visual_selection_range() {
                        let start_line = start.line;
                        let line_count = end.line - start_line + 1;
                        self.mode = Mode::Normal;
                        self.visual_anchor = None;
                        self.visual_dollar = false;
                        self.auto_indent_lines(start_line, line_count, changed);
                        self.move_cursor_to_first_non_blank(start_line);
                    }
                    return EngineAction::None;
                }
                '~' => {
                    // Visual toggle case
                    self.count = None;
                    self.transform_visual_selection(
                        |s| {
                            s.chars()
                                .map(|c| {
                                    if c.is_uppercase() {
                                        c.to_lowercase().next().unwrap_or(c)
                                    } else if c.is_lowercase() {
                                        c.to_uppercase().next().unwrap_or(c)
                                    } else {
                                        c
                                    }
                                })
                                .collect()
                        },
                        changed,
                    );
                    return EngineAction::None;
                }
                ':' => {
                    self.command_from_visual = Some(self.mode);
                    self.mode = Mode::Command;
                    self.command_buffer = "'<,'>".to_string();
                    self.command_cursor = self.command_buffer.chars().count();
                    self.count = None;
                    return EngineAction::None;
                }
                'o' => {
                    // o: swap cursor to other end of selection
                    self.count = None;
                    if let Some(anchor) = self.visual_anchor {
                        let cursor = self.view().cursor;
                        self.visual_anchor = Some(cursor);
                        self.view_mut().cursor = anchor;
                    }
                    return EngineAction::None;
                }
                'r' => {
                    // r{char}: replace all selected characters
                    self.pending_key = Some('r');
                    return EngineAction::None;
                }
                'O' => {
                    // O in VisualBlock: swap to opposite column corner
                    self.count = None;
                    if self.mode == Mode::VisualBlock {
                        if let Some(anchor) = self.visual_anchor {
                            let cursor_col = self.view().cursor.col;
                            let anchor_col = anchor.col;
                            self.view_mut().cursor.col = anchor_col;
                            self.visual_anchor = Some(Cursor {
                                line: anchor.line,
                                col: cursor_col,
                            });
                        }
                    } else {
                        // In Visual/VisualLine O is same as o
                        if let Some(anchor) = self.visual_anchor {
                            let cursor = self.view().cursor;
                            self.visual_anchor = Some(cursor);
                            self.view_mut().cursor = anchor;
                        }
                    }
                    return EngineAction::None;
                }
                'I' => {
                    // Visual block I: insert at left column of block on all lines
                    if self.mode == Mode::VisualBlock {
                        // `2I` repeats the typed text on every row.
                        self.insert_repeat_count = self.take_count().max(1);
                        if let Some(anchor) = self.visual_anchor {
                            let cursor = self.view().cursor;
                            let start_line = anchor.line.min(cursor.line);
                            let end_line = anchor.line.max(cursor.line);
                            let (left_col, _) = self.visual_block_cols();
                            // Store block info for applying on Escape
                            self.visual_block_insert_info = Some((
                                start_line,
                                end_line,
                                left_col,
                                false,
                                false,
                                Some(left_col),
                            ));
                            // Exit visual mode and enter insert at left col of first line
                            self.mode = Mode::Insert;
                            self.visual_anchor = None;
                            self.view_mut().cursor.line = start_line;
                            self.view_mut().cursor.col = left_col;
                            self.start_undo_group();
                            self.insert_text_buffer.clear();
                        }
                    } else {
                        // In Visual/VisualLine, I acts like normal I (go to first non-blank + insert)
                        self.count = None;
                        self.change_visual_selection(changed);
                    }
                    return EngineAction::None;
                }
                'A' => {
                    // Visual block A: append at right column of block on all lines.
                    // When the block was started with $, use each line's actual end
                    // instead of the captured column (Vim "virtual end" behaviour).
                    if self.mode == Mode::VisualBlock {
                        self.insert_repeat_count = self.take_count().max(1);
                        if let Some(anchor) = self.visual_anchor {
                            let cursor = self.view().cursor;
                            let start_line = anchor.line.min(cursor.line);
                            let end_line = anchor.line.max(cursor.line);
                            let virtual_end = self.visual_dollar;
                            let first_line_col = if virtual_end {
                                // Actual end of content (excluding trailing newline) of first line.
                                let line_len = self.buffer().line_len_chars(start_line);
                                let line_start = self.buffer().line_to_char(start_line);
                                if line_len > 0
                                    && self.buffer().content.char(line_start + line_len - 1) == '\n'
                                {
                                    line_len - 1
                                } else {
                                    line_len
                                }
                            } else {
                                self.visual_block_cols().1 + 1
                            };
                            self.visual_block_insert_info = Some((
                                start_line,
                                end_line,
                                first_line_col,
                                true,
                                virtual_end,
                                Some(self.visual_block_cols().0),
                            ));
                            // Exit visual mode and enter insert at the chosen col of first line
                            self.mode = Mode::Insert;
                            self.visual_anchor = None;
                            self.visual_dollar = false;
                            self.view_mut().cursor.line = start_line;
                            self.view_mut().cursor.col = first_line_col;
                            self.start_undo_group();
                            self.insert_text_buffer.clear();
                        }
                    } else {
                        // In Visual/VisualLine, A acts like normal A (go to end of line + insert)
                        self.count = None;
                        self.change_visual_selection(changed);
                    }
                    return EngineAction::None;
                }
                _ => {}
            }
        }

        // Handle navigation keys (extend selection)
        // These use the same movement logic as normal mode (fold-aware)
        if ctrl {
            match key_name {
                "d" => {
                    let count = self.take_count();
                    let half = self.viewport_lines() / 2;
                    let scroll_amount = half * count;
                    let max_line = self.buffer().len_lines().saturating_sub(1);
                    let cur = self.view().cursor.line;
                    let new_line = self.view().next_visible_line(cur, scroll_amount, max_line);
                    self.view_mut().cursor.line = new_line;
                    self.clamp_cursor_col();
                    return EngineAction::None;
                }
                "u" => {
                    let count = self.take_count();
                    let half = self.viewport_lines() / 2;
                    let scroll_amount = half * count;
                    let cur = self.view().cursor.line;
                    let new_line = self.view().prev_visible_line(cur, scroll_amount);
                    self.view_mut().cursor.line = new_line;
                    self.clamp_cursor_col();
                    return EngineAction::None;
                }
                "f" => {
                    let count = self.take_count();
                    let viewport = self.viewport_lines();
                    let scroll_amount = viewport * count;
                    let max_line = self.buffer().len_lines().saturating_sub(1);
                    let cur = self.view().cursor.line;
                    let new_line = self.view().next_visible_line(cur, scroll_amount, max_line);
                    self.view_mut().cursor.line = new_line;
                    self.clamp_cursor_col();
                    return EngineAction::None;
                }
                "b" => {
                    let count = self.take_count();
                    let viewport = self.viewport_lines();
                    let scroll_amount = viewport * count;
                    let cur = self.view().cursor.line;
                    let new_line = self.view().prev_visible_line(cur, scroll_amount);
                    self.view_mut().cursor.line = new_line;
                    self.clamp_cursor_col();
                    return EngineAction::None;
                }
                _ => {}
            }
        }

        // Handle multi-key sequences (gg, {, }, text objects, register selection)
        if let Some(pending) = self.pending_key.take() {
            if pending == '"' {
                // Register selection: "x (uppercase A-Z appends to lowercase).
                // See the Normal-mode `'"'` arm for the full register-name
                // rationale; `=` opens the expression-register prompt
                // the same way there, rather than silently leaving
                // `selected_register` set with no prompt ever shown (#806
                // review).
                if let Some(ch) = unicode {
                    if ch == '=' {
                        self.selected_register = Some('=');
                        self.expr_register_pending = Some((false, String::new()));
                    } else if ch.is_ascii_lowercase()
                        || ch.is_ascii_uppercase()
                        || ch.is_ascii_digit()
                        || ch == '"'
                        || ch == '+'
                        || ch == '*'
                        || ch == '_'
                        || ch == '.'
                        || ch == '/'
                        || ch == '%'
                        || ch == '#'
                        || ch == ':'
                        || ch == '-'
                    {
                        self.selected_register = Some(ch);
                    }
                }
                return EngineAction::None;
            }
            if pending == 'i' || pending == 'a' {
                // Text object selection
                if let Some(obj_type) = unicode {
                    let cursor = self.view().cursor;
                    let cursor_pos = self.buffer().line_to_char(cursor.line) + cursor.col;

                    let mut count = self.take_count().max(1);

                    // Paragraph objects have no "next occurrence" for the cursor
                    // to land on the way brackets/quotes do — re-finding `ip`
                    // from a cursor still inside the same paragraph returns the
                    // identical range, so the naive "always recompute from the
                    // cursor" approach below can't grow the selection. Vim's
                    // actual behaviour: pressing the same paragraph object again
                    // while the active Visual selection is *exactly* that
                    // object grows it — it pairs in the next block (blank run
                    // or paragraph), same as `find_paragraph_object`'s
                    // count>1 path already does for an explicit `2ip`/`2ap`.
                    // Detect that by walking `try_count` up while it keeps
                    // reproducing the current selection.
                    if obj_type == 'p' && count == 1 {
                        if let Some(anchor) = self.visual_anchor {
                            let anchor_pos = self.buffer().line_to_char(anchor.line) + anchor.col;
                            let (sel_lo, sel_hi_incl) = if anchor_pos <= cursor_pos {
                                (anchor_pos, cursor_pos)
                            } else {
                                (cursor_pos, anchor_pos)
                            };
                            let max_tries = self.buffer().len_lines().max(1);
                            let mut try_count = 1;
                            while try_count <= max_tries {
                                match self.find_paragraph_object(pending, cursor_pos, try_count) {
                                    Some((s, e)) if s == sel_lo && e == sel_hi_incl + 1 => {
                                        try_count += 1;
                                    }
                                    _ => break,
                                }
                            }
                            count = try_count;
                        }
                    }

                    if let Some((start_pos, end_pos)) =
                        self.find_text_object_range(pending, obj_type, cursor_pos, count)
                    {
                        // Set visual selection to the text object range
                        let start_line = self.buffer().content.char_to_line(start_pos);
                        let start_line_char = self.buffer().line_to_char(start_line);
                        let start_col = start_pos - start_line_char;

                        let end_line = self
                            .buffer()
                            .content
                            .char_to_line(end_pos.saturating_sub(1).max(start_pos));
                        let end_line_char = self.buffer().line_to_char(end_line);
                        let end_col = (end_pos - 1).saturating_sub(end_line_char);

                        self.visual_anchor = Some(Cursor {
                            line: start_line,
                            col: start_col,
                        });
                        self.view_mut().cursor.line = end_line;
                        self.view_mut().cursor.col = end_col;

                        // Switch to character visual mode for text objects
                        self.mode = Mode::Visual;
                    }
                }
                return EngineAction::None;
            } else if matches!(pending, 'f' | 'F' | 't' | 'T') {
                if let Some(target) = unicode {
                    let count = self.take_count();
                    for _ in 0..count {
                        if !self.find_char(pending, target) {
                            break;
                        }
                    }
                    self.last_find = Some((pending, target));
                }
                return EngineAction::None;
            } else if pending == '`' {
                // `` `{a-z|A-Z|`|.|<|>} ``: jump the cursor to the exact mark
                // position, extending the Visual selection (anchor unchanged).
                // Mirrors the Normal-mode `` ` `` resolution above but only
                // moves the cursor — Visual mode's own operators (`d`, `y`,
                // ...) apply to the resulting anchor..cursor span afterwards.
                if let Some(ch) = unicode {
                    let target: Option<(usize, usize)> = match ch {
                        '`' => self.last_jump_pos,
                        '.' => self.last_edit_pos,
                        '<' => self.visual_mark_start,
                        '>' => self.visual_mark_end,
                        _ if ch.is_ascii_lowercase() => {
                            let buffer_id = self.active_window().buffer_id;
                            self.marks
                                .get(&buffer_id)
                                .and_then(|m| m.get(&ch))
                                .map(|c| (c.line, c.col))
                        }
                        _ if ch.is_ascii_uppercase() => self
                            .global_marks
                            .get(&ch)
                            .map(|&(_, line, col)| (line, col)),
                        _ => None,
                    };
                    if let Some((target_line, target_col)) = target {
                        let max_line = self.buffer().len_lines().saturating_sub(1);
                        let target_line = target_line.min(max_line);
                        let target_col = target_col.min(self.buffer().line_len_chars(target_line));
                        self.view_mut().cursor.line = target_line;
                        self.view_mut().cursor.col = target_col;
                    } else {
                        self.message = format!("Mark `{}` not set", ch);
                    }
                }
                return EngineAction::None;
            } else if pending == 'r' {
                // r{char}: replace all selected characters with the given character.
                // <CR> has no `unicode` (it arrives as key_name "Return" with
                // unicode: None — see `press_special` in the conformance
                // harness and the Normal-mode `'r'` handler above). VisualBlock
                // special-cases it: instead of inserting a literal character,
                // each selected line is split into two at the block column
                // (`:h v_b_r`; #807, `vb:jr<CR>`). Char/line-wise Visual `r`
                // does NOT get that special-case — this was re-verified
                // empirically against the live nvim 0.12.5 oracle while fixing
                // #887 review feedback that assumed the opposite: running
                // `["abc"]` with `b` selected via `v` and `r<CR>` through
                // `nvim_buf_get_lines` returns a *single* line containing a
                // literal embedded `\r` byte (`"a\rc"`), not two lines split
                // on a real `\n` (`"a"`, `"c"`). So despite `:h v_r`'s "a line
                // break is inserted instead" wording, real Neovim's Visual `r`
                // does not actually split the line — it inserts the literal
                // carriage-return character, same as any other
                // single-character replacement. Do not change this to `'\n'`
                // without re-running the oracle; a prior review claimed `'\n'`
                // was required and was wrong (see PROBE_FILTER="v_r CR").
                if self.mode == Mode::VisualBlock && matches!(key_name, "Return" | "KP_Enter") {
                    self.replace_visual_block_with_newline(changed);
                } else if matches!(key_name, "Return" | "KP_Enter") {
                    self.replace_visual_selection('\r', changed);
                } else if let Some(replacement) = unicode {
                    self.replace_visual_selection(replacement, changed);
                }
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('g') {
                // gg in visual mode: with count, go to line N; without count, go to first line
                if let Some(count) = self.peek_count() {
                    self.count = None; // Consume count
                    let target_line = count.saturating_sub(1); // 1-indexed to 0-indexed
                    let max_line = self.buffer().len_lines().saturating_sub(1);
                    self.view_mut().cursor.line = target_line.min(max_line);
                } else {
                    self.view_mut().cursor.line = 0;
                }
                // Neovim's 'startofline' is off by default, so `gg` keeps the
                // column instead of snapping to 0 — `vggd` on `abc`/`def` from
                // (2,2) must leave `af`, not `f` (#807; the Normal-mode `gg`
                // was already fixed this way in #806).
                self.clamp_cursor_col();
                return EngineAction::None;
            } else if pending == 'g' && ctrl && (key_name == "a" || key_name == "x") {
                // g Ctrl-A / g Ctrl-X in visual mode: sequential increment/decrement
                let sign: i64 = if key_name == "a" { 1 } else { -1 };
                self.visual_addsub(sign, true, changed);
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('v') {
                // `gv` while already in Visual mode swaps to the PREVIOUS
                // selection (`:h gv`); before #807 it was Normal-mode only, so
                // `vl<Esc>$vgvd` deleted nothing.
                self.count = None;
                let cur_anchor = self.visual_anchor;
                let cur_cursor = self.view().cursor;
                let cur_mode = self.mode;
                if let (Some(a), Some(c)) = (self.last_visual_anchor, self.last_visual_cursor) {
                    self.mode = self.last_visual_mode;
                    self.visual_anchor = Some(a);
                    self.view_mut().cursor = c;
                    self.clamp_cursor_col();
                }
                self.last_visual_mode = cur_mode;
                self.last_visual_anchor = cur_anchor;
                self.last_visual_cursor = Some(cur_cursor);
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('J') {
                // Visual `gJ`: join the selected lines without inserting or
                // collapsing white space (`:h v_gJ`) — another row
                // VIM_COMPATIBILITY.md marked ✅ before it existed.
                self.count = None;
                if let Some((start, end)) = self.get_visual_selection_range() {
                    let line_count = end.line - start.line + 1;
                    self.mode = Mode::Normal;
                    self.visual_anchor = None;
                    self.visual_dollar = false;
                    self.view_mut().cursor.line = start.line;
                    self.view_mut().cursor.col = 0;
                    if line_count > 1 {
                        self.join_lines_no_space(line_count, changed);
                    }
                }
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('c') {
                // gc in visual mode: toggle comment on selected lines
                self.count = None;
                if let Some((start, end)) = self.get_visual_selection_range() {
                    let start_line = start.line + 1; // 1-indexed
                    let end_line = end.line + 1;
                    self.mode = Mode::Normal;
                    self.visual_anchor = None;
                    self.toggle_comment(start_line, end_line);
                    *changed = true;
                }
                return EngineAction::None;
            } else if pending == 'g' && (unicode == Some('q') || unicode == Some('w')) {
                // gq / gw in visual mode: format selected lines
                self.count = None;
                if let Some((start, end)) = self.get_visual_selection_range() {
                    let saved_cursor = self.view().cursor;
                    self.mode = Mode::Normal;
                    self.visual_anchor = None;
                    self.format_lines(start.line, end.line, changed);
                    if unicode == Some('w') {
                        self.view_mut().cursor = saved_cursor;
                        self.clamp_cursor_col();
                    }
                }
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('u') {
                // gu in visual mode: lowercase selection
                self.count = None;
                self.lowercase_visual_selection(changed);
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('U') {
                // gU in visual mode: uppercase selection
                self.count = None;
                self.uppercase_visual_selection(changed);
                return EngineAction::None;
            } else if pending == 'g' && unicode == Some('~') {
                // g~ in visual mode: toggle case of selection
                self.count = None;
                self.transform_visual_selection(
                    |s| {
                        s.chars()
                            .map(|c| {
                                if c.is_uppercase() {
                                    c.to_lowercase().next().unwrap_or(c)
                                } else if c.is_lowercase() {
                                    c.to_uppercase().next().unwrap_or(c)
                                } else {
                                    c
                                }
                            })
                            .collect()
                    },
                    changed,
                );
                return EngineAction::None;
            }
        }

        // Single-key navigation
        match unicode {
            Some('h') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_left_whichwrap('h');
                }
            }
            Some('j') => {
                let count = self.take_count();
                for _ in 0..count {
                    if !self.move_down() {
                        // Already at the last line: a macro/`:normal` playing
                        // this back must stop here (#806, "mac:recursive" —
                        // this is what makes a self-referential macro
                        // terminate at EOF instead of spinning forever).
                        self.command_failed = true;
                        break;
                    }
                }
            }
            Some('k') => {
                let count = self.take_count();
                for _ in 0..count {
                    if !self.move_up() {
                        self.command_failed = true;
                        break;
                    }
                }
            }
            Some('l') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_right_whichwrap('l');
                }
            }
            Some('w') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_word_forward();
                }
            }
            Some('b') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_word_backward();
                }
            }
            Some('e') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_word_end();
                }
            }
            Some('0') => {
                self.view_mut().cursor.col = 0;
                self.visual_dollar = false;
            }
            Some('^') => {
                // `^` in Visual mode — moves to the first non-blank character of the line.
                let line = self.view().cursor.line;
                self.view_mut().cursor.col = self.first_non_blank_col(line);
                self.visual_dollar = false;
            }
            Some('f') | Some('F') | Some('t') | Some('T') => {
                // Character find motions extend the selection; the target
                // character is inclusive for `f`/`F` (#807, `vis:vf,d`).
                self.pending_key = unicode;
                self.visual_dollar = false;
            }
            Some(';') | Some(',') => {
                let count = self.take_count();
                let reverse = unicode == Some(',');
                for _ in 0..count {
                    self.repeat_find(reverse);
                }
            }
            Some('$') => {
                let line = self.view().cursor.line;
                self.view_mut().cursor.col = self.get_max_cursor_col(line);
                self.visual_dollar = true;
            }
            Some('g') => {
                self.pending_key = Some('g');
                self.visual_dollar = false;
            }
            Some('G') => {
                let last_line = self.buffer().len_lines().saturating_sub(1);
                self.view_mut().cursor.line = last_line;
                self.clamp_cursor_col();
            }
            Some('{') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_paragraph_backward();
                }
            }
            Some('}') => {
                let count = self.take_count();
                for _ in 0..count {
                    self.move_paragraph_forward();
                }
            }
            Some('%') => {
                self.move_to_matching_bracket();
            }
            Some('/') | Some('?') => {
                // v/pat<CR>, V/pat<CR>: enter Search mode, returning to this
                // visual sub-mode (selection anchor intact) once resolved.
                let count = self.take_count();
                self.visual_search_return = Some(self.mode);
                self.mode = Mode::Search;
                self.command_buffer.clear();
                self.command_cursor = 0;
                self.search_direction = if unicode == Some('/') {
                    SearchDirection::Forward
                } else {
                    SearchDirection::Backward
                };
                self.search_start_cursor = Some(self.view().cursor);
                self.search_pending_count = count;
            }
            Some('n') | Some('N') => {
                // vn/vN: extend the selection by repeating the last search.
                let count = self.take_count();
                let forward = unicode == Some('n');
                for _ in 0..count {
                    let go_forward = if forward {
                        self.search_direction == SearchDirection::Forward
                    } else {
                        self.search_direction != SearchDirection::Forward
                    };
                    if go_forward {
                        self.search_next();
                    } else {
                        self.search_prev();
                    }
                }
            }
            _ => match key_name {
                "Left" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_left_whichwrap('<');
                    }
                }
                "Down" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_down();
                    }
                }
                "Up" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_up();
                    }
                }
                "Right" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_right_whichwrap('>');
                    }
                }
                // `:h 'whichwrap'`: `<BS>`/`<Space>` as motions in Visual
                // mode too, same `b`/`s` tokens as the Normal-mode arms
                // above (#1206 review — these were still silent no-ops
                // here after the Normal-mode arms landed).
                "BackSpace" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_left_whichwrap('b');
                    }
                }
                "space" | "Space" => {
                    let count = self.take_count();
                    for _ in 0..count {
                        self.move_right_whichwrap('s');
                    }
                }
                "Home" => self.view_mut().cursor.col = 0,
                "End" => {
                    let line = self.view().cursor.line;
                    self.view_mut().cursor.col = self.get_max_cursor_col(line);
                }
                _ => {}
            },
        }

        // Try plugin visual-mode keymaps as a fallback
        self.plugin_run_keymap("v", key_name);
        EngineAction::None
    }
}

// ─── Additional methods (extracted from mod.rs) ─────────────────────────

impl Engine {
    // =======================================================================
    // Repeat command (.)
    // =======================================================================

    /// Repeat the last dot-repeatable command (`.`).
    ///
    /// Unlike the old design (which reified a closed `ChangeOp`/`Motion` enum
    /// and replayed *inserted text*), this replays the *recorded keystrokes*
    /// of the last repeatable command through the same `handle_key` dispatcher
    /// that produced it — see `record_dot_keystroke`/`finalize_dot_recording`
    /// for how `last_dot_keys`/`last_dot_count` get set. Re-running the actual
    /// keys re-derives the motion's extent live (at the new cursor position),
    /// which is what lets this handle operator+motion, text objects, visual
    /// operators, and insert-family commands uniformly, without per-command
    /// replay logic.
    ///
    /// `override_count`, when `Some`, is the count given directly to `.`
    /// (e.g. the `2` in `2.`) and *replaces* the count the original command
    /// used, per `:h .`.
    pub(crate) fn repeat_last_change(&mut self, override_count: Option<usize>, changed: &mut bool) {
        let Some(keys) = self.last_dot_keys.clone() else {
            return; // Nothing to repeat.
        };

        // `:h redo-register`: repeating a numbered-register paste ("1p, "2p, …)
        // advances to the next register each time `.` is pressed.
        let keys = Self::bump_numbered_register(&keys);

        let effective_count = override_count.or(self.last_dot_count);
        let mut replay = String::new();
        if let Some(n) = effective_count {
            replay.push_str(&n.to_string());
        }
        replay.push_str(&keys);

        let pre_undo_len = self.active_buffer_state().undo_commit_count();
        self.replay_dot_keys(&replay);
        *changed = self.active_buffer_state().undo_commit_count() != pre_undo_len;
    }

    /// `:h redo-register`: `"1p . .` pastes register 1, then 2, then 3, …
    /// Only applies to a *numbered* register (1-9) used with `p`/`P`.
    fn bump_numbered_register(keys: &str) -> String {
        let mut chars: Vec<char> = keys.chars().collect();
        if chars.len() >= 3
            && chars[0] == '"'
            && chars[1].is_ascii_digit()
            && chars[1] != '9'
            && matches!(chars[2], 'p' | 'P')
        {
            let d = chars[1].to_digit(10).unwrap();
            chars[1] = std::char::from_digit(d + 1, 10).unwrap();
        }
        chars.into_iter().collect()
    }

    /// Prefix of the replay token that stands for a bulk paste. Shared by
    /// dot-repeat (`dot_scratch`/`last_dot_keys`) and macro recording
    /// (`recording_buffer`/`macro_playback_queue`) — both record the
    /// keystrokes that produced a change and both need a stand-in for a
    /// paste, which edits the buffer directly instead of going through
    /// `handle_key`.
    const PASTE_TOKEN: &'static str = "<Paste:";

    /// Encode `text` as one `<Paste:HEX>` token (the UTF-8 bytes of the text
    /// in lowercase hex, which keeps every character of the payload clear of
    /// the `<…>` key-notation grammar). `take_paste_token` turns it back into
    /// the original text.
    fn encode_paste_token(text: &str) -> String {
        let mut token = String::from(Self::PASTE_TOKEN);
        for b in text.bytes() {
            token.push_str(&format!("{b:02x}"));
        }
        token.push('>');
        token
    }

    /// Fold a bulk paste into the in-progress dot-repeat candidate. See
    /// `encode_paste_token`; `replay_dot_keys` turns the token back into a
    /// `paste_in_insert_mode` call.
    fn record_dot_paste(&mut self, text: &str) {
        self.dot_scratch
            .extend(Self::encode_paste_token(text).chars());
        self.dot_scratch_any_change = true;
    }

    /// If `queue` starts with a `<Paste:HEX>` token, consume it and return the
    /// pasted text. Used by dot-repeat replay (`replay_dot_keys`) and by
    /// macro playback (`advance_macro_playback`, `drain_macro_queue`).
    fn take_paste_token(queue: &mut VecDeque<char>) -> Option<String> {
        let prefix: Vec<char> = Self::PASTE_TOKEN.chars().collect();
        if queue.len() < prefix.len() || !queue.iter().zip(&prefix).all(|(a, b)| a == b) {
            return None;
        }
        let end = queue.iter().position(|&c| c == '>')?;
        let hex: String = queue
            .iter()
            .skip(prefix.len())
            .take(end - prefix.len())
            .collect();
        let bytes: Option<Vec<u8>> = hex
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect();
        let text = String::from_utf8(bytes?).ok()?;
        queue.drain(..=end);
        Some(text)
    }

    /// Feed an encoded key-notation string (same alphabet as macro
    /// recording/playback) through `handle_key`, one decoded keystroke at a
    /// time. Used by `.` to replay a recorded command. Unlike macro playback
    /// (`macro_playback_queue`/`advance_macro_playback`), this runs
    /// synchronously to completion against a private queue, so it can't
    /// interleave with — or be mistaken for — an in-progress macro recording
    /// or playback.
    pub(crate) fn replay_dot_keys(&mut self, keys: &str) {
        // A macro records the keys the *user* typed. `.` is one such key, and
        // `handle_key` has already appended it to `recording_buffer` by the
        // time we get here — so the keys this replay synthesizes must not be
        // appended as well, or `qax.jq` records `x.xj` instead of `x.j` and
        // `@a` then performs one edit too many.
        let saved_recording = self.macro_recording.take();
        let mut queue: VecDeque<char> = keys.chars().collect();
        loop {
            if let Some(text) = Self::take_paste_token(&mut queue) {
                self.paste_in_insert_mode(&text);
                continue;
            }
            let Some((key_name, unicode, ctrl, consume)) = self.decode_key_from_queue(&queue)
            else {
                break;
            };
            for _ in 0..consume {
                queue.pop_front();
            }
            self.macro_recursion_depth += 1;
            self.handle_key(&key_name, unicode, ctrl);
            self.macro_recursion_depth -= 1;
            if self.macro_recursion_depth >= MAX_MACRO_RECURSION {
                break;
            }
        }
        // Only restore if the replay didn't itself start a recording (it
        // cannot in practice — `q` is not dot-repeatable — but never clobber
        // live state on the way out).
        if self.macro_recording.is_none() {
            self.macro_recording = saved_recording;
        }
    }

    /// True when we're at a point where a brand-new dot-repeatable command
    /// could start: Normal mode, and no operator/motion/text-object/register
    /// prefix is still waiting on more keys.
    pub(crate) fn is_dot_repeat_neutral(&self) -> bool {
        self.mode == Mode::Normal
            && self.pending_key.is_none()
            && self.pending_operator.is_none()
            && self.pending_find_operator.is_none()
            && self.pending_text_object.is_none()
    }

    /// Fold one dispatched keystroke into the in-progress dot-repeat
    /// candidate, called after every keystroke that isn't excluded outright
    /// (Command/Search mode, or the `.` trigger itself — see the call site in
    /// `handle_key`).
    ///
    /// The candidate spans from the first keystroke that leaves a "neutral"
    /// state (see `is_dot_repeat_neutral`) through the next return to
    /// neutral. At that point it's either finalized as the new `.` target (if
    /// any keystroke in the span produced an undo-tracked edit) or discarded
    /// (if not — e.g. a bare motion, or an operator that got cancelled).
    ///
    /// A neutral keystroke that neither starts a command nor changes
    /// anything (a plain motion like `j`) is never buffered at all, *unless*
    /// it's a count digit — digits must be held so they can prefix whatever
    /// real command follows (`2dd`), and a bare `"`+register prefix must
    /// likewise be held (checked via `has_pending_prefix` below) since
    /// neither leaves any other trace once consumed.
    fn record_dot_keystroke(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        was_neutral: bool,
        did_change: bool,
    ) {
        let now_neutral = self.is_dot_repeat_neutral();

        // `@x` / `@@` / `@:` runs *other* keys; per `:h .` the repeat target is
        // whatever change those keys make, never the `@` command itself. For a
        // register macro that falls out for free (`play_macro` only queues the
        // keys, which are recorded when `macro_playback_queue` is later pumped
        // through `handle_key`), but `@:` re-runs the ex command inline — and
        // an ex command is not dot-repeatable at all — so `.` after `:d<CR>@:`
        // must not delete a third line. Drop the whole `@…` span.
        if self.pending_key == Some('@') {
            self.dot_skip_command = true;
        }
        if self.dot_skip_command {
            if now_neutral {
                self.dot_skip_command = false;
                self.dot_scratch.clear();
                self.dot_scratch_any_change = false;
            }
            return;
        }

        if was_neutral && self.dot_scratch.is_empty() && !did_change && now_neutral {
            let is_count_digit =
                unicode.map(|c| c.is_ascii_digit()).unwrap_or(false) && self.pending_key.is_none();
            if !is_count_digit {
                // A neutral no-op (plain cursor motion, etc.) — nothing to record.
                return;
            }
        }

        let encoded = self.encode_key_for_macro(key_name, unicode, ctrl);
        for ch in encoded.chars() {
            self.dot_scratch.push(ch);
        }
        self.dot_scratch_any_change |= did_change;

        if now_neutral {
            if self.dot_scratch_any_change {
                self.finalize_dot_recording();
            } else {
                // Back to neutral with nothing changed yet. Keep the buffer
                // alive only if there's a reason to believe a real command is
                // still coming (a count and/or register prefix was consumed
                // but not yet used) — otherwise this was a dead end (e.g. a
                // cancelled operator) and shouldn't leak into the future.
                let has_pending_prefix = self.count.is_some()
                    || self.operator_count.is_some()
                    || self.selected_register.is_some();
                if !has_pending_prefix {
                    self.dot_scratch.clear();
                }
            }
        }
    }

    /// A cursor key in Insert/Replace mode ends the insert for `.` purposes
    /// (`:h ins-special-special`): whatever was typed before it stays the
    /// repeat target if nothing is typed afterwards, and typing after it
    /// starts a new `i`-style insert that carries neither the count nor the
    /// command that opened the original insert.
    fn restart_dot_insert_at_cursor_key(&mut self) {
        if self.dot_scratch_any_change {
            self.dot_scratch.push('\x1b');
            self.finalize_dot_recording();
        }
        self.dot_scratch.clear();
        self.dot_scratch.push('i');
        self.dot_scratch_any_change = false;
    }

    /// Finalize `dot_scratch` as the new `.` target: split off a purely
    /// leading run of count digits (if any) into `last_dot_count` so `.` can
    /// override it independently, and store the rest as `last_dot_keys`.
    fn finalize_dot_recording(&mut self) {
        let raw: String = self.dot_scratch.drain(..).collect();
        self.dot_scratch_any_change = false;

        let digit_prefix_len = raw.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_prefix_len > 0 && digit_prefix_len < raw.chars().count() {
            let split_at = raw
                .char_indices()
                .nth(digit_prefix_len)
                .map(|(i, _)| i)
                .unwrap_or(raw.len());
            let (count_str, rest) = raw.split_at(split_at);
            if let Ok(n) = count_str.parse::<usize>() {
                self.last_dot_count = Some(n);
                self.last_dot_keys = Some(rest.to_string());
                return;
            }
        }
        self.last_dot_count = None;
        self.last_dot_keys = Some(raw);
    }

    /// Available commands for auto-completion
    pub(crate) fn available_commands() -> &'static [&'static str] {
        &[
            // File operations
            "w",
            "q",
            "q!",
            "wq",
            "wq!",
            "wa",
            "wqa",
            "qa",
            "qa!",
            "e ",
            "e!",
            "enew",
            // Buffers
            "bn",
            "bp",
            "bd",
            "b#",
            "ls",
            "buffers",
            "files",
            // Splits & tabs
            "split",
            "vsplit",
            "close",
            "only",
            "new",
            "wincmd ",
            "tabnew",
            "tabnext",
            "tabprev",
            "tabclose",
            "tabmove",
            // Search & replace
            "s/",
            "%s/",
            "noh",
            "nohlsearch",
            // Settings & config
            "set ",
            "config reload",
            "Settings",
            "Keymaps",
            "Keybindings",
            "Keybindings ",
            "colorscheme ",
            // Editor groups
            "EditorGroupSplit",
            "EditorGroupSplitDown",
            "EditorGroupClose",
            "EditorGroupFocus",
            "EditorGroupMoveTab",
            "egsp",
            "egspd",
            "egc",
            "egf",
            "egmt",
            // Netrw / file browser
            "Explore",
            "Ex",
            "Sexplore",
            "Sex",
            "Vexplore",
            "Vex",
            // Git
            "Gdiff",
            "Gd",
            "Gdiffsplit",
            "Gds",
            "Gstatus",
            "Gs",
            "Gadd",
            "Ga",
            "Gcommit",
            "Gc",
            "Gpush",
            "Gp",
            "Gblame",
            "Gb",
            "Ghs",
            "Ghunk",
            "Gpull",
            "Gfetch",
            "Gswitch",
            "GSwitch",
            "Gsw",
            "Gbranch",
            "GBranch",
            "GWorktreeAdd",
            "GWorktreeRemove",
            "DiffPeek",
            "DiffNext",
            "DiffPrev",
            "DiffToggleContext",
            // LSP
            "LspInfo",
            "LspRestart",
            "LspStop",
            "LspInstall",
            "Lformat",
            "Rename",
            "def",
            "refs",
            "hover",
            "LspImpl",
            "LspTypedef",
            "CodeAction",
            // Navigation
            "nextdiag",
            "prevdiag",
            "nexthunk",
            "prevhunk",
            "fuzzy",
            "sidebar",
            "palette",
            // DAP / Debug
            "DapInfo",
            "DapInstall",
            "DapCondition",
            "DapHitCondition",
            "DapLogMessage",
            "DapWatch",
            "DapBottomPanel",
            "DapEval",
            "DapExpand",
            "debug",
            "continue",
            "pause",
            "stop",
            "restart",
            "stepover",
            "stepin",
            "stepout",
            "brkpt",
            // Extensions
            "ExtInstall",
            "ExtList",
            "ExtEnable",
            "ExtDisable",
            "ExtRemove",
            "ExtRefresh",
            // Local history
            "LocalHistory",
            // Notifications
            "Notifications",
            "NotifyFocus",
            // AI
            "AI ",
            "AiClear",
            "AiMode",
            "AiConfig",
            "AiModel",
            "AiAgent",
            "AiSessions",
            "AiNew ",
            "AiNext",
            "AiPrev",
            "AiClose",
            "AiAttach ",
            "AiPasteImage",
            "AiReview",
            "AiRestore",
            "AiFollow",
            // Markdown
            "MarkdownPreview",
            "MdPreview",
            // Display / info
            "registers",
            "display",
            "marks",
            "jumps",
            "changes",
            "history",
            "echo ",
            // Diff
            "diffthis",
            "diffoff",
            "diffsplit",
            // Misc ex commands
            "sort",
            "terminal",
            "cd ",
            "make",
            "copen",
            "cn",
            "cp",
            "cc",
            "r ",
            "norm ",
            "Plugin",
            "map",
            "unmap",
        ]
    }

    /// All setting names recognized by `:set`.
    pub(crate) fn setting_names() -> &'static [&'static str] {
        &[
            // Boolean options (full names + aliases)
            "number",
            "nu",
            "relativenumber",
            "rnu",
            "expandtab",
            "et",
            "autoindent",
            "ai",
            "incsearch",
            "is",
            "lsp",
            "wrap",
            "hlsearch",
            "hls",
            "ignorecase",
            "ic",
            "smartcase",
            "scs",
            "startofline",
            "sol",
            "joinspaces",
            "js",
            "cursorline",
            "cul",
            "autoread",
            "ar",
            "splitbelow",
            "sb",
            "splitright",
            "spr",
            "ai_completions",
            "formatonsave",
            "fos",
            "showhiddenfiles",
            "shf",
            "swapfile",
            "breadcrumbs",
            "autohidepanels",
            // Value options
            "tabstop",
            "ts",
            "shiftwidth",
            "sw",
            "scrolloff",
            "so",
            "colorcolumn",
            "cc",
            "textwidth",
            "tw",
            "updatetime",
            "ut",
            "mode",
            "filetype",
            "ft",
        ]
    }

    /// Find completions for partial command, including argument completion.
    pub(crate) fn complete_command(&self, partial: &str) -> Vec<String> {
        if partial.is_empty() {
            return Vec::new();
        }

        // Check if we're completing an argument (text after a space)
        if let Some(space_pos) = partial.find(' ') {
            let cmd_prefix = &partial[..space_pos];
            let arg_partial = partial[space_pos + 1..].trim_start();

            return match cmd_prefix {
                "set" => {
                    // Complete setting names, including "no" prefixed variants
                    let mut results: Vec<String> = Self::setting_names()
                        .iter()
                        .filter(|name| name.starts_with(arg_partial))
                        .map(|name| format!("set {name}"))
                        .collect();
                    // Also offer "no" prefixed boolean disable variants
                    for name in Self::setting_names() {
                        let no_name = format!("no{name}");
                        if no_name.starts_with(arg_partial) && !arg_partial.is_empty() {
                            results.push(format!("set {no_name}"));
                        }
                    }
                    results.sort();
                    results.dedup();
                    results
                }
                "Keybindings" | "keybindings" => ["vim", "vscode"]
                    .iter()
                    .filter(|m| m.starts_with(arg_partial))
                    .map(|m| format!("Keybindings {m}"))
                    .collect(),
                // `:AiConfig <id> <value>` — complete the id
                // against declared config option ids/names first; once a
                // second space starts the value half, complete against
                // that specific option's declared values instead.
                "AiConfig" => {
                    if let Some(inner_space) = arg_partial.find(' ') {
                        let id_partial = &arg_partial[..inner_space];
                        let value_partial = arg_partial[inner_space + 1..].trim_start();
                        self.acp()
                            .config_options
                            .iter()
                            .find(|o| {
                                o.id.eq_ignore_ascii_case(id_partial)
                                    || o.name.eq_ignore_ascii_case(id_partial)
                            })
                            .map(|o| {
                                o.values
                                    .iter()
                                    .filter(|v| {
                                        v.id.starts_with(value_partial)
                                            || v.name.starts_with(value_partial)
                                    })
                                    .map(|v| format!("AiConfig {id_partial} {}", v.id))
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        self.acp()
                            .config_options
                            .iter()
                            .filter(|o| o.id.starts_with(arg_partial))
                            .map(|o| format!("AiConfig {}", o.id))
                            .collect()
                    }
                }
                // `:AiModel <name>` completes against the
                // `category: "model"` config option's declared values —
                // there is only ever one positional argument, unlike
                // `:AiConfig`.
                "AiModel" => self
                    .acp_model_option()
                    .map(|o| {
                        o.values
                            .iter()
                            .filter(|v| {
                                v.id.starts_with(arg_partial) || v.name.starts_with(arg_partial)
                            })
                            .map(|v| format!("AiModel {}", v.id))
                            .collect()
                    })
                    .unwrap_or_default(),
                "colorscheme" => {
                    // Complete theme names: built-ins plus their short aliases
                    let mut names = crate::core::settings::available_colorschemes();
                    names.extend([
                        "gruvbox".to_string(),
                        "tokyonight".to_string(),
                        "solarized".to_string(),
                        "vscode".to_string(),
                        "vscode-dark-classic".to_string(),
                        "dark+".to_string(),
                        "light+".to_string(),
                    ]);
                    names.extend(list_custom_theme_names());
                    names.sort();
                    names.dedup();
                    names
                        .into_iter()
                        .filter(|name| name.starts_with(arg_partial))
                        .map(|name| format!("colorscheme {name}"))
                        .collect()
                }
                _ => {
                    // For other commands with trailing space in available_commands,
                    // fall through to prefix matching
                    Self::available_commands()
                        .iter()
                        .filter(|cmd| cmd.starts_with(partial))
                        .map(|s| s.to_string())
                        .collect()
                }
            };
        }

        // First-word completion
        Self::available_commands()
            .iter()
            .filter(|cmd| cmd.starts_with(partial))
            .map(|s| s.to_string())
            .collect()
    }

    /// Find common prefix of strings
    pub(crate) fn find_common_prefix(strings: &[String]) -> String {
        if strings.is_empty() {
            return String::new();
        }

        let first = &strings[0];
        let mut common = String::new();

        for (i, ch) in first.chars().enumerate() {
            if strings.iter().all(|s| s.chars().nth(i) == Some(ch)) {
                common.push(ch);
            } else {
                break;
            }
        }

        common
    }

    // ─── User keymaps ────────────────────────────────────────────────────────

    /// Rebuild the parsed user_keymaps cache from settings.keymaps.
    /// Call after loading or changing settings. Expands the `<leader>`
    /// notation marker against `Settings::leader` here (rather than in the
    /// free-standing `parse_keymap_def`, which has no settings access), on
    /// both the lhs and any key-to-keys rhs.
    pub fn rebuild_user_keymaps(&mut self) {
        let leader = self.settings.leader.to_string();
        // A `vimcode.keymap.set` entry isn't derived from
        // `settings.keymaps` at all (load-time ones are merged in by
        // `Engine::set_plugin_manager`; runtime ones are pushed directly by
        // the immediate API) — rebuilding from settings alone would silently
        // drop every Lua keymap the moment anything calls this (`:nnoremap`,
        // `:unmap`, saving the Keymaps editor buffer, …). Carry them across.
        let lua_keymaps: Vec<UserKeymap> = self
            .user_keymaps
            .iter()
            .filter(|km| matches!(km.action, UserKeymapAction::Lua(_)))
            .cloned()
            .collect();
        self.user_keymaps = self
            .settings
            .keymaps
            .iter()
            .filter_map(|s| parse_keymap_def(s))
            .map(|mut km| {
                km.keys = expand_leader_tokens(km.keys, &leader);
                if let UserKeymapAction::Keys(rhs) = km.action {
                    km.action = UserKeymapAction::Keys(expand_leader_tokens(rhs, &leader));
                }
                km
            })
            .chain(lua_keymaps)
            .collect();
    }

    /// Modes active for user-keymap matching in the engine's current state.
    /// Multiple letters can be simultaneously active — Visual mode matches
    /// both `v` (vim's combined Visual+Select letter) and `x` (Visual-only),
    /// since vimcode has no separate Select mode to tell them apart. `o`
    /// (operator-pending) replaces `n` while an operator awaits its motion,
    /// matching vim: only o-mode maps (and built-in motions) apply then, not
    /// plain Normal-mode maps.
    fn active_keymap_modes(&self) -> &'static [&'static str] {
        if self.is_vscode_mode() {
            // VSCode mode has no modal distinction; "n" keymaps apply.
            return &["n"];
        }
        match self.mode {
            Mode::Normal => {
                if self.pending_operator.is_some()
                    || self.pending_find_operator.is_some()
                    || self.pending_text_object.is_some()
                {
                    &["o"]
                } else {
                    &["n"]
                }
            }
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock => &["v", "x"],
            Mode::Insert => &["i"],
            Mode::Command => &["c"],
            _ => &[],
        }
    }

    // ─── User abbreviations ─────────────────────────────────────────────────

    /// Rebuild the parsed user_abbrevs cache from settings.abbreviations.
    /// Call after loading or changing settings (mirrors `rebuild_user_keymaps`).
    pub fn rebuild_user_abbrevs(&mut self) {
        self.user_abbrevs = self
            .settings
            .abbreviations
            .iter()
            .filter_map(|s| parse_abbrev_def(s))
            .collect();
    }

    /// Attempt Vim abbreviation expansion in Insert mode (`:h abbreviations`).
    ///
    /// `trailing` is how many characters already sitting at the cursor should
    /// be left untouched and re-positioned after the replacement: `1` for a
    /// just-typed non-keyword trigger character (which is inserted first, and
    /// stays right after the expansion), `0` for `<Esc>`/`<CR>` — which
    /// trigger on the word itself, with nothing typed after it yet.
    ///
    /// Abbreviations never span a line break, so only the current line's text
    /// is considered (`:h abbreviations`). Multi-cursor inserts are not
    /// expanded — `mc_insert` bulk-inserts identical text at every cursor
    /// through a different path this hook does not see.
    ///
    /// Returns `true` if an expansion happened.
    pub(crate) fn try_expand_insert_abbrev(&mut self, trailing: usize) -> bool {
        if self.user_abbrevs.is_empty() || !self.view().extra_cursors.is_empty() {
            return false;
        }
        let line = self.view().cursor.line;
        let col = self.view().cursor.col;
        if col < trailing {
            return false;
        }
        let check_col = col - trailing;
        let line_text: Vec<char> = self
            .buffer()
            .content
            .line(line)
            .chars()
            .take(check_col)
            .collect();
        let Some((lhs_len, rhs)) = find_abbrev_match(&self.user_abbrevs, &line_text, "i")
            .map(|(len, rhs)| (len, rhs.to_string()))
        else {
            return false;
        };
        let line_start = self.buffer().line_to_char(line);
        let match_end = line_start + check_col;
        let match_start = match_end - lhs_len;
        self.delete_with_undo(match_start, match_end);
        self.insert_with_undo(match_start, &rhs);
        let new_check_col = check_col - lhs_len + rhs.chars().count();
        self.view_mut().cursor.col = new_check_col + trailing;
        true
    }

    /// Attempt Vim abbreviation expansion on the command line (`:h
    /// abbreviations`, `c`-mode: `:cabbrev`/`:abbreviate`). Same `trailing`
    /// convention as [`Engine::try_expand_insert_abbrev`] — `1` for a
    /// just-typed non-keyword trigger character, `0` for `<CR>` (the command
    /// about to run).
    ///
    /// Returns `true` if an expansion happened.
    pub(crate) fn try_expand_command_abbrev(&mut self, trailing: usize) -> bool {
        if self.user_abbrevs.is_empty() {
            return false;
        }
        let full: Vec<char> = self.command_buffer.chars().collect();
        if self.command_cursor < trailing || self.command_cursor > full.len() {
            return false;
        }
        let check_col = self.command_cursor - trailing;
        let prefix = &full[..check_col];
        let Some((lhs_len, rhs)) = find_abbrev_match(&self.user_abbrevs, prefix, "c")
            .map(|(len, rhs)| (len, rhs.to_string()))
        else {
            return false;
        };
        let match_start = check_col - lhs_len;
        let mut new_full: Vec<char> = Vec::with_capacity(full.len() + rhs.chars().count());
        new_full.extend_from_slice(&full[..match_start]);
        new_full.extend(rhs.chars());
        new_full.extend_from_slice(&full[check_col..]);
        self.command_cursor = match_start + rhs.chars().count() + trailing;
        self.command_buffer = new_full.into_iter().collect();
        true
    }

    /// Check user keymaps for the current keypress. Returns `Some(action)` if
    /// an exact match was found, `None` to fall through to built-in handling.
    /// Handles multi-key sequences by buffering keypresses.
    pub(crate) fn try_user_keymap(
        &mut self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
        changed: &mut bool,
    ) -> Option<EngineAction> {
        if self.keymap_replaying || self.user_keymaps.is_empty() {
            return None;
        }

        let active_modes = self.active_keymap_modes();
        if active_modes.is_empty() {
            return None;
        }

        let encoded = encode_keypress(key_name, unicode, ctrl);
        self.keymap_buf.push(encoded);

        let mut exact_match: Option<(UserKeymapAction, bool)> = None;
        let mut has_prefix = false;

        let active_buffer = self.active_buffer_id();
        for km in &self.user_keymaps {
            if !active_modes.contains(&km.mode.as_str()) {
                continue;
            }
            // A buffer-local Lua keymap (`vimcode.keymap.set(..., {buffer
            // = handle})`) only matches while that buffer is active.
            if km.buffer.is_some_and(|b| b != active_buffer) {
                continue;
            }
            if km.keys == self.keymap_buf {
                exact_match = Some((km.action.clone(), km.noremap));
            } else if km.keys.len() > self.keymap_buf.len()
                && km.keys[..self.keymap_buf.len()] == self.keymap_buf[..]
            {
                has_prefix = true;
            }
        }

        if let Some((action, noremap)) = exact_match {
            self.keymap_buf.clear();
            self.keymap_buf_deadline = None;
            let explicit_count = self.peek_count();
            let count = self.take_count();
            *changed = true;
            return Some(match action {
                UserKeymapAction::Ex(cmd) => {
                    // Substitute {count} in the action, or append count as argument
                    let cmd = if cmd.contains("{count}") {
                        cmd.replace("{count}", &count.to_string())
                    } else if count > 1 {
                        format!("{cmd} {count}")
                    } else {
                        cmd
                    };
                    self.execute_command(&cmd)
                }
                UserKeymapAction::Keys(rhs) => {
                    // A count typed before a key-to-keys mapping is inserted before
                    // the rhs's own keys, not used to repeat the whole rhs — `nnoremap X dw`
                    // + `3X` types "3dw", so the built-in count+operator handling
                    // (not this code) consumes it.
                    let mut feed: Vec<String> = Vec::new();
                    if let Some(n) = explicit_count {
                        feed.extend(n.to_string().chars().map(|c| c.to_string()));
                    }
                    feed.extend(rhs);
                    self.feed_keymap_rhs(&feed, noremap)
                }
                UserKeymapAction::Lua(id) => self.dispatch_lua_keymap(id),
            });
        }

        if has_prefix {
            // More keys needed — consume this keypress. Arm/refresh the
            // 'timeoutlen' deadline: each keystroke that extends an
            // still-ambiguous buffer gets its own full 'timeoutlen' window,
            // matching Vim's behavior. `0` means "no timed wait" — leave
            // `keymap_buf_deadline` unset so `tick_keymap_timeout` never fires
            // and the buffer only resolves on the next keystroke.
            self.keymap_buf_deadline = (self.settings.timeoutlen > 0).then(|| {
                std::time::Instant::now()
                    + std::time::Duration::from_millis(self.settings.timeoutlen as u64)
            });
            return Some(EngineAction::None);
        }

        // No match and no prefix. Replay buffered keys.
        self.keymap_buf_deadline = None;
        let buf: Vec<String> = std::mem::take(&mut self.keymap_buf);
        self.replay_keymap_buf(buf)
    }

    /// Resolve a single keypress through the same `self.user_keymaps` table
    /// [`Self::try_user_keymap`] consults, into the Ctrl-W window-navigation
    /// direction it's bound to, if any: `'h'` for a mapping whose rhs is
    /// `<C-w>h`/`<C-w><Left>` or `:wincmd h`, `'l'` for `<C-w>l`/`<C-w><Right>`
    /// or `:wincmd l`. `None` if the key has no such mapping.
    ///
    /// Lets a remapped key such as `<C-h>` (after `nnoremap <C-h> <C-w>h`)
    /// drive the activity bar toolbar/sidebar panel chord through the exact
    /// same direction logic as the literal keys — the sidebar/toolbar chord
    /// routing never needs a direction table of its own.
    ///
    /// Only resolves a *direct* one-level mapping: no recursive rhs
    /// expansion, no multi-key buffering. The caller (the sidebar/toolbar
    /// chord) handles one already-focused keypress at a time, not a
    /// Vim-style ambiguous-prefix wait.
    pub(crate) fn resolve_wincmd_keymap_direction(
        &self,
        key_name: &str,
        unicode: Option<char>,
        ctrl: bool,
    ) -> Option<char> {
        if self.keymap_replaying || self.user_keymaps.is_empty() {
            return None;
        }
        let active_modes = self.active_keymap_modes();
        if active_modes.is_empty() {
            return None;
        }
        let encoded = encode_keypress(key_name, unicode, ctrl);
        let active_buffer = self.active_buffer_id();
        for km in &self.user_keymaps {
            if !active_modes.contains(&km.mode.as_str()) {
                continue;
            }
            if km.buffer.is_some_and(|b| b != active_buffer) {
                continue;
            }
            if km.keys.len() != 1 || km.keys[0] != encoded {
                continue;
            }
            let direction = match &km.action {
                UserKeymapAction::Keys(rhs) if rhs.len() == 2 && rhs[0] == "<C-w>" => {
                    match rhs[1].as_str() {
                        "h" | "<Left>" => Some('h'),
                        "l" | "<Right>" => Some('l'),
                        _ => None,
                    }
                }
                UserKeymapAction::Ex(cmd) => match cmd.trim() {
                    "wincmd h" => Some('h'),
                    "wincmd l" => Some('l'),
                    _ => None,
                },
                _ => None,
            };
            if direction.is_some() {
                return direction;
            }
        }
        None
    }

    /// Replay a buffered (encoded) keypress sequence that turned out not to
    /// match any user keymap because the *next* keystroke ruled it out
    /// (`try_user_keymap`'s own fallthrough — not used by
    /// [`Self::tick_keymap_timeout`], which has no such live keystroke and
    /// so dispatches unconditionally, including a 1-key buffer, instead).
    /// A single buffered key with no match is left alone here — the
    /// still-in-progress `handle_key` call for that same keystroke falls
    /// through to built-in handling for it rather than this re-dispatching
    /// it, since a lone key can't have been "replayed" from anywhere.
    fn replay_keymap_buf(&mut self, buf: Vec<String>) -> Option<EngineAction> {
        if buf.len() <= 1 {
            return None;
        }
        self.keymap_replaying = true;
        let mut last_action = EngineAction::None;
        for encoded_key in buf {
            let (rk_name, rk_unicode, rk_ctrl) = decode_keypress(&encoded_key);
            last_action = self.handle_key(&rk_name, rk_unicode, rk_ctrl);
        }
        self.keymap_replaying = false;
        Some(last_action)
    }

    /// Idle-tick companion to [`Self::try_user_keymap`]: if a keypress
    /// buffer has been sitting as an unresolved mapping prefix for
    /// `'timeoutlen'` ms with no further keystroke, give up waiting and
    /// dispatch it as the individual keys it contains.
    ///
    /// Unlike [`Self::replay_keymap_buf`] (used when a *keystroke* proves
    /// the buffer has no match), a 1-key buffer here gets dispatched too:
    /// there is no live keystroke left to fall through on, and a 1-key
    /// buffer is the *common* case (typing the first key of a 2-key mapping
    /// and then pausing) — dropping it would silently eat that keystroke
    /// instead of letting it act as the plain key it is.
    /// Returns `true` if a redraw is needed.
    pub fn tick_keymap_timeout(&mut self) -> bool {
        let Some(deadline) = self.keymap_buf_deadline else {
            return false;
        };
        if std::time::Instant::now() < deadline {
            return false;
        }
        self.keymap_buf_deadline = None;
        let buf: Vec<String> = std::mem::take(&mut self.keymap_buf);
        if buf.is_empty() {
            return false;
        }
        self.keymap_replaying = true;
        for encoded_key in buf {
            let (rk_name, rk_unicode, rk_ctrl) = decode_keypress(&encoded_key);
            self.handle_key(&rk_name, rk_unicode, rk_ctrl);
        }
        self.keymap_replaying = false;
        // `EngineAction::None` is also the return value for most ordinary,
        // state-changing key handling (not just genuine no-ops), so it
        // can't distinguish "changed something" here — always report a
        // redraw when a replay actually ran, same as the live-keystroke
        // path (`try_user_keymap`'s caller sets `*changed = true`
        // unconditionally once it decides to replay).
        true
    }

    /// Feed a key-to-keys mapping's rhs back through `handle_key`.
    ///
    /// A `noremap` mapping's rhs is taken literally and never re-expanded —
    /// that's what `noremap` means — so this just replays it.
    ///
    /// A `map`-family (recursive) mapping's rhs can itself contain lhs text
    /// that matches *another* user keymap, which vim expands too (up to
    /// `maxmapdepth`). A cycle (`nmap a b` + `nmap b a`) must eventually stop
    /// with `E223: recursive mapping` rather than hang. Earlier versions of
    /// this expanded recursively by calling `handle_key` → `try_user_keymap`
    /// → `feed_keymap_rhs` again for each nested mapping — one Rust stack
    /// frame per expansion level, which overflowed the thread's real stack on
    /// a cyclic map (`handle_key` is a large function) *before* any depth
    /// counter got a chance to fire. This instead resolves the whole chain
    /// with an explicit work queue in a loop, so [`MAXMAPDEPTH`] expansions
    /// cost one stack frame total, not 1000.
    fn feed_keymap_rhs(&mut self, rhs: &[String], top_noremap: bool) -> EngineAction {
        if top_noremap {
            return self.replay_keys_literal(rhs);
        }

        let mut queue: std::collections::VecDeque<String> = rhs.iter().cloned().collect();
        let mut last = EngineAction::None;
        let mut expansions = 0usize;

        while let Some(first) = queue.front().cloned() {
            let active_modes = self.active_keymap_modes();
            let active_buffer = self.active_buffer_id();
            let mut best: Option<(usize, UserKeymapAction, bool)> = None;
            if !active_modes.is_empty() {
                for km in &self.user_keymaps {
                    if !active_modes.contains(&km.mode.as_str()) {
                        continue;
                    }
                    if km.buffer.is_some_and(|b| b != active_buffer) {
                        continue;
                    }
                    if km.keys.is_empty() || km.keys.len() > queue.len() {
                        continue; // not enough lookahead to ever match
                    }
                    if queue.iter().take(km.keys.len()).eq(km.keys.iter()) {
                        let better = best.as_ref().is_none_or(|(len, _, _)| km.keys.len() > *len);
                        if better {
                            best = Some((km.keys.len(), km.action.clone(), km.noremap));
                        }
                    }
                }
            }

            let Some((len, action, noremap)) = best else {
                // No mapping matches at this position — dispatch exactly one
                // token literally and move on.
                queue.pop_front();
                last = self.replay_keys_literal(std::slice::from_ref(&first));
                continue;
            };

            for _ in 0..len {
                queue.pop_front();
            }
            expansions += 1;
            if expansions > MAXMAPDEPTH {
                self.message = "E223: recursive mapping".to_string();
                return EngineAction::None;
            }
            match action {
                UserKeymapAction::Ex(cmd) => {
                    last = self.execute_command(&cmd);
                }
                UserKeymapAction::Keys(sub_rhs) => {
                    if noremap {
                        last = self.replay_keys_literal(&sub_rhs);
                    } else {
                        // Push the expansion back onto the front of the queue
                        // so it's resolved (and can itself be expanded
                        // further) before anything already queued after it.
                        for tok in sub_rhs.into_iter().rev() {
                            queue.push_front(tok);
                        }
                    }
                }
                UserKeymapAction::Lua(id) => {
                    last = self.dispatch_lua_keymap(id);
                }
            }
        }
        last
    }

    /// Invoke a Lua keymap registered via `vimcode.keymap.set`,
    /// identified by its `UserKeymapAction::Lua` id. Applies whatever the
    /// callback did through the queued/immediate plugin APIs, then — for an
    /// `expr` map whose callback returned a string — feeds that string back
    /// through the normal key path (literally, like a `noremap` `Keys` rhs;
    /// an expr map has no notion of "recursive" expansion).
    fn dispatch_lua_keymap(&mut self, id: u64) -> EngineAction {
        if !self.can_dispatch_to_plugins() {
            return EngineAction::None;
        }
        let ctx = self.make_plugin_ctx(false);
        let Some((expr_result, ctx)) = self.with_plugin_dispatch(|pm| pm.call_lua_keymap(id, ctx))
        else {
            return EngineAction::None;
        };
        self.apply_plugin_ctx(ctx);
        match expr_result {
            Some(feed) if !feed.is_empty() => {
                let toks = parse_key_sequence(&feed);
                self.replay_keys_literal(&toks)
            }
            _ => EngineAction::None,
        }
    }

    /// Replay a fixed list of already-resolved keys through `handle_key` with
    /// user-keymap matching disabled, so none of them can be re-expanded —
    /// used both for a `noremap` rhs (never expands, by definition) and for a
    /// single token `feed_keymap_rhs` has already decided has no mapping
    /// match (dispatching it through `handle_key` normally would run
    /// `try_user_keymap`'s own prefix-buffering on it a second time, against
    /// `self.keymap_buf` state that belongs to live typing, not this replay).
    fn replay_keys_literal(&mut self, toks: &[String]) -> EngineAction {
        let was_replaying = self.keymap_replaying;
        self.keymap_replaying = true;
        let mut last = EngineAction::None;
        for tok in toks {
            let (name, uni, ctrl) = decode_keypress(tok);
            last = self.handle_key(&name, uni, ctrl);
        }
        self.keymap_replaying = was_replaying;
        last
    }

    /// Try to run a named plugin command. Returns `true` if the command was found.
    ///
    /// Returns `false` when called from inside a plugin callback — a command
    /// dispatch must answer synchronously, and Lua cannot be re-entered while
    /// the engine is loaned to it.
    pub fn plugin_run_command(&mut self, name: &str, args: &str) -> bool {
        self.plugin_run_command_ranged(name, args, None)
    }

    /// Like [`Engine::plugin_run_command`], but for a command invoked with an
    /// explicit ex address range (e.g. `:'<,'>Name`, `:1,5Name`). `range` is
    /// `(first_line, last_line)`, 0-indexed inclusive; the callback sees it
    /// 1-indexed via `vimcode.state.range()`.
    pub fn plugin_run_command_ranged(
        &mut self,
        name: &str,
        args: &str,
        range: Option<(usize, usize)>,
    ) -> bool {
        if !self.can_dispatch_to_plugins() {
            return false;
        }
        let mut ctx = self.make_plugin_ctx(false);
        ctx.cmd_range = range.map(|(first, last)| (first + 1, last + 1));
        let Some((found, ctx)) = self.with_plugin_dispatch(|pm| pm.call_command(name, args, ctx))
        else {
            return false;
        };
        self.apply_plugin_ctx(ctx);
        found
    }

    /// Try to run a plugin keymap. Returns `true` if a mapping was found and executed.
    ///
    /// Also `false` from inside a plugin callback — see
    /// [`Engine::plugin_run_command`].
    pub fn plugin_run_keymap(&mut self, mode: &str, key: &str) -> bool {
        // Cheap bail-out before the (snapshot-building) context construction:
        // this runs as the fallback for *every* unhandled normal-mode key.
        if !self.can_dispatch_to_plugins() {
            return false;
        }
        let ctx = self.make_plugin_ctx(false);
        let Some((found, ctx)) = self.with_plugin_dispatch(|pm| pm.call_keymap(mode, key, ctx))
        else {
            return false;
        };
        self.apply_plugin_ctx(ctx);
        found
    }

    /// Run the user-defined operatorfunc (g@) with the given motion type.
    /// Returns `true` if an operatorfunc was registered and executed.
    ///
    /// Also `false` from inside a plugin callback — see
    /// [`Engine::plugin_run_command`].
    pub(crate) fn plugin_run_operatorfunc(&mut self, motion_type: &str) -> bool {
        if !self.can_dispatch_to_plugins() {
            return false;
        }
        let ctx = self.make_plugin_ctx(false);
        let Some((found, ctx)) =
            self.with_plugin_dispatch(|pm| pm.call_operatorfunc(motion_type, ctx))
        else {
            return false;
        };
        self.apply_plugin_ctx(ctx);
        found
    }

    // =======================================================================
    // Mouse selection (called by UI backends after coordinate conversion)
    // =======================================================================

    /// Handle a single mouse click at the given buffer position.
    /// Exits visual mode if active, positions cursor, clears drag state.
    pub fn mouse_click(&mut self, window_id: WindowId, line: usize, col: usize) {
        // A click that repositions the cursor while in Insert/Replace mode
        // ends the current insert for `.` purposes exactly like a cursor
        // key (`:h ins-special-special`): only text typed after the click
        // is replayed by `.`, as a plain `i`-insert with no count and no
        // opening command. Mirrors `restart_dot_insert_at_cursor_key`'s
        // cursor-key call site in `handle_key`.
        if matches!(self.mode, Mode::Insert | Mode::Replace) {
            self.restart_dot_insert_at_cursor_key();
        }
        // Exit visual mode if active
        if matches!(
            self.mode,
            Mode::Visual | Mode::VisualLine | Mode::VisualBlock
        ) {
            self.mode = Mode::Normal;
            self.visual_anchor = None;
        }
        self.mouse_drag_word_mode = false;
        self.mouse_drag_word_origin = None;
        self.mouse_drag_active = false;
        self.mouse_drag_origin_window = None;
        // Clicking into the editor returns keyboard focus to the buffer, so
        // any bottom-panel focus (quickfix, or this window's location list)
        // must be released — otherwise the panel keeps the `[FOCUS]` marker
        // and j/k keep routing to the panel until Esc is pressed.
        self.quickfix.has_focus = false;
        if let Some(list) = self.location_lists.get_mut(&window_id) {
            list.has_focus = false;
        }
        // Switch to the group that owns this window. The click-target
        // resolver (`pixel_to_click_target`'s `ScreenZone::Window` arm)
        // already called `Engine::activate_group_for_window` for this same
        // window before this function runs; that is also where the
        // Explorer's auto-reveal fires, guarded on the group actually
        // changing, so a pane-body click in the already-active group never
        // disturbs an Explorer selection the user set by hand.
        self.focus_group_for_window(window_id);
        self.set_cursor_for_window(window_id, line, col);
    }

    /// Handle mouse drag to the given buffer position.
    /// On first drag: enters Visual mode with anchor at current cursor.
    /// On subsequent drags: extends selection by moving cursor.
    /// If already in Visual mode (e.g. from double-click word select),
    /// preserves the existing anchor and just extends.
    pub fn mouse_drag(&mut self, window_id: WindowId, line: usize, col: usize) {
        // Lock drag to the originating window so selections don't leak
        // across editor groups.
        if let Some(origin) = self.mouse_drag_origin_window {
            if window_id != origin {
                return; // Drag crossed into another window — ignore.
            }
        }

        // Ensure this window's group and tab are active.
        self.focus_group_for_window(window_id);
        if self.windows.contains_key(&window_id) {
            self.active_tab_mut().focus_window(window_id);
        }

        if !self.mouse_drag_active {
            // First drag event — only set anchor if not already in visual mode
            // (double-click word select already set the anchor at word start).
            // Also require the drag to actually reach a *different* buffer position
            // than the click origin; sub-character mouse jitter on mousedown otherwise
            // silently enters visual mode before `:` can be pressed.
            let cursor = self.view().cursor;
            let moved = line != cursor.line || col != cursor.col;
            if !moved {
                return; // Sub-pixel jitter at same cell — ignore.
            }
            if !matches!(
                self.mode,
                Mode::Visual | Mode::VisualLine | Mode::VisualBlock
            ) {
                self.visual_anchor = Some(cursor);
                self.mode = Mode::Visual;
                // Mouse selection is inclusive-end (cursor lands on the
                // hovered cell) in both Vim and VSCode mode — this helper
                // has no VSCode-mode variant.
                self.visual_end_exclusive = false;
            }
            self.mouse_drag_active = true;
            self.mouse_drag_origin_window = Some(window_id);
        }

        // Move cursor to drag position (extends visual selection)
        let buffer = self.buffer();
        let max_line = buffer.content.len_lines().saturating_sub(1);
        let clamped_line = line.min(max_line);
        let max_col = self.get_max_cursor_col(clamped_line);
        let clamped_col = col.min(max_col);

        if self.mouse_drag_word_mode {
            // Word-wise drag: snap to word boundaries. Inclusive-end, like
            // double-click below — no VSCode-mode variant.
            self.visual_end_exclusive = false;
            if let Some((orig_start, orig_end, orig_line)) = self.mouse_drag_word_origin {
                let line_text: Vec<char> =
                    self.buffer().content.line(clamped_line).chars().collect();
                let drag_before_origin = clamped_line < orig_line
                    || (clamped_line == orig_line && clamped_col < orig_start);

                if drag_before_origin {
                    // Dragging before the original word — anchor at word end, cursor at word start
                    let mut word_start = clamped_col.min(line_text.len().saturating_sub(1));
                    if word_start < line_text.len() && self.is_word_char(line_text[word_start]) {
                        while word_start > 0 && self.is_word_char(line_text[word_start - 1]) {
                            word_start -= 1;
                        }
                    }
                    self.visual_anchor = Some(Cursor {
                        line: orig_line,
                        col: orig_end,
                    });
                    let view = self.view_mut();
                    view.cursor.line = clamped_line;
                    view.cursor.col = word_start;
                } else {
                    // Dragging after the original word — anchor at word start, cursor at word end
                    let mut word_end = clamped_col.min(line_text.len().saturating_sub(1));
                    if word_end < line_text.len() && self.is_word_char(line_text[word_end]) {
                        while word_end + 1 < line_text.len()
                            && self.is_word_char(line_text[word_end + 1])
                        {
                            word_end += 1;
                        }
                    }
                    // Exclude trailing newline
                    if word_end < line_text.len() && line_text[word_end] == '\n' && word_end > 0 {
                        word_end -= 1;
                    }
                    self.visual_anchor = Some(Cursor {
                        line: orig_line,
                        col: orig_start,
                    });
                    let view = self.view_mut();
                    view.cursor.line = clamped_line;
                    view.cursor.col = word_end;
                }
            }
        } else {
            let view = self.view_mut();
            view.cursor.line = clamped_line;
            view.cursor.col = clamped_col;
        }
    }

    /// Handle mouse double-click: select the word under the cursor.
    /// Positions cursor, finds word boundaries, enters Visual mode.
    pub fn mouse_double_click(&mut self, window_id: WindowId, line: usize, col: usize) {
        self.mouse_drag_active = false;
        self.mouse_drag_origin_window = None;
        self.mouse_drag_word_mode = false;
        self.mouse_drag_word_origin = None;
        // See `mouse_click` — the click-target resolver already ran
        // `Engine::activate_group_for_window` (and its guarded Explorer
        // auto-reveal) for this same window before this function runs.
        self.focus_group_for_window(window_id);
        self.set_cursor_for_window(window_id, line, col);

        // Find word boundaries at cursor
        let cursor_line = self.view().cursor.line;
        let cursor_col = self.view().cursor.col;
        let line_text: Vec<char> = self.buffer().content.line(cursor_line).chars().collect();

        if cursor_col >= line_text.len() || !self.is_word_char(line_text[cursor_col]) {
            // Clicked on non-word character — don't select
            return;
        }

        // Find word start
        let mut word_start = cursor_col;
        while word_start > 0 && self.is_word_char(line_text[word_start - 1]) {
            word_start -= 1;
        }

        // Find word end (inclusive)
        let mut word_end = cursor_col;
        while word_end + 1 < line_text.len() && self.is_word_char(line_text[word_end + 1]) {
            word_end += 1;
        }
        // Exclude trailing newline from word end
        if word_end < line_text.len() && line_text[word_end] == '\n' && word_end > word_start {
            word_end -= 1;
        }

        // Enter visual mode with anchor at word start, cursor at word end
        // (inclusive) — no VSCode-mode variant.
        self.visual_end_exclusive = false;
        self.visual_anchor = Some(Cursor {
            line: cursor_line,
            col: word_start,
        });
        let view = self.view_mut();
        view.cursor.col = word_end;
        self.mode = Mode::Visual;
        self.mouse_drag_word_mode = true;
        self.mouse_drag_word_origin = Some((word_start, word_end, cursor_line));
    }

    // =======================================================================
    // Clipboard paste into command/search mode
    // =======================================================================

    /// Paste the first line from the system clipboard into the command buffer.
    /// Works in Command and Search modes. For Search mode with incremental search,
    /// also triggers a search update.
    pub fn paste_clipboard_to_input(&mut self) {
        let text = match self.clipboard_read {
            Some(ref cb_read) => match cb_read() {
                Ok(t) => t,
                Err(e) => {
                    self.message = format!("Clipboard read failed: {}", e);
                    return;
                }
            },
            None => return,
        };
        self.paste_text_to_input(&text);
    }

    /// Paste the given text into the command/search buffer (first line only).
    /// Called by backends that have already fetched the clipboard text themselves.
    pub fn paste_text_to_input(&mut self, text: &str) {
        let first_line = text.lines().next().unwrap_or("");
        if first_line.is_empty() {
            return;
        }
        match self.mode {
            Mode::Command | Mode::Search => {
                self.command_insert_str(first_line);
                if self.mode == Mode::Search && self.settings.incremental_search {
                    self.perform_incremental_search();
                }
            }
            _ => {}
        }
    }

    /// Route pasted text to the correct input context.
    ///
    /// Checks active contexts in priority order (terminal, picker, explorer
    /// rename, search, SC commit, extension sidebar, AI chat) before falling
    /// through to mode-based dispatch. Both backends call this instead of
    /// reimplementing the priority chain.
    pub fn route_paste(&mut self, text: &str) {
        let first_line = text.lines().next().unwrap_or("");

        if self.terminal_has_focus {
            if self.terminal_find_active {
                for ch in first_line.chars() {
                    if !ch.is_control() {
                        self.terminal_find_char(ch);
                    }
                }
            } else if !text.is_empty() {
                self.terminal_paste(text);
            }
            return;
        }

        // Find/replace overlay. Checked ahead of `picker_open` — same relative
        // priority `Engine::handle_key` gives the two overlays.
        if self.find_replace_open {
            self.find_replace_paste(text);
            return;
        }

        if self.picker_open {
            let mut cursor = self.picker_query_cursor;
            for c in first_line.chars() {
                if !c.is_control() {
                    self.picker_query.insert(cursor, c);
                    cursor += c.len_utf8();
                }
            }
            self.picker_query_cursor = cursor;
            self.picker_selected = 0;
            self.picker_scroll_top = 0;
            self.picker_filter();
            self.picker_load_preview();
            return;
        }

        // Tree inline-edit: explorer rename and new-file/new-folder naming
        // both go through `explorer_tree`'s edit session (`TreeHost`).
        // `rename_insert` replaces any active selection and inserts at the
        // caret, the same as a typed character would via
        // `dispatch_explorer_edit_key`.
        if self.explorer_tree.borrow().is_editing() {
            let filtered: String = first_line.chars().filter(|c| !c.is_control()).collect();
            if !filtered.is_empty() {
                let event = self.explorer_tree.borrow_mut().rename_insert(&filtered);
                if let Some(event) = event {
                    self.dispatch_explorer_tree_event(event);
                }
            }
            return;
        }

        if self.search_has_focus {
            let focus_id = self.search_panel_form_focus.borrow().clone();
            if focus_id.is_some() {
                let is_replace = focus_id.as_deref() == Some("search:replace");
                self.search_input_paste(is_replace, first_line);
                return;
            }
        }

        if self.sc_commit_input_active {
            for c in first_line.chars() {
                if !c.is_control() {
                    self.sc_commit_message.insert(self.sc_commit_cursor, c);
                    self.sc_commit_cursor += c.len_utf8();
                }
            }
            return;
        }

        if self.ext_sidebar_input_active {
            for c in first_line.chars() {
                if !c.is_control() {
                    self.ext_sidebar_query.push(c);
                }
            }
            return;
        }

        if self.ai_has_focus {
            let filtered: String = first_line.chars().filter(|c| !c.is_control()).collect();
            crate::core::engine::ai_chat_insert_str(&mut self.ai_chat.borrow_mut(), &filtered);
            return;
        }

        // Settings panel search/edit input. Ctrl+V is preprocessed by the
        // runtime before reaching `AppLogic::handle`, so it arrives here as
        // `route_paste`'s `text` argument on all backends uniformly. Without
        // this branch, a Settings-panel paste would fall through to the
        // mode-based match below (whatever `self.mode` is behind the panel).
        if self.settings_input_active
            || self.settings_editing.is_some()
            || (self.settings_has_focus && self.settings_modal_open)
        {
            self.settings_paste(text);
            return;
        }

        match self.mode {
            Mode::Command | Mode::Search => {
                self.paste_text_to_input(text);
            }
            Mode::Insert | Mode::Replace => {
                self.paste_in_insert_mode(text);
            }
            Mode::Normal | Mode::Visual | Mode::VisualLine | Mode::VisualBlock => {
                if !text.is_empty() {
                    self.load_clipboard_for_paste(text.to_string());
                    self.handle_key("p", Some('p'), false);
                }
            }
        }
    }

    /// Pre-load clipboard text into `"`, `+`, and `*` before a p/P keypress.
    ///
    /// If the clipboard content matches what is already in `"`, the existing
    /// `is_linewise` flag is **preserved** — this covers the common `yy` → `p`
    /// flow where the yank wrote linewise text to both the register and the
    /// system clipboard.  When the clipboard holds different text (from another
    /// application) `is_linewise` is set to `false` as usual.
    ///
    /// The text is normalized (`\r\n` → `\n`) before storing, and the comparison
    /// ignores a trailing newline difference, because the OS clipboard round-trip
    /// can alter line endings (e.g. Windows `Get-Clipboard` returns `\r\n` and
    /// may strip trailing newlines).
    pub fn load_clipboard_for_paste(&mut self, text: String) {
        // Normalize CRLF → LF so pasted text doesn't introduce \r into the buffer.
        let text = text.replace("\r\n", "\n");

        let existing_lw = self
            .registers
            .get(&'"')
            .map(|(reg_content, ty)| {
                if !ty.is_linewise() {
                    return false;
                }
                // Compare without trailing \n — clipboard may strip it
                let clip_trimmed = text.trim_end_matches('\n');
                let reg_trimmed = reg_content.trim_end_matches('\n');
                clip_trimmed == reg_trimmed
            })
            .unwrap_or(false);

        // For linewise content, ensure it ends with \n so paste inserts complete lines.
        let text = if existing_lw && !text.ends_with('\n') {
            format!("{text}\n")
        } else {
            text
        };

        self.registers
            .insert('"', (text, RegType::from_linewise(existing_lw)));
    }

    /// Returns `true` if the upcoming key is a paste that needs system clipboard
    /// contents pre-loaded into registers. Backends call this before reading the
    /// clipboard (which may be expensive or async) so the detection logic is shared.
    pub fn needs_clipboard_for_paste(&self, key: &str, unicode: Option<char>, ctrl: bool) -> bool {
        if ctrl && key == "v" && self.is_vscode_mode() {
            return true;
        }
        if !ctrl
            && matches!(unicode, Some('p') | Some('P'))
            && matches!(
                self.mode,
                Mode::Normal | Mode::Visual | Mode::VisualLine | Mode::VisualBlock
            )
            && matches!(
                self.selected_register,
                None | Some('"') | Some('+') | Some('*')
            )
        {
            return true;
        }
        false
    }

    /// Load system clipboard text into the engine's paste registers, handling
    /// VSCode mode (always charwise) vs Vim mode (preserves linewise state).
    /// Call after `needs_clipboard_for_paste` returns `true`.
    pub fn prepare_paste_clipboard(&mut self, clipboard_text: Option<String>) {
        if let Some(text) = clipboard_text.filter(|t| !t.is_empty()) {
            if self.is_vscode_mode() {
                self.registers
                    .insert('+', (text.clone(), RegType::Charwise));
                self.registers.insert('"', (text, RegType::Charwise));
            } else {
                self.load_clipboard_for_paste(text);
            }
        }
    }

    /// Feed a key sequence string into the engine, parsing special key notation.
    ///
    /// Supports: plain characters (`dw`), special keys (`<Esc>`, `<CR>`, `<BS>`,
    /// `<Tab>`, `<Del>`, `<Up>`, `<Down>`, `<Left>`, `<Right>`), and Ctrl
    /// combinations (`<C-a>`).  This is the same notation used in Neovim's
    /// `nvim_feedkeys` / `nvim_input`.
    pub fn feed_keys(&mut self, keys: &str) {
        let mut chars = keys.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '<' {
                // Only parse as <SpecialKey> if the remaining string contains '>'.
                let rest: String = chars.clone().collect();
                let has_closing = rest.contains('>');
                let starts_special = chars
                    .peek()
                    .map(|&c| c.is_ascii_uppercase() || c == 'C')
                    .unwrap_or(false);
                if has_closing && starts_special {
                    let name: String = chars.by_ref().take_while(|&c| c != '>').collect();
                    match name.as_str() {
                        "Esc" => {
                            self.handle_key("Escape", None, false);
                        }
                        "CR" | "Enter" => {
                            self.handle_key("Return", None, false);
                        }
                        "BS" => {
                            self.handle_key("BackSpace", None, false);
                        }
                        "Tab" => {
                            self.handle_key("Tab", None, false);
                        }
                        "Del" | "Delete" => {
                            self.handle_key("Delete", None, false);
                        }
                        "Up" => {
                            self.handle_key("Up", None, false);
                        }
                        "Down" => {
                            self.handle_key("Down", None, false);
                        }
                        "Left" => {
                            self.handle_key("Left", None, false);
                        }
                        "Right" => {
                            self.handle_key("Right", None, false);
                        }
                        n if n.starts_with("C-") => {
                            let ctrl_char = n.chars().nth(2).unwrap_or(' ');
                            self.handle_key(&ctrl_char.to_string(), Some(ctrl_char), true);
                        }
                        other => {
                            self.handle_key(other, None, false);
                        }
                    }
                } else {
                    self.handle_key(&ch.to_string(), Some(ch), false);
                }
            } else {
                self.handle_key(&ch.to_string(), Some(ch), false);
            }
            // Drain macro playback queue (populated by @q etc.)
            self.drain_macro_queue();
        }
    }

    /// Drain the macro playback queue, executing each queued keystroke.
    pub(crate) fn drain_macro_queue(&mut self) {
        // Guard against infinite recursion from self-referencing macros
        let max_iterations = 100_000;
        let mut iterations = 0;
        while !self.macro_playback_queue.is_empty() && iterations < max_iterations {
            if let Some(text) = Self::take_paste_token(&mut self.macro_playback_queue) {
                self.paste_in_insert_mode(&text);
            } else if let Some((key_name, unicode, ctrl, consumed)) = self.decode_macro_sequence() {
                for _ in 0..consumed {
                    self.macro_playback_queue.pop_front();
                }
                self.handle_key(&key_name, unicode, ctrl);
            } else {
                self.macro_playback_queue.pop_front();
            }
            iterations += 1;
        }
    }
}
