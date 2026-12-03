//! Plugin-placed UI views — `vimcode.ui.open`'s widget-tree placement API.
//!
//! A Lua plugin builds a retained `quadraui` widget descriptor with
//! `vimcode.ui.widget`/`vimcode.ui.tree` (held in the plugin manager's own
//! `quadraui_lua` store) and places it with `vimcode.ui.open(tree, {placement
//! = "tab" | "split" | "panel" | "float"})`. [`PluginView`] is the engine-side
//! record of one such placement: a plugin-chosen id plus a [`ViewBody::
//! Widget`] naming the placed descriptor. There is no translation step here
//! — the descriptor is decoded fresh out of `PluginManager::ui_widget(id)` on
//! every paint (`crate::render::plugin_view_body::paint_plugin_view_widget`)
//! via `quadraui::decode_widget`/`DrawsPrimitives::draw_dyn` directly, so a
//! `handle:set(...)` mutation in Lua is visible the very next frame with no
//! round trip through this module at all.
//!
//! [`PluginViewFloatAnchor`]/[`PluginViewFloatEdge`]/[`PluginViewFloatSpec`]
//! are the one piece of real vocabulary left: a `{placement = "float"}`
//! call's anchor/focusable/border/bg declaration, parsed from the Lua `opts`
//! table by `core::plugin`'s `lua_float_anchor`/`lua_float_spec` and resolved
//! against live engine state every frame by `render::plugin_view_body`'s
//! floating-views section.

use serde::{Deserialize, Serialize};

/// One `vimcode.ui.open` view: a plugin-chosen id plus its single
/// [`ViewBody`] widget.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginView {
    /// Plugin-chosen id for the view as a whole.
    #[serde(default)]
    pub id: String,
    /// The widget this view currently places. `None` only until the first
    /// paint after `Engine::open_plugin_ui_*` inserts the entry.
    #[serde(default)]
    pub body: Option<ViewBody>,
}

// ─── Body ────────────────────────────────────────────────────────────────

/// A plugin view's single-widget body.
///
/// The serde tag is the Lua-facing `kind = "..."` key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViewBody {
    /// One quadraui widget placed by `vimcode.ui.open(tree, {placement =
    /// ...})` (the `ui.widget`/`ui.tree` API,
    /// `crate::core::plugin::setup_vimcode_api`'s `ui.open` closure). Carries
    /// no content of its own, only `id`: the current retained descriptor is
    /// decoded fresh out of `PluginManager::ui_widget(id)` on every paint
    /// (`crate::render::plugin_view_body::paint_plugin_view_widget`) via
    /// `quadraui::decode_widget`/`DrawsPrimitives::draw_dyn` directly,
    /// rather than through any translation this module owns — a `handle:
    /// set(...)` mutation in Lua is visible the very next frame with no
    /// round trip through here at all.
    Widget {
        /// The `quadraui::WidgetId` string a `ui.widget(kind, {id = ...,
        /// ...})` call gave this widget.
        id: String,
    },
}

impl ViewBody {
    /// The `kind = "..."` string this variant is authored as.
    pub fn kind_name(&self) -> &'static str {
        match self {
            ViewBody::Widget { .. } => "widget",
        }
    }
}

// ─── Floating views (`placement = "float"`) ─────────────────────────────────
//
// A float is not a window, tab, split or dock slot — it has no
// `BufferId`/`WindowId` of its own (unlike tab/split) and is not a single
// reusable slot (unlike dock): any number may be open at once, each keyed by
// its own view name, the way `Engine::plugin_views_float` stores them.
// `PluginViewFloatSpec` is the whole declaration a `vimcode.ui.open(tree,
// {placement = "float", ...})` call builds from its `opts` table and hands to
// `Engine::open_plugin_ui_float` — resolving it into an actual on-screen
// rect, and painting/routing keys into it, is later wiring this module does
// not do.

/// Where a `placement = "float"` view's top-left corner is pinned.
/// Re-resolved against live engine state every frame (the cursor's current
/// position, the active window's current bounds) rather than captured once
/// at open time, so e.g. a cursor-anchored float tracks the cursor as it
/// moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum PluginViewFloatAnchor {
    /// Anchored to the primary cursor's current screen cell in the active
    /// window, offset by `dx` columns / `dy` rows. `{dx = 0, dy = 1}` is the
    /// natural position for a completion-style popup: directly below the
    /// cursor's own cell.
    Cursor { dx: i32, dy: i32 },
    /// Anchored to a fixed screen cell, 0-based from the whole window's own
    /// top-left corner — for a plugin that already knows exactly where it
    /// wants the float (e.g. beside a gutter icon it just painted) rather
    /// than relative to any live cursor/window state.
    Cell { row: u32, col: u32 },
    /// Anchored to one edge of the active window's own content rect.
    WindowEdge { edge: PluginViewFloatEdge },
}

/// Which edge of the active window [`PluginViewFloatAnchor::WindowEdge`]
/// pins a float to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginViewFloatEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// The full declaration of one `placement = "float"` view, built by
/// `core::plugin`'s `vimcode.ui.open` binding from its Lua `opts` table and
/// stored verbatim (keyed by view name) in `Engine::plugin_views_float` by
/// `Engine::open_plugin_ui_float`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginViewFloatSpec {
    pub anchor: PluginViewFloatAnchor,
    /// Whether the float may take keyboard focus. `false` (the default)
    /// keeps it a purely informational overlay — a hover tooltip, say —
    /// that can never steal the keyboard from whatever already holds it.
    #[serde(default)]
    pub focusable: bool,
    /// Whether to paint a border/frame around the float. Defaults to `true`.
    #[serde(default = "default_float_border")]
    pub border: bool,
    /// Whether to paint an opaque background fill behind the float's
    /// content, occluding whatever is underneath, instead of a transparent
    /// overlay that lets it show through. Defaults to `true`.
    #[serde(default = "default_float_bg")]
    pub bg: bool,
}

fn default_float_border() -> bool {
    true
}

fn default_float_bg() -> bool {
    true
}

impl PluginViewFloatSpec {
    /// Build a spec from just its (mandatory) anchor, with every other
    /// field at its documented default — the shape a plugin gets from
    /// `vimcode.ui.open(tree, {placement = "float", anchor = {...}})` when
    /// it declares no `focusable`/`border`/`bg` override.
    pub fn new(anchor: PluginViewFloatAnchor) -> Self {
        Self {
            anchor,
            focusable: false,
            border: true,
            bg: true,
        }
    }
}

#[cfg(test)]
mod plugin_view_float_tests {
    use super::*;

    #[test]
    fn new_applies_documented_defaults() {
        let spec = PluginViewFloatSpec::new(PluginViewFloatAnchor::Cursor { dx: 0, dy: 1 });
        assert!(!spec.focusable);
        assert!(spec.border);
        assert!(spec.bg);
    }
}
