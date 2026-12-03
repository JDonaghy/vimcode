use super::*;

// ─── ViewBody: Widget ────────────────────────────────────────────────────────
//
// A `ViewBody` carries at most one widget kind — `Widget`, a `quadraui`
// primitive placed by `vimcode.ui.open`/`vimcode.ui.widget` — painted and
// keyboard-routed through the shared widget contract below.

use crate::core::plugin_ui::{PluginViewFloatAnchor, PluginViewFloatEdge, ViewBody};

/// The `ViewBody` the view named `name` currently declares, or `None` when
/// `name` names no known view, or the view has no body set.
fn plugin_view_body<'a>(engine: &'a Engine, name: &str) -> Option<&'a ViewBody> {
    engine.plugin_views.get(name)?.body.as_ref()
}

// ── Widget (v3 `vimcode.ui.open`) ──────────────────────────────────────────
//
// A `ViewBody::Widget` carries no content of its own — only the
// `quadraui::WidgetId` string a `ui.widget`/`ui.tree` call gave it — so
// unlike every body kind above, there is no `plugin_view_to_*` translation
// here at all. The widget's current retained descriptor is decoded fresh
// out of the plugin manager's `quadraui_lua` store on every paint and
// handed straight to the widget contract, so a Lua `handle:set(...)`
// mutation is visible the very next frame with no round trip through this
// module.

/// Paint a `ViewBody::Widget`-kind view (a `vimcode.ui.open(tree, {
/// placement = ...})` v3 placement) into `rect`. Returns `false` when
/// `name` isn't a `Widget`-kind view, no plugin manager is installed, the
/// widget's id has no retained descriptor (closed, or never built), or
/// decoding its kind fails.
pub(crate) fn paint_plugin_view_widget(
    engine: &Engine,
    name: &str,
    rect: quadraui::Rect,
    backend: &mut dyn quadraui::Backend,
) -> bool {
    let Some(ViewBody::Widget { id }) = plugin_view_body(engine, name) else {
        return false;
    };
    let Some(pm) = engine.plugin_manager.as_ref() else {
        return false;
    };
    let Some((kind, value)) = pm.ui_widget(id) else {
        return false;
    };
    let Ok(widget) = quadraui::decode_widget(&kind, value) else {
        return false;
    };
    let _ = quadraui::DrawsPrimitives::draw_dyn(backend, rect, widget.as_ref(), &());
    true
}

/// A generous, fixed cell-grid rect a `ViewBody::Widget` is laid out
/// against for [`handle_plugin_view_widget_key`], standing in for the
/// rect the widget actually paints at. Tab/Shift-Tab/Enter/arrow handling
/// reads a widget's own tab order and field ids, not the exact size it
/// happens to paint at — the same rationale `quadraui::compose`'s own
/// `drive_in_cells` gives for a controller with no backend in reach.
const WIDGET_KEY_LAYOUT_RECT: quadraui::Rect = quadraui::Rect::new(0.0, 0.0, 80.0, 24.0);

/// The `quadraui::interactive::EventHost` [`handle_plugin_view_widget_key`]
/// drives a `ViewBody::Widget`'s `DynWidget::handle` against: the widget
/// is the whole view, so it holds focus on every part — there is no
/// keyboard chrome around it competing for focus the way a real paint
/// pass's `FocusTree` would arbitrate. Capture, cursor and redraw
/// requests have nowhere further to go outside a real paint pass, so
/// those are no-ops; every `EventHost::emit`ted event is collected for
/// the caller to forward.
#[derive(Default)]
struct WidgetKeyHost {
    emitted: Vec<quadraui::UiEvent>,
}

