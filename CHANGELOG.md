# Changelog

All notable changes to `vimcode` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
This file starts with v0.15.1; earlier releases are not backfilled (see `git
log` for that history).

`## [Unreleased]

## [0.19.0] - 2027-01-01
### Added
- Local history: vimcode keeps timestamped copies of a file each time you save
  it, and before it is reloaded from disk or discarded. `:LocalHistory` (**File:
  Local History…** in the palette) lists them with a diff and restores one as an
  undoable, unsaved change, even for a file that has been deleted. Copies are
  kept for 30 days in `local_history/` in vimcode's config directory. **They
  contain the full text of your files**; turn this off with
  `:set nolocalhistory`. `localhistorymaxentries` and `localhistorymaxfilesize`
  set the limits.
- `undoreload` option: the largest buffer, in lines, whose reload from disk can
  be undone (default 10000).
- Palette commands **Go: Next Recently Used Tab** and **Go: Previous Recently
  Used Tab**, also `:TabSwitcherNext` and `:TabSwitcherPrev`.
- Experimental: `:set vscode_engine=shadow` checks quadraui's shared editing
  engine against vimcode's own in VS Code mode, as `vim_engine=shadow` does for
  Vim mode. `:VscodeShadowReport` shows how often they differed. The default is
  still `builtin`. Differences are logged to `vscode_shadow/differences.jsonl`
  in vimcode's data directory. **That log contains text from the files you
  edit**; vimcode never uploads it.

### Changed
- `Ctrl+Tab` and `Ctrl+Shift+Tab` switch tabs on every press, in the order you
  last used them, with the list shown over the editor. The list closes after
  about a second, or when you press another key, which then works as normal.
  `Escape` returns to the tab you started from.
- `Alt+t` no longer opens the recent-tabs list, because Alt+T opens the Terminal
  menu. It still steps through a list that is already open. Where a terminal
  cannot send `Ctrl+Tab`, use `g<Tab>` or `:tabs`.
- Discarding or reverting changes in Source Control keeps a copy in local history
  first. If a file cannot be copied, vimcode says so and asks again.
- New app icon.
- quadraui and quadraui-lua bumped from 0.26 to 0.27. In the terminal, the
  theme's background now fills every cell, including on terminals set to be
  transparent. AI chat messages in the GUI are indented under their sender's
  name.
- `:set vim_engine=shadow` now passes `textwidth`, `autoindent`, `smarttab`
  and `softtabstop` to the shared engine, so it reports fewer false
  differences.

### Fixed
- vimcode no longer crashes on the next search after an open file gets shorter
  on disk, whether another program rewrote it or you discarded changes in
  Source Control.
- Saving no longer reports your own file as "reloaded", and no longer asks what
  to do about an outside change if you resume typing straight away.
- **Data loss:** reloading a file that changed on disk can be undone with `u`.
  It used to wipe the undo history, so text overwritten by another program could
  not be recovered. This also covers `:e!`, project-wide replace and Source
  Control discard and revert.
- **Data loss:** renaming a file or folder in the explorer onto a name that is
  already taken is refused, and moving a file onto an existing one asks first and
  sends the old file to the trash. Both used to overwrite it silently.
- **Data loss:** "Discard all" no longer reloads open files it did not discard,
  which dropped their unsaved edits.
- Renaming or moving a folder updates the files open from inside it, so `:w`
  saves to the new location.
- Explorer: clicking away from the New File, New Folder or Rename box finishes the
  edit. The box used to stay open, and clicking it could create a file named
  `__new__`.
- Explorer: files created, deleted or renamed by other programs show up without
  clicking the folder. A file deleted while open stays open, marked "(deleted)".
- Explorer: `F2`, `Delete` and the other shortcuts listed in its right-click menu
  work while the explorer has focus.
- Explorer: New File and New Folder from the right-click menu use the folder you
  clicked, not the one selected earlier.
- Moving a tab to another group leaves the original group on its most recently
  used tab, or on the same tab if you moved a background one. The moved tab keeps
  its place in the recent-tabs list and in back/forward history.

### Reproduced, not yet fixed
- Windows GUI: the window cannot be dragged with the mouse (#1661).

## [0.18.0] - 2026-12-29
### Added
- Experimental: `:set vim_engine=shadow` checks quadraui's shared Vim engine
  against vimcode's own as you type. vimcode's engine still makes every edit;
  the shared one runs on a snapshot and its result is thrown away.
  `:VimShadowReport` shows how often the two differed, by key. The default is
  still `builtin`. Differences are logged to `vim_shadow/differences.jsonl` in
  vimcode's data directory. **That log contains text from the files you edit.**
  vimcode never uploads it, and you can delete it at any time.

### Changed
- quadraui and quadraui-lua bumped from 0.20 to 0.26.

### Fixed
- Opening a file always leaves the editor in Normal mode. Insert mode could
  carry over from the previous file, so motion keys were typed as text.
- Text typed after moving to another file while in Insert mode can be undone.
  `u` used to say "Already at oldest change".
- With `wrap` on and the minimap off, the scrollbar no longer hides the last
  character of each wrapped row.

## [0.17.1] - 2026-12-22
### Fixed
- Starting a `/` search no longer crashes after a file open in another tab shrank
  on disk and was reloaded; cursors in every window are clamped after a reload.

## [0.17.0] - 2026-12-18
### Added
- Diff view highlights the exact changed word within a modified line.
- The workspace session (open tabs, layout) is saved while the editor runs,
  not only on exit, and each editor group restores its own active tab.
- Insert and Replace mode: Ctrl/Shift+Left/Right move by word.

### Changed
- quadraui and quadraui-lua bumped from 0.14 to 0.20. An edited line in the
  AI change review and ACP turn review now paints one "changed" background
  on both panes instead of the old red/green split.
- Large diffs are faster: only the edited window is re-diffed, and cursor
  motions no longer scan the whole file.

### Fixed
- Dot-repeat (`.`) and macros now replay Tab and Shift-Tab typed in an
  insert, text pasted in Insert mode, and typed text that looks like key
  notation (such as `<CR>`) as literal text.
- `.` after an insert that used an arrow, Home/End or Page key, or a mouse
  click, repeats from that point, matching Vim.
- Macros capture text pasted in Insert mode.
- Diff mode: scrolling, cursor visibility, row alignment and filler rows are
  correct with wrapped lines, folds, short viewports and one-sided tails;
  closing, `:only` and `:bdelete` on a diff pane end the diff cleanly.
- `:s///c` no longer panics or acts on a stale loop when the buffer changes
  mid-confirm.
