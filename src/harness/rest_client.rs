//! Driver-tier black-box tests for the bundled `contrib/extensions/rest-client`
//! extension.
//!
//! # Why this loads the real, shipped Lua
//!
//! This module loads the actual file the extension ships —
//! `contrib/extensions/rest-client/rest_client.lua` — via
//! [`crate::core::plugin::PluginManager::load_plugins_dir`] pointed straight
//! at the on-disk directory, exactly as the path `Engine::plugin_init` takes for
//! a real installed extension (one `.lua` file per top-level entry in the
//! extension's own directory, no `init.lua` wrapper — see that function's own
//! doc). A regression in the shipped extension is caught here the way it would
//! hit a user, not via a hand-rolled parallel fixture that could quietly drift
//! from what ships.
//!
//! # Zero extension-specific Rust (epic #1403 / GOALS.md's Platform-
//! Neutrality Rule)
//!
//! `rest_client.lua` is pure `vimcode.*`/`ui.*` Lua — `ui.widget`,
//! `vimcode.ui.open`, `vimcode.http.request`, `vimcode.json.{encode,decode}`,
//! `vimcode.storage.{get,set}`, `vimcode.command`. Nothing in this module
//! adds extension-specific code to `src/core/`; every API the extension calls
//! already shipped.
//!
//! # Seven views, one hub
//!
//! `rest_client.lua`'s own module doc explains the view split in detail;
//! in short: the Request view (`rest_client:request`) is a `form`-kind hub
//! carrying URL/method/body/status, dedicated Headers/Params add fields,
//! plus navigation buttons, and Headers/Params (`data_table`-kind,
//! read-only), Response (`text_display`-kind), History (`list`-kind),
//! Collections (`tree`-kind) and Environment (another `form`) are each
//! opened via their own `vimcode.ui.open` call. Every `vimcode.ui.open`
//! view's name is minted fresh per call — see that function's own doc
//! (`src/core/plugin.rs`) — so every scenario below that reopens a tab it
//! already visited opens a brand new one, never switches back to the old.
//!
//! # Driving navigation via `Engine::plugin_run_command`, not typed `:`
//!
//! Every scenario below opens a view's tab via [`open_tab`], which calls
//! [`Engine::plugin_run_command`] directly on the harness's exposed
//! `Rc<RefCell<Engine>>` rather than typing `:RestClient<Enter>` through the
//! driver. That is deliberate: several scenarios are still focused on a
//! `text`/`text_area` field (URL, the Environment buffer) at the moment they
//! need to switch views, and a literal `:` keystroke there would be inserted
//! into the focused field's value instead of opening the command line —
//! exactly as it should, since a focused field has first claim on every
//! printable key. `plugin_run_command` is the identical dispatch a real
//! `:RestClient<Enter>` reaches once the ex-command parser has resolved the
//! name (`PluginManager::call_command`), so the command registration and
//! the view-opening wiring are still exercised end to end — only the literal
//! keystrokes of the ex-command parser itself are skipped. `ConformanceHarness::engine`
//! is exposed for precisely this kind of "reach past painted text" need.
//!
//! Every *behaviour* under test — typing into fields, clicking buttons,
//! editing table cells, the async HTTP round trip, cross-reload persistence
//! — is still driven through real [`quadraui::testing::ConformanceDriver`]
//! calls and asserted only on painted output (plus, for "did the server
//! receive this header", on what a real loopback `TcpListener` captured —
//! painted output cannot show that at all, so it is the only correctness
//! signal available for that one assertion; every other assertion in this
//! module reads [`ConformanceDriver::screen_has`]).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use quadraui::testing::ConformanceDriver;
use quadraui::NamedKey;

use crate::core::Engine;

/// Absolute path to the real, shipped extension this module drives —
/// `env!("CARGO_MANIFEST_DIR")` rather than a relative path so the test
/// doesn't depend on the test binary's current directory.
fn extension_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("contrib/extensions/rest-client")
}

