use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use super::ai::AiMessage;
use super::buffer::{Buffer, BufferId};
use super::buffer_manager::{BufferManager, BufferState};
use super::comment;
use super::completion::CompletionCandidate;
use super::dap::{BreakpointInfo, DapEvent, DapVariable, StackFrame};
use super::dap_manager::{
    generate_launch_json, parse_launch_json, parse_tasks_json, task_to_shell_command,
    type_to_adapter, DapManager, LaunchConfig,
};
use super::extensions;
use super::git;
use super::lsp::{
    self, Diagnostic, DiagnosticSeverity, FormattingEdit, LspEvent, SignatureHelpData,
    WorkspaceEdit,
};
use super::lsp_manager::LspManager;
use super::paths;
use super::plugin;
use super::project_search::{
    self, ProjectMatch, QuickfixList, ReplaceResult, SearchError, SearchOptions,
};
use super::registry;
use super::session::{ExtensionState, HistoryState, SessionGroupLayout, SessionState};
use super::settings::{EditorMode, Settings};
use super::syntax::Syntax;
use super::tab::{Tab, TabId};
use super::terminal::{default_shell, ExtTerminalState, InstallContext};
use super::view::{FoldRegion, View};
use super::vim_regex;
use super::window::{
    GroupDivider, GroupId, GroupLayout, SplitDirection, Window, WindowDivider, WindowId,
    WindowLayout, WindowRect,
};
use quadraui::compose::workspace::{Workspace, WorkspaceDoc, WorkspaceEvent};
use quadraui::terminal_engine::TerminalSession;
use std::borrow::Cow;

use super::{Cursor, Mode};

// ─── Phase B.2: accelerator registry + UiEvent dispatch ──────────────────────
// Engine owns the registered accelerators + the dispatch entry point. Backends
// look up matches via [`Engine::match_accelerator`] in their existing key
// handlers, then call [`Engine::handle_ui_event`] with viewport context.
// See `quadraui/docs/BACKEND_TRAIT_PROPOSAL.md` §11.
pub use quadraui::{Accelerator, AcceleratorId, AcceleratorScope, KeyBinding, UiEvent};

/// High bit marker for synthetic "Non-Public Members" group var_refs.
/// Real DAP adapters use sequential integers that never set this bit.
const SYNTHETIC_NON_PUBLIC_MASK: u64 = 0x8000_0000_0000_0000;

/// A single terminal slot: a running PTY session plus its optional install context.
///
/// Coupling the session and its context in one struct prevents the `terminal_panes` and
/// `terminal_install_contexts` parallel-Vec desync bug (any push/pop that touched one Vec
/// but forgot the other would silently corrupt which context belongs to which session).
pub struct TerminalSlot {
    pub session: TerminalSession,
    /// `Some` only for panes opened by `terminal_run_command` (extension installs).
    pub install_ctx: Option<InstallContext>,
    /// `true` only for the pane opened by `Engine::acp_launch_terminal_login`
    /// — an ACP `type: "terminal"` auth login, re-running the agent's own
    /// command interactively. `poll_terminal`'s exit handling and
    /// `terminal_close_active_tab` both read this to know an
    /// exiting/closed pane was a login flow and route to
    /// `Engine::acp_finish_terminal_login`.
    pub acp_auth_pending: bool,
    /// Set once `poll_terminal` has finalized this pane's install
    /// (registered the LSP/DAP server or reported a failure) from the exit-code
    /// scratch file, so the pane can keep running its "Press Enter to close…"
    /// prompt without a second `finalize_install_from_terminal` firing when the
    /// shell itself exits afterwards. Meaningless when `install_ctx` is `None`.
    pub install_finalized: bool,
    /// `Some` only for panes opened by `vimcode.terminal.open` — see
    /// [`ExtTerminalState`]'s doc.
    pub ext_terminal: Option<ExtTerminalState>,
}

/// How a register's contents were captured, and therefore how `p`/`P` put them
/// back — Vim's `MCHAR` / `MLINE` / `MBLOCK` (`:h registers`). Before this,
/// a bare `bool` meaning "linewise" made blockwise yanks indistinguishable
/// from charwise ones: `<C-v>jy` followed by `p` pasted the block's lines as
/// ordinary text instead of re-inserting a rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RegType {
    /// Character-wise (`MCHAR`) — the default.
    #[default]
    Charwise,
    /// Line-wise (`MLINE`) — `p` opens whole new lines below the cursor.
    Linewise,
    /// Block-wise (`MBLOCK`) — `p` re-inserts a rectangle, one line per
    /// `\n`-separated chunk, starting at the cursor's column.
    Blockwise,
}

impl RegType {
    /// Charwise/linewise from the legacy `is_linewise` boolean.
    pub fn from_linewise(linewise: bool) -> Self {
        if linewise {
            Self::Linewise
        } else {
            Self::Charwise
        }
    }

    pub fn is_linewise(self) -> bool {
        matches!(self, Self::Linewise)
    }

    pub fn is_blockwise(self) -> bool {
        matches!(self, Self::Blockwise)
    }
}

/// Actions returned from `handle_key` that the UI layer must act on.
/// This keeps GTK/platform concerns out of the core engine.
#[derive(Debug, PartialEq)]
pub enum EngineAction {
    None,
    Quit,
    SaveQuit,
    OpenFile(PathBuf),
    /// Display an error to the user (engine already set self.message)
    Error,
    /// Open the integrated terminal panel (UI layer provides correct cols/rows)
    OpenTerminal,
    /// Toggle terminal panel maximize (fill editor area). UI layer provides the
    /// total available rows; engine flips `terminal_maximized` + swaps
    /// `session.terminal_panel_rows`.
    ToggleTerminalMaximize,
    /// Run a command in a visible terminal pane (UI layer provides cols/rows).
    /// The string is the shell command to execute.
    RunInTerminal(String),
    /// Open Folder dialog requested (UI layer shows the native picker)
    OpenFolderDialog,
    /// Open Workspace dialog requested (UI layer shows the native picker)
    OpenWorkspaceDialog,
    /// Save Workspace As dialog requested (UI layer shows the native picker)
    SaveWorkspaceAsDialog,
    /// Open Recent workspaces dialog requested (UI layer shows picker)
    OpenRecentDialog,
    /// There are unsaved buffers; the UI must ask the user to confirm before quitting.
    QuitWithUnsaved,
    /// Toggle the file-explorer sidebar (UI layer handles show/hide).
    ToggleSidebar,
    /// Quit with non-zero exit code (:cquit).
    QuitWithError,
    /// Open a URL in the default browser (validated as safe by the engine).
    OpenUrl(String),
}

/// Which widget on the welcome panel (`EditorOp::Welcome`) a keyboard
/// activation (Enter) acts on. `RecentItem(0)` is the most-recently-opened
/// workspace, matching the `.rev()` order `paint_welcome_panel` lists them
/// in — not an index into `session.recent_workspaces` itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WelcomeFocus {
    #[default]
    OpenFolderButton,
    RecentItem(usize),
}

/// One entry in the engine's accelerator registry. Caches the parsed form of
/// `acc.binding` so [`Engine::match_accelerator`] can do a tight comparison
/// without re-parsing per keypress.
#[derive(Debug)]
pub struct RegisteredAccelerator {
    pub acc: Accelerator,
    /// Cached parse of `acc.binding`, via
    /// [`quadraui::accelerator::parse_binding`]. `None` if the binding string
    /// is unparseable; the registration is still kept so `unregister_accelerator`
    /// can find it by id. Dead in ShellApp mode until GTK accelerator lookup
    /// is re-wired.
    #[allow(dead_code)]
    pub parsed: Option<quadraui::accelerator::ParsedBinding>,
}

/// Per-call backend context that [`Engine::handle_ui_event`] needs to act on
/// terminal-oriented accelerators. Backends fill this in from their own native
/// viewport math (TUI: cells; GTK/Win-GUI: pixel/line_height).
///
/// See `quadraui/docs/BACKEND_TRAIT_PROPOSAL.md` §11 for the rationale on
/// why the engine doesn't compute these itself: the per-backend chrome
/// arithmetic uses native units, and `PanelChromeDesc` is the right place
/// for backends to derive `terminal_max_rows`.
#[derive(Debug, Clone, Copy, Default)]
pub struct UiEventContext {
    /// Terminal width in columns/cells (TUI: crossterm size; GTK/Win-GUI:
    /// `floor(width_px / char_width)`).
    pub terminal_cols: u16,
    /// Maximum content rows the terminal panel can fill when maximized.
    /// Backends compute via `PanelChromeDesc::max_panel_content_rows()`.
    pub terminal_max_rows: u16,
}

/// Row-count description of everything that surrounds a bottom panel (terminal,
/// debug output, future equivalents) in the active viewport. Each backend fills
/// this in using its own native units converted to row count, then calls
/// [`PanelChromeDesc::max_panel_content_rows`] to get the largest *content*
/// row count the panel can take when maximized.
///
/// The intent is to let the engine own the "what fits?" arithmetic so TUI,
/// GTK, and Win-GUI can't drift — each would otherwise reimplement the same
/// subtraction of menu / qf / dbg / wildmenu / tab-bar / status / cmd rows.
///
/// For normal (non-maximized) rendering, backends keep using
/// `session.terminal_panel_rows` directly — this helper only matters when
/// computing the `max_target_rows` argument to
/// [`Engine::effective_terminal_panel_rows`].
///
/// # Mental model
///
/// The viewport is a stack of rows. `viewport_rows = sum(every chrome field)
/// + content_rows`. Rearranged:
/// `content_rows = viewport_rows − sum(chrome)`, clamped to
/// `min_content_rows`.
#[derive(Debug, Clone, Default)]
pub struct PanelChromeDesc {
    /// Total rows available in the backend's viewport.
    /// - TUI: crossterm screen height in cells.
    /// - GTK: `floor(drawing_area.height() / line_height)`.
    /// - Win-GUI: `floor(client_rect.height / line_height)`.
    pub viewport_rows: u16,
    /// Menu bar row (0 or 1). For GTK this is 0 — the menu bar lives
    /// outside the DrawingArea.
    pub menu_rows: u16,
    /// Quickfix panel rows (0 or 6).
    pub quickfix_rows: u16,
    /// Debug toolbar row (0 or 1).
    pub debug_toolbar_rows: u16,
    /// Wildmenu row (0 or 1).
    pub wildmenu_rows: u16,
    /// Editor tab-bar + optional breadcrumbs. When maximizing a bottom
    /// panel, callers usually pass **1** (the tab row only) because
    /// breadcrumbs collapse behind the panel.
    pub tab_bar_rows: u16,
    /// "Separated" per-window status row below the bottom panel, if
    /// the `window_status_line` + `!status_line_above_terminal` combo
    /// is active.
    pub separated_status_rows: u16,
    /// Global status + command-line rows. Typically 1 (per-window
    /// status on, only cmd line remains globally) or 2 (per-window
    /// status off, both global status and cmd).
    pub status_cmd_rows: u16,
    /// Chrome *inside* the bottom panel itself: bottom-panel tabs
    /// ("TERMINAL" / "DEBUG CONSOLE") + terminal/debug toolbar.
    /// For terminal / debug output, this is **2**.
    pub panel_chrome_rows: u16,
    /// Minimum content rows to guarantee even on cramped viewports.
    pub min_content_rows: u16,
}

impl PanelChromeDesc {
    /// Largest panel *content* row count that fits in the viewport after
    /// subtracting every chrome row. Floor at `min_content_rows.max(1)`.
    ///
    /// Backends pass this return value to
    /// [`Engine::effective_terminal_panel_rows`] as the `max_target_rows`
    /// argument.
    pub fn max_panel_content_rows(&self) -> u16 {
        let used = self.menu_rows
            + self.quickfix_rows
            + self.debug_toolbar_rows
            + self.wildmenu_rows
            + self.tab_bar_rows
            + self.separated_status_rows
            + self.status_cmd_rows
            + self.panel_chrome_rows;
        self.viewport_rows
            .saturating_sub(used)
            .max(self.min_content_rows.max(1))
    }
}

/// A row in the Settings sidebar flat list.
/// Distinguishes core settings from extension-declared settings.
#[derive(Debug, Clone)]
pub enum SettingsRow {
    /// Core category header: index into `setting_categories()`.
    CoreCategory(usize),
    /// Core setting: index into `SETTING_DEFS`.
    CoreSetting(usize),
    /// Extension category header: extension name.
    ExtCategory(String),
    /// Extension setting: `(extension_name, setting_key)`.
    ExtSetting(String, String),
}

// ── Ex command abbreviation table ────────────────────────────────────────────
// Each entry is (canonical_name, min_prefix_length).
// `normalize_ex_command("sor foo")` → `"sort foo"`.
static EX_ABBREVS: &[(&str, usize)] = &[
    ("abbreviate", 2),
    ("abclear", 3),
    ("bdelete", 2),
    ("bfirst", 2),
    ("blast", 2),
    ("bnext", 2),
    ("bprevious", 2),
    ("buffer", 1),
    ("bwipeout", 2),
    ("cabbrev", 2),
    ("cclose", 3),
    ("cdo", 3),
    ("cfdo", 4),
    ("cfirst", 4),
    ("clast", 3),
    ("clist", 2),
    ("close", 3),
    ("cnewer", 4),
    ("cnext", 2),
    ("cnoreabbrev", 6),
    ("colder", 3),
    ("colorscheme", 4),
    ("copen", 4),
    ("copy", 2),
    ("cprevious", 2),
    ("cquit", 2),
    ("cwindow", 2),
    ("delete", 1),
    ("delmarks", 4),
    ("digraphs", 3),
    ("display", 2),
    ("earlier", 2),
    ("echo", 2),
    ("edit", 1),
    ("enew", 3),
    ("file", 1),
    ("grep", 2),
    ("help", 1),
    ("hide", 3),
    ("history", 3),
    ("iabbrev", 2),
    ("inoreabbrev", 6),
    ("join", 1),
    ("jumps", 2),
    ("later", 3),
    ("lclose", 3),
    ("ldo", 3),
    ("lfdo", 4),
    ("lfirst", 4),
    ("lgrep", 2),
    ("llast", 3),
    ("llist", 3),
    ("lnext", 2),
    ("lopen", 3),
    ("lprevious", 2),
    ("lvimgrep", 3),
    ("lwindow", 2),
    ("make", 3),
    ("mark", 2),
    ("move", 1),
    ("nohlsearch", 3),
    ("noreabbrev", 5),
    ("number", 2),
    ("only", 2),
    ("print", 1),
    ("put", 2),
    ("pwd", 2),
    ("qall", 2),
    ("quit", 1),
    ("read", 1),
    ("redo", 3),
    ("registers", 3),
    ("retab", 3),
    ("saveas", 3),
    ("set", 2),
    ("sort", 3),
    ("split", 2),
    ("startinsert", 4),
    ("stopinsert", 5),
    ("tabclose", 4),
    ("tabfirst", 6),
    ("tablast", 4),
    ("tabmove", 4),
    ("tabnext", 4),
    ("tabonly", 4),
    ("tabprevious", 4),
    ("terminal", 2),
    ("unabbreviate", 3),
    ("undo", 1),
    ("undojoin", 5),
    ("undolist", 5),
    ("update", 2),
    ("version", 2),
    ("vimgrep", 3),
    ("vnew", 3),
    ("vsplit", 2),
    ("wall", 2),
    ("wincmd", 4),
    ("wqall", 3),
    ("write", 1),
    ("xall", 2),
    ("yank", 1),
];

/// Split an ex-command string into (command_word, bang, rest).
/// Example: `"q!"` → `("q", "!", "")`, `"sor foo"` → `("sor", "", " foo")`.
/// `_` counts as part of the word, not a boundary: no real Vim ex-command
/// name contains an underscore, but `execute_command` also doubles as the
/// dispatch target for menu/palette action-id strings like
/// `"save_workspace_as_dialog"`. Treating `_` as a word boundary would split
/// those strings into unrecognized parts that the abbreviation table then
/// rewrites incorrectly, so keeping `_` in the word ensures action-id strings
/// reach their equality check in `execute_command` unmodified.
fn split_ex_command(input: &str) -> (&str, &str, &str) {
    // Find end of alphabetic (+ underscore) command word
    let cmd_end = input
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(input.len());
    let cmd_word = &input[..cmd_end];
    let rest = &input[cmd_end..];
    if let Some(after_bang) = rest.strip_prefix('!') {
        (cmd_word, "!", after_bang)
    } else {
        (cmd_word, "", rest)
    }
}

/// Normalize an ex-command abbreviation to its canonical form.
/// Returns `Cow::Borrowed` when no transformation is needed.
/// Type `text` into the AI chat input at its caret, replacing any
/// selection, the way a keystroke would.
pub(crate) fn ai_chat_insert_str(chat: &mut quadraui::Chat, text: &str) {
    if let Some(event) = chat.edit_input(&quadraui::EditOp::InsertText(text.to_string())) {
        chat.apply(&event);
    }
}

pub fn normalize_ex_command(input: &str) -> Cow<'_, str> {
    if input.is_empty() {
        return Cow::Borrowed(input);
    }
    let first = input.as_bytes()[0];
    // Skip: uppercase-starting (VimCode commands), s/, g/, v/, !, digit-starting, #
    if first.is_ascii_uppercase()
        || input.starts_with("s/")
        || input.starts_with("g/")
        || input.starts_with("v/")
        || first == b'!'
        || first.is_ascii_digit()
        || first == b'#'
    {
        return Cow::Borrowed(input);
    }

    let (cmd_word, bang, rest) = split_ex_command(input);
    if cmd_word.is_empty() {
        return Cow::Borrowed(input);
    }

    // Look up in abbreviation table
    for &(canonical, min_len) in EX_ABBREVS {
        if cmd_word.len() >= min_len
            && cmd_word.len() <= canonical.len()
            && canonical.starts_with(cmd_word)
        {
            if cmd_word == canonical {
                // Already canonical
                return Cow::Borrowed(input);
            }
            return Cow::Owned(format!("{}{}{}", canonical, bang, rest));
        }
    }

    Cow::Borrowed(input)
}

/// Pending swap file recovery state — the user must press R/D/A.
pub struct SwapRecovery {
    pub swap_path: PathBuf,
    pub recovered_content: String,
    pub buffer_id: BufferId,
    /// `true` when the swap is orphaned — its original file is absent
    /// from disk, so `swap_path` is the *only* remaining copy of the
    /// content. Abort/cancel must leave the swap file in place for this
    /// case instead of deleting it, unlike the ordinary stale-swap dialog
    /// where the still-present file is the authoritative copy.
    pub orphan: bool,
}

/// A button in a modal dialog.
#[derive(Debug, Clone)]
pub struct DialogButton {
    pub label: String,
    pub hotkey: char,
    pub action: String,
}

/// A modal dialog displayed over the editor.
#[derive(Debug, Clone)]
pub struct Dialog {
    pub title: String,
    pub body: Vec<String>,
    pub buttons: Vec<DialogButton>,
    pub selected: usize,
    pub tag: String,
    /// Optional text input field (e.g. for SSH passphrase prompts).
    /// When `Some`, the dialog shows an editable input line.
    pub input: Option<DialogInput>,
}

/// Text input state for a dialog with an editable field.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DialogInput {
    pub label: String,
    pub value: String,
    pub is_password: bool,
}

/// A resolved provider-declared board action awaiting the user's
/// "yes" on the `"confirm_board_action"` dialog `Engine::run_board_action_
/// by_name` opens for any action the provider marked `confirm`. `argv` is
/// already `{id}`-substituted — nothing left to resolve once this fires.
#[derive(Debug, Clone)]
pub struct PendingBoardAction {
    pub argv: Vec<String>,
    pub label: String,
}

/// A single entry in the command palette.
pub struct PaletteCommand {
    pub label: &'static str,
    /// Shortcut displayed in Vim mode (may be a Vim key like "gd" or "u").
    pub shortcut: &'static str,
    /// Shortcut displayed in VSCode mode; empty means fall back to `shortcut`.
    pub vscode_shortcut: &'static str,
    pub action: &'static str,
}

/// All commands available in the command palette.
pub static PALETTE_COMMANDS: &[PaletteCommand] = &[
    // File
    PaletteCommand {
        label: "File: New Tab",
        // `Ctrl+T` is bound to `panel_keys.open_terminal` (default `<C-t>`,
        // registered globally regardless of Vim/VSCode mode). There is no
        // default keybinding for `tabnew` — this entry is reachable only via
        // the palette, the menu, or `:tabnew` — so the shortcut hint must stay
        // empty rather than advertise a chord that opens something else.
        shortcut: "",
        vscode_shortcut: "",
        action: "tabnew",
    },
    PaletteCommand {
        label: "File: Open File…",
        shortcut: "",
        vscode_shortcut: "",
        action: "open_file_dialog",
    },
    PaletteCommand {
        label: "File: Open Folder…",
        shortcut: "",
        vscode_shortcut: "",
        action: "open_folder_dialog",
    },
    PaletteCommand {
        label: "File: Open Workspace From File…",
        shortcut: "",
        vscode_shortcut: "",
        action: "open_workspace_dialog",
    },
    PaletteCommand {
        label: "File: Save Workspace As…",
        shortcut: "",
        vscode_shortcut: "",
        action: "save_workspace_as_dialog",
    },
    PaletteCommand {
        label: "File: Open Recent…",
        shortcut: "",
        vscode_shortcut: "",
        action: "openrecent",
    },
    PaletteCommand {
        label: "File: Save",
        shortcut: "Ctrl+S",
        vscode_shortcut: "",
        action: "w",
    },
    PaletteCommand {
        label: "File: Save As…",
        shortcut: "",
        vscode_shortcut: "",
        action: "saveas",
    },
    PaletteCommand {
        label: "File: Close Tab",
        shortcut: "",
        vscode_shortcut: "Ctrl+W",
        action: "tabclose",
    },
    PaletteCommand {
        label: "File: Quit",
        shortcut: "",
        vscode_shortcut: "",
        action: "q",
    },
    // Edit
    PaletteCommand {
        label: "Edit: Undo",
        shortcut: "u",
        vscode_shortcut: "Ctrl+Z",
        action: "undo",
    },
    PaletteCommand {
        label: "Edit: Redo",
        shortcut: "Ctrl+R",
        vscode_shortcut: "Ctrl+Y",
        action: "redo",
    },
    PaletteCommand {
        label: "Edit: Find & Replace",
        shortcut: "",
        vscode_shortcut: "Ctrl+H",
        action: "substitute",
    },
    // View
    PaletteCommand {
        label: "View: Toggle Sidebar",
        shortcut: "Ctrl+B",
        vscode_shortcut: "",
        action: "sidebar",
    },
    PaletteCommand {
        label: "View: Toggle Terminal",
        shortcut: "Ctrl+T",
        vscode_shortcut: "",
        action: "term",
    },
    PaletteCommand {
        label: "View: Toggle Menu Bar",
        shortcut: "",
        vscode_shortcut: "",
        action: "togglemenu",
    },
    PaletteCommand {
        label: "View: Zoom In",
        shortcut: "Ctrl++",
        vscode_shortcut: "",
        action: "zoomin",
    },
    PaletteCommand {
        label: "View: Zoom Out",
        shortcut: "Ctrl+-",
        vscode_shortcut: "",
        action: "zoomout",
    },
    PaletteCommand {
        label: "View: Command Palette",
        shortcut: "F1",
        vscode_shortcut: "F1",
        action: "palette",
    },
    // Go
    PaletteCommand {
        label: "Go: Find File (Fuzzy)",
        shortcut: "Ctrl+P",
        vscode_shortcut: "",
        action: "fuzzy",
    },
    PaletteCommand {
        label: "Go: Command Center",
        shortcut: "",
        vscode_shortcut: "",
        action: "CommandCenter",
    },
    PaletteCommand {
        label: "Go: Live Grep",
        shortcut: "Ctrl+G",
        vscode_shortcut: "Ctrl+Shift+F",
        action: "grep",
    },
    PaletteCommand {
        label: "Search: Word Under Cursor",
        shortcut: "<leader>sw",
        vscode_shortcut: "<leader>sw",
        action: "GrepWord",
    },
    PaletteCommand {
        label: "Search: Open Buffers",
        shortcut: "<leader>sb",
        vscode_shortcut: "<leader>sb",
        action: "Buffers",
    },
    PaletteCommand {
        label: "Go to Symbol in Editor (Outline)",
        shortcut: "<leader>so",
        vscode_shortcut: "<leader>so",
        action: "document_outline",
    },
    PaletteCommand {
        label: "Help: Search Key Bindings",
        shortcut: "<leader>sk",
        vscode_shortcut: "<leader>sk",
        action: "search_keybindings",
    },
    PaletteCommand {
        label: "Go: Go to Line",
        shortcut: "",
        vscode_shortcut: "Ctrl+G",
        action: "goto_line",
    },
    PaletteCommand {
        label: "Go: Go to Definition",
        // `gd` is Vim's local-declaration motion, not this LSP command
        // (:h gd) — the tag-jump `Ctrl-]` is what invokes the server.
        shortcut: "Ctrl+]",
        vscode_shortcut: "F12",
        action: "lsp_definition",
    },
    PaletteCommand {
        label: "Go: Go to References",
        shortcut: "gr",
        vscode_shortcut: "Shift+F12",
        action: "lsp_references",
    },
    PaletteCommand {
        label: "Go: Go to Implementation",
        shortcut: "gi",
        vscode_shortcut: "Ctrl+F12",
        action: "LspImpl",
    },
    PaletteCommand {
        label: "Go: Jump Back",
        shortcut: "Ctrl+O",
        vscode_shortcut: "Alt+Left",
        action: "jump_back",
    },
    PaletteCommand {
        label: "Go: Navigate Back",
        shortcut: "Ctrl+Alt+Left",
        vscode_shortcut: "",
        action: "navback",
    },
    PaletteCommand {
        label: "Go: Navigate Forward",
        shortcut: "Ctrl+Alt+Right",
        vscode_shortcut: "",
        action: "navforward",
    },
    // Run / Debug
    PaletteCommand {
        label: "Debug: Start / Continue",
        shortcut: "F5",
        vscode_shortcut: "",
        action: "debug",
    },
    PaletteCommand {
        label: "Debug: Pause",
        shortcut: "F6",
        vscode_shortcut: "",
        action: "pause",
    },
    PaletteCommand {
        label: "Debug: Stop",
        shortcut: "Shift+F5",
        vscode_shortcut: "",
        action: "stop",
    },
    PaletteCommand {
        label: "Debug: Step Over",
        shortcut: "F10",
        vscode_shortcut: "",
        action: "stepover",
    },
    PaletteCommand {
        label: "Debug: Step Into",
        shortcut: "F11",
        vscode_shortcut: "",
        action: "stepin",
    },
    PaletteCommand {
        label: "Debug: Step Out",
        shortcut: "Shift+F11",
        vscode_shortcut: "",
        action: "stepout",
    },
    PaletteCommand {
        label: "Debug: Toggle Breakpoint",
        shortcut: "F9",
        vscode_shortcut: "",
        action: "togglebp",
    },
    PaletteCommand {
        label: "Debug: Install Adapter",
        shortcut: "",
        vscode_shortcut: "",
        action: "DapInstall",
    },
    // Terminal
    PaletteCommand {
        label: "Terminal: New Terminal",
        shortcut: "",
        vscode_shortcut: "",
        action: "term",
    },
    PaletteCommand {
        label: "Terminal: Close Terminal",
        shortcut: "",
        vscode_shortcut: "",
        action: "termclose",
    },
    // Git
    PaletteCommand {
        label: "Git: Status",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gstatus",
    },
    PaletteCommand {
        label: "Git: Diff",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gdiff",
    },
    PaletteCommand {
        label: "Git: Diff Split",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gdiffsplit",
    },
    PaletteCommand {
        label: "Git: Switch Branch",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gbranches",
    },
    PaletteCommand {
        label: "Git: Create Branch",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gbranch",
    },
    PaletteCommand {
        label: "Git: Blame",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gblame",
    },
    PaletteCommand {
        label: "Git: Stage Hunk",
        shortcut: "gs",
        vscode_shortcut: "gs",
        action: "Ghs",
    },
    PaletteCommand {
        label: "Git: Push",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gpush",
    },
    PaletteCommand {
        label: "Git: Pull",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gpull",
    },
    PaletteCommand {
        label: "Git: Fetch",
        shortcut: "",
        vscode_shortcut: "",
        action: "Gfetch",
    },
    PaletteCommand {
        label: "Git: Peek Change",
        shortcut: "gD",
        vscode_shortcut: "gD",
        action: "DiffPeek",
    },
    PaletteCommand {
        label: "Git: Toggle Inline Blame",
        shortcut: "<leader>gb",
        vscode_shortcut: "",
        action: "ToggleBlame",
    },
    // LSP
    PaletteCommand {
        label: "LSP: Info",
        shortcut: "",
        vscode_shortcut: "",
        action: "LspInfo",
    },
    PaletteCommand {
        label: "LSP: Restart",
        shortcut: "",
        vscode_shortcut: "",
        action: "LspRestart",
    },
    PaletteCommand {
        label: "LSP: Code Action",
        shortcut: "<leader>ca",
        vscode_shortcut: "Ctrl+.",
        action: "CodeAction",
    },
    PaletteCommand {
        label: "LSP: Format Document",
        shortcut: "",
        vscode_shortcut: "Shift+Alt+F",
        action: "Lformat",
    },
    PaletteCommand {
        label: "LSP: Rename Symbol",
        shortcut: "",
        vscode_shortcut: "F2",
        action: "Rename",
    },
    PaletteCommand {
        label: "LSP: Install Server",
        shortcut: "",
        vscode_shortcut: "",
        action: "LspInstall",
    },
    // Settings
    PaletteCommand {
        label: "Settings: Toggle Wrap",
        shortcut: "",
        vscode_shortcut: "",
        action: "set_wrap_toggle",
    },
    PaletteCommand {
        label: "Settings: Toggle Line Numbers",
        shortcut: "",
        vscode_shortcut: "",
        action: "set_number_toggle",
    },
    PaletteCommand {
        label: "Settings: Toggle Relative Numbers",
        shortcut: "",
        vscode_shortcut: "",
        action: "set_rnu_toggle",
    },
    PaletteCommand {
        label: "Settings: Plugin List",
        shortcut: "",
        vscode_shortcut: "",
        action: "Plugin list",
    },
    PaletteCommand {
        label: "Preferences: Open Settings (JSON)",
        shortcut: "",
        vscode_shortcut: "",
        action: "Settings",
    },
    // Editor groups
    PaletteCommand {
        label: "View: Split Editor Right",
        shortcut: "Ctrl+\\",
        vscode_shortcut: "Ctrl+\\",
        action: "EditorGroupSplit",
    },
    PaletteCommand {
        label: "View: Split Editor Down",
        shortcut: "Ctrl-W E",
        vscode_shortcut: "",
        action: "EditorGroupSplitDown",
    },
    PaletteCommand {
        label: "View: Close Editor Group",
        shortcut: "",
        vscode_shortcut: "",
        action: "EditorGroupClose",
    },
    PaletteCommand {
        label: "View: Focus Other Group",
        shortcut: "Ctrl+2",
        vscode_shortcut: "Ctrl+2",
        action: "EditorGroupFocus",
    },
    PaletteCommand {
        label: "View: Move Tab to Other Group",
        shortcut: "",
        vscode_shortcut: "",
        action: "EditorGroupMoveTab",
    },
    PaletteCommand {
        label: "Markdown: Preview Side-by-Side",
        shortcut: "",
        vscode_shortcut: "",
        action: "MarkdownPreview",
    },
    PaletteCommand {
        label: "Preferences: Open Keybinding Reference",
        shortcut: "",
        vscode_shortcut: "",
        action: "Keybindings",
    },
    PaletteCommand {
        label: "Preferences: Open Keyboard Shortcuts",
        shortcut: "",
        vscode_shortcut: "",
        action: "Keymaps",
    },
    PaletteCommand {
        label: "Diff: Next Change",
        shortcut: "]c",
        vscode_shortcut: "",
        action: "DiffNext",
    },
    PaletteCommand {
        label: "Diff: Previous Change",
        shortcut: "[c",
        vscode_shortcut: "",
        action: "DiffPrev",
    },
    PaletteCommand {
        label: "Diff: Toggle Hide Unchanged",
        shortcut: "",
        vscode_shortcut: "",
        action: "DiffToggleContext",
    },
    // Spell checking
    PaletteCommand {
        label: "Toggle Spell Check",
        shortcut: ":set spell",
        vscode_shortcut: "",
        action: "toggle_spell",
    },
];

/// Renders a shortcut string (as authored in [`PALETTE_COMMANDS`] or a
/// picker hint, e.g. `"Ctrl+Shift+P"`) for display on `platform_name`
/// (a `quadraui::PlatformServices::platform_name()` value: `"macos"`,
/// `"gtk"`, `"win-gui"` or `"tui"`).
///
/// vimcode's shortcut strings always spell the app's primary modifier as
/// `"Ctrl"`, even though `normalize_mac_cmd_as_ctrl` means that key is
/// physically Cmd on macOS. For every backend except macOS this is already
/// the correct on-screen label, so this is a no-op there. On macOS, a
/// shortcut that quadraui recognises as carrying that Ctrl modifier has
/// `"Ctrl"` substituted with `"Cmd"` and is re-rendered through quadraui's
/// accelerator formatter, which knows macOS convention (e.g. `⌘S`, `⇧⌘P`).
/// Anything else — a bare Vim motion like `"gd"` or `"u"`, a function key,
/// a `"<leader>sw"` sequence, a multi-key chord like `"Ctrl-W E"` — has no
/// recognised Ctrl modifier token and is returned unchanged, since
/// uppercasing/reformatting those would change their meaning.
pub(crate) fn format_shortcut_for_platform(shortcut: &str, platform_name: &str) -> String {
    if platform_name != "macos" {
        return shortcut.to_string();
    }
    let has_ctrl_modifier =
        quadraui::parse_key_binding(shortcut).is_some_and(|parsed| parsed.modifiers.ctrl);
    if !has_ctrl_modifier {
        return shortcut.to_string();
    }
    let mac_spelling = shortcut.replace("Ctrl", "Cmd");
    quadraui::render_binding(
        &quadraui::KeyBinding::Literal(mac_spelling),
        quadraui::Platform::Macos,
    )
}

// ─── Unified Picker Types ────────────────────────────────────────────────────

/// Identifies the data source backing a picker modal.
/// Action triggered when a status bar segment is clicked.
#[derive(Debug, Clone, PartialEq)]
pub enum StatusAction {
    GoToLine,
    ChangeLanguage,
    ChangeIndentation,
    ChangeLineEnding,
    ChangeEncoding,
    SwitchBranch,
    LspInfo,
    ToggleSidebar,
    TogglePanel,
    ToggleMenuBar,
    /// Dismiss all completed notifications (click on bell icon).
    DismissNotifications,
    /// Open the workspace-wide Problems (quickfix) list — click on the
    /// always-on error/warning counter segment.
    ShowDiagnostics,
}

// ─── Notification System ────────────────────────────────────────────────────

/// Kind of background operation being tracked by a notification.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum NotificationKind {
    LspInstall,
    LspIndexing,
    ExtensionInstall,
    GitOperation,
    ProjectSearch,
    ProjectReplace,
}

/// A single notification tracking a background operation.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Notification {
    /// Unique ID for this notification.
    pub id: u64,
    /// Kind of operation (for dedup/grouping).
    pub kind: NotificationKind,
    /// Short message displayed in the status bar (e.g. "Installing rust-analyzer…").
    pub message: String,
    /// `true` once the operation is done (switches from spinner to bell).
    pub done: bool,
    /// When the notification was created.
    pub created_at: std::time::Instant,
    /// When the notification was marked done (for auto-dismiss after a delay).
    pub done_at: Option<std::time::Instant>,
}

/// How long toasts stay visible before `prune_toasts` drops them.
pub const TOAST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(5);

/// A transient toast popup, rendered in the bottom-right corner by the
/// backend via `quadraui::*::draw_toast_overlay`. Currently used to surface
/// LSP `$/progress` lifecycle events and the extension-recommendation offer;
/// general-purpose for any future transient notification (build done, save
/// error, etc.).
#[derive(Debug, Clone)]
pub struct EngineToast {
    pub id: u64,
    pub title: String,
    pub body: String,
    pub severity: quadraui::ToastSeverity,
    pub created_at: std::time::Instant,
    /// Ordered action buttons — empty = plain toast with only the dismiss
    /// "×" (`quadraui::ToastHit::Dismiss`) clickable. Each entry's
    /// `ToastHit::Action` is dispatched by `Engine::handle_toast_hit` /
    /// `run_toast_action`.
    pub actions: Vec<EngineToastAction>,
    /// If true, `prune_toasts` never auto-expires this toast via
    /// `TOAST_LIFETIME` — it stays until the user acts (an action
    /// button) or explicitly dismisses it (×). Used for offers that need
    /// a decision: disappearing after 5s would silently revert to
    /// "never asked", with no record the user ever saw it.
    pub sticky: bool,
    /// The label last passed to `push_progress_toast`/`update_progress_toast`
    /// (empty for a plain, non-progress toast). Kept separately from `body`
    /// so `update_progress_toast(id, fraction, None)` can redraw the bar
    /// without wiping a label it was never told to change.
    pub progress_label: String,
}

/// One action button on an [`EngineToast`] (`quadraui::ToastButton`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineToastAction {
    pub kind: ToastActionKind,
    /// Painted with the theme's accent fill instead of the plain secondary
    /// look (`quadraui::ToastButton::primary`). At most one action per toast
    /// should set this.
    pub primary: bool,
}

/// Semantic action wired to one of a toast's action buttons
/// (`quadraui::ToastButton`). `Engine::handle_toast_hit` matches on this
/// (via `run_toast_action`) to decide what `ToastHit::Action` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastActionKind {
    /// Install the named extension via `ext_install_from_registry`. Shown
    /// from `lsp_did_open`'s "recommended extension" offer.
    InstallExtension(String),
    /// "Don't ask again": permanently dismiss the named extension
    /// recommendation via `ExtensionState::mark_dismissed` + save. Only
    /// reachable via the toast's own button or the `ToastStackController`
    /// keyboard focus, never a hijacked vim key.
    DismissExtension(String),
}

impl ToastActionKind {
    /// Label painted on the toast's action button.
    pub(crate) fn button_label(&self) -> &'static str {
        match self {
            ToastActionKind::InstallExtension(_) => "Install",
            ToastActionKind::DismissExtension(_) => "Don't ask again",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum PickerSource {
    Files,
    Grep,
    Commands,
    Buffers,
    Keybindings,
    RecentFiles,
    Marks,
    Registers,
    GitBranches,
    /// Command Center: dynamic prefix routing (>, @, #, :, ?).
    CommandCenter,
    /// Language/filetype picker (click on language segment in status bar).
    Languages,
    /// Indentation picker (click on indent segment in status bar).
    Indentation,
    /// Line ending picker (LF / CRLF).
    LineEndings,
    /// Recent workspaces. Replaces the native GTK Dialog and the TUI's old
    /// folder picker with the engine-driven picker.
    RecentWorkspaces,
    /// `:AiSessions`: past sessions for the active ACP agent and
    /// workspace, sourced from `crate::core::acp_sessions::AcpSessionIndex`
    /// (ACP has no `session/list` method — this is vimcode's own record of
    /// sessions it has itself created).
    AcpSessions,
    Custom(String),
}

/// Cached breadcrumb segment info for keyboard navigation.
/// Mirrors render::BreadcrumbSegment but lives in the engine (library) crate.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct BreadcrumbSegmentInfo {
    pub label: String,
    pub is_symbol: bool,
    pub path_prefix: Option<PathBuf>,
    pub symbol_line: Option<usize>,
    /// For symbol segments: the name of the parent scope (container).
    /// `None` for top-level symbols and path segments.
    pub parent_scope: Option<String>,
}

/// A single item in the picker list.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PickerItem {
    /// Text shown in the result list.
    pub display: String,
    /// Text matched against the query by `quadraui::text_util::fuzzy_score`.
    pub filter_text: String,
    /// Right-aligned hint (shortcut, line number, etc.).
    pub detail: Option<String>,
    /// What happens when this item is confirmed.
    pub action: PickerAction,
    /// Nerd Font icon prefix.
    pub icon: Option<String>,
    /// Fuzzy match score (set during filtering).
    pub score: i32,
    /// Byte positions in `display` that matched the query (for highlight).
    pub match_positions: Vec<usize>,
    /// Tree nesting depth (0 = top-level). Used for symbol outline tree view.
    pub depth: usize,
    /// Whether this item has children that can be expanded.
    pub expandable: bool,
    /// Whether this item's children are currently visible.
    pub expanded: bool,
}

/// The action taken when a picker item is confirmed.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum PickerAction {
    OpenFile(PathBuf),
    OpenFileAtLine(PathBuf, usize),
    ExecuteCommand(String),
    JumpToMark(char),
    PasteRegister(char),
    CheckoutBranch(String),
    /// Go to a specific line number in the active buffer.
    GotoLine(usize),
    /// Jump to a symbol location (file, line, col).
    GotoSymbol(PathBuf, usize, usize),
    /// Set language/filetype for the active buffer.
    SetLanguage(String),
    /// Set indentation: (expand_tab, tabstop/shift_width).
    SetIndentation(bool, u8),
    /// Set line ending format: true = CRLF, false = LF.
    SetLineEnding(bool),
    /// Open a workspace folder (recent-workspaces picker).
    OpenWorkspace(PathBuf),
    /// Resume a past ACP session by id via `session/load` (`:AiSessions`
    /// picker).
    ResumeAcpSession(String),
    Custom(String),
}

/// Preview context shown in the picker's right pane.
#[derive(Debug, Clone)]
pub struct PickerPreview {
    /// Lines to display: (1-based line number, text, is_highlighted).
    pub lines: Vec<(usize, String, bool)>,
    /// Syntax-highlight spans for each line in `lines`, parallel by index:
    /// `highlights[i]` lists `(start_byte, end_byte, scope)` triples
    /// relative to `lines[i]`'s own text, from the same tree-sitter
    /// pipeline the main editor uses. Empty for a line whose file's
    /// language isn't recognised.
    pub highlights: Vec<Vec<(usize, usize, String)>>,
}

/// How a file should be opened: as a temporary preview or permanent buffer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OpenMode {
    /// Preview mode: replaces the current window's buffer temporarily.
    /// Used internally; sidebar clicks use `open_file_in_tab` instead.
    #[allow(dead_code)]
    Preview,
    Permanent,
}

/// Maximum depth for macro recursion to prevent infinite loops.
const MAX_MACRO_RECURSION: usize = 100;

/// Number of context lines to keep visible around diff changes when hiding unchanged sections.
const DIFF_CONTEXT_LINES: usize = 3;

/// Construction-time placeholder for the shadow `app_shell`'s sidebar width
/// and [`Engine::default_sidebar_width_lh`] — neither field's own doc's
/// "no backend `UnitProfile` is known yet" default means anything on its
/// own; it just has to be the same literal in both places until `App::
/// shell_config` corrects it to the real per-backend default.
const SIDEBAR_WIDTH_PLACEHOLDER_LH: f32 = 30.0;

/// Per-line diff status used by the two-way diff feature (`:diffthis` / `:diffsplit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLine {
    Same,
    Added,
    Removed,
    /// Filler line inserted for alignment — no buffer content.
    Padding,
}

/// One entry in the aligned diff sequence.  Maps a visual row to either
/// a real buffer line (`source_line = Some(n)`) or a padding filler
/// (`source_line = None`).
#[derive(Clone, Copy, Debug)]
pub struct AlignedDiffEntry {
    pub source_line: Option<usize>,
}

/// Direction of the last search operation
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SearchDirection {
    Forward,  // Last search was '/'
    Backward, // Last search was '?'
}

/// Toggle options for the inline find/replace overlay (Ctrl+F).
#[derive(Debug, Clone, Default)]
pub struct FindReplaceOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
    /// Replace preserving the case pattern of the match (e.g. "Foo"→"Bar", "FOO"→"BAR").
    pub preserve_case: bool,
    /// Only search within the current visual selection range.
    pub in_selection: bool,
}

// ── Find/replace overlay types (lifted to quadraui) ────────────────────────

/// Re-exports of the lifted `FindReplace` primitive types from
/// quadraui. Existing engine + render + backend call sites keep
/// referencing `core::engine::FindReplaceClickTarget` etc. unchanged
/// — the canonical definitions live in
/// [`quadraui::primitives::find_replace`].
pub use quadraui::{FindReplaceClickTarget, FrHitRegion, FR_PANEL_WIDTH};

/// Wrapper around `quadraui::compute_find_replace_hit_regions` that
/// reads the replace-button glyph widths from
/// [`crate::icons::FIND_REPLACE`] / `FIND_REPLACE_ALL`. Engine /
/// render call sites that don't want to touch icons keep the same
/// `(panel_w, show_replace, match_info)` signature this wrapper
/// preserves.
pub fn compute_find_replace_hit_regions(
    panel_w: u16,
    show_replace: bool,
    match_info: &str,
) -> (Vec<(FrHitRegion, FindReplaceClickTarget)>, u16) {
    let r1_w = crate::icons::FIND_REPLACE.s().chars().count() as u16;
    let ra_w = crate::icons::FIND_REPLACE_ALL.s().chars().count() as u16;
    quadraui::compute_find_replace_hit_regions(panel_w, show_replace, match_info, r1_w, ra_w)
}

// ── Activity bar hit regions ────────────────────────────────────────────────

/// Click target within the activity bar icon column.
/// Backends resolve row position → `ActivityBarTarget`, then apply
/// panel-switching logic locally (since sidebar visibility is backend state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityBarTarget {
    /// Hamburger menu (row 0) — toggles menu bar.
    MenuToggle,
    /// Built-in panel by name.
    Panel(SidebarPanel),
    /// Extension panel by registered name.
    ExtensionPanel(String),
    /// Settings (bottom row).
    Settings,
}

/// Built-in sidebar panels (shared across backends).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarPanel {
    Explorer,
    Search,
    Debug,
    Git,
    Extensions,
    Ai,
}

/// Resolve an activity bar row (0-indexed from the top of the activity bar)
/// to a click target. `bar_height` is the total activity bar height in rows.
/// `ext_panel_names` is the sorted list of registered extension panel names.
pub fn resolve_activity_bar_click(
    row: u16,
    bar_height: u16,
    ext_panel_names: &[String],
) -> Option<ActivityBarTarget> {
    let settings_row = bar_height.saturating_sub(1);
    match row {
        0 => Some(ActivityBarTarget::MenuToggle),
        1 => Some(ActivityBarTarget::Panel(SidebarPanel::Explorer)),
        2 => Some(ActivityBarTarget::Panel(SidebarPanel::Search)),
        3 => Some(ActivityBarTarget::Panel(SidebarPanel::Debug)),
        4 => Some(ActivityBarTarget::Panel(SidebarPanel::Git)),
        5 => Some(ActivityBarTarget::Panel(SidebarPanel::Extensions)),
        6 => Some(ActivityBarTarget::Panel(SidebarPanel::Ai)),
        r if r == settings_row && settings_row >= 7 => Some(ActivityBarTarget::Settings),
        r if r >= 7 => {
            let ext_idx = (r - 7) as usize;
            ext_panel_names
                .get(ext_idx)
                .map(|name| ActivityBarTarget::ExtensionPanel(name.clone()))
        }
        _ => None,
    }
}

// ── Tab bar hit regions ─────────────────────────────────────────────────────

/// Click target within a group's tab bar.
/// Backends resolve native coordinates → `TabBarClickTarget`, then call
/// `Engine::handle_tab_bar_click()` for shared dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabBarClickTarget {
    /// Click on a tab (switch to it). Index into the group's tab list.
    Tab(usize),
    /// Click on a tab's close button. Index into the group's tab list.
    CloseTab(usize),
    /// Split editor right button.
    SplitRight,
    /// Split editor down button.
    SplitDown,
    /// Action menu button (the "…" overflow menu).
    ActionMenu,
    /// Diff toolbar: previous change.
    DiffPrev,
    /// Diff toolbar: next change.
    DiffNext,
    /// Diff toolbar: toggle inline/side-by-side.
    DiffToggle,
}

// ── Context menu hit regions ────────────────────────────────────────────────

/// Result of resolving a click against a context menu popup.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuClickResult {
    /// Click on a menu item at this index.
    Item(usize),
    /// Click inside the popup but not on any item (e.g. separator, border).
    InsidePopup,
    /// Click outside the popup — should dismiss the menu.
    Outside,
}

/// Parse a `ContextMenuHit::Item(id)` back to the engine-side item index.
/// The adapter (`context_menu_panel_to_quadraui_context_menu`) synthesises
/// ids as `"context:N"` where N is the engine index.
pub fn context_menu_hit_to_idx(hit: &quadraui::ContextMenuHit) -> Option<usize> {
    if let quadraui::ContextMenuHit::Item(id) = hit {
        id.as_str()
            .strip_prefix("context:")
            .and_then(|s| s.parse::<usize>().ok())
    } else {
        None
    }
}

#[cfg(test)]
/// Compute the context menu popup bounds and resolve a click position.
///
/// `items` — the menu items (separator_after items add an extra visual row).
/// `screen_x`, `screen_y` — popup origin (top-left, clamped to screen).
/// `term_w`, `term_h` — terminal dimensions.
/// `click_col`, `click_row` — absolute click position.
///
/// Returns the click result.
pub fn resolve_context_menu_click(
    items: &[ContextMenuItem],
    screen_x: u16,
    screen_y: u16,
    term_w: u16,
    term_h: u16,
    click_col: u16,
    click_row: u16,
) -> ContextMenuClickResult {
    if items.is_empty() {
        return ContextMenuClickResult::Outside;
    }
    let sep_count = items.iter().filter(|i| i.separator_after).count() as u16;
    let popup_h = items.len() as u16 + sep_count + 2; // items + separators + top/bottom border
    let max_label = items.iter().map(|i| i.label.len()).max().unwrap_or(4);
    let max_sc = items.iter().map(|i| i.shortcut.len()).max().unwrap_or(0);
    let popup_w = (max_label + max_sc + 6).clamp(20, 50) as u16;
    let px = screen_x.min(term_w.saturating_sub(popup_w));
    let py = screen_y.min(term_h.saturating_sub(popup_h));

    // Outside popup?
    if click_col < px || click_col >= px + popup_w || click_row < py || click_row >= py + popup_h {
        return ContextMenuClickResult::Outside;
    }

    // Inside popup — find which item
    let inner_row = click_row.saturating_sub(py).saturating_sub(1); // -1 for top border
    let mut visual_row: u16 = 0;
    for (i, item) in items.iter().enumerate() {
        if visual_row == inner_row && item.enabled {
            return ContextMenuClickResult::Item(i);
        }
        visual_row += 1;
        if item.separator_after {
            visual_row += 1;
        }
    }
    ContextMenuClickResult::InsidePopup
}

/// C preprocessor directive kind for `[#` / `]#` navigation.
pub(crate) enum PreprocKind {
    If,
    ElseElif,
    Endif,
}

/// Which section of the debug sidebar currently has the selection cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugSidebarSection {
    #[default]
    Variables,
    Watch,
    CallStack,
    Breakpoints,
}

/// Which panel is shown in the bottom area. The tab strip always offers
/// `Problems` and `Output` as placeholders (no diagnostics/channel content
/// is wired up yet); `DebugOutput` and `Terminal` only appear once there is
/// something to show (a running debug session / an open terminal); `Plugin`
/// appears once a `vimcode.ui.register_view` view has been docked via
/// `Engine::open_plugin_view_dock` (`vimcode.ui.open_view(name, {location =
/// "dock"})`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BottomPanelKind {
    /// Placeholder — no diagnostics content is wired up yet.
    Problems,
    /// Placeholder — no output-channel content is wired up yet.
    Output,
    DebugOutput,
    /// A `vimcode.ui.register_view` view docked into the bottom panel,
    /// named by the view's registration name. Reused by name — docking the
    /// same view twice re-focuses this one rather than creating another
    /// (`Engine::open_plugin_view_dock`), the dock's twin of
    /// `Engine::active_plugin_view_tab`'s "no duplicate tabs" behavior for
    /// editor-area tabs.
    Plugin(String),
    #[default]
    Terminal,
}

/// Cached hit-test data from the last paint of the terminal toolbar.
pub enum TerminalToolbarHits {
    FindBar {
        layout: quadraui::StatusBarLayout,
        origin_x: f64,
    },
    /// `layout` is bar-relative (`quadraui::TabBarLayout`'s own
    /// convention — see that type's doc), unlike the deprecated
    /// `TabBarHits` this replaced, which was absolute. `origin_x` is the
    /// toolbar rect's own left edge, so callers shift an absolute click x
    /// by it before hit-testing (mirrors the `FindBar` arm's `origin_x`
    /// above).
    TabStrip {
        layout: quadraui::TabBarLayout,
        origin_x: f64,
    },
}

/// Cached hit-test data from the last paint of the bottom panel's own
/// (Terminal / Debug Output) tab strip. `layout` is bar-relative; `origin_x`
/// is the strip's own absolute left edge, used to shift an absolute click x
/// into `layout`'s space before hit-testing.
#[derive(Debug, Clone, PartialEq)]
pub struct BottomTabStripHits {
    pub layout: quadraui::TabBarLayout,
    pub origin_x: f64,
}

/// Cached vertical geometry of the bottom panel (tab bar + toolbar + content),
/// written at paint time so click handlers don't have to recompute the snapped
/// panel top from chrome/status/wildmenu heights. Units match the backend's
/// click coordinates: pixels for GTK, character rows for TUI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BottomPanelGeometry {
    /// Top edge of the tab-bar row (= panel top).
    pub top_y: f64,
    /// Total panel height in the same unit as `top_y`.
    pub height: f64,
    /// Y offset of the toolbar row relative to `top_y`.
    /// GTK: `(line_height * 1.6).ceil()` (tab bar is taller than a normal row).
    /// TUI: `1.0`.
    pub toolbar_y: f64,
    /// Y offset of the content area relative to `top_y`.
    /// GTK: `toolbar_y + line_height`. TUI: `2.0`.
    pub content_y: f64,
    /// Height of one content row (line_height for GTK, 1.0 for TUI). Used to
    /// compute `row_offset` within the content zone.
    pub content_row_h: f64,
}

/// Click zone within the bottom panel as resolved by
/// [`Engine::resolve_bottom_panel_zone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomPanelZone {
    /// Row 0 — the shared "PROBLEMS / OUTPUT / DEBUG CONSOLE / TERMINAL" tab strip.
    TabBar,
    /// Row 1 — the per-terminal toolbar (tab strip or find bar).
    Toolbar,
    /// Row 2+ — the panel content. `row_offset` is the row index relative
    /// to the top of the content area (0 = first content row).
    Content { row_offset: u16 },
}

/// Action resolved from a terminal toolbar click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalToolbarAction {
    SwitchTab(usize),
    CloseTab,
    ToggleMaximize,
    ToggleSplit,
    AddTab,
    CloseFindBar,
    StartResize,
    None,
}

/// Action returned by [`Engine::handle_terminal_key`] — the engine decides
/// what a keypress means; the backend executes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalKeyAction {
    /// Send raw bytes to the PTY.
    SendToPty(Vec<u8>),
    /// Copy terminal selection — backend reads text and writes to clipboard.
    CopySelection,
    /// Paste clipboard text to PTY (bracketed-paste wrapped).
    PasteClipboard,
    /// Already handled by the engine (tab switch, find bar, etc.).
    Handled,
    /// Key has no terminal mapping — ignore.
    Ignore,
}

// ── Context menu data model ──────────────────────────────────────────────────

/// What the context menu was opened on.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ContextMenuTarget {
    Tab {
        group_id: GroupId,
        tab_idx: usize,
    },
    ExplorerFile {
        path: PathBuf,
    },
    ExplorerDir {
        path: PathBuf,
    },
    /// The Explorer header's "..." overflow menu — opened from the
    /// view-actions toolbar row, not a right-clicked row, so (unlike
    /// [`Self::ExplorerFile`]/[`Self::ExplorerDir`]) it carries no target
    /// path: every action it offers (New File, New Folder, Refresh,
    /// Collapse All) is the same panel-level operation the toolbar's own
    /// buttons run, fully resolved inside `Engine::context_menu_confirm`
    /// with no backend follow-up needed.
    ExplorerPanel,
    Editor,
    EditorActionMenu {
        group_id: GroupId,
    },
    ExtPanel {
        panel_name: String,
        /// The section the right-clicked row belongs to; always resolved,
        /// including for a section header row.
        section: String,
        /// The right-clicked item's id — empty when the menu was opened on
        /// a section header row rather than an item row.
        item_id: String,
        /// The right-clicked row's flat index, echoed back in the
        /// `panel_action` event so the plugin can resolve it the same way
        /// `panel_select`/`panel_double_click` do.
        index: usize,
    },
    /// A Board-panel card — right-clicked, or opened via a future
    /// keyboard binding. `context_menu_confirm`'s items are the provider's
    /// own declared actions for this card's stage
    /// (`Engine::open_board_context_menu`); confirming one runs
    /// `Engine::run_board_action_by_name`.
    Board {
        card_id: quadraui::WidgetId,
    },
    /// A right-clicked row inside a `vimcode.ui.register_view` view's body.
    /// Items are every command the view's plugin registered with
    /// `vimcode.command(name, fn, { context_menu = view_name, ... })` —
    /// see `Engine::open_plugin_view_context_menu`. Confirming one runs the
    /// command through `Engine::execute_command`, the same dispatch path
    /// the command palette and menu bar use.
    PluginView {
        view_name: String,
    },
}

/// A single item in a context menu popup.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: String,
    pub shortcut: String,
    pub separator_after: bool,
    pub enabled: bool,
}

/// State for a sidebar hover popup with rendered markdown content.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PanelHoverPopup {
    /// Raw markdown source (already passed through
    /// `core::markdown::linkify_bare_urls`). Styled at paint time via
    /// `quadraui::compose::markdown::render_markdown_to_styled` with the
    /// active theme — see `EditorHoverPopup::markdown`'s doc for the
    /// full rationale.
    pub markdown: String,
    /// Plain per-line text (markdown syntax stripped) — used for the
    /// popup's empty-content check and content-width sizing.
    pub line_text: Vec<String>,
    /// Per-line tree-sitter highlights for fenced code-block lines. See
    /// `EditorHoverPopup::code_highlights`.
    pub code_highlights: Vec<Vec<crate::core::markdown::MdCodeHighlight>>,
    /// Clickable link URLs: (line_idx, start_byte, end_byte, url).
    pub links: Vec<(usize, usize, usize, String)>,
    /// Panel name this hover belongs to.
    pub panel_name: String,
    /// Item ID within the panel.
    pub item_id: String,
    /// Flat index of the hovered item (used for positioning).
    pub item_index: usize,
}

impl PanelHoverPopup {
    /// Whether this hover comes from a native (trusted) panel like
    /// source_control. Dead in ShellApp mode until panel hover is re-wired.
    #[allow(dead_code)]
    pub fn is_native(&self) -> bool {
        self.panel_name == "source_control"
    }
}

/// Source of an editor hover popup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum EditorHoverSource {
    /// LSP hover information (triggered by K or gh).
    Lsp,
    /// LSP diagnostic message at position.
    Diagnostic,
    /// Plugin annotation virtual text.
    Annotation,
    /// Plugin-registered hover provider.
    Plugin(String),
}

/// State for a hover popup anchored to a position in the editor buffer.
/// Supports rich markdown content, clickable links, and keyboard focus.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct EditorHoverPopup {
    /// Raw markdown source (already passed through
    /// `core::markdown::linkify_bare_urls`, and with any "Go to" nav links
    /// appended). Styled at paint time via
    /// `quadraui::compose::markdown::render_markdown_to_styled` with the
    /// active theme — see `render.rs`'s `markdown_hover_to_quadraui_lines`
    pub markdown: String,
    /// Plain per-line text (markdown syntax stripped) — used for scroll
    /// bounds, clipboard copy, and selection extraction. Computed once, at
    /// show time, via `core::markdown::hover_markdown_structure` (theme-
    /// independent, so it doesn't drift from what's painted regardless of
    /// theme changes while the popup is open).
    pub line_text: Vec<String>,
    /// Per-line tree-sitter highlights for fenced code-block lines (empty
    /// for non-code-block lines). Byte offsets are relative to the code
    /// line's own raw text — see `hover_markdown_structure`'s doc.
    pub code_highlights: Vec<Vec<crate::core::markdown::MdCodeHighlight>>,
    /// Clickable link regions: (line_idx, start_byte, end_byte, url).
    pub links: Vec<(usize, usize, usize, String)>,
    /// Buffer line where the hover is anchored (0-indexed).
    pub anchor_line: usize,
    /// Buffer column where the hover is anchored (0-indexed).
    pub anchor_col: usize,
    /// What triggered this hover.
    pub source: EditorHoverSource,
    /// Scroll offset for long content.
    pub scroll_top: usize,
    /// Currently focused link index (for keyboard navigation within the popup).
    pub focused_link: Option<usize>,
    /// Fixed popup width in characters, computed once when first shown.
    pub popup_width: usize,
    /// Frozen scroll offsets — captured when popup is first shown so it stays
    /// at a fixed screen position regardless of subsequent editor scrolling.
    pub frozen_scroll_top: usize,
    pub frozen_scroll_left: usize,
    /// Text selection within the popup content (mouse drag or keyboard).
    pub selection: Option<HoverSelection>,
}

/// Text selection within a hover popup, in content coordinates (line, char column).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverSelection {
    /// Anchor position (where selection started).
    pub anchor_line: usize,
    pub anchor_col: usize,
    /// Active position (where selection currently extends to).
    pub active_line: usize,
    pub active_col: usize,
}

impl HoverSelection {
    /// Return the selection range normalized so start <= end.
    pub fn normalized(&self) -> (usize, usize, usize, usize) {
        if (self.anchor_line, self.anchor_col) <= (self.active_line, self.active_col) {
            (
                self.anchor_line,
                self.anchor_col,
                self.active_line,
                self.active_col,
            )
        } else {
            (
                self.active_line,
                self.active_col,
                self.anchor_line,
                self.anchor_col,
            )
        }
    }

    /// Extract the selected text from the given popup lines.
    pub fn extract_text(&self, lines: &[String]) -> String {
        let (sl, sc, el, ec) = self.normalized();
        if sl == el {
            // Single line selection
            if let Some(line) = lines.get(sl) {
                let chars: Vec<char> = line.chars().collect();
                let start = sc.min(chars.len());
                let end = ec.min(chars.len());
                return chars[start..end].iter().collect();
            }
            return String::new();
        }
        let mut result = String::new();
        for li in sl..=el.min(lines.len().saturating_sub(1)) {
            if let Some(line) = lines.get(li) {
                let chars: Vec<char> = line.chars().collect();
                if li == sl {
                    let start = sc.min(chars.len());
                    result.push_str(&chars[start..].iter().collect::<String>());
                } else if li == el {
                    let end = ec.min(chars.len());
                    result.push_str(&chars[..end].iter().collect::<String>());
                } else {
                    result.push_str(line);
                }
                if li < el {
                    result.push('\n');
                }
            }
        }
        result
    }
}

/// Check if a URL has a safe scheme for opening in a browser.
/// Allows `https://`, `http://`, and `command:` schemes.
pub fn is_safe_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("command:")
}

/// A platform action requested by engine logic that must be carried out via
/// the runner-owned `backend`'s `quadraui::PlatformServices`. Multiple
/// separate per-OS opener implementations previously hand-rolled their own
/// `#[cfg(target_os = ...)]` calls; this enum consolidates them through
/// `quadraui::PlatformServices`, which carries a correct, tested opener per
/// backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingPlatformAction {
    /// Open a URL in the platform's default browser/handler
    /// (`PlatformServices::open_url_result`). Always `is_safe_url`-validated
    /// *before* being queued (at each push site — `Engine::open_url`, `gx`),
    /// never here, so an unsafe scheme can never even enter the queue.
    OpenUrl(String),
    /// Reveal a path in the platform's file manager, selected
    /// (`PlatformServices::reveal_in_file_manager`).
    Reveal(PathBuf),
    /// Open a path with the platform's default handler for it
    /// (`PlatformServices::open_path`), e.g. an editor associated with a
    /// file extension or a folder's default file manager.
    OpenPath(PathBuf),
    /// Send a desktop notification (`PlatformServices::send_notification`).
    /// Carries primitive fields rather than a `quadraui::Notification`
    /// (which has no `PartialEq`/`Eq` impl) so this enum keeps deriving
    /// both.
    Notify {
        title: String,
        body: String,
        urgent: bool,
    },
    /// A file/save/folder picker dialog requested through the plugin API,
    /// resolved by `callback_id` once the user picks or cancels.
    PluginDialog(PluginDialogRequest),
    /// Move a file or folder to the platform trash/recycle bin
    /// (`PlatformServices::move_to_trash`) rather than hard-deleting it.
    /// Queued by the Explorer delete confirm flow once the user confirms —
    /// any buffers open under the path are already closed by the time this
    /// is queued, so the runner only needs to carry out the filesystem move
    /// and report success/failure back through `Engine::message`. `is_dir`
    /// is captured at confirm time (before the move) so the runner doesn't
    /// need to stat a path whose existence is about to change once this
    /// queue drains.
    MoveToTrash { path: PathBuf, is_dir: bool },
}

/// Which `quadraui::PlatformServices` dialog method a [`PluginDialogRequest`]
/// maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginDialogKind {
    Open,
    Save,
    Folder,
}

/// A file/save/folder dialog requested via `vimcode.platform.show_*_dialog`.
///
/// Mirrors `quadraui::FileDialogOptions` field-for-field, but as a local,
/// `Eq`-able struct — `FileDialogOptions` itself has no `PartialEq`/`Eq`
/// impl, so it can't live inside `PendingPlatformAction` directly. Converted
/// to the real `quadraui::FileDialogOptions` only where the dialog is
/// actually shown (`render::run_pending_platform_action`).
/// Carries only `callback_id`, with no liveness handle like
/// [`PluginTimerEntry`]'s `Weak<PluginManager>`. That is safe only because a
/// replaced `PluginManager` starts with an empty `platform_dialog_callbacks`
/// map and an id counter reset to 0: resolving a stale `callback_id` against
/// the new manager misses the lookup instead of firing a stranger's
/// callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDialogRequest {
    pub kind: PluginDialogKind,
    pub title: Option<String>,
    pub initial_dir: Option<PathBuf>,
    pub initial_filename: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
    pub callback_id: u64,
}

/// Convert a hex ASCII byte to its numeric value (0–15), or `None`.
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// State for an open context menu popup (engine-driven, rendered by TUI).
///
/// Kept as vimcode's own state rather than folded into
/// [`quadraui::ContextMenuController`] — see
/// `render::paint_context_menu_rung`'s doc for the concrete capability
/// gap (`ContextMenuController::handle` has no `MouseMove` arm yet, so it
/// can't host the tested hover-follows-pointer behaviour `screen_x`/
/// `screen_y`/`selected` currently drive) and the follow-up path once
/// that lands upstream.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ContextMenuState {
    pub target: ContextMenuTarget,
    pub items: Vec<ContextMenuItem>,
    pub selected: usize,
    pub screen_x: u16,
    pub screen_y: u16,
    /// Height of the trigger element in line_height units (f32 so
    /// backends with sub-cell row heights — e.g. GTK's tab row at
    /// ceil(1.6 * line_height) — can place the menu flush against the
    /// trigger). Non-zero opts into `ContextMenuPlacement::Below`;
    /// right-click flows leave this at 0.0 and use AnchorPoint.
    pub trigger_height: f32,
}

/// One visible row in the flat explorer file-tree list.
#[derive(Debug, Clone)]
pub struct ExplorerRow {
    pub depth: usize,
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_expanded: bool,
}

/// State for inline rename editing in the explorer sidebar.
#[derive(Debug, Clone)]
pub struct ExplorerRenameState {
    /// The file/directory being renamed.
    pub path: PathBuf,
    /// Current text input (the new name).
    pub input: String,
    /// Byte-offset cursor position within `input`.
    pub cursor: usize,
    /// Byte-offset selection anchor (if different from cursor, text between
    /// `selection_anchor` and `cursor` is selected).  `None` = no selection.
    pub selection_anchor: Option<usize>,
}

/// State for inline new-file/folder creation in the explorer sidebar.
#[derive(Debug, Clone)]
pub struct ExplorerNewEntryState {
    /// The directory under which the new entry will be created.
    pub parent_dir: PathBuf,
    /// Current text input (the new name).
    pub input: String,
    /// Byte-offset cursor position within `input`.
    pub cursor: usize,
    /// Whether creating a folder (true) or a file (false).
    pub is_folder: bool,
}

/// One panel in a VSCode-style editor-group split.
/// Each group owns its own tab bar and independent tab navigation.
/// Single-group mode (the default) is identical to the previous behaviour.
#[derive(Debug, Clone)]
pub struct EditorGroup {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    /// Index of the first visible tab in the tab bar (for scroll-into-view).
    /// Updated by `ensure_active_tab_visible()` whenever the active tab changes.
    pub tab_scroll_offset: usize,
    /// Available width of the tab bar in character columns.  Set by the
    /// renderer each frame via `Engine::set_tab_bar_width()`.  Defaults to
    /// `usize::MAX` so that before the first render, we assume all tabs fit.
    pub tab_bar_width: usize,
}

impl EditorGroup {
    pub fn new(initial_tab: Tab) -> Self {
        Self {
            tabs: vec![initial_tab],
            active_tab: 0,
            tab_scroll_offset: 0,
            tab_bar_width: usize::MAX,
        }
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }
}

// ─── User keymaps ────────────────────────────────────────────────────────────

/// Vim's `maxmapdepth` default — the recursion ceiling for `:map`-style
/// (non-`noremap`) key-to-keys expansion. Vim errors with `E223: recursive
/// mapping` past this depth rather than hanging on a cycle like `nmap a b` +
/// `nmap b a`; vimcode does the same.
pub(crate) const MAXMAPDEPTH: usize = 1000;

/// What a [`UserKeymap`] does when its `keys` (lhs) match: run an ex command,
/// or feed a raw key sequence (rhs) back through the normal key path.
/// The `:`-prefix on the persisted string distinguishes them: `":join"`
/// parses as `Ex("join")`, anything else (`"<Esc>"`, `"<C-w>h"`, …) parses as
/// `Keys([...])`. This makes vim's single most common mapping line,
/// `inoremap jk <Esc>`, expressible — key-to-keys remapping is supported.
#[derive(Debug, Clone, PartialEq)]
pub enum UserKeymapAction {
    /// Ex command to run (without leading `:`), e.g. `"Commentary"`.
    Ex(String),
    /// Key sequence to feed back through `Engine::handle_key`, in the same
    /// encoded-token form as `UserKeymap::keys` (e.g. `["<Esc>"]`).
    Keys(Vec<String>),
    /// A Lua callback registered via `vimcode.keymap.set`, identified
    /// by an opaque id into `plugin::PluginManager`'s callback table (the
    /// registry key itself can't live here — this enum has no `Lua`
    /// dependency and derives `PartialEq`, which `mlua::RegistryKey` does
    /// not). Consulted through the same before-built-ins path as a config
    /// keymap, which is what lets a plugin own a key with a built-in meaning
    /// (`s`, `ys`, `gc`, …). Dispatch lives in
    /// `Engine::dispatch_lua_keymap`.
    Lua(u64),
}

impl std::fmt::Display for UserKeymapAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserKeymapAction::Ex(cmd) => write!(f, ":{cmd}"),
            UserKeymapAction::Keys(keys) => write!(f, "{}", keys.join("")),
            UserKeymapAction::Lua(id) => write!(f, "<lua:{id}>"),
        }
    }
}

/// A parsed user-defined key mapping from settings.json, or a Lua keymap
/// registered via `vimcode.keymap.set` — both are consulted through
/// the same before-built-ins path (`Engine::try_user_keymap`), which is what
/// lets a Lua map own a key with a built-in meaning.
#[derive(Debug, Clone)]
pub struct UserKeymap {
    /// Mode: "n", "v", "x", "o", "i", "c", "s" (vim's `:map-modes` letters;
    /// "s" — Select mode — is accepted for parsing/listing but never active,
    /// since vimcode has no separate Select mode from Visual).
    pub mode: String,
    /// `true` for a `noremap`-family definition: the rhs is fed through
    /// `handle_key` with user-keymap matching disabled, so it cannot recurse
    /// into another mapping. `false` (`map`-family) allows recursion, guarded
    /// by [`MAXMAPDEPTH`]. Always `true` for a Lua keymap (there is no
    /// recursive-rhs concept for a callback).
    pub noremap: bool,
    /// Parsed key sequence, e.g. `["g", "c", "c"]` or `["<C-/>"]`.
    pub keys: Vec<String>,
    /// What firing this mapping does.
    pub action: UserKeymapAction,
    /// `None` for a global mapping (every config keymap, and a Lua keymap
    /// registered without `{buffer = ...}`); `Some(id)` restricts matching to
    /// that one buffer (via `vimcode.keymap.set(mode, lhs, fn, {buffer =
    /// handle})`).
    pub buffer: Option<BufferId>,
    /// Human-readable description (`opts.desc` on a Lua keymap), surfaced by
    /// keymap enumeration (`vimcode.keymap.list()`) for a which-key style
    /// extension. Always `None` for a config keymap.
    pub desc: Option<String>,
}

/// Normalize one `<...>` key-notation token to vimcode's canonical encoded
/// form (the format `encode_keypress`/`decode_keypress` use), accepting
/// vim's common spellings case-insensitively. `<leader>` is left as a literal
/// marker — it is expanded against `Settings::leader` in
/// `Engine::rebuild_user_keymaps`, since this free function has no settings
/// access. Unrecognised tokens (`<F1>`, `<Up>`, `<Plug>foo`, …) pass through
/// unchanged, since those are also vimcode's own storage format.
fn normalize_key_token(tok: &str) -> String {
    if tok.len() < 3 || !tok.starts_with('<') || !tok.ends_with('>') {
        return tok.to_string();
    }
    let inner = &tok[1..tok.len() - 1];
    let lower = inner.to_ascii_lowercase();
    // `encode_keypress` special-cases `<C-Space>` and `<C-Tab>` with mixed-case
    // canonical spelling (capital S/T) rather than plain lowercasing like every
    // other `<C-x>` combo. `<C-Space>` is also the default completion-trigger
    // keybinding. If this function lowercased those two like everything else,
    // a keymap lhs/rhs written with the literal vim spelling would normalize
    // to `<C-space>`/`<C-tab>` and never match a real keypress's
    // `<C-Space>`/`<C-Tab>` encoding again.
    if let Some(rest) = lower.strip_prefix("c-") {
        return match rest {
            "space" => "<C-Space>".to_string(),
            "tab" => "<C-Tab>".to_string(),
            _ => format!("<C-{rest}>"),
        };
    }
    if let Some(rest) = lower
        .strip_prefix("a-")
        .or_else(|| lower.strip_prefix("m-"))
    {
        return format!("<A-{rest}>");
    }
    match lower.as_str() {
        "esc" | "escape" => "<Escape>".to_string(),
        "cr" | "return" | "enter" => "<Return>".to_string(),
        "tab" => "<Tab>".to_string(),
        "bs" | "backspace" => "<BS>".to_string(),
        "space" => "<Space>".to_string(),
        "leader" => "<leader>".to_string(),
        "plug" => "<Plug>".to_string(),
        _ => tok.to_string(),
    }
}

/// Substitute the literal `<leader>` marker `parse_key_sequence` leaves in
/// place (see [`normalize_key_token`]) with the configured leader key.
/// Shared by `Engine::rebuild_user_keymaps` and the `:map`-family ex-command
/// handlers in `execute.rs`, both of which need it applied to freshly parsed
/// key tokens before they're matched or stored.
pub(crate) fn expand_leader_tokens(toks: Vec<String>, leader: &str) -> Vec<String> {
    toks.into_iter()
        .map(|t| {
            if t == "<leader>" {
                leader.to_string()
            } else {
                t
            }
        })
        .collect()
}

/// Parse a key notation string into individual key specs.
/// `"gcc"` → `["g", "c", "c"]`; `"<C-/>x"` → `["<C-/>", "x"]`.
/// Recognises vim's `<Esc> <CR> <Tab> <C-x> <A-x> <leader> <Plug>` notation
/// (case-insensitively) via [`normalize_key_token`].
pub(crate) fn parse_key_sequence(s: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<' {
            // Find matching '>'
            if let Some(end) = chars[i..].iter().position(|&c| c == '>') {
                let token: String = chars[i..=i + end].iter().collect();
                keys.push(normalize_key_token(&token));
                i += end + 1;
            } else {
                keys.push(chars[i].to_string());
                i += 1;
            }
        } else {
            keys.push(chars[i].to_string());
            i += 1;
        }
    }
    keys
}

/// Parse a keymap definition string, vimcode's persisted `settings.json`
/// `keymaps` entry format: `"{mode}[!] {lhs} {rhs}"`.
/// `{mode}` is one of `n v x o i c s`; a trailing `!` marks the entry
/// `noremap`. `{rhs}` is `Ex` when `:`-prefixed (e.g. `"n gcc :Commentary"`)
/// and `Keys` otherwise (e.g. `"i! jk <Esc>"`).
fn parse_keymap_def(s: &str) -> Option<UserKeymap> {
    let s = s.trim();
    // Split: mode[!] (first token), keys, rhs
    let mut parts = s.splitn(3, ' ');
    let mode_tok = parts.next()?;
    let (mode, noremap) = match mode_tok.strip_suffix('!') {
        Some(base) => (base.to_string(), true),
        None => (mode_tok.to_string(), false),
    };
    if !matches!(mode.as_str(), "n" | "v" | "x" | "o" | "i" | "c" | "s") {
        return None;
    }
    let keys_str = parts.next()?;
    let action_str = parts.next()?.trim();
    if action_str.is_empty() {
        return None;
    }
    let keys = parse_key_sequence(keys_str);
    if keys.is_empty() {
        return None;
    }
    let action = if let Some(cmd) = action_str.strip_prefix(':') {
        if cmd.is_empty() {
            return None;
        }
        UserKeymapAction::Ex(cmd.to_string())
    } else {
        let rhs_keys = parse_key_sequence(action_str);
        if rhs_keys.is_empty() {
            return None;
        }
        UserKeymapAction::Keys(rhs_keys)
    };
    Some(UserKeymap {
        mode,
        noremap,
        keys,
        action,
        buffer: None,
        desc: None,
    })
}

// ─── User abbreviations ───────────────────────────────────────────────────────

/// A parsed user-defined abbreviation from settings.json (`:h abbreviations`).
///
/// An abbreviation is a key-to-keys substitution like [`UserKeymap`], but
/// triggered by typing a non-keyword character (or leaving Insert / running
/// the command line) immediately after the `lhs`, rather than by typing the
/// `lhs` as a command in its own right.
#[derive(Debug, Clone)]
pub struct UserAbbrev {
    /// `"i"` (Insert-mode only, `:iabbrev`), `"c"` (Command-line only,
    /// `:cabbrev`), or `"a"` (both, `:abbreviate`/`:noreabbrev`).
    pub mode: String,
    /// The abbreviation itself, e.g. `"teh"` or `"#i"`.
    pub lhs: String,
    /// The replacement text, e.g. `"the"`. May itself contain spaces.
    pub rhs: String,
}

/// Parse one `settings.abbreviations` entry: `"mode lhs rhs..."` → `UserAbbrev`.
/// Mirrors [`parse_keymap_def`]'s storage convention, but `rhs` may contain
/// spaces (`"i @@ John Doe <jd@example.com>"`), so only the first two tokens
/// are split off; everything after that is `rhs` verbatim.
fn parse_abbrev_def(s: &str) -> Option<UserAbbrev> {
    let s = s.trim();
    let mut parts = s.splitn(3, ' ');
    let mode = parts.next()?.to_string();
    if !matches!(mode.as_str(), "i" | "c" | "a") {
        return None;
    }
    let lhs = parts.next()?.to_string();
    let rhs = parts.next()?.trim().to_string();
    if lhs.is_empty() || rhs.is_empty() {
        return None;
    }
    Some(UserAbbrev { mode, lhs, rhs })
}

/// An abbreviation's `lhs` falls into one of three classes (`:h
/// abbreviations`), which determine what may precede a match for it to count
/// as triggered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbbrevClass {
    /// full-id: every character is a keyword character (`'iskeyword'`):
    /// `"foo"`.
    Full,
    /// end-id: ends in a keyword character, but has a non-keyword one
    /// earlier: `"#i"`.
    End,
    /// non-id: does not end in a keyword character: `"def:"`.
    Symbol,
}

fn classify_abbrev_lhs(lhs: &[char]) -> AbbrevClass {
    match lhs.last() {
        Some(&last) if is_word_char(last) => {
            if lhs.iter().all(|&c| is_word_char(c)) {
                AbbrevClass::Full
            } else {
                AbbrevClass::End
            }
        }
        _ => AbbrevClass::Symbol,
    }
}

/// Does `prefix` (the text immediately before the cursor / trigger, on one
/// line) end with `lhs` in a position `:h abbreviations` counts as a match?
/// `full-id` abbreviations must be a whole word — preceded by a non-keyword
/// character or the start of line — so `"teh"` matches in `"a teh"` but not
/// in `"ateh"`. `end-id` and `non-id` abbreviations need no such boundary
/// check: their own leading character is already non-keyword.
fn abbrev_matches_at_end(prefix: &[char], lhs: &[char], class: AbbrevClass) -> bool {
    if lhs.is_empty() || lhs.len() > prefix.len() {
        return false;
    }
    let start = prefix.len() - lhs.len();
    if prefix[start..] != *lhs {
        return false;
    }
    match class {
        AbbrevClass::Full => start == 0 || !is_word_char(prefix[start - 1]),
        AbbrevClass::End | AbbrevClass::Symbol => true,
    }
}

/// Find the best (longest) abbreviation match ending at `prefix`'s end,
/// among `abbrevs` eligible for `mode` (`"i"` or `"c"`; entries stored as
/// `"a"` match either). Longest-`lhs` wins when several could match, mirroring
/// Vim's own preference for the longest word before the cursor.
fn find_abbrev_match<'a>(
    abbrevs: &'a [UserAbbrev],
    prefix: &[char],
    mode: &str,
) -> Option<(usize, &'a str)> {
    let mut best: Option<(usize, &str)> = None;
    for ab in abbrevs {
        if ab.mode != "a" && ab.mode != mode {
            continue;
        }
        let lhs_chars: Vec<char> = ab.lhs.chars().collect();
        let class = classify_abbrev_lhs(&lhs_chars);
        if abbrev_matches_at_end(prefix, &lhs_chars, class)
            && best.map(|(len, _)| lhs_chars.len() > len).unwrap_or(true)
        {
            best = Some((lhs_chars.len(), ab.rhs.as_str()));
        }
    }
    best
}

// ── Keybinding reference generators ──────────────────────────────────────────

pub(super) fn keybindings_reference_vim() -> String {
    "\
VimCode — Vim Mode Keybinding Reference
========================================
Use / to search.  :Keymaps to add custom overrides.
Commands shown on the right (e.g. :def) can be remapped via :nnoremap <key> :command

── Movement ────────────────────────────────────────────
h j k l             Left / down / up / right
w b e ge            Word forward / back / end / prev-end
W B E gE            WORD forward / back / end / prev-end
0  ^  $  g_         Line start / first non-blank / end / last non-blank
f{c} F{c}           Find char forward / backward
t{c} T{c}           Till char forward / backward
;  ,                Repeat / reverse last f/t/F/T
gg  G               First / last line  ({N}gg = line N)
{  }                Paragraph backward / forward
(  )                Sentence backward / forward
H M L               Screen top / middle / bottom
%                   Matching bracket
+  -                First non-blank of next / prev line
|                   Go to column N
gj gk               Visual (screen) line down / up (wrap mode)
Ctrl+D  Ctrl+U      Half-page down / up
Ctrl+F  Ctrl+B      Page down / up
Ctrl+E  Ctrl+Y      Scroll one line down / up (cursor stays)
Ctrl+O  Ctrl+I      Jump list back / forward
Ctrl+]              Go to definition (LSP)                :def

── Editing ─────────────────────────────────────────────
i I                 Insert before cursor / at first non-blank
a A                 Append after cursor / at end of line
o O                 Open line below / above
s S                 Substitute char / line
x X                 Delete char under / before cursor
dd D                Delete line / to end of line
cc C                Change line / to end of line
yy Y                Yank line(s)
p P                 Paste after / before
gp gP               Paste, leave cursor after pasted text
]p [p               Paste with indent adjusted
r{c}                Replace char under cursor
R                   Replace (overtype) mode
u  Ctrl+R           Undo / redo
U                   Undo all changes on current line
.                   Repeat last change
~                   Toggle case under cursor
J  gJ               Join lines (with / without space)
Ctrl+A  Ctrl+X      Increment / decrement number
&  g&               Repeat last :s on line / all lines

── Operators (+ motion or text object) ─────────────────
d{motion}           Delete
c{motion}           Change
y{motion}           Yank
>{motion}  >>       Indent
<{motion}  <<       Dedent
={motion}  ==       Auto-indent
g~{motion}          Toggle case
gu{motion}          Lowercase
gU{motion}          Uppercase
gq{motion}          Reflow to textwidth
gw{motion}          Reflow, keep cursor
g?{motion}          ROT13 encode
!{motion}{cmd}      Filter through shell command
zf{motion}          Create fold

── Text Objects ────────────────────────────────────────
iw aw               Inner / around word
iW aW               Inner / around WORD
is as               Inner / around sentence
ip ap               Inner / around paragraph
i\" a\"               Inner / around double quotes
i' a'               Inner / around single quotes
i` a`               Inner / around backticks
i( a(  ib ab        Inner / around parentheses
i{ a{  iB aB        Inner / around braces
i[ a[               Inner / around brackets
i< a<               Inner / around angle brackets
it at               Inner / around HTML/XML tag

── g-Commands ──────────────────────────────────────────
gg                  Go to first line
gd                  Go to local declaration
gr                  Find references (LSP)                 :refs
gy                  Go to type definition (LSP)           :LspTypedef
gi                  Insert at last insert position
gI                  Insert at column 1
gf gF               Open file / file:line under cursor
gx                  Open URL in default application
gt gT               Next / previous tab
gv                  Reselect last visual selection
gn gN               Select next / prev search match
g* g#               Search word (partial match)
g; g,               Older / newer change position
g.                  Go to last change
ga                  Print ASCII value of char
g8                  Print UTF-8 hex bytes
go                  Go to byte offset N
gcc                 Toggle line comment
gD                  Peek git change (diff popup)      :DiffPeek

── z-Commands ──────────────────────────────────────────
zz zt zb            Scroll cursor to center / top / bottom
z<CR> z. z-         Scroll + move to first non-blank
zh zl               Scroll horizontally left / right
zH zL               Scroll half-screen horizontally
zs ze               Scroll cursor to left / right edge
za zo zc            Toggle / open / close fold
zA zO zC            Toggle / open / close fold recursively
zR zM               Open all / close all folds
zd zD               Delete fold / recursively
zf{motion} zF       Create fold / for N lines
zv                  Open folds to show cursor
zx                  Recompute folds
zj zk               Next / previous fold

── Search & Marks ──────────────────────────────────────
/ ?                 Search forward / backward
n N                 Next / previous match
* #                 Search word under cursor (bounded)
m{a-z}              Set local mark
'{a-z}  `{a-z}     Jump to mark line / position
m{A-Z}              Set global mark
'' ``               Previous position (line / exact)
'. `.               Last edit (line / exact)

── Macros & Registers ──────────────────────────────────
q{a-z}              Record macro    q  Stop recording
@{a-z}              Play macro      @@  Repeat last
@:                  Repeat last ex command
\"{reg}              Use register for next yank/delete/paste

── Window Commands (Ctrl+W prefix) ─────────────────────
Ctrl+W h/j/k/l     Focus left / down / up / right        :wincmd h/j/k/l
Ctrl+W w  W         Cycle next / previous window          :wincmd w
Ctrl+W c  q         Close window                          :close
Ctrl+W o            Close all other windows               :only
Ctrl+W s  v         Horizontal / vertical split           :split  :vsplit
Ctrl+W e  E         Split editor group right / down       :wincmd e/E
Ctrl+W n            New window                            :new
Ctrl+W + - < > =    Resize splits                         :wincmd +/-/</>
Ctrl+W _ |          Maximize height / width               :wincmd _/|
Ctrl+W H/J/K/L     Move to far left/bottom/top/right     :wincmd H/J/K/L
Ctrl+W T            Move window to new editor group       :wincmd T
Ctrl+W x            Exchange with next window             :wincmd x
Ctrl+W r R          Rotate windows forward / backward     :wincmd r/R
Ctrl+W p            Previous window                       :wincmd p
Ctrl+W t b          Top / bottom window                   :wincmd t/b
Ctrl+W f            Split + open file under cursor        :wincmd f
Ctrl+W d            Split + go to definition (LSP)        :wincmd d

── Bracket Navigation ──────────────────────────────────
]c [c               Next / prev git hunk                  :nexthunk / :prevhunk
]d [d               Next / prev LSP diagnostic            :nextdiag / :prevdiag
[[ ]]               Section backward / forward
[] ][               Section end backward / forward
[m ]m               Method start backward / forward
[M ]M               Method end backward / forward
[{ ]}               Unmatched { / }
[( ])               Unmatched ( / )
[* ]*               Comment block start / end
[z ]z               Fold start / end

── Visual Mode ─────────────────────────────────────────
v V Ctrl+V          Char / line / block visual mode
Escape              Exit visual mode
o O                 Swap cursor to other end / corner
d x                 Delete selection
c s                 Change selection
y                   Yank selection
p P                 Paste over selection
> <                 Indent / dedent
= ~                 Auto-indent / toggle case
u U                 Lowercase / uppercase
r{c}                Replace all chars with {c}
I A                 Block insert / append (block mode)
J gJ                Join lines (with / without space)
gq gw               Reflow to textwidth
gc                  Toggle comment
g Ctrl+A/X          Sequential increment / decrement
:                   Command mode with '<,'> range

── Insert Mode ─────────────────────────────────────────
Escape              Return to normal mode
Ctrl+W              Delete word before cursor
Ctrl+U              Delete to start of line
Ctrl+T  Ctrl+D      Indent / dedent current line
Ctrl+R {reg}        Insert register contents
Ctrl+N  Ctrl+P      Next / prev completion
Ctrl+O              Execute one normal-mode command
Ctrl+E  Ctrl+Y      Insert char from line below / above
Ctrl+A              Insert previously-inserted text
Ctrl+V {char}       Insert next char literally
Ctrl+Space          Trigger completion popup

── Leader Key (default: Space) ─────────────────────────
<leader>rn          LSP rename symbol                     :Rename
<leader>gf          LSP format buffer                     :Lformat
<leader>gi          LSP go to implementation              :LspImpl

── Panel / Global Shortcuts ────────────────────────────
Ctrl+P              Fuzzy file finder                     :fuzzy
Ctrl+G              File info (name, line, col, %)
Ctrl+B              Toggle sidebar                        :sidebar
Ctrl+T              Toggle terminal panel                 :terminal
Ctrl+\\              Split editor right
Ctrl+1..9           Focus editor group by position
Alt+E               Focus file explorer
Alt+F               Focus search panel
Alt+D               Add cursor at next match
Ctrl+Shift+L        Select all occurrences
Ctrl+Shift+P        Command palette                       :palette
F1                  Command palette                       :palette
K                   LSP hover info                        :hover
F5/F6/F9/F10/F11   Debug: start/pause/BP/step-over/step-into
                                                          :debug/:pause/:brkpt/:stepover/:stepin
Shift+F5/F11        Debug: stop / step-out                :stop/:stepout
Alt+M               Toggle Vim ↔ VSCode mode
Ctrl+Tab            MRU tab switcher

── Source Control Panel ────────────────────────────
s                   Stage / unstage file (on header: bulk)
d                   Discard changes on file
D                   Discard all unstaged (on CHANGES header)
c                   Open commit input       Enter  Commit
p P f               Push / pull / fetch
r                   Refresh
Tab                 Expand / collapse section
q  Escape           Unfocus panel

── Diff Peek Popup (gD) ───────────────────────────
gD                  Open diff peek on hunk            :DiffPeek
s                   Stage hunk
r                   Revert hunk
q  Escape           Close popup

── Common Ex Commands ──────────────────────────────────
:w :wa :wq :x       Save / all / save+quit
:q :q! :qa :qa!     Quit / force / all / force-all
:e <file>  :e!      Open file / reload
:sp :vs              Horizontal / vertical split
:tabnew :tabclose   New / close tab
:s/pat/rep/[gi]     Substitute on line
:%s/pat/rep/[gi]    Substitute all lines
:g/pat/cmd          Global command
:set <opt>          Query/change setting
:noh                Clear search highlight
:Gdiff :Gblame      Git diff / blame
:Keymaps            Edit custom keymaps
:Keybindings        This reference
:colorscheme <name> Change theme
:ExtInstall <name>  Install extension
:LspInfo            LSP status
:help               Help topics
"
    .to_string()
}

pub(super) fn keybindings_reference_vscode() -> String {
    "\
VimCode — VSCode Mode Keybinding Reference
===========================================
Use Ctrl+F or / to search.
Remap keys: F1 → \"Open Keyboard Shortcuts\", or :nnoremap <key> :command

── Editing ─────────────────────────────────────────────
Ctrl+Z              Undo
Ctrl+Y              Redo
Ctrl+A              Select all
Ctrl+C              Copy selection
Ctrl+X              Cut selection (or cut line if empty)
Ctrl+V              Paste
Ctrl+/              Toggle line comment
Ctrl+Shift+K        Delete current line
Ctrl+Enter          Insert blank line below
Ctrl+Shift+Enter    Insert blank line above
Ctrl+L              Select current line
Ctrl+BackSpace      Delete word backward
Ctrl+Delete         Delete word forward
Tab                 Insert tab / indent
Shift+Tab           Outdent

── Navigation ──────────────────────────────────────────
Arrow keys          Move cursor
Home / End          Smart line start / line end
Ctrl+Right/Left     Move word forward / backward
Ctrl+Home/End       Document start / end
Page Up / Down      Page up / down
Ctrl+G              Go to line (prompt)
Ctrl+P              Fuzzy file finder                     :fuzzy
Ctrl+Shift+P        Command palette                       :palette
Alt+Left / Right    Navigate back / forward
Ctrl+Shift+Alt+L/R  Resize sidebar
Ctrl+Shift+\\       Jump to matching bracket

── Selection ───────────────────────────────────────────
Shift+Arrow         Extend selection by char / line
Shift+Home/End      Extend to line start / end
Ctrl+Shift+Right    Extend selection word right
Ctrl+Shift+Left     Extend selection word left
Ctrl+Shift+Home     Extend to document start
Ctrl+Shift+End      Extend to document end
Ctrl+D              Select word; repeat = add next occurrence
Ctrl+Shift+L        Select all occurrences (multi-cursor)

── Multi-Cursor ────────────────────────────────────────
Ctrl+Alt+Up/Down    Add cursor above / below
Ctrl+D              Progressive: word → next occurrence
Ctrl+Shift+L        All occurrences at once
Escape              Collapse to single cursor

── Line Operations ─────────────────────────────────────
Alt+Up / Down       Move line(s) up / down
Alt+Shift+Up/Down   Duplicate line(s) up / down
Alt+Z               Toggle word wrap

── Indentation ─────────────────────────────────────────
Ctrl+]              Indent
Ctrl+[              Outdent
Ctrl+Shift+[        Fold region
Ctrl+Shift+]        Unfold region

── Ctrl+K Chord (press Ctrl+K, then second key) ───────
Ctrl+K, Ctrl+C      Add line comment
Ctrl+K, Ctrl+U      Remove line comment
Ctrl+K, Ctrl+W      Close all editors in group
Ctrl+K, Ctrl+F      Format document

── Panel & View ────────────────────────────────────────
F1                  Command palette                       :palette
F10                 Toggle menu bar
Ctrl+B              Toggle sidebar                        :sidebar
Ctrl+J / Ctrl+`     Toggle terminal panel                 :terminal
Ctrl+,              Open settings
Ctrl+\\              Split editor right
Ctrl+1..9           Focus editor group by position
Alt+E               Focus file explorer
Alt+F               Focus search panel
Ctrl+Tab            MRU tab switcher
Ctrl+Q              Quit

── Debug Keys ──────────────────────────────────────────
F5                  Start / continue debugging            :debug
Shift+F5            Stop debugging                        :stop
F6                  Pause debugger                        :pause
F9                  Toggle breakpoint                     :brkpt
F10                 Step over                             :stepover
F11                 Step into                             :stepin
Shift+F11           Step out                              :stepout
F2                  Rename symbol (LSP)                   :Rename
F12                 Go to definition (LSP)                :def
Shift+F12           Find references (LSP)                 :refs
Ctrl+F12            Go to implementation (LSP)            :LspImpl
Shift+Alt+F         Format document (LSP)                 :Lformat

── Panel Shortcuts (configurable in settings) ──────────
Ctrl+P              Fuzzy file finder                     :fuzzy
Ctrl+G              Go to line / file info
Ctrl+B              Toggle sidebar                        :sidebar
Ctrl+T              Toggle terminal                       :terminal
Alt+E               Focus explorer
Alt+F               Focus search
Alt+D               Add cursor at next match
Ctrl+Shift+L        Select all occurrences
Alt+M               Toggle Vim ↔ VSCode mode

── Source Control Panel ────────────────────────────
s                   Stage / unstage file (on header: bulk)
d                   Discard changes on file
D                   Discard all unstaged (on CHANGES header)
c                   Open commit input       Enter  Commit
p P f               Push / pull / fetch
r                   Refresh
Tab                 Expand / collapse section
q  Escape           Unfocus panel

── Diff Peek Popup (gD) ───────────────────────────
gD                  Open diff peek on hunk            :DiffPeek
s                   Stage hunk
r                   Revert hunk
q  Escape           Close popup

── Common Commands (: prefix) ──────────────────────────
:w :wa :wq           Save / all / save+quit
:q :q!               Quit / force quit
:e <file>            Open file
:sp :vs              Horizontal / vertical split
:tabnew :tabclose    New / close tab
:s/pat/rep/[gi]      Substitute on line
:%s/pat/rep/[gi]     Substitute all lines
:set <opt>           Query/change setting
:Gdiff :Gblame       Git diff / blame
:Keymaps             Edit custom keymaps
:Keybindings         This reference
:colorscheme <name>  Change theme
:ExtInstall <name>   Install extension
:LspInfo             LSP status
:help                Help topics
"
    .to_string()
}

/// Encode a keypress into the canonical string used for keymap matching.
/// Must produce the same format as `parse_key_sequence` output.
fn encode_keypress(key_name: &str, unicode: Option<char>, ctrl: bool) -> String {
    if ctrl {
        // Ctrl combinations: <C-x>
        let base = if let Some(ch) = unicode {
            ch.to_lowercase().to_string()
        } else {
            // Special keys with Ctrl: <C-Space>, <C-Tab>, etc.
            match key_name {
                "space" | "Space" => "Space".to_string(),
                "Tab" => "Tab".to_string(),
                _ => key_name.to_lowercase(),
            }
        };
        format!("<C-{base}>")
    } else if let Some(ch) = unicode {
        ch.to_string()
    } else {
        // Special keys: <Escape>, <Return>, <Space>, etc.
        match key_name {
            "Escape" => "<Escape>".to_string(),
            "Return" => "<Return>".to_string(),
            "BackSpace" => "<BS>".to_string(),
            "space" | "Space" => "<Space>".to_string(),
            "Tab" => "<Tab>".to_string(),
            other => format!("<{other}>"),
        }
    }
}

/// Decode an encoded keypress string back into (key_name, unicode, ctrl).
fn decode_keypress(encoded: &str) -> (String, Option<char>, bool) {
    if encoded.starts_with("<C-") && encoded.ends_with('>') {
        let inner = &encoded[3..encoded.len() - 1];
        match inner {
            "Space" => ("space".to_string(), Some(' '), true),
            "Tab" => ("Tab".to_string(), None, true),
            s => {
                let ch = s.chars().next();
                let key = ch.map(|c| c.to_string()).unwrap_or_default();
                (key.clone(), ch, true)
            }
        }
    } else if encoded.starts_with('<') && encoded.ends_with('>') {
        let inner = &encoded[1..encoded.len() - 1];
        match inner {
            "Escape" => ("Escape".to_string(), None, false),
            "Return" => ("Return".to_string(), None, false),
            "BS" => ("BackSpace".to_string(), None, false),
            "Space" => ("space".to_string(), Some(' '), false),
            "Tab" => ("Tab".to_string(), None, false),
            other => (other.to_string(), None, false),
        }
    } else {
        let ch = encoded.chars().next();
        let key = ch.map(|c| c.to_string()).unwrap_or_default();
        (key, ch, false)
    }
}

/// State for the inline diff peek popup (preview a git diff hunk).
pub struct DiffPeekState {
    /// Index into the buffer's `diff_hunks` array.
    pub hunk_index: usize,
    /// Buffer line the popup is anchored to (0-indexed).
    pub anchor_line: usize,
    /// Raw hunk lines (with +/-/space prefix) for display.
    pub hunk_lines: Vec<String>,
    /// The file_header from the hunk (needed for stage/revert).
    pub file_header: String,
    /// The Hunk itself (needed for stage/revert).
    pub hunk: git::Hunk,
}

/// One entry in the jump list (`Ctrl-O` / `Ctrl-I`).
///
/// Besides the cursor position, an entry carries the *pane identity* it was
/// recorded in — group, tab and window — so `apply_jump_list_entry` can
/// restore by switching back to that pane when it still exists, rather than
/// re-opening the file into whichever pane happens to be active now.
/// `file` is kept for display (`:jumps`) and as the path used by the
/// recovery-path fallback when the pane is gone.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct JumpEntry {
    pub file: Option<PathBuf>,
    pub line: usize,
    pub col: usize,
    pub group_id: GroupId,
    pub tab_id: TabId,
    pub window_id: WindowId,
}

/// Sentinel `curswant` value meaning "always the end of the line", set by
/// `$` so vertical motions keep tracking the last column through lines of
/// varying length instead of the (shorter) column `$` happened to land on.
pub(crate) const CURSWANT_EOL: usize = usize::MAX;

/// Scheduling state for one live `vimcode.loop.timer`/`vimcode.schedule`/
/// `vimcode.defer` registration. The Lua callback itself lives in
/// `PluginManager::timer_callbacks`, keyed by the same id — see that map's
/// doc for why the split.
struct PluginTimerEntry {
    /// Weak so a plugin-manager replacement (the unload mechanism —
    /// `Engine::set_plugin_manager` installs a fresh `Rc`, dropping the old
    /// one once every strong reference is gone) makes this entry's owner
    /// unreachable without `Engine` having to know which timers belonged to
    /// which manager. `Self::manager.upgrade()` failing is exactly "the
    /// owning plugin was unloaded" — see `Engine::poll_plugin_timers`.
    manager: std::rc::Weak<plugin::PluginManager>,
    interval: std::time::Duration,
    repeat: bool,
    next_due: std::time::Instant,
    /// Tie-breaker for timers due at the same instant (`plugin_timer_seq`'s
    /// doc).
    seq: u64,
}

/// An in-progress header-divider drag on a `ViewBody::Table`-kind plugin
/// view. Armed by `route_plugin_view_table_click` on a `HeaderDivider` hit,
/// consulted by `continue_plugin_view_table_resize_drag` on every later
/// `MouseMoved`, and cleared on `MouseUp`.
///
/// Carries `host` even though the resulting width override itself is
/// host-independent (`plugin_view_table_col_overrides` is keyed by view
/// name only): the sidebar and a Tab can host the same view at once, and
/// `host` is how `continue_plugin_view_table_resize_drag` and the Tab-side
/// router (`try_route_tab_plugin_table_drag` in `src/app/mouse_tabs.rs`)
/// each confirm a `MouseMoved`/`MouseUp` belongs to *their* host's drag
/// before acting on it, rather than both reacting to the same armed drag.
pub(crate) struct PluginTableColumnDrag {
    pub view: String,
    pub host: PluginViewHost,
    /// The column to the left of the dragged divider, as returned by
    /// `quadraui::DataTableHit::HeaderDivider`.
    pub col: usize,
    /// The view's painted rect the drag is armed against, which puts the
    /// pointer into the table's own coordinate space on every later move.
    pub rect: quadraui::Rect,
    /// The resolved table layout the gesture starts from.
    ///
    /// `quadraui::DataTableLayout::drag_divider` is a pure function of the
    /// pointer position *relative to the layout it is called on*, and that is
    /// what makes a drag reversible: the dragged column's width plus the
    /// slack-absorbing last column's are the pre-gesture pair on every move,
    /// so dragging back to the starting pointer position restores the
    /// starting widths exactly.
    pub layout: quadraui::DataTableLayout,
    /// The snapshot of `Engine::plugin_view_table_col_overrides` for `view`
    /// the gesture starts from — the `overrides` argument `drag_divider`
    /// expects alongside `layout`.
    pub overrides: Vec<Option<f32>>,
}

pub struct Engine {
    // --- Multi-buffer/window state ---
    pub buffer_manager: BufferManager,
    pub windows: HashMap<WindowId, Window>,
    /// Editor groups stored by ID (recursive split layout).
    pub editor_groups: HashMap<GroupId, EditorGroup>,
    /// ID of the currently focused editor group.
    pub active_group: GroupId,
    /// Previously focused editor group (for `CTRL-W p`).
    pub prev_active_group: Option<GroupId>,
    /// Recursive binary tree of group splits.
    pub group_layout: GroupLayout,
    /// Counter for generating unique GroupIds.
    next_group_id: usize,
    next_window_id: usize,
    next_tab_id: usize,
    // --- Preview mode ---
    /// Shared preview-tab policy tier — the single source of
    /// truth for which buffer, if any, is the preview and for applying the
    /// six promotion triggers. See `sync_preview_buffer_id` and
    /// `preview_tab_promote` in `engine/buffers.rs`.
    preview_tab: Workspace,
    /// Cached mirror of `preview_tab`'s current preview document, refreshed
    /// by `sync_preview_buffer_id` after every `preview_tab` mutation.
    pub preview_buffer_id: Option<BufferId>,

    // --- Global state (not per-window) ---
    pub mode: Mode,
    /// Accumulates typed characters in Command/Search mode.
    pub command_buffer: String,
    /// Cursor position within `command_buffer` (char index, 0 = before first char).
    pub command_cursor: usize,
    /// Wildmenu (command-line Tab completion) state.
    pub wildmenu_items: Vec<String>,
    /// Currently selected wildmenu item index, or `None` for common-prefix state.
    pub wildmenu_selected: Option<usize>,
    /// Original command buffer before wildmenu was opened (for cycling back).
    pub wildmenu_original: String,
    /// How many `<Tab>` presses into the current wildmenu completion round
    /// we are — indexes into `'wildmode'`'s comma-separated stages. Reset by
    /// `wildmenu_clear`. Only consulted for `'wildmode'` configurations other
    /// than the bare default `"full"`.
    pub wildmenu_press: usize,
    /// Status message shown in the command line area (e.g. "written", errors).
    pub message: String,
    /// Current search query (from last `/` or `?` search).
    pub search_query: String,
    /// Char-offset pairs (start, end) for all search matches in active buffer.
    pub search_matches: Vec<(usize, usize)>,
    /// Index into `search_matches` for the current match.
    pub search_index: Option<usize>,
    /// Direction of the last search operation.
    pub search_direction: SearchDirection,
    /// Search offset from the last `/pat/{offset}` (`:h search-offset`), e.g.
    /// `"e"`, `"e+1"`, `"b+2"`, `"+1"`. Empty when the search had no offset.
    /// Re-applied by `n` / `N`, which is why it lives in engine state.
    pub search_offset: String,
    /// Whether `'smartcase'` may apply to the current pattern. False for `*`,
    /// `#` and `gd`, which per `:h 'smartcase'` never consult the option.
    pub(crate) search_smartcase_applies: bool,
    /// Count typed before `/` or `?` (`3/foo` = "jump to the 3rd match").
    /// Held across the command line because the count is consumed on entry but
    /// only usable once the pattern is submitted.
    pub(crate) search_pending_count: usize,
    /// Cursor position when search mode was entered (for incremental search)
    search_start_cursor: Option<Cursor>,
    /// Set when `/`/`?` is pressed from Visual/VisualLine/VisualBlock mode
    /// (`v/pat<CR>d`, `V/pat<CR>`) — remembers which visual sub-mode to
    /// return to (with the selection anchor intact) once the search resolves,
    /// instead of always dropping back to Normal mode.
    visual_search_return: Option<Mode>,

    // --- Find/Replace state ---
    /// Replacement text for current operation
    #[allow(dead_code)] // Reserved for future UI state tracking
    pub replace_text: String,
    /// Replace flags: 'g' (global), 'c' (confirm), 'i' (case-insensitive)
    #[allow(dead_code)] // Reserved for future UI state tracking
    pub replace_flags: String,

    /// Pending key for multi-key sequences (e.g. 'g' for gg, 'd' for dd).
    pub pending_key: Option<char>,
    /// Parsed user keymaps from settings (rebuilt on settings change).
    pub user_keymaps: Vec<UserKeymap>,
    /// Parsed user abbreviations from settings (rebuilt on settings change).
    pub user_abbrevs: Vec<UserAbbrev>,
    /// Accumulated keypress buffer for multi-key user keymap matching.
    pub keymap_buf: Vec<String>,
    /// Guard: true while replaying buffered keys through handle_key.
    pub keymap_replaying: bool,
    /// When `keymap_buf` is a non-empty, still-ambiguous prefix of some
    /// mapping's lhs, the instant `'timeoutlen'` ms after the *last*
    /// keystroke — refreshed on every keypress that extends the buffer.
    /// Consulted by `tick_keymap_timeout` (`:h 'timeoutlen'`). `None` when
    /// the buffer is empty, or when `'timeoutlen'` is `0` (wait indefinitely
    /// for a resolving keystroke, never auto-flush on idle).
    pub keymap_buf_deadline: Option<std::time::Instant>,
    /// Set by `focus_window_direction` when navigation overflows the window list.
    /// `Some(false)` = tried to go left past first window, `Some(true)` = right past last.
    /// Consumed by the UI backend to move focus to sidebar/toolbar.
    pub window_nav_overflow: Option<bool>,

    /// True when the activity bar (toolbar) has keyboard focus.
    /// Shared between TUI and GTK backends; both read from this field
    /// for key routing and rendering.
    pub activity_bar_focused: bool,
    /// Keyboard-cursor index within the activity bar while focused.
    /// 0=menu, 1=Explorer, 2=Search, 3=Debug, 4=Git, 5=Extensions,
    /// 6=AI, 7=Settings, 8+=extension panels (sorted by name).
    pub activity_bar_selected: u16,
    /// Ctrl-W sidebar chord latch: true for exactly one keypress
    /// after Ctrl-W is pressed while a sidebar panel holds focus, armed and
    /// consumed by [`crate::render::route_sidebar_chord_key`]. Promoted out
    /// of TUI-only `TuiSidebar::pending_ctrl_w` so GTK, which keeps no
    /// per-keypress chord latch of its own, gets the same Ctrl-W h/l
    /// sidebar-to-toolbar/editor navigation as TUI by reading this field.
    pub sidebar_ctrl_w_pending: bool,

    // --- Registers (yank/delete storage) ---
    /// Named registers: 'a'-'z' plus '"' (unnamed default). Value is
    /// `(content, register type)` — see [`RegType`].
    pub registers: HashMap<char, (String, RegType)>,
    /// Currently selected register for next yank/delete/paste (set by "x prefix).
    pub selected_register: Option<char>,
    /// Accumulating the expression typed after `"=` (Normal mode) or
    /// `<C-r>=` (Insert mode), up to the terminating `<CR>` — `:h quote_=`.
    /// `true` marks the Insert-mode variant, which inserts the evaluated
    /// result at the cursor instead of only filling the `=` register.
    pub(crate) expr_register_pending: Option<(bool, String)>,
    /// One-shot flag: the pending charwise-delete/change is via `%`, `/`,
    /// `?`, `n` or `N`, so it must land in `"1` (shifting `"1`-`"9`) even
    /// though the deleted text is often less than one line (`:h
    /// quotedash`). Set just before dispatching into the motion, consumed
    /// (and reset) by `apply_charwise_operator`/`apply_operator_exclusive_range`
    /// — mirrors the existing one-shot `force_motion_mode` flag.
    pub(crate) force_numbered_register: bool,

    // --- Marks ---
    /// Marks per buffer: BufferId -> (mark_char -> Cursor position)
    /// Supports 'a'-'z' for file-local marks
    pub marks: HashMap<BufferId, HashMap<char, Cursor>>,
    /// Set around a `join_lines` splice so `insert_with_undo`/`delete_with_undo`
    /// skip their generic whole-line mark shift — `join_lines` does its own
    /// precise offset-based mark adjustment instead, because a join needs the
    /// absorbed line's marks to gain a *column* offset, not just a line shift.
    pub(crate) suppress_mark_line_adjust: bool,

    // --- Visual mode state ---
    /// Visual mode anchor point (where visual selection started).
    pub visual_anchor: Option<Cursor>,
    /// End-bound convention for the *current* selection, fixed at the moment
    /// `visual_anchor` is set to a brand-new value (not when an existing
    /// selection is merely extended).
    ///
    /// `false` (inclusive, Vim's own convention): the cursor sits *on* the
    /// last selected character. This is every plain Vim `v`/`V`/Ctrl-V entry,
    /// and — even in VSCode mode — mouse selection (click-drag, word-wise
    /// drag, double-click) and word-select commands (Ctrl+D, Ctrl+Shift+L),
    /// which all explicitly land the cursor on the last char of the word/
    /// selection (see `vscode_ctrl_d`'s `we - 1`).
    ///
    /// `true` (exclusive, VSCode's keyboard-extension convention): the cursor
    /// sits one *past* the last selected character, because the selection was
    /// built by driving the normal insert-mode cursor (`vscode_do_move`) via
    /// Shift+arrow/Home/End/Ctrl+A/Ctrl+L — the same movement an unmodified
    /// arrow key would do, just with the anchor left behind.
    ///
    /// `is_vscode_mode()` is NOT a valid proxy for this — VSCode mode
    /// has both conventions depending on how the selection was made, so this
    /// must be tracked per-selection. Consumers: `get_visual_selection_text`,
    /// `vscode_delete_selection`, `open_find_replace`'s `sel_range`.
    pub visual_end_exclusive: bool,
    /// Set when `$` is used in visual mode — the selection extends through the
    /// end of the line (including newline), matching Vim's curswant=MAXCOL.
    /// Cleared when any other motion is used or visual mode exits.
    pub visual_dollar: bool,
    /// When Command mode is entered from Visual mode, stores the original
    /// visual mode variant so the selection remains visible and `'<,'>` range
    /// resolves correctly.  Cleared on command execution or Escape.
    pub command_from_visual: Option<Mode>,

    // --- Cursor column memory (curswant) ---
    /// Vim's `curswant`: the column that Normal-mode vertical motions
    /// (`j`/`k`, and the scroll commands below) try to return to after being
    /// clamped onto a shorter intervening line. `None` means "not tracked
    /// yet — derive it from the actual cursor column the first time a
    /// vertical motion needs it". `Some(CURSWANT_EOL)` means "always the end
    /// of the line", set by `$` (mirrors `visual_dollar` above, but for
    /// Normal mode).
    ///
    /// `gj`/`gk` do NOT participate: they dispatch to
    /// `move_visual_down`/`move_visual_up` (`src/core/engine/search.rs`),
    /// which compute their target column from the raw viewport column and
    /// never read or write this field.
    ///
    /// Reset to `None` at the top of `handle_key` for any key that is not
    /// itself a curswant-preserving vertical motion or a key that merely
    /// builds toward one (count digits) — see `update_curswant_for_key` for
    /// the single choke point that decides.
    pub(crate) curswant: Option<usize>,

    /// The column a Visual-Block selection's moving edge *wants*, latched at
    /// the start of every keystroke while Visual-Block is active.
    ///
    /// `<C-v>jj` down onto a shorter line clamps `cursor.col`, but Vim keeps
    /// the block anchored on the wanted column — `<C-v>jjy` on
    /// `abc / abc / x` with the cursor in column 2 yanks `b`, `b`, `` and not
    /// `ab`, `ab`, `x`. `curswant` itself already holds that value, but
    /// `handle_key` clears it on the operator keystroke *before* the operator
    /// runs, so it is copied here first.
    pub(crate) visual_block_want: Option<usize>,

    /// Replace-mode undo trail: one entry per character typed since `R` was
    /// pressed — `Some(original)` when it overwrote an existing character,
    /// `None` when it was appended past the end of the line.
    ///
    /// `<BS>` in Replace mode does not delete: it walks back through this
    /// trail putting the original characters back (`:h Replace-mode`).
    pub(crate) replace_overwritten: Vec<Option<char>>,
    /// Count given to `R` — on Escape the typed text is re-applied that many
    /// times, still overwriting (`2Rxy` on `abcdef` → `xyxyef`).
    pub(crate) replace_repeat_count: usize,

    /// Vim's `'scroll'` option: the line count `<C-d>`/`<C-u>` use. `None`
    /// means "not set yet — use half the window height". Set (replaced, not
    /// multiplied) whenever `<C-d>`/`<C-u>` is given an explicit count, and
    /// reused by later counts until then.
    pub(crate) scroll_value: Option<usize>,

    // --- Count state ---
    /// Accumulated count for commands (e.g., 5j, 3dd). None means no count entered yet.
    pub count: Option<usize>,
    /// Count prefix before operator (e.g., `2` in `2d3w`). Saved when operator is set,
    /// then multiplied with motion count in `take_count()`.
    pub operator_count: Option<usize>,

    // --- Character find state ---
    /// Last character find motion: (motion_type, target_char)
    /// motion_type: 'f', 'F', 't', 'T'
    pub last_find: Option<(char, char)>,

    // --- Operator state ---
    /// Pending operator waiting for a motion (e.g., 'd' for dw, 'c' for cw).
    pub pending_operator: Option<char>,
    /// Pending find operator: (operator, find_type) where find_type is f/t/F/T.
    /// Used for dfx/dtx/dFx/dTx — deferred because we need one more keystroke.
    pub pending_find_operator: Option<(char, char)>,

    // --- Text object state ---
    /// Pending text object modifier: 'i' (inner) or 'a' (around)
    pub pending_text_object: Option<char>,

    // --- Repeat state ---
    /// Encoded keystrokes (Vim key-notation, same alphabet as macro recording)
    /// for the in-progress candidate dot-repeat command. Bracketed by
    /// transitions in/out of a "neutral" state (Normal mode, no pending
    /// operator/motion/register-prefix) — see `is_dot_repeat_neutral`.
    dot_scratch: Vec<char>,
    /// Whether an undo-tracked edit has happened since `dot_scratch` was last
    /// empty — decides whether the in-progress candidate gets finalized (as
    /// the new `.` target) or discarded when we return to neutral.
    dot_scratch_any_change: bool,
    /// Set while an `@`-triggered execution (`@x`, `@@`, `@:`) is being keyed
    /// in, so those keystrokes are dropped from the dot-repeat candidate
    /// instead of becoming the `.` target themselves. Cleared on the return to
    /// neutral that ends the `@…` command.
    dot_skip_command: bool,
    /// The last dot-repeatable command's keystrokes, with any leading count
    /// digits stripped out into `last_dot_count`. `.` replays this verbatim
    /// (optionally prefixed by a new count) through the same key dispatcher
    /// that produced it, rather than replaying stored text.
    last_dot_keys: Option<String>,
    /// The leading count recorded with `last_dot_keys` (None = no explicit
    /// count was given). A count typed before `.` overrides this.
    last_dot_count: Option<usize>,
    /// Text accumulated during insert mode for repeat
    insert_text_buffer: String,
    /// When true, Replace mode uses virtual column awareness (gR).
    /// Tabs are expanded to spaces before overwriting.
    virtual_replace: bool,

    // --- Settings ---
    /// Editor settings (line numbers, etc.)
    pub settings: Settings,
    /// mtime of settings.json at last check — poll-based reload detection.
    settings_mtime: Option<std::time::SystemTime>,
    /// save_revision at last check — distinguishes self-saves from external edits.
    settings_save_revision: u64,

    // --- Session state (history, window geometry, etc.) ---
    /// Session state persisted across restarts
    pub session: SessionState,
    /// Command/search history — saved to a separate history.json file
    pub history: HistoryState,

    /// Current position in command history (None = typing new command)
    pub command_history_index: Option<usize>,

    /// Temporary buffer for current typing when cycling history
    pub command_typing_buffer: String,

    /// Whether Ctrl-R reverse history search is active
    pub history_search_active: bool,

    /// The search string typed during Ctrl-R history search
    pub history_search_query: String,

    /// The index into command history where the current match was found
    pub history_search_index: Option<usize>,

    /// Current position in search history
    pub search_history_index: Option<usize>,

    /// Temporary buffer for search typing
    pub search_typing_buffer: String,

    // --- Macro recording state ---
    /// Which register is recording (None if not recording).
    pub macro_recording: Option<char>,
    /// Accumulated keystrokes during recording.
    pub recording_buffer: Vec<char>,
    /// `qA` (uppercase register) was used to start the current recording, so
    /// `stop_macro_recording` must append to the existing lowercase register
    /// content instead of overwriting it (`:h q`).
    pub(crate) macro_recording_append: bool,

    // --- Macro playback state ---
    /// Keys to inject for playback.
    pub macro_playback_queue: VecDeque<char>,
    /// Last macro played (for @@).
    pub last_macro_register: Option<char>,
    /// Prevent infinite recursion.
    pub macro_recursion_depth: usize,
    /// Set by a Normal-mode command that failed to complete (target char not
    /// found for `f`/`F`/`t`/`T`, `j`/`k` already at a buffer edge, …) and
    /// checked once per keystroke by `advance_macro_playback`: a failure
    /// during macro playback aborts the rest of the currently-playing macro
    /// *and* any outstanding repeat count (`:h :normal`, `10@a` stopping
    /// partway through) — real Vim's rule, and also what makes a
    /// self-referential recursive macro terminate at EOF instead of spinning
    /// forever. Reset to `false` at the top of every `handle_key`.
    pub(crate) command_failed: bool,

    // --- Git integration ---
    /// Current git branch name (None if not in a git repo or git not available).
    pub git_branch: Option<String>,
    /// When we last polled for an external branch change (for tick_git_branch rate limit).
    pub last_git_branch_check: Option<std::time::Instant>,

    // --- Scroll binding ---
    /// Pairs of windows whose scroll_top should stay in sync (e.g. :Gblame).
    /// Each pair is (primary_window_id, secondary_window_id).
    pub scroll_bind_pairs: Vec<(WindowId, WindowId)>,

    // --- Completion state ---
    /// Current completion candidates (populated on first Ctrl-N/P or
    /// auto-trigger). `CompletionCandidate` carries display/insert
    /// text plus optional kind/detail/documentation metadata — buffer-word
    /// and LSP candidates only ever populate `label`/`insert_text`
    /// (`CompletionCandidate::plain`); a `vimcode.completion.register`
    /// plugin source can also set the rest.
    pub completion_candidates: Vec<crate::core::completion::CompletionCandidate>,
    /// Index of the currently selected candidate, or None when inactive.
    pub completion_idx: Option<usize>,
    /// Buffer column where the prefix that triggered completion starts.
    pub completion_start_col: usize,
    /// True when the popup was triggered automatically (typing/Ctrl-Space):
    /// Tab accepts the highlighted item. False for Ctrl-N/P (inserts immediately as before).
    pub completion_display_only: bool,
    /// Prefix the current `completion_candidates` were last filtered against.
    /// Used to detect when typing extends the prefix (`S` → `Sc`) so the list
    /// can be narrowed instead of wholesale-replaced — keeps items the user
    /// already saw from being silently dropped when a fresh LSP / buffer-word
    /// scan happens to return a smaller set.
    pub completion_filter_prefix: String,
    /// Monotonic counter bumped once per `trigger_completion` call.
    /// Packed into the high bits of the `request_id` handed to every
    /// `vimcode.completion.register` source invoked by that trigger (see
    /// `Engine::plugin_request_completions`), so a `vimcode.completion.
    /// complete(request_id, items)` call arriving after a *later* trigger
    /// has already superseded it — a stale async result for an old prefix —
    /// can be detected and dropped instead of repopulating a popup the user
    /// has moved past.
    pub(crate) completion_generation: u64,

    // --- Project search state ---
    /// Current text typed in the project search input box.
    pub project_search_query: String,
    /// Results from the last `run_project_search` call.
    pub project_search_results: Vec<ProjectMatch>,
    /// Search mode toggles (case-sensitive, whole word, regex).
    pub project_search_options: SearchOptions,
    /// Receiver for async search results (set while a search thread is running).
    pub project_search_receiver:
        Option<std::sync::mpsc::Receiver<Result<Vec<ProjectMatch>, SearchError>>>,
    /// True while a background search thread is running.
    pub project_search_running: bool,

    // --- Project replace state ---
    /// Current text typed in the project replace input box.
    pub project_replace_text: String,
    /// Receiver for async replace results (set while a replace thread is running).
    pub project_replace_receiver:
        Option<std::sync::mpsc::Receiver<Result<ReplaceResult, SearchError>>>,
    /// True while a background replace thread is running.
    pub project_replace_running: bool,
    /// Search-specific status message ("N matches in M files").
    pub project_search_status: String,
    /// File indices that are collapsed in search results (toggled by clicking headers).
    pub search_collapsed_files: std::cell::RefCell<std::collections::HashSet<usize>>,
    /// Which form field in the search panel has focus (widget ID string).
    pub search_panel_form_focus: std::cell::RefCell<Option<String>>,
    /// Cursor position (char offset) in the search query input.
    pub search_query_caret: std::cell::Cell<usize>,
    /// Cursor position (char offset) in the replace text input.
    pub replace_text_caret: std::cell::Cell<usize>,

    // --- LSP state ---
    /// Multi-server LSP coordinator. None until first LSP-capable file is opened.
    pub lsp_manager: Option<LspManager>,
    /// Per-file diagnostics from LSP servers.
    pub lsp_diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
    /// Hover text to display (set on K keypress, cleared on any movement).
    pub lsp_hover_text: Option<String>,
    /// Whether LSP completion is currently active (vs buffer-word completion).
    #[allow(dead_code)]
    pub lsp_completion_active: bool,
    /// Request ID of the pending completion request.
    pub lsp_pending_completion: Option<i64>,
    /// Request ID of the pending hover request.
    pub lsp_pending_hover: Option<i64>,
    /// Request ID of the pending definition request.
    pub lsp_pending_definition: Option<i64>,
    /// Request ID of the pending references request.
    pub lsp_pending_references: Option<i64>,
    /// Request ID of the pending implementation request.
    pub lsp_pending_implementation: Option<i64>,
    /// Request ID of the pending type-definition request.
    pub lsp_pending_type_definition: Option<i64>,
    /// Request ID of the pending signature-help request.
    pub lsp_pending_signature: Option<i64>,
    /// Request ID of the pending formatting request.
    pub lsp_pending_formatting: Option<i64>,
    /// Buffer that triggered a format-on-save; after formatting completes we save it.
    format_on_save_pending: Option<BufferId>,
    /// If true, quit the editor after the deferred format-on-save completes.
    quit_after_format_save: bool,
    /// Set to true when a format-on-save + quit has completed; backends should exit.
    pub format_save_quit_ready: bool,
    /// Request ID of the pending rename request.
    pub lsp_pending_rename: Option<i64>,
    /// Pending semantic tokens requests: maps request_id → file path.
    /// Multiple requests can be in flight simultaneously (e.g. after LSP Initialized).
    pub lsp_pending_semantic_tokens: HashMap<i64, PathBuf>,
    /// Currently visible signature help data (set in insert mode after `(` or `,`).
    pub lsp_signature_help: Option<SignatureHelpData>,
    /// Tracks whether we need to send didChange on next poll (debounce).
    lsp_dirty_buffers: HashMap<BufferId, bool>,
    /// Request ID of the pending code action request.
    pub lsp_pending_code_action: Option<i64>,
    /// Pending document symbol request ID.
    pub lsp_pending_document_symbols: Option<i64>,
    /// Pending workspace symbol request ID.
    pub lsp_pending_workspace_symbols: Option<i64>,
    /// The (path, line) for which the pending code action request was made.
    lsp_code_action_request_ctx: Option<(PathBuf, usize)>,
    /// Cached code actions per file path and line number.
    pub lsp_code_actions: HashMap<PathBuf, HashMap<usize, Vec<lsp::CodeAction>>>,
    /// Last (path, line) for which code actions were requested — avoids re-requesting same line.
    lsp_code_action_last_line: Option<(PathBuf, usize)>,
    /// When true, the next CodeActionResponse should display a popup (on-demand request).
    lsp_show_code_action_popup_pending: bool,
    /// Actions shown in the current code-action dialog, indexed by dialog button position.
    pending_code_action_choices: Vec<lsp::CodeAction>,

    /// Set when cursor moves; backends flush the actual hook after a debounce delay (150ms).
    pub cursor_move_pending: Option<std::time::Instant>,
    /// Set when the cursor moves, in *any* mode — independent of
    /// `cursor_move_pending` above, which is the legacy `cursor_move` hook and
    /// is deliberately Normal-mode-only; this one drives the new
    /// `CursorMoved`/`CursorMovedI` events and must not change that legacy
    /// hook's firing scope. Flushed the same way, via
    /// `Engine::flush_cursor_moved_event`.
    pub cursor_moved_event_pending: Option<std::time::Instant>,

    /// Language IDs for which a background install is in progress.
    lsp_installing: std::collections::HashSet<String>,
    /// Language IDs for which a Mason registry lookup is already in flight.
    lsp_lookup_in_flight: std::collections::HashSet<String>,

    // --- Leader key ---
    /// Accumulated keys after leader was pressed; `None` when not in leader mode.
    leader_partial: Option<String>,

    // --- Jump list ---
    /// List of jump positions, each carrying the pane (group/tab/window) it
    /// was recorded in. Max 100 entries. Global across tabs/splits — see
    /// `apply_jump_list_entry` doc comment for why this isn't per-window.
    jump_list: Vec<JumpEntry>,
    /// Current position in jump list (points past the last entry when at newest).
    jump_list_pos: usize,
    /// Cursor position captured once at construction, used by
    /// `seed_jump_list_if_line_left` to lazily seed an otherwise-empty
    /// jumplist the first time the cursor leaves this starting line.
    startup_jump_entry: Option<JumpEntry>,

    // --- Workspace ---
    /// Path to the loaded `.vimcode-workspace` file, if any.
    pub workspace_file: Option<PathBuf>,
    /// Resolved workspace root directory (derived from `workspace_file`), if
    /// any. `None` means **no workspace is open** — the state
    /// [`Engine::startup_into_no_workspace`] enters for a no-arg GUI launch
    /// and [`Engine::has_no_workspace`] queries. [`Engine::new_from_state`]
    /// otherwise always seeds this from the process cwd, so outside that
    /// entry point `None` only ever appears where a caller (or test)
    /// deliberately asks for the no-workspace state, e.g.
    /// `Engine::open_branch_review`'s own "no workspace open" error already
    /// treats this sentinel the same way.
    pub workspace_root: Option<PathBuf>,
    /// `true` for a launch naming a *file* path (not a directory) on the
    /// command line. Read by [`Engine::derived_sidebar_visible`] (via
    /// [`Engine::sidebar_forced_hidden_by_launch`]) to force the Explorer
    /// collapsed on that launch, matching `nvim <file>` / `code <file>`,
    /// regardless of
    /// `session.explorer_visible`/`settings.explorer_visible_on_startup`.
    ///
    /// Set once in [`Engine::startup_inner`], and cleared the moment that
    /// one-shot launch-time force is consumed by an explicit sidebar
    /// action — [`Engine::toggle_sidebar`], [`Engine::toggle_sidebar_
    /// panel`], [`Engine::focus_sidebar_panel`], or [`Engine::open_
    /// folder`] (which [`Engine::open_recent_workspace`] routes through).
    /// Left set, this would re-derive `false` forever on every later
    /// `sync_app_shell_sidebar_visibility()` call, pinning the Explorer
    /// hidden even after one of those callers explicitly reopened it —
    /// clearing it there keeps a stale one-shot launch condition from
    /// outliving the launch it described.
    file_argument_startup: bool,
    /// The clamped sidebar width restored from the current workspace's saved
    /// session (set by [`Engine::apply_saved_sidebar_width`]), if any.
    /// `None` when no workspace has been restored yet, or its saved
    /// session never resized the sidebar — in which case [`Engine::
    /// apply_saved_sidebar_width`] resets [`Self::app_shell`]'s width to
    /// [`Self::default_sidebar_width_lh`] instead of leaving whichever width
    /// is already sitting there.
    ///
    /// `self.app_shell.sidebar_width()` already carries this same value
    /// once restored (that's what every resize path — mouse drag, Alt+Left/
    /// Right — reads and mutates). `App::shell_config` reads this field to
    /// tell "a session genuinely restored a width" apart from "this
    /// workspace never saved one", so a workspace that was never resized
    /// still opens at the correct per-backend default
    /// (`UnitProfile::sidebar_width_lh`) rather than whatever `self.
    /// app_shell` happened to be constructed with.
    pub(crate) sidebar_width_restored_lh: Option<f32>,
    /// The real per-backend sidebar-width default, once known.
    ///
    /// `self.app_shell`'s own construction-time default
    /// (`quadraui::ShellView::new`'s hardcoded line-height multiple) is a
    /// backend-agnostic placeholder, not any particular backend's real
    /// default width — that real default (`UnitProfile::sidebar_width_lh`)
    /// is only known once `App::units` is built, after the engine already
    /// exists. `App::shell_config` writes the real value here the moment it
    /// learns it, so every *later* call to [`Engine::apply_saved_sidebar_
    /// width`] (an "Open Folder"/recent-workspace switch mid-session, not
    /// just the one at startup) can reset to a workspace with no saved
    /// width's correct default — not whichever width another workspace
    /// happens to have left `self.app_shell` at. Still the
    /// construction-time placeholder until `shell_config` runs once; that is
    /// harmless because `shell_config`'s own startup-time default comes
    /// straight from `self.units.sidebar_width_lh`, never from this field.
    pub(crate) default_sidebar_width_lh: f32,
    /// Snapshot of user settings before any workspace/folder overlay was applied.
    /// Set when entering a workspace, restored when leaving. `None` if no overlay active.
    pub base_settings: Option<Box<Settings>>,

    // --- Sidebar focus (shared by all backends) ---
    /// Whether the Explorer sidebar panel has keyboard focus.
    pub explorer_has_focus: bool,
    /// Whether the Search sidebar panel has keyboard focus.
    pub search_has_focus: bool,
    /// The Search panel's quadraui `Sidebar` (2 sections: Form chrome +
    /// Tree results) — selection, scroll, keyboard nav and mouse handling.
    /// Every backend paints and drives it through `render::SidebarHost`.
    pub search_sidebar: std::rc::Rc<std::cell::RefCell<crate::render::SidebarHost>>,
    pub search_sidebar_body_rect: std::cell::Cell<quadraui::Rect>,

    // --- Source Control panel ---
    /// Cached file statuses from the last `sc_refresh()` call.
    pub sc_file_statuses: Vec<git::FileStatus>,
    /// Cached worktree list from the last `sc_refresh()` call.
    pub sc_worktrees: Vec<git::WorktreeEntry>,
    /// Flat selection index across all SC sections (staged/unstaged/worktrees).
    pub sc_selected: usize,
    /// Which sections are expanded: [staged, unstaged, worktrees, log].
    pub sc_sections_expanded: [bool; SC_SECTION_COUNT],
    /// Whether the Source Control panel currently has keyboard focus.
    pub sc_has_focus: bool,
    /// The SC panel's quadraui `Sidebar` (Merge Changes, Staged Changes,
    /// Changes, Worktrees, Recent Commits) — selection, scroll, keyboard
    /// nav and mouse handling, through `render::SidebarHost`.
    pub sc_sidebar: std::rc::Rc<std::cell::RefCell<crate::render::SidebarHost>>,
    pub sc_sidebar_body_rect: std::cell::Cell<quadraui::Rect>,
    /// Cached layout of the SC `quadraui::SidebarPanel` from the last paint.
    /// Click/hover dispatch reads it via `hit_test()` — no per-backend
    /// button-row or section-start arithmetic. `toolbar_layout` inside carries
    /// the per-button bounds for `sc_button_hit`.
    pub sc_panel_layout: std::cell::RefCell<Option<quadraui::SidebarPanelLayout>>,
    /// Ahead/behind counts relative to upstream (cached alongside `sc_refresh`).
    pub sc_ahead: u32,
    pub sc_behind: u32,
    /// Cached git log entries (recent commits) from the last `sc_refresh()` call.
    pub sc_log: Vec<git::GitLogEntry>,
    /// Commit message being typed in the SC panel input row.
    pub sc_commit_message: String,
    /// Byte-offset cursor position within `sc_commit_message`.
    pub sc_commit_cursor: usize,
    /// True when the SC commit input row has keyboard focus.
    pub sc_commit_input_active: bool,
    /// Which action button (0=Commit 1=Push 2=Pull 3=Sync) is keyboard-focused, or None.
    pub sc_button_focused: Option<usize>,
    /// Which action button the mouse is hovering over, or None.
    pub sc_button_hovered: Option<usize>,

    // Branch picker popup (opened with `b` in SC panel)
    pub sc_branch_picker_open: bool,
    pub sc_branch_picker_query: String,
    pub sc_branch_picker_branches: Vec<git::BranchEntry>,
    pub sc_branch_picker_selected: usize,
    /// Create-branch mode (opened with `B` in SC panel)
    pub sc_branch_create_mode: bool,
    pub sc_branch_create_input: String,
    /// SC panel help dialog visible
    pub sc_help_open: bool,

    // --- Plugin system ---
    /// Manages loaded Lua plugins. `None` if no plugins dir or plugins disabled.
    ///
    /// Behind an `Rc` so a dispatch can clone the handle out instead of
    /// `take()`ing the manager: the field stays populated for the whole
    /// Lua call, which is both what lets a nested event see that plugins exist
    /// (rather than silently no-op'ing) and what makes loaning `&mut Engine` to
    /// Lua sound — no borrow of this field is held across the call. Install one
    /// with [`Engine::set_plugin_manager`].
    pub plugin_manager: Option<std::rc::Rc<plugin::PluginManager>>,
    /// Non-zero while a Lua plugin callback is executing. The reentrancy guard:
    /// Lua must not be re-entered while `&mut Engine` is loaned to it, so a
    /// plugin-triggered event is deferred (see `deferred_plugin_events`) and a
    /// plugin-triggered command/keymap dispatch reports "not found".
    pub(crate) plugin_dispatch_depth: u32,
    /// `(event, arg)` pairs that fired during a plugin dispatch and will be
    /// dispatched once it finishes. Bounded; see `MAX_DEFERRED_PLUGIN_EVENTS`.
    pub(crate) deferred_plugin_events: Vec<(String, String)>,
    /// Set while draining `deferred_plugin_events`, so the drain is not itself
    /// re-entered by the events it dispatches.
    pub(crate) plugin_events_draining: bool,
    /// Buffers with an undo group opened by the immediate API during the
    /// current dispatch. Committed when the dispatch ends, so a plugin's
    /// immediate edits collapse into one undo step per buffer.
    pub(crate) plugin_undo_groups: Vec<BufferId>,

    // --- Comment toggling ---
    /// Runtime overrides for comment styles, keyed by LSP language ID.
    /// Populated from extension manifests and `vimcode.set_comment_style()` Lua API.
    pub comment_overrides: HashMap<String, comment::CommentStyleOwned>,
    /// Highlight query overrides from extension manifests, keyed by LSP language ID.
    pub highlight_overrides: HashMap<String, String>,

    // --- Fuzzy file finder ---
    /// Project root directory for the fuzzy finder.
    pub cwd: PathBuf,
    /// Whether the fuzzy finder modal is open.
    // --- Tab switcher (Alt+Tab MRU popup) ---
    /// Whether the tab switcher popup is open.
    pub tab_switcher_open: bool,
    /// Index of the currently highlighted item in the MRU list.
    pub tab_switcher_selected: usize,
    /// MRU-ordered list of (group_id, tab_id) pairs.
    /// Most recently used is at index 0. Keyed by `TabId` (not a positional
    /// index) so reordering or moving tabs between groups can never silently
    /// repoint an entry at the wrong tab.
    pub tab_mru: Vec<(GroupId, TabId)>,

    /// Back/forward tab navigation history.
    /// Each entry is (GroupId, TabId) at the time of the switch.
    pub tab_nav_history: Vec<(GroupId, TabId)>,
    /// Current position in `tab_nav_history` (index of the entry we're viewing).
    pub tab_nav_index: usize,
    /// True when navigating via back/forward (suppresses pushing to history).
    tab_nav_navigating: bool,

    // --- Quickfix / location-list state -----------
    /// The global quickfix list, populated by :grep / :vimgrep / :cexpr-style
    /// producers and driven by the `:c*` family.
    pub quickfix: QuickfixList,
    /// History of previous global quickfix lists for `:colder`/`:cnewer`,
    /// always including the currently-loaded list. Capped at 10 entries,
    /// matching Vim's default quickfix-stack depth.
    pub quickfix_stack: Vec<QuickfixList>,
    /// Index of the currently active list within `quickfix_stack`.
    pub quickfix_stack_pos: usize,
    /// Per-window location lists — the `:l*` family's target. A window with
    /// no entry here behaves like Vim's "no location list" (`E776`).
    pub location_lists: HashMap<WindowId, QuickfixList>,
    /// Real `WindowLayout` leaves opened by `qf_open`/`qf_window` for a
    /// quickfix/location-list panel — keyed by `qf_get`'s own `win`
    /// shape (`None` = the global quickfix panel, `Some(owner)` = window
    /// `owner`'s location-list panel). Matches Neovim's own `:copen`/`:lopen`:
    /// the panel is a genuine split window, so `winnr("$")` grows and
    /// `CTRL-W` navigation reaches it, unlike the sidebar/terminal overlay
    /// panels. Advisory, not authoritative — an entry can outlive the window
    /// it names if that window closed through a path other than `qf_close`
    /// (`CTRL-W q`, `:only`, ...); every reader checks `self.windows` before
    /// trusting it, and `forget_closed_panel_window` prunes the entry the
    /// next time any window-close path removes that id. `QuickfixList::open`/
    /// `has_focus` remain the flags most existing code reads/writes — a
    /// target with no entry here (e.g. `qf_set_list`'s implicit `:grep`
    /// auto-open, or any test that pokes `open`/`has_focus` directly without
    /// going through `qf_open`) still renders via the legacy overlay band in
    /// `render.rs`, which only self-suppresses for a target that *does* have
    /// a real window here.
    pub qf_panel_windows: HashMap<Option<WindowId>, WindowId>,
    /// Whether the debug sidebar has keyboard focus.
    pub dap_sidebar_has_focus: bool,

    // --- Unified picker modal ---
    /// Whether the unified picker modal is open.
    pub picker_open: bool,
    /// Which data source is backing the picker.
    pub picker_source: PickerSource,
    /// Current query typed in the picker input.
    pub picker_query: String,
    /// Byte offset of the insertion cursor within `picker_query`. Kept at
    /// `picker_query.len()` (cursor pinned to the end) whenever the whole
    /// string is replaced wholesale (history recall, prefix routing,
    /// programmatic prefill); `handle_picker_key`'s Left/Right/Home/End/
    /// BackSpace/insert arms are the only paths that move it independently.
    pub picker_query_cursor: usize,
    /// Full source items (pre-loaded sources only; empty for live sources like Grep).
    pub picker_all_items: Vec<PickerItem>,
    /// Filtered/scored items currently displayed (capped).
    pub picker_items: Vec<PickerItem>,
    /// Index of the currently highlighted item.
    pub picker_selected: usize,
    /// Scroll offset for the result list.
    pub picker_scroll_top: usize,
    /// Title shown in the picker header.
    pub picker_title: String,
    /// Preview pane content for the selected item, or None for no-preview sources.
    pub picker_preview: Option<PickerPreview>,
    /// Scroll offset for the preview pane (lines scrolled from top).
    pub picker_preview_scroll: usize,
    /// Per-source search history (session-scoped, not persisted).
    pub picker_history: std::collections::HashMap<PickerSource, Vec<String>>,
    /// Current position in history when navigating (None = not browsing history).
    pub picker_history_index: Option<usize>,
    /// Saves the user's in-progress query when they start browsing history.
    pub picker_history_typing_buffer: String,
    /// When `Some`, [`PickerSource::Grep`] searches under this directory
    /// instead of [`Engine::cwd`] — set by the explorer context menu's
    /// "Find in Folder..." action (`open_grep_picker_scoped`) so the
    /// picker's search is actually scoped to the folder the menu label
    /// names, not the whole workspace. Reset to `None` by
    /// [`Engine::open_picker`] like every other picker-session field, so a
    /// plain `<leader>fg`/Command-Center grep never inherits a stale scope.
    pub picker_grep_scope: Option<std::path::PathBuf>,
    /// `vimcode.picker.open(...):set_loading(bool)`: a plugin-fed picker's
    /// "still fetching" flag. Purely state today — no renderer paints it yet.
    /// Do not read as user-visible until wired into the picker header.
    pub picker_loading: bool,

    // --- Find/Replace overlay (Ctrl+F) ---
    /// Whether the find/replace overlay is open.
    pub find_replace_open: bool,
    /// Current text in the find input field.
    pub find_replace_query: String,
    /// Current text in the replace input field.
    pub find_replace_replacement: String,
    /// Whether the replace row is visible.
    pub find_replace_show_replace: bool,
    /// Which input field has focus: 0 = find, 1 = replace.
    pub find_replace_focus: u8,
    /// Cursor position within the focused input field (char offset).
    pub find_replace_cursor: usize,
    /// Selection anchor in the focused input field (char offset). When Some and != cursor,
    /// the text between anchor and cursor is selected. Typing replaces it.
    pub find_replace_sel_anchor: Option<usize>,
    /// Search options for the find/replace overlay.
    pub find_replace_options: FindReplaceOptions,
    /// Char range for "find in selection" mode: (start_char, end_char).
    pub find_replace_selection_range: Option<(usize, usize)>,
    /// Frozen cursor position from when find/replace was opened in visual mode.
    /// Used by `build_selection()` to render the original selection without it
    /// changing as the cursor jumps to search matches.
    pub find_replace_visual_end: Option<crate::core::cursor::Cursor>,

    // `:s///c` confirm loop — `Some` while waiting for an answer
    /// `Some` while a `:s///c` confirm prompt is awaiting an answer;
    /// intercepts all keys (see `handle_key`) until `y`/`n`/`a`/`q`/`l` (or
    /// `<Esc>`) resolves it. `<C-e>`/`<C-y>` scroll without consuming it.
    pub(crate) confirm_sub: Option<execute::ConfirmSubState>,

    // --- Breadcrumb focus mode ---
    /// Whether breadcrumb keyboard navigation is active (entered via `<leader>b`).
    pub breadcrumb_focus: bool,
    /// Index of the currently highlighted breadcrumb segment (0-based).
    pub breadcrumb_selected: usize,
    /// Cached breadcrumb segments for the active group, rebuilt on focus entry.
    pub breadcrumb_segments: Vec<BreadcrumbSegmentInfo>,
    /// When `Some`, `picker_populate_document_symbols` filters to symbols
    /// whose container matches this value. `Some(None)` = top-level only.
    pub breadcrumb_scoped_parent: Option<Option<String>>,
    /// When `Some`, the line at which the parent scope starts in the buffer.
    /// Used as the primary key for finding the parent in the LSP document
    /// symbol tree, since tree-sitter's name (e.g. `"VsplitLayout"` for an
    /// `impl X for VsplitLayout` block) doesn't match rust-analyzer's
    /// `"impl X for VsplitLayout"` container string. Falls back to the
    /// name-based filter when this is `None`.
    pub breadcrumb_scoped_parent_line: Option<usize>,

    // --- Two-way diff state ---
    /// The pair of windows currently in diff mode, or None when diff is off.
    pub diff_window_pair: Option<(WindowId, WindowId)>,
    /// Per-window per-line diff status.  Keyed by WindowId, value is a Vec
    /// with one entry per buffer line.
    pub diff_results: HashMap<WindowId, Vec<DiffLine>>,
    /// Aligned diff sequences for visual padding.  Each entry maps a visual
    /// row to a real buffer line or a padding filler so that matching content
    /// appears at the same row on both sides of a diff split.
    pub diff_aligned: HashMap<WindowId, Vec<AlignedDiffEntry>>,
    /// Whether unchanged sections in the diff view are hidden (folded).
    pub diff_unchanged_hidden: bool,

    /// Receiver for background `git show HEAD:file` results used by
    /// the Source Control panel's click-to-diff flow.  The thread sends
    /// `(abs_path, head_content)`.
    pub sc_diff_rx: Option<std::sync::mpsc::Receiver<(PathBuf, String)>>,
    /// Window ID of the tab pre-opened for the pending SC diff.
    pub sc_diff_pending_win: Option<WindowId>,

    /// Receiver for background `sc_refresh` results (status + worktrees +
    /// ahead/behind + log). The SC / Explorer sidebars consume these
    /// snapshots to render git indicators without blocking the main
    /// thread on a burst of `git` subprocesses — four of them per
    /// refresh took ~1 s on typical workspaces and pegged CPU at 100 %.
    #[allow(clippy::type_complexity)]
    pub sc_refresh_rx: Option<
        std::sync::mpsc::Receiver<(
            Vec<git::FileStatus>,
            Vec<git::WorktreeEntry>,
            u32,
            u32,
            Vec<git::GitLogEntry>,
        )>,
    >,
    /// True while a background `sc_refresh` thread is in flight, so we
    /// don't spawn another one on top of it.
    pub sc_refresh_in_flight: bool,

    /// Cached result of `explorer_indicators()`. The computation
    /// canonicalises every file-status path and scans every LSP
    /// diagnostic; on a workspace with thousands of untracked files
    /// this was costing seconds per explorer draw. The
    /// cache is invalidated via `invalidate_explorer_indicators()`
    /// whenever `sc_file_statuses` or `lsp_diagnostics` changes.
    #[allow(clippy::type_complexity)]
    pub explorer_indicators_cache:
        std::cell::RefCell<Option<(HashMap<PathBuf, char>, HashMap<PathBuf, (usize, usize)>)>>,

    // --- Inline diff peek popup ---
    /// Git diff peek popup state, or `None` when no peek is active.
    pub diff_peek: Option<DiffPeekState>,

    // --- Clipboard callbacks (set by UI backend) ---
    /// Read text from the system clipboard.  Set by the GTK/TUI backend at startup.
    /// Returns Ok(text) or Err(error_message).
    pub clipboard_read: Option<Box<dyn Fn() -> Result<String, String>>>,
    /// Write text to the system clipboard.  Set by the GTK/TUI backend at startup.
    /// Returns Err(error_message) on failure.
    #[allow(clippy::type_complexity)]
    pub clipboard_write: Option<Box<dyn Fn(&str) -> Result<(), String>>>,
    /// Read a decoded RGBA image off the system clipboard, for
    /// `Engine::acp_attach_clipboard_image`. Set by the GTK backend at
    /// startup the same way `clipboard_read`/`clipboard_write` above are —
    /// straight through to `quadraui::Clipboard::read_image`, whose own
    /// `ServiceResult<RgbaImage>` (`Result<_, BackendError>`) this reuses
    /// verbatim rather than lossily flattening to `String`, so a caller can
    /// tell `BackendError::Unsupported` (no terminal clipboard-image
    /// channel — every TUI build, since OSC 52 is text-only) apart from a
    /// real platform failure and phrase a "can't do this here" message
    /// distinctly from "that failed". `None` (not wired) on any backend
    /// that never overrides `read_image`'s `Err(Unsupported)` default.
    #[allow(clippy::type_complexity)]
    pub clipboard_read_image: Option<Box<dyn Fn() -> quadraui::ServiceResult<quadraui::RgbaImage>>>,
    /// Whether a mouse drag selection is currently active.
    pub mouse_drag_active: bool,
    /// Window where the current drag selection originated.  Drag events in
    /// other windows are ignored until mouse-up so selections don't leak
    /// across editor groups.
    pub mouse_drag_origin_window: Option<WindowId>,
    /// When true, drag extends selection word-wise (set by double-click).
    pub mouse_drag_word_mode: bool,
    /// Original word boundaries from double-click (start_col, end_col, line).
    pub mouse_drag_word_origin: Option<(usize, usize, usize)>,

    /// `quadraui::PlatformServices::platform_name()` of the running backend
    /// (`"macos"`, `"gtk"`, `"win-gui"` or `"tui"`), set once by
    /// `ShellApp::setup()` at startup. Defaults to `"tui"` — any non-"macos"
    /// value — so headless/test construction keeps the cross-platform
    /// `Ctrl+`-style shortcut display until a real backend overrides it.
    pub platform_name: &'static str,

    // --- Menu bar / debug toolbar ---
    /// Whether the VSCode-style menu bar strip is visible.
    pub menu_bar_visible: bool,
    /// Whether the menu bar can be fully hidden (true in TUI, false in GTK where it's the title bar).
    pub menu_bar_toggleable: bool,
    /// The application menu — quadraui's `AppMenu`, the menu bar and its
    /// dropdown cascade. Every backend paints it with `AppMenu::render`
    /// and drives it with `AppMenu::handle_ui_event`, which applies each
    /// view change to it.
    pub app_menu: std::rc::Rc<std::cell::RefCell<quadraui::AppMenu>>,
    /// `app_menu`'s interaction state (the open dropdown's type-ahead).
    pub app_menu_state: std::rc::Rc<std::cell::RefCell<quadraui::AppMenuState>>,
    /// Cached menu-bar band rect from the last paint. GTK already had this as
    /// a backend-local `Cell<Rect>`; TUI's equivalents are split across
    /// `shell_app.rs` (paint + event dispatch) and `mouse.rs` (legacy mouse
    /// dispatcher), so the cache lives here so both can read the *one* rect
    /// the frame actually painted from — `layout.title_bar_bounds`, quadraui's
    /// single source of truth — rather than each re-deriving their own notion
    /// of "is there a menu-bar row". Empty rect (`width`/`height` 0) means
    /// "not currently painted", matching GTK's `unwrap_or_default()` convention.
    pub menu_bar_rect: std::cell::Cell<quadraui::Rect>,
    /// One-shot guard for the TUI shell's "stale hamburger-corner"
    /// interception. Armed `true` exactly on a genuine `false -> true`
    /// transition of [`Self::menu_bar_visible`] caused by the hamburger reveal.
    /// Spent (set back to `false`) by the very next user interaction on every
    /// path — not just by events that reach the TUI shell's `handle`. Prevents
    /// a stale click that follows a menu-bar reveal from mis-firing, while not
    /// permanently stealing mouse access to the `File` label.
    pub hamburger_stale_click_guard: bool,
    /// Cached global (bottom-of-screen) status bar rect from the last paint
    /// — the exact twin of [`Self::menu_bar_rect`] one band lower. Previously,
    /// neither backend hit-tested the rect it had painted; caching what paint
    /// actually did avoids inconsistent re-derivation. Empty rect means "not
    /// currently painted" — the bar is absent whenever
    /// `settings.window_status_line` is on.
    pub global_status_rect: std::cell::Cell<quadraui::Rect>,
    /// Cached command/message-line rect from the last paint — the
    /// exact twin of [`Self::global_status_rect`] one band lower, and the
    /// geometry [`crate::render::command_line_click_char_idx`] hit-tests
    /// against. TUI populates it in `render_impl`/`shell_app`'s
    /// `FrameOp::CommandLine` arm and GTK in `App`'s; both are ABSOLUTE,
    /// backend-native units (TUI: character cells, GTK: pixels) — same
    /// convention as `global_status_rect`. Empty rect means "not currently
    /// painted".
    pub command_line_rect: std::cell::Cell<quadraui::Rect>,
    /// Mouse-driven text selection over the command/message line, as a
    /// **character-count** `(anchor, head)` pair into the painted text
    /// (either order) — `None` when no selection is live. Armed by a press
    /// on the line, extended on drag. Previously TUI-only local state; lives
    /// on `Engine` now so GTK's press/drag/release handlers can drive the
    /// same field through the same `CommandLineLayout::hit_test`-backed
    /// helper.
    pub cmd_sel: std::cell::Cell<Option<(usize, usize)>>,
    /// Whether a command-line mouse selection is being actively dragged
    /// (button down, pointer moving) — the counterpart to `cmd_sel` above.
    pub cmd_dragging: std::cell::Cell<bool>,
    /// The debug panel's quadraui `Sidebar` (Variables, Watch, Call Stack,
    /// Breakpoints) — selection, scroll, keyboard nav and mouse handling,
    /// through `render::SidebarHost`.
    pub dap_sidebar: std::rc::Rc<std::cell::RefCell<crate::render::SidebarHost>>,
    /// Cached body rect from last render frame — used by handle() in event
    /// dispatch to pass the same rect that render() used.
    pub dap_sidebar_body_rect: std::cell::Cell<quadraui::Rect>,
    /// The explorer file tree's quadraui `TreeView` state — selection,
    /// scroll and the inline rename session — kept by `render::TreeHost`.
    /// Every backend paints it with `TreeHost::paint` and routes mouse
    /// events through `TreeHost::handle`. Keyboard dispatch goes through
    /// `dispatch_explorer_key()` using quadraui's navigation core.
    pub explorer_tree: std::rc::Rc<std::cell::RefCell<crate::render::TreeHost>>,
    /// Flat visible rows for the explorer tree, rebuilt on demand (toggle,
    /// refresh, reveal). `TreePath` index maps directly into this vec.
    pub explorer_rows: Vec<ExplorerRow>,
    /// Set of directory paths currently expanded in the explorer tree.
    pub explorer_expanded: std::collections::HashSet<PathBuf>,
    /// When a new-file/folder inline edit is active, stores the parent
    /// directory and whether it's a folder.  Cleared on EditConfirmed /
    /// EditCancelled.
    pub explorer_new_entry_pending: Option<(PathBuf, bool)>,
    /// Cached explorer rect from last render frame.
    pub explorer_tree_rect: std::cell::Cell<quadraui::Rect>,
    /// Cached viewport row count from last render frame.
    pub explorer_viewport_rows: std::cell::Cell<usize>,
    /// Hit regions for the Explorer panel's view-actions toolbar row (New
    /// File / New Folder / Refresh / Collapse All / overflow) — populated
    /// from `SidebarPanelBodyLayout::status_bar_hit_regions`. Paint writes
    /// the rect/hit regions; click handlers read them.
    pub explorer_toolbar_hits: std::cell::RefCell<Vec<(quadraui::Rect, quadraui::StatusBarHit)>>,
    /// Whether the debug toolbar strip is shown (persistent for now; later: only during DAP session).
    pub debug_toolbar_visible: bool,
    /// Cached layout of the debug action-button `quadraui::Toolbar` from the
    /// last paint. Click/hover dispatch reads it verbatim via `hit_test()`
    /// — no per-backend button-row arithmetic.
    pub debug_toolbar_layout: std::cell::RefCell<Option<quadraui::ToolbarLayout>>,
    /// Which debug button the mouse is hovering over (0–6), or None.
    pub debug_button_hovered: Option<usize>,
    /// Which debug button is visually pressed (0–6), or None.
    pub debug_button_pressed: Option<usize>,
    /// True while a DAP debug session is active.
    pub dap_session_active: bool,

    // --- ACP (Agent Client Protocol) state -----------
    /// Every live (or freshly opened, not-yet-spawned) ACP conversation.
    /// Always has at least one entry — index 0 is created blank by
    /// `Engine::new`. `poll_acp` drains **every** entry's client each tick
    /// (not just the active one) so a backgrounded session keeps streaming;
    /// only the active entry's transcript/plan/tool-calls/etc. are what the
    /// AI panel currently paints. See `crate::core::acp_session` for which
    /// per-session fields moved here vs. stayed flat on `Engine`.
    pub acp_sessions: Vec<crate::core::acp_session::AcpSession>,
    /// Index into `acp_sessions` of the session currently shown in the AI
    /// panel — the tab strip's "active" tab. `:AiNew`/`:AiNext`/`:AiPrev`/
    /// closing a tab all update this.
    pub acp_active_session: usize,
    /// Local index of past ACP sessions this client has itself created,
    /// plus the learned `loadSession` capability per agent. Loaded
    /// once at startup (`AcpSessionIndex::load`), updated and re-saved
    /// whenever a new session is created (`SessionCreated`) or an
    /// `initialize` response is seen (`Initialized`) — see
    /// `Engine::acp_open_sessions_picker` (the `:AiSessions` entry point)
    /// and `Engine::acp_begin_session` (the `session/load` resume path)
    /// for the two consumers.
    pub acp_session_index: crate::core::acp_sessions::AcpSessionIndex,
    /// A session id chosen via `:AiSessions`, waiting for the next
    /// `initialize` handshake to complete so `Engine::acp_begin_session`
    /// can `session/load` it instead of `session/new`-ing a fresh one.
    /// Also set by the `acp_reopen_last_session` setting's
    /// "resume on first `:AI` after startup" path
    /// (`Engine::ai_send_message_via_acp`). Consumed (taken) the moment
    /// `acp_begin_session` runs, however it got there — auth-choice
    /// skipped, a `type: "agent"` method succeeding, or no auth required at
    /// all — since all four call sites funnel through that one function.
    pub acp_pending_resume: Option<String>,
    /// One-shot guard for the `acp_reopen_last_session` setting:
    /// `Engine::ai_send_message_via_acp` only ever attempts the automatic
    /// "resume the last session for this agent/workspace" on the *first*
    /// `:AI`/message of the process, never again — a deliberate `:AiClear`
    /// or `:AiSessions` pick later in the same run must not be silently
    /// overridden by this on the next message.
    pub acp_startup_reopen_attempted: bool,
    /// A buffer line-range staged for the *next* prompt: either the
    /// Visual-mode `<leader>ai` mapping or a `:{range}AI` ex command. `Some`
    /// shows the `⧉`-chip in the panel header
    /// (`render::populate_ai_chat_controller`) until
    /// [`Engine::acp_prompt_content_blocks`] consumes it on the next send,
    /// or the user removes it (Ctrl+R while the panel has focus — see
    /// [`Engine::dispatch_ai_chat_event`]). Not session-scoped like
    /// `acp_prompt_capabilities` above — it's composed content, not agent
    /// state — but `Engine::ai_clear` drops it anyway, matching "clear
    /// conversation" clearing everything else about to be typed.
    pub acp_pending_attachment: Option<crate::core::acp::AcpRangeAttachment>,
    /// Manually attached files/images, staged via `:AiAttach <path>`
    /// (`Engine::acp_attach_file`) or a clipboard image paste
    /// (`Engine::acp_attach_clipboard_image`) — a `Vec`, unlike
    /// `acp_pending_attachment` above, since more than one file can ride on
    /// the same prompt. Each shows its own chip in the panel header
    /// (`render::populate_ai_chat_controller`) until
    /// `Engine::acp_prompt_content_blocks` drains all of them on the next
    /// send, or the user removes the most-recently-attached one (Ctrl+R,
    /// falling through from `acp_pending_attachment` once that's empty —
    /// see `Engine::dispatch_ai_chat_event`). Not session-scoped — composed
    /// content, not agent state — but `Engine::ai_clear` drops it anyway,
    /// same reasoning as `acp_pending_attachment`.
    pub acp_manual_attachments: Vec<crate::core::acp::AcpManualAttachment>,
    /// `@symbol` mentions accepted from the AI panel's `@`-completion popup
    /// since the last send — a `Vec`, same "more than one can ride
    /// on the same prompt" reasoning as `acp_manual_attachments` above.
    /// Staged by `Engine::ai_mention_accept_selected`, drained by
    /// `Engine::acp_prompt_content_blocks` into `AcpSymbolMention::
    /// content_block` calls. Not session-scoped — composed content, not
    /// agent state — but `Engine::ai_clear` drops it anyway, same
    /// reasoning as the other pending-attachment fields.
    pub acp_pending_symbol_mentions: Vec<crate::core::acp::AcpSymbolMention>,
    /// In-flight `workspace/symbol` request id for `@symbol` mention
    /// completion — distinct from `lsp_pending_workspace_symbols`
    /// (the Command Center's own `#query` picker) so the AI panel's
    /// mention popup and an open picker can never clobber each other's
    /// in-flight request.
    pub lsp_pending_ai_mention_symbols: Option<i64>,
    /// The query [`Self::lsp_pending_ai_mention_symbols`]/`ai_mention_
    /// symbol_cache` currently corresponds to — `Engine::ai_mention_tick`
    /// only fires a fresh request when the trailing `@`-mention query
    /// actually changed, so a keystroke that doesn't touch it (a cursor
    /// move, an unrelated redraw) doesn't refire on every frame.
    pub ai_mention_symbol_query: String,
    /// Last `workspace/symbol` results for `@symbol` mention completion
    /// — `Engine::ai_mention_completions` filters this by the
    /// current query to build symbol candidates; `Engine::ai_mention_
    /// accept_selected` looks a chosen candidate back up here to stage its
    /// `AcpSymbolMention` (the response is the only place a symbol's line
    /// number lives — see that type's own doc).
    pub ai_mention_symbol_cache: Vec<crate::core::lsp::SymbolInfo>,
    /// One-shot "the sidebar band should take the keyboard" request,
    /// raised by a programmatic panel reveal that happens *inside*
    /// `Engine::handle_key` (currently only the AI panel's
    /// `acp_focus_ai_panel_for_keyboard`, i.e. Visual `<leader>ai` and
    /// `:{range}AI` with no message) and drained by
    /// `render::post_key_epilogue` into `PostKeyEpilogue::focus_sidebar`.
    ///
    /// Exists because TUI's `sidebar.has_focus` is a cached bool refreshed
    /// only by mouse/shell-event handlers, so such a reveal has no event of
    /// its own to hang the sync off; GTK re-derives focus from
    /// `Engine::sidebar_has_focus()` every keystroke and needs no help. It's
    /// a *request* rather than "whenever `ai_has_focus` is set" precisely so
    /// that later keypresses aren't swallowed by the panel — see
    /// `Engine::ai_attach_range`.
    pub sidebar_focus_requested: bool,
    /// The change-review surface: opened automatically when a tool call's
    /// content includes a `diff` block. Source-agnostic
    /// (`crate::core::review::ChangeReviewState`) — this field just holds
    /// whichever review is currently open, regardless of what fed it.
    /// Session-scoped: cleared on `ai_clear`/`AgentExited`, same as
    /// `acp_tool_calls`.
    pub change_review: Option<crate::core::review::ChangeReviewState>,
    /// The diff-pane rect (excludes the status footer)
    /// `render::paint_change_review_rung` last painted the current entry's
    /// `DiffView` into — ABSOLUTE, backend-native units, same "paint
    /// writes it, click routing reads it" convention as
    /// `command_line_rect`. Both backends' mouse-click arms resolve a
    /// click through `entry.view.layout(this_rect, line_height).hit_test`
    /// before calling `Engine::change_review_jump_to_hit`, so paint and
    /// hit-test can never disagree about geometry.
    pub change_review_diff_rect: std::cell::Cell<quadraui::Rect>,
    /// Which branch/base a still-open-or-since-closed [`Self::open_branch_review`]
    /// resolved — set when the review opens and left in place after the human
    /// closes the diff surface (`Esc`/`q`) to keep editing files, since that's
    /// when the provenance this field exists for matters most: nothing else on
    /// screen says "this workspace is the agent's branch checkout, not your own"
    /// once the diff view is gone. Read by `render::branch_review_provenance_line`
    /// (both backends' status chrome) and by [`Self::finalize_review_edits`],
    /// which refuses to push if the worktree has since moved off `branch`.
    /// Cleared only by opening a *different* branch review; a plain `Esc` out
    /// of the diff surface must not clear it.
    pub review_target: Option<crate::core::tool_client::BranchReviewTarget>,
    /// The board card id the currently (or most recently) open
    /// `change_review` was opened *for*, if any. Set by
    /// `Engine::open_review_card` right after a successful
    /// `open_branch_review`; always reset to `None` at the top of
    /// `Engine::open_change_review` so an ACP tool-call diff (which never
    /// goes through a board card) never inherits a stale id from an
    /// earlier board review. `Engine::start_review_verdict` reads this to
    /// know which card a reported verdict belongs to — a review with no
    /// card id (an ACP diff) simply has no verdict to report.
    pub review_card_id: Option<String>,
    /// The board card id the currently (or most recently) open `change_review`
    /// was opened *for*, if any. Set by `Engine::open_review_card` right after
    /// a successful `open_branch_review`; always reset to `None` at the top of
    /// `Engine::open_change_review` so an ACP tool-call diff (which never goes
    /// through a board card) never inherits a stale id from an earlier board
    /// review. `Engine::start_review_verdict` reads this to know which card a
    /// reported verdict belongs to — a review with no card id (an ACP diff)
    /// simply has no verdict to report.
    pub review_comment_target: Option<ReviewCommentTarget>,
    /// The [`crate::core::review::FindingsSerializer`] used to prefill a
    /// verdict-composer buffer's body from the current review's pinned
    /// comments — a plain function pointer, defaulting to
    /// [`crate::core::review::markdown_findings_serializer`]. Swappable
    /// (test setter below) so the findings layout stays pluggable rather than
    /// hardcoded to one provider's format.
    pub review_findings_serializer: crate::core::review::FindingsSerializer,
    /// Every file the in-flight ACP turn has written via `fs/write_text_file`,
    /// captured the first time each path is touched this turn. Rolled into a
    /// new [`crate::core::acp_turn::AcpTurnCheckpoint`] (pushed onto
    /// [`Self::acp_turn_checkpoints`]) and cleared once the turn ends
    /// (`AcpEvent::PromptStopped`, `crate::core::engine::acp_turn_ops`) — see
    /// that module for the write-hooking and end-of-turn wiring.
    pub acp_current_turn_entries: Vec<crate::core::acp_turn::AcpTurnFileEntry>,
    /// Completed turns' checkpoints, oldest first — each one a
    /// restore point `:AiRestore` can pick (`Engine::acp_restore_
    /// checkpoint`), and what `Engine::acp_open_turn_review` builds the
    /// turn-review surface from. Monotonically increasing `id`s
    /// ([`Self::acp_turn_checkpoint_counter`]) so a restore never collides
    /// with one dropped by an earlier restore.
    pub acp_turn_checkpoints: Vec<crate::core::acp_turn::AcpTurnCheckpoint>,
    /// The next id [`Self::acp_turn_checkpoints`] hands out — a plain
    /// counter, never reused even across a restore that drops checkpoints
    /// from the history, so an id a human might reference (a future `:AiRestore
    /// <id>` UI) never silently means two different turns over a session's
    /// lifetime.
    pub acp_turn_checkpoint_counter: usize,
    /// `Some(checkpoint_id)` while [`Self::change_review`] is showing a *turn*
    /// review rather than a proposal review (`diff` content blocks, not yet
    /// applied to disk) — the two need opposite `a`/`r` semantics in
    /// [`Self::handle_change_review_key`]: a turn review's files are already
    /// written, so "keep" is a no-op decision and "revert" must actually
    /// restore the pre-turn content, whereas a proposal review's "accept" is
    /// the one that writes and "reject" is the no-op. `None` for a proposal
    /// review, same as every other field here that's specific to one review
    /// flavour (`review_card_id`, `review_target`).
    pub turn_review_checkpoint_id: Option<usize>,

    // --- DAP (Debug Adapter Protocol) state ---
    /// Multi-adapter DAP coordinator. None until first debug session is started.
    pub dap_manager: Option<DapManager>,
    /// Thread ID of the currently stopped thread (set on Stopped event).
    pub dap_stopped_thread: Option<u64>,
    /// Per-file breakpoints: absolute file path → sorted list of 1-based line numbers.
    /// Per-file breakpoints: absolute file path → sorted list of breakpoint info.
    pub dap_breakpoints: HashMap<String, Vec<BreakpointInfo>>,
    /// Sequence number of the initialize request (used to detect its response).
    /// Needed because codelldb omits the `command` field from responses.
    pub dap_seq_initialize: Option<u64>,
    /// Sequence number of the launch request (used to detect session start).
    pub dap_seq_launch: Option<u64>,
    /// Current stopped location: (absolute_file_path, 1-based line number).
    /// Set when the adapter reports a Stopped event and stack trace is resolved.
    /// Cleared on Continued or Exited.
    pub dap_current_line: Option<(String, u64)>,
    /// Call-stack frames captured on the last Stopped event.
    /// Cleared on Continued or Exited.
    pub dap_stack_frames: Vec<StackFrame>,
    /// Variables in scope for the current stopped frame (populated after scopes response).
    pub dap_variables: Vec<DapVariable>,
    /// DAP output console: stdout/stderr from the debugged process + adapter messages.
    /// Capped at 1000 lines; new lines appended, oldest dropped from the front.
    pub dap_output_lines: Vec<String>,
    /// Carry buffer for incomplete ANSI escape sequences split across consecutive
    /// DAP output events.  The tail of one event may be `\x1b[38;2;` while the
    /// next event starts with `97;175;239m` — we prepend the carry so the combined
    /// string is stripped correctly.
    pub dap_ansi_carry: String,
    /// Index of the currently selected stack frame in the panel.
    pub dap_active_frame: usize,
    /// Set of variable-reference IDs that the user has expanded (to show child variables).
    pub dap_expanded_vars: HashSet<u64>,
    /// Child variables fetched for expanded entries; keyed by the parent variablesReference.
    pub dap_child_variables: HashMap<u64, Vec<DapVariable>>,
    /// Most-recent expression evaluation result (`:DapEval`), or `None`.
    pub dap_eval_result: Option<String>,
    /// Tracks what the last `variables` request was for:
    /// `0` = top-level scope (store result in `dap_variables`),
    /// non-zero = child expansion (store in `dap_child_variables[key]`).
    pub dap_pending_vars_ref: u64,
    /// Name of the primary scope (e.g. "Locals"). Empty when no scopes received yet.
    pub dap_primary_scope_name: String,
    /// variablesReference for the primary scope. 0 when no scopes received yet.
    /// Used to render the scope header and to skip re-fetch on toggle.
    pub dap_primary_scope_ref: u64,
    /// Additional scope groups beyond the primary "Locals" scope.
    /// Each entry is (scope_name, variablesReference). Shown as expandable
    /// groups at the bottom of the Variables section.
    pub dap_scope_groups: Vec<(String, u64)>,
    /// Which section of the debug sidebar is currently selected.
    pub dap_sidebar_section: DebugSidebarSection,
    /// Selected item index within the active sidebar section.
    pub dap_sidebar_selected: usize,
    /// Per-section scroll offset (top visible item index) for [Variables, Watch, CallStack, Breakpoints].
    pub dap_sidebar_scroll: [usize; 4],
    /// Per-section allocated heights in content rows (excluding header).
    /// Computed by backends and stored for ensure_visible calculations.
    pub dap_sidebar_section_heights: [u16; 4],
    /// Hit regions for the debug sidebar's title + action-button chrome
    /// (`SidebarPanelChrome::StatusBars`, quadraui's `StatusBars`), in whatever
    /// absolute space the frame's `SidebarPanelBody::render_with` call painted
    /// them into (TUI cells, GTK pixels) — straight from
    /// `SidebarPanelBodyLayout::status_bar_hit_regions`, not re-derived. Paint
    /// fills (`render::debug_sidebar_chrome`'s two callers); click reads via
    /// `render::dap_sidebar_action_click_at` (paint↔click pattern: previously
    /// GTK also cached a separate bar-local `StatusBarLayout` plus its own
    /// `action_rect` to translate into it — two independently-derived values
    /// for the same geometry, which let paint and click disagree).
    pub dap_sidebar_action_hits: std::cell::RefCell<Vec<(quadraui::Rect, quadraui::StatusBarHit)>>,
    /// Forward-indexed scroll offset for the debug output panel (0 = top/oldest).
    pub debug_output_scroll: usize,
    /// When true, debug output auto-scrolls to show newest lines.
    pub debug_output_auto_scroll: bool,
    /// Scroll surfaces registered at paint time for `dispatch_scroll`.
    /// Cleared at the start of each frame.
    pub scroll_surfaces: std::cell::RefCell<Vec<quadraui::ScrollSurface>>,
    /// Per-window text viewport columns computed at paint time by
    /// `build_screen_layout`. `ensure_cursor_visible` reads this
    /// instead of the stale `view.viewport_cols` for horizontal scroll.
    pub paint_viewport_cols: std::cell::RefCell<HashMap<WindowId, usize>>,
    /// Watch expressions added by the user (`:DapWatch <expr>`).
    pub dap_watch_expressions: Vec<String>,
    /// Evaluated values for each watch expression (parallel vec; `None` = not yet evaluated).
    pub dap_watch_values: Vec<Option<String>>,
    /// Debug configurations parsed from `.vscode/launch.json`, or generated.
    pub dap_launch_configs: Vec<LaunchConfig>,
    /// Index into `dap_launch_configs` that will be used on the next F5.
    pub dap_selected_launch_config: usize,
    /// Which panel is shown in the shared bottom area (Terminal or Debug Output).
    pub bottom_panel_kind: BottomPanelKind,
    /// Cached hit regions from the last paint of the bottom panel tab bar.
    /// Written at paint time by both backends; read by click handlers.
    pub bottom_tab_bar_hits: std::cell::RefCell<Option<BottomTabStripHits>>,
    /// Cached hit data from the last paint of the terminal toolbar (find bar
    /// or tab strip). Written at paint time; read by `resolve_terminal_toolbar_click`.
    pub terminal_toolbar_hits: std::cell::RefCell<Option<TerminalToolbarHits>>,
    /// Cached vertical geometry of the bottom panel from the last paint.
    /// Written at paint time by both backends; read by `resolve_bottom_panel_zone`
    /// so click handlers don't recompute the snapped panel top.
    pub bottom_panel_geometry: std::cell::RefCell<Option<BottomPanelGeometry>>,
    /// Cached terminal split layout from the last paint. Written at paint
    /// time; read by click handlers via `handle_terminal_split_click`.
    pub terminal_split_layout: std::cell::RefCell<Option<quadraui::TerminalSplitLayout>>,
    /// Cached layout from the last paint of the command center (nav arrows + search box).
    /// Written at paint time; read by click handlers.
    pub command_center_layout: std::cell::RefCell<Option<quadraui::CommandCenterLayout>>,
    /// Cached toast-stack layout from the last paint. Written at
    /// paint time; click handlers use it to dispatch dismiss-`×` /
    /// action-button taps via `handle_toast_hit`.
    pub toast_layout: std::cell::RefCell<Option<quadraui::ToastStackLayout>>,
    /// Launch arguments stored between `initialize` send and response receipt.
    /// We defer `launch`/`attach` until the adapter confirms `initialize` to avoid a race
    /// where codelldb processes both requests concurrently and reads arguments
    /// from an uninitialised state (causing program="" / "(empty)" errors).
    /// Tuple: (request_type, args) where request_type is "launch" or "attach".
    pub dap_pending_launch: Option<(String, serde_json::Value)>,
    /// True while the bottom panel should be visible regardless of terminal state.
    /// Set when a debug session starts; keeps the Debug Output tab accessible
    /// even if the user never opened a terminal.
    pub bottom_panel_open: bool,
    /// One-shot flag: backends consume this to auto-switch to the Debug sidebar.
    pub dap_wants_sidebar: bool,
    /// Maps DAP evaluate request seq → watch expression index for watch eval tracking.
    pub dap_pending_watch_seqs: HashMap<u64, usize>,
    /// True after the preLaunchTask has completed successfully; prevents re-running on retry.
    pub dap_pre_launch_done: bool,
    /// Language to resume `dap_start_debug()` with after preLaunchTask completes.
    pub dap_deferred_lang: Option<String>,

    // --- Integrated terminal ---
    /// All open terminal sessions (PTY + VT100 parser, via quadraui primitive). Empty until first open.
    pub terminal_panes: Vec<TerminalSlot>,
    /// Pending install context for the next `terminal_run_command()` call.
    pub pending_install_context: Option<InstallContext>,
    /// Command that should be run in a visible terminal pane (set by ext_install).
    /// Consumed by the UI layer on the next event loop iteration.
    pub pending_terminal_command: Option<String>,
    /// Index of the currently active terminal pane.
    pub terminal_active: usize,
    /// Whether the terminal panel is visible.
    pub terminal_open: bool,
    /// Whether the terminal panel has keyboard focus.
    pub terminal_has_focus: bool,
    /// Whether the inline find bar is active in the terminal panel.
    pub terminal_find_active: bool,
    /// Current search query in the terminal find bar.
    pub terminal_find_query: String,
    /// Index of the currently highlighted match (wraps via modulo in render).
    pub terminal_find_selected: usize,
    /// (required_scroll_offset, row, col) of each match across all accessible history.
    /// Sorted oldest-to-newest (highest offset first, then top-to-bottom).
    pub terminal_find_matches: Vec<(usize, u16, u16)>,
    /// Whether the terminal panel is in horizontal split view (two panes side-by-side).
    /// When true, pane[0] is left and pane[1] is right; `terminal_active` is 0 or 1.
    pub terminal_split: bool,
    /// Visual column width of the left pane during a split-divider drag resize.
    /// Zero means "use the pane's actual PTY column count".
    /// Set by `terminal_split_set_drag_cols`; cleared by `terminal_split_finalize_drag`.
    pub terminal_split_left_cols: u16,
    /// Whether the terminal panel is maximized (covers full editor area).
    /// Transient — not persisted across restarts. When set, backends
    /// compute the effective panel height from current window dimensions
    /// each frame via [`Engine::effective_terminal_panel_rows`], so window
    /// resizes are handled automatically without re-triggering maximize.
    pub terminal_maximized: bool,

    // --- Special marks (for '', '., '<, '>) ---
    /// Position before last jump (for '' and `` marks).
    pub last_jump_pos: Option<(usize, usize)>,
    /// Position of last buffer edit (for '. and `. marks).
    pub last_edit_pos: Option<(usize, usize)>,
    /// Position where cursor was when last leaving Insert mode (for `gi`,
    /// and for the `^`/`` `^ `` mark — `:h '^`).
    pub last_insert_pos: Option<(usize, usize)>,
    /// Start of the most recent `>>`/`<<`-style line-shift change (for `'[`
    /// / `` `[ ``). Narrower than real Vim's `[`/`]` (which track every
    /// change/yank/paste — `` `] `` after yank is a tracked, separate
    /// deviation), but covers the shift-command case.
    pub(crate) last_change_start: Option<(usize, usize)>,
    /// End of the most recent `>>`/`<<`-style line-shift change (for `']` /
    /// `` `] ``). See `last_change_start`.
    pub(crate) last_change_end: Option<(usize, usize)>,
    /// Start of last visual selection (for '< and `< marks).
    pub visual_mark_start: Option<(usize, usize)>,
    /// End of last visual selection (for '> and `> marks).
    pub visual_mark_end: Option<(usize, usize)>,
    /// Global marks A-Z: char -> (optional file path, line, col).
    pub global_marks: HashMap<char, (Option<PathBuf>, usize, usize)>,

    // --- gv state (reselect last visual) ---
    /// Visual anchor saved when leaving visual mode (for gv).
    pub last_visual_anchor: Option<Cursor>,
    /// Cursor position saved when leaving visual mode (for gv).
    pub last_visual_cursor: Option<Cursor>,
    /// Visual mode saved when leaving visual mode (for gv).
    pub last_visual_mode: Mode,
    /// One-shot: the last Visual operator already set
    /// `last_visual_anchor`/`last_visual_cursor` itself, so `handle_key`'s
    /// generic "record the selection on leaving Visual mode" hook must not
    /// overwrite them.
    ///
    /// Vim collapses `'<`/`'>` onto the start of a Visual **delete**, so `gv`
    /// afterwards reselects a single character/line, not the original extent.
    pub(crate) last_visual_locked: bool,

    // --- Change list (g; / g,) ---
    /// List of (line, col) positions where buffer changes occurred. Max 100.
    pub change_list: Vec<(usize, usize)>,
    /// Index into change_list for g;/g, navigation (points past end when at newest).
    pub change_list_pos: usize,

    // --- Last inserted text (". register) ---
    /// Text typed during the last Insert mode session (for ". register).
    pub last_inserted_text: String,

    // --- Last ex command (@:) ---
    /// Last executed ex command (for @: repeat).
    pub last_ex_command: Option<String>,

    /// Set by `:undojoin`: the undo-tree `seq` to fold the *next*
    /// committed undo group back into, so the change `:undojoin` precedes
    /// and the one that follows it undo as a single `u`. Consumed (cleared)
    /// by the next `Engine::finish_undo_group` call, whether or not it
    /// actually commits anything.
    pub pending_undojoin: Option<usize>,

    // --- Last substitute (&) ---
    /// Last substitute (pattern, replacement, flags) for & repeat.
    pub last_substitute: Option<(String, String, String)>,
    /// Last *expanded* `:s` replacement string. `~` in a later replacement and
    /// `~` in a later pattern both expand to this (`:h sub-replace-special`).
    pub last_sub_replacement: String,

    // --- Yank highlight (transient visual feedback) ---
    /// Region to highlight briefly after a yank operation: (start, end, is_linewise).
    /// Cleared by the UI backend after ~200 ms.
    pub yank_highlight: Option<(Cursor, Cursor, bool)>,

    /// Matching bracket position (line, col) when cursor is on a bracket char.
    /// Updated at the end of `handle_key()`.
    pub bracket_match: Option<(usize, usize)>,

    /// `'showmatch'`: the (line, col) of the opening bracket a just-typed
    /// closing bracket in Insert mode matched, while the momentary "flash" is
    /// active. Deliberately never moves `view.cursor` — Vim's own `'showmatch'`
    /// is a *display* trick (it repaints the cursor over the match, waits, then
    /// repaints it back) that does not touch where the next typed character
    /// lands; representing that as a display-only cursor move would need a real
    /// timer, so this is a transient side channel instead — analogous to
    /// `yank_highlight` above. Set by `Engine::handle_insert_key` when a
    /// closing `)`/`]`/`}` has a match; cleared at the very top of the same
    /// fn on the *next* key, so a test can observe it True for exactly the one
    /// key that triggered it. Painted by `build_rendered_window` in
    /// `render.rs`, which folds this into `bracket_match_positions` (the same
    /// `bracket_match_bg`-themed channel `bracket_match` above already used)
    /// whenever `'showmatch'` is on — so this is user-visible, not just engine
    /// state.
    pub showmatch_flash: Option<(usize, usize)>,

    // --- Insert mode Ctrl+r pending ---
    /// When true, the next keypress in Insert (or Replace) mode inserts a register's content.
    pub insert_ctrl_r_pending: bool,
    pub insert_ctrl_g_pending: bool,
    /// `<C-k>` digraph entry (`:h digraphs`). `None` when not entering a
    /// digraph; `Some(None)` right after `<C-k>` itself (waiting for the first
    /// of the two digraph characters); `Some(Some(c1))` after the first
    /// character has been typed (waiting for the second).
    pub insert_ctrl_k_pending: Option<Option<char>>,
    /// `<C-x>` completion submode (`:h i_CTRL-X`): true right after `<C-x>`
    /// while waiting for the sub-mode selector key (`<C-x><C-n>`/`<C-x><C-f>`/etc).
    pub insert_ctrl_x_pending: bool,
    /// User-defined digraphs added via `:digraph {char1}{char2} {number}`
    /// (`:h digraph-usage`). Consulted before the builtin table so a user
    /// override wins; keyed in the order the two characters were typed.
    pub custom_digraphs: HashMap<(char, char), char>,
    /// When true, after one Normal-mode command, auto-return to Insert mode (Ctrl-O).
    pub insert_ctrl_o_active: bool,
    /// Column of the `'backspace'` `"start"` / Ctrl-U boundary (`:h i_CTRL-U`,
    /// `:h 'backspace'`'s `"start"` token). Set when Insert mode is entered,
    /// then **re-anchored to the cursor's new position by
    /// `split_insert_undo_group`** every time an insert-mode cursor-movement
    /// key (arrow/Home/End) fires — mirroring real Vim's `stop_arrow()`, which
    /// resets `Insstart` on exactly those keys. This is why it is *not* simply
    /// "where insert mode was entered" after the first cursor move.
    pub insert_enter_col: usize,
    /// Line counterpart to `insert_enter_col` — `insert_enter_col` alone
    /// can't tell "BackSpace is about to delete text that predates this
    /// Insert session" from "the cursor moved to a different line since"
    /// (e.g. after `<CR>`, or after an arrow key re-anchored both fields to
    /// a pre-existing line); this pairs with it so the `"start"` gate only
    /// fires relative to the *current* anchor line, which moves with
    /// `insert_enter_col` (see there for when).
    pub insert_enter_line: usize,
    /// Line index of a freshly created, still-untouched autoindent-only line
    /// (`:h 'autoindent'`), or `None`. Set when `<CR>`/`o`/`O` create a line
    /// whose only content is the copied indent; cleared by any key other
    /// than `<BS>`/`<C-d>` (which the docs specifically exempt). Consulted by
    /// `<CR>`/`<Esc>` to decide whether to delete that indent again.
    pub insert_indent_only_line: Option<usize>,
    /// The character of the *previous* key pressed in Insert mode, or `None`
    /// if that key was not a plain character (a ctrl combo, `<BS>`, an arrow
    /// key, …) or Insert mode was only just entered. This mirrors Vim's
    /// `lastc` in `edit()`, which exists for exactly one feature:
    /// `:h i_0_CTRL-D` / `:h i_^_CTRL-D` key off *what you typed last*, not
    /// off what happens to sit in the buffer before the cursor.
    pub insert_last_key_char: Option<char>,
    /// When true, next keypress in Insert mode is inserted literally (Ctrl-V).
    pub insert_ctrl_v_pending: bool,
    /// Active `<C-v>{digits}` numeric character entry (`:h i_CTRL-V_digit`):
    /// `(base, max_digits, digits_so_far, accumulated_value)`. `None` when no
    /// numeric sequence is in progress.
    pub insert_ctrl_v_numeric: Option<(u32, u32, u32, u32)>,
    /// "Want" column for consecutive `<Down>`/`<Up>` in Insert mode: a run of
    /// vertical moves remembers the column the run started at, so stepping
    /// through a short intermediate line and back onto a long one restores
    /// the original column instead of sticking to the short line's length.
    /// Cleared by any other key.
    pub insert_vertical_want_col: Option<usize>,
    /// Stores visual block insert/append info:
    /// `(start_line, end_line, col, is_append, virtual_end, left_col)`.
    /// On Escape from Insert, apply insert_text_buffer to all block lines.
    ///
    /// `virtual_end` = true when the block was started with `$`: the insert column
    /// for each line is that line's own end, not the captured `col`.
    /// `park_col` is `Some(block left edge)` for `I`/`A`, where Vim leaves the
    /// cursor on the block's own left column — which for `A` is *not* `col`.
    /// It is `None` for a blockwise `c`, which leaves the cursor after the
    /// typed text like any other insert.
    pub visual_block_insert_info: Option<(usize, usize, usize, bool, bool, Option<usize>)>,
    /// Count for o/O repeat: when >1, Escape from insert repeats the typed text
    /// on additional new lines (Vim behavior for 3oXX<Esc>).
    pub insert_open_count: usize,
    /// The autoindent `o`/`O` copied onto its new line, so a count-repeat
    /// (`2ox<Esc>`) can prepend the same indent to each additional repeated
    /// line instead of just the typed text.
    pub insert_open_indent: String,
    /// Count for i/a/I/A repeat: when >1, Escape from insert repeats the
    /// typed text in place (Vim behavior for 3ihello<Esc>).
    pub insert_repeat_count: usize,
    /// Force motion mode: 'v' = charwise, 'V' = linewise.
    /// Set by pressing v/V/CTRL-V while an operator is pending (e.g., dVj).
    pub force_motion_mode: Option<char>,

    // --- Extension system ---
    /// Which extensions are installed / dismissed (persisted to extensions.json).
    pub extension_state: ExtensionState,
    /// Extensions for which an install prompt was shown this session (avoids re-prompting).
    pub prompted_extensions: HashSet<String>,

    // --- Extension registry (remote) ---
    /// Fetched remote registry entries (None until first :ExtRefresh or sidebar open).
    pub ext_registry: Option<Vec<extensions::ExtensionManifest>>,
    /// True while the background registry fetch thread is running.
    pub ext_registry_fetching: bool,
    /// Channel for receiving the registry fetch result from the background thread.
    pub ext_registry_rx:
        Option<std::sync::mpsc::Receiver<Option<Vec<extensions::ExtensionManifest>>>>,
    /// True when the in-flight fetch armed by [`Self::ext_registry_rx`] was
    /// started by [`Self::ext_refresh_quiet`] (startup's automatic, no
    /// user-visible-change refresh) rather than [`Self::ext_refresh`] (an
    /// explicit, user-initiated one — opening the Extensions panel, the
    /// panel's own refresh key, or `:ExtRefresh`). `poll_ext_registry` consults
    /// this to decide whether to surface a status message: the startup fetch is
    /// unconditional, backgrounded, and its own completion time is bounded only
    /// by `registry::fetch_registry`'s `curl --max-time 15` — i.e. it can land
    /// anywhere from under a second to ~15s after the first frame paints,
    /// entirely outside the user's control. Surfacing a status message for it,
    /// however briefly, breaks the "perfectly silent once idle" contract.
    /// An explicit, user-requested refresh is the opposite case: the user just
    /// took an action and is watching for its result, so staying silent there
    /// would be the bug.
    pub(crate) ext_registry_quiet: bool,

    /// Channel for the background README fetch kicked off by
    /// [`Self::ext_show_readme_or_fetch_async`]. `None` when no fetch is in
    /// flight. Draining it is [`Self::poll_ext_readme`]'s job — wired into
    /// [`Self::poll_idle`] alongside every other background-task receiver on
    /// this struct (`ext_registry_rx`, `tool_acquire_tasks`, ...). This exists
    /// because `registry::fetch_readme` shells out to `curl --max-time 10`:
    /// calling it inline on the key-dispatch path froze the whole UI thread —
    /// no repaint, no cursor blink, nothing — for up to 10 seconds on every
    /// README fetch (the "i" key looking like a no-op was really "blocked
    /// until the subprocess returns, then finally repainting").
    pub(crate) ext_readme_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    /// The extension name the in-flight [`Self::ext_readme_rx`] fetch is
    /// for — used by [`Self::poll_ext_readme`] to build its "no README
    /// available" fallback message once the fetch resolves to `None`.
    pub(crate) ext_readme_pending_name: String,
    /// The display name (title) to open the markdown preview tab under
    /// once [`Self::ext_readme_rx`] resolves to `Some(content)`.
    pub(crate) ext_readme_pending_display: String,
    /// Whether [`Self::poll_ext_readme`] should set a "no README
    /// available" message if the in-flight fetch resolves to `None` — see
    /// [`Self::ext_show_readme_or_fetch_async`]'s doc for why its two call
    /// sites disagree on this.
    pub(crate) ext_readme_show_missing_message: bool,

    /// One completion signal per in-flight background script-download thread
    /// spawned by [`Self::ext_install_from_registry_with_runtime_check`]. Each
    /// `()` sent means that install's scripts have finished landing on disk (or
    /// failed — errors are still discarded); [`Self::poll_ext_scripts`] drains
    /// every ready receiver and reloads plugins so the newly-extracted Lua
    /// becomes active in the *installing* session rather than only on the next
    /// launch. A `Vec` rather than a single `Option` because a second `i` press
    /// can start a second install (different extension) while the first's
    /// download is still in flight — a single slot would silently drop that
    /// first completion's reload the moment it's overwritten.
    pub(crate) ext_scripts_fetch_rx: Vec<std::sync::mpsc::Receiver<()>>,

    // --- Native tool acquisition -----------
    /// In-flight background acquisitions (`tool_acquire::acquire_and_install`),
    /// keyed by the same `install_key` scheme `lsp_installing` uses (e.g.
    /// `"ext:{ext}:lsp"`, `"dap:{adapter}"`) so an LSP leg and a DAP leg of
    /// the same `:ExtInstall` can run concurrently without clobbering each
    /// other — mirrors `async_shell_tasks`'s `HashMap<String, Receiver<_>>`
    /// pattern (`plugins.rs`).
    pub(crate) tool_acquire_tasks:
        HashMap<String, std::sync::mpsc::Receiver<lsp_ops::ToolAcquireOutcome>>,
    /// Per-extension status-text accumulator for those acquisitions, keyed
    /// by extension name. Keeps a leg that finishes in a *later* tick from
    /// erasing the status text of one that finished earlier — see
    /// `lsp_ops::ToolAcquireGroup`.
    pub(crate) tool_acquire_groups: HashMap<String, lsp_ops::ToolAcquireGroup>,

    // --- Extensions sidebar state ---
    /// The extensions panel's quadraui `Sidebar` (Installed, Available) —
    /// selection, scroll, keyboard nav and mouse handling, in WholePanel
    /// scroll mode, through `render::SidebarHost`.
    pub ext_sidebar: std::rc::Rc<std::cell::RefCell<crate::render::SidebarHost>>,
    /// Cached body rect from last render frame — used by handle() in
    /// event dispatch to pass the same rect that render() used.
    pub ext_sidebar_body_rect: std::cell::Cell<quadraui::Rect>,
    /// Whether the Extensions sidebar panel has keyboard focus.
    pub ext_sidebar_has_focus: bool,
    /// Flat selection index across installed + available items.
    pub ext_sidebar_selected: usize,
    /// Filter query typed in the sidebar search box.
    pub ext_sidebar_query: String,
    /// Which sections are expanded: [installed, available].
    pub ext_sidebar_sections_expanded: [bool; 2],
    /// Whether the sidebar search input field is active.
    pub ext_sidebar_input_active: bool,
    /// Vertical scroll offset of the Extensions panel content, in
    /// main-axis units (cells for TUI, pixels for GTK). Drives
    /// `MultiSectionView::panel_scroll` in `WholePanel` mode.
    /// Cleared on session start.
    pub ext_sidebar_panel_scroll: f32,
    /// Cache of the most recent rendered body height (cells for TUI,
    /// Extension name pending removal (set when the remove-confirmation dialog opens).
    pub pending_ext_remove: Option<String>,

    /// Pending git remote operation awaiting SSH passphrase from dialog.
    /// Holds `"push"`, `"pull"`, or `"fetch"`.
    pub pending_git_remote_op: Option<String>,
    /// Pending discard operation awaiting dialog confirmation.
    /// `Some(path)` for a single file, `Some("")` for discard-all.
    pub pending_sc_discard: Option<String>,

    // --- Board panel state ---
    //
    // Generic host for the shared `quadraui::Board` component — sourced from
    // whatever provider an extension declares via the seam
    // (`ExtensionManifest::board`). No coordinator (or any other specific
    // provider) vocabulary lives here; see `crate::core::tool_client`'s
    // module doc.
    /// Whether the Board panel has keyboard focus.
    pub board_has_focus: bool,
    /// The last successfully fetched board, or `None` before the first
    /// fetch completes (or when no provider is configured at all).
    /// Host-owned thereafter — `Engine::apply_board_action` mutates
    /// selection/scroll fields on it directly, the same way `BoardApp`
    /// does in quadraui's own reference example.
    pub board_model: Option<quadraui::BoardModel>,
    /// User-facing message from the last failed fetch, if any. Cleared on
    /// the next successful fetch. `None` with `board_model: None` and a
    /// configured provider means a fetch is in flight or hasn't started
    /// yet; `None` with no provider configured is the panel's normal
    /// "nothing to show" state, not an error.
    pub board_error: Option<String>,
    /// True while a background refresh thread is running.
    pub board_fetching: bool,
    /// Channel for receiving the background refresh's result.
    pub board_rx: Option<
        std::sync::mpsc::Receiver<
            Result<quadraui::BoardModel, crate::core::tool_client::ToolError>,
        >,
    >,
    /// When the last refresh was *started* (fetch-in-flight or completed) —
    /// drives the provider's declared `poll_interval_secs` cadence in
    /// [`Self::tick_board`]. `None` means "never fetched", which always
    /// counts as due.
    pub board_last_refresh: Option<std::time::Instant>,
    /// When the provider's opt-in `tick_command` (the "freshness" nudge)
    /// last ran — drives `BoardProviderConfig::tick_interval_secs`'s cadence in
    /// `Engine::tick_board_provider_freshness`. Independent of
    /// `board_last_refresh`: this fires whether or not the Board panel is
    /// currently visible, gated only on `Settings::board_tick_enabled`.
    pub board_last_tick: Option<std::time::Instant>,
    /// Cached layout from the last paint, used for click hit-testing
    /// (`quadraui::BoardLayout::hit_test`) — the same "paint caches, click
    /// reads" pattern as `explorer_tree_rect` / `ext_panel_tree_layout`.
    pub board_layout: std::cell::RefCell<Option<quadraui::BoardLayout>>,
    /// The [`crate::core::tool_client::ToolClient`] used to run the provider's
    /// `refresh_command`. Real subprocess by default; test-swappable via
    /// [`Self::set_board_client_for_test`] so every consumer is testable with
    /// no provider binary installed anywhere.
    pub(crate) board_client: std::sync::Arc<dyn crate::core::tool_client::ToolClient>,
    /// A provider-declared board action awaiting confirmation — set
    /// by `Engine::run_board_action_by_name` when the action's `confirm`
    /// flag is set, consumed by `process_dialog_result`'s
    /// `"confirm_board_action"` arm.
    pub pending_board_action: Option<PendingBoardAction>,
    /// True while a dispatched board action's background subprocess is running
    /// — `Engine::dispatch_board_action_command` refuses to start a second one
    /// concurrently (metered actions shouldn't stack).
    pub board_action_running: bool,
    /// Channel for receiving a dispatched board action's result: the
    /// action's display label (captured at dispatch time, so the result
    /// message reads correctly even if the board refreshes out from under
    /// it) paired with its raw stdout on success. Polled by
    /// `Engine::poll_board_action`.
    pub board_action_rx: Option<std::sync::mpsc::Receiver<board_ops::BoardActionResult>>,

    // --- Provider document buffers (Phase 1) ---
    //
    // Author/refine a provider's documents as real markdown buffers — sourced
    // from whatever provider an extension declares via the seam
    // (`ExtensionManifest::document`). No coordinator vocabulary lives here;
    // see `crate::core::tool_client`'s module doc.
    /// The [`crate::core::tool_client::ToolClient`] used to run the
    /// document provider's read/write/follow-up commands. Real subprocess
    /// by default; test-swappable via
    /// [`Self::set_document_client_for_test`].
    pub(crate) document_client: std::sync::Arc<dyn crate::core::tool_client::ToolClient>,

    // --- Settings sidebar panel state ---
    /// Whether the Settings sidebar panel has keyboard focus.
    pub settings_has_focus: bool,
    /// Flat selection index into visible settings rows.
    pub settings_selected: usize,
    /// Scroll offset for the settings panel content.
    pub settings_scroll_top: usize,
    /// Form scroll/scrollbar controller for the settings panel.
    pub settings_form_controller: std::cell::RefCell<crate::render::FormHost>,
    /// Cached content rect from the last render frame — the same rect
    /// `render_settings_panel` (TUI) / the GTK `PANEL_SETTINGS` arm passed to
    /// `FormHost::paint`. Hit-testing must reuse this exact
    /// rect (mirrors `explorer_tree_rect` / `dap_sidebar_body_rect`) rather
    /// than re-deriving it by hand — a hand-derived `y = 2` TUI rect can drift
    /// from the real painted origin when the menu bar (or any other chrome above
    /// the sidebar) shifts it.
    pub settings_form_rect: std::cell::Cell<quadraui::Rect>,
    /// When true, the settings panel renders as a centered modal overlay
    /// instead of inside the sidebar.
    pub settings_modal_open: bool,
    /// Search/filter query typed in the settings panel.
    pub settings_query: String,
    /// Whether the search input is active (user typing a filter).
    pub settings_input_active: bool,
    /// Index into SETTING_DEFS being edited inline (for string/int fields).
    pub settings_editing: Option<usize>,
    /// Buffer for inline string/int editing.
    pub settings_edit_buf: String,
    /// Per-category collapsed state.
    pub settings_collapsed: Vec<bool>,
    /// Per-extension settings: ext_name → { key → value }.
    pub ext_settings: HashMap<String, HashMap<String, String>>,
    /// Per-extension-category collapsed state in the Settings sidebar.
    pub ext_settings_collapsed: HashMap<String, bool>,
    /// When editing an extension setting inline: `(ext_name, key)`.
    pub ext_settings_editing: Option<(String, String)>,

    // --- Virtual text / line annotations ---
    /// Inline annotation text indexed by 0-based buffer line number.
    /// Cleared when the active buffer changes.
    pub line_annotations: HashMap<usize, String>,
    /// Whether current `line_annotations` are blame-sourced (enables rich hover).
    pub blame_annotations_active: bool,
    /// Receiver for async blame results (background thread).
    blame_rx: Option<std::sync::mpsc::Receiver<Vec<crate::core::git::BlameInfo>>>,

    /// Namespaced extmarks, named highlight groups, virtual text and signs
    /// registered through `vimcode.decor.*`. Lives alongside `line_annotations`
    /// rather than replacing it — `annotate_line`/`clear_annotations` keep
    /// their existing, unchanged implementation; this is the new, richer
    /// mechanism plugins reach for `set_mark` onward. See
    /// [`crate::core::buffer::DecorState`].
    pub decor: crate::core::buffer::DecorState,

    // --- Async shell tasks (plugin background commands) ---
    /// Background shell tasks spawned by plugins via `vimcode.async_shell()`.
    /// Keyed by callback_event name (last-writer-wins: new request replaces
    /// old). Built on the same [`execute::spawn_piped`]/[`execute::
    /// PluginSpawnEvent`] core `vimcode.loop.spawn` uses — the
    /// stdout chunks are accumulated here until `Exit` arrives, matching
    /// `async_shell`'s frozen "deliver the whole output at exit" contract,
    /// rather than streamed to Lua per chunk the way `loop.spawn` streams.
    async_shell_tasks: HashMap<String, execute::AsyncShellTask>,
    /// Last known exit code per `async_shell` callback_event, read by
    /// `vimcode.async_shell_exit_code(event)`. `None` inside the map means
    /// the process was killed/errored without a code (e.g. a signal death);
    /// absent means no result has landed yet for that event.
    pub(crate) async_shell_last_exit: HashMap<String, Option<i32>>,
    /// Insertion-order FIFO of `async_shell_last_exit`'s keys, so that map
    /// can be bounded (`Engine::record_async_shell_exit`) instead of growing
    /// for the life of the session when a plugin uses a unique/dynamic
    /// callback_event name per `async_shell` call.
    async_shell_last_exit_order: VecDeque<String>,

    // --- Plugin loop API: timers/schedule/defer/spawn -----------
    /// Live `vimcode.loop.timer`/`vimcode.schedule`/`vimcode.defer`
    /// registrations, keyed by the id `PluginManager::register_timer_
    /// callback` handed out. Polled from `poll_idle` via
    /// [`Self::poll_plugin_timers`].
    plugin_timers: HashMap<u64, PluginTimerEntry>,
    /// Monotonic counter for `PluginTimerEntry::seq`, breaking ties between
    /// timers/schedules due at the same instant so `schedule(a); schedule(b)`
    /// always fires `a` before `b` — a plain `HashMap` iteration order gives
    /// no such guarantee.
    plugin_timer_seq: u64,
    /// Live `vimcode.loop.spawn` child processes, keyed by the id
    /// `PluginManager::register_spawn_callbacks` handed out. Polled from
    /// `poll_idle` via [`Self::poll_plugin_spawns`].
    plugin_spawns: HashMap<u64, execute::PluginSpawnHandle>,
    /// Live `vimcode.picker.open` handles, keyed by the id
    /// `PluginManager::register_picker` handed out — `PickerSource::
    /// Custom("plugin:<id>")` names the same id. `Weak` for the same
    /// unload-detection reason as `PluginTimerEntry::manager`: when
    /// `Engine::set_plugin_manager` replaces the manager, `Self::
    /// reap_stale_plugin_timers_and_spawns` closes any of these whose
    /// `upgrade()` now fails.
    plugin_pickers: HashMap<u64, std::rc::Weak<plugin::PluginManager>>,
    /// Live `vimcode.terminal.open` handles, keyed by the id
    /// `PluginManager::register_terminal_callbacks` handed out — same id as
    /// the `handle_id` stored on the pane's `TerminalSlot::ext_terminal`.
    /// `Weak` for the same unload-detection reason as `plugin_pickers`:
    /// when `Engine::set_plugin_manager` replaces the manager, `Self::
    /// reap_stale_plugin_timers_and_spawns` closes any of these panes whose
    /// `upgrade()` now fails ("closing the extension closes its
    /// terminals"). There is no separate handle struct here (unlike
    /// `plugin_spawns`) — the actual resource is the `TerminalSlot` already
    /// tracked in `terminal_panes`, found back by matching `handle_id`.
    plugin_terminals: HashMap<u64, std::rc::Weak<plugin::PluginManager>>,
    /// Live `vimcode.http.request` handles, keyed by the id
    /// `PluginManager::register_http_callback` handed out. Polled from
    /// `poll_idle` via [`Self::poll_plugin_http`]. Same "spawn a background
    /// worker, deliver the result through `poll_idle`'s `mpsc` drain" shape
    /// as `plugin_spawns` — the worker here runs a single `curl` child
    /// (`execute::spawn_http_request`) instead of a streamed one, and
    /// delivers exactly one `HttpResult` instead of a stream of events.
    plugin_http_requests: HashMap<u64, execute::PluginHttpHandle>,
    /// Live `vimcode.fs.walk`/`vimcode.fs.grep` handles, keyed by the
    /// id `PluginManager::register_fs_callbacks` handed out. Polled from
    /// `poll_idle` via [`Self::poll_plugin_fs`]. Same "background worker,
    /// deliver through `poll_idle`'s `mpsc` drain" shape as `plugin_spawns`/
    /// `plugin_http_requests` — the worker here is a plain `ignore`-crate
    /// walk/grep (`project_search::walk_project_streaming`/
    /// `grep_project_streaming`), not a child process, so there is no
    /// `Child` to kill on cancel — just an `AtomicBool` the walk checks
    /// between entries.
    ///
    /// Dropping `Engine` itself doesn't set that `AtomicBool`: this map (like
    /// `plugin_spawns`/`plugin_http_requests` above) simply goes away, so an
    /// in-flight background walk/grep thread keeps running to completion
    /// detached, with nothing left to deliver its results to. Harmless at
    /// process exit and consistent with the other two handle maps' existing
    /// behaviour; only `plugin_api_fs_cancel`/plugin-unload stop a walk early
    plugin_fs_ops: HashMap<u64, fs_api::PluginFsHandle>,

    // --- AI assistant panel ---
    /// Whether the AI sidebar has keyboard focus.
    pub ai_has_focus: bool,
    /// In-progress match state for the `<leader>ai` focus-toggle gesture
    /// — see [`Engine::ai_leader_toggle_key`]'s doc for why this
    /// exists as a small buffer rather than reusing the Normal-mode
    /// [`Engine::leader_partial`] machinery, and for the invariant
    /// (`ai_chat`'s input buffer is empty) that keeps it from ever eating
    /// characters out of a message the user is actually composing.
    pub ai_leader_toggle_pending: String,
    /// Channel for receiving the AI response from the background thread.
    pub ai_rx: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// The AI sidebar's quadraui `Chat` descriptor — its transcript,
    /// transcript scroll, input buffer and caret, focused turn and collapsed
    /// turns. Painted by `render::paint_ai_chat` and driven by
    /// `render::route_ai_chat_event`, which applies every `ChatEvent` the
    /// widget reports back onto it.
    pub ai_chat: std::rc::Rc<std::cell::RefCell<quadraui::Chat>>,
    /// The `Chat` widget's own interaction state (input history, the
    /// text-edit core's per-focus state, scrollbar drag), kept beside the
    /// descriptor and lent to the widget for every paint and event.
    pub ai_chat_state: std::rc::Rc<std::cell::RefCell<quadraui::ChatState>>,
    /// Cached rect from last render frame — used by `route_ai_chat_event` so
    /// keyboard/mouse dispatch computes the same layout `render()` painted.
    pub ai_chat_rect: std::cell::Cell<quadraui::Rect>,
    /// Whether the pinned plan block is expanded to its full
    /// checklist, or collapsed to just the current in-progress entry (the
    /// default). Toggled by clicking the block's header — see
    /// `render::route_ai_plan_band_click`. Deliberately outside
    /// `AcpSession`: it's a *view* preference, not agent state, so it
    /// survives `Engine::ai_clear`/a session switch instead of resetting —
    /// consistent with `ai_chat_rect` immediately above it, which is also
    /// paint-derived UI state rather than conversation state.
    pub ai_plan_expanded: bool,
    /// Cached rect the plan block was last painted into — `render::
    /// route_ai_plan_band_click`'s hit-test needs the *exact* rect
    /// `paint_ai_plan_band` used, same "re-derive, don't recompute" contract
    /// `ai_chat_rect` already has. Zero-height when no plan is pinned (the
    /// band takes no space and nothing routes to it).
    pub ai_plan_rect: std::cell::Cell<quadraui::Rect>,
    /// The `quadraui::MultiSectionViewLayout` `paint_ai_plan_band` last
    /// computed — read back by `route_ai_plan_band_click`'s hit-test so a
    /// click resolves against the identical chrome geometry that frame actually
    /// painted, rather than a second, potentially-drifted recomputation.
    /// Every other cached-layout field in this struct already encodes this
    /// pattern.
    pub ai_plan_layout: std::cell::RefCell<Option<quadraui::MultiSectionViewLayout>>,

    // --- AI inline completions (ghost text) ---
    /// Ghost text currently shown at the cursor (first/current alternative).
    /// `None` means no ghost text is visible.
    pub ai_ghost_text: Option<String>,
    /// All completion alternatives returned from the last request.
    pub ai_ghost_alternatives: Vec<String>,
    /// Index into `ai_ghost_alternatives` for the currently shown alternative.
    pub ai_ghost_alt_idx: usize,
    /// Countdown ticker for debouncing inline completions.
    /// Set to ~30 on every insert-mode keystroke; the backend decrements it
    /// each frame and calls `tick_ai_completion()` when it reaches zero.
    pub ai_completion_ticks: Option<u32>,
    /// Channel for receiving ghost text from the background completion thread.
    pub ai_completion_rx: Option<std::sync::mpsc::Receiver<Result<Vec<String>, String>>>,
    /// Tail of the prefix (text before cursor) captured when the last completion
    /// request was fired.  Used on arrival to strip any prefix characters the AI
    /// repeated from the context (e.g. the `"` in `"PlayerObject":` when the
    /// buffer already ends with `"`).
    pub ai_completion_prefix_tail: String,

    /// Maps preview buffer ID → source buffer ID for live markdown preview.
    pub md_preview_links: HashMap<BufferId, BufferId>,

    // --- Swap file crash recovery ---
    /// Buffers whose content changed since the last swap file write.
    swap_write_needed: HashSet<BufferId>,
    /// When we last wrote swap files to disk.
    swap_last_write: std::time::Instant,
    /// Pending swap recovery data (used by the dialog system).
    pub pending_swap_recovery: Option<SwapRecovery>,
    /// Full text of the previous run's crash log, held between
    /// `Engine::offer_crash_report_if_pending` showing the `"crash_report"`
    /// dialog and `process_dialog_result` acting on the user's choice.
    pub pending_crash_report: Option<String>,
    /// Modal dialog displayed over the editor.
    pub dialog: Option<Dialog>,

    /// Spell checker (lazily initialized when `settings.spell` is true).
    pub spell_checker: Option<super::spell::SpellChecker>,
    /// Spell suggestions pending selection (word, suggestions list, input buffer).
    pub spell_suggestions: Option<(String, Vec<String>, String)>,

    // --- VSCode mode state ---
    /// Ctrl+K chord pending: waiting for the second key of a Ctrl+K combo.
    pub vscode_pending_ctrl_k: bool,
    /// True while a VSCode-mode undo group is held open across consecutive
    /// character insertions.  Broken by any non-character action (cursor move,
    /// Ctrl+* command, Backspace, Return, etc.) so that contiguous typing
    /// bursts coalesce into a single undo entry.
    pub vscode_undo_group_open: bool,
    /// Cursor position after the last VSCode-mode character insertion. Used to
    /// detect external cursor moves (mouse click, etc.) that should break the
    /// undo group even though the next key is a character.
    pub vscode_undo_cursor: (usize, usize),

    // --- Extension panels ---
    /// Registered extension panels (name → registration).
    pub ext_panels: HashMap<String, plugin::PanelRegistration>,
    /// Extension panel items: (panel_name, section_name) → items.
    pub ext_panel_items: HashMap<(String, String), Vec<plugin::ExtPanelItem>>,
    /// Which extension panel is currently showing (if any).
    pub ext_panel_active: Option<String>,
    /// Whether the extension panel has keyboard focus.
    pub ext_panel_has_focus: bool,
    /// Flat selection index across all sections.
    pub ext_panel_selected: usize,
    /// Scroll offset for the extension panel.
    pub ext_panel_scroll_top: usize,
    /// Last widget tree each `vimcode.ui.register_view` view's `render` callback
    /// returned, by view name.
    ///
    /// Presence in this map is what makes an `ext:` panel paint a
    /// `quadraui::Form` (through [`Engine::plugin_view_form_controller`]) instead
    /// of the `ExtPanelItem` tree rows a `vimcode.panel.register` panel paints.
    /// The map is seeded when the `PluginManager` is attached, so a view-backed
    /// panel is distinguishable from a tree panel before its first render.
    pub plugin_views: HashMap<String, crate::core::plugin_ui::PluginView>,
    /// The shared `quadraui::ScrolledForm` a plugin view is painted through —
    /// the same compose-tier host the Settings panel uses, so neither backend
    /// needs per-backend row geometry for plugin UI.
    pub plugin_view_form_controller: std::cell::RefCell<crate::render::FormHost>,
    /// The exact rect the last frame painted the plugin view's form into, cached
    /// for the click router (same contract as
    /// [`Engine::settings_form_rect`](Self::settings_form_rect)).
    pub plugin_view_form_rect: std::cell::Cell<quadraui::Rect>,
    /// Recursion bound for `Engine::refresh_plugin_view` — a `render` callback
    /// may call `vimcode.ui.refresh`, which re-enters it.
    pub(crate) plugin_view_render_depth: u32,
    /// Local text-edit state for whichever plugin-view `Text`/`Password`/
    /// `TextArea` field currently has keyboard focus — in the
    /// sidebar or in an editor-area tab, never both: only one surface can
    /// hold keyboard focus at a time, so one field suffices. vimcode owns
    /// cursor/selection here; Lua sees only the committed value
    /// (`ViewEventKind::TextChanged`/`TextCommitted`) — see `core::plugin_ui`'s
    /// module doc for why the ABI never hands a plugin a cursor offset.
    /// Primed on focus (`Engine::plugin_view_focus_field`) from the field's
    /// then-current declared value; cleared on blur.
    pub plugin_view_text_edit: Option<crate::core::plugin_ui::PluginViewTextEditState>,
    /// Local interaction state for whichever plugin-view `combo_box` field
    /// currently has keyboard focus — the `combo_box` twin of
    /// `plugin_view_text_edit`, same "one field suffices, only one surface
    /// holds focus" reasoning. quadraui's `ScrolledForm` keeps no shadow
    /// cache of its own for `FieldKind::ComboBox` (unlike `FieldKind::
    /// DatePicker`'s scrub position), so vimcode supplies the embedded
    /// `quadraui::ComboBox`'s `text`/`open`/`highlighted` fresh from here
    /// every render — see
    /// [`crate::core::plugin_ui::PluginViewComboBoxEditState`]'s doc. Created
    /// on demand by the first key that touches a focused `combo_box` field;
    /// cleared on blur, commit (Enter) or cancel (Escape).
    pub plugin_view_combo_edit: Option<crate::core::plugin_ui::PluginViewComboBoxEditState>,
    /// The on-screen layout (field rect, plus the open dropdown's own
    /// bounds and per-option rects) the last frame painted
    /// `plugin_view_combo_edit`'s field into, keyed by `(view, field_id)` and
    /// cached for the click router the same way
    /// `plugin_view_modal_rect`/`plugin_view_*_form_rect` cache their own
    /// paint-time geometry — a live `Backend` (needed to resolve it via
    /// `ScrolledForm::field_rect`) isn't available at click time.
    ///
    /// Unlike those per-host cells, this one is shared across all four form
    /// hosts (tab, sidebar, dock, modal) because `plugin_view_combo_edit`
    /// itself is global — only one field can hold keyboard focus at a time.
    /// All hosts paint in the same frame, so the key lets a host that isn't
    /// painting the edited view tell the cache is simply not its own,
    /// rather than clearing it out from under whichever host *did* just
    /// cache it: `None`, or `Some` keyed by a different `(view, field_id)`,
    /// is left untouched. `None` whenever no `combo_box` field is being
    /// edited or its dropdown is closed. Written by
    /// `render::paint_plugin_view_combo_box_dropdown`; read by
    /// `render::route_plugin_view_combo_box_dropdown_click`.
    pub plugin_view_combo_dropdown_layout:
        std::cell::RefCell<Option<(String, String, crate::core::plugin_ui::ComboDropdownLayout)>>,
    /// Local interaction state for whichever plugin-view `number_input`
    /// field currently has keyboard focus — the `number_input` twin of
    /// `plugin_view_combo_edit`, same "quadraui's `ScrolledForm` keeps no
    /// shadow cache of its own" reasoning. Created on demand by the first
    /// digit typed into a focused `number_input` field; cleared on blur,
    /// a stepper step/commit (Enter) or cancel (Escape) — see
    /// [`crate::core::plugin_ui::PluginViewNumberEditState`]'s doc.
    pub plugin_view_number_edit: Option<crate::core::plugin_ui::PluginViewNumberEditState>,
    /// Flat selection index for a `vimcode.ui.register_view` view hosted as an
    /// editor-area tab — the tab twin of `ext_panel_selected`. Kept separate
    /// from `ext_panel_selected` (rather than shared) because the sidebar and a
    /// tab can be showing *different* views at once; only one may hold keyboard
    /// focus, but both may be painted in the same frame, and sharing one index
    /// would let moving the sidebar's selection visibly move the tab's
    /// highlighted row (or vice versa) even when the two views differ.
    pub plugin_view_tab_selected: usize,
    /// Scroll offset for a plugin view hosted as an editor-area tab — the tab
    /// twin of `ext_panel_scroll_top`, kept separate for the same reason as
    /// `plugin_view_tab_selected`.
    pub plugin_view_tab_scroll_top: usize,
    /// The `quadraui::ScrolledForm` an editor-tab-hosted plugin view is
    /// painted through — kept separate from `plugin_view_form_controller`
    /// (the sidebar's) so a simultaneously-visible sidebar view and tab view
    /// don't overwrite each other's cached click-routing geometry.
    pub plugin_view_tab_form_controller: std::cell::RefCell<crate::render::FormHost>,
    /// The exact rect the last frame painted the editor-tab-hosted plugin
    /// view's form into (tab twin of `plugin_view_form_rect`).
    pub plugin_view_tab_form_rect: std::cell::Cell<quadraui::Rect>,
    /// View names `Engine::open_plugin_view_tab` couldn't refresh immediately
    /// (it always runs nested inside the `vimcode.ui.open_view` Lua call that
    /// triggered it, since that call is only reachable from within another live
    /// callback). Drained by `Engine::with_plugin_dispatch` the moment depth
    /// returns to `0`, the same "defer until the outer call returns" fix
    /// `vimcode.ui.refresh` already uses for the identical reentrancy problem
    /// via `PluginCallContext::plugin_view_refresh` — this field exists only
    /// because `open_plugin_view_tab` runs through the immediate (`live_engine`)
    /// API, which has no `PluginCallContext` to queue into.
    pub(crate) plugin_view_tab_pending_refresh: Vec<String>,
    /// The shared `quadraui::TreeView` a `ViewBody::Tree`-kind plugin
    /// view is painted through in the sidebar — the `Tree` twin of
    /// `plugin_view_form_controller`. Selection is a `TreePath` (an index
    /// chain into the plugin-declared `ViewTreeNode` hierarchy), resolved
    /// back to the node's own id via `ViewTreeNode::resolve` rather than a
    /// flat index, which would be unstable across expand/collapse.
    ///
    /// Its own `WidgetId` (set once at construction, `"plugin-view-tree"`)
    /// deliberately names the *sidebar's plugin-tree host slot*, not
    /// whichever view currently occupies it — unlike `render::plugin_view_
    /// to_list`/`_to_table`/`_to_text_display`, which rebuild a fresh,
    /// per-view-namespaced widget every paint, this controller is one
    /// long-lived object reused across whichever `Tree`-kind view is
    /// active, so a per-view id would have to change out from under a
    /// live, possibly-retained widget identity every time the active view
    /// switched.
    pub plugin_view_tree_controller: std::rc::Rc<std::cell::RefCell<crate::render::TreeHost>>,
    /// Tab twin of `plugin_view_tree_controller`, kept separate for the same
    /// reason `plugin_view_tab_form_controller` is kept separate from
    /// `plugin_view_form_controller`.
    pub plugin_view_tab_tree_controller: std::rc::Rc<std::cell::RefCell<crate::render::TreeHost>>,
    /// The list-local `ListViewLayout` the `ListView` widget resolved in the
    /// last frame that painted a `ViewBody::List`-kind plugin view in the sidebar, alongside
    /// the rect it was resolved against — same "paint caches, click reads"
    /// split as `Engine::ext_panel_tree_layout` / `Engine::board_layout`.
    /// `selected_idx`/`scroll_offset` are *not* re-derived from here; they
    /// live on `ext_panel_selected`/`ext_panel_scroll_top`, reused verbatim
    /// from the field-stack view (both are "vimcode-owned flat interaction
    /// state for whichever body the active view currently has").
    #[allow(clippy::type_complexity)]
    pub plugin_view_list_layout:
        std::cell::RefCell<Option<(quadraui::Rect, quadraui::ListViewLayout)>>,
    /// Tab twin of `plugin_view_list_layout`.
    #[allow(clippy::type_complexity)]
    pub plugin_view_tab_list_layout:
        std::cell::RefCell<Option<(quadraui::Rect, quadraui::ListViewLayout)>>,
    /// The list-local `ListViewLayout` the `ListView` widget resolved in the
    /// last frame that painted the welcome panel's recent-folders list (`EditorOp::Welcome`), alongside
    /// the rect it was resolved against — same "paint caches, click reads"
    /// split as `plugin_view_list_layout`. Rows are hit-tested from this
    /// cache rather than re-derived, so a click lands on exactly what was
    /// last painted.
    #[allow(clippy::type_complexity)]
    pub welcome_list_layout: std::cell::RefCell<Option<(quadraui::Rect, quadraui::ListViewLayout)>>,
    /// The `Backend::button_layout` cached from the last frame that painted
    /// the welcome panel's "Open Folder" button, alongside the rect it was
    /// resolved against — the `welcome_list_layout` twin for the panel's one
    /// button.
    #[allow(clippy::type_complexity)]
    pub welcome_button_layout: std::cell::RefCell<Option<(quadraui::Rect, quadraui::ButtonLayout)>>,
    /// Which welcome-panel widget a keyboard activation (Enter) acts on.
    /// Navigated with j/k while `has_no_workspace()` is true; painted into
    /// the `Button`/`ListView` focus flags so the highlight tracks what
    /// Enter would do.
    pub welcome_focus: WelcomeFocus,
    /// The `Backend::data_table_layout` cached from the last frame that
    /// painted a `ViewBody::Table`-kind plugin view in the sidebar.
    /// Tab twin is `plugin_view_tab_table_layout`.
    #[allow(clippy::type_complexity)]
    pub plugin_view_table_layout:
        std::cell::RefCell<Option<(quadraui::Rect, quadraui::DataTableLayout)>>,
    /// Tab twin of `plugin_view_table_layout`.
    #[allow(clippy::type_complexity)]
    pub plugin_view_tab_table_layout:
        std::cell::RefCell<Option<(quadraui::Rect, quadraui::DataTableLayout)>>,
    /// The `ChartLayout` returned by `DrawsPrimitives::draw_primitive` for the last
    /// frame that painted a `ViewBody::Chart`-kind plugin view in the
    /// sidebar. Unlike `plugin_view_table_layout`, no rect is carried
    /// alongside it: `ChartLayout` is already in the ABSOLUTE frame (see
    /// `DrawsPrimitives::draw_primitive`'s doc), so there's nothing to shift click
    /// coordinates by. `Chart` has no scroll or persistent selection state
    /// of its own (unlike `List`/`Table`), so this is the only piece of
    /// plugin-view-chart state `Engine` needs to carry.
    pub plugin_view_chart_layout: std::cell::RefCell<Option<quadraui::ChartLayout>>,
    /// Tab twin of `plugin_view_chart_layout`.
    pub plugin_view_tab_chart_layout: std::cell::RefCell<Option<quadraui::ChartLayout>>,
    /// The chrome line height `DrawsPrimitives::draw_primitive` actually
    /// painted a `ViewBody::MessageList`-kind sidebar view's rows at, for
    /// `route_plugin_view_message_list_click`'s `MessageList::hit_test`
    /// call. Unlike `ListView`/`DataTable`/`Chart`, `MessageList` has no
    /// `Backend::*_layout` entry point of its own returning a hit-testable
    /// geometry — this vimcode-owned row math is the only one there is, so
    /// it must use the exact line height the paint call used. A live
    /// `Backend::measure()` queried later, at click time, is not that
    /// value: `GtkBackend::current_line_height` is a transient per-paint-
    /// call field, already overwritten by whatever else the frame paints
    /// after the sidebar, which would otherwise resolve a click against
    /// the wrong row.
    pub plugin_view_message_list_line_height: std::cell::Cell<f32>,
    /// Tab twin of `plugin_view_message_list_line_height`.
    pub plugin_view_tab_message_list_line_height: std::cell::Cell<f32>,
    /// Column-width overrides for `ViewBody::Table`-kind views, keyed by
    /// view name and indexed by column — mirrors
    /// `quadraui::DataTable::column_overrides` exactly, recomputed by
    /// `quadraui::DataTableLayout::drag_divider` as the user drags a header
    /// divider. Deliberately **not** split into a sidebar/tab twin pair like
    /// every other piece of plugin-view-table state above: a column's width
    /// is a property of the table's layout, which a plugin shares across
    /// whichever host currently displays it, not of which host holds
    /// keyboard focus right now (the thing the twin pairs exist to track).
    pub plugin_view_table_col_overrides: HashMap<String, Vec<Option<f32>>>,
    /// The active sort for `ViewBody::Table`-kind views, keyed by view name:
    /// `(column, direction)`, absent when the table is painted in the
    /// plugin's declared row order. Cycled by a header click
    /// (unsorted → ascending → descending → unsorted).
    ///
    /// vimcode owns the row order because `quadraui::DataTable::sort` is
    /// indicator-only — quadraui paints the arrow glyph on the sorted header
    /// and never reorders `rows`. Keyed by view name and not split into a
    /// sidebar/tab twin pair for the same reason
    /// `plugin_view_table_col_overrides` isn't: a sort is a property of the
    /// table the plugin declared, shared by whichever host displays it.
    pub plugin_view_table_sort: HashMap<String, (usize, quadraui::SortDirection)>,
    /// The multi-selection set for a `multi_select: true` `ViewBody::Table`-
    /// kind view, keyed by view name and holding *declared* row indices
    /// (stable across a header-sort reorder, matching `ItemSelected::index`'s
    /// own convention) — sorted ascending and deduplicated, the same
    /// guarantee `quadraui::apply_selection_gesture` already returns.
    /// Additive to (never a replacement for) the single-row cursor
    /// `Engine::plugin_view_selected` tracks: both update on every click, so
    /// a plugin that ignores `multi_select` sees exactly the behaviour it
    /// always has. Keyed by view name and not split into a sidebar/tab twin
    /// pair for the same reason `plugin_view_table_col_overrides` isn't — a
    /// multi-selection is a property of the table the plugin declared, shared
    /// by whichever host displays it.
    pub plugin_view_table_multi_selected: HashMap<String, Vec<usize>>,
    /// The anchor row a `Shift`-extended range selection is measured from,
    /// keyed by view name alongside `plugin_view_table_multi_selected`. Set
    /// to the clicked row's *display* position (not its declared index) on
    /// every non-range gesture (`Replace`/`Toggle`) so the next
    /// `Shift`-click always ranges contiguously over the rows the user can
    /// see on screen — the only space `quadraui::SelectionGesture::Range`'s
    /// `lo..=hi` can safely span once a header sort has reordered the rows.
    /// The resulting display-position range is mapped through the active
    /// row order back to declared indices before it's stored or dispatched.
    /// A stored position can outlive the rows it indexed — a plugin may
    /// `ui.refresh` a shorter row set between two gesture clicks — so
    /// readers clamp it to the current row count.
    pub plugin_view_table_selection_anchor: HashMap<String, usize>,
    /// The in-progress header-divider drag on a `ViewBody::Table`-kind view,
    /// if any — see `PluginTableColumnDrag`'s doc for its fields' meaning.
    pub(crate) plugin_view_table_resize_drag: Option<PluginTableColumnDrag>,
    /// The selected *column* within a `ViewBody::Table`-kind view's selected
    /// row, in the sidebar. Separate from `ext_panel_selected` (which is the
    /// row) because a table author may mark more than one column `editable`
    /// — without this, `Enter` could only ever reach the *first* editable
    /// column, since there was nothing else to disambiguate which one the user
    /// meant. Clamped to a valid editable column on every row/view change by
    /// `Engine::plugin_view_table_col` rather than stored pre-clamped, the same
    /// "read-time clamp" contract `Engine::plugin_view_selected` uses.
    pub ext_panel_table_col: usize,
    /// Tab twin of `ext_panel_table_col`, kept separate for the same reason
    /// `plugin_view_tab_selected` is kept separate from `ext_panel_selected`.
    pub plugin_view_tab_table_col: usize,
    /// Flat selection index for a `vimcode.ui.register_view` view docked into
    /// the bottom panel (`Engine::open_plugin_view_dock`) — the dock twin of
    /// `plugin_view_tab_selected`, kept separate for the same reason: the
    /// sidebar, an editor tab and the dock can each be showing a different
    /// view at once.
    pub plugin_view_dock_selected: usize,
    /// Scroll offset for a dock-hosted plugin view — the dock twin of
    /// `plugin_view_tab_scroll_top`.
    pub plugin_view_dock_scroll_top: usize,
    /// The `quadraui::ScrolledForm` a dock-hosted plugin view is painted
    /// through — the dock twin of `plugin_view_tab_form_controller`, kept
    /// separate so a simultaneously-visible tab/sidebar view and the dock
    /// view don't overwrite each other's cached click-routing geometry.
    pub plugin_view_dock_form_controller: std::cell::RefCell<crate::render::FormHost>,
    /// The exact rect the last frame painted the dock-hosted plugin view's
    /// form into (dock twin of `plugin_view_tab_form_rect`).
    pub plugin_view_dock_form_rect: std::cell::Cell<quadraui::Rect>,
    /// Dock twin of `plugin_view_tab_table_col`. The dock does not yet paint
    /// `Table`-kind views (only `Form` and `TextView` are wired), so this
    /// is only reachable in practice via the generic per-host accessor
    /// below — it exists purely to keep that accessor exhaustive over every
    /// `PluginViewHost`.
    pub plugin_view_dock_table_col: usize,
    /// Which item (within its own `buttons`/`toggles` list) the keyboard
    /// would activate next, when the sidebar's currently-focused field
    /// (`ext_panel_selected`) is a `ViewFieldKind::Buttons`/`Toggles` row —
    /// `Left`/`Right`/`h`/`l` move it, `Enter`/`Space` activates it.
    /// `Engine::plugin_view_focus_field` reseeds this to the row's first
    /// enabled item every time field-level focus moves, including onto the
    /// same row again, so leaving and re-entering a row never remembers a
    /// stale position. Meaningless (and never read) while the focused
    /// field isn't one of those two kinds — same "only valid for its own
    /// field kind" contract `ext_panel_table_col` already has for `Table`.
    pub ext_panel_row_focus: usize,
    /// Tab twin of `ext_panel_row_focus`, kept separate for the same reason
    /// `plugin_view_tab_selected` is kept separate from `ext_panel_selected`.
    pub plugin_view_tab_row_focus: usize,
    /// Dock twin of `ext_panel_row_focus`.
    pub plugin_view_dock_row_focus: usize,
    /// The `vimcode.ui.register_view` view currently shown as a centred
    /// modal over the editor (`Engine::open_plugin_view_modal`), if any.
    /// There is a single modal slot: opening another view replaces it, and
    /// opening the same view again just re-focuses it. While `Some`, the
    /// modal owns every key (`Engine::handle_key`) and every click
    /// (`App::handle_mouse_click_msg`) until `Escape`, an outside click or
    /// `vimcode.ui.close_view` dismisses it.
    pub plugin_view_modal: Option<String>,
    /// Flat selection index for the modal-hosted plugin view — the modal
    /// twin of `plugin_view_dock_selected`.
    pub plugin_view_modal_selected: usize,
    /// Scroll offset for the modal-hosted plugin view.
    pub plugin_view_modal_scroll_top: usize,
    /// The `quadraui::ScrolledForm` the modal-hosted plugin view is
    /// painted through, kept separate from the tab/dock/sidebar controllers
    /// so a view painted beneath the modal can't clobber its click geometry.
    pub plugin_view_modal_form_controller: std::cell::RefCell<crate::render::FormHost>,
    /// The exact rect the last frame painted the modal-hosted view's body
    /// into — the click router hit-tests against this.
    pub plugin_view_modal_form_rect: std::cell::Cell<quadraui::Rect>,
    /// The whole rect (title bar included) the last frame painted the
    /// plugin-view modal into — a click inside it never dismisses the modal.
    pub plugin_view_modal_rect: std::cell::Cell<quadraui::Rect>,
    /// Modal twin of `plugin_view_dock_table_col` (kept for the per-host
    /// accessor's exhaustiveness; the modal paints `Form` and `TextView`).
    pub plugin_view_modal_table_col: usize,
    /// Modal twin of `ext_panel_row_focus`.
    pub plugin_view_modal_row_focus: usize,
    /// Who owned the keyboard when the plugin-view modal took it, so
    /// dismissing the modal hands focus back there instead of to the
    /// editor. `None` whenever no modal is open.
    pub(crate) plugin_view_modal_prev_focus: Option<PluginViewModalFocus>,
    /// Every currently-open `location = "float"` view, keyed by name — see
    /// `vimcode.ui.open_view`'s `"float"` location and
    /// `crate::core::plugin_ui::PluginViewFloatSpec`'s doc. Unlike the
    /// dock/modal's single reusable slot, any number of floats may be open
    /// at once under different names (e.g. a completion popup and a
    /// signature-help popup together), so this is a map rather than flat
    /// `Engine` fields the way `plugin_view_modal_*`/`bottom_panel_kind`
    /// are. Populated by `Engine::open_plugin_view_float`, removed by
    /// `Engine::close_plugin_view_float` and by `Engine::close_plugin_view`
    /// when its `name` argument matches.
    pub(crate) plugin_views_float: HashMap<String, crate::core::plugin_ui::PluginViewFloatSpec>,
    /// The `quadraui::ScrolledForm` a `location = "float"` view's
    /// field-stack `Form` default is painted through — the float twin of
    /// `plugin_view_modal_form_controller`. Any number of floats may be
    /// open at once (`Self::plugin_views_float`'s doc), but they paint
    /// sequentially within one frame, so one shared, repeatedly-repopulated
    /// controller is enough: the same "one long-lived object reused by
    /// whichever view is current" precedent `plugin_view_tab_form_controller`
    /// already relies on for simultaneously-visible tab windows. A float
    /// never holds keyboard focus today (`PluginViewHost::Float`'s doc), so
    /// nothing reads this controller's cached click-routing geometry back —
    /// only its paint output is observed.
    pub plugin_view_float_form_controller: std::cell::RefCell<crate::render::FormHost>,
    /// Per-panel section expanded state.
    pub ext_panel_sections_expanded: HashMap<String, Vec<bool>>,
    /// Per-panel tree item expand state: (panel_name, item_id) → expanded.
    /// Persists across `set_items` refreshes so plugins don't lose user-toggled state.
    pub ext_panel_tree_expanded: HashMap<(String, String), bool>,
    /// Per-panel input field text: panel_name → current text.
    pub ext_panel_input_text: HashMap<String, String>,
    /// Whether the input field in the active extension panel currently has keyboard focus.
    pub ext_panel_input_active: bool,
    /// Signals backends to switch the sidebar to this extension panel on the next frame.
    /// Set by `panel.reveal()` — backends check + clear each frame.
    pub ext_panel_focus_pending: Option<String>,
    /// Items a plugin declared via `vimcode.panel.set_context_menu` while
    /// handling the `panel_context_menu` event this call turn — `(panel_name,
    /// items)`. `Engine::open_ext_panel_context_menu` reads this right after
    /// firing that event and clears it either way, so a stale menu from an
    /// earlier right-click can never leak into a later one.
    pub ext_panel_context_menu_pending: Option<(String, Vec<ContextMenuItem>)>,
    /// Extension panel help popup state
    pub ext_panel_help_open: bool,
    /// Extension panel help bindings: panel_name -> [(key, description)]
    pub ext_panel_help_bindings: HashMap<String, Vec<(String, String)>>,
    /// Plugin (file-stem) names loaded from each installed extension's
    /// directory, keyed by extension name — e.g. `"sql-tool" ->
    /// ["sql_tool"]`. Captured by `Engine::plugin_init` as the exact slice
    /// of `PluginManager::plugins` that one extension's
    /// `mgr.load_plugins_dir(&ext_dir, ...)` call appended, so it is
    /// correct regardless of whether a script's file-stem matches the
    /// extension's own name. Used by `Engine::ext_contributions_markdown`
    /// to attribute commands/keymaps/panels/views back to the extension
    /// that declared them.
    pub ext_plugin_names: HashMap<String, Vec<String>>,
    /// The `ShellLayout::sidebar_content_bounds` rect `render_ext_panel` was
    /// last painted into — i.e. its own `area` parameter, verbatim, *before*
    /// subtracting the panel's own header/search chrome. Originally read by click
    /// routing to avoid re-deriving the sidebar content's top row from the
    /// menu-bar row count by hand — that hand-rolled arithmetic never budgeted
    /// for `ShellLayout`'s own one-row sidebar header *above*
    /// `sidebar_content_bounds`, landing every click one row low. Click and
    /// hover routing moved onto `ext_panel_tree_layout` below (a real
    /// multi-section panel has no single row height for this field's rect to
    /// divide by), so this is now unread; kept in case a future rung wants
    /// "the exact rect that was painted" without the tree-layout hit-test
    /// machinery. Mirrors `explorer_tree_rect` / `dap_sidebar_body_rect`'s
    /// "cache what was actually painted" pattern.
    pub ext_panel_content_rect: std::cell::Cell<quadraui::Rect>,
    /// The `DrawsPrimitives::layout_primitive` result for the plugin panel's tree body,
    /// paired with the body rect (chrome excluded) it was computed
    /// against — cached by whichever paint arm ran this frame
    /// (`tui_main::panels::render_ext_panel` or `App::
    /// paint_sidebar_panel_rung`'s `ext:` arm) so a later click resolves
    /// against the *exact* geometry that was painted.
    ///
    /// Why not extend `ext_panel_content_rect` + `SidebarBodyGeometry`'s
    /// uniform-row-height formula instead: GTK/macOS/Win pitch a tree's
    /// `Decoration::Header` rows at `line_height` and every other row at
    /// `line_height * 1.4` (`quadraui::TreeStyle::row_height`'s own doc).
    /// Every real plugin panel has more than one section, so it has no
    /// single row height a linear formula could hit-test against on those
    /// backends — only `DrawsPrimitives::layout_primitive`'s own per-row bounds (the
    /// same ones `DrawsPrimitives::draw_primitive` painted with) resolve correctly.
    /// `None` when nothing is currently painted (no live registration, or
    /// the panel's body has zero height this frame).
    pub ext_panel_tree_layout:
        std::cell::RefCell<Option<(quadraui::Rect, quadraui::TreeViewLayout)>>,
    /// Hit regions for the active plugin panel's `toolbar` button row
    /// (`vimcode.panel.register`'s `toolbar` option) — populated from
    /// `SidebarPanelBodyLayout::status_bar_hit_regions` when that panel's
    /// chrome includes a toolbar bar. Mirrors `explorer_toolbar_hits`: paint
    /// writes the rect/hit regions, `render::ext_panel_toolbar_hit_at` reads
    /// them. Empty when the active panel registers no `toolbar`.
    pub ext_panel_toolbar_hits: std::cell::RefCell<Vec<(quadraui::Rect, quadraui::StatusBarHit)>>,

    // --- Notifications (background operation progress) ---
    /// Active notifications (spinner/bell indicators in status bar).
    pub notifications: Vec<Notification>,
    /// Counter for generating unique notification IDs.
    next_notification_id: u64,

    // --- Toasts (transient corner notifications) ---
    /// Active toast popups rendered in the bottom-right corner. Each one
    /// auto-dismisses after `TOAST_LIFETIME` via `prune_toasts()` (driven
    /// from `poll_idle`). Initially populated by `push_toast(...)` from
    /// LSP `$/progress` events for visibility into workspace-indexing
    /// status; general-purpose for any future transient UX.
    pub toasts: Vec<EngineToast>,
    next_toast_id: u64,
    /// Keyboard-focus cursor for the toast stack
    /// (`quadraui::compose::ToastStackController`) — non-modal, so it only
    /// ever consumes a key once something has explicitly given it focus
    /// (`focus_toast_stack`, wired to `:Notifications` and
    /// `panel_keys.focus_notifications`). `render::build_toast_stack` attaches
    /// `self.toast_focus.focus()` to the painted `quadraui::ToastOverlay` so
    /// the focused control gets a ring.
    pub toast_focus: quadraui::compose::ToastStackController,

    // --- Editor hover popup ---
    /// Active editor hover popup with rendered markdown content.
    pub editor_hover: Option<EditorHoverPopup>,
    /// Mouse dwell tracking for editor hover: (buffer_line, buffer_col, timestamp).
    pub editor_hover_dwell: Option<(usize, usize, std::time::Instant)>,
    /// Delayed dismiss deadline — popup lingers until this instant passes.
    pub editor_hover_dismiss_at: Option<std::time::Instant>,
    /// Position where LSP returned null hover — suppresses re-request until mouse moves off.
    lsp_hover_null_pos: Option<(usize, usize)>,
    /// Position of the in-flight LSP hover request (for recording null-response positions).
    lsp_hover_request_pos: Option<(usize, usize)>,
    /// Whether the editor hover popup currently has keyboard focus.
    pub editor_hover_has_focus: bool,
    /// Plugin-provided static hover content per line: line (0-indexed) → markdown.
    pub editor_hover_content: HashMap<usize, String>,
    /// Tab hover tooltip: shortened file path shown when hovering a tab.
    pub tab_hover_tooltip: Option<String>,
    /// Which editor window's gutter the pointer is currently over, or
    /// `None` — updated by `render::route_gutter_hover` from the shared
    /// `MouseMoved` path on both backends (`App::handle_dispatch`), read by
    /// `render::build_rendered_window` to gate the `fold_controls =
    /// "mouseover"` open-fold gutter markers. Not dwell-tracked like
    /// `editor_hover_dwell`/`panel_hover_dwell` above — no popup delay is
    /// wanted here, the marker should track the pointer immediately, the
    /// same as VS Code.
    pub gutter_hover_window: Option<WindowId>,
    /// Performance profiling log for the last slow keystroke (> 5ms).
    pub perf_log: Option<String>,

    // --- Panel hover popup ---
    /// Active sidebar hover popup with rendered markdown content.
    pub panel_hover: Option<PanelHoverPopup>,
    /// Hover dwell tracking: (panel_name, item_index, timestamp).
    pub panel_hover_dwell: Option<(String, usize, std::time::Instant)>,
    /// Delayed dismiss deadline — popup lingers until this instant passes.
    pub panel_hover_dismiss_at: Option<std::time::Instant>,
    /// Plugin-provided hover content: (panel_name, item_id) -> markdown string.
    pub panel_hover_registry: HashMap<(String, String), String>,

    // --- Context menu ---
    /// Active right-click context menu state (TUI-driven). None when no menu is open.
    pub context_menu: Option<ContextMenuState>,
    /// File selected as "left side" for a two-way diff comparison (via context menu).
    pub diff_selected_file: Option<PathBuf>,
    /// Pending move awaiting user confirmation: (source_path, dest_dir).
    pub pending_move: Option<(PathBuf, PathBuf)>,
    /// Pending delete awaiting user confirmation.
    pub pending_delete: Option<PathBuf>,
    /// Set to true when a file move completes; backends should refresh the explorer tree
    /// and clear this flag.
    pub explorer_needs_refresh: bool,

    /// Platform actions (open a URL, reveal a path in the file manager) queued
    /// by engine logic for the runner to carry out via the runner-owned
    /// `backend`'s `PlatformServices`. `Engine` has no `Backend` handle of its
    /// own — see `PendingFileDialog` for the identical reason file dialogs are
    /// deferred rather than actioned inline. Drained every frame by
    /// `App::tick_dispatch` (GTK) and the TUI shell's `tick` (TUI), in FIFO
    /// order, via `backend.services().open_url_result(..)` /
    /// `.reveal_in_file_manager(..)`. A `Vec` rather than a single `Option`
    /// (unlike `PendingFileDialog`) because a single frame can legitimately
    /// queue more than one — e.g. `Engine::open_plugin_context`'s `for url in
    /// ctx.open_urls { self.open_url(&url); }` loop.
    pub pending_platform_actions: Vec<PendingPlatformAction>,

    /// The runner's `quadraui::BackendCaps`, cached once at startup —
    /// mirrors `App::keyboard_enhanced`'s pattern (`src/app/shell.rs`'s
    /// `ShellApp::setup`) but keeps the whole struct rather than a single
    /// bool, since `vimcode.platform.has(...)` needs to answer for several
    /// capabilities and `Engine` (unlike `App`) is reachable from Lua
    /// bindings via `with_live_engine`. Defaulted to `BackendCaps::empty()`
    /// until `setup` runs, so a check made before then degrades to "no
    /// capability", never a stale guess.
    pub backend_caps: quadraui::BackendCaps,

    /// Inline rename state for the explorer sidebar.  When `Some`, the
    /// sidebar row matching `path` should render an editable text input
    /// instead of the plain filename.
    pub explorer_rename: Option<ExplorerRenameState>,

    /// Inline new-file/folder state for the explorer sidebar.  When `Some`,
    /// a temporary editable row is inserted in the tree under `parent_dir`.
    pub explorer_new_entry: Option<ExplorerNewEntryState>,

    // --- ShellView (activity bar + sidebar state) ---
    pub app_shell: quadraui::ShellView,

    // --- File watching (external modification detection) ---
    /// Cross-platform file watcher (notify crate). Watches open buffer files for changes.
    file_watcher: Option<notify::RecommendedWatcher>,
    /// Receiver for file change events from the watcher.
    file_watcher_rx: Option<std::sync::mpsc::Receiver<notify::Result<notify::Event>>>,
    /// Paths that have been reported as modified but not yet handled (avoids duplicate dialogs).
    pub file_watcher_pending: HashSet<PathBuf>,

    // ─── Phase B.2: accelerator registry ─────────────────────────────────
    /// Registered accelerators. Backends call [`Engine::match_accelerator`]
    /// from their existing key handlers to look up matches; on a match
    /// they dispatch via [`Engine::handle_ui_event`] with backend-supplied
    /// viewport context. See `quadraui/docs/BACKEND_TRAIT_PROPOSAL.md` §11.
    pub accelerators: Vec<RegisteredAccelerator>,

    /// Rate-limiting timer for `check_file_changes` inside `poll_idle`.
    idle_last_file_check: std::time::Instant,

    /// Busy-spinner animation frame, advanced by `poll_idle` once
    /// per tick while any `acp_sessions` entry is `ai_streaming` — the app-
    /// owned counter `quadraui::Spinner`'s own doc says a host must drive
    /// (`Chat::set_spinner_frame`, painted by
    /// `render::populate_ai_chat_controller`). Left unchanged while idle,
    /// same "app decides when frames advance, primitive has no timer of its
    /// own" contract every other quadraui `Spinner` adopter follows.
    pub ai_spinner_frame: usize,
}

impl Engine {
    pub fn new() -> Self {
        let settings = {
            // Ensure settings.json exists with defaults
            Settings::ensure_exists().ok();
            Settings::load()
        };
        let session = SessionState::load();
        let history = HistoryState::load();
        let git_branch = {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            git::current_branch(&cwd)
        };
        let settings_mtime = {
            let path = Settings::settings_file_path();
            std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
        };
        Self::new_from_state(settings, session, history, git_branch, settings_mtime)
    }

    /// Test-only constructor: builds an [`Engine`] entirely from in-memory
    /// defaults, never touching `~/.config/vimcode/{settings,session,history}.json`
    /// or shelling out to `git`.
    ///
    /// `Engine::new()` reads `Settings::load()`, `SessionState::load()`,
    /// `HistoryState::load()`, and `git::current_branch()` from ambient disk
    /// and repo state, then uses `session.explorer_visible` to decide whether
    /// to call `app_shell.hide_sidebar()` before the constructor returns.
    /// Tests used to call `Engine::new()` and overwrite the loaded fields
    /// afterward, but that doesn't reliably undo `hide_sidebar()`'s effect —
    /// the sidebar visibility decision has already been baked into `app_shell`
    /// by the time a post-hoc `e.session = ...` assignment runs. This
    /// constructor sidesteps the whole class of bug by never loading ambient
    /// state in the first place, including `settings_mtime` (also an ambient
    /// disk read via `Settings::settings_file_path()` + `fs::metadata`, left
    /// as `None` here rather than snuck back in).
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test() -> Self {
        Self::new_from_state(
            Settings::default(),
            SessionState::default(),
            HistoryState::default(),
            None,
            None,
        )
    }

    fn new_from_state(
        settings: Settings,
        session: SessionState,
        history: HistoryState,
        git_branch: Option<String>,
        settings_mtime: Option<std::time::SystemTime>,
    ) -> Self {
        let mut buffer_manager = BufferManager::new();
        let buffer_id = buffer_manager.create();

        let window_id = WindowId(1);
        let window = Window::new(window_id, buffer_id);
        let mut windows = HashMap::new();
        windows.insert(window_id, window);

        let tab = Tab::new(TabId(1), window_id);

        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

        let mut engine = Self {
            buffer_manager,
            windows,
            editor_groups: {
                let mut m = HashMap::new();
                m.insert(GroupId(0), EditorGroup::new(tab));
                m
            },
            active_group: GroupId(0),
            prev_active_group: None,
            group_layout: GroupLayout::leaf(GroupId(0)),
            next_group_id: 1,
            next_window_id: 2,
            next_tab_id: 2,
            preview_tab: Workspace::new("vimcode:preview"),
            preview_buffer_id: None,
            mode: Mode::Normal,
            command_buffer: String::new(),
            command_cursor: 0,
            wildmenu_items: Vec::new(),
            wildmenu_selected: None,
            wildmenu_original: String::new(),
            wildmenu_press: 0,
            message: String::new(),
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: None,
            search_direction: SearchDirection::Forward,
            search_offset: String::new(),
            search_smartcase_applies: true,
            search_pending_count: 1,
            search_start_cursor: None,
            visual_search_return: None,
            replace_text: String::new(),
            replace_flags: String::new(),
            pending_key: None,
            user_keymaps: Vec::new(),
            user_abbrevs: Vec::new(),
            keymap_buf: Vec::new(),
            keymap_replaying: false,
            keymap_buf_deadline: None,
            window_nav_overflow: None,
            activity_bar_focused: false,
            activity_bar_selected: 1,
            sidebar_ctrl_w_pending: false,
            registers: HashMap::new(),
            selected_register: None,
            expr_register_pending: None,
            force_numbered_register: false,
            marks: HashMap::new(),
            suppress_mark_line_adjust: false,
            visual_anchor: None,
            visual_end_exclusive: false,
            visual_dollar: false,
            command_from_visual: None,
            curswant: None,
            visual_block_want: None,
            replace_overwritten: Vec::new(),
            replace_repeat_count: 1,
            scroll_value: None,
            count: None,
            operator_count: None,
            last_find: None,
            pending_operator: None,
            pending_find_operator: None,
            pending_text_object: None,
            dot_scratch: Vec::new(),
            dot_scratch_any_change: false,
            dot_skip_command: false,
            last_dot_keys: None,
            last_dot_count: None,
            insert_text_buffer: String::new(),
            virtual_replace: false,
            settings_mtime,
            settings_save_revision: crate::core::settings::save_revision(),
            settings,
            session,
            history,
            command_history_index: None,
            command_typing_buffer: String::new(),
            history_search_active: false,
            history_search_query: String::new(),
            history_search_index: None,
            search_history_index: None,
            search_typing_buffer: String::new(),
            macro_recording: None,
            recording_buffer: Vec::new(),
            macro_recording_append: false,
            macro_playback_queue: VecDeque::new(),
            last_macro_register: None,
            macro_recursion_depth: 0,
            command_failed: false,
            git_branch,
            last_git_branch_check: None,
            scroll_bind_pairs: Vec::new(),
            completion_candidates: Vec::new(),
            completion_idx: None,
            completion_start_col: 0,
            completion_display_only: false,
            completion_filter_prefix: String::new(),
            completion_generation: 0,
            project_search_query: String::new(),
            project_search_results: Vec::new(),
            project_search_options: SearchOptions::default(),
            project_search_receiver: None,
            project_search_running: false,
            project_replace_text: String::new(),
            project_replace_receiver: None,
            project_replace_running: false,
            project_search_status: String::new(),
            search_collapsed_files: std::cell::RefCell::new(std::collections::HashSet::new()),
            search_panel_form_focus: std::cell::RefCell::new(Some("search:query".to_string())),
            search_query_caret: std::cell::Cell::new(0),
            replace_text_caret: std::cell::Cell::new(0),
            lsp_manager: None,
            lsp_diagnostics: HashMap::new(),
            lsp_hover_text: None,
            lsp_completion_active: false,
            lsp_pending_completion: None,
            lsp_pending_hover: None,
            lsp_pending_definition: None,
            lsp_pending_references: None,
            lsp_pending_implementation: None,
            lsp_pending_type_definition: None,
            lsp_pending_signature: None,
            lsp_pending_formatting: None,
            format_on_save_pending: None,
            quit_after_format_save: false,
            format_save_quit_ready: false,
            lsp_pending_rename: None,
            lsp_pending_semantic_tokens: HashMap::new(),
            lsp_signature_help: None,
            lsp_dirty_buffers: HashMap::new(),
            lsp_pending_code_action: None,
            lsp_pending_document_symbols: None,
            lsp_pending_workspace_symbols: None,
            lsp_code_action_request_ctx: None,
            lsp_code_actions: HashMap::new(),
            lsp_code_action_last_line: None,
            lsp_show_code_action_popup_pending: false,
            pending_code_action_choices: Vec::new(),
            cursor_move_pending: None,
            cursor_moved_event_pending: None,
            lsp_installing: std::collections::HashSet::new(),
            lsp_lookup_in_flight: std::collections::HashSet::new(),
            leader_partial: None,
            jump_list: Vec::new(),
            jump_list_pos: 0,
            startup_jump_entry: None,
            find_replace_open: false,
            find_replace_query: String::new(),
            find_replace_replacement: String::new(),
            find_replace_show_replace: false,
            find_replace_focus: 0,
            find_replace_cursor: 0,
            find_replace_sel_anchor: None,
            find_replace_options: FindReplaceOptions::default(),
            find_replace_selection_range: None,
            find_replace_visual_end: None,
            confirm_sub: None,
            workspace_file: None,
            workspace_root: Some(cwd.clone()),
            file_argument_startup: false,
            sidebar_width_restored_lh: None,
            default_sidebar_width_lh: SIDEBAR_WIDTH_PLACEHOLDER_LH,
            base_settings: None,
            explorer_has_focus: false,
            search_has_focus: false,
            search_sidebar: {
                let mut s = crate::render::SidebarHost::new(
                    "search-sidebar",
                    &[
                        quadraui::SidebarSectionDef::form("chrome", "SEARCH"),
                        quadraui::SidebarSectionDef::new("results", "RESULTS"),
                    ],
                );
                s.sidebar.navigation_mode = quadraui::NavigationMode::Selection;
                s.sidebar.allow_collapse = false;
                std::rc::Rc::new(std::cell::RefCell::new(s))
            },
            search_sidebar_body_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            sc_file_statuses: Vec::new(),
            sc_worktrees: Vec::new(),
            sc_selected: 0,
            sc_sections_expanded: [true; SC_SECTION_COUNT],
            sc_has_focus: false,
            sc_sidebar: {
                // Order matters — it is the painted order, and the
                // `SC_SECTION_*` constants index it. MERGE CHANGES sits
                // above STAGED CHANGES, matching VS Code.
                let mut s = crate::render::SidebarHost::new(
                    "sc-sidebar",
                    &[
                        quadraui::SidebarSectionDef::new("merge", "MERGE CHANGES"),
                        quadraui::SidebarSectionDef::new("staged", "STAGED CHANGES"),
                        quadraui::SidebarSectionDef::new("changes", "CHANGES"),
                        quadraui::SidebarSectionDef::new("worktrees", "WORKTREES"),
                        quadraui::SidebarSectionDef::new("log", "RECENT COMMITS"),
                    ],
                );
                s.sidebar.navigation_mode = quadraui::NavigationMode::Selection;
                s.sidebar.scroll_mode = quadraui::ScrollMode::WholePanel;
                s.sidebar.allow_collapse = true;
                std::rc::Rc::new(std::cell::RefCell::new(s))
            },
            sc_sidebar_body_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            sc_panel_layout: std::cell::RefCell::new(None),
            sc_ahead: 0,
            sc_behind: 0,
            sc_log: Vec::new(),
            sc_commit_message: String::new(),
            sc_commit_cursor: 0,
            sc_commit_input_active: false,
            sc_button_focused: None,
            sc_button_hovered: None,
            sc_branch_picker_open: false,
            sc_branch_picker_query: String::new(),
            sc_branch_picker_branches: Vec::new(),
            sc_branch_picker_selected: 0,
            sc_branch_create_mode: false,
            sc_branch_create_input: String::new(),
            sc_help_open: false,
            plugin_manager: None,
            plugin_dispatch_depth: 0,
            deferred_plugin_events: Vec::new(),
            plugin_events_draining: false,
            plugin_undo_groups: Vec::new(),
            comment_overrides: HashMap::new(),
            highlight_overrides: HashMap::new(),
            cwd,
            tab_switcher_open: false,
            tab_switcher_selected: 0,
            tab_mru: vec![(GroupId(0), TabId(1))],
            tab_nav_history: vec![(GroupId(0), TabId(1))],
            tab_nav_index: 0,
            tab_nav_navigating: false,
            quickfix: QuickfixList::default(),
            quickfix_stack: Vec::new(),
            quickfix_stack_pos: 0,
            location_lists: HashMap::new(),
            qf_panel_windows: HashMap::new(),
            dap_sidebar_has_focus: false,
            picker_open: false,
            picker_source: PickerSource::Files,
            picker_query: String::new(),
            picker_query_cursor: 0,
            picker_all_items: Vec::new(),
            picker_items: Vec::new(),
            picker_selected: 0,
            picker_scroll_top: 0,
            picker_title: String::new(),
            picker_preview: None,
            picker_preview_scroll: 0,
            picker_history: std::collections::HashMap::new(),
            picker_history_index: None,
            picker_history_typing_buffer: String::new(),
            picker_grep_scope: None,
            picker_loading: false,
            breadcrumb_focus: false,
            breadcrumb_selected: 0,
            breadcrumb_segments: Vec::new(),
            breadcrumb_scoped_parent: None,
            breadcrumb_scoped_parent_line: None,
            diff_window_pair: None,
            diff_results: HashMap::new(),
            diff_aligned: HashMap::new(),
            diff_unchanged_hidden: false,
            sc_diff_rx: None,
            sc_diff_pending_win: None,
            sc_refresh_rx: None,
            sc_refresh_in_flight: false,
            explorer_indicators_cache: std::cell::RefCell::new(None),
            diff_peek: None,
            clipboard_read: None,
            clipboard_write: None,
            clipboard_read_image: None,
            mouse_drag_active: false,
            mouse_drag_origin_window: None,
            mouse_drag_word_mode: false,
            mouse_drag_word_origin: None,
            platform_name: "tui",
            terminal_panes: Vec::new(),
            pending_install_context: None,
            pending_terminal_command: None,
            terminal_active: 0,
            terminal_open: false,
            terminal_has_focus: false,
            terminal_find_active: false,
            terminal_find_query: String::new(),
            terminal_find_selected: 0,
            terminal_find_matches: Vec::new(),
            terminal_split: false,
            terminal_split_left_cols: 0,
            terminal_maximized: false,
            menu_bar_visible: false,
            menu_bar_toggleable: false,
            // A printable key in an open dropdown reaches the editor (the
            // dropdown closes on it) rather than jumping the highlight.
            app_menu: {
                let mut menus =
                    quadraui::AppMenu::new(quadraui::WidgetId::new("menu-system-bar"), Vec::new());
                menus.typeahead = false;
                std::rc::Rc::new(std::cell::RefCell::new(menus))
            },
            app_menu_state: std::rc::Rc::new(std::cell::RefCell::new(
                quadraui::AppMenuState::default(),
            )),
            menu_bar_rect: std::cell::Cell::new(quadraui::Rect::default()),
            hamburger_stale_click_guard: false,
            global_status_rect: std::cell::Cell::new(quadraui::Rect::default()),
            command_line_rect: std::cell::Cell::new(quadraui::Rect::default()),
            cmd_sel: std::cell::Cell::new(None),
            cmd_dragging: std::cell::Cell::new(false),
            dap_sidebar: {
                let mut s = crate::render::SidebarHost::new(
                    "dap-sidebar",
                    &[
                        quadraui::SidebarSectionDef::new("vars", "VARIABLES"),
                        quadraui::SidebarSectionDef::new("watch", "WATCH"),
                        quadraui::SidebarSectionDef::new("stack", "CALL STACK"),
                        quadraui::SidebarSectionDef::new("bps", "BREAKPOINTS"),
                    ],
                );
                s.sidebar.navigation_mode = quadraui::NavigationMode::Selection;
                std::rc::Rc::new(std::cell::RefCell::new(s))
            },
            dap_sidebar_body_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            explorer_tree: std::rc::Rc::new(std::cell::RefCell::new(crate::render::TreeHost::new(
                "explorer-tree",
            ))),
            explorer_rows: Vec::new(),
            explorer_expanded: {
                let mut set = std::collections::HashSet::new();
                set.insert(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
                set
            },
            explorer_new_entry_pending: None,
            explorer_tree_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            explorer_viewport_rows: std::cell::Cell::new(0),
            explorer_toolbar_hits: std::cell::RefCell::new(Vec::new()),
            debug_toolbar_visible: false,
            debug_toolbar_layout: std::cell::RefCell::new(None),
            debug_button_hovered: None,
            debug_button_pressed: None,
            dap_session_active: false,
            acp_sessions: vec![crate::core::acp_session::AcpSession::new()],
            acp_active_session: 0,
            acp_session_index: crate::core::acp_sessions::AcpSessionIndex::load(),
            acp_pending_resume: None,
            acp_startup_reopen_attempted: false,
            acp_pending_attachment: None,
            acp_manual_attachments: Vec::new(),
            acp_pending_symbol_mentions: Vec::new(),
            lsp_pending_ai_mention_symbols: None,
            ai_mention_symbol_query: String::new(),
            ai_mention_symbol_cache: Vec::new(),
            sidebar_focus_requested: false,
            change_review: None,
            change_review_diff_rect: std::cell::Cell::new(quadraui::Rect::default()),
            review_target: None,
            review_card_id: None,
            review_comment_target: None,
            review_findings_serializer: crate::core::review::markdown_findings_serializer,
            acp_current_turn_entries: Vec::new(),
            acp_turn_checkpoints: Vec::new(),
            acp_turn_checkpoint_counter: 0,
            turn_review_checkpoint_id: None,
            dap_manager: None,
            dap_stopped_thread: None,
            dap_breakpoints: HashMap::new(),
            dap_seq_initialize: None,
            dap_seq_launch: None,
            dap_current_line: None,
            dap_stack_frames: Vec::new(),
            dap_variables: Vec::new(),
            dap_output_lines: Vec::new(),
            dap_ansi_carry: String::new(),
            dap_active_frame: 0,
            dap_expanded_vars: HashSet::new(),
            dap_child_variables: HashMap::new(),
            dap_eval_result: None,
            dap_pending_vars_ref: 0,
            dap_primary_scope_name: String::new(),
            dap_primary_scope_ref: 0,
            dap_scope_groups: Vec::new(),
            dap_sidebar_section: DebugSidebarSection::Variables,
            dap_sidebar_selected: 0,
            dap_sidebar_scroll: [0; 4],
            dap_sidebar_section_heights: [0; 4],
            dap_sidebar_action_hits: std::cell::RefCell::new(Vec::new()),
            debug_output_scroll: 0,
            debug_output_auto_scroll: true,
            scroll_surfaces: std::cell::RefCell::new(Vec::new()),
            paint_viewport_cols: std::cell::RefCell::new(HashMap::new()),
            dap_watch_expressions: Vec::new(),
            dap_watch_values: Vec::new(),
            dap_launch_configs: Vec::new(),
            dap_selected_launch_config: 0,
            bottom_panel_kind: BottomPanelKind::Terminal,
            bottom_tab_bar_hits: std::cell::RefCell::new(None),
            terminal_toolbar_hits: std::cell::RefCell::new(None),
            bottom_panel_geometry: std::cell::RefCell::new(None),
            terminal_split_layout: std::cell::RefCell::new(None),
            toast_layout: std::cell::RefCell::new(None),
            command_center_layout: std::cell::RefCell::new(None),
            dap_pending_launch: None,
            bottom_panel_open: false,
            dap_wants_sidebar: false,
            dap_pending_watch_seqs: HashMap::new(),
            dap_pre_launch_done: false,
            dap_deferred_lang: None,
            last_jump_pos: None,
            last_edit_pos: None,
            last_insert_pos: None,
            last_change_start: None,
            last_change_end: None,
            visual_mark_start: None,
            visual_mark_end: None,
            global_marks: HashMap::new(),
            last_visual_anchor: None,
            last_visual_cursor: None,
            last_visual_mode: Mode::Normal,
            last_visual_locked: false,
            change_list: Vec::new(),
            change_list_pos: 0,
            last_inserted_text: String::new(),
            last_ex_command: None,
            pending_undojoin: None,
            last_substitute: None,
            last_sub_replacement: String::new(),
            yank_highlight: None,
            bracket_match: None,
            showmatch_flash: None,
            insert_ctrl_r_pending: false,
            insert_ctrl_g_pending: false,
            insert_ctrl_k_pending: None,
            insert_ctrl_x_pending: false,
            custom_digraphs: HashMap::new(),
            insert_ctrl_o_active: false,
            insert_enter_col: 0,
            insert_enter_line: 0,
            insert_indent_only_line: None,
            insert_last_key_char: None,
            insert_ctrl_v_pending: false,
            insert_ctrl_v_numeric: None,
            insert_vertical_want_col: None,
            visual_block_insert_info: None,
            insert_open_count: 0,
            insert_open_indent: String::new(),
            insert_repeat_count: 0,
            force_motion_mode: None,
            extension_state: ExtensionState::load(),
            prompted_extensions: HashSet::new(),
            ext_registry: registry::load_cache(),
            ext_registry_fetching: false,
            ext_registry_rx: None,
            ext_registry_quiet: false,
            ext_readme_rx: None,
            ext_readme_pending_name: String::new(),
            ext_readme_pending_display: String::new(),
            ext_readme_show_missing_message: false,
            ext_scripts_fetch_rx: Vec::new(),
            tool_acquire_tasks: HashMap::new(),
            tool_acquire_groups: HashMap::new(),
            ext_sidebar: {
                let mut s = crate::render::SidebarHost::new(
                    "ext-sidebar",
                    &[
                        quadraui::SidebarSectionDef::new("installed", "INSTALLED"),
                        quadraui::SidebarSectionDef::new("available", "AVAILABLE"),
                    ],
                );
                s.sidebar.navigation_mode = quadraui::NavigationMode::Selection;
                s.sidebar.scroll_mode = quadraui::ScrollMode::WholePanel;
                s.sidebar.allow_collapse = true;
                std::rc::Rc::new(std::cell::RefCell::new(s))
            },
            ext_sidebar_body_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            ext_sidebar_has_focus: false,
            ext_sidebar_selected: 0,
            ext_sidebar_query: String::new(),
            ext_sidebar_sections_expanded: [true, true],
            ext_sidebar_input_active: false,
            ext_sidebar_panel_scroll: 0.0,
            pending_ext_remove: None,
            pending_git_remote_op: None,
            pending_sc_discard: None,
            board_has_focus: false,
            board_model: None,
            board_error: None,
            board_fetching: false,
            board_rx: None,
            board_last_refresh: None,
            board_last_tick: None,
            board_layout: std::cell::RefCell::new(None),
            board_client: std::sync::Arc::new(crate::core::tool_client::SubprocessToolClient),
            pending_board_action: None,
            board_action_running: false,
            board_action_rx: None,
            document_client: std::sync::Arc::new(crate::core::tool_client::SubprocessToolClient),
            settings_has_focus: false,
            settings_selected: 1,
            settings_scroll_top: 0,
            settings_form_controller: std::cell::RefCell::new(crate::render::FormHost::new(
                "settings",
            )),
            settings_form_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            settings_modal_open: false,
            settings_query: String::new(),
            settings_input_active: false,
            settings_editing: None,
            settings_edit_buf: String::new(),
            settings_collapsed: vec![false; super::settings::setting_categories().len()],
            ext_settings: HashMap::new(),
            ext_settings_collapsed: HashMap::new(),
            ext_settings_editing: None,
            line_annotations: HashMap::new(),
            blame_annotations_active: false,
            blame_rx: None,
            decor: crate::core::buffer::DecorState::default(),
            async_shell_tasks: HashMap::new(),
            async_shell_last_exit: HashMap::new(),
            async_shell_last_exit_order: VecDeque::new(),
            plugin_timers: HashMap::new(),
            plugin_timer_seq: 0,
            plugin_spawns: HashMap::new(),
            plugin_pickers: HashMap::new(),
            plugin_terminals: HashMap::new(),
            plugin_http_requests: HashMap::new(),
            plugin_fs_ops: HashMap::new(),
            ai_ghost_text: None,
            ai_ghost_alternatives: Vec::new(),
            ai_ghost_alt_idx: 0,
            ai_completion_ticks: None,
            ai_completion_rx: None,
            ai_completion_prefix_tail: String::new(),
            ai_has_focus: false,
            ai_leader_toggle_pending: String::new(),
            ai_rx: None,
            ai_chat: std::rc::Rc::new(std::cell::RefCell::new(quadraui::Chat::new("vimcode:ai"))),
            ai_chat_state: std::rc::Rc::new(
                std::cell::RefCell::new(quadraui::ChatState::default()),
            ),
            ai_chat_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            ai_plan_expanded: false,
            ai_plan_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            ai_plan_layout: std::cell::RefCell::new(None),
            md_preview_links: HashMap::new(),
            swap_write_needed: HashSet::new(),
            swap_last_write: std::time::Instant::now(),
            pending_swap_recovery: None,
            pending_crash_report: None,
            dialog: None,
            spell_checker: None,
            spell_suggestions: None,
            vscode_pending_ctrl_k: false,
            vscode_undo_group_open: false,
            vscode_undo_cursor: (0, 0),
            ext_panels: HashMap::new(),
            ext_panel_items: HashMap::new(),
            ext_panel_active: None,
            ext_panel_has_focus: false,
            ext_panel_selected: 0,
            ext_panel_scroll_top: 0,
            plugin_views: HashMap::new(),
            plugin_view_form_controller: std::cell::RefCell::new(crate::render::FormHost::new(
                "plugin-view",
            )),
            plugin_view_form_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            plugin_view_render_depth: 0,
            plugin_view_text_edit: None,
            plugin_view_combo_edit: None,
            plugin_view_combo_dropdown_layout: std::cell::RefCell::new(None),
            plugin_view_number_edit: None,
            plugin_view_tab_selected: 0,
            plugin_view_tab_scroll_top: 0,
            plugin_view_tab_form_controller: std::cell::RefCell::new(crate::render::FormHost::new(
                "plugin-view-tab",
            )),
            plugin_view_tab_form_rect: std::cell::Cell::new(quadraui::Rect::new(
                0.0, 0.0, 0.0, 0.0,
            )),
            plugin_view_tab_pending_refresh: Vec::new(),
            plugin_view_tree_controller: std::rc::Rc::new(std::cell::RefCell::new(
                crate::render::TreeHost::new("plugin-view-tree"),
            )),
            plugin_view_tab_tree_controller: std::rc::Rc::new(std::cell::RefCell::new(
                crate::render::TreeHost::new("plugin-view-tab-tree"),
            )),
            plugin_view_list_layout: std::cell::RefCell::new(None),
            plugin_view_tab_list_layout: std::cell::RefCell::new(None),
            welcome_list_layout: std::cell::RefCell::new(None),
            welcome_button_layout: std::cell::RefCell::new(None),
            welcome_focus: WelcomeFocus::default(),
            plugin_view_chart_layout: std::cell::RefCell::new(None),
            plugin_view_tab_chart_layout: std::cell::RefCell::new(None),
            plugin_view_message_list_line_height: std::cell::Cell::new(0.0),
            plugin_view_tab_message_list_line_height: std::cell::Cell::new(0.0),
            plugin_view_table_layout: std::cell::RefCell::new(None),
            plugin_view_tab_table_layout: std::cell::RefCell::new(None),
            plugin_view_table_col_overrides: HashMap::new(),
            plugin_view_table_sort: HashMap::new(),
            plugin_view_table_multi_selected: HashMap::new(),
            plugin_view_table_selection_anchor: HashMap::new(),
            plugin_view_table_resize_drag: None,
            ext_panel_table_col: 0,
            plugin_view_tab_table_col: 0,
            plugin_view_dock_selected: 0,
            plugin_view_dock_scroll_top: 0,
            plugin_view_dock_form_controller: std::cell::RefCell::new(
                crate::render::FormHost::new("plugin-view-dock"),
            ),
            plugin_view_dock_form_rect: std::cell::Cell::new(quadraui::Rect::new(
                0.0, 0.0, 0.0, 0.0,
            )),
            plugin_view_dock_table_col: 0,
            ext_panel_row_focus: 0,
            plugin_view_tab_row_focus: 0,
            plugin_view_dock_row_focus: 0,
            plugin_view_modal: None,
            plugin_view_modal_selected: 0,
            plugin_view_modal_scroll_top: 0,
            plugin_view_modal_form_controller: std::cell::RefCell::new(
                crate::render::FormHost::new("plugin-view-modal"),
            ),
            plugin_view_modal_form_rect: std::cell::Cell::new(quadraui::Rect::new(
                0.0, 0.0, 0.0, 0.0,
            )),
            plugin_view_modal_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            plugin_view_modal_table_col: 0,
            plugin_view_modal_row_focus: 0,
            plugin_view_modal_prev_focus: None,
            plugin_views_float: HashMap::new(),
            plugin_view_float_form_controller: std::cell::RefCell::new(
                crate::render::FormHost::new("plugin-view-float"),
            ),
            ext_panel_sections_expanded: HashMap::new(),
            ext_panel_tree_expanded: HashMap::new(),
            ext_panel_input_text: HashMap::new(),
            ext_panel_input_active: false,
            ext_panel_focus_pending: None,
            ext_panel_context_menu_pending: None,
            ext_panel_help_open: false,
            ext_panel_help_bindings: HashMap::new(),
            ext_plugin_names: HashMap::new(),
            ext_panel_content_rect: std::cell::Cell::new(quadraui::Rect::new(0.0, 0.0, 0.0, 0.0)),
            ext_panel_tree_layout: std::cell::RefCell::new(None),
            ext_panel_toolbar_hits: std::cell::RefCell::new(Vec::new()),
            notifications: Vec::new(),
            next_notification_id: 1,
            toasts: Vec::new(),
            next_toast_id: 1,
            toast_focus: quadraui::compose::ToastStackController::new(),
            editor_hover: None,
            editor_hover_dwell: None,
            editor_hover_dismiss_at: None,
            lsp_hover_null_pos: None,
            lsp_hover_request_pos: None,
            editor_hover_has_focus: false,
            editor_hover_content: HashMap::new(),
            tab_hover_tooltip: None,
            gutter_hover_window: None,
            perf_log: None,
            panel_hover: None,
            panel_hover_dwell: None,
            panel_hover_dismiss_at: None,
            panel_hover_registry: HashMap::new(),
            context_menu: None,
            diff_selected_file: None,
            pending_move: None,
            pending_delete: None,
            explorer_needs_refresh: false,
            pending_platform_actions: Vec::new(),
            backend_caps: quadraui::BackendCaps::empty(),
            explorer_rename: None,
            explorer_new_entry: None,
            // The panel list — order, ids, titles, tooltips — is built from
            // `sidebar::engine_app_shell_panel_definitions` rather than a
            // hand-transcribed literal, so this shadow `ShellView` (which
            // `App::shell_config` reads through `app_shell.panels()` on every GUI
            // backend) can no longer silently drift out of order with
            // `sidebar::FIXED_ACTIVITY_PANEL_IDS` — the same constant the TUI
            // shell's `build_shell_config` iterates directly. Both sources of
            // truth must stay synchronized.
            app_shell: quadraui::ShellView::new(
                sidebar::engine_app_shell_panel_definitions(),
                SIDEBAR_WIDTH_PLACEHOLDER_LH,
            )
            .with_status_bar_under_main_column(),
            file_watcher: None,
            file_watcher_rx: None,
            file_watcher_pending: HashSet::new(),
            accelerators: Vec::new(),
            idle_last_file_check: std::time::Instant::now(),
            ai_spinner_frame: 0,
        };
        // A freshly-built `ShellView` (above) defaults `sidebar_visible: true`,
        // so this only ever needs to *hide* it here — but it's expressed via the
        // same bidirectional `Engine::sync_app_shell_sidebar_visibility` every
        // other caller uses rather than a second copy of the `autohide_panels` /
        // `explorer_visible` derivation, so the formula lives in exactly one place.
        engine.sync_app_shell_sidebar_visibility();
        engine.init_file_watcher();
        // Register Phase B.2 accelerators (terminal maximize for now).
        engine.register_default_accelerators();
        // If vscode mode is configured, start in Insert mode with menu visible
        if engine.is_vscode_mode() {
            engine.mode = Mode::Insert;
            engine.menu_bar_visible = true;
        }
        engine.rebuild_user_keymaps();
        engine.rebuild_user_abbrevs();
        engine.ensure_spell_checker();
        // Sync the syntax-highlighting line-count threshold before any file
        // is opened via restore_session_files / CLI args, so huge buffers
        // skip the expensive initial tree-sitter parse.
        crate::core::buffer_manager::set_syntax_max_lines(engine.settings.syntax_max_lines);
        // Sync undo-tree settings the same way, before any file is
        // opened: `undolevels` bounds tree growth on every commit,
        // `undofile`/`undodir` decide whether/where a freshly-opened file's
        // undo history gets loaded from.
        crate::core::buffer_manager::set_undo_levels(engine.settings.undolevels);
        crate::core::undofile::set_enabled(engine.settings.undofile);
        crate::core::undofile::set_dir(&engine.settings.undodir);
        engine.explorer_rebuild_rows();
        // Record the startup position for `seed_jump_list_if_line_left` —
        // see that function's doc comment.
        engine.startup_jump_entry = Some(engine.current_jump_entry());
        engine
    }

    /// Shared post-construction startup: load plugins, fetch extension
    /// registry, then either open the CLI-supplied path or restore the
    /// previous session.  Both TUI and GTK call this identically.
    pub fn startup(&mut self, file_path: Option<&Path>) {
        self.startup_inner(file_path, true, true);
    }

    /// [`Engine::startup`] minus the per-workspace session restore — the
    /// constructor deterministic-geometry tests must use.
    ///
    /// [`Engine::new_for_test`] is **not** sufficient on its own.  It builds
    /// the engine from in-memory `Settings::default()` / `SessionState::default()`,
    /// but `startup(None)` then calls `restore_session_files()`, which performs
    /// a *second, independent* disk read —
    /// `SessionState::load_for_workspace(&self.cwd)` — keyed on the process's
    /// `current_dir()` at construction time and entirely unrelated to whichever
    /// `Settings`/`SessionState` the engine was built with.
    /// `SessionState::save_for_workspace` is stubbed out under `cfg(test)`, but
    /// `load_for_workspace` deliberately is not (several tests write a workspace
    /// session file and assert it is restored).  So on a machine that happens to
    /// have a real `~/.config/vimcode/sessions/<hash>.json` for the checkout the
    /// test binary runs in — entirely plausible for a self-hosting editor whose
    /// developers edit it with itself — `startup(None)` reopens that session's
    /// files and splits, `new_tab()` allocates a fresh `WindowId` per extra
    /// file, and `windows.len()` stops being 1.  Geometry measured against that
    /// layout is then machine-dependent.
    ///
    /// This entry point skips the restore entirely, so the resulting engine
    /// depends on nothing but its in-memory defaults and the explicit
    /// `file_path` argument.
    ///
    /// For the same reason it also skips the *other* two ambient reads
    /// `startup` performs — `plugin_init()` (loads and **executes** every
    /// `.lua` script in the developer's real
    /// `~/.config/vimcode/{plugins,extensions}/`, then fires `VimEnter`) and
    /// `ext_refresh_quiet()` (spawns a thread that fetches the remote
    /// extension registry over the network). Both make driver-tier tests
    /// depend on the machine they run on: a user plugin that hooks `ModeChanged` /
    /// `InsertEnter` / `cursor_move` can call `vimcode.buf.set_cursor` or
    /// `set_lines` *synchronously inside a keystroke*, so an installed
    /// plugin silently rewrites what a `TuiDriver` test types. That is how
    /// `gp_charwise_multiline_lands_cursor_on_rendered_last_pasted_char_via_shell_app`
    /// failed on one machine while passing on every other — reproduced
    /// exactly by pointing `$HOME` at a config dir holding a two-line
    /// `ModeChanged` plugin. Tests must exercise vimcode, not vimcode plus
    /// whatever the developer happens to have installed.
    pub fn startup_without_session_restore(&mut self, file_path: Option<&Path>) {
        self.startup_inner(file_path, false, false);
    }

    /// `true` once the engine has entered the explicit no-workspace state
    /// (see [`Engine::startup_into_no_workspace`]): no folder or file was
    /// opened at startup, the process cwd was not adopted as the workspace,
    /// and no previous session was restored.
    ///
    /// `workspace_root` is the existing sentinel for "no workspace open" —
    /// [`Engine::open_branch_review`]'s own "no workspace open" error already
    /// treats a `None` the same way. [`Engine::new_from_state`] always seeds
    /// `workspace_root` from the process cwd, so outside of
    /// `startup_into_no_workspace` this is `false` for every real launch.
    pub fn has_no_workspace(&self) -> bool {
        self.workspace_root.is_none()
    }

    /// Entry point for a no-arg GUI launch: unlike [`Engine::startup`], this
    /// does **not** adopt the process cwd as the workspace and does **not**
    /// restore the previous session. The editor opens with an empty region,
    /// the explorer forced collapsed (see
    /// [`Engine::derived_sidebar_visible`]), and zero files open.
    ///
    /// Still performs the two ambient startup reads `startup` does
    /// (`plugin_init`/`ext_refresh_quiet`, i.e. `load_ambient_state = true`
    /// below) — only the file-vs-session branch of [`Engine::startup_inner`]
    /// is skipped, by clearing `workspace_root` first and passing neither a
    /// path nor `restore_session`.
    ///
    /// `vimcode <dir>`/`vimcode <file>` launches never call this — they keep
    /// calling [`Engine::startup`] exactly as before, so passing a path on
    /// the command line is unaffected by this state.
    pub fn startup_into_no_workspace(&mut self) {
        self.startup_into_no_workspace_inner(true);
    }

    /// [`Engine::startup_into_no_workspace`] minus the two ambient startup
    /// reads — the deterministic test entry point must use, for the same
    /// reason [`Engine::startup_without_session_restore`] skips them (see its
    /// doc): a real `~/.config/vimcode/plugins/*.lua` or a live network fetch
    /// would make a driver-tier test depend on the machine it runs on.
    #[cfg(test)]
    pub(crate) fn startup_into_no_workspace_for_test(&mut self) {
        self.startup_into_no_workspace_inner(false);
    }

    fn startup_into_no_workspace_inner(&mut self, load_ambient_state: bool) {
        self.workspace_root = None;
        self.startup_inner(None, false, load_ambient_state);
        self.sync_app_shell_sidebar_visibility();
    }

    /// Before opening a *file* at startup (as opposed to a folder, which
    /// [`Engine::open_folder`] already repoints `cwd`/`workspace_root` for),
    /// adopt the file's own git repo root — or, if it isn't inside one, its
    /// immediate parent directory — as `cwd`/`workspace_root`, but **only**
    /// when `path` is not already reachable from the existing `cwd` (i.e. only
    /// when the two are unrelated).
    ///
    /// Without this, `cwd` stays whatever the process's actual working
    /// directory happened to be at `Engine::new()` time, which is only ever
    /// correct by accident: a terminal launch (`cd workspace && vimcode
    /// main.rs`) already starts the process inside the workspace, so the
    /// accident is reliable there, but a native-GUI launch that hands over an
    /// absolute path without first `cd`ing anywhere — a desktop shortcut with
    /// no "Start in" folder, a file-association "Open with" launch — leaves
    /// `cwd` pointing at some unrelated directory with no git repo at all.
    /// Every git-backed feature keyed on `self.cwd` (`git::find_repo_root
    /// (&self.cwd)`, chiefly `sc_refresh`'s Source Control panel and the
    /// Explorer's git-status indicators) then queries the wrong directory and
    /// comes back empty forever, no matter how many times the user refreshes.
    ///
    /// Deliberately a no-op when `path` is already under `cwd` (the ordinary
    /// terminal-launch case above, including a file several directories deep in
    /// the workspace): that case was already correct, and second-guessing it by
    /// always repointing `cwd` at the file's *immediate* parent would itself be
    /// a regression — it would narrow the Explorer/workspace root to a
    /// subdirectory on every launch that opens a nested file, where today it
    /// stays at the real workspace root.
    ///
    /// Also a no-op when `cwd` is *itself* already inside a git repo, even if
    /// that repo isn't the file's own: the reported issue is specifically a
    /// launch `cwd` with no repo at all (a desktop shortcut, a file-association
    /// "Open with" launch), not an ordinary `cd ~/myrepo && vimcode
    /// ~/.gitconfig`. Repointing `cwd` in the latter case would be a *new*
    /// regression of its own: it would silently move the Explorer tree,
    /// quick-open search root, and per-workspace session key from `~/myrepo` to
    /// `$HOME` (or to `.gitconfig`'s own repo, if it has one) merely because
    /// the user opened an unrelated file by absolute path — neither VS Code
    /// nor vim does that.
    ///
    /// Only mutates the in-memory `cwd`/`workspace_root` fields, not the
    /// process's actual working directory (unlike `open_folder`, which also
    /// calls `std::env::set_current_dir`) — this runs once at startup, and
    /// changing the real process cwd here would be observable by any other code
    /// (or concurrently-running test) that calls `std::env::current_dir()` for
    /// an unrelated reason.
    fn adopt_cwd_for_startup_file(&mut self, path: &Path) {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        };
        let absolute = absolute.canonicalize().unwrap_or_else(|_| absolute.clone());
        let cwd = self.cwd.canonicalize().unwrap_or_else(|_| self.cwd.clone());
        if absolute.starts_with(&cwd) {
            return;
        }
        if git::find_repo_root(&cwd).is_some() {
            return;
        }
        let Some(parent) = absolute.parent() else {
            return;
        };
        let new_cwd = git::find_repo_root(parent).unwrap_or_else(|| parent.to_path_buf());
        self.cwd = new_cwd.clone();
        self.workspace_root = Some(new_cwd.clone());
        // Mirrors `open_folder`'s own clear+insert: without
        // this, `explorer_reveal_path`'s `target.strip_prefix(&root)` is
        // the *only* thing that would seed `explorer_expanded` with the
        // new root, and it compares the caller's possibly-uncanonicalised
        // `path` against this method's canonicalised `new_cwd` — a
        // mismatched spelling (a Windows 8.3 short path, a symlinked
        // launch path, `/tmp` vs `/private/tmp` on macOS) makes that strip
        // fail silently, leaving the Explorer painting a single collapsed
        // root row on exactly the launch this fix targets.
        self.explorer_expanded.clear();
        self.explorer_expanded.insert(new_cwd);
    }

    /// Shared body of [`Engine::startup`] and
    /// [`Engine::startup_without_session_restore`].
    ///
    /// `load_ambient_state` covers the two startup steps that read (and
    /// run) whatever is on the host machine — user plugins/extensions and
    /// the remote extension registry. Production startup wants them; the
    /// deterministic test entry point must not have them.
    fn startup_inner(
        &mut self,
        file_path: Option<&Path>,
        restore_session: bool,
        load_ambient_state: bool,
    ) {
        if load_ambient_state {
            self.plugin_init();
            self.ext_refresh_quiet();
        }
        if let Some(path) = file_path {
            if path.is_dir() {
                self.open_folder(path);
            } else {
                self.adopt_cwd_for_startup_file(path);
                let _ = self.open_file_with_mode(path, OpenMode::Permanent);
                // A launch argument names one specific file to edit, so the
                // explorer side panel starts collapsed (matching `nvim
                // <file>` / `code <file>`) rather than showing whatever the
                // ambient `explorer_visible_on_startup` setting would
                // otherwise display. `file_argument_startup` makes
                // `derived_sidebar_visible` return `false` for this launch;
                // the `sync_app_shell_sidebar_visibility()` call below
                // pushes that onto the shadow `app_shell` immediately, and
                // `App::shell_config()` reads the same formula to seed the
                // real runner before its first frame — see that field's own
                // doc for where it gets cleared again once an explicit
                // sidebar action consumes the force.
                self.file_argument_startup = true;
                self.sync_app_shell_sidebar_visibility();
            }
        } else if restore_session {
            self.restore_session_files();
        }
        if load_ambient_state {
            self.offer_crash_report_if_pending();
        }
    }

    /// Run all periodic background work. Call once per idle tick from either
    /// backend. Returns `true` if a redraw is needed.
    ///
    /// Backend-specific follow-ups that remain outside this method:
    /// - `format_save_quit_ready` — backends must check and trigger exit
    /// - `pending_terminal_command` — needs backend-supplied terminal size
    /// - `ext_panel_focus_pending` — extension panel reveals (needs dynamic
    ///   ShellView panels)
    /// - `explorer_needs_refresh` — GTK calls `App::refresh_file_tree`
    /// - SC/explorer periodic auto-refresh — gated on sidebar visibility
    /// - Settings file auto-reload
    /// - `post_draw_apply_widths` — paint-time, not idle-time; both backends
    ///   call it once per tick anyway (see that method's own doc for exactly
    ///   where)
    /// - `tab_switcher_confirm`'s hold-to-cycle auto-confirm timer — both
    ///   backends *call* it from `tick`, but neither backend ever arms the
    ///   deadline it checks. Not a tick asymmetry to converge: it is equally
    ///   dead on both backends today, and wiring the real hold-to-cycle
    ///   gesture is separate feature work.
    pub fn poll_idle(&mut self) -> bool {
        let mut redraw = false;
        redraw |= self.process_pending_sidebar();
        redraw |= self.flush_cursor_move_hook();
        redraw |= self.flush_cursor_moved_event();
        self.lsp_flush_changes();
        redraw |= self.poll_lsp();
        redraw |= self.poll_acp();
        redraw |= self.tick_ai_spinner();
        if self.poll_project_search() {
            self.search_switch_to_results();
            redraw = true;
        }
        redraw |= self.poll_project_replace();
        redraw |= self.poll_terminal();
        redraw |= self.poll_dap();
        redraw |= self.poll_ext_registry();
        redraw |= self.poll_ext_readme();
        redraw |= self.poll_ext_scripts();
        redraw |= self.poll_tool_acquire();
        redraw |= self.poll_sc_diff();
        self.tick_board();
        self.tick_board_provider_freshness();
        redraw |= self.poll_board();
        redraw |= self.poll_board_action();
        redraw |= self.poll_ai();
        redraw |= self.poll_async_shells();
        redraw |= self.poll_plugin_timers();
        redraw |= self.poll_plugin_spawns();
        redraw |= self.poll_plugin_http();
        redraw |= self.poll_plugin_fs();
        redraw |= self.poll_panel_hover();
        redraw |= self.poll_editor_hover();
        redraw |= self.poll_blame();
        redraw |= self.tick_ai_completion();
        self.ai_mention_tick();
        redraw |= self.tick_syntax_debounce();
        redraw |= self.tick_keymap_timeout();
        self.tick_swap_files();
        self.tick_file_watcher();
        redraw |= self.tick_git_branch();
        if self.prune_toasts() {
            redraw = true;
        }
        if !self.notifications.is_empty() {
            redraw = true;
        }
        self.tick_notifications();
        if self.idle_last_file_check.elapsed() >= std::time::Duration::from_secs(2) {
            self.idle_last_file_check = std::time::Instant::now();
            redraw |= self.check_file_changes();
        }
        redraw
    }

    /// Create an engine with a file loaded (or empty buffer for new file).
    #[cfg(test)]
    pub fn open(path: &Path) -> Self {
        let mut engine = Self::new_for_test();

        // Replace the default empty buffer with the file
        let old_buffer_id = engine.active_buffer_id();
        let _ = engine.buffer_manager.delete(old_buffer_id, true);

        match engine.buffer_manager.open_file(path) {
            Ok(buffer_id) => {
                engine
                    .buffer_manager
                    .apply_language_map(buffer_id, &engine.settings.language_map);
                // Update the window to point to the new buffer
                if let Some(window) = engine.windows.get_mut(&engine.active_window_id()) {
                    window.buffer_id = buffer_id;
                }
                // Restore saved cursor/scroll position from previous session
                let view = engine.restore_file_position(buffer_id);
                if let Some(window) = engine.windows.get_mut(&engine.active_window_id()) {
                    window.view = view;
                }
                engine.refresh_git_diff(buffer_id);
                engine.lsp_did_open(buffer_id);
                if !path.exists() {
                    engine.message = format!("\"{}\" [New File]", path.display());
                }
            }
            Err(e) => {
                engine.message = format!("Error reading {}: {}", path.display(), e);
                // Create a new empty buffer since we deleted the old one
                let buffer_id = engine.buffer_manager.create();
                if let Some(window) = engine.windows.get_mut(&engine.active_window_id()) {
                    window.buffer_id = buffer_id;
                }
            }
        }

        engine.plugin_init();
        engine
    }

    // ── Notification helpers ─────────────────────────────────────────────────

    /// Push a new in-progress notification. Returns the notification ID.
    pub fn notify(&mut self, kind: NotificationKind, message: &str) -> u64 {
        let id = self.next_notification_id;
        self.next_notification_id += 1;
        self.notifications.push(Notification {
            id,
            kind,
            message: message.to_string(),
            done: false,
            created_at: std::time::Instant::now(),
            done_at: None,
        });
        id
    }

    /// Mark a notification as done (switches from spinner to bell).
    /// If `new_message` is `Some`, updates the display text.
    pub fn notify_done(&mut self, id: u64, new_message: Option<&str>) {
        if let Some(n) = self.notifications.iter_mut().find(|n| n.id == id) {
            n.done = true;
            n.done_at = Some(std::time::Instant::now());
            if let Some(msg) = new_message {
                n.message = msg.to_string();
            }
        }
    }

    /// Mark a notification as done by kind (useful when the caller didn't store the ID).
    pub fn notify_done_by_kind(&mut self, kind: &NotificationKind, new_message: Option<&str>) {
        for n in &mut self.notifications {
            if &n.kind == kind && !n.done {
                n.done = true;
                n.done_at = Some(std::time::Instant::now());
                if let Some(msg) = new_message {
                    n.message = msg.to_string();
                }
            }
        }
    }

    /// Remove a specific notification by ID.
    #[allow(dead_code)]
    pub fn dismiss_notification(&mut self, id: u64) {
        self.notifications.retain(|n| n.id != id);
    }

    /// Remove all completed notifications (bell icon click).
    pub fn dismiss_done_notifications(&mut self) {
        self.notifications.retain(|n| !n.done);
    }

    /// Auto-dismiss completed notifications after 5 seconds.
    /// Call from the backend poll loop.
    pub fn tick_notifications(&mut self) {
        let now = std::time::Instant::now();
        let timeout = std::time::Duration::from_secs(5);
        self.notifications.retain(|n| {
            if let Some(done_at) = n.done_at {
                now.duration_since(done_at) < timeout
            } else {
                true // in-progress notifications never auto-dismiss
            }
        });
    }

    /// Returns true if there are any active (in-progress) notifications.
    pub fn has_active_notifications(&self) -> bool {
        self.notifications.iter().any(|n| !n.done)
    }

    /// Returns true if there are any completed notifications waiting to be dismissed.
    pub fn has_done_notifications(&self) -> bool {
        self.notifications.iter().any(|n| n.done)
    }

    // ── Toasts ──────────────────────────────────────────────────────────────

    /// Push a transient toast popup. Auto-dismissed after `TOAST_LIFETIME`
    /// by `prune_toasts()` (run from `poll_idle`). Returns the toast id.
    pub fn push_toast(
        &mut self,
        title: &str,
        body: &str,
        severity: quadraui::ToastSeverity,
    ) -> u64 {
        self.push_toast_inner(title, body, severity, Vec::new(), false)
    }

    /// Push a toast with one or more action buttons and no auto-expiry:
    /// the offer stays until the user picks an action or
    /// dismisses it (×) — see `EngineToast::sticky`'s doc for why a 5s
    /// auto-expiry is wrong for a decision the user might not have looked
    /// up from yet. Single code path for every action toast vimcode pushes
    /// — `lsp_did_open`'s extension-recommendation offer is the
    /// only caller today.
    pub fn push_sticky_actions_toast(
        &mut self,
        title: &str,
        body: &str,
        severity: quadraui::ToastSeverity,
        actions: Vec<EngineToastAction>,
    ) -> u64 {
        self.push_toast_inner(title, body, severity, actions, true)
    }

    /// The "recommended extension" offer: `Install` (primary) and `Don't ask
    /// again`, VS Code's own wording pattern. `body` is one short line naming
    /// what installing adds (e.g. "Adds language support for Markdown.").
    pub fn push_extension_recommendation_toast(&mut self, name: &str, display_name: &str) -> u64 {
        self.push_sticky_actions_toast(
            &format!("Install the {display_name} extension?"),
            &format!("Adds language support for {display_name}."),
            quadraui::ToastSeverity::Info,
            vec![
                EngineToastAction {
                    kind: ToastActionKind::InstallExtension(name.to_string()),
                    primary: true,
                },
                EngineToastAction {
                    kind: ToastActionKind::DismissExtension(name.to_string()),
                    primary: false,
                },
            ],
        )
    }

    fn push_toast_inner(
        &mut self,
        title: &str,
        body: &str,
        severity: quadraui::ToastSeverity,
        actions: Vec<EngineToastAction>,
        sticky: bool,
    ) -> u64 {
        let id = self.next_toast_id;
        self.next_toast_id += 1;
        self.toasts.push(EngineToast {
            id,
            title: title.to_string(),
            body: body.to_string(),
            severity,
            created_at: std::time::Instant::now(),
            actions,
            sticky,
            progress_label: String::new(),
        });
        id
    }

    /// Drop toasts older than `TOAST_LIFETIME`. Sticky toasts are
    /// never auto-dropped here — only an explicit dismiss or action can
    /// remove them. Returns true if any were removed (so the caller can
    /// request a redraw).
    pub fn prune_toasts(&mut self) -> bool {
        let before = self.toasts.len();
        self.toasts
            .retain(|t| t.sticky || t.created_at.elapsed() < TOAST_LIFETIME);
        self.toasts.len() != before
    }

    /// Width of the `format_progress_body` block-character bar, in cells.
    ///
    /// quadraui's TUI toast box is sized from the *title* alone
    /// (`tui_toast_width`), then the body is word-wrapped/hard-truncated
    /// into whatever's left — as little as 10 columns at the 12-cell width
    /// floor (a 1-char title). The bar is one whitespace-free "word", so
    /// if it's wider than the narrowest body width, `wrap_text_lines`
    /// hard-truncates it with a trailing `…` and *every* fraction above
    /// the truncation point paints the same glyphs. Sizing the bar to fit
    /// the floor means it always renders in full, on its own wrapped line,
    /// regardless of title length.
    const PROGRESS_BAR_WIDTH: usize = 10;

    /// Render a progress/spinner state as plain toast body text: a
    /// percentage + block-character bar when `fraction` is known, or an
    /// indeterminate "Working…" message otherwise. Both backends already
    /// paint a toast body as plain text, so a progress toast needs no
    /// new overlay primitive or paint path — it degrades identically on
    /// TUI and GTK.
    ///
    /// The percentage is placed *before* the bar: on a narrow TUI toast
    /// the two wrap onto separate lines (the bar is `PROGRESS_BAR_WIDTH`
    /// cells, sized to fit even the narrowest box — see its doc), and
    /// leading with the percentage means the first body line always
    /// differs between fractions even if a future change widens the bar
    /// again and reintroduces truncation.
    fn format_progress_body(fraction: Option<f32>, label: &str) -> String {
        match fraction {
            Some(f) => {
                let f = f.clamp(0.0, 1.0);
                let pct = (f * 100.0).round() as u32;
                let filled = (f * Self::PROGRESS_BAR_WIDTH as f32).round() as usize;
                let bar: String =
                    "█".repeat(filled) + &"░".repeat(Self::PROGRESS_BAR_WIDTH - filled);
                if label.is_empty() {
                    format!("{pct}% {bar}")
                } else {
                    format!("{pct}% {bar} — {label}")
                }
            }
            None => {
                if label.is_empty() {
                    "Working…".to_string()
                } else {
                    format!("Working… {label}")
                }
            }
        }
    }

    /// Push a sticky progress/spinner toast and return its id. `fraction`
    /// is `0.0..=1.0` for a determinate progress bar, `None` for an
    /// indeterminate spinner. The toast is sticky (never auto-expires via
    /// `prune_toasts`) since a plugin drives its lifetime explicitly via
    /// `update_progress_toast`/`dismiss_toast`.
    pub fn push_progress_toast(&mut self, title: &str, fraction: Option<f32>, label: &str) -> u64 {
        let body = Self::format_progress_body(fraction, label);
        let id = self.push_toast_inner(
            title,
            &body,
            quadraui::ToastSeverity::Info,
            Vec::new(),
            true,
        );
        if let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id) {
            toast.progress_label = label.to_string();
        }
        id
    }

    /// Update an in-flight progress/spinner toast's body in place.
    /// Returns false if `id` does not match any live toast (e.g. the
    /// user dismissed it). `label = None` keeps the label last set by
    /// `push_progress_toast`/a previous call — only `Some("")` clears it —
    /// so redrawing just the bar (`progress_update(id, fraction)` with no
    /// label argument) can't silently wipe a label it was never told to
    /// change.
    pub fn update_progress_toast(
        &mut self,
        id: u64,
        fraction: Option<f32>,
        label: Option<&str>,
    ) -> bool {
        let Some(toast) = self.toasts.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        if let Some(label) = label {
            toast.progress_label = label.to_string();
        }
        let label = toast.progress_label.clone();
        toast.body = Self::format_progress_body(fraction, &label);
        true
    }

    /// Remove a toast by its plugin-visible id, regardless of `sticky`.
    /// Returns false if `id` does not match any live toast.
    pub fn dismiss_toast(&mut self, id: u64) -> bool {
        let before = self.toasts.len();
        self.toasts.retain(|t| t.id != id);
        self.toasts.len() != before
    }

    /// Dispatch a `ToastHit` from the cached `toast_layout` to the engine.
    /// Both backends call this with the result of
    /// `layout.hit_test(x, y)` and check the bool: true = consumed (don't
    /// let the click reach the editor underneath); false = empty hit,
    /// fall through to whatever was below the toast.
    pub fn handle_toast_hit(&mut self, hit: quadraui::ToastHit) -> bool {
        match hit {
            quadraui::ToastHit::Dismiss(widget_id) => {
                self.dismiss_toast_by_widget(&widget_id);
                true
            }
            quadraui::ToastHit::Action(widget_id) => {
                self.run_toast_action(&widget_id);
                true
            }
            quadraui::ToastHit::Body(_) => {
                // No consumer reacts to a body click; treat as consumed so
                // the click doesn't leak through to the editor under the
                // toast.
                true
            }
            quadraui::ToastHit::Empty => false,
        }
    }

    /// Remove a toast whose adapter-side widget id matches `widget_id`.
    /// Widget ids are formatted as `toast-{id}` by `build_toast_stack`.
    /// This is the × dismiss / `Escape` path — session-only, never
    /// persists anything (that's `ToastActionKind::DismissExtension`'s
    /// job, run through `run_toast_action` instead).
    fn dismiss_toast_by_widget(&mut self, widget_id: &quadraui::WidgetId) {
        let key = widget_id.as_str();
        if let Some(id) = key.strip_prefix("toast-").and_then(|s| s.parse().ok()) {
            self.dismiss_toast(id);
        }
    }

    /// Run the semantic action behind an action-button tap. Action button
    /// widget ids are formatted as `toast-action-{toast_id}-{index}` by
    /// `build_toast_stack` — `index` is the button's position in
    /// `EngineToast::actions`, matching the toast's own `toast-{id}` scheme.
    /// The toast is removed once its action has run — the offer has been answered
    fn run_toast_action(&mut self, widget_id: &quadraui::WidgetId) {
        let key = widget_id.as_str();
        let Some(rest) = key.strip_prefix("toast-action-") else {
            return;
        };
        let Some((toast_id_str, index_str)) = rest.rsplit_once('-') else {
            return;
        };
        let Some(target_id) = toast_id_str.parse::<u64>().ok() else {
            return;
        };
        let Some(index) = index_str.parse::<usize>().ok() else {
            return;
        };
        let Some(toast) = self.toasts.iter().find(|t| t.id == target_id) else {
            return;
        };
        let Some(action) = toast.actions.get(index).map(|a| a.kind.clone()) else {
            return;
        };
        self.toasts.retain(|t| t.id != target_id);
        match action {
            ToastActionKind::InstallExtension(name) => {
                self.ext_install_from_registry(&name);
            }
            ToastActionKind::DismissExtension(name) => {
                self.extension_state.mark_dismissed(&name);
                let _ = self.extension_state.save();
                self.message =
                    format!("Extension '{name}' dismissed — :ExtEnable {name} to re-enable");
            }
        }
    }

    /// Give the toast stack keyboard focus (`:Notifications` /
    /// `panel_keys.focus_notifications`) — the keyboard-only equivalent of
    /// clicking a toast's button, through quadraui's `ToastStackController`.
    /// Returns `false` (and leaves `self.message` set to say so) if there are
    /// no toasts to focus.
    pub fn focus_toast_stack(&mut self) -> bool {
        let Some(stack) = crate::render::build_toast_stack(self) else {
            self.message = "No notifications".to_string();
            return false;
        };
        self.toast_focus.give_focus(&stack)
    }

    /// Feed one `UiEvent` to the toast stack's keyboard-focus controller,
    /// called from `app.rs`'s shared `handle_key_press` before any vim-key
    /// dispatch. Returns `true` if the controller consumed the event (caller
    /// should stop and redraw), `false` if it should fall through to normal
    /// key handling.
    ///
    /// Cheap to call unconditionally: `ToastStackController::handle_event`
    /// only ever consumes a key when the stack has focus (given explicitly
    /// via `focus_toast_stack`) — every other key, and every key while
    /// unfocused, comes back `Handled::Ignored` untouched, so this can never
    /// steal a vim key.
    pub fn handle_toast_focus_key(&mut self, ui_event: &quadraui::UiEvent) -> bool {
        if !self.toast_focus.is_focused() {
            return false;
        }
        let Some(stack) = crate::render::build_toast_stack(self) else {
            // Focus flag stale (every toast gone by some other path) —
            // clear it defensively rather than leave a dangling focus.
            self.toast_focus.take_focus();
            return false;
        };
        match self.toast_focus.handle_event(ui_event, &stack) {
            quadraui::Handled::Event(quadraui::compose::ToastStackAction::Action(id)) => {
                self.handle_toast_hit(quadraui::ToastHit::Action(id));
                true
            }
            quadraui::Handled::Event(quadraui::compose::ToastStackAction::Dismiss(id)) => {
                self.handle_toast_hit(quadraui::ToastHit::Dismiss(id));
                true
            }
            quadraui::Handled::Event(quadraui::compose::ToastStackAction::FocusReturned)
            | quadraui::Handled::Consumed => true,
            quadraui::Handled::Ignored => false,
        }
    }

    // ─── Phase B.2: accelerator registry + UiEvent dispatch ──────────────
    //
    // Backends look up matches synchronously via `match_accelerator` from
    // their existing key handlers. On a match they fill a `UiEventContext`
    // (terminal cols + max-rows in their native units) and call
    // `handle_ui_event`. The engine owns the dispatch — no per-backend
    // duplication of the toggle + resize sequence.
    //
    // See `quadraui/docs/BACKEND_TRAIT_PROPOSAL.md` §11 for the design,
    // including why this is engine-owned (not backend-owned) for B.2.

    /// Register an accelerator. Re-registration with the same id replaces
    /// the prior entry (for live rebinding).
    ///
    /// Parsing delegates to [`quadraui::accelerator::parse_binding`]
    /// for the universal `KeyBinding` variants (`Save`, `Copy`, ... — fixed,
    /// vimcode-authored strings with an explicit modifier and no Cmd, so
    /// quadraui's more permissive grammar can't smuggle anything through
    /// them) — the per-variant match table now lives in exactly one place.
    ///
    /// `KeyBinding::Literal` is different: its string comes straight from
    /// user config (e.g. `panel_keys.toggle_terminal_maximize`) with no
    /// other validation at load time, so it is routed through
    /// [`crate::core::settings::parse_key_binding_named`] instead — the
    /// same guarded parser `keys.rs`/`render.rs` use — rather than
    /// quadraui's raw `parse_key_binding`. That guard rejects Cmd
    /// (`<D-...>`/`<M-...>`) bindings and bindings with no explicit
    /// modifier (`<t>`, `<F5>`). Without this, a malformed `<D-t>` config
    /// value would parse successfully (Cmd is simply dropped) and register as
    /// an accelerator that fires on a bare, unmodified `t` keypress.
    pub fn register_accelerator(&mut self, acc: Accelerator) {
        let parsed =
            match &acc.binding {
                KeyBinding::Literal(s) => crate::core::settings::parse_key_binding_named(s).map(
                    |(ctrl, shift, alt, key)| quadraui::accelerator::ParsedBinding {
                        modifiers: quadraui::Modifiers {
                            ctrl,
                            shift,
                            alt,
                            cmd: false,
                        },
                        key,
                    },
                ),
                other => quadraui::accelerator::parse_binding(other),
            };
        self.accelerators.retain(|r| r.acc.id != acc.id);
        self.accelerators
            .push(RegisteredAccelerator { acc, parsed });
    }

    /// Remove a previously-registered accelerator by id. No-op if not found.
    #[allow(dead_code)]
    pub fn unregister_accelerator(&mut self, id: &AcceleratorId) {
        self.accelerators.retain(|r| &r.acc.id != id);
    }

    /// Look up the registered accelerator (if any) that matches the given
    /// modifier+key combo. First-match-wins, scope-filtered (only `Global`
    /// scope is honoured; `Widget` and `Mode` scope are deferred to later).
    ///
    /// Backends pass the same `(ctrl, shift, alt, key_char, is_tab,
    /// is_space, is_escape)` shape their key handlers already destructure, so
    /// this slots into existing key-handler sites without translation.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn match_accelerator(
        &self,
        ctrl: bool,
        shift: bool,
        alt: bool,
        key_char: Option<char>,
        is_tab: bool,
        is_space: bool,
        is_escape: bool,
    ) -> Option<AcceleratorId> {
        for reg in &self.accelerators {
            if !matches!(reg.acc.scope, AcceleratorScope::Global) {
                continue;
            }
            let Some(ref parsed) = reg.parsed else {
                continue;
            };
            let key_name = &parsed.key;
            if parsed.modifiers.ctrl != ctrl
                || parsed.modifiers.shift != shift
                || parsed.modifiers.alt != alt
            {
                continue;
            }
            let matches = match key_name.as_str() {
                "Tab" | "tab" => is_tab,
                "Space" | "space" => is_space,
                "Escape" | "Esc" => is_escape,
                s if s.chars().count() == 1 => {
                    let want = s.chars().next().unwrap().to_ascii_lowercase();
                    key_char
                        .map(|c| c.to_ascii_lowercase() == want)
                        .unwrap_or(false)
                }
                _ => false,
            };
            if matches {
                return Some(reg.acc.id.clone());
            }
        }
        None
    }

    /// Dispatch a `UiEvent` to its engine-side handler. B.2 supports exactly
    /// one accelerator (`"terminal.toggle_maximize"`); other arms are no-ops
    /// for now.
    pub fn handle_ui_event(&mut self, ev: UiEvent, ctx: UiEventContext) {
        if let UiEvent::Accelerator(id, _mods) = ev {
            if id.as_str() == "terminal.toggle_maximize" {
                self.toggle_terminal_maximize();
                let effective = self.effective_terminal_panel_rows(ctx.terminal_max_rows);
                if self.terminal_panes.is_empty() {
                    self.terminal_new_tab(ctx.terminal_cols, effective);
                } else {
                    self.terminal_resize(ctx.terminal_cols, effective);
                }
            }
        }
    }

    /// Poll settings.json for changes and reload if modified externally.
    /// Returns `true` if settings were reloaded (caller should redraw).
    /// Self-saves (`:set`, settings panel) are detected via save_revision
    /// and skipped.
    pub fn check_settings_reload(&mut self) -> bool {
        let path = Settings::settings_file_path();
        let mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok());
        if mtime.is_none() || mtime == self.settings_mtime {
            return false;
        }
        self.settings_mtime = mtime;
        let cur_rev = crate::core::settings::save_revision();
        let is_self_save = cur_rev != self.settings_save_revision;
        self.settings_save_revision = cur_rev;
        if is_self_save {
            return false;
        }
        if let Ok(new_settings) = Settings::load_with_validation() {
            self.settings = new_settings;
            self.ensure_spell_checker();
            self.message = "Settings reloaded".to_string();
            true
        } else {
            false
        }
    }

    /// Register the built-in accelerators that ship with vimcode. Called
    /// once from `Engine::new()`. New accelerators added in B.4+ go here.
    /// Public so integration tests can re-run after resetting settings.
    pub fn register_default_accelerators(&mut self) {
        self.register_accelerator(Accelerator {
            id: AcceleratorId::new("terminal.toggle_maximize"),
            binding: KeyBinding::Literal(self.settings.panel_keys.toggle_terminal_maximize.clone()),
            scope: AcceleratorScope::Global,
            label: Some("Toggle terminal maximize".into()),
        });
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Return the number of visual rows a buffer line of `line_char_len` characters
/// List custom VSCode theme names from `~/.config/vimcode/themes/*.json`.
fn list_custom_theme_names() -> Vec<String> {
    let mut names = Vec::new();
    {
        let dir = paths::vimcode_config_dir().join("themes");
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "json") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        names.push(stem.to_string());
                    }
                }
            }
        }
    }
    names.sort();
    names
}

/// Returns true if `binary` is found and runnable.
///
/// Delegates to [`super::lsp_manager::resolve_command`] — the exact resolver
/// `LspManager` uses to launch servers — rather than walking `PATH` on its own.
/// Before this, install-time checks (this function) and server launch
/// used two different lookups: this one scanned only the process `PATH`, while
/// `resolve_command` also probes the Mason bin dir, `~/.local/bin`,
/// `~/.cargo/bin`, `~/go/bin`, `~/.dotnet/tools`, `~/.npm-global/bin` and the
/// Homebrew prefixes — directories a desktop-launched vimcode needs because it
/// doesn't inherit a login shell's `PATH`. The mismatch meant a successful
/// install into e.g. `~/.local/bin` was reported as "not found on PATH" and the
/// extensions sidebar kept re-offering an install for a tool that was already
/// present. One shared function means install checks, install finalization,
/// and server launch always agree on where a tool lives.
fn binary_on_path(binary: &str) -> bool {
    match super::lsp_manager::resolve_command(binary) {
        Some(path) => {
            super::lsp_manager::install_log(&format!(
                "[ext-check] FOUND {binary} at {}",
                path.display()
            ));
            true
        }
        None => {
            // Names every probed directory since `resolve_command` now
            // spans the Mason bin dir, `~/.local/bin`, and friends too.
            // A bare "NOT FOUND {binary}" would otherwise lose diagnostic
            super::lsp_manager::install_log(&format!(
                "[ext-check] NOT FOUND {binary} — looked in {}",
                super::lsp_manager::probed_tool_dirs_description(binary)
            ));
            false
        }
    }
}

// ── Auto-pair helpers ────────────────────────────────────────────────────────

/// Return the closing character for an auto-pair opener, or `None`.
fn auto_pair_closer(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        '`' => Some('`'),
        _ => None,
    }
}

/// Return true if `ch` is a closing bracket/quote that can be skipped over.
fn is_closing_pair(ch: char) -> bool {
    matches!(ch, ')' | ']' | '}' | '"' | '\'' | '`')
}

/// Return true if `ch` is a quote character (needs smart context check).
fn is_quote_char(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '`')
}

/// Convert a char index in `s` to a byte offset.
/// Returns `s.len()` if `char_idx` is at or beyond the end.
///
/// Thin wrapper over [`quadraui::text_util::char_to_byte_idx`].
/// Kept (rather than fully qualifying every call site below) since
/// `core::engine::keys` pulls this in via `use super::*`.
fn cmd_char_to_byte(s: &str, char_idx: usize) -> usize {
    quadraui::text_util::char_to_byte_idx(s, char_idx)
}

/// Compute wrap segment boundaries for a line, when `'wrap'` soft-wraps it.
/// Returns a list of `(start_char, end_char)` pairs.
///
/// `linebreak` selects which of Vim's two wrap behaviours to use (`:h
/// 'linebreak'`):
/// - `false` (Vim's own default): hard-break exactly at `viewport_cols`,
///   splitting a word mid-way if that's where the column falls.
/// - `true`: break at a word boundary (space, hyphen, or `/`) at or before
///   the column, so words are never split — falling back to a hard break
///   only when no boundary exists in the segment.
///
/// Purely a display-time choice: never mutates or reflows what's actually
/// stored in the buffer. Lives in `core/` (not `render.rs`, which imports
/// it from here) so `engine_visual_rows_for_line` below can share the exact
/// same wrap-point logic the painter uses — differences between these
/// implementations previously drifted the scroll-to-cursor math out of sync
/// with what actually painted whenever `'linebreak'` was on.
pub fn compute_word_wrap_segments(
    line: &str,
    viewport_cols: usize,
    linebreak: bool,
) -> Vec<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let total = chars.len();
    if viewport_cols == 0 || total <= viewport_cols {
        return vec![(0, total)];
    }
    let mut segments = Vec::new();
    let mut pos = 0;
    while pos < total {
        let remaining = total - pos;
        if remaining <= viewport_cols {
            segments.push((pos, total));
            break;
        }
        let end = pos + viewport_cols;
        let mut break_at = end;
        if linebreak {
            // Scan backwards from the break point to find a word boundary (space or after punctuation).
            for i in (pos + 1..=end).rev() {
                if chars[i - 1] == ' ' || chars[i - 1] == '-' || chars[i - 1] == '/' {
                    break_at = i;
                    break;
                }
            }
        }
        segments.push((pos, break_at));
        // Safety: guarantee forward progress to prevent infinite loops.
        pos = break_at.max(pos + 1);
    }
    segments
}

/// occupies when the viewport is `viewport_cols` columns wide.
/// Always returns at least 1 (even for empty lines).
///
/// Honours `'linebreak'` by delegating to
/// [`compute_word_wrap_segments`] — the same wrap-point logic the painter
/// uses — rather than a plain `div_ceil` on the line's char length, which
/// undercounts visual rows whenever `'linebreak'` backs a break up off the
/// viewport edge, drifting `ensure_cursor_visible_wrap`'s scroll math out of
/// sync with what's actually rendered.
fn engine_visual_rows_for_line(line_text: &str, viewport_cols: usize, linebreak: bool) -> usize {
    if viewport_cols == 0 {
        return 1;
    }
    compute_word_wrap_segments(line_text, viewport_cols, linebreak).len()
}
// =============================================================================
// DAP helpers

/// Walk up from `cwd` to find `Cargo.toml`, extract `[package] name`, and
/// return the path to `target/debug/{name}`. Returns an error string when the
/// binary does not yet exist (caller should tell the user to `cargo build`).
#[allow(dead_code)]
fn rust_debug_binary(cwd: &std::path::Path) -> Result<String, String> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        let cargo_toml = d.join("Cargo.toml");
        if cargo_toml.exists() {
            let content = std::fs::read_to_string(&cargo_toml)
                .map_err(|e| format!("Cannot read Cargo.toml: {e}"))?;
            // Find [package] section and parse the `name` key.
            let name = content
                .lines()
                .skip_while(|l| l.trim() != "[package]")
                .skip(1)
                .find(|l| l.trim_start().starts_with("name"))
                .and_then(|l| l.split('=').nth(1))
                .map(|v| v.trim().trim_matches('"').to_string())
                .ok_or_else(|| "Cannot find package name in Cargo.toml".to_string())?;
            let binary = d.join("target").join("debug").join(&name);
            if !binary.exists() {
                return Err(format!(
                    "Binary not found: {} — run `cargo build` first",
                    binary.display()
                ));
            }
            return Ok(binary.to_string_lossy().into_owned());
        }
        dir = d.parent();
    }
    Err("Cargo.toml not found in project tree".to_string())
}

// =============================================================================
// Two-way line diff — algorithm delegated to `quadraui::compute_hunks`;
// this module only adapts hunks back into vimcode's own per-line/aligned-row
// interchange types (`DiffLine` / `AlignedDiffEntry`), which drive rendering,
// folding, and navigation. See `Engine::compute_diff` in `buffers.rs`.
// =============================================================================

/// Maximum number of consecutive `Same` lines between two changed regions
/// that will be absorbed into the surrounding change for visual continuity.
/// Short "islands" of matching lines in the middle of an edit are typically
/// incidental (blank lines, common braces, imports) and fragmenting the
/// coloured block around them is confusing.
const DIFF_MERGE_SAME_THRESHOLD: usize = 1;

/// Post-process per-line diff results: short runs of `Same` lines (up to
/// [`DIFF_MERGE_SAME_THRESHOLD`]) that sit between two non-Same regions
/// are re-classified to `fill`, preventing visual fragmentation of what
/// the user perceives as a single edit.
fn merge_short_same_runs(results: &mut [DiffLine], fill: DiffLine) {
    let n = results.len();
    let mut i = 0;
    while i < n {
        if results[i] == DiffLine::Same {
            let start = i;
            while i < n && results[i] == DiffLine::Same {
                i += 1;
            }
            let run_len = i - start;
            let before_changed = start > 0 && results[start - 1] != DiffLine::Same;
            let after_changed = i < n && results[i] != DiffLine::Same;
            if before_changed && after_changed && run_len <= DIFF_MERGE_SAME_THRESHOLD {
                for r in results.iter_mut().take(i).skip(start) {
                    *r = fill;
                }
            }
        } else {
            i += 1;
        }
    }
}

impl Engine {
    /// Drop all aligned-diff state and reset every window's `aligned_top` pin.
    /// Use this anywhere `diff_aligned.clear()` would have been called: leaving
    /// the pin dangling would let the render code keep starting at a stale
    /// aligned-row index after the user exits diff mode.
    pub(crate) fn clear_all_diff_alignment(&mut self) {
        self.diff_aligned.clear();
        for w in self.windows.values_mut() {
            w.view.aligned_top = None;
        }
    }
}

/// Rebuild vimcode's per-real-line diff status (`DiffLine`, one entry per
/// buffer line) and visually-aligned row mapping (`AlignedDiffEntry`, padded
/// so matching content lines up across both panes) from a
/// [`quadraui::DiffHunk`] list produced by `quadraui::compute_hunks`.
///
/// `compute_hunks` only returns rows within `CONTEXT_LINES` of an actual
/// change (see quadraui's `diff::mod`), so any real line *not* covered by a
/// hunk is guaranteed to be an unchanged `Same` line that lines up 1:1 with
/// its counterpart on the other side — that's precisely why it wasn't
/// included in a hunk. This walks the hunks in order, filling the gaps
/// before/between/after them with straight `Same` pairs, and expands each
/// hunk's rows into per-side `DiffLine`/`AlignedDiffEntry` entries using the
/// hunk's `left_start`/`right_start` (both 1-based) as running line counters.
pub(crate) fn diff_state_from_hunks(
    hunks: &[quadraui::DiffHunk],
    a_len: usize,
    b_len: usize,
) -> (
    Vec<DiffLine>,
    Vec<DiffLine>,
    Vec<AlignedDiffEntry>,
    Vec<AlignedDiffEntry>,
) {
    /// Emit `Same`-Same aligned pairs for the unchanged gap between
    /// `next_a..end_a` and `next_b..end_b`. Returns the advanced cursors.
    fn push_same_gap(
        aligned_a: &mut Vec<AlignedDiffEntry>,
        aligned_b: &mut Vec<AlignedDiffEntry>,
        next_a: usize,
        next_b: usize,
        end_a: usize,
        end_b: usize,
    ) -> (usize, usize) {
        let gap = end_a
            .saturating_sub(next_a)
            .min(end_b.saturating_sub(next_b));
        for k in 0..gap {
            aligned_a.push(AlignedDiffEntry {
                source_line: Some(next_a + k),
            });
            aligned_b.push(AlignedDiffEntry {
                source_line: Some(next_b + k),
            });
        }
        (next_a + gap, next_b + gap)
    }

    let mut da = vec![DiffLine::Same; a_len];
    let mut db = vec![DiffLine::Same; b_len];
    let mut aligned_a = Vec::new();
    let mut aligned_b = Vec::new();
    let mut next_a = 0usize;
    let mut next_b = 0usize;

    for hunk in hunks {
        // `left_start`/`right_start` are 1-based; convert to 0-based indices.
        let hunk_a = hunk.left_start.saturating_sub(1);
        let hunk_b = hunk.right_start.saturating_sub(1);
        let (ga, gb) = push_same_gap(
            &mut aligned_a,
            &mut aligned_b,
            next_a,
            next_b,
            hunk_a,
            hunk_b,
        );
        // Defensive: gap sizes should always match (see doc comment above);
        // snap forward to the hunk start in case they don't, rather than panic.
        next_a = ga.max(hunk_a);
        next_b = gb.max(hunk_b);

        let mut la = next_a;
        let mut lb = next_b;
        for row in &hunk.rows {
            let left_idx = row.left.as_ref().map(|_| {
                let i = la;
                la += 1;
                i
            });
            let right_idx = row.right.as_ref().map(|_| {
                let i = lb;
                lb += 1;
                i
            });
            aligned_a.push(AlignedDiffEntry {
                source_line: left_idx,
            });
            aligned_b.push(AlignedDiffEntry {
                source_line: right_idx,
            });
            if let Some(i) = left_idx {
                if i < da.len() {
                    da[i] = if row.kind == quadraui::DiffRowKind::Same {
                        DiffLine::Same
                    } else {
                        DiffLine::Removed
                    };
                }
            }
            if let Some(i) = right_idx {
                if i < db.len() {
                    db[i] = if row.kind == quadraui::DiffRowKind::Same {
                        DiffLine::Same
                    } else {
                        DiffLine::Added
                    };
                }
            }
        }
        next_a = la;
        next_b = lb;
    }

    push_same_gap(&mut aligned_a, &mut aligned_b, next_a, next_b, a_len, b_len);

    (da, db, aligned_a, aligned_b)
}

mod accessors;
mod acp_ops;
mod acp_turn_ops;
mod board_ops;
/// Re-exported so the GTK black-box harness's board test can share the one
/// deadline-bounded wait for a backgrounded provider command instead of
/// growing its own (flaky) copy.
#[cfg(test)]
pub(crate) use board_ops::wait_for_provider_command;
mod buffers;
mod dap_ops;
pub use dap_ops::DEBUG_BUTTON_IDS;
mod digraph_ops;
mod document_ops;
// `pub(crate)` (not the plain `mod` every sibling here uses):
// `project_search::walk_project_streaming` — a sibling of `engine`, not a
// descendant — needs `walk_entry_is_excluded` directly to give
// `vimcode.fs.walk` the same `explorer_exclude` pruning `picker_populate_
// files` applies, the same reason `execute` is `pub(crate)` below.
pub(crate) mod explorer_ops;
pub use explorer_ops::ExplorerKeyResult;
// `pub(crate)` (not the plain `mod` every sibling here uses):
// `vimcode.http`'s response-delivery path (`PluginManager::call_http_response`)
// lives in `plugin.rs` — a sibling of `engine`, not a descendant — so it
// needs to name `execute::HttpResult` directly rather than through an
// `Engine` method signature the way every other `execute` type stays
// engine-private today.
pub(crate) mod execute;
mod ext_panel;
mod fs_api;
pub use ext_panel::ExtSidebarKeyResult;
mod keys;
mod lsp_ops;
mod motions;
mod panels;
mod picker;
mod plugins;
pub(crate) use plugins::{PluginViewHost, PluginViewModalFocus};
mod search;
pub use search::{find_word_boundaries, SearchKeyResult};
mod review_comment_ops;
pub use review_comment_ops::ReviewCommentTarget;
mod review_ops;
mod review_verdict_ops;
pub mod sidebar;
mod source_control;
pub use source_control::ScKeyResult;
pub use source_control::SC_BUTTON_IDS;
pub use source_control::{
    SC_SECTION_CHANGES, SC_SECTION_COUNT, SC_SECTION_LOG, SC_SECTION_MERGE, SC_SECTION_STAGED,
    SC_SECTION_WORKTREES,
};
mod spell_ops;
pub(crate) mod sticky_scroll;
// `pub(crate)` (rather than plain `mod`) so black-box tests outside `engine`
// (`src/tui_main/shell_app.rs`) can reach `terminal_ops::install_exit_code_path`
// to set up a stale leftover scratch file for invalidate-on-new-run
// regression testing.
pub(crate) mod terminal_ops;
mod visual;
mod vscode;
mod windows;

// Pub(crate) so render.rs's own test module can use shared
// engine-test helpers like `engine_with_text`.
#[cfg(test)]
pub(crate) mod tests;
