mod common;
use common::*;

// ── Tab switcher popup ───────────────────────────────────────────────────────

#[test]
fn tab_switcher_does_not_open_with_single_tab() {
    let mut e = engine_with("hello\n");
    // Ctrl+Tab with only one tab should not open the switcher
    e.handle_key("Tab", None, true);
    assert!(!e.tab_switcher_open, "should not open with single tab");
}

#[test]
fn tab_switcher_opens_with_multiple_tabs() {
    let mut e = engine_with("hello\n");
    exec(&mut e, "tabnew");
    // Now we have 2 tabs — Ctrl+Tab should open
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open, "should open with multiple tabs");
    assert_eq!(e.tab_switcher_selected, 1, "should start on second item");
}

#[test]
fn tab_switcher_switches_immediately_without_waiting_for_enter() {
    let mut e = engine_with("first\n");
    exec(&mut e, "tabnew");
    // We're on tab 1 (the new tab). Tab 0 has "first\n".
    let tab1_idx = e.active_group().active_tab;
    assert_eq!(tab1_idx, 1);

    // The very first Ctrl+Tab press opens the popup AND switches the
    // editor to the previous tab right away — no Enter needed.
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!(
        e.active_group().active_tab,
        0,
        "the first Ctrl+Tab press must switch immediately"
    );

    // Enter just ends the cycle; the tab already landed on stays active.
    press_key(&mut e, "Return");
    assert!(
        !e.tab_switcher_open,
        "should close after Enter ends the cycle"
    );
    assert_eq!(e.active_group().active_tab, 0);
}

#[test]
fn tab_switcher_escape_cancels() {
    let mut e = engine_with("first\n");
    exec(&mut e, "tabnew");
    let original_tab = e.active_group().active_tab;

    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);

    press_key(&mut e, "Escape");
    assert!(!e.tab_switcher_open, "should close on Escape");
    assert_eq!(
        e.active_group().active_tab,
        original_tab,
        "should stay on original tab after cancel"
    );
}

#[test]
fn tab_switcher_cycles_forward() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2
                            // MRU order after creating: tab2 (current), tab1, tab0

    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!(e.tab_switcher_selected, 1);

    // Another Ctrl+Tab cycles forward
    e.handle_key("Tab", None, true);
    assert_eq!(e.tab_switcher_selected, 2);

    // Wraps around
    e.handle_key("Tab", None, true);
    assert_eq!(e.tab_switcher_selected, 0);
}

#[test]
fn tab_switcher_cycles_backward() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew");
    exec(&mut e, "tabnew");

    // Ctrl+Shift+Tab opens at the last item
    e.handle_key("ISO_Left_Tab", None, true);
    assert!(e.tab_switcher_open);
    let len = e.tab_mru.len();
    assert_eq!(e.tab_switcher_selected, len - 1);
}

#[test]
fn tab_switcher_any_key_confirms() {
    let mut e = engine_with("first\n");
    exec(&mut e, "tabnew");

    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);

    // Any key (like 'j') should confirm and close
    press(&mut e, 'j');
    assert!(!e.tab_switcher_open, "any key should confirm");
}

#[test]
fn tab_mru_order_reflects_access() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (current)

    // MRU: [tab2, tab1, tab0] — tab2 is current, tab1 was touched by tabnew
    e.open_tab_switcher();
    let items = e.tab_switcher_items();
    assert_eq!(items.len(), 3, "should have 3 MRU entries");
    e.tab_switcher_open = false;

    // Switch to tab 0
    e.goto_tab(0);
    // Now MRU: [tab0, tab2, tab1]
    e.open_tab_switcher();
    // Selected=1 means we'd switch to tab2 (second in MRU)
    assert_eq!(e.tab_switcher_selected, 1);
    let entry = e.tab_mru[1];
    let tab2_id = e.active_group().tabs[2].id;
    assert_eq!(entry.1, tab2_id, "second MRU entry should be tab 2");
}