/// Load the real on-disk extension into `engine`, mirroring the harvest
/// `Engine::plugin_init` performs for a real installed extension (panel
/// registrations into `ext_panels`, then the manager itself). Shared by
/// every fixture builder in this module, same rationale as
/// `crate::harness::plugin_view::load_fixture_plugin`.
///
/// No `vimcode.ui.open` view exists yet at this point — unlike the old
/// `vimcode.ui.register_view` API, a v3 view is minted only once a
/// `:RestClient*` command actually opens one, so there is nothing to
/// sanity-check here beyond a clean load.
fn load_extension(engine: &mut Engine) {
    engine.settings.use_nerd_fonts = Some(false);
    crate::icons::set_nerd_fonts(false);
    engine.settings.plugins_enabled = true;
    // A machine with real plugins installed would otherwise contribute its
    // own registrations here (see `crate::harness::plugin_panel`'s same
    // guard).
    engine.ext_panels.clear();
    engine.plugin_views.clear();

    let mut pm = crate::core::plugin::PluginManager::new().expect("lua state");
    pm.load_plugins_dir(&extension_dir(), &[]);
    assert!(
        pm.plugins.iter().all(|p| p.error.is_none()),
        "contrib/extensions/rest-client must load cleanly; errors: {:?}",
        pm.plugins
            .iter()
            .filter_map(|p| p.error.clone())
            .collect::<Vec<_>>()
    );
    for (name, panel) in &pm.panels {
        engine
            .ext_panel_sections_expanded
            .insert(name.clone(), vec![true; panel.sections.len()]);
        engine.ext_panels.insert(name.clone(), panel.clone());
    }
    engine.set_plugin_manager(pm);
}

/// Build a fresh engine with the extension loaded and the sidebar parked on
/// a non-explorer panel (mirrors `crate::harness::plugin_view`'s fixtures —
/// see that module's own doc for why: the Explorer panel's `TreeView`
/// would otherwise intercept clicks via its stale cached rect).
pub fn engine_with_extension() -> Engine {
    let mut engine = Engine::new_for_test();
    load_extension(&mut engine);
    engine.app_shell.show_panel(&quadraui::WidgetId::new(
        crate::core::engine::sidebar::PANEL_SETTINGS,
    ));
    engine
}

// ── Cross-backend idle/repaint seam ─────────────────────────────────────
//
// `TuiDriver` and `GtkDriver` have no shared *trait* method for "advance
// one tick of async/idle work and repaint": `TuiDriver::tick()` is a
// concrete method with no `GtkDriver` equivalent at all —
// `src/gtk/testing.rs`'s own `busy_status_shows_running_tool_call_and_
// elapsed_time_via_gtk_driver` test documents exactly this gap ("`GtkDriver`
// has no `tick()`") and instead drives `Engine::poll_idle()` directly
// followed by an explicit `render()`. A local trait implemented for both
// (Rust's orphan rule allows implementing a local trait for a foreign type)
// lets every scenario body below stay genuinely backend-neutral rather than
// being duplicated once per backend for this one seam.

pub trait DrivesIdle {
    /// Advance one tick of whatever makes async work progress, and repaint.
    fn drive_idle_once(&mut self, engine: &RefCell<Engine>);
    /// Force an immediate repaint with no dispatch/poll — used after a
    /// direct [`Engine::plugin_run_command`] call, which (like any other
    /// engine mutation made without going through `dispatch`) does not
    /// repaint on its own.
    fn repaint(&mut self);
}

impl<A: quadraui::AppLogic> DrivesIdle for quadraui::tui::testing::TuiDriver<A> {
    fn drive_idle_once(&mut self, _engine: &RefCell<Engine>) {
        self.tick();
    }
    fn repaint(&mut self) {
        self.render();
    }
}

#[cfg(feature = "gui")]
impl<A: quadraui::AppLogic> DrivesIdle for quadraui::gtk::testing::GtkDriver<A> {
    fn drive_idle_once(&mut self, engine: &RefCell<Engine>) {
        engine.borrow_mut().poll_idle();
        self.render();
    }
    fn repaint(&mut self) {
        self.render();
    }
}

