-- UI v3 Demo — the worked example EXTENSIONS.md's View API section walks
-- through. One small extension, four pieces of the v3 `vimcode.ui.*` API:
--
--   * Placement      `vimcode.ui.open(tree, {placement = "tab", ...})`
--                     puts a `ui.widget` on screen. See `:UiV3DemoOpen`.
--   * Allow-list      this manifest's `[ui] kinds = ["form"]` is the only
--                     kind these scripts may build. `:UiV3DemoTryDeniedKind`
--                     (wired to the form's own "Try Denied Kind" button)
--                     proves an undeclared kind ("switch") is refused with
--                     a Lua error naming it, not silently allowed or
--                     silently ignored.
--   * Lifecycle       the returned view handle's `update`/`close`: typing
--                     a name and activating "Say Hello" re-renders the
--                     same tab in place via `view:update(tree)`; the
--                     form's own "Close" button closes its own view via
--                     `view:close()`; `vimcode.ui.close_view(name)` closes
--                     the same view addressed by name instead, for a
--                     caller that only kept the name around (`:UiV3DemoClose`).
--   * Event callback  `handle:on("Form", ...)` reacts to the widget's own
--                     events (`TextInputChanged`, `ButtonClicked`) and is
--                     what drives every one of the three behaviours above.
--
-- `tests/basic_spec.lua` drives this extension through `vimcode
-- --test-extension` end to end.

local view = nil
local name = ""
local greeting = ""
local denied_result = ""

local function styled(text)
    return { spans = { { text = text } } }
end

-- One `FormField`: `kind` is either a bare string (a unit `FieldKind`,
-- e.g. `"Label"`) or a single-key table naming a struct/tuple `FieldKind`.
local function field(id, label, kind)
    return { id = id, label = styled(label), kind = kind }
end

-- A single-item `ButtonRow` — the only `FieldKind` with keyboard
-- activation (Enter/Space) for a standalone action button; see
-- contrib/extensions/rest-client/rest_client.lua's `button_field` for
-- the same pattern and why.
local function button_field(id, label)
    return {
        id = id,
        label = styled(""),
        kind = { ButtonRow = { buttons = { { id = id, label = label } } } },
    }
end

-- Deliberately builds an undeclared `ui.widget` kind ("switch" is not in
-- this manifest's `[ui] kinds`) to prove the sandbox allow-list actually
-- refuses it, rather than just asserting the manifest field exists.
-- Reports a short kind=/section= summary rather than the raw Lua error
-- text verbatim: the `ReadOnly` field below paints at a fixed width, so a
-- long error message would be truncated on screen before the part that
-- matters (whether it named the kind and the `[ui]` section) is visible.
local function try_denied_kind()
    local ok, err = pcall(function()
        return ui.widget("switch", { id = "ui_v3_demo:denied_switch", value = false })
    end)
    if ok then
        return "allowed (unexpected)"
    end
    local text = tostring(err)
    local names_kind = text:find("switch", 1, true) ~= nil
    local names_section = text:find("[ui]", 1, true) ~= nil
    return "denied kind=" .. tostring(names_kind) .. " section=" .. tostring(names_section)
end

local render, handle_form_event

handle_form_event = function(payload)
    local event = payload[2]
    if event == nil then
        return
    end
    if event.TextInputChanged ~= nil and event.TextInputChanged.id == "name" then
        name = event.TextInputChanged.value
    elseif event.ButtonClicked ~= nil and event.ButtonClicked.id == "greet" then
        greeting = (name ~= "" and ("Hello, " .. name .. "!") or "Hello, stranger!")
    elseif event.ButtonClicked ~= nil and event.ButtonClicked.id == "try_denied" then
        denied_result = try_denied_kind()
    elseif event.ButtonClicked ~= nil and event.ButtonClicked.id == "close" then
        if view ~= nil then
            view:close()
        end
        return
    else
        return
    end
    -- Explicit lifecycle repaint: re-renders the widget and re-points the
    -- already-open view at it via `view:update(tree)` — the method
    -- EXTENSIONS.md documents for "after a mutation some hosts may not
    -- auto-repaint without one". This must run after *every* branch above,
    -- including a keystroke: `ui.widget`'s props (here, `name`) are what a
    -- fresh keystroke's widget state is rebuilt from, so skipping this
    -- after `TextInputChanged` would make each new character start from
    -- the stale `value` instead of what was already typed.
    if view ~= nil then
        view:update(render())
    end
end

render = function()
    local w = ui.widget("form", {
        id = "ui_v3_demo:form",
        fields = {
            field("hdr", "UI v3 Demo", "Label"),
            field("name", "Name", { TextInput = { value = name, placeholder = "your name" } }),
            button_field("greet", "Say Hello"),
            field("greeting", "Greeting", { ReadOnly = { value = styled(greeting) } }),
            button_field("try_denied", "Try Denied Kind"),
            field("denied_result", "Denied Kind Result", { ReadOnly = { value = styled(denied_result) } }),
            button_field("close", "Close This View"),
        },
    })
    w:on("Form", handle_form_event)
    return w
end

vimcode.command("UiV3DemoOpen", function()
    view = vimcode.ui.open(render(), { placement = "tab", title = "UI v3 Demo" })
end)

-- Closes the same view `vimcode.ui.open` returned, addressed by its
-- `.name` rather than the handle itself — for a caller (e.g. a different
-- command) that only kept the name around.
vimcode.command("UiV3DemoClose", function()
    if view ~= nil then
        vimcode.ui.close_view(view.name)
    end
end)

vimcode.command("UiV3DemoTryDeniedKind", function()
    denied_result = try_denied_kind()
    vimcode.message(denied_result)
end)
