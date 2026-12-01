-- Fixture extension for `tests/test_extension_harness.rs`: a minimal v3
-- `vimcode.ui.open(tree, {placement = ...})` panel holding a counter,
-- exercising the v3 widget-tree API end to end (`ui.widget`, `vimcode.ui.
-- open`, and the returned view handle's `update`). `:ViewDemoIncrement`
-- drives the counter through a command rather than a click on the
-- placed widget itself — vimcode's engine does not yet route clicks
-- into a `vimcode.ui.open`-placed widget's own fields.

local INK = { r = 220, g = 220, b = 220, a = 255 }
local PAPER = { r = 0, g = 0, b = 0, a = 0 }

local count = 0
local view = nil

local function bar()
    return ui.widget("status_bar", {
        id = "view_demo:bar",
        left_segments = {
            { text = "Counter", fg = INK, bg = PAPER },
            { text = "Count: " .. tostring(count), fg = INK, bg = PAPER },
        },
        right_segments = { { text = "Increment", fg = INK, bg = PAPER } },
    })
end

vimcode.command("ViewDemoOpen", function()
    view = vimcode.ui.open(bar(), { placement = "tab" })
end)

vimcode.command("ViewDemoIncrement", function()
    count = count + 1
    if view ~= nil then
        view:update(bar())
    end
end)