/// Open `command`'s view as a new editor-area tab. See this module's own
/// doc ("Driving navigation via `Engine::plugin_run_command`") for why this
/// calls the engine directly rather than typing `:command<Enter>`.
fn open_tab<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    command: &str,
) {
    let opened = engine.borrow_mut().plugin_run_command(command, "");
    assert!(
        opened,
        "{command:?} must be a command the rest-client extension registers"
    );
    driver.repaint();
}

/// Poll (via [`DrivesIdle::drive_idle_once`]) until `needle` is painted or
/// `timeout` elapses.
fn wait_for<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    needle: &str,
    timeout: Duration,
) {
    let deadline = std::time::Instant::now() + timeout;
    while !driver.screen_has(needle) && std::time::Instant::now() < deadline {
        driver.drive_idle_once(engine);
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How long a scenario waits for the fixture server's response to land —
/// generous because the request goes through a real `curl` child process
/// (`Engine::spawn_http_request`), not a mock.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The status line's method/elapsed/size separator
/// (`string.format("%d · %dms · %dB", ...)` in `rest_client.lua`) — waiting
/// for it (rather than for a literal status code) proves the callback
/// actually fired, independent of which scenario's status text follows it.
const STATUS_SEPARATOR: &str = "\u{b7}";

fn painted<D: ConformanceDriver>(driver: &D) -> Vec<String> {
    driver
        .inventory()
        .text_runs()
        .iter()
        .map(|r| r.text.clone())
        .collect()
}

/// Keyboard-only: a `ViewBody::Widget` (every `vimcode.ui.open` view) has
/// no mouse-click routing at all yet (`src/render/plugin_view_body.rs`'s
/// "Widget (v3 `vimcode.ui.open`)" section wires only paint and keyboard —
/// `ConformanceDriver::click_text` has nothing to land on), so every
/// helper below drives focus with `Tab`/`Enter` exclusively, never a
/// click.
///
/// Field order (`rest_client.lua`'s `rest_client:request` view, 0-based):
/// `0 hdr(label) 1 url 2 method 3 body 4 header_key 5 header_value
/// 6 add_header 7 param_key 8 param_value 9 add_param 10 send 11 save
/// 12 status(read_only) 13 open_headers 14 open_params 15 open_response
/// 16 open_history 17 open_collections 18 open_env`. Tab traversal skips
/// the two non-interactive rows (0, 12), so the focusable sequence is
/// `url, method, body, header_key, header_value, add_header, param_key,
/// param_value, add_param, send, save, open_headers, open_params,
/// open_response, open_history, open_collections, open_env`.
///
/// Presses `Tab` once — the *only* way to reach `url`, the first stop in
/// that sequence: a fresh `rest_client:request` `ui.widget` starts with
/// **no** field focused at all (unlike the old declarative field-stack
/// view, nothing auto-focuses the first field when a `vimcode.ui.open`
/// view showing it opens), and `quadraui::Form`'s own focus traversal
/// treats "nothing focused" as "enter from the start" on the very first
/// `Tab`. **Must be the first interaction a test makes with the Request
/// widget**: every open of this view (the "RestClient" command, or a nav
/// button) places the *same* underlying widget id, so its `FormState`
/// (and whatever was last focused) persists across every later reopen
/// within the same test — every scenario below that reopens "RestClient"
/// after already having driven it elsewhere (e.g. [`activate_add_header`]
/// having left focus on `add_header`) therefore Tabs onward from *that*
/// field instead of calling this again.
fn type_url<D: ConformanceDriver>(driver: &mut D, url: &str) {
    driver.press_named(NamedKey::Tab);
    driver.type_text(url);
}

/// From `url` (where [`type_url`] leaves focus): types `key`/`value` into
/// the Headers "add a row" fields and activates `add_header` — three
/// `Tab`s reaches `header_key`, one more `header_value`, one more
/// `add_header`, activated with `Enter`.
///
/// `Enter`, not a click, activates the button — clicking is unavailable
/// at all here, see this section's own doc.
fn activate_add_header<D: ConformanceDriver>(driver: &mut D, key: &str, value: &str) {
    for _ in 0..3 {
        driver.press_named(NamedKey::Tab);
    }
    driver.type_text(key);
    driver.press_named(NamedKey::Tab);
    driver.type_text(value);
    driver.press_named(NamedKey::Tab);
    driver.press_named(NamedKey::Enter);
}

/// From `url` (where [`type_url`] leaves focus): nine `Tab`s reaches
/// `send`, activated with `Enter` — see [`activate_add_header`]'s own doc
/// for why `Enter`, not a click.
fn activate_send_from_url<D: ConformanceDriver>(driver: &mut D) {
    for _ in 0..9 {
        driver.press_named(NamedKey::Tab);
    }
    driver.press_named(NamedKey::Enter);
}

/// From `add_header` (where [`activate_add_header`] leaves focus —
/// activating a button does not itself move it): four `Tab`s reaches
/// `send`, activated with `Enter`. Used instead of
/// [`activate_send_from_url`] when a scenario reopens "RestClient" after
/// already having called [`activate_add_header`] on it (see [`type_url`]'s
/// own doc on why only the *first* interaction may assume a fresh,
/// unfocused widget).
fn activate_send_from_add_header<D: ConformanceDriver>(driver: &mut D) {
    for _ in 0..4 {
        driver.press_named(NamedKey::Tab);
    }
    driver.press_named(NamedKey::Enter);
}

/// From `send` (where [`activate_send_from_url`] leaves focus — activating
/// a button does not itself move it): four `Tab`s reaches the Request
/// view's "Response" nav button (`open_response`), activated with `Enter`.
fn activate_open_response<D: ConformanceDriver>(driver: &mut D) {
    for _ in 0..4 {
        driver.press_named(NamedKey::Tab);
    }
    driver.press_named(NamedKey::Enter);
}

// ── Shared scenario bodies ──────────────────────────────────────────────

/// Fill the URL, send, and assert the painted status line and the
/// pretty-printed JSON body.
///
/// Every keystroke reaches the plugin as `TextInputChanged`, so no
/// explicit commit is needed before clicking Send.
pub fn fill_url_send_and_paint_response<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    get_url: &str,
    response_needle: &str,
) {
    open_tab(driver, engine, "RestClient");
    assert!(
        driver.screen_has("REST Client") && driver.screen_has("idle"),
        "the Request view's initial paint must show its header and idle \
         status; painted runs were {:?}",
        painted(driver)
    );
    type_url(driver, get_url);
    activate_send_from_url(driver);
    wait_for(driver, engine, STATUS_SEPARATOR, HTTP_TIMEOUT);
    assert!(
        driver.screen_has("200"),
        "the status line must show the fixture server's 200 response \
         within {HTTP_TIMEOUT:?}; painted runs were {:?}",
        painted(driver)
    );
    open_tab(driver, engine, "RestClientResponse");
    assert!(
        driver.screen_has(response_needle),
        "the Response view must paint the pretty-printed JSON body; \
         painted runs were {:?}",
        painted(driver)
    );
    // The fixture server always answers
    // with a `Content-Type` header (see `spawn_capturing_server`), so its
    // presence on the Response view's paint is direct evidence `resp.headers`
    // reached the view, not just the body.
    assert!(
        driver.screen_has("Content-Type"),
        "the Response view must paint the response's headers list \
         (MVP scope: \"headers list\"), not just status/body; painted \
         runs were {:?}",
        painted(driver)
    );
}

/// Send a request, then click the Request view's "Response" nav button
/// (`open_response`) and confirm it docks `rest_client_response` into the
/// bottom panel — reusing the editor area, not opening a new tab — and
/// paints the response body/headers there.
pub fn open_response_docks_after_send<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    get_url: &str,
    response_needle: &str,
) {
    open_tab(driver, engine, "RestClient");
    type_url(driver, get_url);
    activate_send_from_url(driver);
    wait_for(driver, engine, STATUS_SEPARATOR, HTTP_TIMEOUT);
    assert!(
        driver.screen_has("200"),
        "the status line must show the fixture server's 200 response \
         within {HTTP_TIMEOUT:?}; painted runs were {:?}",
        painted(driver)
    );
    activate_open_response(driver);
    {
        let e = engine.borrow();
        // The docked view's name is minted fresh by `vimcode.ui.open` (see
        // this module's own doc) rather than being the plugin-chosen
        // `"rest_client_response"` string a v2 `vimcode.ui.open_view` would
        // have used, so only the `Plugin` variant itself is checked here.
        assert!(
            matches!(
                e.bottom_panel_kind,
                crate::core::engine::BottomPanelKind::Plugin(_)
            ),
            "clicking the Response nav button must dock the Response view \
             in the bottom panel rather than opening a new editor-area tab; \
             got {:?}",
            e.bottom_panel_kind
        );
        assert!(
            e.bottom_panel_open,
            "docking the Response view must also open the bottom panel"
        );
    }
    assert!(
        driver.screen_has(response_needle),
        "the docked Response view must paint the pretty-printed JSON body; \
         painted runs were {:?}",
        painted(driver)
    );
    assert!(
        driver.screen_has("Content-Type"),
        "the docked Response view must paint the response's headers list \
         too, not just the body; painted runs were {:?}",
        painted(driver)
    );
}