- Visual-Block keeps its wanted column across short lines.

## [0.16.1] - 2026-12-03
### Changed
- quadraui and quadraui-lua bumped from 0.13 to 0.14.0: adds the
  `Breadcrumbs` primitive and `TreeTable` `expanded`/`vim_keys`/`sort`
  controller fields (not yet used by vimcode or its bundled extensions),
  fixes macOS hover-highlight trailing the pointer under a fast
  mouse/trackpad, native `Dropdown`/`Select` popups now size to show
  every option, and the `Editor` inline line annotation (e.g. git blame)
  now paints after the line's text instead of on top of it.
- The old v1/v2 declarative plugin View API
  (`vimcode.ui.register_view`/`open_view`/`refresh_view`) is removed.
  The bundled REST Client extension, its last user, now runs entirely
  on the v3 `ui.widget`/`ui.open` API.

### Fixed
- Activity-bar toolbar: moving the keyboard cursor with `j`/`k`, or entering
  the toolbar at all via `Ctrl-W`, now paints a visible selection highlight
  on the focused icon, matching mouse hover. Previously nothing pushed the
  keyboard cursor/focus state onto the runner's live shell, so the toolbar
  was keyboard-navigable but gave no visual feedback while doing so.
- Source Control panel: the first file/section row now highlights the
  moment the panel gains keyboard focus, instead of needing a `j`/`k`
  first. Activating a section marks it active but selects no row, so
  without an explicit initial selection the panel looked unfocused until
  the first navigation key.
- Command Center: the search label no longer bakes a colour-emoji
  magnifier into its text on GUI backends (quadraui already paints one);
  a GTK host with no system colour-emoji font previously rendered it as
  tofu.
