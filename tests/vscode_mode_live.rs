//! `tests/vscode_mode.rs`, run with `settings.vscode_engine = "quadraui"`:
//! `quadraui_edit::EditEngine` drives every key it binds and the built-in
//! dispatch handles only what it leaves unhandled
//! (`vimcode_core::core::vscode_bridge`). Every test in that file passes
//! unchanged on the live engine — there are no known deviations.

#[path = "vscode_mode.rs"]
mod live_suite;