#[test]
fn tab_switcher_items_returns_display_info() {
    let mut e = engine_with("hello\n");
    exec(&mut e, "tabnew");

    e.open_tab_switcher();
    let items = e.tab_switcher_items();
    assert_eq!(items.len(), 2);
    // Each item is (filename, path, is_dirty)
    for (name, _path, _dirty) in &items {
        assert!(!name.is_empty(), "filename should not be empty");
    }
}

#[test]
fn tab_switcher_handles_closed_tabs_gracefully() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew");
    exec(&mut e, "tabnew");
    // 3 tabs, MRU has all 3

    // Close current tab (tab 2)
    exec(&mut e, "q!");
    // Now 2 tabs remain — MRU should be cleaned up on next open
    e.open_tab_switcher();
    let items = e.tab_switcher_items();
    assert_eq!(items.len(), 2, "should have 2 entries after closing a tab");
    e.tab_switcher_open = false;
}

#[test]
fn tab_switcher_confirm_then_reopen_has_correct_mru() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (active)
    let left_behind_id = e.active_tab().id; // tab 2, about to be left behind

    // Ctrl+Tab switches immediately to tab 1 (the second MRU entry); Return
    // ends the cycle, committing it to the front of the MRU.
    e.handle_key("Tab", None, true);
    press_key(&mut e, "Return");
    let switched_to_id = e.active_tab().id;
    assert_ne!(switched_to_id, left_behind_id);
    assert_eq!(
        e.tab_mru[0].1, switched_to_id,
        "the committed tab must be at the front of the MRU"
    );

    // Opening a fresh cycle immediately switches again, to the second MRU
    // entry — the tab left behind by the first cycle.
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!(
        e.active_tab().id,
        left_behind_id,
        "the second Ctrl+Tab press must land on the tab the first cycle left behind"
    );
    assert_eq!(
        e.tab_mru[0].1, switched_to_id,
        "a tab switch still in progress must not have touched the MRU again"
    );
}

// ── Cross-group tab moves keep MRU / nav-history consistent ─────────────────

#[test]
fn egmt_command_moves_active_tab_and_leaves_mru_successor_in_source() {
    let mut e = engine_with("aa\n");
    exec(&mut e, "tabnew"); // bb, idx 1
    let bb_id = e.active_tab().id;
    exec(&mut e, "tabnew"); // cc, idx 2
    exec(&mut e, "tabnew"); // dd, idx 3 (active)
    let dd_id = e.active_tab().id;
    let left = e.active_group;

    e.open_editor_group(vimcode_core::core::window::SplitDirection::Vertical);
    let right = e.active_group;
    e.focus_other_group();
    assert_eq!(e.active_group, left);

    e.goto_tab(1); // bb active again
    assert_eq!(e.active_tab().id, bb_id);
    exec(&mut e, "tabnew"); // ee, idx 4 (active)
    let ee_id = e.active_tab().id;

    // Drive the move through the `:EditorGroupMoveTab` / `:egmt` command
    // route (`move_tab_to_other_group`), not the engine method directly.
    exec(&mut e, "EditorGroupMoveTab");

    assert_eq!(
        e.active_group, right,
        "the command route must focus the destination group"
    );
    assert_eq!(
        e.active_tab().id,
        ee_id,
        "the moved tab (ee) must still be the active one, now under `right`"
    );
    let left_group = &e.editor_groups[&left];
    let left_active_id = left_group.tabs[left_group.active_tab].id;
    assert_eq!(
        left_active_id, bb_id,
        "the source group must fall back to its most-recently-used \
         remaining tab (bb), not dd (last-in-bar)"
    );
    assert_ne!(left_active_id, dd_id);

    assert!(
        e.tab_mru.iter().all(|&(g, t)| !(t == ee_id && g == left)),
        "ee's tab_mru entry must be rekeyed to `right`, not left stale \
         under the group it was moved out of: {:?}",
        e.tab_mru
    );
}

