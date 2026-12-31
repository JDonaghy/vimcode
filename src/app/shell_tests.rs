use super::*;

#[cfg(test)]
mod portable_entry_point_tests {
    //! Coverage for the two backend-neutral seams the macOS wrapper
    //! (`src/macos/mod.rs`) runs through. Both are un-gated, so these run in
    //! the ordinary Linux lanes even though `crate::macos` itself compiles
    //! only on a Mach-O host — which is the point: this fleet has no macOS
    //! cross-toolchain (see `src/macos/mod.rs`'s "Verifying this file without
    //! a Mac"), so without these the wrapper's inputs would be unguarded
    //! everywhere vimcode actually builds.

    use super::*;

    /// Any quadraui shell runner — `gtk::`, `tui::` or `macos::` — takes
    /// `A: ShellApp + 'static`. `crate::macos::run` relies on `App`
    /// satisfying it, and that call site is invisible to every lane this
    /// fleet can compile, so pin the bound here instead: `App` gaining a
    /// borrowed field would kill `'static` while leaving every existing GTK
    /// test green.
    ///
    /// Deliberately a bound assertion rather than a call — `run_with_shell`
    /// enters an event loop and never returns.
    #[test]
    fn app_is_runnable_by_any_quadraui_shell_runner() {
        fn assert_runnable<A: quadraui::ShellApp + 'static>() {}
        assert_runnable::<App>();
    }

    /// [`App::shell_config`] must hand the runner an activity bar that can
    /// actually be painted: every panel resolved to a non-empty glyph (the
    /// engine leaves `PanelDefinition.icon` empty because it is
    /// backend-agnostic), settings split out as a *bottom* item rather than
    /// left in the top list, and the title-bar band reserved — without it
    /// `render_content` has nowhere to paint the menu bar and the app opens
    /// with no menus at all.
    ///
    /// Needs a constructed `App`, so it rides the `gui`-gated headless
    /// constructor; the function under test is not `gui`-gated.
    #[cfg(feature = "gui")]
    #[test]
    fn shell_config_resolves_every_activity_bar_icon_and_reserves_the_title_bar() {
        let engine = Rc::new(RefCell::new(Engine::new_for_test()));
        let app = App::new_headless(engine);
        let cfg = app.shell_config();

        assert!(
            !cfg.panels.is_empty(),
            "no top-pinned panels: the activity bar would paint nothing"
        );
        for p in cfg.panels.iter().chain(cfg.bottom_items.iter()) {
            assert!(
                !p.icon.is_empty(),
                "panel {:?} reached the runner with an unresolved icon",
                p.id
            );
        }
        assert!(
            cfg.panels.iter().any(|p| p.id.as_str() == "panel:explorer"),
            "explorer missing from the top-pinned panels"
        );
        assert!(
            cfg.bottom_items
                .iter()
                .any(|p| p.id.as_str() == "bottom:settings"),
            "settings must be bottom-pinned, not left in the top list"
        );
        assert!(
            !cfg.panels
                .iter()
                .any(|p| p.id.as_str().starts_with("bottom:")),
            "a bottom: panel leaked into the top-pinned list"
        );

        assert!(
            cfg.has_title_bar && cfg.title_bar_height_lh > 1.0,
            "title-bar band not reserved: render_content paints the menu bar into it"
        );
        // The opt-in itself must reach the runner — a capable backend
        // (macOS's `MacBackend`) reads this flag to fold the reserved band
        // into the real titlebar instead of reserving space underneath it.
        // GTK/Win-GUI don't honour it yet (see the call site's comment in
        // `shell_config`), so setting it here is inert on them today, but
        // that is exactly why this must be a plain, unconditional assertion
        // rather than one gated on `target_os` — the Platform-Neutrality
        // Rule means `shell_config` cannot special-case macOS to set it.
        assert!(
            cfg.client_side_titlebar,
            "shell_config must opt into the client-side titlebar (quadraui#947) \
             unconditionally, not behind a target_os gate"
        );
        assert_eq!(cfg.min_sidebar_width, render::ALT_SIDEBAR_WIDTH_MIN as f32);
        assert_eq!(cfg.max_sidebar_width, render::ALT_SIDEBAR_WIDTH_MAX as f32);
        // The sidebar must *open* at the profile's own width rather
        // than inherit `ShellConfig::new`'s cell-flavoured 20.0, which on a
        // GUI backend is ~460px and left an 800px window no room for a
        // second editor tab. (This is a `gui`-gated test, so `self.units`
        // here is `UnitProfile::px()`.)
        assert_eq!(
            cfg.default_sidebar_width,
            render::UnitProfile::px().sidebar_width_lh,
            "shell_config must take the sidebar's opening width from the unit \
             profile, not leave quadraui's cell-flavoured 20.0 default in place"
        );
        // `compute_layout` clamps the opening width through the bounds above,
        // so an opening width outside them is silently discarded.
        assert!(
            cfg.default_sidebar_width >= cfg.min_sidebar_width
                && cfg.default_sidebar_width <= cfg.max_sidebar_width,
            "the opening width ({}) must survive compute_layout's own clamp \
             to {}..={}",
            cfg.default_sidebar_width,
            cfg.min_sidebar_width,
            cfg.max_sidebar_width,
        );
    }

