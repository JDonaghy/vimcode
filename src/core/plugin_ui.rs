//! Plugin-declared UI views — the `vimcode.ui.*` widget vocabulary.
//!
//! A Lua plugin registers a *view* (`vimcode.ui.register_view`) whose `render`
//! callback returns a declarative widget tree. Vimcode converts that tree into
//! a `quadraui` primitive (`render::plugin_view_to_form`), paints it through the
//! shared `quadraui::ScrolledForm` both backends already use for the Settings
//! panel, and routes the resulting widget events back to the plugin's
//! `on_event` callback.
//!
//! # ABI design: a curated subset-profile of quadraui's descriptor JSON
//!
//! This module defines **a small, documented vocabulary**, versioned by
//! [`VIEW_SCHEMA_VERSION`], that is a curated allow-list of
//! `quadraui::FieldKind`/`FormEvent` variants rather than an independent
//! representation: every [`ViewFieldKind`] variant's doc comment names the
//! `quadraui::FieldKind` it is translated to (and back), and the translation
//! itself lives in exactly one place, [`crate::render::plugin_view_to_form`].
//! Exposing a new primitive that has a direct one-field-to-one-field quadraui
//! counterpart is usually just an allow-list entry here plus a matching arm
//! in that one translation function — never a hand-invented representation
//! — but is not guaranteed to be *only* that: a primitive quadraui's own
//! `ScrolledForm` has no native interaction path for (as `Slider` turned
//! out to be, see its doc below) also needs vimcode's own keyboard-handling
//! arm in `core::engine::plugins`, plus the matching Lua parse/encode arms in
//! `plugin.rs`. The ceiling is still small and enumerable, not open-ended.
//!
//! Feeding quadraui's own `Serialize`/`Deserialize` impls straight from Lua
//! is avoided for three concrete reasons, all visible in `quadraui::Form`:
//!
//! 1. **quadraui primitives carry app-owned *interaction* state, not just a
//!    declaration.** `FieldKind::TextInput` has `cursor: Option<usize>` and
//!    `selection_anchor: Option<usize>` as *byte offsets*, and `Form` has
//!    `focused_field` / `scroll_offset` / `has_focus`. Those belong to vimcode
//!    (they must survive a re-render, and a plugin must not be able to park the
//!    cursor mid-codepoint). A verbatim ABI would make every plugin author
//!    hand-maintain them.
//! 2. **Text is `StyledText` (a span list), not `String`.** Verbatim serde
//!    would force `label = { spans = { { text = "URL", style = ... } } }` on
//!    every row of hand-written Lua.
//! 3. **The quadraui pin moves often** (see `Cargo.toml`'s pin history). A
//!    verbatim ABI would make every third-party plugin's UI a hostage of the
//!    next `rev = "..."` bump; here a breaking upstream change is absorbed by
//!    [`crate::render::plugin_view_to_form`] and nothing else.
//!
//! The design ensures ids are owned `String`s allocated at runtime,
//! events are plain data ([`PluginViewEvent`]) with no closures crossing the
//! Rust/Lua boundary, every type here is `Serialize + Deserialize`, ids are
//! namespaced per plugin by [`namespaced_widget_id`], every event names its
//! widget, and nothing borrows from engine state.
//!
//! # Schema version
//!
//! A view may declare `schema_version = N`. A view declaring a version newer
//! than [`VIEW_SCHEMA_VERSION`] is rejected at parse time with a Lua error
//! rather than being silently half-rendered, which is what makes it safe to add
//! required semantics to version 2 later.
//!
//! Adding a new [`ViewFieldKind`]/[`ViewEventKind`] variant (most recently
//! `Date`, `Slider`, `Section`, `Color`, and `Toolbar`) is additive and does
//! **not** bump
//! [`VIEW_SCHEMA_VERSION`]: every pre-existing variant's wire tag and fields
//! are untouched, so a `schema_version = 1` view written before the new
//! variant existed still parses byte-for-byte the same, and the new variant
//! only appears in views that opt in by declaring it. A bump to version 2 is
//! reserved for a change that would make an *existing* `type`/`kind` tag mean
//! something different, or make a currently-optional field required.

use serde::{Deserialize, Serialize};

/// The widget-vocabulary version this build understands.
pub const VIEW_SCHEMA_VERSION: u32 = 1;

/// Prefix reserved for plugin-owned widget ids.
pub const WIDGET_ID_PREFIX: &str = "plugin:";

/// Build the namespaced `quadraui::WidgetId` string for a plugin field, so two
/// plugins that both call a button `"send"` cannot collide.
pub fn namespaced_widget_id(view: &str, field: &str) -> String {
    format!("{WIDGET_ID_PREFIX}{view}:{field}")
}

/// Inverse of [`namespaced_widget_id`]: `("my-ext", "send")` from
/// `"plugin:my-ext:send"`. Returns `None` for any id not in the plugin
/// namespace (so a stray Settings-panel id can never be mistaken for one).
pub fn split_widget_id(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix(WIDGET_ID_PREFIX)?;
    let (view, field) = rest.split_once(':')?;
    if view.is_empty() {
        return None;
    }
    Some((view, field))
}

fn default_schema_version() -> u32 {
    VIEW_SCHEMA_VERSION
}

// ─── Layout containers (`kind = "row"` / `"column"`) ────────────────────────
//
// A `render()` callback may return a container node — `kind = "row"` or
// `kind = "column"` with `children` — instead of a flat `fields` list. This
// is Lua-authoring sugar only: [`crate::core::plugin::lua_table_to_view`]
// (the one place that owns the translation, mirroring every other
// Lua-table-to-wire-type rule in this module's doc) flattens the whole tree
// into the same flat `PluginView::fields` this module has always carried,
// in depth-first declaration order, before a `PluginView` ever exists — the
// wire shape, [`VIEW_SCHEMA_VERSION`], `render::plugin_view_to_form`, and
// every keyboard/mouse/focus path downstream of it are all unaware a tree
// was ever involved, which is why adding it needed no schema bump and no
// changes outside `lua_table_to_view`'s own module.
//
// `quadraui::Form` (see this module's top doc) has no padding/margin/gap
// primitive of its own — it is a uniform-row-height vertical field stack,
// nothing else. A column's vertical `padding`/`margin`/`gap` (declared in
// px, the same surface-native-units convention `label_width`/
// `control_width` already use) is therefore realised as extra blank
// `ViewFieldKind::Label` rows spliced between/around its children: the
// only vertical spacing unit `Form` offers. [`quantize_rows_ceil`] and
// [`quantize_rows_floor`] below do that px-to-row-count conversion,
// against the nominal (not live-measured) cell constants a Lua author's
// declared pixel value is quantized against — mirroring the
// `quadraui-binding-core::layout::Spacing` convention this issue's own
// design doc points at, lifted by hand since vimcode does not depend on
// that crate (see `Cargo.toml`'s quadraui dependency comment).
//
// Horizontal (`left`/`right`) padding/margin and a row's `align` are
// accepted and validated (an unrecognised `align` is a loud Lua error,
// same convention as an unknown `kind`) but have **no visual effect yet**:
// doing either for real needs `quadraui::Form`/`FieldKind::ButtonRow` to
// learn a horizontal-indent or content-justification primitive, which does
// not exist in quadraui 0.9. That gap is filed upstream rather than
// hand-rolled here with per-backend text measurement, which the
// Platform-Neutrality Rule (`CLAUDE.md`) rules out as a fix location.

/// Nominal pixel height of one `quadraui::Form` row — one text line's
/// worth of vertical space. Mirrors the `NOMINAL_LINE_HEIGHT = 16` constant
/// every quadraui backend's own testing fixture hardcodes
/// (`gtk`/`tui`/`macos`/`win`'s `testing` modules) to turn a cell-grid
/// row count into a pixel height with no live font metric in play — the
/// same situation a container's padding/gap is resolved in, at
/// Lua-parse time, well before any backend measures real text.
pub const NOMINAL_ROW_PX_HEIGHT: f32 = 16.0;

/// Quantize a declared padding/gap px value into a whole number of blank
/// spacer rows, rounding **up** — a declared non-zero padding/gap never
/// silently disappears; even a 1px value reserves one full row.
pub fn quantize_rows_ceil(px: f32) -> usize {
    if px <= 0.0 {
        0
    } else {
        (px / NOMINAL_ROW_PX_HEIGHT).ceil() as usize
    }
}

/// Quantize a declared margin px value into a whole number of blank spacer
/// rows, rounding **down** — a margin smaller than one row's worth of
/// height collapses to 0 rather than reserving a whole row for a few stray
/// pixels. The asymmetry with [`quantize_rows_ceil`] mirrors the
/// `quadraui-binding-core::layout::Spacing` quantization rule this
/// module's container-layout doc above points at: padding/gap round up so
/// they never vanish, margin rounds down so it can.
pub fn quantize_rows_floor(px: f32) -> usize {
    if px < NOMINAL_ROW_PX_HEIGHT {
        0
    } else {
        (px / NOMINAL_ROW_PX_HEIGHT).floor() as usize
    }
}

/// One blank spacer row — a `ViewFieldKind::Label` with no id/label/hint,
/// painting as empty vertical space. The only way to reserve a row of
/// height with no content, used by the container-flattening in
/// [`crate::core::plugin::lua_table_to_view`] to realise padding/gap.
pub fn spacer_row() -> ViewField {
    ViewField::default()
}

#[cfg(test)]
mod layout_container_quantization_tests {
    use super::*;

    #[test]
    fn zero_or_negative_px_quantizes_to_no_rows() {
        assert_eq!(quantize_rows_ceil(0.0), 0);
        assert_eq!(quantize_rows_ceil(-4.0), 0);
        assert_eq!(quantize_rows_floor(0.0), 0);
    }

    #[test]
    fn padding_and_gap_round_up_so_a_declared_value_never_vanishes() {
        assert_eq!(quantize_rows_ceil(1.0), 1);
        assert_eq!(quantize_rows_ceil(16.0), 1);
        assert_eq!(quantize_rows_ceil(17.0), 2);
        assert_eq!(quantize_rows_ceil(32.0), 2);
    }

    #[test]
    fn margin_rounds_down_so_a_sub_cell_value_drops_to_zero() {
        assert_eq!(quantize_rows_floor(15.9), 0);
        assert_eq!(quantize_rows_floor(16.0), 1);
        assert_eq!(quantize_rows_floor(31.9), 1);
        assert_eq!(quantize_rows_floor(32.0), 2);
    }

    #[test]
    fn spacer_row_is_an_empty_non_interactive_label() {
        let row = spacer_row();
        assert_eq!(row.id, "");
        assert_eq!(row.label, "");
        assert_eq!(row.kind, ViewFieldKind::Label);
        assert!(!row.is_interactive());
    }
}