#[test]
fn moving_the_last_tab_out_of_a_group_leaves_no_stale_mru_or_nav_history_entries() {
    let mut e = engine_with("aa\n");
    exec(&mut e, "tabnew"); // bb, idx 1 (active)
    let left = e.active_group;
    let aa_id = e.active_group().tabs[0].id;
    let bb_id = e.active_tab().id;

    // Populate tab_nav_history with entries for both of left's tabs before
    // either one ever leaves the group.
    e.goto_tab(0); // aa active — pushes (left, aa_id)
    e.goto_tab(1); // bb active — pushes (left, bb_id)

    e.open_editor_group(vimcode_core::core::window::SplitDirection::Vertical);
    let right = e.active_group;
    e.focus_other_group();
    assert_eq!(e.active_group, left);

    // Move bb (active) out first; aa (the successor) stays in `left`.
    e.move_tab_to_target_group(left, 1, right);
    assert!(
        e.editor_groups.contains_key(&left),
        "aa must still be in left"
    );
    e.focus_other_group();
    assert_eq!(e.active_group, left);

    // Move the last remaining tab (aa) out too — `left` must close.
    let aa_idx = e.active_group().active_tab;
    e.move_tab_to_target_group(left, aa_idx, right);

    assert!(
        !e.editor_groups.contains_key(&left),
        "the emptied source group must be closed"
    );
    assert!(
        e.tab_mru.iter().all(|&(g, _)| g != left),
        "no tab_mru entry may still reference the removed group: {:?}",
        e.tab_mru
    );
    assert!(
        e.tab_nav_history.iter().all(|&(g, _)| g != left),
        "no tab_nav_history entry may still reference the removed group: {:?}",
        e.tab_nav_history
    );
    // Both aa and bb must still be reachable under `right` — the close
    // must not have thrown away the tabs it just received.
    assert!(
        e.tab_mru.iter().any(|&(g, t)| g == right && t == aa_id),
        "aa's tab_mru entry must have been rekeyed to `right`, not dropped"
    );
    assert!(
        e.tab_mru.iter().any(|&(g, t)| g == right && t == bb_id),
        "bb's tab_mru entry must have been rekeyed to `right`, not dropped"
    );
}

// ── Immediate-switch cycle ──────────────────────────────────────────

#[test]
fn cycling_through_several_tabs_never_marks_the_ones_passed_over_as_used() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (active)
    let mru_before = e.tab_mru.clone();
    let nav_history_before = e.tab_nav_history.clone();

    // Cycle all the way around and back without ever ending the cycle.
    e.handle_key("Tab", None, true); // -> tab 1
    e.handle_key("Tab", None, true); // -> tab 0
    e.handle_key("Tab", None, true); // -> tab 2 (wrapped)
    assert!(e.tab_switcher_open);

    assert_eq!(
        e.tab_mru, mru_before,
        "no tab passed over mid-cycle may touch the MRU order"
    );
    assert_eq!(
        e.tab_nav_history, nav_history_before,
        "no tab passed over mid-cycle may push navigation history"
    );

    press_key(&mut e, "Escape");
    assert_eq!(
        e.tab_mru, mru_before,
        "Escape must leave the MRU order exactly as it was before the cycle"
    );
}

#[test]
fn idle_timeout_ends_the_cycle_and_commits_the_landed_tab() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active)

    e.handle_key("Tab", None, true); // opens, switches to tab 0
    assert!(e.tab_switcher_open);
    assert_eq!(e.active_group().active_tab, 0);

    // Force the idle deadline into the past instead of sleeping.
    e.tab_switcher_deadline = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    let redraw = e.tick_tab_switcher_timeout();

    assert!(redraw, "ending the cycle must request a redraw");
    assert!(
        !e.tab_switcher_open,
        "the idle timeout must close the popup"
    );
    assert_eq!(
        e.active_group().active_tab,
        0,
        "the tab the cycle had landed on stays active after the timeout"
    );
    assert_eq!(
        e.tab_mru[0].1,
        e.active_tab().id,
        "the idle timeout must commit the landed tab to the front of the MRU"
    );
}