- Editor hover popup: command links in a tall, scrolled hover (e.g. the
  Git Insights blame popup) now open at the right hit region — the
  popup's hit regions were measured against the editor-font line height
  instead of the chrome-font row pitch quadraui actually paints it at,
  so hit regions drifted further from their glyphs the further down a
  scrolled popup they sat (#2245).
- Explorer: pasting while renaming or naming a new file/folder now
  inserts into that inline edit instead of falling through to a Normal-
  mode `p` paste into the active editor buffer (#2243).

## [0.16.0] - 2026-11-28
### Added
- Plugin-declared views gain a `date` field kind, rendered as a
  `quadraui::DatePicker`. `Left`/`Right`/`Up`/`Down`/`PageUp`/`PageDown`
  scrub the focused day live; `Enter` confirms it as a `DateChanged`
  event to the plugin's `on_event` handler.

### Changed
- quadraui bumped from 0.11 to 0.12.0. vimcode now renders and hit-tests
  through quadraui's widget contract (`Surface::Widget` + `FrameTree`).
- macOS: the GTK4 build (`vimcode-macos-arm64.tar.gz`, which needed
  Homebrew GTK4) is no longer published. The native AppKit build
  (`vimcode-macos-native-arm64.tar.gz`, `VimCode.app`, and what
  `brew install vimcode` installs) is the macOS GUI. `vcd` for macOS is
  unchanged.

### Fixed
- Windows: filtering lines through an external command (`:{range}!cmd`,
  `!{motion}`) no longer leaves a carriage return at the end of every
  filtered line. Output now takes the buffer's own line ending.
- The release's git tag now points at the `main` commit that was built.
  Earlier tags were created on `develop`'s head instead (`v0.15.2`'s tag
  is on a commit still versioned 0.15.1).
- With more than one editor group open, focusing a pane by clicking inside
  its body (gutter, text area, status row, minimap, or scrollbar — not just
  its tab label) now reveals/selects that group's active file in the
  Explorer sidebar, matching the existing tab-click behaviour.

### Reproduced, not yet fixed
`src/harness.rs`'s `KNOWN_BUGS` list has one entry, which only runs on a
Windows host:
- Windows GUI: the title band reports `HTCLIENT` at every point, so the
  window has no mouse-draggable region (#1661).

The VS Code
keybinding-parity suite (`tests/vscode_keybinding_parity.rs`, audit #1746)
still gates these gaps as reproducing in its `KNOWN_GAPS` list:
- macOS: `Cmd+Option+F` find/replace unreachable; `Cmd+Shift+Z` redo
  unreachable; `Option+Backspace` / `Option+Delete` word-delete unbound;
  panel-accelerator `Cmd` chords dead in the native macOS GUI;
  `Ctrl+-` navigate back/forward unverified.
- Key decoder: the Shift bit is dropped on `Shift+PageUp`/`PageDown`, and
  the Ctrl bit on `Ctrl+Shift+Home`/`End` and `Ctrl+Backspace`/`Delete`.
- `Ctrl+K Ctrl+C` / `Ctrl+K Ctrl+U` toggle comments instead of only
  adding / removing them; `Ctrl+K Ctrl+W` leaves one tab open.
- Unbound in VS Code mode: `Ctrl+W` (close active editor), `Ctrl+\`
  (split editor), `Ctrl+PageUp`/`PageDown` (previous/next editor),
  `Ctrl+1` (focus first editor group), `Ctrl+K Ctrl+0` / `Ctrl+K Ctrl+J`
  (fold all / unfold all).

### Release gate
Run at `develop` 534af7de, every lane under a throwaway `HOME`
(`docs/RELEASING.md` §1):
- Linux TUI (`precision`): 6439 passed.
- Linux GTK (`precision`): 7013 passed, 2 failed. Both are pixel probes
  that depend on the host's fonts
  (`editor_hover_popup_registers_every_bare_url_as_its_own_click_region_on_gtk`,
  `breadcrumb_path_paints_dimmer_than_editor_body_text`), waived.
- macOS TUI (macmini): 6438 passed.
- macOS native AppKit (macmini): 4632 passed, 36 of them
  `mac_driver_tests`.
- Windows (`dell64`, `cargo xwin test --features win` run on the Windows
  host): 6242 passed, 10 failed. All 10 need Neovim, which is not
  installed on that host. Nine of them are the Neovim oracle suites; the
  tenth is the normal-mode audit's `!!tr` row, which also needs Unix
  `tr`. These suites run green on the Linux and macOS lanes.
- macOS GTK is no longer shipped and was not part of the gate.
- #2068 (make "content survives behind an overlay" a standard TUI/GTK
  assertion and backfill it across overlays) is still open. It was waived
  for this release: overlays other than the Ctrl+P picker have no test
  that the content behind them survives.

## [0.15.5] - 2026-10-17
### Changed
- "Open Folder" now opens the OS-native folder dialog (NSOpenPanel on
  macOS, GtkFileChooserNative on GTK, IFileOpenDialog on Windows)
  instead of the in-app recursive file picker. TUI falls back to the
  existing in-app picker gracefully.

## [0.15.4] - 2026-10-17
### Added
- Settings panel renders as a centered modal overlay (~80% viewport)
  instead of inside the sidebar. Printable characters filter settings
  immediately (no "/" activation needed), with a "Find: " prefix in the
  search bar. Escape closes; the activity-bar icon toggles.

### Fixed
- Second `yy`/`yw` followed by `p` now correctly pastes the second
  yanked content instead of the first. `sync_register_to_clipboard` only
  tracks the unnamed register, and `load_clipboard_for_paste` no longer
  contaminates the `+`/`*` registers.
- Ex commands and cursor-based file-opening commands (`:e`, `:split`,
  `:vsplit`, `:tabe`/`:tabnew`, `:cd`, `:r`, `:saveas`, `gf`, `gF`,
  `Ctrl-W f`) now expand a leading `~` to the home directory before
  resolving the path, instead of treating it as a literal relative
  directory name (#1847).

## [0.15.3] - 2026-10-14
### Added
- The bottom panel's tab strip now always shows PROBLEMS and OUTPUT tabs
  alongside TERMINAL and DEBUG CONSOLE (when open), instead of a plain
  "Terminal" label with no tab chrome (#1928).
- Declarative skin files: load a skin at startup with `--skin <FILE>` to
  override the chrome colors the GUI backends paint (#1950).
- File picker preview pane now has syntax highlighting (#1926).
- Activity-bar icons are now distinct, non-Codicon glyphs (#1956).
- Release script (`scripts/release.py`) automates the end-to-end release
  workflow including quadraui dependency updates.

### Changed
- The default colorscheme is now `vscode-dark-modern`, matching VS Code's
  current default theme: a neutral dark-grey status bar, title bar and
  activity bar with no saturated blue chrome, with the blue accent reserved
  for the active tab indicator, selection highlight and focus states (#1904).
  Classic Dark+ keeps its existing name, `vscode-dark` (also spellable as
  `dark+` or `vscode-dark-classic`), so anyone who has already set
  `colorscheme` in their config — including to `vscode-dark` — is unaffected;
  only the unset default moves.
- Built-in themes rebranded: `dark` / `light` replace
  `vscode_dark_modern` / `vscode_light` as canonical names (#1951).
- quadraui bumped from 0.1.4 to 0.1.8.

### Fixed
- Status bar, command line, and wildmenu now confined to the main column
  when `status_bar_under_main_column` is enabled — the backdrop no longer
  overspills into the sidebar and activity bar rows (#1959).
- The scroll gutter between the minimap and pane edge now matches the
  editor scrollbar width (16 px on GUI backends) instead of collapsing to
  one character width (~8 px) on macOS (#1960, refs #723, #1869).
- Minimap scroll thumb drag no longer feels sluggish/dampened.
- Minimap thumb drag now uses file-wide geometry — dragging the thumb
  traverses the entire buffer like VS Code, instead of drifting within the
  minimap's painted window.
- `apply_scroll_offset` now accepts both minimap id formats.
- File picker overlay now floats over the editor pane instead of spanning
  the sidebar and full window height (#1925).
- Layout convergence: `sync_per_frame_backend_state` moved to the
  `pre_render` hook so chrome_line_height is set before the shell reads it,
  fixing a one-frame layout lag that caused explorer hit-band drift (#1917).

## [0.15.1] - 2026-10-11

### Changed
- The minimap is now off by default and marked experimental (#1858) —
  enable it with `:set minimap` or `"minimap": true` in `settings.json`.
- VimCode now builds against [quadraui](https://crates.io/crates/quadraui)
  from crates.io (0.1.4, up from 0.1.2).

### Added
- Explorer reveals and highlights the active file when the panel is shown,
  including relative and symlinked paths (#1903).
- The native macOS GUI's editor rows now use VS Code's 1.5× line height
  (18px for Menlo 12), configurable with the new `line_height` setting
  (#1864).
- The bundled icon font is the full Symbols Nerd Font, so extension panel
  icons (e.g. Git Insights) no longer render as `?` in the GUIs (#1853).
- The native Windows and native macOS GUIs are attached as testing-only
  downloads.

### Fixed
- The rust-analyzer "not found" hint now names the workspace root (#1905).
- The TUI in macOS Terminal.app no longer shows runs of dimmed text
  (quadraui#1366).
- The GTK GUI on macOS now shows its icons instead of tofu boxes
  (quadraui#1367).
- The native Windows GUI minimap now shows a real miniature instead of a
  dark strip (quadraui#1354).