/// Add a header row (via the Request view's own dedicated Header Key/Value
/// fields and "Add Header" button — `quadraui::DataTable` has no cell-edit
/// event, so unlike the old declarative `Table`-kind view this extension no
/// longer edits a cell in place) and assert the server received it. Only
/// the *painted* half (typing the key/value and confirming the read-only
/// Headers view shows the result) lives here; the caller checks what the
/// fixture server actually saw, since that is not something painted output
/// can show at all.
pub fn add_header_row_then_send<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    get_url: &str,
    header_name: &str,
    header_value: &str,
) {
    open_tab(driver, engine, "RestClient");
    type_url(driver, get_url);
    activate_add_header(driver, header_name, header_value);
    open_tab(driver, engine, "RestClientHeaders");
    assert!(
        driver.screen_has("Key") && driver.screen_has("Value"),
        "the Headers view must paint its table columns; painted runs \
         were {:?}",
        painted(driver)
    );
    assert!(
        driver.screen_has(header_name) && driver.screen_has(header_value),
        "the Headers view must paint the header added through the Request \
         view's own Key/Value fields; painted runs were {:?}",
        painted(driver)
    );
    open_tab(driver, engine, "RestClient");
    // This view's widget id already carries focus from the
    // `activate_add_header` call above (reopening it does not reset
    // `FormState` — see [`type_url`]'s own doc), so `send` is reached
    // relative to `add_header`, not fresh from `url`.
    activate_send_from_add_header(driver);
    wait_for(driver, engine, STATUS_SEPARATOR, HTTP_TIMEOUT);
    assert!(
        driver.screen_has("200"),
        "the status line must show the fixture server's 200 response \
         within {HTTP_TIMEOUT:?}; painted runs were {:?}",
        painted(driver)
    );
}