impl quadraui::interactive::EventHost for WidgetKeyHost {
    fn is_focused(
        &self,
        _id: &quadraui::WidgetId,
        _sub: Option<quadraui::interactive::SubTarget>,
    ) -> bool {
        true
    }
    fn request_focus(
        &mut self,
        _id: &quadraui::WidgetId,
        _sub: Option<quadraui::interactive::SubTarget>,
    ) {
    }
    fn capture_pointer(&mut self, _id: &quadraui::WidgetId) {}
    fn release_pointer(&mut self) {}
    fn set_cursor(&mut self, _cursor: quadraui::PointerShape) {}
    fn request_redraw(&mut self) {}
    fn emit(&mut self, event: quadraui::UiEvent) {
        self.emitted.push(event);
    }
    fn units(&self) -> quadraui::primitive::Units {
        quadraui::primitive::Units::Cells
    }
}

/// The `quadraui::UiEvent` a `ViewBody::Widget`'s keyboard handling means
/// by the engine's own `(key, ctrl, unicode)` vocabulary, or `None` for a
/// key with no translation at all (a bare modifier, an unmapped function
/// key with no `unicode`).
///
/// A named key (`Tab`, `BackTab`/`ISO_Left_Tab`, `Enter`/`Return`,
/// `Escape`, arrows, `Home`/`End`, `PageUp`/`PageDown`, `BackSpace`,
/// `Delete`, `Insert`, `F1`-`F24`) always becomes `KeyPressed` — the same
/// spelling [`quadraui::NamedKey::name`] uses, so this stays the single
/// reverse mapping of that table rather than drifting from it.
///
/// Otherwise, a `ctrl`-chorded character becomes `KeyPressed { key:
/// Key::Char(c), .. }`, since a widget's own
/// accelerator/undo-redo matching — see `quadraui`'s own
/// `EditIntent::from_key` — keys off a chord arriving as `RoutedEvent::
/// Key`, never `RoutedEvent::Text`. An un-chorded character becomes
/// `CharTyped(c)` instead, the same split `App::handle_dispatch`'s own
/// `UiEvent::CharTyped` arm draws ("Ctrl-modified characters arrive via
/// KeyPressed; CharTyped is for... printable characters") — the shape a
/// text-editing widget's `RoutedEvent::Text` arm expects.
fn widget_ui_event_from_key(
    key: &str,
    ctrl: bool,
    unicode: Option<char>,
) -> Option<quadraui::UiEvent> {
    use quadraui::{Key, Modifiers, NamedKey, UiEvent};

    let named = match key {
        "Tab" => Some(NamedKey::Tab),
        "BackTab" | "ISO_Left_Tab" => Some(NamedKey::BackTab),
        "Enter" | "Return" => Some(NamedKey::Enter),
        "Escape" => Some(NamedKey::Escape),
        "BackSpace" => Some(NamedKey::Backspace),
        "Delete" => Some(NamedKey::Delete),
        "Insert" => Some(NamedKey::Insert),
        "Home" => Some(NamedKey::Home),
        "End" => Some(NamedKey::End),
        "PageUp" | "Page_Up" => Some(NamedKey::PageUp),
        "PageDown" | "Page_Down" => Some(NamedKey::PageDown),
        "Up" => Some(NamedKey::Up),
        "Down" => Some(NamedKey::Down),
        "Left" => Some(NamedKey::Left),
        "Right" => Some(NamedKey::Right),
        _ => key
            .strip_prefix('F')
            .and_then(|rest| rest.parse::<u8>().ok())
            .map(NamedKey::F),
    };
    let modifiers = Modifiers {
        ctrl,
        ..Default::default()
    };
    if let Some(named) = named {
        return Some(UiEvent::KeyPressed {
            key: Key::Named(named),
            modifiers,
            repeat: false,
        });
    }

    let c = unicode.filter(|c| !c.is_control())?;
    if ctrl {
        Some(UiEvent::KeyPressed {
            key: Key::Char(c),
            modifiers,
            repeat: false,
        })
    } else {
        Some(UiEvent::CharTyped(c))
    }
}

