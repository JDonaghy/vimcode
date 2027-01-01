//! Driver-tier black-box tests: the explorer picks up files and folders
//! created, deleted or renamed outside vimcode.
//!
//! Every scenario changes the workspace on disk behind the editor's back,
//! then drives idle ticks until the painted explorer reflects the change
//! (or a timeout elapses). Nothing here clicks Refresh or toggles a folder
//! to force a rebuild, except the one scenario that is explicitly about
//! expanding a collapsed folder.
//!
//! # Two delivery modes
//!
//! Each core scenario runs twice:
//!
//! - `watch`: the engine's OS watcher is live, and the scenario also hands
//!   each changed path to [`Engine::explorer_inject_fs_event`] — the same
//!   entry point the watcher's own events go through — so the outcome does
//!   not depend on OS event latency.
//! - `poll`: [`ExplorerWatchState::force_poll`] is set, so no explorer
//!   folder gets an OS watch and no event is injected; only the periodic
//!   fallback check can notice the change.
//!
//! [`ExplorerWatchState::force_poll`]: crate::core::engine::explorer_ops::ExplorerWatchState
//!
//! Waits are condition-with-timeout loops ([`wait_for`]), never a fixed
//! sleep standing in for "long enough".

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use quadraui::testing::ConformanceDriver;
use quadraui::NamedKey;

use crate::core::Engine;
use crate::harness::rest_client::DrivesIdle;

/// Long enough for the poll fallback's interval plus its rebuild debounce,
/// with plenty of slack for a loaded CI machine.
const WAIT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Watch,
    Poll,
}