/// Send one request, then confirm it shows up in the History view.
pub fn send_then_open_history<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    get_url: &str,
) {
    open_tab(driver, engine, "RestClient");
    type_url(driver, get_url);
    activate_send_from_url(driver);
    wait_for(driver, engine, STATUS_SEPARATOR, HTTP_TIMEOUT);
    open_tab(driver, engine, "RestClientHistory");
    assert!(
        driver.screen_has("GET") && driver.screen_has(get_url),
        "the History view must list the just-sent request; painted runs \
         were {:?}",
        painted(driver)
    );
}

/// On a freshly loaded extension (a new `PluginManager`/`Lua` VM), the
/// History view must still show an entry that was persisted by a previous
/// load, with no request sent on this engine at all. Proves
/// `vimcode.storage` round-trips through a real reload.
pub fn open_history_without_sending<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    get_url: &str,
) {
    open_tab(driver, engine, "RestClientHistory");
    assert!(
        driver.screen_has("GET") && driver.screen_has(get_url),
        "a freshly reloaded extension's History view must still show the \
         entry persisted by the previous load; painted runs were {:?}",
        painted(driver)
    );
}

/// A variable typed into the Environment view resolves inside the Request
/// view's URL before the request is sent. Asserted indirectly but
/// unambiguously: `{{base}}` is not a resolvable host by itself, so the
/// request only reaches (and gets a `200` from) the fixture server if the
/// substitution actually ran.
pub fn env_substitution_then_send<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
    base_url: &str,
    path: &str,
) {
    open_tab(driver, engine, "RestClientEnv");
    // `rest_client:env` has exactly one focusable field ("vars"): the
    // same "no field starts focused" rule [`type_url`]'s own doc spells
    // out for the Request view applies here too, so one `Tab` reaches it.
    driver.press_named(NamedKey::Tab);
    driver.type_text(&format!("base={base_url}"));
    open_tab(driver, engine, "RestClient");
    type_url(driver, &format!("{}{path}", "{{base}}"));
    activate_send_from_url(driver);
    wait_for(driver, engine, STATUS_SEPARATOR, HTTP_TIMEOUT);
    assert!(
        driver.screen_has("200") && !driver.screen_has("ERROR"),
        "the {{{{base}}}} placeholder must resolve to the fixture \
         server's real URL and the request must succeed; painted runs \
         were {:?}",
        painted(driver)
    );
}