    /// Makes the "closes the macOS/Win-GUI settings hot-reload
    /// gap for free" claim testable. `handle_poll_tick` calls
    /// `settings_file_changed` unconditionally every tick for every GUI
    /// backend (this constructor is the backend-neutral one).
    /// This drives that call site directly against a real `App` + `Engine`,
    /// pointed at a private temp file via `core::settings::TestSettingsPathGuard`
    /// (see that type's doc for why a thread-local override, not a `$HOME`
    /// mutation), and asserts the reload actually took: `line_numbers` moves
    /// from the constructor's default (`None`) to what the on-disk file
    /// says (`Absolute`) purely from calling `handle_poll_tick()`, with no
    /// file-monitor callback involved.
    ///
    /// This is a state assertion, not a painted-pixel one — state mutations
    /// like `engine.settings` are read by every frame (colorscheme,
    /// line-number gutter, tabstop, …), so there is no separate paint-path
    /// question, only whether the poll fired. A genuine pixel-level check
    /// needs `GtkDriver`/`ConformanceDriver` to expose a way to pump
    /// `AppLogic::tick` headlessly; as of the pinned quadraui rev neither
    /// does. Adding that pump is quadraui-side test infrastructure, so per
    /// CLAUDE.md's Platform-Neutrality Rule it belongs upstream, not here.
    #[cfg(feature = "gui")]
    #[test]
    fn handle_poll_tick_reloads_settings_changed_on_disk() {
        use crate::core::settings::{LineNumberMode, TestSettingsPathGuard};

        let tmp = std::env::temp_dir().join(format!(
            "vimcode_test_949_handle_poll_tick_{:?}.json",
            std::thread::current().id()
        ));
        std::fs::write(&tmp, r#"{"line_numbers":"Relative"}"#).expect("write temp settings.json");
        let _guard = TestSettingsPathGuard::install(tmp.clone());

        let engine = Rc::new(RefCell::new(Engine::new_for_test()));
        assert_eq!(
            engine.borrow().settings.line_numbers,
            LineNumberMode::Absolute,
            "precondition: the constructor's default must differ from the \
             on-disk value, or a reload would be indistinguishable from a no-op"
        );
        let mut app = App::new_headless(Rc::clone(&engine));
        let mut backend = quadraui::gtk::GtkBackend::new();

        app.handle_poll_tick(&mut backend);

        assert_eq!(
            engine.borrow().settings.line_numbers,
            LineNumberMode::Relative,
            "handle_poll_tick did not pick up the externally-edited settings file"
        );

        let _ = std::fs::remove_file(&tmp);
    }

    /// Mirrors `src/tui_main/app_on_tui_tests.rs`'s
    /// `undoable_disk_reload_2341::autoread_reload_from_disk_is_undoable_via_shell_app`
    /// for the GTK shell: `handle_poll_tick` reaches `Engine::check_file_changes`
    /// through the same `render::run_shared_tick_chores` → `Engine::poll_idle`
    /// chore list TUI's own `tick` runs (see that function's header comment),
    /// so a disk reload is one undoable step on this backend too.
    ///
    /// A state assertion, not a painted-pixel one — same reasoning as
    /// `handle_poll_tick_reloads_settings_changed_on_disk` just above: no
    /// `GtkDriver` pump for `AppLogic::tick` exists at the pinned quadraui
    /// rev, so this drives `handle_poll_tick` directly and reads
    /// `engine.buffer()` / `engine.dirty()` / `engine.message`, the exact
    /// state every frame paints unmodified.
    #[cfg(feature = "gui")]
    #[test]
    fn handle_poll_tick_reload_from_disk_is_undoable() {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_2341_gtk_reload_{:?}",
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        let path = dir.join("fixture.txt");
        std::fs::write(&path, "original text\n").expect("write fixture file");

        let mut inner = Engine::new_for_test();
        inner.new_tab(Some(&path));
        let engine = Rc::new(RefCell::new(inner));
        let mut app = App::new_headless(Rc::clone(&engine));
        let mut backend = quadraui::gtk::GtkBackend::new();

        // First tick, to get past any one-shot startup chores — mirrors the
        // sibling TUI driver test's identical settings-reload precaution.
        app.handle_poll_tick(&mut backend);
        engine.borrow_mut().settings.autoread = true;

        // An external tool throws the buffer's on-disk twin away.
        std::fs::write(&path, "changed on disk\n").expect("overwrite fixture file");
        {
            let mut e = engine.borrow_mut();
            let bid = e.active_buffer_id();
            e.buffer_manager.get_mut(bid).unwrap().file_mtime =
                Some(std::time::SystemTime::UNIX_EPOCH);
        }

        // `Engine::poll_idle` debounces the disk-change check to once every
        // 2 real seconds (`idle_last_file_check`, private to `Engine`) —
        // outrun it rather than reaching into `Engine` for a seam that
        // exists nowhere else.
        std::thread::sleep(std::time::Duration::from_millis(2100));
        app.handle_poll_tick(&mut backend);

        assert_eq!(engine.borrow().buffer().to_string(), "changed on disk\n");
        assert!(
            engine.borrow().message.contains("reloaded from disk")
                && engine.borrow().message.contains("u to restore"),
            "got: {}",
            engine.borrow().message
        );
        assert!(
            !engine.borrow().dirty(),
            "freshly reloaded text matches disk — not modified"
        );

        engine.borrow_mut().undo();
        assert_eq!(engine.borrow().buffer().to_string(), "original text\n");
        assert!(
            engine.borrow().dirty(),
            "restored pre-reload text differs from disk — modified"
        );

        engine.borrow_mut().redo();
        assert_eq!(engine.borrow().buffer().to_string(), "changed on disk\n");
        assert!(
            !engine.borrow().dirty(),
            "redoing back onto disk's own text clears the modified flag again"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `App::handle_poll_tick` and [`App::window_minimize`] route through
    /// `Backend::window()` rather than the GTK-only `self.window`/
    /// `PlatformWindowHandle` seam. That seam is `None` on macOS and Win-GUI,
    /// making both silent no-ops there. Black-box coverage of the positive
    /// path (a title reaching the OS window, minimize actually iconifying it)
    /// cannot be added here because:
    ///
    /// 1. `GtkBackend::window()` returns `Some` only once `self.window` is
    ///    set via `GtkBackend::set_window`, which needs a real
    ///    `gtk4::ApplicationWindow` requiring GTK initialized against a live
    ///    display. This repo's headless-testing strategy (`src/gtk/testing.rs`)
    ///    never calls `gtk::init()` (see that module's doc), so there is no
    ///    headless path to non-`None` `GtkBackend::window()`.
    /// 2. `GtkDriver::backend()` returns `&GtkBackend`, not `&mut GtkBackend`
    ///    — there is no `backend_mut()` — but `Backend::window()` needs
    ///    `&mut self`, so even a driver with a window attached couldn't
    ///    reach it from tests.
    /// 3. A hand-rolled fake `Backend` cannot work: `quadraui::Backend` is
    ///    a sealed trait, and `quadraui::testing::RecordingBackend` does not
    ///    override `window()`, inheriting the trait's default `None`.
    ///
    /// Live windowed runs are the only thing exercising the `Some` branch,
    /// which is why manual verification is a `SMOKE_TESTS` item. Closing
    /// this needs a quadraui-side testing hook (e.g. `GtkDriver::backend_mut()`)
    /// — a quadraui issue to file, not a vimcode workaround.
    #[cfg(feature = "gui")]
    #[test]
    fn gtk_backend_window_is_none_without_a_live_window_so_title_sync_and_minimize_stay_black_box_untestable(
    ) {
        use quadraui::Backend;

        let mut backend = quadraui::gtk::GtkBackend::new();
        assert!(
            backend.window().is_none(),
            "GtkBackend reported a window without ever calling set_window -- \
             if this fires, quadraui has changed and #1124's title-sync/\
             minimize path can likely now get real black-box coverage; see \
             this test's doc comment"
        );
    }

    /// `App::handle_poll_tick` drains `App::tab_visible_counts`,
    /// triggering `Engine::post_draw_apply_widths` — the contract every UI
    /// backend must call after each completed paint. A tab scrolled out of
    /// the visible tab bar by a resize, sidebar toggle, or opening many tabs
    /// could stay off-screen forever on GTK without this drain, with nothing
    /// to bring it back until an unrelated change touched `tab_scroll_offset`.
    /// TUI self-corrected within two frames via the same drain.
    ///
    /// Drives `App::handle_poll_tick` directly against a real `App` + `Engine`
    /// (see `handle_poll_tick_reloads_settings_changed_on_disk`'s doc for why).
    /// `tab_visible_counts` is normally populated by `paint_tab_bars_rung` from
    /// geometry already painted — here it's pushed by hand to isolate
    /// the wiring bug from the already-tested paint step.
    ///
    /// RED-verified: reverting the `tab_visible_counts` drain calling
    /// `post_draw_apply_widths` makes this red — `tab_scroll_offset` stays `0`.
    /// Confirmed by hand before committing.
    #[cfg(feature = "gui")]
    #[test]
    fn handle_poll_tick_scrolls_the_active_tab_back_into_view_on_gtk() {
        let engine = Rc::new(RefCell::new(Engine::new()));
        // Ten tabs, active tab is the last one opened (`new_tab` always
        // activates the tab it just created).
        for _ in 0..9 {
            engine.borrow_mut().new_tab(None);
        }
        let group_id = engine.borrow().active_group;
        assert_eq!(engine.borrow().active_group().active_tab, 9);
        assert_eq!(
            engine.borrow().active_group().tab_scroll_offset,
            0,
            "precondition: nothing has ever narrowed the bar, so the engine's \
             own default offset must start at 0 or this test wouldn't show \
             `handle_poll_tick` moving it"
        );

        let mut app = App::new_headless(Rc::clone(&engine));
        let mut backend = quadraui::gtk::GtkBackend::new();

        // Stand in for this frame's `TabBars` rung reporting a tab bar too
        // narrow to fit all ten tabs starting from offset 0 — exactly what
        // `paint_tab_bars_rung` would have pushed had a real frame painted
        // first.
        app.tab_visible_counts.borrow_mut().push((group_id, 20));

        app.handle_poll_tick(&mut backend);

        assert!(
            engine.borrow().active_group().tab_scroll_offset > 0,
            "handle_poll_tick did not apply this frame's painted tab-bar \
             width -- the active tab (index 9) can stay scrolled out of \
             view forever on GTK (#1165)"
        );
    }

    /// The GTK mirror of the pre-#1434 TUI shell's
    /// `take_requested_panel_echo_does_not_steal_focus` — a *reconciliation*
    /// `PanelChanged` (the one `Self::take_requested_panel` synthesizes to steer
    /// the runner's `ShellView` back to what the shadow `engine.app_shell`
    /// already believes, e.g. after a DAP reveal or keyboard accelerator)
    /// must only update `Self::last_shell_panel` bookkeeping — never call
    /// `Engine::focus_sidebar_panel` the way a genuine activity-bar click does.
    /// Without the `suppress_shell_panel_echo` guard, app-initiated switches
    /// would steal keyboard focus into the panel from whatever the app
    /// just focused (e.g. the editor, mid-DAP-launch).
    #[cfg(feature = "gui")]
    #[test]
    fn take_requested_panel_echo_does_not_steal_focus_on_gtk() {
        use quadraui::ShellApp;

        let engine = Rc::new(RefCell::new(Engine::new_for_test()));
        engine
            .borrow_mut()
            .app_shell
            .show_panel(&quadraui::WidgetId::new(PANEL_EXPLORER));
        engine.borrow_mut().session.explorer_visible = true;
        assert!(!engine.borrow().explorer_has_focus);

        let mut app = App::new_headless(Rc::clone(&engine));
        let _ = app.take_requested_panel(); // returns Some(explorer), arms suppress
        app.dispatch_shell_event(&quadraui::ShellEvent::PanelChanged {
            panel_id: quadraui::WidgetId::new(PANEL_EXPLORER),
        });

        assert!(
            !engine.borrow().explorer_has_focus,
            "the take_requested_panel echo must only update the runner-state \
             belief, not steal focus like a user click"
        );
    }

    /// `App::restore_window_geometry` gates on `Backend::window()`
    /// returning `Some`, exactly like `capture_window_and_apply_csd` does
    /// for CSD (see `gtk_backend_window_is_none_without_a_live_window_
    /// so_title_sync_and_minimize_stay_black_box_untestable`'s doc above)
    /// — so the one thing headlessly testable here is the
    /// retry-until-mapped contract: calling it against a `GtkBackend`
    /// nobody has attached a window to must be a complete no-op (no
    /// panic, and crucially `window_geometry_restored` stays `false` so
    /// `tick()` keeps retrying next frame instead of giving up on a
    /// window that simply isn't mapped yet).
    ///
    /// RED-verification note: symmetric with the neighbouring
    /// `gtk_backend_window_is_none_...` test's own note — before this fix
    /// `restore_window_geometry` did not exist at all (nothing restored
    /// anything, the bug this issue is about), so there is no
    /// "unfixed but present" version of *this* method to turn red. Its
    /// job is guarding the fix's shape (idempotent no-op until mapped)
    /// against regression going forward; the actual restore-something
    /// behaviour this issue fixes can only be confirmed on a live window
    /// — see this PR's `SMOKE_TESTS`.
    #[cfg(feature = "gui")]
    #[test]
    fn restore_window_geometry_is_a_noop_until_the_window_is_mapped() {
        let engine = Rc::new(RefCell::new(Engine::new_for_test()));
        engine.borrow_mut().session.window = core::session::WindowGeometry {
            width: 1000,
            height: 700,
            x: Some(10),
            y: Some(20),
            maximized: true,
        };
        let mut app = App::new_headless(Rc::clone(&engine));
        let mut backend = quadraui::gtk::GtkBackend::new();

        app.restore_window_geometry(&mut backend);

        assert!(
            !app.window_geometry_restored.get(),
            "restore_window_geometry must not mark itself done before \
             Backend::window() ever returns Some, or tick() would give up \
             retrying and the saved geometry would never actually be \
             applied once the window is mapped"
        );
    }

    /// `App::cached_window_geometry` is the save-side snapshot that
    /// `App::quit_and_save_session`/`App::save_session_and_exit` funnel through
    /// before `Engine::save_session_state` persists it. Before this fix,
    /// those sites wrote only `width`/`height` into `engine.session.window`
    /// — `x`/`y`/`maximized` were never saved no matter what `sync_window_title`
    /// cached, the exact bug this issue reports. This drives the cells directly
    /// (`sync_window_title`'s live-window dependency is the structural gap that
    /// `gtk_backend_window_is_none_...` documents, headlessly unreachable)
    /// and asserts the snapshot carries all five fields through — a data-plumbing
    /// assertion: these cells feed a session-file write, not a screen.
    #[cfg(feature = "gui")]
    #[test]
    fn cached_window_geometry_snapshots_position_and_maximized() {
        let engine = Rc::new(RefCell::new(Engine::new_for_test()));
        let app = App::new_headless(Rc::clone(&engine));

        app.cached_window_width.set(1000);
        app.cached_window_height.set(700);
        app.cached_window_x.set(Some(50));
        app.cached_window_y.set(Some(75));
        app.cached_window_maximized.set(true);

        let geo = app.cached_window_geometry();

        assert_eq!(geo.width, 1000);
        assert_eq!(geo.height, 700);
        assert_eq!(geo.x, Some(50));
        assert_eq!(geo.y, Some(75));
        assert!(geo.maximized);
    }

    /// The black-box GTK coverage the acceptance criteria
    /// asked for ("start with a session holding e.g. 1000x700 and verify
    /// the window's reported size; start with `maximized: true` and
    /// verify it's maximized") and the review found missing.
    /// `restore_window_geometry_is_a_noop_until_the_window_is_mapped`
    /// above only proves the retry-until-mapped *contract* — it never
    /// attaches a window, so it cannot observe a single pixel of the
    /// restore behaviour this issue is actually about.
    ///
    /// This drives a real `gtk4::ApplicationWindow`, attached via
    /// `quadraui::gtk::GtkBackend::set_window` (`pub fn`, the same call
    /// `quadraui::gtk::run::activate` makes in production — see that
    /// function for the identical `ApplicationWindow::builder()` shape
    /// this mirrors), then calls the *production* `restore_window_geometry`
    /// against it and reads back the *real* `WindowControl::bounds()`/
    /// `is_maximized()` — not a cached `Cell`, not a struct field.
    ///
    /// **RED verification: NOT executed, and this says so explicitly**
    /// rather than repeating the review's own complaint about an
    /// unverifiable claim. This worker's sandbox is macOS with no live
    /// desktop session attached to the test process, and — independent of
    /// that — `cargo test`'s worker-thread model makes `gtk4::init()`
    /// unusable here at all (see the macOS note below); there was no way
    /// to actually run this test to green, let alone flip
    /// `restore_window_geometry` back to a no-op and watch it go red, in
    /// this environment. This test's own runtime probe (`catch_unwind`
    /// around `gtk4::init()`) reflects that honestly by skipping rather
    /// than asserting anything. Whoever next runs this on a Linux machine
    /// with a live desktop should do that RED/GREEN check by hand — revert
    /// `restore_window_geometry`'s body to a no-op, confirm both
    /// assertions fail, restore it, confirm both pass — and record having
    /// done so, since nobody has yet.
    ///
    /// `#[ignore]`d for the identical reason as `src/gtk/testing.rs`'s
    /// `setup_gtk_clipboard_round_trips_yank_and_paste_through_real_
    /// backend_1100`: `gtk4::init()` needs a live windowing session
    /// (X11/Wayland, or macOS's native windowing). CI's headless
    /// GUI-feature job asserts `DISPLAY`/`WAYLAND_DISPLAY` are both unset
    /// before running `cargo test`, so this must stay `#[ignore]`d rather
    /// than runtime-skip only; run manually with `cargo test -- --ignored
    /// restore_window_geometry_applies_size_and_maximized_to_a_real_window`
    /// on a machine with a live desktop.
    ///
    /// **macOS note**: `gtk4-rs` asserts `gtk4::init()` runs on the
    /// process's main thread (Cocoa's own requirement) and *panics*
    /// rather than returning `Err` when it doesn't — and `cargo test`
    /// always runs each test on a worker thread, never the main one. The
    /// probe below wraps the call in `catch_unwind` (with the panic hook
    /// silenced for its duration, so a graceful skip doesn't print a
    /// misleading backtrace) specifically to turn that unconditional
    /// macOS panic into the same graceful skip a missing display gets on
    /// Linux — so on macOS this test *always* skips under the ordinary
    /// `cargo test` harness, `--ignored` or not; verifying it for real
    /// requires a single-main-threaded runner (a plain `fn main` calling
    /// the test function directly), which is out of scope for this issue.
    /// Linux (X11/Wayland) has no such restriction and is the platform
    /// this test can actually exercise end-to-end.
    #[cfg(feature = "gui")]
    #[test]
    #[ignore = "needs a live windowing session — gtk4::init() has no display \
                to talk to in headless CI; run with `cargo test -- --ignored` \
                on a machine with a live desktop (see doc comment)"]
    fn restore_window_geometry_applies_size_and_maximized_to_a_real_window() {
        use gtk4::prelude::*;
        use quadraui::Backend;

        let _paint = crate::test_paint::PaintGuard::acquire();

        // See this test's doc comment's "macOS note": `gtk4::init()`
        // panics (does not return `Err`) when called off the main thread,
        // which every `cargo test` worker thread is. Silence the panic
        // hook for the duration of the probe so that expected panic
        // doesn't print a backtrace that looks like a real failure.
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let init_result = std::panic::catch_unwind(gtk4::init);
        std::panic::set_hook(previous_hook);

        if !matches!(init_result, Ok(Ok(()))) {
            eprintln!(
                "skipping restore_window_geometry_applies_size_and_maximized_to_a_real_window: \
                 gtk4::init() did not succeed on this thread/platform (no live windowing \
                 session, or — on macOS — cargo test's worker thread isn't the main thread; \
                 see this test's doc comment)"
            );
            return;
        }

        let gapp = gtk4::Application::builder()
            .application_id("dev.vimcode.test.restore-window-geometry-1529")
            .build();
        let window = gtk4::ApplicationWindow::builder()
            .application(&gapp)
            .default_width(320)
            .default_height(240)
            .build();
        window.present();
        // Let the initial `present()` request land before seeding the
        // "before" measurement below, and after every later mutation, so
        // `bounds()`/`is_maximized()` read the window's settled state
        // rather than racing GTK4's asynchronous resize/maximize requests.
        let pump = || while gtk4::glib::MainContext::default().iteration(false) {};
        pump();

        let engine = Rc::new(RefCell::new(Engine::new_for_test()));
        engine.borrow_mut().session.window = core::session::WindowGeometry {
            width: 1000,
            height: 700,
            x: None,
            y: None,
            maximized: false,
        };
        let mut app = App::new_headless(Rc::clone(&engine));
        let mut backend = quadraui::gtk::GtkBackend::new();
        backend.set_window(window.clone());

        app.restore_window_geometry(&mut backend);
        pump();

        let bounds = backend
            .window()
            .expect("set_window was just called")
            .bounds()
            .expect("bounds() must succeed once a window is attached");
        assert_eq!(
            bounds.width.round() as i32,
            1000,
            "restore_window_geometry did not apply the saved width to the \
             real window"
        );
        assert_eq!(
            bounds.height.round() as i32,
            700,
            "restore_window_geometry did not apply the saved height to the \
             real window"
        );
        assert!(
            !matches!(backend.window().unwrap().is_maximized(), Ok(true)),
            "window must not be maximized when the saved session says \
             maximized: false"
        );

        // Second case, same window: `maximized: true` must actually
        // maximize it. `window_geometry_restored` reset by hand since a
        // real run only restores once per process lifetime; this test
        // exercises both branches of `clamped.maximized` against the one
        // window rather than tearing down and reattaching a second one.
        app.window_geometry_restored.set(false);
        engine.borrow_mut().session.window.maximized = true;
        app.restore_window_geometry(&mut backend);
        pump();

        assert!(
            matches!(backend.window().unwrap().is_maximized(), Ok(true)),
            "restore_window_geometry did not maximize the real window when \
             the saved session says maximized: true"
        );
    }

    /// A tab-bar width correction that doesn't move the active
    /// tab's resolved scroll offset must not schedule a redraw — the
    /// shared-code half of "spurious full repaints: idle tick returns
    /// Redraw ~4×/s with several tabs open". Backend-neutral (`TuiBackend`,
    /// no `gui` feature needed) because the bug lives in
    /// `render::run_shared_tick_chores`/`Engine::post_draw_apply_widths`,
    /// shared by both backends. This proves the fix reaches the real tick path
    /// (`App::handle_poll_tick` → `run_shared_tick_chores` → `self.draw_needed`),
    /// the exact signal `tick_dispatch` turns into `Reaction::Redraw`/`Continue`.
    ///
    /// Pushes directly into `App::tab_visible_counts` (the same technique
    /// `handle_poll_tick_scrolls_the_active_tab_back_into_view_on_gtk` uses),
    /// isolating the wiring bug from the already-tested paint step. On a
    /// pixel-measuring backend the measured width can wobble by a sub-pixel unit;
    /// this test reproduces that shape directly.
    ///
    /// RED-verified: reverting `Engine::post_draw_apply_widths` to its
    /// pre-#1722 contract makes this fail — a one-column wobble sets
    /// `draw_needed` instead of leaving it clear. Confirmed by hand.
    #[test]
    fn handle_poll_tick_does_not_redraw_on_a_cosmetic_tab_width_wobble() {
        let engine = Rc::new(RefCell::new(Engine::new()));
        // Three tabs, active = last (idx 2); each "[No Name]" tab is 16
        // display columns wide (see `Engine::tab_display_width`).
        engine.borrow_mut().new_tab(None);
        engine.borrow_mut().new_tab(None);
        let group_id = engine.borrow().active_group;

        let mut app = App::new_headless_with_backend(
            Rc::clone(&engine),
            Rc::new(RefCell::new(
                Box::new(quadraui::tui::TuiBackend::new()) as Box<dyn quadraui::Backend>
            )),
            render::UnitProfile::cell(),
        );
        let mut backend: Box<dyn quadraui::Backend> = Box::new(quadraui::tui::TuiBackend::new());

        // First tick: bar only wide enough for one tab (16 <= 30 < 32) —
        // a real correction, since the active tab (idx 2) wasn't visible
        // at the engine's default offset.
        app.tab_visible_counts.borrow_mut().push((group_id, 30));
        app.handle_poll_tick(&mut *backend);
        assert!(
            app.draw_needed.get(),
            "test setup: narrowing the bar enough to hide the active tab \
             must schedule a redraw"
        );
        app.draw_needed.set(false);

        // Second tick: one column narrower, still only enough for exactly
        // one tab — the resolved scroll offset is identical, so nothing
        // painted this frame would differ from what's already on screen.
        app.tab_visible_counts.borrow_mut().push((group_id, 29));
        app.handle_poll_tick(&mut *backend);
        assert!(
            !app.draw_needed.get(),
            "a one-column tab-bar width wobble with no effect on which tab \
             is scrolled into view must not schedule a redraw (#1722) — on \
             a pixel-measuring backend (GTK/Win-GUI/macOS) this is exactly \
             the kind of sub-pixel-rounding noise that forced a redraw \
             every ~250ms idle tick with several tabs open"
        );
    }

    /// [`App::shell_config`] must seed
    /// `quadraui::ShellConfig::with_sidebar_visible(false)` for the two
    /// launch kinds [`crate::core::Engine::sidebar_forced_hidden_by_launch`]
    /// names — no-workspace and file-argument — so the real, painting
    /// runner's sidebar bit already starts hidden on frame 1, before
    /// `sync_runner_sidebar_visibility` ever gets a `UiEvent` to run from.
    /// `explorer_visible_on_startup` is pinned `true` on both to prove the
    /// force wins over the setting, not merely that the setting happens to
    /// agree.
    ///
    /// A directory-argument launch must instead keep today's behaviour of
    /// leaving `ShellConfig`'s own default (visible) in place regardless
    /// of settings — `shell_config()` deliberately never reads
    /// `derived_sidebar_visible()`'s full settings/session formula, only
    /// the narrower by-launch-kind force, so it cannot override a test
    /// fixture (or any other engine mutator) that opened or hid a sidebar
    /// panel on the shadow `app_shell` directly before `shell_config()`
    /// ever ran. `explorer_visible_on_startup` is left `false` (the
    /// engine's own default) on this third case specifically to prove that
    /// point: the runner still starts visible even though the setting
    /// alone would derive `false`.
    ///
    /// Backend-neutral (`TuiBackend`, no `gui` feature needed) — the
    /// formula lives in `core::engine::sidebar`, not in any backend.
    #[test]
    fn shell_config_seeds_sidebar_hidden_only_for_the_forced_launch_kinds() {
        fn tui_backend() -> Rc<RefCell<Box<dyn quadraui::Backend>>> {
            Rc::new(RefCell::new(
                Box::new(quadraui::tui::TuiBackend::new()) as Box<dyn quadraui::Backend>
            ))
        }

        // No-workspace startup: forced hidden regardless of the setting.
        let mut no_workspace_engine = Engine::new_for_test();
        no_workspace_engine.settings.swap_file = false;
        no_workspace_engine.settings.explorer_visible_on_startup = true;
        no_workspace_engine.startup_into_no_workspace_for_test();
        let app = App::new_headless_with_backend(
            Rc::new(RefCell::new(no_workspace_engine)),
            tui_backend(),
            render::UnitProfile::px(),
        );
        assert!(
            !app.shell_config().sidebar_visible,
            "shell_config() must seed a hidden sidebar for the \
             no-workspace state even when explorer_visible_on_startup \
             is true"
        );

        // A directory argument routes through `Engine::open_folder`, which
        // calls `std::env::set_current_dir` — a process-wide write that
        // must be excluded from every concurrent harness paint (see
        // `test_cwd`'s module doc), so the directory scenario below runs
        // under an exclusive `CwdGuard`. `suppress_disk_saves` keeps
        // `session.add_recent_workspace` (called from `open_folder`) out of
        // the real `~/.config/vimcode/session.json`, and `swap_file = false`
        // on every fixture engine below keeps `open_file_with_mode` from
        // writing a real swap file into the scratch dir.
        crate::core::session::suppress_disk_saves();
        let _cwd = crate::test_cwd::CwdGuard::new();
        let dir = crate::harness::scratch_dir("vimcode_shell_config_sidebar_startup_2149");
        std::fs::create_dir_all(&dir)
            .expect("test must be able to create its own scratch directory");
        let file_path = dir.join("scratch.txt");
        std::fs::write(&file_path, "x").expect("test must be able to write its scratch file");

        // File-argument startup: forced hidden regardless of the setting.
        let mut file_engine = Engine::new_for_test();
        file_engine.settings.swap_file = false;
        file_engine.settings.explorer_visible_on_startup = true;
        file_engine.startup_without_session_restore(Some(&file_path));
        let app = App::new_headless_with_backend(
            Rc::new(RefCell::new(file_engine)),
            tui_backend(),
            render::UnitProfile::px(),
        );
        assert!(
            !app.shell_config().sidebar_visible,
            "shell_config() must seed a hidden sidebar for a \
             file-argument launch even when explorer_visible_on_startup \
             is true"
        );

        // Directory-argument startup: not a forced-hidden launch kind, so
        // the runner keeps `ShellConfig`'s own default (visible) —
        // regardless of `explorer_visible_on_startup`, left at its
        // engine-default `false` here specifically to prove that.
        let mut dir_engine = Engine::new_for_test();
        dir_engine.settings.swap_file = false;
        dir_engine.startup_without_session_restore(Some(&dir));
        let app = App::new_headless_with_backend(
            Rc::new(RefCell::new(dir_engine)),
            tui_backend(),
            render::UnitProfile::px(),
        );
        assert!(
            app.shell_config().sidebar_visible,
            "shell_config() must not force a directory-argument launch's \
             sidebar hidden, even with explorer_visible_on_startup at its \
             own false default — it must keep ShellConfig's own default \
             (visible) in place"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pane shrinking — a real window resize, or a diff pane opened into
    /// a window shorter than it was laid out for — must re-run cursor
    /// visibility off the geometry change alone. Nothing else does: the
    /// keystroke that would normally call `ensure_cursor_visible` hasn't
    /// happened, only the idle tick that measures the new viewport.
    ///
    /// Drives the real tick path (`App::handle_poll_tick`, shared by both
    /// backends through `render::run_shared_tick_chores`) against a diff
    /// window whose cursor sits deep in the inserted block: a tall first
    /// tick leaves it comfortably on screen, then a second tick delivers a
    /// 3-row pane and the cursor's painted row must still land inside it.
    ///
    /// Backend-neutral (`TuiBackend`) — the wiring under test lives in
    /// shared `render` code, not in any backend.
    #[test]
    fn handle_poll_tick_keeps_the_diff_cursor_in_view_after_a_pane_shrinks() {
        let dir = crate::harness::scratch_dir("vimcode_diff_resize_cursor_vis_2276");
        std::fs::create_dir_all(&dir).expect("test must be able to create its own scratch dir");
        let f1 = dir.join("left.txt");
        let f2 = dir.join("right.txt");
        let tail: String = (0..40).map(|i| format!("tail {i}\n")).collect();
        let new_block: String = (0..25).map(|i| format!("new {i}\n")).collect();
        std::fs::write(&f1, format!("s0\ns1\n{tail}")).expect("write left fixture");
        std::fs::write(&f2, format!("s0\ns1\n{new_block}{tail}")).expect("write right fixture");

        let mut engine = Engine::new_for_test();
        engine.settings.swap_file = false;
        // Keep the host's real settings.json out of this fixture's
        // minimap/wrap settings — see `ignore_current_settings_file`'s doc.
        engine.ignore_current_settings_file();
        engine
            .open_file_with_mode(&f1, crate::core::engine::OpenMode::Permanent)
            .expect("open left fixture");
        engine.execute_command(&format!("diffsplit {}", f2.display()));
        let (a, b) = engine
            .diff_window_pair
            .expect("diffsplit must pair the two diff windows");
        // Expanded view (nothing folded away) so a painted row and an
        // aligned-sequence index coincide for the window under test —
        // keeps the assertion below simple.
        engine.diff_toggle_hide_unchanged();
        assert!(!engine.diff_unchanged_hidden);
        engine.active_tab_mut().active_window = b;
        // Deep in the inserted block — row 14 of the aligned sequence,
        // well past a 3-row viewport.
        engine.windows.get_mut(&b).unwrap().view.cursor.line = 14;
        let _ = a; // left window only needed for the window_rects below.

        let engine = Rc::new(RefCell::new(engine));
        let mut app = App::new_headless_with_backend(
            Rc::clone(&engine),
            Rc::new(RefCell::new(
                Box::new(quadraui::tui::TuiBackend::new()) as Box<dyn quadraui::Backend>
            )),
            render::UnitProfile::cell(),
        );
        let mut backend: Box<dyn quadraui::Backend> = Box::new(quadraui::tui::TuiBackend::new());
        let theme = render::Theme::from_name(&engine.borrow().settings.colorscheme);

        // First tick: a 20-row pane comfortably fits the cursor — the
        // "already visible" baseline the shrink below changes.
        let tall_rects = vec![
            (a, WindowRect::new(0.0, 0.0, 40.0, 20.0)),
            (b, WindowRect::new(40.0, 0.0, 40.0, 20.0)),
        ];
        let tall_screen = render::build_screen_layout(
            &engine.borrow(),
            &theme,
            &tall_rects,
            1.0,
            1.0,
            false,
            0.0,
            render::TUI_MINIMAP_SIZING,
        );
        *app.cached_screen_layout.borrow_mut() = Some(tall_screen);
        app.handle_poll_tick(&mut *backend);
        assert_eq!(
            engine.borrow().windows[&b].view.scroll_top,
            0,
            "test setup: the cursor must already be comfortably inside the tall pane"
        );

        // Second tick: the pane shrinks to 3 rows — e.g. the window got
        // shorter, or this diff pane was laid out for 20 rows but opened
        // into one only 3 tall. Nothing else re-clamps `scroll_top` off a
        // pure geometry change.
        let short_rects = vec![
            (a, WindowRect::new(0.0, 0.0, 40.0, 3.0)),
            (b, WindowRect::new(40.0, 0.0, 40.0, 3.0)),
        ];
        let short_screen = render::build_screen_layout(
            &engine.borrow(),
            &theme,
            &short_rects,
            1.0,
            1.0,
            false,
            0.0,
            render::TUI_MINIMAP_SIZING,
        );
        *app.cached_screen_layout.borrow_mut() = Some(short_screen);
        app.handle_poll_tick(&mut *backend);

        let e = engine.borrow();
        let rows = e
            .diff_painted_rows(b)
            .expect("window b still has aligned diff data");
        let top = e
            .diff_top_position(b, &rows)
            .expect("top position resolves");
        let aligned = &e.diff_aligned[&b];
        let cursor_line = e.windows[&b].view.cursor.line;
        let cursor_row = aligned
            .iter()
            .position(|entry| entry.source_line == Some(cursor_line))
            .expect("cursor line is present in the aligned sequence");
        let cursor_painted = rows
            .iter()
            .position(|&r| r == cursor_row)
            .expect("cursor row is painted");
        let vp = e.effective_viewport_lines();
        assert!(
            cursor_painted >= top && cursor_painted < top + vp,
            "cursor's painted row {cursor_painted} is outside the shrunk \
             viewport [{top}, {}) after the pane-resize tick",
            top + vp
        );
        drop(e);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