/// A fresh scratch workspace named after `tag`/`mode`, populated by
/// `populate`, opened in an engine whose explorer panel is showing with the
/// root expanded.
fn workspace(tag: &str, mode: Mode, populate: impl FnOnce(&Path)) -> Engine {
    let dir = crate::harness::scratch_dir(&format!("vimcode_test_2353_{tag}_{mode:?}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    populate(&dir);

    let mut engine = Engine::new_for_test();
    engine.explorer_watch.force_poll = mode == Mode::Poll;
    engine.settings.use_nerd_fonts = Some(false);
    engine.cwd = dir.clone();
    engine.explorer_expanded.insert(dir.clone());
    engine.explorer_rebuild_rows();
    engine.session.explorer_visible = true;
    engine.app_shell.show_panel(&quadraui::WidgetId::new(
        crate::core::engine::sidebar::PANEL_EXPLORER,
    ));
    engine
}

fn root(engine: &RefCell<Engine>) -> PathBuf {
    engine.borrow().cwd.clone()
}

/// Report `path` as changed — in `watch` mode only. In `poll` mode nothing
/// is delivered; the fallback check has to find the change on its own.
fn announce(engine: &RefCell<Engine>, path: &Path) {
    let mut e = engine.borrow_mut();
    if !e.explorer_watch.force_poll {
        e.explorer_inject_fs_event(path);
    }
}

/// Drive idle ticks until `cond` holds for the painted frame, or panic
/// with the frame's inventory after [`WAIT`].
fn wait_for<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
    what: &str,
    cond: impl Fn(&D) -> bool,
) {
    let deadline = Instant::now() + WAIT;
    loop {
        driver.drive_idle_once(engine);
        if cond(driver) {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out after {WAIT:?} waiting for: {what}\nframe: {:?}",
                driver.inventory()
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Drive idle ticks for `dur` with no condition — only for asserting that
/// something does *not* happen.
fn idle_for<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
    dur: Duration,
) {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        driver.drive_idle_once(engine);
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Generate a `gtk` and a `tui` test for `$body` against `$fixture`,
/// in one `Mode` — or, with `modes: both`, a `watch` and a `poll` module.
macro_rules! external_case {
    ($label:ident, modes: both, fixture: $fixture:path, body: $body:path $(,)?) => {
        mod $label {
            #[allow(unused_imports)]
            use super::*;
            external_case!(@mode watch, Mode::Watch, $fixture, $body);
            external_case!(@mode poll, Mode::Poll, $fixture, $body);
        }
    };
    ($label:ident, modes: watch, fixture: $fixture:path, body: $body:path $(,)?) => {
        mod $label {
            #[allow(unused_imports)]
            use super::*;
            external_case!(@mode watch, Mode::Watch, $fixture, $body);
        }
    };
    (@mode $m:ident, $mode:expr, $fixture:path, $body:path) => {
        mod $m {
            #[allow(unused_imports)]
            use super::*;

            #[cfg(feature = "gui")]
            #[test]
            fn gtk() {
                let mut h =
                    crate::gtk::testing::conformance_harness($fixture($mode), 800, 480);
                $body(&mut h.driver, &h.engine);
            }

            #[test]
            fn tui() {
                let mut h =
                    crate::tui_main::testing::conformance_harness($fixture($mode), 100, 30);
                $body(&mut h.driver, &h.engine);
            }
        }
    };
}

// ── Root: create, delete, rename ────────────────────────────────────────

fn root_files(mode: Mode) -> Engine {
    workspace("root", mode, |d| {
        std::fs::write(d.join("alpha53.txt"), "a").unwrap();
        std::fs::write(d.join("doomed53.txt"), "d").unwrap();
        std::fs::write(d.join("oldname53.txt"), "o").unwrap();
    })
}

fn root_create_delete_rename<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    assert!(driver.screen_has("alpha53.txt"), "precondition");
    assert!(driver.screen_has("doomed53.txt"), "precondition");

    std::fs::write(dir.join("created53.txt"), "c").unwrap();
    announce(engine, &dir.join("created53.txt"));
    wait_for(driver, engine, "created53.txt listed", |d| {
        d.screen_has("created53.txt")
    });

    std::fs::remove_file(dir.join("doomed53.txt")).unwrap();
    announce(engine, &dir.join("doomed53.txt"));
    wait_for(driver, engine, "doomed53.txt gone", |d| {
        !d.screen_has("doomed53.txt")
    });

    std::fs::rename(dir.join("oldname53.txt"), dir.join("renamed53.txt")).unwrap();
    announce(engine, &dir.join("oldname53.txt"));
    announce(engine, &dir.join("renamed53.txt"));
    wait_for(driver, engine, "rename shown", |d| {
        d.screen_has("renamed53.txt") && !d.screen_has("oldname53.txt")
    });

    assert!(driver.screen_has("alpha53.txt"), "untouched file stays");
    assert_eq!(
        listing(&dir),
        vec!["alpha53.txt", "created53.txt", "renamed53.txt"]
    );
}

external_case!(
    root_create_delete_rename_appear,
    modes: both,
    fixture: root_files,
    body: root_create_delete_rename,
);

// ── Nested expanded folder: create, delete, rename ──────────────────────

fn nested_files(mode: Mode) -> Engine {
    let mut engine = workspace("nested", mode, |d| {
        let sub = d.join("nest53");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("keep53.txt"), "k").unwrap();
        std::fs::write(sub.join("gone53.txt"), "g").unwrap();
        std::fs::write(sub.join("was53.txt"), "w").unwrap();
    });
    let sub = engine.cwd.join("nest53");
    engine.explorer_expanded.insert(sub);
    engine.explorer_rebuild_rows();
    engine
}

fn nested_create_delete_rename<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let sub = root(engine).join("nest53");
    assert!(driver.screen_has("keep53.txt"), "precondition: expanded");
    assert!(driver.screen_has("gone53.txt"), "precondition: expanded");

    std::fs::write(sub.join("new53.txt"), "n").unwrap();
    std::fs::remove_file(sub.join("gone53.txt")).unwrap();
    std::fs::rename(sub.join("was53.txt"), sub.join("now53.txt")).unwrap();
    for name in ["new53.txt", "gone53.txt", "was53.txt", "now53.txt"] {
        announce(engine, &sub.join(name));
    }
    wait_for(driver, engine, "nested create/delete/rename shown", |d| {
        d.screen_has("new53.txt")
            && d.screen_has("now53.txt")
            && !d.screen_has("gone53.txt")
            && !d.screen_has("was53.txt")
    });
    assert!(driver.screen_has("keep53.txt"));
    assert_eq!(listing(&sub), vec!["keep53.txt", "new53.txt", "now53.txt"]);
}

external_case!(
    nested_create_delete_rename_appear,
    modes: both,
    fixture: nested_files,
    body: nested_create_delete_rename,
);

// ── A new folder; deleting an expanded folder ───────────────────────────

fn new_folder_then_delete_expanded<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    let folder = dir.join("folder53");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("hidden_child53.txt"), "h").unwrap();
    announce(engine, &folder);
    wait_for(driver, engine, "new folder listed", |d| {
        d.screen_has("folder53")
    });
    assert!(
        !driver.screen_has("hidden_child53.txt"),
        "a newly appeared folder is collapsed"
    );

    let sub = dir.join("nest53");
    std::fs::remove_dir_all(&sub).unwrap();
    announce(engine, &sub);
    wait_for(
        driver,
        engine,
        "deleted expanded folder and its rows gone",
        |d| !d.screen_has("nest53") && !d.screen_has("keep53.txt"),
    );
    assert!(!sub.exists());
}