#[test]
fn tick_tab_switcher_timeout_is_a_no_op_before_the_deadline_or_when_closed() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew");

    // Switcher closed: nothing to do regardless of a stale deadline field.
    assert!(!e.tick_tab_switcher_timeout());

    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    // Deadline still in the future — must not fire yet.
    e.tab_switcher_deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(60));
    assert!(!e.tick_tab_switcher_timeout());
    assert!(
        e.tab_switcher_open,
        "an unexpired deadline must not end the cycle"
    );
}

#[test]
fn a_single_ctrl_tab_flips_between_two_files_once_each_cycle_ends() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active)
    let tab1_id = e.active_tab().id;

    e.handle_key("Tab", None, true); // -> tab 0
    let tab0_id = e.active_tab().id;
    assert_ne!(tab0_id, tab1_id);
    press_key(&mut e, "Return"); // end the cycle, committing tab 0

    // A single Ctrl+Tab now flips straight back to tab 1.
    e.handle_key("Tab", None, true);
    assert_eq!(
        e.active_tab().id,
        tab1_id,
        "after a cycle ends, the very next Ctrl+Tab must return to the tab \
         it started from"
    );
    press_key(&mut e, "Return");

    // And back again.
    e.handle_key("Tab", None, true);
    assert_eq!(e.active_tab().id, tab0_id);
}

#[test]
fn any_other_key_ends_the_cycle_but_still_acts_on_the_landed_tab() {
    let mut e = engine_with("first\n");
    exec(&mut e, "tabnew"); // tab 1 (active, empty)

    e.handle_key("Tab", None, true); // -> tab 0 ("first\n")
    assert_eq!(e.active_group().active_tab, 0);
    assert!(e.tab_switcher_open);

    // 'x' (delete char under cursor) is not a switcher key: it must end
    // the cycle *and* still execute normally against the tab the cycle
    // landed on, rather than being swallowed.
    press(&mut e, 'x');
    assert!(!e.tab_switcher_open, "any other key must end the cycle");
    assert_eq!(
        e.buffer().to_string(),
        "irst\n",
        "the key that ended the cycle must still reach the landed buffer"
    );
}

#[test]
fn modifier_only_keys_do_not_end_the_cycle() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew");

    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);

    e.handle_key("Control_L", None, false);
    e.handle_key("Shift_L", None, false);
    assert!(
        e.tab_switcher_open,
        "a bare modifier key release must not end the cycle"
    );
}

#[test]
fn escape_restores_the_original_group_after_cycling_across_groups() {
    let mut e = engine_with("aa\n");
    exec(&mut e, "tabnew"); // bb
    let left = e.active_group;

    e.open_editor_group(vimcode_core::core::window::SplitDirection::Vertical);
    let right = e.active_group;
    assert_ne!(left, right);

    // Cycle from `right`'s own tab over into `left`'s.
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!(
        e.active_group, left,
        "cycling must be able to land on another group's tab"
    );

    press_key(&mut e, "Escape");
    assert_eq!(
        e.active_group, right,
        "Escape must restore the group the cycle started from"
    );
}

#[test]
fn closing_the_origin_tab_mid_cycle_does_not_panic_on_escape() {
    let mut e = engine_with("aa\n");
    exec(&mut e, "tabnew"); // bb (active)
    exec(&mut e, "tabnew"); // cc (active)

    e.handle_key("Tab", None, true); // -> bb
    assert!(e.tab_switcher_open);

    // Close every tab except the one the cycle landed on (bb) — including
    // cc, the cycle's own origin tab — by other means mid-cycle.
    e.close_other_tabs();

    // Escape must neither panic nor resurrect the closed origin tab.
    press_key(&mut e, "Escape");
    assert!(!e.tab_switcher_open);
}

