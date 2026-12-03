-- Fixture extension for `tests/test_extension_harness.rs`: exercises
-- keyboard routing into a `ViewBody::Widget` view (a `vimcode.ui.open`
-- placement, the v3 API) — `Engine::handle_plugin_view_key`'s `"widget"`
-- arm, wired in `render::handle_plugin_view_widget_key`.
--
-- Places a `form` with two `Toggle` fields via `ui.open(..., {placement
-- = "tab"})`, then registers a `handle:on("Form", ...)` callback that
-- reports every `FormEvent::ToggleChanged` through `vimcode.message` —
-- the only way this harness can observe a key the widget's own
-- `DynWidget::handle` claimed, since the widget itself paints no text
-- naming its state.

local function toggle_field(id, text)
    return {
        id = id,
        label = { spans = { { text = text } } },
        kind = { Toggle = { value = false } },
    }
end

local form = ui.widget("form", {
    id = "widget_key_demo:form",
    fields = { toggle_field("first", "First"), toggle_field("second", "Second") },
})

form:on("Form", function(payload)
    local event = payload[2]
    if event ~= nil and event.ToggleChanged ~= nil then
        local changed = event.ToggleChanged
        vimcode.message("toggled: " .. changed.id .. "=" .. tostring(changed.value))
    end
end)

vimcode.command("OpenWidgetKeyDemo", function()
    vimcode.ui.open(form, { placement = "tab" })
end)
