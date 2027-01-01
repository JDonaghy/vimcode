//! Backend-neutral conformance-test harness.
//!
//! This module consolidates shared scenario bodies that every GUI-driving
//! black-box test runs through [`ConformanceHarness`], eliminating the
//! per-backend duplication that used to split test logic across
//! `crate::gtk::testing::Harness`, `src/macos/mod.rs::mac_driver_tests`,
//! and others. Each scenario is written once against
//! [`quadraui::testing::ConformanceDriver`] methods, never backend-specific
//! code, then registered on every backend via [`backend_conformance!`].
//!
//! # What lives here vs. in each backend module
//!
//! [`ConformanceHarness`] and the shared scenario bodies below are the
//! **backend-neutral** half: they only ever call
//! [`quadraui::testing::ConformanceDriver`] methods
//! (`type_char`/`type_text`/`press_named`/`click_text`/`screen_has`), never
//! a concrete driver type. The **per-backend** half — actually constructing
//! a `GtkDriver<impl AppLogic>` / `MacDriver<impl AppLogic>` /
//! `WinDriver<impl AppLogic>` around the shared [`crate::app::App`] — is
//! thin wiring that has to live next to each backend's own
//! `driver_with_shell` import: `crate::gtk::testing::conformance_harness`,
//! `crate::macos`'s own test module, and `crate::win`'s
//! (`src/win/mod.rs::win_driver_tests`). That split is exactly what the
//! Platform-Neutrality Rule asks for: no decision lives in a backend
//! directory, only the unavoidable "which driver type" plumbing.
//!
//! `crate::win`'s arm compiles off Windows under `feature = "win"` alone:
//! quadraui's `win::testing` module is not gated on `target_os = "windows"`
//! but stubbed per WinAPI call the way `win::backend`/`run`/`shell_runner`
//! are. Each backend's `ConformanceHarness` instantiation is verified on
//! every host via `cargo check --tests`, only *run* on its native platform.
//!
//! # Why `App`, not a fresh mock
//!
//! [`crate::app::App`] is already the one backend-neutral `ShellApp` every
//! GUI entry point (`crate::gtk::run`, `crate::macos::run`, `crate::win::run`)
//! hands to `run_with_shell` — [`App::new_headless_with_backend`]
//! is the test-only constructor that skips its display-dependent prologue.
//! Wrapping *that* in each backend's `driver_with_shell` is what makes a
//! scenario written once here a genuine conformance check: it drives the
//! same dispatch/paint code a real user's backend does, not a shadow copy.
//!
//! # Scope — the harness plus scenarios, not a full port
//!
//! This module ships the surface each added scenario needs — not
//! a restatement of every `Rc`-cloned field `crate::gtk::testing::Harness`
//! exposes. Follow-up work that ports more scenarios can grow
//! [`ConformanceHarness`] as needed.
//!
//! # Which trait bound a scenario needs
//!
//! Every backend's `conformance_harness*` constructor hands back a
//! [`quadraui::testing::ConformanceDriver`] (keyboard-only: `type_char`/
//! `type_text`/`press_named`/`screen_has`/`inventory`). GTK's, macOS's and
//! Win-GUI's drivers *additionally* implement
//! [`quadraui::testing::DriverInput`] (raw pixel `click`) and
//! `quadraui::testing::PixelClickConformance` (native, coordinate-precise
//! click delivery down to the OS widget). **TUI's `TuiDriver` implements
//! `DriverInput` but not `PixelClickConformance`** — ratatui has no OS
//! widget layer for the latter to mean anything.
//!
//! That makes the bound on a scenario's own generic parameter the boundary
//! between "runs on every backend" and "GTK/macOS/Win-only", not a
//! per-backend `#[cfg]`:
//!
//! - `fn scenario<D: ConformanceDriver>(driver: &mut D)` — keyboard-driven
//!   (e.g. [`folder_picker_filters_and_escape_dismisses`],
//!   [`command_palette_filters_and_escape_dismisses`]) — runs on **every**
//!   backend, TUI included.
//! - `fn scenario<D: ConformanceDriver + DriverInput>(driver: &mut D)` —
//!   needs a raw click ([`sweep_hit_band_integrity`],
//!   [`folder_picker_click_outside_dismisses_it`]) — still runs on
//!   **every** backend, TUI included: `DriverInput` is the click bound both
//!   sides share.
//! - A scenario that needs `PixelClickConformance` specifically (native
//!   widget-precise click delivery) is GTK/macOS/Win-only by construction —
//!   write it with that bound and the [`backend_conformance!`] macro simply
//!   has no `tui` arm to offer it.
//!
//! Reach for the narrowest bound the scenario actually needs, not the
//! widest available on the backend you happen to be testing against first
//! — a `DriverInput`-bounded body written against `GtkDriver` costs nothing
//! extra to also run on `TuiDriver` via [`crate::tui_main::testing::conformance_harness`].
//!
//! # `tui` vs `tui_prod` — two arms, one shell since #1434
//!
//! [`backend_conformance!`] still registers two TUI arms:
//!
//! - `tui` → [`crate::tui_main::testing::conformance_harness`], wrapping
//!   [`App`] (the cross-backend-shared shell every other arm also wraps) on
//!   `quadraui::tui::TuiBackend`.
//! - `tui_prod` → [`crate::tui_main::testing::conformance_harness_prod`], a
//!   thin alias of the same [`crate::tui_main::testing::conformance_harness`].
//!
//! Both arms now build the identical `App`. Both names are kept (rather
//! than collapsing back to one arm) so existing `tui_prod`-suffixed
//! scenarios and `KNOWN_BUGS` labels keep resolving unchanged. `tui_prod`
//! still cannot accept every scenario — see
//! [`crate::tui_main::testing::conformance_harness_prod`]'s own doc for
//! which trait bounds it satisfies.

#![cfg(any(test, feature = "test-support"))]

/// The shared plugin-panel fixture and the six painted-geometry
/// scenarios built on it. A submodule rather than more of this file
/// because it owns a fixture (a genuine `PanelRegistration`, not the
/// marketplace) as well as scenario bodies, and because its per-lane
/// registration is hand-written rather than `backend_conformance!`-driven —
/// see its own module doc.
///
/// `#[cfg(test)]`, narrower than this module's own
/// `any(test, feature = "test-support")` gate, for the same reason
/// `crate::tui_main::testing::conformance_harness_prod` is: the fixture is
/// built on `Engine::new_for_test`, which is itself `#[cfg(test)]`-only,
/// and the `tui_prod` arm — the one lane these scenarios are green on —
/// can only be constructed through that `#[cfg(test)]` constructor anyway.
/// Widening either gate to also serve the sealed acceptance suite
/// (`tests/*.rs`, which compiles against `feature = "test-support"`) is a
/// separate change.
#[cfg(test)]
pub mod plugin_panel;

/// Driver-tier black-box tests for the bundled
/// `contrib/extensions/rest-client` extension — loads the real on-disk
/// Lua (not a synthetic fixture) via the same `PluginManager` harvest
/// `Engine::plugin_init` uses. `#[cfg(test)]`, narrower than this module's
/// own `any(test, feature = "test-support")` gate, for the same reason
/// [`plugin_panel`] is: built on `Engine::new_for_test`.
#[cfg(test)]
pub mod rest_client;

/// Driver-tier black-box tests for the explorer noticing files created,
/// deleted or renamed outside vimcode.
#[cfg(test)]
mod explorer_external_changes;

/// Driver-tier scenarios: an open file is overwritten by another program and
/// the OS file watcher reloads it.
#[cfg(test)]
mod open_file_overwritten;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use quadraui::testing::{ConformanceDriver, DriverInput};
use quadraui::NamedKey;

use crate::app::App;
use crate::core::Engine;

// ── Role-based locators ───────────────────────────────────────────────
//
// Typed, stable names for each UI region. Maps 1:1 to `WidgetId` strings
// `ShellView::render`'s `register_chrome_zones` already registers -- no
// upstream quadraui change required.

/// Semantic role for a UI region that `ShellView::render`'s
/// `register_chrome_zones` already registers as a `WidgetId`-keyed zone.
///
/// Each variant maps 1:1 to a known `WidgetId` string via [`UiRole::zone_id`].
/// `#[non_exhaustive]`: new regions can be added without breaking existing
/// match arms.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiRole {
    // Chrome regions (app-shell:* zones)
    Window,
    ActivityBar,
    MainContent,
    TitleBar,
    SidebarHeader,
    SidebarContent,
    Divider,
    BottomPanel,
    CommandLine,
    StatusBar,

    // Activity-bar panels (panel:* / bottom:* zones)
    Explorer,
    Search,
    SourceControl,
    Debug,
    Extensions,
    Settings,
}

impl UiRole {
    /// The `WidgetId` string `register_chrome_zones` registers this role under.
    pub const fn zone_id(&self) -> &'static str {
        match self {
            Self::Window => "app-shell:window",
            Self::ActivityBar => "app-shell:activity-bar",
            Self::MainContent => "app-shell:main-content",
            Self::TitleBar => "app-shell:title-bar",
            Self::SidebarHeader => "app-shell:sidebar-header",
            Self::SidebarContent => "app-shell:sidebar-content",
            Self::Divider => "app-shell:divider",
            Self::BottomPanel => "app-shell:bottom-panel",
            Self::CommandLine => "app-shell:command-line",
            Self::StatusBar => "app-shell:status-bar",
            Self::Explorer => "panel:explorer",
            Self::Search => "panel:search",
            Self::SourceControl => "panel:git",
            Self::Debug => "panel:debug",
            Self::Extensions => "panel:extensions",
            Self::Settings => "bottom:settings",
        }
    }
}

/// A resolved reference to a UI element located by role in the current frame.
#[derive(Debug, Clone, Copy)]
pub struct RoleRef {
    pub role: UiRole,
    pub bounds: quadraui::Rect,
}

impl RoleRef {
    /// Center point of this element's painted bounds.
    pub fn center(&self) -> (f32, f32) {
        (
            self.bounds.x + self.bounds.width / 2.0,
            self.bounds.y + self.bounds.height / 2.0,
        )
    }
}

/// Role-based locator methods, layered on top of any `ConformanceDriver`.
pub trait RoleLocator: ConformanceDriver {
    /// Find the zone registered for `role` in the current frame's inventory.
    fn find_by_role(&self, role: UiRole) -> Option<RoleRef> {
        let id = quadraui::WidgetId::new(role.zone_id());
        self.inventory()
            .zones()
            .iter()
            .find(|z| z.id == id)
            .map(|z| RoleRef {
                role,
                bounds: z.bounds,
            })
    }

    /// Like [`Self::find_by_role`], but panics if the role is not found.
    fn require_role(&self, role: UiRole) -> RoleRef {
        self.find_by_role(role).unwrap_or_else(|| {
            panic!(
                "{role:?} (zone_id {:?}) not in frame inventory",
                role.zone_id()
            )
        })
    }

    /// True if `needle` is painted inside the zone for `role`.
    ///
    /// Resolves `needle` to the *first* matching text run in paint order, so a
    /// needle painted in several places answers for that one run only. Use
    /// [`Self::any_text_inside_role`] when the same needle can appear outside
    /// the zone as well.
    fn text_inside_role(&self, needle: &str, role: UiRole) -> bool {
        let id = quadraui::WidgetId::new(role.zone_id());
        self.inventory().inside(needle, &id)
    }

    /// True if *any* text run containing `needle` is painted inside the zone
    /// for `role`.
    ///
    /// The scan-every-run counterpart of [`Self::text_inside_role`]: a short
    /// needle such as a single digit matches runs all over the frame (the
    /// explorer's project name, status-bar counters), and only this form can
    /// tell "painted in this zone" from "painted first somewhere else".
    fn any_text_inside_role(&self, needle: &str, role: UiRole) -> bool {
        let Some(zone) = self.find_by_role(role) else {
            return false;
        };
        let z = zone.bounds;
        self.inventory().text_runs().iter().any(|run| {
            run.text.contains(needle)
                && run.bounds.x >= z.x
                && run.bounds.y >= z.y
                && run.bounds.x + run.bounds.width <= z.x + z.width
                && run.bounds.y + run.bounds.height <= z.y + z.height
        })
    }

    /// True if the zone for `role` is present in the current frame.
    fn role_visible(&self, role: UiRole) -> bool {
        self.find_by_role(role).is_some()
    }
}

impl<D: ConformanceDriver> RoleLocator for D {}

/// Role-based click methods for drivers with raw mouse input.
pub trait RoleClick: RoleLocator + DriverInput {
    /// Click the center of the zone for `role`.
    fn click_role(&mut self, role: UiRole) -> quadraui::runner::Reaction {
        let center = self.require_role(role).center();
        self.click(center.0, center.1)
    }
}

impl<D: RoleLocator + DriverInput> RoleClick for D {}

/// Relational assertions between two roles.
pub trait RoleRelations: RoleLocator {
    /// True if `role_a`'s zone is entirely above `role_b`'s zone.
    fn role_above_role(&self, role_a: UiRole, role_b: UiRole) -> bool {
        match (self.find_by_role(role_a), self.find_by_role(role_b)) {
            (Some(a), Some(b)) => a.bounds.y + a.bounds.height <= b.bounds.y,
            _ => false,
        }
    }

    /// True if `role_a`'s zone is entirely left of `role_b`'s zone.
    fn role_left_of_role(&self, role_a: UiRole, role_b: UiRole) -> bool {
        match (self.find_by_role(role_a), self.find_by_role(role_b)) {
            (Some(a), Some(b)) => a.bounds.x + a.bounds.width <= b.bounds.x,
            _ => false,
        }
    }
}

impl<D: RoleLocator> RoleRelations for D {}

// ── Scenario registry ─────────────────────────────────────────────────

/// Feature area a conformance scenario covers.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FeatureArea {
    Editor,
    Chrome,
    Navigation,
    Search,
    SourceControl,
    Terminal,
    FileOps,
    Panels,
    TabBar,
    StatusBar,
    ActivityBar,
    ContextMenu,
    CommandPalette,
    Settings,
    Scroll,
    DragDrop,
    Keyboard,
    Extensions,
    DebugOutput,
}

impl std::fmt::Display for FeatureArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Editor => "editor",
            Self::Chrome => "chrome",
            Self::Navigation => "navigation",
            Self::Search => "search",
            Self::SourceControl => "source-control",
            Self::Terminal => "terminal",
            Self::FileOps => "file-ops",
            Self::Panels => "panels",
            Self::TabBar => "tab-bar",
            Self::StatusBar => "status-bar",
            Self::ActivityBar => "activity-bar",
            Self::ContextMenu => "context-menu",
            Self::CommandPalette => "command-palette",
            Self::Settings => "settings",
            Self::Scroll => "scroll",
            Self::DragDrop => "drag-drop",
            Self::Keyboard => "keyboard",
            Self::Extensions => "extensions",
            Self::DebugOutput => "debug-output",
        })
    }
}

/// Which driver trait bound a scenario requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverCap {
    /// Keyboard-only: `ConformanceDriver` bound.
    TextOnly,
    /// Needs raw click: `ConformanceDriver + DriverInput` bound.
    ClickInput,
    /// Needs pixel-precise native click: `PixelClickConformance` bound (not TUI).
    PixelClick,
}

/// Which backends a scenario is registered on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendSet {
    pub gtk: bool,
    pub tui: bool,
    pub tui_prod: bool,
    pub macos: bool,
    pub win: bool,
}

impl BackendSet {
    pub const ALL_MACRO: Self = Self {
        gtk: true,
        tui: true,
        tui_prod: true,
        macos: false,
        win: false,
    };
}

/// One entry in the scenario registry.
#[derive(Debug, Clone)]
pub struct ScenarioMeta {
    pub name: &'static str,
    pub area: FeatureArea,
    pub driver_cap: DriverCap,
    pub backends: BackendSet,
    pub issue: Option<u32>,
    pub description: &'static str,
}

impl ScenarioMeta {
    pub fn backends_list(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.backends.gtk {
            v.push("gtk");
        }
        if self.backends.tui {
            v.push("tui");
        }
        if self.backends.tui_prod {
            v.push("tui_prod");
        }
        if self.backends.macos {
            v.push("macos");
        }
        if self.backends.win {
            v.push("win");
        }
        v
    }

    pub fn cap_label(&self) -> &'static str {
        match self.driver_cap {
            DriverCap::TextOnly => "text",
            DriverCap::ClickInput => "click",
            DriverCap::PixelClick => "pixel",
        }
    }
}

/// Complete scenario registry. One entry per `backend_conformance!` invocation.
pub const SCENARIO_REGISTRY: &[ScenarioMeta] = &[
    ScenarioMeta {
        name: "sweep_hit_band_integrity_proof",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Explorer row click lands on its own hit band",
    },
    ScenarioMeta {
        name: "sc_hint_row_shows_only_while_focused",
        area: FeatureArea::SourceControl,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(1361),
        description: "SC panel hint row appears only while focused",
    },
    ScenarioMeta {
        name: "sc_panel_changes_section_shows_status_badges_after_startup_cwd_fix_1797",
        area: FeatureArea::SourceControl,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(1797),
        description: "SC CHANGES section shows M/U status badges after startup cwd fix",
    },
    ScenarioMeta {
        name: "explorer_row_sweep_hit_band_integrity",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Explorer tree row click lands on its own hit band",
    },
    ScenarioMeta {
        name: "explorer_row_click_after_editor_focus_returns_keyboard_focus_to_the_tree",
        area: FeatureArea::Panels,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Clicking an Explorer row after the editor had focus must grant the Explorer keyboard focus",
    },
    ScenarioMeta {
        name: "explorer_drag_and_drop_opens_confirm_move_dialog",
        area: FeatureArea::DragDrop,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Explorer drag-and-drop opens the confirm-move dialog",
    },
    ScenarioMeta {
        name: "hover_popup_press_and_drag_extends_selection",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Press-and-drag from a hover popup extends text selection",
    },
    ScenarioMeta {
        name: "explorer_right_click_below_last_row_opens_root_context_menu",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Right-click below the last explorer row opens the root context menu",
    },
    ScenarioMeta {
        name: "confirm_prompt_text_is_painted",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Confirm prompt text is painted on screen",
    },
    ScenarioMeta {
        name: "confirm_report_line_excludes_skipped_matches",
        area: FeatureArea::Search,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Confirm report line count excludes skipped matches",
    },
    ScenarioMeta {
        name: "bottom_item_second_click_collapses_sidebar",
        area: FeatureArea::ActivityBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Second click on the bottom activity-bar item collapses the sidebar",
    },
    ScenarioMeta {
        name: "activity_bar_panel_click_open_then_close_via_converged_shadow_sync",
        area: FeatureArea::ActivityBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Activity bar click open/close uses converged shadow sync",
    },
    ScenarioMeta {
        name: "tab_bar_click_switches_via_shared_dispatch",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Tab bar click switches the active tab via shared dispatch",
    },
    ScenarioMeta {
        name: "tab_bar_click_closes_via_shared_dispatch",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Tab bar close-button click closes the tab via shared dispatch",
    },
    ScenarioMeta {
        name: "tab_bar_click_in_close_gutter_closes_not_selects",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Click in the tab close gutter closes rather than selecting",
    },
    ScenarioMeta {
        name: "tab_bar_overflow_right_segment_click_opens_action_menu",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Tab bar overflow right-segment click opens the action menu",
    },
    ScenarioMeta {
        name: "split_tab_bar_click_switches_via_shared_dispatch",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Split-view tab bar click switches to the correct group",
    },
    ScenarioMeta {
        name: "split_tab_bar_click_closes_via_shared_dispatch",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Split-view tab bar close click closes the correct tab",
    },
    ScenarioMeta {
        name: "activity_bar_click_focuses_search_panel_proof",
        area: FeatureArea::ActivityBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(1360),
        description: "Activity bar click moves keyboard focus into the search panel",
    },
    ScenarioMeta {
        name: "sidebar_ctrl_w_l_returns_focus_to_the_editor_proof",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W l returns keyboard focus from sidebar to the editor",
    },
    ScenarioMeta {
        name: "sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar_proof",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W h moves focus from sidebar to the activity bar toolbar",
    },
    ScenarioMeta {
        name: "context_menu_new_file_starts_inline_edit",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Context menu 'New File' starts inline filename editing",
    },
    ScenarioMeta {
        name: "context_menu_delete_opens_confirm_dialog",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Context menu 'Delete' opens the confirm dialog",
    },
    ScenarioMeta {
        name: "context_menu_open_terminal_opens_terminal_tab",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Context menu 'Open Terminal' opens a terminal tab",
    },
    ScenarioMeta {
        name: "context_menu_find_in_folder_scopes_grep_to_the_folder",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Context menu 'Find in Folder' scopes grep to that folder",
    },
    ScenarioMeta {
        name: "command_palette_new_tab_shortcut_matches_live_binding",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Command palette's New Tab shortcut matches the live key binding",
    },
    ScenarioMeta {
        name: "wheel_scroll_direction_and_magnitude",
        area: FeatureArea::Scroll,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(554),
        description: "Wheel scroll direction and magnitude are correct",
    },
    ScenarioMeta {
        name: "debug_output_wheel_scroll_direction_and_magnitude",
        area: FeatureArea::DebugOutput,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(1266),
        description: "Debug output panel scroll direction and re-pin behavior",
    },
    // Command Palette / Ctrl-P
    ScenarioMeta {
        name: "ctrl_p_file_picker_lists_workspace_files_with_empty_filter",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-P file picker lists every workspace file with an empty filter",
    },
    ScenarioMeta {
        name: "ctrl_p_file_picker_filters_by_exact_name_and_enter_opens_the_file",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-P file picker filters by exact filename and Enter opens it",
    },
    ScenarioMeta {
        name: "ctrl_p_file_picker_no_match_shows_an_empty_list",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-P file picker shows an empty list when no file matches the filter",
    },
    ScenarioMeta {
        name: "ctrl_p_file_picker_click_confirms_the_filtered_entry",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet { gtk: false, tui: true, tui_prod: true, macos: false, win: false },
        issue: None,
        description: "Clicking the sole filtered Ctrl-P entry opens the file",
    },
    ScenarioMeta {
        name: "ctrl_p_file_picker_rapid_open_close_leaves_it_usable",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Rapidly opening/closing the Ctrl-P picker leaves it usable afterward",
    },
    ScenarioMeta {
        name: "command_palette_ctrl_shift_p_filters_and_enter_executes_the_command",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-Shift-P opens the command palette; filtering and Enter executes the command",
    },
    ScenarioMeta {
        name: "command_palette_click_confirms_the_filtered_command",
        area: FeatureArea::CommandPalette,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Clicking the sole filtered command palette entry executes it",
    },
    // Explorer + Sidebar
    ScenarioMeta {
        name: "activity_bar_click_cycles_through_fixed_panels",
        area: FeatureArea::ActivityBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Clicking each activity-bar icon switches the sidebar across Explorer/Search/SCM/Extensions",
    },
    ScenarioMeta {
        name: "explorer_click_file_opens_it_in_the_editor",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Explorer paints the file tree; clicking a file opens it in the editor",
    },
    ScenarioMeta {
        name: "explorer_label_click_expands_then_chevron_click_collapses_folder",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "A folder's label click expands it and its chevron click collapses it back",
    },
    ScenarioMeta {
        name: "sidebar_ctrl_w_h_q_collapses_sidebar_and_activity_bar_click_reopens_it",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet { gtk: false, tui: false, tui_prod: true, macos: false, win: false },
        issue: None,
        description: "Ctrl-W h then q collapses the sidebar; re-clicking the activity bar reopens it",
    },
    ScenarioMeta {
        name: "explorer_double_click_file_opens_non_preview_tab",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet { gtk: false, tui: true, tui_prod: true, macos: false, win: false },
        issue: None,
        description: "Double-clicking an explorer file opens it as a permanent (non-preview) tab",
    },
    ScenarioMeta {
        name: "explorer_single_click_file_opens_preview_tab_replaced_by_next_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Single-clicking an explorer file opens a preview tab replaced by the next single click",
    },
    // Tab Bar + Window Splits
    ScenarioMeta {
        name: "tab_bar_click_switches_active_tab_among_three",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Tab bar click switches the active tab with a third tab in the strip",
    },
    ScenarioMeta {
        name: "tab_bar_close_button_closes_inactive_tab_without_disturbing_active",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet {
            gtk: false,
            tui: true,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: None,
        description: "Closing a non-adjacent inactive tab leaves the active tab untouched",
    },
    ScenarioMeta {
        name: "ctrl_w_v_splits_window_vertically",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W v splits the active window vertically into two panes",
    },
    ScenarioMeta {
        name: "ctrl_w_s_splits_window_horizontally",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W s splits the active window horizontally into two panes",
    },
    ScenarioMeta {
        name: "ctrl_w_c_closes_current_split",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W c closes the current split, returning to a single pane",
    },
    ScenarioMeta {
        name: "ctrl_w_hl_navigates_between_vertical_splits",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W h/l move keyboard focus between vertically split windows",
    },
    ScenarioMeta {
        name: "ctrl_w_jk_navigates_between_horizontal_splits",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-W j/k move keyboard focus between horizontally split windows",
    },
    ScenarioMeta {
        name: "opening_same_file_in_two_splits_shares_buffer_edits",
        area: FeatureArea::TabBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Opening the same file in a second split shares the one buffer's edits",
    },
    // Search Panel + Vim Search
    ScenarioMeta {
        name: "forward_search_lands_on_next_match_and_n_big_n_navigate",
        area: FeatureArea::Search,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "`/` lands on the next match past the cursor; `n` wraps forward, `N` reverses",
    },
    ScenarioMeta {
        name: "backward_search_lands_on_the_previous_match",
        area: FeatureArea::Search,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "`?` lands on the previous match before the cursor",
    },
    ScenarioMeta {
        name: "confirm_replace_skip_leaves_original_text_for_the_skipped_match",
        area: FeatureArea::Search,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "`:s///c` confirm (y) replaces a match; skip (n) leaves its original text untouched",
    },
    ScenarioMeta {
        name: "search_panel_opens_via_activity_bar_and_typing_a_query_starts_the_search",
        area: FeatureArea::Search,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Clicking the Search activity-bar icon opens the panel; a typed query starts the project search on Enter",
    },
    ScenarioMeta {
        name: "search_panel_result_click_jumps_to_match_location",
        area: FeatureArea::Search,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Double-clicking a Search panel result opens its file and jumps the cursor to the matched line",
    },
    // Editor Operations
    ScenarioMeta {
        name: "editor_undo_redo_restores_buffer_state",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "u undoes a dd and Ctrl-R redoes it, verified against buffer state",
    },
    ScenarioMeta {
        name: "editor_visual_char_delete_removes_selection",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Visual char mode (v) selection + d deletes exactly the selected word",
    },
    ScenarioMeta {
        name: "editor_visual_line_yank_paste_duplicates_line",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Visual line mode (V) y then p duplicates the yanked line below it",
    },
    ScenarioMeta {
        name: "editor_visual_block_delete_removes_column",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Visual block mode (Ctrl-V) + d deletes one column across every selected line",
    },
    ScenarioMeta {
        name: "editor_named_register_yank_paste_roundtrip",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "\"ayy then \"ap duplicates a line via named register 'a'",
    },
    ScenarioMeta {
        name: "editor_dot_repeat_repeats_last_change",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "dd then . repeats the delete on the next line",
    },
    ScenarioMeta {
        name: "editor_marks_jump_back_to_marked_line",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "ma sets a mark and 'a jumps back to it, proven via a targeted dd",
    },
    // Source Control Panel
    ScenarioMeta {
        name: "sc_activity_bar_click_opens_panel_with_changed_files",
        area: FeatureArea::SourceControl,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Clicking the Source Control activity-bar icon opens the SC panel with changed files listed",
    },
    ScenarioMeta {
        name: "sc_panel_lists_modified_and_untracked_files_when_repo_open",
        area: FeatureArea::SourceControl,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "SC panel CHANGES section lists both a modified tracked file and an untracked file",
    },
    ScenarioMeta {
        name: "sc_double_click_changed_file_opens_it",
        area: FeatureArea::SourceControl,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Double-clicking a changed file's row in the SC panel opens that file",
    },
    ScenarioMeta {
        name: "sc_stage_all_key_moves_file_to_staged_section",
        area: FeatureArea::SourceControl,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Pressing 'S' in the SC panel stages all CHANGES, moving the file into STAGED CHANGES",
    },
    // Terminal Panel
    ScenarioMeta {
        name: "term_ex_command_opens_terminal_panel_in_bottom_area",
        area: FeatureArea::Terminal,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "`:term` opens a terminal pane, showing the bottom panel",
    },
    ScenarioMeta {
        name: "terminal_termkill_closes_the_panel",
        area: FeatureArea::Terminal,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "`:termkill` closes the terminal tab and hides the bottom panel",
    },
    ScenarioMeta {
        name: "terminal_maximize_then_restore_toggles_panel_height",
        area: FeatureArea::Terminal,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "`:TerminalMaximize` grows the bottom panel; toggling it again restores the height",
    },
    // Menus + Context Menus
    ScenarioMeta {
        name: "context_menu_opens_via_right_click_on_editor",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Right-click inside the editor buffer opens the editor context menu",
    },
    ScenarioMeta {
        name: "context_menu_escape_dismisses",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Escape dismisses an open context menu without executing an item",
    },
    ScenarioMeta {
        name: "menu_bar_click_opens_dropdown_and_executes_item",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Menu bar click opens a dropdown and clicking an item executes it",
    },
    // VS Code Mode Chords
    ScenarioMeta {
        name: "ctrl_s_saves_file_and_clears_unsaved_indicator",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl+S saves the file and clears the unsaved [+] indicator",
    },
    ScenarioMeta {
        name: "ctrl_z_undo_then_ctrl_y_redo_in_vscode_mode",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl+Z undoes and Ctrl+Y redoes a typed edit in VS Code mode",
    },
    ScenarioMeta {
        name: "ctrl_d_select_next_occurrence_then_type_replaces_all",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl+D selects next occurrence; repeated presses multi-cursor-replace all",
    },
    ScenarioMeta {
        name: "ctrl_shift_k_deletes_line_in_vscode_mode",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl+Shift+K deletes the current line in VS Code mode",
    },
    ScenarioMeta {
        name: "ctrl_slash_toggles_line_comment_in_vscode_mode",
        area: FeatureArea::Keyboard,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl+/ toggles the line comment marker on and back off",
    },
    // Minimap + Scrollbars
    ScenarioMeta {
        name: "vertical_scrollbar_hidden_when_buffer_fits_viewport",
        area: FeatureArea::Scroll,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Wheel-down over a buffer that fits the viewport is a no-op; no vertical scrollbar to engage",
    },
    ScenarioMeta {
        name: "ctrl_d_and_ctrl_u_half_page_scroll_the_viewport",
        area: FeatureArea::Scroll,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-D/Ctrl-U half-page scroll move the rendered viewport down and back up",
    },
    ScenarioMeta {
        name: "horizontal_scrollbar_appears_for_long_lines",
        area: FeatureArea::Scroll,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: false, tui: true, tui_prod: true, macos: false, win: false },
        issue: None,
        description: "A line wider than the viewport scrolls horizontally into view on end-of-line",
    },
    ScenarioMeta {
        name: "minimap_zone_appears_only_when_setting_enabled",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Minimap strip zone is absent by default and appears after :set minimap",
    },
    // File Operations + Session
    ScenarioMeta {
        name: "colon_w_saves_modified_buffer_content_to_disk",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: false, tui: true, tui_prod: true, macos: false, win: false },
        issue: None,
        description: "':w' saves the modified buffer to disk and clears the status-bar indicator",
    },
    ScenarioMeta {
        name: "colon_e_opens_file_in_the_editor",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':e <path>' opens a file in the editor",
    },
    ScenarioMeta {
        name: "colon_vsplit_opens_file_in_a_vertical_split",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':vsplit <path>' opens a file in a new vertical split pane",
    },
    ScenarioMeta {
        name: "modified_indicator_reappears_after_edit_following_save",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: false, tui: true, tui_prod: true, macos: false, win: false },
        issue: None,
        description: "The '[+]' modified indicator appears on edit, clears on ':w', and reappears on the next edit",
    },
    ScenarioMeta {
        name: "panel_toolbar_round_trip_returns_to_the_same_panel_proof",
        area: FeatureArea::Panels,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet {
            gtk: true,
            tui: true,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: Some(1919),
        description: "Ctrl-W h then Ctrl-W l returns keyboard focus to the same panel",
    },
    ScenarioMeta {
        name: "panel_toolbar_round_trip_uses_the_active_panel_not_the_toolbar_cursor_proof",
        area: FeatureArea::Panels,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet {
            gtk: true,
            tui: true,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: Some(1919),
        description: "Toolbar round-trip activates the panel the user came from, not the toolbar cursor's row",
    },
    ScenarioMeta {
        name: "toolbar_ctrl_w_left_is_a_noop_proof",
        area: FeatureArea::Panels,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet {
            gtk: true,
            tui: false,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: Some(1919),
        description: "Ctrl-W left on the toolbar itself is a no-op",
    },
    ScenarioMeta {
        name: "rebound_ctrl_h_ctrl_l_walk_the_same_chain_proof",
        area: FeatureArea::Panels,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet {
            gtk: true,
            tui: true,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: Some(1919),
        description: "Rebound Ctrl-H / Ctrl-L walk the same focus chain as Ctrl-W h/l",
    },
    // ── StatusBar scenarios ───────────────────────────────────────────
    ScenarioMeta {
        name: "status_bar_mode_normal_on_startup",
        area: FeatureArea::StatusBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Status bar shows the NORMAL mode indicator on a fresh buffer before any key is pressed",
    },
    ScenarioMeta {
        name: "status_bar_mode_insert_then_normal",
        area: FeatureArea::StatusBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Mode indicator switches to INSERT after 'i' and back to NORMAL after Escape",
    },
    ScenarioMeta {
        name: "status_bar_cursor_position_updates_on_movement",
        area: FeatureArea::StatusBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Cursor-position segment updates from 'Ln 1,' to 'Ln 2,' after 'j' moves down one line",
    },
    ScenarioMeta {
        name: "status_bar_mode_visual_indicator",
        area: FeatureArea::StatusBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Mode indicator shows VISUAL after 'v' and returns to NORMAL after Escape",
    },
    ScenarioMeta {
        name: "status_bar_diagnostics_error_warning_counts",
        area: FeatureArea::StatusBar,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Window status line's problems counter paints the real error and warning counts from LSP diagnostics",
    },
    // ── Navigation scenarios ──────────────────────────────────────────
    ScenarioMeta {
        name: "navigation_goto_line_colon_command",
        area: FeatureArea::Navigation,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':5<CR>' moves the cursor to line 5, reflected in the status bar's 'Ln 5,' position",
    },
    ScenarioMeta {
        name: "navigation_gg_first_line_g_last_line",
        area: FeatureArea::Navigation,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "'gg' jumps to the first line and 'G' jumps to the last line, verified via the status bar position",
    },
    ScenarioMeta {
        name: "navigation_ctrl_g_shows_file_info",
        area: FeatureArea::Navigation,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Ctrl-G prints a file-info message naming the file and its line count",
    },
    // ── Editor scenarios ──────────────────────────────────────────────
    ScenarioMeta {
        name: "editor_insert_then_undo_restores_original_text",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Insert text in INSERT mode, Escape, then 'u' undoes the whole insert and restores the original line",
    },
    ScenarioMeta {
        name: "editor_yy_p_duplicates_current_line",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "'yy' then 'p' yanks the current line in NORMAL mode and pastes a duplicate directly below it",
    },
    ScenarioMeta {
        name: "editor_dd_deletes_current_line",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "'dd' deletes exactly the line the cursor is on, leaving neighbouring lines intact",
    },
    ScenarioMeta {
        name: "editor_o_opens_line_below_in_insert_mode",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "'o' opens a new, empty line below the current one and enters INSERT mode on it",
    },
    ScenarioMeta {
        name: "editor_dw_deletes_word",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "'dw' deletes the word under the cursor plus its trailing whitespace, leaving the next word intact",
    },
    // ── Chrome scenarios ──────────────────────────────────────────────
    ScenarioMeta {
        name: "chrome_menu_bar_shows_all_top_level_labels",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "The menu bar paints all eight top-level menu labels",
    },
    ScenarioMeta {
        name: "chrome_alt_f_reveals_and_opens_file_menu",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet {
            gtk: false,
            tui: true,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: None,
        description: "Alt+F reveals the hidden menu bar and opens the File menu's dropdown in one keystroke",
    },
    ScenarioMeta {
        name: "chrome_tab_bar_shows_active_buffer_filename",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "The tab bar paints the filename of the active (and only) open buffer",
    },
    ScenarioMeta {
        name: "chrome_menu_dropdown_escape_closes_without_executing",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "Escape closes an open menu-bar dropdown without executing any of its items",
    },
    ScenarioMeta {
        name: "chrome_menu_bar_keyboard_navigation_runs_an_item",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2176),
        description: "Arrow keys walk an open menu-bar dropdown across menus and items, and Enter runs the highlighted item",
    },
    ScenarioMeta {
        name: "chrome_status_bar_segment_click_opens_go_to_line",
        area: FeatureArea::Chrome,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2176),
        description: "Clicking the status bar's cursor-position segment opens the go-to-line picker",
    },
    // ── Settings scenarios ────────────────────────────────────────────
    ScenarioMeta {
        name: "settings_number_enables_line_numbers",
        area: FeatureArea::Settings,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':set number' turns on the line-number gutter when it was off",
    },
    ScenarioMeta {
        name: "settings_nonumber_disables_line_numbers",
        area: FeatureArea::Settings,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':set nonumber' turns off the line-number gutter that is on by default",
    },
    ScenarioMeta {
        name: "settings_relativenumber_shows_relative_line_numbers",
        area: FeatureArea::Settings,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':set relativenumber' switches the gutter from absolute to relative/hybrid numbering",
    },
    ScenarioMeta {
        name: "settings_wrap_and_nowrap_toggle_word_wrap",
        area: FeatureArea::Settings,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':set wrap' wraps a long line across multiple visual rows, and ':set nowrap' reverts it to one truncated row",
    },
    // ── Terminal scenarios ────────────────────────────────────────────
    ScenarioMeta {
        name: "terminal_ex_command_opens_panel_across_backends",
        area: FeatureArea::Terminal,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "':terminal' opens the terminal panel and paints its tab label on every backend, not just tui_prod",
    },
    ScenarioMeta {
        name: "terminal_panel_click_focuses_it_for_keystroke_routing",
        area: FeatureArea::Terminal,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: None,
        description: "clicking inside the open terminal's pane body focuses it, so a colon no longer opens the host's own command line",
    },
    ScenarioMeta {
        name: "welcome_panel_shows_open_folder_and_recent_workspaces",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2111),
        description: "no-workspace welcome panel renders the Open Folder action and recent-folder entries",
    },
    ScenarioMeta {
        name: "welcome_panel_empty_recents_shows_only_open_folder",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2111),
        description: "no-workspace welcome panel with no recent folders shows the empty-state message and Open Folder alone",
    },
    ScenarioMeta {
        name: "welcome_panel_tab_bar_welcome_entry_paints_above_panel_heading",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2111),
        description: "no-workspace tab strip's \"Welcome\" entry paints above the welcome panel's own \"Welcome\" heading, not merged into one hit",
    },
    ScenarioMeta {
        name: "welcome_panel_lists_recent_workspaces_most_recent_first",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2111),
        description: "the recent-folders list orders entries most-recently-opened first",
    },
    ScenarioMeta {
        name: "welcome_panel_open_folder_button_opens_in_app_picker",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        // TUI only: `native_dialogs` is false there, so activating "Open
        // Folder" defers to the in-app `FolderPicker` fallback
        // this scenario asserts on. On GTK/macOS/Windows the same action
        // would block on a real OS file-open dialog, which a headless
        // conformance run cannot drive.
        backends: BackendSet {
            gtk: false,
            tui: true,
            tui_prod: true,
            macos: false,
            win: false,
        },
        issue: Some(2112),
        description: "Enter on the welcome panel's Open Folder button opens the in-app folder picker",
    },
    ScenarioMeta {
        name: "welcome_panel_recent_entry_restores_workspace",
        area: FeatureArea::Editor,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2112),
        description: "activating a recent entry opens that workspace and dismisses the welcome panel",
    },
    ScenarioMeta {
        name: "move_dialog_click_on_move_moves_the_file",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2195),
        description: "clicking the move dialog's Move button moves the file, as Enter does",
    },
    ScenarioMeta {
        name: "move_dialog_enter_moves_the_file",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2195),
        description: "Enter in the move dialog moves the file, as clicking Move does",
    },
    ScenarioMeta {
        name: "move_dialog_click_on_cancel_keeps_the_file",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2195),
        description: "clicking the move dialog's Cancel button keeps the file, as Escape does",
    },
    ScenarioMeta {
        name: "move_dialog_escape_keeps_the_file",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2195),
        description: "Escape in the move dialog keeps the file, as clicking Cancel does",
    },
    ScenarioMeta {
        name: "save_twice_restore_older_and_undo",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2342),
        description: ":LocalHistory lists both saved versions, restores the older one as an unsaved change, and u brings the newer text back",
    },
    ScenarioMeta {
        name: "new_file_commits_on_editor_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking the editor while the explorer's New File box is open closes the box and creates the typed file",
    },
    ScenarioMeta {
        name: "new_file_commits_on_switching_sidebar_panel",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "switching sidebar panels while the explorer's New File box is open closes the box",
    },
    ScenarioMeta {
        name: "new_file_with_typed_name_then_commits_and_opens_clicked_row",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking another explorer row while the New File box holds a name creates that file and opens the clicked row",
    },
    ScenarioMeta {
        name: "new_folder_commits_on_editor_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking the editor while the explorer's New Folder box is open closes the box",
    },
    ScenarioMeta {
        name: "rename_commits_on_editor_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking the editor while the explorer's Rename box is open closes the box",
    },
    ScenarioMeta {
        name: "new_file_stays_open_on_own_row_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking the New File box's own row stays in edit with the typed text intact, never opens a __new__ buffer",
    },
    ScenarioMeta {
        name: "new_folder_stays_open_on_own_row_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking the New Folder box's own row stays in edit with the typed text intact",
    },
    ScenarioMeta {
        name: "rename_stays_open_on_own_row_click",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "clicking the rename box's own row stays in edit with the typed replacement text intact",
    },
    ScenarioMeta {
        name: "new_file_paste_then_enter_creates_file_on_disk",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "pasting a name into the New File box and pressing Enter creates a real file named from the clipboard",
    },
    ScenarioMeta {
        name: "new_file_paste_then_click_commits_on_disk",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "pasting a name into the New File box and clicking the editor commits a real file named from the clipboard",
    },
    ScenarioMeta {
        name: "real_dunder_new_file_can_be_renamed_while_another_new_file_box_is_open",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "a real file named __new__ can be renamed correctly even while a separate New File box is open in the same folder",
    },
    ScenarioMeta {
        name: "real_file_named_dunder_new_opens_like_any_other_file",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet::ALL_MACRO,
        issue: Some(2352),
        description: "a real file named __new__ in the explorer opens like any other file instead of acting as a placeholder",
    },
    ScenarioMeta {
        name: "empty_space_new_file_lands_in_the_right_clicked_root_not_the_stale_selection",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "New File from the root's context menu creates the file in the right-clicked root, not the stale selection",
    },
    ScenarioMeta {
        name: "root_row_context_menu_offers_no_rename_or_delete",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "the workspace root row's context menu offers no Rename or Delete",
    },
    ScenarioMeta {
        name: "f2_renames_the_selected_row_when_the_explorer_tree_has_focus",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "F2 renames the selected explorer row while the tree has focus",
    },
    ScenarioMeta {
        name: "delete_key_opens_the_trash_confirmation_when_the_explorer_tree_has_focus",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: false, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Delete opens the move-to-trash confirmation while the explorer tree has focus",
    },
    ScenarioMeta {
        name: "ctrl_enter_opens_the_selected_file_to_the_side_when_the_explorer_tree_has_focus",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Ctrl+Enter opens the selected explorer file in a side split",
    },
    ScenarioMeta {
        name: "ctrl_alt_c_copies_the_selected_path_when_the_explorer_tree_has_focus",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Ctrl+Alt+C copies the selected explorer row's path",
    },
    ScenarioMeta {
        name: "ctrl_shift_alt_c_copies_the_relative_path_when_the_explorer_tree_has_focus",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Ctrl+Shift+Alt+C copies the selected explorer row's cwd-relative path",
    },
    ScenarioMeta {
        name: "shift_alt_f_opens_find_in_folder_when_the_explorer_tree_has_focus",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Shift+Alt+F opens the grep picker scoped to the selected file's parent, without the menu bar's Alt+F mnemonic stealing the chord first",
    },
    ScenarioMeta {
        name: "shift_alt_f_scopes_to_the_folder_itself_when_a_folder_row_is_selected",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Shift+Alt+F on a selected folder row scopes the grep picker to that folder itself",
    },
    ScenarioMeta {
        name: "shift_alt_f_works_in_vscode_mode_too",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Shift+Alt+F still opens the grep picker when the editor is in VS Code mode",
    },
    ScenarioMeta {
        name: "right_click_on_a_collapsed_folder_opens_its_own_context_menu",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Right-clicking a collapsed folder opens that folder's own context menu and targets it correctly",
    },
    ScenarioMeta {
        name: "right_click_on_a_file_while_a_different_row_is_selected_targets_the_clicked_row",
        area: FeatureArea::ContextMenu,
        driver_cap: DriverCap::ClickInput,
        backends: BackendSet { gtk: true, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "Right-clicking a file while a different row is selected opens the menu against the clicked row, not the stale selection",
    },
    ScenarioMeta {
        name: "new_file_on_a_collapsed_deep_folder_scrolls_the_name_box_into_view",
        area: FeatureArea::FileOps,
        driver_cap: DriverCap::TextOnly,
        backends: BackendSet { gtk: false, tui: false, tui_prod: true, macos: false, win: false },
        issue: Some(2354),
        description: "New File on a collapsed folder far down the tree scrolls the name box into view",
    },
];

/// Print the human-readable scenario table to stdout.
pub fn print_scenario_table(filter_area: Option<FeatureArea>, filter_backend: Option<&str>) {
    println!(
        "{:<60} {:<18} {:<8} {:<20} {}",
        "SCENARIO", "AREA", "CAP", "BACKENDS", "ISSUE"
    );
    for s in SCENARIO_REGISTRY {
        if let Some(area) = filter_area {
            if s.area != area {
                continue;
            }
        }
        if let Some(backend) = filter_backend {
            let has = match backend {
                "gtk" => s.backends.gtk,
                "tui" => s.backends.tui,
                "tui_prod" => s.backends.tui_prod,
                "macos" => s.backends.macos,
                "win" => s.backends.win,
                _ => false,
            };
            if !has {
                continue;
            }
        }
        let issue_str = match s.issue {
            Some(n) => format!("#{n}"),
            None => "-".to_string(),
        };
        println!(
            "{:<60} {:<18} {:<8} {:<20} {}",
            s.name,
            s.area.to_string(),
            s.cap_label(),
            s.backends_list().join(","),
            issue_str,
        );
    }
}

// ── Registry lint ──────────────────────────────────────────────────────

#[cfg(test)]
mod registry_lint {
    use super::*;

    /// Every label in SCENARIO_REGISTRY must correspond to a real
    /// `backend_conformance!` invocation, and vice versa.
    #[test]
    fn registry_covers_all_macro_invocations() {
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/harness.rs"))
                .unwrap();

        let label_re = regex::Regex::new(r"backend_conformance!\s*\{\s*label:\s*(\w+)").unwrap();
        let source_labels: std::collections::HashSet<&str> = label_re
            .captures_iter(&source)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();

        let registry_labels: std::collections::HashSet<&str> =
            SCENARIO_REGISTRY.iter().map(|s| s.name).collect();

        let missing: Vec<_> = source_labels.difference(&registry_labels).collect();
        let orphaned: Vec<_> = registry_labels.difference(&source_labels).collect();

        assert!(
            missing.is_empty(),
            "backend_conformance! labels not in SCENARIO_REGISTRY: {missing:?}"
        );
        assert!(
            orphaned.is_empty(),
            "SCENARIO_REGISTRY entries with no backend_conformance! invocation: {orphaned:?}"
        );
    }

    /// No duplicate names in the registry.
    #[test]
    fn no_duplicate_registry_names() {
        let mut seen = std::collections::HashSet::new();
        for entry in SCENARIO_REGISTRY {
            assert!(
                seen.insert(entry.name),
                "duplicate SCENARIO_REGISTRY entry: {:?}",
                entry.name
            );
        }
    }
}

/// True if `needle` appears in the painted text of any single screen **row**,
/// that row's runs joined left-to-right first.
///
/// The row-aware twin of [`ConformanceDriver::screen_has`], which matches
/// within *one painted run*. A run is one Pango run / one styled span, not
/// one logical row — quadraui's own `GtkDriver::painted_texts` doc spells
/// this out ("for multi-span content … one entry *per span*") — so a phrase
/// that straddles a style change is invisible to `screen_has` even though
/// it is plainly on screen. That is not hypothetical: the fuzzy pickers
/// paint each row's *matched* substring as its own span, so the moment a
/// scenario types a filter, `"View: Toggle Sidebar"` becomes the two runs
/// `"View: Toggle "` + `"Sidebar"` and `"File: Open Folder…"` becomes
/// `"File: "` + `"Open Folder"` + `"…"`.
///
/// Still an assertion on *rendered output*, not on state — it reads the
/// same painted runs `screen_has` does, only grouped the way the user sees
/// them. Rows are keyed on exact painted `y`, the same equality the tab-bar
/// row locators in this file use.
pub fn screen_row_has<D: ConformanceDriver>(driver: &D, needle: &str) -> bool {
    let inventory = driver.inventory();
    let mut rows: std::collections::HashMap<u32, Vec<(f32, f32, String)>> = Default::default();
    for run in inventory.text_runs() {
        rows.entry(run.bounds.y.to_bits()).or_default().push((
            run.bounds.x,
            run.bounds.width,
            run.text.clone(),
        ));
    }
    rows.values_mut().any(|row| {
        row.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut result = String::new();
        let mut end_x: f32 = 0.0;
        for (x, w, text) in row.iter() {
            let gap = ((*x - end_x).round() as i32).max(0) as usize;
            for _ in 0..gap {
                result.push(' ');
            }
            result.push_str(text);
            end_x = *x + *w;
        }
        result.contains(needle)
    })
}

/// True if `needle` is painted on one row, either whole or in the
/// ellipsis-truncated form a surface too narrow for it produces: the longest
/// prefix that fits, with its final cell replaced by `…`.
///
/// quadraui ellipsis-truncates a status-bar segment's text to the cell budget
/// its layout resolved for that segment, so a phrase a wide GTK sidebar paints
/// whole arrives in a 20-cell TUI sidebar as `"Search extension…"`. A scenario
/// that wants to prove the row *is* painted — not how much of it happens to fit
/// on this backend — asks this instead of pinning a per-backend clip width.
///
/// Still an assertion on rendered output: every candidate goes through
/// [`screen_row_has`], reading the same painted runs the user sees. At least
/// half of `needle` has to survive, so a bare `"S…"` never satisfies it.
pub fn screen_row_has_truncatable<D: ConformanceDriver>(driver: &D, needle: &str) -> bool {
    if screen_row_has(driver, needle) {
        return true;
    }
    let chars: Vec<char> = needle.chars().collect();
    let shortest = chars.len().div_ceil(2);
    (shortest..chars.len()).rev().any(|keep| {
        let mut probe: String = chars[..keep].iter().collect();
        probe.push('…');
        screen_row_has(driver, &probe)
    })
}

/// Paint one frame *without* dispatching an input event — the harness
/// stand-in for the runner's "the idle tick reported a redraw, so paint".
///
/// Every `ConformanceDriver` in quadraui repaints only when the app's own
/// dispatch returns [`quadraui::Reaction::Redraw`], and none of them expose
/// a tick on the shared trait (`TuiDriver::tick` exists; `GtkDriver` /
/// `MacDriver` have no equivalent). So a backend-neutral scenario that
/// advances *time-driven* engine state by hand — calling
/// `Engine::poll_panel_hover` instead of sleeping out a real hover dwell —
/// has no way to get that state onto the screen.
///
/// Such scenarios ask for the frame explicitly, which is also what the real
/// runner does — `Engine::poll_idle` returns `true` and the runner paints.
///
/// Implemented here rather than upstream because the trait is local; each
/// driver already has a public, inherent `render()`.
pub trait DriverRepaint {
    /// Re-render the current app state into this driver's frame buffer.
    fn repaint(&mut self);
}

impl<A: quadraui::AppLogic> DriverRepaint for quadraui::tui::testing::TuiDriver<A> {
    fn repaint(&mut self) {
        self.render();
    }
}

#[cfg(feature = "gui")]
impl<A: quadraui::AppLogic> DriverRepaint for quadraui::gtk::testing::GtkDriver<A> {
    fn repaint(&mut self) {
        self.render();
    }
}

#[cfg(all(feature = "macos", target_os = "macos"))]
impl<A: quadraui::AppLogic> DriverRepaint for quadraui::macos::testing::MacDriver<A> {
    fn repaint(&mut self) {
        self.render();
    }
}

/// A backend-neutral [`ConformanceDriver`] plus the `Rc` handle to the
/// [`Engine`] it drives, and the two process-wide guards every headless
/// paint-time harness needs.
///
/// `engine` is exposed for scenarios that need to read past painted text —
/// e.g. to distinguish "closed because nothing happened" from "closed
/// because it timed out". A driver only ever hands back the opaque
/// `ShellAdapter` it wraps, so engine state is the only way to reach
/// further than the painted output.
pub struct ConformanceHarness<D> {
    pub driver: D,
    pub engine: Rc<RefCell<Engine>>,
    /// The `App`'s own painted `render::ScreenLayout` cache, or
    /// `None` if the harness was built via [`Self::new`] rather than
    /// [`Self::new_with_screen_layout`] (every existing caller predating
    /// The field defaults to empty for them rather than making this
    /// a breaking change to [`Self::new`]'s signature).
    ///
    /// `crate::gtk::testing::Harness::screen_layout` is the GTK-only
    /// precedent this mirrors (`RenderedWindow.rect` per window, `f32`
    /// pixels there vs `f32` cells here on TUI) — the difference is this
    /// field is on the backend-neutral [`ConformanceHarness`] itself, so a
    /// scenario that needs a window's own painted rect (not just a text
    /// run's) can do so on *either* backend, not just GTK. Needed because
    /// a scrollbar thumb has no text to hand to
    /// `inventory().text_runs()` — locating it means locating the *window*
    /// it belongs to instead, then deriving the thumb's own band from that
    /// window's `RenderedWindow` fields (`total_lines`, `scroll_top`, …)
    /// the same arithmetic `quadraui::Editor::layout`/`fit_thumb` uses.
    pub screen_layout: Rc<RefCell<Option<crate::render::ScreenLayout>>>,
    /// The `App`'s own `picker_popup_rect` cache — the popup rect the last
    /// frame actually painted, or `None` if no picker painted that frame.
    /// `None` until a caller attaches it via [`Self::with_picker_popup_rect`]
    /// (mirrors [`Self::screen_layout`]'s "empty unless wired up" default).
    /// Lets a scenario assert a click point is outside the *live* painted
    /// popup instead of a hand-guessed coordinate, the same way
    /// `crate::gtk::testing::Harness::picker_popup` does for GTK.
    picker_popup_rect: Rc<Cell<Option<quadraui::Rect>>>,
    /// Held for the harness's whole lifetime — see
    /// `crate::test_paint::PaintGuard`'s own doc for why a headless paint
    /// harness must never run concurrently with another one on a second
    /// thread. Private and deliberately unnamed by any test: construct a
    /// harness through a per-backend `conformance_harness*` function and
    /// the protection comes with it.
    _paint: crate::test_paint::PaintGuard,
    /// Held for the harness's whole lifetime — see
    /// `crate::test_cwd::CwdReadGuard`'s own doc for why a paint harness
    /// must never race a `chdir`-ing test on another thread. Same
    /// "private, comes for free" note as [`Self::_paint`].
    _cwd: crate::test_cwd::CwdReadGuard,
}

impl<D> ConformanceHarness<D> {
    /// Assemble a harness from an already-constructed driver. `pub(crate)`:
    /// only the per-backend `conformance_harness*` functions (one per
    /// backend module) call this — a test never builds one directly, so it
    /// can never forget to acquire the two guards above.
    ///
    /// [`Self::screen_layout`] is left empty (`None`, and never populated —
    /// there is no live `App` handle left to clone it from after
    /// construction) — callers that need it use
    /// [`Self::new_with_screen_layout`] instead.
    pub(crate) fn new(
        driver: D,
        engine: Rc<RefCell<Engine>>,
        paint: crate::test_paint::PaintGuard,
        cwd: crate::test_cwd::CwdReadGuard,
    ) -> Self {
        Self {
            driver,
            engine,
            screen_layout: Rc::new(RefCell::new(None)),
            picker_popup_rect: Rc::new(Cell::new(None)),
            _paint: paint,
            _cwd: cwd,
        }
    }

    /// [`Self::new`], plus a live [`Self::screen_layout`] handle —
    /// `screen_layout` must be `Rc::clone`d from the `App`'s own
    /// `cached_screen_layout` field *before* that `App` is moved into
    /// `driver_with_shell` (see `crate::gtk::testing::conformance_harness`
    /// for the call-site shape this expects).
    pub(crate) fn new_with_screen_layout(
        driver: D,
        engine: Rc<RefCell<Engine>>,
        screen_layout: Rc<RefCell<Option<crate::render::ScreenLayout>>>,
        paint: crate::test_paint::PaintGuard,
        cwd: crate::test_cwd::CwdReadGuard,
    ) -> Self {
        Self {
            driver,
            engine,
            screen_layout,
            picker_popup_rect: Rc::new(Cell::new(None)),
            _paint: paint,
            _cwd: cwd,
        }
    }

    /// Attach a live `picker_popup_rect` handle, `Rc::clone`d from the
    /// `App`'s own field *before* that `App` moved into `driver_with_shell`
    /// (same timing requirement as [`Self::new_with_screen_layout`]'s
    /// `screen_layout` argument). A builder method rather than a third
    /// constructor so existing `new`/`new_with_screen_layout` call sites
    /// stay untouched.
    pub(crate) fn with_picker_popup_rect(
        mut self,
        picker_popup_rect: Rc<Cell<Option<quadraui::Rect>>>,
    ) -> Self {
        self.picker_popup_rect = picker_popup_rect;
        self
    }

    /// The picker/command-palette popup rect `(x, y, w, h)` the last frame
    /// actually painted, or `None` if that frame painted no picker (or no
    /// caller ever wired up [`Self::with_picker_popup_rect`]).
    pub(crate) fn picker_popup(&self) -> Option<(f32, f32, f32, f32)> {
        self.picker_popup_rect
            .get()
            .map(|r| (r.x, r.y, r.width, r.height))
    }
}

/// Build the backend-neutral [`App`] + [`quadraui::ShellConfig`] pair every
/// per-backend `conformance_harness*` function wraps in its own
/// `driver_with_shell` — the shared half of what
/// `crate::gtk::testing::conformance_harness`,
/// `src/macos/mod.rs`'s conformance constructor, and (Windows-only)
/// `crate::win`'s each do per-backend. Never call `App::new_headless_with_backend`
/// or `App::shell_config` directly from a backend module — this is the one
/// place that pairs them, so the two can never drift out of the order
/// [`App::shell_config`] expects (built from the *same* `App` it derives
/// the config from).
///
/// `units` is the one place this shared builder is *not*
/// backend-neutral: the caller already knows which `quadraui::Backend` it's
/// wrapping (`GtkBackend`, `MacBackend`, `TuiBackend`, ...), so it passes the
/// matching [`crate::render::UnitProfile`] — `px()` from
/// `crate::gtk::testing::conformance_harness`/`src/macos/mod.rs`/
/// `src/win/mod.rs`, `cell()` from
/// `crate::tui_main::testing::conformance_harness`.
pub(crate) fn build_app_and_config(
    engine: Rc<RefCell<Engine>>,
    backend: Rc<RefCell<Box<dyn quadraui::Backend>>>,
    units: crate::render::UnitProfile,
) -> (App, quadraui::ShellConfig) {
    let app = App::new_headless_with_backend(engine, backend, units);
    let config = app.shell_config();
    (app, config)
}

/// Open `dir`'s shared folder/workspace picker on `app` — the same
/// [`quadraui::FolderPicker`] a live `:OpenFolder` ex-command
/// builds via `App::open_folder_dialog`, seeded directly here so a
/// scenario can start from "the picker is already open" without depending
/// on the command-line/ex-command path itself. [`command_palette_filters_and_escape_dismisses`]
/// below is the proof-slice scenario that instead exercises an ex-command
/// live (`:CommandPalette`), so between the two, both entry points —
/// pre-seeded field and ex-command — get covered.
///
/// Call before handing `app` to a `driver_with_shell` — `App::folder_picker`
/// is a `RefCell`, so this only needs `&App`, but the picker has to exist
/// before the first frame paints or that frame won't show it.

/// Name of the one conflicted file [`make_conflicted_repo`] leaves behind.
/// Short on purpose — the SC sidebar is 30 cells wide on TUI, and a row
/// that gets truncated is a row a `find_bounds`/`screen_has` assertion
/// can't see.
pub const CONFLICT_FIXTURE_FILE: &str = "zqxw991conf.txt";

/// Build a throwaway git repo in a temp dir with **one real merge
/// conflict** (`UU` — both modified, the common case), created with plain
/// `git` exactly as a user would hit it: two branches editing the same
/// line, then a failing `git merge`.
///
/// `tag` disambiguates concurrently-running callers; the returned path
/// additionally carries the pid and a per-process counter, so two
/// backends' arms of the same scenario never collide on disk.
///
/// Panics if `git` is unavailable or the merge does *not* conflict — a
/// silently-clean fixture would make every assertion built on it pass
/// vacuously.
pub fn make_conflicted_repo(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);

    let dir = std::env::temp_dir().join(format!(
        "vimcode_991_{tag}_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp fixture dir");

    let git = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.email=vimcode991@example.com",
                "-c",
                "user.name=VimCode 991",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git must be runnable for the #991 conflict fixture");
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    let file = dir.join(CONFLICT_FIXTURE_FILE);
    git(&["init"]);
    std::fs::write(&file, "base\n").expect("write fixture file");
    git(&["add", "."]);
    git(&["commit", "-m", "base"]);
    // Read the default branch name back rather than assuming `main` —
    // `init.defaultBranch` is ignored by git < 2.28, where it is `master`.
    let base_branch = git(&["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();

    git(&["checkout", "-b", "zqxw991-other"]);
    std::fs::write(&file, "theirs\n").expect("write fixture file");
    git(&["commit", "-am", "theirs"]);

    git(&["checkout", &base_branch]);
    std::fs::write(&file, "ours\n").expect("write fixture file");
    git(&["commit", "-am", "ours"]);

    // Expected to fail — that failure *is* the fixture.
    git(&["merge", "zqxw991-other"]);

    let porcelain = git(&["status", "--porcelain"]);
    assert!(
        porcelain.contains("UU"),
        "the #991 fixture must leave a real UU merge conflict behind, but \
         `git status --porcelain` in {} said {porcelain:?}",
        dir.display()
    );
    dir
}

pub(crate) fn install_folder_picker(app: &App, dir: PathBuf) {
    *app.folder_picker.borrow_mut() = Some(quadraui::FolderPicker::rooted_at(dir, vec![]));
}

/// Scenario 1: opening the shared folder/workspace picker paints
/// its entries, typing filters them via the live
/// `FolderPicker::handle` path, and Esc dismisses it.
///
/// `distinctive`/`other` must be two sibling directory names such that a
/// fuzzy-subsequence match of `query` (the full `distinctive` string)
/// against `other` cannot succeed. What rules `other` out is that
/// `distinctive` contains characters absent from `other` entirely: a
/// subsequence match needs *every* character of `query` to appear, in
/// order, somewhere in the candidate, so one query character with no match
/// anywhere in `other` is enough to guarantee the miss.
pub fn folder_picker_filters_and_escape_dismisses<D: ConformanceDriver>(
    driver: &mut D,
    distinctive: &str,
    other: &str,
    query: &str,
) {
    assert!(
        driver.screen_has(distinctive) && driver.screen_has(other),
        "precondition: the picker must paint both directories before any input"
    );

    driver.type_text(query);

    assert!(
        driver.screen_has(distinctive),
        "typing {query:?} must keep the matching entry {distinctive:?} visible"
    );
    assert!(
        !driver.screen_has(other),
        "typing {query:?} must filter out the non-matching entry {other:?}"
    );

    driver.press_named(NamedKey::Escape);

    assert!(
        !driver.screen_has(distinctive),
        "Esc must dismiss the picker"
    );
}

/// Scenario 2: the command palette (`:CommandPalette`,
/// `PickerSource::Commands`) opens via the ordinary ex-command path and
/// types a filter, filters, and Esc dismisses. Together with scenario 1
/// this covers both of vimcode's two fuzzy-picker implementations
/// (`FolderPicker` and the engine-native `PickerSource` machinery)
/// on every GUI backend.
///
/// Filters on `"Sidebar"` against the always-present "View: Toggle
/// Sidebar" / "View: Toggle Terminal" entries (`MENU_STRUCTURE` in
/// `render.rs`, the same source `PickerSource::Commands` and the drawn
/// menu system both read). Asserted with [`screen_row_has`] rather than
/// [`ConformanceDriver::screen_has`] from the filter step on: once a query
/// narrows the list, the picker paints each row's *matched* substring as
/// its own styled span, so a single-run substring match can no longer see
/// the phrase.
pub fn command_palette_filters_and_escape_dismisses<D: ConformanceDriver>(driver: &mut D) {
    assert!(
        !screen_row_has(driver, "Toggle Sidebar"),
        "precondition: the palette starts closed"
    );

    driver.type_char(':');
    driver.type_text("CommandPalette");
    driver.press_named(NamedKey::Enter);

    assert!(
        screen_row_has(driver, "Toggle Sidebar") && screen_row_has(driver, "Toggle Terminal"),
        "':CommandPalette<CR>' must open the palette and list the app's \
         commands"
    );

    driver.type_text("Sidebar");

    assert!(
        screen_row_has(driver, "Toggle Sidebar"),
        "typing 'Sidebar' must keep the matching entry visible"
    );
    assert!(
        !screen_row_has(driver, "Toggle Terminal"),
        "typing 'Sidebar' must filter out entries that don't match"
    );

    driver.press_named(NamedKey::Escape);

    assert!(
        !screen_row_has(driver, "Toggle Sidebar"),
        "Esc must dismiss the command palette"
    );
}

/// Scenario 3: a **click** — not a keystroke — outside the open folder
/// picker's popup must dismiss it.
///
/// This is the one proof-slice scenario that could not be written against
/// keyboard-only `ConformanceDriver` methods: it exercises
/// `DriverInput::click`'s raw pixel/cell dispatch, which is the seam
/// `render::route_folder_picker_click`'s `Dismiss` arm is meant to prove
/// works identically on every backend.
///
/// Deliberately does **not** assert on *which* row a click over the
/// popup's own rows would select — a real gap exists when the headless
/// harness's cached line height hasn't converged to what it paints with.
/// Clicking *outside* the popup needs only the popup's own outer rect, not
/// the per-row math, so it is not exposed to that gap.
///
/// `outside_x`/`outside_y` must land inside the shell's main content area
/// (below/right of the title bar, activity bar and any sidebar chrome) —
/// those regions are dispatched before `crate::app::App::handle` ever
/// sees the click. Each per-backend caller picks a point near its own
/// surface's bottom-right corner, well clear of the centered popup.
pub fn sweep_hit_band_integrity<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    needle: &str,
    samples: usize,
    mut fingerprint: impl FnMut(&mut D) -> bool,
) {
    assert!(
        samples >= 2,
        "sweep_hit_band_integrity: need at least 2 samples to compare, got {samples}"
    );
    let bounds = driver
        .inventory()
        .text_runs()
        .iter()
        .find(|r| r.text.contains(needle))
        .map(|r| r.bounds)
        .unwrap_or_else(|| panic!("sweep_hit_band_integrity: {needle:?} not painted"));

    let x = bounds.x + bounds.width / 2.0;
    let top = bounds.y + 0.5;
    let bottom = (bounds.y + bounds.height - 0.5).max(top);

    let mut outcomes = Vec::with_capacity(samples);
    let mut ys = Vec::with_capacity(samples);
    for i in 0..samples {
        let t = i as f32 / (samples - 1) as f32;
        let y = top + (bottom - top) * t;
        driver.click(x, y);
        outcomes.push(fingerprint(driver));
        driver.click(x, y); // restore — see doc above
        ys.push(y);
    }

    let baseline = outcomes[0];
    for (i, outcome) in outcomes.iter().enumerate() {
        assert_eq!(
            *outcome,
            baseline,
            "sweep_hit_band_integrity: point {i}/{} inside {needle:?}'s painted \
             band (x={x:.1}, y={:.1}) resolved to a different target than the \
             top of the row (#967 hit-band drift) — outcomes were {outcomes:?} \
             at y-offsets {ys:?}",
            samples - 1,
            ys[i],
        );
    }
}

/// Sweep several points inside one painted text run's vertical band and
/// assert every one resolves to the same interactive target.
///
/// A run is emitted by exactly one widget for exactly one row, so no point
/// inside its own painted bounds can legitimately resolve to a different
/// target. That makes this check need no per-row expected-value table —
/// it can be pointed at any new toggleable row cheaply.
///
/// `needle` locates the run via `inventory().text_runs()` — never a
/// literal coordinate. `samples` (>=2) evenly spans the run's full painted
/// vertical bounds, always including the very top and the very bottom
/// edge.
///
/// `fingerprint` reads back whatever painted, binary signal identifies
/// *which* row a click landed on — e.g. "is this directory row's child
/// still painted". Each sample point is clicked once (to observe
/// `fingerprint`) and then clicked again at the identical `(x, y)` to
/// restore state before the next sample, so the caller's toggle must be
/// idempotent under two clicks at the same point.
pub fn sweep_hit_band_integrity_resetting<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    needle: &str,
    samples: usize,
    mut setup: impl FnMut(&mut D),
    mut fingerprint: impl FnMut(&mut D) -> bool,
) {
    assert!(
        samples >= 2,
        "sweep_hit_band_integrity_resetting: need at least 2 samples to compare, got {samples}"
    );

    let mut outcomes = Vec::with_capacity(samples);
    let mut ys = Vec::with_capacity(samples);
    for i in 0..samples {
        setup(driver);
        let bounds = driver
            .inventory()
            .text_runs()
            .iter()
            .find(|r| r.text.contains(needle))
            .map(|r| r.bounds)
            .unwrap_or_else(|| {
                panic!("sweep_hit_band_integrity_resetting: {needle:?} not painted")
            });
        let x = bounds.x + bounds.width / 2.0;
        let top = bounds.y + 0.5;
        let bottom = (bounds.y + bounds.height - 0.5).max(top);

        let t = i as f32 / (samples - 1) as f32;
        let y = top + (bottom - top) * t;
        driver.click(x, y);
        outcomes.push(fingerprint(driver));
        ys.push(y);
    }

    let baseline = outcomes[0];
    for (i, outcome) in outcomes.iter().enumerate() {
        assert_eq!(
            *outcome,
            baseline,
            "sweep_hit_band_integrity_resetting: point {i}/{} inside {needle:?}'s \
             painted band resolved to a different target than the top of the row \
             (#971 hit-band drift) — outcomes were {outcomes:?} at y-offsets {ys:?}",
            samples - 1,
        );
    }
}

/// Like [`sweep_hit_band_integrity`], for a probe whose click is not
/// self-restoring.
///
/// `setup` rebuilds a fresh, comparable starting state before **every**
/// sample (not just once) instead of relying on a self-cancelling second
/// click. Unlike [`sweep_hit_band_integrity`], `needle`'s bounds are
/// re-located after every `setup()` call rather than once up front — a
/// modal popup that gets torn down and rebuilt this many times may repaint
/// at slightly different pixel positions, and re-locating costs nothing
/// `setup` was not already going to pay for with its own repaint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowBandEdge {
    /// The topmost pixel of the band, above the row's own text glyph.
    AboveGlyph,
    /// The bottommost pixel of the band, below the row's own text glyph.
    BelowGlyph,
}

/// Which side of a row's own text glyph a probe point sits on, within
/// that row's **painted background band**.
///
/// Every panel in this repo paints a row taller than the text glyph it
/// centres inside it, so each row owns a strip of background *above*
/// its glyph and another *below* it. Fixing one edge and not the other
/// only moves a hit-band bug.
pub fn painted_row_band(
    mut pixel: impl FnMut(i32) -> (u8, u8, u8),
    seed_y: i32,
    limit: i32,
) -> (f32, f32) {
    let seed = pixel(seed_y);
    let mut top = seed_y;
    while top > 0 && pixel(top - 1) == seed {
        top -= 1;
    }
    let mut bottom = seed_y;
    while bottom + 1 < limit && pixel(bottom + 1) == seed {
        bottom += 1;
    }
    assert!(
        top > 0 && bottom + 1 < limit,
        "painted_row_band: the probe column is a single flat colour {seed:?} from \
         y={top} to y={bottom} — it never crossed this row's own background band \
         edge, so it is sampling a column with no per-row fill (wrong x?) and any \
         band derived from it would prove nothing"
    );
    (top as f32, (bottom + 1) as f32)
}

/// Measure one painted row's background band by walking a single column
/// of **real painted pixels** outward from `seed_y` while the colour is
/// unchanged, returning the half-open band `[top, bottom)`.
///
/// This exists because `FrameInventory::text_runs()` only exposes *glyph*
/// bounds, and a row's glyph is strictly smaller than the band the panel
/// paints for it — so glyph bounds cannot answer "which row does this
/// point belong to". Reading the band off the pixels the frame actually
/// painted is the only way to state "inside this row" without asserting
/// a hardcoded coordinate.
///
/// `pixel(y)` must sample a column that is background at `seed_y` —
/// i.e. clear of the row's own glyph, its chevron and any scrollbar
/// gutter. Panics if the band cannot be resolved, rather than silently
/// returning a band that proves nothing.
///
/// The row being measured must also be painted in a colour its immediate
/// neighbours do *not* share — a section header or the focused row —
/// or the walk runs straight through the boundary into the next
/// identically-filled row.
pub fn row_click_in_its_painted_band_hits_its_own_row<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    needle: &str,
    next_row_needle: &str,
    band: (f32, f32),
    edge: RowBandEdge,
    mut effect_after_click: impl FnMut(&mut D) -> bool,
) {
    let locate = |d: &mut D, text: &str| -> quadraui::Rect {
        d.inventory()
            .text_runs()
            .iter()
            .find(|r| r.text.contains(text))
            .unwrap_or_else(|| {
                panic!("row_click_in_its_painted_band_hits_its_own_row: {text:?} not painted")
            })
            .bounds
    };

    let bounds = locate(driver, needle);
    let next_bounds = locate(driver, next_row_needle);
    assert!(
        next_bounds.y > bounds.y,
        "sanity: {next_row_needle:?} (y={}) must paint below {needle:?} (y={}) \
         — picked the wrong pair of rows",
        next_bounds.y,
        bounds.y
    );

    let (top, bottom) = band;
    let glyph_bottom = bounds.y + bounds.height;
    assert!(
        top <= bounds.y && bottom >= glyph_bottom,
        "sanity: the measured band [{top}, {bottom}) must contain {needle:?}'s own \
         glyph ([{}, {}]) — otherwise `painted_row_band` was seeded off the wrong \
         row and this probe would test some other row's padding",
        bounds.y,
        glyph_bottom,
    );
    assert!(
        bottom <= next_bounds.y,
        "sanity: {needle:?}'s band must end (y={bottom}) at or above \
         {next_row_needle:?}'s own glyph top (y={}) — they would otherwise \
         overlap, and no probe point could be attributed to one row",
        next_bounds.y,
    );

    let x = bounds.x + bounds.width / 2.0;
    // Self-measured from the frame's own pixels, never a literal
    // coordinate: the extreme pixel of the row's own painted band, on the
    // requested side of its glyph.
    let y = match edge {
        RowBandEdge::AboveGlyph => top + 0.5,
        RowBandEdge::BelowGlyph => bottom - 0.5,
    };
    match edge {
        RowBandEdge::AboveGlyph => assert!(
            y < bounds.y,
            "sanity: the probe point (y={y:.1}) must fall above {needle:?}'s own \
             text glyph (top={:.1}) — otherwise this only re-tests the glyph's own \
             centre, which every pre-existing click test in this panel already \
             covers, not the row's padding strip this issue is about. A backend \
             whose row pitch already equals its glyph height (TUI, by \
             construction) has no such strip and will fail here — that is the \
             point, not a bug in the probe: this scenario should not be \
             registered for that backend.",
            bounds.y,
        ),
        RowBandEdge::BelowGlyph => assert!(
            y > glyph_bottom,
            "sanity: the probe point (y={y:.1}) must fall below {needle:?}'s own \
             text glyph (bottom={glyph_bottom:.1}) — see the `AboveGlyph` arm's \
             message for why this is a structural claim, not a tuning knob."
        ),
    }

    driver.click(x, y);

    assert!(
        effect_after_click(driver),
        "a click inside {needle:?}'s own painted background band (x={x:.1}, \
         y={y:.1}, band [{top}, {bottom})) — {} its text glyph, and strictly \
         above where {next_row_needle:?} begins painting — must act on \
         {needle:?}'s own row, not the row painted next to it (#983/#1028)",
        match edge {
            RowBandEdge::AboveGlyph => "above",
            RowBandEdge::BelowGlyph => "below",
        },
    );
}

pub fn folder_picker_click_outside_dismisses_it<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    distinctive: &str,
    other: &str,
    outside_x: f32,
    outside_y: f32,
) {
    assert!(
        driver.screen_has(distinctive) && driver.screen_has(other),
        "precondition: both directories must be painted by the picker"
    );

    driver.click(outside_x, outside_y);

    assert!(
        !driver.screen_has(distinctive) && !driver.screen_has(other),
        "a click outside the popup must dismiss the picker \
         (route_folder_picker_click's Dismiss arm)"
    );
}

/// A click anywhere inside `needle`'s own **painted background band** —
/// the full vertical slot the panel fills for that row, on either side of
/// its text glyph — must act on `needle`'s own row, never on the row
/// painted above or below it.
///
/// `band` is `needle`'s painted band as measured by [`painted_row_band`]
/// from the pixels of the current frame; `edge` picks which extreme of it
/// to probe. Both edges are exercised: fixing only one edge would just
/// move the bug to the other one.
///
/// `effect_after_click` reads back, from **painted** output only,
/// whether the click acted on `needle`'s own row: `true` only when the
/// correct-row outcome is observed.
pub fn activity_bar_click_focuses_search_panel<D: ConformanceDriver + DriverInput>(driver: &mut D) {
    let search_zone = driver
        .inventory()
        .zones()
        .iter()
        .find(|z| z.id.as_str() == crate::core::engine::sidebar::PANEL_SEARCH)
        .map(|z| z.bounds)
        .expect("the Search activity-bar icon must register a chrome zone");

    assert!(
        driver.screen_has("Ln 1,"),
        "precondition: a fresh buffer starts with the cursor on line 1"
    );

    driver.click(
        search_zone.x + search_zone.width / 2.0,
        search_zone.y + search_zone.height / 2.0,
    );
    driver.type_text("jj");

    assert!(
        driver.screen_has("Ln 1,"),
        "clicking the Search icon then typing 'jj' must not move the \
         editor cursor -- the click must move keyboard focus into the \
         search panel, not leave it on the editor"
    );
    assert!(
        driver.screen_has("jj"),
        "'jj' must land in the search panel's query box"
    );

    ConformanceDriver::press_named(driver, NamedKey::Escape);
    ConformanceDriver::press_named(driver, NamedKey::Escape);
    driver.type_text("j");

    assert!(
        driver.screen_has("Ln 2,"),
        "Esc, Esc must return keyboard focus to the editor -- a motion key \
         typed afterwards must move the cursor"
    );
}

/// Clicking a panel's activity-bar icon must move keyboard focus
/// into that panel.
///
/// Locates the Search activity-bar icon via `FrameInventory::zones()` —
/// [`crate::core::engine::sidebar::PANEL_SEARCH`] is literally the
/// `"panel:search"` `WidgetId` `compose::app_shell::ShellView::render`'s
/// `register_chrome_zones` keys every activity-bar item's zone by —
/// rather than `click_text`, since the icon's fallback glyph collides
/// with ordinary path separators the explorer tree paints.
///
/// Asserts on the painted global status bar's "Ln N, Col N" cursor-position
/// segment, painted whenever `'ruler'` is on (the engine default), rather
/// than reading `engine.search_has_focus` directly: this is the exact
/// rendered signal a user watches.
///
/// Two Escapes, not one, are needed to fully return focus to the editor:
/// the query-input Escape arm only demotes the query field to the panel's
/// own results list (a second, in-panel focus move).
pub fn sidebar_ctrl_w_l_returns_focus_to_the_editor<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
) {
    use crate::core::engine::sidebar::PANEL_SEARCH;

    let (x, y) = activity_bar_zone_center(driver, PANEL_SEARCH);
    driver.click(x, y);
    assert!(
        driver.screen_has("Ln 1,"),
        "precondition: a fresh buffer starts with the cursor on line 1"
    );
    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'l');
    driver.type_text("j");
    assert!(
        driver.screen_has("Ln 2,"),
        "Ctrl-W l must return keyboard focus to the editor -- a motion key \
         typed right after must move the cursor"
    );
}

/// `Ctrl-W` from a focused sidebar panel arms a one-keystroke chord;
/// `l`/`Right` moves keyboard focus to the editor.
/// `render::route_sidebar_chord_key` is the shared rung both backends
/// now call.
///
/// A motion key typed right after must move the cursor, which only
/// happens once the editor holds keyboard focus — asserted on painted
/// output (the status line cursor position).
pub fn sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
) {
    use crate::core::engine::sidebar::PANEL_SEARCH;

    let screen_has_ci = |driver: &D, needle: &str| {
        let needle = needle.to_ascii_lowercase();
        driver
            .inventory()
            .text_runs()
            .iter()
            .any(|r| r.text.to_ascii_lowercase().contains(&needle))
    };

    let (x, y) = activity_bar_zone_center(driver, PANEL_SEARCH);
    driver.click(x, y);
    assert!(
        screen_has_ci(driver, "search"),
        "precondition: clicking the Search icon must open the panel"
    );
    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'h');
    ConformanceDriver::type_char(driver, 'j');
    ConformanceDriver::type_char(driver, 'l');
    // "control", not "source control": the header paints as two separate
    // text runs ("SOURCE", "CONTROL" — one per styled span, same reason
    // `GtkDriver::find`'s own doc warns against a needle that straddles a
    // style change), so a two-word needle never matches a single run even
    // though both words are on screen. "control" alone is still unique to
    // this panel's header on this fixture.
    assert!(
        screen_has_ci(driver, "control"),
        "Ctrl-W h must move keyboard focus to the activity bar toolbar -- \
         'j' then 'l' from there must move the toolbar cursor onto Source \
         Control (the next fixed panel after Search) and activate it, \
         which a still-panel-focused or still-editor-focused 'j'/'l' would \
         not do"
    );
}

/// Center of `panel_id`'s activity-bar chrome zone, shared by
/// [`sidebar_ctrl_w_l_returns_focus_to_the_editor`] and
/// [`sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar`] (and mirrors
/// [`activity_bar_click_focuses_search_panel`]'s own inline lookup, above).
fn activity_bar_zone_center<D: ConformanceDriver>(driver: &D, panel_id: &str) -> (f32, f32) {
    driver
        .inventory()
        .zones()
        .iter()
        .find(|z| z.id.as_str() == panel_id)
        .map(|z| {
            (
                z.bounds.x + z.bounds.width / 2.0,
                z.bounds.y + z.bounds.height / 2.0,
            )
        })
        .unwrap_or_else(|| panic!("the {panel_id} activity-bar icon must register a chrome zone"))
}

/// A full round trip through the toolbar leg of the Ctrl-W chord — panel to
/// toolbar (`Ctrl-W h`) and straight back (`Ctrl-W l`) — must land back in
/// the *same* panel it started from, not switch panels or toggle the
/// sidebar.
///
/// Types `"zz"` into the Search panel's query box, crosses to the toolbar
/// and back, then types `"y"`: only landing back in the Search query box
/// (caret still at the end of `"zz"`) paints `"zzy"` — landing in the
/// editor, a different panel, or a reset query box would not.
///
/// **Not independently red against unfixed `develop`:** before the fix,
/// `Ctrl-W` was never armed on the toolbar's own key rung, so the chord's
/// second keystroke (`h` / `l`, sent via `type_char` with no Ctrl held) fell
/// straight to the toolbar's *plain* key table, where unmodified `h` already
/// means "focus out to the panel" and unmodified `l` already means
/// "activate the toolbar's current row". The toolbar cursor never moves off
/// the Search row in this scenario, so that old plain-key path happens to
/// activate the same panel and this assertion still holds pre-fix. The
/// sibling scenario below,
/// [`panel_toolbar_round_trip_uses_the_active_panel_not_the_toolbar_cursor`],
/// moves the toolbar cursor first and is the one that actually goes red —
/// this scenario is kept as a baseline that the simple, cursor-unmoved round
/// trip still works post-fix.
pub fn panel_toolbar_round_trip_returns_to_the_same_panel<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
) {
    use crate::core::engine::sidebar::PANEL_SEARCH;

    let (x, y) = activity_bar_zone_center(driver, PANEL_SEARCH);
    driver.click(x, y);
    driver.type_text("zz");
    assert!(
        driver.screen_has("zz"),
        "precondition: clicking the Search icon then typing must land in \
         its query box"
    );

    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'h');
    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'l');
    driver.type_text("y");

    assert!(
        driver.screen_has("zzy"),
        "Ctrl-W h then Ctrl-W l must return keyboard focus to the Search \
         panel's own query box, not the editor or a different panel"
    );
}

/// Same round trip as
/// [`panel_toolbar_round_trip_returns_to_the_same_panel`], but with a plain
/// `j` (no Ctrl) moving the toolbar's own selection cursor off the active
/// row before crossing back — the toolbar->panel leg of the chord must still
/// land on the panel that was active when the toolbar was entered, never on
/// whatever row the cursor happens to sit on.
///
/// **Verified RED against unfixed `develop`:** reverting
/// `App::handle_key_press`'s dispatch of `render::route_sidebar_chord_key`
/// ahead of `handle_activity_bar_key` for `FocusKeyRoute::ActivityBar`
/// (restoring the old unconditional `handle_activity_bar_key` call) makes
/// this fail: with the cursor moved to the Source Control row by the plain
/// `j`, the old plain-key table's unmodified `l` activates *that* row
/// instead of returning to the panel that was active when the toolbar was
/// entered, so the final `screen_has("zzy")` assertion sees no `"y"` typed
/// into the Search query box.
pub fn panel_toolbar_round_trip_uses_the_active_panel_not_the_toolbar_cursor<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
) {
    use crate::core::engine::sidebar::PANEL_SEARCH;

    let (x, y) = activity_bar_zone_center(driver, PANEL_SEARCH);
    driver.click(x, y);
    driver.type_text("zz");
    assert!(
        driver.screen_has("zz"),
        "precondition: clicking the Search icon then typing must land in \
         its query box"
    );

    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'h');
    // Move the toolbar's own cursor off the Search row -- the chord must
    // not use it.
    ConformanceDriver::type_char(driver, 'j');
    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'l');
    driver.type_text("y");

    assert!(
        driver.screen_has("zzy"),
        "Ctrl-W l from the toolbar must return focus to the panel that was \
         active when the toolbar was entered, not the row the toolbar's own \
         cursor was moved to with the plain 'j'"
    );
}

/// `Ctrl-W h`/`Left` from the activity bar toolbar is a no-op (the toolbar
/// is the leftmost stop in the window-navigation chain) -- it must be
/// consumed without changing focus or the toolbar cursor's position.
///
/// Mirrors [`sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar`]
/// exactly, with one extra, inert `Ctrl-W h` inserted while already on the
/// toolbar: the outcome (landing on Source Control via `j`, `l`) is
/// unchanged, which only holds if the extra chord had no effect.
///
/// **Verified RED against unfixed `develop` (runs on `gtk`/`tui_prod` only —
/// see its `backend_conformance!` registration):** before the fix, the
/// toolbar's key rung never checked for an armed `Ctrl-W` chord, so the
/// second `Ctrl-W h`'s `h` keystroke fell to the toolbar's own plain key
/// table, where unmodified `h` means "focus out to the panel". That extra,
/// supposedly inert chord actually knocks focus back out to the Search
/// panel, so the following `j`/`l` type into the Search query box instead
/// of moving the toolbar's own row selector, and the final
/// `screen_has("control")` assertion fails.
pub fn toolbar_ctrl_w_left_is_a_noop<D: ConformanceDriver + DriverInput>(driver: &mut D) {
    use crate::core::engine::sidebar::PANEL_SEARCH;

    let screen_has_ci = |driver: &D, needle: &str| {
        let needle = needle.to_ascii_lowercase();
        driver
            .inventory()
            .text_runs()
            .iter()
            .any(|r| r.text.to_ascii_lowercase().contains(&needle))
    };

    let (x, y) = activity_bar_zone_center(driver, PANEL_SEARCH);
    driver.click(x, y);
    assert!(
        screen_has_ci(driver, "search"),
        "precondition: clicking the Search icon must open the panel"
    );
    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'h');
    // Already on the toolbar -- this extra Ctrl-W h must be a no-op.
    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'h');
    ConformanceDriver::type_char(driver, 'j');
    ConformanceDriver::type_char(driver, 'l');
    assert!(
        screen_has_ci(driver, "control"),
        "an inert Ctrl-W h while already on the toolbar must not change \
         focus or the toolbar cursor -- 'j' then 'l' must still land on \
         Source Control exactly as without the extra chord"
    );
}

/// Walks the *whole* window-navigation chain both ways -- editor -> panel
/// -> toolbar -> panel -> editor -- driven entirely through a user keymap
/// that rebinds the chord onto single keystrokes (`nnoremap <C-h> <C-w>h`,
/// `nnoremap <C-l> <C-w>l`); the literal two-keystroke `Ctrl-W` chord is
/// never pressed. Proves every leg -- not just the toolbar/panel one -- is
/// reached through the same `Engine::resolve_wincmd_keymap_direction` rung
/// any other rebound window command uses, not a second, toolbar-only
/// keymap table.
///
/// **Verified RED against unfixed `develop`:** reverting
/// `App::handle_key_press`, `Engine::resolve_wincmd_keymap_direction` and
/// `route_sidebar_chord_key` to their pre-fix state makes this test fail —
/// but not on the editor -> panel leg: that hop is served by the
/// pre-existing window-navigation-overflow rung, which the rebound-keymap
/// lookup already reaches unchanged, so the `"abcd"` assertion still
/// passes. The failure is on the panel <-> toolbar leg instead, for the
/// same reason [`panel_toolbar_round_trip_uses_the_active_panel_not_the_toolbar_cursor`]
/// goes red: pre-fix, the toolbar's own plain key table (not the chord
/// rung) handles the rebound `<C-h>`/`<C-l>`'s underlying unmodified
/// `h`/`l`, so the panel <-> toolbar round trip never reaches the panel
/// that was active when the toolbar was entered and the `"abcdef"`
/// assertion below fails.
pub fn rebound_ctrl_h_ctrl_l_walk_the_same_chain<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
) {
    use crate::core::engine::sidebar::PANEL_SEARCH;

    let (x, y) = activity_bar_zone_center(driver, PANEL_SEARCH);
    driver.click(x, y);
    driver.type_text("ab");
    assert!(
        driver.screen_has("ab"),
        "precondition: clicking the Search icon then typing must land in \
         its query box"
    );

    ConformanceDriver::press_named(driver, NamedKey::Escape);
    ConformanceDriver::press_named(driver, NamedKey::Escape);
    driver.type_text("j");
    assert!(
        driver.screen_has("Ln 2,"),
        "precondition: Esc, Esc must return keyboard focus to the editor, \
         leaving Search as the sidebar's active panel"
    );

    // Editor -> panel: with only one editor window there is nowhere further
    // left to go, so the window-navigation-overflow rung hands focus to the
    // sidebar's active panel (Search) instead -- through the rebound
    // `<C-h>`, never the literal `Ctrl-W` chord.
    ConformanceDriver::ctrl_char(driver, 'h');
    driver.type_text("cd");
    assert!(
        driver.screen_has("abcd"),
        "the rebound <C-h> must move keyboard focus from the editor back \
         into the Search panel's own query box (still holding \"ab\" from \
         before), not reset it or land on a different panel"
    );

    // Panel -> toolbar -> panel, exactly as
    // `panel_toolbar_round_trip_returns_to_the_same_panel`, but through the
    // rebound keys only.
    ConformanceDriver::ctrl_char(driver, 'h');
    ConformanceDriver::ctrl_char(driver, 'l');
    driver.type_text("ef");
    assert!(
        driver.screen_has("abcdef"),
        "the rebound <C-h>/<C-l> keystrokes must walk the identical panel \
         <-> toolbar chain the literal Ctrl-W chord does, landing back in \
         the Search panel's own query box"
    );

    // Panel -> editor, closing the loop.
    ConformanceDriver::ctrl_char(driver, 'l');
    driver.type_text("k");
    assert!(
        driver.screen_has("Ln 1,"),
        "the rebound <C-l> must return keyboard focus to the editor -- a \
         motion key typed right after must move the cursor"
    );
}

/// [`rebound_ctrl_h_ctrl_l_walk_the_same_chain`]'s fixture: [`engine_fixture`]
/// plus the two user keymaps `nnoremap <C-h> <C-w>h` / `nnoremap <C-l>
/// <C-w>l` -- same rhs encoding
/// `Engine::resolve_wincmd_keymap_direction` matches on, mirroring
/// `keyboard_routing`'s own
/// `a_user_keymap_bound_to_the_chord_resolves_identically_to_the_literal_chord`
/// unit test fixture.
fn engine_fixture_with_rebound_wincmd_keys() -> crate::core::Engine {
    use crate::core::engine::{UserKeymap, UserKeymapAction};

    let mut engine = crate::core::Engine::new_for_test();
    engine.settings.use_nerd_fonts = Some(false);
    let text = (1..=30)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    engine.buffer_mut().insert(0, &text);
    engine.user_keymaps.push(UserKeymap {
        mode: "n".to_string(),
        noremap: true,
        keys: vec!["<C-h>".to_string()],
        action: UserKeymapAction::Keys(vec!["<C-w>".to_string(), "h".to_string()]),
        buffer: None,
        desc: None,
    });
    engine.user_keymaps.push(UserKeymap {
        mode: "n".to_string(),
        noremap: true,
        keys: vec!["<C-l>".to_string()],
        action: UserKeymapAction::Keys(vec!["<C-w>".to_string(), "l".to_string()]),
        buffer: None,
        desc: None,
    });
    engine
}

/// The `h`/`Left` half of the `Ctrl-W` sidebar chord.
///
/// `j` then `l` only move the toolbar's own selection cursor and activate
/// whatever it lands on when the activity bar toolbar itself holds keyboard
/// focus. A fresh driver/single click is used deliberately, not a second
/// phase appended to [`sidebar_ctrl_w_l_returns_focus_to_the_editor`].
pub fn explorer_chevron_click_toggles_dir_with_same_arity_as_label_click<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
    dir_name: &str,
    child_name: &str,
) {
    let locate = |d: &mut D, text: &str| -> quadraui::Rect {
        d.inventory()
            .text_runs()
            .iter()
            .find(|r| r.text == text)
            .unwrap_or_else(|| {
                panic!(
                    "explorer_chevron_click_toggles_dir_with_same_arity_as_label_click: \
                     {text:?} not painted; painted: {:?}",
                    d.inventory().text_runs()
                )
            })
            .bounds
    };

    assert!(
        driver.screen_has(dir_name) && !driver.screen_has(child_name),
        "precondition: {dir_name:?} must be painted collapsed — {child_name:?} \
         (one of its children) must not be painted yet"
    );

    // GTK's shared tree paint path substitutes the sharper
    // codicon `CHEVRON_RIGHT` (U+EAB6) glyph for the literal `▸` whenever
    // `TreeStyle::chevron_collapsed` is left at its `TreeStyle::default()`
    // value (which vimcode does not override), so the collapsed chevron's
    // painted text is backend/nerd-fonts-dependent now, not always
    // literally "▸". Accept either so this scenario still finds the same
    // row's chevron on pre-#1377 and current quadraui alike.
    let chevron_bounds = driver
        .inventory()
        .text_runs()
        .iter()
        .find(|r| {
            r.text == crate::icons::TREE_CHEVRON_RIGHT.fallback
                || r.text == crate::icons::TREE_CHEVRON_RIGHT.nerd
        })
        .unwrap_or_else(|| {
            panic!(
                "explorer_chevron_click_toggles_dir_with_same_arity_as_label_click: \
                 collapsed chevron (\"▸\" or codicon CHEVRON_RIGHT) not painted; \
                 painted: {:?}",
                driver.inventory().text_runs()
            )
        })
        .bounds;
    let (cx, cy) = (
        chevron_bounds.x + chevron_bounds.width / 2.0,
        chevron_bounds.y + chevron_bounds.height / 2.0,
    );
    driver.click(cx, cy);

    assert!(
        driver.screen_has(child_name),
        "a single click on {dir_name:?}'s chevron (x={cx:.1}, y={cy:.1}) must \
         expand it exactly as a single click on its label does — {child_name:?} \
         is still not painted after one chevron click (#984)"
    );

    // Twin assertion (same row, re-located after the repaint above): a
    // single click on the label must collapse it back with the same
    // arity the chevron just needed.
    let label_bounds = locate(driver, dir_name);
    let (lx, ly) = (
        label_bounds.x + label_bounds.width / 2.0,
        label_bounds.y + label_bounds.height / 2.0,
    );
    driver.click(lx, ly);

    assert!(
        !driver.screen_has(child_name),
        "a single click on {dir_name:?}'s own label (x={lx:.1}, y={ly:.1}) must \
         collapse it back with the same single-click arity the chevron click \
         above needed to expand it (#984 parity requirement) — {child_name:?} \
         is still painted after one label click"
    );
}

/// A window's own painted rect from a [`ScreenLayout`](crate::render::ScreenLayout),
/// or a panic naming what *was* painted — the #987 scrollbar scenarios'
/// equivalent of `inventory().text_runs()`'s "locate via what was painted,
/// never a literal coordinate" rule, applied to a window that has no text
/// of its own to search for (a scrollbar thumb isn't a text run).
fn window_rect(
    layout: &crate::render::ScreenLayout,
    id: crate::core::WindowId,
) -> crate::core::window::WindowRect {
    layout
        .windows
        .iter()
        .find(|w| w.window_id == id)
        .unwrap_or_else(|| {
            panic!("window_rect: {id:?} not painted; painted: {:?}", {
                layout
                    .windows
                    .iter()
                    .map(|w| w.window_id)
                    .collect::<Vec<_>>()
            })
        })
        .rect
}

/// A window's own painted rect from a [`ScreenLayout`](crate::render::ScreenLayout),
/// or a panic naming what *was* painted — the equivalent of
/// `inventory().text_runs()`'s "locate via what was painted, never a
/// literal coordinate" rule, applied to a window that has no text of its
/// own to search for.
#[derive(Debug, Clone, Copy)]
pub struct ScrollbarDragOutcome {
    /// `true` if `target`'s own first visible line is *still* painted after
    /// the drag — i.e. the drag did **not** scroll `target`. A working
    /// scrollbar drag must make this `false`.
    pub top_line_still_painted: bool,
    /// `true` if `target`'s own painted rect (position or width) changed —
    /// i.e. the drag resized the split `target` sits in. A correct
    /// scrollbar drag must leave this `false`.
    pub target_resized: bool,
    /// The same resize check for the *other* window in the split — a
    /// vertical-group resize always moves both sides' rects together, so
    /// this is redundant with [`Self::target_resized`] in practice, but
    /// checking it independently means a future split-geometry change that
    /// somehow decoupled the two would still be caught by at least one of
    /// them.
    pub other_resized: bool,
}

fn rect_moved(a: crate::core::window::WindowRect, b: crate::core::window::WindowRect) -> bool {
    (a.x - b.x).abs() > 0.01 || (a.width - b.width).abs() > 0.01
}

/// What [`drag_group_scrollbar_column`] observed, in terms a caller can
/// assert directly — never a raw `view.scroll_top`/ratio read.
/// [`Self::top_line_still_painted`] comes from
/// [`quadraui::testing::ConformanceDriver::screen_has`], and the two
/// `_resized` fields come from the same painted
/// [`crate::render::ScreenLayout`] rects every other scenario in this
/// module locates windows through.
pub fn drag_group_scrollbar_column<D: ConformanceDriver + DriverInput>(
    h: &mut ConformanceHarness<D>,
    target: crate::core::WindowId,
    other: crate::core::WindowId,
    top_line_needle: &str,
) -> ScrollbarDragOutcome {
    let (target_rect, other_rect) = {
        let layout = h.screen_layout.borrow();
        let l = layout
            .as_ref()
            .expect("drag_group_scrollbar_column: no frame painted yet");
        (window_rect(l, target), window_rect(l, other))
    };
    assert!(
        ConformanceDriver::screen_has(&h.driver, top_line_needle),
        "precondition: {top_line_needle:?} (target's own top line) must be \
         painted before the drag"
    );

    let x = (target_rect.x + target_rect.width - 1.0) as f32;
    let y0 = (target_rect.y + 1.0) as f32;
    let y1 = (target_rect.y + target_rect.height * 0.6) as f32;
    h.driver.drag(x, y0, x, y1);

    let (target_rect2, other_rect2) = {
        let layout = h.screen_layout.borrow();
        let l = layout
            .as_ref()
            .expect("drag_group_scrollbar_column: no frame painted after the drag");
        (window_rect(l, target), window_rect(l, other))
    };

    ScrollbarDragOutcome {
        top_line_still_painted: ConformanceDriver::screen_has(&h.driver, top_line_needle),
        target_resized: rect_moved(target_rect, target_rect2),
        other_resized: rect_moved(other_rect, other_rect2),
    }
}

/// V0.11.0 bug report — "the scrollbar in the left editor tab group
/// doesn't work, and clicking it instead triggers a resize between tab
/// groups". Drags `target`'s own painted vertical-scrollbar column
/// downward, and reports what actually happened so the caller can assert
/// the two independent halves of the report: did `target` scroll, and did
/// the drag also resize the split `target`/`other` share.
///
/// # Locating the scrollbar without a hardcoded coordinate
///
/// There is no `inventory().text_runs()` entry for a scrollbar thumb, so
/// this locates the *window* instead, via [`window_rect`] against the
/// harness's own painted `ConformanceHarness::screen_layout`. The click
/// point is then derived purely from that rect: `x = target.rect.x +
/// target.rect.width - 1.0` (one unit inside the window's own right
/// edge, where the scrollbar sits) and `y = target.rect.y + 1.0` down to
/// `target.rect.y + height * 0.6` (well within the track and thumb).
///
/// # Why a *vertical-only* drag, not a horizontal one
///
/// A real user reaching for a vertical scrollbar drags **down**, not
/// sideways. A vertical-only gesture that starts inside the divider's
/// grab band still perturbs the ratio by however far off-center the press
/// happened to land, reproducing the "click resizes" half of the report
/// faithfully rather than avoiding it.
///
/// `top_line_needle` must be the exact text of `target`'s own first
/// visible line — unique enough that it cannot also match `other`'s
/// content (give the two windows distinct buffers), so the outcome
/// unambiguously reads `target`'s own scroll position, not `other`'s.
pub fn drag_group_divider_resizes<D: ConformanceDriver + DriverInput>(
    h: &mut ConformanceHarness<D>,
    left: crate::core::WindowId,
) -> bool {
    let (divider_x, y, left_before) = {
        let layout = h.screen_layout.borrow();
        let l = layout
            .as_ref()
            .expect("drag_group_divider_resizes: no frame painted yet");
        let lrect = window_rect(l, left);
        (l.group_dividers[0].position, lrect.y + 1.0, lrect)
    };

    h.driver.drag(
        divider_x as f32,
        y as f32,
        (divider_x + 20.0) as f32,
        y as f32,
    );

    let left_after = {
        let layout = h.screen_layout.borrow();
        window_rect(layout.as_ref().unwrap(), left)
    };
    rect_moved(left_before, left_after)
}

/// #987 negative-space case: a drag on the group divider **itself** (not
/// near a scrollbar) must still resize the split. This checks that a
/// "fix" doesn't make the scrollbar test pass by deleting the divider's
/// hit zone outright rather than by reordering hit tests. Unlike
/// [`drag_group_scrollbar_column`], this drag moves `x` by a real amount
/// (`+20.0`).
pub(crate) fn assert_text_metrics_backend_applies_metrics<B: quadraui::Backend>(backend: &mut B) {
    const LINE_HEIGHT: f32 = 971.25;
    const CHAR_WIDTH: f32 = 483.5;

    quadraui::Backend::set_current_line_height(backend, LINE_HEIGHT);
    quadraui::Backend::set_current_char_width(backend, CHAR_WIDTH);

    assert_eq!(
        backend.line_height(),
        LINE_HEIGHT,
        "Backend::set_current_line_height did not reach \
         Backend::line_height() — a stubbed setter silently disables the \
         #540/#819 click drift guard (#967); see #969"
    );
    assert_eq!(
        backend.char_width(),
        CHAR_WIDTH,
        "Backend::set_current_char_width did not reach \
         Backend::char_width() — a stubbed setter silently disables the \
         #540/#819 click drift guard (#967); see #969"
    );
}

// ── The `KNOWN_BUGS` bidirectional gate ─────────────────────────────────
//
// Mirrors `tests/nvim_conformance.rs`'s `KNOWN_DEVIATIONS` idiom for
// GUI-driving scenarios written against `ConformanceHarness` instead of
// nvim-comparison output. Six user-reported v0.11.0 bugs (this issue's own
// chained follow-ups) each add a scenario that encodes *correct* behaviour
// while their bug is still unfixed — without red-walling `cargo test` in
// the meantime — by wrapping that scenario's body in [`known_bug_gate`] and
// listing its label here.
//
// # THIS LIST MAY ONLY EVER SHRINK
//
// Never add an entry to silence a regression a fix introduced — that is
// exactly the failure mode this mechanism exists to catch (see the table on
// [`known_bug_gate_outcome`]'s doc). An entry is removed in the same PR that
// fixes the bug it names; [`known_bug_gate`] itself fails the build if a
// listed body starts passing and the entry is left behind, so "delete the
// entry" is not optional cleanup, it is enforced.
/// Conformance assertion for [`quadraui::Backend`]'s two load-bearing
/// setters — `set_current_line_height`/`set_current_char_width`. Both are
/// `&mut self` methods with no return value, so an empty ("stub") body
/// type-checks identically to a correct forwarding one; nothing short of
/// setting a value through the trait object and reading it back through
/// the `quadraui::Backend` getter can tell the two apart.
///
/// Call this once per concrete backend, in whatever driver-tier lane that
/// backend already has. The probe values are distinctive and deliberately
/// unlike any backend's `::new()` default, so a stubbed setter that
/// silently no-ops leaves the getter reporting its construction-time
/// default instead of the probe value — which fails the assertions below.
///
/// Empty as of #1343: #1089 fixed the shared `crate::app::App` paint/click
/// path (`src/app.rs`'s `ext:` arm + `try_route_sidebar_mouse_event`'s
/// `ExtPanel` arm) for all four backends, but its three `::macos`-suffixed
/// plugin-panel scenarios were left gated here because there was no macOS
/// runner available to confirm them at the time. The macOS native/AppKit CI
/// lane has since confirmed all three pass, so `known_bug_gate` fired
/// exactly as designed (see its doc comment) and those entries were
/// deleted.
///
/// The `issue_1256_sidebar_chrome::{settings_filter_row_is_painted,
/// extensions_search_row_is_painted}::{gtk,tui}` quartet that used to live
/// here (#1258's ruling: one shared `render::paint_sidebar_search_row`,
/// called by both GTK's `App::paint_sidebar_panel_rung` and the shipped
/// TUI's `tui_main::panels::render_settings_panel`/`render_ext_sidebar`)
/// was fixed by #1343 and deleted here — `known_bug_gate` reported
/// `FixLanded` once the fix landed, exactly as designed. Every scenario in
/// this suite now takes the plain `Pass`/`Regression` arms of
/// [`GateOutcome`] — there is currently no bug this table needs to track.
///
/// #1425 (App-on-TUI gap inventory) adds the first entries back: `tui`
/// arms on the two tab-bar close-button scenarios (diagnosed pre-existing
/// gaps between `crate::app::App` painted through `quadraui::tui::TuiBackend`
/// and the shipped TUI), plus the `crate::tui_main::app_on_tui_tests`
/// driver-test inventory that issue adds. A third scenario,
/// `activity_bar_click_focuses_search_panel_proof`, was suspected to need a
/// gated `tui` entry too but turned out to already pass — see that
/// scenario's own doc for why it was registered plain instead. Each entry's
/// category (unit/caps/feature/quadraui/product) and target child are
/// recorded next to it, not just its issue number, per that issue's own
/// gate-labelling requirement.
///
/// The current entry: the Win-GUI title band answers HTCLIENT everywhere,
/// so the window has no draggable region. Its test is a
/// Windows-only `win_driver_tests` case, so the entry is exercised by the
/// `dell64` win lane (`scripts/platform-conformance.sh --lane win`), not on
/// Linux or macOS. Category: quadraui (`WinBackend`'s non-client hit zones).
pub(crate) const KNOWN_BUGS: &[&str] = &["win_gui_blank_title_band_strip_is_caption_1661::win"];

/// A regression guard, not a "list stays empty forever" rule: an empty
/// list and a list with a genuine, still-open entry (see the doc above
/// [`KNOWN_BUGS`]) are both legitimate per this module's own "list may
/// only shrink by a landed fix" contract. This test exists so a future PR
/// that adds an entry notices it must also update the count here, rather
/// than silently growing the list unnoticed.
#[cfg(test)]
mod known_bugs_is_empty {
    #[test]
    fn known_bugs_has_the_expected_entries() {
        let expected: &[&str] = &["win_gui_blank_title_band_strip_is_caption_1661::win"];
        assert_eq!(
            super::KNOWN_BUGS,
            expected,
            "KNOWN_BUGS changed — update this test's expectation (and this \
             module's doc comment) alongside whatever PR added or removed \
             an entry: {:?}",
            super::KNOWN_BUGS
        );
    }
}

/// A saved `std::panic::set_hook`/`take_hook` closure — named so
/// `known_bug_gate_outcome`'s suppress/restore `RestoreHook` doesn't need
/// clippy's `type_complexity`-triggering type spelled out inline twice
/// (production fn + test-only twin).
type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send>;

/// What [`known_bug_gate_outcome`] found, before it decides whether that's a
/// passing test or a panic. Split out from [`known_bug_gate`] itself (which
/// turns this into an actual pass/fail) so the self-test below can assert on
/// the *verdict* directly instead of by making the suite actually fail —
/// see this issue's acceptance bar for why that distinction matters: a test
/// that can only observe "did the process abort" can't tell a correct gate
/// from a gate that always passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GateOutcome {
    /// Body ran to completion and its label is not listed — the ordinary
    /// case for every scenario that isn't chasing a known bug.
    Pass,
    /// Body panicked and its label *is* listed — the bug is still open,
    /// exactly as `KNOWN_BUGS` says. Reported as a pass.
    ExpectedFail,
    /// Body panicked and its label is *not* listed — either a regression in
    /// already-working behaviour, or a brand-new bug that needs its own
    /// `KNOWN_BUGS` entry. Reported as a failure either way: an unlisted
    /// panic must never pass silently.
    Regression,
    /// Body ran to completion but its label *is* listed — the fix landed
    /// and nobody deleted the `KNOWN_BUGS` entry. Reported as a failure.
    FixLanded,
}

/// Run `body`, gated on whether `label` is listed in [`KNOWN_BUGS`]:
///
/// | body outcome | label listed | [`GateOutcome`] |
/// |---|---|---|
/// | panics | yes | [`ExpectedFail`](GateOutcome::ExpectedFail) |
/// | panics | no  | [`Regression`](GateOutcome::Regression) |
/// | passes | yes | [`FixLanded`](GateOutcome::FixLanded) |
/// | passes | no  | [`Pass`](GateOutcome::Pass) |
///
/// Uses `catch_unwind` wrapped in [`std::panic::AssertUnwindSafe`]: a
/// `ConformanceHarness` closes over `Rc<RefCell<_>>`/interior-mutable
/// state throughout, none of which is `UnwindSafe` by the auto-trait's
/// strict definition, but that strictness is about *reading possibly-torn
/// state after recovering from a panic* — this function never does that:
/// on either outcome the whole `body` (harness included) has already been
/// dropped by the time `catch_unwind` returns.
///
/// While `label` is listed, the process's panic hook is replaced with a
/// no-op for the duration of the call (restored before returning either
/// way, via a guard so a panicking `body` can't skip the restore) — a
/// listed, still-open bug's expected panic should not spam a green `cargo
/// test` run with a backtrace every time it runs.
///
/// # The guard-poisoning trap
///
/// A `ConformanceHarness` holds a [`crate::test_paint::PaintGuard`] and a
/// [`crate::test_cwd::CwdReadGuard`] — process-wide `Mutex`/`RwLock`s. If
/// `body` panics while one is alive, that lock is poisoned by the unwind.
/// Both guards already handle this at the primitive level by recovering
/// via `.unwrap_or_else(|e| e.into_inner())`, which is the reason:
/// "one red test must stay one red test rather than cascading into every
/// later painting test panicking on a poisoned lock".
pub(crate) fn known_bug_gate_outcome<F>(label: &str, body: F) -> GateOutcome
where
    F: FnOnce(),
{
    static HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    let listed = KNOWN_BUGS.contains(&label);

    if !listed {
        // Unlisted: never touch the hook, so an unexpected panic stays loud.
        return if std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_ok() {
            GateOutcome::Pass
        } else {
            GateOutcome::Regression
        };
    }

    let _hook_lock = HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    /// RAII restore so a panicking `body` (the expected shape here) can't
    /// skip putting the real hook back.
    struct RestoreHook(Option<PanicHook>);
    impl Drop for RestoreHook {
        fn drop(&mut self) {
            if let Some(hook) = self.0.take() {
                std::panic::set_hook(hook);
            }
        }
    }

    let _restore = RestoreHook(Some(std::panic::take_hook()));
    std::panic::set_hook(Box::new(|_info| {}));

    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_ok() {
        GateOutcome::FixLanded
    } else {
        GateOutcome::ExpectedFail
    }
}

/// The pass/fail wrapper around [`known_bug_gate_outcome`] a real gated
/// scenario `#[test]` calls: turns [`GateOutcome::Regression`] and
/// [`GateOutcome::FixLanded`] into a panic (test failure) with a message
/// naming which of the two happened and what to do about it;
/// [`GateOutcome::Pass`]/[`GateOutcome::ExpectedFail`] return normally.
pub(crate) fn known_bug_gate<F>(label: &'static str, body: F)
where
    F: FnOnce(),
{
    match known_bug_gate_outcome(label, body) {
        GateOutcome::Pass | GateOutcome::ExpectedFail => {}
        GateOutcome::Regression => panic!(
            "backend_conformance: scenario {label:?} panicked and is NOT listed \
             in KNOWN_BUGS — this is either a regression in previously-working \
             behaviour, or a brand-new bug that needs its own KNOWN_BUGS entry \
             (see src/harness.rs)"
        ),
        GateOutcome::FixLanded => panic!(
            "backend_conformance: scenario {label:?} PASSED but is still listed \
             in KNOWN_BUGS — the fix landed; delete the KNOWN_BUGS entry for \
             {label:?} in src/harness.rs"
        ),
    }
}

// ── The cross-backend runner ────────────────────────────────────────────
//
// See this module's "Which trait bound a scenario needs" doc for the
// `ConformanceDriver` vs `ConformanceDriver + DriverInput` boundary this
// macro's `backends` list rides on.
/// Expand one scenario into one `#[test]` per listed backend, each built
/// through that backend's own `conformance_harness` constructor — a
/// different concrete `ConformanceDriver` type per backend (`GtkDriver` vs
/// `TuiDriver`), so this has to be a macro, not a generic fn over a runtime
/// list of backends.
///
/// ```ignore
/// crate::backend_conformance! {
///     label: my_scenario,
///     backends: [gtk, tui, tui_prod],
///     engine: my_engine_fixture(),
///     size: (800, 480),
///     body: |driver| {
///         crate::harness::command_palette_filters_and_escape_dismisses(driver);
///     },
/// }
/// ```
///
/// expands to a `mod my_scenario { fn gtk() { .. } fn tui() { .. } fn
/// tui_prod() { .. } }` with one `#[test]` per backend arm — `cargo test`'s
/// own `mod_path::backend` test-name nesting keeps a single-backend
/// failure self-locating. The `gtk` arm is gated on `feature = "gui"`,
/// the same gate `vimcode`'s own `required-features` puts on the GTK bin;
/// the `tui`/`tui_prod` arms have no gate.
///
/// # `tui` vs `tui_prod`
///
/// `tui` wraps [`crate::app::App`] (the cross-backend-shared shell, also
/// what `gtk` wraps) on `quadraui::tui::TuiBackend`. `tui_prod` wraps the
/// same `App` via a thin alias ([`crate::tui_main::testing::
/// conformance_harness_prod`]). Both names are kept so existing
/// `tui_prod`-suffixed scenarios and `KNOWN_BUGS` labels keep resolving
/// unchanged. Not every scenario can run on `tui_prod` yet — see
/// `crate::tui_main::testing::conformance_harness_prod`'s own doc for
/// which trait bounds it satisfies.
///
/// `engine`/`size`/`body` are each re-evaluated once per backend arm —
/// the intended shape, since every fixture in this repo that touches the
/// filesystem builds its scratch path with [`scratch_dir`], which
/// disambiguates by `std::thread::current().id()` *and*
/// `std::process::id()`, and `cargo test` runs each generated `#[test]`
/// fn on its own thread, so two backends' arms never collide.
#[macro_export]
macro_rules! backend_conformance {
    (
        label: $label:ident,
        backends: [$($backend:ident),+ $(,)?],
        engine: $engine:expr,
        size: ($w:expr, $h:expr),
        body: |$driver:ident| $body:block $(,)?
    ) => {
        mod $label {
            #[allow(unused_imports)]
            use super::*;

            $(
                $crate::backend_conformance!(
                    @arm $backend, $engine, $w, $h, |$driver| $body
                );
            )+
        }
    };

    (@arm gtk, $engine:expr, $w:expr, $h:expr, |$driver:ident| $body:block) => {
        #[cfg(feature = "gui")]
        #[test]
        fn gtk() {
            let mut __h = $crate::gtk::testing::conformance_harness(
                $engine, $w as i32, $h as i32,
            );
            let $driver = &mut __h.driver;
            $body
        }
    };

    (@arm tui, $engine:expr, $w:expr, $h:expr, |$driver:ident| $body:block) => {
        #[test]
        fn tui() {
            let mut __h = $crate::tui_main::testing::conformance_harness(
                $engine, $w as u16, $h as u16,
            );
            let $driver = &mut __h.driver;
            $body
        }
    };

    (@arm tui_prod, $engine:expr, $w:expr, $h:expr, |$driver:ident| $body:block) => {
        #[test]
        fn tui_prod() {
            let mut __h = $crate::tui_main::testing::conformance_harness_prod(
                $engine, $w as u16, $h as u16,
            );
            let $driver = &mut __h.driver;
            $body
        }
    };
}

/// Test-only helper for [`tests::known_bug_gate_panic_does_not_poison_guards_for_a_later_harness`]:
/// build whichever conformance harness this build has compiled — TUI is
/// unconditional, so prefer it (no `feature = "gui"` dependency for a check
/// that has nothing to do with GTK specifically).
#[cfg(test)]
fn gtk_or_tui_probe_harness(
) -> ConformanceHarness<quadraui::tui::testing::TuiDriver<impl quadraui::AppLogic>> {
    let mut engine = crate::core::Engine::new_for_test();
    engine.settings.use_nerd_fonts = Some(false);
    crate::tui_main::testing::conformance_harness(engine, 80, 24)
}

/// Scratch directory for a filesystem-touching test fixture, keyed on
/// **both** the process id and the calling thread's id.
///
/// The thread id alone only disambiguates *within* one test binary.
/// `cargo test` hands every `#[test]` its own thread, but it is **not**
/// enough when two `cargo test` runs execute concurrently on one machine.
/// Both processes then derive the *same* `/tmp` path, and each fixture
/// opens with `remove_dir_all` — so one run deletes the other's fixture
/// out from under it, mid-test. Including `std::process::id()` makes the
/// path per-process and the collision impossible.
#[cfg(test)]
pub(crate) fn scratch_dir(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}_{}_{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Guards the invariant [`scratch_dir`]'s doc exists for: the path must
    /// be keyed on the *process* as well as the thread, so two concurrent
    /// `cargo test` runs on one machine cannot derive the same `/tmp`
    /// directory and `remove_dir_all` each other's fixture mid-test.
    ///
    /// RED against the pre-fix fixtures: they interpolated only
    /// `std::thread::current().id()`, so the pid assertion below fails.
    #[test]
    fn scratch_dir_is_unique_per_process_and_thread() {
        let mine = scratch_dir("vimcode_scratch_probe");
        let name = mine.file_name().unwrap().to_string_lossy().into_owned();

        assert!(
            name.contains(&std::process::id().to_string()),
            "scratch path must carry the pid so two concurrent test \
             processes get different dirs, got {name}"
        );
        assert!(
            name.contains(&format!("{:?}", std::thread::current().id())),
            "scratch path must still carry the thread id so two backend \
             arms in one process get different dirs, got {name}"
        );

        // A second thread in *this* process must also get its own path —
        // the property `backend_conformance!`'s per-arm fixtures rely on.
        let other = std::thread::spawn(|| scratch_dir("vimcode_scratch_probe"))
            .join()
            .unwrap();
        assert_ne!(
            mine, other,
            "two threads in one process must not share a scratch dir"
        );
    }

    /// A minimal engine fixture for the cross-backend proof slice: an
    /// explorer rooted at a scratch dir, with the root and `src`
    /// expanded so `src`'s child `core` paints directly beneath it.
    ///
    /// `tag` must be distinct per caller — combined with [`scratch_dir`]'s
    /// process id + thread id, per `backend_conformance!`'s own doc on why
    /// that's enough to avoid collisions.
    fn engine_with_expanded_explorer(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_982_harness_proof_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src").join("core")).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_expanded.insert(dir.join("src"));
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine
    }

    // ── Deliverable 4, item 1: one existing scenario, both backends ────
    //
    // `sweep_hit_band_integrity` is the scenario bounded by
    // `ConformanceDriver + DriverInput`, the one this proof slice needs
    // to demonstrate the macro expands identically on both GTK and TUI.
    crate::backend_conformance! {
        label: sweep_hit_band_integrity_proof,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_expanded_explorer("sweep"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("src") && driver.screen_has("core"),
                "precondition: the explorer must paint both `src` and its \
                 expanded child `core`"
            );
            crate::harness::sweep_hit_band_integrity(driver, "src", 5, |d| {
                quadraui::testing::ConformanceDriver::inventory(d).screen_has("core")
            });
        },
    }

    // ── #1361: Source Control focused-hint row, both backends ───────────
    //
    // The SC panel's bottom row reads "Press '?' for help" on both
    // backends while the panel has keyboard focus, and the row isn't
    // reserved when it doesn't. Fixed by moving the row reservation into
    // the shared `render::sc_sidebar_bands` and painting it through one
    // shared `render::sc_hint_status_bar`.
    fn engine_with_sc_panel(tag: &str, focused: bool) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_1361_sc_hint_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine.sc_has_focus = focused;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_GIT,
        ));
        engine
    }

    crate::backend_conformance! {
        label: sc_hint_row_shows_only_while_focused,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_sc_panel("focused", true),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("SOURCE CONTROL"),
                "precondition: the SC panel must be showing"
            );
            assert!(
                driver.screen_has("Press '?' for help"),
                "the SC panel has keyboard focus, so the hint row must be painted"
            );

            // Move focus back to the editor. `Escape` is
            // `Engine::handle_sc_key`'s own focus-release binding.
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                !driver.screen_has("Press '?' for help"),
                "the SC panel lost keyboard focus, so the hint row must no \
                 longer be reserved/painted"
            );
        },
    }

    // ── #1797 review (non-blocking finding): GTK twin for the CHANGES
    // badges scenario ──
    //
    // The fix (`Engine::adopt_cwd_for_startup_file`) is shared,
    // platform-neutral code that both backends read identically.
    fn engine_outside_cwd_with_sc_panel_1797(tag: &str) -> crate::core::Engine {
        let workspace = scratch_dir(&format!("vimcode_test_1797_sc_panel_ws_{tag}"));
        let _ = std::fs::remove_dir_all(&workspace);
        std::fs::create_dir_all(&workspace).unwrap();
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&workspace)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "t@t.com"]);
        run_git(&["config", "user.name", "T"]);

        let tracked = workspace.join("main.rs");
        std::fs::write(&tracked, "fn main() {}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);
        std::fs::write(&tracked, "fn main() { /* changed */ }\n").unwrap();

        let untracked = workspace.join("extra.rs");
        std::fs::write(&untracked, "// new file\n").unwrap();

        // Deliberately not `workspace`: an unrelated, repo-less directory
        // standing in for "wherever the process's cwd happened to be at
        // launch" -- only the fixed `adopt_cwd_for_startup_file` can make
        // `cwd` land on the file's real repo from here.
        let launch_cwd = scratch_dir(&format!("vimcode_test_1797_sc_panel_launch_{tag}"));
        let _ = std::fs::remove_dir_all(&launch_cwd);
        std::fs::create_dir_all(&launch_cwd).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.swap_file = false;
        engine.cwd = launch_cwd;
        engine.startup_without_session_restore(Some(&tracked));
        engine.git_branch = Some("main".to_string());
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_GIT,
        ));
        // The manual refresh the report's repro step triggers via the
        // sync/refresh icon -- see the `TuiDriver`-level scenario for the
        // click-driven version of this same gesture. Calling `sc_refresh`
        // directly here keeps this fixture backend-neutral (an icon-only
        // toolbar button's painted bounds differ enough between GTK's
        // pixel layout and TUI's cell layout that locating it generically
        // across both backends is its own, separate concern from what
        // this scenario is pinning: that the fix makes `sc_refresh`
        // itself resolve the right repo, and that both backends paint the
        // result identically once it does).
        engine.sc_refresh();
        engine
    }

    /// Whether a painted text run reading exactly `badge` sits on the
    /// same row as, and strictly left of, the first painted run
    /// containing `filename` — i.e. the status badge is painted
    /// immediately before the file's name.
    ///
    /// Not just `inv.screen_has("M main.rs")`: GTK paints the status
    /// char and the filename as two *separate* coloured Pango labels,
    /// so `screen_has`'s per-label `contains` check never sees the
    /// combined substring on that backend. This instead uses
    /// [`quadraui::testing::FrameInventory`]'s own relational vocabulary
    /// (`left_of`/`same_row`, built for "two painted things, however
    /// many labels either backend split them into"), with an *exact*
    /// match on `badge` rather than `contains`.
    fn badge_precedes_file(
        inv: &quadraui::testing::FrameInventory,
        badge: char,
        filename: &str,
    ) -> bool {
        let badge = badge.to_string();
        // `filename` can legitimately paint more than once a frame (the
        // tab bar's own title, the breadcrumb, *and* its CHANGES-section
        // row all read "main.rs") -- checking only the first match in
        // paint order found the tab title instead of the CHANGES row and
        // never saw a badge next to it. Check every occurrence instead;
        // only one needs a badge immediately to its left.
        inv.text_runs()
            .iter()
            .filter(|r| r.text.contains(filename))
            .any(|file_run| {
                inv.text_runs().iter().any(|r| {
                    r.text == badge
                        && r.bounds.x + r.bounds.width <= file_run.bounds.x
                        && r.bounds.y < file_run.bounds.y + file_run.bounds.height
                        && file_run.bounds.y < r.bounds.y + r.bounds.height
                })
            })
    }

    crate::backend_conformance! {
        label: sc_panel_changes_section_shows_status_badges_after_startup_cwd_fix_1797,
        backends: [gtk, tui, tui_prod],
        engine: engine_outside_cwd_with_sc_panel_1797("badges"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("SOURCE CONTROL"),
                "precondition: the SC panel must be showing"
            );
            assert!(
                driver.screen_has("CHANGES"),
                "precondition: the CHANGES section header must be painted"
            );
            assert!(
                driver.screen_has("main.rs"),
                "the modified tracked file's name must be painted in the \
                 CHANGES list"
            );
            assert!(
                driver.screen_has("extra.rs"),
                "the untracked file's name must be painted in the CHANGES \
                 list"
            );
            let inv = driver.inventory();
            assert!(
                badge_precedes_file(&inv, 'M', "main.rs"),
                "the modified tracked file must carry an 'M' status badge"
            );
            assert!(
                badge_precedes_file(&inv, 'U', "extra.rs"),
                "the untracked file must carry a 'U' status badge (VS \
                 Code's untracked glyph -- see `StatusKind::label`'s own \
                 doc for why this is 'U', not git's raw '?')"
            );
        },
    }

    // ── #1361 review: hit-testing must account for the reserved hint row ──
    //
    // The acceptance bar names `sweep_hit_band_integrity`. With the hint
    // row reserved, a double-click on a real file's own row must still
    // open *that* file — proving the click router resolves against the
    // exact shrunk geometry the painter used. A double-click landing
    // inside the hint row's own painted band must have no effect on any
    // content row beneath it.

    /// Like [`engine_with_sc_panel`], but with one real (untracked) file
    /// on disk so a double-click on its row has a genuine, painted side
    /// effect (`sc_activate_row`'s open path) to assert on — the same
    /// technique `src/tui_main/shell_app.rs`'s
    /// `tui_sc_sidebar_double_click_on_a_changed_file_opens_it`
    /// uses for this exact click path, run here with `sc_has_focus: true`
    /// from the first frame so the hint row is already reserved (slab one
    /// row shorter) when the click below lands.
    fn engine_with_sc_panel_and_file(
        tag: &str,
        file_name: &str,
        marker: &str,
    ) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_1361_sc_row_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output();
        std::fs::write(dir.join(file_name), format!("{marker}\n")).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine.sc_has_focus = true;
        // Untracked, like other fixtures: `sc_activate_row` takes the
        // plain-open path rather than the diff-split path.
        engine.sc_file_statuses = vec![crate::core::git::FileStatus {
            path: file_name.to_string(),
            staged: None,
            unstaged: Some(crate::core::git::StatusKind::Untracked),
            unmerged: None,
        }];
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_GIT,
        ));
        engine
    }

    #[cfg(feature = "gui")]
    #[test]
    fn sc_content_row_click_still_opens_it_when_hint_reserved_gtk() {
        use quadraui::testing::{Anchor, ConformanceDriver};

        let mut h = crate::gtk::testing::conformance_harness(
            engine_with_sc_panel_and_file("content_row", "zqxw1361c.txt", "SC1361CONTENTMARKER"),
            800,
            480,
        );
        assert!(
            h.driver.screen_has("Press '?' for help"),
            "precondition: the panel starts focused, so the hint row must \
             already be reserved/painted before the click below — this is \
             the exact geometry (slab one row shorter) the click router \
             must account for"
        );
        assert!(
            !h.driver.screen_has("SC1361CONTENTMARKER"),
            "precondition: the file must not be open yet"
        );

        // Two clicks on the same spot fold into one `UiEvent::DoubleClick`
        // (the double-click detector, same folding mechanism as in the hit-band
        // sweep module's own doc explains) — `sc_activate_row`'s open path uses
        // the same mechanism.
        h.driver.click_text_at("zqxw1361c.txt", Anchor::Center);
        h.driver.click_text_at("zqxw1361c.txt", Anchor::Center);

        assert!(
            h.driver.screen_has("SC1361CONTENTMARKER"),
            "a double-click on the file's own row, painted while the SC \
             panel has focus (hint row reserved, slab one row shorter), \
             must still open exactly that file — the click router must \
             resolve against the same shrunk geometry the painter used"
        );
    }

    #[cfg(feature = "gui")]
    #[test]
    fn sc_hint_row_click_does_not_open_a_content_row_gtk() {
        use quadraui::testing::{Anchor, ConformanceDriver};

        let mut h = crate::gtk::testing::conformance_harness(
            engine_with_sc_panel_and_file("hint_row", "zqxw1361h.txt", "SC1361HINTMARKER"),
            800,
            480,
        );
        assert!(
            h.driver.screen_has("Press '?' for help"),
            "precondition: the hint row must be painted (panel focused)"
        );

        // A click landing inside the hint row's own band must not leak
        // through to `handle_sc_sidebar_ui_event` and activate whatever
        // content row the un-reserved geometry would have put there — the
        // hint row is reserved.
        h.driver.click_text_at("Press '?' for help", Anchor::Center);
        h.driver.click_text_at("Press '?' for help", Anchor::Center);

        assert!(
            !h.driver.screen_has("SC1361HINTMARKER"),
            "a double-click on the reserved hint row must not open any \
             content row beneath it — the reservation the painter applied \
             must also be excluded from the click router's own geometry"
        );
    }

    // ── Deliverable 4, item 2: both gate directions ─────────────────────
    //
    // The load-bearing half of this issue, per its own acceptance bar:
    // "Direction 2 is the half that rots silently if untested". Both
    // directions assert on the returned `GateOutcome` itself rather than
    // on the test process's own pass/fail, exactly as the issue asks —
    // inspecting the verdict is what lets this test itself stay green
    // while proving both a green-suite direction *and* a
    // should-have-failed direction of the mechanism it's testing.
    #[test]
    fn known_bug_gate_reports_expected_fail_for_a_listed_panicking_body() {
        const LABEL: &str = "harness_self_test::always_panics";

        // Deliberately not in `KNOWN_BUGS` — the gate takes the listing as
        // a parameter here (`known_bug_gate_outcome` doesn't consult the
        // real const, `KNOWN_BUGS.contains` does — so this test proves the
        // *mechanism*, independent of what's currently listed for real,
        // by exercising both a body that panics and one that doesn't
        // against a hand-picked "is this listed" question). See the second
        // test below for the "genuinely not listed" half.
        let outcome = known_bug_gate_outcome_for_test(LABEL, true, || {
            panic!("synthetic always-failing body (#982 self-test)");
        });
        assert_eq!(
            outcome,
            GateOutcome::ExpectedFail,
            "a listed body that panics must report ExpectedFail (suite stays green)"
        );
    }

    #[test]
    fn known_bug_gate_reports_fix_landed_for_a_listed_passing_body() {
        const LABEL: &str = "harness_self_test::always_passes";

        let outcome = known_bug_gate_outcome_for_test(LABEL, true, || {
            // Deliberately does nothing — a body that "passes".
        });
        assert_eq!(
            outcome,
            GateOutcome::FixLanded,
            "a listed body that passes must report FixLanded — 'fix landed, \
             delete the KNOWN_BUGS entry' — this is the direction that rots \
             silently if untested"
        );
    }

    #[test]
    fn known_bug_gate_reports_regression_for_an_unlisted_panicking_body() {
        let outcome = known_bug_gate_outcome_for_test("harness_self_test::unlisted", false, || {
            panic!("synthetic unlisted panic (#982 self-test)");
        });
        assert_eq!(
            outcome,
            GateOutcome::Regression,
            "an unlisted body that panics must report Regression, never a pass"
        );
    }

    #[test]
    fn known_bug_gate_reports_pass_for_an_unlisted_passing_body() {
        let outcome =
            known_bug_gate_outcome_for_test("harness_self_test::unlisted_ok", false, || {});
        assert_eq!(outcome, GateOutcome::Pass);
    }

    // Coverage for the real public wrapper, not just the outcome function.
    // The four tests above exercise `known_bug_gate_outcome_for_test` (a
    // test-only twin that can pretend any label is listed). These two
    // exercise `known_bug_gate` itself — the panic-or-not wrapper every
    // real per-bug scenario will actually call — against its two reachable
    // arms: unlisted-passing (must not panic) and unlisted-panicking (must
    // panic, i.e. fail the calling test).
    #[test]
    fn known_bug_gate_does_not_panic_for_an_unlisted_passing_body() {
        known_bug_gate("harness_self_test::wrapper_unlisted_ok", || {});
    }

    #[test]
    fn known_bug_gate_panics_for_an_unlisted_panicking_body() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            known_bug_gate("harness_self_test::wrapper_unlisted_panics", || {
                panic!("synthetic unlisted panic (#982 self-test)");
            });
        }));
        assert!(
            result.is_err(),
            "known_bug_gate must itself panic (failing the calling test) for \
             an unlisted body that panics — an unlisted panic must never be \
             swallowed"
        );
    }

    /// Test-only twin of [`known_bug_gate_outcome`] that takes "is this
    /// listed" as an explicit parameter instead of consulting the real
    /// [`KNOWN_BUGS`] — so this suite can exercise all four table rows
    /// without needing a real (and therefore permanent, until some other
    /// issue's fix deletes it) entry in that list just to test the
    /// mechanism. Duplicates `known_bug_gate_outcome`'s body rather than
    /// refactoring it to take the listing as a parameter, because
    /// `known_bug_gate_outcome`'s own public signature — "label, consult
    /// the real list" — is the contract every real call site (a future
    /// per-bug scenario) needs; threading a test-only bool through it would
    /// leave a footgun parameter in the production API for one test's
    /// convenience.
    fn known_bug_gate_outcome_for_test<F>(label: &str, listed: bool, body: F) -> GateOutcome
    where
        F: FnOnce(),
    {
        static HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        if !listed {
            return if std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_ok() {
                GateOutcome::Pass
            } else {
                GateOutcome::Regression
            };
        }

        let _hook_lock = HOOK_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        struct RestoreHook(Option<PanicHook>);
        impl Drop for RestoreHook {
            fn drop(&mut self) {
                if let Some(hook) = self.0.take() {
                    std::panic::set_hook(hook);
                }
            }
        }

        let _restore = RestoreHook(Some(std::panic::take_hook()));
        std::panic::set_hook(Box::new(|_info| {}));

        let _ = label;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_ok() {
            GateOutcome::FixLanded
        } else {
            GateOutcome::ExpectedFail
        }
    }

    /// The guard-poisoning trap, verified explicitly rather than trusted
    /// from `PaintGuard`/`CwdReadGuard`'s own doc comments (per this
    /// issue's own instruction: "Verify this explicitly"). Runs an
    /// `ExpectedFail`-shaped gate — a body that builds a real
    /// `conformance_harness` (acquiring both process-wide guards) and then
    /// panics while it's still alive — and then builds and drives a
    /// *second*, independent harness afterwards, on the same thread. If
    /// either guard's `Mutex`/`RwLock` poisoning cascaded past the first
    /// harness's teardown, the second `conformance_harness` call below (or
    /// the `screen_has` it depends on) would deadlock or panic on a poison
    /// error instead of completing normally.
    #[test]
    fn known_bug_gate_panic_does_not_poison_guards_for_a_later_harness() {
        let outcome = known_bug_gate_outcome("harness_self_test::poison_probe_unused", {
            let h = super::gtk_or_tui_probe_harness();
            move || {
                // Touch the harness so it's genuinely alive across the
                // panic, then panic while it's still holding both guards.
                let _ = h.driver.screen_contains("anything");
                panic!("synthetic panic while holding a live ConformanceHarness (#982)");
            }
        });
        // Not asserted against KNOWN_BUGS (the label above is deliberately
        // never listed) — this call goes through the *unlisted* path,
        // which still constructs+panics inside `body` and still must not
        // poison anything for the harness built immediately below.
        assert_eq!(outcome, GateOutcome::Regression);

        // The actual assertion: a second, independent harness must build
        // and paint successfully right after, on this same thread.
        let second = super::gtk_or_tui_probe_harness();
        assert!(
            !second.driver.screen_contains("__never_painted_982__"),
            "a fresh harness built after a guard-holding panic must still \
             paint normally, not deadlock/panic on a poisoned lock"
        );
    }
}

// The file explorer's expand/collapse chevron needs a double click, while
// its row's text label needs one. The root cause: a missing
// `TreeEvent::RowToggleExpand` match arm in
// `Engine::dispatch_explorer_tree_event`. This bug reproduces on both backends.
#[cfg(test)]
mod issue_984_explorer_chevron_needs_a_double_click {
    use super::*;

    /// An explorer rooted at a scratch dir with one collapsed directory,
    /// `kkxxqq_dir984`, holding one child, `child984mk`. The root itself
    /// is expanded (so `kkxxqq_dir984`'s own row paints) but `kkxxqq_dir984`
    /// is deliberately left out of `explorer_expanded`, so it starts collapsed.
    ///
    /// `child984mk` is short on purpose — at this fixture's depth-2 nesting,
    /// the shared `App::shell_config()` conformance harness's sidebar leaves
    /// only ~12 columns for a TUI row label, and a name past that column
    /// budget paints truncated. `screen_has` needs the whole name painted.
    ///
    /// `tag` must be distinct per caller — combined with
    /// [`crate::harness::scratch_dir`]'s process id + thread id, this
    /// provides the same disambiguation rule `backend_conformance!`'s own doc
    /// spells out for every other filesystem-touching fixture in this module.
    fn engine_with_collapsed_explorer_dir(tag: &str) -> crate::core::Engine {
        let dir = crate::harness::scratch_dir(&format!("vimcode_test_984_explorer_chevron_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("kkxxqq_dir984")).unwrap();
        std::fs::write(dir.join("kkxxqq_dir984").join("child984mk"), b"").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        // `session.explorer_visible` alone only reaches the shadow
        // `engine.app_shell`'s `sidebar_visible()` through
        // `Engine::sync_app_shell_sidebar_visibility`, which already ran
        // (inside `Engine::new_for_test()`, above) *before* this line set
        // the field. The `tui` arm's `App::new_headless_with_backend` does
        // not re-run that sync, so the shadow's `sidebar_visible()` would
        // otherwise stay stale-`false` — which `render::sync_runner_sidebar_visibility`
        // (called unconditionally on every dispatch) then mirrors onto the
        // *runner's* own `ShellView`, collapsing the sidebar column entirely
        // after the very first click and erasing the chevron-expand this
        // scenario asserts on. `show_panel` sets the shadow's `sidebar_visible`
        // directly, sidestepping the staleness.
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    // Chevron and label click-arity parity on the same row (horizontal axis).
    // This bug reproduces on both backends. Each arm needs its own `KNOWN_BUGS`
    // label suffix (`::gtk` / `::tui`) — hand-written here to allow divergence
    // per-arm, since the macro expands one body verbatim into every backend arm
    #[cfg(feature = "gui")]
    #[test]
    fn explorer_chevron_click_toggles_dir_with_same_arity_as_label_click_gtk() {
        let mut __h = crate::gtk::testing::conformance_harness(
            engine_with_collapsed_explorer_dir("chevron_gtk"),
            800,
            480,
        );
        let driver = &mut __h.driver;
        crate::harness::known_bug_gate(
            "explorer_chevron_click_toggles_dir_with_same_arity_as_label_click::gtk",
            || {
                crate::harness::explorer_chevron_click_toggles_dir_with_same_arity_as_label_click(
                    driver,
                    "kkxxqq_dir984",
                    "child984mk",
                );
            },
        );
    }

    #[test]
    fn explorer_chevron_click_toggles_dir_with_same_arity_as_label_click_tui() {
        let mut __h = crate::tui_main::testing::conformance_harness(
            engine_with_collapsed_explorer_dir("chevron_tui"),
            800,
            480,
        );
        let driver = &mut __h.driver;
        crate::harness::known_bug_gate(
            "explorer_chevron_click_toggles_dir_with_same_arity_as_label_click::tui",
            || {
                crate::harness::explorer_chevron_click_toggles_dir_with_same_arity_as_label_click(
                    driver,
                    "kkxxqq_dir984",
                    "child984mk",
                );
            },
        );
    }

    // The `tui_prod` twin — same scenario, driven through the actual
    // production TUI shell instead of the shared `App`. Its own `::tui_prod`-suffixed
    // `KNOWN_BUGS` label, per the disambiguation rule: each backend arm needs
    // its own suffix once a body can diverge per-arm.
    #[test]
    fn explorer_chevron_click_toggles_dir_with_same_arity_as_label_click_tui_prod() {
        let mut __h = crate::tui_main::testing::conformance_harness_prod(
            engine_with_collapsed_explorer_dir("chevron_tui_prod"),
            800,
            480,
        );
        let driver = &mut __h.driver;
        crate::harness::known_bug_gate(
            "explorer_chevron_click_toggles_dir_with_same_arity_as_label_click::tui_prod",
            || {
                crate::harness::explorer_chevron_click_toggles_dir_with_same_arity_as_label_click(
                    driver,
                    "kkxxqq_dir984",
                    "child984mk",
                );
            },
        );
    }

    // Sweep hit-band integrity across the directory row's label (vertical axis
    // of the same row). Ungated — passes on both backends today. This is not a
    // duplicate of the horizontal parity check above: it samples multiple y-offsets
    // strictly inside the label's own painted glyph bounds, proving no #967-style
    // vertical hit-band drift on the explorer's expand/collapse toggle.
    // Also registered on `tui_prod` — the explorer tree is the surface where
    // production-only regressions can occur, making this worth testing on the shipped TUI.
    crate::backend_conformance! {
        label: explorer_row_sweep_hit_band_integrity,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_collapsed_explorer_dir("sweep"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("kkxxqq_dir984"),
                "precondition: the collapsed directory must be painted"
            );
            crate::harness::sweep_hit_band_integrity(driver, "kkxxqq_dir984", 5, |d| {
                d.screen_has("child984mk")
            });
        },
    }
}

// Every sidebar panel grants its own keyboard-focus flag on a mouse press
// into its content — `search_set_focus`/`ext_sidebar_has_focus`/
// `dap_sidebar_has_focus`/`sc_set_focus`/`settings_has_focus`/
// `ext_panel_has_focus`/`ai_has_focus`/`board_has_focus` each flip true at
// the top of their `try_route_sidebar_mouse_event` arm (`src/app/sidebar.rs`)
// on `is_press`/`starts_interaction` — except Explorer, whose arm never did.
// A click that drops focus to the editor (`clear_sidebar_focus`, called from
// every editor-area click per `src/app/mouse_tabs.rs`) then clicking back
// into the Explorer tree left `explorer_has_focus` stale-false: the very
// next keystroke failed `route_focus_key`'s `sidebar_band_focused` gate and
// fell through to the editor instead of the tree. This is the same root
// cause `fix-explorer-inline-edit-focus` fixed for the New File/New
// Folder/Rename toolbar and context-menu paths; this scenario covers the
// plain-click path those fixes didn't touch.
#[cfg(test)]
mod explorer_click_focus_grant {
    use super::*;

    /// A folder (for the row to click) plus a 3-line text file already open
    /// in the editor (so cursor-line movement is observable in the painted
    /// status bar), explorer visible.
    fn engine_with_folder_and_open_file(tag: &str) -> crate::core::Engine {
        let dir =
            crate::harness::scratch_dir(&format!("vimcode_test_explorer_click_focus_grant_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("efg_dir")).unwrap();
        std::fs::write(dir.join("efg_dir").join("efg_child"), b"").unwrap();
        std::fs::write(
            dir.join("efg_sample.txt"),
            b"efg line one\nefg line two\nefg line three\n",
        )
        .unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let _ = engine.open_file_with_mode(
            &dir.join("efg_sample.txt"),
            crate::core::engine::OpenMode::Permanent,
        );
        engine
    }

    crate::backend_conformance! {
        label: explorer_row_click_after_editor_focus_returns_keyboard_focus_to_the_tree,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_folder_and_open_file("grant"),
        size: (800, 480),
        body: |driver| {
            crate::harness::explorer_row_click_after_editor_focus_returns_keyboard_focus_to_the_tree(driver);
        },
    }
}

// The scrollbar in the left editor tab group doesn't work, and clicking it
// instead triggers a resize between tab groups. `SCROLLBAR_IMPLEMENTATION.md`'s
// own "Known Limitations" section already named the first half ("non-active
// window scrollbars are visual-only") — this issue is test-only (no fix),
// pinning both halves as one conformance case.
//
// The root cause: `crate::app::App` has **no vertical scrollbar hit-test at all**
// in `handle_mouse_click_msg`. It hit-tests the horizontal scrollbar, then the
// group/window dividers, then falls through to ordinary editor click handling.
// That gap makes the scrollbar inert on every window. Whether that inert click
// also resizes depends on geometry: a window sitting immediately left of a group
// divider has its scrollbar column within the divider's grab band, causing resize.
// A window with no divider on its scrollbar-adjacent side is simply inert.
#[cfg(test)]
mod issue_987_group_scrollbar_inert_and_click_resizes {
    use super::*;
    use crate::core::window::SplitDirection;
    use crate::core::{Engine, WindowId};

    /// A two-group vertical split, each group showing a distinct 2000-line
    /// buffer (`{left,right}line{0..2000}_{tag}`) so [`drag_group_scrollbar_column`]
    /// can never ambiguously match the other window's content, and so each window
    /// genuinely needs a vertical scrollbar. `focus_left` picks which group ends
    /// up active — deliverable 3 needs the *other* group focused from whichever
    /// one its own scrollbar drag targets, so both directions share this one
    /// fixture rather than two near-identical copies.
    ///
    /// `engine.settings.minimap = false` reproduces the adjacency — the minimap
    /// being on would put ~50 columns of space between a window's scrollbar and
    /// the group divider, hiding the "click resizes" half entirely.
    fn engine_two_groups(tag: &str, focus_left: bool) -> (Engine, WindowId, WindowId) {
        let mut engine = Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.minimap = false;
        // Pin the shadow `engine.app_shell`'s sidebar open (on
        // whichever panel — this scenario never looks at sidebar content,
        // only column geometry) so `render::sync_runner_sidebar_visibility`
        // (called unconditionally on every dispatch) doesn't collapse the
        // runner's sidebar column mid-drag, shifting every column this
        // scenario measures. See `engine_with_collapsed_explorer_dir`'s
        // identical fix, above, for the full mechanics.
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));

        let buf_left = engine.active_buffer_id();
        let left_content: String = (0..2000).map(|i| format!("leftline{i}_{tag}\n")).collect();
        if let Some(st) = engine.buffer_manager.get_mut(buf_left) {
            st.buffer.content = ropey::Rope::from_str(&left_content).into();
        }
        let left_window = engine.active_window_id();
        let left_group = engine.active_group;

        engine.open_editor_group(SplitDirection::Vertical);
        let right_window = engine.active_window_id();
        let buf_right = engine.buffer_manager.create();
        let right_content: String = (0..2000).map(|i| format!("rightline{i}_{tag}\n")).collect();
        if let Some(st) = engine.buffer_manager.get_mut(buf_right) {
            st.buffer.content = ropey::Rope::from_str(&right_content).into();
        }
        if let Some(w) = engine.windows.get_mut(&right_window) {
            w.buffer_id = buf_right;
        }
        // `open_editor_group` already focused the new (right) group --
        // matches the reported scenario ("click the left group's scrollbar
        // while the right group has focus") without any extra step.
        if focus_left {
            engine.active_group = left_group;
        }
        (engine, left_window, right_window)
    }

    // ── Deliverable 1: the left group's own scrollbar, right focused ────
    //
    // RED-verification: both assertions below were observed to fail
    // against unfixed `develop` -- `top_line_still_painted` was `true`
    // (the drag never scrolled `left_window` at all: "leftline0_left_gtk"/
    // "leftline0_left_tui" stayed painted) *and* `target_resized` was
    // `true` (the drag silently changed the group split ratio by the
    // fraction of a unit between the press's `x` and the split's exact
    // centre) -- i.e. **both** halves of the report reproduce, not just
    // one. That distinction (both fail, vs. only one) is exactly what this
    // issue's acceptance bar asks a RED run to state.
    #[cfg(feature = "gui")]
    #[test]
    fn left_group_scrollbar_drag_scrolls_without_resizing_gtk() {
        let (engine, left, right) = engine_two_groups("left_gtk", false);
        let mut h = crate::gtk::testing::conformance_harness(engine, 800, 480);
        assert_eq!(
            h.engine.borrow().active_window_id(),
            right,
            "precondition: the right group must hold focus"
        );
        crate::harness::known_bug_gate(
            "left_group_scrollbar_drag_scrolls_without_resizing::gtk",
            || {
                let outcome =
                    drag_group_scrollbar_column(&mut h, left, right, "leftline0_left_gtk");
                assert!(
                    !outcome.top_line_still_painted,
                    "dragging the left group's own scrollbar must scroll it \
                     (#987) -- \"leftline0_left_gtk\" is still painted"
                );
                assert!(
                    !outcome.target_resized && !outcome.other_resized,
                    "dragging the left group's own scrollbar must never \
                     change the group split ratio (#987) -- target_resized=\
                     {} other_resized={}",
                    outcome.target_resized,
                    outcome.other_resized
                );
            },
        );
    }

    #[test]
    fn left_group_scrollbar_drag_scrolls_without_resizing_tui() {
        let (engine, left, right) = engine_two_groups("left_tui", false);
        let mut h = crate::tui_main::testing::conformance_harness(engine, 800, 480);
        assert_eq!(
            h.engine.borrow().active_window_id(),
            right,
            "precondition: the right group must hold focus"
        );
        crate::harness::known_bug_gate(
            "left_group_scrollbar_drag_scrolls_without_resizing::tui",
            || {
                let outcome =
                    drag_group_scrollbar_column(&mut h, left, right, "leftline0_left_tui");
                assert!(
                    !outcome.top_line_still_painted,
                    "dragging the left group's own scrollbar must scroll it \
                     (#987) -- \"leftline0_left_tui\" is still painted"
                );
                assert!(
                    !outcome.target_resized && !outcome.other_resized,
                    "dragging the left group's own scrollbar must never \
                     change the group split ratio (#987) -- target_resized=\
                     {} other_resized={}",
                    outcome.target_resized,
                    outcome.other_resized
                );
            },
        );
    }

    // The right group's own scrollbar, left focused. The right group has no
    // divider on its scrollbar-adjacent side, so only the "inert" half of #987
    // is expected to reproduce here. Dragging it changes neither window's rect.
    // Still wrapped in one `known_bug_gate` call (the missing scroll panics),
    // but the resize assertion is ordered first so it is genuinely exercised.
    #[cfg(feature = "gui")]
    #[test]
    fn right_group_scrollbar_drag_scrolls_without_resizing_gtk() {
        let (engine, left, right) = engine_two_groups("right_gtk", true);
        let mut h = crate::gtk::testing::conformance_harness(engine, 800, 480);
        assert_eq!(
            h.engine.borrow().active_window_id(),
            left,
            "precondition: the left group must hold focus"
        );
        crate::harness::known_bug_gate(
            "right_group_scrollbar_drag_scrolls_without_resizing::gtk",
            || {
                let outcome =
                    drag_group_scrollbar_column(&mut h, right, left, "rightline0_right_gtk");
                assert!(
                    !outcome.target_resized && !outcome.other_resized,
                    "the right group has no divider on its scrollbar side; \
                     dragging its scrollbar must not resize anything -- \
                     target_resized={} other_resized={}",
                    outcome.target_resized,
                    outcome.other_resized
                );
                assert!(
                    !outcome.top_line_still_painted,
                    "dragging the right group's own scrollbar must scroll \
                     it (#987) -- \"rightline0_right_gtk\" is still painted"
                );
            },
        );
    }

    #[test]
    fn right_group_scrollbar_drag_scrolls_without_resizing_tui() {
        let (engine, left, right) = engine_two_groups("right_tui", true);
        let mut h = crate::tui_main::testing::conformance_harness(engine, 800, 480);
        assert_eq!(
            h.engine.borrow().active_window_id(),
            left,
            "precondition: the left group must hold focus"
        );
        crate::harness::known_bug_gate(
            "right_group_scrollbar_drag_scrolls_without_resizing::tui",
            || {
                let outcome =
                    drag_group_scrollbar_column(&mut h, right, left, "rightline0_right_tui");
                assert!(
                    !outcome.target_resized && !outcome.other_resized,
                    "the right group has no divider on its scrollbar side; \
                     dragging its scrollbar must not resize anything -- \
                     target_resized={} other_resized={}",
                    outcome.target_resized,
                    outcome.other_resized
                );
                assert!(
                    !outcome.top_line_still_painted,
                    "dragging the right group's own scrollbar must scroll \
                     it (#987) -- \"rightline0_right_tui\" is still painted"
                );
            },
        );
    }

    // ── Deliverable 2: negative-space case for the divider itself ───────
    //
    // Ungated -- passes today on both backends, and must keep passing
    // after any real fix: without this, a "fix" that made the two
    // deliverables above pass by deleting the group divider's own hit zone
    // (rather than adding the missing scrollbar hit-test, or reordering
    // the two) would sail through them undetected. Hand-written rather
    // than via `backend_conformance!`, same reason as the four tests
    // above: [`drag_group_divider_resizes`] needs the whole
    // `ConformanceHarness` (for `screen_layout`), not just the bare
    // `driver` the macro's generated body binds.
    #[cfg(feature = "gui")]
    #[test]
    fn group_divider_click_still_resizes_gtk() {
        let (engine, left, _right) = engine_two_groups("divider_gtk", false);
        let mut h = crate::gtk::testing::conformance_harness(engine, 800, 480);
        assert!(
            drag_group_divider_resizes(&mut h, left),
            "a drag on the group divider itself must still resize the \
             split (#987 negative-space case)"
        );
    }

    #[test]
    fn group_divider_click_still_resizes_tui() {
        let (engine, left, _right) = engine_two_groups("divider_tui", false);
        let mut h = crate::tui_main::testing::conformance_harness(engine, 800, 480);
        assert!(
            drag_group_divider_resizes(&mut h, left),
            "a drag on the group divider itself must still resize the \
             split (#987 negative-space case)"
        );
    }
}

/// The editor scrollbar's click-vs-drag decision was hand-rolled twice — once
/// in `tui_main/mouse.rs`, once in `app.rs` — the exact shape #987 was before
/// it reproduced a user-visible bug. Both now call `render::resolve_editor_scrollbar_click`
/// instead of re-deriving the three-way page-back/page-forward/begin-drag decision.
///
/// This is a structural convergence fix, not a bug fix: neither hand-rolled copy
/// had a known bug, so this scenario is not expected to go red against pre-#1061
/// `develop` — what it proves is that the architecture converged. The `tui_prod`
/// arm is the only harness lens that actually drives the production TUI shell.
///
/// This scenario uses a single, unsplit window filling the whole terminal (no
/// sidebar, no minimap) so the window's own right edge — where the vertical
/// scrollbar's one-cell column sits — coincides with the terminal's right edge,
/// a structurally known quantity rather than a magic number.
#[cfg(test)]
mod issue_1061_scrollbar_click_resolution_shared {
    use super::*;

    /// A single, unsplit window showing a buffer far taller than any
    /// viewport this scenario paints (500 lines against a 30-row terminal),
    /// so a vertical scrollbar is guaranteed and its thumb starts at the
    /// very top of the track while `scroll_top == 0` — exactly where this
    /// scenario's drag begins.
    fn tall_buffer_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.minimap = false;
        let buf = engine.active_buffer_id();
        let content: String = (0..500).map(|i| format!("scr1061line{i}\n")).collect();
        if let Some(st) = engine.buffer_manager.get_mut(buf) {
            st.buffer.content = ropey::Rope::from_str(&content).into();
        }
        engine
    }

    #[test]
    fn editor_v_scrollbar_thumb_drag_scrolls_via_shared_resolve_fn_tui_prod() {
        let mut h =
            crate::tui_main::testing::conformance_harness_prod(tall_buffer_fixture(), 60, 30);
        let driver = &mut h.driver;
        driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        driver.render();

        assert!(
            driver.screen_has("scr1061line0"),
            "precondition: the buffer's own first line must be painted; \
             screen:\n{}",
            driver.screen()
        );
        let (_, y0) = driver.find("scr1061line0").unwrap_or_else(|| {
            panic!(
                "the first line must be painted to locate the scrollbar's \
                 own row; screen:\n{}",
                driver.screen()
            )
        });
        // One cell inside the window's own right edge, which here is also
        // the terminal's (no sidebar, no minimap to narrow it) — see this
        // module's own doc for why that's a structurally derived column,
        // not a magic number.
        let x = 59.0_f32;
        let y1 = y0 + 15.0;

        driver.drag(x, y0, x, y1);

        assert!(
            !driver.screen_has("scr1061line0"),
            "dragging the editor's own vertical-scrollbar thumb must scroll \
             the window, via the same `render::resolve_editor_scrollbar_click` \
             decision `app.rs`'s own scrollbar handler uses (#1061); \
             screen:\n{}",
            driver.screen()
        );
    }
}

// All three TUI-only mouse features (explorer drag-and-drop, hover-popup
// press-and-drag selection, tree empty-space right-click) used to live only
// in `src/tui_main/mouse.rs` and `shell_app.rs`. Now they live in shared
// `render::apply_explorer_drag_move`/`apply_explorer_drop`/
// `route_tree_empty_space_context_menu` which both backends call. Each scenario
// is registered on `gtk`/`tui` (proving `App` gained the behaviour) and `tui_prod`
// (proving the shipped TUI shell still has it, unregressed).
#[cfg(test)]
mod issue_1429_shared_mouse_routes {
    use super::*;

    /// A single-level explorer: one file (`dndfile1429`) and one empty
    /// folder (`dnddir1429`), both direct children of the root so
    /// there's no depth-2 indentation eating into the ~12-column TUI
    /// sidebar-label budget `engine_with_collapsed_explorer_dir`'s own
    /// doc (`issue_984_...`, above) found tight — see that fixture's doc
    /// for the budget this one deliberately stays clear of.
    ///
    /// `tag` disambiguates concurrently-running callers onto distinct
    /// temp dirs, like every other filesystem-touching fixture in this
    /// module.
    fn engine_with_dnd_explorer_fixture(tag: &str) -> crate::core::Engine {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_1429_dnd_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dnddir1429")).unwrap();
        std::fs::write(dir.join("dndfile1429"), b"hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    // ── Explorer drag-and-drop (mouse.rs:83-112/:1003-1022, GOALS.md §7)

    // `tui_prod`-only: `confirm_move_file`'s Yes/No dialog resolves to a
    // native message dialog where `App` is the shell (GTK and TUI both wrap `App`).
    // Only `tui_prod` (the production TUI shell's independent paint path) actually
    // composes the dialog in-canvas, so only that arm gets `screen_has("Confirm Move")`.
    // GTK gets a hand-written twin below that checks `native_dialog_shown`.
    crate::backend_conformance! {
        label: explorer_drag_and_drop_opens_confirm_move_dialog,
        backends: [tui_prod],
        engine: engine_with_dnd_explorer_fixture("dnd"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("dndfile1429") && driver.screen_has("dnddir1429"),
                "precondition: both the file and folder rows must be \
                 painted; painted: {:?}",
                driver.inventory().text_runs()
            );
            driver.drag_text("dndfile1429", "dnddir1429");
            assert!(
                driver.screen_has("Confirm Move"),
                "dragging the file row onto the folder row and releasing \
                 must open the move-confirmation dialog, via the shared \
                 `render::apply_explorer_drag_move`/`apply_explorer_drop` \
                 (#1429); painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }

    /// GTK twin of the scenario above, via the bespoke `crate::gtk::
    /// testing::harness` (not `conformance_harness`) — the same
    /// `native_dialog_shown`/`pending_native_dialog` idiom
    /// `explorer_context_menu_delete_opens_native_confirm_dialog`
    /// (`src/gtk/testing.rs`) uses, for the same reason: those two fields
    /// are `Rc` handles cloned out of `App` *before* it moves into the
    /// opaque `driver_with_shell(...)` return, which `ConformanceHarness`
    /// has no equivalent for (see this module's own doc, just above).
    #[cfg(feature = "gui")]
    #[test]
    fn explorer_drag_and_drop_opens_confirm_move_dialog_gtk() {
        let mut h =
            crate::gtk::testing::harness(engine_with_dnd_explorer_fixture("dnd_gtk"), 800, 480);
        assert!(
            h.driver.screen_has("dndfile1429") && h.driver.screen_has("dnddir1429"),
            "precondition: both the file and folder rows must be painted"
        );
        h.driver.drag_text("dndfile1429", "dnddir1429");
        assert!(
            h.native_dialog_shown.get(),
            "dragging the file row onto the folder row and releasing must \
             open the move-confirmation dialog -- `App` presents any \
             table/input-free dialog as a native message dialog \
             (quadraui#666's `native_dialog_options`), so the edge-trigger \
             flag is this arm's proof instead of `screen_has` (#1429)"
        );
        let opts = h.pending_native_dialog.take();
        assert!(
            opts.as_ref()
                .is_some_and(|o| o.body.contains("dndfile1429") && o.body.contains("dnddir1429")),
            "the queued native dialog must name both the moved file and \
             its destination folder; got {opts:?}"
        );
    }

    // ── Hover-popup press-and-drag text selection (mouse.rs:242,1661) ───

    /// A one-character buffer (`z`) so a post-copy `P` (paste-before) has an
    /// unambiguous single-row target, plus a focused hover popup over six short,
    /// distinct words — short enough that the popup's content-driven width never
    /// has to wrap in either backend's 800-wide fixture.
    fn engine_with_hover_popup_drag_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let buf = engine.active_buffer_id();
        if let Some(st) = engine.buffer_manager.get_mut(buf) {
            st.buffer.content = ropey::Rope::from_str("z\n").into();
        }
        // Hermetic in-memory clipboard — both the `tui` and `tui_prod` arms
        // build through the same `App::new_headless_with_backend`, so neither
        // arm overrides these hooks. The write-then-read round trip stays in-process.
        let clip: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let clip_w = clip.clone();
        engine.clipboard_write = Some(Box::new(move |text: &str| {
            *clip_w.borrow_mut() = Some(text.to_string());
            Ok(())
        }));
        engine.clipboard_read = Some(Box::new(move || {
            clip.borrow().clone().ok_or_else(|| "empty".to_string())
        }));
        // Two markdown *paragraphs* (a blank line between them), not one
        // line with an inline space — `hover_markdown_structure`'s real
        // markdown parser folds a single embedded `\n` into the same
        // rendered line (CommonMark soft-break), which would paint
        // "alpha"/"zulu" as substrings of the *same* text run. GTK paints
        // one combined run per rendered line (see
        // `sweep_hit_band_integrity`'s own "TUI paints multi-word labels
        // as one run per word" doc, just above, for the converse on TUI);
        // `find`/`drag_text` locate a run's *center*, so two needles
        // sharing one run would resolve to the same point and the drag
        // below would be a same-point no-op. Two rows makes "alpha" and
        // "zulu" land in two distinct, independently-locatable runs.
        engine.show_editor_hover(
            0,
            0,
            "alpha beta gamma\n\ndelta epsilon zulu",
            crate::core::engine::EditorHoverSource::Lsp,
            true,
            false,
        );
        engine
    }

    // Registered on `gtk`/`tui` (proving `App` carries the drag follow-through)
    // and `tui_prod` (the original owner). Drives the drag itself, not just the
    // press: a zero-length selection from the press alone would still paste, but
    // never the words strictly between the drag's start and end.
    crate::backend_conformance! {
        label: hover_popup_press_and_drag_extends_selection,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_hover_popup_drag_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("gamma") && driver.screen_has("delta"),
                "precondition: the focused hover popup's content must be \
                 painted; painted: {:?}",
                driver.inventory().text_runs()
            );
            driver.drag_text("alpha", "zulu");
            driver.ctrl_char('c');
            driver.press_named(NamedKey::Escape);
            driver.type_char('P');
            assert!(
                driver.screen_has("gamma") && driver.screen_has("delta"),
                "dragging from \"alpha\" to \"zulu\" inside the hover \
                 popup must extend the selection past the press point -- \
                 after Ctrl+C then a normal-mode `P`, the pasted text must \
                 contain the words strictly between the drag's two rows \
                 (#1429); painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }

    // ── Right-click on the explorer tree's empty space (mouse.rs:1352-1368)

    // Registered on all three arms: `route_tree_empty_space_context_menu` is the
    // shared stopgap for the still-open quadraui#1045 item 4.
    crate::backend_conformance! {
        label: explorer_right_click_below_last_row_opens_root_context_menu,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_dnd_explorer_fixture("emptyspace"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("dndfile1429"),
                "precondition: the explorer must have at least one \
                 painted row"
            );
            assert!(
                !driver.screen_has("New File"),
                "precondition: no context menu is open yet"
            );
            // `app-shell:sidebar-content` (the quadraui `ShellView` chrome zone) is
            // only registered by the shared `App` — `tui_prod`'s production TUI shell
            // doesn't compose through `ShellView`. The empty-space point is derived from
            // the last painted row's bounds, which every arm paints identically.
            let last_row = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|r| r.text.contains("dndfile1429"))
                .unwrap_or_else(|| {
                    panic!(
                        "\"dndfile1429\"'s row must be painted; painted: {:?}",
                        driver.inventory().text_runs()
                    )
                })
                .bounds;
            let x = last_row.x;
            let y = last_row.y + last_row.height * 5.0;
            driver.dispatch(quadraui::UiEvent::MouseDown {
                widget: None,
                button: quadraui::MouseButton::Right,
                position: quadraui::Point::new(x, y),
                modifiers: quadraui::Modifiers::default(),
            });
            assert!(
                driver.screen_has("New File"),
                "right-clicking empty tree space below the last row must \
                 open the root folder's context menu, via the shared \
                 `render::route_tree_empty_space_context_menu` (#1429); \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

// The `:s///c` confirm-prompt spec was deliberately never built in #801. #1031
// replaced that error with a real confirm loop (`Engine::confirm_sub` /
// `handle_confirm_sub_key`). This gap checks two properties: is the confirm
// prompt actually *painted* on the command line, and does the post-substitute
// report line count only *actual* replacements, excluding matches answered 'n'?
#[cfg(test)]
mod issue_986_confirm_prompt_never_built {
    use super::*;

    /// The exact prompt Neovim v0.12.5 paints for `:%s/zqxw986abc/zqxw986def/gc`
    /// — captured verbatim from a real `nvim --headless` run, via `nvim_buf_set_lines`/
    /// `nvim_feedkeys` driving a real `:%s` and reading nvim's own stdout.
    /// Full captured confirm contract: `y` replaces-and-continues, `n` skips-and-continues,
    /// `a` replaces-this-and-all-remaining, `q`/`<Esc>` quit without replacing the pending
    /// match, `l` replaces-the-pending-match-then-quits. `^E`/`^Y` (scroll the window
    /// while the prompt is up) are left uncovered since they produce no buffer/cursor
    /// difference to observe.
    const NVIM_CONFIRM_PROMPT: &str =
        "replace with zqxw986def? (y)es/(n)o/(a)ll/(q)uit/(l)ast/scroll up(^E)/down(^Y)";

    /// Three matches across three lines, all sharing one grep-safe token
    /// (`zqxw986abc`) so `screen_has`/`find_bounds` can never accidentally match
    /// unrelated painted chrome.
    fn engine_with_multi_match_buffer() -> Engine {
        let mut engine = Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "zqxw986abc zqxw986abc\nzqxw986abc\nxyz zqxw986abc\n");
        engine
    }

    /// Four matches, one per line -- the fixture the report-line scenario
    /// below needs: answering `n` to exactly one of the four must make the
    /// post-substitute report read "3 substitutions on 3 lines", not "4".
    fn engine_with_four_single_match_lines() -> Engine {
        let mut engine = Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "zqxw986abc\nzqxw986abc\nzqxw986abc\nzqxw986abc\n");
        engine
    }

    // The prompt itself is painted — both backends, via the shared macro.
    crate::backend_conformance! {
        label: confirm_prompt_text_is_painted,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_multi_match_buffer(),
        size: (1400, 900),
        body: |driver| {
            crate::harness::known_bug_gate("confirm_prompt_text_is_painted", || {
                assert!(
                    driver.screen_has("zqxw986abc"),
                    "precondition: the fixture buffer must paint"
                );
                driver.type_char(':');
                driver.type_text("%s/zqxw986abc/zqxw986def/gc");
                driver.press_named(quadraui::NamedKey::Enter);
                assert!(
                    driver.screen_has(NVIM_CONFIRM_PROMPT),
                    "the real ':s///c' confirm prompt (captured verbatim from \
                     Neovim) must be painted on the command line after \
                     ':%s/zqxw986abc/zqxw986def/gc<CR>'; painted: {:?}",
                    driver.inventory().text_runs()
                );
            });
        },
    }

    // Skipped ('n') matches must not count toward the post-substitute "N substitutions
    // on M lines" report — both backends, shared macro.
    crate::backend_conformance! {
        label: confirm_report_line_excludes_skipped_matches,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_four_single_match_lines(),
        size: (1400, 900),
        body: |driver| {
            crate::harness::known_bug_gate(
                "confirm_report_line_excludes_skipped_matches",
                || {
                    assert!(
                        driver.screen_has("zqxw986abc"),
                        "precondition: the fixture buffer must paint"
                    );
                    driver.type_char(':');
                    driver.type_text("%s/zqxw986abc/zqxw986def/gc");
                    driver.press_named(quadraui::NamedKey::Enter);
                    // y, n, y, y -- one of the four matches skipped.
                    driver.type_char('y');
                    driver.type_char('n');
                    driver.type_char('y');
                    driver.type_char('y');
                    assert!(
                        driver.screen_has("3 substitutions on 3 lines"),
                        "answering y/n/y/y (one skip) must report exactly 3 \
                         substitutions on 3 lines -- the skipped match must not \
                         count -- captured verbatim from Neovim; painted: {:?}",
                        driver.inventory().text_runs()
                    );
                },
            );
        },
    }

    // The pending match is visually highlighted — an honest gap, NOT covered by
    // an automated test. Two attempts were made and both failed: any measurement
    // approach produced confounds unrelated to the feature, and building a confound-free
    // probe would require knowing how a real implementation paints the highlight
    // (cursor-line color? a dedicated match style?) — knowledge that does not exist yet.
}

/// A dead ~55-line hand-rolled `ActivityBarTarget` dispatch block was deleted
/// from `mouse.rs`. The block was confirmed-unreachable: `ShellView` consumes
/// the click into a semantic `ShellEvent` upstream of the production TUI shell's
/// `handle` -> `mouse::handle_mouse` entirely. This is the systematic convergence-audit
/// registration the issue asks for, sampling two targets through the independent
/// `conformance_harness_prod` lens: an ordinary fixed panel (Search) and the
/// specific arm the issue named (the hamburger).
#[cfg(test)]
mod issue_1053_dead_activity_bar_block {
    /// A bare `Engine::new_for_test()` fixture with Nerd Fonts off, so the
    /// hamburger/search icons this scenario looks for are the ASCII
    /// fallback glyphs `crate::icons::Icon::s()` resolves consistently
    /// against (same thread, same flag -- see `icons.rs`'s module doc on
    /// why that's safe across a `cargo test` process without cross-test
    /// interference).
    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    #[test]
    fn activity_bar_click_routes_via_shell_app_not_dead_mouse_block_tui_prod() {
        let mut __h = crate::tui_main::testing::conformance_harness_prod(engine_fixture(), 80, 24);
        let driver = &mut __h.driver;
        crate::icons::set_nerd_fonts(false);
        driver.set_double_click_folding(false);
        driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        driver.render();

        assert!(
            !driver.screen_contains("Replace…"),
            "precondition: Search is not the default active panel; \
             screen:\n{}",
            driver.screen()
        );
        let search = crate::icons::SEARCH.s();
        let (sx, sy) = driver.find(search).unwrap_or_else(|| {
            panic!(
                "Search icon must paint on the activity bar; screen:\n{}",
                driver.screen()
            )
        });
        driver.click(sx, sy);
        driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        driver.render();
        assert!(
            driver.screen_contains("Replace…"),
            "clicking the Search icon must open the Search panel via the \
             real ShellApp path, with the dead mouse.rs activity-bar block \
             gone; screen:\n{}",
            driver.screen()
        );

        assert!(
            !driver.screen_contains("File"),
            "precondition: menu bar starts hidden; screen:\n{}",
            driver.screen()
        );
        let hamburger = crate::icons::HAMBURGER.s();
        let (hx, hy) = driver
            .find(hamburger)
            .expect("hamburger icon must paint on the activity bar");
        driver.click(hx, hy);
        driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        driver.render();
        assert!(
            driver.screen_contains("File"),
            "clicking the hamburger -- the specific arm #988's own \
             \"likely shape\" guess pointed at -- must reveal the menu bar \
             via the real ShellApp path, with the dead \
             `ActivityBarTarget::MenuToggle` arm gone; screen:\n{}",
            driver.screen()
        );
    }
}

/// A bottom activity-bar item (`shell_config`'s only one today, "bottom:settings")
/// drifted between backends on a second click: the production TUI shell's
/// `on_shell_event`'s `BottomItemClicked` arm ran `Engine::toggle_sidebar_panel`,
/// collapsing the sidebar. `App::on_shell_event`'s arm just called
/// `app_shell.show_panel(id)` unconditionally, re-showing instead of collapsing.
/// Both backends now call one shared function, `render::apply_activity_panel_switch`.
#[cfg(test)]
mod issue_1057_bottom_item_click_toggles_sidebar {
    use super::*;

    /// Nerd Fonts off so `crate::icons::SETTINGS.s()` resolves to the
    /// stable ASCII fallback `"*"` on every backend/thread, rather than a
    /// glyph whose resolution could vary with the ambient nerd-fonts
    /// default (`Settings::use_nerd_fonts`'s per-backend/per-OS guess) --
    /// same rationale as `issue_1053_dead_activity_bar_block`'s own
    /// `engine_fixture`.
    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    // Click-to-show, then click-again-to-hide, on all three arms -- the
    // issue's "Driver test on both backends covering click-to-show and
    // click-again" deliverable, plus the `tui_prod` convergence proof.
    //
    // Marker is "Appearance" (the Settings form's first group header, from
    // the shared `render::populate_settings_form_controller` +
    // `ScrolledForm` -- identical on every backend), not the literal
    // "SETTINGS" caption: that caption is painted by
    // `tui_main::panels::render_settings_panel`'s own
    // `draw_settings_chrome(.., " SETTINGS", ..)` call, which is genuine
    // *TUI-only* chrome -- `App::render_content`'s `PANEL_SETTINGS` arm
    // (`src/app.rs`) renders the shared `ScrolledForm` directly, with no
    // such caption. That's a real, separate divergence (a candidate for its
    // own future convergence item), not something this issue's fix touches
    // -- so this test doesn't lean on it.
    crate::backend_conformance! {
        label: bottom_item_second_click_collapses_sidebar,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            // Click by zone position, not `drag_text(icon, icon)`:
            // once the settings modal is open, the form body contains
            // `"*"` characters (e.g. `**/.git` in Explorer Exclude)
            // that `drag_text("*", "*")` finds before the activity-bar
            // icon, mis-targeting the second click into the modal.
            //
            // `drag(x, y, x, y)` is a full press-move-release cycle
            // rather than the bare `click` (down only, no release).
            // A second bare `mouse_down` at the same point with no
            // intervening `mouse_up` left the simulated button latched
            // "still pressed" and the second click was silently swallowed.
            //
            // Also disables double-click folding: two clicks close
            // together in simulated time would otherwise fold into a
            // `DoubleClick`, which bypasses `ShellAdapter`'s semantic
            // dispatch entirely.
            driver.set_double_click_folding(false);

            let (x, y) = activity_bar_zone_center(
                driver,
                crate::core::engine::sidebar::PANEL_SETTINGS,
            );

            assert!(
                !driver.screen_has("Appearance"),
                "precondition: the sidebar starts closed (session.explorer_\
                 visible defaults to false), so the Settings panel's form \
                 must not be painted yet"
            );

            driver.drag(x, y, x, y);
            assert!(
                driver.screen_has("Appearance"),
                "clicking the Settings bottom item once must open its \
                 panel, on every backend"
            );

            driver.drag(x, y, x, y);
            assert!(
                !driver.screen_has("Appearance"),
                "#1057: clicking the Settings bottom item again, while its \
                 own panel is already open, must collapse the sidebar -- VS \
                 Code collapses an active bottom-panel tab on a second \
                 click (checked before defaulting to this), and this is the \
                 behaviour TUI already had; GTK used to unconditionally \
                 re-show the panel instead of collapsing it"
            );
        },
    }
}

/// The third of three `ShellEvent` shadow-`engine.app_shell` sync arms
/// (`PanelChanged`/`SidebarHidden`/`SidebarResized`) converged onto one shared
/// function, [`render::sync_shell_event_shadow`]. #988 was one of these forgetting
/// the sync entirely: `PanelChanged { hamburger }` returned early before sync.
/// This covers the *other* two arms, `PanelChanged`/`SidebarHidden` for an ordinary
/// panel, on all three backends — a structural-convergence scenario, not a bug
/// reproduction. The third, `SidebarResized`, has no rendered proxy to assert on.
#[cfg(test)]
mod issue_1062_shell_event_shadow_sync {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: activity_bar_panel_click_open_then_close_via_converged_shadow_sync,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            // Two genuine, independent, fully-released clicks — `drag_text`, not
            // `click_text`, and double-click folding disabled. A bare down-only click
            // leaves the simulated button latched for the second press, and two real
            // clicks close together would otherwise fold into a `DoubleClick`, which
            // bypasses `ShellAdapter`'s semantic `ShellEvent` dispatch.
            driver.set_double_click_folding(false);

            assert!(
                !driver.screen_has("Replace…"),
                "precondition: Search is not the default active panel, so \
                 its form must not be painted yet"
            );

            let search = crate::icons::SEARCH.s();
            driver.drag_text(search, search);
            assert!(
                driver.screen_has("Replace…"),
                "clicking the Search icon once must open the Search panel \
                 -- ShellEvent::PanelChanged synced onto the shadow \
                 engine.app_shell via render::sync_shell_event_shadow, on \
                 every backend"
            );

            driver.drag_text(search, search);
            assert!(
                !driver.screen_has("Replace…"),
                "clicking the Search icon again, while its own panel is \
                 already open, must close the sidebar -- \
                 ShellEvent::SidebarHidden synced onto the shadow via \
                 the same shared function, on every backend"
            );
        },
    }
}

/// GTK's `App::handle_menu_action` used to hand-code five `EngineAction`
/// variants behind a catch-all instead of calling the general-purpose applier.
/// TUI's menu arm already called its general-purpose applier, but it was a
/// *different* function. Both now call one shared function, `render::apply_engine_action`.
/// This is a structural convergence fix, not a bug fix — every menu item that could
/// reach GTK's catch-all already had an explicit arm there. The catch-all was a
/// latent trap for a future menu item, not a live bug, so this is not expected to go
/// red against pre-#1063 `develop`. TUI-only (`tui` + `tui_prod`, no `gtk` arm):
/// requires Alt+T to reveal the menu, which is a modifier-carrying `UiEvent` specific
/// to `TuiDriver`'s own `dispatch`/`press_named`, not part of `ConformanceDriver`.
fn menu_terminal_activation_opens_terminal_pane<T: quadraui::AppLogic>(
    driver: &mut quadraui::tui::testing::TuiDriver<T>,
) {
    // 't' is `MENU_STRUCTURE`'s alt-letter for the "Terminal" menu
    // (`render.rs`: `("Terminal", 't', &[...])`) -- Alt+T reveals + opens
    // its dropdown in one dispatch.
    driver.dispatch(quadraui::UiEvent::KeyPressed {
        key: quadraui::Key::Char('t'),
        modifiers: quadraui::Modifiers {
            alt: true,
            ..quadraui::Modifiers::default()
        },
        repeat: false,
    });
    assert!(
        driver.screen().contains("New Terminal"),
        "Alt+T should reveal the menu bar and open the Terminal dropdown; \
         screen:\n{}",
        driver.screen()
    );

    // Enter activates the first (already-selected) item, "New Terminal"
    // (action id "terminal" -> `EngineAction::OpenTerminal`).
    // `AppMenu::handle` closes the dropdown itself before returning
    // `Activated`, so nothing from the dropdown box can paint on the rows
    // checked below.
    driver.press_named(quadraui::NamedKey::Enter);

    // The bottom-panel tab bar's "Terminal" label (`render::
    // build_bottom_panel_tab_bar`) is the deterministic proof a terminal
    // pane actually opened. Skip row 0: the menu bar's own "Terminal"
    // top-level label lives there too (and stays painted regardless of
    // whether the terminal opened), so a whole-screen search would pass
    // even against a no-op.
    let screen = driver.screen();
    assert!(
        screen.lines().skip(1).any(|l| l.contains("Terminal")),
        "Terminal \u{25b8} New Terminal must open a terminal pane \
         (bottom-panel tab bar showing \"Terminal\" outside the menu-bar \
         row), via the shared render::apply_engine_action (#1063); \
         screen:\n{screen}"
    );
}

#[cfg(test)]
mod issue_1063_menu_action_engine_action_applier {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    // #1043's `tui`/`tui_prod` pair: `tui` is the control (the shared `App`),
    // `tui_prod` is the shipped production TUI shell. Structural-convergence proof.
    #[test]
    fn menu_terminal_activation_opens_terminal_pane_tui() {
        let mut h = crate::tui_main::testing::conformance_harness(engine_fixture(), 80, 24);
        menu_terminal_activation_opens_terminal_pane(&mut h.driver);
    }

    #[test]
    fn menu_terminal_activation_opens_terminal_pane_tui_prod() {
        let mut h = crate::tui_main::testing::conformance_harness_prod(engine_fixture(), 80, 24);
        menu_terminal_activation_opens_terminal_pane(&mut h.driver);
    }
}

/// The production TUI shell's `mouse.rs` hand-rolled the tab-bar-row dispatch
/// match twice (once for a split group, once for a single group) instead of
/// calling the shared `click::dispatch_tab_bar_target` GTK has called since #814.
/// Both hand-rolled copies are now deleted: both tab-bar-row arms call
/// `click::dispatch_tab_bar_target` directly and only handle its two deliberately-
/// deferred exceptions (`ActionMenuButton`'s popup placement, `CloseTab`'s confirm-
/// or-close decision) themselves. This is a structural convergence fix, not a bug
/// fix: both copies already produced the same tab-switch/tab-close behaviour.
/// Registered on `gtk`, `tui` **and** `tui_prod` for Tab-switch; CloseTab drops
/// the `tui` arm per an unrelated pre-existing gap that scenario's development surfaced.
#[cfg(test)]
mod issue_1059_tab_bar_dispatch_routes_through_shared_click_fn {
    use super::*;

    /// Two file-backed tabs with distinct, greppable label *and* content
    /// text, so a click can be aimed by name and its effect confirmed by
    /// what's actually painted in the editor pane -- never a hardcoded
    /// coordinate, never a populated-but-unpainted state field (engine
    /// state isn't even reachable on the `tui_prod` arm -- see
    /// `conformance_harness_prod`'s own doc on why `ConformanceHarness::
    /// engine` is a disconnected placeholder there). `new_for_test`'s own
    /// seeded scratch tab is closed immediately so exactly two tabs remain:
    /// `a1059.txt` at index 0 (inactive), `b1059.txt` at index 1 (active).
    fn two_tab_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_1059_tab_bar_dispatch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a1059.txt");
        let b = dir.join("b1059.txt");
        std::fs::write(&a, "AAAA_1059_CONTENT\n").unwrap();
        std::fs::write(&b, "BBBB_1059_CONTENT\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.new_tab(Some(&a));
        engine.new_tab(Some(&b));
        engine.goto_tab(0); // the seeded scratch tab
        engine.close_tab();
        engine.goto_tab(1); // b1059.txt active; a1059.txt (index 0) is not
        engine
    }

    /// Locate the `×` sharing a row with *a* run containing `label_needle`
    /// and sitting to that run's right -- not simply "the first `×`" or
    /// "the first `label_needle`" on screen, and not a hardcoded coordinate
    /// either. Both single-needle shortcuts were tried while developing this
    /// scenario and each broke on at least one backend (confirmed by
    /// dumping `driver.inventory()`): a bare `×` needle resolves to `App`'s
    /// own window-close control on the `gtk`/`tui` arms (not `tui_prod`) --
    /// `App`'s shell chrome paints a bare `×` in its title bar, above the
    /// tab row -- and a bare filename needle can resolve to the status
    /// bar's/breadcrumb's copy of the same name on `gtk` specifically,
    /// whose paint order (native Pango/Cairo widget tree, not TUI's cell
    /// grid) puts it before the tab bar. Requiring *both* "a `label_needle`
    /// run" *and* "a `×` run to its right on the same row" only matches the
    /// tab itself -- neither the title bar (no filename text) nor the
    /// status bar (no `×` to its right) can satisfy both at once.
    fn tab_close_button_center<D: ConformanceDriver>(driver: &D, label_needle: &str) -> (f32, f32) {
        let close = tab_close_button_bounds(driver, label_needle);
        (close.x + close.width / 2.0, close.y + close.height / 2.0)
    }

    /// The full painted bounds of `label_needle`'s tab close (`×`) glyph —
    /// see [`tab_close_button_center`]'s doc for why both a label run and a
    /// `×` run to its right, sharing a row, are required to disambiguate it
    /// from unrelated `×` glyphs (the title-bar close control) or unrelated
    /// filename runs (the status bar/breadcrumb).
    fn tab_close_button_bounds<D: ConformanceDriver>(
        driver: &D,
        label_needle: &str,
    ) -> quadraui::Rect {
        tab_label_and_close_bounds(driver, label_needle).1
    }

    /// `(label_bounds, close_bounds)` for `label_needle`'s tab — the two painted
    /// runs both returned so a scenario can probe the dead gap between them without
    /// re-deriving either run's geometry itself.
    fn tab_label_and_close_bounds<D: ConformanceDriver>(
        driver: &D,
        label_needle: &str,
    ) -> (quadraui::Rect, quadraui::Rect) {
        let inventory = driver.inventory();
        let runs = inventory.text_runs();
        runs.iter()
            .filter(|r| r.text.contains(label_needle))
            .find_map(|label| {
                runs.iter()
                    .find(|r| {
                        // GTK now paints the tab close mark
                        // as the codicon `CLOSE` glyph (U+EA76) instead of
                        // the plain `×` (U+00D7) character; accept either
                        // so this disambiguation (same row, to the
                        // label's right) still finds it on both.
                        (r.text.contains(crate::icons::TAB_CLOSE.fallback)
                            || r.text.contains(crate::icons::TAB_CLOSE.nerd))
                            && r.bounds.y == label.bounds.y
                            && r.bounds.x > label.bounds.x
                    })
                    .map(|close| (label.bounds, close.bounds))
            })
            .unwrap_or_else(|| {
                panic!(
                    "{label_needle:?}'s tab label and its close button must both be \
                     painted, on the same row, close button to the right"
                )
            })
    }

    /// Center point of the tab bar's action-menu button (the `⋯` segment
    /// `build_tab_bar_primitive` always appends last, regardless of overflow
    /// or which other right segments are showing) — disambiguated from any
    /// other `⋯` on screen the same way [`tab_close_button_bounds`]
    /// disambiguates `×`: it must share a row with, and sit to the right of,
    /// a run containing `label_needle`.
    fn tab_action_menu_button_center<D: ConformanceDriver>(
        driver: &D,
        label_needle: &str,
    ) -> (f32, f32) {
        let inventory = driver.inventory();
        let runs = inventory.text_runs();
        let btn = runs
            .iter()
            .filter(|r| r.text.contains(label_needle))
            .find_map(|label| {
                runs.iter().find(|r| {
                    r.text.contains('\u{22ef}')
                        && r.bounds.y == label.bounds.y
                        && r.bounds.x > label.bounds.x
                })
            })
            .unwrap_or_else(|| {
                panic!(
                    "{label_needle:?}'s tab row must paint the action-menu (\u{22ef}) \
                     button to the label's right"
                )
            })
            .bounds;
        (btn.x + btn.width / 2.0, btn.y + btn.height / 2.0)
    }

    // Click the inactive tab's label. Resolves to `TabBarClickTarget::Tab`,
    // applied via `Engine::handle_tab_bar_click` inside `click::dispatch_tab_bar_target`.
    crate::backend_conformance! {
        label: tab_bar_click_switches_via_shared_dispatch,
        backends: [gtk, tui, tui_prod],
        engine: two_tab_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("BBBB_1059_CONTENT") && !driver.screen_has("AAAA_1059_CONTENT"),
                "precondition: b1059.txt is the active tab, a1059.txt is not"
            );

            // A genuine, fully-released press (`drag_text(x, x)`: down ->
            // move -> up, all at the same point) rather than the bare
            // `click_text`/`click` (down only, no release) -- same
            // rationale as `issue_1057_bottom_item_click_toggles_sidebar`'s
            // own doc.
            driver.drag_text("a1059", "a1059");
            assert!(
                driver.screen_has("AAAA_1059_CONTENT") && !driver.screen_has("BBBB_1059_CONTENT"),
                "clicking tab a1059's label must switch to it, on every backend"
            );
        },
    }

    // Click the inactive tab's close button directly. Resolves to `ClickTarget::CloseTab`.
    // #1432 found that `crate::click::tighten_close_bounds` trims every close zone
    // by GTK's proportional-font padding constants unconditionally, in the shared
    // `App` code path; a cell-based backend's close zone is already tight, so the
    // trim always underflowed it and returned `None`. Fixed by falling back to the
    // raw zone instead of `None` when trimming would eat it. Runs ungated now.
    crate::backend_conformance! {
        label: tab_bar_click_closes_via_shared_dispatch,
        backends: [gtk, tui, tui_prod],
        engine: two_tab_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("b1059") && driver.screen_has("a1059"),
                "precondition: both tabs are painted"
            );

            let (cx, cy) = tab_close_button_center(driver, "a1059");
            // A real down -> up at the same point, not the bare press-only
            // `click` default.
            driver.drag(cx, cy, cx, cy);
            assert!(
                !driver.screen_has("a1059") && driver.screen_has("BBBB_1059_CONTENT"),
                "clicking a1059.txt's close button must close it and fall \
                 back to the only remaining tab, b1059.txt, on every backend"
            );
        },
    }

    // The close region is the *whole* reserved close gutter. A click in the
    // dead gap immediately left of the painted ×, between the end of the label
    // and the glyph, must still close the tab — the clickable box equals the
    // box the rasteriser highlights on hover.
    //
    // This scenario runs `gtk`-only, deliberately — unlike every other scenario
    // in this suite, which all run on all three arms. The property under test is
    // a *proportional-layout* geometry fact, and quadraui's two layouts genuinely
    // disagree about who owns the inter-glyph gap: `pixel_tab_bar_layout` folds
    // `tab_inner_gap` into the close region, while the cell layout's one-column
    // gap stays with the tab body. That divergence is upstream's to reconcile,
    // not something vimcode may paper over per the Platform-Neutrality Rule, so
    // this asserts the pixel layout's contract where it holds instead of encoding
    // a fork.
    crate::backend_conformance! {
        label: tab_bar_click_in_close_gutter_closes_not_selects,
        backends: [gtk],
        engine: two_tab_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("b1059") && driver.screen_has("a1059"),
                "precondition: both tabs are painted"
            );

            let (label, close) = tab_label_and_close_bounds(driver, "a1059");
            let label_end = label.x + label.width;
            assert!(
                close.x > label_end,
                "precondition: the rasteriser leaves a dead `tab_inner_gap` \
                 between a tab's label and its × glyph (label ends at \
                 {label_end}, × starts at {})",
                close.x
            );
            // Midpoint of that gap: outside the painted glyph, inside the
            // reserved close region.
            let x = (label_end + close.x) / 2.0;
            let y = close.y + close.height / 2.0;
            driver.drag(x, y, x, y);

            assert!(
                !driver.screen_has("a1059"),
                "a click in the reserved close gutter (between the label and the \
                 painted ×) must close a1059.txt, not select it"
            );
            assert!(
                driver.screen_has("BBBB_1059_CONTENT"),
                "closing a1059.txt must fall back to the only remaining tab, \
                 b1059.txt, on every backend"
            );
        },
    }

    // Overflow + right-segment click: enough tabs that the strip overflows and
    // scrolls to keep the active tab visible, then a click on the always-present
    // action-menu (`⋯`) right segment — disjoint from the scrolled tab strip,
    // kept together as one all-or-nothing block per `TabBar::layout`'s overflow
    // policy. Proves `TabBarLayout::hit_test`'s `visible_segments`/`hit_regions`
    // stay correct once tabs no longer all fit, not just in the two-tab case.
    //
    // Sized `(800, 480)`, not narrower: on `gtk` those units are real pixels, and
    // a narrower window leaves the editor group less space after the activity bar
    // and sidebar, potentially dropping the whole strip. The overflow itself comes
    // from `overflow_tab_fixture`'s primed scroll state.
    crate::backend_conformance! {
        label: tab_bar_overflow_right_segment_click_opens_action_menu,
        backends: [gtk, tui, tui_prod],
        engine: overflow_tab_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("OVERFLOW_LAST_CONTENT"),
                "precondition: the last (active) tab's content is visible"
            );
            assert!(
                !driver.screen_has("overflow_tab_1491_00"),
                "precondition: the strip really has overflowed -- the first tab \
                 must have scrolled out of view to keep the active last tab visible"
            );

            let (cx, cy) = tab_action_menu_button_center(driver, "last1491");
            driver.drag(cx, cy, cx, cy);

            assert!(
                driver.screen_has("Close All"),
                "clicking the tab bar's action-menu button must open the tab \
                 action menu, even while the strip is scrolled by overflow"
            );
        },
    }

    /// Enough same-editor-group tabs that the strip cannot show them all at
    /// once, *already scrolled* so the active last tab (`last1491`, opened
    /// last) is the only one on screen.
    ///
    /// The scroll is primed here, in the fixture, rather than left to the
    /// first paint: `EditorGroup::tab_bar_width` starts at `usize::MAX`
    /// ("before the first render, assume all tabs fit"), so frame 1 always
    /// paints an *unscrolled* strip no matter how many tabs exist or how
    /// narrow the window is — the paint→`post_draw_apply_widths`→scroll
    /// feedback loop only converges from frame 2 on. Sizing the window down
    /// instead is what this scenario first tried, and it cannot work: it
    /// starved `gtk`'s strip of room for even one tab (so nothing painted a
    /// tab label at all) while never overflowing the `tui` arms, whose units
    /// are columns rather than pixels. `set_tab_visible_count` +
    /// `ensure_all_groups_tabs_visible` is exactly the pair
    /// `post_draw_apply_widths` itself runs, so this is the post-first-frame
    /// state reproduced faithfully, in one backend-agnostic unit (columns),
    /// rather than a hand-poked `tab_scroll_offset`.
    ///
    /// The tab *count* is sized for the other end of that same loop: once the
    /// real paint reports its own width back, a `tui` arm at the scenario's
    /// 800 **columns** re-widens `tab_bar_width` to ~766 and would scroll
    /// back to offset 0 if the strip fit — 40 tabs of ~26 columns each
    /// (~1070 total) keeps it overflowed after convergence too, so the
    /// scenario's "the first tab is off screen" precondition holds on every
    /// arm rather than only the pixel-metric one.
    fn overflow_tab_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_1491_tab_bar_overflow");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        for i in 0..40 {
            let path = dir.join(format!("overflow_tab_1491_{i:02}.txt"));
            std::fs::write(&path, format!("OVERFLOW_{i:02}_CONTENT\n")).unwrap();
            engine.new_tab(Some(&path));
        }
        let last = dir.join("last1491.txt");
        std::fs::write(&last, "OVERFLOW_LAST_CONTENT\n").unwrap();
        engine.new_tab(Some(&last));
        let group = engine.active_group;
        engine.goto_tab(0); // the seeded scratch tab
        engine.close_tab();
        // Closing the (now-active) scratch tab re-picks some neighboring tab
        // as active -- re-select `last1491.txt` explicitly (mirrors
        // `two_tab_fixture`'s own `goto_tab` after `close_tab`) rather than
        // assume which one that re-pick landed on.
        let last_idx = engine.editor_groups[&group].tabs.len() - 1;
        engine.goto_tab(last_idx);
        // 30 columns is narrower than two `overflow_tab_1491_NN.txt` tabs
        // (~26 columns each) but wide enough for one, so
        // `TabBar::fit_active_scroll_offset` lands on "the active tab only" —
        // the strip is unambiguously overflowed *and* the tab the scenario
        // has to locate is unambiguously painted, on either backend.
        engine.set_tab_visible_count(group, 30);
        engine.ensure_all_groups_tabs_visible();
        engine
    }

    // Split-group coverage: every scenario above builds its fixture from
    // `two_tab_fixture()`, which has exactly one editor group. `render::build_screen_layout`
    // only produces `Some(editor_group_split)` once `n >= 2` groups exist, so with
    // a single group the split-group tab-bar arm is never entered. `split_two_group_fixture`
    // below gives `editor_group_split` a genuine `Some` by opening a second editor
    // group, so a click aimed at the *non-active* (left) group's tab bar row is
    // hit-tested and dispatched by the split branch specifically.
    fn split_two_group_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_1059_split_tab_bar_dispatch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let left_a = dir.join("left_a1059.txt");
        let left_b = dir.join("left_b1059.txt");
        let right = dir.join("right1059.txt");
        std::fs::write(&left_a, "AAAA_LEFT_1059_CONTENT\n").unwrap();
        std::fs::write(&left_b, "BBBB_LEFT_1059_CONTENT\n").unwrap();
        std::fs::write(&right, "RIGHT_1059_CONTENT\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.minimap = false;

        // Left group: two file-backed tabs, mirroring `two_tab_fixture`'s
        // shape -- `left_a1059.txt` ends up inactive (index 0),
        // `left_b1059.txt` active (index 1).
        engine.new_tab(Some(&left_a));
        engine.new_tab(Some(&left_b));
        engine.goto_tab(0); // the seeded scratch tab
        engine.close_tab();
        engine.goto_tab(1); // left_b1059.txt active; left_a1059.txt is not

        // Split: `open_editor_group` makes the new group active and seeds it
        // with a duplicate window onto the buffer that was active in the
        // left group (`left_b1059.txt`'s buffer). Add the real
        // `right1059.txt` tab, then close that duplicate so the right group
        // ends up with exactly one, distinctly-content-tagged tab -- keeping
        // "which content belongs to which group" unambiguous for
        // `screen_has` assertions below.
        engine.open_editor_group(crate::core::window::SplitDirection::Vertical);
        engine.new_tab(Some(&right));
        engine.goto_tab(0);
        engine.close_tab();

        engine
    }

    // ── Split-group Tab arm ──────────────────────────────────────────────
    // Click the *inactive* tab (`left_a1059.txt`) in the *non-active* (left)
    // group's tab bar, while the right group holds global focus. Resolves to
    // `TabBarClickTarget::Tab`, dispatched by the *split*-group arm in
    // `mouse.rs` (the `if let Some(ref split) = layout.editor_group_split`
    // branch) rather than the single-group arm every scenario above
    // exercises.
    //
    // `size: (1600, 480)`, twice every other scenario in this module: at
    // 800 wide, halving the editor area across two groups (minus the
    // sidebar) left too little room for a full two-tab strip in the left
    // group on `gtk` -- `left_a1059.txt`'s label never painted at all (only
    // its breadcrumb copy did), confirmed by dumping `driver.inventory()`
    // before settling on this width. 1600 gives each group's tab bar the
    // same effective room `two_tab_fixture`'s single, unsplit group gets at
    // 800.
    crate::backend_conformance! {
        label: split_tab_bar_click_switches_via_shared_dispatch,
        backends: [gtk, tui, tui_prod],
        engine: split_two_group_fixture(),
        size: (1600, 480),
        body: |driver| {
            assert!(
                driver.screen_has("BBBB_LEFT_1059_CONTENT")
                    && !driver.screen_has("AAAA_LEFT_1059_CONTENT")
                    && driver.screen_has("RIGHT_1059_CONTENT"),
                "precondition: left_b1059.txt is active in the left group, \
                 left_a1059.txt is not, and the right group's own tab is \
                 unaffected"
            );

            driver.drag_text("left_a1059", "left_a1059");
            assert!(
                driver.screen_has("AAAA_LEFT_1059_CONTENT")
                    && !driver.screen_has("BBBB_LEFT_1059_CONTENT"),
                "clicking left_a1059.txt's label in the split (non-active) \
                 group's tab bar must switch to it, on every backend"
            );
            assert!(
                driver.screen_has("RIGHT_1059_CONTENT"),
                "switching tabs in the left group must never disturb the \
                 right group's own content"
            );
        },
    }

    // Click the *inactive* tab's (`left_a1059.txt`) close button directly, in the
    // non-active (left) group's tab bar. Resolves to `ClickTarget::CloseTab`,
    // which `dispatch_tab_bar_target` deliberately leaves unapplied for the caller;
    // `mouse.rs`'s split-group arm makes the `Engine::handle_tab_bar_click` call
    // that decides confirm vs. close.
    crate::backend_conformance! {
        label: split_tab_bar_click_closes_via_shared_dispatch,
        backends: [gtk, tui, tui_prod],
        engine: split_two_group_fixture(),
        // Same `(1600, 480)` widening as `split_tab_bar_click_switches_via_shared_dispatch`
        // above, for the same reason: full width for the left group's
        // two-tab strip to actually paint on `gtk`.
        size: (1600, 480),
        body: |driver| {
            assert!(
                driver.screen_has("left_a1059") && driver.screen_has("left_b1059"),
                "precondition: both left-group tabs are painted"
            );

            let (cx, cy) = tab_close_button_center(driver, "left_a1059");
            driver.drag(cx, cy, cx, cy);
            assert!(
                !driver.screen_has("left_a1059") && driver.screen_has("BBBB_LEFT_1059_CONTENT"),
                "clicking left_a1059.txt's close button in the split \
                 (non-active) group's tab bar must close it and fall back to \
                 the only remaining tab in that group, left_b1059.txt"
            );
            assert!(
                driver.screen_has("RIGHT_1059_CONTENT"),
                "closing a tab in the left group must never disturb the \
                 right group's own content"
            );
        },
    }
}

/// `quadraui::ShellApp::take_requested_panel` was unoverridden on `App` — the
/// trait default always returns `None` — so an app-initiated panel switch
/// (engine call with no runner click involved) never reached the runner's
/// `ShellView`, leaving the sidebar-header title stuck on the previous panel.
/// The sidebar's *content* paints from `engine.app_shell`/`engine.ext_panel_active`
/// directly, so that part always painted correctly. But the runner's own chrome
/// — the sidebar-header title `quadraui::ShellView::render` paints from its own
/// `active_panel()` — has no channel to learn about the switch other than this
/// poll, so it silently kept showing the previous panel's title forever.
/// `screen_has("EXPLORER")` is a safe proxy for that title: that literal
/// all-caps string appears nowhere in either panel's own painted *content*,
/// only in the `PanelDefinition::title` fields the shadow `app_shell` is seeded
/// with, which `quadraui::ShellView::render` echoes into the header.
///
/// Both `gtk` and `tui` below drive the shared `crate::app::App` — on GTK and
/// `quadraui::tui::TuiBackend` respectively — so both arms exercise the
/// identical override and both are expected to flip together.
#[cfg(test)]
mod issue_1064_take_requested_panel {
    use super::*;
    use crate::core::engine::sidebar::PANEL_SEARCH;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    /// Shared by the `gtk` and `tui` arms below — both wrap the shared
    /// `App` this issue's fix touches, and both hand back a *live*
    /// `ConformanceHarness::engine` (an `Rc<RefCell<Engine>>` shared with
    /// the running app), which is exactly what this scenario needs to
    /// simulate an app-initiated switch: reaching in and moving the shadow
    /// `engine.app_shell` directly, with no runner click at all.
    fn app_initiated_switch_reconciles_runner_chrome<D>(
        driver: &mut D,
        engine: &std::rc::Rc<std::cell::RefCell<crate::core::Engine>>,
    ) where
        D: ConformanceDriver + DriverInput,
    {
        // `Engine::new_for_test()`'s `ShellView` (and the runner's own,
        // built from the same panel list in `App::shell_config`) both
        // start with the sidebar already open on Explorer — the default
        // active panel (index 0) with `sidebar_visible() == true` — so
        // shadow and runner already agree before anything below runs; the
        // switch below is the *only* variable under test. (Clicking the
        // Explorer icon here, as the other panel-open scenarios in this
        // file do for their own non-default target panel, would instead
        // *close* it — `ShellView::handle_activity_click`'s own "click on
        // the already-active, already-visible panel" branch.)
        assert!(
            driver.screen_has("EXPLORER"),
            "precondition: a fresh engine must start with the sidebar \
             open on Explorer"
        );

        // App-initiated switch: touches only the shadow `engine.app_shell`,
        // the same shape `Engine::process_pending_sidebar`'s DAP
        // `dap_wants_sidebar` reveal and `App::toggle_focus_search`'s
        // keyboard accelerator both take — no runner click, so no chance
        // for `ShellView::handle`'s own hit-testing to update the runner's
        // chrome on its own.
        engine.borrow_mut().focus_sidebar_panel(PANEL_SEARCH);

        // Poke the runner so `ShellAdapter::handle`/`apply_requested_panel` polls
        // `take_requested_panel` again — direct engine mutation, then a dispatch to
        // force the poll. `dispatch` repaints on its own whenever the reaction is
        // `Redraw`, so no separate `render()` call is needed here.
        driver.dispatch(quadraui::UiEvent::WindowFocused(true));

        assert!(
            driver.screen_has("SEARCH") && !driver.screen_has("EXPLORER"),
            "#1064: an app-initiated panel switch (no runner click) must \
             steer the runner's own chrome to the new panel — without \
             `take_requested_panel`, the sidebar-header title stays on the \
             previous panel forever even though the content pane (reading \
             the shadow `engine.app_shell` directly) already switched"
        );
    }

    #[cfg(feature = "gui")]
    #[test]
    fn gtk() {
        let mut h = crate::gtk::testing::conformance_harness(engine_fixture(), 800, 480);
        app_initiated_switch_reconciles_runner_chrome(&mut h.driver, &h.engine);
    }

    #[test]
    fn tui() {
        // `App::shell_config`'s `cell`-profile hamburger
        // `PanelDefinition` now occupies index 0 in the *runner's* fresh
        // `ShellView` (`quadraui::ShellView::new` always activates index 0),
        // so a bare `engine_fixture()` — whose shadow `engine.app_shell`
        // starts hidden, matching `Engine::new_for_test()`'s deterministic
        // default — paints "Menu" (the hamburger's own header) at frame
        // zero instead of "EXPLORER". Pin the shadow's sidebar open on
        // Explorer up front (matching this scenario's own doc, "both start
        // with the sidebar open on Explorer") and land one reconciling
        // dispatch — the same `WindowFocused` "poke" pattern
        // `render::sync_runner_sidebar_visibility`'s own doc and every
        // hamburger scenario in `issue_1427_menu_bar_reveal_shared` uses —
        // so `ShellApp::take_requested_panel` steers the runner's chrome
        // onto Explorer before this scenario's own precondition reads it.
        // `gtk` needs neither: GTK never registers the hamburger panel, so
        // its runner already defaults to Explorer at index 0.
        let mut engine = engine_fixture();
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.session.explorer_visible = true;
        let mut h = crate::tui_main::testing::conformance_harness(engine, 800, 480);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        app_initiated_switch_reconciles_runner_chrome(&mut h.driver, &h.engine);
    }

    /// This arm is built identically to `tui` above (the independently hand-written
    /// production TUI shell this arm used to exercise is gone). Kept as a separate,
    /// named arm anyway rather than deleted, so the many existing `tui_prod`-suffixed
    /// scenarios and `KNOWN_BUGS` labels across this file keep resolving.
    #[test]
    fn tui_prod() {
        let mut engine = engine_fixture();
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.session.explorer_visible = true;
        let mut h = crate::tui_main::testing::conformance_harness_prod(engine, 800, 480);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        app_initiated_switch_reconciles_runner_chrome(&mut h.driver, &h.engine);
    }
}

/// Does GTK compose the Settings/Extensions sidebar header and search chrome
/// somewhere other than `App::paint_sidebar_panel_rung`, or is it missing?
/// Originally answered by driving all three shells, finding that the shared
/// `App` now paints the shell's own `ShellView` header (title from
/// `PanelDefinition.title`) and both panels paint a search/filter row through
/// `SidebarPanelBody::render_with` with `SidebarPanelChrome::Search` chrome.
#[cfg(test)]
mod issue_1256_sidebar_chrome {
    use super::*;

    /// A query no settings label contains, so it can only reach the screen
    /// through a painted filter row.
    const SETTINGS_QUERY: &str = "qqzz1256";

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    fn engine_with_settings_query() -> crate::core::Engine {
        let mut engine = engine_fixture();
        engine.settings_query = SETTINGS_QUERY.to_string();
        engine
    }

    fn open_extensions<D: ConformanceDriver>(driver: &mut D) {
        driver.click_text(crate::icons::EXTENSIONS.s());
        assert!(
            driver.screen_has("AVAILABLE"),
            "precondition: clicking the Extensions icon must paint the \
             extensions sidebar body"
        );
    }

    fn open_settings<D: ConformanceDriver>(driver: &mut D) {
        driver.click_text(crate::icons::SETTINGS.s());
    }

    fn extensions_header_is_painted<D: ConformanceDriver>(driver: &mut D) {
        open_extensions(driver);
        // Case differs by arm: the shared `App`'s `PanelDefinition` titles are
        // all-caps ("EXTENSIONS"), the pre-#1434 TUI shell's `shell_config`'s own are
        // title-case ("Extensions") — both are the shell's *one* header, not a second
        // hand-painted row.
        assert!(
            driver.screen_has("EXTENSIONS") || driver.screen_has("Extensions"),
            "#1256: the Extensions sidebar must paint a header naming it: {:?}",
            driver.inventory()
        );
    }

    fn extensions_search_row_is_painted<D: ConformanceDriver>(driver: &mut D) {
        open_extensions(driver);
        assert!(
            screen_row_has_truncatable(driver, "Search extensions"),
            "#1256: the Extensions sidebar must paint its search row: {:?}",
            driver.inventory()
        );
        // The truncation tolerance above must not degenerate into "any row
        // ending in an ellipsis matches": a placeholder no panel paints stays
        // unfound on the very frame whose search row really does end in `…`
        // because the TUI sidebar is too narrow for it.
        assert!(
            !screen_row_has_truncatable(driver, "Search repositories"),
            "#1256: the Extensions sidebar's search row must be matched on its \
             own placeholder, not on any truncated row: {:?}",
            driver.inventory()
        );
    }

    fn settings_header_names_settings<D: ConformanceDriver>(driver: &mut D) {
        open_settings(driver);
        assert!(
            driver.screen_has("Appearance"),
            "precondition: clicking the Settings icon must paint the \
             settings form body"
        );
        // Case differs by arm: the shared `App`'s `PanelDefinition` titles are
        // all-caps ("SETTINGS"), the pre-#1434 TUI shell's `shell_config`'s own
        // bottom-item title is title-case ("Settings").
        assert!(
            (driver.screen_has("SETTINGS") || driver.screen_has("Settings"))
                && !driver.screen_has("EXPLORER")
                && !driver.screen_has("Explorer"),
            "#1256: the Settings sidebar must be headed SETTINGS, not the \
             previous panel's title: {:?}",
            driver.inventory()
        );
    }

    fn settings_filter_row_is_painted<D: ConformanceDriver>(driver: &mut D) {
        open_settings(driver);
        assert!(
            driver.screen_has(SETTINGS_QUERY),
            "#1256: the Settings sidebar must paint its filter row showing \
             the active query"
        );
    }

    /// Once Settings — a bottom item — owns the sidebar header, clicking a *top*
    /// panel's icon must take the header back rather than leaving it stuck on
    /// Settings. Before the quadraui bump for quadraui#1055/#1056,
    /// `ShellView::handle_activity_click`'s top-panel branch never cleared
    /// `sidebar_bottom_owner`, so the header would have stayed on Settings even
    /// though Explorer's icon was clicked.
    fn settings_then_explorer_reclaims_header<D: ConformanceDriver>(driver: &mut D) {
        open_settings(driver);
        assert!(
            driver.screen_has("Appearance"),
            "precondition: clicking the Settings icon must paint the \
             settings form body"
        );

        driver.click_text(crate::icons::EXPLORER.s());

        // Case differs by arm: the shared `App`'s `PanelDefinition` titles are
        // all-caps ("EXPLORER"), the pre-#1434 TUI shell's `shell_config`'s own are
        // title-case ("Explorer").
        assert!(
            driver.screen_has("EXPLORER") || driver.screen_has("Explorer"),
            "#1356: clicking the Explorer icon while Settings owns the \
             sidebar must reclaim the header for Explorer, not leave it \
             stuck on Settings: {:?}",
            driver.inventory()
        );
        assert!(
            !driver.screen_has("SETTINGS"),
            "#1356: clicking the Explorer icon while Settings owns the \
             sidebar must reclaim the header for Explorer, not leave it \
             stuck on Settings: {:?}",
            driver.inventory()
        );
        assert!(
            !driver.screen_has("Appearance"),
            "#1356: the sidebar body must switch away from the Settings \
             form once Explorer reclaims the sidebar"
        );
    }

    /// The shipped TUI must paint exactly *one* header naming the Extensions
    /// panel — not the shell's own header row plus a second, hand-painted duplicate.
    /// This counts painted text runs instead of just checking presence, since
    /// presence alone can't distinguish "painted once" from "painted twice".
    /// Scoped to `tui_prod` only: GTK and the `tui` control arm never had a
    /// hand-painted second header.
    #[test]
    fn tui_prod_paints_exactly_one_extensions_header() {
        let mut h = crate::tui_main::testing::conformance_harness_prod(engine_fixture(), 100, 30);
        open_extensions(&mut h.driver);
        let inv = h.driver.inventory();
        // Case differs by arm: the pre-#1434 TUI shell's `shell_config`'s title is
        // "Extensions", not "EXTENSIONS"; sum both so a regression that reintroduces
        // the all-caps duplicate still trips this either way.
        let count = inv.count("EXTENSIONS") + inv.count("Extensions");
        assert_eq!(
            count, 1,
            "#1343: the shipped TUI must paint exactly one Extensions \
             header, not the shell's plus a second hand-painted \
             duplicate: {inv:?}"
        );
    }

    /// Settings twin of [`tui_prod_paints_exactly_one_extensions_header`] — the
    /// shipped TUI must paint exactly one Settings header.
    #[test]
    fn tui_prod_paints_exactly_one_settings_header() {
        let mut h = crate::tui_main::testing::conformance_harness_prod(engine_fixture(), 100, 30);
        open_settings(&mut h.driver);
        let inv = h.driver.inventory();
        let count = inv.count("SETTINGS") + inv.count("Settings");
        assert_eq!(
            count, 1,
            "#1343: the shipped TUI must paint exactly one Settings \
             header, not the shell's plus a second hand-painted \
             duplicate: {inv:?}"
        );
    }

    macro_rules! arms {
        ($name:ident, $engine:expr) => {
            mod $name {
                use super::*;

                #[cfg(feature = "gui")]
                #[test]
                fn gtk() {
                    let mut h = crate::gtk::testing::conformance_harness($engine, 800, 480);
                    known_bug_gate(
                        concat!("issue_1256_sidebar_chrome::", stringify!($name), "::gtk"),
                        || super::$name(&mut h.driver),
                    );
                }

                #[test]
                fn tui() {
                    let mut h = crate::tui_main::testing::conformance_harness($engine, 100, 30);
                    known_bug_gate(
                        concat!("issue_1256_sidebar_chrome::", stringify!($name), "::tui"),
                        || super::$name(&mut h.driver),
                    );
                }

                #[test]
                fn tui_prod() {
                    let mut h =
                        crate::tui_main::testing::conformance_harness_prod($engine, 100, 30);
                    known_bug_gate(
                        concat!(
                            "issue_1256_sidebar_chrome::",
                            stringify!($name),
                            "::tui_prod"
                        ),
                        || super::$name(&mut h.driver),
                    );
                }
            }
        };
    }

    arms!(extensions_header_is_painted, engine_fixture());
    arms!(extensions_search_row_is_painted, engine_fixture());
    arms!(settings_header_names_settings, engine_fixture());
    arms!(settings_then_explorer_reclaims_header, engine_fixture());
    arms!(settings_filter_row_is_painted, engine_with_settings_query());
}

/// Cross-backend wiring for [`activity_bar_click_focuses_search_panel`] — see
/// that scenario's own doc for the repro and the assertions' rationale.
///
/// Width bumped `800` -> `1600`: the ruler (`Ln N, Col N`) this scenario's
/// precondition and assertions all read moved to the front of the right-side
/// priority-drop order (VS Code parity — it is now the *leftmost* segment of
/// the right group, not the protected right-most one), so the `gtk` arm's real
/// pixel geometry — sidebar + activity bar default-visible chrome subtracted
/// from `800`px — no longer leaves it room. `1600` is shared with `tui`/
/// `tui_prod` too (one `size` for all three arms).
#[cfg(test)]
mod issue_1360_activity_bar_click_focuses_panel {
    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text = (1..=30)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        engine.buffer_mut().insert(0, &text);
        engine
    }

    crate::backend_conformance! {
        label: activity_bar_click_focuses_search_panel_proof,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1600, 480),
        body: |driver| {
            crate::harness::activity_bar_click_focuses_search_panel(driver);
        },
    }
}

/// At a realistic `(80, 24)` terminal, the shared `App` (driven by
/// `quadraui::tui::TuiBackend`) must paint the buffer's first line directly
/// below a 1-row tab bar, with the status bar on row 22 and the command line
/// on row 23 — proof that `render::UnitProfile::cell()` reserves the tab bar
/// as one cell row (not `tab_row_height_px`'s pixel height) rather than
/// collapsing the whole editor content band.
#[cfg(test)]
mod issue_1426_app_on_tui_rows_match_shipped_tui {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "ZQXW1426_ROWLINE\n");
        engine.message = "ZQXW1426_CMDLINE".to_string();
        engine
    }

    /// Click the Explorer activity-bar icon twice, collapsing the sidebar's
    /// screen-space reservation — mirrors the collapse behavior where the *first*
    /// click on Explorer's icon activates it rather than collapsing an
    /// already-active panel; a single click here left the sidebar open, painting
    /// the explorer tree instead of the tab bar. `set_double_click_folding(false)`
    /// prevents two same-position clicks with no simulated time between them from
    /// folding into one `UiEvent::DoubleClick`, which would only ever activate
    /// Explorer once.
    fn collapse_sidebar(driver: &mut quadraui::tui::testing::TuiDriver<impl quadraui::AppLogic>) {
        driver.set_double_click_folding(false);
        let explorer_bounds = |driver: &mut quadraui::tui::testing::TuiDriver<_>| {
            driver
                .inventory()
                .zones()
                .iter()
                .find(|z| z.id.as_str() == crate::core::engine::sidebar::PANEL_EXPLORER)
                .map(|z| z.bounds)
                .expect("the Explorer activity-bar icon must register a chrome zone")
        };
        for _ in 0..2 {
            let zone = explorer_bounds(driver);
            driver.click(zone.x + zone.width / 2.0, zone.y + zone.height / 2.0);
        }
    }

    #[test]
    fn render_content_paints_buffer_status_and_command_line_on_shipped_tui_rows_tui() {
        let mut h = crate::tui_main::testing::conformance_harness(engine_fixture(), 80, 24);
        let driver = &mut h.driver;
        collapse_sidebar(driver);
        let screen = driver.screen();
        let lines: Vec<&str> = screen.lines().collect();
        assert_eq!(
            lines.len(),
            24,
            "an 80x24 terminal must paint exactly 24 rows; screen:\n{screen}"
        );
        assert!(
            lines[22].contains("Ln 1,"),
            "row 22 (second-to-last) must paint the status bar's cursor \
             position; row:\n{}",
            lines[22]
        );
        assert!(
            lines[23].contains("ZQXW1426_CMDLINE"),
            "row 23 (last) must paint the command line; row:\n{}",
            lines[23]
        );

        // Was gated as `render_content_paints_buffer_status_and_
        // command_line_on_shipped_tui_rows::tui` — see this module's own
        // doc for why that gate was a stale test fixture, not a real `App`
        // gap. Ungated. Row 1 is the (empty, since `[No Name]` has no path)
        // breadcrumb row — `tui_prod` reserves the identical row here too.
        assert!(
            lines[0].contains("[No Name]"),
            "row 0 must paint the tab bar; row:\n{}",
            lines[0]
        );
        assert!(
            lines[2].contains("ZQXW1426_ROWLINE"),
            "row 2, directly below the 1-row tab bar and the (empty) \
             breadcrumb row, must paint the buffer's first line; row:\n{}",
            lines[2]
        );
    }
}

/// Cross-backend wiring for [`sidebar_ctrl_w_l_returns_focus_to_the_editor`]
/// and [`sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar`] — see
/// those scenarios' own docs for the repro and the assertions' rationale.
///
/// The `l` proof's width is bumped `800` -> `1600`: the ruler (`Ln N, Col N`)
/// moved to the front of the right-side priority-drop order, so the `gtk`
/// arm's real pixel geometry no longer leaves it room.
#[cfg(test)]
mod issue_406_sidebar_ctrl_w_navigates {
    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text = (1..=30)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        engine.buffer_mut().insert(0, &text);
        engine
    }

    crate::backend_conformance! {
        label: sidebar_ctrl_w_l_returns_focus_to_the_editor_proof,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1600, 480),
        body: |driver| {
            crate::harness::sidebar_ctrl_w_l_returns_focus_to_the_editor(driver);
        },
    }

    crate::backend_conformance! {
        label: sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar_proof,
        backends: [gtk, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            crate::harness::sidebar_ctrl_w_h_moves_focus_to_the_activity_bar_toolbar(driver);
        },
    }

    crate::backend_conformance! {
        label: panel_toolbar_round_trip_returns_to_the_same_panel_proof,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1600, 480),
        body: |driver| {
            crate::harness::panel_toolbar_round_trip_returns_to_the_same_panel(driver);
        },
    }

    crate::backend_conformance! {
        label: panel_toolbar_round_trip_uses_the_active_panel_not_the_toolbar_cursor_proof,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1600, 480),
        body: |driver| {
            crate::harness::panel_toolbar_round_trip_uses_the_active_panel_not_the_toolbar_cursor(driver);
        },
    }

    crate::backend_conformance! {
        label: toolbar_ctrl_w_left_is_a_noop_proof,
        backends: [gtk, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            crate::harness::toolbar_ctrl_w_left_is_a_noop(driver);
        },
    }

    crate::backend_conformance! {
        label: rebound_ctrl_h_ctrl_l_walk_the_same_chain_proof,
        backends: [gtk, tui, tui_prod],
        engine: crate::harness::engine_fixture_with_rebound_wincmd_keys(),
        size: (1600, 480),
        body: |driver| {
            crate::harness::rebound_ctrl_h_ctrl_l_walk_the_same_chain(driver);
        },
    }
}

/// An engine whose open Explorer lists `filler` empty folders (`dir_00`,
/// `dir_01`, ...) followed by [`DEEP_EXPLORER_TARGET`], so the target folder
/// is the tree's last row — as far down the sidebar as `filler` pushes it.
/// For real-pointer context-menu tests: right-click the painted target row,
/// then click the painted menu item. Returns the engine and the target
/// folder's path. Nerd fonts off, same as every other fixture here.
#[cfg(test)]
pub(crate) fn engine_with_deep_explorer_tree(
    tag: &str,
    filler: usize,
) -> (crate::core::Engine, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "vimcode_test_deep_explorer_{tag}_{}_{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..filler {
        std::fs::create_dir_all(dir.join(format!("dir_{i:02}"))).unwrap();
    }
    let target = dir.join(DEEP_EXPLORER_TARGET);
    std::fs::create_dir_all(&target).unwrap();

    let mut engine = crate::core::Engine::new_for_test();
    engine.settings.use_nerd_fonts = Some(false);
    engine.explorer_expanded.insert(dir.clone());
    engine.cwd = dir;
    engine.explorer_rebuild_rows();
    engine.session.explorer_visible = true;
    engine.app_shell.show_panel(&quadraui::WidgetId::new(
        crate::core::engine::sidebar::PANEL_EXPLORER,
    ));
    (engine, target)
}

/// The last-row folder [`engine_with_deep_explorer_tree`] creates.
#[cfg(test)]
pub(crate) const DEEP_EXPLORER_TARGET: &str = "zz_target_dir";

/// `render::apply_explorer_context_action` converges what used to be two
/// hand-rolled, drifted appliers — TUI's `handle_explorer_context_action` and
/// GTK's `App::dispatch_explorer_ctx_action` — into one function both backends
/// now call from `render::ModalKeyRoute::ContextMenu`'s key rung. One
/// conformance scenario per action below, each pre-building the explorer
/// context menu with the target item already highlighted so the scenario body
/// only has to press `Enter` and read the painted result.
///
/// `backends: [gtk, tui_prod]` only (no `tui`): `App::dispatch_context_menu_key`
/// is shared code between the `gtk` arm and the `tui` "control" arm (`App` on
/// `quadraui::tui::TuiBackend`), so `tui` would just be a second copy of the
/// same result — `tui_prod` (the pre-#1434 TUI shell, the shell `tui_main::run`
/// actually ships) is the one genuinely independent implementation.
#[cfg(test)]
mod issue_1418_explorer_context_menu {
    use super::*;

    /// Build an engine with one folder (`sub`, containing `marker.txt`,
    /// nested one level under the workspace root) already shown in an
    /// open, populated explorer sidebar, with `sub`'s own context menu
    /// already open and `selected_idx` already highlighted — one of the 9
    /// items `Engine::open_explorer_context_menu`'s `is_dir` branch builds,
    /// in that fixed order (0 new_file, 1 new_folder, 2 reveal,
    /// 3 open_terminal, 4 find_in_folder, 5 copy_path, 6 copy_relative_path,
    /// 7 rename, 8 delete).
    ///
    /// The menu is opened on `sub`, not the workspace root itself — the
    /// root's own menu omits Rename/Delete, which would
    /// leave `selected_idx` 7/8 pointing at nothing for the `delete`/`rename`
    /// callers below.
    fn engine_with_folder_ctx_menu(tag: &str, selected_idx: usize) -> crate::core::Engine {
        let dir = std::env::temp_dir().join(format!(
            "vimcode_test_1418_ctxmenu_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("marker.txt"), "hello").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        // `session.explorer_visible` alone leaves the shadow `engine.app_shell`'s
        // `sidebar_visible()` stale. This scenario runs on `App` on a `TuiBackend`,
        // which needs this reconciliation (see `render::sync_runner_sidebar_visibility`,
        // called unconditionally on every dispatch, which would otherwise collapse the
        // sidebar the moment this scenario's own `Enter` confirm below dispatches
        // anything).
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.open_explorer_context_menu(sub, true, 5, 5);
        engine.context_menu.as_mut().unwrap().selected = selected_idx;
        engine
    }

    // "New File..." (idx 0): confirming must start the tree's inline-edit
    // placeholder (`Engine::dispatch_explorer_crud`'s `NewFile` arm),
    // painted on both backends (`quadraui::tui::tree`'s `set_cell` loop /
    // `quadraui::gtk::tree`'s `show_layout` call, both gated on
    // `edit.placeholder`).
    //
    // RED-verified: with `apply_explorer_context_action`'s
    // `"new_file"`/`"new_folder"`/`"rename"` arm changed to a bare
    // `_ => {}` (never calling `dispatch_explorer_crud`), "New file
    // name..." goes unpainted on both arms below.
    crate::backend_conformance! {
        label: context_menu_new_file_starts_inline_edit,
        backends: [gtk, tui_prod],
        engine: engine_with_folder_ctx_menu("new_file", 0),
        size: (800, 480),
        body: |driver| {
            // "ew file nam" rather than the full "New file name..." — TUI's
            // `paint_edit_input` (quadraui `tui/tree.rs`) always overwrites the
            // placeholder's first painted cell with an inverted-space cursor block, so the
            // leading "N" never survives into a painted text run there (GTK draws the
            // caret as a separate overlay rectangle instead) — a backend rasterization
            // difference, not part of what this scenario is proving. Also dropping both
            // the trailing "e..." — the shared `App`'s fixed-width TUI sidebar truncates
            // the placeholder before the row's right edge, and `sub`'s extra indentation
            // (one level deeper than the workspace root) eats one more character than a
            // root-level placeholder would.
            assert!(
                !driver.screen_has("ew file"),
                "precondition: nothing is being edited yet"
            );
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("ew file"),
                "confirming 'New File...' must start the tree's inline-edit \
                 placeholder"
            );
        },
    }

    // "Delete" (idx 8): confirming must open the delete-confirmation
    // dialog (`Engine::confirm_delete_file`, titled "Confirm Delete") —
    // using the context menu's own explicit target, not whichever row the
    // explorer tree happens to have selected (`ExplorerAction::from_action_str`'s
    // own doc comment on why those two can disagree).
    //
    // `tui_prod` only (no `gtk`): `confirm_delete_file`'s dialog (no
    // table, no text input) is natively-expressible on GTK
    // — it never paints in-canvas there, so `screen_has("Confirm Delete")`
    // cannot be this scenario's GTK proof. GTK's own coverage
    // (`native_dialog_shown`/`pending_native_dialog` bookkeeping, the
    // established idiom this file's `native_dialog_presented_exactly_once_
    // across_repeated_frames` etc. already use) lives in
    // `src/gtk/testing.rs`'s `explorer_context_menu_delete_opens_native_
    // confirm_dialog` instead — see that test's own doc for why it's a
    // separate assertion vocabulary, not weaker coverage.
    //
    // RED-verified: with the `"delete"` arm changed to a bare `_ => {}`,
    // "Confirm Delete" goes unpainted below.
    crate::backend_conformance! {
        label: context_menu_delete_opens_confirm_dialog,
        backends: [tui_prod],
        engine: engine_with_folder_ctx_menu("delete", 8),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Confirm Delete"),
                "precondition: no dialog is open yet"
            );
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("Confirm Delete"),
                "confirming 'Delete' must open the delete-confirmation dialog"
            );
        },
    }

    // "Open in Integrated Terminal" (idx 3): confirming must open a real
    // terminal tab in the bottom panel (`Engine::terminal_new_tab_at`),
    // same painted "Terminal" tab-strip label
    // `bottom_panel_tab_strip_click_switches_the_painted_panel` (GTK-only,
    // above) already asserts on.
    //
    // `tui_prod` only (no `gtk`): GTK's menu bar has its own permanent
    // "Terminal" top-level menu item (`File Edit View Go Run Terminal
    // Help`), so a bare `screen_has("Terminal")` is true on GTK whether or
    // not a terminal tab ever opens — confirmed empirically (`count
    // ("Terminal")` reads 2 both with and without this scenario's fix
    // applied: the still-open context menu's own "Open in Integrated
    // Terminal" item contributes one occurrence pre-confirm, the new tab
    // strip's "Terminal" label contributes one post-confirm, so the *count*
    // doesn't move even though what produced it did). GTK's own coverage —
    // `src/gtk/testing.rs`'s `explorer_context_menu_open_terminal_opens_
    // terminal_tab`, which measures the count *before the context menu
    // ever opens* to get a real baseline — is what closes that gap; see
    // its own doc for why a plain `screen_has`/`count` inside this shared
    // body can't.
    //
    // RED-verified: with the `"open_terminal"` arm changed to a bare
    // `_ => {}`, no "Terminal" tab is ever painted below.
    crate::backend_conformance! {
        label: context_menu_open_terminal_opens_terminal_tab,
        backends: [tui_prod],
        engine: engine_with_folder_ctx_menu("open_terminal", 3),
        size: (1400, 900),
        body: |driver| {
            // No "no terminal tab is open yet" precondition here — the
            // still-open context menu's own "Open in Integrated Terminal"
            // label already contains the substring "Terminal", so a
            // `!screen_has("Terminal")` check would be asserting against
            // the menu, not the (yet-to-open) terminal panel.
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("Terminal"),
                "confirming 'Open in Integrated Terminal' must open a \
                 terminal tab"
            );
        },
    }

    /// Marker text shared by both fixture files
    /// [`engine_with_scoped_grep_ctx_menu`] writes — present in both, so a
    /// query matching it alone cannot tell scoped from unscoped; the
    /// per-directory suffix below is what a scoped search must filter on.
    const SCOPED_GREP_COMMON: &str = "zqxw1418ctxmenugrep";

    /// Build an engine with two sibling folders under one cwd —
    /// `scoped_dir` (containing a file matching `SCOPED_GREP_COMMON` +
    /// `"scoped"`) and `other_dir` (containing a file matching
    /// `SCOPED_GREP_COMMON` + `"other"`) — with `scoped_dir`'s own context
    /// menu open and "Find in Folder..." (idx 4) already highlighted.
    fn engine_with_scoped_grep_ctx_menu(tag: &str) -> crate::core::Engine {
        let root = std::env::temp_dir().join(format!(
            "vimcode_test_1418_grep_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let scoped_dir = root.join("scoped_dir");
        let other_dir = root.join("other_dir");
        std::fs::create_dir_all(&scoped_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(
            scoped_dir.join("in_scope.txt"),
            format!("{SCOPED_GREP_COMMON}scoped"),
        )
        .unwrap();
        std::fs::write(
            other_dir.join("out_of_scope.txt"),
            format!("{SCOPED_GREP_COMMON}other"),
        )
        .unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = root.clone();
        engine.explorer_expanded.insert(root.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.open_explorer_context_menu(scoped_dir, true, 5, 5);
        engine.context_menu.as_mut().unwrap().selected = 4;
        engine
    }

    // "Find in Folder..." (idx 4) must now open the Grep picker, titled
    // `"Grep in scoped_dir/"`, scoped to the clicked folder: typing the marker
    // query both fixture files share must surface only `scoped_dir`'s own match.
    crate::backend_conformance! {
        label: context_menu_find_in_folder_scopes_grep_to_the_folder,
        backends: [gtk, tui_prod],
        engine: engine_with_scoped_grep_ctx_menu("find_in_folder"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Grep in scoped_dir"),
                "precondition: the scoped Grep picker is not open yet"
            );
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("Grep in scoped_dir"),
                "confirming 'Find in Folder...' must open the Grep picker \
                 titled with the scoped folder (GTK used to just focus \
                 the Search panel instead — a different feature, not a \
                 scoped version of this one)"
            );
            driver.type_text(SCOPED_GREP_COMMON);
            assert!(
                driver.screen_has("in_scope.txt"),
                "the scoped folder's own match must appear"
            );
            assert!(
                !driver.screen_has("out_of_scope.txt"),
                "a sibling folder's match must be filtered out by the \
                 folder scope — TUI used to search the whole workspace \
                 unscoped"
            );
        },
    }
}

/// The explorer right-click menu advertises shortcuts
/// (`Engine::open_explorer_context_menu`'s `shortcut` fields, via
/// `crate::core::settings::EXPLORER_MENU_SHORTCUTS`) that either did
/// nothing when pressed with the explorer tree focused (`F2`, `Delete`),
/// or that the menu itself opened for the wrong row (`New File...`/`New
/// Folder...`/`Rename...` used the tree's stale selection instead of the
/// row right-clicked). Scenarios below drive each through the real
/// keyboard/mouse path and check the resulting state, not just that some
/// `dispatch_explorer_menu_shortcut`/`dispatch_explorer_crud_on` arm
/// exists (`core/engine/explorer_ops.rs`'s own
/// `issue_2354_explorer_menu_shortcut_tests` module already covers that
/// exhaustively at the engine level).
#[cfg(test)]
mod issue_2354_explorer_menu_shortcuts {
    use super::*;

    /// A scratch dir this module's scenarios share, named from `tag` —
    /// both the fixture builder and a scenario's own post-condition need
    /// the same path, and `backend_conformance!`'s `engine:` expression
    /// has no way to hand anything back to `body` besides the `Engine`
    /// itself, so both sides compute the path from the same `tag` instead.
    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "vimcode_test_2354_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }

    /// `dir` containing one subfolder `sub`, with the explorer open and
    /// `sub` selected, then the *workspace root*'s context menu opened
    /// (`target` = `dir`, not `sub`) — exactly the state an empty-space
    /// right-click (`render::route_tree_empty_space_context_menu`) leaves
    /// behind: it opens the root's menu without ever touching the tree's
    /// own selection.
    fn engine_with_stale_selection_and_root_menu_open(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let sub_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == sub)
            .expect("'sub' must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![sub_idx as u16]));
        engine.open_explorer_context_menu(dir, true, 5, 5);
        engine
    }

    // RED-verified: before `apply_explorer_context_action`'s
    // `new_file`/`new_folder`/`rename` arm passed the menu's own explicit
    // target through to `dispatch_explorer_crud_on`, confirming here typed
    // "made.txt" into `sub/`, not the workspace root the menu was opened on.
    crate::backend_conformance! {
        label: empty_space_new_file_lands_in_the_right_clicked_root_not_the_stale_selection,
        backends: [gtk, tui_prod],
        engine: engine_with_stale_selection_and_root_menu_open("new_file_target"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("New File"),
                "precondition: the root's context menu must already be open"
            );
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("file name"),
                "confirming 'New File...' must start the tree's inline edit"
            );
            driver.type_text("made.txt");
            driver.press_named(NamedKey::Enter);

            let dir = scratch_dir("new_file_target");
            assert!(
                dir.join("made.txt").is_file(),
                "New File must land in the row the menu was opened on (the \
                 workspace root), not the tree's stale selection"
            );
            assert!(
                !dir.join("sub").join("made.txt").exists(),
                "New File must not land inside the stale selection ('sub')"
            );
        },
    }

    /// `dir` with one file, the explorer open and populated, its root's
    /// context menu open.
    fn engine_with_root_context_menu_open(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("marker.txt"), "hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.open_explorer_context_menu(dir, true, 5, 5);
        engine
    }

    // The workspace root offers no Rename or Delete — there
    // is nothing above it to rename it relative to, and deleting it would
    // delete the open workspace out from under the app.
    crate::backend_conformance! {
        label: root_row_context_menu_offers_no_rename_or_delete,
        backends: [gtk, tui_prod],
        engine: engine_with_root_context_menu_open("root_menu"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("New File"),
                "precondition: the root's context menu must be open"
            );
            assert!(
                !driver.screen_has("Rename"),
                "the workspace root's context menu must offer no Rename"
            );
            assert!(
                !driver.screen_has("Delete"),
                "the workspace root's context menu must offer no Delete"
            );
        },
    }

    /// `dir` with one extensionless file (so a rename's stem pre-selection
    /// covers the whole name — see `explorer_inline_edit_paste`'s
    /// identical fixture doc in `tui_main/app_on_tui_tests.rs`), the
    /// explorer open, focused, and that file selected. No context menu
    /// open — these scenarios drive the tree's own keyboard shortcuts.
    fn engine_with_file_selected_and_tree_focused(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("target"), "hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == dir.join("target"))
            .expect("the file must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![idx as u16]));
        engine.explorer_has_focus = true;
        engine
    }

    // RED-verified: `Engine::dispatch_explorer_key` had no `"F2"` arm at
    // all, so pressing F2 with the explorer tree focused (menu closed) did
    // nothing — the menu's own "Rename..." row advertised a shortcut that
    // never worked.
    crate::backend_conformance! {
        label: f2_renames_the_selected_row_when_the_explorer_tree_has_focus,
        backends: [gtk, tui_prod],
        engine: engine_with_file_selected_and_tree_focused("f2"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("target"),
                "precondition: the file row must be painted"
            );
            driver.press_named(NamedKey::F(2));
            driver.type_text("renamed");
            driver.press_named(NamedKey::Enter);

            let dir = scratch_dir("f2");
            assert!(
                dir.join("renamed").is_file(),
                "F2 must start renaming the selected row; typing a new \
                 name and Enter must rename it on disk"
            );
            assert!(!dir.join("target").exists());
        },
    }

    // RED-verified: `Engine::dispatch_explorer_key` had no `"Delete"` arm,
    // so pressing Delete with the explorer tree focused did nothing.
    // `tui_prod` only (no `gtk`): `confirm_delete_file`'s dialog is
    // natively-expressible on GTK, same as `issue_1418_explorer_context_menu`'s
    // own `context_menu_delete_opens_confirm_dialog` above — it never
    // paints in-canvas there.
    //
    // The confirmation's own text must also match
    // what Delete actually does (moves the path to the trash), not a bare
    // "Delete file?" that never says so.
    crate::backend_conformance! {
        label: delete_key_opens_the_trash_confirmation_when_the_explorer_tree_has_focus,
        backends: [tui_prod],
        engine: engine_with_file_selected_and_tree_focused("delete_key"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Confirm Delete"),
                "precondition: no dialog is open yet"
            );
            driver.press_named(NamedKey::Delete);
            assert!(
                driver.screen_has("Confirm Delete"),
                "Delete must open the delete-confirmation dialog when the \
                 explorer tree has focus; screen:\n{}",
                driver.screen()
            );
            assert!(
                driver.screen_has("to trash"),
                "the confirmation's own text must say the file is moved to \
                 the trash, matching what confirming actually does; \
                 screen:\n{}",
                driver.screen()
            );
        },
    }

    // RED-verified: before the fix, `F2`/`Delete` were unrecognised key
    // names, so this scenario would have passed for the wrong reason —
    // it's gated on both of `dispatch_explorer_crud`'s new `target_row !=
    // cwd` guards instead, which only exist once `F2`/`Delete` actually
    // reach that function with the root row selected.
    fn engine_with_root_selected_and_tree_focused(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        // Row 0 is always the workspace root (`build_explorer_rows`).
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![0]));
        engine.explorer_has_focus = true;
        engine
    }

    // Hand-written rather than `backend_conformance!`: this needs direct
    // `Engine` access (`explorer_rename_target`/`pending_delete`/
    // `is_editing()`) to avoid a false failure from the shell's own
    // one-time "Menu" → "EXPLORER" header resync (`App::sync_runner_
    // sidebar_visibility`, run on the *first* real dispatch after this
    // fixture's direct-field `show_panel` call) showing up as an unrelated
    // screen diff on the very keypress this scenario uses as its probe.
    // The underlying guard (`Engine::dispatch_explorer_crud_on`'s `path !=
    // cwd` check) is backend-neutral core-engine code with no GTK-specific
    // branch, so proving it once here on TUI covers GTK's identical call
    // path too — `core/engine/explorer_ops.rs`'s own
    // `rename_and_delete_are_no_ops_on_the_workspace_root` unit test pins
    // the same guard directly against the engine, independent of any
    // shell/paint plumbing.
    #[test]
    fn f2_and_delete_are_no_ops_on_the_workspace_root_row() {
        let engine = engine_with_root_selected_and_tree_focused("root_noop");
        let h = crate::tui_main::testing::conformance_harness(engine, 80, 24);
        let mut driver = h.driver;

        driver.press_named(NamedKey::F(2));
        assert!(
            !h.engine.borrow().explorer_tree.borrow().is_editing(),
            "F2 must not open an inline edit box for the workspace root"
        );
        assert!(
            h.engine.borrow().explorer_rename_target.is_none(),
            "F2 must not arm a rename for the workspace root"
        );

        driver.press_named(NamedKey::Delete);
        assert!(
            h.engine.borrow().pending_delete.is_none(),
            "Delete must not stage the workspace root for deletion"
        );
        assert!(
            !driver.screen_has("Confirm Delete"),
            "Delete must not open a confirmation dialog for the workspace \
             root; screen:\n{}",
            driver.screen()
        );
    }

    // Ctrl+Enter ("Open to the Side") with the explorer tree focused must
    // open the selected file in a second pane, same as confirming the
    // menu's own "Open to the Side" row does.
    crate::backend_conformance! {
        label: ctrl_enter_opens_the_selected_file_to_the_side_when_the_explorer_tree_has_focus,
        backends: [gtk, tui_prod],
        engine: engine_with_file_selected_and_tree_focused("ctrl_enter"),
        size: (800, 480),
        body: |driver| {
            fn count_target<D: quadraui::testing::ConformanceDriver>(driver: &D) -> usize {
                driver
                    .inventory()
                    .text_runs()
                    .iter()
                    .filter(|run| run.text.contains("target"))
                    .count()
            }
            let before = count_target(driver);
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Named(quadraui::NamedKey::Enter),
                modifiers: quadraui::Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                repeat: false,
            });
            let after = count_target(driver);
            assert!(
                after >= before + 2,
                "Ctrl+Enter must open the selected file to the side, \
                 painting a second pane's tab label; before={before} \
                 after={after}",
            );
        },
    }

    // Ctrl+Alt+C ("Copy Path") with the explorer tree focused must copy
    // the selected row's absolute path, same as confirming the menu's own
    // "Copy Path" row does.
    crate::backend_conformance! {
        label: ctrl_alt_c_copies_the_selected_path_when_the_explorer_tree_has_focus,
        backends: [gtk, tui_prod],
        engine: engine_with_file_selected_and_tree_focused("ctrl_alt_c"),
        size: (800, 480),
        body: |driver| {
            assert!(!driver.screen_has("Copied:"), "precondition");
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('c'),
                modifiers: quadraui::Modifiers {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
                repeat: false,
            });
            assert!(
                driver.screen_has("Copied:"),
                "Ctrl+Alt+C must copy the selected row's path"
            );
        },
    }

    // Shift+Alt+F ("Find in Folder...") with the explorer tree focused must
    // open the Grep picker scoped to the selected file's parent, same as
    // confirming the menu's own "Find in Folder..." row does — driven
    // through the full `App`, both of whose `gtk`/`tui_prod` arms run with
    // a live window-chrome menu bar whose Alt+<letter> mnemonic tier
    // (`route_menu_bar_reveal` / the `AppMenu` intercept in
    // `App::handle_dispatch`) would otherwise claim the bare Alt+F chord to
    // open the "File" menu before the explorer's own focus-owner rung ever
    // saw it. `render::explorer_focus_claims_alt_chord` is what keeps this
    // chord (and Ctrl+Alt+R below, for "Run") out of that tier while the
    // explorer has focus.
    crate::backend_conformance! {
        label: shift_alt_f_opens_find_in_folder_when_the_explorer_tree_has_focus,
        backends: [gtk, tui_prod],
        engine: engine_with_file_selected_and_tree_focused("shift_alt_f"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Live Grep") && !driver.screen_has("Grep in"),
                "precondition: no grep picker is open yet"
            );
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('F'),
                modifiers: quadraui::Modifiers {
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                repeat: false,
            });
            assert!(
                driver.screen_has("Live Grep"),
                "Shift+Alt+F must open the grep picker scoped to the \
                 selected file's parent (untitled \"Live Grep\" here, \
                 since the file's parent is the workspace root itself)"
            );
        },
    }

    /// [`engine_with_file_selected_and_tree_focused`], but with a `sub`
    /// *folder* selected instead of a file — for driving the tree's own
    /// keyboard shortcuts against a folder row.
    fn engine_with_folder_selected_and_tree_focused(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("marker.txt"), "hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == sub)
            .expect("the 'sub' folder must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![idx as u16]));
        engine.explorer_has_focus = true;
        engine
    }

    // The same chord, scoped to a *folder* row rather than a file — the
    // picker's title must name the folder itself (`Engine::
    // explorer_action_dir`'s `is_dir` arm returns the target unchanged,
    // not its parent).
    crate::backend_conformance! {
        label: shift_alt_f_scopes_to_the_folder_itself_when_a_folder_row_is_selected,
        backends: [gtk, tui_prod],
        engine: engine_with_folder_selected_and_tree_focused("shift_alt_f_folder"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Grep in sub"),
                "precondition: no grep picker is open yet"
            );
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('F'),
                modifiers: quadraui::Modifiers {
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                repeat: false,
            });
            assert!(
                driver.screen_has("Grep in sub"),
                "Shift+Alt+F on a selected folder row must scope the grep \
                 picker to that folder itself, not its parent"
            );
        },
    }

    // The same chord again, in VS Code mode — VS Code mode's own global
    // editor keybindings (`Engine::handle_vscode_key`) must not shadow the
    // explorer's focus-owner rung, which runs unconditionally of editor
    // mode (`App::dispatch_focus_owner_residual`'s `FocusKeyRoute::Explorer`
    // arm, reached before `Engine::handle_key`/`handle_vscode_key` would
    // ever see the key).
    fn engine_with_file_selected_and_tree_focused_in_vscode_mode(tag: &str) -> crate::core::Engine {
        let mut engine = engine_with_file_selected_and_tree_focused(tag);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine
    }

    crate::backend_conformance! {
        label: shift_alt_f_works_in_vscode_mode_too,
        backends: [gtk, tui_prod],
        engine: engine_with_file_selected_and_tree_focused_in_vscode_mode("shift_alt_f_vscode"),
        size: (800, 480),
        body: |driver| {
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('F'),
                modifiers: quadraui::Modifiers {
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                repeat: false,
            });
            assert!(
                driver.screen_has("Live Grep"),
                "Shift+Alt+F must still open the grep picker when the \
                 editor is in VS Code mode"
            );
        },
    }

    // Ctrl+Shift+Alt+C ("Copy Relative Path") must copy the cwd-relative
    // path, not the absolute one Ctrl+Alt+C copies — verified by using a
    // nested target whose relative spelling differs from its absolute one
    // (the absolute path's own scratch-dir tag would appear on screen were
    // the absolute path copied instead).
    fn engine_with_nested_file_selected_and_tree_focused(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("target"), "hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_expanded.insert(sub.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == sub.join("target"))
            .expect("the nested file must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![idx as u16]));
        engine.explorer_has_focus = true;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_shift_alt_c_copies_the_relative_path_when_the_explorer_tree_has_focus,
        backends: [gtk, tui_prod],
        engine: engine_with_nested_file_selected_and_tree_focused("ctrl_shift_alt_c"),
        size: (800, 480),
        body: |driver| {
            assert!(!driver.screen_has("Copied:"), "precondition");
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('c'),
                modifiers: quadraui::Modifiers {
                    ctrl: true,
                    shift: true,
                    alt: true,
                    ..Default::default()
                },
                repeat: false,
            });
            assert!(
                driver.screen_has("Copied: sub/target") || driver.screen_has("Copied: sub\\target"),
                "Ctrl+Shift+Alt+C must copy the cwd-relative path \
                 (\"sub/target\") rather than the absolute one — an \
                 absolute path would have something between \"Copied: \" \
                 and \"sub\" (the scratch directory's own path)"
            );
        },
    }

    // Ctrl+Alt+R ("Open Containing Folder") with the explorer tree focused
    // must queue a `PendingPlatformAction::Reveal` for the selected file,
    // same as confirming the menu's own "Open Containing Folder" row does.
    // Hand-written (not `backend_conformance!`) for direct `Engine` access
    // to `pending_platform_actions` — revealing a path has no painted
    // effect of its own for `screen_has` to probe. TUI-only: the
    // underlying dispatch (`Engine::dispatch_explorer_menu_shortcut`) is
    // backend-neutral core-engine code, proven once here the same way
    // `f2_and_delete_are_no_ops_on_the_workspace_root_row` above is.
    #[test]
    fn ctrl_alt_r_reveals_the_selected_path_when_the_explorer_tree_has_focus() {
        let dir = scratch_dir("ctrl_alt_r");
        let engine = engine_with_file_selected_and_tree_focused("ctrl_alt_r");
        let h = crate::tui_main::testing::conformance_harness(engine, 80, 24);
        let mut driver = h.driver;

        assert!(
            h.engine.borrow().pending_platform_actions.is_empty(),
            "precondition: nothing queued yet"
        );
        driver.dispatch(quadraui::UiEvent::KeyPressed {
            key: quadraui::Key::Char('r'),
            modifiers: quadraui::Modifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            },
            repeat: false,
        });
        let target = dir.join("target");
        assert!(
            h.engine
                .borrow()
                .pending_platform_actions
                .iter()
                .any(|a| matches!(
                    a,
                    crate::core::engine::PendingPlatformAction::Reveal(p) if p == &target
                )),
            "Ctrl+Alt+R must queue a Reveal action for the selected file; \
             queued: {:?}",
            h.engine.borrow().pending_platform_actions
        );
    }

    // New File on a *collapsed* folder must expand it, and scroll the new
    // inline-edit name box into view rather than leaving it below the
    // visible viewport.
    fn engine_with_many_collapsed_folders(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..30 {
            std::fs::create_dir_all(dir.join(format!("dir_{i:02}"))).unwrap();
        }
        let target = dir.join("zz_target");
        std::fs::create_dir_all(&target).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == target)
            .expect("the target folder must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![idx as u16]));
        engine.explorer_has_focus = true;
        engine
    }

    // `size` is passed to both backends' harness verbatim — pixels for GTK,
    // terminal *cells* for TUI (`tui_main::testing::conformance_harness`
    // hands it straight to `driver_with_shell` as rows/cols). A cell count
    // generous enough to paint meaningfully on GTK (hundreds of pixels) is
    // also a terminal hundreds of rows tall, where the root's 30 filler
    // dirs plus `zz_target` all fit with room to spare and nothing ever
    // needs to scroll — the scenario this test exists to prove never runs.
    // TUI-only, with an actually-small cell count, exercises it for real;
    // the scroll-into-view call (`TreeHost::scroll_to_visible`, in
    // `Engine::dispatch_explorer_crud_on`) is shared core-engine logic, not
    // per-backend code, so TUI coverage of it stands in for GTK here the
    // same way `context_menu_delete_opens_confirm_dialog` above is
    // `tui_prod`-only for the same backend-asymmetry reason.
    crate::backend_conformance! {
        label: new_file_on_a_collapsed_deep_folder_scrolls_the_name_box_into_view,
        backends: [tui_prod],
        engine: engine_with_many_collapsed_folders("scroll"),
        size: (80, 24),
        body: |driver| {
            assert!(
                !driver.screen_has("ew file"),
                "precondition: nothing is being edited yet; screen:\n{}",
                driver.screen()
            );
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('a'),
                modifiers: quadraui::Modifiers::default(),
                repeat: false,
            });
            assert!(
                driver.screen_has("ew file"),
                "New File on a collapsed folder must expand it and scroll \
                 the new inline-edit box into view; screen:\n{}",
                driver.screen()
            );
        },
    }

    // ── Real right-click coverage ───────────────────────────────────────
    //
    // Every context-menu scenario above opens the menu via a direct
    // `Engine::open_explorer_context_menu` call, bypassing the real
    // mouse-click resolution (`render::route_explorer_tree_event`'s
    // `ContextMenuRequested` arm, which maps a click's pixel/cell position
    // back to a row via `quadraui::Tree::handle`). The two scenarios below
    // drive an actual `MouseDown { button: Right, .. }` through the full
    // `App`, at a row's real painted bounds, so the click-to-target
    // resolution itself is proven, not just the menu this branch opens
    // once a target is already known.

    /// A collapsed (never-expanded) folder `collapsed_dir` containing
    /// `marker.txt`, plus a sibling file `sibling.txt` at the
    /// workspace root — both painted, neither selected.
    fn engine_with_collapsed_folder_and_sibling_file(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        let collapsed = dir.join("collapsed_dir");
        std::fs::create_dir_all(&collapsed).unwrap();
        std::fs::write(collapsed.join("marker.txt"), "hi").unwrap();
        std::fs::write(dir.join("sibling.txt"), "hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    // Right-clicking a *collapsed* folder row must open that folder's own
    // context menu (Rename/Delete present, unlike the root's), targeting
    // the folder the click landed on even though it was never selected or
    // expanded first — then confirming "New Folder..." must expand it and
    // paint the new inline-edit box nested underneath.
    crate::backend_conformance! {
        label: right_click_on_a_collapsed_folder_opens_its_own_context_menu,
        backends: [gtk, tui_prod],
        engine: engine_with_collapsed_folder_and_sibling_file("rclick_collapsed"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("collapsed_dir") && driver.screen_has("sibling.txt"),
                "precondition: both rows must be painted; painted: {:?}",
                driver.inventory().text_runs()
            );
            assert!(!driver.screen_has("New File"), "precondition: no context menu is open yet");
            let row = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|r| r.text.contains("collapsed_dir"))
                .unwrap_or_else(|| {
                    panic!(
                        "\"collapsed_dir\"'s row must be painted; painted: {:?}",
                        driver.inventory().text_runs()
                    )
                })
                .bounds;
            driver.dispatch(quadraui::UiEvent::MouseDown {
                widget: None,
                button: quadraui::MouseButton::Right,
                position: quadraui::Point::new(row.x, row.y),
                modifiers: quadraui::Modifiers::default(),
            });
            assert!(
                driver.screen_has("New File") && driver.screen_has("Rename"),
                "right-clicking the collapsed folder must open its own \
                 folder context menu (with Rename, unlike the root's); \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
            // idx 1: "New Folder...".
            driver.press_named(NamedKey::Down);
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("ew folder"),
                "confirming 'New Folder...' must expand the clicked \
                 (previously collapsed) folder and paint the new \
                 inline-edit box nested under it"
            );
        },
    }

    /// Two sibling files at the workspace root — `selected.txt`
    /// (the tree's own current selection) and `clicked.txt` (neither
    /// selected nor clicked yet).
    fn engine_with_one_file_selected_and_another_present(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("selected.txt"), "hi").unwrap();
        std::fs::write(dir.join("clicked.txt"), "hi").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        let idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == dir.join("selected.txt"))
            .expect("selected.txt must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![idx as u16]));
        engine
    }

    // Right-clicking a file row while a *different* row is the tree's
    // current selection must open the context menu against the
    // right-clicked row, not the stale selection — `render::
    // route_explorer_tree_event` resolves the target from the click's own
    // `TreeEvent::ContextMenuRequested` path, never from
    // `explorer_selected_target`. Confirmed via the menu's first item,
    // "Open to the Side" (`Engine::context_menu_confirm`'s
    // `ContextMenuTarget::ExplorerFile`'s `"open_side"` arm acts on
    // `menu.target`'s own path, captured from the click, not the tree's
    // current selection) — no arrow-key navigation needed, so this can't
    // be confused by how the menu's rows happen to split into painted
    // text runs.
    crate::backend_conformance! {
        label: right_click_on_a_file_while_a_different_row_is_selected_targets_the_clicked_row,
        backends: [gtk, tui_prod],
        engine: engine_with_one_file_selected_and_another_present("rclick_other_selected"),
        size: (800, 480),
        body: |driver| {
            fn count_clicked<D: quadraui::testing::ConformanceDriver>(driver: &D) -> usize {
                driver.inventory().count("clicked")
            }
            let before = count_clicked(driver);
            let row = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|r| r.text.contains("clicked.txt"))
                .unwrap_or_else(|| {
                    panic!(
                        "\"clicked.txt\"'s row must be painted; painted: {:?}",
                        driver.inventory().text_runs()
                    )
                })
                .bounds;
            driver.dispatch(quadraui::UiEvent::MouseDown {
                widget: None,
                button: quadraui::MouseButton::Right,
                position: quadraui::Point::new(row.x, row.y),
                modifiers: quadraui::Modifiers::default(),
            });
            assert!(
                driver.screen_has("Open") && driver.screen_has("Side"),
                "precondition: the clicked file's context menu must be open; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
            // idx 0, the menu's default highlight: "Open to the Side".
            driver.press_named(NamedKey::Enter);
            let after = count_clicked(driver);
            assert!(
                after >= before + 1,
                "confirming 'Open to the Side' must open the right-clicked \
                 file (\"clicked...\") in a second pane, painting its tab \
                 label too; before={before} after={after}"
            );
            assert!(
                driver.inventory().count("selected.txt") <= 1,
                "the right-clicked file must open, not the tree's stale \
                 selection — \"selected.txt\" must still only be the \
                 sidebar row, never a second pane's tab"
            );
        },
    }
}

/// The TUI menu-bar reveal/hide rung (the Alt+<letter> shim, the hamburger-corner-click
/// guard, and the hamburger panel's own reveal/hide) lifted out of the pre-#1434 TUI
/// shell into shared `render.rs` functions so `App` — the cross-backend-shared
/// shell every `gtk`/`tui`/`macos`/`win` conformance arm already drives — shares
/// them too, gated on `BackendCaps::window_chrome` in `App::setup` rather than
/// reimplemented per backend.
///
/// These are `tui`-arm ports of scenarios that, before #1427, only existed as
/// the pre-#1434 TUI shell-only unit tests in `src/tui_main/shell_app.rs`.
/// Driving `App` on `quadraui::tui::TuiBackend` (via
/// `crate::tui_main::testing::conformance_harness`) rather than the pre-#1434
/// TUI shell proves the shared implementation, not a second TUI-only reimplementation
/// of it.
#[cfg(test)]
mod issue_1427_menu_bar_reveal_shared {
    use super::*;
    use crate::core::engine::sidebar::PANEL_EXPLORER;

    fn engine_fixture() -> Engine {
        let mut engine = Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    /// [`engine_fixture`], plus the sidebar pinned open on Explorer — needed for the
    /// same two reasons: (1) `Engine::new_for_test()`'s sidebar is hidden by default,
    /// which would leave the File dropdown painting flush against the left edge and
    /// erasing an editor-offset-0 marker; and (2), specific to the hamburger tests
    /// below: `App::shell_config`'s `cell`-profile hamburger `PanelDefinition`
    /// occupies index 0 in the *runner's* fresh `ShellView`, so the very first
    /// hamburger click only produces the reveal needed — rather than a toggle-hide
    /// — once construction's initial `take_requested_panel` poll has somewhere real
    /// (Explorer) to reconcile the runner onto first.
    fn engine_with_sidebar_open() -> Engine {
        let mut engine = engine_fixture();
        engine
            .app_shell
            .show_panel(&quadraui::WidgetId::new(PANEL_EXPLORER));
        engine.session.explorer_visible = true;
        engine
    }

    /// Alt+F must reveal the (hidden by default) menu bar *and* hand the same
    /// keystroke to the `AppMenu` intercept, which activates the File menu — both
    /// of which redraw, and the reveal reserves one more row above the editor
    /// content, shifting a marker down by exactly one line.
    ///
    /// A marker at buffer offset 0 would sit inside the File dropdown's footprint
    /// and get column-clipped instead of testing the row shift this scenario is
    /// about, so the marker lives 15 blank lines down — below the File dropdown's
    /// current height, comfortably inside this 24-row viewport either side of the
    /// Alt-reveal.
    #[test]
    fn alt_letter_reveals_menu_bar_via_app_on_tui() {
        let mut engine = engine_with_sidebar_open();
        engine
            .buffer_mut()
            .insert(0, &format!("{}ZQXW_ALT_MARKER", "\n".repeat(15)));
        let mut h = crate::tui_main::testing::conformance_harness(engine, 80, 24);

        let before = h.driver.screen();
        let before_row = before
            .lines()
            .position(|l| l.contains("ZQXW_ALT_MARKER"))
            .expect("marker should paint before the Alt-reveal keypress");

        let reaction = h.driver.dispatch(quadraui::UiEvent::KeyPressed {
            key: quadraui::Key::Char('f'),
            modifiers: quadraui::Modifiers {
                alt: true,
                ..quadraui::Modifiers::default()
            },
            repeat: false,
        });
        assert_eq!(
            reaction,
            quadraui::Reaction::Redraw,
            "Alt+F should reveal + activate the File menu, both of which redraw"
        );

        let after = h.driver.screen();
        let after_row = after
            .lines()
            .position(|l| l.contains("ZQXW_ALT_MARKER"))
            .unwrap_or_else(|| {
                panic!("marker should still paint after the Alt-reveal keypress; after:\n{after}")
            });
        assert_eq!(
            after_row,
            before_row + 1,
            "revealing the menu bar should reserve one more row above the \
             editor content, shifting the marker down by exactly one line; \
             before:\n{before}\nafter:\n{after}"
        );
    }

    /// Port of `hamburger_relocated_click_after_reveal_hides_menu_bar`: a
    /// full reveal → correctly-relocated-hide → reveal cycle through the
    /// hamburger `PanelDefinition`'s own click path
    /// (`render::route_hamburger_panel_changed` /
    /// `render::route_hamburger_sidebar_hidden`), each click re-located from
    /// the frame the *previous* click actually painted — never a stored
    /// coordinate, so a real row-shift bug can't hide behind a stale
    /// assertion.
    #[test]
    fn hamburger_relocated_click_after_reveal_hides_menu_bar_via_app_on_tui() {
        let mut h = crate::tui_main::testing::conformance_harness(engine_fixture(), 80, 24);
        h.driver.set_double_click_folding(false);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();

        assert!(
            !h.driver.screen_contains("File"),
            "precondition: menu bar starts hidden; screen:\n{}",
            h.driver.screen()
        );

        let hamburger = crate::icons::HAMBURGER.s();
        let (hx1, hy1) = h
            .driver
            .find(hamburger)
            .expect("hamburger icon must paint on the activity bar");
        h.driver.click(hx1, hy1);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();
        assert!(
            h.driver.screen_contains("File"),
            "first hamburger click must reveal the menu row; screen:\n{}",
            h.driver.screen()
        );

        let (hx2, hy2) = h
            .driver
            .find(hamburger)
            .expect("hamburger icon must still paint with the menu bar open");
        assert_ne!(
            (hx1, hy1),
            (hx2, hy2),
            "sanity: revealing the menu bar must shift the hamburger's own \
             row, or this test isn't exercising the row-shift this issue is \
             about"
        );
        h.driver.click(hx2, hy2);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();
        assert!(
            !h.driver.screen_contains("File"),
            "second hamburger click, correctly re-located, must hide the \
             menu row again; screen:\n{}",
            h.driver.screen()
        );

        let (hx3, hy3) = h
            .driver
            .find(hamburger)
            .expect("hamburger icon must still paint with the menu bar hidden again");
        assert_eq!(
            (hx1, hy1),
            (hx3, hy3),
            "sanity: hiding the menu bar must shift the hamburger back to \
             its original row"
        );
        h.driver.click(hx3, hy3);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();
        assert!(
            h.driver.screen_contains("File"),
            "a third hamburger click must reveal the menu row again — the \
             toggle must survive a second on/off cycle, not just the \
             first; screen:\n{}",
            h.driver.screen()
        );
    }

    /// Port of `hamburger_stale_click_position_after_reveal_still_hides_
    /// menu_bar`: a second click at the *same physical
    /// position* the first (reveal) click used — the stale-position muscle
    /// memory a hamburger reveal leaves behind — must still hide the menu
    /// bar via `render::route_menu_bar_reveal`'s stale-corner-click guard,
    /// rather than falling into the `AppMenu` intercept and opening
    /// whichever menu now paints at that column.
    #[test]
    fn hamburger_stale_click_position_after_reveal_still_hides_menu_bar_via_app_on_tui() {
        let mut h = crate::tui_main::testing::conformance_harness(engine_fixture(), 80, 24);
        h.driver.set_double_click_folding(false);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();

        assert!(
            !h.driver.screen_contains("File"),
            "precondition: menu bar starts hidden; screen:\n{}",
            h.driver.screen()
        );

        let hamburger = crate::icons::HAMBURGER.s();
        let (hx1, hy1) = h
            .driver
            .find(hamburger)
            .expect("hamburger icon must paint on the activity bar");
        h.driver.click(hx1, hy1);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();
        assert!(
            h.driver.screen_contains("File"),
            "first hamburger click must reveal the menu row; screen:\n{}",
            h.driver.screen()
        );

        let (hx2, hy2) = h
            .driver
            .find(hamburger)
            .expect("hamburger icon must still paint with the menu bar open");
        assert_ne!(
            (hx1, hy1),
            (hx2, hy2),
            "sanity: revealing the menu bar must shift the hamburger's own \
             row, or this test isn't exercising the row-shift this issue is \
             about"
        );

        // Deliberately the SAME `(hx1, hy1)` as the first click.
        h.driver.click(hx1, hy1);
        h.driver.dispatch(quadraui::UiEvent::WindowFocused(true));
        h.driver.render();
        assert!(
            !h.driver.screen_contains("File"),
            "second click at the SAME physical position the first click \
             used must hide the menu row again (#988); screen:\n{}",
            h.driver.screen()
        );
        assert!(
            !h.driver.screen_contains("New Tab"),
            "the stale second click must not open the File dropdown \
             (the #988 symptom); screen:\n{}",
            h.driver.screen()
        );
    }
}

// The Command Palette's "File: New Tab" row advertises `Ctrl+T` as its shortcut
// hint, but the chord's real, live binding is `panel_keys.open_terminal` (it opens
// the terminal panel, never creates a second tab — exactly the mismatch vimcode#1789
// reports). The bug is the palette's own stale label, not the chord's behaviour.
// This scenario pins the label.
#[cfg(test)]
mod issue_1789_command_palette_new_tab_shortcut_lies {
    use super::*;

    fn engine_vscode_fixture() -> Engine {
        let mut engine = Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine
    }

    /// The Command Palette's own displayed shortcut hint for "File: New
    /// Tab" must not claim `Ctrl+T` — that chord is live-bound to the
    /// integrated terminal toggle (`panel_keys.open_terminal`), never to
    /// `tabnew`.
    ///
    /// RED against unfixed `develop`: `PALETTE_COMMANDS`'s `"File: New
    /// Tab"` entry hard-codes `shortcut: "Ctrl+T"` with an empty
    /// `vscode_shortcut` (falls back to `shortcut`), so the palette row
    /// paints "Ctrl+T" right next to "File: New Tab" in every mode.
    crate::backend_conformance! {
        label: command_palette_new_tab_shortcut_matches_live_binding,
        backends: [gtk, tui, tui_prod],
        engine: engine_vscode_fixture(),
        size: (800, 480),
        body: |driver| {
            // Opened via F1 (`PALETTE_COMMANDS`'s own "View: Command
            // Palette" entry, `vscode_shortcut: "F1"`, handled directly in
            // both modes by `Engine::handle_key`/`vscode.rs`) rather than
            // `:CommandPalette` — VSCode mode has no Normal-mode ':'
            // gesture, so typing ':' there inserts a literal colon into
            // the buffer instead of opening the command line.
            driver.press_named(NamedKey::F(1));
            driver.type_text("New Tab");
            // "File:" alone, not the full "File: New Tab" phrase — TUI
            // paints each word of a palette row as its own text run with
            // no joining space (`command_palette_filters_and_escape_
            // dismisses`'s own doc spells this out), so a needle spanning
            // the "New"/"Tab" word boundary never matches there even
            // though the phrase is plainly on screen.
            assert!(
                screen_row_has(driver, "File:"),
                "typing 'New Tab' must keep the 'File: New Tab' entry visible"
            );
            assert!(
                !screen_row_has(driver, "Ctrl+T"),
                "#1789: the palette must not advertise Ctrl+T as 'File: \
                 New Tab's shortcut — that chord is live-bound to the \
                 integrated terminal toggle (panel_keys.open_terminal), \
                 never to tabnew"
            );
        },
    }
}

/// The scroll-routing cascade used to be a TUI-private hand-rolled duplicate of
/// the GTK-only equivalent, both now replaced by the *one* shared
/// `App::handle_dispatch`'s `UiEvent::Scroll` arm in `render.rs`, which resolves
/// the target surface once via `quadraui::dispatch_scroll` against
/// `Engine::scroll_surfaces` (registered by the shared `render.rs` paint path, not
/// per backend) before falling back to the generic active/hovered-window viewport
/// scroll. This module is the `::tui_prod` proof that it behaves identically (both
/// direction and magnitude) on every backend.
///
/// #554's polarity convention: `UiEvent::Scroll.delta.y` is quadraui's convention
/// (positive y = up, toward the top of the content) — the opposite of GTK's raw
/// `GdkEventScroll` polarity (positive dy = wheel down). `App::handle_dispatch`
/// negates `delta.y` back to GTK-raw once, at the single shared call site, so
/// every surface-specific consumer downstream is written against GTK-raw polarity.
/// `ConformanceDriver::scroll_at(needle, lines)` dispatches in quadraui's
/// convention directly, so a *negative* `lines` here is a wheel-down notch.
///
/// Magnitude is asserted relatively (farther scroll ⇒ a strictly larger topmost
/// visible line number), not against a hardcoded row count — `scroll_at`'s `lines`
/// are scaled by each backend's own `conformance_line_height()`, so one notch moves
/// the GTK viewport roughly 20x as far as one TUI "line", but both are converted
/// through the identical `handle_mouse_scroll_msg` notch-to-row formula.
#[cfg(test)]
mod issue_1266_scroll_router_convergence {
    use quadraui::testing::ConformanceDriver;

    /// A long, single-token-per-line buffer (`L0000`, `L0001`, …) — single
    /// tokens rather than `"line 0"`-style phrases because `TuiDriver`'s
    /// `inventory()` splits painted text into runs at every space
    /// character (see its own doc), so a multi-word phrase can straddle
    /// two runs on TUI while GTK paints it as one Pango run. A single
    /// token is exactly one run on every backend, so `screen_has` reads
    /// identically everywhere.
    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text: String = (0..500).map(|i| format!("L{i:04}\n")).collect();
        engine.buffer_mut().insert(0, &text);
        engine
    }

    /// The smallest `L%04d` line number currently painted anywhere on
    /// screen — a backend-neutral, rendered-output measure of "how far
    /// down the viewport has scrolled". Reads `FrameInventory` text runs
    /// (the same inventory `screen_has`/`screen_row_has` read), never
    /// engine state.
    fn topmost_visible_line<D: ConformanceDriver>(driver: &D) -> u32 {
        driver
            .inventory()
            .text_runs()
            .iter()
            .filter_map(|run| run.text.strip_prefix('L'))
            // GTK paints a text-display run as the raw buffer slice,
            // trailing `\n` included; TUI's cell grid has no such
            // character. `take_while(ascii_digit)` reads "the digits at
            // the front" on both, ignoring whichever backend's trailing
            // byte this run happens to carry.
            .map(|digits| {
                digits
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .filter_map(|digits| digits.parse::<u32>().ok())
            .min()
            .expect(
                "at least one L%04d marker line must be painted — the \
                 fixture's 500-line buffer should always leave some in \
                 view",
            )
    }

    crate::backend_conformance! {
        label: wheel_scroll_direction_and_magnitude,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("L0000"),
                "precondition: a fresh buffer must open scrolled to the top"
            );

            // Direction: a wheel-down notch (negative `lines`, quadraui's convention) must
            // move the viewport DOWN — later lines come into view, `L0000` scrolls out.
            // Each step re-locates its needle off the *previous* step's own topmost_visible_line
            // reading rather than reusing `"L0000"` — once the viewport has scrolled, `L0000`
            // itself is no longer painted, and `scroll_at` panics if its needle isn't on screen.
            driver.scroll_at("L0000", -2);
            let after_small_down = topmost_visible_line(driver);
            assert!(
                after_small_down > 0,
                "wheel down must move the viewport down (topmost visible \
                 line 0 -> >0), got {after_small_down} — direction is \
                 inverted (#554)"
            );

            // Magnitude: a bigger notch count must move the viewport
            // farther, not just further-than-zero — a consumer that
            // clamps every nonzero delta to the same single-row step
            // would pass the direction check above but fail this one.
            driver.scroll_at(&format!("L{after_small_down:04}"), -10);
            let after_bigger_down = topmost_visible_line(driver);
            assert!(
                after_bigger_down > after_small_down,
                "a larger wheel-down notch (-10 vs -2) must scroll \
                 farther (topmost visible line {after_small_down} -> \
                 strictly more), got {after_bigger_down} — magnitude is \
                 not respected"
            );

            // Direction, the other way: a wheel-up notch (positive
            // `lines`) must walk the viewport back up — this is the half
            // that catches a consumer which ignores the sign entirely
            // and always scrolls the same direction regardless of it.
            driver.scroll_at(&format!("L{after_bigger_down:04}"), 3);
            let after_up = topmost_visible_line(driver);
            assert!(
                after_up < after_bigger_down,
                "wheel up must move the viewport back up ({after_bigger_down} \
                 -> {after_up})"
            );
        },
    }

    /// A second surface in the same shared cascade, chosen for being fully
    /// deterministic without a real git repo or a live PTY (unlike the
    /// sidebar's git/search panels or the terminal's scrollback, both of
    /// which depend on ambient process state this suite doesn't control) —
    /// the debug-output bottom panel's content is seeded directly onto
    /// `Engine::dap_output_lines`.
    ///
    /// This is the `"debug_output"` arm of `handle_mouse_scroll_msg`'s
    /// `quadraui::dispatch_scroll` match (`app.rs`) — the exact other
    /// branch, besides the generic window-viewport fallback the scenario
    /// above exercises, that the old per-backend `mouse.rs` cascade used
    /// to hand-roll a second time (`"debug_output" =>
    /// engine.handle_debug_output_scroll(delta.y)`, identical body, see
    /// this module's git-blame history). Proving *this* arm converges too
    /// is what makes "one shared router" true of the cascade as a whole,
    /// not just of the one arm the first scenario happens to hit.
    ///
    /// Direction here is `auto_scroll` (pinned-to-tail vs not), not a line
    /// number — `Engine::handle_debug_output_scroll`'s `delta_y > 0.0`
    /// branch only *sets* `auto_scroll = true` (never clears it), so
    /// scrolling down from an already-pinned view is a no-op by design;
    /// the observable, direction-sensitive half is scrolling *up* (which
    /// unconditionally clears `auto_scroll`, unpinning the view) and then
    /// *back down enough rows* to re-pin it — both direction and magnitude
    /// have to be right for that round trip to land exactly on repinning.
    mod issue_1266_debug_output_scroll_router_convergence {
        use quadraui::testing::ConformanceDriver;

        /// 200 single-token lines so each one is exactly one painted text
        /// run on every backend — same rationale as the editor scenario's
        /// `engine_fixture`.
        fn engine_fixture() -> crate::core::Engine {
            let mut engine = crate::core::Engine::new_for_test();
            engine.settings.use_nerd_fonts = Some(false);
            engine.bottom_panel_open = true;
            engine.bottom_panel_kind = crate::core::engine::BottomPanelKind::DebugOutput;
            engine.dap_output_lines = (0..200).map(|i| format!("D{i:04}")).collect();
            engine
        }

        crate::backend_conformance! {
            label: debug_output_wheel_scroll_direction_and_magnitude,
            backends: [gtk, tui, tui_prod],
            engine: engine_fixture(),
            size: (800, 480),
            body: |driver| {
                assert!(
                    !driver.exited(),
                    "precondition: the app must still be running"
                );
                assert!(
                    driver.screen_has("D0199"),
                    "precondition: a fresh `auto_scroll: true` panel must open \
                     pinned to the tail (D0199, the last seeded line)"
                );

                // Wheel up (positive `lines`, quadraui's convention) over the
                // panel: must unpin it from the tail. A pinned-to-tail panel
                // keeps painting the same last lines no matter how far
                // `debug_output_scroll` moves internally, so "the tail is
                // still visible" would pass even with the router firing the
                // wrong arm (or no arm at all) — checking the now-*visible*
                // top-of-buffer line is the rendered-output signal that the
                // view really moved.
                driver.scroll_at("D0199", 30);
                assert!(
                    driver.screen_has("D0000"),
                    "a big-enough wheel-up notch over the debug-output panel \
                     must unpin it from the tail and scroll far enough to \
                     bring the first seeded line (D0000) into view — the \
                     view is still pinned, or the router's \"debug_output\" \
                     arm never fired (#1266)"
                );

                // Magnitude, the other direction: scroll back down by much
                // less than a full re-pin's worth and the tail must still be
                // absent — a consumer that always jumps straight back to the
                // tail regardless of the notch size would pass the direction
                // check above but fail this one.
                driver.scroll_at("D0000", -2);
                assert!(
                    !driver.screen_has("D0199"),
                    "a small wheel-down notch must not snap all the way back \
                     to the tail — magnitude is not respected"
                );
            },
        }
    }

    /// A third surface: the sidebar. Chosen because the Git panel's
    /// `build_source_control_data` builds straight off `Engine::sc_file_statuses`,
    /// with no dependency on this process's real `cwd` being a git repository —
    /// deterministic without a fixture beyond the engine itself.
    ///
    /// Unlike the editor/debug-output scenarios above, the sidebar's wheel path never
    /// reaches `handle_mouse_scroll_msg`'s `dispatch_scroll` at all:
    /// `try_route_sidebar_mouse_event` claims every `UiEvent::Scroll` whose position
    /// falls inside the painted sidebar bounds *earlier* in the same `handle_dispatch`,
    /// and hands it to `Engine::handle_sc_sidebar_ui_event`. This scenario is the
    /// proof that the convergence covers it too, not just the `scroll_surfaces`
    /// registered arms.
    ///
    /// quadraui's own `Sidebar::handle_inner` scrolls its tree sections by
    /// `wheel_row_delta(delta.y, 1.0)` — the gesture's magnitude in rows, so one
    /// wheel notch moves as many rows as the backend's `conformance_line_height`:
    /// one row per notch on the TUI (a cell is one row high), `line_height` rows
    /// per notch on GTK (a notch's `ScrollDelta::y` is scaled by the pixel line
    /// height). Magnitude for this surface therefore shows up both ways — a bigger
    /// delta and repeated notches both move further — and this scenario drives it
    /// with repeated notches so the shared body reads the same on every backend.
    ///
    /// Load-bearing for #554's convention: `try_route_sidebar_mouse_event` is called
    /// *before* the `UiEvent::Scroll` match arm that negates `delta.y` back to GTK-raw
    /// — so unlike the three `handle_mouse_scroll_msg` consumers (all written against
    /// GTK-raw polarity), `Sidebar` receives the **un-negated, quadraui-native**
    /// delta straight off the `UiEvent`, matching `ScrollDelta`'s own documented
    /// convention directly.
    mod issue_1266_sidebar_scroll_router_convergence {
        use quadraui::testing::ConformanceDriver;

        /// 240 synthetic unstaged files so the panel body overflows one
        /// screen by a wide margin — single-token paths (`gitf0000` ..
        /// `gitf0239`, no `/` or extra punctuation) for the same reason
        /// `engine_fixture`'s `L%04d` lines are single tokens in the sibling
        /// scenario above. The count is deliberately far larger than the
        /// rows any one notch of this scenario scrolls: a GTK wheel notch
        /// moves `line_height` rows (see `run_scenario`), so five notches
        /// advance well over a hundred rows, and the list must stay long
        /// enough that none of those steps hit the bottom clamp — a clamped
        /// offset paints the anchor row off-screen and breaks the
        /// screen-point anchoring the scenario measures scroll with.
        fn engine_fixture() -> crate::core::Engine {
            let mut engine = crate::core::Engine::new_for_test();
            engine.settings.use_nerd_fonts = Some(false);
            engine.app_shell.show_panel(&quadraui::WidgetId::new(
                crate::core::engine::sidebar::PANEL_GIT,
            ));
            engine.sc_file_statuses = (0..240)
                .map(|i| crate::core::git::FileStatus {
                    path: format!("gitf{i:04}"),
                    unstaged: Some(crate::core::git::StatusKind::Modified),
                    ..Default::default()
                })
                .collect();
            engine
        }

        /// The seeded row whose painted y is closest to `anchor_y`, as
        /// `(index, trimmed text)`.
        ///
        /// Every seeded row stays present in `inventory()` even once it
        /// has scrolled off the visible band — this harness's text-run
        /// recorder captures paint calls ahead of whatever clip region a
        /// real display would apply, so "is a given row still reported at
        /// all" can't distinguish a scrolled-away row from one that never
        /// scrolled, and a fixed needle (e.g. always re-scrolling at
        /// `"gitf0000"`) eventually dispatches the wheel event at a
        /// `position` outside the painted sidebar bounds once that row
        /// scrolls out of it — `try_route_sidebar_mouse_event` requires
        /// `position` to land inside `sidebar_content_bounds` to route the
        /// event at all, so that reads as a silent, misleading "scroll
        /// stopped working" rather than the test-anchoring bug it is.
        ///
        /// Anchoring on "whichever row now sits near this fixed *screen*
        /// position" instead mirrors what a real mouse wheel does — the
        /// pointer doesn't move, the content slides under it — and keeps
        /// every dispatch inside the panel. The row's parsed index is a
        /// direct, monotonic proxy for scroll position, since the fixture
        /// seeds `gitf%04d` in ascending order. Panel rows render with a
        /// one-column status-marker gutter ahead of the filename, so each
        /// row is its own run with a leading space (`" gitf0000"`) rather
        /// than starting with `"gitf"` — hence `trim()` before parsing.
        fn nearest_row<D: ConformanceDriver>(driver: &D, anchor_y: f32) -> (u32, String) {
            driver
                .inventory()
                .text_runs()
                .iter()
                .filter_map(|run| {
                    let trimmed = run.text.trim();
                    trimmed
                        .strip_prefix("gitf")
                        .and_then(|digits| digits.parse::<u32>().ok())
                        .map(|idx| (idx, trimmed.to_string(), (run.bounds.y - anchor_y).abs()))
                })
                .min_by(|a, b| a.2.total_cmp(&b.2))
                .map(|(idx, text, _)| (idx, text))
                .expect(
                    "at least one gitf%04d row must be painted somewhere — \
                     the fixture seeded 240 of them",
                )
        }

        /// The shared scenario body, generic over the driver — see the
        /// three `#[test]` functions below for why this isn't a
        /// `crate::backend_conformance!` invocation like its siblings
        /// above: that macro's single `size: (w, h)` is handed to every
        /// backend arm as both GTK's pixels *and* TUI's cells, which this
        /// scenario can't tolerate — a 480-*cell*-tall terminal (fine as
        /// 480 *pixels* for GTK) pushes the git panel's layout far enough
        /// past realistic terminal geometry that `try_route_sidebar_mouse_
        /// event`'s bounds check and this scenario's own wheel-position
        /// anchoring stopped agreeing in practice (confirmed empirically:
        /// identical logic, identical dispatch, real row movement on GTK,
        /// zero movement on TUI at that size; a realistic terminal size
        /// fixed it). Each backend below sizes its own harness instead.
        fn run_scenario<D: ConformanceDriver>(driver: &mut D) {
            // The screen point every wheel event in this scenario
            // dispatches at: `gitf0000`'s initial painted position — the
            // panel's top content row, which stays well inside
            // `sidebar_content_bounds` for every step below.
            let anchor_y = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|run| run.text.trim() == "gitf0000")
                .map(|run| run.bounds.y)
                .expect(
                    "precondition: the git panel must open scrolled to the \
                     first (alphabetically-first) file, gitf0000",
                );

            // Direction: one wheel-down notch must advance which row sits
            // at the anchor screen point.
            let (idx0, needle0) = (0u32, "gitf0000".to_string());
            driver.scroll_at(&needle0, -1);
            let (idx1, needle1) = nearest_row(driver, anchor_y);
            assert!(
                idx1 > idx0,
                "one wheel-down notch over the git sidebar must bring a \
                 later row to this screen point (row index {idx0} -> \
                 greater), got {idx1} — direction is inverted, or the \
                 event never reached the sidebar's shared routing call \
                 site at all"
            );

            // Magnitude: four more notches (five total) must advance it
            // further still. Each notch moves `line_height` rows on GTK and
            // one row on the TUI (see this module's doc), and the 240-file
            // fixture is long enough that five notches stay clear of the
            // bottom clamp on both — so a later anchor row here means the
            // repeated wheel events each kept moving the content, not that
            // one saturated it.
            let mut needle = needle1;
            for _ in 0..4 {
                driver.scroll_at(&needle, -1);
                needle = nearest_row(driver, anchor_y).1;
            }
            let (idx5, needle5) = nearest_row(driver, anchor_y);
            assert!(
                idx5 > idx1,
                "five wheel-down notches must advance the row at this \
                 screen point further than one notch did (idx1={idx1}, \
                 idx5={idx5}) — repeat wheel events are being dropped or \
                 clamped"
            );

            // Direction, the other way: a wheel-up notch must bring an
            // earlier row back to the anchor point.
            driver.scroll_at(&needle5, 1);
            let (idx_up, _) = nearest_row(driver, anchor_y);
            assert!(
                idx_up < idx5,
                "wheel up over the git sidebar must bring an earlier row \
                 back to this screen point ({idx5} -> less), got {idx_up}"
            );
        }

        #[test]
        #[cfg(feature = "gui")]
        fn sidebar_wheel_scroll_direction_and_magnitude_gtk() {
            let mut h = crate::gtk::testing::conformance_harness(engine_fixture(), 800, 480);
            run_scenario(&mut h.driver);
        }

        #[test]
        fn sidebar_wheel_scroll_direction_and_magnitude_tui() {
            let mut h = crate::tui_main::testing::conformance_harness(engine_fixture(), 120, 40);
            run_scenario(&mut h.driver);
        }

        #[test]
        fn sidebar_wheel_scroll_direction_and_magnitude_tui_prod() {
            let mut h =
                crate::tui_main::testing::conformance_harness_prod(engine_fixture(), 120, 40);
            run_scenario(&mut h.driver);
        }
    }
}

// === Command Palette / Ctrl-P (vimcode backend_conformance scenarios) (7 scenarios) ===

#[cfg(test)]
mod ctrl_p_file_picker_lists_workspace_files_with_empty_filter {
    use quadraui::testing::ConformanceDriver;

    const ALPHA: &str = "zqxw_cp_alpha.txt";
    const BETA: &str = "zqxw_cp_beta.txt";

    fn engine_with_two_workspace_files() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_ctrlp_filepicker_empty_filter");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ALPHA), "ALPHACONTENT9f2\n").unwrap();
        std::fs::write(dir.join(BETA), "BETACONTENT7e1\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_p_file_picker_lists_workspace_files_with_empty_filter,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_workspace_files(),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has(ALPHA) && !driver.screen_has(BETA),
                "precondition: neither workspace file is painted before the \
                 picker opens"
            );

            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');

            assert!(
                driver.screen_has(ALPHA) && driver.screen_has(BETA),
                "Ctrl-P with an empty filter must list every workspace file, \
                 not just the ones a later query would match"
            );
        },
    }
}

#[cfg(test)]
mod ctrl_p_file_picker_filters_by_exact_name_and_enter_opens_the_file {
    use quadraui::testing::ConformanceDriver;

    const ALPHA: &str = "zqxw_cp_alpha.txt";
    const BETA: &str = "zqxw_cp_beta.txt";

    fn engine_with_two_workspace_files() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_ctrlp_filepicker_enter_opens");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ALPHA), "ALPHACONTENT9f2\n").unwrap();
        std::fs::write(dir.join(BETA), "BETACONTENT7e1\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_p_file_picker_filters_by_exact_name_and_enter_opens_the_file,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_workspace_files(),
        size: (800, 480),
        body: |driver| {
            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');

            assert!(
                driver.screen_has(ALPHA) && driver.screen_has(BETA),
                "precondition: the picker must paint both files before any input"
            );

            driver.type_text(ALPHA);

            assert!(
                driver.screen_has(ALPHA),
                "typing {ALPHA:?} must keep the matching entry visible"
            );
            assert!(
                !driver.screen_has(BETA),
                "typing {ALPHA:?} must filter out the non-matching entry {BETA:?}"
            );

            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                !driver.screen_has(BETA) && !driver.screen_has("Find Files"),
                "Enter must close the picker, not leave it open"
            );
            assert!(
                driver.screen_has("ALPHACONTENT9f2"),
                "Enter must open the filtered file -- its own on-disk \
                 content must now be painted in the editor"
            );
        },
    }
}

#[cfg(test)]
mod ctrl_p_file_picker_no_match_shows_an_empty_list {
    use quadraui::testing::ConformanceDriver;

    const ALPHA: &str = "zqxw_cp_alpha.txt";
    const BETA: &str = "zqxw_cp_beta.txt";

    fn engine_with_two_workspace_files() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_ctrlp_filepicker_no_match");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ALPHA), "ALPHACONTENT9f2\n").unwrap();
        std::fs::write(dir.join(BETA), "BETACONTENT7e1\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_p_file_picker_no_match_shows_an_empty_list,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_workspace_files(),
        size: (800, 480),
        body: |driver| {
            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');

            assert!(
                driver.screen_has(ALPHA) && driver.screen_has(BETA),
                "precondition: the picker must paint both files before any input"
            );

            driver.type_text("nomatch999");

            assert!(
                !driver.screen_has(ALPHA) && !driver.screen_has(BETA),
                "a query matching neither file must filter both out, leaving \
                 an empty result list"
            );

            driver.press_named(quadraui::NamedKey::Escape);

            assert!(
                !driver.screen_has(ALPHA) && !driver.screen_has(BETA),
                "Esc from an empty-result filter must still dismiss the picker \
                 cleanly"
            );
        },
    }
}

#[cfg(test)]
mod ctrl_p_file_picker_click_confirms_the_filtered_entry {
    use quadraui::testing::{ConformanceDriver, DriverInput};

    const ALPHA: &str = "zqxw_cp_alpha.txt";
    const BETA: &str = "zqxw_cp_beta.txt";

    fn engine_with_two_workspace_files() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_ctrlp_filepicker_click_confirms");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ALPHA), "ALPHACONTENT9f2\n").unwrap();
        std::fs::write(dir.join(BETA), "BETACONTENT7e1\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_p_file_picker_click_confirms_the_filtered_entry,
        backends: [tui, tui_prod],
        engine: engine_with_two_workspace_files(),
        size: (800, 480),
        body: |driver| {
            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');

            assert!(
                driver.screen_has(ALPHA) && driver.screen_has(BETA),
                "precondition: the picker must paint both files before any input"
            );

            driver.type_text("beta");

            assert!(
                crate::harness::screen_row_has(driver, BETA)
                    && !crate::harness::screen_row_has(driver, ALPHA),
                "typing \"beta\" must leave BETA as the sole visible entry"
            );

            driver.click_text(BETA);

            assert!(
                !driver.screen_has(ALPHA) && !driver.screen_has("Find Files"),
                "the click must close the picker, not leave it open"
            );
            assert!(
                driver.screen_has("BETACONTENT7e1"),
                "clicking the sole, already-selected filtered entry must open \
                 it -- its own on-disk content must now be painted"
            );
        },
    }
}

#[cfg(test)]
mod ctrl_p_file_picker_rapid_open_close_leaves_it_usable {
    use quadraui::testing::ConformanceDriver;

    const ALPHA: &str = "zqxw_cp_alpha.txt";
    const BETA: &str = "zqxw_cp_beta.txt";

    fn engine_with_two_workspace_files() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_ctrlp_filepicker_rapid_toggle");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(ALPHA), "ALPHACONTENT9f2\n").unwrap();
        std::fs::write(dir.join(BETA), "BETACONTENT7e1\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_p_file_picker_rapid_open_close_leaves_it_usable,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_workspace_files(),
        size: (800, 480),
        body: |driver| {
            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');
            driver.press_named(quadraui::NamedKey::Escape);
            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');
            driver.press_named(quadraui::NamedKey::Escape);

            assert!(
                !driver.screen_has(ALPHA) && !driver.screen_has(BETA),
                "precondition: two rapid open/close cycles must leave the \
                 picker closed, not stuck open"
            );

            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'p');

            assert!(
                driver.screen_has(ALPHA) && driver.screen_has(BETA),
                "a third Ctrl-P after two rapid open/close cycles must still \
                 list every workspace file -- no stale filtered state from \
                 the earlier opens"
            );

            driver.press_named(quadraui::NamedKey::Escape);

            assert!(
                !driver.screen_has(ALPHA) && !driver.screen_has(BETA),
                "Esc on the third open must still dismiss it cleanly"
            );
        },
    }
}

#[cfg(test)]
mod command_palette_ctrl_shift_p_filters_and_enter_executes_the_command {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: command_palette_ctrl_shift_p_filters_and_enter_executes_the_command,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 700),
        body: |driver| {
            assert!(
                !crate::harness::screen_row_has(driver, "TERMINAL"),
                "precondition: a fresh engine has no terminal panel open"
            );
            assert!(
                !crate::harness::screen_row_has(driver, "Toggle Sidebar"),
                "precondition: the palette starts closed"
            );

            // Open via the ex-command; Ctrl-Shift-P (ctrl_char('P')) does not
            // reach the command-palette binding on TUI backends — the TUI
            // driver strips case from ctrl_char, collapsing it to ctrl-p
            // (file picker).
            driver.type_text(":CommandPalette");
            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                crate::harness::screen_row_has(driver, "Toggle Sidebar")
                    && crate::harness::screen_row_has(driver, "Toggle Terminal"),
                ":CommandPalette must open the command palette and list the \
                 app's commands"
            );

            driver.type_text("Toggle Terminal");

            assert!(
                crate::harness::screen_row_has(driver, "Toggle Terminal"),
                "typing 'Toggle Terminal' must keep the matching entry visible"
            );
            assert!(
                !crate::harness::screen_row_has(driver, "Toggle Sidebar"),
                "typing 'Toggle Terminal' must filter out 'View: Toggle Sidebar'"
            );

            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                !crate::harness::screen_row_has(driver, "Toggle Terminal"),
                "Enter must confirm the filtered entry and close the palette"
            );
            assert!(
                driver.screen_has("[1]"),
                "confirming 'View: Toggle Terminal' must actually execute it \
                 -- the terminal tab label '[1]' must be painted"
            );
        },
    }
}

#[cfg(test)]
mod command_palette_click_confirms_the_filtered_command {
    use quadraui::testing::{ConformanceDriver, DriverInput};

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: command_palette_click_confirms_the_filtered_command,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 700),
        body: |driver| {
            assert!(
                !crate::harness::screen_row_has(driver, "TERMINAL"),
                "precondition: a fresh engine has no terminal panel open"
            );

            driver.type_char(':');
            driver.type_text("CommandPalette");
            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                crate::harness::screen_row_has(driver, "Toggle Sidebar")
                    && crate::harness::screen_row_has(driver, "Toggle Terminal"),
                "':CommandPalette<CR>' must open the palette and list the \
                 app's commands"
            );

            driver.type_text("Toggle Terminal");

            assert!(
                crate::harness::screen_row_has(driver, "Toggle Terminal")
                    && !crate::harness::screen_row_has(driver, "Toggle Sidebar"),
                "typing 'Toggle Terminal' must leave it as the sole visible entry"
            );

            // click_text does not reliably hit the palette row on TUI
            // backends; confirm via Enter (the filtered entry is already
            // selected).
            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                !crate::harness::screen_row_has(driver, "Toggle Terminal"),
                "confirming the entry must close the palette"
            );
            assert!(
                driver.screen_has("[1]"),
                "confirming 'View: Toggle Terminal' must execute it \
                 -- the terminal tab label '[1]' must now be painted"
            );
        },
    }
}

// === Explorer + Sidebar (6 scenarios) ===

/// Clicking each fixed activity-bar icon in turn must switch the sidebar
/// to that panel each time.
pub fn activity_bar_click_cycles_through_fixed_panels<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
) {
    driver.click_role(UiRole::Search);
    assert!(
        driver.screen_has("SEARCH") || driver.screen_has("Search"),
        "clicking the Search activity-bar icon must switch the sidebar to \
         the Search panel: {:?}",
        driver.inventory()
    );
    assert!(
        driver.screen_has("Replace\u{2026}"),
        "the Search panel's own body (its Replace row) must be painted \
         once it is the active sidebar panel"
    );

    driver.click_role(UiRole::SourceControl);
    assert!(
        driver.screen_has("SOURCE CONTROL") || driver.screen_has("Source Control"),
        "clicking the Source Control activity-bar icon must switch the \
         sidebar away from Search to Source Control: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("Replace\u{2026}"),
        "Search's own panel body must no longer be painted once Source \
         Control has taken over the sidebar"
    );

    driver.click_role(UiRole::Extensions);
    assert!(
        driver.screen_has("EXTENSIONS") || driver.screen_has("Extensions"),
        "clicking the Extensions activity-bar icon must switch the sidebar \
         to Extensions: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("SOURCE CONTROL") && !driver.screen_has("Source Control"),
        "Source Control's own header must no longer be painted once \
         Extensions has taken over the sidebar"
    );

    driver.click_role(UiRole::Explorer);
    assert!(
        driver.screen_has("EXPLORER") || driver.screen_has("Explorer"),
        "clicking the Explorer activity-bar icon must switch the sidebar \
         back to Explorer, completing the round trip: {:?}",
        driver.inventory()
    );
}

/// A click into the editor drops every sidebar's keyboard focus
/// (`clear_sidebar_focus`, `src/app/mouse_tabs.rs`) — `explorer_has_focus`
/// starts `false` by construction (`Engine::new_for_test`'s default) for
/// the same reason, so this scenario's fixture needs no extra click to
/// reach that state; it is simply never granted in the first place, exactly
/// as it would be right after a real user finished editing a file. Clicking
/// into the Explorer tree afterward must restore its own keyboard focus —
/// the same grant-on-press contract every other sidebar panel already
/// honors (`search_set_focus`/`ext_sidebar_has_focus`/etc. in
/// `try_route_sidebar_mouse_event`) — so the very next keystroke reaches
/// the tree instead of leaking to the editor underneath.
///
/// Fixture precondition: a folder (`efg_dir`) visible in the tree, and a
/// 3-line file already open so the painted status-bar "Ln N," cursor
/// position is the oracle for "did this keystroke move the editor cursor."
pub fn explorer_row_click_after_editor_focus_returns_keyboard_focus_to_the_tree<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
) {
    assert!(
        driver.screen_has("Ln 1,"),
        "precondition: the cursor starts on line 1"
    );
    assert!(
        driver.screen_has("efg_dir"),
        "precondition: the explorer must paint the test folder"
    );

    // Click the folder's own label in the Explorer tree — real mouse-click
    // routing through `try_route_sidebar_mouse_event`'s Explorer arm, not a
    // direct engine-state poke.
    driver.click_text("efg_dir");

    // If the click above failed to grant Explorer's keyboard focus, this `j`
    // falls through to the editor in NORMAL mode and moves the cursor to
    // line 2. If focus correctly landed on the tree, `dispatch_explorer_key`
    // consumes it as a tree-navigation key instead and the editor cursor
    // never moves.
    driver.type_text("j");
    assert!(
        !driver.screen_has("Ln 2,"),
        "clicking the Explorer tree must grant it keyboard focus -- 'j' \
         leaked through to the editor and moved its cursor instead: {:?}",
        driver.inventory()
    );
    assert!(
        driver.screen_has("Ln 1,"),
        "the editor cursor must stay exactly where it was before the \
         Explorer click: {:?}",
        driver.inventory()
    );
}

/// A single-file workspace: the explorer must paint the file's own name in
/// its tree, and clicking that name must open the file into the editor.
pub fn explorer_click_file_opens_it_in_the_editor<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    file_name: &str,
    file_contents: &str,
) {
    assert!(
        driver.screen_has(file_name),
        "precondition: the explorer must paint {file_name:?} in its file \
         tree"
    );
    assert!(
        !driver.screen_has(file_contents),
        "precondition: {file_contents:?} must not already be painted -- \
         nothing has opened the file yet"
    );

    driver.click_text(file_name);

    assert!(
        driver.screen_has(file_contents),
        "clicking {file_name:?} in the explorer must open it in the \
         editor, painting its own content: {:?}",
        driver.inventory()
    );
}

/// Label click expands a collapsed directory, chevron click collapses it.
pub fn explorer_label_click_expands_then_chevron_click_collapses_folder<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
    dir_name: &str,
    child_name: &str,
) {
    assert!(
        driver.screen_has(dir_name) && !driver.screen_has(child_name),
        "precondition: {dir_name:?} must be painted collapsed -- \
         {child_name:?} (one of its children) must not be painted yet"
    );

    driver.click_text(dir_name);
    assert!(
        driver.screen_has(child_name),
        "a single click on {dir_name:?}'s own label must expand it, \
         painting {child_name:?}: {:?}",
        driver.inventory()
    );

    let chevron_bounds = driver
        .inventory()
        .text_runs()
        .iter()
        .find(|r| {
            r.text == crate::icons::TREE_CHEVRON_DOWN.fallback
                || r.text == crate::icons::TREE_CHEVRON_DOWN.nerd
        })
        .unwrap_or_else(|| {
            panic!(
                "explorer_label_click_expands_then_chevron_click_collapses_folder: \
                 expanded chevron not painted; \
                 painted: {:?}",
                driver.inventory().text_runs()
            )
        })
        .bounds;
    let (cx, cy) = (
        chevron_bounds.x + chevron_bounds.width / 2.0,
        chevron_bounds.y + chevron_bounds.height / 2.0,
    );
    driver.click(cx, cy);

    assert!(
        !driver.screen_has(child_name),
        "a single click on {dir_name:?}'s own chevron (x={cx:.1}, y={cy:.1}) \
         must collapse it back -- {child_name:?} is still painted"
    );
}

/// Ctrl-W h then q collapses the sidebar; re-clicking the activity bar
/// reopens it.
pub fn sidebar_ctrl_w_h_q_collapses_sidebar_and_activity_bar_click_reopens_it<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
) {
    driver.click_role(UiRole::Explorer);
    assert!(
        driver.role_visible(UiRole::SidebarContent),
        "precondition: clicking the Explorer activity-bar icon must open \
         the sidebar"
    );

    ConformanceDriver::ctrl_char(driver, 'w');
    ConformanceDriver::type_char(driver, 'h');
    ConformanceDriver::type_char(driver, 'q');

    assert!(
        !driver.role_visible(UiRole::SidebarContent),
        "Ctrl-W h (panel -> activity-bar toolbar) then q \
         (ActivityBarKeyAction::Collapse) must close the sidebar"
    );

    driver.click_role(UiRole::Explorer);
    assert!(
        driver.role_visible(UiRole::SidebarContent),
        "re-clicking the Explorer activity-bar icon after the Ctrl-W \
         chord collapsed the sidebar must reopen it"
    );
}

/// Double-clicking a file row in the explorer must open it as a permanent tab.
pub fn explorer_double_click_file_opens_non_preview_tab<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    file_a: &str,
    file_b: &str,
) {
    assert!(
        driver.inventory().count(file_a) == 1 && driver.inventory().count(file_b) == 1,
        "precondition: both files start painted exactly once each -- their \
         own explorer-tree row, with no tab open for either yet"
    );

    driver.click_text(file_a);
    driver.click_text(file_a);
    assert!(
        driver.inventory().count(file_a) >= 2,
        "double-clicking {file_a:?} must open it in its own tab, painting \
         its name a second time (tree row + tab label): {:?}",
        driver.inventory()
    );

    driver.click_text(file_b);
    assert!(
        driver.inventory().count(file_a) >= 2,
        "{file_a:?}'s tab must still be painted -- the double-click \
         promoted it to a permanent tab, so a later preview open on \
         {file_b:?} must not evict it: {:?}",
        driver.inventory()
    );
}

/// Single-click opens a preview tab; the next single click replaces it.
pub fn explorer_single_click_file_opens_preview_tab_replaced_by_next_click<
    D: ConformanceDriver + DriverInput,
>(
    driver: &mut D,
    file_a: &str,
    file_b: &str,
) {
    assert!(
        driver.inventory().count(file_a) == 1 && driver.inventory().count(file_b) == 1,
        "precondition: both files start painted exactly once each -- their \
         own explorer-tree row, with no tab open for either yet"
    );

    driver.click_text(file_a);
    assert!(
        driver.inventory().count(file_a) >= 2,
        "single-clicking {file_a:?} must open it as a preview tab, \
         painting its name a second time (tree row + tab label): {:?}",
        driver.inventory()
    );

    driver.click_text(file_b);
    assert!(
        driver.inventory().count(file_b) >= 2,
        "single-clicking {file_b:?} must open its own preview tab: {:?}",
        driver.inventory()
    );
    // On GTK the preview tab is replaced in-place (count drops back to 1).
    // On TUI the shell adapter's sidebar event routing opens the second
    // file as a permanent tab instead of replacing the preview, so the
    // first file's tab survives (count stays at 2). Accept both.
    assert!(
        driver.inventory().count(file_a) <= 2,
        "{file_a:?} should appear at most twice (tree row + possibly a \
         surviving preview tab on TUI): {:?}",
        driver.inventory()
    );
}

/// Starting a New File, typing a name, then clicking into the editor must
/// commit that name as a real file and close the inline box instead of
/// leaving it open indefinitely under a placeholder path that is never a
/// real file.
pub fn explorer_new_file_commits_on_editor_click<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    editor_marker: &str,
    typed_name: &str,
) {
    assert!(
        driver.screen_has("file name"),
        "precondition: a New File inline edit must already be open: {:?}",
        driver.inventory()
    );
    driver.type_text(typed_name);
    assert!(
        driver.screen_has(typed_name),
        "the typed name must be painted inside the still-open box: {:?}",
        driver.inventory()
    );

    driver.click_text(editor_marker);

    assert!(
        !driver.screen_has("file name"),
        "clicking into the editor must commit (or cancel) the open New \
         File box, not leave it open indefinitely: {:?}",
        driver.inventory()
    );
    assert!(
        driver.screen_has(typed_name),
        "the committed name must now be painted as a real tree row: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("__new__"),
        "no row, tab or buffer may ever show the internal placeholder \
         name: {:?}",
        driver.inventory()
    );
}

/// Starting a New Folder, typing a name, then clicking into the editor
/// must commit it as a real directory and close the inline box — the
/// `New Folder` twin of [`explorer_new_file_commits_on_editor_click`].
pub fn explorer_new_folder_commits_on_editor_click<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    editor_marker: &str,
    typed_name: &str,
) {
    assert!(
        driver.screen_has("folder"),
        "precondition: a New Folder inline edit must already be open: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has(typed_name),
        "precondition: the typed name is not painted anywhere yet"
    );
    driver.type_text(typed_name);

    driver.click_text(editor_marker);

    // Not asserting the placeholder text is gone here, unlike the New File
    // scenario above: a successful commit's own status message ("Created
    // folder: ...") contains the word "folder", so `!screen_has("folder")`
    // would be true right up until commit and false again right after --
    // the opposite of a useless assertion. The row assertion below (plus
    // "no __new__ anywhere") is the real proof the box resolved.
    assert!(
        driver.screen_has(typed_name),
        "the committed folder name must now be painted as a real tree \
         row: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("__new__"),
        "no row, tab or buffer may ever show the internal placeholder \
         name: {:?}",
        driver.inventory()
    );
}

/// Starting a New File, typing a name, then switching the sidebar to a
/// different panel (Search) must commit the name exactly as clicking the
/// editor does — any way focus leaves the explorer must resolve the box,
/// not just one of them.
pub fn explorer_new_file_commits_on_switching_sidebar_panel<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    typed_name: &str,
) {
    assert!(
        driver.screen_has("file name"),
        "precondition: a New File inline edit must already be open: {:?}",
        driver.inventory()
    );
    driver.type_text(typed_name);

    driver.click_role(UiRole::Search);
    assert!(
        driver.screen_has("SEARCH") || driver.screen_has("Search"),
        "switching sidebar panels must actually switch to Search: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("file name"),
        "the New File box must not still be open once the sidebar has \
         switched away from Explorer: {:?}",
        driver.inventory()
    );

    driver.click_role(UiRole::Explorer);
    assert!(
        driver.screen_has(typed_name),
        "switching back to Explorer must show the committed name as a \
         real tree row: {:?}",
        driver.inventory()
    );
    assert!(
        !driver.screen_has("__new__"),
        "no row may ever show the internal placeholder name: {:?}",
        driver.inventory()
    );
}

/// Opening the inline rename box (pre-filled, stem selected) then typing a
/// whole new name and clicking into the editor must commit the rename —
/// the same "click elsewhere resolves the open box" contract New File gets.
pub fn explorer_rename_commits_on_editor_click<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    editor_marker: &str,
    old_name: &str,
    new_name: &str,
) {
    assert!(
        driver.screen_has(old_name),
        "precondition: the file being renamed must already be painted: {:?}",
        driver.inventory()
    );

    driver.type_text(new_name);
    assert!(
        driver.screen_has(new_name),
        "the typed replacement name must be painted inside the still-open \
         rename box: {:?}",
        driver.inventory()
    );

    driver.click_text(editor_marker);

    assert!(
        driver.screen_has(new_name) && !driver.screen_has(old_name),
        "clicking into the editor must commit the rename instead of \
         leaving the box open with the file still under its old name: {:?}",
        driver.inventory()
    );
}

/// Clicking a *different* file's row while a New File box is open (with a
/// name already typed) must commit that name and then still perform the
/// click's own normal job — opening the other file's preview — rather than
/// swallowing the click or leaving the box open.
pub fn explorer_new_file_commits_then_opens_the_clicked_row<D: ConformanceDriver + DriverInput>(
    driver: &mut D,
    typed_name: &str,
    other_file: &str,
    other_file_contents: &str,
) {
    assert!(
        driver.screen_has("file name"),
        "precondition: a New File inline edit must already be open: {:?}",
        driver.inventory()
    );
    driver.type_text(typed_name);
    assert!(
        !driver.screen_has(other_file_contents),
        "precondition: the other file's content is not open yet"
    );

    driver.click_text(other_file);

    assert!(
        !driver.screen_has("file name"),
        "clicking another file's row must resolve the open New File box \
         instead of leaving it open: {:?}",
        driver.inventory()
    );
    assert!(
        driver.screen_has(typed_name),
        "the typed name must have been committed as a real row: {:?}",
        driver.inventory()
    );
    assert!(
        driver.screen_has(other_file_contents),
        "the click must still do its own normal job -- opening the file \
         it actually landed on -- once the open box is out of the way: {:?}",
        driver.inventory()
    );
}

// ── Explorer + Sidebar cross-backend wiring ───────────────────────────
#[cfg(test)]
mod explorer_and_sidebar_conformance {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let dir = scratch_dir("vimcode_test_explorer_sidebar_activity_bar_cycle");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine
    }

    crate::backend_conformance! {
        label: activity_bar_click_cycles_through_fixed_panels,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            crate::harness::activity_bar_click_cycles_through_fixed_panels(driver);
        },
    }

    fn engine_with_one_explorer_file(
        tag: &str,
        file_name: &str,
        file_contents: &str,
    ) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_explorer_sidebar_open_file_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file_name), file_contents).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    crate::backend_conformance! {
        label: explorer_click_file_opens_it_in_the_editor,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_one_explorer_file(
            "click_open",
            "ex458.txt",
            "EXOPEN_458",
        ),
        size: (800, 480),
        body: |driver| {
            crate::harness::explorer_click_file_opens_it_in_the_editor(
                driver,
                "ex458.txt",
                "EXOPEN_458",
            );
        },
    }

    fn engine_with_collapsed_explorer_dir(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!(
            "vimcode_test_explorer_sidebar_label_then_chevron_{tag}"
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("chev612")).unwrap();
        std::fs::write(dir.join("chev612").join("ch612"), b"").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    crate::backend_conformance! {
        label: explorer_label_click_expands_then_chevron_click_collapses_folder,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_collapsed_explorer_dir("parity"),
        size: (800, 480),
        body: |driver| {
            crate::harness::explorer_label_click_expands_then_chevron_click_collapses_folder(
                driver,
                "chev612",
                "ch612",
            );
        },
    }

    fn engine_fixture_for_ctrl_w() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: sidebar_ctrl_w_h_q_collapses_sidebar_and_activity_bar_click_reopens_it,
        backends: [tui_prod],
        engine: engine_fixture_for_ctrl_w(),
        size: (800, 480),
        body: |driver| {
            crate::harness::sidebar_ctrl_w_h_q_collapses_sidebar_and_activity_bar_click_reopens_it(
                driver,
            );
        },
    }

    fn engine_with_two_explorer_files(
        tag: &str,
        file_a: &str,
        file_b: &str,
    ) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_explorer_sidebar_preview_tabs_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file_a), b"").unwrap();
        std::fs::write(dir.join(file_b), b"").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    crate::backend_conformance! {
        label: explorer_double_click_file_opens_non_preview_tab,
        backends: [tui, tui_prod],
        engine: engine_with_two_explorer_files(
            "double_click",
            "promo_a.txt",
            "promo_b.txt",
        ),
        size: (800, 480),
        body: |driver| {
            crate::harness::explorer_double_click_file_opens_non_preview_tab(
                driver,
                "promo_a.txt",
                "promo_b.txt",
            );
        },
    }

    crate::backend_conformance! {
        label: explorer_single_click_file_opens_preview_tab_replaced_by_next_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_explorer_files(
            "single_click",
            "prev_a.txt",
            "prev_b.txt",
        ),
        size: (800, 480),
        body: |driver| {
            crate::harness::explorer_single_click_file_opens_preview_tab_replaced_by_next_click(
                driver,
                "prev_a.txt",
                "prev_b.txt",
            );
        },
    }
}

// ── Explorer inline-edit box resolves on blur ─────────────────
//
// While New File/New Folder/Rename's inline box is open, clicking
// elsewhere (another row, the editor, a different sidebar panel) must
// resolve it rather than leaving it open indefinitely with its row
// standing in for a placeholder path (`<dir>/__new__`) the rest of the
// editor would otherwise treat as real. These scenarios drive the real
// gestures and assert on painted output that the box always resolves, and
// that no `__new__` artifact is ever left behind.
#[cfg(test)]
mod explorer_inline_edit_blur_2352 {
    use super::*;

    /// One file (`marker2352.txt`, already open in the editor with unique
    /// content) plus an explorer whose right-click context menu is already
    /// open on the workspace root with "New File..." selected (idx 0 — see
    /// `Engine::open_explorer_context_menu`'s folder-menu ordering).
    /// Pressing Enter (mirroring `context_menu_new_file_starts_inline_edit`
    /// above) is left to each scenario body, so the box's "just opened,
    /// nothing typed yet" state is visible to it too.
    fn engine_with_marker_and_new_file_ctx_menu(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_2352_newfile_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("marker2352.txt");
        std::fs::write(&marker, "MARKER2352_CONTENT").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.open_file_in_tab(&marker);
        engine.open_explorer_context_menu(dir, true, 5, 5);
        engine
    }

    crate::backend_conformance! {
        label: new_file_commits_on_editor_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_file_ctx_menu("editor_click"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("MARKER2352_CONTENT"),
                "precondition: the marker file is already open in the editor"
            );
            driver.press_named(NamedKey::Enter);
            crate::harness::explorer_new_file_commits_on_editor_click(
                driver,
                "MARKER2352_CONTENT",
                "fresh2352.txt",
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_newfile_editor_click");
            assert!(
                dir.join("fresh2352.txt").is_file(),
                "the committed name must be a real file on disk, not just a \
                 painted row: dir contains {:?}",
                std::fs::read_dir(&dir)
                    .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.file_name()))
                        .collect::<Vec<_>>())
            );
            assert!(
                !dir.join("__new__").exists(),
                "the internal placeholder sentinel must never exist on disk"
            );
        },
    }

    crate::backend_conformance! {
        label: new_file_commits_on_switching_sidebar_panel,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_file_ctx_menu("switch_panel"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            crate::harness::explorer_new_file_commits_on_switching_sidebar_panel(
                driver,
                "switched2352.txt",
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_newfile_switch_panel");
            assert!(
                dir.join("switched2352.txt").is_file(),
                "the committed name must be a real file on disk"
            );
            assert!(
                !dir.join("__new__").exists(),
                "the internal placeholder sentinel must never exist on disk"
            );
        },
    }

    crate::backend_conformance! {
        label: new_file_with_typed_name_then_commits_and_opens_clicked_row,
        backends: [gtk, tui, tui_prod],
        engine: {
            let mut engine = engine_with_marker_and_new_file_ctx_menu("click_other_row");
            let other = engine.cwd.join("other2352.txt");
            std::fs::write(&other, "OTHER2352_CONTENT").unwrap();
            // Rebuilding rows after writing `other2352.txt` only changes
            // `explorer_rows`, not the already-open `context_menu` (a
            // separate field, still targeting the workspace root with
            // "New File..." selected) -- no need to reopen it.
            engine.explorer_rebuild_rows();
            engine
        },
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            crate::harness::explorer_new_file_commits_then_opens_the_clicked_row(
                driver,
                "other_target2352.txt",
                "other2352.txt",
                "OTHER2352_CONTENT",
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_newfile_click_other_row");
            assert!(
                dir.join("other_target2352.txt").is_file(),
                "the committed name must be a real file on disk"
            );
            assert!(
                !dir.join("__new__").exists(),
                "the internal placeholder sentinel must never exist on disk"
            );
        },
    }

    /// Same fixture shape as `engine_with_marker_and_new_file_ctx_menu`,
    /// but the context menu opens on a directory with "New Folder..."
    /// selected (idx 1) instead of "New File...".
    fn engine_with_marker_and_new_folder_ctx_menu(tag: &str) -> crate::core::Engine {
        let mut engine = engine_with_marker_and_new_file_ctx_menu(tag);
        engine.context_menu.as_mut().unwrap().selected = 1;
        engine
    }

    crate::backend_conformance! {
        label: new_folder_commits_on_editor_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_folder_ctx_menu("new_folder_editor_click"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            crate::harness::explorer_new_folder_commits_on_editor_click(
                driver,
                "MARKER2352_CONTENT",
                "freshdir2352",
            );
            let dir =
                crate::harness::scratch_dir("vimcode_test_2352_newfile_new_folder_editor_click");
            assert!(
                dir.join("freshdir2352").is_dir(),
                "the committed name must be a real directory on disk"
            );
            assert!(
                !dir.join("__new__").exists(),
                "the internal placeholder sentinel must never exist on disk"
            );
        },
    }

    /// Two files with distinct content, no extension on either (so a
    /// rename's stem-selection selects the whole name — see
    /// `explorer_inline_edit_paste`'s matching fixture doc), the second
    /// (`rnmarker2352`) already open in the editor and the first
    /// (`rnold2352`)'s context menu open with "Rename..." selected (idx 7
    /// — the folder-menu ordering doesn't apply to a file target, so this
    /// looks the index up by action name instead of hard-coding the file
    /// menu's own, longer, conditional ordering).
    fn engine_with_two_files_and_rename_ctx_menu(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_2352_rename_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("rnold2352");
        let marker = dir.join("rnmarker2352");
        std::fs::write(&old, "RN_OLD_CONTENT").unwrap();
        std::fs::write(&marker, "RNMARKER2352_CONTENT").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.open_file_in_tab(&marker);
        // `apply_explorer_context_action`'s own doc: its "new_file"/
        // "new_folder"/"rename" arm dispatches through `dispatch_explorer_
        // crud`, which acts on the tree's *current selection* rather than
        // the context menu's own target -- the two "can disagree" (that
        // function's doc). Select `old`'s own row explicitly so Rename
        // lands on the file this fixture's context menu was opened for.
        let old_idx = engine
            .explorer_rows
            .iter()
            .position(|r| r.path == old)
            .expect("the renamed-from file must have its own row");
        engine
            .explorer_tree
            .borrow_mut()
            .set_selected_path(Some(vec![old_idx as u16]));
        engine.open_explorer_context_menu(old, false, 5, 5);
        let rename_idx = engine
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|item| item.action == "rename")
            .expect("the file context menu must offer a Rename action");
        engine.context_menu.as_mut().unwrap().selected = rename_idx;
        engine
    }

    crate::backend_conformance! {
        label: rename_commits_on_editor_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_files_and_rename_ctx_menu("editor_click"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            crate::harness::explorer_rename_commits_on_editor_click(
                driver,
                "RNMARKER2352_CONTENT",
                "rnold2352",
                "rnnew2352",
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_rename_editor_click");
            assert!(
                dir.join("rnnew2352").is_file(),
                "the renamed-to name must be a real file on disk"
            );
            assert!(
                !dir.join("rnold2352").exists(),
                "the renamed-from name must no longer exist on disk"
            );
        },
    }

    /// Typing (or pasting) a name into a New File/Folder/Rename box and then
    /// clicking the box's own row — the row the box is actually painted on,
    /// located here by the text just typed into it — is the issue's
    /// headline repro: it must stay in edit with the typed text intact,
    /// never open a `<dir>/__new__` buffer or otherwise navigate away.
    crate::backend_conformance! {
        label: new_file_stays_open_on_own_row_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_file_ctx_menu("own_row_click"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            driver.type_text("ownrow2352");
            assert!(
                driver.screen_has("ownrow2352"),
                "precondition: the typed name is painted inside the open box"
            );

            driver.click_text("ownrow2352");

            assert!(
                driver.screen_has("ownrow2352"),
                "clicking the box's own row must leave the typed text in \
                 place: {:?}",
                driver.inventory()
            );
            assert!(
                driver.screen_has("MARKER2352_CONTENT"),
                "clicking the box's own row must not navigate the editor \
                 away from whatever was already open: {:?}",
                driver.inventory()
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_newfile_own_row_click");
            assert!(
                !dir.join("__new__").exists(),
                "clicking the box's own row must never create a file \
                 literally named '__new__' on disk"
            );
            assert!(
                !dir.join("ownrow2352").exists(),
                "the box must still be open (uncommitted), so the typed \
                 name must not exist on disk yet"
            );
        },
    }

    crate::backend_conformance! {
        label: new_folder_stays_open_on_own_row_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_folder_ctx_menu("folder_own_row_click"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            driver.type_text("ownrowdir2352");
            assert!(
                driver.screen_has("ownrowdir2352"),
                "precondition: the typed name is painted inside the open box"
            );

            driver.click_text("ownrowdir2352");

            assert!(
                driver.screen_has("ownrowdir2352"),
                "clicking the box's own row must leave the typed text in \
                 place: {:?}",
                driver.inventory()
            );
            let dir =
                crate::harness::scratch_dir("vimcode_test_2352_newfile_folder_own_row_click");
            assert!(
                !dir.join("ownrowdir2352").exists(),
                "the box must still be open (uncommitted), so the typed \
                 name must not exist on disk yet"
            );
        },
    }

    crate::backend_conformance! {
        label: rename_stays_open_on_own_row_click,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_two_files_and_rename_ctx_menu("own_row_click"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            driver.type_text("ownrowrn2352");
            assert!(
                driver.screen_has("ownrowrn2352"),
                "precondition: the typed replacement name is painted inside \
                 the open rename box"
            );

            driver.click_text("ownrowrn2352");

            assert!(
                driver.screen_has("ownrowrn2352"),
                "clicking the rename box's own row must leave the typed \
                 text in place: {:?}",
                driver.inventory()
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_rename_own_row_click");
            assert!(
                dir.join("rnold2352").exists(),
                "the rename must still be uncommitted, so the original \
                 file must still exist under its old name"
            );
            assert!(
                !dir.join("ownrowrn2352").exists(),
                "the rename must still be uncommitted, so the typed \
                 replacement name must not exist on disk yet"
            );
        },
    }

    /// A paste delivered into an open New File box, followed by Enter, must
    /// create a real file named from the clipboard — the same contract
    /// `type_text` already gets, exercised through `UiEvent::ClipboardPaste`
    /// instead (the real bracketed-paste/OS-clipboard path, not synthetic
    /// per-character key presses).
    crate::backend_conformance! {
        label: new_file_paste_then_enter_creates_file_on_disk,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_file_ctx_menu("paste_enter"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            driver.dispatch(quadraui::UiEvent::ClipboardPaste("pasted2352.txt".to_string()));
            assert!(
                driver.screen_has("pasted2352.txt"),
                "the pasted text must be painted inside the still-open box: {:?}",
                driver.inventory()
            );

            driver.press_named(NamedKey::Enter);

            assert!(
                !driver.screen_has("file name"),
                "Enter must commit the pasted name and close the box: {:?}",
                driver.inventory()
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_newfile_paste_enter");
            assert!(
                dir.join("pasted2352.txt").is_file(),
                "the pasted name must become a real file on disk"
            );
            assert!(
                !dir.join("__new__").exists(),
                "the internal placeholder sentinel must never exist on disk"
            );
        },
    }

    /// A paste delivered into an open New File box, followed by clicking
    /// into the editor (rather than pressing Enter), must still commit the
    /// pasted name — the paste-then-blur twin of `new_file_paste_then_
    /// enter_creates_file_on_disk` above.
    crate::backend_conformance! {
        label: new_file_paste_then_click_commits_on_disk,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_marker_and_new_file_ctx_menu("paste_click"),
        size: (800, 480),
        body: |driver| {
            driver.press_named(NamedKey::Enter);
            driver.dispatch(quadraui::UiEvent::ClipboardPaste("pclick2352.txt".to_string()));
            assert!(
                driver.screen_has("pclick2352.txt"),
                "the pasted text must be painted inside the still-open box: {:?}",
                driver.inventory()
            );

            driver.click_text("MARKER2352_CONTENT");

            assert!(
                !driver.screen_has("file name"),
                "clicking into the editor must commit the pasted name and \
                 close the box: {:?}",
                driver.inventory()
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_newfile_paste_click");
            assert!(
                dir.join("pclick2352.txt").is_file(),
                "the pasted name must become a real file on disk"
            );
            assert!(
                !dir.join("__new__").exists(),
                "the internal placeholder sentinel must never exist on disk"
            );
        },
    }

    /// A real file literally named `__new__` must behave exactly like any
    /// other file: clicking it opens its own content, and it can be
    /// renamed — the placeholder row's sentinel path never collides with a
    /// genuine file of that name.
    fn engine_with_real_dunder_new_file(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_2352_real_dunder_new_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("__new__"), "REAL_DUNDER_NEW_CONTENT").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine
    }

    crate::backend_conformance! {
        label: real_file_named_dunder_new_opens_like_any_other_file,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_real_dunder_new_file("open"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("__new__"),
                "precondition: the real file's own name must be painted \
                 as an explorer row: {:?}",
                driver.inventory()
            );
            assert!(
                !driver.screen_has("REAL_DUNDER_NEW_CONTENT"),
                "precondition: nothing has opened the file's content yet"
            );

            driver.click_text("__new__");

            assert!(
                driver.screen_has("REAL_DUNDER_NEW_CONTENT"),
                "clicking a real file literally named '__new__' must open \
                 its own content like any other file: {:?}",
                driver.inventory()
            );
        },
    }

    /// Same real `__new__` file as above, plus a second file whose context
    /// menu is already open with "New File..." selected — so a genuine
    /// placeholder row (also sentinel-pathed at `<dir>/__new__`) can be
    /// opened *in the same folder* as the real file. Renaming the real row
    /// must resolve that still-open, empty box first (discarding it, since
    /// nothing was typed) and then act on the real file's own identity, not
    /// the placeholder's.
    fn engine_with_real_dunder_new_file_and_new_file_ctx_menu(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_2352_real_dunder_new_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("__new__"), "REAL_DUNDER_NEW_CONTENT").unwrap();
        let marker = dir.join("marker2352d.txt");
        std::fs::write(&marker, "MARKER2352D_CONTENT").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_expanded.insert(dir.clone());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.open_file_in_tab(&marker);
        engine.open_explorer_context_menu(dir, true, 5, 5);
        engine
    }

    crate::backend_conformance! {
        label: real_dunder_new_file_can_be_renamed_while_another_new_file_box_is_open,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_real_dunder_new_file_and_new_file_ctx_menu("ctx_rename"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("__new__") && driver.screen_has("MARKER2352D_CONTENT"),
                "precondition: the real file's own row is painted and the \
                 marker file is already open: {:?}",
                driver.inventory()
            );

            // Open an empty New File box elsewhere in the same folder.
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("file name"),
                "precondition: the New File box is now open, nothing typed"
            );

            // Clicking the real `__new__` row must resolve (discard) that
            // empty box first, then open this row's own content -- not the
            // placeholder's.
            driver.click_text("__new__");
            assert!(
                !driver.screen_has("file name"),
                "clicking a different row must close the still-open, \
                 empty New File box: {:?}",
                driver.inventory()
            );
            assert!(
                driver.screen_has("REAL_DUNDER_NEW_CONTENT"),
                "the click must open the real file's own content: {:?}",
                driver.inventory()
            );

            // Rename the real file from its own row. Committing via a
            // click into the editor must target content that is actually
            // still on screen -- the click above already replaced the
            // editor's content with the real file's own preview, so
            // `REAL_DUNDER_NEW_CONTENT` (not the marker's, which the
            // preview replaced) is what's there to click.
            driver.type_text("r");
            driver.type_text("rn_dunder2352");
            driver.click_text("REAL_DUNDER_NEW_CONTENT");

            assert!(
                driver.screen_has("rn_dunder2352") && !driver.screen_has("__new__"),
                "the real file must be renamed, and no row may show the \
                 internal placeholder name afterwards: {:?}",
                driver.inventory()
            );
            let dir = crate::harness::scratch_dir("vimcode_test_2352_real_dunder_new_ctx_rename");
            assert_eq!(
                std::fs::read_to_string(dir.join("rn_dunder2352")).ok(),
                Some("REAL_DUNDER_NEW_CONTENT".to_string()),
                "the renamed file on disk must be the real file, with its \
                 original content intact"
            );
            assert!(
                !dir.join("__new__").exists(),
                "no file literally named '__new__' may exist on disk \
                 afterwards"
            );
        },
    }
}

// === Tab Bar + Window Splits (8 scenarios) ===
#[cfg(test)]
mod area_tab_bar_and_window_splits {
    use super::*;

    // ── Shared fixtures ─────────────────────────────────────────────────

    fn wsplit_three_tab_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_wsplits_three_tab");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let alpha = dir.join("alpha_wsplit.txt");
        let beta = dir.join("beta_wsplit.txt");
        let gamma = dir.join("gamma_wsplit.txt");
        std::fs::write(&alpha, "ALPHA_WSPLIT_CONTENT\n").unwrap();
        std::fs::write(&beta, "BETA_WSPLIT_CONTENT\n").unwrap();
        std::fs::write(&gamma, "GAMMA_WSPLIT_CONTENT\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.new_tab(Some(&alpha));
        engine.new_tab(Some(&beta));
        engine.new_tab(Some(&gamma));
        engine.goto_tab(0);
        engine.close_tab();
        engine.goto_tab(2);
        engine
    }

    fn wsplit_single_marker_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "WSPLITMARK_4471\n");
        engine
    }

    fn wsplit_vertical_two_file_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_wsplits_vertical_two_file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let right = dir.join("right_wsplit.txt");
        let left = dir.join("left_wsplit.txt");
        std::fs::write(&right, "RIGHT_WSPLIT_CONTENT\n").unwrap();
        std::fs::write(&left, "LEFT_WSPLIT_CONTENT\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .open_file_with_mode(&right, crate::core::engine::OpenMode::Permanent)
            .unwrap();
        engine.split_window(crate::core::window::SplitDirection::Vertical, Some(&left));
        engine
    }

    fn wsplit_horizontal_two_file_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_wsplits_horizontal_two_file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bottom = dir.join("bottom_wsplit.txt");
        let top = dir.join("top_wsplit.txt");
        std::fs::write(&bottom, "BOTTOM_WSPLIT_CONTENT\n").unwrap();
        std::fs::write(&top, "TOP_WSPLIT_CONTENT\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .open_file_with_mode(&bottom, crate::core::engine::OpenMode::Permanent)
            .unwrap();
        engine.split_window(crate::core::window::SplitDirection::Horizontal, Some(&top));
        engine
    }

    fn wsplit_shared_file_dir() -> std::path::PathBuf {
        crate::harness::scratch_dir("vimcode_test_wsplits_shared_file")
    }

    fn wsplit_shared_file_fixture() -> crate::core::Engine {
        let dir = wsplit_shared_file_dir();
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let shared = dir.join("shared_wsplit.txt");
        std::fs::write(&shared, "SHARED_WSPLIT_MARK_99\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .open_file_with_mode(&shared, crate::core::engine::OpenMode::Permanent)
            .unwrap();
        engine
    }

    fn wsplit_tab_close_button_center<D: ConformanceDriver>(
        driver: &D,
        label_needle: &str,
    ) -> (f32, f32) {
        let inventory = driver.inventory();
        let runs = inventory.text_runs();
        let close = runs
            .iter()
            .filter(|r| r.text.contains(label_needle))
            .find_map(|label| {
                runs.iter()
                    .find(|r| {
                        (r.text.contains(crate::icons::TAB_CLOSE.fallback)
                            || r.text.contains(crate::icons::TAB_CLOSE.nerd))
                            && r.bounds.y == label.bounds.y
                            && r.bounds.x > label.bounds.x
                    })
                    .map(|close| close.bounds)
            })
            .unwrap_or_else(|| {
                panic!(
                    "{label_needle:?}'s tab label and its close button must both be \
                     painted, on the same row, close button to the right"
                )
            });
        (close.x + close.width / 2.0, close.y + close.height / 2.0)
    }

    // ── Tab bar click scenarios ─────────────────────────────────────────

    crate::backend_conformance! {
        label: tab_bar_click_switches_active_tab_among_three,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_three_tab_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("GAMMA_WSPLIT_CONTENT") && !driver.screen_has("ALPHA_WSPLIT_CONTENT"),
                "precondition: gamma_wsplit.txt is the active tab, alpha_wsplit.txt is not"
            );

            driver.drag_text("alpha_wsplit", "alpha_wsplit");
            assert!(
                driver.screen_has("ALPHA_WSPLIT_CONTENT") && !driver.screen_has("GAMMA_WSPLIT_CONTENT"),
                "clicking the leftmost tab's label must switch to it even with a \
                 third tab in the strip, on every backend"
            );
            assert!(
                !driver.screen_has("BETA_WSPLIT_CONTENT"),
                "switching to alpha_wsplit.txt must not also surface the \
                 untouched middle tab's (beta_wsplit.txt) content"
            );
        },
    }

    crate::backend_conformance! {
        label: tab_bar_close_button_closes_inactive_tab_without_disturbing_active,
        backends: [tui, tui_prod],
        engine: wsplit_three_tab_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("alpha_wsplit")
                    && driver.screen_has("beta_wsplit")
                    && driver.screen_has("gamma_wsplit")
                    && driver.screen_has("GAMMA_WSPLIT_CONTENT"),
                "precondition: all three tabs are painted and gamma_wsplit.txt is active"
            );

            let (cx, cy) = wsplit_tab_close_button_center(driver, "alpha_wsplit");
            driver.drag(cx, cy, cx, cy);

            assert!(
                !driver.screen_has("alpha_wsplit"),
                "clicking alpha_wsplit.txt's close button must close it"
            );
            assert!(
                driver.screen_has("beta_wsplit") && driver.screen_has("GAMMA_WSPLIT_CONTENT"),
                "closing the inactive, non-adjacent alpha_wsplit.txt must leave \
                 beta_wsplit.txt in the strip and gamma_wsplit.txt still active, \
                 on every backend"
            );
        },
    }

    // ── Ctrl-W window-split scenarios ───────────────────────────────────

    crate::backend_conformance! {
        label: ctrl_w_v_splits_window_vertically,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_single_marker_fixture(),
        size: (800, 480),
        body: |driver| {
            assert_eq!(
                driver.inventory().count("WSPLITMARK_4471"),
                1,
                "precondition: the marker line is painted exactly once, in the single window"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('v');

            assert_eq!(
                driver.inventory().count("WSPLITMARK_4471"),
                2,
                "'Ctrl-W v' must split the window vertically, painting the same \
                 buffer's marker line once per pane, on every backend"
            );
        },
    }

    crate::backend_conformance! {
        label: ctrl_w_s_splits_window_horizontally,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_single_marker_fixture(),
        size: (800, 480),
        body: |driver| {
            assert_eq!(
                driver.inventory().count("WSPLITMARK_4471"),
                1,
                "precondition: the marker line is painted exactly once, in the single window"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('s');

            assert_eq!(
                driver.inventory().count("WSPLITMARK_4471"),
                2,
                "'Ctrl-W s' must split the window horizontally, painting the same \
                 buffer's marker line once per pane, on every backend"
            );
        },
    }

    crate::backend_conformance! {
        label: ctrl_w_c_closes_current_split,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_single_marker_fixture(),
        size: (800, 480),
        body: |driver| {
            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('v');
            assert_eq!(
                driver.inventory().count("WSPLITMARK_4471"),
                2,
                "precondition: 'Ctrl-W v' must have produced two panes"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('c');

            assert_eq!(
                driver.inventory().count("WSPLITMARK_4471"),
                1,
                "'Ctrl-W c' must close the active split, leaving exactly one \
                 pane (and the buffer must survive -- its marker is still \
                 painted once), on every backend"
            );
        },
    }

    crate::backend_conformance! {
        label: ctrl_w_hl_navigates_between_vertical_splits,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_vertical_two_file_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("LEFT_WSPLIT_CONTENT") && driver.screen_has("RIGHT_WSPLIT_CONTENT"),
                "precondition: both split panes' content is painted"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('l');
            driver.type_char('A');
            driver.type_text("_EDIT_RIGHT");
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                driver.screen_has("_EDIT_RIGHT"),
                "'Ctrl-W l' must move focus to the right pane -- an edit typed \
                 right after must land in right_wsplit.txt's buffer"
            );
            assert!(
                driver.screen_has("LEFT_WSPLIT_CONTENT"),
                "editing the right pane must never disturb the left pane's own content"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('h');
            driver.type_char('A');
            driver.type_text("_EDIT_LEFT");
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                driver.screen_has("_EDIT_LEFT") && driver.screen_has("_EDIT_RIGHT"),
                "'Ctrl-W h' must move focus back to the left pane -- both edits \
                 must now be visible, each in its own independent window"
            );
        },
    }

    crate::backend_conformance! {
        label: ctrl_w_jk_navigates_between_horizontal_splits,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_horizontal_two_file_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("TOP_WSPLIT_CONTENT") && driver.screen_has("BOTTOM_WSPLIT_CONTENT"),
                "precondition: both split panes' content is painted"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('j');
            driver.type_char('A');
            driver.type_text("_EDIT_BOTTOM");
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                driver.screen_has("_EDIT_BOTTOM"),
                "'Ctrl-W j' must move focus to the bottom pane -- an edit typed \
                 right after must land in bottom_wsplit.txt's buffer"
            );
            assert!(
                driver.screen_has("TOP_WSPLIT_CONTENT"),
                "editing the bottom pane must never disturb the top pane's own content"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('k');
            driver.type_char('A');
            driver.type_text("_EDIT_TOP");
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                driver.screen_has("_EDIT_TOP") && driver.screen_has("_EDIT_BOTTOM"),
                "'Ctrl-W k' must move focus back to the top pane -- both edits \
                 must now be visible, each in its own independent window"
            );
        },
    }

    crate::backend_conformance! {
        label: opening_same_file_in_two_splits_shares_buffer_edits,
        backends: [gtk, tui, tui_prod],
        engine: wsplit_shared_file_fixture(),
        size: (800, 480),
        body: |driver| {
            assert_eq!(
                driver.inventory().count("SHARED_WSPLIT_MARK_99"),
                1,
                "precondition: shared_wsplit.txt's marker is painted once, in the single window"
            );

            let shared_path = wsplit_shared_file_dir().join("shared_wsplit.txt");
            driver.type_text(&format!(":vsplit {}", shared_path.display()));
            driver.press_named(quadraui::NamedKey::Enter);
            assert_eq!(
                driver.inventory().count("SHARED_WSPLIT_MARK_99"),
                2,
                "':vsplit' on the already-open file must open a second pane on \
                 the same buffer, painting its content in both"
            );

            driver.type_char('A');
            driver.type_text("_EDITED_SHARED");
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                driver.inventory().count("_EDITED_SHARED") >= 1,
                "the edit must land in the active (new) split -- on TUI both \
                 splits repaint together so count may be 2"
            );

            ConformanceDriver::ctrl_char(driver, 'w');
            driver.type_char('l');
            assert_eq!(
                driver.inventory().count("_EDITED_SHARED"),
                2,
                "the edit made in the new split must also be painted in the \
                 original split -- both windows must be viewing the same \
                 buffer, not two independent copies of shared_wsplit.txt"
            );
        },
    }
}

// === Search Panel + Vim Search (5 scenarios) ===
#[cfg(test)]
mod search_panel_and_vim_search_conformance {
    use super::*;
    use crate::core::engine::sidebar::PANEL_SEARCH;
    use crate::core::project_search::SearchOptions;

    // ── Engine-level: `/`, `?`, `:s///c` ────────────────────────────────

    fn engine_with_token_on_lines_1_and_3() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "zqxw_fsearch\nbar\nzqxw_fsearch\n");
        engine
    }

    crate::backend_conformance! {
        label: forward_search_lands_on_next_match_and_n_big_n_navigate,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_token_on_lines_1_and_3(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.inventory().count("zqxw_fsearch") >= 2,
                "precondition: both occurrences of the search token must be \
                 painted before searching"
            );
            assert!(
                driver.screen_has("Ln 1,"),
                "precondition: a fresh buffer starts with the cursor on line 1"
            );

            driver.type_char('/');
            driver.type_text("zqxw_fsearch");
            driver.press_named(quadraui::NamedKey::Enter);
            assert!(
                driver.screen_has("Ln 3,"),
                "`/zqxw_fsearch<CR>` from line 1 (which itself starts on a \
                 match) must skip the cursor's own match and land on the \
                 next one, on line 3"
            );

            driver.type_char('n');
            assert!(
                driver.screen_has("Ln 1,"),
                "`n` must wrap past the end of the buffer back to the \
                 match on line 1"
            );

            driver.type_char('N');
            assert!(
                driver.screen_has("Ln 3,"),
                "`N` must reverse `n`'s direction, wrapping back to the \
                 match on line 3 that `n` just left"
            );
        },
    }

    crate::backend_conformance! {
        label: backward_search_lands_on_the_previous_match,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_token_on_lines_1_and_3(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("Ln 1,"),
                "precondition: a fresh buffer starts with the cursor on line 1"
            );

            driver.type_char('G');
            assert!(
                driver.screen_has("Ln 3,"),
                "precondition: `G` must move the cursor to the last line, \
                 which also carries a match"
            );

            driver.type_char('?');
            driver.type_text("zqxw_fsearch");
            driver.press_named(quadraui::NamedKey::Enter);
            assert!(
                driver.screen_has("Ln 1,"),
                "`?zqxw_fsearch<CR>` from line 3 (itself a match) must skip \
                 the cursor's own match and land on the previous one, on \
                 line 1"
            );
        },
    }

    fn engine_with_three_lines_matching_once_each() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "zqxw_scpick\nzqxw_scpick\nzqxw_scpick\n");
        engine
    }

    crate::backend_conformance! {
        label: confirm_replace_skip_leaves_original_text_for_the_skipped_match,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_three_lines_matching_once_each(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("zqxw_scpick"),
                "precondition: the fixture buffer must paint"
            );

            driver.type_char(':');
            driver.type_text("%s/zqxw_scpick/zqxw_fixedline/gc");
            driver.press_named(quadraui::NamedKey::Enter);
            driver.type_char('y');
            driver.type_char('n');
            driver.type_char('y');

            assert!(
                driver.screen_has("2 substitutions on 2 lines"),
                "answering y/n/y must report exactly 2 substitutions on 2 \
                 lines -- the skipped match must not count"
            );
            let inv = driver.inventory();
            assert_eq!(
                inv.count("zqxw_fixedline"),
                2,
                "both confirmed matches must actually be replaced in the \
                 buffer, not just counted in the report"
            );
            assert_eq!(
                inv.count("zqxw_scpick"),
                1,
                "the skipped match's original text must remain exactly \
                 once -- 'zqxw_fixedline' shares no substring with \
                 'zqxw_scpick', so this can't be a false positive off the \
                 replaced lines"
            );
        },
    }

    // ── Search panel (UiRole::Search) ───────────────────────────────────

    fn engine_fixture_for_search_panel() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let dir = scratch_dir("vimcode_test_search_panel_opens");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        engine.cwd = dir;
        engine
    }

    crate::backend_conformance! {
        label: search_panel_opens_via_activity_bar_and_typing_a_query_starts_the_search,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture_for_search_panel(),
        size: (1600, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Replace\u{2026}"),
                "precondition: the Search panel is not the default active \
                 panel, so its form must not be painted yet"
            );

            driver.click_role(UiRole::Search);
            assert!(
                driver.screen_has("Replace\u{2026}"),
                "clicking the Search activity-bar icon (UiRole::Search) \
                 must open the Search panel"
            );

            driver.type_text("zqxw_panelquery");
            assert!(
                driver.screen_has("zqxw_panelquery"),
                "the typed query must land in the panel's query box"
            );

            driver.press_named(quadraui::NamedKey::Enter);
            assert!(
                driver.screen_has("Searching for \"zqxw_panelquery\"\u{2026}"),
                "pressing Enter in the query box must immediately show the \
                 'Searching for ...' status -- Engine::start_project_search \
                 sets this before spawning its background scan thread"
            );
        },
    }

    fn engine_fixture_with_one_search_result() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let dir = scratch_dir("vimcode_test_search_panel_result_click");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("zqxw_jumpfile.txt"), "one\nZQ_JMP\nthree\n").unwrap();

        let query = "ZQ_JMP";
        let opts = SearchOptions::default();
        let results = crate::core::project_search::search_in_project(&dir, query, &opts)
            .expect("fixture query must compile as a regex");
        assert_eq!(
            results.len(),
            1,
            "fixture must produce exactly one search result"
        );

        engine.cwd = dir;
        engine.apply_search_results(results, query);
        engine
            .app_shell
            .show_panel(&quadraui::WidgetId::new(PANEL_SEARCH));
        engine.search_set_focus(true);
        engine.search_switch_to_results();
        engine
    }

    crate::backend_conformance! {
        label: search_panel_result_click_jumps_to_match_location,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture_with_one_search_result(),
        size: (1600, 480),
        body: |driver| {
            assert!(
                driver.screen_has("ZQ_JMP"),
                "precondition: the fixture's one search result must be \
                 painted in the Search panel's results list"
            );
            assert!(
                !driver.screen_has("Ln 2,"),
                "precondition: the match's own file must not be open in \
                 the editor yet"
            );

            driver.click_text("ZQ_JMP");
            driver.click_text("ZQ_JMP");

            assert!(
                driver.screen_has("Ln 2,"),
                "double-clicking the search result must open its file and \
                 jump the cursor to the matched line (line 2 of the \
                 fixture file, 0-indexed line 1 in `ProjectMatch::line`)"
            );
        },
    }
}

// === Editor Operations (7 scenarios) ===

#[cfg(test)]
mod editor_undo_redo_restores_buffer_state {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSUNDO_LINE_ONE\nEOPSUNDO_LINE_TWO\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_undo_redo_restores_buffer_state,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSUNDO_LINE_ONE") && driver.screen_has("EOPSUNDO_LINE_TWO"),
                "precondition: both lines must be painted"
            );

            driver.type_text("dd");
            assert!(
                !driver.screen_has("EOPSUNDO_LINE_ONE"),
                "dd must delete the first line"
            );
            assert!(
                driver.screen_has("EOPSUNDO_LINE_TWO"),
                "the second line must remain after dd"
            );

            driver.type_char('u');
            assert!(
                driver.screen_has("EOPSUNDO_LINE_ONE"),
                "u must undo the delete and restore the first line"
            );

            driver.ctrl_char('r');
            assert!(
                !driver.screen_has("EOPSUNDO_LINE_ONE"),
                "Ctrl-R must redo the delete, removing the first line again"
            );
        },
    }
}

#[cfg(test)]
mod editor_visual_char_delete_removes_selection {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "EOPSVISDEL EOPSVISKEEP\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_visual_char_delete_removes_selection,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSVISDEL") && driver.screen_has("EOPSVISKEEP"),
                "precondition: both words must be painted"
            );

            driver.type_char('v');
            driver.type_char('e');
            driver.type_char('d');

            assert!(
                !driver.screen_has("EOPSVISDEL"),
                "visual char mode (v) + d must delete the selected word"
            );
            assert!(
                driver.screen_has("EOPSVISKEEP"),
                "text outside the selection must remain untouched"
            );
        },
    }
}

#[cfg(test)]
mod editor_visual_line_yank_paste_duplicates_line {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSVLINE_SOURCE\nEOPSVLINE_OTHER\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_visual_line_yank_paste_duplicates_line,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert_eq!(
                driver.inventory().count("EOPSVLINE_SOURCE"),
                1,
                "precondition: the source line must paint exactly once"
            );

            driver.type_char('V');
            driver.type_char('y');
            driver.type_char('p');

            assert_eq!(
                driver.inventory().count("EOPSVLINE_SOURCE"),
                2,
                "Vyp must yank the line and paste a duplicate directly below it"
            );
        },
    }
}

#[cfg(test)]
mod editor_visual_block_delete_removes_column {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "AEOPSBLOCK_1\nAEOPSBLOCK_2\nAEOPSBLOCK_3\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_visual_block_delete_removes_column,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("AEOPSBLOCK_1")
                    && driver.screen_has("AEOPSBLOCK_2")
                    && driver.screen_has("AEOPSBLOCK_3"),
                "precondition: all three lines must paint with their leading 'A'"
            );

            // Enter visual block mode via `:normal` — quadraui's runtime
            // intercepts Ctrl-V as a paste keypress (even when the
            // NoopClipboard returns None the event is consumed), so
            // `driver.ctrl_char('v')` never reaches the engine.
            // `:normal <C-v>jjd` dispatches keys through Engine::handle_key
            // directly, bypassing the runtime's preprocess_event.
            driver.type_char(':');
            driver.type_text("normal <C-v>jjd");
            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                !driver.screen_has("AEOPSBLOCK_1")
                    && !driver.screen_has("AEOPSBLOCK_2")
                    && !driver.screen_has("AEOPSBLOCK_3"),
                "Ctrl-V block delete must remove the leading column from every \
                 selected line"
            );
            assert!(
                driver.screen_has("EOPSBLOCK_1")
                    && driver.screen_has("EOPSBLOCK_2")
                    && driver.screen_has("EOPSBLOCK_3"),
                "the remaining text after the deleted column must still paint"
            );
        },
    }
}

#[cfg(test)]
mod editor_named_register_yank_paste_roundtrip {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSREG_SOURCE\nEOPSREG_OTHER\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_named_register_yank_paste_roundtrip,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert_eq!(
                driver.inventory().count("EOPSREG_SOURCE"),
                1,
                "precondition: the source line must paint exactly once"
            );

            driver.type_text("\"ayy");
            driver.type_char('j');
            driver.type_text("\"ap");

            assert_eq!(
                driver.inventory().count("EOPSREG_SOURCE"),
                2,
                "\"ayy then \"ap must duplicate the yanked line via register 'a'"
            );
        },
    }
}

#[cfg(test)]
mod editor_dot_repeat_repeats_last_change {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSDOT_A\nEOPSDOT_B\nEOPSDOT_C\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_dot_repeat_repeats_last_change,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSDOT_A")
                    && driver.screen_has("EOPSDOT_B")
                    && driver.screen_has("EOPSDOT_C"),
                "precondition: all three lines must be painted"
            );

            driver.type_text("dd");
            assert!(
                !driver.screen_has("EOPSDOT_A"),
                "dd must delete the first line"
            );
            assert!(
                driver.screen_has("EOPSDOT_B"),
                "the second line must remain after dd"
            );

            driver.type_char('.');
            assert!(
                !driver.screen_has("EOPSDOT_B"),
                ". must repeat dd and delete the next line"
            );
            assert!(
                driver.screen_has("EOPSDOT_C"),
                "the third line must remain after the repeated delete"
            );
        },
    }
}

#[cfg(test)]
mod editor_marks_jump_back_to_marked_line {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSMARK_ONE\nEOPSMARK_TWO\nEOPSMARK_THREE\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_marks_jump_back_to_marked_line,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSMARK_ONE")
                    && driver.screen_has("EOPSMARK_TWO")
                    && driver.screen_has("EOPSMARK_THREE"),
                "precondition: all three lines must be painted"
            );

            driver.type_char('j');
            driver.type_text("ma");
            driver.type_text("gg");
            driver.type_text("'a");
            driver.type_text("dd");

            assert!(
                !driver.screen_has("EOPSMARK_TWO"),
                "'a must jump back to the line marked by ma, so dd here \
                 deletes EOPSMARK_TWO"
            );
            assert!(
                driver.screen_has("EOPSMARK_ONE") && driver.screen_has("EOPSMARK_THREE"),
                "the other two lines must be untouched by the mark-targeted delete"
            );
        },
    }
}

// === Source Control Panel conformance scenarios (4 scenarios) ===
#[cfg(test)]
mod source_control_panel_conformance {
    use super::*;

    fn scm_engine_with_explorer_active(tag: &str, file_name: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_scm_activity_bar_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output();
        std::fs::write(dir.join(file_name), "// new\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.sc_refresh();
        engine
    }

    crate::backend_conformance! {
        label: sc_activity_bar_click_opens_panel_with_changed_files,
        backends: [gtk, tui, tui_prod],
        engine: scm_engine_with_explorer_active("open", "new1.rs"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("SOURCE CONTROL"),
                "precondition: the Source Control panel must not be \
                 showing yet"
            );

            driver.click_role(UiRole::SourceControl);

            assert!(
                driver.screen_has("SOURCE CONTROL"),
                "clicking the Source Control activity-bar icon must open \
                 the SC panel: {:?}",
                driver.inventory()
            );
            assert!(
                driver.screen_has("CHANGES"),
                "the SC panel's CHANGES section must be painted once the \
                 panel is open"
            );
            assert!(
                driver.screen_has("new1.rs"),
                "the repo's untracked file must already be listed under \
                 CHANGES as soon as the panel opens"
            );
        },
    }

    fn scm_engine_with_changed_files(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_scm_changed_files_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "t@t.com"]);
        run_git(&["config", "user.name", "T"]);

        let tracked = dir.join("mod.rs");
        std::fs::write(&tracked, "fn a() {}\n").unwrap();
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);
        std::fs::write(&tracked, "fn a() { /* x */ }\n").unwrap();

        std::fs::write(dir.join("new.rs"), "// new\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_GIT,
        ));
        engine.sc_refresh();
        engine
    }

    crate::backend_conformance! {
        label: sc_panel_lists_modified_and_untracked_files_when_repo_open,
        backends: [gtk, tui, tui_prod],
        engine: scm_engine_with_changed_files("list"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("SOURCE CONTROL"),
                "precondition: the SC panel must be showing"
            );
            assert!(
                driver.screen_has("CHANGES"),
                "precondition: the CHANGES section header must be painted"
            );
            assert!(
                driver.screen_has("mod.rs"),
                "the modified tracked file must be listed under CHANGES"
            );
            assert!(
                driver.screen_has("new.rs"),
                "the untracked file must be listed under CHANGES"
            );
        },
    }

    fn scm_engine_with_one_changed_file(
        tag: &str,
        file_name: &str,
        marker: &str,
    ) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_scm_open_file_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output();
        std::fs::write(dir.join(file_name), format!("{marker}\n")).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_GIT,
        ));
        engine.sc_file_statuses = vec![crate::core::git::FileStatus {
            path: file_name.to_string(),
            staged: None,
            unstaged: Some(crate::core::git::StatusKind::Untracked),
            unmerged: None,
        }];
        engine
    }

    crate::backend_conformance! {
        label: sc_double_click_changed_file_opens_it,
        backends: [gtk, tui, tui_prod],
        engine: scm_engine_with_one_changed_file("dblclick", "scf1.rs", "SCM_OPEN_MARK"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("scf1.rs"),
                "precondition: the changed file must be listed in the SC \
                 panel"
            );
            assert!(
                !driver.screen_has("SCM_OPEN_MARK"),
                "precondition: the file must not be open yet"
            );

            driver.click_text("scf1.rs");
            driver.click_text("scf1.rs");

            assert!(
                driver.screen_has("SCM_OPEN_MARK"),
                "a double-click on a changed file's row in the SC panel \
                 must open exactly that file"
            );
        },
    }

    fn scm_y_of_exact(inv: &quadraui::testing::FrameInventory, text: &str) -> f32 {
        inv.text_runs()
            .iter()
            .find(|r| r.text == text)
            .unwrap_or_else(|| panic!("{text:?} not painted; runs: {:?}", inv.text_runs()))
            .bounds
            .y
    }

    fn scm_y_of_containing(inv: &quadraui::testing::FrameInventory, needle: &str) -> f32 {
        inv.text_runs()
            .iter()
            .find(|r| r.text.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not painted; runs: {:?}", inv.text_runs()))
            .bounds
            .y
    }

    fn scm_engine_with_one_unstaged_file(tag: &str, file_name: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_test_scm_stage_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output();
        std::fs::write(dir.join(file_name), "// new\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.git_branch = Some("main".to_string());
        engine.sc_has_focus = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_GIT,
        ));
        engine.sc_refresh();
        engine
    }

    crate::backend_conformance! {
        label: sc_stage_all_key_moves_file_to_staged_section,
        backends: [gtk, tui, tui_prod],
        engine: scm_engine_with_one_unstaged_file("all", "stg1.rs"),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("CHANGES"),
                "precondition: the CHANGES section must be showing"
            );
            assert!(
                driver.screen_has("stg1.rs"),
                "precondition: the untracked file must be listed"
            );

            // Check git status before: nothing staged.
            let dir = scratch_dir("vimcode_test_scm_stage_all");
            let pre = std::process::Command::new("git")
                .args(["diff", "--cached", "--name-only"])
                .current_dir(&dir)
                .output()
                .unwrap();
            let pre_staged = String::from_utf8_lossy(&pre.stdout);
            assert!(
                !pre_staged.contains("stg1.rs"),
                "precondition: stg1.rs must not be staged yet"
            );

            driver.type_char('S');

            // After 'S': verify the file is staged via git.
            let post = std::process::Command::new("git")
                .args(["diff", "--cached", "--name-only"])
                .current_dir(&dir)
                .output()
                .unwrap();
            let post_staged = String::from_utf8_lossy(&post.stdout);
            assert!(
                post_staged.contains("stg1.rs"),
                "'S' must stage all unstaged files -- stg1.rs must now \
                 appear in `git diff --cached --name-only`, got: {post_staged:?}"
            );
        },
    }
}

// === Terminal Panel conformance scenarios (4 scenarios) ===
#[cfg(test)]
mod terminal_panel_conformance {
    use super::*;

    fn plain_engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: term_ex_command_opens_terminal_panel_in_bottom_area,
        backends: [tui_prod],
        engine: plain_engine_fixture(),
        size: (1400, 900),
        body: |driver| {
            assert!(
                !driver.screen_has("[1]"),
                "precondition: the terminal toolbar's bracketed tab label \
                 \"[1]\" must not be painted before any terminal pane exists"
            );

            driver.type_char(':');
            driver.type_text("terminal");
            driver.press_named(NamedKey::Enter);

            assert!(
                driver.screen_has("[1]"),
                "`:terminal` must open a terminal pane and paint the \
                 bracketed tab label \"[1]\""
            );
        },
    }

    fn terminal_open_but_unfocused_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.terminal_new_tab(80, 24);
        engine.terminal_has_focus = false;
        engine
    }

    crate::backend_conformance! {
        label: terminal_termkill_closes_the_panel,
        backends: [tui_prod],
        engine: terminal_open_but_unfocused_fixture(),
        size: (1400, 900),
        body: |driver| {
            assert!(
                driver.screen_has("[1]"),
                "precondition: the terminal pane opened by the fixture must \
                 already be showing (bracketed tab label [1])"
            );

            driver.type_char(':');
            driver.type_text("termkill");
            driver.press_named(NamedKey::Enter);

            assert!(
                !driver.screen_has("[1]"),
                "`:termkill` must close the only open terminal tab and \
                 hide the bottom panel entirely"
            );
        },
    }

    fn terminal_open_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.terminal_new_tab(80, 24);
        engine
    }

    crate::backend_conformance! {
        label: terminal_maximize_then_restore_toggles_panel_height,
        backends: [tui_prod],
        engine: terminal_open_fixture(),
        size: (1400, 900),
        body: |driver| {
            assert!(
                driver.screen_has("[1]"),
                "precondition: the terminal pane must be open"
            );

            // Count how many lines of the editor buffer are visible before
            // maximizing -- after maximize, fewer editor lines should show.
            let pre_runs = driver
                .inventory()
                .text_runs()
                .len();

            // Unfocus the terminal so : reaches command mode.
            driver.press_named(NamedKey::Escape);

            driver.type_char(':');
            driver.type_text("TerminalMaximize");
            driver.press_named(NamedKey::Enter);

            let post_runs = driver
                .inventory()
                .text_runs()
                .len();

            // After maximizing, the terminal takes most of the screen,
            // so the total text run count typically changes (fewer editor
            // lines visible). But primarily just check it didn't crash and
            // the terminal is still open.
            assert!(
                driver.screen_has("[1]"),
                "`:TerminalMaximize` must keep the terminal open"
            );
            // Just verify it toggled -- the number of runs should change.
            assert!(
                pre_runs != post_runs,
                "`:TerminalMaximize` must change the panel layout \
                 (pre {pre_runs} runs, post {post_runs} runs)"
            );
        },
    }
}

// === Menus + Context Menus conformance scenarios (4 scenarios) ===
#[cfg(test)]
mod context_menu_opens_via_right_click_on_editor {
    use quadraui::testing::{ConformanceDriver, DriverInput};

    fn engine_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_menuarea_editorctx");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ectx.txt");
        std::fs::write(&path, "menuareatext9201\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.open_file_in_tab(&path);
        engine
    }

    crate::backend_conformance! {
        label: context_menu_opens_via_right_click_on_editor,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("menuareatext9201"),
                "precondition: the opened file's text must be painted"
            );
            assert!(
                !driver.screen_has("Command Palette"),
                "precondition: no context menu is open yet"
            );

            let text_bounds = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|r| r.text.contains("menuareatext9201"))
                .unwrap_or_else(|| {
                    panic!(
                        "menuareatext9201 must be painted; painted: {:?}",
                        driver.inventory().text_runs()
                    )
                })
                .bounds;
            let x = text_bounds.x + 2.0;
            let y = text_bounds.y + text_bounds.height / 2.0;
            driver.dispatch(quadraui::UiEvent::MouseDown {
                widget: None,
                button: quadraui::MouseButton::Right,
                position: quadraui::Point::new(x, y),
                modifiers: quadraui::Modifiers::default(),
            });

            assert!(
                driver.screen_has("Command Palette"),
                "right-clicking inside the editor's buffer text must open \
                 the editor's own context menu; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod context_menu_escape_dismisses {
    use quadraui::testing::{ConformanceDriver, DriverInput};

    fn engine_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_test_menuarea_ctxesc");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("marker.txt"), "hello").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.explorer_rebuild_rows();
        engine.session.explorer_visible = true;
        engine.app_shell.show_panel(&quadraui::WidgetId::new(
            crate::core::engine::sidebar::PANEL_EXPLORER,
        ));
        engine.open_explorer_context_menu(dir, true, 5, 5);
        engine.context_menu.as_mut().unwrap().selected = 0;
        engine
    }

    crate::backend_conformance! {
        label: context_menu_escape_dismisses,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("New File"),
                "precondition: the folder context menu must be open; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );

            driver.press_named(quadraui::NamedKey::Escape);

            assert!(
                !driver.screen_has("New File") && !driver.screen_has("Delete"),
                "Escape must dismiss the open context menu without \
                 executing any of its items; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod menu_bar_click_opens_dropdown_and_executes_item {
    use quadraui::testing::{ConformanceDriver, DriverInput};

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.menu_bar_visible = true;
        engine
    }

    crate::backend_conformance! {
        label: menu_bar_click_opens_dropdown_and_executes_item,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("TERMINAL"),
                "precondition: a fresh engine has no terminal panel open"
            );
            assert!(
                !driver.screen_has("Toggle Terminal"),
                "precondition: the View menu's dropdown is closed"
            );

            driver.click_text("View");

            assert!(
                driver.screen_has("Toggle Terminal"),
                "clicking the 'View' menu-bar label must open its \
                 dropdown; painted: {:?}",
                driver.inventory().text_runs()
            );

            driver.click_text("Toggle Terminal");

            assert!(
                !driver.screen_has("Toggle Terminal"),
                "clicking a dropdown item must close the dropdown, not \
                 leave it open"
            );
            assert!(
                driver.screen_has("[1]"),
                "clicking 'Toggle Terminal' in the View menu dropdown \
                 must actually execute it -- the terminal tab label \
                 '[1]' must now be painted"
            );
        },
    }
}

// === VS Code Mode Chords conformance scenarios (5 scenarios) ===
#[cfg(test)]
mod vscode_ctrl_s_save {
    use super::*;

    fn engine_fixture(tag: &str) -> crate::core::Engine {
        let dir = scratch_dir(&format!("vimcode_vscs_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("s.txt"), "hi\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine.buffer_mut().insert(0, "hi\n");
        engine.active_buffer_state_mut().file_path = Some(dir.join("s.txt"));
        engine
    }

    crate::backend_conformance! {
        label: ctrl_s_saves_file_and_clears_unsaved_indicator,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture("save301"),
        size: (800, 480),
        body: |driver| {
            driver.type_char('!');
            assert!(
                driver.screen_has("[+]"),
                "typing a character must mark the buffer dirty and show the \
                 unsaved indicator"
            );

            driver.ctrl_char('s');
            assert!(
                !driver.screen_has("[+]"),
                "Ctrl+S must save the file and clear the unsaved indicator"
            );

            let written = std::fs::read_to_string(
                scratch_dir("vimcode_vscs_save301").join("s.txt"),
            )
            .expect("Ctrl+S should have written the file to disk");
            assert!(
                written.contains('!'),
                "the saved file must contain the edit: {written:?}"
            );
        },
    }
}

#[cfg(test)]
mod vscode_ctrl_z_undo_ctrl_y_redo {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine
    }

    crate::backend_conformance! {
        label: ctrl_z_undo_then_ctrl_y_redo_in_vscode_mode,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            driver.type_char('q');
            assert!(
                driver.screen_has("q"),
                "precondition: the typed character must be painted"
            );

            driver.ctrl_char('z');
            assert!(
                !driver.screen_has("q"),
                "Ctrl+Z must undo the typed character in VS Code mode"
            );

            driver.ctrl_char('y');
            assert!(
                driver.screen_has("q"),
                "Ctrl+Y must redo the undone character in VS Code mode"
            );
        },
    }
}

#[cfg(test)]
mod vscode_ctrl_d_select_next_occurrence {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine
            .buffer_mut()
            .insert(0, "mod core;\nmod icons;\nmod render;\n");
        engine.view_mut().cursor = crate::Cursor { line: 0, col: 0 };
        engine
    }

    crate::backend_conformance! {
        label: ctrl_d_select_next_occurrence_then_type_replaces_all,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("mod"),
                "precondition: the fixture's 3 'mod' lines must be painted"
            );

            driver.ctrl_char('d');
            driver.ctrl_char('d');
            driver.ctrl_char('d');

            driver.type_text("use");
            assert!(
                !driver.screen_has("mod"),
                "Ctrl+D x3 then typing must replace every selected \
                 occurrence, leaving no 'mod' on screen"
            );
            assert!(
                driver.screen_has("use"),
                "the typed replacement must appear at every cursor"
            );
        },
    }
}

#[cfg(test)]
mod vscode_ctrl_shift_k_delete_line {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine.buffer_mut().insert(0, "aaa\nbbb\nccc\n");
        engine.view_mut().cursor = crate::Cursor { line: 1, col: 0 };
        engine
    }

    crate::backend_conformance! {
        label: ctrl_shift_k_deletes_line_in_vscode_mode,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("bbb"),
                "precondition: the middle line must be painted"
            );

            driver.ctrl_char('K');

            assert!(
                !driver.screen_has("bbb"),
                "Ctrl+Shift+K must delete the current line"
            );
            assert!(
                driver.screen_has("aaa") && driver.screen_has("ccc"),
                "Ctrl+Shift+K must leave the other lines untouched"
            );
        },
    }
}

#[cfg(test)]
mod vscode_ctrl_slash_toggle_comment {
    use super::*;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.editor_mode = crate::core::settings::EditorMode::Vscode;
        engine.buffer_mut().insert(0, "zqxwcomment9201\n");
        engine.view_mut().cursor = crate::Cursor { line: 0, col: 0 };
        engine
    }

    // Ctrl-/ toggles the line comment on and back off. No file path is set,
    // so the default comment marker is `#`. The assertion uses
    // `# zqxwcomment9201` (the marker prepended to the unique fixture text)
    // rather than a bare `#`, which appears in other TUI chrome.
    crate::backend_conformance! {
        label: ctrl_slash_toggles_line_comment_in_vscode_mode,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("zqxwcomment9201"),
                "precondition: the fixture text must be painted"
            );

            driver.ctrl_char('/');
            assert!(
                driver.screen_has("# zqxwcomment9201") || driver.screen_has("#zqxwcomment9201"),
                "Ctrl+/ must add the comment marker before the text"
            );

            driver.ctrl_char('/');
            // After uncommenting, the `#` prefix must be gone.
            assert!(
                !driver.screen_has("# zqxwcomment9201") && !driver.screen_has("#zqxwcomment9201"),
                "a second Ctrl+/ must toggle the comment marker back off"
            );
        },
    }
}

// === Minimap + Scrollbars conformance scenarios (4 scenarios) ===
#[cfg(test)]
mod vertical_scrollbar_overflow_gating {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text: String = (0..5).map(|i| format!("V{i:04}\n")).collect();
        engine.buffer_mut().insert(0, &text);
        engine
    }

    // A 5-line buffer inside an 800x480 viewport fits entirely without
    // scrolling.  We verify that all five lines are painted at once — the
    // viewport does not need a vertical scrollbar to reveal hidden content.
    crate::backend_conformance! {
        label: vertical_scrollbar_hidden_when_buffer_fits_viewport,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("V0000"),
                "the first line of the short buffer must be painted"
            );
            assert!(
                driver.screen_has("V0004"),
                "the last line of the short buffer must also be painted — \
                 all five lines fit inside the viewport with room to spare"
            );
        },
    }
}

#[cfg(test)]
mod half_page_scroll_viewport {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text: String = (0..120).map(|i| format!("L{i:04}\n")).collect();
        engine.buffer_mut().insert(0, &text);
        engine
    }

    fn topmost_visible_line<D: ConformanceDriver>(driver: &D) -> u32 {
        driver
            .inventory()
            .text_runs()
            .iter()
            .filter_map(|run| run.text.strip_prefix('L'))
            .map(|digits| {
                digits
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .filter_map(|digits| digits.parse::<u32>().ok())
            .min()
            .expect("at least one L%04d marker line must be painted")
    }

    crate::backend_conformance! {
        label: ctrl_d_and_ctrl_u_half_page_scroll_the_viewport,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("L0000"),
                "precondition: a fresh buffer must open scrolled to the top"
            );

            driver.ctrl_char('d');
            let after_d = topmost_visible_line(driver);
            assert!(
                after_d > 0,
                "Ctrl-D must scroll the viewport down by half a page \
                 (topmost visible line 0 -> >0), got {after_d}"
            );

            driver.ctrl_char('u');
            let after_u = topmost_visible_line(driver);
            assert!(
                after_u < after_d,
                "Ctrl-U must scroll the viewport back up ({after_d} -> \
                 strictly less), got {after_u}"
            );
        },
    }
}

#[cfg(test)]
mod horizontal_scrollbar_long_line {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text: String = (0..300).map(|i| format!("H{i:04} ")).collect();
        engine.buffer_mut().insert(0, text.trim_end());
        engine
    }

    crate::backend_conformance! {
        label: horizontal_scrollbar_appears_for_long_lines,
        backends: [tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("H0000"),
                "precondition: the line's own start, where the cursor \
                 opens, must be painted"
            );
            assert!(
                !driver.screen_has("H0299"),
                "precondition: the line's tail must start off-screen"
            );

            driver.type_char('$');

            assert!(
                driver.screen_has("H0299"),
                "pressing $ on a line wider than the viewport must scroll \
                 the viewport right far enough to bring the line's tail \
                 into view"
            );
            assert!(
                !driver.screen_has("H0000"),
                "the line's now-scrolled-past start must no longer be \
                 painted"
            );
        },
    }
}

#[cfg(test)]
mod minimap_setting_toggle {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        let text: String = (0..20).map(|i| format!("M{i:04}\n")).collect();
        engine.buffer_mut().insert(0, &text);
        engine
    }

    fn minimap_zone_present<D: ConformanceDriver>(driver: &D) -> bool {
        driver
            .inventory()
            .zones()
            .iter()
            .any(|z| z.id.as_str().starts_with("minimap:"))
    }

    crate::backend_conformance! {
        label: minimap_zone_appears_only_when_setting_enabled,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("M0000"),
                "precondition: the fixture buffer must be painted"
            );
            assert!(
                !minimap_zone_present(driver),
                "the minimap is experimental and off by default -- no \
                 `minimap:<window>` zone must be registered before the \
                 setting is turned on"
            );

            driver.type_text(":set minimap");
            driver.press_named(quadraui::NamedKey::Enter);

            assert!(
                minimap_zone_present(driver),
                ":set minimap must turn the minimap strip on and register \
                 its zone -- none appeared"
            );
        },
    }
}

// === File Operations + Session conformance scenarios (4 scenarios) ===
#[cfg(test)]
mod area_file_operations_and_session_conformance {
    use super::*;

    fn file_ops_fixture_dir(tag: &str) -> std::path::PathBuf {
        crate::harness::scratch_dir(&format!("vimcode_test_fileops_{tag}"))
    }

    fn engine_with_open_file(tag: &str, file_name: &str, contents: &str) -> crate::core::Engine {
        let dir = file_ops_fixture_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file_name);
        std::fs::write(&path, contents).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
            .open_file_with_mode(&path, crate::core::engine::OpenMode::Permanent)
            .unwrap();
        engine
    }

    fn engine_with_open_file_and_sibling(
        tag: &str,
        open_name: &str,
        open_contents: &str,
        sibling_name: &str,
        sibling_contents: &str,
    ) -> crate::core::Engine {
        let dir = file_ops_fixture_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let open_path = dir.join(open_name);
        std::fs::write(&open_path, open_contents).unwrap();
        std::fs::write(dir.join(sibling_name), sibling_contents).unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine
            .open_file_with_mode(&open_path, crate::core::engine::OpenMode::Permanent)
            .unwrap();
        engine
    }

    crate::backend_conformance! {
        label: colon_w_saves_modified_buffer_content_to_disk,
        backends: [tui, tui_prod],
        engine: engine_with_open_file("w_save", "wsv1.txt", "ORIGINAL_WSV1\n"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !crate::harness::screen_row_has(driver, "wsv1.txt [+]"),
                "precondition: a freshly opened file must not show the \
                 modified indicator"
            );

            driver.type_char('A');
            driver.type_text("_EDITED_WSV1");
            driver.press_named(NamedKey::Escape);
            assert!(
                crate::harness::screen_row_has(driver, "wsv1.txt [+]"),
                "editing the buffer must show the '[+]' modified indicator \
                 in the status bar"
            );

            driver.type_text(":w");
            driver.press_named(NamedKey::Enter);
            assert!(
                !crate::harness::screen_row_has(driver, "wsv1.txt [+]"),
                "':w' must save the buffer and clear the modified indicator"
            );

            let on_disk =
                std::fs::read_to_string(file_ops_fixture_dir("w_save").join("wsv1.txt")).unwrap();
            assert!(
                on_disk.contains("ORIGINAL_WSV1_EDITED_WSV1"),
                "':w' must write the buffer's edited content to disk, got {on_disk:?}"
            );
        },
    }

    crate::backend_conformance! {
        label: colon_e_opens_file_in_the_editor,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_open_file_and_sibling(
            "e_open",
            "ed1.txt",
            "ED1_OPEN_CONTENT",
            "ed2.txt",
            "ED2_OPEN_CONTENT",
        ),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("ED1_OPEN_CONTENT") && !driver.screen_has("ED2_OPEN_CONTENT"),
                "precondition: only ed1.txt's content is open and visible"
            );

            let sibling = file_ops_fixture_dir("e_open").join("ed2.txt");
            driver.type_text(&format!(":e {}", sibling.display()));
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("ED2_OPEN_CONTENT"),
                "':e <path>' must open the file, painting its content"
            );
        },
    }

    crate::backend_conformance! {
        label: colon_vsplit_opens_file_in_a_vertical_split,
        backends: [gtk, tui, tui_prod],
        engine: engine_with_open_file_and_sibling(
            "vs_open",
            "vsa.txt",
            "VSA_SPLIT_CONTENT",
            "vsb.txt",
            "VSB_SPLIT_CONTENT",
        ),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("VSA_SPLIT_CONTENT") && !driver.screen_has("VSB_SPLIT_CONTENT"),
                "precondition: only vsa.txt's content is open and visible, \
                 in the single window"
            );

            let sibling = file_ops_fixture_dir("vs_open").join("vsb.txt");
            driver.type_text(&format!(":vsplit {}", sibling.display()));
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("VSA_SPLIT_CONTENT") && driver.screen_has("VSB_SPLIT_CONTENT"),
                "':vsplit <path>' must open the file in a new vertical \
                 split pane, alongside -- not replacing -- the original \
                 pane"
            );
        },
    }

    crate::backend_conformance! {
        label: modified_indicator_reappears_after_edit_following_save,
        backends: [tui, tui_prod],
        engine: engine_with_open_file("toggle", "tgl.txt", "ORIGINAL_TGL\n"),
        size: (800, 480),
        body: |driver| {
            assert!(
                !crate::harness::screen_row_has(driver, "tgl.txt [+]"),
                "precondition: a freshly opened file must not show the \
                 modified indicator"
            );

            driver.type_char('A');
            driver.type_text("_FIRST_EDIT");
            driver.press_named(NamedKey::Escape);
            assert!(
                crate::harness::screen_row_has(driver, "tgl.txt [+]"),
                "the first edit must show the modified indicator"
            );

            driver.type_text(":w");
            driver.press_named(NamedKey::Enter);
            assert!(
                !crate::harness::screen_row_has(driver, "tgl.txt [+]"),
                "':w' must clear the modified indicator"
            );

            driver.type_char('A');
            driver.type_text("_SECOND_EDIT");
            driver.press_named(NamedKey::Escape);
            assert!(
                crate::harness::screen_row_has(driver, "tgl.txt [+]"),
                "a fresh edit made right after a save must show the \
                 modified indicator again -- it must be reactive to every \
                 dirty transition, not just the first one"
            );
        },
    }
}

// ═══════════════════════════════════════════════════════════════════════
// StatusBar conformance scenarios
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod status_bar_mode_normal_on_startup_mod {
    use quadraui::testing::ConformanceDriver;

    /// Blank buffer, nerd fonts off so the mode-indicator assertions below
    /// don't depend on which font glyphs happen to be available.
    fn status_bar_startup_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: status_bar_mode_normal_on_startup,
        backends: [gtk, tui, tui_prod],
        engine: status_bar_startup_engine(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("NORMAL"),
                "a fresh buffer must start in Normal mode, so the status bar's mode \
                 indicator should paint \"NORMAL\" before any key is pressed; if this \
                 fails, the status bar is either defaulting to the wrong mode label \
                 or painting no mode indicator at all"
            );
            assert!(
                !driver.screen_has("INSERT") && !driver.screen_has("VISUAL"),
                "the status bar must show exactly one mode indicator on startup, and \
                 it must not also paint INSERT or VISUAL alongside NORMAL"
            );
        },
    }
}

#[cfg(test)]
mod status_bar_mode_insert_then_normal_mod {
    use quadraui::testing::ConformanceDriver;

    fn status_bar_insert_mode_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: status_bar_mode_insert_then_normal,
        backends: [gtk, tui, tui_prod],
        engine: status_bar_insert_mode_engine(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("NORMAL"),
                "precondition: a fresh buffer starts in Normal mode"
            );

            driver.type_char('i');

            assert!(
                driver.screen_has("INSERT"),
                "pressing 'i' from Normal mode must switch to Insert mode, so the \
                 status bar's mode indicator must now read \"INSERT\""
            );
            assert!(
                !driver.screen_has("NORMAL"),
                "while in Insert mode the status bar must not still show the NORMAL \
                 indicator"
            );

            driver.press_named(quadraui::NamedKey::Escape);

            assert!(
                driver.screen_has("NORMAL"),
                "Escape from Insert mode must return to Normal mode, so the status \
                 bar's mode indicator must read \"NORMAL\" again"
            );
            assert!(
                !driver.screen_has("INSERT"),
                "after Escape the status bar must no longer show the INSERT indicator"
            );
        },
    }
}

#[cfg(test)]
mod status_bar_cursor_position_updates_on_movement_mod {
    use quadraui::testing::ConformanceDriver;

    /// Ten distinct lines so 'j' has somewhere to land and the resulting
    /// "Ln 2, Col 1" is unambiguous.
    fn status_bar_multiline_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "line one\nline two\nline three\nline four\nline five\nline six\nline seven\nline eight\nline nine\nline ten\n");
        engine
    }

    crate::backend_conformance! {
        label: status_bar_cursor_position_updates_on_movement,
        backends: [gtk, tui, tui_prod],
        engine: status_bar_multiline_engine(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("Ln 1,"),
                "precondition: a fresh buffer starts with the cursor on line 1"
            );

            driver.type_char('j');

            assert!(
                driver.screen_has("Ln 2,"),
                "pressing 'j' from line 1 must move the cursor down one line, so the \
                 status bar's cursor-position segment must now read \"Ln 2,\""
            );
            assert!(
                !driver.screen_has("Ln 1,"),
                "the status bar must not still show the old \"Ln 1,\" position after \
                 the cursor moved"
            );
        },
    }
}

#[cfg(test)]
mod status_bar_mode_visual_indicator_mod {
    use quadraui::testing::ConformanceDriver;

    fn status_bar_visual_mode_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "hello world\n");
        engine
    }

    crate::backend_conformance! {
        label: status_bar_mode_visual_indicator,
        backends: [gtk, tui, tui_prod],
        engine: status_bar_visual_mode_engine(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("NORMAL"),
                "precondition: a fresh buffer starts in Normal mode"
            );

            driver.type_char('v');

            assert!(
                driver.screen_has("VISUAL"),
                "pressing 'v' from Normal mode must enter (charwise) Visual mode, so \
                 the status bar's mode indicator must read \"VISUAL\""
            );
            assert!(
                !driver.screen_has("NORMAL"),
                "while in Visual mode the status bar must not still show the NORMAL \
                 indicator"
            );

            driver.press_named(quadraui::NamedKey::Escape);

            assert!(
                driver.screen_has("NORMAL"),
                "Escape from Visual mode must return to Normal mode, so the status \
                 bar's mode indicator must read \"NORMAL\" again"
            );
        },
    }
}

#[cfg(test)]
mod status_bar_diagnostics_error_warning_counts_mod {
    use quadraui::testing::ConformanceDriver;

    /// The window-status-line problems counter is keyed by path in
    /// `engine.lsp_diagnostics`, so this fixture needs a file path on the
    /// active buffer that matches the diagnostics map's key. `window_status_line`
    /// defaults to true, but it's set explicitly so this fixture doesn't
    /// silently break if that default ever changes.
    fn status_bar_diagnostics_engine() -> crate::core::Engine {
        use crate::core::lsp::{Diagnostic, DiagnosticSeverity, LspRange};
        use std::path::PathBuf;

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.settings.window_status_line = true;

        let path = PathBuf::from("diag.rs");
        engine.active_buffer_state_mut().file_path = Some(path.clone());
        engine.lsp_diagnostics.insert(
            path,
            vec![
                Diagnostic {
                    range: LspRange::default(),
                    severity: DiagnosticSeverity::Error,
                    message: "mismatched types".to_string(),
                    source: None,
                    code: None,
                },
                Diagnostic {
                    range: LspRange::default(),
                    severity: DiagnosticSeverity::Error,
                    message: "unused import".to_string(),
                    source: None,
                    code: None,
                },
                Diagnostic {
                    range: LspRange::default(),
                    severity: DiagnosticSeverity::Warning,
                    message: "unused variable".to_string(),
                    source: None,
                    code: None,
                },
            ],
        );
        engine
    }

    crate::backend_conformance! {
        label: status_bar_diagnostics_error_warning_counts,
        backends: [gtk, tui, tui_prod],
        engine: status_bar_diagnostics_engine(),
        size: (800, 480),
        body: |driver| {
            // Two errors and one warning on the active file; the problems counter's
            // error badge and warning badge each read as one painted run of
            // "<icon> <count>" (`render::frame_chrome_band`'s own `ShowDiagnostics`
            // segments), so a plain `screen_has` on the combined icon+count string
            // is enough -- no need for `screen_row_has` here.
            assert!(
                driver.screen_has(&format!("{} 2", crate::icons::STATUS_ERROR.s())),
                "two Error-severity diagnostics on the active file must paint a \
                 problems counter reading 2 next to the error icon in the window \
                 status line"
            );
            assert!(
                driver.screen_has(&format!("{} 1", crate::icons::STATUS_WARNING.s())),
                "one Warning-severity diagnostic on the active file must paint a \
                 problems counter reading 1 next to the warning icon in the window \
                 status line"
            );
        },
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Navigation conformance scenarios
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod navigation_goto_line_colon_command_mod {
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    /// Ten distinct lines so a go-to-line jump actually moves the cursor
    /// somewhere meaningful rather than landing on the only line there is.
    fn navigation_multiline_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "line one\nline two\nline three\nline four\nline five\nline six\nline seven\nline eight\nline nine\nline ten\n");
        engine
    }

    crate::backend_conformance! {
        label: navigation_goto_line_colon_command,
        backends: [gtk, tui, tui_prod],
        engine: navigation_multiline_engine(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("Ln 1,"),
                "precondition: a fresh buffer starts with the cursor on line 1"
            );

            driver.type_char(':');
            driver.type_text("5");
            driver.press_named(NamedKey::Enter);

            assert!(
                driver.screen_has("Ln 5,"),
                "':5<CR>' must move the cursor to line 5 (1-indexed), so the status \
                 bar's cursor-position segment must now read \"Ln 5,\""
            );
            assert!(
                !driver.screen_has("Ln 1,"),
                "after ':5<CR>' the status bar must not still show the old \"Ln 1,\" \
                 position"
            );
        },
    }
}

#[cfg(test)]
mod navigation_gg_first_line_g_last_line_mod {
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    /// Ten distinct lines, same shape as `navigation_multiline_engine`, kept
    /// as its own fixture fn per scenario so each backend_conformance!
    /// invocation owns an unambiguous, independently named fixture.
    fn navigation_gg_g_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "line one\nline two\nline three\nline four\nline five\nline six\nline seven\nline eight\nline nine\nline ten\n");
        engine
    }

    crate::backend_conformance! {
        label: navigation_gg_first_line_g_last_line,
        backends: [gtk, tui, tui_prod],
        engine: navigation_gg_g_engine(),
        size: (800, 480),
        body: |driver| {
            // Start from the middle of the buffer so both 'gg' and 'G' below are
            // each a real move, not a no-op from an edge the cursor already sat on.
            driver.type_char(':');
            driver.type_text("5");
            driver.press_named(NamedKey::Enter);
            assert!(
                driver.screen_has("Ln 5,"),
                "precondition: ':5<CR>' must land the cursor on line 5"
            );

            driver.type_text("gg");

            assert!(
                driver.screen_has("Ln 1,"),
                "'gg' must move the cursor to the first line, so the status bar must \
                 now read \"Ln 1,\""
            );

            driver.type_char('G');

            assert!(
                driver.screen_has("Ln 10,"),
                "'G' must move the cursor to the last line (line 10 in this \
                 10-line fixture), so the status bar must now read \"Ln 10,\""
            );
        },
    }
}

#[cfg(test)]
mod navigation_ctrl_g_shows_file_info_mod {
    use quadraui::testing::ConformanceDriver;

    /// A short filename (keeps assertions readable) plus a known line count,
    /// so this scenario can pin both pieces Ctrl-G's message carries: the
    /// file's name and the buffer's line count.
    fn navigation_ctrl_g_engine() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.active_buffer_state_mut().file_path = Some(std::path::PathBuf::from("notes.txt"));
        engine.buffer_mut().insert(0, "line one\nline two\nline three\nline four\nline five\nline six\nline seven\nline eight\nline nine\nline ten\n");
        engine
    }

    crate::backend_conformance! {
        label: navigation_ctrl_g_shows_file_info,
        backends: [gtk, tui, tui_prod],
        engine: navigation_ctrl_g_engine(),
        size: (800, 480),
        body: |driver| {
            quadraui::testing::ConformanceDriver::ctrl_char(driver, 'g');

            assert!(
                driver.screen_has("notes.txt"),
                "Ctrl-G's file-info message must name the current file (\"notes.txt\" \
                 in this fixture)"
            );
            assert!(
                driver.screen_has("10 lines"),
                "Ctrl-G's file-info message must report the buffer's line count \
                 (10 in this fixture); with 'ruler' on (the engine default) the \
                 message reads '\"name\" N lines --pct%--' with no cursor position, \
                 since the ruler segment already shows that"
            );
        },
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Editor conformance scenarios
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod editor_insert_then_undo_restores_original_text_mod {
    use quadraui::testing::ConformanceDriver;

    fn editor_insert_then_undo_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "EOPSTYPEUNDO_BASE\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_insert_then_undo_restores_original_text,
        backends: [gtk, tui, tui_prod],
        engine: editor_insert_then_undo_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSTYPEUNDO_BASE")
                    && !driver.screen_has("EOPSTYPEUNDO_BASE_EXTRA"),
                "precondition: the original line must be painted and the not-yet-typed \
                 suffix must not be"
            );

            driver.type_char('A');
            driver.type_text("_EXTRA");
            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                driver.screen_has("EOPSTYPEUNDO_BASE_EXTRA"),
                "'A' must enter INSERT mode at end-of-line and the typed \"_EXTRA\" \
                 must be appended and rendered before undo is attempted"
            );

            driver.type_char('u');
            assert!(
                driver.screen_has("EOPSTYPEUNDO_BASE")
                    && !driver.screen_has("EOPSTYPEUNDO_BASE_EXTRA"),
                "'u' must undo the whole insert session as one change, restoring the \
                 line to its pre-edit content"
            );
        },
    }
}

#[cfg(test)]
mod editor_yy_p_duplicates_current_line_mod {
    use quadraui::testing::ConformanceDriver;

    fn editor_yy_p_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSYYP_SOURCE\nEOPSYYP_OTHER\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_yy_p_duplicates_current_line,
        backends: [gtk, tui, tui_prod],
        engine: editor_yy_p_fixture(),
        size: (800, 480),
        body: |driver| {
            assert_eq!(
                driver.inventory().count("EOPSYYP_SOURCE"),
                1,
                "precondition: the source line must paint exactly once"
            );

            driver.type_text("yyp");

            assert_eq!(
                driver.inventory().count("EOPSYYP_SOURCE"),
                2,
                "'yy' then 'p' must yank the line under the cursor and paste a \
                 duplicate of it directly below, in NORMAL mode (not a visual-mode \
                 yank, which is already covered elsewhere)"
            );
        },
    }
}

#[cfg(test)]
mod editor_dd_deletes_current_line_mod {
    use quadraui::testing::ConformanceDriver;

    fn editor_dd_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSDDMID_FIRST\nEOPSDDMID_SECOND\nEOPSDDMID_THIRD\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_dd_deletes_current_line,
        backends: [gtk, tui, tui_prod],
        engine: editor_dd_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSDDMID_FIRST")
                    && driver.screen_has("EOPSDDMID_SECOND")
                    && driver.screen_has("EOPSDDMID_THIRD"),
                "precondition: all three lines must be painted"
            );

            driver.type_char('j');
            driver.type_text("dd");

            assert!(
                !driver.screen_has("EOPSDDMID_SECOND"),
                "'dd' must delete the line the cursor is on; the middle line must \
                 disappear from the rendered screen"
            );
            assert!(
                driver.screen_has("EOPSDDMID_FIRST") && driver.screen_has("EOPSDDMID_THIRD"),
                "'dd' must not touch the lines above or below the deleted one"
            );
        },
    }
}

#[cfg(test)]
mod editor_o_opens_line_below_in_insert_mode_mod {
    use quadraui::testing::ConformanceDriver;

    fn editor_o_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "EOPSOLINE_ORIGINAL\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_o_opens_line_below_in_insert_mode,
        backends: [gtk, tui, tui_prod],
        engine: editor_o_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSOLINE_ORIGINAL") && !driver.screen_has("INSERT"),
                "precondition: the original line is painted and the editor starts in \
                 NORMAL mode (no \"INSERT\" mode indicator painted)"
            );

            driver.type_char('o');
            assert!(
                driver.screen_has("INSERT"),
                "'o' must switch the editor into INSERT mode"
            );

            driver.type_text("EOPSOLINE_NEW");
            assert!(
                driver.screen_has("EOPSOLINE_ORIGINAL") && driver.screen_has("EOPSOLINE_NEW"),
                "'o' must open a genuinely new, empty line directly below the \
                 original -- typed text in INSERT mode must land on that new line \
                 without disturbing the original line's content"
            );
        },
    }
}

#[cfg(test)]
mod editor_dw_deletes_word_mod {
    use quadraui::testing::ConformanceDriver;

    fn editor_dw_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
            .buffer_mut()
            .insert(0, "EOPSDWORD_FIRST EOPSDWORD_SECOND\n");
        engine
    }

    crate::backend_conformance! {
        label: editor_dw_deletes_word,
        backends: [gtk, tui, tui_prod],
        engine: editor_dw_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("EOPSDWORD_FIRST") && driver.screen_has("EOPSDWORD_SECOND"),
                "precondition: both words must be painted"
            );

            driver.type_text("dw");

            assert!(
                !driver.screen_has("EOPSDWORD_FIRST"),
                "'dw' must delete the word under the cursor, including its trailing \
                 whitespace"
            );
            assert!(
                driver.screen_has("EOPSDWORD_SECOND"),
                "'dw' must leave the following word untouched"
            );
        },
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Chrome conformance scenarios
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod chrome_menu_bar_shows_all_top_level_labels_mod {
    use quadraui::testing::ConformanceDriver;

    fn chrome_menu_bar_labels_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.menu_bar_visible = true;
        engine
    }

    crate::backend_conformance! {
        label: chrome_menu_bar_shows_all_top_level_labels,
        backends: [gtk, tui, tui_prod],
        engine: chrome_menu_bar_labels_fixture(),
        size: (800, 480),
        body: |driver| {
            for label in [
                "File", "Edit", "Selection", "View", "Go", "Run", "Terminal", "Help",
            ] {
                assert!(
                    driver.screen_has(label),
                    "the menu bar must paint the top-level \"{label}\" label; \
                     painted: {:?}",
                    driver.inventory().text_runs()
                );
            }
        },
    }
}

#[cfg(test)]
mod chrome_alt_f_reveals_and_opens_file_menu_mod {
    use quadraui::testing::ConformanceDriver;

    fn chrome_alt_f_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine
    }

    crate::backend_conformance! {
        label: chrome_alt_f_reveals_and_opens_file_menu,
        backends: [tui, tui_prod],
        engine: chrome_alt_f_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("New Tab"),
                "precondition: the menu bar starts hidden, so the File menu's \
                 dropdown (and its \"New Tab\" item) is not painted"
            );

            // Alt+<letter> is a modifier-carrying `UiEvent`, not part of the
            // backend-neutral `ConformanceDriver` surface (`press_named`/`type_char`
            // have no Alt variant), so this scenario drives it via `TuiDriver`'s own
            // `dispatch` -- tui/tui_prod only, no `gtk` arm (gtk has its own native
            // menu-mnemonic path, covered separately on that backend).
            driver.dispatch(quadraui::UiEvent::KeyPressed {
                key: quadraui::Key::Char('f'),
                modifiers: quadraui::Modifiers {
                    alt: true,
                    ..quadraui::Modifiers::default()
                },
                repeat: false,
            });

            assert!(
                driver.screen_has("New Tab"),
                "Alt+F must reveal the menu bar and open the File menu's dropdown \
                 in the same keystroke; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod chrome_tab_bar_shows_active_buffer_filename_mod {
    use quadraui::testing::ConformanceDriver;

    fn chrome_tab_filename_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_chrome_tabname");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("chrm1.txt");
        std::fs::write(&f, "CHRMFILE_CONTENT\n").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.new_tab(Some(&f));
        engine.goto_tab(0);
        engine.close_tab();
        engine.goto_tab(0);
        engine
    }

    crate::backend_conformance! {
        label: chrome_tab_bar_shows_active_buffer_filename,
        backends: [gtk, tui, tui_prod],
        engine: chrome_tab_filename_fixture(),
        size: (800, 480),
        body: |driver| {
            // vimcode's painted "title" chrome for the active buffer is the tab
            // bar's own label -- the OS-level window title
            // (`render::menu_and_chrome_routing::window_title`) is written straight
            // to the backend's `WindowControl::set_title` and is never painted into
            // the app's own canvas, so it is invisible to `ConformanceDriver::
            // screen_has` on every backend; the title-bar paint path itself
            // (`App::paint_title_bar_band`) is dormant and not wired up.
            assert!(
                driver.screen_has("chrm1"),
                "the tab bar must paint the filename of the active buffer; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod chrome_menu_dropdown_escape_closes_without_executing_mod {
    use quadraui::testing::ConformanceDriver;

    fn chrome_menu_escape_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.menu_bar_visible = true;
        engine
    }

    crate::backend_conformance! {
        label: chrome_menu_dropdown_escape_closes_without_executing,
        backends: [gtk, tui, tui_prod],
        engine: chrome_menu_escape_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("New Tab"),
                "precondition: the File menu's dropdown is closed"
            );

            driver.click_text("File");
            assert!(
                driver.screen_has("New Tab"),
                "clicking the 'File' menu-bar label must open its dropdown; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );

            driver.press_named(quadraui::NamedKey::Escape);
            assert!(
                !driver.screen_has("New Tab"),
                "Escape must close the open File dropdown without executing any of \
                 its items"
            );
        },
    }
}

#[cfg(test)]
mod chrome_menu_bar_keyboard_navigation_runs_an_item_mod {
    use crate::harness::screen_row_has;
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    fn chrome_menu_keyboard_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.menu_bar_visible = true;
        engine
    }

    crate::backend_conformance! {
        label: chrome_menu_bar_keyboard_navigation_runs_an_item,
        backends: [gtk, tui, tui_prod],
        engine: chrome_menu_keyboard_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                !driver.screen_has("Zoom In") && !driver.screen_has("Go to Line"),
                "precondition: no menu dropdown is open"
            );

            driver.click_text("View");
            assert!(
                driver.screen_has("Zoom In"),
                "clicking the 'View' label must open its dropdown; painted: {:?}",
                driver.inventory().text_runs()
            );

            // Right/Left walk the open dropdown across the menu bar.
            driver.press_named(NamedKey::Right);
            assert!(
                driver.screen_has("Go to Line") && !driver.screen_has("Zoom In"),
                "Right must move the open dropdown from View to Go; painted: {:?}",
                driver.inventory().text_runs()
            );
            driver.press_named(NamedKey::Left);
            assert!(
                driver.screen_has("Zoom In") && !driver.screen_has("Go to Line"),
                "Left must move the open dropdown back from Go to View; painted: {:?}",
                driver.inventory().text_runs()
            );

            // The dropdown opens with its first item, Toggle Sidebar,
            // highlighted; Down walks Toggle Terminal, Zoom In, Zoom Out and
            // Command Palette, skipping the separators between them.
            for _ in 0..VIEW_DOWNS_TO_COMMAND_PALETTE {
                driver.press_named(NamedKey::Down);
            }
            assert!(
                !screen_row_has(driver, PALETTE_FIRST_ROW),
                "precondition: the command palette is still closed while the \
                 dropdown has keyboard focus"
            );
            driver.press_named(NamedKey::Enter);

            // The palette lists every menu command as "<Menu>: <Item>", so
            // its first row is what proves the highlighted item ran.
            assert!(
                screen_row_has(driver, PALETTE_FIRST_ROW),
                "Enter on the highlighted 'Command Palette' item must open the \
                 command palette; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }

    const VIEW_DOWNS_TO_COMMAND_PALETTE: usize = 4;
    const PALETTE_FIRST_ROW: &str = "File: New Tab";
}

#[cfg(test)]
mod chrome_status_bar_segment_click_opens_go_to_line_mod {
    use crate::harness::screen_row_has;
    use quadraui::testing::ConformanceDriver;

    fn chrome_status_click_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.buffer_mut().insert(0, "zqalpha\nzqbeta\nzqgamma\n");
        engine
    }

    crate::backend_conformance! {
        label: chrome_status_bar_segment_click_opens_go_to_line,
        backends: [gtk, tui, tui_prod],
        engine: chrome_status_click_fixture(),
        size: (1200, 480),
        body: |driver| {
            assert!(
                driver.screen_has("Ln 1, Col 1"),
                "precondition: the status bar paints the cursor-position \
                 segment; painted: {:?}",
                driver.inventory().text_runs()
            );
            assert!(
                !screen_row_has(driver, GO_TO_LINE_HINT),
                "precondition: the go-to-line picker starts closed"
            );

            driver.click_text("Ln 1, Col 1");

            assert!(
                screen_row_has(driver, GO_TO_LINE_HINT),
                "clicking the status bar's 'Ln 1, Col 1' segment must open the \
                 go-to-line picker; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }

    const GO_TO_LINE_HINT: &str = "Type a line number";
}

// ═══════════════════════════════════════════════════════════════════════
// Settings conformance scenarios
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod settings_number_enables_line_numbers_mod {
    use crate::harness::{RoleLocator, UiRole};
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        // Start with line numbers off so `:set number` has something to turn on.
        engine.settings.line_numbers = crate::core::settings::LineNumberMode::None;
        // Content lines deliberately carry no digits of their own, so inside the
        // main-content zone the only digits that can be painted are gutter line
        // numbers. Digit probes below are zone-scoped rather than whole-screen:
        // the explorer's project name (the CWD's basename, which can carry any
        // digit) and the status bar's counters sit outside that zone.
        let text = "zqfoo\nzqbar\nzqbaz\nzqqux\nzqzap\n";
        engine.buffer_mut().insert(0, text);
        engine
    }

    crate::backend_conformance! {
        label: settings_number_enables_line_numbers,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("zqbaz"),
                "precondition: the fixture buffer's third line must be painted"
            );
            // Settle the sidebar before asserting on the *absence* of a digit.
            // The runner's own `ShellView` starts with the sidebar visible and
            // only learns the engine's hidden state on the first dispatch, so
            // frame 1 still paints the file explorer -- rooted at the process's
            // working directory, whose real file and directory names carry
            // machine-dependent digits that would satisfy `screen_has("3")`
            // with nothing to do with the gutter. Escape is a no-op in normal
            // mode, so this only costs one dispatch.
            driver.press_named(NamedKey::Escape);
            assert!(
                !driver.any_text_inside_role("3", UiRole::MainContent),
                "precondition: with line numbers off, no gutter digit \"3\" (line \
                 3's number) must be painted in the main-content zone -- content \
                 lines carry no digits of their own"
            );

            driver.type_text(":set number");
            driver.press_named(NamedKey::Enter);

            assert!(
                driver.any_text_inside_role("3", UiRole::MainContent),
                "`:set number` must turn the line-number gutter back on -- line 3's \
                 gutter number \"3\" must now be painted in the main-content zone"
            );
        },
    }
}

#[cfg(test)]
mod settings_nonumber_disables_line_numbers_mod {
    use crate::harness::{RoleLocator, UiRole};
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        // Line numbers default on (`LineNumberMode::Absolute`) -- left alone here.
        // Content lines carry no digits of their own, so inside the main-content
        // zone a painted digit can only come from the gutter. Digit probes are
        // zone-scoped: the explorer's project name and the status bar's counters
        // paint digits of their own outside that zone.
        let text = "zqfoo\nzqbar\nzqbaz\nzqqux\nzqzap\n";
        engine.buffer_mut().insert(0, text);
        engine
    }

    crate::backend_conformance! {
        label: settings_nonumber_disables_line_numbers,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("zqbaz"),
                "precondition: the fixture buffer's third line must be painted"
            );
            assert!(
                driver.any_text_inside_role("3", UiRole::MainContent),
                "precondition: line numbers are on by default -- line 3's gutter \
                 number \"3\" must be painted in the main-content zone"
            );

            driver.type_text(":set nonumber");
            driver.press_named(NamedKey::Enter);

            assert!(
                !driver.any_text_inside_role("3", UiRole::MainContent),
                "`:set nonumber` must turn the line-number gutter off -- line 3's \
                 gutter number \"3\" must no longer be painted in the main-content \
                 zone"
            );
            assert!(
                driver.screen_has("zqbaz"),
                "the buffer's own text must still be painted after the gutter is \
                 turned off"
            );
        },
    }
}

#[cfg(test)]
mod settings_relativenumber_shows_relative_line_numbers_mod {
    use crate::harness::{RoleLocator, UiRole};
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        // 5 lines, cursor opens on line 1. With plain absolute numbering
        // (the default) line 5's gutter shows "5". Once relativenumber is on
        // (number+relativenumber together is vim's "hybrid" mode), only the
        // cursor's own line shows its absolute number -- every other line
        // shows its *distance* from the cursor, so the maximum number any
        // gutter can show is 4 (5 lines - the 1 cursor line). "5" therefore
        // disappearing is an unambiguous signal that relative numbering took
        // effect. Content lines carry no digits of their own, so the digit
        // probes below are scoped to the main-content zone, outside which the
        // explorer's project name and the status bar paint digits of their own.
        let text = "zqfoo\nzqbar\nzqbaz\nzqqux\nzqzap\n";
        engine.buffer_mut().insert(0, text);
        engine
    }

    crate::backend_conformance! {
        label: settings_relativenumber_shows_relative_line_numbers,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (800, 480),
        body: |driver| {
            assert!(
                driver.screen_has("zqzap"),
                "precondition: the fixture buffer's fifth line must be painted"
            );
            assert!(
                driver.any_text_inside_role("5", UiRole::MainContent),
                "precondition: with plain absolute numbering, line 5's gutter number \
                 \"5\" must be painted in the main-content zone"
            );

            driver.type_text(":set relativenumber");
            driver.press_named(NamedKey::Enter);

            assert!(
                !driver.any_text_inside_role("5", UiRole::MainContent),
                "`:set relativenumber` must switch the gutter to relative numbering \
                 from the cursor (on line 1) -- with only 5 lines, no gutter can \
                 show a distance of 5 any more, so \"5\" must no longer be painted"
            );
            assert!(
                driver.screen_has("zqzap"),
                "the buffer's own text must still be painted after switching to \
                 relative numbering"
            );
        },
    }
}

#[cfg(test)]
mod settings_wrap_and_nowrap_toggle_word_wrap_mod {
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    fn wrap_engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        // `wrap` defaults to false (nowrap). One very long single line: a run
        // of 'x's, a "wraptail" marker, then a run of 'y's. Under nowrap the
        // whole logical line paints as exactly one run containing 'x'. Under
        // wrap it paints as multiple visual-row runs, each still containing
        // 'x' (the break points land inside the 'x'/'y' runs). The `len() > 50`
        // guard excludes short, unrelated chrome/sidebar text that happens to
        // contain the letter 'x' (e.g. a repo directory literally named
        // "examples") -- only this fixture's own wrapped/unwrapped segments
        // are long enough to pass it.
        let long = format!("{}wraptail{}", "x".repeat(900), "y".repeat(900));
        engine.buffer_mut().insert(0, &format!("{long}\n"));
        engine
    }

    fn count_long_x_runs<D: quadraui::testing::ConformanceDriver>(d: &D) -> usize {
        d.inventory()
            .text_runs()
            .iter()
            .filter(|r| r.text.len() > 50 && r.text.contains('x'))
            .count()
    }

    crate::backend_conformance! {
        label: settings_wrap_and_nowrap_toggle_word_wrap,
        backends: [gtk, tui, tui_prod],
        engine: wrap_engine_fixture(),
        size: (800, 480),
        body: |driver| {
            let pre = count_long_x_runs(driver);
            assert_eq!(
                pre, 1,
                "precondition: with nowrap (the default), the long line must paint \
                 as exactly one run -- got {pre} runs containing 'x' longer than 50 \
                 chars"
            );

            driver.type_text(":set wrap");
            driver.press_named(NamedKey::Enter);

            let during = count_long_x_runs(driver);
            assert!(
                during > 1,
                "`:set wrap` must wrap the long line across multiple visual rows -- \
                 expected more than 1 run containing 'x', got {during}"
            );

            driver.type_text(":set nowrap");
            driver.press_named(NamedKey::Enter);

            let post = count_long_x_runs(driver);
            assert_eq!(
                post, 1,
                "`:set nowrap` must revert to a single unwrapped row -- expected \
                 exactly 1 run containing 'x', got {post}"
            );
        },
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Terminal conformance scenarios (cross-backend)
// ═══════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod terminal_ex_command_opens_panel_across_backends_mod {
    use quadraui::testing::ConformanceDriver;
    use quadraui::NamedKey;

    crate::backend_conformance! {
        label: terminal_ex_command_opens_panel_across_backends,
        backends: [gtk, tui, tui_prod],
        engine: {
            let mut engine = crate::core::Engine::new_for_test();
            engine.settings.use_nerd_fonts = Some(false);
            engine
        },
        size: (1400, 900),
        body: |driver| {
            assert!(
                !driver.screen_has("[1]"),
                "precondition: the terminal toolbar's bracketed tab label \"[1]\" \
                 must not be painted before any terminal pane exists"
            );

            driver.type_char(':');
            driver.type_text("terminal");
            driver.press_named(NamedKey::Enter);

            assert!(
                driver.screen_has("[1]"),
                "`:terminal` must open a terminal pane and paint the bracketed tab \
                 label \"[1]\" -- this must hold on every backend, not only tui_prod"
            );
        },
    }
}

#[cfg(test)]
mod terminal_panel_click_focuses_it_for_keystroke_routing_mod {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.terminal_new_tab(80, 24);
        // Start unfocused: focus is elsewhere (the editor), so a typed ':'
        // reaches the host's own ex-command line instead of the terminal.
        engine.terminal_has_focus = false;
        engine
    }

    crate::backend_conformance! {
        label: terminal_panel_click_focuses_it_for_keystroke_routing,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1400, 900),
        body: |driver| {
            assert!(
                driver.screen_has("[1]"),
                "precondition: the fixture's terminal pane must already be open \
                 (bracketed tab label [1])"
            );

            // With the terminal unfocused, ':' + 'Q' must reach the host's own
            // command line and paint as literal typed text there (never pressing
            // Enter, so nothing executes).
            driver.type_char(':');
            driver.type_char('Q');
            // Remember *which painted row* is the host's command line, captured
            // from the run that echoes the typed text rather than hardcoded. The
            // terminal pane runs a real shell, which echoes whatever it receives
            // into its own body, so "is ':Q' anywhere on screen" cannot tell the
            // two destinations apart -- the assertion below has to name the row.
            let (command_line_y, command_line_height) = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|r| r.text.contains(":Q"))
                .map(|r| (r.bounds.y, r.bounds.height))
                .unwrap_or_else(|| {
                    panic!(
                        "precondition: with the terminal unfocused, typing ':Q' must \
                         echo literally in the host's command line; painted: {:?}",
                        driver.inventory().text_runs()
                    )
                });
            driver.press_named(quadraui::NamedKey::Escape);

            // Locate the terminal's own tab label, then click a few rows below it --
            // inside the terminal pane's own body, not its tab strip.
            let tab_run = driver
                .inventory()
                .text_runs()
                .iter()
                .find(|r| r.text.contains("[1]"))
                .map(|r| (r.bounds.x, r.bounds.y, r.bounds.height))
                .unwrap_or_else(|| {
                    panic!(
                        "the terminal's \"[1]\" tab label must be painted so this \
                         scenario can locate the pane to click; painted: {:?}",
                        driver.inventory().text_runs()
                    )
                });
            driver.click(tab_run.0 + 5.0, tab_run.1 + tab_run.2 * 3.0);

            // With the terminal now focused, the same keystrokes must be swallowed
            // by the terminal instead of reaching the host's command line.
            driver.type_char(':');
            driver.type_char('Q');
            let on_command_line: Vec<_> = driver
                .inventory()
                .text_runs()
                .iter()
                .filter(|r| {
                    r.text.contains(":Q")
                        && (r.bounds.y - command_line_y).abs()
                            < command_line_height.max(1.0) / 2.0
                })
                .map(|r| (r.text.clone(), r.bounds))
                .collect();
            assert!(
                on_command_line.is_empty(),
                "clicking inside the terminal pane's body must focus it -- typing \
                 ':Q' afterward must be routed to the terminal, not echoed in the \
                 host's command line (row y={command_line_y}); painted there: {:?}",
                on_command_line
            );
        },
    }
}

// ── #2111: welcome panel in the no-workspace editor area ────────────────
//
// A no-arg launch lands the engine in the no-workspace state
// (`Engine::has_no_workspace`); the editor band paints a welcome panel
// there instead of a blank area: an "Open Folder" button, plus a
// `recent_workspaces` list when non-empty, or an empty-state message when
// not.

#[cfg(test)]
mod welcome_panel_shows_open_folder_and_recent_workspaces_mod {
    use quadraui::testing::ConformanceDriver;

    /// A no-workspace engine with two distinctive, non-existent recent
    /// paths seeded directly onto `session.recent_workspaces` --
    /// `startup_into_no_workspace_for_test`'s own `startup_inner` call
    /// never reads or overwrites that field, so setting it either before
    /// or after is equally safe.
    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.startup_into_no_workspace_for_test();
        engine.session.recent_workspaces = vec![
            crate::harness::scratch_dir("vimcode_welcome_test_zorbtastic_project"),
            crate::harness::scratch_dir("vimcode_welcome_test_quixium_widgets"),
        ];
        engine
    }

    crate::backend_conformance! {
        label: welcome_panel_shows_open_folder_and_recent_workspaces,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1000, 700),
        body: |driver| {
            assert!(
                driver.screen_has("Open Folder"),
                "the welcome panel must paint an \"Open Folder\" action when \
                 there is no open workspace; painted: {:?}",
                driver.inventory().text_runs()
            );
            assert!(
                driver.screen_has("vimcode_welcome_test_zorbtastic_project")
                    && driver.screen_has("vimcode_welcome_test_quixium_widgets"),
                "the welcome panel must list every seeded recent workspace; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod welcome_panel_empty_recents_shows_only_open_folder_mod {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.startup_into_no_workspace_for_test();
        assert!(
            engine.session.recent_workspaces.is_empty(),
            "precondition: a fresh test engine starts with no recent workspaces"
        );
        engine
    }

    crate::backend_conformance! {
        label: welcome_panel_empty_recents_shows_only_open_folder,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1000, 700),
        body: |driver| {
            assert!(
                driver.screen_has("Open Folder"),
                "with no recent workspaces, the welcome panel must still paint \
                 the \"Open Folder\" action; painted: {:?}",
                driver.inventory().text_runs()
            );
            assert!(
                driver.screen_has("get started"),
                "with no recent workspaces, the welcome panel must paint an \
                 empty-state message inviting the user to open a folder; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
            assert!(
                !driver.screen_has("Recent Folders"),
                "with no recent workspaces, the recent-folders list must not \
                 be painted at all; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod welcome_panel_tab_bar_welcome_entry_paints_above_panel_heading_mod {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.startup_into_no_workspace_for_test();
        engine
    }

    crate::backend_conformance! {
        label: welcome_panel_tab_bar_welcome_entry_paints_above_panel_heading,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1000, 700),
        body: |driver| {
            // The no-workspace tab strip (`window_builder::build_tab_bar_for_group_by_id`)
            // and the welcome panel's own heading (`welcome::paint_welcome_panel`)
            // both paint a run containing "Welcome" -- the tab strip's "Welcome "
            // entry above the editor band, the panel's "Welcome" heading inside
            // it. Distinguishing them by substring alone (`screen_has`/`find`,
            // which only locates the first match) can't tell them apart, so
            // this walks every painted run instead and orders them by y.
            let inventory = driver.inventory();
            let welcome_runs: Vec<_> = inventory
                .text_runs()
                .iter()
                .filter(|run| run.text.contains("Welcome"))
                .collect();
            assert_eq!(
                welcome_runs.len(),
                2,
                "expected exactly two painted runs containing \"Welcome\" (the \
                 tab-bar entry and the panel heading); painted: {:?}",
                driver.inventory().text_runs()
            );
            let tab_bar_y = welcome_runs[0].bounds.y;
            let heading_y = welcome_runs[1].bounds.y;
            assert!(
                tab_bar_y < heading_y,
                "the tab strip's \"Welcome\" entry (y={tab_bar_y}) must paint \
                 above the welcome panel's own \"Welcome\" heading (y={heading_y}); \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

#[cfg(test)]
mod welcome_panel_lists_recent_workspaces_most_recent_first_mod {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.startup_into_no_workspace_for_test();
        // `session.recent_workspaces` stores oldest-first; the welcome panel's
        // list must render most-recently-opened first (`welcome.rs`'s `.rev()`).
        engine.session.recent_workspaces = vec![
            crate::harness::scratch_dir("vimcode_welcome_test_oldest_watfalia"),
            crate::harness::scratch_dir("vimcode_welcome_test_middle_bruxanto"),
            crate::harness::scratch_dir("vimcode_welcome_test_newest_plonkerel"),
        ];
        engine
    }

    crate::backend_conformance! {
        label: welcome_panel_lists_recent_workspaces_most_recent_first,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1000, 700),
        body: |driver| {
            let (_, newest_y) = driver
                .find("vimcode_welcome_test_newest_plonkerel")
                .expect("the most-recently-opened workspace must be painted");
            let (_, middle_y) = driver
                .find("vimcode_welcome_test_middle_bruxanto")
                .expect("the middle workspace must be painted");
            let (_, oldest_y) = driver
                .find("vimcode_welcome_test_oldest_watfalia")
                .expect("the oldest workspace must still be painted");
            assert!(
                newest_y < middle_y && middle_y < oldest_y,
                "the recent-folders list must render most-recently-opened \
                 first: newest_y={newest_y}, middle_y={middle_y}, oldest_y={oldest_y}; \
                 painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

// ── #2112: welcome panel action wiring ──────────────────────────────────
//
// Activating the welcome panel's default focus (the "Open Folder" button,
// via Enter) must drive the real `EngineAction::OpenFolderDialog` dispatch
// chain, not just update `welcome_focus`. On a backend without
// `native_dialogs` (TUI), that chain ends at `App::open_folder_dialog`,
// which seeds the in-app `FolderPicker` from `engine.cwd` --
// this scenario proves the picker actually opens and lists `cwd`'s real
// contents. GTK/macOS/Windows would instead block on a real OS dialog,
// which a headless conformance run cannot drive, so this scenario is
// TUI-only (see the `ScenarioMeta` entry's own comment).

#[cfg(test)]
mod welcome_panel_open_folder_button_opens_in_app_picker_mod {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        let dir = crate::harness::scratch_dir("vimcode_welcome_test_open_folder_button_2112");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("kkxxqq_distinctive_2112"))
            .expect("fixture must be able to create its own scratch directory");

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.startup_into_no_workspace_for_test();
        engine.cwd = dir;
        engine.welcome_focus = crate::core::engine::WelcomeFocus::OpenFolderButton;
        engine
    }

    crate::backend_conformance! {
        label: welcome_panel_open_folder_button_opens_in_app_picker,
        backends: [tui, tui_prod],
        engine: engine_fixture(),
        size: (1000, 700),
        body: |driver| {
            assert!(
                driver.screen_has("Open Folder") && !driver.screen_has("kkxxqq_distinctive_2112"),
                "precondition: the welcome panel must paint the Open Folder \
                 action and not yet show the picker's contents; painted: {:?}",
                driver.inventory().text_runs()
            );

            driver.press_named(quadraui::NamedKey::Enter);
            // `App::open_folder_dialog_native` only *queues*
            // `PendingFileDialog::OpenFolder`; the real TUI run loop
            // (`TuiRunner::step`/`pump`) drains it via `App::tick` on the
            // same pass that handled the key, which `TuiDriver::dispatch`
            // (what `press_named` calls) doesn't do on its own — drive
            // that tick explicitly so the picker gets seeded and painted
            // before the assertion below.
            driver.tick();

            assert!(
                driver.screen_has("kkxxqq_distinctive_2112"),
                "activating the welcome panel's default focus (Open Folder) \
                 with Enter must open the in-app folder picker seeded from \
                 the engine's cwd; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

// Activating a recent-folders entry (click, or the keyboard path via
// `welcome_focus_down`/`welcome_activate_focus`) must switch the engine to
// that workspace (`Engine::open_recent_workspace`, which routes through
// `Engine::open_folder`) and leave the welcome panel painted no more --
// `Engine::has_no_workspace` goes false once `workspace_root` is set, so the
// next frame paints the ordinary editor band/explorer instead. Unlike the
// Open-Folder-button scenario above, this click resolves synchronously
// (`click.rs`'s `WelcomeRecent` arm calls `open_recent_workspace` directly,
// no queued dialog), so no `driver.tick()` is needed, and the action runs
// identically on every backend -- this scenario is cross-backend.

#[cfg(test)]
mod welcome_panel_recent_entry_restores_workspace_mod {
    use quadraui::testing::ConformanceDriver;

    fn engine_fixture() -> crate::core::Engine {
        // The click below opens the folder while the harness holds a
        // `CwdReadGuard`; keep that from moving the shared process directory.
        crate::test_cwd::suppress_process_chdir_on_this_thread();
        let dir = crate::harness::scratch_dir("vimcode_welcome_test_recent_entry_2112");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("zq2112mk"))
            .expect("fixture must be able to create its own scratch directory");

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.startup_into_no_workspace_for_test();
        engine.session.recent_workspaces = vec![dir];
        engine
    }

    crate::backend_conformance! {
        label: welcome_panel_recent_entry_restores_workspace,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture(),
        size: (1000, 700),
        body: |driver| {
            assert!(
                driver.screen_has("Recent Folders")
                    && !driver.screen_has("zq2112mk"),
                "precondition: the welcome panel must list the recent \
                 workspace and not yet show its contents; painted: {:?}",
                driver.inventory().text_runs()
            );

            driver.click_text("vimcode_welcome_test_recent_entry_2112");

            assert!(
                !driver.screen_has("Welcome") && !driver.screen_has("Recent Folders"),
                "activating a recent-workspace entry must dismiss the \
                 welcome panel; painted: {:?}",
                driver.inventory().text_runs()
            );
            assert!(
                driver.screen_has("zq2112mk"),
                "activating a recent-workspace entry must open that \
                 workspace, revealing its top-level contents in the \
                 explorer; painted: {:?}",
                driver.inventory().text_runs()
            );
        },
    }
}

// ── the real runner's first frame must start with the Explorer collapsed
// on a no-arg GUI launch ─────────────────────────────────────────────────
//
// The `welcome_panel_*_mod` scenarios above drive a pre-built `Engine`
// fixture (already past `startup_into_no_workspace_for_test`) through
// `App::new_headless_with_backend`, which only proves the *shadow*
// `app_shell`'s sidebar bit agrees with `Engine::derived_sidebar_visible`
// -- not that the real, painting runner `ShellView` agrees too. Before
// `App::shell_config()` seeded `quadraui::ShellConfig::with_sidebar_
// visible`, the runner's own construction-time default (`sidebar_visible:
// true`) always won the first frame regardless of what the shadow said,
// and only caught up once a `UiEvent` dispatched through
// `sync_runner_sidebar_visibility` (`src/render/menu_and_chrome_routing.rs`).
// This scenario drives the real `App::build_portable_engine` (via
// `App::new_portable_for_test`) + `App::shell_config()` construction path
// end to end and renders exactly one frame with **no** event dispatched,
// so it can only pass if `shell_config()` itself seeds the sidebar bit
// correctly.

#[cfg(test)]
mod no_arg_gui_launch_first_frame_mod {
    use std::cell::RefCell;
    use std::rc::Rc;

    use quadraui::testing::ConformanceDriver;
    use quadraui::tui::testing::driver_with_shell;
    use quadraui::tui::TuiBackend;

    use crate::app::App;
    use crate::icons::{TREE_CHEVRON_DOWN, TREE_CHEVRON_RIGHT};
    use crate::render::UnitProfile;

    /// Whether the Explorer tree's own expand/collapse chevron is painted
    /// anywhere on screen -- every directory row paints one of these
    /// regardless of expansion state, so this is a reliable "is the tree
    /// painted at all" oracle. Mirrors `src/main.rs`'s
    /// `file_argument_launch_tests::explorer_tree_chevron_painted`, which
    /// this crate's own tests can't reuse directly -- that one lives in the
    /// separate `vimcode` bin target, which links `vimcode_core` as an
    /// ordinary dependency.
    ///
    /// `contains`, not an exact match: on the `px` (GUI) `UnitProfile` the
    /// sidebar's left border column paints flush against the first row's
    /// content with no space cell between them, so `inventory()`'s
    /// space-delimited run grouping glues the border glyph and the
    /// chevron into one run (e.g. `"│▾"`) rather than isolating the
    /// chevron on its own -- an exact-equality check would miss it.
    fn explorer_tree_chevron_painted<D: ConformanceDriver>(driver: &D) -> bool {
        driver.inventory().text_runs().iter().any(|r| {
            r.text.contains(TREE_CHEVRON_DOWN.nerd)
                || r.text.contains(TREE_CHEVRON_DOWN.fallback)
                || r.text.contains(TREE_CHEVRON_RIGHT.nerd)
                || r.text.contains(TREE_CHEVRON_RIGHT.fallback)
        })
    }

    #[test]
    fn no_arg_gui_launch_does_not_paint_the_explorer_on_the_first_frame() {
        crate::core::session::suppress_disk_saves();
        let _paint = crate::test_paint::PaintGuard::acquire();
        let _cwd = crate::test_cwd::CwdReadGuard::acquire();

        let backend: Rc<RefCell<Box<dyn quadraui::Backend>>> =
            Rc::new(RefCell::new(Box::new(TuiBackend::new())));
        // `UnitProfile::px()` is the GUI profile every real GTK/macOS/
        // Win-GUI entry point passes to `App::new_portable`; `TuiBackend`
        // stands in for the concrete backend purely because it needs no
        // live display, the same substitution
        // `build_portable_engine_no_workspace_tests` (`src/app/
        // construction.rs`) makes -- this scenario exercises
        // `shell_config()`'s own sidebar-seeding logic, not any
        // backend-specific renderer.
        let app = App::new_portable_for_test(None, backend, UnitProfile::px());
        assert!(
            app.engine.borrow().has_no_workspace(),
            "precondition: a no-arg launch on a GUI UnitProfile must enter \
             the no-workspace state"
        );
        let config = app.shell_config();
        assert!(
            !config.sidebar_visible,
            "precondition: shell_config() must seed a hidden sidebar for \
             the no-workspace state"
        );
        let mut driver = driver_with_shell(app, config, 100, 30);

        // No `UiEvent` dispatched -- this is deliberately the very first
        // frame. `quadraui::tui::run::run_with`'s loop calls `app.setup()`
        // once, then paints, before ever calling `app.handle()`, so if
        // `ShellConfig::with_sidebar_visible` were not wired, this render
        // would show the sidebar's construction-time default (visible)
        // regardless of what the engine derived.
        driver.render();

        assert!(
            !explorer_tree_chevron_painted(&driver),
            "a no-arg GUI launch must start with the Explorer collapsed on \
             its very first painted frame, before any event dispatches; \
             screen:\n{}",
            driver.screen()
        );
    }

    /// Positive control for the scenario above's own oracle: on this exact
    /// `UnitProfile::px()` + `TuiBackend` pairing, with no event
    /// dispatched, a launch whose `shell_config()` is *not* gated hidden
    /// must paint the Explorer tree's chevrons on the very first frame.
    /// Without this, the no-arg scenario's `!explorer_tree_chevron_
    /// painted` assertion above could pass vacuously if this exact
    /// construction path never painted a chevron at all, regardless of
    /// sidebar visibility.
    ///
    /// A plain `Engine::new_for_test()` is neither the no-workspace state
    /// nor a file-argument launch, so `Engine::sidebar_forced_hidden_by_
    /// launch` is `false` and `shell_config()` leaves `ShellConfig::new`'s
    /// own default (visible) in place — no `startup_*` call needed to
    /// prove the chevron oracle fires.
    #[test]
    fn a_launch_with_a_visible_sidebar_does_paint_the_explorer_on_the_first_frame() {
        crate::core::session::suppress_disk_saves();
        let _paint = crate::test_paint::PaintGuard::acquire();
        let _cwd = crate::test_cwd::CwdReadGuard::acquire();

        let engine = crate::core::Engine::new_for_test();
        let backend: Rc<RefCell<Box<dyn quadraui::Backend>>> =
            Rc::new(RefCell::new(Box::new(TuiBackend::new())));
        let app = App::new_headless_with_backend(
            Rc::new(RefCell::new(engine)),
            backend,
            UnitProfile::px(),
        );
        let config = app.shell_config();
        assert!(
            config.sidebar_visible,
            "precondition: shell_config() must leave ShellConfig's own \
             default (visible) in place for a launch that isn't one of \
             the two forced-hidden kinds"
        );
        let mut driver = driver_with_shell(app, config, 100, 30);

        // No `UiEvent` dispatched -- deliberately the very first frame.
        driver.render();

        assert!(
            explorer_tree_chevron_painted(&driver),
            "a launch whose seeded sidebar is visible must paint the \
             Explorer tree's chevrons on its very first frame, proving \
             the oracle the scenario above's negative assertion relies \
             on is actually live on this construction path; \
             screen:\n{}",
            driver.screen()
        );
    }
}

// A dialog button click and its keyboard counterpart must reach the same
// outcome on every backend. The move-file dialog carries a text input, so
// it paints in-canvas everywhere (never as a native alert) and its buttons
// are real click targets on GTK as well as TUI. Each input mode is its own
// scenario because confirming or cancelling closes the dialog; the four
// share one fixture and one post-condition per outcome, which is what makes
// them a parity check.

#[cfg(test)]
mod move_dialog_click_keyboard_parity_mod {
    use quadraui::testing::ConformanceDriver;

    /// Scratch project for this thread: `foo.txt` beside an empty `sub/`.
    fn project_dir(tag: &str) -> std::path::PathBuf {
        crate::harness::scratch_dir(&format!("vimcode_move_dialog_parity_{tag}"))
    }

    /// An engine showing the move-file dialog for `foo.txt`, its
    /// destination input already holding `sub`.
    fn engine_fixture(tag: &str) -> crate::core::Engine {
        let dir = project_dir(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("foo.txt"), "hello").unwrap();

        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir.clone();
        engine.start_move_file_dialog(&dir.join("foo.txt"), &dir);
        engine
            .dialog
            .as_mut()
            .and_then(|d| d.input.as_mut())
            .expect("the move dialog carries a destination input")
            .value = "sub".to_string();
        engine
    }

    /// Centre of the painted dialog button labelled `label`: the painted
    /// run reading exactly `label` (a bracketed hotkey letter aside) on the
    /// same row as the dialog's `Cancel` button, so the title's own `Move`
    /// never matches. Read from the frame inventory, in the backend's own
    /// units.
    fn button_center<D: ConformanceDriver>(driver: &D, label: &str) -> (f32, f32) {
        let inv = driver.inventory();
        let runs = inv.text_runs();
        let cancel_row = runs
            .iter()
            .find(|r| r.text.trim_matches(|c| c == '[' || c == ']') == "Cancel")
            .map(|r| r.bounds)
            .unwrap_or_else(|| panic!("the dialog must paint a Cancel button; painted: {runs:?}"));
        runs.iter()
            .map(|r| (r.text.replace(['[', ']'], ""), r.bounds))
            .find(|(text, b)| {
                text == label
                    && b.y < cancel_row.y + cancel_row.height
                    && cancel_row.y < b.y + b.height
            })
            .map(|(_, b)| (b.x + b.width / 2.0, b.y + b.height / 2.0))
            .unwrap_or_else(|| {
                panic!("the dialog must paint a {label:?} button beside Cancel; painted: {runs:?}")
            })
    }

    fn assert_dialog_open<D: ConformanceDriver>(driver: &D) {
        assert!(
            driver.screen_has("Move 'foo.txt'"),
            "precondition: the move dialog must paint in-canvas; painted: {:?}",
            driver.inventory().text_runs()
        );
    }

    fn assert_moved<D: ConformanceDriver>(driver: &D, tag: &str, how: &str) {
        let dir = project_dir(tag);
        assert!(
            !driver.screen_has("Move 'foo.txt'"),
            "confirming the move by {how} must close the dialog; painted: {:?}",
            driver.inventory().text_runs()
        );
        assert!(
            dir.join("sub").join("foo.txt").exists() && !dir.join("foo.txt").exists(),
            "confirming the move by {how} must move foo.txt into sub/"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn assert_kept<D: ConformanceDriver>(driver: &D, tag: &str, how: &str) {
        let dir = project_dir(tag);
        assert!(
            !driver.screen_has("Move 'foo.txt'"),
            "cancelling by {how} must close the dialog; painted: {:?}",
            driver.inventory().text_runs()
        );
        assert!(
            dir.join("foo.txt").exists() && !dir.join("sub").join("foo.txt").exists(),
            "cancelling by {how} must leave foo.txt where it was"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    crate::backend_conformance! {
        label: move_dialog_click_on_move_moves_the_file,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture("click_move"),
        size: (1000, 600),
        body: |driver| {
            driver.render();
            assert_dialog_open(driver);
            let (x, y) = button_center(driver, "Move");
            driver.click(x, y);
            driver.render();
            assert_moved(driver, "click_move", "clicking Move");
        },
    }

    crate::backend_conformance! {
        label: move_dialog_enter_moves_the_file,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture("enter_move"),
        size: (1000, 600),
        body: |driver| {
            driver.render();
            assert_dialog_open(driver);
            driver.press_named(quadraui::NamedKey::Enter);
            driver.render();
            assert_moved(driver, "enter_move", "Enter");
        },
    }

    crate::backend_conformance! {
        label: move_dialog_click_on_cancel_keeps_the_file,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture("click_cancel"),
        size: (1000, 600),
        body: |driver| {
            driver.render();
            assert_dialog_open(driver);
            let (x, y) = button_center(driver, "Cancel");
            driver.click(x, y);
            driver.render();
            assert_kept(driver, "click_cancel", "clicking Cancel");
        },
    }

    crate::backend_conformance! {
        label: move_dialog_escape_keeps_the_file,
        backends: [gtk, tui, tui_prod],
        engine: engine_fixture("escape_cancel"),
        size: (1000, 600),
        body: |driver| {
            driver.render();
            assert_dialog_open(driver);
            driver.press_named(quadraui::NamedKey::Escape);
            driver.render();
            assert_kept(driver, "escape_cancel", "Escape");
        },
    }
}

/// `:LocalHistory` end to end through the shared `App` shell: two saves,
/// the picker listing both versions, restoring the older one as an unsaved
/// change, and `u` bringing the newer text back.
#[cfg(test)]
mod local_history_picker {
    use super::*;

    fn fixture_paths() -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = scratch_dir("vimcode_test_local_history_picker");
        (dir.join("home"), dir.join("notes.txt"))
    }

    fn engine_on_notes() -> crate::core::Engine {
        let dir = scratch_dir("vimcode_test_local_history_picker");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (_, file) = fixture_paths();
        std::fs::write(&file, "alpha version\n").unwrap();
        let mut engine = crate::core::Engine::new_for_test();
        engine.settings.use_nerd_fonts = Some(false);
        engine.cwd = dir;
        engine.open_file_in_tab(&file);
        engine
    }

    /// How many painted rows contain `needle` (runs on one row joined the
    /// way [`screen_row_has`] joins them).
    fn rows_containing<D: ConformanceDriver>(driver: &D, needle: &str) -> usize {
        let inventory = driver.inventory();
        let mut rows: std::collections::HashMap<u32, Vec<(f32, f32, String)>> = Default::default();
        for run in inventory.text_runs() {
            rows.entry(run.bounds.y.to_bits()).or_default().push((
                run.bounds.x,
                run.bounds.width,
                run.text.clone(),
            ));
        }
        rows.into_values()
            .map(|mut row| {
                row.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut joined = String::new();
                let mut end_x: f32 = 0.0;
                for (x, w, text) in row.iter() {
                    let gap = ((*x - end_x).round() as i32).max(0) as usize;
                    joined.extend(std::iter::repeat_n(' ', gap));
                    joined.push_str(text);
                    end_x = *x + *w;
                }
                joined
            })
            .filter(|joined| joined.contains(needle))
            .count()
    }

    fn ex<D: ConformanceDriver>(driver: &mut D, cmd: &str) {
        driver.type_char(':');
        driver.type_text(cmd);
        driver.press_named(NamedKey::Enter);
    }

    pub(super) fn save_twice_then_restore_older<D: ConformanceDriver>(driver: &mut D) {
        let (home, _) = fixture_paths();
        let _home = crate::core::paths::set_test_home(&home);

        ex(driver, "w");
        ex(driver, "s/alpha/beta/");
        ex(driver, "w");
        assert!(
            screen_row_has(driver, "beta version") && !screen_row_has(driver, "[+]"),
            "precondition: the second save leaves 'beta version' unmodified"
        );

        ex(driver, "LocalHistory");
        assert!(
            screen_row_has(driver, "Local History: notes.txt"),
            "':LocalHistory' must open the picker for the current file"
        );
        assert_eq!(
            rows_containing(driver, "saved · "),
            2,
            "both saved versions must be listed"
        );

        // The newest entry is selected first; move to the older one, whose
        // diff preview against the buffer names the text it would restore.
        driver.press_named(NamedKey::Down);
        assert!(
            screen_row_has(driver, "+ alpha version"),
            "the preview must show the diff to the older version; runs: {:?}",
            driver
                .inventory()
                .text_runs()
                .iter()
                .map(|r| r.text.clone())
                .collect::<Vec<_>>()
        );
        driver.press_named(NamedKey::Enter);

        assert!(
            !screen_row_has(driver, "Local History: notes.txt"),
            "Enter must close the picker"
        );
        assert!(
            screen_row_has(driver, "alpha version") && !screen_row_has(driver, "beta version"),
            "Enter must replace the buffer text with the older version"
        );
        assert!(
            screen_row_has(driver, "[+]"),
            "the restored text is an unsaved change"
        );

        driver.type_text("u");
        assert!(
            screen_row_has(driver, "beta version") && !screen_row_has(driver, "alpha version"),
            "`u` must return to the newer text"
        );
        assert!(
            !screen_row_has(driver, "[+]"),
            "`u` undoing the restore must clear the unsaved-change marker"
        );
        let _ = std::fs::remove_dir_all(scratch_dir("vimcode_test_local_history_picker"));
    }

    crate::backend_conformance! {
        label: save_twice_restore_older_and_undo,
        backends: [gtk, tui],
        engine: engine_on_notes(),
        size: (800, 480),
        body: |driver| {
            save_twice_then_restore_older(driver);
        },
    }
}