external_case!(
    new_folder_and_deleted_expanded_folder,
    modes: both,
    fixture: nested_files,
    body: new_folder_then_delete_expanded,
);

// ── Change in a collapsed folder, then expand ───────────────────────────

fn collapsed_folder(mode: Mode) -> Engine {
    workspace("collapsed", mode, |d| {
        std::fs::create_dir_all(d.join("closed53")).unwrap();
        std::fs::write(d.join("top53.txt"), "t").unwrap();
    })
}

fn collapsed_change_then_expand<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let closed = root(engine).join("closed53");
    std::fs::write(closed.join("late53.txt"), "l").unwrap();
    announce(engine, &closed.join("late53.txt"));
    std::fs::write(root(engine).join("sibling53.txt"), "s").unwrap();
    announce(engine, &root(engine).join("sibling53.txt"));
    wait_for(driver, engine, "root change listed", |d| {
        d.screen_has("sibling53.txt")
    });
    assert!(
        !driver.screen_has("late53.txt"),
        "a collapsed folder's children stay hidden"
    );

    driver.click_text("closed53");
    wait_for(driver, engine, "expanded folder shows its new child", |d| {
        d.screen_has("late53.txt")
    });
}

external_case!(
    collapsed_folder_change_shows_on_expand,
    modes: both,
    fixture: collapsed_folder,
    body: collapsed_change_then_expand,
);

// ── Selection follows its path; a deleted selection moves to a neighbour ─

fn selection_files(mode: Mode) -> Engine {
    workspace("selection", mode, |d| {
        std::fs::write(d.join("p53.txt"), "P53_BODY").unwrap();
        std::fs::write(d.join("q53.txt"), "Q53_BODY").unwrap();
        std::fs::write(d.join("r53.txt"), "R53_BODY").unwrap();
    })
}

fn selection_kept_by_path<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    driver.click_text("r53.txt");
    assert!(driver.screen_has("R53_BODY"), "precondition: r previewed");

    // A row inserted above the selection shifts its index by one.
    std::fs::write(dir.join("a53.txt"), "A53_BODY").unwrap();
    announce(engine, &dir.join("a53.txt"));
    wait_for(driver, engine, "a53.txt listed", |d| {
        d.screen_has("a53.txt")
    });

    driver.press_named(NamedKey::Enter);
    assert!(
        driver.screen_has("R53_BODY") && !driver.screen_has("Q53_BODY"),
        "Enter must open the row that was selected (r), not whatever now \
         sits at its old index: {:?}",
        driver.inventory()
    );
}

external_case!(
    selection_stays_on_same_path,
    modes: both,
    fixture: selection_files,
    body: selection_kept_by_path,
);

fn deleted_selection_moves_to_neighbour<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    driver.click_text("q53.txt");
    assert!(driver.screen_has("Q53_BODY"), "precondition: q previewed");

    // Delete the selection and add a row above it: index-based selection
    // would land on p; the nearest remaining neighbour of q is r.
    std::fs::remove_file(dir.join("q53.txt")).unwrap();
    std::fs::write(dir.join("o53.txt"), "O53_BODY").unwrap();
    announce(engine, &dir.join("q53.txt"));
    announce(engine, &dir.join("o53.txt"));
    // Both changes are on disk before the next tick, so one rebuild
    // carries them together.
    wait_for(driver, engine, "o listed", |d| d.screen_has("o53.txt"));

    driver.press_named(NamedKey::Enter);
    assert!(
        driver.screen_has("R53_BODY"),
        "Enter must open q's following neighbour r: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("P53_BODY"),
        "selection must not slide onto p: {:?}",
        driver.inventory()
    );
}

external_case!(
    deleted_selection_selects_neighbour,
    modes: both,
    fixture: selection_files,
    body: deleted_selection_moves_to_neighbour,
);

// ── Scroll position ─────────────────────────────────────────────────────