/// One plugin-declared view: either a vertical stack of fields or a single
/// [`ViewBody`] widget.
///
/// A view with `body: None` is a field stack — `fields` is the whole tree.
/// Nested containers inside a field stack are not supported; `quadraui::Form`
/// is itself a flat field stack. A view with `body: Some(_)` is instead one
/// list/tree/table/text-view widget filling the whole panel; `fields` is
/// ignored in that case. The two are mutually exclusive per view (a Lua
/// `render()` returns one shape or the other), not layered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginView {
    /// Plugin-chosen id for the tree as a whole (used as the form's id).
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub fields: Vec<ViewField>,
    /// An alternative single-widget body. `None` keeps the original field-stack
    /// shape; additive and does not require a schema version bump.
    #[serde(default)]
    pub body: Option<ViewBody>,
    /// Form-wide default for where a field's label renders — see
    /// [`ViewLabelPosition`]. `None` keeps quadraui's own default
    /// (`Left`, today's only behaviour) exactly as before this key
    /// existed. A [`ViewField::label_position`] override, when set,
    /// wins over this per field.
    #[serde(default)]
    pub label_position: Option<ViewLabelPosition>,
    /// Form-wide default alignment for `Left`-positioned labels — see
    /// [`ViewLabelAlign`]. `None` keeps quadraui's own default (`Start`).
    #[serde(default)]
    pub label_align: Option<ViewLabelAlign>,
    /// Form-wide fixed label-column width, surface-native units (cells on
    /// TUI, pixels on GTK/macOS/Windows). `None` lets the backend size the
    /// column to the widest label, as it does today.
    #[serde(default)]
    pub label_width: Option<f32>,
    /// Form-wide default for how a field's control column is sized — see
    /// [`ViewControlWidth`]. `None` keeps quadraui's own default (`Fill`,
    /// today's only behaviour: every control stretches to the row's right
    /// edge).
    #[serde(default)]
    pub control_width: Option<ViewControlWidth>,
    /// Form-wide floor under which a field's resolved control column never
    /// shrinks, surface-native units. `None` applies no floor.
    #[serde(default)]
    pub min_control_width: Option<f32>,
}

impl Default for PluginView {
    fn default() -> Self {
        Self {
            id: String::new(),
            schema_version: VIEW_SCHEMA_VERSION,
            fields: Vec::new(),
            body: None,
            label_position: None,
            label_align: None,
            label_width: None,
            control_width: None,
            min_control_width: None,
        }
    }
}

impl PluginView {
    /// Index of the field carrying `field_id`, or `None`.
    ///
    /// Unaffected by [`Self::visible_field_indices`]: a hidden field (a
    /// collapsed section's member) still has a stable index here, since
    /// click/selection-sync code resolves ids after decoding an event, not
    /// before — a plugin can still name a field it declared even while it's
    /// collapsed out of view.
    pub fn field_index(&self, field_id: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.id == field_id)
    }

    /// Indices into `self.fields` that are currently painted/focusable —
    /// every field except one nested under a currently-collapsed
    /// [`ViewFieldKind::Section`].
    ///
    /// A `Section` header is a flat marker, not a container: every field
    /// declared after one, up to the next `Section` header or the end of the
    /// list, is implicitly its member by declaration order. The header row
    /// itself is always visible, even while collapsed (its disclosure
    /// glyph/label is how a user re-expands it).
    ///
    /// The single source of truth for "is this field shown right now" —
    /// `render::plugin_view_to_form`'s field-building loop and
    /// `focused_field` lookup, `core::engine::plugins::handle_plugin_view_key`'s
    /// `focusable` set, and [`Self::first_focusable`] all compute visibility
    /// through this one method so they can never disagree about it.
    pub fn visible_field_indices(&self) -> Vec<usize> {
        let mut visible = Vec::with_capacity(self.fields.len());
        let mut hiding = false;
        for (i, f) in self.fields.iter().enumerate() {
            if let ViewFieldKind::Section {
                collapsible,
                collapsed,
            } = &f.kind
            {
                visible.push(i);
                hiding = *collapsible && *collapsed;
                continue;
            }
            if !hiding {
                visible.push(i);
            }
        }
        visible
    }

    /// The first field index that can take keyboard focus (skips `Label` and
    /// `ReadOnly` rows, which emit no events, and any field currently hidden
    /// inside a collapsed section), or `None` when the view is inert.
    pub fn first_focusable(&self) -> Option<usize> {
        self.visible_field_indices()
            .into_iter()
            .find(|&i| self.fields[i].is_interactive() && !self.fields[i].disabled)
    }

    /// Whether this view's painted body is the field-stack default (`body:
    /// None`), as opposed to one of the single-widget [`ViewBody`] kinds.
    ///
    /// The one predicate both `render::paint_bottom_panel_rung`'s dock
    /// painter and `render::route_bottom_panel_click`'s click router
    /// dispatch on, so a new `ViewBody` variant can't make the
    /// painter and the router silently disagree about which views have
    /// `Form`-style click behaviour.
    pub fn is_form(&self) -> bool {
        self.body.is_none()
    }
}

// ─── List / Tree / Table / TextView bodies ──────────────────────────────────

/// A single-widget view body covering lists, trees, tables, and text views.
///
/// The serde tag is the Lua-facing `kind = "..."` key on the table a
/// `render()` callback returns, exactly like [`ViewFieldKind`]'s `type` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViewBody {
    /// Selectable rows with an optional title and per-row detail text.
    /// Painted through `quadraui::ListView`/`ListItem` directly (see
    /// `crate::render::plugin_view_body`) — there is no composed quadraui
    /// controller for selection/scroll, so that part is hand-rolled in that
    /// backend-neutral module rather than through `ScrolledForm`.
    List {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        items: Vec<ViewListItem>,
    },
    /// Expandable nodes. Flattened to `quadraui::TreeRow`s and painted
    /// through `quadraui::TreeView`, with keyboard/expand-collapse handling
    /// going through quadraui's own `TreeView`.
    Tree {
        #[serde(default)]
        nodes: Vec<ViewTreeNode>,
    },
    /// Columns + rows, optionally with editable cells. Painted through
    /// `quadraui::DataTable` (`Column`/`DataRow`); like `List`, selection
    /// and scroll are hand-rolled since `DataTable` has no composed
    /// controller of its own.
    Table {
        #[serde(default)]
        columns: Vec<ViewTableColumn>,
        #[serde(default)]
        rows: Vec<ViewTableRow>,
        /// When true, rows support multi-selection (toggle/range-extend via
        /// click modifiers) in addition to the always-available single-row
        /// cursor/`ItemSelected`/`ItemActivated` path. Rendered as a
        /// `\u{2610}`/`\u{2611}` glyph prefix on the first cell of each row
        /// (the same checkbox convention `ai_chat_and_misc_builders`'s
        /// plan-entry glyph uses), since `quadraui::DataTable` has no native
        /// multi-row highlight to key off of.
        #[serde(default)]
        multi_select: bool,
        /// Pinned footer row, excluded from scrolling/selection, rendered
        /// via `quadraui::DataTable`'s own `footer: Option<DataRow>` field.
        /// One string per column; `None` renders no footer.
        #[serde(default)]
        footer: Option<Vec<String>>,
        /// When true, reserves a 1-cell/pixel margin on every edge and
        /// paints it as a rounded frame, via `quadraui::DataTable`'s own
        /// `bordered: bool` field — the same backend-neutral frame on
        /// every backend, since the widget contract paints it once inside
        /// `DataTable`'s own primitive rather than per backend. Hit-testing
        /// accounts for the inset automatically via `DataTableLayout::
        /// inset_x`/`inset_y`.
        #[serde(default)]
        bordered: bool,
    },
    /// Multi-line read-only text with scrolling. An optional `filetype`
    /// hint enables syntax highlighting (e.g. `"json"`). Painted through
    /// `quadraui::TextDisplay`.
    TextView {
        #[serde(default)]
        text: String,
        #[serde(default)]
        filetype: Option<String>,
    },
    /// One or more numeric series, rendered as a sparkline, line, bar, or
    /// grouped-bar chart. Painted through `quadraui::Chart`/`ChartLayout`
    /// via `DrawsPrimitives::draw_primitive`, which paints and returns a hit-testable
    /// layout in a single call — there is no separate scroll/selection
    /// state to hand-roll, unlike `List`/`Table`.
    Chart {
        #[serde(default)]
        chart_kind: ViewChartKind,
        #[serde(default)]
        series: Vec<ViewChartSeries>,
        #[serde(default)]
        x_label: Option<String>,
        #[serde(default)]
        y_label: Option<String>,
        #[serde(default)]
        show_legend: bool,
    },
    /// A scrollable chat/transcript body: styled rows, each a flat line of
    /// text plus a left-indent and foreground colour. Painted through
    /// `quadraui::MessageList`. Has no selection highlight of its own (the
    /// primitive carries no `selected_idx`, unlike `List`) — a click just
    /// reports which row it landed on via `ViewEventKind::ItemSelected`/
    /// `ItemActivated`; scrolling reuses the same `plugin_view_scroll_top`
    /// state `TextView` does.
    MessageList {
        #[serde(default)]
        rows: Vec<ViewMessageRow>,
    },
    /// A static raster image (SVG/PNG/JPEG), decoded and painted by the
    /// backend. Painted through `quadraui::Image`. Display-only — it emits
    /// no `ViewEventKind` and has no scroll/selection state of its own.
    Image {
        /// Where the encoded bytes come from. Required: unlike every other
        /// field on this variant, there is no sensible "declared but
        /// unset" default for the one thing that makes this an image.
        source: ViewImageSource,
        /// The image's natural pixel dimensions, if known — needed for
        /// `fit` to preserve aspect ratio (see `quadraui::Image::layout`'s
        /// doc). `None` fills the whole target rect regardless of `fit`.
        #[serde(default)]
        intrinsic_size: Option<(u32, u32)>,
        #[serde(default)]
        fit: ViewImageFit,
        /// What TUI paints in place of real pixels (it cannot rasterize
        /// image content at all), and what every backend paints on a
        /// decode failure (bad path, corrupt bytes). Empty means "leave
        /// the rect blank".
        #[serde(default)]
        fallback_text: String,
    },
    /// One quadraui widget placed by `vimcode.ui.open(tree, {placement =
    /// ...})` (the v3 `ui.widget`/`ui.tree` API,
    /// `crate::core::plugin::setup_vimcode_api`'s `ui.open` closure) —
    /// unlike every other variant, this one is never produced by a
    /// `register_view` `render()` callback, so it carries no content of
    /// its own, only `id`: the current retained descriptor is decoded
    /// fresh out of `PluginManager::ui_widget(id)` on every paint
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
            ViewBody::List { .. } => "list",
            ViewBody::Tree { .. } => "tree",
            ViewBody::Table { .. } => "table",
            ViewBody::TextView { .. } => "text_view",
            ViewBody::Chart { .. } => "chart",
            ViewBody::Widget { .. } => "widget",
            ViewBody::MessageList { .. } => "message_list",
            ViewBody::Image { .. } => "image",
        }
    }
}

/// One row in a [`ViewBody::MessageList`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewMessageRow {
    #[serde(default)]
    pub text: String,
    /// `"#rrggbb"` hex string. `None`, or a string that fails to parse,
    /// falls back to the backend's theme foreground colour — the same
    /// degrade-don't-error convention [`ViewChartSeries::color`] uses.
    #[serde(default)]
    pub fg: Option<String>,
    /// Left-indent offset in the host surface's own unit (cells on TUI,
    /// pixels on GTK/macOS/Windows).
    #[serde(default)]
    pub indent: f32,
}

/// Where a [`ViewBody::Image`]'s encoded bytes come from. Mirrors
/// `quadraui::ImageSource` without depending on quadraui from this module
/// (see [`ViewTreeNode::resolve`]'s matching reasoning) — and, unlike that
/// primitive's `Vec<u8>`, carries bytes as a base64 string since that is
/// the only sane way for Lua to hand raw bytes across the plugin ABI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViewImageSource {
    /// Filesystem path, decoded lazily by the backend.
    Path { path: String },
    /// Base64-encoded raw image bytes (PNG/JPEG/SVG/...); the backend's
    /// decoder sniffs the format from content. Malformed base64 degrades
    /// to an empty byte source (decode fails, `fallback_text` renders)
    /// rather than rejecting the whole view.
    Bytes { data: String },
}

/// How a [`ViewBody::Image`]'s intrinsic size maps onto its target rect.
/// Mirrors `quadraui::ImageFit` without depending on quadraui from this
/// module, like [`ViewChartKind`] mirrors `quadraui::ChartKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewImageFit {
    /// Scale to fit entirely within the target rect, preserving aspect
    /// ratio. May letterbox.
    #[default]
    Contain,
    /// Scale to fill the target rect, preserving aspect ratio. May crop.
    Cover,
    /// Stretch to exactly fill the target rect, ignoring aspect ratio.
    Fill,
    /// Paint at intrinsic size, anchored at the rect's top-left corner.
    None,
}