/// Keyboard handling for a `ViewBody::Widget`-kind view: decodes the
/// current widget via `PluginManager::ui_widget` (the same decode
/// [`paint_plugin_view_widget`] runs at paint time), converts the raw key
/// into a [`quadraui::UiEvent::KeyPressed`]/[`quadraui::UiEvent::
/// CharTyped`] via [`widget_ui_event_from_key`], routes it through
/// [`quadraui::compose::routed_event`], and runs the result against the
/// widget's own `DynWidget::handle` — the type-erased half of the same
/// contract every quadraui widget implements, kept kind-agnostic so a new
/// `ui.widget` kind needs no new arm here.
///
/// Widget state is read/written through [`quadraui::with_widget_states`],
/// the same per-thread store [`quadraui::DrawsPrimitives::draw_dyn`]
/// reads from at paint time, so a keystroke's state mutation (e.g. a
/// `Form`'s focused field, a `Switch`'s toggled value) is visible the
/// very next paint with no round trip through this module. The widget is
/// laid out against a fixed [`WIDGET_KEY_LAYOUT_RECT`] rather than its
/// real painted rect — see that constant's doc for why a widget's
/// keyboard handling doesn't need the real one.
///
/// Returns `false` when `name` isn't a `Widget`-kind view, no plugin
/// manager is installed, the widget's id has no retained descriptor
/// (closed, or never built), decoding its kind fails, the key has no
/// `quadraui::UiEvent` translation at all, or the widget's own `handle`
/// answers [`quadraui::Handled::Ignored`] — so an unclaimed key still
/// falls through to the sidebar's/tab's own generic panel chrome
/// bindings (`q`/`Escape` to unfocus, `?` help, …), the same fallback
/// every other body kind's key handling leaves open.
///
/// Every `quadraui::UiEvent` the widget's `handle` answers with
/// ([`quadraui::Handled::Event`]) or emits along the way (via
/// `quadraui::interactive::EventCx::emit`, collected by
/// [`WidgetKeyHost`]) is forwarded through [`Engine::dispatch_ui_event`]
/// — the same `handle:on(...)` bridge a mouse click on this widget
/// already reaches through `handle_plugin_view_ui_event`.
pub(crate) fn handle_plugin_view_widget_key(
    engine: &mut Engine,
    name: &str,
    key: &str,
    ctrl: bool,
    unicode: Option<char>,
) -> bool {
    let Some(ViewBody::Widget { id }) = plugin_view_body(engine, name) else {
        return false;
    };
    let id = id.clone();
    let Some(event) = widget_ui_event_from_key(key, ctrl, unicode) else {
        return false;
    };
    let Some(pm) = engine.plugin_manager.as_ref() else {
        return false;
    };
    let Some((kind, value)) = pm.ui_widget(&id) else {
        return false;
    };
    let Ok(widget) = quadraui::decode_widget(&kind, value) else {
        return false;
    };

    let rect = WIDGET_KEY_LAYOUT_RECT;
    let ctx = quadraui::primitive::LayoutCtx::new(1.0, 1.0, false);
    let layout = widget.layout(&ctx, rect);
    let Some(routed) = quadraui::compose::routed_event(&event, rect, &[]) else {
        return false;
    };

    let widget_id = quadraui::WidgetId::new(id);
    let (handled, emitted) = quadraui::with_widget_states(|states| {
        let state = states.state_for(widget_id, widget.as_ref());
        let mut host = WidgetKeyHost::default();
        let mut cx = quadraui::interactive::EventCx::new(widget_id, &mut host);
        let handled = widget.handle(state, &routed, layout.as_ref(), &mut cx);
        (handled, host.emitted)
    });

    if handled.is_ignored() {
        return false;
    }
    if let quadraui::Handled::Event(ui_event) = handled {
        engine.dispatch_ui_event(&ui_event);
    }
    for ui_event in emitted {
        engine.dispatch_ui_event(&ui_event);
    }
    true
}

