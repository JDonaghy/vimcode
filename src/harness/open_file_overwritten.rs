//! Driver-tier black-box tests: a file that is open in the editor is
//! overwritten by another program, and the OS file watcher delivers the
//! change.
//!
//! `Engine::check_file_changes` polls for the same thing every two seconds.
//! Each scenario lets that poll run once up front and then finishes waiting
//! well inside its interval, so the watcher is what reloads the buffer.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use quadraui::testing::ConformanceDriver;
use quadraui::NamedKey;

use crate::core::Engine;
use crate::harness::rest_client::DrivesIdle;

/// Shorter than the poll's two-second interval.
const WATCHER_WAIT: Duration = Duration::from_millis(1700);

fn open_file(tag: &str, text: &str) -> Engine {
    let dir = crate::harness::scratch_dir(&format!("vimcode_test_overwritten_{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("open.txt");
    std::fs::write(&path, text).unwrap();
    let mut engine = Engine::new_for_test();
    engine.cwd = dir;
    engine.open_file_in_tab(&path);
    engine
}

fn open_path(engine: &RefCell<Engine>) -> PathBuf {
    engine.borrow().cwd.join("open.txt")
}

fn wait_for<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
    what: &str,
    cond: impl Fn(&D) -> bool,
) {
    let deadline = Instant::now() + WATCHER_WAIT;
    loop {
        driver.drive_idle_once(engine);
        if cond(driver) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for: {what}\nframe: {:?}",
            driver.inventory()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn ex<D: ConformanceDriver>(driver: &mut D, command: &str) {
    driver.type_text(command);
    driver.press_named(NamedKey::Enter);
}

macro_rules! both_backends {
    ($name:ident, $fixture:expr, $body:path) => {
        mod $name {
            use super::*;

            #[cfg(feature = "gui")]
            #[test]
            fn gtk() {
                let mut h = crate::gtk::testing::conformance_harness($fixture("gtk"), 800, 480);
                $body(&mut h.driver, &h.engine);
            }

            #[test]
            fn tui() {
                let mut h = crate::tui_main::testing::conformance_harness($fixture("tui"), 100, 30);
                $body(&mut h.driver, &h.engine);
            }
        }
    };
}

// ── `u` after the reload ────────────────────────────────────────────────

fn undo_restores_the_overwritten_text<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    driver.drive_idle_once(engine);
    driver.type_text("iTYPED ");
    driver.press_named(NamedKey::Escape);
    ex(driver, ":w");
    assert!(driver.screen_has("TYPED original"), "precondition");

    std::fs::write(open_path(engine), "outside text\n").unwrap();
    wait_for(driver, engine, "the overwritten text", |d| {
        d.screen_has("outside text")
    });
    assert!(
        driver.screen_has("u to restore"),
        "the message must say the reload can be undone: {:?}",
        driver.inventory()
    );

    driver.type_text("u");
    assert!(
        driver.screen_has("TYPED original"),
        "one `u` must restore the text as it was just before the reload: {:?}",
        driver.inventory()
    );
}

both_backends!(
    undo_restores_text,
    |t: &str| open_file(&format!("undo_{t}"), "original\n"),
    undo_restores_the_overwritten_text
);

// ── The cursor after a file shrinks ─────────────────────────────────────

fn search_after_shrink<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    driver.drive_idle_once(engine);
    driver.type_text("G");
    std::fs::write(open_path(engine), "short now\n").unwrap();
    wait_for(driver, engine, "the shorter text", |d| {
        d.screen_has("short now")
    });
    driver.type_text("/now");
    driver.press_named(NamedKey::Enter);
    driver.type_text("iX");
    assert!(
        driver.screen_has("short Xnow"),
        "the cursor must be back inside the shorter file: {:?}",
        driver.inventory()
    );
}

both_backends!(
    cursor_stays_inside_a_shrunk_file,
    |t: &str| open_file(&format!("shrink_{t}"), &"line\n".repeat(20)),
    search_after_shrink
);

// ── Source Control discard shrinks the open file ────────────────────────

fn open_committed_then_grown(tag: &str) -> Engine {
    let engine = open_file(tag, "short now\n");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(&engine.cwd)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "open.txt"]);
    git(&["commit", "-q", "-m", "base"]);
    let grown = format!("short now\n{}", "line\n".repeat(20));
    std::fs::write(engine.cwd.join("open.txt"), grown).unwrap();
    let mut reopened = Engine::new_for_test();
    reopened.cwd = engine.cwd.clone();
    reopened.open_file_in_tab(&engine.cwd.join("open.txt"));
    reopened
}

fn search_after_discard<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &RefCell<Engine>,
) {
    driver.type_text("G");
    engine.borrow_mut().sc_discard_file("open.txt");
    driver.type_text("/now");
    driver.press_named(NamedKey::Enter);
    driver.type_text("iX");
    assert!(
        driver.screen_has("short Xnow"),
        "the cursor must be back inside the discarded file: {:?}",
        driver.inventory()
    );
}

#[cfg(not(target_os = "windows"))]
both_backends!(
    cursor_stays_inside_a_discarded_file,
    |t: &str| open_committed_then_grown(&format!("discard_{t}")),
    search_after_discard
);

// ── vimcode's own save ──────────────────────────────────────────────────

fn own_save_is_silent<D: ConformanceDriver + DrivesIdle>(driver: &mut D, engine: &RefCell<Engine>) {
    driver.drive_idle_once(engine);
    driver.type_text("iTYPED ");
    driver.press_named(NamedKey::Escape);
    ex(driver, ":w");
    // Unsaved typing that follows a save at once must not be met with a
    // dialog about the save itself.
    driver.type_text("iMORE ");
    driver.press_named(NamedKey::Escape);
    let deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < deadline {
        driver.drive_idle_once(engine);
        assert!(
            !driver.screen_has("reloaded") && engine.borrow().dialog.is_none(),
            "a save made by vimcode is not an outside change: {:?}",
            driver.inventory()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

both_backends!(
    own_save_is_not_an_outside_change,
    |t: &str| open_file(&format!("ownsave_{t}"), "original\n"),
    own_save_is_silent
);

// ── Unsaved edits: the "File Changed" dialog ────────────────────────────

/// TUI only: GTK shows this buttons-only dialog natively, outside the
/// painted frame.
#[test]
fn dialog_reload_of_unsaved_edits_can_be_undone_tui() {
    let mut h =
        crate::tui_main::testing::conformance_harness(open_file("dialog", "original\n"), 100, 30);
    let (driver, engine) = (&mut h.driver, &h.engine);
    driver.drive_idle_once(engine);
    driver.type_text("iUNSAVED ");
    driver.press_named(NamedKey::Escape);

    std::fs::write(open_path(engine), "outside text\n").unwrap();
    wait_for(driver, engine, "the File Changed dialog", |d| {
        d.screen_has("File Changed")
    });
    driver.type_text("r");
    assert!(
        driver.screen_has("outside text"),
        "{:?}",
        driver.inventory()
    );

    driver.type_text("u");
    assert!(
        driver.screen_has("UNSAVED original"),
        "`u` must bring back the unsaved edits the reload replaced: {:?}",
        driver.inventory()
    );
}