impl ViewImageFit {
    /// Translate to the quadraui primitive this paints through.
    pub fn into_quadraui(self) -> quadraui::ImageFit {
        match self {
            ViewImageFit::Contain => quadraui::ImageFit::Contain,
            ViewImageFit::Cover => quadraui::ImageFit::Cover,
            ViewImageFit::Fill => quadraui::ImageFit::Fill,
            ViewImageFit::None => quadraui::ImageFit::None,
        }
    }
}

/// Which `quadraui::ChartKind` a [`ViewBody::Chart`] renders as.
///
/// Mirrors `quadraui::ChartKind` one-for-one rather than re-exporting it
/// directly, so the Lua-facing `chart_kind = "..."` string stays a plain
/// snake_case tag independent of quadraui's own `Serialize` shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewChartKind {
    /// No axes, labels, or legend — a compact trend indicator.
    Sparkline,
    /// One connected line per series.
    #[default]
    Line,
    /// Bars; multiple series stack bottom-up (a no-op for a single series).
    Bar,
    /// Bars; multiple series sit side by side within each category.
    BarGrouped,
}

impl ViewChartKind {
    /// Translate to the quadraui primitive this paints through.
    pub fn into_quadraui(self) -> quadraui::ChartKind {
        match self {
            ViewChartKind::Sparkline => quadraui::ChartKind::Sparkline,
            ViewChartKind::Line => quadraui::ChartKind::Line,
            ViewChartKind::Bar => quadraui::ChartKind::Bar,
            ViewChartKind::BarGrouped => quadraui::ChartKind::BarGrouped,
        }
    }
}

/// One data series in a [`ViewBody::Chart`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewChartSeries {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub data: Vec<f64>,
    /// `"#rrggbb"` hex string. `None`, or a string that fails to parse,
    /// falls back to the backend's own per-series palette color — the same
    /// degrade-don't-error convention `ViewFieldKind::Color`'s malformed-hex
    /// handling uses.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub fill: bool,
}

/// One row in a [`ViewBody::List`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewListItem {
    /// Plugin-authored row id, namespaced the same way a field id is.
    pub id: String,
    #[serde(default)]
    pub text: String,
    /// Optional right-aligned secondary text.
    #[serde(default)]
    pub detail: Option<String>,
    /// A codicon name — see [`ViewFieldKind::Button`]'s own `icon` doc.
    /// Validated at Lua-parse time the same way; an unknown name is a Lua
    /// error naming the item.
    #[serde(default)]
    pub icon: Option<String>,
}

/// One node in a [`ViewBody::Tree`]. Nesting is real here (unlike the field
/// stack) because a tree's whole point is hierarchy; `children` is walked
/// recursively to build the flattened `quadraui::TreeView` rows a frame
/// paints, and a `TreePath` (index chain) addresses back into it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewTreeNode {
    pub id: String,
    #[serde(default)]
    pub label: String,
    /// Whether this node is currently drawn open. Plugin-owned: vimcode
    /// emits `Expanded`/`Collapsed` on toggle and expects the next
    /// `render()` to reflect the plugin's own updated state, exactly like
    /// `ViewFieldKind::Toggle`'s `value`.
    #[serde(default)]
    pub expanded: bool,
    #[serde(default)]
    pub children: Vec<ViewTreeNode>,
    /// A codicon name — see [`ViewFieldKind::Button`]'s own `icon` doc.
    /// Validated at Lua-parse time the same way; an unknown name is a Lua
    /// error naming the node.
    #[serde(default)]
    pub icon: Option<String>,
    /// Short right-aligned status text (e.g. a git status letter or item
    /// count), painted through `quadraui::Badge::plain`.
    #[serde(default)]
    pub badge: Option<String>,
}

impl ViewTreeNode {
    /// A branch (has a chevron) iff it declares any children — a leaf never
    /// shows one, matching `quadraui::TreeRow`'s `is_expanded: Option<bool>`
    /// convention (`None` = leaf).
    pub fn is_branch(&self) -> bool {
        !self.children.is_empty()
    }

    /// Resolve a `quadraui::TreePath` (`Vec<u16>`) index chain back to the
    /// node it addresses, or `None` if the path is stale (out of range).
    /// Takes `&[u16]` rather than re-exporting `quadraui::TreePath` here.
    /// This module stays free of quadraui types to isolate the ABI.
    pub fn resolve<'a>(nodes: &'a [ViewTreeNode], path: &[u16]) -> Option<&'a ViewTreeNode> {
        let (&first, rest) = path.split_first()?;
        let node = nodes.get(first as usize)?;
        if rest.is_empty() {
            Some(node)
        } else {
            ViewTreeNode::resolve(&node.children, rest)
        }
    }
}

/// One column in a [`ViewBody::Table`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewTableColumn {
    #[serde(default)]
    pub title: String,
    /// Whether cells in this column may be edited in place.
    /// Editable cells are keyed by `"r{row}c{col}"` address.
    #[serde(default)]
    pub editable: bool,
    /// Fixed column width, in the host surface's own unit (character cells
    /// on the TUI backend, pixels on GTK/macOS/Windows). Takes priority over
    /// `min_width` when both are set. `None` leaves the column proportional
    /// (`quadraui::ColumnWidth::Flex`), the same as a column that declares
    /// neither field.
    #[serde(default)]
    pub width: Option<f32>,
    /// Lower bound a content-sized column may shrink to, in the same unit as
    /// `width`. Ignored when `width` is set. `None` with `width` also unset
    /// leaves the column proportional.
    #[serde(default)]
    pub min_width: Option<f32>,
    /// Horizontal text alignment, translated to `quadraui::ColumnAlign` by
    /// `crate::render::plugin_view_body`. This module stays free of
    /// quadraui types (see [`ViewTreeNode::resolve`]), so the enum lives
    /// here rather than re-exporting quadraui's.
    #[serde(default)]
    pub align: TableColumnAlign,
}

/// Horizontal text alignment for a [`ViewTableColumn`]. Mirrors
/// `quadraui::ColumnAlign` without depending on quadraui from this module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TableColumnAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// One row in a [`ViewBody::Table`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewTableRow {
    /// Plugin-authored row id.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub cells: Vec<String>,
}

/// Where a field's label renders relative to its input. Mirrors
/// `quadraui::LabelPosition` without depending on quadraui from this
/// module's types directly (same reasoning as [`ViewImageFit`]), settable
/// form-wide on [`PluginView::label_position`] or per field on
/// [`ViewField::label_position`]; see [`Self::into_quadraui`] for the one
/// place that translation happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewLabelPosition {
    /// Label beside the input, on the same row. Today's only behaviour.
    #[default]
    Left,
    /// Label on its own row above the input.
    Top,
    /// Label and input share a line with no reserved label column.
    Inline,
    /// The label is not rendered; the input takes the full row.
    Hidden,
}

impl ViewLabelPosition {
    /// Translate to the quadraui primitive this paints through.
    pub fn into_quadraui(self) -> quadraui::LabelPosition {
        match self {
            ViewLabelPosition::Left => quadraui::LabelPosition::Left,
            ViewLabelPosition::Top => quadraui::LabelPosition::Top,
            ViewLabelPosition::Inline => quadraui::LabelPosition::Inline,
            ViewLabelPosition::Hidden => quadraui::LabelPosition::Hidden,
        }
    }
}

/// Horizontal alignment of a `Left`-positioned label inside its label
/// column. Mirrors `quadraui::LabelAlign`; settable form-wide on
/// [`PluginView::label_align`] or per field on [`ViewField::label_align`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewLabelAlign {
    #[default]
    Start,
    Center,
    End,
}

impl ViewLabelAlign {
    /// Translate to the quadraui primitive this paints through.
    pub fn into_quadraui(self) -> quadraui::LabelAlign {
        match self {
            ViewLabelAlign::Start => quadraui::LabelAlign::Start,
            ViewLabelAlign::Center => quadraui::LabelAlign::Center,
            ViewLabelAlign::End => quadraui::LabelAlign::End,
        }
    }
}

/// How a field's control column (the checkbox / input / slider / dropdown
/// etc., as opposed to its label) is sized. Mirrors `quadraui::ControlWidth`;
/// settable form-wide on [`PluginView::control_width`] or per field on
/// [`ViewField::control_width`]. The Lua-facing shape is `"fill"`,
/// `"content"`, or `{ fixed = n }` (surface-native units — cells on TUI,
/// pixels on GTK/macOS/Windows) — see `plugin::lua_control_width`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum ViewControlWidth {
    /// Stretch the control to fill the row's remaining width. Today's only
    /// behaviour.
    #[default]
    Fill,
    /// Size the control to its own natural content.
    Content,
    /// An exact width, surface-native units.
    Fixed(f32),
}

impl ViewControlWidth {
    /// Translate to the quadraui primitive this paints through.
    pub fn into_quadraui(self) -> quadraui::ControlWidth {
        match self {
            ViewControlWidth::Fill => quadraui::ControlWidth::Fill,
            ViewControlWidth::Content => quadraui::ControlWidth::Content,
            ViewControlWidth::Fixed(w) => quadraui::ControlWidth::Fixed(w),
        }
    }
}

// ─── Floating views (`location = "float"`) ──────────────────────────────────
//
// A float is not a window, tab, split, dock slot or modal — it has no
// `BufferId`/`WindowId` of its own (unlike tab/split) and is not a single
// reusable slot (unlike dock/modal): any number may be open at once, each
// keyed by its own view `name`, the way `Engine::plugin_views_float` stores
// them. `PluginViewFloatSpec` is the whole declaration a
// `vimcode.ui.open_view(name, {location = "float", ...})` call builds from
// its `opts` table and hands to `Engine::open_plugin_view_float` — resolving
// it into an actual on-screen rect, and painting/routing keys and clicks
// into it, is later wiring this module does not do.

/// Where a `location = "float"` view's top-left corner is pinned. Re-resolved
/// against live engine state every frame (the cursor's current position, the
/// active window's current bounds) rather than captured once at open time, so
/// e.g. a cursor-anchored float tracks the cursor as it moves.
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

/// The full declaration of one `location = "float"` view, built by
/// `core::plugin`'s `vimcode.ui.open_view` binding from its Lua `opts` table
/// and stored verbatim (keyed by view name) in `Engine::plugin_views_float`
/// by `Engine::open_plugin_view_float`.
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
    /// `vimcode.ui.open_view(name, {location = "float", anchor = {...}})`
    /// when it declares no `focusable`/`border`/`bg` override.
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

/// A single row: a label plus an input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewField {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub hint: String,
    #[serde(default)]
    pub disabled: bool,
    /// Renders a red indicator + message; wins over `hint` visually.
    #[serde(default)]
    pub error: Option<String>,
    /// Renders a yellow indicator + message. Ignored when `error` is set.
    #[serde(default)]
    pub warning: Option<String>,
    pub kind: ViewFieldKind,
    /// Overrides [`PluginView::label_position`] for this field only.
    /// `None` defers to the form-wide default.
    #[serde(default)]
    pub label_position: Option<ViewLabelPosition>,
    /// Overrides [`PluginView::label_align`] for this field only. `None`
    /// defers to the form-wide default.
    #[serde(default)]
    pub label_align: Option<ViewLabelAlign>,
    /// Overrides [`PluginView::label_width`] for this field only. `None`
    /// defers to the form-wide default.
    #[serde(default)]
    pub label_width: Option<f32>,
    /// Overrides [`PluginView::control_width`] for this field only.
    /// `None` defers to the form-wide default.
    #[serde(default)]
    pub control_width: Option<ViewControlWidth>,
    /// Overrides [`PluginView::min_control_width`] for this field only.
    /// `None` defers to the form-wide default.
    #[serde(default)]
    pub min_control_width: Option<f32>,
}

