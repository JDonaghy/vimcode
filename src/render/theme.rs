use super::*;

// ─── Theme ────────────────────────────────────────────────────────────────────

/// All colours used by the editor UI.
/// Derive new themes by constructing a `Theme` with different field values.
pub struct Theme {
    // Editor background
    pub background: Color,
    /// Slightly lighter background for the active window when splits exist.
    pub active_background: Color,
    /// Default text foreground.
    pub foreground: Color,

    // Syntax highlighting
    pub keyword: Color,
    pub string_lit: Color,
    pub comment: Color,
    pub function: Color,
    pub type_name: Color,
    pub variable: Color,
    pub number: Color,
    pub control_flow: Color,
    pub operator: Color,
    pub punctuation: Color,
    pub macro_call: Color,
    pub attribute: Color,
    pub lifetime: Color,
    pub constant: Color,
    pub escape: Color,
    pub boolean: Color,
    pub property: Color,
    pub parameter: Color,
    pub module: Color,
    /// Fallback foreground for unrecognised scopes.
    pub default_fg: Color,

    // Visual selection (alpha handled separately in Cairo)
    pub selection: Color,
    pub selection_alpha: f64,

    // Cursor
    pub cursor: Color,
    pub cursor_normal_alpha: f64,

    // Search match highlights
    pub search_match_bg: Color,
    pub search_current_match_bg: Color,
    pub search_match_fg: Color,

    // Yank highlight flash
    pub yank_highlight_bg: Color,
    pub yank_highlight_alpha: f64,

    // Virtual text / line annotations (e.g. git blame inline)
    pub annotation_fg: Color,

    // AI ghost text (inline completions)
    pub ghost_text_fg: Color,

    // Tab bar
    pub tab_bar_bg: Color,
    pub tab_active_bg: Color,
    pub tab_active_fg: Color,
    pub tab_inactive_fg: Color,
    pub tab_preview_active_fg: Color,
    pub tab_preview_inactive_fg: Color,
    /// Accent line color for the active tab in the focused editor group.
    pub tab_active_accent: Color,

    // Status line
    pub status_bg: Color,
    pub status_fg: Color,

    // Per-window status line mode text tints
    pub status_mode_normal_bg: Color,
    pub status_mode_insert_bg: Color,
    pub status_mode_visual_bg: Color,
    pub status_mode_replace_bg: Color,
    pub status_inactive_bg: Color,
    pub status_inactive_fg: Color,

    // Wildmenu (command Tab completion bar)
    pub wildmenu_bg: Color,
    pub wildmenu_fg: Color,
    pub wildmenu_sel_bg: Color,
    pub wildmenu_sel_fg: Color,

    // Command / message line
    pub command_bg: Color,
    pub command_fg: Color,

    // Line numbers
    pub line_number_fg: Color,
    pub line_number_active_fg: Color,

    // Window separator
    pub separator: Color,

    // Git diff gutter markers
    pub git_added: Color,
    pub git_modified: Color,
    pub git_deleted: Color,

    // Completion popup
    pub completion_bg: Color,
    pub completion_selected_bg: Color,
    pub completion_fg: Color,
    pub completion_border: Color,

    // Diagnostic colours
    pub diagnostic_error: Color,
    pub diagnostic_warning: Color,
    pub diagnostic_info: Color,
    pub diagnostic_hint: Color,

    // Spell checking
    pub spell_error: Color,

    // Code action lightbulb
    pub lightbulb: Color,

    // Hover popup
    pub hover_bg: Color,
    pub hover_fg: Color,
    pub hover_border: Color,

    // Fuzzy file-picker modal
    pub fuzzy_bg: Color,
    pub fuzzy_selected_bg: Color,
    pub fuzzy_fg: Color,
    pub fuzzy_query_fg: Color,
    pub fuzzy_border: Color,
    pub fuzzy_title_fg: Color,
    /// Highlight color for fuzzy-match character positions.
    pub fuzzy_match_fg: Color,

    // Two-way diff background colours
    pub diff_added_bg: Color,
    pub diff_removed_bg: Color,
    /// Background of a line that was edited (present on both sides) rather
    /// than purely added or removed; painted on both panes of a review diff.
    pub diff_changed_bg: Color,
    pub diff_padding_bg: Color,
    /// Stronger-shade background for the exact characters that differ
    /// within a modified diff line (intra-line diff), layered over
    /// `diff_added_bg` via a span that covers just those characters.
    pub diff_added_text_bg: Color,
    /// Stronger-shade background for the exact characters that differ
    /// within a modified diff line (intra-line diff), layered over
    /// `diff_removed_bg` via a span that covers just those characters.
    pub diff_removed_text_bg: Color,

    // DAP stopped-line highlight
    pub dap_stopped_bg: Color,

    // Cursor line highlight (subtle background for the current line).
    // Derived from `background` by default; overridden by VSCode theme
    // `editor.lineHighlightBackground`.
    pub cursorline_bg: Color,

    // Markdown preview colours
    pub md_heading1: Color,
    pub md_heading2: Color,
    pub md_heading3: Color,
    pub md_code: Color,
    pub md_link: Color,

    // Sidebar selection
    /// Background for the selected row when the sidebar has keyboard focus.
    pub sidebar_sel_bg: Color,
    /// Background for the selected row when the sidebar does NOT have focus.
    pub sidebar_sel_bg_inactive: Color,

    // LSP semantic token colours (overlay on tree-sitter)
    pub semantic_parameter: Color,
    pub semantic_property: Color,
    pub semantic_namespace: Color,
    pub semantic_enum_member: Color,
    pub semantic_interface: Color,
    pub semantic_type_parameter: Color,
    pub semantic_decorator: Color,
    pub semantic_macro: Color,

    // Breadcrumb bar
    pub breadcrumb_bg: Color,
    pub breadcrumb_fg: Color,
    pub breadcrumb_active_fg: Color,

    // Indent guides
    pub indent_guide_fg: Color,
    pub indent_guide_active_fg: Color,

    // Color column (`:set colorcolumn=80`)
    pub colorcolumn_bg: Color,

    // Bracket match highlight
    pub bracket_match_bg: Color,

    // Explorer sidebar (TUI)
    /// Foreground for directory names in the file explorer.
    pub explorer_dir_fg: Color,
    /// Foreground for file names in the file explorer (muted grey).
    pub explorer_file_fg: Color,
    /// Background tint for rows whose file is open in a buffer.
    pub explorer_active_bg: Color,

    // Scrollbar
    /// Scrollbar thumb (draggable part).
    pub scrollbar_thumb: Color,
    /// Scrollbar track (gutter behind thumb).
    pub scrollbar_track: Color,

    // Integrated terminal
    /// Default background for the integrated terminal pane.
    pub terminal_bg: Color,

    // Activity bar
    /// Foreground for activity bar icons.
    pub activity_bar_fg: Color,
    /// Colour of the 2px left-edge accent line on the active activity-bar
    /// item. Mirrors VS Code's `activityBar.activeBorder`.
    pub activity_active_accent: Color,
}

