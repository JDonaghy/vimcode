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
fn tab_switcher_confirm_switches_tab() {
    let mut e = engine_with("first\n");
    exec(&mut e, "tabnew");
    // We're on tab 1 (the new tab). Tab 0 has "first\n".
    let tab1_idx = e.active_group().active_tab;
    assert_eq!(tab1_idx, 1);

    // Ctrl+Tab opens, selected=1 (the previous tab, tab 0)
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);

    // Return confirms the selection
    press_key(&mut e, "Return");
    assert!(!e.tab_switcher_open, "should close after confirm");
    assert_eq!(e.active_group().active_tab, 0, "should switch to tab 0");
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
    exec(&mut e, "tabnew"); // tab 2

    // Ctrl+Tab + Return → switch to tab 1 (second MRU entry)
    e.handle_key("Tab", None, true);
    press_key(&mut e, "Return");
    let switched_to_id = e.active_tab().id;

    // Now open again — the tab we just left (tab 2) should be at MRU[1]
    e.handle_key("Tab", None, true);
    assert!(e.tab_switcher_open);
    let second_entry = e.tab_mru[1];
    // The second entry should NOT be the same as where we are now
    assert_ne!(
        second_entry.1,
        e.active_tab().id,
        "second MRU entry should be the previous tab"
    );
    // It should be the tab we just left
    assert_ne!(second_entry.1, switched_to_id);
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
