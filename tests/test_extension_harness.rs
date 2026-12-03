//! Black-box coverage for `vimcode --test-extension <ext-dir> <spec.lua>`
//! (`src/test_extension.rs`) — spawns the actual compiled `vimcode` binary,
//! mirroring `tests/ext_install_cli.rs`'s real-binary-spawn pattern, since
//! the harness itself is a CLI entry point, not an in-process API.
//!
//! Covers the fixture extensions under `tests/fixtures/extensions/`:
//! `view_demo` (the v3 `ui.widget`/`vimcode.ui.open` placement API,
//! driven and asserted entirely via rendered output), `stub_demo`
//! (`t.stub_command` wrapping a fake `kubectl`, displayed the same v3
//! way),
//! `ui_sandbox_default`/`ui_sandbox_declared` (the v3 UI sandbox
//! allow-list, proved through the real `Engine::plugin_init` load path),
//! `ui_open_demo` (the v3 `vimcode.ui.open` placement API — panel,
//! tab, split, float), and `ui_widget_key_demo` (keyboard routing into a
//! placed `ViewBody::Widget`). Also pins the two acceptance requirements that
//! aren't covered by either fixture passing: a failing assertion exits
//! non-zero and prints the screen dump, and a spec with no extension/spec
//! at all fails cleanly instead of hanging or panicking.
//!
//! Also covers `contrib/extensions/ui-v3-demo` — EXTENSIONS.md's own
//! worked example for the View API section, checked in as a real
//! extension rather than a `tests/fixtures/extensions` fixture, so a
//! change to the doc's code sample and a change to what actually ships
//! can't silently drift apart.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// `tests/fixtures/extensions/<name>`, as an absolute path — the harness
/// itself `canonicalize`s both CLI arguments before any `chdir` happens
/// (see `test_extension::run`'s own doc), but passing already-absolute
/// paths here means this test's assertions don't depend on that.
fn fixture_ext(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/extensions")
        .join(name)
}

/// `contrib/extensions/<name>`, as an absolute path — a real, shipped
/// extension rather than a `tests/fixtures/extensions` test-only fixture.
fn contrib_ext(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("contrib/extensions")
        .join(name)
}

/// Run `vimcode --test-extension <ext_dir> <spec_path>` as a real
/// subprocess and return its captured output.
fn run_test_extension(ext_dir: &Path, spec_path: &Path) -> Output {
    let exe = env!("CARGO_BIN_EXE_vimcode");
    Command::new(exe)
        .arg("--test-extension")
        .arg(ext_dir)
        .arg(spec_path)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("failed to run vimcode --test-extension")
}