impl Default for ViewField {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            hint: String::new(),
            disabled: false,
            error: None,
            warning: None,
            kind: ViewFieldKind::Label,
            label_position: None,
            label_align: None,
            label_width: None,
            control_width: None,
            min_control_width: None,
        }
    }
}

impl ViewField {
    /// Whether this row can emit a [`PluginViewEvent`] at all.
    ///
    /// A collapsible [`ViewFieldKind::Section`] header counts as interactive
    /// — it's the thing a user tabs to and presses Enter/Space on to
    /// toggle it — while a non-collapsible one is a plain header, as inert
    /// as `Label`.
    pub fn is_interactive(&self) -> bool {
        match &self.kind {
            ViewFieldKind::Label | ViewFieldKind::ReadOnly { .. } => false,
            ViewFieldKind::Section { collapsible, .. } => *collapsible,
            _ => true,
        }
    }
}

/// Default row count for a `text_area` field.
fn default_text_area_rows() -> usize {
    3
}

/// Default step for a `slider` field — matches quadraui's own
/// `FieldKind::Slider` default so an author who omits `step` gets the same
/// behaviour on both sides of the translation.
fn default_slider_step() -> f32 {
    1.0
}

/// Default step for a `number_input` field — matches quadraui's own
/// `NumberInput::default_step` so an author who omits `step` gets the same
/// behaviour on both sides of the translation.
fn default_number_input_step() -> f64 {
    1.0
}

/// Default `collapsible` for a `section` field — a header an author declares
/// with no `collapsible` key gets the more useful behaviour (a disclosure
/// triangle the user can act on) rather than silently being a dead label.
fn default_section_collapsible() -> bool {
    true
}

/// The input variant carried by a [`ViewField`].
///
/// The serde tag is the Lua-facing `type = "..."` key, so the Rust enum and the
/// documented Lua vocabulary cannot drift.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewFieldKind {
    /// A non-interactive section header. `label` carries the text.
    ///
    /// Translated to `quadraui::FieldKind::Label` directly — both sides are
    /// already just "a header row, no interaction, no `FormEvent`".
    Label,
    /// Single-line text input. Translated to `quadraui::FieldKind::TextInput`
    /// (its `cursor`/`selection_anchor` interaction state stays Engine-owned
    /// — see the module doc's firewall reasons). Multi-line input is the
    /// separate [`ViewFieldKind::TextArea`] variant, translated to
    /// `quadraui::FieldKind::TextArea` instead — `TextInput` itself has no
    /// multi-line flag on either side of the translation.
    Text {
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
    },
    /// Single-line text input rendered masked. Translated to
    /// `quadraui::FieldKind::PasswordInput`. Value is plaintext on this
    /// side of the firewall.
    Password {
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
    },
    /// Multi-line text input. Translated to `quadraui::FieldKind::TextArea`.
    TextArea {
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default = "default_text_area_rows")]
        rows: usize,
    },
    /// Boolean checkbox. Translated to `quadraui::FieldKind::Toggle`.
    Toggle {
        #[serde(default)]
        value: bool,
    },
    /// A single clickable button; `label` is the caption. Translated to
    /// `quadraui::FieldKind::Button` when `variant`/`icon`/`tooltip` are all
    /// unset — byte-for-byte today's rendering. Setting any one of them
    /// instead translates to a single-item `quadraui::FieldKind::ButtonRow`
    /// (the only standalone-row kind quadraui 0.9 lets carry a
    /// `quadraui::ButtonSpec`; plain `FieldKind::Button` has no spec hook
    /// at all — see `render::plugin_view_to_form`'s doc comment on this
    /// arm), so the field's own label moves into that single item's
    /// caption rather than being painted twice.
    Button {
        /// Visual emphasis. `None` keeps today's unstyled `< label >`
        /// look; see this variant's own doc for why any `Some` reroutes
        /// the translation to `ButtonRow`.
        #[serde(default)]
        variant: Option<ViewButtonVariant>,
        /// A codicon name (e.g. `"trash"`, `"save"`) — see
        /// `quadraui::Icon::codicon`'s doc for the full bundled set.
        /// Validated at Lua-parse time in `plugin::lua_table_to_view`; an
        /// unknown name is a Lua error naming the field.
        #[serde(default)]
        icon: Option<String>,
        /// Hover tooltip text.
        #[serde(default)]
        tooltip: Option<String>,
    },
    /// Read-only value row. Translated to `quadraui::FieldKind::ReadOnly`.
    ReadOnly {
        #[serde(default)]
        value: String,
    },
    /// Single choice from a collapsed dropdown. Translated to
    /// `quadraui::FieldKind::Dropdown`.
    Dropdown {
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        selected: usize,
    },
    /// An editable free-text field backed by a fixed candidate list, with
    /// type-ahead filtering. Translated to `quadraui::FieldKind::ComboBox`.
    /// Unlike [`Self::Dropdown`]'s cycle-through selection, this is free
    /// text: `value` need not be one of `options` verbatim — a plugin that
    /// wants strict validation checks it itself in `on_event`.
    ///
    /// quadraui's own `ScrolledForm` drives the embedded `ComboBox`'s
    /// keyboard handling (typing filters, Up/Down move the highlighted
    /// option, Enter commits, Escape cancels) — see
    /// `render::plugin_view_to_form`'s `ComboBox` arm and
    /// `Engine::handle_plugin_view_key`'s combo-box branch for where
    /// vimcode forwards keys into it and stores the resulting interaction
    /// state (`text`/`open`/`highlighted`) across renders, since quadraui's
    /// `ScrolledForm` carries no shadow cache for this field kind the way
    /// it does for [`Self::Date`]'s `DatePicker`.
    ///
    /// quadraui's own `Form` paints only the compact text row plus a
    /// chevron; the open filtered-option overlay is an app-painted popup,
    /// `render::paint_plugin_view_combo_box_dropdown` — anchored to the
    /// field's own on-screen rect via `ScrolledForm::field_rect`, built
    /// from vimcode's shadow `text`/`open`/`highlighted` state, and painted
    /// as the popup `quadraui::ComboBox`'s own `Interactive::popups`
    /// describes, the same widget every backend shares. A click on a filtered
    /// option in that popup commits it
    /// (`render::route_plugin_view_combo_box_dropdown_click`), the same as
    /// `Enter`; a click elsewhere closes the dropdown with no event, like
    /// `Escape`. `placeholder` is accepted but has no `quadraui::ComboBox`
    /// field to land in — reserved, ignored.
    ///
    /// Per-keystroke filter text reaches the plugin as
    /// [`ViewEventKind::TextChanged`] — the same shape every other
    /// text-backed field already uses. The confirmed value reaches it as
    /// [`ViewEventKind::ComboBoxChanged`], a dedicated variant rather than
    /// reusing [`ViewEventKind::DropdownChanged`] (that one carries an
    /// option *index*; a combo box's committed value may be free text with
    /// no index into `options` at all) or [`ViewEventKind::TextCommitted`]
    /// (that one also fires on `TextArea` blur, a trigger this field has no
    /// equivalent of).
    ComboBox {
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: String,
    },
    /// Single choice with every option visible. Translated to
    /// `quadraui::FieldKind::SegmentedControl`.
    Segmented {
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        selected: usize,
    },
    /// Single choice from a stacked list of options, one per sub-row —
    /// the classic radio-button group. Translated to
    /// `quadraui::FieldKind::RadioGroup`. Unlike every other field kind
    /// here, this one's row spans one sub-row per option rather than
    /// staying a single `row_h` — see `quadraui::primitives::form`'s own
    /// module doc for why `RadioGroup` is the one exception.
    ///
    /// Distinct from [`Self::Segmented`] (every option painted in one
    /// compact row, better for 2-4 short labels) and [`Self::Toggles`]
    /// (independent booleans, not mutually exclusive): this kind is for
    /// a short, always-visible, single-choice list where each option's
    /// label is long enough, or there are enough of them, to want its
    /// own line.
    ///
    /// `quadraui::ScrolledForm` drives this field's keyboard handling
    /// natively: `Up`/`Left` moves the selection to the previous enabled
    /// option, `Down`/`Right` to the next, wrapping at either end and
    /// skipping disabled options — see `Engine::handle_plugin_view_key`'s
    /// radio-group branch for where vimcode forwards keys into it. A
    /// click on any option resolves the same way through the controller's
    /// own hit-testing. Either path reaches the plugin immediately as
    /// [`ViewEventKind::RadioGroupChanged`] — no separate confirm step,
    /// the same shape [`Self::Segmented`]'s own `SegmentedChanged` uses.
    RadioGroup {
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        selected: usize,
    },
    /// A horizontal row of buttons, each with its own id. Translated to
    /// `quadraui::FieldKind::ButtonRow`.
    Buttons {
        #[serde(default)]
        buttons: Vec<ViewButton>,
    },
    /// A horizontal row of named toggles, each with its own id. Translated
    /// to `quadraui::FieldKind::ToggleGroup`.
    Toggles {
        #[serde(default)]
        toggles: Vec<ViewToggle>,
    },
    /// A calendar date picker. Translated to `quadraui::FieldKind::DatePicker`.
    /// `value` is an ISO8601 `YYYY-MM-DD` string, or
    /// empty for unset. An empty or malformed `value` starts the picker on
    /// `1970-01-01` with no day selected — declare a real starting date to
    /// avoid landing the user decades away from today.
    ///
    /// While this field has focus, `Left`/`Right`/`Up`/`Down`/`PageUp`/
    /// `PageDown` scrub a day/month that paints immediately but is held by
    /// `quadraui::ScrolledForm`'s own cache, not by the plugin, until
    /// `Enter` confirms it as a [`ViewEventKind::DateChanged`] event. That
    /// cache survives this field being re-declared with a different
    /// `value` while it stays focused — a plugin whose `on_event` ignores
    /// `DateChanged` sees its own declared value repainted only once focus
    /// leaves and returns to this field, which reseeds the cache.
    Date {
        #[serde(default)]
        value: String,
    },
    /// A numeric slider within `[min, max]`, stepping by `step` per
    /// adjustment. Translated to `quadraui::FieldKind::Slider`; the field
    /// names below are exactly quadraui's own.
    ///
    /// `quadraui::ScrolledForm` has no native keyboard *or* mouse/drag
    /// path for sliders at all (unlike [`ViewFieldKind::Date`]'s own
    /// scrub-and-confirm keyboard path) — this variant is translated by
    /// `plugin_view_to_form`, but stepping it is vimcode's own hand-written
    /// handling in `core::engine::plugins`, not something the controller
    /// does for free. `Enter`/`Space` on a focused slider steps `value` by
    /// `step`, clamped to `[min, max]`, and reaches the plugin immediately
    /// as a [`ViewEventKind::SliderChanged`] — there is no separate
    /// "confirm" step, and no mouse/drag path exists yet on either side.
    Slider {
        value: f32,
        min: f32,
        max: f32,
        #[serde(default = "default_slider_step")]
        step: f32,
    },
    /// A bounded numeric field with increment/decrement stepper buttons
    /// plus typed entry, stepping by `step` and clamping to `[min, max]`.
    /// Translated to `quadraui::FieldKind::NumberInput`.
    ///
    /// Unlike [`Self::Slider`], `quadraui::ScrolledForm` drives this
    /// field's keyboard handling natively — digits/`-`/`.` accumulate a
    /// typed draft, `Up`/`Down` step the committed value immediately,
    /// `Enter` parses/clamps/commits the draft, `Escape` discards it. See
    /// `Engine::handle_plugin_view_key`'s number-input branch for where
    /// vimcode forwards keys into it, and
    /// [`PluginViewNumberEditState`]'s doc for why the in-progress draft
    /// needs its own vimcode-owned shadow state across renders, the same
    /// reason [`Self::ComboBox`]'s `text`/`open`/`highlighted` do.
    ///
    /// A stepper click or `Up`/`Down` reaches the plugin immediately as
    /// [`ViewEventKind::NumberChanged`] — no separate confirm step, the
    /// same shape [`Self::Slider`]'s own `SliderChanged` uses. Typed entry
    /// reaches the plugin only once confirmed (`Enter`), as
    /// [`ViewEventKind::NumberCommitted`]; the in-progress draft itself
    /// never reaches the plugin — there is no per-keystroke echo the way
    /// [`Self::Text`]'s `TextChanged` gives every other typed field.
    NumberInput {
        value: f64,
        min: f64,
        max: f64,
        #[serde(default = "default_number_input_step")]
        step: f64,
    },
    /// A color swatch. `value` is a `"#rrggbb"` hex string. A valid value is
    /// translated to `quadraui::FieldKind::ColorPicker`; an empty or malformed
    /// value falls back to a read-only row echoing the raw string, so the
    /// plugin author sees what they typed instead of a wrong swatch.
    ///
    /// `quadraui::ScrolledForm` emits no `FormEvent::ColorChanged` from any
    /// click or key path — the popup/hex-input editor the kind's own doc
    /// describes is explicitly left to the app. This variant is therefore
    /// display-only for now: Enter/Space on a focused `color` field is a
    /// no-op, same as [`Self::Label`]/[`Self::ReadOnly`], and there is no
    /// matching `ViewEventKind` yet. A plugin that wants to change the color
    /// re-declares `value` itself (e.g. from a `Buttons` row of presets).
    Color {
        #[serde(default)]
        value: String,
    },
    /// A horizontal strip of toolbar buttons (icons, key hints, separators).
    /// Translated to `quadraui::FieldKind::Toolbar`.
    ///
    /// `quadraui::ScrolledForm` hit-tests clicks against each button's id
    /// natively, but — like [`Self::Buttons`]/[`Self::Toggles`] — has no
    /// keyboard path: `Enter`/`Space` on a focused `toolbar` field is
    /// vimcode's own handling in `core::engine::plugins`, activating the
    /// first non-disabled [`ViewToolbarButton`] (`ToolbarButton::Separator`/
    /// `ToolbarButton::Label` entries have no id and are never activated) and
    /// reporting it as a [`ViewEventKind::ToolbarButtonClicked`].
    Toolbar {
        #[serde(default)]
        buttons: Vec<ViewToolbarButton>,
    },
    /// A group header for every field declared after it, up to the next
    /// `Section` or the end of the list. `label` carries the group's title.
    ///
    /// This is a flat marker, not a container — `PluginView::fields` stays a
    /// single flat `Vec`; see [`PluginView::visible_field_indices`] for how
    /// membership and visibility are derived from declaration order. A
    /// labelled group with a horizontal control row is a non-collapsible
    /// `Section` immediately followed by a [`Self::Buttons`]/[`Self::Toggles`]/
    /// [`Self::Segmented`] field.
    ///
    /// `collapsible: false` translates to `quadraui::FieldKind::Label` — a
    /// plain header, exactly like [`Self::Label`]. `collapsible: true`
    /// translates to `quadraui::FieldKind::Button` instead, so focusing it
    /// and pressing Enter/Space (or clicking it) raises quadraui's own
    /// `FormEvent::ButtonClicked`, which `render::plugin_view_to_form`'s
    /// callers special-case back into a [`ViewEventKind::SectionToggled`]
    /// carrying the *proposed* next `collapsed` value — the plugin, not
    /// vimcode, decides whether to re-render with members hidden, same
    /// convention as every other field kind here. The painted label is
    /// prefixed with a disclosure glyph (▸ collapsed, ▾ expanded).
    Section {
        #[serde(default = "default_section_collapsible")]
        collapsible: bool,
        #[serde(default)]
        collapsed: bool,
    },
}