// ── Floating views (`location = "float"` / `vimcode.ui.open`'s `placement
// = "float"`) ─────────────────────────────────────────────────────────────
//
// A float is not a window, tab, split or dock slot — it has no `BufferId`/
// `WindowId` of its own and is not a single reusable slot: any number may be
// open at once, each keyed by its own view name, the way
// `Engine::plugin_views_float` stores them. Resolving a declared
// [`crate::core::plugin_ui::PluginViewFloatSpec`] into an actual on-screen
// box, and painting a `ViewBody::Widget`'s content into it, is wired below.

/// Resolve a declared float's [`PluginViewFloatAnchor`] into a quadraui
/// [`quadraui::Anchor`], against the active window's live screen geometry.
///
/// `win_origin`/`cw`/`lh` are the same inputs [`plugin_view_float_measure`]
/// and [`paint_plugin_view_floats`] already take.
fn resolve_plugin_view_float_anchor(
    anchor: &PluginViewFloatAnchor,
    win_origin: Option<(f32, f32)>,
    win_rect: Option<quadraui::Rect>,
    cursor_point: Option<(f32, f32)>,
    cw: f32,
    lh: f32,
) -> quadraui::Anchor {
    match *anchor {
        PluginViewFloatAnchor::Cursor { dx, dy } => {
            let (x, y) = cursor_point.or(win_origin).unwrap_or((0.0, 0.0));
            quadraui::Anchor::at_point(quadraui::Point::new(x + dx as f32 * cw, y + dy as f32 * lh))
        }
        PluginViewFloatAnchor::Cell { row, col } => {
            let (wx, wy) = win_origin.unwrap_or((0.0, 0.0));
            quadraui::Anchor::at_point(quadraui::Point::new(
                wx + col as f32 * cw,
                wy + row as f32 * lh,
            ))
        }
        PluginViewFloatAnchor::WindowEdge { edge } => {
            let rect = win_rect.unwrap_or_default();
            let (edge_rect, side) = match edge {
                PluginViewFloatEdge::Top => (
                    quadraui::Rect::new(rect.x, rect.y, rect.width, 0.0),
                    quadraui::Side::Bottom,
                ),
                PluginViewFloatEdge::Bottom => (
                    quadraui::Rect::new(rect.x, rect.y + rect.height, rect.width, 0.0),
                    quadraui::Side::Top,
                ),
                PluginViewFloatEdge::Left => (
                    quadraui::Rect::new(rect.x, rect.y, 0.0, rect.height),
                    quadraui::Side::Right,
                ),
                PluginViewFloatEdge::Right => (
                    quadraui::Rect::new(rect.x + rect.width, rect.y, 0.0, rect.height),
                    quadraui::Side::Left,
                ),
            };
            quadraui::Anchor::new(edge_rect, side)
        }
    }
}

/// `name`'s float box size: a flat 6-row default — no `ViewBody::Widget`
/// has a declared size hint in the Lua API yet. `+2` budgets the border
/// rows [`quadraui::Float::layout`] insets for, matching
/// `examples/common/float_app.rs`'s own `N content lines + 2 border rows`
/// convention.
fn plugin_view_float_measure(cw: f32, lh: f32) -> quadraui::FloatMeasure {
    let rows = 6;
    let width = (30.0 * cw).round();
    let height = ((rows as f32) + 2.0) * lh;
    quadraui::FloatMeasure::new(width, height)
}

/// Paint `name`'s own content into `content_bounds` —
/// [`quadraui::FloatLayout::content_bounds`], after the caller has already
/// painted the float's chrome via the `Float` widget. Only a
/// `ViewBody::Widget` paints anything; every `self.plugin_views` entry is
/// one in practice (see [`plugin_view_body`]'s doc), so this is a no-op
/// only for a view that is somehow still unset.
fn paint_plugin_view_float_content(
    engine: &Engine,
    name: &str,
    content_bounds: quadraui::Rect,
    backend: &mut dyn quadraui::Backend,
) {
    if matches!(
        plugin_view_body(engine, name),
        Some(ViewBody::Widget { .. })
    ) {
        paint_plugin_view_widget(engine, name, content_bounds, backend);
    }
}

