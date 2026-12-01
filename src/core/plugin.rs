//! Lua plugin system for VimCode.
//!
//! Plugins are `.lua` files (or directories with `init.lua`) placed in
//! `~/.config/vimcode/plugins/`. They are loaded in alphabetical order at
//! startup and have access to the `vimcode.*` Lua API.
//!
//! The plugin system is intentionally unrestricted (Neovim-style): plugins have
//! full access to file I/O, OS processes, and the network. Users are
//! responsible for trusting the plugins they install.
//!
//! # Two API tiers: legacy queued (`vimcode.buf.*`) vs immediate (`vimcode.buffer.*`)
//!
//! There are two ways for Lua to touch the editor, and they differ in *when*
//! the edit lands:
//!
//! * **Legacy, queued — `vimcode.buf.*`, `vimcode.opt.*`, …** Reads come from
//!   a snapshot taken *before* the callback ran ([`PluginCallContext`]); writes
//!   are appended to `Vec`s on that context and replayed by
//!   `Engine::apply_plugin_ctx` *after* the callback returns. Read-after-write
//!   inside one callback therefore sees the *old* text. This behaviour is
//!   relied on by shipped extensions and is preserved exactly.
//! * **Immediate — `vimcode.buffer.*`, `vimcode.window.*`.** These reach a live
//!   `&mut Engine` and take effect at call time, so a `set_lines` followed by a
//!   `get_lines` in the same callback reads back what was just written, and a
//!   buffer other than the active one can be targeted by handle.
//!
//! **Mixing the two in one callback:** every immediate call has already been
//! applied by the time the callback returns, and the queued calls are applied
//! afterwards — so a queued write always lands *after* (and therefore wins
//! over) an immediate write to the same lines, no matter the order the Lua
//! source called them in.
//!
//! ## Handles
//!
//! Buffers and windows are plain integers (`BufferId` / `WindowId`), with `0`
//! meaning "current". Real ids always start at 1, so `0` is never ambiguous.
//!
//! ## Line and cursor conventions (immediate API)
//!
//! * `get_lines(buf, start, end)` / `set_lines(buf, start, end, lines)` are
//!   **0-indexed with an exclusive end**, and a negative index counts back from
//!   the end of the buffer — the same convention as the legacy
//!   `vimcode.buf.get_lines` / `set_lines`.
//! * `get_lines` returns lines **without their trailing newline**. (The legacy
//!   `vimcode.buf.get_lines` passes ropey's `Rope::line()` straight through, so
//!   its strings *do* include the terminator. That difference is deliberate;
//!   the legacy behaviour is frozen for back-compat.)
//! * `line_count(buf)` counts **logical** lines: a buffer ending in a newline
//!   does *not* report ropey's phantom trailing empty line, so
//!   `set_lines(b, 0, line_count(b), get_lines(b, 0, line_count(b)))` is a
//!   round-trip. (Legacy `vimcode.buf.line_count()` returns the raw
//!   `Rope::len_lines()` and so is one larger on such buffers; also frozen.)
//! * Every line written by `set_lines` is newline-terminated, matching the
//!   queued replay path.
//! * Cursors are `{line, col}` **1-indexed**, matching `vimcode.buf.cursor()`.
//!   `window.get_cursor` returns a table carrying both named (`line`, `col`)
//!   and positional (`[1]`, `[2]`) fields, and `window.set_cursor` accepts
//!   either shape.

use mlua::prelude::*;
use quadraui_lua::{LuaUi, LuaUiHost};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::buffer::{DecorOpts, HlGroupDef, VirtTextChunk, VirtTextPos};
use super::engine::{
    expand_leader_tokens, parse_key_sequence, Engine, PluginDialogKind, UserKeymap,
    UserKeymapAction,
};
use super::extensions::ExtensionManifest;
use super::window::SplitDirection;

/// A request from Lua to open a scratch buffer with content.
pub struct ScratchBufferRequest {
    pub name: String,
    pub content: String,
    pub read_only: bool,
    pub filetype: Option<String>,
    /// None = current window, "vertical" or "horizontal" split.
    pub split: Option<String>,
}

/// A request from Lua to run a shell command in a background thread.
pub struct AsyncShellRequest {
    pub command: String,
    pub callback_event: String,
    pub stdin: Option<String>,
    pub cwd: Option<PathBuf>,
}

use super::git;

// ─── Live engine access for the immediate API ────────────────────────────────

thread_local! {
    /// The engine currently loaned to Lua, or null when no plugin dispatch is
    /// in flight. Thread-local because `mlua::Lua` is `!Send`: every callback
    /// runs on the thread that owns the `PluginManager`, which is the thread
    /// that owns the `Engine`.
    static LIVE_ENGINE: Cell<*mut Engine> = const { Cell::new(std::ptr::null_mut()) };
    /// Set while a `&mut Engine` reborrow of [`LIVE_ENGINE`] is live, so a
    /// nested reborrow can be refused instead of aliasing.
    static ENGINE_BORROWED: Cell<bool> = const { Cell::new(false) };
}

/// RAII loan of `&mut Engine` into the Lua state for the duration of one
/// plugin dispatch.
///
/// # Why a guarded raw pointer and not `Lua::scope`
///
/// A Lua function stored and invoked later (in a table or registry, fired
/// from a subsequent event) needs the immediate API: that is the shape of
/// a timer callback and a UI widget event handler. `Lua::scope` cannot
/// express that: everything it creates is non-`'static` and may not escape
/// the scope, so a callback stored at load time could not be handed a
/// scoped buffer/window object, and a scoped *function* cannot be put in
/// the registry at all. Integer handles plus a pointer parked outside the
/// Lua value graph have no lifetime relationship to the Lua values that
/// use them, so "stored at load, invoked much later" needs no special
/// support: whatever dispatch is in flight installs the loan, and every
/// Lua function reached from it — however it was reached — sees it.
///
/// # Borrow discipline (asserted, not assumed)
///
/// 1. `EngineLoan` borrows the `Engine` for the loan's whole lifetime, so
///    the caller cannot touch `self` while Lua may be mutating through
///    the pointer.
/// 2. Reborrows are short: [`with_live_engine`] hands `&mut Engine` to
///    exactly one closure and drops it before returning to Lua.
/// 3. While a reborrow is live, `ENGINE_BORROWED` is set and a nested
///    [`with_live_engine`] returns `None` (debug builds assert) rather
///    than creating a second `&mut`.
/// 4. Nested *dispatch* — Lua → engine edit → event → Lua — cannot happen
///    at all: `Engine::plugin_event` defers a nested event onto a queue
///    instead of re-entering Lua (see `Engine::plugin_dispatch_depth`).
/// 5. Loans nest lexically (`prev` is restored on drop), so an engine that
///    somehow dispatches from inside a dispatch still restores the outer
///    pointer rather than clearing it.
pub(crate) struct EngineLoan<'a> {
    prev: *mut Engine,
    /// Holds the `&mut Engine` borrow for the loan's lifetime (rule 1).
    _borrow: PhantomData<&'a mut Engine>,
}

impl<'a> EngineLoan<'a> {
    pub(crate) fn new(engine: &'a mut Engine) -> Self {
        let ptr: *mut Engine = engine;
        let prev = LIVE_ENGINE.with(|c| c.replace(ptr));
        Self {
            prev,
            _borrow: PhantomData,
        }
    }
}

impl Drop for EngineLoan<'_> {
    fn drop(&mut self) {
        LIVE_ENGINE.with(|c| c.set(self.prev));
    }
}

/// Run `f` against the engine currently loaned to Lua.
///
/// Returns `None` when there is no live engine (the immediate API was called
/// outside any plugin dispatch) or when a reborrow is already live.
pub(crate) fn with_live_engine<R>(f: impl FnOnce(&mut Engine) -> R) -> Option<R> {
    let ptr = LIVE_ENGINE.with(|c| c.get());
    if ptr.is_null() {
        return None;
    }
    if ENGINE_BORROWED.with(|b| b.replace(true)) {
        debug_assert!(
            false,
            "vimcode immediate API re-entered while the engine was already \
             borrowed — see EngineLoan's borrow discipline"
        );
        return None;
    }
    /// Clears the borrow flag even if `f` panics (a Lua error unwinds through
    /// here), so one failed call cannot wedge the API for the whole session.
    struct ClearOnDrop;
    impl Drop for ClearOnDrop {
        fn drop(&mut self) {
            ENGINE_BORROWED.with(|b| b.set(false));
        }
    }
    let _clear = ClearOnDrop;
    // SAFETY: `ptr` came from `EngineLoan::new(&mut Engine)`, whose lifetime
    // holds that borrow open; the loan is still on the stack (it is what put a
    // non-null pointer here, and it nulls/restores the slot on drop), so the
    // `Engine` is alive and not otherwise aliased. `ENGINE_BORROWED` above
    // guarantees this is the only live reborrow, and the thread-local keeps
    // this the same thread that created the loan.
    let engine: &mut Engine = unsafe { &mut *ptr };
    Some(f(engine))
}

/// [`with_live_engine`], but surfacing the "no live engine" case to Lua as a
/// runtime error rather than a silent `nil`.
fn live_engine<R>(what: &str, f: impl FnOnce(&mut Engine) -> R) -> LuaResult<R> {
    with_live_engine(f).ok_or_else(|| {
        LuaError::RuntimeError(format!(
            "{what}: no live editor — the immediate vimcode.buffer/vimcode.window \
             API is only available while a vimcode callback is running"
        ))
    })
}

// ─── Lua → plugin_ui vocabulary ──────────────────────────────────────────────

/// Parse a `variant = "primary"|"secondary"|"icon"|"danger"|"warning"` Lua
/// key into a [`crate::core::plugin_ui::ViewButtonVariant`]. `None` when the
/// key is absent. An unrecognised string is a loud Lua error naming the key,
/// the same convention `vimcode.ui.toast`'s `severity` string uses.
fn lua_button_variant(
    row: &LuaTable,
    key: &str,
    context: &str,
) -> LuaResult<Option<crate::core::plugin_ui::ViewButtonVariant>> {
    use crate::core::plugin_ui::ViewButtonVariant;
    let Some(raw) = row.get::<_, Option<String>>(key)? else {
        return Ok(None);
    };
    match raw.as_str() {
        "primary" => Ok(Some(ViewButtonVariant::Primary)),
        "secondary" => Ok(Some(ViewButtonVariant::Secondary)),
        "icon" => Ok(Some(ViewButtonVariant::Icon)),
        "danger" => Ok(Some(ViewButtonVariant::Danger)),
        "warning" => Ok(Some(ViewButtonVariant::Warning)),
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unsupported `{key}` {other:?} (expected \"primary\", \"secondary\", \
             \"icon\", \"danger\" or \"warning\")"
        ))),
    }
}

/// Parse an `icon = "<codicon-name>"` Lua key, validating it against
/// quadraui's bundled codicon table via `quadraui::Icon::codicon` (see that
/// constructor's own doc for the full name list — the same table every
/// other icon-bearing `vimcode.ui` API would reuse). `None` when the key is
/// absent or empty; an unrecognised name is a loud Lua error naming the key,
/// stored as the bare name — `render::plugin_view_to_form` re-resolves it to
/// a real `quadraui::Icon` at translation time rather than this module
/// carrying a quadraui type across the plugin ABI boundary.
fn lua_codicon_name(row: &LuaTable, key: &str, context: &str) -> LuaResult<Option<String>> {
    let Some(raw) = row
        .get::<_, Option<String>>(key)?
        .filter(|s: &String| !s.is_empty())
    else {
        return Ok(None);
    };
    // A single Unicode scalar (e.g. `"⟳"`, `"+"`) is the legacy literal-glyph
    // shape `toolbar.buttons[].icon` accepted before this vocabulary existed
    // (see `vimcode.panel.register`'s own toolbar docs) — `resolve_view_icon`
    // already paints an unresolved name verbatim via `Icon::new(name, name)`,
    // so accept it unvalidated rather than breaking an existing plugin's
    // toolbar. Only a multi-character name is held to the codicon table:
    // that shape is reachable only by asking for a *named* icon, so an
    // unrecognised one is almost certainly a typo worth a loud error.
    if raw.chars().count() == 1 {
        return Ok(Some(raw));
    }
    if quadraui::Icon::codicon(&raw, "").is_none() {
        return Err(LuaError::RuntimeError(format!(
            "{context}: unknown codicon name {raw:?} for `{key}`"
        )));
    }
    Ok(Some(raw))
}

/// Parse a `label_position = "left"|"top"|"inline"|"hidden"` Lua key into a
/// [`crate::core::plugin_ui::ViewLabelPosition`]. `None` when the key is
/// absent. An unrecognised string is a loud Lua error naming the key, the
/// same convention [`lua_button_variant`] uses.
fn lua_label_position(
    row: &LuaTable,
    key: &str,
    context: &str,
) -> LuaResult<Option<crate::core::plugin_ui::ViewLabelPosition>> {
    use crate::core::plugin_ui::ViewLabelPosition;
    let Some(raw) = row.get::<_, Option<String>>(key)? else {
        return Ok(None);
    };
    match raw.as_str() {
        "left" => Ok(Some(ViewLabelPosition::Left)),
        "top" => Ok(Some(ViewLabelPosition::Top)),
        "inline" => Ok(Some(ViewLabelPosition::Inline)),
        "hidden" => Ok(Some(ViewLabelPosition::Hidden)),
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unsupported `{key}` {other:?} (expected \"left\", \"top\", \
             \"inline\" or \"hidden\")"
        ))),
    }
}

/// Parse a `label_align = "start"|"center"|"end"` Lua key into a
/// [`crate::core::plugin_ui::ViewLabelAlign`]. `None` when the key is
/// absent. An unrecognised string is a loud Lua error naming the key.
fn lua_label_align(
    row: &LuaTable,
    key: &str,
    context: &str,
) -> LuaResult<Option<crate::core::plugin_ui::ViewLabelAlign>> {
    use crate::core::plugin_ui::ViewLabelAlign;
    let Some(raw) = row.get::<_, Option<String>>(key)? else {
        return Ok(None);
    };
    match raw.as_str() {
        "start" => Ok(Some(ViewLabelAlign::Start)),
        "center" => Ok(Some(ViewLabelAlign::Center)),
        "end" => Ok(Some(ViewLabelAlign::End)),
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unsupported `{key}` {other:?} (expected \"start\", \"center\" or \"end\")"
        ))),
    }
}

/// Parse a `control_width = "fill"|"content"|{ fixed = n }` Lua key into a
/// [`crate::core::plugin_ui::ViewControlWidth`]. `None` when the key is
/// absent. An unrecognised string, or a table missing a numeric `fixed`
/// key, is a loud Lua error naming the key.
fn lua_control_width(
    row: &LuaTable,
    key: &str,
    context: &str,
) -> LuaResult<Option<crate::core::plugin_ui::ViewControlWidth>> {
    use crate::core::plugin_ui::ViewControlWidth;
    let value: LuaValue = match row.get(key) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    match value {
        LuaValue::Nil => Ok(None),
        LuaValue::String(s) => match s.to_str()? {
            "fill" => Ok(Some(ViewControlWidth::Fill)),
            "content" => Ok(Some(ViewControlWidth::Content)),
            other => Err(LuaError::RuntimeError(format!(
                "{context}: unsupported `{key}` {other:?} (expected \"fill\", \"content\" \
                 or {{ fixed = n }})"
            ))),
        },
        LuaValue::Table(t) => {
            let fixed: f64 = t.get("fixed").map_err(|_| {
                LuaError::RuntimeError(format!(
                    "{context}: `{key}` table requires a numeric `fixed` key"
                ))
            })?;
            Ok(Some(ViewControlWidth::Fixed(fixed as f32)))
        }
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unsupported `{key}` value {other:?} (expected \"fill\", \"content\" \
             or {{ fixed = n }})"
        ))),
    }
}

/// Parse a `location = "float"` call's required `anchor` key into a
/// [`crate::core::plugin_ui::PluginViewFloatAnchor`]. `anchor` is itself a
/// table: `{type = "cursor", dx = n, dy = n}` (both default `0`), `{type =
/// "cell", row = n, col = n}`, or `{type = "window_edge", edge = "top" |
/// "bottom" | "left" | "right"}`. A missing `anchor`, a missing/unrecognised
/// `type`, or a type missing its own required keys, is a loud Lua error
/// naming the key, matching `register_view`'s "fail loudly at the Lua/Rust
/// boundary" convention.
fn lua_float_anchor(
    opts: &LuaTable,
    context: &str,
) -> LuaResult<crate::core::plugin_ui::PluginViewFloatAnchor> {
    use crate::core::plugin_ui::{PluginViewFloatAnchor, PluginViewFloatEdge};
    let anchor: LuaTable = opts.get("anchor").map_err(|_| {
        LuaError::RuntimeError(format!(
            "{context}: `anchor` is required for location \"float\" (a table with a \
             `type` of \"cursor\", \"cell\" or \"window_edge\")"
        ))
    })?;
    let kind: String = anchor.get("type").map_err(|_| {
        LuaError::RuntimeError(format!(
            "{context}: `anchor` table requires a string `type` key (\"cursor\", \
             \"cell\" or \"window_edge\")"
        ))
    })?;
    match kind.as_str() {
        "cursor" => {
            let dx: i64 = anchor.get("dx").unwrap_or(0);
            let dy: i64 = anchor.get("dy").unwrap_or(0);
            Ok(PluginViewFloatAnchor::Cursor {
                dx: dx as i32,
                dy: dy as i32,
            })
        }
        "cell" => {
            let row: i64 = anchor.get("row").map_err(|_| {
                LuaError::RuntimeError(format!(
                    "{context}: anchor type \"cell\" requires numeric `row` and `col` keys"
                ))
            })?;
            let col: i64 = anchor.get("col").map_err(|_| {
                LuaError::RuntimeError(format!(
                    "{context}: anchor type \"cell\" requires numeric `row` and `col` keys"
                ))
            })?;
            Ok(PluginViewFloatAnchor::Cell {
                row: row.max(0) as u32,
                col: col.max(0) as u32,
            })
        }
        "window_edge" => {
            let edge: String = anchor.get("edge").map_err(|_| {
                LuaError::RuntimeError(format!(
                    "{context}: anchor type \"window_edge\" requires an `edge` key \
                     (\"top\", \"bottom\", \"left\" or \"right\")"
                ))
            })?;
            let edge = match edge.as_str() {
                "top" => PluginViewFloatEdge::Top,
                "bottom" => PluginViewFloatEdge::Bottom,
                "left" => PluginViewFloatEdge::Left,
                "right" => PluginViewFloatEdge::Right,
                other => {
                    return Err(LuaError::RuntimeError(format!(
                        "{context}: unsupported anchor `edge` {other:?} (expected \"top\", \
                         \"bottom\", \"left\" or \"right\")"
                    )));
                }
            };
            Ok(PluginViewFloatAnchor::WindowEdge { edge })
        }
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unsupported anchor `type` {other:?} (expected \"cursor\", \"cell\" \
             or \"window_edge\")"
        ))),
    }
}

/// Parse a `location = "float"` call's full `opts` table into a
/// [`crate::core::plugin_ui::PluginViewFloatSpec`]: the required `anchor`
/// (see [`lua_float_anchor`]) plus optional `focusable`/`border`/`bg`
/// booleans, defaulting to
/// [`crate::core::plugin_ui::PluginViewFloatSpec::new`]'s own defaults when
/// omitted.
fn lua_float_spec(
    opts: &LuaTable,
    context: &str,
) -> LuaResult<crate::core::plugin_ui::PluginViewFloatSpec> {
    let anchor = lua_float_anchor(opts, context)?;
    let mut spec = crate::core::plugin_ui::PluginViewFloatSpec::new(anchor);
    if let Some(focusable) = opts.get::<_, Option<bool>>("focusable")? {
        spec.focusable = focusable;
    }
    if let Some(border) = opts.get::<_, Option<bool>>("border")? {
        spec.border = border;
    }
    if let Some(bg) = opts.get::<_, Option<bool>>("bg")? {
        spec.bg = bg;
    }
    Ok(spec)
}

/// Resolve `vimcode.ui.open(tree, opts)`'s `tree` argument to the
/// `quadraui::WidgetId` string it names: a plain string is taken as the
/// id directly, and a `ui.widget(kind, props)`-returned handle is asked
/// for its own id via its `id()` method (that type is private to
/// `quadraui_lua`, so this crate can only reach it the same way Lua
/// itself would — `tree:id()` — rather than downcasting). Anything else
/// (including a `ui.tree(...)`-built container table, which has no
/// `id()` method at all) is a loud Lua error naming what was actually
/// passed, not a silent `nil`.
fn widget_tree_id_from_lua(value: &LuaValue, context: &str) -> LuaResult<String> {
    match value {
        LuaValue::String(s) => Ok(s.to_str()?.to_string()),
        LuaValue::UserData(ud) => ud.call_method::<_, String>("id", ()),
        other => Err(LuaError::RuntimeError(format!(
            "{context}: expected the widget handle `ui.widget(...)` returned (or its id \
             string), got a {}",
            other.type_name()
        ))),
    }
}

/// Process-wide id source for a `vimcode.ui.open` view's synthetic
/// `Engine::plugin_views` name — see [`next_completion_source_id`]'s doc
/// for why this is a free-standing atomic rather than a `PluginManager`
/// counter: `vimcode.ui.open` is immediate-API-only (`live_engine`), so
/// in practice a `&PluginManager` always exists by the time this runs,
/// but there is no harm in the same simple, load-time-safe pattern.
static NEXT_UI_VIEW_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A `vimcode.ui.open` view's synthetic `Engine::plugin_views` name.
/// Prefixed so it can never collide with a `vimcode.ui.register_view`
/// name a plugin author would actually choose (a short, readable
/// identifier) — `Engine::is_plugin_view`/`close_plugin_view` treat
/// either kind of name identically, so the two must never be mistaken
/// for one another.
fn next_ui_view_name() -> String {
    let n = NEXT_UI_VIEW_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("__vimcode_ui_open_view_{n}")
}

/// Build the handle `vimcode.ui.open` returns: `name` plus the two
/// methods a v3 placed view supports — mirrors [`make_picker_handle`]'s
/// "a plain table, not a `UserData`" shape.
fn make_ui_view_handle(lua: &Lua, name: String) -> LuaResult<LuaTable<'_>> {
    let handle = lua.create_table()?;
    handle.set("name", name.clone())?;
    handle.set(
        "update",
        lua.create_function({
            let name = name.clone();
            move |_, (_self, tree): (LuaValue, LuaValue)| {
                let context = "vimcode.ui.open(view):update";
                let widget_id = widget_tree_id_from_lua(&tree, context)?;
                let name = name.clone();
                live_engine(context, move |e| e.update_plugin_ui_view(&name, widget_id))
            }
        })?,
    )?;
    handle.set(
        "close",
        lua.create_function({
            let name = name.clone();
            move |_, _self: LuaValue| {
                let name = name.clone();
                live_engine("vimcode.ui.open(view):close", move |e| {
                    e.close_plugin_ui_view(&name)
                })
            }
        })?,
    )?;
    Ok(handle)
}

/// Parse the table a view's `render()` returned into a
/// [`crate::core::plugin_ui::PluginView`].
///
/// Hand-written rather than derived through `mlua`'s serde bridge on purpose:
/// the errors are the ones a plugin author needs ("field 3: unknown type
/// \"buton\"") and the parse cannot be perturbed by an `mlua` feature flag.
/// The accepted vocabulary is still pinned to the serde tags — every `type`
/// string below is a [`crate::core::plugin_ui::ViewFieldKind::type_name`].
fn lua_table_to_view(tbl: &LuaTable) -> LuaResult<crate::core::plugin_ui::PluginView> {
    use crate::core::plugin_ui::{PluginView, VIEW_SCHEMA_VERSION};

    let schema_version: u32 = tbl.get("schema_version").unwrap_or(VIEW_SCHEMA_VERSION);
    if schema_version > VIEW_SCHEMA_VERSION {
        return Err(LuaError::RuntimeError(format!(
            "view declares schema_version {schema_version}, but this vimcode \
             understands at most {VIEW_SCHEMA_VERSION}"
        )));
    }
    let id: String = tbl.get("id").unwrap_or_default();

    // Form-wide layout knobs, parsed on the render's top-level table.
    // `None` for every one of these leaves `plugin_view_to_form` building a
    // `quadraui::Form` with its own defaults — byte-for-byte today's
    // behaviour for a view that declares none of them.
    let label_position = lua_label_position(tbl, "label_position", "view")?;
    let label_align = lua_label_align(tbl, "label_align", "view")?;
    let label_width: Option<f32> = tbl.get::<_, Option<f64>>("label_width")?.map(|w| w as f32);
    let control_width = lua_control_width(tbl, "control_width", "view")?;
    let min_control_width: Option<f32> = tbl
        .get::<_, Option<f64>>("min_control_width")?
        .map(|w| w as f32);

    // A `kind = "row"/"column"` table is a layout container, not a
    // `ViewBody` widget — flatten it into the same flat `fields` shape a
    // plain `fields` list would have produced (see `plugin_ui`'s
    // "Layout containers" doc) and return early, before the `ViewBody`
    // branch below gets a look at `kind` at all.
    if let Ok(kind) = tbl.get::<_, String>("kind") {
        if kind == "row" || kind == "column" {
            let fields = lua_table_to_view_container(tbl, &kind, "view")?;
            return Ok(PluginView {
                id,
                schema_version,
                fields,
                body: None,
                label_position,
                label_align,
                label_width,
                control_width,
                min_control_width,
            });
        }
    }

    // A `kind = "list"/"tree"/"table"/"text_view"/"chart"/"message_list"/
    // "image"` table is a single `ViewBody` widget, not a field stack —
    // parse it and return early,
    // exactly the "one sibling translation per kind" the issue asks for,
    // kept out of the `fields` loop below rather than interleaved with it.
    if let Ok(kind) = tbl.get::<_, String>("kind") {
        let body = lua_table_to_view_body(&kind, tbl)?;
        return Ok(PluginView {
            id,
            schema_version,
            fields: Vec::new(),
            body: Some(body),
            label_position,
            label_align,
            label_width,
            control_width,
            min_control_width,
        });
    }

    let mut fields = Vec::new();
    if let Ok(fields_tbl) = tbl.get::<_, LuaTable>("fields") {
        for (idx, row) in fields_tbl.sequence_values::<LuaTable>().enumerate() {
            let row = row?;
            fields.push(lua_table_to_view_field(&row, idx)?);
        }
    }

    Ok(PluginView {
        id,
        schema_version,
        fields,
        body: None,
        label_position,
        label_align,
        label_width,
        control_width,
        min_control_width,
    })
}

/// Parse one `fields[i]` row table — the same table shape whether it comes
/// from a flat `fields` list or from a `{ kind = "row"/"column", children =
/// {...} }` container's `children[i]` — into a [`ViewField`]. `idx` is the
/// row's position within whichever list it came from, used only for error
/// messages ("view field 3 (id ...): ...").
///
/// Sibling of [`lua_table_to_view_container`] (container children recurse
/// through this same function for their leaf rows) and of
/// [`lua_table_to_view_body`] (a sibling translation for the unrelated
/// single-widget `ViewBody` shape) — extracted out of [`lua_table_to_view`]'s
/// own loop so both call sites share one parse, not two that could drift.
fn lua_table_to_view_field(
    row: &LuaTable,
    idx: usize,
) -> LuaResult<crate::core::plugin_ui::ViewField> {
    use crate::core::plugin_ui::{ViewButton, ViewField, ViewFieldKind, ViewToggle};

    let type_name: String = row.get("type").unwrap_or_else(|_| "label".to_string());
    let field_id: String = row.get("id").unwrap_or_default();
    let label: String = row.get("label").unwrap_or_default();
    let hint: String = row.get("hint").unwrap_or_default();
    let disabled: bool = row.get("disabled").unwrap_or(false);
    // Per-field layout knob overrides — see the form-wide parse
    // above for what each one means. `None` defers to the
    // form-wide default (or quadraui's own, if that is also
    // unset), exactly as before these keys existed.
    let field_ctx = format!("view field {} (id {field_id:?})", idx + 1);
    let field_label_position = lua_label_position(row, "label_position", &field_ctx)?;
    let field_label_align = lua_label_align(row, "label_align", &field_ctx)?;
    let field_label_width: Option<f32> =
        row.get::<_, Option<f64>>("label_width")?.map(|w| w as f32);
    let field_control_width = lua_control_width(row, "control_width", &field_ctx)?;
    let field_min_control_width: Option<f32> = row
        .get::<_, Option<f64>>("min_control_width")?
        .map(|w| w as f32);
    let error: Option<String> = row.get::<_, String>("error").ok().filter(|s| !s.is_empty());
    let warning: Option<String> = row
        .get::<_, String>("warning")
        .ok()
        .filter(|s| !s.is_empty());
    let value_str = |key: &str| -> String { row.get::<_, String>(key).unwrap_or_default() };
    let options = |key: &str| -> Vec<String> {
        row.get::<_, LuaTable>(key)
            .map(|t| t.sequence_values::<String>().flatten().collect())
            .unwrap_or_default()
    };
    // `selected` is 0-based, matching the Rust/JSON shape. Lua's
    // 1-based array convention applies to the `options` table itself,
    // not to an index the plugin stores as data.
    let selected: usize = row.get("selected").unwrap_or(0);

    let kind = match type_name.as_str() {
        "label" => ViewFieldKind::Label,
        "text" => ViewFieldKind::Text {
            value: value_str("value"),
            placeholder: value_str("placeholder"),
        },
        "password" => ViewFieldKind::Password {
            value: value_str("value"),
            placeholder: value_str("placeholder"),
        },
        "text_area" => ViewFieldKind::TextArea {
            value: value_str("value"),
            placeholder: value_str("placeholder"),
            rows: row.get("rows").unwrap_or(3),
        },
        "toggle" => ViewFieldKind::Toggle {
            value: row.get("value").unwrap_or(false),
        },
        "button" => {
            let ctx = format!("view field {} (id {field_id:?})", idx + 1);
            ViewFieldKind::Button {
                variant: lua_button_variant(row, "variant", &ctx)?,
                icon: lua_codicon_name(row, "icon", &ctx)?,
                tooltip: row
                    .get::<_, Option<String>>("tooltip")?
                    .filter(|s| !s.is_empty()),
            }
        }
        "read_only" => ViewFieldKind::ReadOnly {
            value: value_str("value"),
        },
        "dropdown" => ViewFieldKind::Dropdown {
            options: options("options"),
            selected,
        },
        "combo_box" => ViewFieldKind::ComboBox {
            options: options("options"),
            value: value_str("value"),
            placeholder: value_str("placeholder"),
        },
        "segmented" => ViewFieldKind::Segmented {
            options: options("options"),
            selected,
        },
        "radio_group" => ViewFieldKind::RadioGroup {
            options: options("options"),
            selected,
        },
        "buttons" => {
            let mut buttons = Vec::new();
            if let Ok(t) = row.get::<_, LuaTable>("buttons") {
                for (bidx, b) in t.sequence_values::<LuaTable>().flatten().enumerate() {
                    let ctx = format!(
                        "view field {} (id {field_id:?}): buttons[{}]",
                        idx + 1,
                        bidx + 1
                    );
                    buttons.push(ViewButton {
                        id: b.get("id").unwrap_or_default(),
                        label: b.get("label").unwrap_or_default(),
                        disabled: b.get("disabled").unwrap_or(false),
                        variant: lua_button_variant(&b, "variant", &ctx)?,
                        icon: lua_codicon_name(&b, "icon", &ctx)?,
                        tooltip: b
                            .get::<_, Option<String>>("tooltip")?
                            .filter(|s| !s.is_empty()),
                    });
                }
            }
            ViewFieldKind::Buttons { buttons }
        }
        "toggles" => {
            let mut toggles = Vec::new();
            if let Ok(t) = row.get::<_, LuaTable>("toggles") {
                for b in t.sequence_values::<LuaTable>().flatten() {
                    toggles.push(ViewToggle {
                        id: b.get("id").unwrap_or_default(),
                        label: b.get("label").unwrap_or_default(),
                        value: b.get("value").unwrap_or(false),
                    });
                }
            }
            ViewFieldKind::Toggles { toggles }
        }
        "date" => ViewFieldKind::Date {
            value: value_str("value"),
        },
        "slider" => {
            // `value`/`min`/`max` are required on the `ViewFieldKind::Slider`
            // wire shape (only `step` carries a serde default) — reject a
            // missing one here the same way an unknown `type` is rejected
            // below, rather than silently snapping it to some default that
            // then disagrees with the field's own declared range.
            let require_f32 = |key: &str| -> LuaResult<f32> {
                row.get::<_, f64>(key).map(|v| v as f32).map_err(|_| {
                    LuaError::RuntimeError(format!(
                        "view field {} (id {field_id:?}): slider requires a numeric `{key}`",
                        idx + 1
                    ))
                })
            };
            ViewFieldKind::Slider {
                value: require_f32("value")?,
                min: require_f32("min")?,
                max: require_f32("max")?,
                step: row.get::<_, f64>("step").unwrap_or(1.0) as f32,
            }
        }
        "number_input" => {
            // `value`/`min`/`max` are required on the
            // `ViewFieldKind::NumberInput` wire shape (only `step` carries
            // a serde default) — reject a missing one here, the same
            // reason the `slider` arm above does.
            let require_f64 = |key: &str| -> LuaResult<f64> {
                row.get::<_, f64>(key).map_err(|_| {
                    LuaError::RuntimeError(format!(
                        "view field {} (id {field_id:?}): number_input requires a numeric `{key}`",
                        idx + 1
                    ))
                })
            };
            ViewFieldKind::NumberInput {
                value: require_f64("value")?,
                min: require_f64("min")?,
                max: require_f64("max")?,
                step: row.get::<_, f64>("step").unwrap_or(1.0),
            }
        }
        "color" => ViewFieldKind::Color {
            value: value_str("value"),
        },
        "toolbar" => {
            let mut buttons = Vec::new();
            if let Ok(t) = row.get::<_, LuaTable>("buttons") {
                for (bidx, b) in t.sequence_values::<LuaTable>().flatten().enumerate() {
                    let ctx = format!(
                        "view field {} (id {field_id:?}): toolbar buttons[{}]",
                        idx + 1,
                        bidx + 1
                    );
                    buttons.push(crate::core::plugin_ui::ViewToolbarButton {
                        id: b.get("id").unwrap_or_default(),
                        label: b.get("label").unwrap_or_default(),
                        icon: lua_codicon_name(&b, "icon", &ctx)?,
                        key_hint: b
                            .get::<_, String>("key_hint")
                            .ok()
                            .filter(|s| !s.is_empty()),
                        disabled: b.get("disabled").unwrap_or(false),
                        variant: lua_button_variant(&b, "variant", &ctx)?,
                        tooltip: b
                            .get::<_, Option<String>>("tooltip")?
                            .filter(|s| !s.is_empty()),
                    });
                }
            }
            ViewFieldKind::Toolbar { buttons }
        }
        "section" => ViewFieldKind::Section {
            // `row.get::<_, bool>` converts a missing key's `Nil` to
            // `false` (Lua's own falsy convention) rather than
            // erroring, so `.unwrap_or(default)` never fires — go
            // through `Option<bool>` to tell "absent" apart from an
            // explicit `false`.
            collapsible: row.get::<_, Option<bool>>("collapsible")?.unwrap_or(true),
            collapsed: row.get::<_, Option<bool>>("collapsed")?.unwrap_or(false),
        },
        other => {
            return Err(LuaError::RuntimeError(format!(
                "view field {} (id {field_id:?}): unknown type {other:?}",
                idx + 1
            )));
        }
    };
    Ok(ViewField {
        id: field_id,
        label,
        hint,
        disabled,
        error,
        warning,
        kind,
        label_position: field_label_position,
        label_align: field_label_align,
        label_width: field_label_width,
        control_width: field_control_width,
        min_control_width: field_min_control_width,
    })
}

/// Parse a `padding`/`margin` Lua key: either a bare number (uniform on all
/// four sides) or a `{top=, right=, bottom=, left=}` table (each side
/// optional, defaulting to 0). Returns `(top, right, bottom, left)`.
/// Absent is `(0, 0, 0, 0)` — a container that declares neither key keeps
/// today's zero-spacing behaviour.
fn lua_edge_insets(tbl: &LuaTable, key: &str, context: &str) -> LuaResult<(f32, f32, f32, f32)> {
    let value: LuaValue = match tbl.get(key) {
        Ok(v) => v,
        Err(_) => return Ok((0.0, 0.0, 0.0, 0.0)),
    };
    match value {
        LuaValue::Nil => Ok((0.0, 0.0, 0.0, 0.0)),
        LuaValue::Integer(_) | LuaValue::Number(_) => {
            let n: f64 = tbl.get(key)?;
            let n = n as f32;
            Ok((n, n, n, n))
        }
        LuaValue::Table(t) => {
            let side = |k: &str| -> LuaResult<f32> {
                Ok(t.get::<_, Option<f64>>(k)?.unwrap_or(0.0) as f32)
            };
            Ok((side("top")?, side("right")?, side("bottom")?, side("left")?))
        }
        other => Err(LuaError::RuntimeError(format!(
            "{context}: `{key}` must be a number or a {{top=,right=,bottom=,left=}} table, got {other:?}"
        ))),
    }
}

/// Parse a container's `align = "start"|"center"|"end"|"stretch"` Lua key.
/// Defaults to `"start"` (today's only packing behaviour — see
/// `plugin_ui`'s "Layout containers" doc for why every variant besides the
/// default has no visual effect yet). An unrecognised string is a loud Lua
/// error naming the key, the same convention [`lua_label_align`] uses —
/// kept for forward compatibility and so a typo is caught now rather than
/// silently ignored until the day it does something.
fn lua_container_align(tbl: &LuaTable, context: &str) -> LuaResult<()> {
    let Some(raw) = tbl.get::<_, Option<String>>("align")? else {
        return Ok(());
    };
    match raw.as_str() {
        "start" | "center" | "end" | "stretch" => Ok(()),
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unsupported `align` {other:?} (expected \"start\", \"center\", \"end\" \
             or \"stretch\")"
        ))),
    }
}

/// Parse one `children[i]` entry of a layout container: a nested
/// `{ kind = "row"/"column", ... }` container (recurses, contributing every
/// leaf field it flattens to) or a plain leaf field table (contributing
/// exactly one). Mirrors the disambiguation `lua_table_to_view` itself uses
/// at the top level: a `kind` key means container, a `type` key (or no key
/// at all) means leaf field.
fn lua_table_to_view_child(
    child: &LuaTable,
    idx: usize,
    context: &str,
) -> LuaResult<Vec<crate::core::plugin_ui::ViewField>> {
    if let Ok(kind) = child.get::<_, String>("kind") {
        return match kind.as_str() {
            "row" | "column" => {
                lua_table_to_view_container(child, &kind, &format!("{context} > child {}", idx + 1))
            }
            other => Err(LuaError::RuntimeError(format!(
                "{context}: child {} has unknown kind {other:?} (expected \"row\" or \"column\")",
                idx + 1
            ))),
        };
    }
    Ok(vec![lua_table_to_view_field(child, idx)?])
}

/// Parse a `{ kind = "row"/"column", padding=, margin=, gap=, align=,
/// children= }` layout container into the flat `Vec<ViewField>` it
/// expands to — see `plugin_ui`'s "Layout containers" doc for the full
/// design. `kind` has already been read by the caller (both call sites —
/// [`lua_table_to_view`] at the top level and [`lua_table_to_view_child`]
/// for a nested one — need it before deciding to call this function at
/// all), so it is passed in rather than re-read here.
///
/// A `column`'s children stack vertically, exactly like a flat `fields`
/// list, with blank spacer rows realising `padding`'s top/bottom and
/// `gap` between successive children (quantized by
/// [`crate::core::plugin_ui::quantize_rows_ceil`]/
/// [`crate::core::plugin_ui::quantize_rows_floor`] — see that module's
/// doc for the px-to-row convention and why horizontal padding/margin are
/// parsed-and-validated but not realised).
///
/// A `row`'s children must *all* be `type = "button"` leaf fields —
/// `quadraui::Form` has exactly one horizontal-packing primitive that
/// isn't single-purpose chrome (`FieldKind::ButtonRow`), so that is the
/// only shape a `row` can become today; anything else is a loud Lua error
/// naming what was found instead, rather than silently stacking the
/// children vertically (which would defeat the point of asking for a row).
fn lua_table_to_view_container(
    tbl: &LuaTable,
    kind: &str,
    context: &str,
) -> LuaResult<Vec<crate::core::plugin_ui::ViewField>> {
    use crate::core::plugin_ui::{
        quantize_rows_ceil, quantize_rows_floor, spacer_row, ViewButton, ViewField, ViewFieldKind,
    };

    let (padding_top, _padding_right, padding_bottom, _padding_left) =
        lua_edge_insets(tbl, "padding", context)?;
    let (margin_top, _margin_right, margin_bottom, _margin_left) =
        lua_edge_insets(tbl, "margin", context)?;
    let gap: f32 = tbl.get::<_, Option<f64>>("gap")?.unwrap_or(0.0) as f32;
    lua_container_align(tbl, context)?;

    let children_tbl: Option<LuaTable> = tbl.get("children").ok();
    let children: Vec<LuaTable> = children_tbl
        .map(|t| t.sequence_values::<LuaTable>().collect::<LuaResult<_>>())
        .transpose()?
        .unwrap_or_default();

    match kind {
        "column" => {
            let mut out = Vec::new();
            for _ in 0..quantize_rows_floor(margin_top) {
                out.push(spacer_row());
            }
            for _ in 0..quantize_rows_ceil(padding_top) {
                out.push(spacer_row());
            }
            for (idx, child) in children.iter().enumerate() {
                if idx > 0 {
                    for _ in 0..quantize_rows_ceil(gap) {
                        out.push(spacer_row());
                    }
                }
                out.extend(lua_table_to_view_child(child, idx, context)?);
            }
            for _ in 0..quantize_rows_ceil(padding_bottom) {
                out.push(spacer_row());
            }
            for _ in 0..quantize_rows_floor(margin_bottom) {
                out.push(spacer_row());
            }
            Ok(out)
        }
        "row" => {
            let mut buttons = Vec::new();
            for (idx, child) in children.iter().enumerate() {
                if child.get::<_, String>("kind").is_ok() {
                    return Err(LuaError::RuntimeError(format!(
                        "{context}: a row's children must be `type = \"button\"` fields — \
                         child {} is a nested container, which quadraui's Form has no \
                         horizontal primitive for",
                        idx + 1
                    )));
                }
                let field = lua_table_to_view_field(child, idx)?;
                let ViewFieldKind::Button {
                    variant,
                    icon,
                    tooltip,
                } = field.kind
                else {
                    return Err(LuaError::RuntimeError(format!(
                        "{context}: a row's children must be `type = \"button\"` fields — \
                         child {} has type {:?}",
                        idx + 1,
                        field.kind.type_name()
                    )));
                };
                buttons.push(ViewButton {
                    id: field.id,
                    label: field.label,
                    disabled: field.disabled,
                    variant,
                    icon,
                    tooltip,
                });
            }
            let mut out = Vec::new();
            for _ in 0..quantize_rows_floor(margin_top) {
                out.push(spacer_row());
            }
            for _ in 0..quantize_rows_ceil(padding_top) {
                out.push(spacer_row());
            }
            out.push(ViewField {
                kind: ViewFieldKind::Buttons { buttons },
                ..Default::default()
            });
            for _ in 0..quantize_rows_ceil(padding_bottom) {
                out.push(spacer_row());
            }
            for _ in 0..quantize_rows_floor(margin_bottom) {
                out.push(spacer_row());
            }
            Ok(out)
        }
        other => Err(LuaError::RuntimeError(format!(
            "{context}: unknown container kind {other:?} (expected \"row\" or \"column\")"
        ))),
    }
}

/// Parse a `kind = "..."` table into a [`crate::core::plugin_ui::ViewBody`].
/// Sibling of the field-stack loop in [`lua_table_to_view`], not
/// interleaved with it — see that function's call site for why.
fn lua_table_to_view_body(
    kind: &str,
    tbl: &LuaTable,
) -> LuaResult<crate::core::plugin_ui::ViewBody> {
    use crate::core::plugin_ui::{
        ViewBody, ViewChartKind, ViewChartSeries, ViewListItem, ViewTableColumn, ViewTableRow,
    };

    match kind {
        "list" => {
            let title: Option<String> =
                tbl.get::<_, String>("title").ok().filter(|s| !s.is_empty());
            let mut items = Vec::new();
            if let Ok(items_tbl) = tbl.get::<_, LuaTable>("items") {
                for (idx, row) in items_tbl.sequence_values::<LuaTable>().enumerate() {
                    let row = row?;
                    let id: String = row.get("id").map_err(|_| {
                        LuaError::RuntimeError(format!("list item {}: missing id", idx + 1))
                    })?;
                    let ctx = format!("list item {}", idx + 1);
                    items.push(ViewListItem {
                        id,
                        text: row.get("text").unwrap_or_default(),
                        detail: row
                            .get::<_, String>("detail")
                            .ok()
                            .filter(|s| !s.is_empty()),
                        icon: lua_codicon_name(&row, "icon", &ctx)?,
                    });
                }
            }
            Ok(ViewBody::List { title, items })
        }
        "tree" => {
            let nodes_tbl: LuaTable = tbl.get("nodes").map_err(|_| {
                LuaError::RuntimeError("tree view: missing \"nodes\" table".to_string())
            })?;
            Ok(ViewBody::Tree {
                nodes: lua_table_to_tree_nodes(nodes_tbl)?,
            })
        }
        "table" => {
            use crate::core::plugin_ui::TableColumnAlign;

            let mut columns = Vec::new();
            if let Ok(cols_tbl) = tbl.get::<_, LuaTable>("columns") {
                for (idx, row) in cols_tbl.sequence_values::<LuaTable>().enumerate() {
                    let row = row?;
                    let title: String = row.get("title").map_err(|_| {
                        LuaError::RuntimeError(format!("table column {}: missing title", idx + 1))
                    })?;
                    let align = match row.get::<_, String>("align").ok().as_deref() {
                        Some("center") => TableColumnAlign::Center,
                        Some("right") => TableColumnAlign::Right,
                        _ => TableColumnAlign::Left,
                    };
                    columns.push(ViewTableColumn {
                        title,
                        editable: row.get("editable").unwrap_or(false),
                        width: row.get::<_, f32>("width").ok(),
                        min_width: row.get::<_, f32>("min_width").ok(),
                        align,
                    });
                }
            }
            let mut rows = Vec::new();
            if let Ok(rows_tbl) = tbl.get::<_, LuaTable>("rows") {
                for (idx, row) in rows_tbl.sequence_values::<LuaTable>().enumerate() {
                    let row = row?;
                    let cells: Vec<String> = row
                        .get::<_, LuaTable>("cells")
                        .map_err(|_| {
                            LuaError::RuntimeError(format!(
                                "table row {}: missing \"cells\" table",
                                idx + 1
                            ))
                        })?
                        .sequence_values::<String>()
                        .collect::<LuaResult<_>>()?;
                    rows.push(ViewTableRow {
                        id: row.get("id").unwrap_or_default(),
                        cells,
                    });
                }
            }
            let multi_select: bool = tbl.get("multi_select").unwrap_or(false);
            let footer: Option<Vec<String>> = tbl
                .get::<_, LuaTable>("footer")
                .ok()
                .map(|footer_tbl| {
                    footer_tbl
                        .sequence_values::<String>()
                        .collect::<LuaResult<_>>()
                })
                .transpose()?;
            let bordered: bool = tbl.get("bordered").unwrap_or(false);
            Ok(ViewBody::Table {
                columns,
                rows,
                multi_select,
                footer,
                bordered,
            })
        }
        "text_view" => Ok(ViewBody::TextView {
            text: tbl.get("text").unwrap_or_default(),
            filetype: tbl
                .get::<_, String>("filetype")
                .ok()
                .filter(|s| !s.is_empty()),
        }),
        "chart" => {
            let chart_kind = match tbl.get::<_, String>("chart_kind").ok().as_deref() {
                Some("sparkline") => ViewChartKind::Sparkline,
                Some("line") | None => ViewChartKind::Line,
                Some("bar") => ViewChartKind::Bar,
                Some("bar_grouped") => ViewChartKind::BarGrouped,
                Some(other) => {
                    return Err(LuaError::RuntimeError(format!(
                        "chart: unknown chart_kind {other:?} (expected \"sparkline\", \"line\", \"bar\", or \"bar_grouped\")"
                    )));
                }
            };
            let mut series = Vec::new();
            if let Ok(series_tbl) = tbl.get::<_, LuaTable>("series") {
                for (idx, row) in series_tbl.sequence_values::<LuaTable>().enumerate() {
                    let row = row?;
                    let data: Vec<f64> = row
                        .get::<_, LuaTable>("data")
                        .map_err(|_| {
                            LuaError::RuntimeError(format!(
                                "chart series {}: missing \"data\" table",
                                idx + 1
                            ))
                        })?
                        .sequence_values::<f64>()
                        .collect::<LuaResult<_>>()?;
                    series.push(ViewChartSeries {
                        label: row.get("label").unwrap_or_default(),
                        data,
                        color: row.get::<_, String>("color").ok().filter(|s| !s.is_empty()),
                        fill: row.get("fill").unwrap_or(false),
                    });
                }
            }
            Ok(ViewBody::Chart {
                chart_kind,
                series,
                x_label: tbl
                    .get::<_, String>("x_label")
                    .ok()
                    .filter(|s| !s.is_empty()),
                y_label: tbl
                    .get::<_, String>("y_label")
                    .ok()
                    .filter(|s| !s.is_empty()),
                show_legend: tbl.get("show_legend").unwrap_or(false),
            })
        }
        "message_list" => {
            use crate::core::plugin_ui::ViewMessageRow;

            let mut rows = Vec::new();
            if let Ok(rows_tbl) = tbl.get::<_, LuaTable>("rows") {
                for row in rows_tbl.sequence_values::<LuaTable>() {
                    let row = row?;
                    rows.push(ViewMessageRow {
                        text: row.get("text").unwrap_or_default(),
                        fg: row.get::<_, String>("fg").ok().filter(|s| !s.is_empty()),
                        indent: row.get::<_, f64>("indent").unwrap_or(0.0) as f32,
                    });
                }
            }
            Ok(ViewBody::MessageList { rows })
        }
        "image" => {
            use crate::core::plugin_ui::{ViewImageFit, ViewImageSource};

            // `data` (base64 bytes) wins over `path` when both are given — a
            // self-contained source needs no filesystem round trip. Neither
            // given is a plugin-author error, not a silent fallback: unlike
            // every other field here, there is no sensible "declared but
            // unset" image source.
            let data: Option<String> = tbl.get::<_, String>("data").ok().filter(|s| !s.is_empty());
            let path: Option<String> = tbl.get::<_, String>("path").ok().filter(|s| !s.is_empty());
            let source = match (data, path) {
                (Some(data), _) => ViewImageSource::Bytes { data },
                (None, Some(path)) => ViewImageSource::Path { path },
                (None, None) => {
                    return Err(LuaError::RuntimeError(
                        "image view: requires \"path\" or \"data\"".to_string(),
                    ));
                }
            };
            let intrinsic_size = match (
                tbl.get::<_, u32>("width").ok(),
                tbl.get::<_, u32>("height").ok(),
            ) {
                (Some(w), Some(h)) => Some((w, h)),
                _ => None,
            };
            let fit = match tbl.get::<_, String>("fit").ok().as_deref() {
                Some("cover") => ViewImageFit::Cover,
                Some("fill") => ViewImageFit::Fill,
                Some("none") => ViewImageFit::None,
                Some("contain") | None => ViewImageFit::Contain,
                Some(other) => {
                    return Err(LuaError::RuntimeError(format!(
                        "image: unknown fit {other:?} (expected \"contain\", \"cover\", \"fill\", or \"none\")"
                    )));
                }
            };
            Ok(ViewBody::Image {
                source,
                intrinsic_size,
                fit,
                fallback_text: tbl.get("fallback_text").unwrap_or_default(),
            })
        }
        other => Err(LuaError::RuntimeError(format!(
            "view: unknown kind {other:?} (expected \"list\", \"tree\", \"table\", \"text_view\", \
             \"chart\", \"message_list\", or \"image\")"
        ))),
    }
}

/// Recursively parse a `nodes` table into [`crate::core::plugin_ui::ViewTreeNode`]s.
fn lua_table_to_tree_nodes(tbl: LuaTable) -> LuaResult<Vec<crate::core::plugin_ui::ViewTreeNode>> {
    use crate::core::plugin_ui::ViewTreeNode;

    let mut nodes = Vec::new();
    for (idx, row) in tbl.sequence_values::<LuaTable>().enumerate() {
        let row = row?;
        let id: String = row
            .get("id")
            .map_err(|_| LuaError::RuntimeError(format!("tree node {}: missing id", idx + 1)))?;
        let children = match row.get::<_, LuaTable>("children") {
            Ok(children_tbl) => lua_table_to_tree_nodes(children_tbl)?,
            Err(_) => Vec::new(),
        };
        let ctx = format!("tree node {}", idx + 1);
        nodes.push(ViewTreeNode {
            id,
            label: row.get("label").unwrap_or_default(),
            expanded: row.get("expanded").unwrap_or(false),
            children,
            icon: lua_codicon_name(&row, "icon", &ctx)?,
            badge: row.get::<_, String>("badge").ok().filter(|s| !s.is_empty()),
        });
    }
    Ok(nodes)
}

// ─── Extension panel types ──────────────────────────────────────────────────

/// Registration info for an extension-provided sidebar panel.
#[derive(Debug, Clone)]
pub struct PanelRegistration {
    pub name: String,
    pub title: String,
    pub icon: char,
    /// ASCII/Unicode fallback icon for when Nerd Fonts are disabled.
    /// If `None` and nerd fonts are off, the first letter of `title` is used.
    pub fallback_icon: Option<char>,
    pub sections: Vec<String>,
    /// Button row painted below the panel title, above the tree body.
    /// Empty when the plugin didn't register a `toolbar` option.
    pub toolbar: Vec<PanelToolbarButton>,
}

/// A single button in a plugin panel's toolbar (`vimcode.panel.register`'s
/// `toolbar` option). Clicking it fires the `panel_toolbar` plugin event
/// with arg `"<panel_name>|<id>"`.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelToolbarButton {
    /// Plugin-chosen stable identifier, echoed back in the `panel_toolbar`
    /// event argument.
    pub id: String,
    /// Display label.
    pub label: String,
    /// Optional single-character icon shown before the label.
    pub icon: Option<char>,
}

impl PanelRegistration {
    /// Return the icon to display, respecting the current thread's
    /// `use_nerd_fonts` flag (see `icons` module docs).
    pub fn resolved_icon(&self) -> char {
        if crate::icons::nerd_fonts_enabled() {
            self.icon
        } else {
            self.fallback_icon
                .unwrap_or_else(|| self.title.chars().next().unwrap_or('?'))
        }
    }
}

/// A single item in an extension panel section.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ExtPanelItem {
    pub text: String,
    pub hint: String,
    pub icon: String,
    pub indent: u8,
    pub style: ExtPanelStyle,
    pub id: String,
    // ── Tree node fields ──
    /// Whether this item can be expanded/collapsed (shows chevron).
    pub expandable: bool,
    /// Current expand/collapse state (only meaningful when `expandable` is true).
    pub expanded: bool,
    /// Parent item ID (empty = top-level). Children are hidden when parent is collapsed.
    pub parent_id: String,
    // ── Rich layout fields ──
    /// Action buttons rendered as clickable badges on the right side.
    pub actions: Vec<ExtPanelAction>,
    /// Colored badge/tag pills displayed inline with the item text.
    pub badges: Vec<ExtPanelBadge>,
    /// When true, renders as a horizontal divider line instead of text.
    pub is_separator: bool,
}

/// An action button on a panel item (rendered as a clickable badge).
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ExtPanelAction {
    /// Display label (e.g. "Stage", "Discard").
    pub label: String,
    /// Key shortcut that triggers this action when the item is selected.
    pub key: String,
}

/// A colored badge/tag pill displayed on a panel item.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ExtPanelBadge {
    /// Badge text (e.g. "main", "3 ahead").
    pub text: String,
    /// CSS-style color name or hex (e.g. "green", "#4ec9b0").
    pub color: String,
}

/// A single entry declared via `vimcode.panel.set_context_menu(panel, items)`,
/// one `{id, label, disabled?}` Lua table per row.
#[derive(Debug, Clone)]
pub struct PanelContextMenuEntry {
    /// Plugin-chosen stable identifier, echoed back as the `key` field of
    /// the `panel_action` event fired on confirm. `|` characters are
    /// stripped by the Lua binding before this struct is built, since the
    /// event arg is `|`-delimited.
    pub id: String,
    /// Display label.
    pub label: String,
    /// Greyed out and unselectable when true.
    pub disabled: bool,
}

impl Default for ExtPanelItem {
    fn default() -> Self {
        Self {
            text: String::new(),
            hint: String::new(),
            icon: String::new(),
            indent: 0,
            style: ExtPanelStyle::Normal,
            id: String::new(),
            expandable: false,
            expanded: false,
            parent_id: String::new(),
            actions: Vec::new(),
            badges: Vec::new(),
            is_separator: false,
        }
    }
}

/// Visual style for an extension panel item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExtPanelStyle {
    #[default]
    Normal,
    Header,
    Dim,
    Accent,
}

// ─── Public types ─────────────────────────────────────────────────────────────

// ─── Plugin-declared UI views ────────────────────────────────────────────────

/// A `vimcode.ui.register_view` registration, harvested at load time.
///
/// The two Lua functions live in the Lua registry (not in a
/// `PluginCallContext`) because they are stored and invoked later — they
/// support the shape of timer and event handler callbacks that use the
/// immediate `vimcode.buffer.*` API.
struct ViewRegistration {
    panel: PanelRegistration,
    render: LuaRegistryKey,
    on_event: Option<LuaRegistryKey>,
    /// Whether this view also gets an activity-bar panel. `false` for a
    /// `register_view(name, { sidebar = false, ... })` tab-only view — it is
    /// still inserted into `PluginManager::views` (so `open_view` can open it
    /// as a tab), but never into `panels` / `Engine::ext_panels`, so it has no
    /// activity-bar icon and no sidebar entry point.
    sidebar: bool,
}

/// A registered view's stored callbacks, keyed by view name in
/// [`PluginManager::views`].
struct StoredView {
    render: LuaRegistryKey,
    on_event: Option<LuaRegistryKey>,
    /// The view's declared `title`, kept here (not just on the
    /// `PanelRegistration` in `PluginManager::panels`) so a tab-only
    /// (`sidebar = false`) view still has a title available to
    /// `Engine::open_plugin_view_tab` / `open_plugin_view_split`, even
    /// though such a view has no `PanelRegistration` in `panels`.
    title: String,
}

/// Every host service name an extension can declare in `[ui] services`:
/// `"http"` (`vimcode.http.*`), `"process"` (`vimcode.loop.spawn`),
/// `"terminal"` (`vimcode.terminal.*`). What an empty/omitted `[ui]
/// services` ([`UiConfig::services`]) resolves to in [`UiSandbox`] — see
/// that type's doc for why, unlike `kinds`, an omitted `services` means
/// "all of these" rather than "none".
const ALL_HOST_SERVICES: [&str; 3] = ["http", "process", "terminal"];

/// Resolved sandbox allow-list for one loaded plugin (file-stem) name —
/// the `HashSet` form of an `ExtensionManifest`'s `[ui]` section
/// (`crate::core::extensions::UiConfig`), built once by
/// [`Self::from_manifest`] and consulted on every `ui.widget`/`ui.tree` /
/// host-service call. `kinds` is conservative by construction: empty
/// unless the manifest declared otherwise, matching `UiConfig::kinds`'s
/// own default. `services` is not: `UiConfig::services` defaults to
/// "every known service" (see its doc) to keep extensions that predate
/// this sandbox working with no manifest change, so `from_manifest`
/// resolves an empty `manifest.ui.services` to [`ALL_HOST_SERVICES`]
/// rather than to an empty set.
#[derive(Debug, Clone, Default)]
struct UiSandbox {
    kinds: std::collections::HashSet<String>,
    services: std::collections::HashSet<String>,
}

impl UiSandbox {
    fn from_manifest(manifest: &ExtensionManifest) -> Self {
        let services = if manifest.ui.services.is_empty() {
            ALL_HOST_SERVICES.iter().map(|s| s.to_string()).collect()
        } else {
            manifest.ui.services.iter().cloned().collect()
        };
        Self {
            kinds: manifest.ui.kinds.iter().cloned().collect(),
            services,
        }
    }
}

/// `PluginManager::ui_sandboxes`'s map type: owning plugin (file-stem) name
/// → its resolved [`UiSandbox`]. Shared (`Rc<RefCell<_>>`) because the Lua
/// closures that consult it — installed once, inside [`PluginManager::new`],
/// before any `PluginManager` value exists to borrow from — need their own
/// handle onto the same map [`PluginManager::load_extension_dir`] populates
/// later through `&mut self`.
type UiSandboxes = Rc<RefCell<HashMap<String, UiSandbox>>>;

/// The [`UiSandbox`] registered for whichever plugin is calling right now
/// (via [`current_plugin_chunk_name`]), if any. `None` both when no plugin
/// frame is on the stack and when one is but
/// [`PluginManager::load_extension_dir`] never registered a sandbox for
/// it — a plain [`PluginManager::load_plugins_dir`] call (the unrestricted
/// `~/.config/vimcode/plugins/` path, and every existing test fixture that
/// loads a directory without going through `load_extension_dir`) registers
/// none, so every `ui.widget` / host-service call it loads stays exactly as
/// unrestricted as this module's own doc promises.
///
/// Limitation: `current_plugin_chunk_name` identifies the *innermost* Lua
/// frame, i.e. whichever chunk's code is running right now — not which
/// chunk originally called `ui.widget`/the host service. A sandboxed
/// script that calls into a global function defined by a different,
/// unsandboxed chunk (one loaded via plain `load_plugins_dir`) has that
/// callee's sandbox applied instead of its own, which can be more
/// permissive. This is a call-stack-identity gap, not a bypass available
/// to every sandboxed extension unprompted — it requires an unsandboxed
/// chunk's function to already be reachable and willing to make the call.
fn current_ui_sandbox(lua: &Lua, sandboxes: &UiSandboxes) -> Option<UiSandbox> {
    let name = current_plugin_chunk_name(lua)?;
    sandboxes.borrow().get(&name).cloned()
}

/// A clear, consistent Lua error for an undeclared `ui.widget` kind or host
/// service: names the offending identifier and points at the manifest
/// section that would declare it. `what` is `"ui kind"` or `"host
/// service"`; `field` is `"kinds"` or `"services"` — the `[ui]` field that
/// would need to list `value`.
fn ui_sandbox_denied(what: &str, field: &str, value: &str) -> LuaError {
    LuaError::RuntimeError(format!(
        "{what} {value:?} is not declared in this extension's [ui] section \
         (add it to [ui] {field} in manifest.toml)"
    ))
}

/// What [`PluginUiHost`] (the `quadraui_lua::LuaUiHost` bridge) records,
/// held behind its own `Rc` so it can be built — and handed into
/// `quadraui_lua::LuaUi::with_lua` — inside [`PluginManager::new`], before
/// any `Rc<PluginManager>` of the manager itself exists.
#[derive(Default)]
struct PluginUiState {
    /// Set by `request_repaint` — a `ui.widget`/`handle:set`/`handle:
    /// update_row`/`insert_row`/`remove_row` mutation (or this bridge's own
    /// event dispatch) changed the retained descriptor tree since the last
    /// drain. Placement/painting a changed tree is a later child; this flag
    /// is plumbing for it, drained via [`PluginManager::take_ui_repaint_requested`].
    repaint_requested: Cell<bool>,
    /// Queued by `report_error` — a Lua error `quadraui_lua` caught on its
    /// own (an isolated `handle:on` callback failure, which by the time it's
    /// caught has no Lua call stack left to raise into) rather than letting
    /// it unwind. Drained via [`PluginManager::take_ui_errors`].
    errors: RefCell<Vec<String>>,
    /// Queued by `schedule_callback` — a callback `quadraui_lua` asked to
    /// run again once the host's own loop next gets to it. Nothing in this
    /// crate runs one yet (no timer/idle integration exists for it); a later
    /// child drains this via [`PluginManager::take_ui_scheduled_callbacks`].
    scheduled_callbacks: RefCell<Vec<LuaRegistryKey>>,
}

/// The `quadraui_lua::LuaUiHost` this crate installs onto `PluginManager`'s
/// own `Lua` — see [`PluginUiState`]'s doc for why the state it records into
/// is a separate `Rc`, not `PluginManager` itself.
struct PluginUiHost(Rc<PluginUiState>);

impl LuaUiHost for PluginUiHost {
    fn request_repaint(&self) {
        self.0.repaint_requested.set(true);
    }

    fn report_error(&self, message: &str) {
        self.0.errors.borrow_mut().push(message.to_string());
    }

    fn schedule_callback(&self, callback: mlua::RegistryKey) {
        self.0.scheduled_callbacks.borrow_mut().push(callback);
    }
}

/// Manages all loaded Lua plugins and their registered callbacks.
pub struct PluginManager {
    /// Metadata for every plugin that was discovered (including disabled/errored ones).
    pub plugins: Vec<LoadedPlugin>,
    /// Registered `:Command` → Lua function.
    commands: HashMap<String, LuaRegistryKey>,
    /// Palette-facing `title`/`category` for a subset of `commands`, keyed
    /// by the same name. A command with no entry here still runs via
    /// `:name` and still shows in the palette, just by its bare name.
    command_meta: HashMap<String, PluginCommandMeta>,
    /// Registered `(mode, key)` → Lua function.
    keymaps: HashMap<(String, String), LuaRegistryKey>,
    /// Owning plugin (file-stem) name for each entry in `keymaps`, keyed
    /// the same way. Populated by `load_one_plugin` alongside the
    /// registration itself, so a lookup here never predates the
    /// registration it describes. Read by `Engine`'s Extensions-panel
    /// "Provides" listing to attribute a legacy `vimcode.keymap(mode,
    /// key, fn)` binding to the extension that declared it.
    legacy_keymap_sources: HashMap<(String, String), String>,
    /// Registered `event` → list of Lua functions.
    hooks: HashMap<String, Vec<LuaRegistryKey>>,
    /// Extension panel registrations harvested from plugin scripts.
    pub panels: HashMap<String, PanelRegistration>,
    /// Owning plugin (file-stem) name for each entry in `panels`, keyed by
    /// panel name. See `legacy_keymap_sources`'s doc for why this exists.
    panel_sources: HashMap<String, String>,
    /// Extension panel help bindings harvested from plugin scripts.
    pub help_bindings: HashMap<String, Vec<(String, String)>>,
    /// `vimcode.ui.register_view` registrations, by view name.
    views: HashMap<String, StoredView>,
    /// Owning plugin (file-stem) name for each entry in `views`, keyed by
    /// view name. See `legacy_keymap_sources`'s doc for why this exists.
    view_sources: HashMap<String, String>,
    /// Owning plugin (file-stem) name for each entry in `commands`, keyed
    /// by command name. See `legacy_keymap_sources`'s doc for why this
    /// exists.
    command_sources: HashMap<String, String>,
    /// Owning plugin (file-stem) name for each `vimcode.keymap.set`
    /// registration, keyed by the id [`Self::register_lua_keymap`] assigned
    /// it — stable across the leader-expansion/merge into `Engine::
    /// user_keymaps` that consumes `raw_lua_keymaps`, unlike a lookup keyed
    /// on `(mode, lhs)` would be. See `legacy_keymap_sources`'s doc for why
    /// this exists.
    lua_keymap_sources: HashMap<u64, String>,
    /// `vimcode.keymap.set` registrations harvested at load time,
    /// leader-expanded and merged into `Engine::user_keymaps` by
    /// `Engine::set_plugin_manager` (via [`Self::take_raw_lua_keymaps`]) so
    /// they are consulted through the same before-built-ins path as a config
    /// keymap.
    raw_lua_keymaps: Vec<UserKeymap>,
    /// `id -> callback` for every Lua keymap, assigned by
    /// [`Self::register_lua_keymap`] — both the load-time entries above and
    /// ones registered at runtime (from inside a callback, via
    /// `vimcode.keymap.set(..., {buffer = ...})`, where only `&PluginManager`
    /// is available). `RefCell` for that runtime case.
    lua_keymap_callbacks: RefCell<HashMap<u64, LuaKeymapCallback>>,
    /// Next id [`Self::register_lua_keymap`] hands out.
    lua_keymap_next_id: Cell<u64>,
    /// Per-buffer `BufWriteCmd`-style write-override callbacks,
    /// registered via `vimcode.buffer.set_write_handler` and keyed by the
    /// buffer's handle. `RefCell` for the same reason as
    /// `lua_keymap_callbacks`: registration happens through the immediate
    /// API, with only `&PluginManager` available.
    write_handlers: RefCell<HashMap<i64, LuaRegistryKey>>,
    /// `id -> callback` for every live `vimcode.loop.timer`/`vimcode.schedule`/
    /// `vimcode.defer` registration. The scheduling bookkeeping
    /// (interval, next-due, repeat) lives on `Engine::plugin_timers`, keyed
    /// by the same id — this map only holds the Lua side (the callback
    /// itself), mirroring `write_handlers`/`lua_keymap_callbacks`.
    timer_callbacks: RefCell<HashMap<u64, LuaRegistryKey>>,
    /// `id -> callback` for every in-flight `vimcode.platform.show_*_dialog`
    /// request. The pending native call lives on
    /// `Engine::pending_platform_actions` as a `PendingPlatformAction::PluginDialog`,
    /// keyed by the same id — this map only holds the Lua side, mirroring
    /// `timer_callbacks`.
    platform_dialog_callbacks: RefCell<HashMap<u64, LuaRegistryKey>>,
    /// `id -> callbacks` for every live `vimcode.loop.spawn` handle.
    /// The process/pipes/receiver live on `Engine::plugin_spawns`, keyed by
    /// the same id.
    spawn_callbacks: RefCell<HashMap<u64, SpawnCallbacks>>,
    /// Next id [`Self::register_timer_callback`]/[`Self::register_spawn_callbacks`]/
    /// [`Self::register_picker`]/[`Self::register_picker_item`] hand out.
    /// Shared across all four — they land in disjoint `Engine`-side maps (or,
    /// for picker items, a disjoint per-picker map), so there is no collision
    /// risk, and one counter is simpler than several.
    next_handle_id: Cell<u64>,
    /// Live `vimcode.picker.open` registrations, keyed by the id
    /// [`Self::register_picker`] handed out. `RefCell` for the same reason as
    /// `spawn_callbacks`: `set_items`/`append`/`close` reach here through the
    /// immediate API, with only `&PluginManager` available.
    ///
    /// Per-item `LuaRegistryKey`s (`PluginPickerItemEntry::data`) are dropped
    /// via plain `HashMap::remove`/`clear` here, not an explicit
    /// `lua.remove_registry_value`/`Lua::expire_registry_values()` call —
    /// same pattern as `timer_callbacks`/`spawn_callbacks` above, so not a
    /// regression, but pickers are the first surface where per-item counts
    /// can run into the thousands (e.g. live-grep results), which will make
    /// any latent registry-growth cost from that pattern far more visible
    /// than it was for a handful of timer/spawn callbacks.
    pickers: RefCell<HashMap<u64, PluginPicker>>,
    /// `id -> callback` for every in-flight `vimcode.http.request` handle.
    /// The child process/receiver live on `Engine::
    /// plugin_http_requests`, keyed by the same id — mirrors `spawn_callbacks`
    /// exactly, minus the "three callbacks" shape (HTTP has exactly one).
    http_callbacks: RefCell<HashMap<u64, LuaRegistryKey>>,
    /// `id -> source` for every live `vimcode.completion.register`
    /// registration. Unlike the request-scoped maps above, these
    /// are long-lived — a source stays registered for the plugin's whole
    /// lifetime, invoked fresh on every `Engine::trigger_completion`.
    completion_sources: RefCell<HashMap<u64, PluginCompletionSource>>,
    /// `id -> callbacks` for every live `vimcode.terminal.open` handle.
    /// The pane itself lives in `Engine::terminal_panes`
    /// (`TerminalSlot::ext_terminal`), found back by matching this same id
    /// — mirrors `spawn_callbacks` except there is no separate `Engine`-
    /// side handle map, since the terminal pane already *is* one.
    terminal_callbacks: RefCell<HashMap<u64, TerminalCallbacks>>,
    /// `id -> callbacks` for every in-flight `vimcode.fs.walk`/`vimcode.fs.
    /// grep` handle. The background thread/receiver live on
    /// `Engine::plugin_fs_ops`, keyed by the same id — mirrors
    /// `http_callbacks` except each handle has two callbacks (`on_batch`,
    /// called zero or more times, then `on_done` once) instead of one.
    fs_callbacks: RefCell<HashMap<u64, FsCallbacks>>,
    /// The `quadraui_lua` embedding: owns this manager's one `mlua::Lua`
    /// (see [`Self::new`] and [`Self::lua`]), installs `ui.widget`/
    /// `ui.tree` onto it, retains every descriptor an extension builds, and
    /// routes a dispatched [`quadraui::UiEvent`] to the `handle:on`
    /// callback registered for it.
    lua_ui: LuaUi,
    /// What `lua_ui`'s [`PluginUiHost`] bridge has recorded since the last
    /// drain — see that type's own doc.
    ui_state: Rc<PluginUiState>,
    /// Owning plugin (file-stem) name → its [`UiSandbox`], for every
    /// plugin loaded through [`Self::load_extension_dir`] — see that
    /// method and [`current_ui_sandbox`] for how this is populated and
    /// consulted. Plain `load_plugins_dir` never adds an entry here, so a
    /// plugin loaded that way stays fully unrestricted.
    ui_sandboxes: UiSandboxes,
}

/// A `vimcode.fs.walk`/`vimcode.fs.grep` handle's registered callbacks.
/// Unlike [`SpawnCallbacks`], both are mandatory — the Lua binding
/// requires `on_batch` and `on_done` as positional arguments, matching the
/// issue's `walk(root, opts, on_batch, on_done)` signature.
struct FsCallbacks {
    on_batch: LuaRegistryKey,
    on_done: LuaRegistryKey,
}

/// A `vimcode.loop.spawn` handle's registered callbacks. Any of the
/// three may be absent — a plugin that only cares about the exit status need
/// not pass `on_stdout`/`on_stderr`.
struct SpawnCallbacks {
    on_stdout: Option<LuaRegistryKey>,
    on_stderr: Option<LuaRegistryKey>,
    on_exit: Option<LuaRegistryKey>,
}

/// A `vimcode.terminal.open` handle's registered callbacks. Both are
/// optional — a plugin that only cares about the exit status need not pass
/// `on_output`.
struct TerminalCallbacks {
    on_output: Option<LuaRegistryKey>,
    on_exit: Option<LuaRegistryKey>,
}

/// A live `vimcode.completion.register` source: a plugin-supplied
/// insert-mode completion provider that merges into the built-in buffer-
/// word/LSP popup.
struct PluginCompletionSource {
    /// `filetypes = {"rust", "lua"}` restricts the source to those
    /// buffers; `None` (the field omitted) means "every filetype".
    filetypes: Option<Vec<String>>,
    /// `trigger_chars = {".", "/"}` — characters that let the source fire
    /// on an otherwise-empty prefix (e.g. member access after `.`), same
    /// idea as LSP `triggerCharacters`. Empty means the source only runs
    /// when there's a non-empty word prefix, or on a manual trigger.
    trigger_chars: Vec<char>,
    /// Sort weight relative to buffer-word/LSP candidates (priority `0`).
    priority: i32,
    /// `source(ctx, request_id)` — called with `ctx = {buf, line, col,
    /// prefix}`. Returns a table of items for an immediate result, or
    /// `nil` to deliver later via `vimcode.completion.complete(request_id,
    /// items)`.
    callback: LuaRegistryKey,
    /// Set the first time this source's callback errors, so
    /// `Engine::plugin_request_completions` reports a broken source's
    /// error to the status line once instead of once per keystroke.
    errored: Cell<bool>,
}

/// Position + request identity for one `vimcode.completion.register`
/// source invocation — bundled into one argument so `call_completion_
/// source` doesn't blow past clippy's `too_many_arguments`.
pub(crate) struct CompletionSourceCall<'a> {
    pub request_id: u64,
    /// Buffer handle (`0` = current, same convention as every other
    /// immediate-API buffer handle).
    pub buf: i64,
    /// 1-indexed, matching every other immediate-API position.
    pub line_1indexed: usize,
    /// 1-indexed, matching every other immediate-API position.
    pub col_1indexed: usize,
    pub prefix: &'a str,
}

/// One `vimcode.completion.register`/`vimcode.completion.complete` item,
/// parsed from Lua but not yet an engine-side `CompletionCandidate` — that
/// needs the owning source's `priority`, known only at the call site
/// (`Engine::plugin_request_completions`/`plugin_api_completion_complete`).
#[derive(Debug, Clone)]
pub(crate) struct PluginCompletionItemSpec {
    pub label: String,
    pub insert_text: String,
    pub kind: crate::core::completion::CompletionItemKind,
    pub detail: Option<String>,
    pub documentation: Option<String>,
}

/// A live `vimcode.picker.open` registration: the three optional
/// callbacks plus every item currently in the list, keyed by an id private to
/// this picker (assigned by [`PluginManager::register_picker_item`]) so
/// `PickerAction::Custom("plugin_item:<picker_id>:<item_id>")` can look the
/// item back up when the user confirms it.
struct PluginPicker {
    on_select: Option<LuaRegistryKey>,
    on_cancel: Option<LuaRegistryKey>,
    on_query: Option<LuaRegistryKey>,
    items: HashMap<u64, PluginPickerItemEntry>,
}

/// One item's plugin-owned payload: the opaque `data` value handed back to
/// `on_select` verbatim, and where its preview content comes from (if any).
struct PluginPickerItemEntry {
    data: Option<LuaRegistryKey>,
    preview: Option<PluginPickerPreview>,
}

/// Where a `vimcode.picker.open` item's preview content comes from.
/// Plain data (no Lua registry involved), so `Engine::picker_load_preview`
/// can read it without calling back into Lua.
#[derive(Debug, Clone)]
pub(crate) enum PluginPickerPreview {
    /// A file path (resolved against `Engine::cwd` if relative) and an
    /// optional 1-indexed line to center on, mirroring `PickerAction::
    /// OpenFileAtLine`'s convention.
    File(PathBuf, Option<usize>),
    /// A buffer handle (as given to Lua — `0` means "current", matching
    /// every other immediate-API handle) and an optional 1-indexed line.
    Buffer(i64, Option<usize>),
}

/// One `vimcode.picker.open`/`:set_items`/`:append` item, parsed from Lua but
/// not yet registered with a picker (that needs `&PluginManager`, done by
/// `Engine::plugin_api_picker_set_items`).
pub(crate) struct PluginPickerItemSpec {
    pub display: String,
    pub filter_text: Option<String>,
    pub detail: Option<String>,
    /// Parsed from the item table but currently a no-op: `PickerItem::icon`
    /// has no rendering path in the unified picker at all yet (true for
    /// every other `PickerItem` producer too, not something new here) — see
    /// `render.rs`'s `PickerPanelItem`. Kept on the documented item shape so
    /// a future patch can wire it in without an API break; a plugin author
    /// who sets it today will just see it silently do nothing.
    pub icon: Option<String>,
    pub(crate) data: Option<LuaRegistryKey>,
    pub(crate) preview: Option<PluginPickerPreview>,
}

/// A registered `vimcode.keymap.set` callback, looked up by the
/// opaque id a [`UserKeymapAction::Lua`] carries.
struct LuaKeymapCallback {
    callback: LuaRegistryKey,
    /// `opts.expr == true`: the callback's return value (a key-notation
    /// string) is fed back through the normal key path instead of the
    /// callback being expected to act directly.
    expr: bool,
}

/// A `vimcode.keymap.set` call harvested during load-time script execution,
/// before an id has been assigned (that needs `&mut PluginManager`, not
/// available from inside the Lua closure that runs during `exec()`).
struct PendingLuaKeymap {
    mode: String,
    /// Tokenized lhs, with a literal `"<leader>"` marker left unexpanded
    /// (see [`PluginManager::raw_lua_keymaps`]'s doc comment).
    keys: Vec<String>,
    callback: LuaRegistryKey,
    expr: bool,
    desc: Option<String>,
}

/// Process-wide id source for `vimcode.completion.register`.
///
/// Every other runtime registration (`register_timer_callback`, `register_
/// picker`, …) hands out ids via `PluginManager::next_handle_id`, a `Cell`
/// on `&self` — but completion sources are the one registration that must
/// also work at **load time** (mirroring `vimcode.keymap.set`'s dual
/// load-time/runtime path, see `PendingLuaKeymap`'s doc), where there is no
/// `&PluginManager` yet to call `next_handle_id` on — the `Lua` closures are
/// built in `setup_vimcode_api` before `PluginManager::new` has anywhere to
/// put a `Self` for them to capture. A free-standing atomic sidesteps that:
/// the id can be minted inside the closure itself, before it's known
/// whether this call will take the load-time (`PluginRegistrations`) or
/// runtime (`live_engine`) path, and either path's harvest/registration
/// step then just stores it rather than assigning a fresh one.
static NEXT_COMPLETION_SOURCE_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

fn next_completion_source_id() -> u64 {
    NEXT_COMPLETION_SOURCE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A `vimcode.completion.register` call harvested during load-time script
/// execution — same reason as [`PendingLuaKeymap`]: the engine-side
/// registration (needs `&PluginManager`) isn't reachable from inside the
/// Lua closure `exec()` is running.
struct PendingCompletionSource {
    id: u64,
    filetypes: Option<Vec<String>>,
    trigger_chars: Vec<char>,
    priority: i32,
    callback: LuaRegistryKey,
}

/// Metadata about a single plugin file / directory.
pub struct LoadedPlugin {
    pub name: String,
    #[allow(dead_code)]
    pub path: PathBuf,
    /// False when the plugin was skipped because it appears in `disabled_plugins`.
    pub enabled: bool,
    /// Non-None when the plugin produced an error at load time.
    pub error: Option<String>,
}

/// Data passed into (and modified by) Lua callbacks during a plugin call.
///
/// `cwd`, `buf_path`, `buf_rope` are inputs; the output fields start empty.
///
/// `buf_rope` holds a cheap clone of the active buffer's `Rope` (the ropey
/// `Rope` is reference-counted, so cloning is O(1)). Lua callers that ask
/// for line contents via `vimcode.buf.lines()` / `buf.line(n)` /
/// `buf.get_lines(s, e)` pay the `String` allocation only for the range
/// they actually read. Eager materialization of every line into a vector
/// on every plugin event can be a significant allocation; on large buffers
/// this approach is more efficient.
#[derive(Default)]
pub struct PluginCallContext {
    // ── Inputs ──────────────────────────────────────────────────────────────
    pub cwd: String,
    pub buf_path: Option<String>,
    pub buf_rope: Option<ropey::Rope>,
    /// Legacy eager-lines cache. Kept for back-compat with callers that
    /// populate it manually (e.g. tests); new code should leave it empty
    /// and read via `buf_rope`. The Lua API accessors fall back to this
    /// only when `buf_rope` is `None`.
    pub buf_lines: Vec<String>,
    /// Cursor line (1-indexed) in the active buffer.
    pub cursor_line: usize,
    /// Cursor column (1-indexed) in the active buffer.
    pub cursor_col: usize,
    /// Filesystem path for the current working directory (for git operations).
    pub cwd_path: Option<PathBuf>,
    /// Filesystem path for the active buffer (for git operations).
    pub buf_path_os: Option<PathBuf>,
    /// Whether the active buffer has unsaved changes.
    /// When false, `vimcode.git.blame_line()` skips piping the in-memory
    /// contents via `--contents -` and uses the faster committed-content path.
    pub buf_dirty: bool,
    /// Current mode name (e.g. "Normal", "Insert", "Visual").
    pub mode_name: String,
    /// Snapshot of registers: `char -> (content, is_linewise)`.
    pub registers_snapshot: HashMap<char, (String, bool)>,
    /// Snapshot of marks for the active buffer: `char -> (line, col)` (1-indexed).
    pub marks_snapshot: HashMap<char, (usize, usize)>,
    /// Filetype / language ID of the active buffer (e.g. "rust", "python").
    pub filetype: String,
    /// Snapshot of all settings as key-value string pairs.
    pub settings_snapshot: HashMap<String, String>,
    /// Snapshot of panel input field texts: panel_name → current text.
    pub panel_input_snapshot: HashMap<String, String>,
    /// `(first_line, last_line)` (1-indexed, inclusive) when this command was
    /// invoked with an explicit address range (e.g. `:'<,'>Name`, `:1,5Name`,
    /// `:%Name`). `None` when the command was called with no range.
    pub cmd_range: Option<(usize, usize)>,
    // ── Outputs written by callbacks ────────────────────────────────────────
    pub message: Option<String>,
    /// `(0-based line index, new text)` — applied by the engine after the call.
    pub set_lines: Vec<(usize, String)>,
    /// VimCode commands to execute after the call (e.g. `"w"` to save).
    pub run_commands: Vec<String>,
    /// Inline annotations to set: `(1-indexed line, annotation text)`.
    pub annotate_lines: Vec<(usize, String)>,
    /// When true, all existing line annotations are cleared first.
    pub clear_annotations: bool,
    /// Requests to run shell commands in background threads.
    pub async_shell_requests: Vec<AsyncShellRequest>,
    /// Set cursor position: `(line, col)` (1-indexed). Applied with bounds clamping.
    pub set_cursor: Option<(usize, usize)>,
    /// Settings to apply: `(key, value)` pairs processed via `Settings::set_value_str()`.
    pub set_settings: Vec<(String, String)>,
    /// Lines to insert: `(1-indexed line, text)`. Inserted before the given line.
    pub insert_lines: Vec<(usize, String)>,
    /// Lines to delete: 1-indexed line numbers (processed in reverse order).
    pub delete_lines: Vec<usize>,
    /// Registers to set: `(char, content, is_linewise)`.
    pub set_registers: Vec<(char, String, bool)>,
    /// Comment style overrides: `(lang_id, line, block_open, block_close)`.
    pub comment_style_overrides: Vec<(String, String, String, String)>,
    /// Scratch buffers to open after the callback returns.
    pub scratch_buffers: Vec<ScratchBufferRequest>,
    /// Extension panel registrations collected during script init.
    pub panel_registrations: Vec<PanelRegistration>,
    /// Extension panel item updates: `(panel_name, section_name, items)`.
    pub panel_set_items: Vec<(String, String, Vec<ExtPanelItem>)>,
    /// Panel hover content registrations: `(panel_name, item_id, markdown)`.
    pub panel_hover_entries: Vec<(String, String, String)>,
    /// Panel help bindings: `(panel_name, [(key, description)])`.
    pub panel_help_entries: Vec<(String, Vec<(String, String)>)>,
    /// Panel input field text values to set: `(panel_name, text)`.
    pub panel_input_values: Vec<(String, String)>,
    /// Native context menu entries declared via
    /// `vimcode.panel.set_context_menu(panel, items)`: `(panel_name, items)`.
    /// Read by `Engine::open_ext_panel_context_menu` immediately after it
    /// fires `panel_context_menu` — a no-op outside that call.
    pub panel_context_menu_items: Vec<(String, Vec<PanelContextMenuEntry>)>,
    /// `vimcode.ui.refresh(name)` requests — view names whose `render` callback
    /// should run again after this call returns.
    pub plugin_view_refresh: Vec<String>,
    /// Editor hover content registrations: `(0-indexed line, markdown)`.
    pub editor_hover_entries: Vec<(usize, String)>,
    /// Panel reveal request: `(panel_name, section_name, item_id)`.
    /// Causes the sidebar to switch to the named panel and highlight the item.
    pub panel_reveal_request: Option<(String, String, String)>,
    /// Commit file diff request: `(hash, rel_path)`.
    /// Opens a side-by-side diff of the file at `hash` vs `hash~1`.
    pub commit_file_diff: Option<(String, String)>,
    /// URLs to open in the default browser.
    pub open_urls: Vec<String>,
    /// Key sequences to feed into the engine (parsed like `send_keys`).
    pub feedkeys_sequences: Vec<String>,
    /// Range-based line replacements: `(start_0idx, end_0idx, replacement_lines)`.
    /// Replaces lines `[start, end)` with the given lines (Neovim-compatible).
    pub set_lines_range: Vec<(usize, usize, Vec<String>)>,
}

/// Optional human-readable metadata for a `vimcode.command()` registration.
/// `title`/`category` affect only the command palette — `title` is shown
/// instead of the bare `:name`, and `category` prefixes it ("Category:
/// Title"). `menu` names the top-level menu-bar menu (matched by label,
/// e.g. `"File"`) the command also appears in as a menu item; `context_menu`
/// names a `vimcode.ui.register_view` view whose right-clicked row offers
/// the command in its native context menu. None of these affect `:name`
/// ex-dispatch or `vimcode.keymap` binding — selecting the command from
/// either menu runs it through the same `execute_command` path `:name` and
/// the palette use.
#[derive(Debug, Clone, Default)]
pub struct PluginCommandMeta {
    pub title: Option<String>,
    pub category: Option<String>,
    pub menu: Option<String>,
    pub context_menu: Option<String>,
}

/// One row of [`PluginManager::command_entries`]: a registered command's
/// name alongside its palette/menu-bar/context-menu-facing metadata.
#[derive(Debug, Clone)]
pub struct PluginCommandEntry {
    pub name: String,
    pub title: Option<String>,
    pub category: Option<String>,
    pub menu: Option<String>,
    pub context_menu: Option<String>,
    /// File-stem name of the plugin script that registered this command
    /// (e.g. `"sql_tool"` for an extension's `sql_tool.lua`). `None` only
    /// if the command predates `command_sources` tracking somehow leaving
    /// no entry — not reachable through `load_one_plugin`'s harvest path.
    pub source: Option<String>,
}

/// One plugin's worth of user-facing contributions, as surfaced by
/// [`PluginManager::contributions_for_plugin`] in the Extensions panel's
/// "Provides" listing.
#[derive(Debug, Clone, Default)]
pub struct PluginContributions {
    /// Commands this plugin registered, sorted by name (same rows
    /// [`PluginManager::command_entries`] returns, pre-filtered to this
    /// plugin).
    pub commands: Vec<PluginCommandEntry>,
    /// `(mode, lhs, desc)` for every legacy `vimcode.keymap(mode, key, fn)`
    /// keymap this plugin registered. `desc` is always `None` — the legacy
    /// call form has no `opts.desc`.
    pub keymaps: Vec<(String, String, Option<String>)>,
    /// Display titles of activity-bar panels this plugin registered
    /// (`vimcode.panel.register` and sidebar-visible `vimcode.ui.
    /// register_view` views alike).
    pub panels: Vec<String>,
    /// Display titles of every `vimcode.ui.register_view` view this
    /// plugin registered, sidebar-visible or tab-only.
    pub views: Vec<String>,
}

// ─── Internal registration accumulator ───────────────────────────────────────

/// Stored in Lua app_data during a plugin's top-level execution so that
/// `vimcode.command()`, `vimcode.on()`, `vimcode.keymap()` calls can
/// accumulate registrations that the engine harvests afterwards.
#[derive(Default)]
struct PluginRegistrations {
    commands: HashMap<String, LuaRegistryKey>,
    /// `title`/`category` passed to the `opts` argument of
    /// `vimcode.command(name, fn, opts)`, keyed by the same `name` as
    /// `commands`. Absent for a command registered with no `opts` table.
    command_meta: HashMap<String, PluginCommandMeta>,
    keymaps: HashMap<(String, String), LuaRegistryKey>,
    hooks: HashMap<String, Vec<LuaRegistryKey>>,
    panels: Vec<PanelRegistration>,
    help_bindings: Vec<(String, Vec<(String, String)>)>,
    views: Vec<ViewRegistration>,
    lua_keymaps: Vec<PendingLuaKeymap>,
    completion_sources: Vec<PendingCompletionSource>,
}

// ─── Lua → picker vocabulary ─────────────────────────────────────────────────

/// Parse a `vimcode.picker.open`/`:set_items`/`:append` item's optional
/// `preview` table: `{ file = "path", line = 3 }` or `{ buffer = 0, line = 3 }`
/// (`file` wins if both are somehow present). `line` is 1-indexed, matching
/// every other line convention this API surface uses (module doc).
fn lua_table_to_picker_preview(t: &LuaTable) -> Option<PluginPickerPreview> {
    let line: Option<usize> = t.get::<_, i64>("line").ok().map(|n| n.max(1) as usize);
    if let Ok(file) = t.get::<_, String>("file") {
        if !file.is_empty() {
            return Some(PluginPickerPreview::File(PathBuf::from(file), line));
        }
    }
    if let Ok(buf) = t.get::<_, i64>("buffer") {
        return Some(PluginPickerPreview::Buffer(buf, line));
    }
    None
}

/// Parse one item table into a [`PluginPickerItemSpec`]. `data` is stashed in
/// the Lua registry as-is (any value, including `nil`/absent) so `on_select`
/// gets back exactly what the plugin put in, unmodified.
fn lua_table_to_picker_item_spec(lua: &Lua, t: &LuaTable) -> LuaResult<PluginPickerItemSpec> {
    let display: String = t.get("display").unwrap_or_default();
    let filter_text: Option<String> = t.get::<_, String>("filter_text").ok();
    let detail: Option<String> = t.get::<_, String>("detail").ok();
    let icon: Option<String> = t.get::<_, String>("icon").ok();
    let data = match t.get::<_, LuaValue>("data") {
        Ok(LuaValue::Nil) | Err(_) => None,
        Ok(v) => Some(lua.create_registry_value(v)?),
    };
    let preview = match t.get::<_, LuaTable>("preview") {
        Ok(pt) => lua_table_to_picker_preview(&pt),
        Err(_) => None,
    };
    Ok(PluginPickerItemSpec {
        display,
        filter_text,
        detail,
        icon,
        data,
        preview,
    })
}

/// Parse one `vimcode.completion.register`/`:complete()` item:
/// `{label, insert_text?, kind?, detail?, documentation?}`. `insert_text`
/// defaults to `label`; `kind` is parsed leniently (unknown strings fall
/// back to `Text`, see `CompletionItemKind::from_str_lenient`).
fn lua_table_to_completion_item_spec(row: &LuaTable) -> LuaResult<PluginCompletionItemSpec> {
    let label: String = row.get("label").map_err(|_| {
        LuaError::RuntimeError("completion item: \"label\" is required".to_string())
    })?;
    if label.is_empty() {
        return Err(LuaError::RuntimeError(
            "completion item: \"label\" must not be empty".to_string(),
        ));
    }
    let insert_text: String = row.get("insert_text").unwrap_or_else(|_| label.clone());
    let kind = row
        .get::<_, String>("kind")
        .ok()
        .map(|s| crate::core::completion::CompletionItemKind::from_str_lenient(&s))
        .unwrap_or_default();
    let detail: Option<String> = row.get("detail").ok();
    let documentation: Option<String> = row.get("documentation").ok();
    Ok(PluginCompletionItemSpec {
        label,
        insert_text,
        kind,
        detail,
        documentation,
    })
}

/// Parse a whole `vimcode.completion.register`/`:complete()` items array,
/// in order.
fn lua_table_to_completion_items(items: &LuaTable) -> LuaResult<Vec<PluginCompletionItemSpec>> {
    items
        .clone()
        .sequence_values::<LuaTable>()
        .map(|row| lua_table_to_completion_item_spec(&row?))
        .collect()
}

/// Parse a whole `items` array-table into specs, in order.
fn lua_table_to_picker_items(lua: &Lua, items: &LuaTable) -> LuaResult<Vec<PluginPickerItemSpec>> {
    items
        .clone()
        .sequence_values::<LuaTable>()
        .map(|row| lua_table_to_picker_item_spec(lua, &row?))
        .collect()
}

/// Build the handle `vimcode.picker.open` returns: `id` plus the four
/// live-update methods, every one an immediate-API call keyed by `id` —
/// mirrors `vimcode.loop.spawn`'s handle (`write`/`close_stdin`/`kill`).
fn make_picker_handle(lua: &Lua, id: u64) -> LuaResult<LuaTable<'_>> {
    let handle = lua.create_table()?;
    handle.set("id", id)?;
    handle.set(
        "set_items",
        lua.create_function(move |lua, (_self, items): (LuaValue, LuaTable)| {
            let specs = lua_table_to_picker_items(lua, &items)?;
            live_engine("vimcode.picker:set_items", move |e| {
                e.plugin_api_picker_set_items(id, specs, true)
            })
        })?,
    )?;
    handle.set(
        "append",
        lua.create_function(move |lua, (_self, items): (LuaValue, LuaTable)| {
            let specs = lua_table_to_picker_items(lua, &items)?;
            live_engine("vimcode.picker:append", move |e| {
                e.plugin_api_picker_set_items(id, specs, false)
            })
        })?,
    )?;
    handle.set(
        "set_loading",
        lua.create_function(move |_, (_self, loading): (LuaValue, bool)| {
            live_engine("vimcode.picker:set_loading", move |e| {
                e.plugin_api_picker_set_loading(id, loading)
            })
        })?,
    )?;
    handle.set(
        "close",
        lua.create_function(move |_, _self: LuaValue| {
            live_engine("vimcode.picker:close", move |e| {
                e.plugin_api_picker_close(id)
            })
        })?,
    )?;
    Ok(handle)
}

// ─── `vimcode.json` ───────────────────────────────────────────────────────────
//
// Hand-rolled `LuaValue <-> serde_json::Value` conversion rather than mlua's
// optional `serialize` feature (as `lua_table_to_view` above already does for
// the same reason): the errors are the ones a plugin author needs, the empty-
// table array/object ambiguity below needs an explicit decision this repo
// controls, and the parse can't be perturbed by an `mlua` feature flag.
//
// Lua has one table type for both JSON arrays and objects, so an *empty*
// table is genuinely ambiguous — `vimcode.json.encode({})` defaults to `"[]"`
// (Lua's `{}` is idiomatically "empty list" far more often than "empty
// object" in practice), and `vimcode.json.empty_object` is a sentinel value a
// plugin can pass instead (in place of, or as a table field's value) to force
// `"{}"`. `vimcode.json.null` is the parallel sentinel for a JSON `null`
// living *inside* a table — a bare Lua `nil` can't be stored as a table value
// at all (it deletes the key), so a real `nil`/`null` distinction needs its
// own marker, the same problem `vim.NIL` solves in Neovim. Both sentinels are
// plain empty tables created once per `Lua` and compared by reference
// (`Table`'s `PartialEq` is `rawequal`) — nothing else in this Lua state can
// construct a table `==` to them.

const JSON_NULL_REGISTRY_KEY: &str = "vimcode_json_null_sentinel";
const JSON_EMPTY_OBJECT_REGISTRY_KEY: &str = "vimcode_json_empty_object_sentinel";

/// Convert a Lua value into a [`serde_json::Value`], honouring the `null`/
/// `empty_object` sentinels described above.
fn lua_value_to_json(lua: &Lua, v: LuaValue) -> LuaResult<serde_json::Value> {
    if let LuaValue::Table(ref t) = v {
        if let Ok(null_sentinel) = lua.named_registry_value::<LuaTable>(JSON_NULL_REGISTRY_KEY) {
            if *t == null_sentinel {
                return Ok(serde_json::Value::Null);
            }
        }
        if let Ok(empty_obj) = lua.named_registry_value::<LuaTable>(JSON_EMPTY_OBJECT_REGISTRY_KEY)
        {
            if *t == empty_obj {
                return Ok(serde_json::Value::Object(serde_json::Map::new()));
            }
        }
    }
    match v {
        LuaValue::Nil => Ok(serde_json::Value::Null),
        LuaValue::Boolean(b) => Ok(serde_json::Value::Bool(b)),
        LuaValue::Integer(i) => Ok(serde_json::Value::Number(i.into())),
        LuaValue::Number(n) => {
            if !n.is_finite() {
                return Err(LuaError::RuntimeError(
                    "vimcode.json.encode: cannot encode NaN/Infinity".to_string(),
                ));
            }
            Ok(serde_json::Number::from_f64(n)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null))
        }
        LuaValue::String(s) => Ok(serde_json::Value::String(s.to_str()?.to_string())),
        LuaValue::Table(t) => json_encode_table(lua, &t),
        other => Err(LuaError::RuntimeError(format!(
            "vimcode.json.encode: cannot encode a Lua {}",
            other.type_name()
        ))),
    }
}

/// Encode a plain (non-sentinel) Lua table: a 1..n contiguous integer-keyed
/// table becomes a JSON array, anything else (including an empty table —
/// see the module doc above) becomes a JSON object.
fn json_encode_table(lua: &Lua, t: &LuaTable) -> LuaResult<serde_json::Value> {
    let len = t.raw_len();
    if len > 0 {
        let mut is_array = true;
        for pair in t.clone().pairs::<LuaValue, LuaValue>() {
            let (k, _) = pair?;
            let in_range = match k {
                LuaValue::Integer(i) => i >= 1 && (i as usize) <= len,
                LuaValue::Number(n) => n.fract() == 0.0 && n >= 1.0 && (n as usize) <= len,
                _ => false,
            };
            if !in_range {
                is_array = false;
                break;
            }
        }
        if is_array {
            let mut items = Vec::with_capacity(len);
            for i in 1..=len {
                let v: LuaValue = t.get(i)?;
                items.push(lua_value_to_json(lua, v)?);
            }
            return Ok(serde_json::Value::Array(items));
        }
    }
    if len == 0 && t.clone().pairs::<LuaValue, LuaValue>().next().is_none() {
        // Ambiguous empty table, no explicit sentinel — see module doc.
        return Ok(serde_json::Value::Array(Vec::new()));
    }
    let mut map = serde_json::Map::new();
    for pair in t.clone().pairs::<LuaValue, LuaValue>() {
        let (k, v) = pair?;
        let key = match k {
            LuaValue::String(s) => s.to_str()?.to_string(),
            LuaValue::Integer(i) => i.to_string(),
            LuaValue::Number(n) => n.to_string(),
            other => {
                return Err(LuaError::RuntimeError(format!(
                    "vimcode.json.encode: unsupported table key type {}",
                    other.type_name()
                )))
            }
        };
        map.insert(key, lua_value_to_json(lua, v)?);
    }
    Ok(serde_json::Value::Object(map))
}

/// Convert a [`serde_json::Value`] into a Lua value, the inverse of
/// [`lua_value_to_json`] (including the `null`/`empty_object` sentinels, so
/// `encode(decode(s))` round-trips `"{}"` and `"null"` back to themselves).
fn json_to_lua_value<'lua>(lua: &'lua Lua, v: &serde_json::Value) -> LuaResult<LuaValue<'lua>> {
    match v {
        serde_json::Value::Null => Ok(LuaValue::Table(
            lua.named_registry_value::<LuaTable>(JSON_NULL_REGISTRY_KEY)?,
        )),
        serde_json::Value::Bool(b) => Ok(LuaValue::Boolean(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(LuaValue::Integer(i))
            } else {
                Ok(LuaValue::Number(n.as_f64().unwrap_or(0.0)))
            }
        }
        serde_json::Value::String(s) => Ok(LuaValue::String(lua.create_string(s)?)),
        serde_json::Value::Array(items) => {
            let t = lua.create_table()?;
            for (i, item) in items.iter().enumerate() {
                t.set(i + 1, json_to_lua_value(lua, item)?)?;
            }
            Ok(LuaValue::Table(t))
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return Ok(LuaValue::Table(lua.named_registry_value::<LuaTable>(
                    JSON_EMPTY_OBJECT_REGISTRY_KEY,
                )?));
            }
            let t = lua.create_table()?;
            for (k, val) in map {
                t.set(k.clone(), json_to_lua_value(lua, val)?)?;
            }
            Ok(LuaValue::Table(t))
        }
    }
}

// ─── Plugin-scoped storage ────────────────────────────────────────────────────
//
// One JSON file per (plugin, scope): `<vimcode data dir>/plugin_storage/
// <plugin>/store.json` for the global scope, `.../<plugin>/workspaces/
// <hash of cwd>/store.json` for the per-workspace scope (`{workspace = true}`
// in `get`/`set`/`delete`/`keys`'s optional `opts`). Values round-trip through
// the exact same `lua_value_to_json`/`json_to_lua_value` `vimcode.json` uses,
// so "values are JSON-serialisable" is enforced for free, with the same
// errors. Writes go through a temp-file-then-rename so a crash mid-write
// can't leave a torn/partial file — `std::fs::rename` replaces the
// destination atomically on every platform vimcode ships for (Windows'
// `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` behind `std::fs::rename` included).
//
// Namespacing (`plugins can't read each other's data`) is resolved from the
// Lua *call stack*, not a separately-tracked "current plugin" field: see
// [`current_plugin_chunk_name`]'s doc for why that works even from inside a
// callback fired long after load time, with no changes needed to any of
// `PluginManager`'s existing registration paths.

/// Identify which plugin's Lua chunk is calling right now by walking the
/// interpreter's call stack (`Lua::inspect_stack`) up from the native
/// `vimcode.storage.*` function currently executing (level 0) until a Lua
/// (or "main" chunk) frame is found. That frame's `source` is exactly the
/// chunk name `PluginManager::load_one_plugin` set via `.set_name(name)` —
/// the plugin's own file/directory stem — because a Lua closure's `source`
/// is fixed at the point it was *defined*, not where/when it is *called*.
///
/// This is what makes storage calls "just work" identically whether they
/// happen at top-level load time (no `PluginCallContext`/live engine exists
/// yet) or from inside a command/timer/spawn/http callback fired much later:
/// no separate bookkeeping is needed across any of `PluginManager`'s existing
/// registration kinds, because the answer is derived fresh from wherever the
/// call is actually coming from.
fn current_plugin_chunk_name(lua: &Lua) -> Option<String> {
    for level in 1..16 {
        let dbg = lua.inspect_stack(level)?;
        let src = dbg.source();
        if src.what == "Lua" || src.what == "main" {
            return src.source.map(|s| s.into_owned());
        }
    }
    None
}

fn storage_no_plugin_err() -> LuaError {
    LuaError::RuntimeError("vimcode.storage: must be called from plugin code".to_string())
}

fn storage_opt_workspace(opts: &Option<LuaTable>) -> bool {
    opts.as_ref()
        .and_then(|o| o.get::<_, bool>("workspace").ok())
        .unwrap_or(false)
}

/// Turn an arbitrary plugin name into a safe single path component —
/// defensive only (plugin names already come from `file_stem()`/`file_name()`
/// in `load_plugins_dir`, so they can't contain a path separator in
/// practice), but cheap enough to apply unconditionally rather than trust it.
fn sanitize_storage_component(name: &str) -> String {
    if name.is_empty() {
        return "_".to_string();
    }
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A short, filesystem-safe key derived from the current working directory,
/// used to shard `{workspace = true}` storage by workspace. Uses
/// `std::env::current_dir()` (not `Engine::cwd`) so this resolves
/// identically whether called at plugin-load time (no live engine loaned
/// yet) or from any later callback.
fn workspace_storage_key() -> String {
    use sha2::{Digest, Sha256};
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let digest = Sha256::digest(cwd.to_string_lossy().as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn plugin_storage_path(plugin: &str, workspace: bool) -> PathBuf {
    let base = crate::core::paths::vimcode_data_dir()
        .join("plugin_storage")
        .join(sanitize_storage_component(plugin));
    if workspace {
        base.join("workspaces")
            .join(workspace_storage_key())
            .join("store.json")
    } else {
        base.join("store.json")
    }
}

/// Read `path`'s JSON object into a map. Missing file, unreadable file, or a
/// file that isn't a JSON object (corrupt/foreign content) all fall back to
/// an empty map rather than erroring — `get`/`keys` degrade to "nothing
/// stored yet", and a subsequent `set` self-heals the file on its next write.
fn load_storage_map(path: &Path) -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

/// Write `map` to `path` atomically: serialize to a sibling `.tmp` file, then
/// `rename` it over `path`. The rename is what makes this atomic — a reader
/// (or a crash) never observes a partially-written file.
fn save_storage_map(
    path: &Path,
    map: &serde_json::Map<String, serde_json::Value>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec(map).map_err(std::io::Error::other)?;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, &data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ─── PluginManager implementation ────────────────────────────────────────────

impl PluginManager {
    /// Create a new `PluginManager` and set up the `vimcode.*` Lua API.
    pub fn new() -> LuaResult<Self> {
        let lua = Lua::new();
        let ui_sandboxes: UiSandboxes = Rc::new(RefCell::new(HashMap::new()));
        Self::setup_vimcode_api(&lua, &ui_sandboxes)?;
        let ui_state = Rc::new(PluginUiState::default());
        // `LuaUi::with_lua` takes ownership of `lua` and installs `ui.widget`/
        // `ui.tree` onto it alongside the `vimcode` global `setup_vimcode_api`
        // just installed — one VM, both namespaces. `mlua::Lua` has no public
        // way to mint a second handle onto the same state (no `Clone`), so
        // `Self::lua` below reads it back out through `lua_ui.lua()` rather
        // than this struct holding its own `Lua` field.
        let lua_ui = LuaUi::with_lua(lua, Rc::new(PluginUiHost(Rc::clone(&ui_state))))?;
        // Wrap the `ui.widget`/`ui.tree` globals `LuaUi::with_lua` just
        // installed so every call is checked against the calling plugin's
        // `UiSandbox` (if any) before reaching `quadraui_lua`'s own
        // kind/schema validation — this can only happen *after* `with_lua`
        // installs the originals, which is why it isn't folded into
        // `setup_vimcode_api` above (that runs before the `ui` global
        // exists at all).
        Self::wrap_ui_widget_with_sandbox(lua_ui.lua(), &ui_sandboxes)?;
        Self::wrap_ui_tree_with_sandbox(lua_ui.lua(), &ui_sandboxes)?;
        Ok(Self {
            lua_ui,
            ui_state,
            ui_sandboxes,
            plugins: Vec::new(),
            commands: HashMap::new(),
            command_meta: HashMap::new(),
            command_sources: HashMap::new(),
            keymaps: HashMap::new(),
            legacy_keymap_sources: HashMap::new(),
            hooks: HashMap::new(),
            panels: HashMap::new(),
            panel_sources: HashMap::new(),
            help_bindings: HashMap::new(),
            views: HashMap::new(),
            view_sources: HashMap::new(),
            lua_keymap_sources: HashMap::new(),
            raw_lua_keymaps: Vec::new(),
            lua_keymap_callbacks: RefCell::new(HashMap::new()),
            lua_keymap_next_id: Cell::new(0),
            write_handlers: RefCell::new(HashMap::new()),
            timer_callbacks: RefCell::new(HashMap::new()),
            platform_dialog_callbacks: RefCell::new(HashMap::new()),
            spawn_callbacks: RefCell::new(HashMap::new()),
            next_handle_id: Cell::new(0),
            pickers: RefCell::new(HashMap::new()),
            http_callbacks: RefCell::new(HashMap::new()),
            completion_sources: RefCell::new(HashMap::new()),
            terminal_callbacks: RefCell::new(HashMap::new()),
            fs_callbacks: RefCell::new(HashMap::new()),
        })
    }

    /// The one `mlua::Lua` this manager and its `quadraui_lua` embedding
    /// both run in — see [`Self::new`] for why it is read back out through
    /// `lua_ui` rather than a field of its own.
    fn lua(&self) -> &Lua {
        self.lua_ui.lua()
    }

    /// Replaces the `ui.widget` global on `lua` (just installed by
    /// `quadraui_lua::LuaUi::with_lua`) with a wrapper that checks the
    /// calling plugin's [`UiSandbox`] — via [`current_ui_sandbox`] — before
    /// delegating to the original. A kind not in that sandbox's `kinds`
    /// never reaches `quadraui_lua`'s own schema validation at all; it
    /// raises [`ui_sandbox_denied`] instead, naming the kind.
    fn wrap_ui_widget_with_sandbox(lua: &Lua, sandboxes: &UiSandboxes) -> LuaResult<()> {
        let ui_tbl: LuaTable = lua.globals().get("ui")?;
        let inner_widget: LuaFunction = ui_tbl.get("widget")?;
        // `inner_widget` is a `Function<'lua>` tied to this call's own `&Lua`
        // borrow, which doesn't outlive this function body — too short-lived
        // to move into the `'static` closure `create_function` below needs.
        // Stashing it as a `LuaRegistryKey` (no lifetime) and pulling it back
        // out fresh on every call, through *that* call's own `&Lua`, is the
        // same pattern this module already uses to carry a callback across a
        // call boundary (see `http_callbacks`/`timer_callbacks` etc.).
        let inner_widget_key = lua.create_registry_value(inner_widget)?;
        let sandboxes = Rc::clone(sandboxes);
        let wrapped =
            lua.create_function(move |lua, (kind, props): (String, Option<LuaTable>)| {
                if let Some(sandbox) = current_ui_sandbox(lua, &sandboxes) {
                    if !sandbox.kinds.contains(&kind) {
                        return Err(ui_sandbox_denied("ui kind", "kinds", &kind));
                    }
                }
                let inner_widget: LuaFunction = lua.registry_value(&inner_widget_key)?;
                inner_widget.call::<_, LuaValue>((kind, props))
            })?;
        ui_tbl.set("widget", wrapped)?;
        Ok(())
    }

    /// Like [`Self::wrap_ui_widget_with_sandbox`], but for the `ui.tree`
    /// global: a kind not in the calling plugin's sandbox `kinds` (by the
    /// same `"tree"` convention [`UiConfig`](crate::core::extensions::UiConfig)'s
    /// own doc example uses) is denied before reaching `quadraui_lua`'s own
    /// `LayoutNode` schema validation. `ui.tree` takes one `LuaTable`
    /// argument (a node, not a `(kind, props)` pair), so the sandbox check
    /// here is keyed on the literal string `"tree"` rather than on anything
    /// read out of the call.
    fn wrap_ui_tree_with_sandbox(lua: &Lua, sandboxes: &UiSandboxes) -> LuaResult<()> {
        let ui_tbl: LuaTable = lua.globals().get("ui")?;
        let inner_tree: LuaFunction = ui_tbl.get("tree")?;
        let inner_tree_key = lua.create_registry_value(inner_tree)?;
        let sandboxes = Rc::clone(sandboxes);
        let wrapped = lua.create_function(move |lua, node: LuaTable| {
            if let Some(sandbox) = current_ui_sandbox(lua, &sandboxes) {
                if !sandbox.kinds.contains("tree") {
                    return Err(ui_sandbox_denied("ui kind", "kinds", "tree"));
                }
            }
            let inner_tree: LuaFunction = lua.registry_value(&inner_tree_key)?;
            inner_tree.call::<_, LuaValue>(node)
        })?;
        ui_tbl.set("tree", wrapped)?;
        Ok(())
    }

    /// Scan `dir` for `.lua` files and `*/init.lua` directories, load each one.
    /// Files whose stem appears in `disabled` are recorded but not executed.
    pub fn load_plugins_dir(&mut self, dir: &Path, disabled: &[String]) {
        let scanned = Self::scan_plugin_dir(dir);
        self.load_scanned_plugins(scanned, disabled);
    }

    /// Like [`Self::load_plugins_dir`], but for one installed extension's
    /// directory: registers `manifest`'s `[ui]` allow-list
    /// ([`UiSandbox::from_manifest`]) for every plugin name this scan is
    /// about to load *before* loading any of them, so a `ui.widget` /
    /// host-service call made at a script's own top level (not just from a
    /// callback fired later) is already gated the instant it runs.
    ///
    /// Scans `dir` once (via [`Self::scan_plugin_dir`]) and shares that
    /// result with [`Self::load_scanned_plugins`], rather than calling
    /// `load_plugins_dir` (which would scan `dir` again) — the extra scan
    /// is harmless, but sharing one result rules out the two ever
    /// disagreeing about what's in `dir`.
    pub fn load_extension_dir(
        &mut self,
        dir: &Path,
        disabled: &[String],
        manifest: &ExtensionManifest,
    ) {
        let sandbox = UiSandbox::from_manifest(manifest);
        let scanned = Self::scan_plugin_dir(dir);
        for (_, name) in &scanned {
            self.ui_sandboxes
                .borrow_mut()
                .insert(name.clone(), sandbox.clone());
        }
        self.load_scanned_plugins(scanned, disabled);
    }

    /// Loads every `(path, name)` pair [`Self::scan_plugin_dir`] produced —
    /// the shared tail of [`Self::load_plugins_dir`] and
    /// [`Self::load_extension_dir`], so scanning a directory and loading
    /// what was scanned stay one call each instead of two call sites each
    /// re-deriving "what's in this directory" independently.
    fn load_scanned_plugins(&mut self, scanned: Vec<(PathBuf, String)>, disabled: &[String]) {
        for (path, name) in scanned {
            let enabled = !disabled.iter().any(|d| d == &name);
            self.load_one_plugin(&path, &name, enabled);
        }
    }

    /// The `(path to load, plugin/chunk name it will load as)` pairs
    /// [`Self::load_plugins_dir`] would load from `dir`, in the same sorted
    /// order — one `.lua` file per top-level entry, or a directory whose
    /// `init.lua` exists (named after the directory, not `"init"`).
    /// Doesn't look at `disabled`: a disabled plugin still gets a name here
    /// (and, via [`Self::load_extension_dir`], a registered sandbox) even
    /// though [`Self::load_one_plugin`] won't execute it.
    fn scan_plugin_dir(dir: &Path) -> Vec<(PathBuf, String)> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();

        let mut out = Vec::new();
        for path in paths {
            if path.extension().map(|e| e == "lua").unwrap_or(false) {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.push((path, name));
            } else if path.is_dir() {
                let init = path.join("init.lua");
                if init.exists() {
                    let name = path
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    out.push((init, name));
                }
            }
        }
        out
    }

    /// Execute a single plugin file and harvest its registrations.
    fn load_one_plugin(&mut self, path: &Path, name: &str, enabled: bool) {
        if !enabled {
            self.plugins.push(LoadedPlugin {
                name: name.to_string(),
                path: path.to_path_buf(),
                enabled: false,
                error: None,
            });
            return;
        }

        let code = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(e) => {
                self.plugins.push(LoadedPlugin {
                    name: name.to_string(),
                    path: path.to_path_buf(),
                    enabled: true,
                    error: Some(format!("read error: {e}")),
                });
                return;
            }
        };

        // Install registration accumulator so vimcode.command/on/keymap can write to it.
        self.lua().set_app_data(PluginRegistrations::default());

        let result = self.lua().load(&code).set_name(name).exec();

        // Harvest whatever was registered before any error.
        if let Some(reg) = self.lua().remove_app_data::<PluginRegistrations>() {
            for (cmd_name, key) in reg.commands {
                self.command_sources
                    .insert(cmd_name.clone(), name.to_string());
                self.commands.insert(cmd_name, key);
            }
            for (cmd_name, meta) in reg.command_meta {
                self.command_meta.insert(cmd_name, meta);
            }
            for (km, key) in reg.keymaps {
                self.legacy_keymap_sources
                    .insert(km.clone(), name.to_string());
                self.keymaps.insert(km, key);
            }
            for (event, keys) in reg.hooks {
                self.hooks.entry(event).or_default().extend(keys);
            }
            for panel in reg.panels {
                self.panel_sources
                    .insert(panel.name.clone(), name.to_string());
                self.panels.insert(panel.name.clone(), panel);
            }
            for (panel_name, bindings) in reg.help_bindings {
                self.help_bindings.insert(panel_name, bindings);
            }
            // A view-backed panel is registered in `panels` like any other
            // (so the activity bar and `Engine::ext_panels` need no new path)
            // *and* in `views`, whose presence is what makes the sidebar paint a
            // `quadraui::Form` instead of tree rows — unless `sidebar = false`
            // made it tab-only, in which case it is registered only in
            // `views`: `open_view` still works, but there is no activity-bar
            // panel to click into.
            for view in reg.views {
                let view_name = view.panel.name.clone();
                let title = view.panel.title.clone();
                self.view_sources
                    .insert(view_name.clone(), name.to_string());
                if view.sidebar {
                    self.panel_sources
                        .insert(view_name.clone(), name.to_string());
                    self.panels.insert(view_name.clone(), view.panel);
                }
                self.views.insert(
                    view_name,
                    StoredView {
                        render: view.render,
                        on_event: view.on_event,
                        title,
                    },
                );
            }
            // `vimcode.keymap.set` calls made at load time. Assign
            // each an id now (needs `&mut self`, unavailable from inside the
            // Lua closure that ran during `exec()` above) and stash the
            // resulting `UserKeymap` for `Engine::set_plugin_manager` to
            // leader-expand and merge into `user_keymaps`. `lua_keymap_sources`
            // is keyed by this same id (not `(mode, lhs)`), so it stays valid
            // after that merge consumes `raw_lua_keymaps` and leader-expands
            // the lhs.
            for pending in reg.lua_keymaps {
                let id = self.register_lua_keymap(pending.callback, pending.expr);
                self.lua_keymap_sources.insert(id, name.to_string());
                self.raw_lua_keymaps.push(UserKeymap {
                    mode: pending.mode,
                    noremap: true,
                    keys: pending.keys,
                    action: UserKeymapAction::Lua(id),
                    buffer: None,
                    desc: pending.desc,
                });
            }
            // `vimcode.completion.register` calls made at load time
            // — same shape as the `lua_keymaps` harvest above, just with no
            // later leader-expansion/merge step needed.
            for pending in reg.completion_sources {
                self.register_completion_source(
                    pending.id,
                    pending.filetypes,
                    pending.trigger_chars,
                    pending.priority,
                    pending.callback,
                );
            }
        }

        let error = result.err().map(|e| e.to_string());
        self.plugins.push(LoadedPlugin {
            name: name.to_string(),
            path: path.to_path_buf(),
            enabled: true,
            error,
        });
    }

    // ─── Dispatch helpers ──────────────────────────────────────────────────

    /// Execute a registered `:Command`. Returns `(found, updated_context)`.
    pub fn call_command(
        &self,
        name: &str,
        args: &str,
        ctx: PluginCallContext,
    ) -> (bool, PluginCallContext) {
        let Some(key) = self.commands.get(name) else {
            return (false, ctx);
        };
        self.lua().set_app_data(ctx);
        if let Ok(f) = self.lua().registry_value::<LuaFunction>(key) {
            let _ = f.call::<String, ()>(args.to_string());
        }
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (true, ctx)
    }

    /// Every `vimcode.command()`-registered command, with its optional
    /// palette title/category, sorted by name for a stable command-palette
    /// listing.
    pub fn command_entries(&self) -> Vec<PluginCommandEntry> {
        let mut entries: Vec<PluginCommandEntry> = self
            .commands
            .keys()
            .map(|name| {
                let meta = self.command_meta.get(name);
                PluginCommandEntry {
                    name: name.clone(),
                    title: meta.and_then(|m| m.title.clone()),
                    category: meta.and_then(|m| m.category.clone()),
                    menu: meta.and_then(|m| m.menu.clone()),
                    context_menu: meta.and_then(|m| m.context_menu.clone()),
                    source: self.command_sources.get(name).cloned(),
                }
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
    }

    /// Return true if at least one hook is registered for `event`.
    /// Use this to skip expensive context construction when no hooks exist.
    pub fn has_event_hooks(&self, event: &str) -> bool {
        self.hooks
            .get(event)
            .map(|h| !h.is_empty())
            .unwrap_or(false)
    }

    /// Fire all hooks registered for `event`. Returns the updated context.
    pub fn call_event(&self, event: &str, arg: &str, ctx: PluginCallContext) -> PluginCallContext {
        let Some(hooks) = self.hooks.get(event) else {
            return ctx;
        };
        if hooks.is_empty() {
            return ctx;
        }
        self.lua().set_app_data(ctx);
        for key in hooks {
            if let Ok(f) = self.lua().registry_value::<LuaFunction>(key) {
                let _ = f.call::<String, ()>(arg.to_string());
            }
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Delivers `event` to whatever `handle:on` Lua callback a `ui.widget`/
    /// `ui.tree` descriptor registered for it
    /// (`quadraui_lua::LuaUi::dispatch_event`), with `ctx` installed as
    /// app data for the callback's whole run — exactly the `call_command`/
    /// `call_event` pattern above, so a callback that calls
    /// `vimcode.buffer.*`/`vimcode.loop.*`/`vimcode.http.*` reaches the same
    /// immediate API those do. A callback error is caught inside
    /// `quadraui_lua` itself and queued via [`Self::take_ui_errors`] —
    /// never propagated here, never a panic.
    pub fn dispatch_ui_event(
        &self,
        event: &quadraui::UiEvent,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        self.lua_ui.dispatch_event(event);
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// The kind and current retained descriptor for a `ui.widget`/`ui.tree`
    /// id, if an extension has built one — the host's only read access into
    /// `quadraui_lua`'s retained `Store`.
    pub fn ui_widget(&self, id: &str) -> Option<(String, serde_json::Value)> {
        self.lua_ui.widget(quadraui::WidgetId::new(id))
    }

    /// Drains every error `quadraui_lua` reported through
    /// [`PluginUiHost::report_error`] since the last call — an isolated
    /// `handle:on` callback failure, caught inside `quadraui_lua` with no
    /// Lua call stack left to raise into by the time it's caught.
    pub fn take_ui_errors(&self) -> Vec<String> {
        std::mem::take(&mut self.ui_state.errors.borrow_mut())
    }

    /// Whether a `ui.widget`/`handle:set`/... mutation (or a dispatched
    /// event's own callback) asked the host to repaint since the last call
    /// — `true` exactly once per repaint-worthy change, reset by this call.
    /// Placement/painting a changed tree is a later child; this is the
    /// plumbing for it.
    pub fn take_ui_repaint_requested(&self) -> bool {
        self.ui_state.repaint_requested.replace(false)
    }

    /// Drains every callback `quadraui_lua` asked to run again via
    /// `schedule_callback` since the last call. Nothing in this crate runs
    /// one yet — the host decides how (a timer, an idle task) in a later
    /// child; for now this exists so the registered callback's
    /// `LuaRegistryKey` is at least reachable, not leaked for the life of
    /// the process.
    pub fn take_ui_scheduled_callbacks(&self) -> Vec<mlua::RegistryKey> {
        std::mem::take(&mut self.ui_state.scheduled_callbacks.borrow_mut())
    }

    /// Check if an operatorfunc has been registered via `vimcode.set_operatorfunc()`.
    #[allow(dead_code)]
    pub fn has_operatorfunc(&self) -> bool {
        self.lua()
            .named_registry_value::<LuaRegistryKey>("__operatorfunc")
            .is_ok()
    }

    /// Call the registered operatorfunc with the given motion type ("line", "char", "block").
    /// Returns the updated context with any modifications made by the callback.
    pub fn call_operatorfunc(
        &self,
        motion_type: &str,
        ctx: PluginCallContext,
    ) -> (bool, PluginCallContext) {
        let key = match self
            .lua()
            .named_registry_value::<LuaRegistryKey>("__operatorfunc")
        {
            Ok(k) => k,
            Err(_) => return (false, ctx),
        };
        self.lua().set_app_data(ctx);
        if let Ok(f) = self.lua().registry_value::<LuaFunction>(&key) {
            let _ = f.call::<String, ()>(motion_type.to_string());
        }
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (true, ctx)
    }

    /// Check if any registered keymap for `mode` starts with `prefix`.
    pub fn has_keymap_prefix(&self, mode: &str, prefix: &str) -> bool {
        self.keymaps
            .keys()
            .any(|(m, k)| m == mode && k.starts_with(prefix))
    }

    /// Execute a registered keymap for `(mode, key)`. Returns `(found, updated_context)`.
    pub fn call_keymap(
        &self,
        mode: &str,
        key: &str,
        ctx: PluginCallContext,
    ) -> (bool, PluginCallContext) {
        let Some(reg_key) = self.keymaps.get(&(mode.to_string(), key.to_string())) else {
            return (false, ctx);
        };
        self.lua().set_app_data(ctx);
        if let Ok(f) = self.lua().registry_value::<LuaFunction>(reg_key) {
            let _ = f.call::<(), ()>(());
        }
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (true, ctx)
    }

    // ─── `vimcode.keymap.set` keymaps ──────────────────────────────────────

    /// Take every load-time `vimcode.keymap.set` registration, for
    /// `Engine::set_plugin_manager` to leader-expand and merge into
    /// `user_keymaps`. Leaves `raw_lua_keymaps` empty — called exactly once,
    /// right after `PluginManager::new`'s plugin-loading is done.
    pub(crate) fn take_raw_lua_keymaps(&mut self) -> Vec<UserKeymap> {
        std::mem::take(&mut self.raw_lua_keymaps)
    }

    /// Register a Lua keymap callback and return the id a
    /// [`UserKeymapAction::Lua`] carries. Called both at load-time harvest
    /// (`&mut self`, coerces fine) and at runtime from the immediate API
    /// (only `&PluginManager` available, hence the `RefCell`).
    fn register_lua_keymap(&self, callback: LuaRegistryKey, expr: bool) -> u64 {
        let id = self.lua_keymap_next_id.get();
        self.lua_keymap_next_id.set(id + 1);
        self.lua_keymap_callbacks
            .borrow_mut()
            .insert(id, LuaKeymapCallback { callback, expr });
        id
    }

    /// Fire the Lua keymap `id` names. Returns `(expr_result, updated_ctx)`:
    /// `expr_result` is `Some(keys)` only for an `expr` map whose callback
    /// returned a string — the caller (`Engine::dispatch_lua_keymap`) feeds
    /// it back through the normal key path, same as a `UserKeymapAction::Keys`
    /// rhs.
    pub fn call_lua_keymap(
        &self,
        id: u64,
        ctx: PluginCallContext,
    ) -> (Option<String>, PluginCallContext) {
        self.lua().set_app_data(ctx);
        // Look the function up and drop the borrow before calling it — the
        // callback might itself call `vimcode.keymap.set` (a fresh
        // registration), which needs to `borrow_mut()` the same `RefCell`.
        let (f, expr) = {
            let callbacks = self.lua_keymap_callbacks.borrow();
            match callbacks.get(&id) {
                Some(entry) => (
                    self.lua()
                        .registry_value::<LuaFunction>(&entry.callback)
                        .ok(),
                    entry.expr,
                ),
                None => (None, false),
            }
        };
        let result = match f {
            Some(f) if expr => f.call::<(), Option<String>>(()).unwrap_or(None),
            Some(f) => {
                let _ = f.call::<(), ()>(());
                None
            }
            None => None,
        };
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (result, ctx)
    }

    /// List every active keymap — config-defined and Lua-registered alike —
    /// as `(mode, lhs, buffer_handle, desc)`, for `vimcode.keymap.list()`,
    /// the enumeration a which-key style extension renders from.
    /// `buffer_handle` is `None` for a global mapping.
    pub(crate) fn list_keymaps_from(
        keymaps: &[UserKeymap],
    ) -> Vec<(String, String, Option<i64>, Option<String>)> {
        keymaps
            .iter()
            .map(|km| {
                (
                    km.mode.clone(),
                    km.keys.join(""),
                    km.buffer.map(|b| b.0 as i64),
                    km.desc.clone(),
                )
            })
            .collect()
    }

    // ─── `vimcode.buffer.set_write_handler` ────────────────────────────────

    /// Register `callback` as the write-override for buffer `buf` (a handle,
    /// already resolved — never `0`/"current").
    pub(crate) fn set_write_handler(&self, buf: i64, callback: LuaRegistryKey) {
        self.write_handlers.borrow_mut().insert(buf, callback);
    }

    /// Whether `buf` has a registered write-override.
    pub fn has_write_handler(&self, buf: i64) -> bool {
        self.write_handlers.borrow().contains_key(&buf)
    }

    /// Fire `buf`'s write-override callback with the buffer handle as its
    /// sole argument. Returns `(found, updated_ctx)`.
    pub fn call_write_handler(
        &self,
        buf: i64,
        ctx: PluginCallContext,
    ) -> (bool, PluginCallContext) {
        self.lua().set_app_data(ctx);
        let f = {
            let handlers = self.write_handlers.borrow();
            handlers
                .get(&buf)
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        let found = f.is_some();
        if let Some(f) = f {
            let _ = f.call::<i64, ()>(buf);
        }
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (found, ctx)
    }

    // ─── `vimcode.loop`/`vimcode.schedule`/`vimcode.defer` ─────────────────

    fn next_handle_id(&self) -> u64 {
        let id = self.next_handle_id.get();
        self.next_handle_id.set(id + 1);
        id
    }

    /// Register a timer/schedule/defer callback and return its id. Called
    /// from `Engine::plugin_api_register_timer` while a live engine is
    /// loaned, so the returned id can be inserted into
    /// `Engine::plugin_timers` in the same call.
    pub(crate) fn register_timer_callback(&self, callback: LuaRegistryKey) -> u64 {
        let id = self.next_handle_id();
        self.timer_callbacks.borrow_mut().insert(id, callback);
        id
    }

    /// Drop a timer's stored callback (on `stop()`, on fire-once completion,
    /// or when the owning plugin is unloaded).
    pub(crate) fn remove_timer_callback(&self, id: u64) {
        self.timer_callbacks.borrow_mut().remove(&id);
    }

    /// Fire timer/schedule/defer id `id`'s callback with no arguments.
    pub(crate) fn call_timer_callback(&self, id: u64, ctx: PluginCallContext) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = self
            .timer_callbacks
            .borrow()
            .get(&id)
            .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok());
        if let Some(f) = f {
            let _ = f.call::<(), ()>(());
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Register a `vimcode.platform.show_*_dialog` callback and return its
    /// id. Called from the immediate `vimcode.platform.show_open_dialog`/
    /// `show_save_dialog`/`show_folder_dialog` bindings while a live engine
    /// is loaned, so the returned id can be attached to the
    /// `PendingPlatformAction::PluginDialog` pushed in the same call.
    pub(crate) fn register_platform_dialog_callback(&self, callback: LuaRegistryKey) -> u64 {
        let id = self.next_handle_id();
        self.platform_dialog_callbacks
            .borrow_mut()
            .insert(id, callback);
        id
    }

    /// Drop a dialog request's stored callback once its result has been
    /// delivered (or the owning plugin is unloaded first).
    pub(crate) fn remove_platform_dialog_callback(&self, id: u64) {
        self.platform_dialog_callbacks.borrow_mut().remove(&id);
    }

    /// Fire dialog request `id`'s callback with the chosen path (`nil` if
    /// the user cancelled or the backend has no dialog support).
    pub(crate) fn call_platform_dialog_result(
        &self,
        id: u64,
        path: Option<String>,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = self
            .platform_dialog_callbacks
            .borrow()
            .get(&id)
            .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok());
        if let Some(f) = f {
            let arg = match path.and_then(|p| self.lua().create_string(&p).ok()) {
                Some(s) => LuaValue::String(s),
                None => LuaValue::Nil,
            };
            let _ = f.call::<LuaValue, ()>(arg);
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Register a `vimcode.loop.spawn` handle's callbacks and return its id.
    pub(crate) fn register_spawn_callbacks(
        &self,
        on_stdout: Option<LuaRegistryKey>,
        on_stderr: Option<LuaRegistryKey>,
        on_exit: Option<LuaRegistryKey>,
    ) -> u64 {
        let id = self.next_handle_id();
        self.spawn_callbacks.borrow_mut().insert(
            id,
            SpawnCallbacks {
                on_stdout,
                on_stderr,
                on_exit,
            },
        );
        id
    }

    /// Drop a spawn handle's stored callbacks (on exit, on `kill()`-then-exit,
    /// or when the owning plugin is unloaded).
    pub(crate) fn remove_spawn_callbacks(&self, id: u64) {
        self.spawn_callbacks.borrow_mut().remove(&id);
    }

    fn call_spawn_str_callback(
        &self,
        id: u64,
        text: &str,
        ctx: PluginCallContext,
        which: impl Fn(&SpawnCallbacks) -> Option<&LuaRegistryKey>,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.spawn_callbacks.borrow();
            cbs.get(&id)
                .and_then(which)
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        if let Some(f) = f {
            let _ = f.call::<String, ()>(text.to_string());
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Fire spawn `id`'s `on_stdout` callback with one streamed chunk.
    pub(crate) fn call_spawn_stdout(
        &self,
        id: u64,
        chunk: &str,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.call_spawn_str_callback(id, chunk, ctx, |c| c.on_stdout.as_ref())
    }

    /// Fire spawn `id`'s `on_stderr` callback with one streamed chunk.
    pub(crate) fn call_spawn_stderr(
        &self,
        id: u64,
        chunk: &str,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.call_spawn_str_callback(id, chunk, ctx, |c| c.on_stderr.as_ref())
    }

    /// Fire spawn `id`'s `on_exit` callback with `(code, signal)` — exactly
    /// one of the two is non-nil (a normal exit carries a code, a
    /// signal/kill death carries a signal number; see `execute::spawn_piped`).
    pub(crate) fn call_spawn_exit(
        &self,
        id: u64,
        code: Option<i32>,
        signal: Option<i32>,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.spawn_callbacks.borrow();
            cbs.get(&id)
                .and_then(|c| c.on_exit.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        if let Some(f) = f {
            let _ = f.call::<(Option<i64>, Option<i64>), ()>((
                code.map(i64::from),
                signal.map(i64::from),
            ));
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    // ─── `vimcode.terminal.open` ───────────────────────────────────

    /// Register a `vimcode.terminal.open` handle's callbacks and return its id.
    pub(crate) fn register_terminal_callbacks(
        &self,
        on_output: Option<LuaRegistryKey>,
        on_exit: Option<LuaRegistryKey>,
    ) -> u64 {
        let id = self.next_handle_id();
        self.terminal_callbacks
            .borrow_mut()
            .insert(id, TerminalCallbacks { on_output, on_exit });
        id
    }

    /// Drop a terminal handle's stored callbacks (on exit, on `close()`, or
    /// when the owning plugin is unloaded).
    pub(crate) fn remove_terminal_callbacks(&self, id: u64) {
        self.terminal_callbacks.borrow_mut().remove(&id);
    }

    /// Fire terminal `id`'s `on_output` callback with one captured chunk of
    /// the command's own output (the slice between the wrapper's begin/end
    /// markers — never the shell's prompt or echoed input).
    pub(crate) fn call_terminal_output(
        &self,
        id: u64,
        chunk: &str,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.terminal_callbacks.borrow();
            cbs.get(&id)
                .and_then(|c| c.on_output.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        if let Some(f) = f {
            let _ = f.call::<String, ()>(chunk.to_string());
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Fire terminal `id`'s `on_exit` callback with the command's exit code.
    pub(crate) fn call_terminal_exit(
        &self,
        id: u64,
        code: i64,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.terminal_callbacks.borrow();
            cbs.get(&id)
                .and_then(|c| c.on_exit.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        if let Some(f) = f {
            let _ = f.call::<i64, ()>(code);
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    // ─── `vimcode.http` ─────────────────────────────────────────────────────

    /// Register a `vimcode.http.request` handle's callback and return its id.
    pub(crate) fn register_http_callback(&self, callback: LuaRegistryKey) -> u64 {
        let id = self.next_handle_id();
        self.http_callbacks.borrow_mut().insert(id, callback);
        id
    }

    /// Drop a request's stored callback (on response, on `cancel()`, or when
    /// the owning plugin is unloaded).
    pub(crate) fn remove_http_callback(&self, id: u64) {
        self.http_callbacks.borrow_mut().remove(&id);
    }

    /// Fire request `id`'s callback with its result, converted to the
    /// `{status, headers, body, elapsed_ms}` / `{error}` table shape the
    /// issue's `vimcode.http.request` callback signature promises.
    pub(crate) fn call_http_response(
        &self,
        id: u64,
        result: crate::core::engine::execute::HttpResult,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = self
            .http_callbacks
            .borrow()
            .get(&id)
            .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok());
        if let Some(f) = f {
            if let Ok(resp_table) = self.lua().create_table() {
                match result {
                    crate::core::engine::execute::HttpResult::Ok(resp) => {
                        let _ = resp_table.set("status", resp.status);
                        if let Ok(headers_tbl) = self.lua().create_table() {
                            for (k, v) in &resp.headers {
                                let _ = headers_tbl.set(k.as_str(), v.as_str());
                            }
                            let _ = resp_table.set("headers", headers_tbl);
                        }
                        let _ = resp_table.set("body", resp.body);
                        let _ = resp_table.set("elapsed_ms", resp.elapsed_ms);
                    }
                    crate::core::engine::execute::HttpResult::Err(msg) => {
                        let _ = resp_table.set("error", msg);
                    }
                }
                let _ = f.call::<LuaTable, ()>(resp_table);
            }
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    // ─── `vimcode.completion` ──────────────────────────────────────────────

    /// Register a `vimcode.completion.register` source under an id already
    /// minted by [`next_completion_source_id`] (the Lua binding mints it
    /// before deciding whether this call is load-time or runtime — see
    /// that function's doc for why).
    pub(crate) fn register_completion_source(
        &self,
        id: u64,
        filetypes: Option<Vec<String>>,
        trigger_chars: Vec<char>,
        priority: i32,
        callback: LuaRegistryKey,
    ) {
        self.completion_sources.borrow_mut().insert(
            id,
            PluginCompletionSource {
                filetypes,
                trigger_chars,
                priority,
                callback,
                errored: Cell::new(false),
            },
        );
    }

    /// Drop source `id`'s registration (`vimcode.completion.unregister`, or
    /// when the owning plugin is unloaded — the whole `PluginManager` is
    /// recreated on reload, which drops this map with it).
    pub(crate) fn remove_completion_source(&self, id: u64) {
        self.completion_sources.borrow_mut().remove(&id);
    }

    /// First call for a given `id` returns `true` ("report it") and marks
    /// the source as having already errored; every later call for the same
    /// `id` returns `false` so a source that keeps failing on every
    /// keystroke doesn't spam the status line more than once (review
    /// finding). Resets implicitly on unregister/reload since the whole
    /// entry is dropped.
    pub(crate) fn mark_completion_source_errored(&self, id: u64) -> bool {
        matches!(
            self.completion_sources.borrow().get(&id),
            Some(source) if !source.errored.replace(true)
        )
    }

    /// Whether any registered source declares `c` among its
    /// `trigger_chars` — used by `Engine::trigger_completion`'s early gate
    /// to decide whether an otherwise-empty-prefix auto-trigger should
    /// proceed at all. Over-inclusive on purpose (ignores filetype): the
    /// precise per-source filetype/trigger check happens in
    /// [`Self::completion_sources_matching`] once the trigger actually
    /// runs.
    pub(crate) fn completion_source_has_trigger_char(&self, c: char) -> bool {
        self.completion_sources
            .borrow()
            .values()
            .any(|s| s.trigger_chars.contains(&c))
    }

    /// `priority` of a still-registered source, for attaching the right
    /// sort weight to an async `vimcode.completion.complete(request_id,
    /// items)` delivery (the request carries the source id, not the
    /// priority itself — see `plugins.rs::pack_completion_request_id`).
    /// `None` if the source has since been unregistered.
    pub(crate) fn completion_source_priority(&self, id: u64) -> Option<i32> {
        self.completion_sources
            .borrow()
            .get(&id)
            .map(|s| s.priority)
    }

    /// Every registered source id (+ priority) that should run for this
    /// trigger, sorted by priority descending (ties keep registration
    /// order — `HashMap` iteration order isn't that, so break ties on `id`
    /// too for a deterministic merge order in tests).
    ///
    /// A source runs when its `filetypes` filter (if any) matches, and
    /// either the prefix is non-empty, the trigger is manual (`<C-Space>`
    /// falls through to every in-scope source, matching the LSP path), or
    /// `trigger_char` is one of its declared `trigger_chars`.
    pub(crate) fn completion_sources_matching(
        &self,
        filetype: Option<&str>,
        prefix_empty: bool,
        manual: bool,
        trigger_char: Option<char>,
    ) -> Vec<(u64, i32)> {
        let sources = self.completion_sources.borrow();
        let mut out: Vec<(u64, i32)> = sources
            .iter()
            .filter(|(_, s)| {
                s.filetypes
                    .as_ref()
                    .is_none_or(|fts| filetype.is_some_and(|ft| fts.iter().any(|f| f == ft)))
            })
            .filter(|(_, s)| {
                !prefix_empty
                    || manual
                    || trigger_char.is_some_and(|c| s.trigger_chars.contains(&c))
            })
            .map(|(id, s)| (*id, s.priority))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        out
    }

    /// Call source `id`'s callback with `ctx = {buf, line, col, prefix}`
    /// (1-indexed `line`/`col`, matching every other immediate-API
    /// position) and `request_id`. `Ok(None)` means the source returned
    /// `nil` (deferring to a later `vimcode.completion.complete` call);
    /// `Ok(Some(items))` is an immediate result; `Err` surfaces a Lua
    /// error or a malformed return value without taking the whole
    /// dispatch down.
    pub(crate) fn call_completion_source(
        &self,
        id: u64,
        call: CompletionSourceCall<'_>,
        ctx: PluginCallContext,
    ) -> (
        PluginCallContext,
        Result<Option<Vec<PluginCompletionItemSpec>>, String>,
    ) {
        self.lua().set_app_data(ctx);
        let f = {
            let sources = self.completion_sources.borrow();
            sources
                .get(&id)
                .and_then(|s| self.lua().registry_value::<LuaFunction>(&s.callback).ok())
        };
        let result = match f {
            None => Ok(None),
            Some(f) => {
                let ctx_table = match self.lua().create_table() {
                    Ok(t) => {
                        let _ = t.set("buf", call.buf);
                        let _ = t.set("line", call.line_1indexed as i64);
                        let _ = t.set("col", call.col_1indexed as i64);
                        let _ = t.set("prefix", call.prefix);
                        t
                    }
                    Err(e) => return self.finish_completion_source_call(Err(e.to_string())),
                };
                match f.call::<(LuaTable, u64), LuaValue>((ctx_table, call.request_id)) {
                    Ok(LuaValue::Nil) => Ok(None),
                    Ok(LuaValue::Table(t)) => lua_table_to_completion_items(&t)
                        .map(Some)
                        .map_err(|e| e.to_string()),
                    Ok(_) => Err(
                        "vimcode.completion.register source must return nil or a table of items"
                            .to_string(),
                    ),
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        self.finish_completion_source_call(result)
    }

    fn finish_completion_source_call(
        &self,
        result: Result<Option<Vec<PluginCompletionItemSpec>>, String>,
    ) -> (
        PluginCallContext,
        Result<Option<Vec<PluginCompletionItemSpec>>, String>,
    ) {
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (ctx, result)
    }

    // ─── `vimcode.fs` ───────────────────────────────────────────────────────

    /// Register a `vimcode.fs.walk`/`vimcode.fs.grep` handle's callbacks and
    /// return its id.
    pub(crate) fn register_fs_callbacks(
        &self,
        on_batch: LuaRegistryKey,
        on_done: LuaRegistryKey,
    ) -> u64 {
        let id = self.next_handle_id();
        self.fs_callbacks
            .borrow_mut()
            .insert(id, FsCallbacks { on_batch, on_done });
        id
    }

    /// Drop a handle's stored callbacks (on `on_done`, on `cancel()`, or
    /// when the owning plugin is unloaded).
    pub(crate) fn remove_fs_callbacks(&self, id: u64) {
        self.fs_callbacks.borrow_mut().remove(&id);
    }

    /// Fire handle `id`'s `on_batch` callback with a batch of walked paths,
    /// each as a string. `Engine::plugin_api_fs_walk`'s background thread
    /// has already relativized every path against the walk's `root`
    /// (matching `Engine::picker_populate_files`'s display convention)
    /// before it reaches here, falling back to the absolute path only in
    /// the defensive, shouldn't-happen-for-a-`root`-rooted-walk case where
    /// `strip_prefix` fails — so by the time this function runs, `paths` are
    /// already in their final, relative-when-possible shape; it does no
    /// path manipulation of its own.
    pub(crate) fn call_fs_walk_batch(
        &self,
        id: u64,
        paths: Vec<PathBuf>,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.fs_callbacks.borrow();
            cbs.get(&id)
                .and_then(|c| self.lua().registry_value::<LuaFunction>(&c.on_batch).ok())
        };
        if let Some(f) = f {
            if let Ok(t) = self.lua().create_table() {
                for (i, path) in paths.iter().enumerate() {
                    let _ = t.set(i + 1, path.to_string_lossy().into_owned());
                }
                let _ = f.call::<LuaTable, ()>(t);
            }
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Fire handle `id`'s `on_batch` callback with a batch of grep matches,
    /// each as `{path, line, col, text}` — `line`/`col` 1-indexed the way
    /// `vimcode.buf.cursor()`'s fields are, so a plugin can feed `line`
    /// straight into `vimcode.buf.set_cursor`. `col`, however, is a **byte**
    /// offset within the line (`FsGrepMatch::col`'s own doc comment, and
    /// consistent with the pre-existing `ProjectMatch::col`) — it is *not*
    /// guaranteed to match `vimcode.buf.cursor()`'s `col`, which is a
    /// character index; the two disagree on any line with non-ASCII before
    /// the match.
    pub(crate) fn call_fs_grep_batch(
        &self,
        id: u64,
        matches: Vec<crate::core::project_search::FsGrepMatch>,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.fs_callbacks.borrow();
            cbs.get(&id)
                .and_then(|c| self.lua().registry_value::<LuaFunction>(&c.on_batch).ok())
        };
        if let Some(f) = f {
            if let Ok(t) = self.lua().create_table() {
                for (i, m) in matches.iter().enumerate() {
                    if let Ok(entry) = self.lua().create_table() {
                        let _ = entry.set("path", m.path.to_string_lossy().into_owned());
                        let _ = entry.set("line", m.line + 1);
                        let _ = entry.set("col", m.col + 1);
                        let _ = entry.set("text", m.text.clone());
                        let _ = t.set(i + 1, entry);
                    }
                }
                let _ = f.call::<LuaTable, ()>(t);
            }
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Fire handle `id`'s `on_done` callback (no arguments) — once the walk/
    /// grep has finished delivering every batch. Never fires for a
    /// cancelled handle (see `Engine::plugin_api_fs_cancel`).
    pub(crate) fn call_fs_done(&self, id: u64, ctx: PluginCallContext) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let f = {
            let cbs = self.fs_callbacks.borrow();
            cbs.get(&id)
                .and_then(|c| self.lua().registry_value::<LuaFunction>(&c.on_done).ok())
        };
        if let Some(f) = f {
            let _ = f.call::<(), ()>(());
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    // ─── `vimcode.picker` ───────────────────────────────────────────────────

    /// Register a new picker's callbacks and return its id. Called from
    /// `Engine::plugin_api_picker_open` while a live engine is loaned, so the
    /// returned id can be embedded into a fresh `PickerSource::Custom
    /// ("plugin:<id>")` in the same call.
    pub(crate) fn register_picker(
        &self,
        on_select: Option<LuaRegistryKey>,
        on_cancel: Option<LuaRegistryKey>,
        on_query: Option<LuaRegistryKey>,
    ) -> u64 {
        let id = self.next_handle_id();
        self.pickers.borrow_mut().insert(
            id,
            PluginPicker {
                on_select,
                on_cancel,
                on_query,
                items: HashMap::new(),
            },
        );
        id
    }

    /// Drop picker `id`'s callbacks and every item it currently holds (on
    /// select, on cancel, on an explicit `:close()`, or when the owning
    /// plugin is unloaded) — a single `HashMap::remove` releases the whole
    /// per-item `data`/preview map with it.
    pub(crate) fn remove_picker(&self, id: u64) {
        self.pickers.borrow_mut().remove(&id);
    }

    /// Number of live `vimcode.picker.open` registrations this manager
    /// currently holds. Allows tests to verify that picker registrations
    /// are properly released.
    pub fn picker_registration_count(&self) -> usize {
        self.pickers.borrow().len()
    }

    /// Drop picker `id`'s current items without touching its callbacks —
    /// `Engine::plugin_api_picker_set_items`'s `replace = true` case (a fresh
    /// `:set_items()` call) uses this before registering the new list.
    pub(crate) fn clear_picker_items(&self, id: u64) {
        if let Some(p) = self.pickers.borrow_mut().get_mut(&id) {
            p.items.clear();
        }
    }

    /// Register one item's `data`/preview under picker `id` and return its
    /// item id. A no-op (item id still returned, just never stored) if `id`
    /// names a picker that no longer exists.
    pub(crate) fn register_picker_item(
        &self,
        id: u64,
        data: Option<LuaRegistryKey>,
        preview: Option<PluginPickerPreview>,
    ) -> u64 {
        let item_id = self.next_handle_id();
        if let Some(p) = self.pickers.borrow_mut().get_mut(&id) {
            p.items
                .insert(item_id, PluginPickerItemEntry { data, preview });
        }
        item_id
    }

    /// Read back item `item_id`'s preview source, if it declared one.
    pub(crate) fn picker_item_preview(&self, id: u64, item_id: u64) -> Option<PluginPickerPreview> {
        self.pickers
            .borrow()
            .get(&id)?
            .items
            .get(&item_id)?
            .preview
            .clone()
    }

    /// Fire picker `id`'s `on_select` callback with item `item_id`'s `data`
    /// value (`nil` if the item declared none, or if the item/picker is
    /// somehow gone by the time this runs).
    pub(crate) fn call_picker_select(
        &self,
        id: u64,
        item_id: u64,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let (on_select, data) = {
            let pickers = self.pickers.borrow();
            let on_select = pickers
                .get(&id)
                .and_then(|p| p.on_select.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok());
            let data = pickers
                .get(&id)
                .and_then(|p| p.items.get(&item_id))
                .and_then(|e| e.data.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaValue>(k).ok())
                .unwrap_or(LuaValue::Nil);
            (on_select, data)
        };
        if let Some(f) = on_select {
            let _ = f.call::<LuaValue, ()>(data);
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Fire picker `id`'s `on_cancel` callback with no arguments.
    pub(crate) fn call_picker_cancel(&self, id: u64, ctx: PluginCallContext) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let on_cancel = {
            let pickers = self.pickers.borrow();
            pickers
                .get(&id)
                .and_then(|p| p.on_cancel.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        if let Some(f) = on_cancel {
            let _ = f.call::<(), ()>(());
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// Fire picker `id`'s `on_query` callback with the current query text —
    /// a no-op if the picker declared none (plain fuzzy-filtering is enough
    /// for most pickers; `on_query` is only for a dynamic source that wants
    /// to re-run per keystroke, e.g. live grep).
    pub(crate) fn call_picker_query(
        &self,
        id: u64,
        query: &str,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        self.lua().set_app_data(ctx);
        let on_query = {
            let pickers = self.pickers.borrow();
            pickers
                .get(&id)
                .and_then(|p| p.on_query.as_ref())
                .and_then(|k| self.lua().registry_value::<LuaFunction>(k).ok())
        };
        if let Some(f) = on_query {
            let _ = f.call::<String, ()>(query.to_string());
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    // ─── Plugin-declared UI views ──────────────────────────────────────────

    /// Names of every `vimcode.ui.register_view` view, in unspecified order.
    pub fn view_names(&self) -> Vec<String> {
        self.views.keys().cloned().collect()
    }

    /// Whether `name` is a view-backed panel (as opposed to a
    /// `vimcode.panel.register` tree panel).
    pub fn is_view(&self, name: &str) -> bool {
        self.views.contains_key(name)
    }

    /// `name`'s declared `title`, independent of whether it also has a
    /// `PanelRegistration` in [`Self::panels`] — a tab-only
    /// (`sidebar = false`) view has none, so callers that need a display
    /// title for a plugin-view tab/window (as opposed to an activity-bar
    /// entry) should use this instead of `panels.get(name)`.
    pub fn view_title(&self, name: &str) -> Option<&str> {
        self.views.get(name).map(|v| v.title.as_str())
    }

    /// The plugin (file-stem) name that registered `vimcode.keymap.set`
    /// keymap `id` (the id [`Self::register_lua_keymap`] assigned it),
    /// looked up by `Engine::ext_contributions_markdown` to attribute a merged
    /// `Engine::user_keymaps` entry — whose lhs may already be leader-
    /// expanded — back to the extension that declared it.
    pub fn lua_keymap_source(&self, id: u64) -> Option<&str> {
        self.lua_keymap_sources.get(&id).map(String::as_str)
    }

    /// Every command/legacy-keymap/panel/view this plugin (file-stem `name`)
    /// registered, for the Extensions panel's "Provides" listing.
    ///
    /// Deliberately excludes `vimcode.keymap.set` keymaps: those are
    /// leader-expanded and merged into `Engine::user_keymaps` at load time
    /// (see `Engine::set_plugin_manager`), so the authoritative lhs lives
    /// there, not in `self.raw_lua_keymaps` (emptied by that merge). A
    /// caller that wants those too combines this with `user_keymaps`
    /// filtered by [`Self::lua_keymap_source`].
    ///
    /// `views` excludes any view also present in `panels` — a
    /// `vimcode.ui.register_view` call with `sidebar = true` is harvested
    /// into both `self.panels` and `self.views` under the same name (see
    /// `load_one_plugin`), so without this filter the same title would be
    /// listed twice, once under each heading.
    pub fn contributions_for_plugin(&self, plugin_name: &str) -> PluginContributions {
        // Filters `command_sources` directly (rather than calling
        // `command_entries()`, which builds and sorts an entry for *every*
        // command before this would filter it back down) — cheaper when a
        // plugin registers only a handful of a much larger command set.
        let mut commands: Vec<PluginCommandEntry> = self
            .command_sources
            .iter()
            .filter(|(_, src)| src.as_str() == plugin_name)
            .map(|(name, _)| {
                let meta = self.command_meta.get(name);
                PluginCommandEntry {
                    name: name.clone(),
                    title: meta.and_then(|m| m.title.clone()),
                    category: meta.and_then(|m| m.category.clone()),
                    menu: meta.and_then(|m| m.menu.clone()),
                    context_menu: meta.and_then(|m| m.context_menu.clone()),
                    source: Some(plugin_name.to_string()),
                }
            })
            .collect();
        commands.sort_by(|a, b| a.name.cmp(&b.name));
        let keymaps: Vec<(String, String, Option<String>)> = self
            .legacy_keymap_sources
            .iter()
            .filter(|(_, src)| src.as_str() == plugin_name)
            .map(|((mode, lhs), _)| (mode.clone(), lhs.clone(), None))
            .collect();
        let mut panels: Vec<String> = self
            .panel_sources
            .iter()
            .filter(|(_, src)| src.as_str() == plugin_name)
            .filter_map(|(panel_name, _)| self.panels.get(panel_name))
            .map(|p| p.title.clone())
            .collect();
        panels.sort();
        let mut views: Vec<String> = self
            .view_sources
            .iter()
            .filter(|(_, src)| src.as_str() == plugin_name)
            .filter(|(view_name, _)| !self.panels.contains_key(view_name.as_str()))
            .filter_map(|(view_name, _)| self.view_title(view_name))
            .map(str::to_string)
            .collect();
        views.sort();
        PluginContributions {
            commands,
            keymaps,
            panels,
            views,
        }
    }

    /// Run a view's `render` callback and parse the widget tree it returns.
    ///
    /// Returns `(updated_context, Ok(view) | Err(message))`. A Lua error or a
    /// malformed tree is surfaced as `Err` rather than panicking, so one broken
    /// plugin cannot take the sidebar down.
    pub fn render_view(
        &self,
        name: &str,
        ctx: PluginCallContext,
    ) -> (
        PluginCallContext,
        Result<crate::core::plugin_ui::PluginView, String>,
    ) {
        let Some(stored) = self.views.get(name) else {
            return (ctx, Err(format!("no registered view named {name:?}")));
        };
        self.lua().set_app_data(ctx);
        let result = match self.lua().registry_value::<LuaFunction>(&stored.render) {
            Ok(f) => match f.call::<LuaTable, LuaValue>(self.view_ctx_table(name)) {
                Ok(LuaValue::Table(t)) => lua_table_to_view(&t).map_err(|e| e.to_string()),
                Ok(LuaValue::Nil) => Ok(crate::core::plugin_ui::PluginView::default()),
                Ok(_) => Err(format!(
                    "view {name:?}: render() must return a table (got a non-table value)"
                )),
                Err(e) => Err(e.to_string()),
            },
            Err(e) => Err(e.to_string()),
        };
        let ctx = self
            .lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default();
        (ctx, result)
    }

    /// Fire a view's `on_event` callback for one widget event.
    ///
    /// Returns the updated context. A view without an `on_event` handler, or one
    /// whose handler errors, leaves the context otherwise untouched.
    pub fn call_view_event(
        &self,
        event: &crate::core::plugin_ui::PluginViewEvent,
        ctx: PluginCallContext,
    ) -> PluginCallContext {
        let Some(stored) = self.views.get(&event.view) else {
            return ctx;
        };
        let Some(key) = stored.on_event.as_ref() else {
            return ctx;
        };
        self.lua().set_app_data(ctx);
        if let Ok(f) = self.lua().registry_value::<LuaFunction>(key) {
            if let Ok(tbl) = self.view_event_table(event) {
                let _ = f.call::<(LuaTable, LuaTable), ()>((self.view_ctx_table(&event.view), tbl));
            }
        }
        self.lua()
            .remove_app_data::<PluginCallContext>()
            .unwrap_or_default()
    }

    /// The `ctx` table handed to `render(ctx)` / `on_event(ctx, event)`.
    ///
    /// Deliberately minimal: everything a callback needs is already reachable
    /// through `vimcode.*` (including the immediate `vimcode.buffer.*` API).
    /// `ctx` only names *which* view is being rendered, so one Lua function
    /// can serve several registered views.
    fn view_ctx_table(&self, view: &str) -> LuaTable<'_> {
        let tbl = self.lua().create_table().unwrap_or_else(|_| {
            // `create_table` only fails on OOM; there is no useful fallback, and
            // an empty table keeps the signature infallible for callers.
            self.lua().create_table().expect("lua table")
        });
        let _ = tbl.set("view", view);
        tbl
    }

    /// Convert a [`crate::core::plugin_ui::PluginViewEvent`] into the Lua table
    /// `on_event` receives: `{widget_id=, kind=, view=, value=}`.
    fn view_event_table(
        &self,
        event: &crate::core::plugin_ui::PluginViewEvent,
    ) -> LuaResult<LuaTable<'_>> {
        use crate::core::plugin_ui::ViewEventKind;
        let tbl = self.lua().create_table()?;
        tbl.set("view", event.view.as_str())?;
        tbl.set("widget_id", event.widget_id.as_str())?;
        tbl.set("kind", event.kind.kind_name())?;
        match &event.kind {
            ViewEventKind::ToggleChanged { value } => tbl.set("value", *value)?,
            ViewEventKind::DropdownChanged { selected }
            | ViewEventKind::SegmentedChanged { selected }
            | ViewEventKind::RadioGroupChanged { selected } => {
                // 0-based, matching the `selected` the plugin authored.
                tbl.set("value", *selected as i64)?
            }
            ViewEventKind::TextChanged { value }
            | ViewEventKind::TextCommitted { value }
            | ViewEventKind::ComboBoxChanged { value }
            | ViewEventKind::DateChanged { value } => tbl.set("value", value.as_str())?,
            ViewEventKind::ItemSelected { index, col }
            | ViewEventKind::ItemActivated { index, col } => {
                tbl.set("index", *index as i64)?;
                // `nil` (never a numeric `-1` or similar) when the view has no
                // column concept (`List`) or the dispatch is keyboard-driven —
                // see `ViewEventKind::ItemSelected`'s doc.
                if let Some(col) = col {
                    tbl.set("col", *col as i64)?;
                }
            }
            ViewEventKind::NodeSelected { id }
            | ViewEventKind::NodeActivated { id }
            | ViewEventKind::Expanded { id }
            | ViewEventKind::Collapsed { id } => tbl.set("node_id", id.as_str())?,
            ViewEventKind::CellEdited { row, col, value } => {
                tbl.set("row", *row as i64)?;
                tbl.set("col", *col as i64)?;
                tbl.set("value", value.as_str())?;
            }
            ViewEventKind::SliderChanged { value } => tbl.set("value", *value as f64)?,
            ViewEventKind::NumberChanged { value } | ViewEventKind::NumberCommitted { value } => {
                tbl.set("value", *value)?
            }
            ViewEventKind::HeaderClicked { col } => tbl.set("col", *col as i64)?,
            ViewEventKind::SectionToggled { collapsed } => tbl.set("collapsed", *collapsed)?,
            ViewEventKind::DataPointClicked {
                series_idx,
                data_idx,
            } => {
                tbl.set("series_idx", *series_idx as i64)?;
                tbl.set("data_idx", *data_idx as i64)?;
            }
            ViewEventKind::LegendClicked { series_idx } => {
                tbl.set("series_idx", *series_idx as i64)?
            }
            ViewEventKind::SelectionChanged { indices } => {
                let lua_indices = self.lua().create_table()?;
                for (i, idx) in indices.iter().enumerate() {
                    lua_indices.set(i + 1, *idx as i64)?;
                }
                tbl.set("indices", lua_indices)?;
            }
            ViewEventKind::ButtonClicked
            | ViewEventKind::ToolbarButtonClicked
            | ViewEventKind::FocusChanged
            | ViewEventKind::Dismissed => {}
        }
        Ok(tbl)
    }

    // ─── Lua API setup ─────────────────────────────────────────────────────

    /// Install the `vimcode.*` global table into the Lua state.
    ///
    /// Registration callbacks (`vimcode.command`, `vimcode.on`, `vimcode.keymap`)
    /// write into `PluginRegistrations` stored in app_data during loading.
    ///
    /// Runtime callbacks (`vimcode.message`, `vimcode.buf.*`, etc.) read/write
    /// `PluginCallContext` stored in app_data during dispatch.
    fn setup_vimcode_api(lua: &Lua, ui_sandboxes: &UiSandboxes) -> LuaResult<()> {
        let vimcode = lua.create_table()?;

        // ── Harden the global `load` ─────────────────────────────────────────
        //
        // `current_plugin_chunk_name` (used to namespace `vimcode.storage.*`)
        // trusts a Lua chunk's own debug `source`, which stock Lua's `load(chunk,
        // chunkname)` lets *any* caller set to an arbitrary string. Without
        // hardening, `load(payload, "other-plugin-name")()` would let a
        // malicious plugin impersonate another plugin's storage namespace — all
        // plugins share one `Lua` VM (`PluginManager::new`), so nothing else
        // stops it.
        //
        // Replace the global `load` with a wrapper that ignores whatever
        // chunkname the *caller* passes and always substitutes the caller's own
        // real identity instead (itself derived via `current_plugin_chunk_name`,
        // walking the *actual* call stack at the point `load` is invoked — this
        // is unforgeable because it reflects where the code calling `load` was
        // truly defined, not any user-suppliable string). Dynamically loaded
        // code therefore always inherits its caller's namespace, never an
        // impersonated one. This only affects the Lua-visible `load`; the
        // trusted host-side load in `load_one_plugin` uses `Lua::load` directly
        // (a different, Rust-only API) and is unaffected.
        {
            let globals = lua.globals();
            let real_load: LuaFunction = globals.get("load")?;
            let real_load_key = lua.create_registry_value(real_load)?;
            let hardened_load = lua.create_function(move |lua, args: LuaMultiValue| {
                let owner =
                    current_plugin_chunk_name(lua).unwrap_or_else(|| "<unknown>".to_string());
                let mut it = args.into_iter();
                let chunk = it.next().unwrap_or(LuaNil);
                let _discarded_chunkname = it.next();
                let mode = it.next();
                let env = it.next();
                let mut call_args = vec![chunk, LuaValue::String(lua.create_string(&owner)?)];
                call_args.extend(mode);
                call_args.extend(env);
                let real_load: LuaFunction = lua.registry_value(&real_load_key)?;
                real_load.call::<_, LuaMultiValue>(LuaMultiValue::from_vec(call_args))
            })?;
            globals.set("load", hardened_load)?;
        }

        // ── vimcode.json ─────────────────────────────────────────────────────
        //
        // The `null`/`empty_object` sentinels are created once here (not
        // lazily inside `encode`/`decode`) so every comparison in
        // `lua_value_to_json`/`json_to_lua_value` sees the exact same table
        // for the lifetime of this `Lua` — see that section's module doc.
        lua.set_named_registry_value(JSON_NULL_REGISTRY_KEY, lua.create_table()?)?;
        lua.set_named_registry_value(JSON_EMPTY_OBJECT_REGISTRY_KEY, lua.create_table()?)?;

        let json_tbl = lua.create_table()?;
        json_tbl.set(
            "encode",
            lua.create_function(|lua, (value, opts): (LuaValue, Option<LuaTable>)| {
                let json_val = lua_value_to_json(lua, value)?;
                let pretty = opts
                    .and_then(|o| o.get::<_, bool>("pretty").ok())
                    .unwrap_or(false);
                let s = if pretty {
                    serde_json::to_string_pretty(&json_val)
                } else {
                    serde_json::to_string(&json_val)
                }
                .map_err(|e| LuaError::RuntimeError(format!("vimcode.json.encode: {e}")))?;
                Ok(s)
            })?,
        )?;
        json_tbl.set(
            "decode",
            lua.create_function(|lua, s: String| {
                let json_val: serde_json::Value = serde_json::from_str(&s)
                    .map_err(|e| LuaError::RuntimeError(format!("vimcode.json.decode: {e}")))?;
                json_to_lua_value(lua, &json_val)
            })?,
        )?;
        json_tbl.set(
            "null",
            lua.named_registry_value::<LuaTable>(JSON_NULL_REGISTRY_KEY)?,
        )?;
        json_tbl.set(
            "empty_object",
            lua.named_registry_value::<LuaTable>(JSON_EMPTY_OBJECT_REGISTRY_KEY)?,
        )?;
        vimcode.set("json", json_tbl)?;

        // ── vimcode.storage ──────────────────────────────────────────────────
        let storage_tbl = lua.create_table()?;
        storage_tbl.set(
            "get",
            lua.create_function(
                |lua, (key, opts): (String, Option<LuaTable>)| -> LuaResult<LuaValue> {
                    let plugin =
                        current_plugin_chunk_name(lua).ok_or_else(storage_no_plugin_err)?;
                    let path = plugin_storage_path(&plugin, storage_opt_workspace(&opts));
                    match load_storage_map(&path).get(&key) {
                        Some(v) => json_to_lua_value(lua, v),
                        None => Ok(LuaValue::Nil),
                    }
                },
            )?,
        )?;
        storage_tbl.set(
            "set",
            lua.create_function(
                |lua,
                 (key, value, opts): (String, LuaValue, Option<LuaTable>)|
                 -> LuaResult<bool> {
                    let plugin =
                        current_plugin_chunk_name(lua).ok_or_else(storage_no_plugin_err)?;
                    let path = plugin_storage_path(&plugin, storage_opt_workspace(&opts));
                    let mut map = load_storage_map(&path);
                    let json_val = lua_value_to_json(lua, value)?;
                    map.insert(key, json_val);
                    save_storage_map(&path, &map)
                        .map_err(|e| LuaError::RuntimeError(format!("vimcode.storage.set: {e}")))?;
                    Ok(true)
                },
            )?,
        )?;
        storage_tbl.set(
            "delete",
            lua.create_function(
                |lua, (key, opts): (String, Option<LuaTable>)| -> LuaResult<bool> {
                    let plugin =
                        current_plugin_chunk_name(lua).ok_or_else(storage_no_plugin_err)?;
                    let path = plugin_storage_path(&plugin, storage_opt_workspace(&opts));
                    let mut map = load_storage_map(&path);
                    let existed = map.remove(&key).is_some();
                    if existed {
                        save_storage_map(&path, &map).map_err(|e| {
                            LuaError::RuntimeError(format!("vimcode.storage.delete: {e}"))
                        })?;
                    }
                    Ok(existed)
                },
            )?,
        )?;
        storage_tbl.set(
            "keys",
            lua.create_function(|lua, opts: Option<LuaTable>| -> LuaResult<LuaTable> {
                let plugin = current_plugin_chunk_name(lua).ok_or_else(storage_no_plugin_err)?;
                let path = plugin_storage_path(&plugin, storage_opt_workspace(&opts));
                let mut keys: Vec<String> = load_storage_map(&path).keys().cloned().collect();
                keys.sort();
                let t = lua.create_table()?;
                for (i, k) in keys.into_iter().enumerate() {
                    t.set(i + 1, k)?;
                }
                Ok(t)
            })?,
        )?;
        vimcode.set("storage", storage_tbl)?;

        // ── Registration callbacks ──────────────────────────────────────────

        // vimcode.on(event, fn)
        vimcode.set(
            "on",
            lua.create_function(|lua, (event, f): (String, LuaFunction)| {
                let key = lua.create_registry_value(f)?;
                if let Some(mut reg) = lua.app_data_mut::<PluginRegistrations>() {
                    reg.hooks.entry(event).or_default().push(key);
                }
                Ok(())
            })?,
        )?;

        // vimcode.command(name, fn, opts) — opts is optional: { title =
        // "Run Query", category = "SQLTool" } controls only how the command
        // renders in the command palette ("SQLTool: Run Query" instead of
        // the bare `:name`); `:name` dispatch and `vimcode.keymap` binding
        // are unaffected either way. `menu = "File"` additionally places the
        // command as a menu item under the named top-level menu-bar menu;
        // `context_menu = "my_view"` places it in the native context menu
        // offered when the user right-clicks a row of the named
        // `vimcode.ui.register_view` view. Both dispatch through the same
        // `execute_command` path as `:name` and the palette.
        vimcode.set(
            "command",
            lua.create_function(
                |lua, (name, f, opts): (String, LuaFunction, Option<LuaTable>)| {
                    let title = opts.as_ref().and_then(|o| o.get::<_, String>("title").ok());
                    let category = opts
                        .as_ref()
                        .and_then(|o| o.get::<_, String>("category").ok());
                    let menu = opts.as_ref().and_then(|o| o.get::<_, String>("menu").ok());
                    let context_menu = opts
                        .as_ref()
                        .and_then(|o| o.get::<_, String>("context_menu").ok());
                    let key = lua.create_registry_value(f)?;
                    if let Some(mut reg) = lua.app_data_mut::<PluginRegistrations>() {
                        if title.is_some()
                            || category.is_some()
                            || menu.is_some()
                            || context_menu.is_some()
                        {
                            reg.command_meta.insert(
                                name.clone(),
                                PluginCommandMeta {
                                    title,
                                    category,
                                    menu,
                                    context_menu,
                                },
                            );
                        }
                        reg.commands.insert(name, key);
                    }
                    Ok(())
                },
            )?,
        )?;

        // vimcode.keymap(mode, key, fn) — legacy call form (unchanged):
        // dispatched *after* built-ins, via `Engine::plugin_run_keymap` /
        // `PluginManager::call_keymap`.
        //
        // vimcode.keymap.set(mode, lhs, fn, opts) / vimcode.keymap.list() —
        // the new API: a table with a `__call` metamethod keeps the legacy call
        // form working (`vimcode.keymap("v", "Q", fn)` calls the table,
        // invoking `legacy_call` below with the table as the extra first
        // argument Lua's `t(...)` sugar passes to `__call`).
        //
        // `.set` maps are consulted *before* built-ins (`Engine::user_keymaps`
        // / `try_user_keymap`), which lets a plugin own a key with a built-in
        // meaning (`s`, `ys`, `gc`, …). `opts` (all optional): `expr` (bool —
        // the callback's return value is fed back through the key path instead
        // of being expected to act directly), `buffer` (handle — restricts the
        // map to one buffer; only meaningful when `.set` is called from inside
        // a callback, where a live buffer exists), `desc` (string — surfaced by
        // `.list()`).
        let keymap_tbl = lua.create_table()?;
        let keymap_mt = lua.create_table()?;
        keymap_mt.set(
            "__call",
            lua.create_function(
                |lua, (_self, mode, k, f): (LuaValue, String, String, LuaFunction)| {
                    let key = lua.create_registry_value(f)?;
                    if let Some(mut reg) = lua.app_data_mut::<PluginRegistrations>() {
                        reg.keymaps.insert((mode, k), key);
                    }
                    Ok(())
                },
            )?,
        )?;
        keymap_tbl.set_metatable(Some(keymap_mt));

        keymap_tbl.set(
            "set",
            lua.create_function(
                |lua, (mode, lhs, cb, opts): (String, String, LuaFunction, Option<LuaTable>)| {
                    let expr = opts
                        .as_ref()
                        .and_then(|o| o.get::<_, bool>("expr").ok())
                        .unwrap_or(false);
                    let desc = opts.as_ref().and_then(|o| o.get::<_, String>("desc").ok());
                    let buffer_handle: Option<i64> =
                        opts.as_ref().and_then(|o| o.get::<_, i64>("buffer").ok());
                    let keys = parse_key_sequence(&lhs);
                    let key = lua.create_registry_value(cb)?;
                    // Load time: accumulate for harvest, like every other
                    // `vimcode.*` registration call. `buffer` is ignored here
                    // — there is no live buffer yet to resolve it against; a
                    // plugin wanting a buffer-local map registers it from
                    // inside a callback instead (e.g. `BufEnter`), which
                    // takes the runtime path below.
                    if let Some(mut reg) = lua.app_data_mut::<PluginRegistrations>() {
                        reg.lua_keymaps.push(PendingLuaKeymap {
                            mode,
                            keys,
                            callback: key,
                            expr,
                            desc,
                        });
                        return Ok(());
                    }
                    // Runtime: resolve `buffer` against the live engine and
                    // push directly onto `user_keymaps` — there is no later
                    // harvest step for a call made after load time.
                    live_engine("vimcode.keymap.set", move |e| {
                        let buffer = buffer_handle.and_then(|h| e.plugin_api_resolve_buf(h));
                        let leader = e.settings.leader.to_string();
                        let keys = expand_leader_tokens(keys, &leader);
                        if let Some(pm) = e.plugin_manager.clone() {
                            let id = pm.register_lua_keymap(key, expr);
                            e.user_keymaps.push(UserKeymap {
                                mode,
                                noremap: true,
                                keys,
                                action: UserKeymapAction::Lua(id),
                                buffer,
                                desc,
                            });
                        }
                    })?;
                    Ok(())
                },
            )?,
        )?;

        keymap_tbl.set(
            "list",
            lua.create_function(|lua, ()| {
                let entries = live_engine("vimcode.keymap.list", |e| {
                    PluginManager::list_keymaps_from(&e.user_keymaps)
                })?;
                let t = lua.create_table()?;
                for (i, (mode, lhs, buf, desc)) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("mode", mode)?;
                    row.set("lhs", lhs)?;
                    row.set("buffer", buf)?;
                    row.set("desc", desc)?;
                    t.set(i + 1, row)?;
                }
                Ok(t)
            })?,
        )?;

        vimcode.set("keymap", keymap_tbl)?;

        // vimcode.fire_event(name) — fire a plugin-defined "User" event,
        // the escape hatch for a plugin to signal its own
        // lifecycle points to other plugins: `vimcode.on("User", function(name)
        // if name == "MyPluginReady" then ... end end)`.
        vimcode.set(
            "fire_event",
            lua.create_function(|_, name: String| {
                live_engine("vimcode.fire_event", move |e| {
                    e.plugin_event("User", &name);
                })
            })?,
        )?;

        // vimcode.set_operatorfunc(fn) — register a function for g@{motion}
        vimcode.set(
            "set_operatorfunc",
            lua.create_function(|lua, f: LuaFunction| {
                let key = lua.create_registry_value(f)?;
                // Store in named registry slot for retrieval by call_operatorfunc
                lua.set_named_registry_value("__operatorfunc", key)?;
                Ok(())
            })?,
        )?;

        // ── Runtime callbacks ───────────────────────────────────────────────

        // vimcode.message(text)
        vimcode.set(
            "message",
            lua.create_function(|lua, text: String| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.message = Some(text);
                }
                Ok(())
            })?,
        )?;

        // vimcode.cwd()
        vimcode.set(
            "cwd",
            lua.create_function(|lua, ()| {
                Ok(lua
                    .app_data_ref::<PluginCallContext>()
                    .map(|ctx| ctx.cwd.clone())
                    .unwrap_or_default())
            })?,
        )?;

        // vimcode.command_run(cmd)
        vimcode.set(
            "command_run",
            lua.create_function(|lua, cmd: String| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.run_commands.push(cmd);
                }
                Ok(())
            })?,
        )?;

        // vimcode.feedkeys(keys) — inject keystrokes into the engine.
        // Uses the same notation as Neovim: "dw", "<Esc>", "<C-a>", "<CR>".
        vimcode.set(
            "feedkeys",
            lua.create_function(|lua, keys: String| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.feedkeys_sequences.push(keys);
                }
                Ok(())
            })?,
        )?;

        // vimcode.eval(expr) — evaluate simple Vim-like expressions.
        // Supports: @a (register), &option (setting), line('.'), col('.').
        vimcode.set(
            "eval",
            lua.create_function(|lua, expr: String| -> LuaResult<LuaValue> {
                let ctx = lua.app_data_ref::<PluginCallContext>();
                let ctx = match ctx {
                    Some(c) => c,
                    None => return Ok(LuaValue::Nil),
                };
                let expr = expr.trim();
                if let Some(reg_char) = expr.strip_prefix('@') {
                    // Register contents: @a, @", @+, etc.
                    let ch = reg_char.chars().next().unwrap_or('"');
                    Ok(ctx
                        .registers_snapshot
                        .get(&ch)
                        .map(|(content, _)| LuaValue::String(lua.create_string(content).unwrap()))
                        .unwrap_or(LuaValue::Nil))
                } else if let Some(opt_name) = expr.strip_prefix('&') {
                    // Option value: &tabstop, &shiftwidth, etc.
                    Ok(ctx
                        .settings_snapshot
                        .get(opt_name)
                        .map(|v| LuaValue::String(lua.create_string(v).unwrap()))
                        .unwrap_or(LuaValue::Nil))
                } else if expr == "line('.')" {
                    Ok(LuaValue::Integer(ctx.cursor_line as i64))
                } else if expr == "col('.')" {
                    Ok(LuaValue::Integer(ctx.cursor_col as i64))
                } else if expr == "line('$')" {
                    let n = ctx
                        .buf_rope
                        .as_ref()
                        .map(|r| r.len_lines() as i64)
                        .unwrap_or(ctx.buf_lines.len() as i64);
                    Ok(LuaValue::Integer(n))
                } else if expr == "mode()" {
                    Ok(LuaValue::String(lua.create_string(&ctx.mode_name).unwrap()))
                } else {
                    Ok(LuaValue::Nil)
                }
            })?,
        )?;

        // vimcode.open_url(url)
        vimcode.set(
            "open_url",
            lua.create_function(|lua, url: String| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.open_urls.push(url);
                }
                Ok(())
            })?,
        )?;

        // vimcode.async_shell(command, callback_event [, options_table])
        // options: { stdin = "...", cwd = "..." }
        vimcode.set(
            "async_shell",
            lua.create_function(|lua, args: LuaMultiValue| {
                let command: String = args
                    .get(0)
                    .and_then(|v| match v {
                        LuaValue::String(s) => Some(s.to_str().ok()?.to_string()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let callback_event: String = args
                    .get(1)
                    .and_then(|v| match v {
                        LuaValue::String(s) => Some(s.to_str().ok()?.to_string()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if command.is_empty() || callback_event.is_empty() {
                    return Ok(());
                }
                let mut stdin = None;
                let mut cwd = None;
                if let Some(LuaValue::Table(opts)) = args.get(2) {
                    if let Ok(s) = opts.get::<_, String>("stdin") {
                        stdin = Some(s);
                    }
                    if let Ok(s) = opts.get::<_, String>("cwd") {
                        cwd = Some(PathBuf::from(s));
                    }
                }
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.async_shell_requests.push(AsyncShellRequest {
                        command,
                        callback_event,
                        stdin,
                        cwd,
                    });
                }
                Ok(())
            })?,
        )?;

        // vimcode.async_shell_exit_code(callback_event) → integer | nil
        //
        // `async_shell`'s callback signature is frozen (`function(output)`),
        // so the exit status this issue adds is surfaced out of band instead
        // of as a second argument: read it from inside (or after) the
        // callback for `callback_event` using the same live-engine seam
        // every other runtime accessor uses. `nil` means "no result has
        // landed yet" (or never will — the event name was never used).
        vimcode.set(
            "async_shell_exit_code",
            lua.create_function(|_, event: String| {
                live_engine("vimcode.async_shell_exit_code", move |e| {
                    e.async_shell_last_exit.get(&event).copied().flatten()
                })
            })?,
        )?;

        // vimcode.schedule(fn) — run `fn` once, on the next idle tick.
        // Implemented as a zero-delay, non-repeating `vimcode.loop.timer`:
        // "next idle tick" is exactly what an already-due, non-repeating
        // timer entry gives for free from `Engine::poll_plugin_timers`.
        vimcode.set(
            "schedule",
            lua.create_function(|lua, cb: LuaFunction| {
                let key = lua.create_registry_value(cb)?;
                live_engine("vimcode.schedule", move |e| {
                    e.plugin_api_register_timer(0, false, key);
                })
            })?,
        )?;

        // vimcode.defer(ms, fn) — run `fn` once, after `ms` milliseconds.
        vimcode.set(
            "defer",
            lua.create_function(|lua, (ms, cb): (i64, LuaFunction)| {
                let key = lua.create_registry_value(cb)?;
                live_engine("vimcode.defer", move |e| {
                    e.plugin_api_register_timer(ms, false, key);
                })
            })?,
        )?;

        // ── vimcode.loop ─────────────────────────────────────────────────────
        let loop_tbl = lua.create_table()?;

        // vimcode.loop.timer(ms, fn, {repeat=bool}) → handle with :stop()
        //
        // Note for plugin authors: `repeat` is a reserved word in Lua, so it
        // cannot appear as a bare `{ repeat = true }` table-constructor key
        // (that is a Lua *syntax* error, not a vimcode limitation) — write
        // `{ ["repeat"] = true }` instead. Reading it from Rust as the plain
        // string key `"repeat"` below is unaffected either way.
        loop_tbl.set(
            "timer",
            lua.create_function(
                |lua, (ms, cb, opts): (i64, LuaFunction, Option<LuaTable>)| {
                    let repeat = opts
                        .as_ref()
                        .and_then(|o| o.get::<_, bool>("repeat").ok())
                        .unwrap_or(false);
                    let key = lua.create_registry_value(cb)?;
                    let id = live_engine("vimcode.loop.timer", move |e| {
                        e.plugin_api_register_timer(ms, repeat, key)
                    })?;
                    let handle = lua.create_table()?;
                    handle.set("id", id)?;
                    handle.set(
                        "stop",
                        lua.create_function(move |_, _self: LuaValue| {
                            live_engine("vimcode.loop.timer:stop", move |e| {
                                e.plugin_api_stop_timer(id);
                            })
                        })?,
                    )?;
                    Ok(handle)
                },
            )?,
        )?;

        // vimcode.loop.spawn(cmd, args, {cwd, env, on_stdout, on_stderr, on_exit})
        // → handle with :write(data), :close_stdin(), :kill()
        //
        // `on_stdout`/`on_stderr` are called with one streamed chunk each time
        // data arrives (not necessarily line-buffered); `on_exit` is called
        // once with `(code, signal)` — see `PluginManager::call_spawn_exit`.
        loop_tbl.set(
            "spawn",
            lua.create_function({
                let ui_sandboxes = Rc::clone(ui_sandboxes);
                move |lua, (cmd, args, opts): (String, Option<Vec<String>>, Option<LuaTable>)| {
                    if let Some(sandbox) = current_ui_sandbox(lua, &ui_sandboxes) {
                        if !sandbox.services.contains("process") {
                            return Err(ui_sandbox_denied("host service", "services", "process"));
                        }
                    }
                    let args = args.unwrap_or_default();
                    let mut cwd = None;
                    let mut env: Vec<(String, String)> = Vec::new();
                    let mut on_stdout = None;
                    let mut on_stderr = None;
                    let mut on_exit = None;
                    if let Some(ref o) = opts {
                        if let Ok(c) = o.get::<_, String>("cwd") {
                            if !c.is_empty() {
                                cwd = Some(PathBuf::from(c));
                            }
                        }
                        if let Ok(e) = o.get::<_, LuaTable>("env") {
                            for pair in e.pairs::<String, String>().flatten() {
                                env.push(pair);
                            }
                        }
                        if let Ok(f) = o.get::<_, LuaFunction>("on_stdout") {
                            on_stdout = Some(lua.create_registry_value(f)?);
                        }
                        if let Ok(f) = o.get::<_, LuaFunction>("on_stderr") {
                            on_stderr = Some(lua.create_registry_value(f)?);
                        }
                        if let Ok(f) = o.get::<_, LuaFunction>("on_exit") {
                            on_exit = Some(lua.create_registry_value(f)?);
                        }
                    }
                    let id = live_engine("vimcode.loop.spawn", move |e| {
                        e.plugin_api_spawn(cmd, args, cwd, env, on_stdout, on_stderr, on_exit)
                    })?;
                    let Some(id) = id else {
                        return Err(LuaError::RuntimeError(
                            "vimcode.loop.spawn: failed to start process".to_string(),
                        ));
                    };
                    let handle = lua.create_table()?;
                    handle.set("id", id)?;
                    handle.set(
                        "write",
                        lua.create_function(move |_, (_self, data): (LuaValue, String)| {
                            live_engine("vimcode.loop.spawn:write", move |e| {
                                e.plugin_api_spawn_write(id, &data)
                            })
                        })?,
                    )?;
                    handle.set(
                        "close_stdin",
                        lua.create_function(move |_, _self: LuaValue| {
                            live_engine("vimcode.loop.spawn:close_stdin", move |e| {
                                e.plugin_api_spawn_close_stdin(id)
                            })
                        })?,
                    )?;
                    handle.set(
                        "kill",
                        lua.create_function(move |_, _self: LuaValue| {
                            live_engine("vimcode.loop.spawn:kill", move |e| {
                                e.plugin_api_spawn_kill(id)
                            })
                        })?,
                    )?;
                    Ok(handle)
                }
            })?,
        )?;

        vimcode.set("loop", loop_tbl)?;

        // ── vimcode.terminal ────────────────────────────────────────
        let terminal_tbl = lua.create_table()?;

        // vimcode.terminal.open{cmd, cwd, env, title, placement, on_output, on_exit}
        // → handle with :send(text), :close(), :focus()
        //
        // `cmd` is a table: `cmd[1]` is the program, the rest are its argv
        // (the same "table of strings" shape `vimcode.loop.spawn`'s `args`
        // uses, just with the program folded into the same list since the
        // issue's own `{cmd = {...}}` shape has no separate `args` field).
        // `on_output` is called with one captured chunk each time the
        // command produces output (not necessarily line-buffered, same
        // caveat as `vimcode.loop.spawn`'s `on_stdout`); `on_exit` is
        // called once with the command's exit code.
        terminal_tbl.set(
            "open",
            lua.create_function({
                let ui_sandboxes = Rc::clone(ui_sandboxes);
                move |lua, opts: LuaTable| {
                    if let Some(sandbox) = current_ui_sandbox(lua, &ui_sandboxes) {
                        if !sandbox.services.contains("terminal") {
                            return Err(ui_sandbox_denied("host service", "services", "terminal"));
                        }
                    }
                    let cmd: Vec<String> = opts.get::<_, Vec<String>>("cmd").unwrap_or_default();
                    let Some((program, args)) = cmd.split_first() else {
                        return Err(LuaError::RuntimeError(
                            "vimcode.terminal.open: 'cmd' must be a non-empty table".to_string(),
                        ));
                    };
                    let program = program.clone();
                    let args = args.to_vec();
                    let mut cwd = None;
                    let mut env: Vec<(String, String)> = Vec::new();
                    let mut title = None;
                    let mut placement = "panel".to_string();
                    let mut on_output = None;
                    let mut on_exit = None;
                    if let Ok(c) = opts.get::<_, String>("cwd") {
                        if !c.is_empty() {
                            cwd = Some(PathBuf::from(c));
                        }
                    }
                    if let Ok(e) = opts.get::<_, LuaTable>("env") {
                        for pair in e.pairs::<String, String>().flatten() {
                            env.push(pair);
                        }
                    }
                    if let Ok(t) = opts.get::<_, String>("title") {
                        if !t.is_empty() {
                            title = Some(t);
                        }
                    }
                    if let Ok(p) = opts.get::<_, String>("placement") {
                        if !p.is_empty() {
                            placement = p;
                        }
                    }
                    if let Ok(f) = opts.get::<_, LuaFunction>("on_output") {
                        on_output = Some(lua.create_registry_value(f)?);
                    }
                    if let Ok(f) = opts.get::<_, LuaFunction>("on_exit") {
                        on_exit = Some(lua.create_registry_value(f)?);
                    }
                    let result = live_engine("vimcode.terminal.open", move |e| {
                        e.plugin_api_terminal_open(
                            program, args, cwd, env, title, placement, on_output, on_exit,
                        )
                    })?;
                    let id = result.map_err(LuaError::RuntimeError)?;
                    let handle = lua.create_table()?;
                    handle.set("id", id)?;
                    handle.set(
                        "send",
                        lua.create_function(move |_, (_self, text): (LuaValue, String)| {
                            live_engine("vimcode.terminal.open:send", move |e| {
                                e.plugin_api_terminal_send(id, &text)
                            })
                        })?,
                    )?;
                    handle.set(
                        "close",
                        lua.create_function(move |_, _self: LuaValue| {
                            live_engine("vimcode.terminal.open:close", move |e| {
                                e.plugin_api_terminal_close(id)
                            })
                        })?,
                    )?;
                    handle.set(
                        "focus",
                        lua.create_function(move |_, _self: LuaValue| {
                            live_engine("vimcode.terminal.open:focus", move |e| {
                                e.plugin_api_terminal_focus(id)
                            })
                        })?,
                    )?;
                    Ok(handle)
                }
            })?,
        )?;

        vimcode.set("terminal", terminal_tbl)?;

        // ── vimcode.http ─────────────────────────────────────────────────────
        let http_tbl = lua.create_table()?;

        // vimcode.http.request({method, url, headers, body, timeout_ms}, cb)
        // → handle with :cancel(). `cb` is called exactly once, on the main
        // thread via `Engine::poll_plugin_http`, with `{status, headers, body,
        // elapsed_ms}` on success or `{error}` on failure. Delivered using the
        // same machinery as every other stored callback, so it can use the
        // immediate `vimcode.buffer`/`vimcode.window` API and `vimcode.ui.
        // refresh` just like a timer or spawn callback can.
        http_tbl.set(
            "request",
            lua.create_function({
                let ui_sandboxes = Rc::clone(ui_sandboxes);
                move |lua, (opts, cb): (LuaTable, LuaFunction)| {
                    if let Some(sandbox) = current_ui_sandbox(lua, &ui_sandboxes) {
                        if !sandbox.services.contains("http") {
                            return Err(ui_sandbox_denied("host service", "services", "http"));
                        }
                    }
                    let method: String = opts
                        .get::<_, String>("method")
                        .ok()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "GET".to_string());
                    let url: String = opts.get::<_, String>("url").unwrap_or_default();
                    if url.is_empty() {
                        return Err(LuaError::RuntimeError(
                            "vimcode.http.request: 'url' is required".to_string(),
                        ));
                    }
                    let mut headers = Vec::new();
                    if let Ok(h) = opts.get::<_, LuaTable>("headers") {
                        for (k, v) in h.pairs::<String, String>().flatten() {
                            // Reject CR/LF in header names/values here, at the
                            // Lua boundary, so a plugin gets an immediate, clear
                            // error instead of a generic "failed to start" later.
                            if k.contains('\r')
                                || k.contains('\n')
                                || v.contains('\r')
                                || v.contains('\n')
                            {
                                return Err(LuaError::RuntimeError(format!(
                                    "vimcode.http.request: header {k:?} must not contain CR or LF"
                                )));
                            }
                            headers.push((k, v));
                        }
                    }
                    let body: Option<String> = opts.get::<_, String>("body").ok();
                    let timeout_ms: u64 = opts
                        .get::<_, i64>("timeout_ms")
                        .ok()
                        .filter(|ms| *ms > 0)
                        .map(|ms| ms as u64)
                        .unwrap_or(30_000);
                    let key = lua.create_registry_value(cb)?;
                    let id = live_engine("vimcode.http.request", move |e| {
                        e.plugin_api_http_request(method, url, headers, body, timeout_ms, key)
                    })?;
                    let Some(id) = id else {
                        return Err(LuaError::RuntimeError(
                            "vimcode.http.request: failed to start request".to_string(),
                        ));
                    };
                    let handle = lua.create_table()?;
                    handle.set("id", id)?;
                    handle.set(
                        "cancel",
                        lua.create_function(move |_, _self: LuaValue| {
                            live_engine("vimcode.http.request:cancel", move |e| {
                                e.plugin_api_http_cancel(id)
                            })
                        })?,
                    )?;
                    Ok(handle)
                }
            })?,
        )?;

        vimcode.set("http", http_tbl)?;

        // ── vimcode.buf subtable ────────────────────────────────────────────
        let buf = lua.create_table()?;

        // vimcode.buf.lines() → table of strings (1-indexed). Lazy: reads
        // from `buf_rope` on demand so plugins pay only for what they ask.
        buf.set(
            "lines",
            lua.create_function(|lua, ()| {
                let ctx = lua.app_data_ref::<PluginCallContext>();
                let t = lua.create_table()?;
                if let Some(ctx) = ctx {
                    if let Some(ref rope) = ctx.buf_rope {
                        for (i, line) in rope.lines().enumerate() {
                            t.set(i + 1, line.to_string())?;
                        }
                    } else {
                        for (i, line) in ctx.buf_lines.iter().enumerate() {
                            t.set(i + 1, line.as_str())?;
                        }
                    }
                }
                Ok(t)
            })?,
        )?;

        // vimcode.buf.line(n) → string or nil (1-indexed)
        buf.set(
            "line",
            lua.create_function(|lua, n: usize| {
                let ctx = lua.app_data_ref::<PluginCallContext>();
                let Some(ctx) = ctx else { return Ok(None) };
                if n == 0 {
                    return Ok(None);
                }
                let idx = n - 1;
                if let Some(ref rope) = ctx.buf_rope {
                    if idx >= rope.len_lines() {
                        return Ok(None);
                    }
                    Ok(Some(rope.line(idx).to_string()))
                } else {
                    Ok(ctx.buf_lines.get(idx).cloned())
                }
            })?,
        )?;

        // vimcode.buf.set_line(n, text) (1-indexed)
        buf.set(
            "set_line",
            lua.create_function(|lua, (n, text): (usize, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if n > 0 {
                        ctx.set_lines.push((n - 1, text));
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.get_lines(start, end) → table of strings (0-indexed, exclusive end)
        // Neovim-compatible: nvim_buf_get_lines(0, start, end, false)
        buf.set(
            "get_lines",
            lua.create_function(|lua, (start, end): (i64, i64)| {
                let ctx = lua.app_data_ref::<PluginCallContext>();
                let t = lua.create_table()?;
                if let Some(ctx) = ctx {
                    let len = if let Some(ref rope) = ctx.buf_rope {
                        rope.len_lines() as i64
                    } else {
                        ctx.buf_lines.len() as i64
                    };
                    // Negative indices count from end (Neovim convention)
                    let s = if start < 0 {
                        (len + start).max(0) as usize
                    } else {
                        (start as usize).min(len as usize)
                    };
                    let e = if end < 0 {
                        (len + end).max(0) as usize
                    } else {
                        (end as usize).min(len as usize)
                    };
                    if let Some(ref rope) = ctx.buf_rope {
                        for (out_i, line_i) in (s..e).enumerate() {
                            t.set(out_i + 1, rope.line(line_i).to_string())?;
                        }
                    } else {
                        for (i, line) in ctx.buf_lines[s..e].iter().enumerate() {
                            t.set(i + 1, line.as_str())?;
                        }
                    }
                }
                Ok(t)
            })?,
        )?;

        // vimcode.buf.set_lines(start, end, lines) (0-indexed, exclusive end)
        // Neovim-compatible: nvim_buf_set_lines(0, start, end, false, lines)
        buf.set(
            "set_lines",
            lua.create_function(|lua, (start, end, lines): (i64, i64, LuaTable)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    let len = if let Some(ref rope) = ctx.buf_rope {
                        rope.len_lines() as i64
                    } else {
                        ctx.buf_lines.len() as i64
                    };
                    let s = if start < 0 {
                        (len + start).max(0) as usize
                    } else {
                        start as usize
                    };
                    let e = if end < 0 {
                        (len + end).max(0) as usize
                    } else {
                        end as usize
                    };
                    let mut new_lines = Vec::new();
                    for i in 1..=lines.len().unwrap_or(0) {
                        if let Ok(line) = lines.get::<_, String>(i) {
                            new_lines.push(line);
                        }
                    }
                    ctx.set_lines_range.push((s, e, new_lines));
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.path() → string or nil
        buf.set(
            "path",
            lua.create_function(|lua, ()| {
                Ok(lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.buf_path.clone()))
            })?,
        )?;

        // vimcode.buf.line_count() → integer
        buf.set(
            "line_count",
            lua.create_function(|lua, ()| {
                Ok(lua
                    .app_data_ref::<PluginCallContext>()
                    .map(|ctx| {
                        ctx.buf_rope
                            .as_ref()
                            .map(|r| r.len_lines())
                            .unwrap_or(ctx.buf_lines.len())
                    })
                    .unwrap_or(0))
            })?,
        )?;

        // vimcode.buf.cursor() → {line, col}  (1-indexed)
        buf.set(
            "cursor",
            lua.create_function(|lua, ()| {
                let t = lua.create_table()?;
                if let Some(ctx) = lua.app_data_ref::<PluginCallContext>() {
                    t.set("line", ctx.cursor_line)?;
                    t.set("col", ctx.cursor_col)?;
                } else {
                    t.set("line", 1usize)?;
                    t.set("col", 1usize)?;
                }
                Ok(t)
            })?,
        )?;

        // vimcode.buf.set_cursor(line, col)  (1-indexed)
        buf.set(
            "set_cursor",
            lua.create_function(|lua, (line, col): (usize, usize)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if line > 0 && col > 0 {
                        ctx.set_cursor = Some((line, col));
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.insert_line(n, text)  (1-indexed, inserts before line n)
        buf.set(
            "insert_line",
            lua.create_function(|lua, (n, text): (usize, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if n > 0 {
                        ctx.insert_lines.push((n, text));
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.delete_line(n)  (1-indexed)
        buf.set(
            "delete_line",
            lua.create_function(|lua, n: usize| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if n > 0 {
                        ctx.delete_lines.push(n);
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.annotate_line(n, text)  (1-indexed)
        buf.set(
            "annotate_line",
            lua.create_function(|lua, (n, text): (usize, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if n > 0 {
                        ctx.annotate_lines.push((n, text));
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.clear_annotations()
        buf.set(
            "clear_annotations",
            lua.create_function(|lua, ()| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.clear_annotations = true;
                    ctx.annotate_lines.clear();
                }
                Ok(())
            })?,
        )?;

        // vimcode.buf.open_scratch(name, content, opts)
        // opts: { readonly=true, filetype="diff", split="vertical"|"horizontal"|nil }
        buf.set(
            "open_scratch",
            lua.create_function(
                |lua, (name, content, opts): (String, String, Option<LuaTable>)| {
                    let mut read_only = true;
                    let mut filetype = None;
                    let mut split = None;
                    if let Some(ref t) = opts {
                        if let Ok(ro) = t.get::<_, bool>("readonly") {
                            read_only = ro;
                        }
                        if let Ok(ft) = t.get::<_, String>("filetype") {
                            filetype = Some(ft);
                        }
                        if let Ok(s) = t.get::<_, String>("split") {
                            split = Some(s);
                        }
                    }
                    if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                        ctx.scratch_buffers.push(ScratchBufferRequest {
                            name,
                            content,
                            read_only,
                            filetype,
                            split,
                        });
                    }
                    Ok(())
                },
            )?,
        )?;

        vimcode.set("buf", buf)?;

        // ── vimcode.opt subtable ────────────────────────────────────────────
        let opt = lua.create_table()?;

        // vimcode.opt.get(key) → string
        opt.set(
            "get",
            lua.create_function(|lua, key: String| {
                Ok(lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| {
                        let v = ctx.settings_snapshot.get(&key)?;
                        if v.is_empty() {
                            None
                        } else {
                            Some(v.clone())
                        }
                    })
                    .unwrap_or_default())
            })?,
        )?;

        // vimcode.opt.set(key, value) — applied after callback returns
        opt.set(
            "set",
            lua.create_function(|lua, (key, value): (String, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.set_settings.push((key, value));
                }
                Ok(())
            })?,
        )?;

        vimcode.set("opt", opt)?;

        // ── vimcode.state subtable ──────────────────────────────────────────
        let state = lua.create_table()?;

        // vimcode.state.mode() → string (e.g. "Normal", "Insert", "Visual")
        state.set(
            "mode",
            lua.create_function(|lua, ()| {
                Ok(lua
                    .app_data_ref::<PluginCallContext>()
                    .map(|ctx| ctx.mode_name.clone())
                    .unwrap_or_default())
            })?,
        )?;

        // vimcode.state.register(char) → {content, linewise} or nil
        state.set(
            "register",
            lua.create_function(|lua, reg: String| {
                let ch = match reg.chars().next() {
                    Some(c) => c,
                    None => return Ok(LuaValue::Nil),
                };
                let ctx = match lua.app_data_ref::<PluginCallContext>() {
                    Some(c) => c,
                    None => return Ok(LuaValue::Nil),
                };
                match ctx.registers_snapshot.get(&ch) {
                    Some((content, linewise)) => {
                        let t = lua.create_table()?;
                        t.set("content", content.clone())?;
                        t.set("linewise", *linewise)?;
                        Ok(LuaValue::Table(t))
                    }
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.state.set_register(char, content, linewise)
        state.set(
            "set_register",
            lua.create_function(|lua, (reg, content, linewise): (String, String, bool)| {
                if let Some(ch) = reg.chars().next() {
                    if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                        ctx.set_registers.push((ch, content, linewise));
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.state.mark(char) → {line, col} (1-indexed) or nil
        state.set(
            "mark",
            lua.create_function(|lua, mark: String| {
                let ch = match mark.chars().next() {
                    Some(c) => c,
                    None => return Ok(LuaValue::Nil),
                };
                let ctx = match lua.app_data_ref::<PluginCallContext>() {
                    Some(c) => c,
                    None => return Ok(LuaValue::Nil),
                };
                match ctx.marks_snapshot.get(&ch) {
                    Some((line, col)) => {
                        let t = lua.create_table()?;
                        t.set("line", *line)?;
                        t.set("col", *col)?;
                        Ok(LuaValue::Table(t))
                    }
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.state.range() → {first, last} (1-indexed, inclusive) when
        // the command was invoked with an explicit address range (e.g.
        // `:'<,'>Name`), or nil for a plain `:Name` call.
        state.set(
            "range",
            lua.create_function(|lua, ()| {
                let ctx = match lua.app_data_ref::<PluginCallContext>() {
                    Some(c) => c,
                    None => return Ok(LuaValue::Nil),
                };
                match ctx.cmd_range {
                    Some((first, last)) => {
                        let t = lua.create_table()?;
                        t.set("first", first)?;
                        t.set("last", last)?;
                        Ok(LuaValue::Table(t))
                    }
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.state.filetype() → string (e.g. "rust", "python") or ""
        state.set(
            "filetype",
            lua.create_function(|lua, ()| {
                Ok(lua
                    .app_data_ref::<PluginCallContext>()
                    .map(|ctx| ctx.filetype.clone())
                    .unwrap_or_default())
            })?,
        )?;

        vimcode.set("state", state)?;

        // ── vimcode.git subtable ────────────────────────────────────────────
        let git_tbl = lua.create_table()?;

        // vimcode.git.blame_line(n) → {hash, author, date, relative_date, message} or nil
        git_tbl.set(
            "blame_line",
            lua.create_function(|lua, n: usize| {
                let (cwd_path, buf_path_os) = {
                    let ctx = match lua.app_data_ref::<PluginCallContext>() {
                        Some(c) => c,
                        None => return Ok(LuaValue::Nil),
                    };
                    (ctx.cwd_path.clone(), ctx.buf_path_os.clone())
                };
                let file = match buf_path_os {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(cwd_path.as_deref().unwrap_or(&file))
                    .unwrap_or_else(|| file.parent().map(|p| p.to_path_buf()).unwrap_or_default());
                // Only pipe in-memory content when the buffer has unsaved changes.
                // For a clean buffer the committed content on disk is identical,
                // so we skip the expensive `--contents -` path (which requires
                // building a full-file String and spawning git with stdin).
                // buf_lines come from Ropey's line() which includes the trailing
                // \n on each line, so join with "" not "\n".
                let buf_content: Option<String> = {
                    let ctx = lua.app_data_ref::<PluginCallContext>();
                    ctx.and_then(|c| {
                        if c.buf_dirty {
                            Some(c.buf_lines.join(""))
                        } else {
                            None
                        }
                    })
                };
                let info = match git::blame_line(&repo_root, &file, n, buf_content.as_deref()) {
                    Some(i) => i,
                    None => return Ok(LuaValue::Nil),
                };
                let t = lua.create_table()?;
                t.set("hash", info.hash)?;
                t.set("author", info.author)?;
                t.set("date", info.timestamp)?;
                t.set("relative_date", info.relative_date)?;
                t.set("message", info.message)?;
                t.set("not_committed", info.not_committed)?;
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.log_file(limit) → [{hash, message}, ...]
        git_tbl.set(
            "log_file",
            lua.create_function(|lua, limit: usize| {
                let (cwd_path, buf_path_os) = {
                    let ctx = match lua.app_data_ref::<PluginCallContext>() {
                        Some(c) => c,
                        None => {
                            return lua.create_table();
                        }
                    };
                    (ctx.cwd_path.clone(), ctx.buf_path_os.clone())
                };
                let file = match buf_path_os {
                    Some(p) => p,
                    None => return lua.create_table(),
                };
                let repo_root = git::find_repo_root(cwd_path.as_deref().unwrap_or(&file))
                    .unwrap_or_else(|| file.parent().map(|p| p.to_path_buf()).unwrap_or_default());
                let entries = git::log_file(&repo_root, &file, limit);
                let t = lua.create_table()?;
                for (i, e) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("hash", e.hash)?;
                    row.set("message", e.message)?;
                    t.set(i + 1, row)?;
                }
                Ok(t)
            })?,
        )?;

        // vimcode.git.show(hash) → string or nil
        git_tbl.set(
            "show",
            lua.create_function(|lua, hash: String| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                match git::show_commit(&dir, &hash) {
                    Some(s) => Ok(LuaValue::String(lua.create_string(&s)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.blame_file() → [{hash, author, date, relative_date, message, not_committed}, ...]
        git_tbl.set(
            "blame_file",
            lua.create_function(|lua, ()| {
                let (cwd_path, buf_path_os, buf_dirty) = {
                    let ctx = match lua.app_data_ref::<PluginCallContext>() {
                        Some(c) => c,
                        None => return lua.create_table().map(LuaValue::Table),
                    };
                    (ctx.cwd_path.clone(), ctx.buf_path_os.clone(), ctx.buf_dirty)
                };
                let file = match buf_path_os {
                    Some(p) => p,
                    None => return lua.create_table().map(LuaValue::Table),
                };
                let repo_root = git::find_repo_root(cwd_path.as_deref().unwrap_or(&file))
                    .unwrap_or_else(|| file.parent().map(|p| p.to_path_buf()).unwrap_or_default());
                let buf_content: Option<String> = if buf_dirty {
                    lua.app_data_ref::<PluginCallContext>()
                        .map(|c| c.buf_lines.join(""))
                } else {
                    None
                };
                let entries = git::blame_file_structured(&repo_root, &file, buf_content.as_deref());
                let t = lua.create_table()?;
                for (i, info) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("hash", info.hash)?;
                    row.set("author", info.author)?;
                    row.set("date", info.timestamp)?;
                    row.set("relative_date", info.relative_date)?;
                    row.set("message", info.message)?;
                    row.set("not_committed", info.not_committed)?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.line_log(start, end, limit) → [{hash, author, date, message}, ...]
        git_tbl.set(
            "line_log",
            lua.create_function(|lua, (start, end, limit): (usize, usize, usize)| {
                let (cwd_path, buf_path_os) = {
                    let ctx = match lua.app_data_ref::<PluginCallContext>() {
                        Some(c) => c,
                        None => return lua.create_table().map(LuaValue::Table),
                    };
                    (ctx.cwd_path.clone(), ctx.buf_path_os.clone())
                };
                let file = match buf_path_os {
                    Some(p) => p,
                    None => return lua.create_table().map(LuaValue::Table),
                };
                let repo_root = git::find_repo_root(cwd_path.as_deref().unwrap_or(&file))
                    .unwrap_or_else(|| file.parent().map(|p| p.to_path_buf()).unwrap_or_default());
                let entries = git::log_line_range(&repo_root, &file, start, end, limit);
                let t = lua.create_table()?;
                for (i, e) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("hash", e.hash)?;
                    row.set("author", e.author)?;
                    row.set("date", e.date)?;
                    row.set("message", e.message)?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.diff_ref(ref) → string or nil
        git_tbl.set(
            "diff_ref",
            lua.create_function(|lua, ref_spec: String| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                match git::diff_against_ref(&dir, &ref_spec) {
                    Some(s) if !s.trim().is_empty() => Ok(LuaValue::String(lua.create_string(&s)?)),
                    _ => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.file_log(limit) → [{hash, author, date, message, stat}, ...]
        // (detailed version, replaces the simple log_file for richer data)
        git_tbl.set(
            "file_log_detailed",
            lua.create_function(|lua, limit: usize| {
                let (cwd_path, buf_path_os) = {
                    let ctx = match lua.app_data_ref::<PluginCallContext>() {
                        Some(c) => c,
                        None => return lua.create_table().map(LuaValue::Table),
                    };
                    (ctx.cwd_path.clone(), ctx.buf_path_os.clone())
                };
                let file = match buf_path_os {
                    Some(p) => p,
                    None => return lua.create_table().map(LuaValue::Table),
                };
                let repo_root = git::find_repo_root(cwd_path.as_deref().unwrap_or(&file))
                    .unwrap_or_else(|| file.parent().map(|p| p.to_path_buf()).unwrap_or_default());
                let entries = git::file_log_detailed(&repo_root, &file, limit);
                let t = lua.create_table()?;
                for (i, e) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("hash", e.hash)?;
                    row.set("author", e.author)?;
                    row.set("date", e.date)?;
                    row.set("message", e.message)?;
                    row.set("stat", e.stat)?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.repo_root() → string or nil
        git_tbl.set(
            "repo_root",
            lua.create_function(|lua, ()| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                match cwd_path.and_then(|p| git::find_repo_root(&p)) {
                    Some(root) => Ok(LuaValue::String(
                        lua.create_string(root.to_string_lossy().as_bytes())?,
                    )),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.branch() → string or nil
        git_tbl.set(
            "branch",
            lua.create_function(|lua, ()| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                match git::current_branch(&dir) {
                    Some(b) => Ok(LuaValue::String(lua.create_string(&b)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.stash_list() → [{index, message, branch}, ...]
        git_tbl.set(
            "stash_list",
            lua.create_function(|lua, ()| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return lua.create_table().map(LuaValue::Table),
                };
                let entries = git::stash_list(&dir);
                let t = lua.create_table()?;
                for (i, e) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("index", e.index)?;
                    row.set("message", e.message)?;
                    row.set("branch", e.branch)?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.stash_push(msg) → string (result message)
        git_tbl.set(
            "stash_push",
            lua.create_function(|lua, msg: Option<String>| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok("no working directory".to_string()),
                };
                match git::stash_push(&dir, msg.as_deref()) {
                    Ok(s) => Ok(s),
                    Err(e) => Ok(format!("Error: {}", e)),
                }
            })?,
        )?;

        // vimcode.git.stash_pop(index) → string (result message)
        git_tbl.set(
            "stash_pop",
            lua.create_function(|lua, index: Option<usize>| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok("no working directory".to_string()),
                };
                match git::stash_pop(&dir, index.unwrap_or(0)) {
                    Ok(s) => Ok(s),
                    Err(e) => Ok(format!("Error: {}", e)),
                }
            })?,
        )?;

        // vimcode.git.stash_show(index) → string or nil
        git_tbl.set(
            "stash_show",
            lua.create_function(|lua, index: Option<usize>| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                match git::stash_show(&dir, index.unwrap_or(0)) {
                    Some(s) => Ok(LuaValue::String(lua.create_string(&s)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.log(limit) → [{hash, message}, ...] (repo-wide log)
        git_tbl.set(
            "log",
            lua.create_function(|lua, limit: usize| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return lua.create_table().map(LuaValue::Table),
                };
                let entries = git::git_log(&dir, limit);
                let t = lua.create_table()?;
                for (i, e) in entries.into_iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("hash", e.hash)?;
                    row.set("message", e.message)?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.log_commit(hash) → {hash, message} or nil
        git_tbl.set(
            "log_commit",
            lua.create_function(|lua, hash: String| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                match git::git_log_commit(&dir, &hash) {
                    Some(e) => {
                        let row = lua.create_table()?;
                        row.set("hash", e.hash)?;
                        row.set("message", e.message)?;
                        Ok(LuaValue::Table(row))
                    }
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.branches() → [{name, is_current, upstream, ahead_behind}]
        git_tbl.set(
            "branches",
            lua.create_function(|lua, ()| {
                let cwd = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let branches = git::list_branches(&dir);
                let t = lua.create_table()?;
                for (i, b) in branches.iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("name", b.name.as_str())?;
                    row.set("is_current", b.is_current)?;
                    row.set(
                        "upstream",
                        if b.upstream.is_some() {
                            LuaValue::String(
                                lua.create_string(b.upstream.as_deref().unwrap_or(""))?,
                            )
                        } else {
                            LuaValue::Nil
                        },
                    )?;
                    row.set(
                        "ahead_behind",
                        if b.ahead_behind.is_some() {
                            LuaValue::String(
                                lua.create_string(b.ahead_behind.as_deref().unwrap_or(""))?,
                            )
                        } else {
                            LuaValue::Nil
                        },
                    )?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.commit_url(hash) → string or nil (HTTPS URL to commit on hosting platform)
        git_tbl.set(
            "commit_url",
            lua.create_function(|lua, hash: String| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(&dir).unwrap_or(dir);
                match git::commit_url(&repo_root, &hash) {
                    Some(url) => Ok(LuaValue::String(lua.create_string(&url)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.remote_url() → string or nil (HTTPS base URL of the origin remote)
        git_tbl.set(
            "remote_url",
            lua.create_function(|lua, ()| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(&dir).unwrap_or(dir);
                match git::remote_url(&repo_root) {
                    Some(url) => Ok(LuaValue::String(lua.create_string(&url)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.commit_files(hash) → [{status="M", path="src/main.rs"}, ...] or nil
        git_tbl.set(
            "commit_files",
            lua.create_function(|lua, hash: String| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(&dir).unwrap_or(dir);
                let files = git::commit_files(&repo_root, &hash);
                if files.is_empty() {
                    return Ok(LuaValue::Nil);
                }
                let t = lua.create_table()?;
                for (i, f) in files.iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("status", lua.create_string(f.status.to_string())?)?;
                    row.set("path", lua.create_string(&f.path)?)?;
                    t.set(i + 1, row)?;
                }
                Ok(LuaValue::Table(t))
            })?,
        )?;

        // vimcode.git.diff_file(hash, path) → string or nil (file content at commit)
        git_tbl.set(
            "diff_file",
            lua.create_function(|lua, (hash, path): (String, String)| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(&dir).unwrap_or(dir);
                match git::diff_file_at_commit(&repo_root, &hash, &path) {
                    Some(content) => Ok(LuaValue::String(lua.create_string(&content)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.open_diff(hash, path) — open side-by-side diff (hash~1 vs hash)
        git_tbl.set(
            "open_diff",
            lua.create_function(|lua, (hash, path): (String, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.commit_file_diff = Some((hash, path));
                }
                Ok(())
            })?,
        )?;

        // vimcode.git.show_file(hash, path) → string or nil (diff for a file in a commit)
        git_tbl.set(
            "show_file",
            lua.create_function(|lua, (hash, path): (String, String)| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(&dir).unwrap_or(dir);
                match git::show_commit_file(&repo_root, &hash, &path) {
                    Some(content) => Ok(LuaValue::String(lua.create_string(&content)?)),
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.git.commit_detail(hash) → {hash, author, date, message, stat} or nil
        git_tbl.set(
            "commit_detail",
            lua.create_function(|lua, hash: String| {
                let cwd_path = lua
                    .app_data_ref::<PluginCallContext>()
                    .and_then(|ctx| ctx.cwd_path.clone());
                let dir = match cwd_path {
                    Some(p) => p,
                    None => return Ok(LuaValue::Nil),
                };
                let repo_root = git::find_repo_root(&dir).unwrap_or(dir);
                match git::commit_detail(&repo_root, &hash) {
                    Some(detail) => {
                        let t = lua.create_table()?;
                        t.set("hash", lua.create_string(&detail.hash)?)?;
                        t.set("author", lua.create_string(&detail.author)?)?;
                        t.set("date", lua.create_string(&detail.date)?)?;
                        t.set("message", lua.create_string(&detail.message)?)?;
                        t.set("stat", lua.create_string(&detail.stat)?)?;
                        Ok(LuaValue::Table(t))
                    }
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        vimcode.set("git", git_tbl)?;

        // ── vimcode.panel subtable ──────────────────────────────────────────
        let panel_tbl = lua.create_table()?;

        // vimcode.panel.register(name, opts) — register an extension panel
        panel_tbl.set(
            "register",
            lua.create_function(|lua, (name, opts): (String, LuaTable)| {
                let title: String = opts.get("title").unwrap_or_default();
                let icon_str: String = opts.get("icon").unwrap_or_default();
                let icon = icon_str
                    .chars()
                    .next()
                    .unwrap_or(crate::icons::PLUGIN_FALLBACK.c());
                let fb_str: String = opts.get("fallback_icon").unwrap_or_default();
                let fallback_icon = fb_str.chars().next();
                let sections_val: LuaTable = opts.get("sections")?;
                let mut sections = Vec::new();
                for (_, s) in sections_val.pairs::<usize, String>().flatten() {
                    sections.push(s);
                }
                if sections.is_empty() {
                    sections.push("Default".to_string());
                }
                let mut toolbar = Vec::new();
                if let Ok(toolbar_val) = opts.get::<_, LuaTable>("toolbar") {
                    for (_, btn) in toolbar_val.pairs::<usize, LuaTable>().flatten() {
                        let id: String = btn.get("id").unwrap_or_default();
                        if id.is_empty() {
                            continue;
                        }
                        let label: String = btn.get("label").unwrap_or_default();
                        let icon_str: String = btn.get("icon").unwrap_or_default();
                        toolbar.push(PanelToolbarButton {
                            id,
                            label,
                            icon: icon_str.chars().next(),
                        });
                    }
                }
                let reg = PanelRegistration {
                    name: name.clone(),
                    title,
                    icon,
                    fallback_icon,
                    sections,
                    toolbar,
                };
                // During load_one_plugin: write to PluginRegistrations
                if let Some(mut regs) = lua.app_data_mut::<PluginRegistrations>() {
                    regs.panels.push(reg.clone());
                }
                // During runtime calls: write to PluginCallContext
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.panel_registrations.push(reg);
                }
                Ok(())
            })?,
        )?;

        // vimcode.panel.set_items(name, section, items)
        panel_tbl.set(
            "set_items",
            lua.create_function(
                |lua, (name, section, items_tbl): (String, String, LuaTable)| {
                    let mut items = Vec::new();
                    for (_, row) in items_tbl.pairs::<usize, LuaTable>().flatten() {
                        let text: String = row.get("text").unwrap_or_default();
                        let hint: String = row.get("hint").unwrap_or_default();
                        let icon: String = row.get("icon").unwrap_or_default();
                        let indent: u8 = row.get("indent").unwrap_or(0);
                        let style_str: String = row.get("style").unwrap_or_default();
                        let style = match style_str.as_str() {
                            "header" => ExtPanelStyle::Header,
                            "dim" => ExtPanelStyle::Dim,
                            "accent" => ExtPanelStyle::Accent,
                            _ => ExtPanelStyle::Normal,
                        };
                        let id: String = row.get("id").unwrap_or_default();
                        let expandable: bool = row.get("expandable").unwrap_or(false);
                        let expanded: bool = row.get("expanded").unwrap_or(false);
                        let parent_id: String = row.get("parent_id").unwrap_or_default();
                        let is_separator: bool = row.get("is_separator").unwrap_or(false);
                        // Parse actions: [{label="Stage", key="s"}, ...]
                        let mut actions = Vec::new();
                        if let Ok(acts_tbl) = row.get::<_, LuaTable>("actions") {
                            for (_, act) in acts_tbl.pairs::<usize, LuaTable>().flatten() {
                                actions.push(ExtPanelAction {
                                    label: act.get("label").unwrap_or_default(),
                                    key: act.get("key").unwrap_or_default(),
                                });
                            }
                        }
                        // Parse badges: [{text="main", color="green"}, ...]
                        let mut badges = Vec::new();
                        if let Ok(bdg_tbl) = row.get::<_, LuaTable>("badges") {
                            for (_, bdg) in bdg_tbl.pairs::<usize, LuaTable>().flatten() {
                                badges.push(ExtPanelBadge {
                                    text: bdg.get("text").unwrap_or_default(),
                                    color: bdg.get("color").unwrap_or_default(),
                                });
                            }
                        }
                        items.push(ExtPanelItem {
                            text,
                            hint,
                            icon,
                            indent,
                            style,
                            id,
                            expandable,
                            expanded,
                            parent_id,
                            actions,
                            badges,
                            is_separator,
                        });
                    }
                    if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                        ctx.panel_set_items.push((name, section, items));
                    }
                    Ok(())
                },
            )?,
        )?;

        // vimcode.panel.set_hover(panel_name, item_id, markdown) — register hover content
        panel_tbl.set(
            "set_hover",
            lua.create_function(
                |lua, (panel_name, item_id, markdown): (String, String, String)| {
                    if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                        ctx.panel_hover_entries
                            .push((panel_name, item_id, markdown));
                    }
                    Ok(())
                },
            )?,
        )?;

        // vimcode.panel.set_context_menu(panel_name, items) — declare a native
        // context menu for the row a `panel_context_menu` event was just fired
        // for. `items` is a table of `{id, label, disabled?}`; call this only
        // from inside a `panel_context_menu` handler — the engine reads it
        // right after dispatching that event and discards it otherwise.
        panel_tbl.set(
            "set_context_menu",
            lua.create_function(|lua, (panel_name, items_tbl): (String, LuaTable)| {
                let mut entries = Vec::new();
                for (_, row) in items_tbl.pairs::<usize, LuaTable>().flatten() {
                    let id: String = row.get("id").unwrap_or_default();
                    // `id` is echoed verbatim into the `|`-delimited
                    // `panel_action` event arg (`panel|section|item_id|id|index`),
                    // so a literal `|` here would shift every field after
                    // it — replace rather than reject so a plugin author's
                    // typo doesn't silently drop the whole menu entry.
                    let id = id.replace('|', "_");
                    let label: String = row.get("label").unwrap_or_default();
                    let disabled: bool = row.get("disabled").unwrap_or(false);
                    entries.push(PanelContextMenuEntry {
                        id,
                        label,
                        disabled,
                    });
                }
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.panel_context_menu_items.push((panel_name, entries));
                }
                Ok(())
            })?,
        )?;

        // vimcode.panel.set_help(panel_name, bindings) — register help popup bindings
        // bindings is a table of {key, description} pairs
        panel_tbl.set(
            "set_help",
            lua.create_function(|lua, (panel_name, bindings): (String, LuaTable)| {
                let mut entries = Vec::new();
                for pair in bindings.sequence_values::<LuaTable>() {
                    let t = pair?;
                    let key: String = t.get(1)?;
                    let desc: String = t.get(2)?;
                    entries.push((key, desc));
                }
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.panel_help_entries.push((panel_name, entries));
                } else if let Some(mut reg) = lua.app_data_mut::<PluginRegistrations>() {
                    reg.help_bindings.push((panel_name, entries));
                }
                Ok(())
            })?,
        )?;

        // vimcode.panel.parse_event(arg) — split "|"-delimited event arg into table
        panel_tbl.set(
            "parse_event",
            lua.create_function(|lua, arg: String| {
                let parts: Vec<&str> = arg.splitn(5, '|').collect();
                let t = lua.create_table()?;
                t.set("panel", parts.first().copied().unwrap_or(""))?;
                t.set("section", parts.get(1).copied().unwrap_or(""))?;
                t.set("id", parts.get(2).copied().unwrap_or(""))?;
                t.set("key", parts.get(3).copied().unwrap_or(""))?;
                t.set(
                    "index",
                    parts
                        .get(4)
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0),
                )?;
                Ok(t)
            })?,
        )?;

        // vimcode.panel.get_input(panel_name) — get the current input field text
        panel_tbl.set(
            "get_input",
            lua.create_function(|lua, panel_name: String| {
                if let Some(ctx) = lua.app_data_ref::<PluginCallContext>() {
                    if let Some(text) = ctx.panel_input_snapshot.get(&panel_name) {
                        return Ok(text.clone());
                    }
                }
                Ok(String::new())
            })?,
        )?;

        // vimcode.panel.set_input(panel_name, text) — set the input field text
        panel_tbl.set(
            "set_input",
            lua.create_function(|lua, (panel_name, text): (String, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.panel_input_values.push((panel_name, text));
                }
                Ok(())
            })?,
        )?;

        // vimcode.panel.reveal(panel_name, section_name, item_id) — switch to panel and highlight item
        panel_tbl.set(
            "reveal",
            lua.create_function(
                |lua, (panel_name, section_name, item_id): (String, String, String)| {
                    if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                        ctx.panel_reveal_request = Some((panel_name, section_name, item_id));
                    }
                    Ok(())
                },
            )?,
        )?;

        vimcode.set("panel", panel_tbl)?;

        // ── vimcode.ui subtable ────────────────────────────────────────────
        let ui_tbl = lua.create_table()?;

        // vimcode.ui.register_view(name, {title=, icon=, fallback_icon=,
        //                                 sidebar=bool, render=fn, on_event=fn})
        //
        // Load-time only (like `vimcode.command` / `vimcode.keymap`): the two
        // callbacks are stashed in the Lua registry so they survive the load and
        // can be fired from any later dispatch. `PluginRegistrations` is only
        // installed while a plugin's top-level chunk runs, so a `register_view`
        // from inside a callback is a no-op — documented in EXTENSIONS.md.
        //
        // `sidebar` (default `true`) controls whether the view also gets an
        // activity-bar panel. `sidebar = false` registers a tab-only view: it
        // is still a valid `vimcode.ui.open_view` target, but has no
        // activity-bar icon and no sidebar entry point.
        ui_tbl.set(
            "register_view",
            lua.create_function(|lua, (name, opts): (String, LuaTable)| {
                if name.is_empty() {
                    return Err(LuaError::RuntimeError(
                        "vimcode.ui.register_view: name must not be empty".to_string(),
                    ));
                }
                let render: LuaFunction = opts.get("render").map_err(|_| {
                    LuaError::RuntimeError(format!(
                        "vimcode.ui.register_view({name:?}): `render` must be a function"
                    ))
                })?;
                let render_key = lua.create_registry_value(render)?;
                let on_event_key = match opts.get::<_, LuaFunction>("on_event") {
                    Ok(f) => Some(lua.create_registry_value(f)?),
                    Err(_) => None,
                };
                let title: String = opts.get("title").unwrap_or_default();
                let title = if title.is_empty() {
                    name.clone()
                } else {
                    title
                };
                let icon_str: String = opts.get("icon").unwrap_or_default();
                let icon = icon_str
                    .chars()
                    .next()
                    .unwrap_or(crate::icons::PLUGIN_FALLBACK.c());
                let fb_str: String = opts.get("fallback_icon").unwrap_or_default();
                let panel = PanelRegistration {
                    name: name.clone(),
                    title,
                    icon,
                    fallback_icon: fb_str.chars().next(),
                    // A view-backed panel paints a `quadraui::Form`, not
                    // sections of tree rows — but the sidebar's activity-bar
                    // registration path is shared with `vimcode.panel.register`,
                    // which requires at least one section name.
                    sections: vec!["Default".to_string()],
                    // Form-backed views have no tree toolbar row; only
                    // `vimcode.panel.register`'s `toolbar` option populates this.
                    toolbar: Vec::new(),
                };
                // `Option<bool>` maps an absent/`Nil` key to `None`, which
                // defaults to `true`; only an explicit `sidebar = false`
                // yields `Some(false)`.
                let sidebar: bool = opts.get::<_, Option<bool>>("sidebar")?.unwrap_or(true);
                if let Some(mut regs) = lua.app_data_mut::<PluginRegistrations>() {
                    regs.views.push(ViewRegistration {
                        panel,
                        render: render_key,
                        on_event: on_event_key,
                        sidebar,
                    });
                }
                Ok(())
            })?,
        )?;

        // vimcode.ui.refresh(name) — re-run a view's `render` callback.
        ui_tbl.set(
            "refresh",
            lua.create_function(|lua, name: String| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if !ctx.plugin_view_refresh.contains(&name) {
                        ctx.plugin_view_refresh.push(name);
                    }
                }
                Ok(())
            })?,
        )?;

        // vimcode.ui.open_view(name, opts) — open a registered view either
        // as an editor-area tab (`{location = "tab"}`, the default), a new
        // window split alongside the active window (`{location = "split"}`
        // for a horizontal/top-bottom split, `{location = "vsplit"}` for a
        // vertical/left-right split — vim's own `:split`/`:vsplit` naming),
        // the single reusable bottom-panel slot (`{location = "dock"}`), the
        // single reusable centred modal over the editor (`{location =
        // "modal"}` — takes keyboard focus; `Escape`, a click outside it or
        // `close_view` dismisses it), or a floating overlay (`{location =
        // "float", anchor = {...}}` — see `lua_float_anchor`'s doc for the
        // `anchor` vocabulary; any number of distinctly named floats may be
        // open at once, unlike every other location).
        // An optional `side` (`"above"`/`"below"` for `"split"`, `"left"`/
        // `"right"` for `"vsplit"`) pins which sibling the new window lands
        // on, overriding `splitbelow`/`splitright`; omitting it falls back
        // to those settings, the way `<C-w>s`/`<C-w>v` already do. `"dock"`
        // and `"modal"` ignore `side` (there is only ever one slot of each,
        // re-pointed to `name` and re-shown if it isn't already — the
        // "reuse by name" behaviour: the same `name` opened twice never
        // creates a second surface). A call with an unsupported `location`/`side`, a `side`
        // from the wrong axis (e.g. `"left"` with `location = "split"`), or
        // a `name` that isn't a registered view is a Lua error rather than
        // a silent no-op, matching `register_view`'s "fail loudly at the
        // Lua/Rust boundary" convention.
        //
        // Immediate ("live engine") API, like `vimcode.buffer.*`: opening a
        // tab, split, dock, modal or float is a structural engine mutation
        // (`Engine::open_plugin_view_tab`/`open_plugin_view_split`/
        // `open_plugin_view_dock`/`open_plugin_view_float`), not queued
        // output data, so it needs `live_engine` the way `vimcode.buffer.
        // create` does rather than a `PluginCallContext` field
        // `apply_plugin_ctx` applies later.
        ui_tbl.set(
            "open_view",
            lua.create_function(|_, (name, opts): (String, Option<LuaTable>)| {
                let location: String = opts
                    .as_ref()
                    .and_then(|t| t.get::<_, String>("location").ok())
                    .unwrap_or_else(|| "tab".to_string());
                let side: Option<String> =
                    opts.as_ref().and_then(|t| t.get::<_, String>("side").ok());
                let opened = match location.as_str() {
                    "tab" => live_engine("vimcode.ui.open_view", move |e| {
                        e.open_plugin_view_tab(&name)
                    })?,
                    "dock" => live_engine("vimcode.ui.open_view", move |e| {
                        e.open_plugin_view_dock(&name)
                    })?,
                    "modal" => live_engine("vimcode.ui.open_view", move |e| {
                        e.open_plugin_view_modal(&name)
                    })?,
                    "float" => {
                        let context = format!("vimcode.ui.open_view({name:?})");
                        let opts_table = opts.as_ref().ok_or_else(|| {
                            LuaError::RuntimeError(format!(
                                "{context}: location \"float\" requires an `anchor` in opts"
                            ))
                        })?;
                        let spec = lua_float_spec(opts_table, &context)?;
                        live_engine("vimcode.ui.open_view", move |e| {
                            e.open_plugin_view_float(&name, spec)
                        })?
                    }
                    "split" | "vsplit" => {
                        let direction = if location == "vsplit" {
                            SplitDirection::Vertical
                        } else {
                            SplitDirection::Horizontal
                        };
                        let new_first = match (direction, side.as_deref()) {
                            (_, None) => None,
                            (SplitDirection::Horizontal, Some("above")) => Some(true),
                            (SplitDirection::Horizontal, Some("below")) => Some(false),
                            (SplitDirection::Vertical, Some("left")) => Some(true),
                            (SplitDirection::Vertical, Some("right")) => Some(false),
                            (SplitDirection::Horizontal, Some(other @ ("left" | "right"))) => {
                                return Err(LuaError::RuntimeError(format!(
                                    "vimcode.ui.open_view({name:?}): side {other:?} is for \
                                     \"vsplit\", not \"split\" (expected \"above\" or \
                                     \"below\")"
                                )));
                            }
                            (SplitDirection::Vertical, Some(other @ ("above" | "below"))) => {
                                return Err(LuaError::RuntimeError(format!(
                                    "vimcode.ui.open_view({name:?}): side {other:?} is for \
                                     \"split\", not \"vsplit\" (expected \"left\" or \
                                     \"right\")"
                                )));
                            }
                            (_, Some(other)) => {
                                return Err(LuaError::RuntimeError(format!(
                                    "vimcode.ui.open_view({name:?}): unsupported side \
                                     {other:?} (expected \"above\", \"below\", \"left\" \
                                     or \"right\")"
                                )));
                            }
                        };
                        live_engine("vimcode.ui.open_view", move |e| {
                            let new_first = new_first.unwrap_or(match direction {
                                SplitDirection::Horizontal => !e.settings.splitbelow,
                                SplitDirection::Vertical => !e.settings.splitright,
                            });
                            e.open_plugin_view_split(&name, direction, new_first)
                        })?
                    }
                    other => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.ui.open_view({name:?}): unsupported location {other:?} \
                             (expected \"tab\", \"dock\", \"modal\", \"float\", \"split\" \
                             or \"vsplit\")"
                        )));
                    }
                };
                if !opened {
                    return Err(LuaError::RuntimeError(
                        "vimcode.ui.open_view: name is not a registered view".to_string(),
                    ));
                }
                Ok(())
            })?,
        )?;

        // vimcode.ui.open(tree, opts) -> view. The v3 placement API: places
        // one `ui.widget(kind, props)`-built widget into one of four host
        // surfaces, named by the required `opts.placement`:
        //   - "panel": the bottom-panel dock, like `vimcode.ui.open_view`'s
        //     `location = "dock"`.
        //   - "tab": a new editor-area tab.
        //   - "split": a new window split alongside the active window.
        //     Horizontal (top-bottom, vim's `:split`) by default; `opts.
        //     vertical = true` for a vertical left-right split instead
        //     (vim's `:vsplit`). An optional `opts.side` (`"above"`/
        //     `"below"` for horizontal, `"left"`/`"right"` for vertical)
        //     pins which sibling the new window lands on, overriding
        //     `splitbelow`/`splitright`, exactly like `vimcode.ui.
        //     open_view`'s own `side`.
        //   - "float": a floating overlay — `opts.anchor` is required,
        //     same vocabulary as `vimcode.ui.open_view`'s `location =
        //     "float"` (see `lua_float_anchor`'s doc).
        // `opts.title` names the tab/split window's title (`tab`/`split`
        // only); omitted, it falls back to the widget's own id.
        //
        // `tree` is a widget handle `ui.widget(kind, props)` returned, or
        // its `WidgetId` string directly — not yet a `ui.tree(...)`-built
        // container of several widgets laid out together: decoding that
        // shape needs `quadraui-binding-core`'s layout-tree decoder, which
        // isn't exposed through `quadraui-lua`'s public API yet.
        //
        // Unlike `vimcode.ui.open_view`, the view's name is minted here
        // (never a plugin-chosen string), so there is no "reuse by name" —
        // every call opens a fresh view, even for the same widget. The
        // returned handle's `view:update(tree)` re-points it at a
        // different widget (or the same one, after a `handle:set(...)`
        // mutation some hosts may not auto-repaint without one); `view:
        // close()` removes it from whichever host surface placed it.
        //
        // Immediate ("live engine") API like `vimcode.ui.open_view`:
        // placing a widget is a structural engine mutation, not queued
        // output data.
        ui_tbl.set(
            "open",
            lua.create_function(|lua, (tree, opts): (LuaValue, LuaTable)| {
                let context = "vimcode.ui.open";
                let widget_id = widget_tree_id_from_lua(&tree, context)?;
                let placement: String = opts.get("placement").map_err(|_| {
                    LuaError::RuntimeError(format!(
                        "{context}: `placement` is required (\"panel\", \"tab\", \"split\" \
                         or \"float\")"
                    ))
                })?;
                let title: String = opts
                    .get::<_, Option<String>>("title")?
                    .unwrap_or_else(|| widget_id.clone());
                let name = next_ui_view_name();
                match placement.as_str() {
                    "panel" => {
                        let name = name.clone();
                        live_engine(context, move |e| e.open_plugin_ui_dock(&name, widget_id))?;
                    }
                    "tab" => {
                        let view_name = name.clone();
                        live_engine(context, move |e| {
                            e.open_plugin_ui_tab(&view_name, title, widget_id)
                        })?;
                    }
                    "split" => {
                        let vertical: bool =
                            opts.get::<_, Option<bool>>("vertical")?.unwrap_or(false);
                        let side: Option<String> = opts.get::<_, Option<String>>("side")?;
                        let direction = if vertical {
                            SplitDirection::Vertical
                        } else {
                            SplitDirection::Horizontal
                        };
                        let new_first = match (direction, side.as_deref()) {
                            (_, None) => None,
                            (SplitDirection::Horizontal, Some("above")) => Some(true),
                            (SplitDirection::Horizontal, Some("below")) => Some(false),
                            (SplitDirection::Vertical, Some("left")) => Some(true),
                            (SplitDirection::Vertical, Some("right")) => Some(false),
                            (_, Some(other)) => {
                                return Err(LuaError::RuntimeError(format!(
                                    "{context}: unsupported `side` {other:?} for this \
                                     `vertical` setting (expected \"above\"/\"below\" when \
                                     `vertical` is false, \"left\"/\"right\" when true)"
                                )));
                            }
                        };
                        let view_name = name.clone();
                        live_engine(context, move |e| {
                            let new_first = new_first.unwrap_or(match direction {
                                SplitDirection::Horizontal => !e.settings.splitbelow,
                                SplitDirection::Vertical => !e.settings.splitright,
                            });
                            e.open_plugin_ui_split(
                                &view_name, title, widget_id, direction, new_first,
                            )
                        })?;
                    }
                    "float" => {
                        let spec = lua_float_spec(&opts, context)?;
                        let view_name = name.clone();
                        live_engine(context, move |e| {
                            e.open_plugin_ui_float(&view_name, widget_id, spec)
                        })?;
                    }
                    other => {
                        return Err(LuaError::RuntimeError(format!(
                            "{context}: unsupported `placement` {other:?} (expected \
                             \"panel\", \"tab\", \"split\" or \"float\")"
                        )));
                    }
                }
                make_ui_view_handle(lua, name)
            })?,
        )?;

        // vimcode.ui.close_view(name) -> bool. Closes every tab, split
        // window, dock slot and modal currently showing a view opened via
        // `vimcode.ui.open_view` — a form's Cancel button, or a successful
        // submit that should dismiss its own dialog, has something to call.
        // `false` when `name` was registered but not open anywhere; the
        // editor's own "never close the very last window" guard
        // (`Engine::close_window`) applies, so this can never quit vimcode.
        // Errors if `name` is not a registered view, matching
        // `vimcode.ui.open_view`'s "fail loudly at the Lua/Rust boundary"
        // convention.
        //
        // Immediate ("live engine") API like `vimcode.ui.open_view`:
        // closing a window/tab/dock is a structural engine mutation, not
        // queued `PluginCallContext` output.
        ui_tbl.set(
            "close_view",
            lua.create_function(|_, name: String| {
                let closed =
                    live_engine("vimcode.ui.close_view", move |e| e.close_plugin_view(&name))?;
                closed.ok_or_else(|| {
                    LuaError::RuntimeError(
                        "vimcode.ui.close_view: name is not a registered view".to_string(),
                    )
                })
            })?,
        )?;

        // vimcode.ui.toast{title=, body=, severity=} → integer toast id.
        //
        // Pushes a transient notification onto the same bottom-right toast
        // stack GTK dialogs and the core engine already use (`push_toast`,
        // painted via `render::build_toast_stack` and the `ToastOverlay` widget
        // on both backends). `severity` is one of "info" (default), "success",
        // "warning" or "error", matching `quadraui::ToastSeverity`.
        //
        // Immediate ("live engine") API like `vimcode.ui.open_view`: the toast
        // is live as soon as the call returns, not queued `PluginCallContext`
        // output — fire-and-forget notifications have no later apply phase to
        // land in. The returned id feeds `vimcode.ui.dismiss` below.
        ui_tbl.set(
            "toast",
            lua.create_function(|_, opts: LuaTable| {
                let title: String = opts.get("title").unwrap_or_default();
                let body: String = opts.get("body").unwrap_or_default();
                let severity_str: String = opts
                    .get::<_, Option<String>>("severity")?
                    .unwrap_or_else(|| "info".to_string());
                let severity = match severity_str.as_str() {
                    "info" => quadraui::ToastSeverity::Info,
                    "success" => quadraui::ToastSeverity::Success,
                    "warning" => quadraui::ToastSeverity::Warning,
                    "error" => quadraui::ToastSeverity::Error,
                    other => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.ui.toast: unsupported severity {other:?} (expected \
                             \"info\", \"success\", \"warning\" or \"error\")"
                        )));
                    }
                };
                let id = live_engine("vimcode.ui.toast", move |e| {
                    e.push_toast(&title, &body, severity)
                })?;
                Ok(id)
            })?,
        )?;

        // vimcode.ui.dismiss(id) → bool. Removes a toast pushed by
        // `vimcode.ui.toast`/`vimcode.ui.progress` before its natural
        // lifetime/finish. `false` if `id` was already gone.
        ui_tbl.set(
            "dismiss",
            lua.create_function(|_, id: u64| {
                live_engine("vimcode.ui.dismiss", move |e| e.dismiss_toast(id))
            })?,
        )?;

        // vimcode.ui.progress{title=, label=, fraction=} → integer toast id.
        // `body` is accepted as an alias for `label` (used only when
        // `label` is absent), since both names show up in the wild for
        // this field; `label` is the one documented in EXTENSIONS.md and
        // matches `progress_update`'s third argument.
        //
        // A progress/spinner indicator for async work whose status outlives
        // a single `vimcode.message` line — an HTTP request (`rest-client`),
        // a SQL query (`sql-tool`). `fraction` is a 0..1 number for a
        // determinate bar, or omitted/nil for an indeterminate "Working…"
        // toast. `label` is optional detail text (e.g. a URL or query).
        //
        // Rendered as plain toast body text (a percentage + block-character
        // bar, or "Working…"), so it reuses the toast pipeline every
        // backend already paints — no new overlay primitive or per-backend
        // paint path, and it degrades identically on TUI and GTK. Sticky:
        // stays visible past the normal toast lifetime until
        // `progress_update`/`progress_finish`/`dismiss` removes it.
        ui_tbl.set(
            "progress",
            lua.create_function(|_, opts: LuaTable| {
                let title: String = opts.get("title").unwrap_or_default();
                let label: String = opts
                    .get::<_, Option<String>>("label")?
                    .or(opts.get::<_, Option<String>>("body")?)
                    .unwrap_or_default();
                let fraction: Option<f32> = opts.get::<_, Option<f32>>("fraction")?;
                live_engine("vimcode.ui.progress", move |e| {
                    e.push_progress_toast(&title, fraction, &label)
                })
            })?,
        )?;

        // vimcode.ui.progress_update(id, fraction?, label?) → bool. Redraws
        // the bar/label of a toast started by `vimcode.ui.progress`.
        // `fraction` omitted/nil keeps it indeterminate; `label` omitted/nil
        // keeps whatever label was last set (only an explicit `""` clears
        // it) — so bumping just the fraction doesn't wipe the label.
        // `false` if `id` was already dismissed/finished.
        ui_tbl.set(
            "progress_update",
            lua.create_function(
                |_, (id, fraction, label): (u64, Option<f32>, Option<String>)| {
                    live_engine("vimcode.ui.progress_update", move |e| {
                        e.update_progress_toast(id, fraction, label.as_deref())
                    })
                },
            )?,
        )?;

        // vimcode.ui.progress_finish(id) → bool. Removes the progress toast
        // — the operation is done (or was cancelled). `false` if `id` was
        // already gone.
        ui_tbl.set(
            "progress_finish",
            lua.create_function(|_, id: u64| {
                live_engine("vimcode.ui.progress_finish", move |e| e.dismiss_toast(id))
            })?,
        )?;

        vimcode.set("ui", ui_tbl)?;

        // ── vimcode.completion ───────────────────────────────────────────────
        //
        // `vimcode.completion.register({name, filetypes?, trigger_chars?,
        // priority?, source})` adds a plugin-fed source to the built-in
        // insert-mode completion popup. `source(ctx, request_id)` is called on
        // every completion trigger with `ctx = {buf, line, col, prefix}`
        // (1-indexed `line`/`col`, `buf`/`0` current-buffer handle convention).
        // It returns a table of `{label, insert_text?, kind?, detail?,
        // documentation?}` items for an immediate result, or `nil` to deliver
        // them later — from any async callback (`vimcode.loop.spawn`,
        // `vimcode.http.request`, a timer) — via `vimcode.completion.complete(
        // request_id, items)`. A `complete()` call for a `request_id` from a
        // since-superseded trigger (the user kept typing) is silently dropped.
        //
        // `filetypes` restricts the source to those buffers (omitted = every
        // filetype). `trigger_chars` lets the source fire on an otherwise-empty
        // prefix (e.g. member access right after `.`), mirroring LSP
        // `triggerCharacters`. `priority` (default `0`) controls merge order:
        // higher sorts earlier in the popup.
        let completion_tbl = lua.create_table()?;
        completion_tbl.set(
            "register",
            lua.create_function(|lua, opts: LuaTable| {
                let filetypes: Option<Vec<String>> =
                    opts.get::<_, LuaTable>("filetypes").ok().map(|t| {
                        t.sequence_values::<String>()
                            .filter_map(|v| v.ok())
                            .collect()
                    });
                let trigger_chars: Vec<char> = opts
                    .get::<_, LuaTable>("trigger_chars")
                    .ok()
                    .map(|t| {
                        t.sequence_values::<String>()
                            .filter_map(|v| v.ok())
                            .filter_map(|s| s.chars().next())
                            .collect()
                    })
                    .unwrap_or_default();
                let priority: i32 = opts.get("priority").unwrap_or(0);
                let source: LuaFunction = opts.get("source").map_err(|_| {
                    LuaError::RuntimeError(
                        "vimcode.completion.register: \"source\" (a function) is required"
                            .to_string(),
                    )
                })?;
                let callback = lua.create_registry_value(source)?;
                let id = next_completion_source_id();
                // Load time: accumulate for harvest, like every other
                // `vimcode.*` registration call (`vimcode.keymap.set`'s
                // `PendingLuaKeymap` is the model this mirrors) — there is
                // no live engine yet to reach `PluginManager` through.
                if let Some(mut reg) = lua.app_data_mut::<PluginRegistrations>() {
                    reg.completion_sources.push(PendingCompletionSource {
                        id,
                        filetypes,
                        trigger_chars,
                        priority,
                        callback,
                    });
                    return Ok(id);
                }
                // Runtime: register directly against the live engine's
                // plugin manager.
                let ok = live_engine("vimcode.completion.register", move |e| {
                    e.plugin_api_completion_register(
                        id,
                        filetypes,
                        trigger_chars,
                        priority,
                        callback,
                    )
                })?;
                if !ok {
                    return Err(LuaError::RuntimeError(
                        "vimcode.completion.register: no live plugin manager".to_string(),
                    ));
                }
                Ok(id)
            })?,
        )?;
        completion_tbl.set(
            "unregister",
            lua.create_function(|_, id: u64| {
                live_engine("vimcode.completion.unregister", move |e| {
                    e.plugin_api_completion_unregister(id);
                })
            })?,
        )?;
        completion_tbl.set(
            "complete",
            lua.create_function(|_, (request_id, items): (u64, LuaTable)| {
                let specs = lua_table_to_completion_items(&items)?;
                live_engine("vimcode.completion.complete", move |e| {
                    e.plugin_api_completion_complete(request_id, specs);
                })
            })?,
        )?;
        vimcode.set("completion", completion_tbl)?;

        // ── vimcode.picker ──────────────────────────────────────────────────
        //
        // `vimcode.picker.open({title, items, on_select, on_cancel,
        // on_query})` opens the built-in fuzzy picker (`src/core/engine/
        // picker.rs`) fed by plugin data instead of a built-in `PickerSource`.
        // Items are `{display, filter_text?, detail?, icon?, data?, preview?}`;
        // `data` is an opaque value handed back to `on_select` verbatim (any
        // Lua value, including `nil`). `preview` is `{file=path, line=n}` or
        // `{buffer=handle, line=n}` (`line` optional and 1-indexed either way).
        //
        // The returned handle supports live updates, for an async source fed by
        // e.g. `vimcode.loop.spawn`'s streamed stdout: `:set_items(items)`
        // replaces the whole list, `:append(items)` adds to it (re-filtering
        // against the current query without resetting the selection),
        // `:set_loading(bool)` marks it still-fetching, `:close()` closes it
        // early. All four are immediate-API calls, like `vimcode.loop.spawn`'s
        // handle methods — and, like those, callable with `.` or `:` (the first
        // parameter is an ignored `self`).
        let picker_tbl = lua.create_table()?;
        picker_tbl.set(
            "open",
            lua.create_function(|lua, opts: LuaTable| {
                let title: String = opts.get("title").unwrap_or_default();
                let on_select = match opts.get::<_, LuaFunction>("on_select") {
                    Ok(f) => Some(lua.create_registry_value(f)?),
                    Err(_) => None,
                };
                let on_cancel = match opts.get::<_, LuaFunction>("on_cancel") {
                    Ok(f) => Some(lua.create_registry_value(f)?),
                    Err(_) => None,
                };
                let on_query = match opts.get::<_, LuaFunction>("on_query") {
                    Ok(f) => Some(lua.create_registry_value(f)?),
                    Err(_) => None,
                };
                let id = live_engine("vimcode.picker.open", move |e| {
                    e.plugin_api_picker_open(title, on_select, on_cancel, on_query)
                })?;
                let Some(id) = id else {
                    return Err(LuaError::RuntimeError(
                        "vimcode.picker.open: no live plugin manager".to_string(),
                    ));
                };
                if let Ok(items) = opts.get::<_, LuaTable>("items") {
                    let specs = lua_table_to_picker_items(lua, &items)?;
                    live_engine("vimcode.picker.open", move |e| {
                        e.plugin_api_picker_set_items(id, specs, true)
                    })?;
                }
                make_picker_handle(lua, id)
            })?,
        )?;
        vimcode.set("picker", picker_tbl)?;

        // ── vimcode.fs ──────────────────────────────────────────────────────
        //
        // `vimcode.fs.walk(root, opts, on_batch, on_done)` /
        // `vimcode.fs.grep(root, pattern, opts, on_batch, on_done)`: the same
        // in-process, gitignore-aware `ignore`-crate walker the native Files/
        // Grep pickers use, exposed to Lua so a finder extension never depends
        // on `rg`/`fd` being installed. Work runs on a background thread;
        // `on_batch` is called zero or more times with up to ~100-200 results
        // each, then `on_done` fires once (never, if the handle is cancelled
        // first). `root` empty/omitted means the workspace root (`Engine::cwd`);
        // relative otherwise resolved against it.
        //
        // `opts` (either call): `include`/`exclude` are gitignore-glob-syntax
        // string arrays (matched relative to `root`); `vimcode.fs.walk`
        // additionally takes `hidden` (bool) and `max_depth` (int); `vimcode.fs.
        // grep` additionally takes `case_sensitive` (bool), `use_regex` (bool,
        // default false = literal match), and `max_results` (int).
        //
        // The returned handle's `:cancel()` stops the walk promptly (checked
        // between every entry/batch).
        let fs_tbl = lua.create_table()?;

        fn lua_table_to_fs_walk_options(
            opts: &Option<LuaTable>,
        ) -> LuaResult<crate::core::project_search::FsWalkOptions> {
            let mut out = crate::core::project_search::FsWalkOptions::default();
            let Some(opts) = opts else { return Ok(out) };
            if let Ok(hidden) = opts.get::<_, bool>("hidden") {
                out.hidden = hidden;
            }
            if let Ok(depth) = opts.get::<_, i64>("max_depth") {
                if depth >= 0 {
                    out.max_depth = Some(depth as usize);
                }
            }
            if let Ok(include) = opts.get::<_, LuaTable>("include") {
                out.include = include.sequence_values::<String>().flatten().collect();
            }
            if let Ok(exclude) = opts.get::<_, LuaTable>("exclude") {
                out.exclude = exclude.sequence_values::<String>().flatten().collect();
            }
            Ok(out)
        }

        fn lua_table_to_fs_grep_options(
            opts: &Option<LuaTable>,
        ) -> LuaResult<crate::core::project_search::FsGrepOptions> {
            let mut out = crate::core::project_search::FsGrepOptions::default();
            let Some(opts) = opts else { return Ok(out) };
            if let Ok(v) = opts.get::<_, bool>("case_sensitive") {
                out.case_sensitive = v;
            }
            if let Ok(v) = opts.get::<_, bool>("use_regex") {
                out.use_regex = v;
            }
            if let Ok(include) = opts.get::<_, LuaTable>("include") {
                out.include = include.sequence_values::<String>().flatten().collect();
            }
            if let Ok(exclude) = opts.get::<_, LuaTable>("exclude") {
                out.exclude = exclude.sequence_values::<String>().flatten().collect();
            }
            if let Ok(max_results) = opts.get::<_, i64>("max_results") {
                if max_results > 0 {
                    out.max_results = (max_results as usize).min(out.max_results);
                }
            }
            Ok(out)
        }

        fn make_fs_handle(lua: &Lua, id: i64) -> LuaResult<LuaTable<'_>> {
            let handle = lua.create_table()?;
            handle.set("id", id)?;
            handle.set(
                "cancel",
                lua.create_function(move |_, _self: LuaValue| {
                    live_engine("vimcode.fs:cancel", move |e| e.plugin_api_fs_cancel(id))
                })?,
            )?;
            Ok(handle)
        }

        fs_tbl.set(
            "walk",
            lua.create_function(
                |lua,
                 (root, opts, on_batch, on_done): (
                    Option<String>,
                    Option<LuaTable>,
                    LuaFunction,
                    LuaFunction,
                )| {
                    let walk_opts = lua_table_to_fs_walk_options(&opts)?;
                    let on_batch = lua.create_registry_value(on_batch)?;
                    let on_done = lua.create_registry_value(on_done)?;
                    let root = root.unwrap_or_default();
                    let result = live_engine("vimcode.fs.walk", move |e| {
                        e.plugin_api_fs_walk(root, walk_opts, on_batch, on_done)
                    })?;
                    let id = result.map_err(|msg| {
                        LuaError::RuntimeError(format!("vimcode.fs.walk: failed to start: {msg}"))
                    })?;
                    make_fs_handle(lua, id)
                },
            )?,
        )?;

        fs_tbl.set(
            "grep",
            lua.create_function(
                |lua,
                 (root, pattern, opts, on_batch, on_done): (
                    Option<String>,
                    String,
                    Option<LuaTable>,
                    LuaFunction,
                    LuaFunction,
                )| {
                    let grep_opts = lua_table_to_fs_grep_options(&opts)?;
                    let on_batch = lua.create_registry_value(on_batch)?;
                    let on_done = lua.create_registry_value(on_done)?;
                    let root = root.unwrap_or_default();
                    let result = live_engine("vimcode.fs.grep", move |e| {
                        e.plugin_api_fs_grep(root, pattern, grep_opts, on_batch, on_done)
                    })?;
                    let id = result.map_err(|msg| {
                        LuaError::RuntimeError(format!("vimcode.fs.grep: failed to start: {msg}"))
                    })?;
                    make_fs_handle(lua, id)
                },
            )?,
        )?;

        // `vimcode.fs.write(path, content, opts)` / `vimcode.fs.read(path)`:
        // synchronous whole-file write/read, the only way a sandboxed
        // extension (no `io`/`os` in the mlua sandbox) can produce or
        // consume a file on disk. Unlike `walk`/`grep` these return directly
        // rather than taking callbacks — a single read/write is cheap enough
        // not to need a background thread. Error-return style, not
        // exceptions: `(true)` on success or `(nil, err_string)` on
        // failure, mirroring how `vimcode.loop.spawn`'s exit is reported
        // rather than raising an uncatchable Lua error. `path` expands a
        // leading `~` and resolves anything still relative against the
        // workspace root, exactly like `:w`/`:e` (see
        // `Engine::resolve_path_arg`); missing parent directories are not
        // created. `opts.append` (default false) appends instead of
        // truncating. `content` is taken as a `LuaString` rather than a
        // Rust `String` — a Lua string is a byte string, so a `String`
        // parameter (which requires valid UTF-8) would make writing
        // arbitrary binary/latin-1 content throw an mlua conversion error,
        // contradicting the "never throws" contract above.
        fs_tbl.set(
            "write",
            lua.create_function(
                |_, (path, content, opts): (String, LuaString, Option<LuaTable>)| {
                    let append = opts
                        .and_then(|o| o.get::<_, bool>("append").ok())
                        .unwrap_or(false);
                    let content = content.as_bytes().to_vec();
                    let result = live_engine("vimcode.fs.write", move |e| {
                        e.plugin_api_fs_write(&path, &content, append)
                    })?;
                    Ok::<(Option<bool>, Option<String>), LuaError>(match result {
                        Ok(()) => (Some(true), None),
                        Err(e) => (None, Some(e)),
                    })
                },
            )?,
        )?;

        fs_tbl.set(
            "read",
            lua.create_function(|_, path: String| {
                let result = live_engine("vimcode.fs.read", move |e| e.plugin_api_fs_read(&path))?;
                Ok::<(Option<String>, Option<String>), LuaError>(match result {
                    Ok(text) => (Some(text), None),
                    Err(e) => (None, Some(e)),
                })
            })?,
        )?;

        vimcode.set("fs", fs_tbl)?;

        // ── vimcode.editor subtable ────────────────────────────────────────
        let editor_tbl = lua.create_table()?;

        // vimcode.editor.set_hover(line, markdown) — set hover content for a buffer line
        editor_tbl.set(
            "set_hover",
            lua.create_function(|lua, (line_1indexed, markdown): (usize, String)| {
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    if line_1indexed > 0 {
                        ctx.editor_hover_entries.push((line_1indexed - 1, markdown));
                    }
                }
                Ok(())
            })?,
        )?;

        vimcode.set("editor", editor_tbl)?;

        // ── vimcode.set_comment_style(lang_id, opts) ────────────────────────
        vimcode.set(
            "set_comment_style",
            lua.create_function(|lua, (lang_id, opts): (String, LuaTable)| {
                let line: String = opts.get("line").unwrap_or_default();
                let block_open: String = opts.get("block_open").unwrap_or_default();
                let block_close: String = opts.get("block_close").unwrap_or_default();
                if let Some(mut ctx) = lua.app_data_mut::<PluginCallContext>() {
                    ctx.comment_style_overrides
                        .push((lang_id, line, block_open, block_close));
                }
                Ok(())
            })?,
        )?;

        // ── vimcode.buffer / vimcode.window: the immediate API ──────────────
        Self::setup_live_api(lua, &vimcode)?;

        lua.globals().set("vimcode", vimcode)?;
        Ok(())
    }

    /// Install `vimcode.buffer.*` and `vimcode.window.*` — the immediate,
    /// handle-based API that reads and writes through a live `&mut Engine`
    /// instead of the [`PluginCallContext`] snapshot/queue.
    ///
    /// See this module's doc comment for the handle, line-index and cursor
    /// conventions, and [`EngineLoan`] for the borrow discipline these
    /// closures depend on.
    fn setup_live_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        // ── vimcode.buffer ─────────────────────────────────────────────────
        let buffer = lua.create_table()?;

        // vimcode.buffer.current() → handle of the active buffer
        buffer.set(
            "current",
            lua.create_function(|_, ()| {
                live_engine("vimcode.buffer.current", |e| e.active_buffer_id().0 as i64)
            })?,
        )?;

        // vimcode.buffer.is_valid(buf) → bool
        buffer.set(
            "is_valid",
            lua.create_function(|_, handle: Option<i64>| {
                let handle = handle.unwrap_or(0);
                live_engine("vimcode.buffer.is_valid", move |e| {
                    e.plugin_api_resolve_buf(handle).is_some()
                })
            })?,
        )?;

        // vimcode.buffer.line_count(buf) → logical line count (0 if invalid)
        buffer.set(
            "line_count",
            lua.create_function(|_, handle: Option<i64>| {
                let handle = handle.unwrap_or(0);
                live_engine("vimcode.buffer.line_count", move |e| {
                    e.plugin_api_resolve_buf(handle)
                        .map(|b| e.plugin_api_line_count(b) as i64)
                        .unwrap_or(0)
                })
            })?,
        )?;

        // vimcode.buffer.get_lines(buf, start, end) → table of strings,
        // newline-terminator stripped.
        buffer.set(
            "get_lines",
            lua.create_function(|lua, (handle, start, end): (i64, i64, i64)| {
                let lines = live_engine("vimcode.buffer.get_lines", move |e| {
                    e.plugin_api_resolve_buf(handle)
                        .map(|b| e.plugin_api_get_lines(b, start, end))
                        .unwrap_or_default()
                })?;
                let t = lua.create_table()?;
                for (i, line) in lines.into_iter().enumerate() {
                    t.set(i + 1, line)?;
                }
                Ok(t)
            })?,
        )?;

        // vimcode.buffer.set_lines(buf, start, end, lines) → bool (false when
        // the handle does not name a live buffer). Takes effect immediately.
        buffer.set(
            "set_lines",
            lua.create_function(
                |_, (handle, start, end, lines): (i64, i64, i64, LuaTable)| {
                    let mut new_lines = Vec::new();
                    for i in 1..=lines.len().unwrap_or(0) {
                        if let Ok(line) = lines.get::<_, String>(i) {
                            new_lines.push(line);
                        }
                    }
                    live_engine("vimcode.buffer.set_lines", move |e| {
                        match e.plugin_api_resolve_buf(handle) {
                            Some(b) => {
                                e.plugin_api_set_lines(b, start, end, new_lines);
                                true
                            }
                            None => false,
                        }
                    })
                },
            )?,
        )?;

        // vimcode.buffer.create({scratch=bool, name=string}) → handle.
        buffer.set(
            "create",
            lua.create_function(|_, opts: Option<LuaTable>| {
                let mut scratch = false;
                let mut name = None;
                if let Some(ref t) = opts {
                    if let Ok(v) = t.get::<_, bool>("scratch") {
                        scratch = v;
                    }
                    if let Ok(v) = t.get::<_, String>("name") {
                        if !v.is_empty() {
                            name = Some(v);
                        }
                    }
                }
                live_engine("vimcode.buffer.create", move |e| {
                    e.plugin_api_create_buffer(scratch, name).0 as i64
                })
            })?,
        )?;

        // vimcode.buffer.set_write_handler(buf, fn) — claim `buf`'s writes:
        // `:w`/`save()` on `buf` calls `fn(buf)` instead of writing to disk.
        // `fn` is responsible for whatever persistence makes sense; the buffer
        // is marked clean afterwards. Returns `false` when `buf` doesn't name a
        // live buffer.
        buffer.set(
            "set_write_handler",
            lua.create_function(|lua, (handle, cb): (i64, LuaFunction)| {
                let key = lua.create_registry_value(cb)?;
                live_engine("vimcode.buffer.set_write_handler", move |e| {
                    match (e.plugin_api_resolve_buf(handle), e.plugin_manager.clone()) {
                        (Some(buf), Some(pm)) => {
                            pm.set_write_handler(buf.0 as i64, key);
                            true
                        }
                        _ => false,
                    }
                })
            })?,
        )?;

        vimcode.set("buffer", buffer)?;

        // ── vimcode.window ─────────────────────────────────────────────────
        let window = lua.create_table()?;

        // vimcode.window.current() → handle of the focused window
        window.set(
            "current",
            lua.create_function(|_, ()| {
                live_engine("vimcode.window.current", |e| e.active_window_id().0 as i64)
            })?,
        )?;

        // vimcode.window.is_valid(win) → bool
        window.set(
            "is_valid",
            lua.create_function(|_, handle: Option<i64>| {
                let handle = handle.unwrap_or(0);
                live_engine("vimcode.window.is_valid", move |e| {
                    e.plugin_api_resolve_win(handle).is_some()
                })
            })?,
        )?;

        // vimcode.window.get_buf(win) → buffer handle (0 when invalid)
        window.set(
            "get_buf",
            lua.create_function(|_, handle: Option<i64>| {
                let handle = handle.unwrap_or(0);
                live_engine("vimcode.window.get_buf", move |e| {
                    e.plugin_api_win_get_buf(handle)
                        .map(|b| b.0 as i64)
                        .unwrap_or(0)
                })
            })?,
        )?;

        // vimcode.window.set_buf(win, buf) → bool. Shows `buf` in `win`.
        window.set(
            "set_buf",
            lua.create_function(|_, (win, buf): (i64, i64)| {
                live_engine("vimcode.window.set_buf", move |e| {
                    e.plugin_api_win_set_buf(win, buf)
                })
            })?,
        )?;

        // vimcode.window.get_cursor(win) → {line=, col=, [1]=line, [2]=col}
        // (1-indexed, like vimcode.buf.cursor()).
        window.set(
            "get_cursor",
            lua.create_function(|lua, handle: Option<i64>| {
                let handle = handle.unwrap_or(0);
                let pos = live_engine("vimcode.window.get_cursor", move |e| {
                    e.plugin_api_win_get_cursor(handle)
                })?;
                let t = lua.create_table()?;
                let (line, col) = pos.unwrap_or((1, 1));
                t.set("line", line)?;
                t.set("col", col)?;
                t.set(1, line)?;
                t.set(2, col)?;
                Ok(t)
            })?,
        )?;

        // vimcode.window.set_cursor(win, {line, col}) → bool. Accepts either
        // named (`line`/`col`) or positional (`[1]`/`[2]`) fields.
        window.set(
            "set_cursor",
            lua.create_function(|_, (handle, pos): (i64, LuaTable)| {
                let line = pos
                    .get::<_, usize>("line")
                    .or_else(|_| pos.get::<_, usize>(1))
                    .unwrap_or(1);
                let col = pos
                    .get::<_, usize>("col")
                    .or_else(|_| pos.get::<_, usize>(2))
                    .unwrap_or(1);
                live_engine("vimcode.window.set_cursor", move |e| {
                    e.plugin_api_win_set_cursor(handle, line, col)
                })
            })?,
        )?;

        // vimcode.window.focus(win) → bool. Makes `win` the focused window,
        // switching tabs/editor groups as needed — the cross-group twin of
        // `vimcode.window.current()`.
        window.set(
            "focus",
            lua.create_function(|_, win: i64| {
                live_engine("vimcode.window.focus", move |e| e.plugin_api_win_focus(win))
            })?,
        )?;

        // vimcode.window.split(win, opts) → new window handle (0 if `win`
        // is invalid). opts: { direction = "split"|"vsplit" (default
        // "split"), side = "above"/"below" for "split", "left"/"right" for
        // "vsplit" }, mirroring `vimcode.ui.open_view`'s split vocabulary —
        // "split" is vim's horizontal/top-bottom split, "vsplit" its
        // vertical/left-right one. Omitting `side` falls back to
        // `splitbelow`/`splitright`, like `<C-w>s`/`<C-w>v`. A `side` from
        // the wrong axis is a Lua error rather than a silent no-op.
        window.set(
            "split",
            lua.create_function(|_, (win, opts): (i64, Option<LuaTable>)| {
                let dir_str: String = opts
                    .as_ref()
                    .and_then(|t| t.get::<_, String>("direction").ok())
                    .unwrap_or_else(|| "split".to_string());
                let direction = match dir_str.as_str() {
                    "split" => SplitDirection::Horizontal,
                    "vsplit" => SplitDirection::Vertical,
                    other => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.window.split: unsupported direction {other:?} \
                             (expected \"split\" or \"vsplit\")"
                        )));
                    }
                };
                let side: Option<String> =
                    opts.as_ref().and_then(|t| t.get::<_, String>("side").ok());
                let new_first = match (direction, side.as_deref()) {
                    (_, None) => None,
                    (SplitDirection::Horizontal, Some("above")) => Some(true),
                    (SplitDirection::Horizontal, Some("below")) => Some(false),
                    (SplitDirection::Vertical, Some("left")) => Some(true),
                    (SplitDirection::Vertical, Some("right")) => Some(false),
                    (SplitDirection::Horizontal, Some(other @ ("left" | "right"))) => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.window.split: side {other:?} is for \"vsplit\", not \
                             \"split\" (expected \"above\" or \"below\")"
                        )));
                    }
                    (SplitDirection::Vertical, Some(other @ ("above" | "below"))) => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.window.split: side {other:?} is for \"split\", not \
                             \"vsplit\" (expected \"left\" or \"right\")"
                        )));
                    }
                    (_, Some(other)) => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.window.split: unsupported side {other:?} (expected \
                             \"above\", \"below\", \"left\" or \"right\")"
                        )));
                    }
                };
                live_engine("vimcode.window.split", move |e| {
                    let new_first = new_first.unwrap_or(match direction {
                        SplitDirection::Horizontal => !e.settings.splitbelow,
                        SplitDirection::Vertical => !e.settings.splitright,
                    });
                    e.plugin_api_win_split(win, direction, new_first)
                        .unwrap_or(0)
                })
            })?,
        )?;

        // vimcode.window.close(win) → bool. False if `win` is invalid or is
        // the last window in the editor.
        window.set(
            "close",
            lua.create_function(|_, win: i64| {
                live_engine("vimcode.window.close", move |e| e.plugin_api_win_close(win))
            })?,
        )?;

        // vimcode.window.move_to_group(win, direction) → bool. Moves `win`
        // into a brand-new editor group at `direction`'s edge of the
        // window-group layout — the plugin-facing twin of
        // `<C-w>H`/`<C-w>J`/`<C-w>K`/`<C-w>L`. `direction` is one of
        // "left"/"down"/"up"/"right". False if `win` is invalid, `direction`
        // is unsupported, or `win` was the last window overall.
        window.set(
            "move_to_group",
            lua.create_function(|_, (win, direction): (i64, String)| {
                let (split_dir, forward) = match direction.as_str() {
                    "left" => (SplitDirection::Vertical, false),
                    "right" => (SplitDirection::Vertical, true),
                    "up" => (SplitDirection::Horizontal, false),
                    "down" => (SplitDirection::Horizontal, true),
                    other => {
                        return Err(LuaError::RuntimeError(format!(
                            "vimcode.window.move_to_group: unsupported direction {other:?} \
                             (expected \"left\", \"right\", \"up\" or \"down\")"
                        )));
                    }
                };
                live_engine("vimcode.window.move_to_group", move |e| {
                    e.plugin_api_win_move_to_group(win, split_dir, forward)
                })
            })?,
        )?;

        vimcode.set("window", window)?;

        // ── vimcode.decor (Native API P5) ─────────────────────────────────
        Self::setup_decor_api(lua, vimcode)?;

        // ── vimcode.syntax / vimcode.undo / vimcode.diagnostics (P6) ──
        Self::setup_syntax_api(lua, vimcode)?;
        Self::setup_undo_api(lua, vimcode)?;
        Self::setup_diagnostics_api(lua, vimcode)?;

        // ── vimcode.platform (quadraui PlatformServices exposure) ─────────
        Self::setup_platform_api(lua, vimcode)?;

        // ── vimcode.backend (quadraui BackendCaps exposure) ────────────────
        Self::setup_backend_api(lua, vimcode)?;

        Ok(())
    }

    /// Install `vimcode.decor.*`: namespaces, namespaced extmarks (optionally
    /// ranged), named highlight groups, and the virtual-text/sign options a
    /// mark can carry. See `core::buffer`'s decoration types for the
    /// underlying model and `Engine::plugin_api_decor_*` (in
    /// `engine/plugins.rs`) for the handle-resolution logic these wrappers
    /// stay thin over.
    fn setup_decor_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        let decor = lua.create_table()?;

        // vimcode.decor.namespace(name) → namespace id (idempotent by name).
        decor.set(
            "namespace",
            lua.create_function(|_, name: String| {
                live_engine("vimcode.decor.namespace", move |e| {
                    e.plugin_api_decor_namespace(&name)
                })
            })?,
        )?;

        // vimcode.decor.set_hl(name, {fg=, bg=, bold=, italic=, underline=,
        // link=}) — registers/updates a named highlight group. `fg`/`bg` are
        // `"#rrggbb"`/`"#rrggbbaa"` strings; `link` names another group whose
        // resolved colours are used instead (re-resolved on `ColorScheme`,
        // not frozen at `set_hl` time).
        decor.set(
            "set_hl",
            lua.create_function(|_, (name, opts): (String, LuaTable)| {
                let def = lua_table_to_hl_def(&opts)?;
                live_engine("vimcode.decor.set_hl", move |e| {
                    e.plugin_api_decor_set_hl(&name, def);
                })
            })?,
        )?;

        // vimcode.decor.set_mark(buf, ns, {row, col, end_row?, end_col?,
        // hl_group?, virt_text?, virt_text_pos?, sign_text?, sign_hl?}) →
        // mark id, or `nil` when `buf` isn't a live buffer. `row`/`col` are
        // 0-indexed, matching `vimcode.buffer.get_lines`/`set_lines`.
        decor.set(
            "set_mark",
            lua.create_function(|_, (buf, ns, opts): (i64, i64, LuaTable)| {
                let row: usize = opts.get::<_, Option<usize>>("row")?.unwrap_or(0);
                let col: usize = opts.get::<_, Option<usize>>("col")?.unwrap_or(0);
                let end_row: Option<usize> = opts.get("end_row")?;
                let end_col: Option<usize> = opts.get("end_col")?;
                let decor_opts = lua_table_to_decor_opts(&opts)?;
                let id = live_engine("vimcode.decor.set_mark", move |e| {
                    e.plugin_api_decor_set_mark(buf, ns, row, col, end_row, end_col, decor_opts)
                })?;
                Ok(id)
            })?,
        )?;

        // vimcode.decor.get_mark(buf, ns, id) → table or nil. `nil` both for
        // a stale id and for one belonging to a different namespace (a
        // plugin can only read back its own marks).
        decor.set(
            "get_mark",
            lua.create_function(|lua, (buf, ns, id): (i64, i64, i64)| {
                let mark = live_engine("vimcode.decor.get_mark", move |e| {
                    e.plugin_api_decor_get_mark(buf, ns, id)
                })?;
                match mark {
                    Some(m) => {
                        let t = lua.create_table()?;
                        t.set("row", m.row)?;
                        t.set("col", m.col)?;
                        t.set("end_row", m.end_row)?;
                        t.set("end_col", m.end_col)?;
                        if let Some(hl) = &m.opts.hl_group {
                            t.set("hl_group", hl.clone())?;
                        }
                        if let Some(st) = &m.opts.sign_text {
                            t.set("sign_text", st.clone())?;
                        }
                        if let Some(sh) = &m.opts.sign_hl {
                            t.set("sign_hl", sh.clone())?;
                        }
                        // A mark with virtual text couldn't be
                        // round-tripped back through `get_mark` at all —
                        // only hl_group/sign_text/sign_hl came back. Mirror
                        // `set_mark`'s own `virt_text = {{text, hl_group},
                        // ...}` shape exactly so a caller can feed this
                        // table's `virt_text`/`virt_text_pos` straight back
                        // into another `set_mark` call.
                        if !m.opts.virt_text.is_empty() {
                            let chunks = lua.create_table()?;
                            for (i, c) in m.opts.virt_text.iter().enumerate() {
                                let chunk = lua.create_table()?;
                                chunk.set("text", c.text.clone())?;
                                if let Some(hl) = &c.hl_group {
                                    chunk.set("hl_group", hl.clone())?;
                                }
                                chunks.set(i + 1, chunk)?;
                            }
                            t.set("virt_text", chunks)?;
                        }
                        if let Some(pos) = m.opts.virt_text_pos {
                            t.set(
                                "virt_text_pos",
                                match pos {
                                    crate::core::buffer::VirtTextPos::Eol => "eol",
                                    crate::core::buffer::VirtTextPos::Overlay => "overlay",
                                    crate::core::buffer::VirtTextPos::Inline => "inline",
                                },
                            )?;
                        }
                        Ok(LuaValue::Table(t))
                    }
                    None => Ok(LuaValue::Nil),
                }
            })?,
        )?;

        // vimcode.decor.del_mark(buf, ns, id) → bool.
        decor.set(
            "del_mark",
            lua.create_function(|_, (buf, ns, id): (i64, i64, i64)| {
                live_engine("vimcode.decor.del_mark", move |e| {
                    e.plugin_api_decor_del_mark(buf, ns, id)
                })
            })?,
        )?;

        // vimcode.decor.clear(buf, ns, start?, end?) — removes every mark in
        // `ns` (optionally restricted to the 0-indexed, exclusive-`end` row
        // range `[start, end)`) that `buf` is carrying. A plugin names only
        // its own `ns`, so this can't touch another plugin's marks even
        // though every namespace shares one per-buffer store. `(buf, ns,
        // ...)` matches `set_mark`/`get_mark`/`del_mark`'s argument order.
        decor.set(
            "clear",
            lua.create_function(
                |_, (buf, ns, start, end): (i64, i64, Option<usize>, Option<usize>)| {
                    let range = match (start, end) {
                        (Some(s), Some(e)) => Some((s, e)),
                        _ => None,
                    };
                    live_engine("vimcode.decor.clear", move |e| {
                        e.plugin_api_decor_clear(buf, ns, range)
                    })
                },
            )?,
        )?;

        vimcode.set("decor", decor)?;
        Ok(())
    }

    /// Install `vimcode.syntax.*`: read-only tree-sitter access over whatever
    /// parse the engine already keeps for highlighting (`BufferState::syntax`)
    /// — no Lua-side tree object, every call returns a plain table. See
    /// `Engine::plugin_api_syntax_node_at`/`_query` (`engine/plugins.rs`) and
    /// `core::syntax::Syntax::node_at`/`query_captures` for the underlying logic.
    fn setup_syntax_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        let syntax = lua.create_table()?;

        // vimcode.syntax.node_at(buf, row, col) → {type=, range=, language=,
        // parent=}. `row` is 0-indexed; `col` is a 0-indexed **byte** offset
        // within that row (tree-sitter's native unit — see `SyntaxRangeInfo`'s
        // doc comment in `core/syntax.rs`).
        syntax.set(
            "node_at",
            lua.create_function(|lua, (buf, row, col): (i64, usize, usize)| {
                let node = live_engine("vimcode.syntax.node_at", move |e| {
                    e.plugin_api_syntax_node_at(buf, row, col)
                })?
                .map_err(LuaError::RuntimeError)?;
                syntax_node_info_to_lua_table(lua, &node)
            })?,
        )?;

        // vimcode.syntax.query(buf, query_string, range?) → array of
        // {name=, type=, range=}. `range`, if given, is
        // `{start_row, end_row}` (0-indexed, exclusive `end_row`).
        syntax.set(
            "query",
            lua.create_function(
                |lua, (buf, query_src, range): (i64, String, Option<LuaTable>)| {
                    let row_range = match &range {
                        Some(t) => {
                            let start: usize = t.get(1)?;
                            let end: usize = t.get(2)?;
                            Some((start, end))
                        }
                        None => None,
                    };
                    let (_language, captures) = live_engine("vimcode.syntax.query", move |e| {
                        e.plugin_api_syntax_query(buf, &query_src, row_range)
                    })?
                    .map_err(LuaError::RuntimeError)?;
                    let out = lua.create_table()?;
                    for (i, c) in captures.iter().enumerate() {
                        let row = lua.create_table()?;
                        row.set("name", c.name.clone())?;
                        row.set("type", c.kind.clone())?;
                        row.set("range", syntax_range_to_lua_table(lua, &c.range)?)?;
                        out.set(i + 1, row)?;
                    }
                    Ok(out)
                },
            )?,
        )?;

        vimcode.set("syntax", syntax)?;
        Ok(())
    }

    /// Install `vimcode.undo.*`: read the live undo tree and jump straight to
    /// a recorded state by `seq`. See `Engine::plugin_api_undo_tree`/`_jump`
    /// (`engine/plugins.rs`).
    fn setup_undo_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        let undo = lua.create_table()?;

        // vimcode.undo.tree(buf) → array of {seq=, parent=, time=, current=},
        // oldest first.
        undo.set(
            "tree",
            lua.create_function(|lua, buf: Option<i64>| {
                let buf = buf.unwrap_or(0);
                let nodes = live_engine("vimcode.undo.tree", move |e| e.plugin_api_undo_tree(buf))?;
                let out = lua.create_table()?;
                for (i, n) in nodes.iter().enumerate() {
                    let row = lua.create_table()?;
                    row.set("seq", n.seq)?;
                    row.set("parent", n.parent)?;
                    let millis = n
                        .time
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    row.set("time", millis)?;
                    row.set("current", n.current)?;
                    out.set(i + 1, row)?;
                }
                Ok(out)
            })?,
        )?;

        // vimcode.undo.jump(buf, seq) → bool
        undo.set(
            "jump",
            lua.create_function(|_, (buf, seq): (i64, usize)| {
                live_engine("vimcode.undo.jump", move |e| {
                    e.plugin_api_undo_jump(buf, seq)
                })
            })?,
        )?;

        vimcode.set("undo", undo)?;
        Ok(())
    }

    /// Install `vimcode.diagnostics.get`. The `DiagnosticChanged` event (fired
    /// from `Engine::set_diagnostics_for_path`, `engine/panels.rs`) uses the
    /// existing generic `vimcode.on` registration — no separate wiring needed.
    fn setup_diagnostics_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        let diagnostics = lua.create_table()?;

        // vimcode.diagnostics.get(buf?) → array of {range=, severity=,
        // message=, source=, code=}. `buf` defaults to the active buffer.
        diagnostics.set(
            "get",
            lua.create_function(|lua, buf: Option<i64>| {
                let diags = live_engine("vimcode.diagnostics.get", move |e| {
                    e.plugin_api_diagnostics_get(buf)
                })?;
                let out = lua.create_table()?;
                for (i, d) in diags.iter().enumerate() {
                    let row = lua.create_table()?;
                    let range = lua.create_table()?;
                    range.set("start_row", d.range.start.line)?;
                    range.set("start_col", d.range.start.character)?;
                    range.set("end_row", d.range.end.line)?;
                    range.set("end_col", d.range.end.character)?;
                    row.set("range", range)?;
                    row.set(
                        "severity",
                        match d.severity {
                            crate::core::lsp::DiagnosticSeverity::Error => "error",
                            crate::core::lsp::DiagnosticSeverity::Warning => "warning",
                            crate::core::lsp::DiagnosticSeverity::Information => "information",
                            crate::core::lsp::DiagnosticSeverity::Hint => "hint",
                        },
                    )?;
                    row.set("message", d.message.clone())?;
                    row.set("source", d.source.clone())?;
                    row.set("code", d.code.clone())?;
                    out.set(i + 1, row)?;
                }
                Ok(out)
            })?,
        )?;

        vimcode.set("diagnostics", diagnostics)?;
        Ok(())
    }

    /// Install `vimcode.platform.*`: the quadraui `PlatformServices` surface
    /// (clipboard, file/folder dialogs, URL/path opening, desktop
    /// notifications, and capability queries) exposed to extensions so a
    /// plugin can ask the host to do these things without knowing which
    /// backend is running. Dialogs and notifications are queued as
    /// [`crate::core::engine::PendingPlatformAction`]s and resolved on the
    /// next tick by `run_pending_platform_action` (`render/menu_and_chrome_routing.rs`);
    /// everything else here is immediate.
    fn setup_platform_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        let platform = lua.create_table()?;

        // vimcode.platform.has(capability: string) → bool. `capability` is
        // one of `quadraui::BackendCaps::vocabulary()`'s names (e.g.
        // `"file_dialogs"`, `"notifications"`, `"native_menu"`) plus the
        // vimcode-only `"clipboard"`, which `BackendCaps` doesn't track
        // itself since it's wired per-backend onto `Engine` rather than
        // being a static per-backend fact. `vocabulary()` is every bool
        // *capability* field, not every `BackendCaps` field: `color_depth`/
        // `kitty_keyboard`/`sgr_pixel_mouse` are runtime-detected terminal
        // properties rather than "does this backend implement X" flags, and
        // are deliberately excluded (see quadraui's `BackendCaps::ALL_NAMES`
        // doc comment).
        platform.set(
            "has",
            lua.create_function(|_, capability: String| {
                live_engine("vimcode.platform.has", move |e| {
                    if capability == "clipboard" {
                        e.clipboard_read.is_some() && e.clipboard_write.is_some()
                    } else {
                        e.backend_caps.has(&capability)
                    }
                })
            })?,
        )?;

        // vimcode.platform.clipboard_read() → string or nil. `nil` when no
        // clipboard is wired (headless backend) or the read failed.
        platform.set(
            "clipboard_read",
            lua.create_function(|_, ()| {
                live_engine("vimcode.platform.clipboard_read", |e| {
                    e.clipboard_read.as_ref().and_then(|cb| cb().ok())
                })
            })?,
        )?;

        // vimcode.platform.clipboard_write(text) → true/false. `false` when
        // no clipboard is wired or the write failed.
        platform.set(
            "clipboard_write",
            lua.create_function(|_, text: String| {
                live_engine("vimcode.platform.clipboard_write", move |e| {
                    e.clipboard_write
                        .as_ref()
                        .map(|cb| cb(&text).is_ok())
                        .unwrap_or(false)
                })
            })?,
        )?;

        // vimcode.platform.reveal_in_file_manager(path) — opens the host
        // file manager with `path` selected. A no-op on backends without
        // `native_dialogs`/a desktop shell (queued regardless; the runner
        // drops it silently rather than erroring plugin code for an absent
        // capability).
        platform.set(
            "reveal_in_file_manager",
            lua.create_function(|_, path: String| {
                live_engine("vimcode.platform.reveal_in_file_manager", move |e| {
                    e.reveal_in_file_manager(&PathBuf::from(path));
                })
            })?,
        )?;

        // vimcode.platform.open_path(path) — opens `path` with the host's
        // default application for its type.
        platform.set(
            "open_path",
            lua.create_function(|_, path: String| {
                live_engine("vimcode.platform.open_path", move |e| {
                    e.open_path(&PathBuf::from(path));
                })
            })?,
        )?;

        // vimcode.platform.open_url(url) — opens `url` in the host's default
        // browser. Silently dropped for a scheme `is_safe_url` rejects
        // (anything but `http://`, `https://`, or `command:`).
        platform.set(
            "open_url",
            lua.create_function(|_, url: String| {
                live_engine("vimcode.platform.open_url", move |e| {
                    e.open_url(&url);
                })
            })?,
        )?;

        // vimcode.platform.send_notification(title, body, urgent?) — posts a
        // desktop notification via `Engine::send_notification`, which queues
        // a `PendingPlatformAction::Notify` drained unconditionally by
        // `run_pending_platform_action` — no capability gate here; a backend
        // with no real notification surface just has nowhere for the OS
        // layer to show it.
        platform.set(
            "send_notification",
            lua.create_function(|_, (title, body, urgent): (String, String, Option<bool>)| {
                live_engine("vimcode.platform.send_notification", move |e| {
                    e.send_notification(title, body, urgent.unwrap_or(false));
                })
            })?,
        )?;

        // vimcode.platform.show_open_dialog/show_save_dialog/show_folder_dialog(
        //   opts, callback)
        // `opts` is `{title=, initial_dir=, initial_filename=,
        // filters={ {name=, patterns={"txt","md"}}, ... } }`, all optional.
        // `callback(path)` fires once the dialog resolves, with `path` as a
        // string or `nil` if the user cancelled. `show_open_dialog`/
        // `show_save_dialog` always call the backend's real dialog (on TUI,
        // the in-canvas `FilePickerController`); `show_folder_dialog` falls
        // back to `nil` on a backend without `folder_dialogs` — see
        // `run_pending_plugin_dialog`'s doc comment.
        for (name, kind) in [
            ("show_open_dialog", PluginDialogKind::Open),
            ("show_save_dialog", PluginDialogKind::Save),
            ("show_folder_dialog", PluginDialogKind::Folder),
        ] {
            platform.set(
                name,
                lua.create_function(move |lua, (opts, cb): (Option<LuaTable>, LuaFunction)| {
                    let mut title = None;
                    let mut initial_dir = None;
                    let mut initial_filename = None;
                    let mut filters: Vec<(String, Vec<String>)> = Vec::new();
                    if let Some(ref o) = opts {
                        if let Ok(t) = o.get::<_, String>("title") {
                            if !t.is_empty() {
                                title = Some(t);
                            }
                        }
                        if let Ok(d) = o.get::<_, String>("initial_dir") {
                            if !d.is_empty() {
                                initial_dir = Some(PathBuf::from(d));
                            }
                        }
                        if let Ok(f) = o.get::<_, String>("initial_filename") {
                            if !f.is_empty() {
                                initial_filename = Some(f);
                            }
                        }
                        if let Ok(list) = o.get::<_, LuaTable>("filters") {
                            for row in list.sequence_values::<LuaTable>().flatten() {
                                let fname: String = row.get("name").unwrap_or_default();
                                let patterns: Vec<String> = row.get("patterns").unwrap_or_default();
                                filters.push((fname, patterns));
                            }
                        }
                    }
                    let key = lua.create_registry_value(cb)?;
                    live_engine("vimcode.platform.show_dialog", move |e| {
                        e.plugin_api_show_dialog(
                            kind,
                            title,
                            initial_dir,
                            initial_filename,
                            filters,
                            key,
                        )
                    })
                })?,
            )?;
        }

        vimcode.set("platform", platform)?;
        Ok(())
    }

    /// Install `vimcode.backend.caps()`: the live `quadraui::BackendCaps`
    /// table as a whole, one entry per `BackendCaps::vocabulary()` name
    /// (`"mouse"`, `"native_menu"`, `"file_dialogs"`, `"folder_dialogs"`,
    /// `"notifications"`, `"window_chrome"`, `"drag"`, `"text_selection"`,
    /// ...) mapped to its bool. An extension that needs to degrade several
    /// features at once (e.g. hide a drag-to-reorder affordance *and* a
    /// context-menu hint) reads the whole table in one call instead of one
    /// `vimcode.platform.has(name)` round trip per flag; both read the same
    /// `Engine::backend_caps` cached at startup (`app/shell.rs`), so they
    /// can never disagree. Excludes `color_depth`/`kitty_keyboard`/
    /// `sgr_pixel_mouse` — runtime-detected terminal properties, not "does
    /// this backend implement surface X" facts — the same exclusion
    /// `vimcode.platform.has` makes.
    fn setup_backend_api(lua: &Lua, vimcode: &LuaTable) -> LuaResult<()> {
        let backend = lua.create_table()?;

        backend.set(
            "caps",
            lua.create_function(|lua, ()| {
                let flags = live_engine("vimcode.backend.caps", |e| {
                    quadraui::BackendCaps::vocabulary()
                        .into_iter()
                        .map(|name| (name, e.backend_caps.has(name)))
                        .collect::<Vec<_>>()
                })?;
                let out = lua.create_table()?;
                for (name, has) in flags {
                    out.set(name, has)?;
                }
                Ok(out)
            })?,
        )?;

        vimcode.set("backend", backend)?;
        Ok(())
    }
}

/// Convert a [`crate::core::syntax::SyntaxRangeInfo`] into the
/// `{start_row=, start_col=, end_row=, end_col=}` table shape shared by
/// `vimcode.syntax.node_at`/`query`.
fn syntax_range_to_lua_table<'lua>(
    lua: &'lua Lua,
    range: &crate::core::syntax::SyntaxRangeInfo,
) -> LuaResult<LuaTable<'lua>> {
    let t = lua.create_table()?;
    t.set("start_row", range.start_row)?;
    t.set("start_col", range.start_col)?;
    t.set("end_row", range.end_row)?;
    t.set("end_col", range.end_col)?;
    Ok(t)
}

/// Convert a [`crate::core::syntax::SyntaxNodeInfo`] into the table
/// `vimcode.syntax.node_at` returns.
fn syntax_node_info_to_lua_table<'lua>(
    lua: &'lua Lua,
    node: &crate::core::syntax::SyntaxNodeInfo,
) -> LuaResult<LuaTable<'lua>> {
    let t = lua.create_table()?;
    t.set("type", node.kind.clone())?;
    t.set("range", syntax_range_to_lua_table(lua, &node.range)?)?;
    t.set("language", node.language.clone())?;
    if let Some(parent) = &node.parent {
        let p = lua.create_table()?;
        p.set("type", parent.kind.clone())?;
        p.set("range", syntax_range_to_lua_table(lua, &parent.range)?)?;
        t.set("parent", p)?;
    }
    Ok(t)
}

/// Parse a `vimcode.decor.set_hl` options table into an [`HlGroupDef`].
fn lua_table_to_hl_def(t: &LuaTable) -> LuaResult<HlGroupDef> {
    Ok(HlGroupDef {
        fg: t.get("fg")?,
        bg: t.get("bg")?,
        bold: t.get::<_, Option<bool>>("bold")?.unwrap_or(false),
        italic: t.get::<_, Option<bool>>("italic")?.unwrap_or(false),
        underline: t.get::<_, Option<bool>>("underline")?.unwrap_or(false),
        link: t.get("link")?,
    })
}

/// Parses a `virt_text_pos` string from Lua into its typed form. Returns
/// `None` for anything unrecognised. An absent `virt_text_pos` field also
/// parses to `None`, so both cases are indistinguishable to the render path:
/// an unrecognised value silently paints at end-of-line.
fn lua_parse_virt_text_pos(s: &str) -> Option<VirtTextPos> {
    match s {
        "eol" => Some(VirtTextPos::Eol),
        "overlay" => Some(VirtTextPos::Overlay),
        "inline" => Some(VirtTextPos::Inline),
        _ => None,
    }
}

/// Parse the subset of a `vimcode.decor.set_mark` options table that becomes
/// a [`DecorOpts`] (the `row`/`col`/`end_row`/`end_col` anchor fields are
/// read separately by the caller).
fn lua_table_to_decor_opts(t: &LuaTable) -> LuaResult<DecorOpts> {
    let hl_group: Option<String> = t.get("hl_group")?;
    let sign_text: Option<String> = t.get("sign_text")?;
    let sign_hl: Option<String> = t.get("sign_hl")?;
    let mut virt_text = Vec::new();
    if let Some(vt) = t.get::<_, Option<LuaTable>>("virt_text")? {
        for i in 1..=vt.raw_len() {
            if let Ok(chunk) = vt.get::<_, LuaTable>(i) {
                let text: String = chunk
                    .get::<_, Option<String>>(1)?
                    .or(chunk.get::<_, Option<String>>("text")?)
                    .unwrap_or_default();
                let hl: Option<String> = chunk
                    .get::<_, Option<String>>(2)?
                    .or(chunk.get::<_, Option<String>>("hl_group")?);
                virt_text.push(VirtTextChunk { text, hl_group: hl });
            }
        }
    }
    let virt_text_pos = t
        .get::<_, Option<String>>("virt_text_pos")?
        .and_then(|s| lua_parse_virt_text_pos(&s));
    Ok(DecorOpts {
        hl_group,
        virt_text,
        virt_text_pos,
        sign_text,
        sign_hl,
    })
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn write_temp_plugin(dir: &std::path::Path, name: &str, code: &str) -> PathBuf {
        let path = dir.join(format!("{name}.lua"));
        std::fs::write(&path, code).unwrap();
        path
    }

    #[test]
    fn test_plugin_command_registered_and_callable() {
        let dir = std::env::temp_dir().join("vc_plugin_test_cmd");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "test",
            r#"
            vimcode.command("Hello", function(args)
                vimcode.message("Hello: " .. args)
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins[0].error.is_none());

        let ctx = PluginCallContext::default();
        let (found, ctx) = pm.call_command("Hello", "world", ctx);
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("Hello: world"));
    }

    /// `ui.widget` and `ui.tree` build a descriptor through `quadraui_lua`
    /// (installed onto the same VM `vimcode.*` runs in — see
    /// [`PluginManager::new`]), and the widget-shaped one is retained
    /// (`PluginManager::ui_widget`) across the call that built it, by id.
    #[test]
    fn test_ui_widget_and_tree_build_and_retain_a_descriptor() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_widget");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uiwidget",
            r#"
            ui.widget("switch", { id = "sw:1", value = false })
            ui.tree({ id = "sw:tree", switch = { id = "sw:tree", value = false } })
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins[0].error.is_none(), "{:?}", pm.plugins[0].error);

        let (kind, value) = pm
            .ui_widget("sw:1")
            .expect("ui.widget's descriptor should be retained by id");
        assert_eq!(kind, "switch");
        assert_eq!(value["value"], serde_json::json!(false));
    }

    /// Builds a manifest declaring `[ui] kinds = [...]` / `services =
    /// [...]`, for the sandbox tests below.
    fn manifest_with_ui(name: &str, kinds: &[&str], services: &[&str]) -> ExtensionManifest {
        ExtensionManifest {
            name: name.to_string(),
            ui: crate::core::extensions::UiConfig {
                kinds: kinds.iter().map(|s| s.to_string()).collect(),
                services: services.iter().map(|s| s.to_string()).collect(),
            },
            ..Default::default()
        }
    }

    /// An extension loaded through [`PluginManager::load_extension_dir`]
    /// whose manifest declares no `[ui]` kinds gets a Lua error naming the
    /// kind the moment its script calls `ui.widget` with it — the sandbox
    /// check runs before `quadraui_lua`'s own schema validation, so the
    /// error names the kind rather than some unrelated validation failure.
    #[test]
    fn test_ui_widget_undeclared_kind_is_denied_with_clear_error() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_kind_denied");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uiwidget",
            r#"ui.widget("switch", { id = "sw:1", value = false })"#,
        );

        let manifest = manifest_with_ui("no-kinds", &[], &[]);
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        let error = pm.plugins[0]
            .error
            .as_deref()
            .expect("undeclared kind must raise a Lua error, not load cleanly");
        assert!(
            error.contains("switch"),
            "error must name the undeclared kind, got: {error}"
        );
        assert!(
            error.contains("[ui]"),
            "error must point at the manifest section that would declare it, got: {error}"
        );
    }

    /// The same extension, with `"switch"` declared in `[ui] kinds`, loads
    /// cleanly and its `ui.widget` call takes effect exactly as the
    /// unsandboxed [`test_ui_widget_and_tree_build_and_retain_a_descriptor`]
    /// above does.
    #[test]
    fn test_ui_widget_declared_kind_works() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_kind_allowed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uiwidget",
            r#"ui.widget("switch", { id = "sw:1", value = false })"#,
        );

        let manifest = manifest_with_ui("has-switch", &["switch"], &[]);
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins[0].error.is_none(), "{:?}", pm.plugins[0].error);
        let (kind, _) = pm
            .ui_widget("sw:1")
            .expect("declared kind's ui.widget call should build and retain a descriptor");
        assert_eq!(kind, "switch");
    }

    /// `ui.tree` is gated by the same sandbox `ui.widget` is, under the
    /// literal `"tree"` kind name — the convention [`UiConfig`]'s own doc
    /// example (`kinds = ["switch", "tree"]`) already uses, even though
    /// `ui.tree` is a separate `quadraui_lua` global, not a kind passed to
    /// `ui.widget`.
    #[test]
    fn test_ui_tree_undeclared_is_denied_with_clear_error() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_tree_denied");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uitree",
            r#"ui.tree({ id = "sw:tree", switch = { id = "sw:tree", value = false } })"#,
        );

        let manifest = manifest_with_ui("no-kinds", &[], &[]);
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        let error = pm.plugins[0]
            .error
            .as_deref()
            .expect("undeclared tree kind must raise a Lua error, not load cleanly");
        assert!(
            error.contains("tree"),
            "error must name the undeclared kind, got: {error}"
        );
        assert!(
            error.contains("[ui]"),
            "error must point at the manifest section that would declare it, got: {error}"
        );
    }

    /// The same `ui.tree` call, with `"tree"` declared in `[ui] kinds`,
    /// clears the sandbox check and reaches `quadraui_lua`'s own
    /// `LayoutNode` validation.
    #[test]
    fn test_ui_tree_declared_works() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_tree_allowed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uitree",
            r#"ui.tree({ id = "sw:tree", switch = { id = "sw:tree", value = false } })"#,
        );

        let manifest = manifest_with_ui("has-tree", &["tree"], &[]);
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins[0].error.is_none(), "{:?}", pm.plugins[0].error);
    }

    /// A host-service call (`vimcode.loop.spawn`, the `"process"` service)
    /// outside an *explicitly* declared `[ui] services` list raises a Lua
    /// error naming the service — the same sandbox denial `ui.widget`
    /// gets, just for `services` instead of `kinds`. The manifest declares
    /// `services = ["http"]` (not empty/omitted) so this exercises the
    /// opt-out from [`UiSandbox::from_manifest`]'s "every known service
    /// allowed" default — see
    /// [`test_host_service_default_without_ui_section_is_allowed`] for the
    /// default itself.
    #[test]
    fn test_host_service_undeclared_is_denied_with_clear_error() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_service_denied");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(&dir, "spawner", r#"vimcode.loop.spawn("sleep")"#);

        let manifest = manifest_with_ui("no-services", &[], &["http"]);
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        let error = pm.plugins[0]
            .error
            .as_deref()
            .expect("undeclared service must raise a Lua error, not reach the live engine");
        assert!(
            error.contains("process"),
            "error must name the undeclared service, got: {error}"
        );
        assert!(
            error.contains("[ui]"),
            "error must point at the manifest section that would declare it, got: {error}"
        );
    }

    /// The same call, with `"process"` declared in `[ui] services`, clears
    /// the sandbox check and reaches the real `vimcode.loop.spawn`
    /// implementation — which, with no live engine loaned (no test here
    /// installs one), fails with the *different*, pre-existing "no live
    /// editor" error instead. That different failure mode is exactly what
    /// proves the sandbox check itself passed.
    #[test]
    fn test_host_service_declared_passes_sandbox_and_reaches_real_api() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_service_allowed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(&dir, "spawner", r#"vimcode.loop.spawn("sleep")"#);

        let manifest = manifest_with_ui("has-process", &[], &["process"]);
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        let error = pm.plugins[0]
            .error
            .as_deref()
            .expect("no live engine is loaned in this test, so the call must still fail");
        assert!(
            !error.contains("[ui]"),
            "a declared service must not be denied by the sandbox, got: {error}"
        );
        assert!(
            error.contains("no live editor"),
            "must reach the real vimcode.loop.spawn implementation, got: {error}"
        );
    }

    /// A host-service call in an extension whose manifest has **no `[ui]`
    /// section at all** clears the sandbox check and reaches the real
    /// `vimcode.loop.spawn` implementation, exactly like
    /// [`test_host_service_declared_passes_sandbox_and_reaches_real_api`]'s
    /// explicit `services = ["process"]` does — proving
    /// [`UiSandbox::from_manifest`]'s default (every known service
    /// allowed when `services` is empty/omitted) keeps extensions that
    /// predate this sandbox, and never declare `[ui]` at all, working
    /// with no manifest change.
    #[test]
    fn test_host_service_default_without_ui_section_is_allowed() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_service_default_allowed");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(&dir, "spawner", r#"vimcode.loop.spawn("sleep")"#);

        let manifest = ExtensionManifest {
            name: "no-ui-section-at-all".to_string(),
            ..Default::default()
        };
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        let error = pm.plugins[0]
            .error
            .as_deref()
            .expect("no live engine is loaned in this test, so the call must still fail");
        assert!(
            !error.contains("[ui]"),
            "a host service must not be denied by the sandbox when [ui] is absent, got: {error}"
        );
        assert!(
            error.contains("no live editor"),
            "must reach the real vimcode.loop.spawn implementation, got: {error}"
        );
    }

    /// An extension manifest with no `[ui]` section at all — the common
    /// case for every extension that doesn't touch v3 UI/host services —
    /// still loads cleanly through `load_extension_dir`: the conservative
    /// default only gates calls the script actually makes, and this one
    /// makes none.
    #[test]
    fn test_extension_without_ui_section_keeps_working_under_default() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_sandbox_no_section");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "plain",
            r#"
            vimcode.command("Hello", function(args)
                vimcode.message("Hello: " .. args)
            end)
            "#,
        );

        // No `[ui]` section declared at all — `ExtensionManifest::default()`
        // resolves `ui` to `UiConfig::default()` (empty allow-lists).
        let manifest = ExtensionManifest {
            name: "plain-extension".to_string(),
            ..Default::default()
        };
        let mut pm = PluginManager::new().unwrap();
        pm.load_extension_dir(&dir, &[], &manifest);

        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins[0].error.is_none(), "{:?}", pm.plugins[0].error);

        let ctx = PluginCallContext::default();
        let (found, ctx) = pm.call_command("Hello", "world", ctx);
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("Hello: world"));
    }

    /// A `quadraui::UiEvent` dispatched through `PluginManager::
    /// dispatch_ui_event` reaches the `handle:on` Lua callback registered
    /// for it, and that callback can call a `vimcode.*` immediate API
    /// (`vimcode.message`) — the context it writes into comes back out
    /// through the returned, updated `PluginCallContext`, exactly like a
    /// `vimcode.command`/`vimcode.on` callback's would.
    #[test]
    fn test_ui_event_dispatch_reaches_callback_and_calls_immediate_api() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_event");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uievent",
            r#"
            local h = ui.widget("switch", { id = "sw:1", value = false })
            h:on("SwitchToggled", function(event)
                vimcode.message("toggled: " .. tostring(event.value))
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);
        assert!(pm.plugins[0].error.is_none());

        let ctx = PluginCallContext::default();
        let ctx = pm.dispatch_ui_event(
            &quadraui::UiEvent::SwitchToggled {
                widget: quadraui::WidgetId::new("sw:1"),
                value: true,
            },
            ctx,
        );
        assert_eq!(ctx.message.as_deref(), Some("toggled: true"));
        assert!(pm.take_ui_errors().is_empty());
    }

    /// A Lua error raised inside a `ui.widget` callback is caught by
    /// `quadraui_lua` and queued through `LuaUiHost::report_error`
    /// (`PluginManager::take_ui_errors`) — it never panics and never
    /// unwinds into `dispatch_ui_event`'s own caller.
    #[test]
    fn test_ui_event_callback_error_is_reported_not_panicked() {
        let dir = std::env::temp_dir().join("vc_plugin_test_ui_event_error");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "uieventerr",
            r#"
            local h = ui.widget("switch", { id = "sw:err", value = false })
            h:on("SwitchToggled", function(event) error("boom") end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);
        assert!(pm.plugins[0].error.is_none());

        // Must not panic -- this call returning at all is what this test
        // is checking.
        let ctx = pm.dispatch_ui_event(
            &quadraui::UiEvent::SwitchToggled {
                widget: quadraui::WidgetId::new("sw:err"),
                value: true,
            },
            PluginCallContext::default(),
        );
        assert!(ctx.message.is_none());

        let errors = pm.take_ui_errors();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("boom"), "{errors:?}");
    }

    #[test]
    fn test_plugin_on_save_hook_fires() {
        let dir = std::env::temp_dir().join("vc_plugin_test_save");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "savehook",
            r#"
            vimcode.on("save", function(path)
                vimcode.message("saved: " .. path)
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        let ctx = PluginCallContext::default();
        let ctx = pm.call_event("save", "/tmp/foo.rs", ctx);
        assert_eq!(ctx.message.as_deref(), Some("saved: /tmp/foo.rs"));
    }

    #[test]
    fn test_plugin_disabled_command_not_registered() {
        let dir = std::env::temp_dir().join("vc_plugin_test_disabled");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "myplugin",
            r#"
            vimcode.command("ShouldNotExist", function(args)
                vimcode.message("should not run")
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &["myplugin".to_string()]);

        assert_eq!(pm.plugins.len(), 1);
        assert!(!pm.plugins[0].enabled);

        let ctx = PluginCallContext::default();
        let (found, _) = pm.call_command("ShouldNotExist", "", ctx);
        assert!(!found);
    }

    #[test]
    fn test_plugin_load_error_recorded() {
        let dir = std::env::temp_dir().join("vc_plugin_test_err");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(&dir, "broken", "this is not valid lua @@@");

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        assert_eq!(pm.plugins.len(), 1);
        assert!(pm.plugins[0].error.is_some());
    }

    #[test]
    fn test_plugin_keymap_registered_and_callable() {
        let dir = std::env::temp_dir().join("vc_plugin_test_km");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "keys",
            r#"
            vimcode.keymap("n", "<leader>x", function()
                vimcode.message("keymap fired")
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        let ctx = PluginCallContext::default();
        let (found, ctx) = pm.call_keymap("n", "<leader>x", ctx);
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("keymap fired"));
    }

    #[test]
    fn test_plugin_buf_api() {
        let dir = std::env::temp_dir().join("vc_plugin_test_buf");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "buftest",
            r#"
            vimcode.command("BufInfo", function(_)
                local count = vimcode.buf.line_count()
                local first = vimcode.buf.line(1) or "(nil)"
                vimcode.message("lines=" .. count .. " first=" .. first)
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        let ctx = PluginCallContext {
            buf_lines: vec!["hello".to_string(), "world".to_string()],
            ..Default::default()
        };
        let (found, ctx) = pm.call_command("BufInfo", "", ctx);
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("lines=2 first=hello"));
    }

    #[test]
    fn test_async_shell_request_registered() {
        let dir = std::env::temp_dir().join("vc_plugin_test_async_shell");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "asynctest",
            r#"
            vimcode.command("RunAsync", function(_)
                vimcode.async_shell("echo hello", "my_callback")
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        let ctx = PluginCallContext::default();
        let (found, ctx) = pm.call_command("RunAsync", "", ctx);
        assert!(found);
        assert_eq!(ctx.async_shell_requests.len(), 1);
        assert_eq!(ctx.async_shell_requests[0].command, "echo hello");
        assert_eq!(ctx.async_shell_requests[0].callback_event, "my_callback");
        assert!(ctx.async_shell_requests[0].stdin.is_none());
        assert!(ctx.async_shell_requests[0].cwd.is_none());
    }

    #[test]
    fn test_async_shell_with_options() {
        let dir = std::env::temp_dir().join("vc_plugin_test_async_opts");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "asyncopts",
            r#"
            vimcode.command("RunAsyncOpts", function(_)
                vimcode.async_shell("cat", "cat_result", { stdin = "hello world", cwd = "/tmp" })
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        let ctx = PluginCallContext::default();
        let (found, ctx) = pm.call_command("RunAsyncOpts", "", ctx);
        assert!(found);
        assert_eq!(ctx.async_shell_requests.len(), 1);
        assert_eq!(ctx.async_shell_requests[0].command, "cat");
        assert_eq!(ctx.async_shell_requests[0].callback_event, "cat_result");
        assert_eq!(
            ctx.async_shell_requests[0].stdin.as_deref(),
            Some("hello world")
        );
        assert_eq!(
            ctx.async_shell_requests[0].cwd.as_deref(),
            Some(std::path::Path::new("/tmp"))
        );
    }

    #[test]
    fn test_async_shell_empty_args_ignored() {
        let dir = std::env::temp_dir().join("vc_plugin_test_async_empty");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "asyncempty",
            r#"
            vimcode.command("RunEmpty", function(_)
                vimcode.async_shell("", "my_callback")
                vimcode.async_shell("echo hi", "")
            end)
            "#,
        );

        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);

        let ctx = PluginCallContext::default();
        let (found, ctx) = pm.call_command("RunEmpty", "", ctx);
        assert!(found);
        // Both calls should be silently ignored (empty command or empty event).
        assert_eq!(ctx.async_shell_requests.len(), 0);
    }

    // ── `vimcode.ui.*` view registration and dispatch ─────────────

    fn pm_with_view(tag: &str, code: &str) -> PluginManager {
        let dir = std::env::temp_dir().join(format!("vc_plugin_view_unit_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(&dir, "viewext", code);
        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);
        assert!(
            pm.plugins.iter().all(|p| p.error.is_none()),
            "plugin must load cleanly: {:?}",
            pm.plugins
                .iter()
                .filter_map(|p| p.error.clone())
                .collect::<Vec<_>>()
        );
        pm
    }

    #[test]
    fn view_registration_also_registers_an_activity_bar_panel() {
        let pm = pm_with_view(
            "reg",
            r#"
            vimcode.ui.register_view("vext", {
                title = "V Ext",
                icon = "V",
                render = function() return { fields = {} } end,
            })
            "#,
        );
        assert!(pm.is_view("vext"));
        assert_eq!(pm.view_names(), vec!["vext".to_string()]);
        // The same registration must show up as an ordinary sidebar panel, so the
        // activity bar and `Engine::ext_panels` need no view-specific path.
        let panel = pm.panels.get("vext").expect("panel registration");
        assert_eq!(panel.title, "V Ext");
        assert_eq!(panel.icon, 'V');
    }

    #[test]
    fn sidebar_false_view_has_no_activity_bar_panel_but_still_opens() {
        let pm = pm_with_view(
            "no_sidebar",
            r#"
            vimcode.ui.register_view("vext", {
                title = "V Ext",
                icon = "V",
                sidebar = false,
                render = function() return { fields = {} } end,
            })
            "#,
        );
        // Still a valid `open_view` target...
        assert!(pm.is_view("vext"));
        assert_eq!(pm.view_names(), vec!["vext".to_string()]);
        assert_eq!(pm.view_title("vext"), Some("V Ext"));
        // ...but `sidebar = false` means no activity-bar panel at all.
        assert!(pm.panels.get("vext").is_none());
    }

    #[test]
    fn render_callback_returns_the_declared_tree() {
        use crate::core::plugin_ui::{ViewFieldKind, VIEW_SCHEMA_VERSION};
        let pm = pm_with_view(
            "render",
            r#"
            vimcode.ui.register_view("vext", {
                render = function(ctx)
                    return {
                        id = "main",
                        fields = {
                            { type = "label", id = "hdr", label = "H" },
                            { type = "text", id = "url", label = "URL", value = "u" },
                            { type = "dropdown", id = "m", options = {"GET","POST"},
                              selected = 1 },
                            { type = "button", id = "go", label = "Go" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.id, "main");
        assert_eq!(view.schema_version, VIEW_SCHEMA_VERSION);
        assert_eq!(view.fields.len(), 4);
        assert_eq!(view.fields[1].label, "URL");
        assert_eq!(
            view.fields[1].kind,
            ViewFieldKind::Text {
                value: "u".to_string(),
                placeholder: String::new(),
            }
        );
        assert_eq!(
            view.fields[2].kind,
            ViewFieldKind::Dropdown {
                options: vec!["GET".to_string(), "POST".to_string()],
                selected: 1,
            }
        );
        assert_eq!(view.fields[3].kind, ViewFieldKind::plain_button());
    }

    #[test]
    fn combo_box_field_parses_options_value_and_placeholder() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "combo",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "combo_box", id = "fruit",
                              options = {"Apple", "Apricot", "Banana"},
                              value = "Ap", placeholder = "Pick a fruit" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::ComboBox {
                options: vec![
                    "Apple".to_string(),
                    "Apricot".to_string(),
                    "Banana".to_string()
                ],
                value: "Ap".to_string(),
                placeholder: "Pick a fruit".to_string(),
            }
        );
    }

    #[test]
    fn an_unknown_field_type_is_an_error_not_a_silent_drop() {
        let pm = pm_with_view(
            "badtype",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = { { type = "buton", id = "go" } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unknown widget type must not be dropped");
        assert!(
            err.contains("buton"),
            "the error must name the offending type: {err}"
        );
    }

    #[test]
    fn a_button_field_parses_variant_icon_and_tooltip_through_lua() {
        use crate::core::plugin_ui::{ViewButtonVariant, ViewFieldKind};
        let pm = pm_with_view(
            "button_style",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = { {
                        type = "button", id = "del", label = "Delete",
                        variant = "danger", icon = "trash", tooltip = "Remove it",
                    } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Button {
                variant: Some(ViewButtonVariant::Danger),
                icon: Some("trash".to_string()),
                tooltip: Some("Remove it".to_string()),
            }
        );
    }

    #[test]
    fn an_unknown_button_variant_is_an_error_naming_the_key() {
        let pm = pm_with_view(
            "bad_variant",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = {
                        { type = "button", id = "go", label = "Go", variant = "huge" },
                    } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised variant must not be silently accepted");
        assert!(
            err.contains("variant") && err.contains("huge"),
            "the error must name the offending key and value: {err}"
        );
    }

    #[test]
    fn an_unknown_codicon_name_is_an_error_naming_the_key() {
        let pm = pm_with_view(
            "bad_icon",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = {
                        { type = "button", id = "go", label = "Go", icon = "not-a-real-icon" },
                    } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised codicon name must not be silently accepted");
        assert!(
            err.contains("icon") && err.contains("not-a-real-icon"),
            "the error must name the offending key and value: {err}"
        );
    }

    // ── Form layout knobs (`label_position`/`label_align`/`label_width`/
    // `control_width`/`min_control_width`) ──────────────────────────────

    #[test]
    fn form_wide_layout_knobs_round_trip_into_the_view() {
        use crate::core::plugin_ui::{ViewControlWidth, ViewLabelAlign, ViewLabelPosition};
        let pm = pm_with_view(
            "layout_knobs",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        label_position = "top",
                        label_align = "end",
                        label_width = 12,
                        control_width = { fixed = 40 },
                        min_control_width = 20,
                        fields = {
                            { type = "text", id = "name", label = "Name" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.label_position, Some(ViewLabelPosition::Top));
        assert_eq!(view.label_align, Some(ViewLabelAlign::End));
        assert_eq!(view.label_width, Some(12.0));
        assert_eq!(view.control_width, Some(ViewControlWidth::Fixed(40.0)));
        assert_eq!(view.min_control_width, Some(20.0));
    }

    #[test]
    fn control_width_accepts_fill_and_content_string_tags() {
        use crate::core::plugin_ui::ViewControlWidth;
        let pm = pm_with_view(
            "control_width_tags",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        control_width = "content",
                        fields = {
                            { type = "text", id = "a", control_width = "fill" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.control_width, Some(ViewControlWidth::Content));
        assert_eq!(view.fields[0].control_width, Some(ViewControlWidth::Fill));
    }

    #[test]
    fn a_field_level_layout_knob_overrides_the_form_wide_default() {
        use crate::core::plugin_ui::ViewLabelPosition;
        let pm = pm_with_view(
            "field_override",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        label_position = "left",
                        fields = {
                            { type = "text", id = "name", label = "Name",
                              label_position = "top" },
                            { type = "text", id = "email", label = "Email" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.label_position, Some(ViewLabelPosition::Left));
        assert_eq!(view.fields[0].label_position, Some(ViewLabelPosition::Top));
        assert_eq!(view.fields[1].label_position, None);
    }

    #[test]
    fn absent_layout_knobs_keep_todays_behaviour_as_none() {
        let pm = pm_with_view(
            "no_layout_knobs",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = { { type = "text", id = "a" } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.label_position, None);
        assert_eq!(view.label_align, None);
        assert_eq!(view.label_width, None);
        assert_eq!(view.control_width, None);
        assert_eq!(view.min_control_width, None);
        assert_eq!(view.fields[0].label_position, None);
        assert_eq!(view.fields[0].control_width, None);
    }

    #[test]
    fn an_unknown_label_position_is_an_error_naming_the_key() {
        let pm = pm_with_view(
            "bad_label_position",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { label_position = "sideways", fields = {} }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised label_position must not be silently accepted");
        assert!(
            err.contains("label_position") && err.contains("sideways"),
            "the error must name the offending key and value: {err}"
        );
    }

    #[test]
    fn an_unknown_label_align_is_an_error_naming_the_key() {
        let pm = pm_with_view(
            "bad_label_align",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { label_align = "middle", fields = {} }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised label_align must not be silently accepted");
        assert!(
            err.contains("label_align") && err.contains("middle"),
            "the error must name the offending key and value: {err}"
        );
    }

    #[test]
    fn an_unknown_control_width_string_is_an_error_naming_the_key() {
        let pm = pm_with_view(
            "bad_control_width_string",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { control_width = "huge", fields = {} }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised control_width must not be silently accepted");
        assert!(
            err.contains("control_width") && err.contains("huge"),
            "the error must name the offending key and value: {err}"
        );
    }

    #[test]
    fn a_control_width_table_missing_fixed_is_an_error() {
        let pm = pm_with_view(
            "bad_control_width_table",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { control_width = { not_fixed = 10 }, fields = {} }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a control_width table missing `fixed` must not parse");
        assert!(
            err.contains("control_width") && err.contains("fixed"),
            "the error must name the offending key: {err}"
        );
    }

    #[test]
    fn a_single_character_toolbar_icon_is_accepted_as_a_legacy_literal_glyph() {
        // A toolbar `icon` declared before this vocabulary existed is a
        // single literal glyph (e.g. `"⟳"`), painted verbatim — not a
        // codicon name. Validating it against the codicon table would be a
        // compat break for every existing plugin using that shape.
        let pm = pm_with_view(
            "legacy_toolbar_icon",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = {
                        { type = "toolbar", id = "tbr", label = "Tools",
                          buttons = { { id = "go", label = "Go", icon = "⟳" } } },
                    } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("a single-character icon must parse without a codicon lookup");
        match &view.fields[0].kind {
            crate::core::plugin_ui::ViewFieldKind::Toolbar { buttons } => {
                assert_eq!(buttons[0].icon.as_deref(), Some("⟳"));
            }
            other => panic!("expected a toolbar field, got {other:?}"),
        }
    }

    #[test]
    fn buttons_row_items_and_toolbar_buttons_parse_variant_icon_and_tooltip() {
        use crate::core::plugin_ui::{ViewButton, ViewButtonVariant, ViewFieldKind};
        let pm = pm_with_view(
            "buttons_and_toolbar_style",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = {
                        { type = "buttons", id = "row", buttons = {
                            { id = "del", label = "Delete", variant = "danger",
                              icon = "trash", tooltip = "Remove" },
                        } },
                        { type = "toolbar", id = "bar", buttons = {
                            { id = "save", label = "Save", variant = "primary",
                              icon = "save", tooltip = "Save file" },
                        } },
                    } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Buttons {
                buttons: vec![ViewButton {
                    id: "del".to_string(),
                    label: "Delete".to_string(),
                    disabled: false,
                    variant: Some(ViewButtonVariant::Danger),
                    icon: Some("trash".to_string()),
                    tooltip: Some("Remove".to_string()),
                }],
            }
        );
        match &view.fields[1].kind {
            ViewFieldKind::Toolbar { buttons } => {
                assert_eq!(buttons[0].id, "save");
                assert_eq!(buttons[0].variant, Some(ViewButtonVariant::Primary));
                assert_eq!(buttons[0].icon.as_deref(), Some("save"));
                assert_eq!(buttons[0].tooltip.as_deref(), Some("Save file"));
            }
            other => panic!("expected Toolbar, got {other:?}"),
        }
    }

    #[test]
    fn a_slider_field_parses_value_min_max_step_through_lua() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "slider_ok",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "slider", id = "vol", value = 6.0, min = 0.0, max = 10.0, step = 3.0 },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Slider {
                value: 6.0,
                min: 0.0,
                max: 10.0,
                step: 3.0,
            }
        );
    }

    #[test]
    fn a_slider_field_missing_max_is_an_error_not_a_silent_default() {
        let pm = pm_with_view(
            "slider_missing_max",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "slider", id = "vol", value = 6.0, min = 0.0 },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a missing `max` must not silently snap the field's range");
        assert!(
            err.contains("max"),
            "the error must name the missing field: {err}"
        );
    }

    #[test]
    fn a_number_input_field_parses_value_min_max_step_through_lua() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "number_input_ok",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "number_input", id = "vol", value = 6.0, min = 0.0, max = 10.0, step = 3.0 },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::NumberInput {
                value: 6.0,
                min: 0.0,
                max: 10.0,
                step: 3.0,
            }
        );
    }

    #[test]
    fn a_number_input_field_missing_max_is_an_error_not_a_silent_default() {
        let pm = pm_with_view(
            "number_input_missing_max",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "number_input", id = "vol", value = 6.0, min = 0.0 },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a missing `max` must not silently snap the field's range");
        assert!(
            err.contains("max"),
            "the error must name the missing field: {err}"
        );
    }

    #[test]
    fn a_number_input_field_defaults_step_to_one() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "number_input_default_step",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "number_input", id = "vol", value = 6.0, min = 0.0, max = 10.0 },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::NumberInput {
                value: 6.0,
                min: 0.0,
                max: 10.0,
                step: 1.0,
            }
        );
    }

    #[test]
    fn a_section_field_parses_collapsible_and_collapsed_through_lua() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "section_ok",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        fields = {
                            { type = "section", id = "adv", label = "Advanced",
                              collapsible = true, collapsed = true },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Section {
                collapsible: true,
                collapsed: true,
            }
        );
    }

    #[test]
    fn a_section_field_defaults_to_collapsible_and_expanded() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "section_defaults",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { fields = { { type = "section", id = "g", label = "Group" } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Section {
                collapsible: true,
                collapsed: false,
            }
        );
    }

    #[test]
    fn section_toggled_event_carries_collapsed_to_lua() {
        use crate::core::plugin_ui::{PluginViewEvent, ViewEventKind};
        let pm = pm_with_view(
            "section_event",
            r#"
            local last = "none"
            vimcode.ui.register_view("vext", {
                render = function() return { fields = {} } end,
                on_event = function(ctx, event)
                    last = event.kind .. "/" .. tostring(event.collapsed)
                end,
            })
            vimcode.command("Last", function() vimcode.message(last) end)
            "#,
        );
        let ctx = pm.call_view_event(
            &PluginViewEvent {
                view: "vext".to_string(),
                widget_id: "adv".to_string(),
                kind: ViewEventKind::SectionToggled { collapsed: true },
            },
            PluginCallContext::default(),
        );
        assert!(ctx.message.is_none());
        let (found, ctx) = pm.call_command("Last", "", PluginCallContext::default());
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("SectionToggled/true"));
    }

    // ── `kind = "list"/"tree"/"table"/"text_view"/"chart"/"message_list"/
    // "image"` view bodies ────

    #[test]
    fn a_list_body_parses_its_items() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "list",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "list",
                        title = "Requests",
                        items = {
                            { id = "r1", text = "GET /users", detail = "200" },
                            { id = "r2", text = "POST /login" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("list body") {
            ViewBody::List { title, items } => {
                assert_eq!(title.as_deref(), Some("Requests"));
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].id, "r1");
                assert_eq!(items[0].detail.as_deref(), Some("200"));
                assert_eq!(items[1].detail, None);
            }
            other => panic!("expected List, got {other:?}"),
        }
    }

    #[test]
    fn a_list_item_icon_parses_and_an_unknown_name_is_an_error() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "list-icon",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "list",
                        items = {
                            { id = "r1", text = "main.rs", icon = "file" },
                            { id = "r2", text = "no icon" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("list body") {
            ViewBody::List { items, .. } => {
                assert_eq!(items[0].icon.as_deref(), Some("file"));
                assert_eq!(items[1].icon, None);
            }
            other => panic!("expected List, got {other:?}"),
        }

        let pm = pm_with_view(
            "list-bad-icon",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "list",
                        items = { { id = "r1", text = "x", icon = "not-a-real-icon" } },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised list item icon must not be silently accepted");
        assert!(
            err.contains("icon") && err.contains("not-a-real-icon"),
            "the error must name the offending key and value: {err}"
        );
    }

    #[test]
    fn a_list_item_missing_id_is_an_error_not_a_silent_drop() {
        let pm = pm_with_view(
            "list-badid",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { kind = "list", items = { { text = "no id" } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a list item without an id must not be dropped");
        assert!(err.contains("list item"), "error was: {err}");
    }

    #[test]
    fn a_tree_body_parses_nested_nodes() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "tree",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "tree",
                        nodes = {
                            { id = "folder", label = "src", expanded = true,
                              children = {
                                { id = "file", label = "main.rs" },
                              } },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("tree body") {
            ViewBody::Tree { nodes } => {
                assert_eq!(nodes.len(), 1);
                assert_eq!(nodes[0].id, "folder");
                assert!(nodes[0].expanded);
                assert!(nodes[0].is_branch());
                assert_eq!(nodes[0].children[0].id, "file");
                assert!(!nodes[0].children[0].is_branch());
            }
            other => panic!("expected Tree, got {other:?}"),
        }
    }

    #[test]
    fn a_tree_body_without_nodes_is_an_error() {
        let pm = pm_with_view(
            "tree-missing",
            r#"
            vimcode.ui.register_view("vext", {
                render = function() return { kind = "tree" } end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a tree view without \"nodes\" must not silently paint empty");
        assert!(err.contains("nodes"), "error was: {err}");
    }

    #[test]
    fn a_tree_node_icon_and_badge_parse_and_an_unknown_icon_is_an_error() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "tree-icon",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "tree",
                        nodes = {
                            { id = "folder", label = "src", icon = "folder", badge = "M" },
                            { id = "plain", label = "no icon" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("tree body") {
            ViewBody::Tree { nodes } => {
                assert_eq!(nodes[0].icon.as_deref(), Some("folder"));
                assert_eq!(nodes[0].badge.as_deref(), Some("M"));
                assert_eq!(nodes[1].icon, None);
                assert_eq!(nodes[1].badge, None);
            }
            other => panic!("expected Tree, got {other:?}"),
        }

        let pm = pm_with_view(
            "tree-bad-icon",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "tree",
                        nodes = { { id = "n1", label = "x", icon = "not-a-real-icon" } },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised tree node icon must not be silently accepted");
        assert!(
            err.contains("icon") && err.contains("not-a-real-icon"),
            "the error must name the offending key and value: {err}"
        );
    }

    #[test]
    fn a_table_body_parses_columns_and_rows() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "table",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "table",
                        columns = {
                            { title = "Key", editable = true },
                            { title = "Value", editable = true },
                        },
                        rows = {
                            { id = "h1", cells = { "Content-Type", "application/json" } },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("table body") {
            ViewBody::Table { columns, rows, .. } => {
                assert_eq!(columns.len(), 2);
                assert!(columns[0].editable);
                assert_eq!(rows[0].cells, vec!["Content-Type", "application/json"]);
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn a_table_body_parses_align_multi_select_and_footer() {
        use crate::core::plugin_ui::{TableColumnAlign, ViewBody};
        let pm = pm_with_view(
            "table-rich",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "table",
                        multi_select = true,
                        bordered = true,
                        columns = {
                            { title = "Key", align = "left" },
                            { title = "Count", align = "right" },
                            { title = "Status", align = "center" },
                        },
                        rows = {
                            { id = "r1", cells = { "a", "1", "ok" } },
                        },
                        footer = { "Total", "1", "" },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("table body") {
            ViewBody::Table {
                columns,
                multi_select,
                footer,
                bordered,
                ..
            } => {
                assert!(multi_select);
                assert!(bordered);
                assert_eq!(columns[0].align, TableColumnAlign::Left);
                assert_eq!(columns[1].align, TableColumnAlign::Right);
                assert_eq!(columns[2].align, TableColumnAlign::Center);
                assert_eq!(
                    footer,
                    Some(vec!["Total".to_string(), "1".to_string(), "".to_string()])
                );
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn a_table_body_defaults_bordered_to_false() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "table-unbordered",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "table",
                        columns = { { title = "Key" } },
                        rows = { { id = "r1", cells = { "a" } } },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        match view.body.expect("table body") {
            ViewBody::Table { bordered, .. } => {
                assert!(!bordered, "bordered must default to false when omitted");
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn a_table_row_missing_cells_is_an_error() {
        let pm = pm_with_view(
            "table-badrow",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { kind = "table", rows = { { id = "r1" } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a table row without cells must not be dropped");
        assert!(err.contains("cells"), "error was: {err}");
    }

    #[test]
    fn a_text_view_body_parses_text_and_filetype() {
        use crate::core::plugin_ui::ViewBody;
        let pm = pm_with_view(
            "textview",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { kind = "text_view", text = "{}", filetype = "json" }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.body,
            Some(ViewBody::TextView {
                text: "{}".to_string(),
                filetype: Some("json".to_string()),
            })
        );
    }

    #[test]
    fn a_chart_body_parses_kind_series_and_labels() {
        use crate::core::plugin_ui::{ViewBody, ViewChartKind, ViewChartSeries};
        let pm = pm_with_view(
            "chart",
            r##"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "chart",
                        chart_kind = "bar",
                        series = {
                            { label = "cpu", data = { 1, 2, 3 }, color = "#ff0000", fill = true },
                        },
                        x_label = "time",
                        y_label = "pct",
                        show_legend = true,
                    }
                end,
            })
            "##,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.body,
            Some(ViewBody::Chart {
                chart_kind: ViewChartKind::Bar,
                series: vec![ViewChartSeries {
                    label: "cpu".to_string(),
                    data: vec![1.0, 2.0, 3.0],
                    color: Some("#ff0000".to_string()),
                    fill: true,
                }],
                x_label: Some("time".to_string()),
                y_label: Some("pct".to_string()),
                show_legend: true,
            })
        );
    }

    #[test]
    fn a_chart_series_missing_data_is_an_error() {
        let pm = pm_with_view(
            "chart-baddata",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { kind = "chart", series = { { label = "cpu" } } }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a chart series without \"data\" must not be dropped");
        assert!(err.contains("data"), "error was: {err}");
    }

    #[test]
    fn a_message_list_body_parses_its_rows() {
        use crate::core::plugin_ui::{ViewBody, ViewMessageRow};
        let pm = pm_with_view(
            "message-list",
            r##"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "message_list",
                        rows = {
                            { text = "You: hi", fg = "#c8c8c8" },
                            { text = "AI: hello", indent = 8 },
                        },
                    }
                end,
            })
            "##,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.body,
            Some(ViewBody::MessageList {
                rows: vec![
                    ViewMessageRow {
                        text: "You: hi".to_string(),
                        fg: Some("#c8c8c8".to_string()),
                        indent: 0.0,
                    },
                    ViewMessageRow {
                        text: "AI: hello".to_string(),
                        fg: None,
                        indent: 8.0,
                    },
                ],
            })
        );
    }

    #[test]
    fn an_image_body_parses_path_fit_and_fallback() {
        use crate::core::plugin_ui::{ViewBody, ViewImageFit, ViewImageSource};
        let pm = pm_with_view(
            "image",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "image",
                        path = "logo.png",
                        width = 64,
                        height = 64,
                        fit = "cover",
                        fallback_text = "[LOGO]",
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(
            view.body,
            Some(ViewBody::Image {
                source: ViewImageSource::Path {
                    path: "logo.png".to_string()
                },
                intrinsic_size: Some((64, 64)),
                fit: ViewImageFit::Cover,
                fallback_text: "[LOGO]".to_string(),
            })
        );
    }

    #[test]
    fn an_image_body_with_neither_path_nor_data_is_an_error() {
        let pm = pm_with_view(
            "image-nosource",
            r#"
            vimcode.ui.register_view("vext", {
                render = function() return { kind = "image" } end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an image with no source must not be dropped");
        assert!(
            err.contains("path") || err.contains("data"),
            "error was: {err}"
        );
    }

    #[test]
    fn an_unknown_view_kind_is_an_error_not_a_silent_drop() {
        let pm = pm_with_view(
            "badkind",
            r#"
            vimcode.ui.register_view("vext", {
                render = function() return { kind = "grid" } end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unknown view kind must not be dropped");
        assert!(err.contains("grid"), "error was: {err}");
    }

    #[test]
    fn item_activated_event_carries_the_index() {
        use crate::core::plugin_ui::{PluginViewEvent, ViewEventKind};
        let pm = pm_with_view(
            "list-event",
            r#"
            local last = "none"
            vimcode.ui.register_view("vext", {
                render = function() return { kind = "list", items = {} } end,
                on_event = function(ctx, event)
                    last = event.kind .. "/" .. tostring(event.index) .. "/" .. tostring(event.col)
                end,
            })
            vimcode.command("Last", function() vimcode.message(last) end)
            "#,
        );
        let ctx = pm.call_view_event(
            &PluginViewEvent {
                view: "vext".to_string(),
                widget_id: String::new(),
                kind: ViewEventKind::ItemActivated {
                    index: 2,
                    col: None,
                },
            },
            PluginCallContext::default(),
        );
        assert!(ctx.message.is_none());
        let (found, ctx) = pm.call_command("Last", "", PluginCallContext::default());
        assert!(found);
        // A `List`-kind event has no column concept, so `event.col` is Lua
        // `nil`, not a stand-in numeric value.
        assert_eq!(ctx.message.as_deref(), Some("ItemActivated/2/nil"));
    }

    #[test]
    fn cell_edited_event_carries_row_col_and_value() {
        use crate::core::plugin_ui::{PluginViewEvent, ViewEventKind};
        let pm = pm_with_view(
            "table-event",
            r#"
            local last = "none"
            vimcode.ui.register_view("vext", {
                render = function() return { kind = "table" } end,
                on_event = function(ctx, event)
                    last = event.kind .. "/" .. event.row .. "/" .. event.col
                        .. "/" .. event.value
                end,
            })
            vimcode.command("Last", function() vimcode.message(last) end)
            "#,
        );
        let ctx = pm.call_view_event(
            &PluginViewEvent {
                view: "vext".to_string(),
                widget_id: String::new(),
                kind: ViewEventKind::CellEdited {
                    row: 1,
                    col: 0,
                    value: "text/plain".to_string(),
                },
            },
            PluginCallContext::default(),
        );
        assert!(ctx.message.is_none());
        let (found, ctx) = pm.call_command("Last", "", PluginCallContext::default());
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("CellEdited/1/0/text/plain"));
    }

    #[test]
    fn a_future_schema_version_is_refused() {
        let pm = pm_with_view(
            "schema",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { schema_version = 99, fields = {} }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a newer schema version must be refused");
        assert!(
            err.contains("schema_version 99"),
            "the error must name the declared version: {err}"
        );
    }

    #[test]
    fn on_event_receives_the_plugin_authored_widget_id_and_kind() {
        use crate::core::plugin_ui::{PluginViewEvent, ViewEventKind};
        let pm = pm_with_view(
            "event",
            r#"
            local last = "none"
            vimcode.ui.register_view("vext", {
                render = function() return { fields = {} } end,
                on_event = function(ctx, event)
                    last = ctx.view .. "/" .. event.widget_id .. "/" .. event.kind
                        .. "/" .. tostring(event.value)
                end,
            })
            vimcode.command("Last", function() vimcode.message(last) end)
            "#,
        );
        let ctx = pm.call_view_event(
            &PluginViewEvent {
                view: "vext".to_string(),
                // The plugin sees the id it authored, never the namespaced
                // `plugin:vext:tls` `WidgetId` the paint layer uses.
                widget_id: "tls".to_string(),
                kind: ViewEventKind::ToggleChanged { value: true },
            },
            PluginCallContext::default(),
        );
        assert!(ctx.message.is_none(), "on_event must not message by itself");
        let (found, ctx) = pm.call_command("Last", "", PluginCallContext::default());
        assert!(found);
        assert_eq!(ctx.message.as_deref(), Some("vext/tls/ToggleChanged/true"));
    }

    #[test]
    fn ui_refresh_queues_the_view_name_on_the_context() {
        let pm = pm_with_view(
            "refresh",
            r#"
            vimcode.ui.register_view("vext", {
                render = function() return { fields = {} } end,
            })
            vimcode.command("Poke", function()
                vimcode.ui.refresh("vext")
                vimcode.ui.refresh("vext")
            end)
            "#,
        );
        let (found, ctx) = pm.call_command("Poke", "", PluginCallContext::default());
        assert!(found);
        // De-duplicated: two calls in one dispatch are one refresh.
        assert_eq!(ctx.plugin_view_refresh, vec!["vext".to_string()]);
    }

    #[test]
    fn register_view_without_a_render_callback_is_an_error() {
        let dir = std::env::temp_dir().join("vc_plugin_view_unit_norender");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_temp_plugin(
            &dir,
            "viewext",
            r#"vimcode.ui.register_view("vext", { title = "No Render" })"#,
        );
        let mut pm = PluginManager::new().unwrap();
        pm.load_plugins_dir(&dir, &[]);
        let err = pm.plugins[0]
            .error
            .as_deref()
            .expect("a view with no render callback must be a load error");
        assert!(err.contains("render"), "error must name `render`: {err}");
        assert!(!pm.is_view("vext"));
    }

    // ─── Layout containers (`kind = "row"/"column"`) ────────────────────────

    /// A `column` with no `padding`/`margin`/`gap` flattens to exactly the
    /// same `fields` a flat `fields` list of the same children would have
    /// produced — the tree is opt-in sugar, not a new wire shape.
    #[test]
    fn column_with_no_spacing_flattens_to_the_same_fields_as_a_flat_list() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "column_plain",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "column",
                        children = {
                            { type = "text", id = "name", label = "Name", value = "" },
                            { type = "text", id = "path", label = "Path", value = "" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.fields.len(), 2);
        assert_eq!(view.fields[0].id, "name");
        assert_eq!(view.fields[1].id, "path");
        assert_eq!(
            view.fields[0].kind,
            ViewFieldKind::Text {
                value: String::new(),
                placeholder: String::new(),
            }
        );
    }

    /// A column's `gap` inserts one blank spacer row between each pair of
    /// declared children — three children, two gaps, five flattened fields.
    #[test]
    fn column_gap_inserts_a_spacer_row_between_each_child() {
        let pm = pm_with_view(
            "column_gap",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "column", gap = 16,
                        children = {
                            { type = "text", id = "a", label = "A", value = "" },
                            { type = "text", id = "b", label = "B", value = "" },
                            { type = "text", id = "c", label = "C", value = "" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        let ids: Vec<&str> = view.fields.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "", "b", "", "c"]);
    }

    /// A column's `padding` inserts blank spacer rows before the first
    /// child and after the last one.
    #[test]
    fn column_padding_adds_spacer_rows_around_the_children() {
        let pm = pm_with_view(
            "column_padding",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "column", padding = 16,
                        children = {
                            { type = "text", id = "a", label = "A", value = "" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        let ids: Vec<&str> = view.fields.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["", "a", ""]);
    }

    /// A `row` of `button` children becomes one `ViewFieldKind::Buttons`
    /// field (the existing button-row primitive), in declaration order —
    /// the shape the motivating sql-tool Connect/Cancel row needs.
    #[test]
    fn row_of_buttons_becomes_one_buttons_field() {
        use crate::core::plugin_ui::{ViewButton, ViewFieldKind};
        let pm = pm_with_view(
            "row_buttons",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "row", align = "end", gap = 8,
                        children = {
                            { type = "button", id = "cancel", label = "Cancel" },
                            { type = "button", id = "connect", label = "Connect",
                              variant = "primary" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        assert_eq!(view.fields.len(), 1);
        let ViewFieldKind::Buttons { buttons } = &view.fields[0].kind else {
            panic!(
                "expected a single Buttons field, got {:?}",
                view.fields[0].kind
            );
        };
        assert_eq!(
            buttons,
            &vec![
                ViewButton {
                    id: "cancel".into(),
                    label: "Cancel".into(),
                    disabled: false,
                    variant: None,
                    icon: None,
                    tooltip: None,
                },
                ViewButton {
                    id: "connect".into(),
                    label: "Connect".into(),
                    disabled: false,
                    variant: Some(crate::core::plugin_ui::ViewButtonVariant::Primary),
                    icon: None,
                    tooltip: None,
                },
            ]
        );
    }

    /// A `row` nested inside a `column` lands as that one `Buttons` field in
    /// declaration order among the column's other flattened fields —
    /// exactly the sql-tool `{ fields..., row(Cancel, Connect) }` shape.
    #[test]
    fn a_row_nested_inside_a_column_lands_in_declaration_order() {
        use crate::core::plugin_ui::ViewFieldKind;
        let pm = pm_with_view(
            "nested_row",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "column", gap = 12,
                        children = {
                            { type = "text", id = "name", label = "Name", value = "" },
                            { kind = "row", align = "end", children = {
                                { type = "button", id = "cancel", label = "Cancel" },
                                { type = "button", id = "connect", label = "Connect" },
                            }},
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let view = view.expect("render must succeed");
        let ids: Vec<&str> = view.fields.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, vec!["name", "", ""]);
        assert!(matches!(view.fields[2].kind, ViewFieldKind::Buttons { .. }));
    }

    /// An unknown top-level container `kind` is a loud Lua error, the same
    /// fail-loudly convention every other unrecognised `kind`/`type` in
    /// this module already follows.
    #[test]
    fn unknown_container_kind_is_a_lua_error() {
        let pm = pm_with_view(
            "bad_kind",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return { kind = "diagonal", children = {} }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unknown top-level kind must error");
        assert!(
            err.contains("diagonal"),
            "error must name the bad kind: {err}"
        );
    }

    /// A bad `align` value on a container is a loud Lua error naming the
    /// value and the key, not a silent fallback to `"start"`.
    #[test]
    fn bad_align_on_a_container_is_a_lua_error() {
        let pm = pm_with_view(
            "bad_align",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "row", align = "sideways",
                        children = {
                            { type = "button", id = "go", label = "Go" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("an unrecognised align must error");
        assert!(
            err.contains("sideways") && err.contains("align"),
            "error must name the bad align value: {err}"
        );
    }

    /// A `row` whose children are not all `type = "button"` fields is a
    /// loud Lua error, since `quadraui::Form` has no horizontal primitive
    /// for mixed field kinds — see `lua_table_to_view_container`'s doc.
    #[test]
    fn row_with_a_non_button_child_is_a_lua_error() {
        let pm = pm_with_view(
            "row_non_button",
            r#"
            vimcode.ui.register_view("vext", {
                render = function()
                    return {
                        kind = "row",
                        children = {
                            { type = "text", id = "name", label = "Name", value = "" },
                        },
                    }
                end,
            })
            "#,
        );
        let (_ctx, view) = pm.render_view("vext", PluginCallContext::default());
        let err = view.expect_err("a non-button row child must error");
        assert!(
            err.contains("button"),
            "error must explain that a row needs button children: {err}"
        );
    }

    // ── `location = "float"` anchor parsing (`lua_float_anchor`/
    // `lua_float_spec`) ──────────────────────────────────────────────────

    fn float_opts<'lua>(lua: &'lua Lua, src: &str) -> LuaTable<'lua> {
        lua.load(src).eval::<LuaTable>().unwrap()
    }

    #[test]
    fn cursor_anchor_defaults_dx_dy_to_zero() {
        use crate::core::plugin_ui::PluginViewFloatAnchor;
        let lua = Lua::new();
        let opts = float_opts(&lua, "return { anchor = { type = 'cursor' } }");
        let anchor = lua_float_anchor(&opts, "ctx").unwrap();
        assert_eq!(anchor, PluginViewFloatAnchor::Cursor { dx: 0, dy: 0 });
    }

    #[test]
    fn cursor_anchor_reads_explicit_dx_dy() {
        use crate::core::plugin_ui::PluginViewFloatAnchor;
        let lua = Lua::new();
        let opts = float_opts(
            &lua,
            "return { anchor = { type = 'cursor', dx = 2, dy = -1 } }",
        );
        let anchor = lua_float_anchor(&opts, "ctx").unwrap();
        assert_eq!(anchor, PluginViewFloatAnchor::Cursor { dx: 2, dy: -1 });
    }

    #[test]
    fn cell_anchor_requires_row_and_col() {
        let lua = Lua::new();
        let opts = float_opts(&lua, "return { anchor = { type = 'cell' } }");
        let err = lua_float_anchor(&opts, "ctx").unwrap_err().to_string();
        assert!(
            err.contains("row") && err.contains("col"),
            "error must name the missing `row`/`col` keys: {err}"
        );
    }

    #[test]
    fn cell_anchor_reads_row_and_col() {
        use crate::core::plugin_ui::PluginViewFloatAnchor;
        let lua = Lua::new();
        let opts = float_opts(
            &lua,
            "return { anchor = { type = 'cell', row = 3, col = 7 } }",
        );
        let anchor = lua_float_anchor(&opts, "ctx").unwrap();
        assert_eq!(anchor, PluginViewFloatAnchor::Cell { row: 3, col: 7 });
    }

    #[test]
    fn window_edge_anchor_reads_each_named_edge() {
        use crate::core::plugin_ui::{PluginViewFloatAnchor, PluginViewFloatEdge};
        let lua = Lua::new();
        for (name, edge) in [
            ("top", PluginViewFloatEdge::Top),
            ("bottom", PluginViewFloatEdge::Bottom),
            ("left", PluginViewFloatEdge::Left),
            ("right", PluginViewFloatEdge::Right),
        ] {
            let opts = float_opts(
                &lua,
                &format!("return {{ anchor = {{ type = 'window_edge', edge = '{name}' }} }}"),
            );
            let anchor = lua_float_anchor(&opts, "ctx").unwrap();
            assert_eq!(anchor, PluginViewFloatAnchor::WindowEdge { edge });
        }
    }

    #[test]
    fn window_edge_anchor_rejects_an_unknown_edge_name() {
        let lua = Lua::new();
        let opts = float_opts(
            &lua,
            "return { anchor = { type = 'window_edge', edge = 'center' } }",
        );
        let err = lua_float_anchor(&opts, "ctx").unwrap_err().to_string();
        assert!(
            err.contains("center"),
            "error must name the offending edge value: {err}"
        );
    }

    #[test]
    fn missing_anchor_table_is_a_loud_error() {
        let lua = Lua::new();
        let opts = float_opts(&lua, "return {}");
        let err = lua_float_anchor(&opts, "ctx").unwrap_err().to_string();
        assert!(
            err.contains("anchor"),
            "error must name the missing `anchor` key: {err}"
        );
    }

    #[test]
    fn unrecognised_anchor_type_is_a_loud_error() {
        let lua = Lua::new();
        let opts = float_opts(&lua, "return { anchor = { type = 'teleport' } }");
        let err = lua_float_anchor(&opts, "ctx").unwrap_err().to_string();
        assert!(
            err.contains("teleport"),
            "error must name the offending `type` value: {err}"
        );
    }

    #[test]
    fn spec_applies_focusable_border_bg_overrides_over_the_defaults() {
        let lua = Lua::new();
        let opts = float_opts(
            &lua,
            "return { anchor = { type = 'cursor' }, focusable = true, border = false, \
             bg = false }",
        );
        let spec = lua_float_spec(&opts, "ctx").unwrap();
        assert!(spec.focusable);
        assert!(!spec.border);
        assert!(!spec.bg);
    }

    #[test]
    fn spec_keeps_documented_defaults_when_overrides_are_omitted() {
        let lua = Lua::new();
        let opts = float_opts(&lua, "return { anchor = { type = 'cursor' } }");
        let spec = lua_float_spec(&opts, "ctx").unwrap();
        assert!(!spec.focusable);
        assert!(spec.border);
        assert!(spec.bg);
    }
}