/// Cheap insurance for the three views none of the other acceptance
/// scenarios happen to open at all: a typo in `rest_client.lua`'s
/// `render_params`/`render_collections`/`render_env` would otherwise ship
/// unnoticed, since nothing above ever opens these three views to catch
/// it. Opens each and asserts its own declared title paints.
pub fn other_views_render_without_error<D: ConformanceDriver + DrivesIdle>(
    driver: &mut D,
    engine: &Rc<RefCell<Engine>>,
) {
    open_tab(driver, engine, "RestClientParams");
    assert!(
        driver.screen_has("Key") && driver.screen_has("Value"),
        "the Params view must paint its table columns; painted runs \
         were {:?}",
        painted(driver)
    );
    open_tab(driver, engine, "RestClientCollections");
    assert!(
        driver.screen_has("Saved Requests"),
        "the Collections view must paint its root tree node; painted runs \
         were {:?}",
        painted(driver)
    );
    open_tab(driver, engine, "RestClientEnv");
    assert!(
        driver.screen_has("Environment Variables"),
        "the Environment view must paint its header; painted runs \
         were {:?}",
        painted(driver)
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Pixel/cell viewports — same sizes `crate::harness::plugin_view`'s
    /// tests use for an editor-tab-hosted view (the Request view's ~15
    /// fields need real vertical room, unlike that module's narrower
    /// sidebar-only fixtures).
    const TUI_W: u16 = 120;
    const TUI_H: u16 = 40;
    #[cfg(feature = "gui")]
    const W: i32 = 1400;
    #[cfg(feature = "gui")]
    const H: i32 = 1000;

    // `VIMCODE_TEST_DATA_HOME` isolation: the "survives a plugin reload"
    // scenario needs `vimcode.storage` to resolve to a throwaway directory,
    // not a developer's real one.
    //
    // The guard holds `paths::VIMCODE_TEST_DATA_HOME_LOCK` (shared by every
    // mutator of this one process-global env var) for its whole lifetime, so
    // concurrently running tests never see each other's data home. The lock
    // field is declared last so it is released only after `Drop::drop` has
    // restored the previous value.

    struct EnvVarGuard {
        key: &'static str,
        old: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &std::ffi::OsStr) -> Self {
            let lock = crate::core::paths::VIMCODE_TEST_DATA_HOME_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self {
                key,
                old,
                _lock: lock,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.old.take() {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn data_home_guard(tag: &str) -> (EnvVarGuard, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_147_rest_client_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let guard = EnvVarGuard::set("VIMCODE_TEST_DATA_HOME", dir.as_os_str());
        (guard, dir)
    }

    // ── Loopback HTTP fixture server ────────────────────────────────────

    /// What the fixture server observed about the one request it answered.
    struct CapturedRequest {
        method: String,
        path: String,
        headers: HashMap<String, String>,
    }

    /// Spawn a one-shot loopback HTTP server: binds an ephemeral port,
    /// answers exactly one request with a fixed `200`/`body`, capturing the
    /// request's method/path/headers along the way, then exits. Extended with
    /// header capture to support the scenario that asserts the server
    /// received a particular header.
    fn spawn_capturing_server(body: &'static str) -> (String, Arc<Mutex<Option<CapturedRequest>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral loopback port");
        let addr = listener.local_addr().expect("resolve bound local_addr");
        let base_url = format!("http://{addr}");
        let captured = Arc::new(Mutex::new(None));
        let captured_for_thread = Arc::clone(&captured);
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let Ok(n) = stream.read(&mut chunk) else {
                    return;
                };
                if n == 0 {
                    return;
                }
                seen.extend_from_slice(&chunk[..n]);
                if seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
                if seen.len() > 65_536 {
                    return;
                }
            }
            let text = String::from_utf8_lossy(&seen);
            let mut lines = text.split("\r\n");
            let request_line = lines.next().unwrap_or_default();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or_default().to_string();
            let path = parts.next().unwrap_or_default().to_string();
            let mut headers = HashMap::new();
            for line in lines {
                if line.is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
            *captured_for_thread.lock().unwrap() = Some(CapturedRequest {
                method,
                path,
                headers,
            });
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        });
        (base_url, captured)
    }

    // ── TUI harness ──────────────────────────────────────────────────────

    fn tui_harness(
        engine: Engine,
    ) -> crate::harness::ConformanceHarness<
        quadraui::tui::testing::TuiDriver<impl quadraui::AppLogic>,
    > {
        let mut h = crate::tui_main::testing::conformance_harness(engine, TUI_W, TUI_H);
        h.driver.render();
        h
    }

    #[test]
    fn rest_client_fill_url_send_and_paints_response_on_tui() {
        let (_data_home, _dir) = data_home_guard("fill_send_tui");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let get_url = format!("{base_url}/get147a");
        let mut h = tui_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        fill_url_send_and_paint_response(&mut h.driver, &engine, &get_url, "zqxw147ok");
    }

    #[test]
    fn rest_client_add_header_row_server_receives_it_on_tui() {
        let (_data_home, _dir) = data_home_guard("add_header_tui");
        let (base_url, captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let get_url = format!("{base_url}/get147b");
        let mut h = tui_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        add_header_row_then_send(&mut h.driver, &engine, &get_url, "X-Zqxw147", "zqxw147val");
        let got = captured
            .lock()
            .unwrap()
            .take()
            .expect("the fixture server must have received exactly one request");
        assert_eq!(got.method, "GET");
        assert_eq!(got.path, "/get147b");
        assert_eq!(
            got.headers.get("X-Zqxw147").map(String::as_str),
            Some("zqxw147val"),
            "the server must have received the header added through the \
             Headers table; captured headers were {:?}",
            got.headers
        );
    }

    #[test]
    fn rest_client_history_survives_reload_on_tui() {
        let (_data_home, _dir) = data_home_guard("history_reload_tui");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let get_url = format!("{base_url}/get147hist");

        {
            let mut h = tui_harness(engine_with_extension());
            let engine = Rc::clone(&h.engine);
            send_then_open_history(&mut h.driver, &engine, &get_url);
        }

        // A brand new `Engine`/`PluginManager`/`Lua` VM against the same
        // `VIMCODE_TEST_DATA_HOME` — simulates `:Plugin reload`'s "drop the
        // old manager, build a new one" exactly (`Engine::plugin_init`'s own
        // `"reload"` arm), without needing to wire up the real
        // `~/.config/vimcode/plugins` scan path this fixture doesn't use.
        let mut h2 = tui_harness(engine_with_extension());
        let engine2 = Rc::clone(&h2.engine);
        open_history_without_sending(&mut h2.driver, &engine2, &get_url);
    }

    #[test]
    fn rest_client_env_var_substitution_on_tui() {
        let (_data_home, _dir) = data_home_guard("env_sub_tui");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let mut h = tui_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        env_substitution_then_send(&mut h.driver, &engine, &base_url, "/get147env");
    }

    #[test]
    fn rest_client_other_views_render_without_error_on_tui() {
        let (_data_home, _dir) = data_home_guard("other_views_tui");
        let mut h = tui_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        other_views_render_without_error(&mut h.driver, &engine);
    }

    #[test]
    fn rest_client_open_response_docks_after_send_on_tui() {
        let (_data_home, _dir) = data_home_guard("open_response_dock_tui");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147dock"}"#);
        let get_url = format!("{base_url}/get147dock");
        let mut h = tui_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        open_response_docks_after_send(&mut h.driver, &engine, &get_url, "zqxw147dock");
    }

    // ── GTK harness ──────────────────────────────────────────────────────

    #[cfg(feature = "gui")]
    fn gtk_harness(
        engine: Engine,
    ) -> crate::harness::ConformanceHarness<
        quadraui::gtk::testing::GtkDriver<impl quadraui::AppLogic>,
    > {
        let mut h = crate::gtk::testing::conformance_harness(engine, W, H);
        h.driver.render();
        h
    }

    #[cfg(feature = "gui")]
    #[test]
    fn rest_client_fill_url_send_and_paints_response_on_gtk() {
        let (_data_home, _dir) = data_home_guard("fill_send_gtk");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let get_url = format!("{base_url}/get147a");
        let mut h = gtk_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        fill_url_send_and_paint_response(&mut h.driver, &engine, &get_url, "zqxw147ok");
    }

    #[cfg(feature = "gui")]
    #[test]
    fn rest_client_add_header_row_server_receives_it_on_gtk() {
        let (_data_home, _dir) = data_home_guard("add_header_gtk");
        let (base_url, captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let get_url = format!("{base_url}/get147b");
        let mut h = gtk_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        add_header_row_then_send(&mut h.driver, &engine, &get_url, "X-Zqxw147", "zqxw147val");
        let got = captured
            .lock()
            .unwrap()
            .take()
            .expect("the fixture server must have received exactly one request");
        assert_eq!(got.method, "GET");
        assert_eq!(got.path, "/get147b");
        assert_eq!(
            got.headers.get("X-Zqxw147").map(String::as_str),
            Some("zqxw147val"),
            "the server must have received the header added through the \
             Headers table; captured headers were {:?}",
            got.headers
        );
    }

    #[cfg(feature = "gui")]
    #[test]
    fn rest_client_history_survives_reload_on_gtk() {
        let (_data_home, _dir) = data_home_guard("history_reload_gtk");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let get_url = format!("{base_url}/get147hist");

        {
            let mut h = gtk_harness(engine_with_extension());
            let engine = Rc::clone(&h.engine);
            send_then_open_history(&mut h.driver, &engine, &get_url);
        }

        let mut h2 = gtk_harness(engine_with_extension());
        let engine2 = Rc::clone(&h2.engine);
        open_history_without_sending(&mut h2.driver, &engine2, &get_url);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn rest_client_env_var_substitution_on_gtk() {
        let (_data_home, _dir) = data_home_guard("env_sub_gtk");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147ok"}"#);
        let mut h = gtk_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        env_substitution_then_send(&mut h.driver, &engine, &base_url, "/get147env");
    }

    #[cfg(feature = "gui")]
    #[test]
    fn rest_client_other_views_render_without_error_on_gtk() {
        let (_data_home, _dir) = data_home_guard("other_views_gtk");
        let mut h = gtk_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        other_views_render_without_error(&mut h.driver, &engine);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn rest_client_open_response_docks_after_send_on_gtk() {
        let (_data_home, _dir) = data_home_guard("open_response_dock_gtk");
        let (base_url, _captured) = spawn_capturing_server(r#"{"status":"zqxw147dock"}"#);
        let get_url = format!("{base_url}/get147dock");
        let mut h = gtk_harness(engine_with_extension());
        let engine = Rc::clone(&h.engine);
        open_response_docks_after_send(&mut h.driver, &engine, &get_url, "zqxw147dock");
    }
}
