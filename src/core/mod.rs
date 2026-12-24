pub mod acp;
pub mod acp_session;
pub mod acp_sessions;
pub mod acp_turn;
pub mod ai;
pub mod buffer;
pub mod buffer_manager;
pub mod comment;
pub mod completion;
pub mod cursor;
pub mod dap;
pub mod dap_manager;
pub mod digraphs;
pub mod engine;
pub mod extensions;
pub mod git;
pub mod lsp;
pub mod lsp_manager;
pub mod markdown;
pub mod mode;
pub mod paths;
pub mod plan;
pub mod plugin;
pub mod plugin_ui;
pub mod project_search;
pub mod registry;
pub mod review;
pub mod session;
pub mod settings;
pub mod spell;
pub mod swap;
pub mod syntax;
pub mod tab;
pub mod terminal;
pub mod tool_acquire;
pub mod tool_client;
pub mod undofile;
pub mod view;
/// `quadraui_vim::VimEngine` ↔ `Engine` glue — see that module's own doc.
/// Compiled under `test-support` for the same reason `tui_main::testing`/
/// `gtk::testing` are: `tests/common/vim_driver.rs`'s `Quadraui` driver,
/// which this exists for, links `vimcode_core` as an ordinary dependency,
/// where plain `cfg(test)` is never true.
#[cfg(any(test, feature = "test-support"))]
pub mod vim_bridge;
pub mod vim_regex;
pub mod window;

pub use cursor::Cursor;
pub use engine::Engine;
pub use engine::OpenMode;
pub use git::GitLineStatus;
pub use mode::Mode;
pub use window::{WindowId, WindowRect};