fn many_files(mode: Mode) -> Engine {
    let mut engine = workspace("scroll", mode, |d| {
        for i in 0..200 {
            std::fs::write(d.join(format!("s{i:03}.txt")), "x").unwrap();
        }
    });
    engine.explorer_tree.borrow_mut().set_scroll_offset(50);
    engine
}

fn first_visible<D: ConformanceDriver>(driver: &D) -> Option<usize> {
    (0..200).find(|i| driver.screen_has(&format!("s{i:03}.txt")))
}

fn scroll_kept<D: ConformanceDriver + DrivesIdle>(driver: &mut D, engine: &RefCell<Engine>) {
    let dir = root(engine);
    let before = first_visible(driver).expect("precondition: some file visible");
    assert!(before > 0, "precondition: the tree is scrolled");

    // One row above the viewport, one inside it.
    std::fs::write(dir.join("aaa53.txt"), "x").unwrap();
    let inside = format!("s{:03}b.txt", before + 3);
    std::fs::write(dir.join(&inside), "x").unwrap();
    announce(engine, &dir.join("aaa53.txt"));
    announce(engine, &dir.join(&inside));
    wait_for(driver, engine, "in-viewport new row shown", |d| {
        d.screen_has(&inside)
    });
    assert_eq!(
        first_visible(driver),
        Some(before),
        "the same row must stay at the top of the viewport: {:?}",
        driver.inventory()
    );
}

external_case!(
    scroll_position_kept,
    modes: both,
    fixture: many_files,
    body: scroll_kept,
);

// ── Refresh while the inline name box is open ───────────────────────────

fn new_file_box(mode: Mode) -> Engine {
    let mut engine = workspace("newbox", mode, |d| {
        std::fs::write(d.join("marker53.txt"), "MARKER53_BODY").unwrap();
    });
    let dir = engine.cwd.clone();
    engine.open_file_in_tab(&dir.join("marker53.txt"));
    engine.open_explorer_context_menu(dir, true, 5, 5);
    engine
}

fn refresh_during_new_file<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    driver.press_named(NamedKey::Enter);
    assert!(driver.screen_has("file name"), "precondition: box open");
    driver.type_text("typed53");

    std::fs::write(dir.join("zz53.txt"), "z").unwrap();
    announce(engine, &dir.join("zz53.txt"));
    wait_for(driver, engine, "external file listed", |d| {
        d.screen_has("zz53.txt")
    });
    assert!(
        driver.screen_has("typed53"),
        "the open box keeps its typed text through a refresh: {:?}",
        driver.inventory()
    );

    driver.press_named(NamedKey::Enter);
    assert!(dir.join("typed53").is_file(), "{:?}", listing(&dir));
    assert!(dir.join("zz53.txt").is_file());
    assert!(!dir.join("__new__").exists());
}

external_case!(
    new_file_box_survives_refresh,
    modes: both,
    fixture: new_file_box,
    body: refresh_during_new_file,
);

fn rename_box(mode: Mode) -> Engine {
    let mut engine = workspace("renamebox", mode, |d| {
        std::fs::write(d.join("rnold53"), "RNOLD53_BODY").unwrap();
        std::fs::write(d.join("rnmarker53"), "RNMARKER53_BODY").unwrap();
    });
    let dir = engine.cwd.clone();
    let old = dir.join("rnold53");
    engine.open_file_in_tab(&dir.join("rnmarker53"));
    let old_idx = engine
        .explorer_rows
        .iter()
        .position(|r| r.path == old)
        .unwrap();
    engine
        .explorer_tree
        .borrow_mut()
        .set_selected_path(Some(vec![old_idx as u16]));
    engine.open_explorer_context_menu(old, false, 5, 5);
    let rename_idx = engine
        .context_menu
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|item| item.action == "rename")
        .unwrap();
    engine.context_menu.as_mut().unwrap().selected = rename_idx;
    engine
}

fn refresh_during_rename<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    driver.press_named(NamedKey::Enter);
    driver.type_text("rnnew53");
    assert!(driver.screen_has("rnnew53"), "precondition: box open");

    // Sorts above the renamed row, shifting its index.
    std::fs::write(dir.join("aa53"), "AA").unwrap();
    announce(engine, &dir.join("aa53"));
    wait_for(driver, engine, "external file listed", |d| {
        d.screen_has("aa53")
    });
    assert!(
        driver.screen_has("rnnew53"),
        "the rename box keeps its typed text through a refresh: {:?}",
        driver.inventory()
    );

    driver.press_named(NamedKey::Enter);
    assert_eq!(
        listing(&dir),
        vec!["aa53", "rnmarker53", "rnnew53"],
        "the rename must land on the file the box was opened for"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("rnnew53")).unwrap(),
        "RNOLD53_BODY"
    );
}

