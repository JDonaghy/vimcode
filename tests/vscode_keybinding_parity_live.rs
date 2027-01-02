//! `tests/vscode_keybinding_parity.rs`, run with
//! `settings.vscode_engine = "quadraui"`: `quadraui_edit::EditEngine` drives
//! every key it binds and the built-in dispatch handles only what it leaves
//! unhandled (`vimcode_core::core::vscode_bridge`). Every test in that file
//! passes on the live engine; the known deviations — gaps the live engine
//! closes — are listed in its `VSCODE_LIVE_KNOWN_DEVIATIONS`.

#[path = "vscode_keybinding_parity.rs"]
mod live_suite;