impl Theme {
    /// The OneDark-inspired colour scheme currently used by VimCode.
    /// All values are derived directly from the Cairo RGB tuples in the
    /// original `draw_*` functions.
    pub fn onedark() -> Self {
        let bg = hex("#1a1a1a");
        Self {
            // (0.1, 0.1, 0.1)
            background: bg,
            // (0.12, 0.12, 0.12)
            active_background: hex("#1e1e1e"),
            // (0.9, 0.9, 0.9)
            foreground: hex("#e5e5e5"),

            keyword: hex("#c678dd"),
            control_flow: hex("#c678dd"),
            string_lit: hex("#98c379"),
            comment: hex("#5c6370"),
            function: hex("#61afef"),
            type_name: hex("#e5c07b"),
            variable: hex("#e06c75"),
            number: hex("#d19a66"),
            operator: hex("#56b6c2"),
            punctuation: hex("#abb2bf"),
            macro_call: hex("#61afef"),
            attribute: hex("#e5c07b"),
            lifetime: hex("#e06c75"),
            constant: hex("#d19a66"),
            escape: hex("#56b6c2"),
            boolean: hex("#d19a66"),
            property: hex("#e06c75"),
            parameter: hex("#e06c75"),
            module: hex("#e5c07b"),
            default_fg: hex("#abb2bf"),

            // (0.3, 0.5, 0.7) with alpha 0.3
            selection: hex("#4c7fb2"),
            selection_alpha: 0.3,

            // (1.0, 1.0, 1.0) with alpha 0.5 in Normal/Visual
            cursor: hex("#ffffff"),
            cursor_normal_alpha: 0.5,

            // Pango 16-bit: (180*256, 150*256, 0) → RGB(180, 150, 0)
            search_match_bg: hex("#b49600"),
            // Pango 16-bit: (255*256, 200*256, 0) → RGB(255, 200, 0)
            search_current_match_bg: hex("#ffc800"),
            search_match_fg: hex("#000000"),

            // (0.15, 0.15, 0.2)
            tab_bar_bg: hex("#262633"),
            // (0.25, 0.25, 0.35)
            tab_active_bg: hex("#3f3f59"),
            // (1.0, 1.0, 1.0)
            tab_active_fg: hex("#ffffff"),
            // (0.7, 0.7, 0.7)
            tab_inactive_fg: hex("#b2b2b2"),
            // (0.8, 0.8, 0.8)
            tab_preview_active_fg: hex("#cccccc"),
            // (0.5, 0.5, 0.5)
            tab_preview_inactive_fg: hex("#7f7f7f"),
            tab_active_accent: hex("#61afef"),

            status_bg: hex("#33334c"),
            status_fg: hex("#e5e5e5"),

            status_mode_normal_bg: hex("#61afef"),
            status_mode_insert_bg: hex("#98c379"),
            status_mode_visual_bg: hex("#c678dd"),
            status_mode_replace_bg: hex("#e06c75"),
            status_inactive_bg: hex("#262626"),
            status_inactive_fg: hex("#808080"),

            wildmenu_bg: hex("#33334c"),
            wildmenu_fg: hex("#abb2bf"),
            wildmenu_sel_bg: hex("#e5c07b"),
            wildmenu_sel_fg: hex("#282c34"),

            // (0.1, 0.1, 0.1)
            command_bg: hex("#1a1a1a"),
            // (0.9, 0.9, 0.9)
            command_fg: hex("#e5e5e5"),

            // VS Code's `editorLineNumber.foreground`. Dimming the inactive line
            // number increases the active/inactive contrast, as the cursor's line
            // is brightened separately via `line_number_active_fg` below.
            line_number_fg: hex("#858585"),
            // (0.9, 0.9, 0.5)
            line_number_active_fg: hex("#e5e57f"),

            // (0.3, 0.3, 0.4)
            separator: hex("#4c4c66"),

            // Git diff gutter markers
            git_added: hex("#98c379"),    // green
            git_modified: hex("#e5c07b"), // yellow
            git_deleted: hex("#e06c75"),  // red

            // Completion popup (OneDark palette)
            completion_bg: hex("#282c34"),
            completion_selected_bg: hex("#3e4451"),
            completion_fg: hex("#abb2bf"),
            completion_border: hex("#528bff"),

            // Diagnostic colours
            diagnostic_error: hex("#e06c75"),   // red
            diagnostic_warning: hex("#e5c07b"), // yellow
            diagnostic_info: hex("#61afef"),    // blue
            diagnostic_hint: hex("#5c6370"),    // grey
            spell_error: hex("#56b6c2"),        // cyan
            lightbulb: hex("#e5c07b"),          // yellow

            // Hover popup
            hover_bg: hex("#21252b"),
            hover_fg: hex("#abb2bf"),
            hover_border: hex("#528bff"),

            // Fuzzy file-picker modal (OneDark palette)
            fuzzy_bg: hex("#21252b"),
            fuzzy_selected_bg: hex("#2c313c"),
            fuzzy_fg: hex("#abb2bf"),
            fuzzy_query_fg: hex("#61afef"),
            fuzzy_border: hex("#528bff"),
            fuzzy_title_fg: hex("#e5c07b"),
            fuzzy_match_fg: hex("#61afef"),

            // Two-way diff backgrounds — must be clearly green/red in terminals
            diff_added_bg: hex("#14541a"),
            diff_removed_bg: hex("#541a1a"),
            diff_added_text_bg: hex("#14541a").diff_text_tint(),
            diff_removed_text_bg: hex("#541a1a").diff_text_tint(),
            diff_changed_bg: hex("#4a4232"),
            diff_padding_bg: hex("#2d2d2d"),

            // DAP stopped-line (dark amber)
            dap_stopped_bg: hex("#3a3000"),

            // Cursor line highlight (subtle lightening of background)
            cursorline_bg: hex("#1a1a1a").cursorline_tint(), // derived from background

            // Yank highlight flash (green, matching Neovim default)
            yank_highlight_bg: hex("#57d45e"),
            yank_highlight_alpha: 0.35,

            // Virtual text annotations (muted grey — matches comment colour)
            annotation_fg: hex("#5c6370"),

            // AI ghost text (inline completions) — slightly lighter than annotation
            ghost_text_fg: hex("#4b5263"),

            // Markdown preview
            md_heading1: hex("#e5c07b"), // gold
            md_heading2: hex("#61afef"), // blue
            md_heading3: hex("#c678dd"), // purple
            md_code: hex("#98c379"),     // green (string-like)
            md_link: hex("#61afef"),     // blue

            sidebar_sel_bg: hex("#373d4a"), // focused: visible highlight
            sidebar_sel_bg_inactive: hex("#21252b"), // unfocused: very faint
            semantic_parameter: hex("#c8ae9d"), // warm sandy (distinct from variable red)
            semantic_property: hex("#d19a66"), // orange
            semantic_namespace: hex("#e5c07b"), // gold
            semantic_enum_member: hex("#56b6c2"), // cyan
            semantic_interface: hex("#e5c07b"), // gold (like type)
            semantic_type_parameter: hex("#e5c07b"), // gold
            semantic_decorator: hex("#c678dd"), // purple (like keyword)
            semantic_macro: hex("#56b6c2"), // cyan

            breadcrumb_bg: hex("#21252b"),
            // The non-trailing crumbs recede below the editor's body text
            // (`default_fg` #abb2bf) so the path reads as chrome rather than
            // competing with the code. The trailing/current crumb keeps
            // `breadcrumb_active_fg` at full body-text brightness.
            breadcrumb_fg: hex("#6c7079"),
            breadcrumb_active_fg: hex("#abb2bf"),

            indent_guide_fg: hex("#404040"),
            indent_guide_active_fg: hex("#606060"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#3a3d41"),

            explorer_dir_fg: hex("#61afef"),    // function blue
            explorer_file_fg: hex("#aab1be"),   // muted grey (matches OneDark sidebar)
            explorer_active_bg: hex("#333842"), // current-file tint

            scrollbar_thumb: hex("#5a5a5a"),
            scrollbar_track: hex("#1a1a1a"),
            terminal_bg: hex("#1e1e1e"),
            activity_bar_fg: hex("#c8c8d2"),
            activity_active_accent: hex("#c8c8d2"),
        }
    }

    /// Gruvbox Dark colour scheme.
    pub fn gruvbox_dark() -> Self {
        let bg = hex("#282828");
        Self {
            background: bg,
            active_background: hex("#32302f"),
            foreground: hex("#ebdbb2"),

            keyword: hex("#fb4934"),
            control_flow: hex("#fb4934"),
            string_lit: hex("#b8bb26"),
            comment: hex("#928374"),
            function: hex("#8ec07c"),
            type_name: hex("#fabd2f"),
            variable: hex("#83a598"),
            number: hex("#d3869b"),
            operator: hex("#8ec07c"),
            punctuation: hex("#ebdbb2"),
            macro_call: hex("#8ec07c"),
            attribute: hex("#fabd2f"),
            lifetime: hex("#fb4934"),
            constant: hex("#d3869b"),
            escape: hex("#8ec07c"),
            boolean: hex("#d3869b"),
            property: hex("#83a598"),
            parameter: hex("#83a598"),
            module: hex("#fabd2f"),
            default_fg: hex("#ebdbb2"),

            selection: hex("#458588"),
            selection_alpha: 0.4,

            cursor: hex("#ebdbb2"),
            cursor_normal_alpha: 0.6,

            search_match_bg: hex("#d65d0e"),
            search_current_match_bg: hex("#fe8019"),
            search_match_fg: hex("#1d2021"),

            tab_bar_bg: hex("#3c3836"),
            tab_active_bg: hex("#504945"),
            tab_active_fg: hex("#ebdbb2"),
            tab_inactive_fg: hex("#a89984"),
            tab_preview_active_fg: hex("#d5c4a1"),
            tab_preview_inactive_fg: hex("#7c6f64"),
            tab_active_accent: hex("#d65d0e"),

            status_bg: hex("#504945"),
            status_fg: hex("#ebdbb2"),

            status_mode_normal_bg: hex("#83a598"),
            status_mode_insert_bg: hex("#b8bb26"),
            status_mode_visual_bg: hex("#d3869b"),
            status_mode_replace_bg: hex("#fb4934"),
            status_inactive_bg: hex("#303030"),
            status_inactive_fg: hex("#808080"),

            wildmenu_bg: hex("#504945"),
            wildmenu_fg: hex("#ebdbb2"),
            wildmenu_sel_bg: hex("#fabd2f"),
            wildmenu_sel_fg: hex("#282828"),

            command_bg: hex("#282828"),
            command_fg: hex("#ebdbb2"),

            line_number_fg: hex("#7c6f64"),
            line_number_active_fg: hex("#fabd2f"),

            separator: hex("#665c54"),

            git_added: hex("#b8bb26"),
            git_modified: hex("#fabd2f"),
            git_deleted: hex("#fb4934"),

            completion_bg: hex("#32302f"),
            completion_selected_bg: hex("#504945"),
            completion_fg: hex("#ebdbb2"),
            completion_border: hex("#458588"),

            diagnostic_error: hex("#fb4934"),
            diagnostic_warning: hex("#fabd2f"),
            diagnostic_info: hex("#83a598"),
            diagnostic_hint: hex("#928374"),
            spell_error: hex("#8ec07c"),
            lightbulb: hex("#fabd2f"),

            hover_bg: hex("#32302f"),
            hover_fg: hex("#ebdbb2"),
            hover_border: hex("#458588"),

            fuzzy_bg: hex("#32302f"),
            fuzzy_selected_bg: hex("#504945"),
            fuzzy_fg: hex("#ebdbb2"),
            fuzzy_query_fg: hex("#8ec07c"),
            fuzzy_border: hex("#458588"),
            fuzzy_title_fg: hex("#fabd2f"),
            fuzzy_match_fg: hex("#83a598"),

            // (bg #282828)
            diff_added_bg: hex("#1e5e24"),
            diff_removed_bg: hex("#5e2424"),
            diff_added_text_bg: hex("#1e5e24").diff_text_tint(),
            diff_removed_text_bg: hex("#5e2424").diff_text_tint(),
            diff_changed_bg: hex("#5e4f2f"),
            diff_padding_bg: hex("#333333"),

            dap_stopped_bg: hex("#3a3000"),

            cursorline_bg: hex("#282828").cursorline_tint(), // derived from background

            yank_highlight_bg: hex("#b8bb26"),
            yank_highlight_alpha: 0.35,

            annotation_fg: hex("#928374"),
            ghost_text_fg: hex("#7c6f64"),

            md_heading1: hex("#fabd2f"),
            md_heading2: hex("#83a598"),
            md_heading3: hex("#d3869b"),
            md_code: hex("#b8bb26"),
            md_link: hex("#83a598"),

            sidebar_sel_bg: hex("#504945"), // focused: visible highlight
            sidebar_sel_bg_inactive: hex("#32302f"), // unfocused
            semantic_parameter: hex("#83a598"), // blue
            semantic_property: hex("#d3869b"), // purple-pink
            semantic_namespace: hex("#fabd2f"), // yellow
            semantic_enum_member: hex("#8ec07c"), // aqua
            semantic_interface: hex("#fabd2f"), // yellow
            semantic_type_parameter: hex("#fabd2f"),
            semantic_decorator: hex("#fb4934"), // red
            semantic_macro: hex("#8ec07c"),     // aqua

            breadcrumb_bg: hex("#32302f"),
            breadcrumb_fg: hex("#a89984"),
            breadcrumb_active_fg: hex("#ebdbb2"),

            indent_guide_fg: hex("#3c3836"),
            indent_guide_active_fg: hex("#504945"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#504945"),

            explorer_dir_fg: hex("#83a598"),    // gruvbox blue
            explorer_file_fg: hex("#bdae93"),   // gruvbox muted
            explorer_active_bg: hex("#45403d"), // current-file tint

            scrollbar_thumb: hex("#665c54"),
            scrollbar_track: hex("#282828"),
            terminal_bg: hex("#282828"),
            activity_bar_fg: hex("#bdae93"),
            activity_active_accent: hex("#bdae93"),
        }
    }

    /// Tokyo Night colour scheme.
    pub fn tokyo_night() -> Self {
        let bg = hex("#1a1b26");
        Self {
            background: bg,
            active_background: hex("#1f2335"),
            foreground: hex("#c0caf5"),

            keyword: hex("#bb9af7"),
            control_flow: hex("#bb9af7"),
            string_lit: hex("#9ece6a"),
            comment: hex("#565f89"),
            function: hex("#7aa2f7"),
            type_name: hex("#e0af68"),
            variable: hex("#f7768e"),
            number: hex("#ff9e64"),
            operator: hex("#89ddff"),
            punctuation: hex("#a9b1d6"),
            macro_call: hex("#7aa2f7"),
            attribute: hex("#e0af68"),
            lifetime: hex("#f7768e"),
            constant: hex("#ff9e64"),
            escape: hex("#89ddff"),
            boolean: hex("#ff9e64"),
            property: hex("#73daca"),
            parameter: hex("#e0af68"),
            module: hex("#e0af68"),
            default_fg: hex("#a9b1d6"),

            selection: hex("#364a82"),
            selection_alpha: 0.5,

            cursor: hex("#c0caf5"),
            cursor_normal_alpha: 0.5,

            search_match_bg: hex("#3d59a1"),
            search_current_match_bg: hex("#ff9e64"),
            search_match_fg: hex("#c0caf5"),

            tab_bar_bg: hex("#16161e"),
            tab_active_bg: hex("#292e42"),
            tab_active_fg: hex("#c0caf5"),
            tab_inactive_fg: hex("#545c7e"),
            tab_preview_active_fg: hex("#a9b1d6"),
            tab_preview_inactive_fg: hex("#3b4261"),
            tab_active_accent: hex("#7aa2f7"),

            status_bg: hex("#292e42"),
            status_fg: hex("#c0caf5"),

            status_mode_normal_bg: hex("#7aa2f7"),
            status_mode_insert_bg: hex("#9ece6a"),
            status_mode_visual_bg: hex("#bb9af7"),
            status_mode_replace_bg: hex("#f7768e"),
            status_inactive_bg: hex("#262626"),
            status_inactive_fg: hex("#808080"),

            wildmenu_bg: hex("#292e42"),
            wildmenu_fg: hex("#c0caf5"),
            wildmenu_sel_bg: hex("#e0af68"),
            wildmenu_sel_fg: hex("#1a1b26"),

            command_bg: hex("#1a1b26"),
            command_fg: hex("#c0caf5"),

            line_number_fg: hex("#3b4261"),
            line_number_active_fg: hex("#e0af68"),

            separator: hex("#292e42"),

            git_added: hex("#9ece6a"),
            git_modified: hex("#e0af68"),
            git_deleted: hex("#f7768e"),

            completion_bg: hex("#1f2335"),
            completion_selected_bg: hex("#364a82"),
            completion_fg: hex("#c0caf5"),
            completion_border: hex("#7aa2f7"),

            diagnostic_error: hex("#f7768e"),
            diagnostic_warning: hex("#e0af68"),
            diagnostic_info: hex("#7aa2f7"),
            diagnostic_hint: hex("#565f89"),
            spell_error: hex("#7dcfff"),
            lightbulb: hex("#e0af68"),

            hover_bg: hex("#1f2335"),
            hover_fg: hex("#c0caf5"),
            hover_border: hex("#7aa2f7"),

            fuzzy_bg: hex("#1f2335"),
            fuzzy_selected_bg: hex("#364a82"),
            fuzzy_fg: hex("#c0caf5"),
            fuzzy_query_fg: hex("#7aa2f7"),
            fuzzy_border: hex("#7aa2f7"),
            fuzzy_title_fg: hex("#e0af68"),
            fuzzy_match_fg: hex("#7aa2f7"),

            // (bg #1a1b26)
            diff_added_bg: hex("#14541a"),
            diff_removed_bg: hex("#541a28"),
            diff_added_text_bg: hex("#14541a").diff_text_tint(),
            diff_removed_text_bg: hex("#541a28").diff_text_tint(),
            diff_changed_bg: hex("#494240"),
            diff_padding_bg: hex("#252530"),

            dap_stopped_bg: hex("#2a2500"),

            cursorline_bg: hex("#1a1b26").cursorline_tint(), // derived from background

            yank_highlight_bg: hex("#9ece6a"),
            yank_highlight_alpha: 0.35,

            annotation_fg: hex("#565f89"),
            ghost_text_fg: hex("#414868"),

            md_heading1: hex("#e0af68"),
            md_heading2: hex("#7aa2f7"),
            md_heading3: hex("#bb9af7"),
            md_code: hex("#9ece6a"),
            md_link: hex("#7aa2f7"),

            sidebar_sel_bg: hex("#33395a"), // focused: visible highlight
            sidebar_sel_bg_inactive: hex("#1f2335"), // unfocused
            semantic_parameter: hex("#e0af68"), // orange-gold
            semantic_property: hex("#73daca"), // teal
            semantic_namespace: hex("#2ac3de"), // cyan
            semantic_enum_member: hex("#ff9e64"), // orange
            semantic_interface: hex("#2ac3de"), // cyan
            semantic_type_parameter: hex("#e0af68"),
            semantic_decorator: hex("#bb9af7"), // purple
            semantic_macro: hex("#2ac3de"),     // cyan

            breadcrumb_bg: hex("#1f2335"),
            breadcrumb_fg: hex("#565f89"),
            breadcrumb_active_fg: hex("#c0caf5"),

            indent_guide_fg: hex("#292e42"),
            indent_guide_active_fg: hex("#3b4261"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#364a82"),

            explorer_dir_fg: hex("#7aa2f7"),    // tokyo blue
            explorer_file_fg: hex("#a9b1d6"),   // tokyo muted
            explorer_active_bg: hex("#2f3550"), // current-file tint

            scrollbar_thumb: hex("#565f89"),
            scrollbar_track: hex("#1a1b26"),
            terminal_bg: hex("#1a1b26"),
            activity_bar_fg: hex("#a9b1d6"),
            activity_active_accent: hex("#a9b1d6"),
        }
    }

    /// Solarized Dark colour scheme.
    pub fn solarized_dark() -> Self {
        let bg = hex("#002b36");
        Self {
            background: bg,
            active_background: hex("#073642"),
            foreground: hex("#839496"),

            keyword: hex("#859900"),
            control_flow: hex("#859900"),
            string_lit: hex("#2aa198"),
            comment: hex("#586e75"),
            function: hex("#268bd2"),
            type_name: hex("#b58900"),
            variable: hex("#dc322f"),
            number: hex("#2aa198"),
            operator: hex("#859900"),
            punctuation: hex("#93a1a1"),
            macro_call: hex("#268bd2"),
            attribute: hex("#b58900"),
            lifetime: hex("#dc322f"),
            constant: hex("#2aa198"),
            escape: hex("#cb4b16"),
            boolean: hex("#2aa198"),
            property: hex("#268bd2"),
            parameter: hex("#93a1a1"),
            module: hex("#b58900"),
            default_fg: hex("#93a1a1"),

            selection: hex("#073642"),
            selection_alpha: 0.6,

            cursor: hex("#93a1a1"),
            cursor_normal_alpha: 0.6,

            search_match_bg: hex("#cb4b16"),
            search_current_match_bg: hex("#d33682"),
            search_match_fg: hex("#fdf6e3"),

            tab_bar_bg: hex("#073642"),
            tab_active_bg: hex("#0d4a5a"),
            tab_active_fg: hex("#93a1a1"),
            tab_inactive_fg: hex("#586e75"),
            tab_preview_active_fg: hex("#839496"),
            tab_preview_inactive_fg: hex("#4a6570"),
            tab_active_accent: hex("#268bd2"),

            status_bg: hex("#073642"),
            status_fg: hex("#93a1a1"),

            status_mode_normal_bg: hex("#268bd2"),
            status_mode_insert_bg: hex("#859900"),
            status_mode_visual_bg: hex("#6c71c4"),
            status_mode_replace_bg: hex("#dc322f"),
            status_inactive_bg: hex("#121212"),
            status_inactive_fg: hex("#6c6c6c"),

            wildmenu_bg: hex("#073642"),
            wildmenu_fg: hex("#93a1a1"),
            wildmenu_sel_bg: hex("#b58900"),
            wildmenu_sel_fg: hex("#002b36"),

            command_bg: hex("#002b36"),
            command_fg: hex("#839496"),

            line_number_fg: hex("#586e75"),
            line_number_active_fg: hex("#b58900"),

            separator: hex("#073642"),

            git_added: hex("#859900"),
            git_modified: hex("#b58900"),
            git_deleted: hex("#dc322f"),

            completion_bg: hex("#073642"),
            completion_selected_bg: hex("#0d4a5a"),
            completion_fg: hex("#839496"),
            completion_border: hex("#268bd2"),

            diagnostic_error: hex("#dc322f"),
            diagnostic_warning: hex("#b58900"),
            diagnostic_info: hex("#268bd2"),
            diagnostic_hint: hex("#586e75"),
            spell_error: hex("#2aa198"),
            lightbulb: hex("#b58900"),

            hover_bg: hex("#073642"),
            hover_fg: hex("#93a1a1"),
            hover_border: hex("#268bd2"),

            fuzzy_bg: hex("#073642"),
            fuzzy_selected_bg: hex("#0d4a5a"),
            fuzzy_fg: hex("#839496"),
            fuzzy_query_fg: hex("#268bd2"),
            fuzzy_border: hex("#268bd2"),
            fuzzy_title_fg: hex("#b58900"),
            fuzzy_match_fg: hex("#268bd2"),

            // (bg #002b36)
            diff_added_bg: hex("#005e30"),
            diff_removed_bg: hex("#5e1a28"),
            diff_added_text_bg: hex("#005e30").diff_text_tint(),
            diff_removed_text_bg: hex("#5e1a28").diff_text_tint(),
            diff_changed_bg: hex("#2d4833"),
            diff_padding_bg: hex("#0a3545"),

            dap_stopped_bg: hex("#2b2000"),

            cursorline_bg: hex("#002b36").cursorline_tint(), // derived from background

            yank_highlight_bg: hex("#859900"),
            yank_highlight_alpha: 0.35,

            annotation_fg: hex("#586e75"),
            ghost_text_fg: hex("#4a5e68"),

            md_heading1: hex("#b58900"),
            md_heading2: hex("#268bd2"),
            md_heading3: hex("#6c71c4"),
            md_code: hex("#859900"),
            md_link: hex("#268bd2"),

            sidebar_sel_bg: hex("#0a4a5a"), // focused: visible highlight
            sidebar_sel_bg_inactive: hex("#002b36"), // unfocused (base03)
            semantic_parameter: hex("#268bd2"), // blue
            semantic_property: hex("#2aa198"), // cyan
            semantic_namespace: hex("#b58900"), // yellow
            semantic_enum_member: hex("#cb4b16"), // orange
            semantic_interface: hex("#b58900"), // yellow
            semantic_type_parameter: hex("#b58900"),
            semantic_decorator: hex("#6c71c4"), // violet
            semantic_macro: hex("#d33682"),     // magenta

            breadcrumb_bg: hex("#073642"),
            breadcrumb_fg: hex("#586e75"),
            breadcrumb_active_fg: hex("#93a1a1"),

            indent_guide_fg: hex("#073642"),
            indent_guide_active_fg: hex("#0d4a5a"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#0d4a5a"),

            explorer_dir_fg: hex("#268bd2"),    // solarized blue
            explorer_file_fg: hex("#93a1a1"),   // solarized base1
            explorer_active_bg: hex("#0a4050"), // current-file tint

            scrollbar_thumb: hex("#586e75"),
            scrollbar_track: hex("#002b36"),
            terminal_bg: hex("#002b36"),
            activity_bar_fg: hex("#93a1a1"),
            activity_active_accent: hex("#93a1a1"),
        }
    }

    /// VSCode Dark+ colour scheme.
    pub fn vscode_dark() -> Self {
        let bg = hex("#1e1e1e");
        Self {
            background: bg,
            active_background: hex("#252526"),
            foreground: hex("#d4d4d4"),

            keyword: hex("#569cd6"),      // blue (storage: let, fn, struct)
            control_flow: hex("#c586c0"), // purple (if, else, for, return)
            string_lit: hex("#ce9178"),   // salmon
            comment: hex("#6a9955"),      // green
            function: hex("#dcdcaa"),     // yellow
            type_name: hex("#4ec9b0"),    // teal
            variable: hex("#9cdcfe"),     // light blue
            number: hex("#b5cea8"),       // light green
            operator: hex("#d4d4d4"),
            punctuation: hex("#d4d4d4"),
            macro_call: hex("#dcdcaa"),
            attribute: hex("#4ec9b0"),
            lifetime: hex("#569cd6"),
            constant: hex("#4fc1ff"),
            escape: hex("#d7ba7d"),
            boolean: hex("#569cd6"),
            property: hex("#9cdcfe"),
            parameter: hex("#9cdcfe"),
            module: hex("#4ec9b0"),
            default_fg: hex("#d4d4d4"),

            selection: hex("#264f78"),
            selection_alpha: 0.6,

            cursor: hex("#aeafad"),
            cursor_normal_alpha: 0.6,

            search_match_bg: hex("#515c6a"),
            search_current_match_bg: hex("#613214"),
            search_match_fg: hex("#d4d4d4"),

            tab_bar_bg: hex("#252526"),
            tab_active_bg: hex("#1e1e1e"),
            tab_active_fg: hex("#ffffff"),
            tab_inactive_fg: hex("#969696"),
            tab_preview_active_fg: hex("#cccccc"),
            tab_preview_inactive_fg: hex("#7f7f7f"),
            tab_active_accent: hex("#007acc"),

            status_bg: hex("#007acc"),
            status_fg: hex("#ffffff"),

            status_mode_normal_bg: hex("#007acc"),
            status_mode_insert_bg: hex("#16825d"),
            status_mode_visual_bg: hex("#68217a"),
            status_mode_replace_bg: hex("#c72e0f"),
            status_inactive_bg: hex("#262626"),
            status_inactive_fg: hex("#808080"),

            wildmenu_bg: hex("#252526"),
            wildmenu_fg: hex("#d4d4d4"),
            wildmenu_sel_bg: hex("#04395e"),
            wildmenu_sel_fg: hex("#ffffff"),

            command_bg: hex("#1e1e1e"),
            command_fg: hex("#d4d4d4"),

            line_number_fg: hex("#858585"),
            line_number_active_fg: hex("#c6c6c6"),

            separator: hex("#414141"),

            git_added: hex("#587c0c"),
            git_modified: hex("#0c7d9d"),
            git_deleted: hex("#94151b"),

            completion_bg: hex("#252526"),
            completion_selected_bg: hex("#04395e"),
            completion_fg: hex("#d4d4d4"),
            completion_border: hex("#454545"),

            diagnostic_error: hex("#f14c4c"),
            diagnostic_warning: hex("#cca700"),
            diagnostic_info: hex("#3794ff"),
            diagnostic_hint: hex("#858585"),
            spell_error: hex("#4fc1ff"),
            lightbulb: hex("#cca700"),

            hover_bg: hex("#252526"),
            hover_fg: hex("#d4d4d4"),
            hover_border: hex("#454545"),

            fuzzy_bg: hex("#252526"),
            fuzzy_selected_bg: hex("#04395e"),
            fuzzy_fg: hex("#d4d4d4"),
            fuzzy_query_fg: hex("#0097fb"),
            fuzzy_border: hex("#007acc"),
            fuzzy_title_fg: hex("#dcdcaa"),
            fuzzy_match_fg: hex("#0097fb"),

            // (bg #1e1e1e)
            diff_added_bg: hex("#14541a"),
            diff_removed_bg: hex("#541a1a"),
            diff_added_text_bg: hex("#14541a").diff_text_tint(),
            diff_removed_text_bg: hex("#541a1a").diff_text_tint(),
            diff_changed_bg: hex("#203840"),
            diff_padding_bg: hex("#2d2d2d"),

            dap_stopped_bg: hex("#3a3000"),

            cursorline_bg: hex("#1e1e1e").cursorline_tint(), // derived from background

            yank_highlight_bg: hex("#dcdcaa"),
            yank_highlight_alpha: 0.25,

            annotation_fg: hex("#858585"),
            ghost_text_fg: hex("#5a5a5a"),

            md_heading1: hex("#dcdcaa"),
            md_heading2: hex("#569cd6"),
            md_heading3: hex("#c586c0"),
            md_code: hex("#ce9178"),
            md_link: hex("#3794ff"),

            sidebar_sel_bg: hex("#04395e"), // focused: visible blue highlight
            sidebar_sel_bg_inactive: hex("#2a2d2e"),
            semantic_parameter: hex("#9cdcfe"),   // light blue
            semantic_property: hex("#9cdcfe"),    // light blue
            semantic_namespace: hex("#4ec9b0"),   // teal
            semantic_enum_member: hex("#4fc1ff"), // bright blue
            semantic_interface: hex("#4ec9b0"),   // teal
            semantic_type_parameter: hex("#4ec9b0"),
            semantic_decorator: hex("#dcdcaa"), // yellow
            semantic_macro: hex("#dcdcaa"),     // yellow

            breadcrumb_bg: hex("#1e1e1e"),
            breadcrumb_fg: hex("#858585"),
            breadcrumb_active_fg: hex("#d4d4d4"),

            indent_guide_fg: hex("#404040"),
            indent_guide_active_fg: hex("#707070"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#3a3d41"),

            explorer_dir_fg: hex("#dcdcaa"), // warm yellow (like function names)
            explorer_file_fg: hex("#bbbbbb"), // VSCode default sidebar fg
            explorer_active_bg: hex("#2a2d3e"), // current-file tint

            scrollbar_thumb: hex("#5a5a5a"),
            scrollbar_track: hex("#1e1e1e"),
            terminal_bg: hex("#1e1e1e"),
            activity_bar_fg: hex("#c8c8d2"),
            activity_active_accent: hex("#c8c8d2"),
        }
    }

    /// vimcode's default dark colour scheme.
    ///
    /// Syntax highlighting matches classic VS Code Dark+ field-for-field (see
    /// [`Self::vscode_dark`]), but the UI chrome — status bar, title bar,
    /// tab bar, sidebar, activity bar — uses a teal-tinted charcoal instead of
    /// VS Code's neutral grey, with a teal accent (instead of VS Code's blue)
    /// reserved for focus borders, active tab/row markers and the Normal-mode
    /// status badge.
    pub fn dark() -> Self {
        let bg = hex("#1f1f1f");
        Self {
            background: bg,
            active_background: hex("#202020"),
            foreground: hex("#cccccc"),

            keyword: hex("#569cd6"),      // blue (storage: let, fn, struct)
            control_flow: hex("#c586c0"), // purple (if, else, for, return)
            string_lit: hex("#ce9178"),   // salmon
            comment: hex("#6a9955"),      // green
            function: hex("#dcdcaa"),     // yellow
            type_name: hex("#4ec9b0"),    // teal
            variable: hex("#9cdcfe"),     // light blue
            number: hex("#b5cea8"),       // light green
            operator: hex("#d4d4d4"),
            punctuation: hex("#d4d4d4"),
            macro_call: hex("#dcdcaa"),
            attribute: hex("#4ec9b0"),
            lifetime: hex("#569cd6"),
            constant: hex("#4fc1ff"),
            escape: hex("#d7ba7d"),
            boolean: hex("#569cd6"),
            property: hex("#9cdcfe"),
            parameter: hex("#9cdcfe"),
            module: hex("#4ec9b0"),
            default_fg: hex("#cccccc"),

            selection: hex("#264f78"),
            selection_alpha: 0.6,

            cursor: hex("#aeafad"),
            cursor_normal_alpha: 0.6,

            search_match_bg: hex("#515c6a"),
            search_current_match_bg: hex("#613214"),
            search_match_fg: hex("#d4d4d4"),

            tab_bar_bg: hex("#171b1b"),
            tab_active_bg: hex("#1f1f1f"),
            tab_active_fg: hex("#ffffff"),
            tab_inactive_fg: hex("#9d9d9d"),
            tab_preview_active_fg: hex("#cccccc"),
            tab_preview_inactive_fg: hex("#7f7f7f"),
            tab_active_accent: hex("#2cc9a3"),

            status_bg: hex("#171b1b"),
            status_fg: hex("#cccccc"),

            status_mode_normal_bg: hex("#2cc9a3"),
            status_mode_insert_bg: hex("#16825d"),
            status_mode_visual_bg: hex("#68217a"),
            status_mode_replace_bg: hex("#c72e0f"),
            status_inactive_bg: hex("#1f1f1f"),
            status_inactive_fg: hex("#808080"),

            wildmenu_bg: hex("#202020"),
            wildmenu_fg: hex("#cccccc"),
            wildmenu_sel_bg: hex("#1d5c4e"),
            wildmenu_sel_fg: hex("#ffffff"),

            command_bg: hex("#1f1f1f"),
            command_fg: hex("#cccccc"),

            line_number_fg: hex("#6e7681"),
            line_number_active_fg: hex("#cccccc"),

            separator: hex("#313131"),

            git_added: hex("#2ea043"),
            git_modified: hex("#0078d4"),
            git_deleted: hex("#f85149"),

            completion_bg: hex("#202020"),
            completion_selected_bg: hex("#1d5c4e"),
            completion_fg: hex("#cccccc"),
            completion_border: hex("#313131"),

            diagnostic_error: hex("#f14c4c"),
            diagnostic_warning: hex("#cca700"),
            diagnostic_info: hex("#59a4f9"),
            diagnostic_hint: hex("#b0b0b0"),
            spell_error: hex("#4fc1ff"),
            lightbulb: hex("#cca700"),

            hover_bg: hex("#202020"),
            hover_fg: hex("#cccccc"),
            hover_border: hex("#313131"),

            fuzzy_bg: hex("#202020"),
            fuzzy_selected_bg: hex("#1d5c4e"),
            fuzzy_fg: hex("#cccccc"),
            fuzzy_query_fg: hex("#4dd9b8"),
            fuzzy_border: hex("#313131"),
            fuzzy_title_fg: hex("#dcdcaa"),
            fuzzy_match_fg: hex("#4dd9b8"),

            // (bg #1f1f1f)
            diff_added_bg: hex("#14541a"),
            diff_removed_bg: hex("#541a1a"),
            diff_added_text_bg: hex("#14541a").diff_text_tint(),
            diff_removed_text_bg: hex("#541a1a").diff_text_tint(),
            diff_changed_bg: hex("#193348"),
            diff_padding_bg: hex("#2d2d2d"),

            dap_stopped_bg: hex("#3a3000"),

            cursorline_bg: hex("#1f1f1f").cursorline_tint(), // derived from background

            yank_highlight_bg: hex("#dcdcaa"),
            yank_highlight_alpha: 0.25,

            annotation_fg: hex("#6e7681"),
            ghost_text_fg: hex("#5a5a5a"),

            md_heading1: hex("#dcdcaa"),
            md_heading2: hex("#569cd6"),
            md_heading3: hex("#c586c0"),
            md_code: hex("#ce9178"),
            md_link: hex("#4daafc"),

            sidebar_sel_bg: hex("#1d5c4e"), // focused: visible teal highlight
            sidebar_sel_bg_inactive: hex("#223330"),
            semantic_parameter: hex("#9cdcfe"),   // light blue
            semantic_property: hex("#9cdcfe"),    // light blue
            semantic_namespace: hex("#4ec9b0"),   // teal
            semantic_enum_member: hex("#4fc1ff"), // bright blue
            semantic_interface: hex("#4ec9b0"),   // teal
            semantic_type_parameter: hex("#4ec9b0"),
            semantic_decorator: hex("#dcdcaa"), // yellow
            semantic_macro: hex("#dcdcaa"),     // yellow

            breadcrumb_bg: hex("#1f1f1f"),
            breadcrumb_fg: hex("#9d9d9d"),
            breadcrumb_active_fg: hex("#cccccc"),

            indent_guide_fg: hex("#404040"),
            indent_guide_active_fg: hex("#707070"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#3a3d41"),

            explorer_dir_fg: hex("#dcdcaa"), // warm yellow (like function names)
            explorer_file_fg: hex("#cccccc"), // vimcode dark sidebar fg
            explorer_active_bg: hex("#2a2d3e"), // current-file tint

            scrollbar_thumb: hex("#3f4a47"),
            scrollbar_track: hex("#1f1f1f"),
            terminal_bg: hex("#1f1f1f"),
            activity_bar_fg: hex("#d7d7d7"),
            activity_active_accent: hex("#2cc9a3"),
        }
    }

    /// vimcode's default light colour scheme.
    ///
    /// Syntax highlighting matches VS Code Light+ field-for-field, but the UI
    /// chrome — status bar, title bar, tab bar, sidebar, activity bar — swaps
    /// VS Code's signature blue for a vimcode teal accent, carried through
    /// the status bar background, active tab/activity-bar markers and list
    /// selection highlights.
    pub fn light() -> Self {
        let bg = hex("#ffffff");
        Self {
            background: bg,
            active_background: hex("#f3f3f3"),
            foreground: hex("#333333"),

            keyword: hex("#0000ff"),      // blue (storage)
            control_flow: hex("#af00db"), // purple (if, else, for, return)
            string_lit: hex("#a31515"),   // red
            comment: hex("#008000"),      // green
            function: hex("#795e26"),     // brown
            type_name: hex("#267f99"),    // teal
            variable: hex("#001080"),     // dark blue
            number: hex("#098658"),       // green
            operator: hex("#333333"),
            punctuation: hex("#333333"),
            macro_call: hex("#795e26"),
            attribute: hex("#267f99"),
            lifetime: hex("#0000ff"),
            constant: hex("#0070c1"),
            escape: hex("#ee0000"),
            boolean: hex("#0000ff"),
            property: hex("#001080"),
            parameter: hex("#001080"),
            module: hex("#267f99"),
            default_fg: hex("#333333"),

            selection: hex("#add6ff"),
            selection_alpha: 0.6,

            cursor: hex("#000000"),
            cursor_normal_alpha: 0.6,

            search_match_bg: hex("#e8be5a"),
            search_current_match_bg: hex("#a8ac94"),
            search_match_fg: hex("#000000"),

            tab_bar_bg: hex("#e3eeec"),
            tab_active_bg: hex("#ffffff"),
            tab_active_fg: hex("#333333"),
            tab_inactive_fg: hex("#8e8e8e"),
            tab_preview_active_fg: hex("#555555"),
            tab_preview_inactive_fg: hex("#999999"),
            tab_active_accent: hex("#1d7a6c"),

            status_bg: hex("#1d7a6c"),
            status_fg: hex("#ffffff"),

            status_mode_normal_bg: hex("#1d7a6c"),
            status_mode_insert_bg: hex("#16825d"),
            status_mode_visual_bg: hex("#68217a"),
            status_mode_replace_bg: hex("#c72e0f"),
            status_inactive_bg: hex("#e0e0e0"),
            status_inactive_fg: hex("#666666"),

            wildmenu_bg: hex("#f3f3f3"),
            wildmenu_fg: hex("#333333"),
            wildmenu_sel_bg: hex("#1d7a6c"),
            wildmenu_sel_fg: hex("#ffffff"),

            command_bg: hex("#ffffff"),
            command_fg: hex("#333333"),

            line_number_fg: hex("#237893"),
            line_number_active_fg: hex("#0b216f"),

            separator: hex("#d4d4d4"),

            git_added: hex("#48985e"),
            git_modified: hex("#2090d0"),
            git_deleted: hex("#e51400"),

            completion_bg: hex("#f3f3f3"),
            completion_selected_bg: hex("#1d7a6c"),
            completion_fg: hex("#333333"),
            completion_border: hex("#c8c8c8"),

            diagnostic_error: hex("#e51400"),
            diagnostic_warning: hex("#bf8803"),
            diagnostic_info: hex("#1a85ff"),
            diagnostic_hint: hex("#6c6c6c"),
            spell_error: hex("#1a85ff"),
            lightbulb: hex("#ddb100"),

            hover_bg: hex("#f3f3f3"),
            hover_fg: hex("#333333"),
            hover_border: hex("#c8c8c8"),

            fuzzy_bg: hex("#ffffff"),
            fuzzy_selected_bg: hex("#1d7a6c"),
            fuzzy_fg: hex("#333333"),
            fuzzy_query_fg: hex("#0f6b59"),
            fuzzy_border: hex("#1d7a6c"),
            fuzzy_title_fg: hex("#795e26"),
            fuzzy_match_fg: hex("#0f6b59"),

            diff_added_bg: hex("#dfffdf"),
            diff_removed_bg: hex("#ffdede"),
            diff_added_text_bg: hex("#dfffdf").diff_text_tint(),
            diff_removed_text_bg: hex("#ffdede").diff_text_tint(),
            diff_changed_bg: hex("#c5ddeb"),
            diff_padding_bg: hex("#f0f0f0"),

            dap_stopped_bg: hex("#ffffcc"),

            cursorline_bg: hex("#ffffff").cursorline_tint(), // derived from background

            yank_highlight_bg: hex("#795e26"),
            yank_highlight_alpha: 0.2,

            annotation_fg: hex("#8e8e8e"),
            ghost_text_fg: hex("#b0b0b0"),

            md_heading1: hex("#795e26"),
            md_heading2: hex("#0000ff"),
            md_heading3: hex("#af00db"),
            md_code: hex("#a31515"),
            md_link: hex("#0066bf"),

            sidebar_sel_bg: hex("#cfe8e3"), // focused: visible teal highlight
            sidebar_sel_bg_inactive: hex("#e3ece9"),
            semantic_parameter: hex("#001080"),   // dark blue
            semantic_property: hex("#001080"),    // dark blue
            semantic_namespace: hex("#267f99"),   // teal
            semantic_enum_member: hex("#0070c1"), // blue
            semantic_interface: hex("#267f99"),   // teal
            semantic_type_parameter: hex("#267f99"),
            semantic_decorator: hex("#795e26"), // brown
            semantic_macro: hex("#795e26"),     // brown

            breadcrumb_bg: hex("#ffffff"),
            breadcrumb_fg: hex("#8e8e8e"),
            breadcrumb_active_fg: hex("#333333"),

            indent_guide_fg: hex("#d3d3d3"),
            indent_guide_active_fg: hex("#939393"),
            colorcolumn_bg: bg.colorcolumn_tint(),
            bracket_match_bg: hex("#dddddd"),

            explorer_dir_fg: hex("#795e26"),    // warm brown dirs
            explorer_file_fg: hex("#3b3b3b"),   // vimcode light sidebar fg
            explorer_active_bg: hex("#dce5f0"), // current-file tint

            scrollbar_thumb: hex("#a3b3b0"),
            scrollbar_track: hex("#f3f3f3"),
            terminal_bg: hex("#ffffff"),
            activity_bar_fg: hex("#646e6e"),
            activity_active_accent: hex("#1d7a6c"),
        }
    }

    /// Return a theme by name. Falls back to `dark` for unknown names.
    ///
    /// `"vscode-dark-modern"` and `"vscode"` are deprecated aliases for
    /// `"dark"`; `"vscode-light"` and `"light+"` are deprecated aliases for
    /// `"light"`. They resolve correctly for existing user config files;
    /// [`Self::available_names`] omits them from the offered list.
    pub fn from_name(name: &str) -> Self {
        match name {
            "gruvbox" | "gruvbox-dark" => Self::gruvbox_dark(),
            "tokyo-night" | "tokyonight" => Self::tokyo_night(),
            "solarized" | "solarized-dark" => Self::solarized_dark(),
            "dark" | "vscode-dark-modern" | "vscode" => Self::dark(),
            "vscode-dark" | "vscode-dark-classic" | "dark+" => Self::vscode_dark(),
            "light" | "vscode-light" | "light+" => Self::light(),
            "onedark" => Self::onedark(),
            _ => {
                // Try loading a VSCode theme from ~/.config/vimcode/themes/
                if let Some(theme) = Self::load_vscode_theme(name) {
                    theme
                } else {
                    Self::dark()
                }
            }
        }
    }

    /// Returns `true` when the theme has a light background (relative luminance > 0.5).
    pub fn is_light(&self) -> bool {
        let (r, g, b) = (
            self.background.r as f64 / 255.0,
            self.background.g as f64 / 255.0,
            self.background.b as f64 / 255.0,
        );
        // Perceptual luminance (sRGB)
        0.299 * r + 0.587 * g + 0.114 * b > 0.5
    }

    /// Return the list of all built-in theme names.
    pub fn available_names() -> Vec<String> {
        let mut names: Vec<String> = vec![
            "onedark".into(),
            "gruvbox-dark".into(),
            "tokyo-night".into(),
            "solarized-dark".into(),
            "dark".into(),
            "vscode-dark".into(),
            "light".into(),
        ];
        // Append custom VSCode themes from the platform config dir's themes/
        // subdirectory (see `core::paths::vimcode_config_dir`).
        if let Some(dir) = Self::themes_dir() {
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
        names
    }

    /// The directory where custom VSCode theme JSON files are stored.
    pub(crate) fn themes_dir() -> Option<std::path::PathBuf> {
        Some(crate::core::paths::vimcode_config_dir().join("themes"))
    }

    /// Try to load a VSCode-format `.json` theme file by name.
    /// Looks in `<vimcode_config_dir>/themes/<name>.json`
    /// (`~/.config/vimcode/themes/` on Linux/macOS, `%APPDATA%\vimcode\themes\`
    /// on Windows).
    pub fn load_vscode_theme(name: &str) -> Option<Self> {
        let dir = Self::themes_dir()?;
        let path = dir.join(format!("{name}.json"));
        Self::from_vscode_json(&path)
    }

    /// Parse a VSCode theme JSON file and map its colours to a `Theme`.
    /// Falls back to OneDark defaults for any missing keys.
    pub fn from_vscode_json(path: &std::path::Path) -> Option<Self> {
        let data = std::fs::read_to_string(path).ok()?;
        // VSCode themes often have comments — strip them
        let data = quadraui::text_util::strip_json_comments(&data);
        let val: serde_json::Value = serde_json::from_str(&data).ok()?;
        let colors = val.get("colors");
        let token_colors = val.get("tokenColors");

        // Start from OneDark and override what the theme provides
        let mut theme = Self::onedark();

        // Helper: get a color from the "colors" object
        let color =
            |key: &str| -> Option<Color> { colors?.get(key)?.as_str().and_then(try_from_hex) };

        // ── Editor core ───────────────────────────────────────────────────
        if let Some(c) = color("editor.background") {
            theme.background = c;
            theme.active_background = c.lighten(0.02);
            theme.command_bg = c;
            theme.cursorline_bg = c.cursorline_tint();
        }
        if let Some(c) = color("editor.foreground") {
            theme.foreground = c;
            theme.default_fg = c;
            theme.command_fg = c;
        }

        // ── Selection / cursor ────────────────────────────────────────────
        if let Some(c) = color("editor.selectionBackground") {
            theme.selection = c;
        }
        if let Some(c) = color("editorCursor.foreground") {
            theme.cursor = c;
        }

        // ── Cursor line highlight ─────────────────────────────────────────
        if let Some(c) = color("editor.lineHighlightBackground") {
            theme.cursorline_bg = c;
        }
        if let Some(c) = color("editorRuler.foreground") {
            theme.colorcolumn_bg = c;
        }

        // ── Search ────────────────────────────────────────────────────────
        if let Some(c) = color("editor.findMatchBackground") {
            theme.search_current_match_bg = c;
        }
        if let Some(c) = color("editor.findMatchHighlightBackground") {
            theme.search_match_bg = c;
        }

        // ── Line numbers ──────────────────────────────────────────────────
        if let Some(c) = color("editorLineNumber.foreground") {
            theme.line_number_fg = c;
        }
        if let Some(c) = color("editorLineNumber.activeForeground") {
            theme.line_number_active_fg = c;
        }

        // ── Tab bar ───────────────────────────────────────────────────────
        if let Some(c) = color("editorGroupHeader.tabsBackground") {
            theme.tab_bar_bg = c;
        }
        if let Some(c) = color("tab.activeBackground") {
            theme.tab_active_bg = c;
        }
        if let Some(c) = color("tab.activeForeground") {
            theme.tab_active_fg = c;
        }
        if let Some(c) = color("tab.inactiveForeground") {
            theme.tab_inactive_fg = c;
            theme.tab_preview_inactive_fg = c.darken(0.3);
            theme.tab_preview_active_fg = c.lighten(0.2);
        }
        if let Some(c) = color("tab.activeBorderTop") {
            theme.tab_active_accent = c;
        }

        // ── Status bar ────────────────────────────────────────────────────
        if let Some(c) = color("statusBar.background") {
            theme.status_bg = c;
        }
        if let Some(c) = color("statusBar.foreground") {
            theme.status_fg = c;
        }

        // ── Wildmenu (derive from status bar) ─────────────────────────────
        if let Some(c) = color("statusBar.background") {
            theme.wildmenu_bg = c;
        }
        if let Some(c) = color("statusBar.foreground") {
            theme.wildmenu_fg = c;
        }

        // ── Separator ─────────────────────────────────────────────────────
        if let Some(c) = color("editorGroup.border") {
            theme.separator = c;
        }

        // ── Widgets (completion, hover, fuzzy) ────────────────────────────
        if let Some(c) = color("editorWidget.background") {
            theme.completion_bg = c;
            theme.hover_bg = c;
            theme.fuzzy_bg = c;
        }
        if let Some(c) = color("editorWidget.border") {
            theme.completion_border = c;
            theme.hover_border = c;
            theme.fuzzy_border = c;
        }
        if let Some(c) = color("editorSuggestWidget.selectedBackground") {
            theme.completion_selected_bg = c;
            theme.fuzzy_selected_bg = c;
        }
        if let Some(c) = color("editorWidget.foreground").or_else(|| color("editor.foreground")) {
            theme.completion_fg = c;
            theme.hover_fg = c;
            theme.fuzzy_fg = c;
        }

        // ── Sidebar ──────────────────────────────────────────────────────
        if let Some(c) = color("list.activeSelectionBackground") {
            theme.sidebar_sel_bg = c;
        }
        if let Some(c) = color("list.inactiveSelectionBackground") {
            theme.sidebar_sel_bg_inactive = c;
            theme.explorer_active_bg = c;
        }
        if let Some(c) = color("sideBar.foreground") {
            theme.explorer_file_fg = c;
        }

        // ── Scrollbar / terminal / activity bar ─────────────────────────
        if let Some(c) = color("scrollbarSlider.background") {
            theme.scrollbar_thumb = c;
            // VSCode doesn't have a separate track colour; derive from background
            theme.scrollbar_track = theme.background;
        }
        if let Some(c) = color("terminal.background") {
            theme.terminal_bg = c;
        }
        if let Some(c) = color("activityBar.foreground") {
            theme.activity_bar_fg = c;
        }
        // VS Code's own default for `activityBar.activeBorder` is
        // `activityBar.foreground` (see `ACTIVITY_BAR_ACTIVE_BORDER` in
        // VS Code's `colorRegistry`) — only fall back when the imported
        // theme doesn't override it explicitly.
        if let Some(c) =
            color("activityBar.activeBorder").or_else(|| color("activityBar.foreground"))
        {
            theme.activity_active_accent = c;
        }

        // ── Breadcrumbs ──────────────────────────────────────────────────
        if let Some(c) = color("breadcrumb.background") {
            theme.breadcrumb_bg = c;
        }
        if let Some(c) = color("breadcrumb.foreground") {
            theme.breadcrumb_fg = c;
        }
        if let Some(c) = color("breadcrumb.focusForeground")
            .or_else(|| color("breadcrumb.activeSelectionForeground"))
        {
            theme.breadcrumb_active_fg = c;
        }

        // ── Git gutter ────────────────────────────────────────────────────
        if let Some(c) = color("editorGutter.addedBackground")
            .or_else(|| color("gitDecoration.addedResourceForeground"))
        {
            theme.git_added = c;
        }
        if let Some(c) = color("editorGutter.modifiedBackground")
            .or_else(|| color("gitDecoration.modifiedResourceForeground"))
        {
            theme.git_modified = c;
        }
        if let Some(c) = color("editorGutter.deletedBackground")
            .or_else(|| color("gitDecoration.deletedResourceForeground"))
        {
            theme.git_deleted = c;
        }

        // ── Diagnostics ──────────────────────────────────────────────────
        if let Some(c) = color("editorError.foreground") {
            theme.diagnostic_error = c;
        }
        if let Some(c) = color("editorWarning.foreground") {
            theme.diagnostic_warning = c;
        }
        if let Some(c) = color("editorInfo.foreground") {
            theme.diagnostic_info = c;
        }
        if let Some(c) = color("editorHint.foreground") {
            theme.diagnostic_hint = c;
        }
        if let Some(c) = color("editorSpellChecker.foreground") {
            theme.spell_error = c;
        }

        // ── Diff ─────────────────────────────────────────────────────────
        // Alpha-blend diff backgrounds against the editor background so that
        // `#rrggbbaa` values (common in VSCode themes) produce correct results.
        if let Some(s) = colors
            .and_then(|c| c.get("diffEditor.insertedTextBackground"))
            .and_then(|v| v.as_str())
        {
            if let Some(c) = try_from_hex_over(s, theme.background) {
                theme.diff_added_bg = c;
            }
        }
        if let Some(s) = colors
            .and_then(|c| c.get("diffEditor.removedTextBackground"))
            .and_then(|v| v.as_str())
        {
            if let Some(c) = try_from_hex_over(s, theme.background) {
                theme.diff_removed_bg = c;
            }
        }
        // Re-derive the intra-line shades from whatever
        // `diff_added_bg`/`diff_removed_bg` ended up as above — otherwise
        // an imported theme that overrides those two keeps the OneDark
        // base's stale tint instead of one that matches its own colours.
        theme.diff_added_text_bg = theme.diff_added_bg.diff_text_tint();
        theme.diff_removed_text_bg = theme.diff_removed_bg.diff_text_tint();
        theme.diff_changed_bg = theme.background.blend(theme.git_modified, 0.22);

        // ── Annotations / ghost text ─────────────────────────────────────
        if let Some(c) = color("editorGhostText.foreground") {
            theme.ghost_text_fg = c;
        }

        // ── Token colours (syntax highlighting) ──────────────────────────
        if let Some(tc) = token_colors.and_then(|v| v.as_array()) {
            for entry in tc {
                let settings = match entry.get("settings") {
                    Some(s) => s,
                    None => continue,
                };
                let fg = settings
                    .get("foreground")
                    .and_then(|v| v.as_str())
                    .and_then(try_from_hex);
                let fg = match fg {
                    Some(c) => c,
                    None => continue,
                };
                let scopes = match entry.get("scope") {
                    Some(serde_json::Value::String(s)) => {
                        s.split(',').map(|s| s.trim()).collect::<Vec<_>>()
                    }
                    Some(serde_json::Value::Array(arr)) => {
                        arr.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>()
                    }
                    _ => continue,
                };
                for scope in &scopes {
                    match *scope {
                        "keyword" | "storage" | "storage.type" | "storage.modifier" => {
                            theme.keyword = fg;
                        }
                        "keyword.control"
                        | "keyword.control.flow"
                        | "keyword.control.conditional"
                        | "keyword.control.loop"
                        | "keyword.control.trycatch"
                        | "keyword.control.import" => {
                            theme.control_flow = fg;
                        }
                        "string"
                        | "string.quoted"
                        | "string.quoted.double"
                        | "string.quoted.single" => {
                            theme.string_lit = fg;
                        }
                        "comment" | "comment.line" | "comment.block" => {
                            theme.comment = fg;
                            theme.annotation_fg = fg;
                        }
                        "entity.name.function" | "support.function" | "meta.function-call" => {
                            theme.function = fg;
                        }
                        "entity.name.type"
                        | "support.type"
                        | "support.class"
                        | "entity.name.class"
                        | "entity.name.type.class" => {
                            theme.type_name = fg;
                            theme.semantic_namespace = fg;
                            theme.semantic_interface = fg;
                            theme.semantic_type_parameter = fg;
                        }
                        "variable" | "variable.other" | "variable.language" => {
                            theme.variable = fg;
                        }
                        "constant.numeric"
                        | "constant.numeric.integer"
                        | "constant.numeric.float" => {
                            theme.number = fg;
                        }
                        "entity.name.tag" => {
                            theme.semantic_decorator = fg;
                        }
                        "variable.parameter" | "variable.parameter.function" => {
                            theme.semantic_parameter = fg;
                        }
                        "variable.other.property" | "support.type.property-name" => {
                            theme.semantic_property = fg;
                        }
                        "variable.other.enummember" | "constant.other.enum" => {
                            theme.semantic_enum_member = fg;
                        }
                        "entity.name.function.macro" | "support.function.macro" => {
                            theme.semantic_macro = fg;
                            theme.macro_call = fg;
                        }
                        "keyword.operator"
                        | "keyword.operator.expression"
                        | "keyword.operator.logical" => {
                            theme.operator = fg;
                        }
                        "punctuation"
                        | "punctuation.definition"
                        | "punctuation.bracket"
                        | "punctuation.separator" => {
                            theme.punctuation = fg;
                        }
                        "entity.other.attribute-name" | "meta.attribute" => {
                            theme.attribute = fg;
                        }
                        "storage.modifier.lifetime" | "punctuation.definition.lifetime" => {
                            theme.lifetime = fg;
                        }
                        "constant" | "constant.language" | "constant.other" => {
                            theme.constant = fg;
                            theme.boolean = fg;
                        }
                        "constant.character.escape" => {
                            theme.escape = fg;
                        }
                        "entity.name.namespace" | "entity.name.module" => {
                            theme.module = fg;
                        }
                        _ => {}
                    }
                }
            }
        }

        // ── Derive remaining colours from the base palette ───────────────
        // Fuzzy finder query/title inherit from syntax colours if not set
        theme.fuzzy_query_fg = theme.function;
        theme.fuzzy_title_fg = theme.type_name;

        // Markdown headings from syntax palette
        theme.md_heading1 = theme.type_name;
        theme.md_heading2 = theme.function;
        theme.md_heading3 = theme.keyword;
        theme.md_code = theme.string_lit;
        theme.md_link = theme.function;

        Some(theme)
    }

    /// Return the foreground colour for a Tree-sitter scope name.
    pub fn scope_color(&self, scope: &str) -> Color {
        self.scope_color_opt(scope).unwrap_or(self.default_fg)
    }

    /// Same scope-name -> colour mapping as [`scope_color`](Self::scope_color),
    /// but returns `None` for a name this theme doesn't recognise instead of
    /// silently falling back to `default_fg`. Lets a caller distinguish
    /// "this is a real theme role" from "unknown name, use the default".
    pub fn scope_color_opt(&self, scope: &str) -> Option<Color> {
        Some(match scope {
            "keyword" => self.keyword,
            "keyword.control" => self.control_flow,
            "operator" => self.operator,
            "string" => self.string_lit,
            "comment" => self.comment,
            "function" | "function.call" | "method" | "method.call" => self.function,
            "type" | "class" | "struct" | "enum" | "interface" => self.type_name,
            "variable" => self.variable,
            "number" => self.number,
            "boolean" => self.boolean,
            "constant" => self.constant,
            "punctuation"
            | "punctuation.bracket"
            | "punctuation.delimiter"
            | "punctuation.special" => self.punctuation,
            "macro" | "macro_call" => self.macro_call,
            "attribute" => self.attribute,
            "lifetime" => self.lifetime,
            "escape" => self.escape,
            "module" | "namespace" => self.module,
            "parameter" => self.parameter,
            "property" | "field" => self.property,
            _ => return None,
        })
    }

    /// Map an LSP semantic token type + modifiers to a style.
    /// Returns `None` for unknown/unmapped token types (preserves tree-sitter coloring).
    pub fn semantic_token_style(&self, token_type: &str, modifiers: &[String]) -> Option<Style> {
        let fg = match token_type {
            "parameter" => self.semantic_parameter,
            "property" => self.semantic_property,
            "namespace" => self.semantic_namespace,
            "enumMember" => self.semantic_enum_member,
            "interface" => self.semantic_interface,
            "typeParameter" => self.semantic_type_parameter,
            "decorator" => self.semantic_decorator,
            "macro" => self.semantic_macro,
            // Reuse existing syntax colors for standard token types
            "keyword" | "modifier" => {
                // rust-analyzer sends "controlFlow" modifier for if/else/for/while/return etc.
                if modifiers.iter().any(|m| m == "controlFlow") {
                    self.control_flow
                } else {
                    self.keyword
                }
            }
            "function" | "method" => self.function,
            "type" | "class" | "struct" | "enum" => self.type_name,
            "variable" => self.variable,
            "string" | "regexp" => self.string_lit,
            "comment" => self.comment,
            "number" => self.number,
            "operator" => self.operator,
            "boolean" => self.boolean,
            "lifetime" => self.lifetime,
            "attribute" | "attributeBracket" => self.attribute,
            "builtinType" => self.type_name,
            _ => return None,
        };
        let bold = modifiers
            .iter()
            .any(|m| m == "declaration" || m == "definition");
        let italic = modifiers
            .iter()
            .any(|m| m == "readonly" || m == "static" || m == "deprecated");
        Some(Style {
            fg,
            bg: None,
            bold,
            italic,
            font_scale: 1.0,
        })
    }
}

/// Whether a per-window status line is reserved (and painted) at the bottom
/// of each editor window's own rect, given the engine's current state.
///
/// Single source of truth for "does this window reserve its bottom row for
/// its own status line". Accounts for `per_window_status`,
/// `separate_status` (which pulls the active window's status into a
/// separated bar above the terminal when on), and `terminal_maximized`
/// (which covers editor windows entirely).
pub fn window_status_row_reserved(engine: &Engine) -> bool {
    // While the terminal panel is maximized, editor windows are not the
    // visible surface at all (`breadcrumb_draw_targets` suppresses every
    // breadcrumb the same way), so nothing paints a per-window status row
    // regardless of the setting.
    if engine.terminal_maximized {
        return false;
    }
    let per_window_status = effective_window_status_line(engine);
    let bottom_panel_open = engine.terminal_open || engine.bottom_panel_open;
    let separate_status =
        per_window_status && !engine.settings.status_line_above_terminal && bottom_panel_open;
    per_window_status && !separate_status
}

/// `Settings::window_status_line` narrowed by `'laststatus'` (`:h 'laststatus'`)
/// — the value every status-line-visibility read site should use instead
/// of the raw field.
///
/// `'laststatus'` is `0`/`1`/`2`/`3` in real Vim; vimcode's status line is
/// architecturally per-window (`Settings::window_status_line`), not the
/// single split-spanning line real Vim's `3` draws, so `3` falls back to
/// `2`'s behavior here rather than being modeled — see the field doc
/// comment on [`crate::core::Settings::laststatus`].
pub fn effective_window_status_line(engine: &Engine) -> bool {
    match engine.settings.laststatus {
        0 => false,
        1 => engine.settings.window_status_line && engine.windows.len() > 1,
        _ => engine.settings.window_status_line,
    }
}

/// Whether `'laststatus'` allows *any* status line — per-window or global —
/// to be visible at all, independent of `Settings::window_status_line`
/// (`:h 'laststatus'`).
///
/// Returns `false` for `laststatus=0` and `laststatus=1` with one window,
/// the cases where no status line of *any* kind should show. This
/// complements `effective_window_status_line`, which also returns `false`
/// in those cases but cannot express whether to show a global fallback bar.
pub fn any_status_line_visible(engine: &Engine) -> bool {
    match engine.settings.laststatus {
        0 => false,
        1 => engine.windows.len() > 1,
        _ => true,
    }
}

/// Whether the bottom band needs a dedicated row for the **global**
/// (non-per-window) status bar — i.e. no window paints its own status row
/// (`!effective_window_status_line`) but `'laststatus'` still allows some
/// status line to show (`any_status_line_visible`). When this is `false`,
/// the bottom band's status-line footprint is a single row: either each
/// window carries its own (`effective_window_status_line` true), or
/// `'laststatus'` hides the status line entirely and only the always-present
/// command line remains.
pub fn global_status_bar_visible(engine: &Engine) -> bool {
    !effective_window_status_line(engine) && any_status_line_visible(engine)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // ─── quadraui theme mapping ────────────────────────────────────────────
    //
    // `to_quadraui_theme` (and its `_chrome`/`_editor` halves) is the single
    // place vimcode's rich `render::Theme` is narrowed down to the small
    // `quadraui::Theme` every rasteriser actually paints with. This is the
    // regression test for bugs where fields were wrong or missing and fell
    // through to quadraui's own hardcoded dark `Theme::default()`.

    /// `inactive_selected_bg` was never set at all (falling through to
    /// quadraui's dark `Theme::default()`, `rgb(35, 40, 58)`, unreadable),
    /// and `scrollbar_track` was mapped to `theme.separator` instead of
    /// vimcode's own dedicated `theme.scrollbar_track` field. Both are
    /// asserted against `light`, whose values for these fields are
    /// nothing like quadraui's dark defaults.
    #[test]
    fn to_quadraui_theme_maps_inactive_selected_bg_and_scrollbar_track_from_vimcode_theme() {
        let theme = Theme::light();
        let q = to_quadraui_theme(&theme);
        let default = quadraui::Theme::default();

        assert_eq!(q.inactive_selected_bg, theme.sidebar_sel_bg_inactive);
        assert_ne!(q.inactive_selected_bg, default.inactive_selected_bg);

        assert_eq!(q.scrollbar_track, theme.scrollbar_track);
        assert_ne!(q.scrollbar_track, default.scrollbar_track);
    }

    /// Every unmapped key must trace back to a vimcode theme field rather
    /// than silently keeping quadraui's dark default, the same way
    /// `inactive_selected_bg` did.
    #[test]
    fn to_quadraui_theme_maps_badge_board_and_card_hint_keys_from_vimcode_theme() {
        let theme = Theme::light();
        let q = to_quadraui_theme(&theme);
        let default = quadraui::Theme::default();

        assert_eq!(q.board_selected_card_bg, theme.fuzzy_selected_bg);
        assert_eq!(q.board_col_header_bg, theme.status_bg);
        assert_eq!(q.badge_running, theme.lightbulb);
        assert_eq!(q.badge_passed, theme.git_added);
        assert_eq!(q.badge_warning, theme.diagnostic_warning);
        assert_eq!(q.badge_blocked, theme.diagnostic_error);
        assert_eq!(q.card_hint_bg, theme.hover_bg);
        assert_eq!(q.card_hint_fg, theme.hover_fg);

        // None of these six keys' `light` values happen to coincide
        // with quadraui's own dark default — if they ever silently fell
        // back to it (e.g. a future field addition landing behind a
        // reintroduced `..Theme::default()` spread), this would catch it.
        assert_ne!(q.board_selected_card_bg, default.board_selected_card_bg);
        assert_ne!(q.board_col_header_bg, default.board_col_header_bg);
        assert_ne!(q.badge_running, default.badge_running);
        assert_ne!(q.badge_passed, default.badge_passed);
        assert_ne!(q.badge_warning, default.badge_warning);
        assert_ne!(q.badge_blocked, default.badge_blocked);
        assert_ne!(q.card_hint_bg, default.card_hint_bg);
        assert_ne!(q.card_hint_fg, default.card_hint_fg);
    }

    /// Every field on `quadraui::Theme` must be reachable from
    /// `to_quadraui_theme`'s output via some vimcode `Theme` field.
    /// The struct literal has no `..quadraui::Theme::default()` spread,
    /// so a future field added upstream is a compile error until mapped,
    /// rather than a silent dark leak discovered by eye later.
    #[test]
    fn to_quadraui_theme_maps_every_field_from_light() {
        let theme = Theme::light();
        let q = to_quadraui_theme(&theme);

        assert_eq!(q.background, theme.background);
        assert_eq!(q.foreground, theme.foreground);
        assert_eq!(q.tab_bar_bg, theme.tab_bar_bg);
        assert_eq!(q.tab_active_bg, theme.tab_active_bg);
        assert_eq!(q.tab_active_fg, theme.tab_active_fg);
        assert_eq!(q.tab_inactive_fg, theme.tab_inactive_fg);
        assert_eq!(q.tab_preview_active_fg, theme.tab_preview_active_fg);
        assert_eq!(q.tab_preview_inactive_fg, theme.tab_preview_inactive_fg);
        assert_eq!(q.separator, theme.separator);
        assert_eq!(q.surface_bg, theme.fuzzy_bg);
        assert_eq!(q.surface_fg, theme.fuzzy_fg);
        assert_eq!(q.selected_bg, theme.fuzzy_selected_bg);
        assert_eq!(q.inactive_selected_bg, theme.sidebar_sel_bg_inactive);
        assert_eq!(q.border_fg, theme.fuzzy_border);
        assert_eq!(q.title_fg, theme.fuzzy_title_fg);
        assert_eq!(q.header_bg, theme.status_bg);
        assert_eq!(q.header_fg, theme.status_fg);
        assert_eq!(q.muted_fg, theme.line_number_fg);
        assert_eq!(q.error_fg, theme.diagnostic_error);
        assert_eq!(q.warning_fg, theme.diagnostic_warning);
        assert_eq!(q.query_fg, theme.fuzzy_query_fg);
        assert_eq!(q.match_fg, theme.fuzzy_match_fg);
        assert_eq!(q.accent_fg, theme.cursor);
        assert_eq!(q.hover_bg, theme.hover_bg);
        assert_eq!(q.hover_fg, theme.hover_fg);
        assert_eq!(q.hover_border, theme.hover_border);
        assert_eq!(q.input_bg, theme.completion_bg);
        assert_eq!(q.inactive_fg, theme.status_inactive_fg);
        assert_eq!(q.selection_bg, theme.selection);
        assert_eq!(q.link_fg, theme.md_link);
        assert_eq!(q.completion_bg, theme.completion_bg);
        assert_eq!(q.completion_fg, theme.completion_fg);
        assert_eq!(q.completion_border, theme.completion_border);
        assert_eq!(q.completion_selected_bg, theme.completion_selected_bg);
        assert_eq!(q.accent_bg, theme.tab_active_accent);
        assert_eq!(q.scrollbar_track, theme.scrollbar_track);
        assert_eq!(q.scrollbar_thumb, theme.scrollbar_thumb);
        assert_eq!(q.command_line_bg, theme.command_bg);
        assert_eq!(q.command_line_fg, theme.command_fg);
        assert_eq!(q.editor_active_background, theme.active_background);
        assert_eq!(q.cursorline_bg, theme.cursorline_bg);
        assert_eq!(q.dap_stopped_bg, theme.dap_stopped_bg);
        assert_eq!(q.colorcolumn_bg, theme.colorcolumn_bg);
        assert_eq!(q.diff_added_bg, theme.diff_added_bg);
        assert_eq!(q.diff_removed_bg, theme.diff_removed_bg);
        assert_eq!(q.diff_changed_bg, theme.diff_changed_bg);
        assert_eq!(q.diff_padding_bg, theme.diff_padding_bg);
        assert_eq!(q.line_number_fg, theme.line_number_fg);
        assert_eq!(q.line_number_active_fg, theme.line_number_active_fg);
        assert_eq!(q.diagnostic_error, theme.diagnostic_error);
        assert_eq!(q.diagnostic_warning, theme.diagnostic_warning);
        assert_eq!(q.diagnostic_info, theme.diagnostic_info);
        assert_eq!(q.diagnostic_hint, theme.diagnostic_hint);
        assert_eq!(q.git_added, theme.git_added);
        assert_eq!(q.git_modified, theme.git_modified);
        assert_eq!(q.git_deleted, theme.git_deleted);
        assert_eq!(q.lightbulb, theme.lightbulb);
        assert_eq!(q.spell_error, theme.spell_error);
        assert_eq!(q.cursor, theme.cursor);
        assert_eq!(q.cursor_normal_alpha, theme.cursor_normal_alpha as f32);
        assert_eq!(q.selection, theme.selection);
        assert_eq!(q.selection_alpha, theme.selection_alpha as f32);
        assert_eq!(q.yank_highlight_bg, theme.yank_highlight_bg);
        assert_eq!(q.yank_highlight_alpha, theme.yank_highlight_alpha as f32);
        assert_eq!(q.bracket_match_bg, theme.bracket_match_bg);
        assert_eq!(q.indent_guide_fg, theme.indent_guide_fg);
        assert_eq!(q.indent_guide_active_fg, theme.indent_guide_active_fg);
        assert_eq!(q.annotation_fg, theme.annotation_fg);
        assert_eq!(q.ghost_text_fg, theme.ghost_text_fg);
        assert_eq!(q.board_selected_card_bg, theme.fuzzy_selected_bg);
        assert_eq!(q.board_col_header_bg, theme.status_bg);
        assert_eq!(q.badge_running, theme.lightbulb);
        assert_eq!(q.badge_passed, theme.git_added);
        assert_eq!(q.badge_warning, theme.diagnostic_warning);
        assert_eq!(q.badge_blocked, theme.diagnostic_error);
        assert_eq!(q.card_hint_bg, theme.hover_bg);
        assert_eq!(q.card_hint_fg, theme.hover_fg);
    }

    // ─── vimcode default theme branding ─────────────────────────────────────

    /// An unrecognised colorscheme name, and the deprecated `"vscode-dark-modern"`
    /// / `"vscode"` aliases, all resolve to vimcode's default dark theme.
    /// `Theme` has no `PartialEq`/`Debug`, so compare representative fields
    /// rather than whole structs.
    #[test]
    fn from_name_default_and_deprecated_vscode_aliases_resolve_to_dark() {
        let default_dark = Theme::dark();
        for name in ["not-a-real-theme", "dark", "vscode-dark-modern", "vscode"] {
            let theme = Theme::from_name(name);
            assert_eq!(theme.background, default_dark.background, "name={name}");
            assert_eq!(theme.status_bg, default_dark.status_bg, "name={name}");
            assert_eq!(
                theme.activity_active_accent, default_dark.activity_active_accent,
                "name={name}"
            );
        }
    }

    /// `"light"`, and the deprecated `"vscode-light"` / `"light+"` aliases a
    /// user's `settings.json` may already hold, all resolve to vimcode's
    /// default light theme.
    #[test]
    fn from_name_light_and_deprecated_vscode_aliases_resolve_to_light() {
        let default_light = Theme::light();
        for name in ["light", "vscode-light", "light+"] {
            let theme = Theme::from_name(name);
            assert_eq!(theme.background, default_light.background, "name={name}");
            assert_eq!(theme.status_bg, default_light.status_bg, "name={name}");
        }
    }

    /// `"vscode-dark"` — a name a user's `settings.json` can already hold,
    /// written there by their own `:colorscheme vscode-dark` — keeps meaning
    /// the saturated-blue classic Dark+ palette (`vscode_dark`), as do its
    /// `"dark+"` and `"vscode-dark-classic"` aliases. It is unaffected by the
    /// `"dark"`/`"light"` rebrand.
    #[test]
    fn from_name_classic_aliases_resolve_to_dark_plus() {
        let classic = Theme::vscode_dark();
        let default_dark = Theme::dark();
        for name in ["vscode-dark", "dark+", "vscode-dark-classic"] {
            let theme = Theme::from_name(name);
            assert_eq!(theme.background, classic.background, "name={name}");
            assert_eq!(theme.status_bg, classic.status_bg, "name={name}");
            assert_ne!(theme.status_bg, default_dark.status_bg, "name={name}");
        }
        assert_eq!(classic.status_bg, hex("#007acc"));
    }

    /// `"vscode-dark"` stays an offerable built-in name, so a user who sets it
    /// explicitly still sees it in `:colorscheme`'s list and the settings
    /// panel's cycle, alongside the `"dark"` default. The deprecated
    /// `"vscode-dark-modern"`/`"vscode-light"` spellings stay absent from
    /// this offered list, though `from_name` still resolves them.
    #[test]
    fn available_names_keeps_vscode_dark_alongside_dark_and_light() {
        let names = Theme::available_names();
        assert!(names.iter().any(|n| n == "vscode-dark"), "{names:?}");
        assert!(names.iter().any(|n| n == "dark"), "{names:?}");
        assert!(names.iter().any(|n| n == "light"), "{names:?}");
        assert!(
            !names.iter().any(|n| n == "vscode-dark-modern"),
            "{names:?}"
        );
        assert!(!names.iter().any(|n| n == "vscode-light"), "{names:?}");
    }

    /// vimcode's default dark theme's UI chrome diverges from VS Code's own
    /// token values: a teal-tinted neutral status bar/tab bar (not VS Code
    /// Dark Modern's plain neutral grey, and not Dark+'s saturated blue),
    /// with a teal accent (not VS Code's blue) reserved for the tab
    /// indicator, selection highlight and focus-style elements.
    #[test]
    fn dark_chrome_diverges_from_vs_code_tokens() {
        let theme = Theme::dark();

        // statusBar.background / tabsBackground share a teal-tinted neutral:
        // neither VS Code Dark Modern's plain grey `181818` nor Dark+'s
        // saturated blue `007acc`.
        assert_eq!(theme.status_bg, hex("#171b1b"));
        assert_eq!(theme.tab_bar_bg, hex("#171b1b"));
        assert_eq!(theme.status_bg, theme.tab_bar_bg);
        assert_ne!(theme.status_bg, hex("#181818"));
        assert_ne!(theme.status_bg, hex("#007acc"));

        // editor.background is unchanged from VS Code Dark Modern.
        assert_eq!(theme.background, hex("#1f1f1f"));

        // Teal accent, not VS Code's blue, on the active tab border, activity
        // bar marker and list selection.
        assert_eq!(theme.tab_active_accent, hex("#2cc9a3"));
        assert_eq!(theme.activity_active_accent, hex("#2cc9a3"));
        assert_eq!(theme.fuzzy_selected_bg, hex("#1d5c4e"));
        assert_ne!(theme.tab_active_accent, hex("#0078d4"));
        assert_ne!(theme.activity_active_accent, hex("#0078d4"));

        assert_eq!(theme.scrollbar_thumb, hex("#3f4a47"));
    }

    /// vimcode's default light theme's UI chrome diverges from VS Code's own
    /// Light+ token values the same way `dark` diverges from Dark
    /// Modern/Dark+: a teal accent in place of VS Code's signature blue.
    #[test]
    fn light_chrome_diverges_from_vs_code_tokens() {
        let theme = Theme::light();

        assert_eq!(theme.tab_bar_bg, hex("#e3eeec"));
        assert_ne!(theme.tab_bar_bg, hex("#ececec"));

        assert_eq!(theme.status_bg, hex("#1d7a6c"));
        assert_eq!(theme.tab_active_accent, hex("#1d7a6c"));
        assert_eq!(theme.activity_active_accent, hex("#1d7a6c"));
        assert_ne!(theme.status_bg, hex("#007acc"));
        assert_ne!(theme.tab_active_accent, hex("#005fb8"));
        assert_ne!(theme.activity_active_accent, hex("#646e6e"));

        assert_eq!(theme.fuzzy_selected_bg, hex("#1d7a6c"));
        assert_ne!(theme.fuzzy_selected_bg, hex("#0060c0"));
    }

    /// Syntax token colours are untouched by the chrome rebrand: `dark`'s
    /// highlighting stays pixel-identical to classic Dark+, and `light`'s
    /// stays pixel-identical to VS Code Light+.
    #[test]
    fn dark_and_light_token_colors_match_vs_code_classic() {
        let dark = Theme::dark();
        let classic_dark = Theme::vscode_dark();

        assert_eq!(dark.keyword, classic_dark.keyword);
        assert_eq!(dark.control_flow, classic_dark.control_flow);
        assert_eq!(dark.string_lit, classic_dark.string_lit);
        assert_eq!(dark.comment, classic_dark.comment);
        assert_eq!(dark.function, classic_dark.function);
        assert_eq!(dark.type_name, classic_dark.type_name);
        assert_eq!(dark.variable, classic_dark.variable);
        assert_eq!(dark.number, classic_dark.number);

        let light = Theme::light();
        assert_eq!(light.keyword, hex("#0000ff"));
        assert_eq!(light.string_lit, hex("#a31515"));
        assert_eq!(light.comment, hex("#008000"));
        assert_eq!(light.function, hex("#795e26"));
    }
}