/// The active window's live screen geometry, in the caller's native units
/// — everything [`resolve_plugin_view_float_anchor`] needs, bundled so
/// [`paint_plugin_view_floats`] takes one argument for it instead of five.
/// Mirrors `render::PopupAnchor`'s own "bundle the caller's resolved
/// geometry, don't make the callee re-derive it" shape.
pub struct PluginViewFloatGeometry {
    /// The active window's own top-left, in the caller's unit scale —
    /// `None` when there's no active window.
    pub win_origin: Option<(f32, f32)>,
    /// The active window's whole content rect — `None` alongside
    /// `win_origin`.
    pub win_rect: Option<quadraui::Rect>,
    /// The active window's cursor cell — the same point
    /// `render::editor_popup_anchors` resolves for the completion popup.
    pub cursor_point: Option<(f32, f32)>,
    pub cw: f32,
    pub lh: f32,
}

/// Reconcile every open `vimcode.ui.open(tree, {placement = "float"})`
/// view's `quadraui::ModalStack` entry and paint it, for one frame.
///
/// Called unconditionally, once per frame, from the shared `src/app/`
/// layer — never gated behind "is any float open", so a float that closed
/// this frame still gets popped. `geometry` is the active window's live
/// geometry; `viewport` is the whole screen box [`quadraui::Float::layout`]
/// clamps into, matching `examples/common/float_app.rs`'s own floats.
///
/// A float's `ModalStack` entry is popped the frame it disappears from
/// `Engine::plugin_views_float` (an open/close transition), by diffing the
/// stack's own [`plugin_view_float_widget_id`]-prefixed entries against
/// the map rather than caching an "already open" name set separately on
/// `App`. Every *currently* open float is (re-)pushed every frame — safe
/// because `ModalStack::push_float` dedupes on id, the same "push every
/// frame it's open is safe" convention `App::reconcile_editor_hover_modal`
/// already relies on — so a moving cursor-anchored float's registered
/// bounds never drift from what this call paints.
pub fn paint_plugin_view_floats(
    engine: &Engine,
    backend: &mut dyn quadraui::Backend,
    viewport: quadraui::Rect,
    geometry: &PluginViewFloatGeometry,
) {
    let stack_rc = backend.modal_stack_handle();
    {
        let mut stack = stack_rc.borrow_mut();
        let stale: Vec<quadraui::WidgetId> = stack
            .iter_top_down()
            .map(|e| e.id)
            .filter(|id| {
                plugin_view_float_name_from_widget_id(id)
                    .map(|name| !engine.plugin_views_float.contains_key(name))
                    .unwrap_or(false)
            })
            .collect();
        for id in stale {
            stack.pop(&id);
        }
    }

    // Deterministic paint/z-order across runs: `HashMap` iteration order
    // is not stable, and two floats could legitimately overlap.
    let mut names: Vec<&String> = engine.plugin_views_float.keys().collect();
    names.sort();

    for name in names {
        let Some(spec) = engine.plugin_views_float.get(name.as_str()) else {
            continue;
        };
        let anchor = resolve_plugin_view_float_anchor(
            &spec.anchor,
            geometry.win_origin,
            geometry.win_rect,
            geometry.cursor_point,
            geometry.cw,
            geometry.lh,
        );
        let mut float = quadraui::Float::new(plugin_view_float_widget_id(name), anchor);
        float.focusable = spec.focusable;
        float.border = spec.border;
        let measure = plugin_view_float_measure(geometry.cw, geometry.lh);
        let layout = float.layout(viewport, measure);
        stack_rc.borrow_mut().push_float(&float, layout.bounds);
        let _ = draw_widget_plain(backend, layout.bounds, &float);
        paint_plugin_view_float_content(engine, name, layout.content_bounds, backend);
    }
}