impl ViewFieldKind {
    /// A plain, unstyled button — `variant`/`icon`/`tooltip` all unset.
    /// The shorthand every pre-existing call site (Rust test fixtures and
    /// `plugin::lua_table_to_view`'s `"button"` arm with no styling keys)
    /// uses in place of a hand-written struct literal.
    pub fn plain_button() -> Self {
        ViewFieldKind::Button {
            variant: None,
            icon: None,
            tooltip: None,
        }
    }

    /// The `type = "..."` string this variant is authored as.
    pub fn type_name(&self) -> &'static str {
        match self {
            ViewFieldKind::Label => "label",
            ViewFieldKind::Text { .. } => "text",
            ViewFieldKind::Password { .. } => "password",
            ViewFieldKind::TextArea { .. } => "text_area",
            ViewFieldKind::Toggle { .. } => "toggle",
            ViewFieldKind::Button { .. } => "button",
            ViewFieldKind::ReadOnly { .. } => "read_only",
            ViewFieldKind::Dropdown { .. } => "dropdown",
            ViewFieldKind::ComboBox { .. } => "combo_box",
            ViewFieldKind::Segmented { .. } => "segmented",
            ViewFieldKind::RadioGroup { .. } => "radio_group",
            ViewFieldKind::Buttons { .. } => "buttons",
            ViewFieldKind::Toggles { .. } => "toggles",
            ViewFieldKind::Date { .. } => "date",
            ViewFieldKind::Slider { .. } => "slider",
            ViewFieldKind::NumberInput { .. } => "number_input",
            ViewFieldKind::Color { .. } => "color",
            ViewFieldKind::Toolbar { .. } => "toolbar",
            ViewFieldKind::Section { .. } => "section",
        }
    }
}

/// Visual emphasis for a button-shaped field or row item — [`ViewFieldKind::Button`],
/// a [`ViewButton`] inside a [`ViewFieldKind::Buttons`] row, or a
/// [`ViewToolbarButton`] inside a [`ViewFieldKind::Toolbar`]. Mirrors
/// `quadraui::ButtonVariant` without depending on quadraui from this module's
/// types directly (same reasoning as [`ViewImageFit`]/[`ViewChartKind`]); see
/// [`Self::into_quadraui`] for the one place that translation happens.
///
/// `quadraui`'s own TUI rasterisers (`crate::render::plugin_view_to_form`'s
/// targets) only tint [`Self::Danger`]/[`Self::Warning`] — every other
/// variant, including [`Self::Primary`], paints the same plain foreground as
/// no variant at all. A plugin author who only wants the "no color, just
/// future-proof myself" look should still prefer leaving `variant` unset;
/// declaring `"primary"` explicitly is for a plugin that also sets `icon` or
/// `tooltip` and wants [`ViewFieldKind::Button`]'s single-button row to
/// resolve through the styled `ButtonRow` translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewButtonVariant {
    Primary,
    Secondary,
    Icon,
    Danger,
    Warning,
}

impl ViewButtonVariant {
    /// Translate to the quadraui primitive this paints through.
    pub fn into_quadraui(self) -> quadraui::ButtonVariant {
        match self {
            ViewButtonVariant::Primary => quadraui::ButtonVariant::Primary,
            ViewButtonVariant::Secondary => quadraui::ButtonVariant::Secondary,
            ViewButtonVariant::Icon => quadraui::ButtonVariant::Icon,
            ViewButtonVariant::Danger => quadraui::ButtonVariant::Danger,
            ViewButtonVariant::Warning => quadraui::ButtonVariant::Warning,
        }
    }
}

/// One button inside a [`ViewFieldKind::Buttons`] row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewButton {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub disabled: bool,
    /// Visual emphasis. `None` keeps today's plain bracket-chrome look —
    /// see [`ViewButtonVariant`]'s own doc.
    #[serde(default)]
    pub variant: Option<ViewButtonVariant>,
    /// A codicon name — see [`ViewFieldKind::Button`]'s own `icon` doc.
    #[serde(default)]
    pub icon: Option<String>,
    /// Hover tooltip text.
    #[serde(default)]
    pub tooltip: Option<String>,
}

/// One toggle inside a [`ViewFieldKind::Toggles`] row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewToggle {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: bool,
}

/// One button inside a [`ViewFieldKind::Toolbar`] row. Mirrors
/// `quadraui::ToolbarButton::Action`'s fields; a toolbar's `Separator`/
/// `Label` entries carry no id and so have no representation here — a
/// plugin that wants one declares two separate `Toolbar` fields instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewToolbarButton {
    pub id: String,
    #[serde(default)]
    pub label: String,
    /// A codicon name, validated the same way as
    /// [`ViewFieldKind::Button`]'s own `icon` key.
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub key_hint: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    /// Visual emphasis — see [`ViewButtonVariant`]'s own doc.
    #[serde(default)]
    pub variant: Option<ViewButtonVariant>,
    /// Hover tooltip text.
    #[serde(default)]
    pub tooltip: Option<String>,
}

// ─── Events ──────────────────────────────────────────────────────────────────