external_case!(
    rename_box_survives_refresh,
    modes: both,
    fixture: rename_box,
    body: refresh_during_rename,
);

// ── vimcode's own Rename / New Folder keep the selection on the result ──

fn own_rename(mode: Mode) -> Engine {
    let mut engine = workspace("ownrename", mode, |d| {
        std::fs::write(d.join("ra53.txt"), "RA53_BODY").unwrap();
        std::fs::write(d.join("rb53.txt"), "RB53_BODY").unwrap();
        std::fs::write(d.join("rc53.txt"), "RC53_BODY").unwrap();
    });
    let dir = engine.cwd.clone();
    let target = dir.join("rb53.txt");
    let idx = engine
        .explorer_rows
        .iter()
        .position(|r| r.path == target)
        .unwrap();
    engine
        .explorer_tree
        .borrow_mut()
        .set_selected_path(Some(vec![idx as u16]));
    engine.explorer_has_focus = true;
    engine.open_explorer_context_menu(target, false, 5, 5);
    let rename_idx = engine
        .context_menu
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|item| item.action == "rename")
        .unwrap();
    engine.context_menu.as_mut().unwrap().selected = rename_idx;
    engine
}

/// Enter right after an in-app rename opens the renamed file, not the
/// row that took its old place in the list.
fn enter_after_rename_opens_renamed<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    driver.press_named(NamedKey::Enter);
    // The box preselects the stem, so this replaces `rb53` — the new
    // name sorts where the old one did.
    driver.type_text("rb53x");
    driver.press_named(NamedKey::Enter);
    assert_eq!(listing(&dir), vec!["ra53.txt", "rb53x.txt", "rc53.txt"]);
    wait_for(driver, engine, "renamed file listed", |d| {
        d.screen_has("rb53x.txt")
    });
    engine.borrow_mut().explorer_has_focus = true;
    driver.press_named(NamedKey::Enter);
    assert!(
        driver.screen_has("RB53_BODY") && !driver.screen_has("RC53_BODY"),
        "Enter after a rename opens the renamed file: {:?}",
        driver.inventory()
    );
}

external_case!(
    own_rename_keeps_selection,
    modes: watch,
    fixture: own_rename,
    body: enter_after_rename_opens_renamed,
);

fn own_new_folder(mode: Mode) -> Engine {
    let mut engine = workspace("ownnewfolder", mode, |d| {
        std::fs::create_dir_all(d.join("nz53")).unwrap();
        std::fs::write(d.join("nz53").join("nzchild53.txt"), "n").unwrap();
    });
    let dir = engine.cwd.clone();
    engine.explorer_has_focus = true;
    engine.open_explorer_context_menu(dir, true, 5, 5);
    let idx = engine
        .context_menu
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|item| item.action == "new_folder")
        .unwrap();
    engine.context_menu.as_mut().unwrap().selected = idx;
    engine
}

/// Enter right after New Folder acts on the new folder, not on a
/// neighbouring one.
fn enter_after_new_folder_acts_on_it<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    driver.press_named(NamedKey::Enter);
    driver.type_text("nf53");
    driver.press_named(NamedKey::Enter);
    assert!(dir.join("nf53").is_dir(), "{:?}", listing(&dir));
    wait_for(driver, engine, "new folder listed", |d| {
        d.screen_has("nf53")
    });
    std::fs::write(dir.join("nf53").join("inner53.txt"), "i").unwrap();
    engine.borrow_mut().explorer_has_focus = true;
    driver.press_named(NamedKey::Enter);
    wait_for(driver, engine, "Enter expands the new folder", |d| {
        d.screen_has("inner53.txt")
    });
    assert!(
        !driver.screen_has("nzchild53.txt"),
        "Enter after New Folder must not expand the neighbouring folder: {:?}",
        driver.inventory()
    );
}

external_case!(
    own_new_folder_keeps_selection,
    modes: watch,
    fixture: own_new_folder,
    body: enter_after_new_folder_acts_on_it,
);

// ── An open file deleted, then recreated ────────────────────────────────