#[test]
fn palette_ex_commands_cycle_the_tab_switcher() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active)

    exec(&mut e, "TabSwitcherNext");
    assert!(e.tab_switcher_open);
    assert_eq!(e.active_group().active_tab, 0);

    exec(&mut e, "TabSwitcherPrev");
    assert_eq!(e.active_group().active_tab, 1);

    assert!(
        vimcode_core::core::engine::PALETTE_COMMANDS
            .iter()
            .any(|c| c.action == "TabSwitcherNext" && c.label.contains("Next Recently Used Tab")),
        "the palette must expose a 'Go: Next Recently Used Tab' entry"
    );
    assert!(
        vimcode_core::core::engine::PALETTE_COMMANDS.iter().any(
            |c| c.action == "TabSwitcherPrev" && c.label.contains("Previous Recently Used Tab")
        ),
        "the palette must expose a 'Go: Previous Recently Used Tab' entry"
    );
}

#[test]
fn alt_t_continues_an_already_open_cycle_via_route_alt_key() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active)

    // Ctrl+Tab opens the cycle and lands on tab 0.
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!(e.active_group().active_tab, 0);

    // Alt+t continues the already-open cycle forward, wrapping back to
    // tab 1 — it must be claimed (`Handled`), not fall through to the
    // Terminal menu's own Alt+T mnemonic.
    let outcome = vimcode_core::render::route_alt_key(&mut e, "t", Some('t'), false, false, true);
    assert_eq!(
        outcome,
        vimcode_core::render::AltKeyOutcome::Handled,
        "Alt+t must be claimed while the switcher is already open"
    );
    assert_eq!(
        e.active_group().active_tab,
        1,
        "Alt+t must cycle forward exactly like Ctrl+Tab"
    );

    // Alt+Shift+t cycles backward.
    let outcome = vimcode_core::render::route_alt_key(&mut e, "T", Some('T'), true, false, true);
    assert_eq!(outcome, vimcode_core::render::AltKeyOutcome::Handled);
    assert_eq!(e.active_group().active_tab, 0);
}

#[test]
fn route_alt_key_does_not_claim_alt_t_while_switcher_closed() {
    // With the switcher closed, Alt+T must fall through so the
    // menu-bar-reveal shim and `AppMenu` intercept (ahead of this rung in
    // `App::handle_dispatch`) can open the "Terminal" menu — see
    // `render::tab_switcher_claims_alt_chord`'s own doc.
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew");
    assert!(!e.tab_switcher_open);

    let outcome = vimcode_core::render::route_alt_key(&mut e, "t", Some('t'), false, false, true);
    assert_eq!(
        outcome,
        vimcode_core::render::AltKeyOutcome::Fallthrough,
        "Alt+t must not open the switcher cold — that would steal the \
         chord from the Terminal menu's own Alt+T mnemonic"
    );
    assert!(!e.tab_switcher_open);
}

#[test]
fn colon_tabs_enter_switches_to_the_highlighted_row() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active)
    let before = e.active_group().active_tab;
    assert_eq!(before, 1);

    // `:tabs` only highlights the second MRU row; it must not switch yet.
    e.open_tab_switcher();
    assert!(e.tab_switcher_open);
    assert_eq!(e.tab_switcher_selected, 1);
    assert_eq!(
        e.active_group().active_tab,
        before,
        "open_tab_switcher must not switch the active tab itself"
    );

    // Enter must switch to the highlighted row and commit it, exactly as
    // the old confirm-on-Enter behavior did.
    press_key(&mut e, "Return");
    assert!(!e.tab_switcher_open);
    assert_eq!(
        e.active_group().active_tab,
        0,
        "Enter must switch to the row :tabs highlighted, not leave the \
         editor on the tab it was opened from"
    );
}