/// What happened to a widget. Plain data with no closures crossing the
/// Rust/Lua boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ViewEventKind {
    ButtonClicked,
    ToggleChanged {
        value: bool,
    },
    DropdownChanged {
        selected: usize,
    },
    /// A `combo_box` field confirmed a value — via `Enter`, or a click on
    /// an open dropdown's filtered option
    /// (`render::route_plugin_view_combo_box_dropdown_click`). Carries the
    /// committed free-text value, which need not be one of the field's
    /// declared `options` verbatim. See [`ViewFieldKind::ComboBox`]'s doc
    /// for why this isn't [`Self::DropdownChanged`] (index, not text) or
    /// [`Self::TextCommitted`] (also fires on `TextArea` blur). Per-keystroke
    /// filter typing reaches the plugin as [`Self::TextChanged`] instead,
    /// reusing that shape rather than adding a second one.
    ComboBoxChanged {
        value: String,
    },
    SegmentedChanged {
        selected: usize,
    },
    /// A `radio_group` field's selection changed — by `Up`/`Down`/`Left`/
    /// `Right` moving the cursor, or a click on any option. No separate
    /// confirm step, the same shape [`Self::SegmentedChanged`] uses.
    RadioGroupChanged {
        selected: usize,
    },
    TextChanged {
        value: String,
    },
    TextCommitted {
        value: String,
    },
    /// A `date` field's selection was confirmed (Enter). `value` is an
    /// ISO8601 `YYYY-MM-DD` string.
    DateChanged {
        value: String,
    },
    /// A `slider` field's value changed — currently only an Enter/Space
    /// step; `quadraui::ScrolledForm` has no drag/click path for sliders
    /// to route through (see [`ViewFieldKind::Slider`]'s doc). `value` is
    /// already clamped to the field's declared `[min, max]`.
    SliderChanged {
        value: f32,
    },
    /// A `number_input` field's committed value changed via a stepper
    /// click or an `Up`/`Down` arrow-key step — immediate, not waiting for
    /// a confirm step, the same shape [`Self::SliderChanged`] uses.
    /// `value` is already clamped to the field's declared `[min, max]`.
    NumberChanged {
        value: f64,
    },
    /// A `number_input` field's typed draft was confirmed (`Enter`):
    /// parsed and clamped to `[min, max]`. See
    /// [`ViewFieldKind::NumberInput`]'s doc for why the in-progress draft
    /// itself never reaches the plugin.
    NumberCommitted {
        value: f64,
    },
    /// A collapsible `section` header was activated (Enter/Space/click).
    /// `collapsed` is the *proposed* next state (`!collapsed` of the
    /// field as currently declared) — same convention as every other
    /// field kind here: vimcode never mutates the plugin's declared state
    /// itself, it reports what the user asked for and re-renders with
    /// whatever the plugin's `on_event` declares back.
    SectionToggled {
        collapsed: bool,
    },
    /// A `toolbar` field's button was activated (Enter/Space/click). Carries
    /// no payload of its own — same convention as [`Self::ButtonClicked`]:
    /// the activated [`ViewToolbarButton::id`] is reported as the dispatched
    /// [`PluginViewEvent::widget_id`], not duplicated here.
    ToolbarButtonClicked,
    FocusChanged,
    /// The user abandoned a view hosted in the modal
    /// (`vimcode.ui.open_view(name, {location = "modal"})`) — `Escape`, or a
    /// click on the scrim outside the dialog — so a plugin can tell "the
    /// dialog was dismissed" from "nothing happened yet" without having to
    /// own a Cancel button. Carries no payload, and names the view itself
    /// rather than a field, so [`PluginViewEvent::widget_id`] is empty.
    ///
    /// A `vimcode.ui.close_view` the plugin issued itself does *not* fire
    /// this: the plugin already knows it asked for the close, and firing
    /// from inside the plugin's own callback would be swallowed by the
    /// dispatch reentrancy guard anyway. Neither does opening a second view
    /// into the single modal slot.
    Dismissed,
    // ── ViewBody events ──────────────────────────────────────────────────
    /// A `List`/`Table` row moved into selection (index into
    /// `items`/`rows`). `col` is the 0-based column a mouse click landed in
    /// — `Some` for every `Table` click, including a read-only column,
    /// since it reports what was clicked rather than what became editable;
    /// `None` for a `List` view (no columns) and for keyboard navigation
    /// (`j`/`k`/Home/End), which has no per-click column to report. Lua sees
    /// this as `nil` when `None`.
    ItemSelected {
        index: usize,
        col: Option<usize>,
    },
    /// A `List`/`Table` row was activated (Enter or double-click). `col`
    /// follows the same convention as [`Self::ItemSelected`]'s.
    ItemActivated {
        index: usize,
        col: Option<usize>,
    },
    /// A `Tree` node moved into selection, named by its declared id (a flat
    /// index would be unstable across expand/collapse).
    NodeSelected {
        id: String,
    },
    /// A `Tree` node was activated (Enter or double-click).
    NodeActivated {
        id: String,
    },
    /// A `Tree` node's chevron was opened.
    Expanded {
        id: String,
    },
    /// A `Tree` node's chevron was closed.
    Collapsed {
        id: String,
    },
    /// An editable `Table` cell was committed to a new value.
    CellEdited {
        row: usize,
        col: usize,
        value: String,
    },
    /// A `Table` column header was clicked. The engine's own display-order
    /// overlay (ascending/descending/unsorted) already cycled by the time
    /// this reaches the plugin, so a handler that wants to sort its own
    /// `rows` and `render` again is layering a second, plugin-owned sort on
    /// top rather than replacing the built-in one.
    HeaderClicked {
        col: usize,
    },
    /// A `Chart` data point was clicked.
    DataPointClicked {
        series_idx: usize,
        data_idx: usize,
    },
    /// A `Chart` legend entry was clicked.
    LegendClicked {
        series_idx: usize,
    },
    /// A `Table` view declaring `multi_select: true` changed its
    /// multi-selection set by mouse (click with Shift/Ctrl/Cmd, or plain
    /// click resetting it to one row — a double click, which only
    /// activates, never touches it). `indices` are row indices into the
    /// declared `rows` list (stable across header-sort reorders), sorted
    /// ascending and deduplicated. Fires alongside — never instead of —
    /// [`Self::ItemSelected`] on that click path, which keeps reporting the
    /// single-row cursor regardless of `multi_select`. Keyboard navigation
    /// never touches the multi-selection set, so only [`Self::ItemSelected`]
    /// fires for it.
    SelectionChanged {
        indices: Vec<usize>,
    },
}

impl ViewEventKind {
    /// The `event.kind` string handed to Lua.
    pub fn kind_name(&self) -> &'static str {
        match self {
            ViewEventKind::ButtonClicked => "ButtonClicked",
            ViewEventKind::ToggleChanged { .. } => "ToggleChanged",
            ViewEventKind::DropdownChanged { .. } => "DropdownChanged",
            ViewEventKind::ComboBoxChanged { .. } => "ComboBoxChanged",
            ViewEventKind::SegmentedChanged { .. } => "SegmentedChanged",
            ViewEventKind::RadioGroupChanged { .. } => "RadioGroupChanged",
            ViewEventKind::TextChanged { .. } => "TextChanged",
            ViewEventKind::TextCommitted { .. } => "TextCommitted",
            ViewEventKind::DateChanged { .. } => "DateChanged",
            ViewEventKind::SliderChanged { .. } => "SliderChanged",
            ViewEventKind::NumberChanged { .. } => "NumberChanged",
            ViewEventKind::NumberCommitted { .. } => "NumberCommitted",
            ViewEventKind::SectionToggled { .. } => "SectionToggled",
            ViewEventKind::ToolbarButtonClicked => "ToolbarButtonClicked",
            ViewEventKind::FocusChanged => "FocusChanged",
            ViewEventKind::Dismissed => "Dismissed",
            ViewEventKind::ItemSelected { .. } => "ItemSelected",
            ViewEventKind::ItemActivated { .. } => "ItemActivated",
            ViewEventKind::NodeSelected { .. } => "NodeSelected",
            ViewEventKind::NodeActivated { .. } => "NodeActivated",
            ViewEventKind::Expanded { .. } => "Expanded",
            ViewEventKind::Collapsed { .. } => "Collapsed",
            ViewEventKind::CellEdited { .. } => "CellEdited",
            ViewEventKind::HeaderClicked { .. } => "HeaderClicked",
            ViewEventKind::DataPointClicked { .. } => "DataPointClicked",
            ViewEventKind::LegendClicked { .. } => "LegendClicked",
            ViewEventKind::SelectionChanged { .. } => "SelectionChanged",
        }
    }
}

/// Encode a `(row, col)` table-cell address as the `field_id` for an
/// editable table cell, reusing the text-entry model instead of a parallel one.
pub fn table_cell_field_id(row: usize, col: usize) -> String {
    format!("r{row}c{col}")
}

/// Inverse of [`table_cell_field_id`]. Returns `None` for any string that
/// isn't one of its outputs (defensive — a stray field id must never be
/// misread as a cell address).
pub fn parse_table_cell_field_id(field_id: &str) -> Option<(usize, usize)> {
    let rest = field_id.strip_prefix('r')?;
    let (row, rest) = rest.split_once('c')?;
    Some((row.parse().ok()?, rest.parse().ok()?))
}

/// One widget event, already resolved to the plugin view that owns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginViewEvent {
    /// The registered view name (the `ext:` panel name).
    pub view: String,
    /// The plugin-authored field id — *not* the namespaced `quadraui::WidgetId`.
    /// Plugins see the ids they wrote.
    pub widget_id: String,
    pub kind: ViewEventKind,
}

// ─── In-panel text entry ────────────────────────────────────────────────────

/// vimcode-owned edit state for whichever `Text`/`Password`/`TextArea` field
/// currently has keyboard focus, in either the sidebar or an editor-area tab.
///
/// This is `Engine`-side interaction state, never serialized across the
/// Rust/Lua boundary — plugins see only the committed value, via
/// [`ViewEventKind::TextChanged`]/[`ViewEventKind::TextCommitted`]. Plugins
/// cannot park the cursor mid-codepoint or corrupt vimcode's interaction state,
/// because they never have a handle to uncommitted state.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginViewTextEditState {
    /// The view that owns the focused field.
    pub view: String,
    /// The plugin-authored field id (not the namespaced `quadraui::WidgetId`).
    pub field_id: String,
    /// The live, possibly-uncommitted text.
    pub value: String,
    /// Byte offset into `value`.
    pub cursor: usize,
    /// Byte offset into `value`; `Some(n)` with `n != cursor` means the range
    /// between the two is selected. `None` means no selection.
    pub selection_anchor: Option<usize>,
}

impl PluginViewTextEditState {
    /// Sorted `(lo, hi)` selection byte range, or `None` when there is no
    /// selection (matches `Engine::explorer_rename`'s identical helper).
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        self.selection_anchor
            .map(|a| (a.min(self.cursor), a.max(self.cursor)))
    }
}

/// vimcode-owned interaction state for whichever `combo_box` field currently
/// has keyboard focus, in either the sidebar or an editor-area tab.
///
/// Mirrors [`PluginViewTextEditState`]'s firewall: plugins never see
/// `open`/`highlighted`, only the live filter text (via
/// [`ViewEventKind::TextChanged`]) and the committed value (via
/// [`ViewEventKind::ComboBoxChanged`]).
///
/// This exists because quadraui's `ScrolledForm` keeps no shadow cache of
/// its own for `FieldKind::ComboBox` the way it does for `FieldKind::
/// DatePicker`'s scrub position — the embedded `quadraui::ComboBox`'s
/// `text`/`open`/`highlighted` fields are documented as "supplied fresh by
/// the app each frame", so vimcode is that app: `render::plugin_view_to_form`
/// reads this state (when it names the field being built) to seed the
/// `ComboBox` it hands to the controller, and
/// `Engine::handle_plugin_view_key`'s combo-box branch writes back whatever
/// `quadraui::FormEvent::ComboBox*` action the controller resolves a key to.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginViewComboBoxEditState {
    /// The view that owns the focused field.
    pub view: String,
    /// The plugin-authored field id (not the namespaced `quadraui::WidgetId`).
    pub field_id: String,
    /// The live, possibly-uncommitted filter/edit text.
    pub text: String,
    /// Whether the filtered dropdown is currently shown.
    pub open: bool,
    /// Cursor index into the *filtered* option list — see
    /// `quadraui::ComboBox::highlighted`'s own doc.
    pub highlighted: Option<usize>,
}

/// Where an open plugin-view `combo_box` dropdown painted: the field row it
/// hangs from, the rect the `quadraui::ComboBox`'s own dropdown popup
/// resolved to, and that popup content's widget id, in the host's absolute
/// space. The popup's rows are not stored here: they are read back from
/// quadraui's painted-widget record for `dropdown_id`, so hit-testing
/// always matches the rows the widget actually painted.
#[derive(Debug, Clone, PartialEq)]
pub struct ComboDropdownLayout {
    pub field_bounds: quadraui::Rect,
    pub popup_rect: quadraui::Rect,
    pub dropdown_id: quadraui::WidgetId,
}

/// What a press over a [`ComboDropdownLayout`] landed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComboDropdownHit {
    /// The field row the dropdown hangs from.
    Field,
    /// A dropdown row, by index into the *filtered* option list.
    DropdownItem(usize),
    /// Neither.
    Outside,
}

impl ComboDropdownLayout {
    /// Resolve `p` against this dropdown. A row hit names the filtered
    /// index the dropdown widget tagged that row with; a point inside the
    /// popup but on no row (its border) counts as [`ComboDropdownHit::Outside`].
    pub fn hit_test(&self, p: quadraui::Point) -> ComboDropdownHit {
        if self.popup_rect.contains(p) {
            let row = quadraui::primitive::with_painted_widgets(|painted| {
                painted
                    .iter()
                    .filter(|w| w.id == self.dropdown_id)
                    .last()
                    .and_then(|w| {
                        w.sub_regions
                            .iter()
                            .find(|(r, _)| r.contains(p))
                            .map(|(_, sub)| sub.0 as usize)
                    })
            });
            if let Some(idx) = row {
                return ComboDropdownHit::DropdownItem(idx);
            }
        }
        if self.field_bounds.contains(p) {
            ComboDropdownHit::Field
        } else {
            ComboDropdownHit::Outside
        }
    }
}