fn open_doc(mode: Mode) -> Engine {
    let mut engine = workspace("opendoc", mode, |d| {
        std::fs::write(d.join("doc53.txt"), "DOC53_BODY").unwrap();
    });
    let doc = engine.cwd.join("doc53.txt");
    engine.open_file_in_tab(&doc);
    engine
}

fn open_file_deleted_then_recreated<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let doc = root(engine).join("doc53.txt");
    assert!(driver.screen_has("DOC53_BODY"), "precondition: open");
    assert!(!driver.screen_has("(deleted)"), "precondition: no mark");

    std::fs::remove_file(&doc).unwrap();
    announce(engine, &doc);
    wait_for(driver, engine, "tab marked deleted", |d| {
        d.screen_has("(deleted)")
    });
    assert!(
        driver.screen_has("DOC53_BODY"),
        "the buffer keeps its text after its file is deleted: {:?}",
        driver.inventory()
    );
    assert!(!doc.exists());

    std::fs::write(&doc, "DOC53_BODY").unwrap();
    announce(engine, &doc);
    wait_for(driver, engine, "deleted mark cleared", |d| {
        !d.screen_has("(deleted)")
    });
    assert!(driver.screen_has("DOC53_BODY"));
    assert!(driver.screen_has("doc53.txt"));
}

external_case!(
    open_file_deleted_and_recreated,
    modes: both,
    fixture: open_doc,
    body: open_file_deleted_then_recreated,
);

// ── A burst of hundreds of files; excluded names ────────────────────────

fn burst_folder(mode: Mode) -> Engine {
    let mut engine = workspace("burst", mode, |d| {
        std::fs::create_dir_all(d.join("burst53")).unwrap();
    });
    let sub = engine.cwd.join("burst53");
    engine.explorer_expanded.insert(sub);
    engine.explorer_rebuild_rows();
    engine
}

fn burst_of_files<D: ConformanceDriver + DrivesIdle>(driver: &mut D, engine: &RefCell<Engine>) {
    let sub = root(engine).join("burst53");
    for i in 0..400 {
        let p = sub.join(format!("bu{i:03}.txt"));
        std::fs::write(&p, "x").unwrap();
        announce(engine, &p);
    }
    wait_for(driver, engine, "burst listed", |d| {
        d.screen_has("bu000.txt")
    });
    idle_for(driver, engine, Duration::from_millis(600));
    assert_eq!(
        engine
            .borrow()
            .explorer_rows
            .iter()
            .filter(|r| r.name.starts_with("bu") && !r.is_dir)
            .count(),
        400
    );
    let refreshes = engine.borrow().explorer_watch.refresh_count;
    assert!(
        (1..=4).contains(&refreshes),
        "a burst is batched into a few rebuilds, got {refreshes}"
    );
    assert_eq!(listing(&sub).len(), 400);
}

external_case!(
    burst_is_batched,
    modes: both,
    fixture: burst_folder,
    body: burst_of_files,
);

fn excluded_names_cause_no_rebuild<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let dir = root(engine);
    std::fs::write(dir.join("Thumbs.db"), "x").unwrap();
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git").join("index"), "x").unwrap();
    announce(engine, &dir.join("Thumbs.db"));
    announce(engine, &dir.join(".git").join("index"));
    idle_for(driver, engine, Duration::from_millis(800));
    assert!(!driver.screen_has("Thumbs.db"));
    assert_eq!(
        engine.borrow().explorer_watch.refresh_count,
        0,
        "changes under excluded names cause no rebuild"
    );

    std::fs::write(dir.join("visible53.txt"), "x").unwrap();
    announce(engine, &dir.join("visible53.txt"));
    wait_for(driver, engine, "a real change still lands", |d| {
        d.screen_has("visible53.txt")
    });
}

external_case!(
    excluded_names_ignored,
    modes: watch,
    fixture: burst_folder,
    body: excluded_names_cause_no_rebuild,
);

// ── The real OS watcher, no injected events ─────────────────────────────

fn real_watcher_nested_create<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    let sub = root(engine).join("nest53");
    // Let the watch registration happen before the change.
    idle_for(driver, engine, Duration::from_millis(200));
    std::fs::write(sub.join("os53.txt"), "o").unwrap();
    wait_for(driver, engine, "OS-delivered create listed", |d| {
        d.screen_has("os53.txt")
    });
}

external_case!(
    real_watcher_delivers_nested_create,
    modes: watch,
    fixture: nested_files,
    body: real_watcher_nested_create,
);