#[test]
fn colon_tabs_then_tab_then_escape_restores_the_origin() {
    // Three tabs: with only two, a single forward cycle step from the
    // popup's initial highlight (index 1) wraps straight back to index 0
    // — the origin tab itself — so it can never be told apart from "Tab
    // did nothing". A third tab gives a step that lands somewhere else.
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (active), origin for this test
    let origin = e.active_group().active_tab;
    assert_eq!(origin, 2);

    e.open_tab_switcher();
    assert!(e.tab_switcher_open);

    // A plain Tab inside a `:tabs`-opened popup cycles and switches,
    // exactly like the Ctrl+Tab-opened case.
    press_key(&mut e, "Tab");
    assert_ne!(e.active_group().active_tab, origin);

    // Escape must restore the tab `:tabs` was run from, not just close
    // the popup in place — `open_tab_switcher` must arm
    // `tab_switcher_origin` the same way `tab_switcher_cycle`'s cold
    // start does.
    press_key(&mut e, "Escape");
    assert!(!e.tab_switcher_open);
    assert_eq!(
        e.active_group().active_tab,
        origin,
        "Escape after :tabs + Tab must restore the tab :tabs was opened from"
    );
}

#[test]
fn colon_tabs_then_tab_lands_on_the_highlighted_row_with_two_tabs() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active), origin
    e.open_tab_switcher();
    assert_eq!(e.tab_switcher_selected, 1);
    assert_eq!(e.active_group().active_tab, 1);

    // The first Tab after `:tabs` lands on the row the popup highlighted
    // (the previous tab), rather than stepping past it back to the origin.
    press_key(&mut e, "Tab");
    assert!(e.tab_switcher_open);
    assert_eq!(e.tab_switcher_selected, 1);
    assert_eq!(
        e.active_group().active_tab,
        0,
        "Tab after :tabs must land on the highlighted row"
    );

    // The next Tab steps on from there, wrapping to the origin.
    press_key(&mut e, "Tab");
    assert_eq!(e.tab_switcher_selected, 0);
    assert_eq!(e.active_group().active_tab, 1);
}

#[test]
fn colon_tabs_then_tab_lands_on_the_highlighted_row_with_three_tabs() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (active), origin
    let origin = e.active_group().active_tab;
    assert_eq!(origin, 2);
    e.open_tab_switcher();
    let highlighted = e.tab_mru[e.tab_switcher_selected];

    press_key(&mut e, "Tab");
    assert_eq!(
        (e.active_group, e.active_tab().id),
        highlighted,
        "Tab after :tabs must land on the highlighted row, not the one after it"
    );
    assert_eq!(e.active_group().active_tab, 1);
}

#[test]
fn colon_tabs_then_shift_tab_lands_on_the_highlighted_row() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (active), origin
    e.open_tab_switcher();
    let highlighted = e.tab_mru[e.tab_switcher_selected];

    press_key(&mut e, "ISO_Left_Tab");
    assert!(e.tab_switcher_open);
    assert_eq!((e.active_group, e.active_tab().id), highlighted);
}

#[test]
fn colon_tabs_then_ctrl_tab_lands_on_the_highlighted_row() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1
    exec(&mut e, "tabnew"); // tab 2 (active), origin
    e.open_tab_switcher();
    let highlighted = e.tab_mru[e.tab_switcher_selected];

    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!((e.active_group, e.active_tab().id), highlighted);

    // A Ctrl+Tab-opened cycle is unaffected: each press steps once.
    e.handle_key("Tab", None, true);
    assert_eq!(e.active_group().active_tab, 0);
}

#[test]
fn ctrl_tab_mid_insert_leaves_normal_mode_on_the_landed_tab() {
    let mut e = engine_with("a\n");
    exec(&mut e, "tabnew"); // tab 1 (active)
    press(&mut e, 'i');
    assert_eq!(e.mode, vimcode_core::core::Mode::Insert);

    // Switching tabs moves the buffer out from under the open Insert
    // session — it must end the same way `Esc`/`goto_tab` end it, not
    // leave the engine in `Mode::Insert` pointed at a buffer the session
    // never started typing into.
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    assert_eq!(
        e.mode,
        vimcode_core::core::Mode::Normal,
        "Ctrl+Tab mid-Insert must return to Normal mode on the tab it lands on"
    );
}