/// vimcode-owned interaction state for whichever `number_input` field
/// currently has keyboard focus, in either the sidebar or an editor-area
/// tab — the `number_input` twin of [`PluginViewComboBoxEditState`], same
/// "quadraui's `ScrolledForm` keeps no shadow cache of its own" reasoning
/// (see that struct's doc): the embedded `quadraui::NumberInput`'s `draft`
/// field is documented as "supplied fresh by the app each frame", so
/// vimcode is that app. Plugins never see this, only the committed value,
/// via [`ViewEventKind::NumberChanged`]/[`ViewEventKind::NumberCommitted`].
#[derive(Debug, Clone, PartialEq)]
pub struct PluginViewNumberEditState {
    /// The view that owns the focused field.
    pub view: String,
    /// The plugin-authored field id (not the namespaced `quadraui::WidgetId`).
    pub field_id: String,
    /// The live, possibly-uncommitted typed text — `None` mirrors
    /// `quadraui::NumberInput::draft`'s own "showing `value` verbatim, no
    /// pending edit" meaning.
    pub draft: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_ids_round_trip_through_the_plugin_namespace() {
        let id = namespaced_widget_id("my-ext", "send");
        assert_eq!(id, "plugin:my-ext:send");
        assert_eq!(split_widget_id(&id), Some(("my-ext", "send")));
    }

    #[test]
    fn two_plugins_using_the_same_field_id_get_distinct_widget_ids() {
        assert_ne!(
            namespaced_widget_id("ext-a", "send"),
            namespaced_widget_id("ext-b", "send")
        );
    }

    #[test]
    fn a_non_plugin_widget_id_is_not_claimed_by_the_plugin_namespace() {
        // The Settings panel's own field ids must never resolve here.
        assert_eq!(split_widget_id("settings"), None);
        assert_eq!(split_widget_id("plugin:"), None);
        assert_eq!(split_widget_id("plugin::send"), None);
    }

    #[test]
    fn view_json_round_trips() {
        let view = PluginView {
            id: "main-form".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            body: None,
            fields: vec![
                ViewField {
                    id: "url".into(),
                    label: "URL".into(),
                    kind: ViewFieldKind::Text {
                        value: "https://example.com".into(),
                        placeholder: "https://".into(),
                    },
                    label_position: Some(ViewLabelPosition::Top),
                    control_width: Some(ViewControlWidth::Fixed(40.0)),
                    ..Default::default()
                },
                ViewField {
                    id: "send".into(),
                    label: "Send".into(),
                    kind: ViewFieldKind::plain_button(),
                    ..Default::default()
                },
            ],
            label_position: Some(ViewLabelPosition::Left),
            label_align: Some(ViewLabelAlign::End),
            label_width: Some(12.0),
            control_width: Some(ViewControlWidth::Content),
            min_control_width: Some(20.0),
        };
        let json = serde_json::to_string(&view).expect("serialize");
        let back: PluginView = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(view, back);
    }