/// The `view_demo` fixture (v3 `ui.widget`/`vimcode.ui.open` placement:
/// open, update, assert the re-rendered screen) must pass.
#[test]
fn view_demo_fixture_passes() {
    let ext_dir = fixture_ext("view_demo");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "view_demo spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// The `stub_demo` fixture (`t.stub_command` faking `kubectl`, then
/// asserting the wrapped command's stubbed output is actually painted)
/// must pass — proving process stubbing works end to end without any
/// real `kubectl` on this machine's `PATH`.
#[test]
#[cfg_attr(
    windows,
    ignore = "t.stub_command only spawns on Unix: vimcode.loop.spawn cannot run its .cmd or #!/bin/sh shim on Windows (src/test_extension.rs::stub_command)"
)]
fn stub_demo_fixture_passes() {
    let ext_dir = fixture_ext("stub_demo");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stub_demo spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// The `ui_sandbox_default` fixture (no `[ui]` manifest section) must
/// pass — proving, through the real `Engine::plugin_init` load path,
/// that a host service predating the v3 UI sandbox (`vimcode.loop.spawn`)
/// stays allowed by the default while an undeclared `ui.widget` kind is
/// denied with a Lua error naming it.
#[test]
#[cfg_attr(
    windows,
    ignore = "t.stub_command only spawns on Unix: vimcode.loop.spawn cannot run its .cmd or #!/bin/sh shim on Windows (src/test_extension.rs::stub_command)"
)]
fn ui_sandbox_default_fixture_passes() {
    let ext_dir = fixture_ext("ui_sandbox_default");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ui_sandbox_default spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// The `ui_sandbox_declared` fixture (explicit `[ui] kinds = ["switch"]`,
/// `services = ["http"]`) must pass — proving, through the real
/// `Engine::plugin_init` load path, that a declared `ui.widget` kind
/// works and that declaring `services` explicitly opts out of the
/// "every host service allowed" default, denying a service outside that
/// explicit list with a Lua error naming it.
#[test]
fn ui_sandbox_declared_fixture_passes() {
    let ext_dir = fixture_ext("ui_sandbox_declared");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ui_sandbox_declared spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// The `ui_open_demo` fixture (`vimcode.ui.open`'s four placements —
/// panel, tab, split and float) must pass — proving each one paints its
/// widget's real content, and that the returned view handle's `update`/
/// `close` methods repaint and remove it.
#[test]
fn ui_open_demo_fixture_passes() {
    let ext_dir = fixture_ext("ui_open_demo");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ui_open_demo spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// The `ui_widget_key_demo` fixture (keyboard routing into a
/// `ViewBody::Widget` view — `Engine::handle_plugin_view_key`'s
/// `"widget"` arm) must pass — proving a real Tab keystroke moves focus
/// between the placed `form`'s two fields and a real Enter keystroke
/// activates whichever one is focused, both observed through the
/// `FormEvent`s the widget's own `DynWidget::handle` answered with,
/// delivered back to Lua and painted.
#[test]
fn ui_widget_key_demo_fixture_passes() {
    let ext_dir = fixture_ext("ui_widget_key_demo");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ui_widget_key_demo spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// The checked-in `contrib/extensions/ui-v3-demo` (EXTENSIONS.md's View
/// API worked example) must pass — proving, through the same CLI path a
/// real extension's own CI would use, that placement (`vimcode.ui.open`
/// with `placement = "tab"`), the `[ui]` sandbox allow-list (an
/// undeclared `ui.widget` kind is refused), view lifecycle
/// (`view:update`/`view:close`/`vimcode.ui.close_view`) and an event
/// callback (`handle:on("Form", ...)`) all work exactly as the doc
/// describes them.
#[test]
fn ui_v3_demo_fixture_passes() {
    let ext_dir = contrib_ext("ui-v3-demo");
    let spec = ext_dir.join("tests/basic_spec.lua");
    let output = run_test_extension(&ext_dir, &spec);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "contrib/extensions/ui-v3-demo spec must pass; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stdout.contains("PASS:"),
        "expected a PASS line; got stdout: {stdout}\nstderr: {stderr}"
    );
}

/// A failing assertion must exit non-zero and print the rendered screen
/// dump — the acceptance criterion "A failing assertion prints the
/// screen dump" from the issue this harness implements.
#[test]
fn failing_assertion_exits_nonzero_and_prints_screen_dump() {
    let ext_dir = fixture_ext("view_demo");
    let dir = std::env::temp_dir().join(format!(
        "vc-test-extension-harness-fail-spec-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let spec = dir.join("fail_spec.lua");
    std::fs::write(
        &spec,
        "assert(t.contains(\"THIS_TEXT_IS_NEVER_PAINTED_1917\"), \"expected marker\")\n",
    )
    .expect("write failing spec");

    let output = run_test_extension(&ext_dir, &spec);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        !output.status.success(),
        "a failing assertion must exit non-zero; status: {:?}\nstdout: {stdout}\nstderr: {stderr}",
        output.status.code()
    );
    assert!(
        stderr.contains("expected marker"),
        "expected the assertion message in stderr; got: {stderr}"
    );
    assert!(
        stderr.contains("screen dump"),
        "expected a screen dump on a failing assertion; got stderr: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An extension directory with no `manifest.toml` fails cleanly (exits
/// non-zero with a message naming the missing file) rather than hanging
/// or panicking — the harness's basic input-validation contract.
#[test]
fn missing_manifest_fails_cleanly() {
    let dir = std::env::temp_dir().join(format!(
        "vc-test-extension-harness-no-manifest-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let spec = dir.join("spec.lua");
    std::fs::write(&spec, "assert(true)\n").expect("write spec");

    let output = run_test_extension(&dir, &spec);
    assert!(
        !output.status.success(),
        "an extension dir with no manifest.toml must exit non-zero"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("manifest"),
        "expected the error to name the missing manifest; got: {stderr}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