    #[test]
    fn field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"dropdown","options":["GET","POST"],"selected":1}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "dropdown");
        assert_eq!(
            kind,
            ViewFieldKind::Dropdown {
                options: vec!["GET".into(), "POST".into()],
                selected: 1,
            }
        );
    }

    #[test]
    fn combo_box_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"combo_box","options":["Apple","Apricot"],"value":"Ap","placeholder":"Fruit"}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "combo_box");
        assert_eq!(
            kind,
            ViewFieldKind::ComboBox {
                options: vec!["Apple".into(), "Apricot".into()],
                value: "Ap".into(),
                placeholder: "Fruit".into(),
            }
        );
    }

    #[test]
    fn combo_box_changed_event_kind_name_is_the_lua_facing_string() {
        let event = ViewEventKind::ComboBoxChanged {
            value: "Apricot".into(),
        };
        assert_eq!(event.kind_name(), "ComboBoxChanged");
    }

    #[test]
    fn number_input_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"number_input","value":6.0,"min":0.0,"max":10.0,"step":3.0}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "number_input");
        assert_eq!(
            kind,
            ViewFieldKind::NumberInput {
                value: 6.0,
                min: 0.0,
                max: 10.0,
                step: 3.0,
            }
        );
    }

    #[test]
    fn number_changed_event_kind_name_is_the_lua_facing_string() {
        let event = ViewEventKind::NumberChanged { value: 9.0 };
        assert_eq!(event.kind_name(), "NumberChanged");
    }

    #[test]
    fn number_committed_event_kind_name_is_the_lua_facing_string() {
        let event = ViewEventKind::NumberCommitted { value: 5.0 };
        assert_eq!(event.kind_name(), "NumberCommitted");
    }

    #[test]
    fn radio_group_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"radio_group","options":["Light","Dark"],"selected":1}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "radio_group");
        assert_eq!(
            kind,
            ViewFieldKind::RadioGroup {
                options: vec!["Light".into(), "Dark".into()],
                selected: 1,
            }
        );
    }

    #[test]
    fn radio_group_changed_event_kind_name_is_the_lua_facing_string() {
        let event = ViewEventKind::RadioGroupChanged { selected: 1 };
        assert_eq!(event.kind_name(), "RadioGroupChanged");
    }

    #[test]
    fn date_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"date","value":"2024-03-15"}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "date");
        assert_eq!(
            kind,
            ViewFieldKind::Date {
                value: "2024-03-15".into(),
            }
        );
    }

    #[test]
    fn slider_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"slider","value":5.0,"min":0.0,"max":10.0,"step":0.5}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "slider");
        assert_eq!(
            kind,
            ViewFieldKind::Slider {
                value: 5.0,
                min: 0.0,
                max: 10.0,
                step: 0.5,
            }
        );
    }

    #[test]
    fn slider_field_kind_step_defaults_like_quadraui() {
        let json = r#"{"type":"slider","value":5.0,"min":0.0,"max":10.0}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(
            kind,
            ViewFieldKind::Slider {
                value: 5.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            }
        );
    }

    #[test]
    fn color_field_kind_tag_is_the_lua_type_string() {
        let json = r##"{"type":"color","value":"#ff00aa"}"##;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "color");
        assert_eq!(
            kind,
            ViewFieldKind::Color {
                value: "#ff00aa".into(),
            }
        );
    }

    #[test]
    fn toolbar_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"toolbar","buttons":[
            {"id":"save","label":"Save"},
            {"id":"undo","label":"Undo","disabled":true}
        ]}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "toolbar");
        assert_eq!(
            kind,
            ViewFieldKind::Toolbar {
                buttons: vec![
                    ViewToolbarButton {
                        id: "save".into(),
                        label: "Save".into(),
                        icon: None,
                        key_hint: None,
                        disabled: false,
                        variant: None,
                        tooltip: None,
                    },
                    ViewToolbarButton {
                        id: "undo".into(),
                        label: "Undo".into(),
                        icon: None,
                        key_hint: None,
                        disabled: true,
                        variant: None,
                        tooltip: None,
                    },
                ],
            }
        );
    }

    #[test]
    fn adding_slider_is_additive_old_schema_version_1_json_still_parses() {
        // Exercises the serde shape directly; production code never
        // deserializes `PluginView` from JSON — the real author-facing path
        // is `lua_table_to_view` (see `plugin.rs`'s own
        // `an_unknown_field_type_is_an_error_not_a_silent_drop` and sibling
        // tests for additive-schema coverage through that path). This test
        // still earns its keep as the narrowest possible check that the
        // wire shape of a pre-existing variant is untouched by the new one.
        //
        // A `date` field declared before `Slider` existed, under the same
        // `schema_version = 1` this build still understands.
        let json = r#"{"id":"v","schema_version":1,"fields":[
            {"id":"dob","kind":{"type":"date","value":"2024-03-15"}}
        ]}"#;
        let view: PluginView = serde_json::from_str(json).expect("deserialize");
        assert_eq!(view.schema_version, 1);
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Date {
                value: "2024-03-15".into(),
            }
        );
    }

    #[test]
    fn first_focusable_skips_inert_rows() {
        let inert = |id: &str, kind: ViewFieldKind| ViewField {
            id: id.into(),
            kind,
            ..Default::default()
        };
        let view = PluginView {
            id: "v".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            body: None,
            fields: vec![
                inert("hdr", ViewFieldKind::Label),
                inert(
                    "ro",
                    ViewFieldKind::ReadOnly {
                        value: "1.0".into(),
                    },
                ),
                inert("go", ViewFieldKind::plain_button()),
            ],
            ..Default::default()
        };
        assert_eq!(view.first_focusable(), Some(2));
        assert_eq!(view.field_index("go"), Some(2));
    }

    // ── Section ─────────────────────────────────────────────────────────

    #[test]
    fn section_field_kind_tag_is_the_lua_type_string() {
        let json = r#"{"type":"section","collapsible":true,"collapsed":false}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(kind.type_name(), "section");
        assert_eq!(
            kind,
            ViewFieldKind::Section {
                collapsible: true,
                collapsed: false,
            }
        );
    }

    #[test]
    fn section_field_kind_collapsible_defaults_to_true() {
        let json = r#"{"type":"section"}"#;
        let kind: ViewFieldKind = serde_json::from_str(json).expect("deserialize");
        assert_eq!(
            kind,
            ViewFieldKind::Section {
                collapsible: true,
                collapsed: false,
            }
        );
    }

    #[test]
    fn section_toggled_event_kind_name_is_section_toggled() {
        assert_eq!(
            ViewEventKind::SectionToggled { collapsed: true }.kind_name(),
            "SectionToggled"
        );
    }

    #[test]
    fn adding_section_is_additive_old_schema_version_1_json_still_parses() {
        // Narrowest possible check (mirrors
        // `adding_slider_is_additive_old_schema_version_1_json_still_parses`)
        // that a pre-existing variant's wire shape is untouched by the new
        // `section` tag.
        let json = r#"{"id":"v","schema_version":1,"fields":[
            {"id":"dob","kind":{"type":"date","value":"2024-03-15"}}
        ]}"#;
        let view: PluginView = serde_json::from_str(json).expect("deserialize");
        assert_eq!(view.schema_version, 1);
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Date {
                value: "2024-03-15".into(),
            }
        );
    }

    fn inert_field(id: &str, kind: ViewFieldKind) -> ViewField {
        ViewField {
            id: id.into(),
            kind,
            ..Default::default()
        }
    }

    #[test]
    fn collapsed_section_hides_its_members_but_not_its_header() {
        let view = PluginView {
            id: "v".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            body: None,
            fields: vec![
                inert_field(
                    "hdr",
                    ViewFieldKind::Section {
                        collapsible: true,
                        collapsed: true,
                    },
                ),
                inert_field("member", ViewFieldKind::plain_button()),
                inert_field("after", ViewFieldKind::plain_button()),
            ],
            ..Default::default()
        };
        // The header (index 0) stays visible; with no terminating `Section`
        // header, the collapse swallows every field after it through the
        // end of the list (indices 1 and 2 both hide).
        assert_eq!(view.visible_field_indices(), vec![0]);
        assert_eq!(view.first_focusable(), Some(0));
    }

    #[test]
    fn expanded_section_shows_its_members() {
        let view = PluginView {
            id: "v".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            body: None,
            fields: vec![
                inert_field(
                    "hdr",
                    ViewFieldKind::Section {
                        collapsible: true,
                        collapsed: false,
                    },
                ),
                inert_field("member", ViewFieldKind::plain_button()),
            ],
            ..Default::default()
        };
        assert_eq!(view.visible_field_indices(), vec![0, 1]);
    }

    #[test]
    fn non_collapsible_section_never_hides_members_and_is_inert() {
        let view = PluginView {
            id: "v".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            body: None,
            fields: vec![
                inert_field(
                    "hdr",
                    ViewFieldKind::Section {
                        collapsible: false,
                        collapsed: true,
                    },
                ),
                inert_field("member", ViewFieldKind::plain_button()),
            ],
            ..Default::default()
        };
        assert_eq!(view.visible_field_indices(), vec![0, 1]);
        // The non-collapsible header itself is skipped by `first_focusable`,
        // exactly like `Label` — it's a plain group title, not a control.
        assert_eq!(view.first_focusable(), Some(1));
    }

    #[test]
    fn two_sibling_sections_do_not_leak_into_each_other() {
        let view = PluginView {
            id: "v".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            body: None,
            fields: vec![
                inert_field(
                    "a-hdr",
                    ViewFieldKind::Section {
                        collapsible: true,
                        collapsed: true,
                    },
                ),
                inert_field("a-member", ViewFieldKind::plain_button()),
                inert_field(
                    "b-hdr",
                    ViewFieldKind::Section {
                        collapsible: true,
                        collapsed: false,
                    },
                ),
                inert_field("b-member", ViewFieldKind::plain_button()),
            ],
            ..Default::default()
        };
        // `a-member` (index 1) hides under `a`'s collapse; `b-hdr`/`b-member`
        // (indices 2, 3) are unaffected by `a`'s state.
        assert_eq!(view.visible_field_indices(), vec![0, 2, 3]);
    }

    // ── ViewBody ────────────────────────────────────────────────────────

    #[test]
    fn view_body_list_round_trips_and_tags_as_list() {
        let json = r#"{"kind":"list","title":"Items","items":[
            {"id":"a","text":"Alpha","detail":"1"},
            {"id":"b","text":"Bravo"}
        ]}"#;
        let body: ViewBody = serde_json::from_str(json).expect("deserialize");
        assert_eq!(body.kind_name(), "list");
        match &body {
            ViewBody::List { title, items } => {
                assert_eq!(title.as_deref(), Some("Items"));
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].detail.as_deref(), Some("1"));
                assert_eq!(items[1].detail, None);
            }
            other => panic!("expected List, got {other:?}"),
        }
        let back: ViewBody = serde_json::from_str(&serde_json::to_string(&body).unwrap()).unwrap();
        assert_eq!(body, back);
    }

    #[test]
    fn view_body_chart_round_trips_and_tags_as_chart() {
        let json = r##"{"kind":"chart","chart_kind":"bar","series":[
            {"label":"cpu","data":[1.0,2.0,3.0],"color":"#ff0000","fill":false},
            {"label":"mem","data":[4.0,5.0,6.0]}
        ],"x_label":"time","y_label":"percent","show_legend":true}"##;
        let body: ViewBody = serde_json::from_str(json).expect("deserialize");
        assert_eq!(body.kind_name(), "chart");
        match &body {
            ViewBody::Chart {
                chart_kind,
                series,
                x_label,
                y_label,
                show_legend,
            } => {
                assert_eq!(*chart_kind, ViewChartKind::Bar);
                assert_eq!(series.len(), 2);
                assert_eq!(series[0].label, "cpu");
                assert_eq!(series[0].color.as_deref(), Some("#ff0000"));
                assert_eq!(series[1].color, None);
                assert_eq!(x_label.as_deref(), Some("time"));
                assert_eq!(y_label.as_deref(), Some("percent"));
                assert!(*show_legend);
            }
            other => panic!("expected Chart, got {other:?}"),
        }
        let back: ViewBody = serde_json::from_str(&serde_json::to_string(&body).unwrap()).unwrap();
        assert_eq!(body, back);
    }

    #[test]
    fn view_body_message_list_round_trips_and_tags_as_message_list() {
        let json = r##"{"kind":"message_list","rows":[
            {"text":"You: hi","fg":"#c8c8c8","indent":0.0},
            {"text":"AI: hello","indent":8.0}
        ]}"##;
        let body: ViewBody = serde_json::from_str(json).expect("deserialize");
        assert_eq!(body.kind_name(), "message_list");
        match &body {
            ViewBody::MessageList { rows } => {
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0].fg.as_deref(), Some("#c8c8c8"));
                assert_eq!(rows[1].fg, None);
                assert_eq!(rows[1].indent, 8.0);
            }
            other => panic!("expected MessageList, got {other:?}"),
        }
        let back: ViewBody = serde_json::from_str(&serde_json::to_string(&body).unwrap()).unwrap();
        assert_eq!(body, back);
    }

    #[test]
    fn view_body_image_round_trips_and_tags_as_image() {
        let json = r#"{"kind":"image","source":{"kind":"path","path":"logo.png"},
            "intrinsic_size":[64,64],"fit":"cover","fallback_text":"[LOGO]"}"#;
        let body: ViewBody = serde_json::from_str(json).expect("deserialize");
        assert_eq!(body.kind_name(), "image");
        match &body {
            ViewBody::Image {
                source,
                intrinsic_size,
                fit,
                fallback_text,
            } => {
                assert_eq!(
                    source,
                    &ViewImageSource::Path {
                        path: "logo.png".to_string()
                    }
                );
                assert_eq!(*intrinsic_size, Some((64, 64)));
                assert_eq!(*fit, ViewImageFit::Cover);
                assert_eq!(fallback_text, "[LOGO]");
            }
            other => panic!("expected Image, got {other:?}"),
        }
        let back: ViewBody = serde_json::from_str(&serde_json::to_string(&body).unwrap()).unwrap();
        assert_eq!(body, back);
    }

    #[test]
    fn view_body_image_bytes_source_round_trips() {
        let json = r#"{"kind":"image","source":{"kind":"bytes","data":"aGVsbG8="}}"#;
        let body: ViewBody = serde_json::from_str(json).expect("deserialize");
        match &body {
            ViewBody::Image { source, fit, .. } => {
                assert_eq!(
                    source,
                    &ViewImageSource::Bytes {
                        data: "aGVsbG8=".to_string()
                    }
                );
                assert_eq!(*fit, ViewImageFit::Contain);
            }
            other => panic!("expected Image, got {other:?}"),
        }
    }

    #[test]
    fn view_chart_kind_defaults_to_line() {
        let json = r#"{"kind":"chart","series":[{"label":"s","data":[1.0]}]}"#;
        let body: ViewBody = serde_json::from_str(json).expect("deserialize");
        match body {
            ViewBody::Chart { chart_kind, .. } => assert_eq!(chart_kind, ViewChartKind::Line),
            other => panic!("expected Chart, got {other:?}"),
        }
    }

    #[test]
    fn view_body_unknown_kind_is_a_parse_error() {
        let json = r#"{"kind":"grid","rows":[]}"#;
        let err = serde_json::from_str::<ViewBody>(json).unwrap_err();
        // Not asserting exact wording (serde's own), just that an unknown
        // `kind` is rejected rather than silently defaulting to some variant.
        assert!(err.to_string().contains("grid") || err.to_string().contains("kind"));
    }

    #[test]
    fn view_tree_node_resolve_walks_a_path() {
        let nodes = vec![ViewTreeNode {
            id: "root".into(),
            label: "Root".into(),
            expanded: true,
            children: vec![
                ViewTreeNode {
                    id: "child-a".into(),
                    label: "A".into(),
                    expanded: false,
                    children: vec![],
                    icon: None,
                    badge: None,
                },
                ViewTreeNode {
                    id: "child-b".into(),
                    label: "B".into(),
                    expanded: false,
                    children: vec![ViewTreeNode {
                        id: "grandchild".into(),
                        label: "GC".into(),
                        expanded: false,
                        children: vec![],
                        icon: None,
                        badge: None,
                    }],
                    icon: None,
                    badge: None,
                },
            ],
            icon: None,
            badge: None,
        }];
        assert_eq!(
            ViewTreeNode::resolve(&nodes, &[0]).map(|n| n.id.as_str()),
            Some("root")
        );
        assert_eq!(
            ViewTreeNode::resolve(&nodes, &[0, 1]).map(|n| n.id.as_str()),
            Some("child-b")
        );
        assert_eq!(
            ViewTreeNode::resolve(&nodes, &[0, 1, 0]).map(|n| n.id.as_str()),
            Some("grandchild")
        );
        assert_eq!(ViewTreeNode::resolve(&nodes, &[0, 9]), None);
        assert_eq!(ViewTreeNode::resolve(&nodes, &[]), None);
        assert!(nodes[0].is_branch());
        assert!(!nodes[0].children[0].is_branch());
    }

    #[test]
    fn view_body_table_round_trips() {
        let body = ViewBody::Table {
            columns: vec![
                ViewTableColumn {
                    title: "Key".into(),
                    editable: true,
                    width: None,
                    min_width: None,
                    align: TableColumnAlign::Left,
                },
                ViewTableColumn {
                    title: "Value".into(),
                    editable: true,
                    width: Some(12.0),
                    min_width: None,
                    align: TableColumnAlign::Right,
                },
            ],
            rows: vec![ViewTableRow {
                id: "row-1".into(),
                cells: vec!["Content-Type".into(), "application/json".into()],
            }],
            multi_select: true,
            footer: Some(vec!["Total".into(), "1 row".into()]),
            bordered: true,
        };
        let json = serde_json::to_string(&body).unwrap();
        let back: ViewBody = serde_json::from_str(&json).unwrap();
        assert_eq!(body, back);
        assert_eq!(back.kind_name(), "table");
    }

    #[test]
    fn view_body_text_view_defaults_filetype_to_none() {
        let json = r#"{"kind":"text_view","text":"hello"}"#;
        let body: ViewBody = serde_json::from_str(json).unwrap();
        assert_eq!(
            body,
            ViewBody::TextView {
                text: "hello".into(),
                filetype: None,
            }
        );
    }

    #[test]
    fn table_cell_field_id_round_trips() {
        let id = table_cell_field_id(3, 7);
        assert_eq!(id, "r3c7");
        assert_eq!(parse_table_cell_field_id(&id), Some((3, 7)));
        assert_eq!(parse_table_cell_field_id("not-a-cell"), None);
        assert_eq!(parse_table_cell_field_id("r3"), None);
        assert_eq!(parse_table_cell_field_id("rXc7"), None);
    }

    #[test]
    fn plugin_view_with_body_ignores_fields_by_convention() {
        let view = PluginView {
            id: "resp".into(),
            schema_version: VIEW_SCHEMA_VERSION,
            fields: vec![],
            body: Some(ViewBody::TextView {
                text: "{}".into(),
                filetype: Some("json".into()),
            }),
            ..Default::default()
        };
        let json = serde_json::to_string(&view).unwrap();
        let back: PluginView = serde_json::from_str(&json).unwrap();
        assert_eq!(view, back);
        assert!(back.body.is_some());
    }

    #[test]
    fn event_kind_names_match_the_documented_lua_strings() {
        assert_eq!(ViewEventKind::ButtonClicked.kind_name(), "ButtonClicked");
        assert_eq!(
            ViewEventKind::ToggleChanged { value: true }.kind_name(),
            "ToggleChanged"
        );
        assert_eq!(
            ViewEventKind::TextCommitted { value: "x".into() }.kind_name(),
            "TextCommitted"
        );
        assert_eq!(
            ViewEventKind::DateChanged {
                value: "2024-03-15".into(),
            }
            .kind_name(),
            "DateChanged"
        );
        assert_eq!(
            ViewEventKind::SliderChanged { value: 3.5 }.kind_name(),
            "SliderChanged"
        );
        assert_eq!(
            ViewEventKind::ToolbarButtonClicked.kind_name(),
            "ToolbarButtonClicked"
        );
        assert_eq!(
            ViewEventKind::DataPointClicked {
                series_idx: 0,
                data_idx: 1,
            }
            .kind_name(),
            "DataPointClicked"
        );
        assert_eq!(
            ViewEventKind::LegendClicked { series_idx: 0 }.kind_name(),
            "LegendClicked"
        );
    }
}
