-- Fixture extension for `tests/test_extension_harness.rs`: exercises the
-- v3 `vimcode.ui.open(tree, {placement = ...})` API through all four
-- placements it wires into vimcode's existing host surfaces (panel/dock,
-- tab, split, float). Each `:Open*` command places a `status_bar` widget
-- (built via `ui.widget`, the v3 API) whose segment text names the
-- placement, so a passing spec proves real painted content rather than
-- just structural state. `:UpdateTab`/`:CloseTab` exercise the returned
-- view handle's `update`/`close` methods.

local INK = { r = 220, g = 220, b = 220, a = 255 }
local PAPER = { r = 0, g = 0, b = 0, a = 0 }

local function bar(id, text)
    return ui.widget("status_bar", {
        id = id,
        left_segments = { { text = text, fg = INK, bg = PAPER } },
        right_segments = { { text = "x", fg = INK, bg = PAPER } },
    })
end

local views = {}

vimcode.command("OpenTab", function()
    views.tab = vimcode.ui.open(bar("bar:tab", "Tab Placed"), { placement = "tab" })
end)

vimcode.command("OpenPanel", function()
    views.panel = vimcode.ui.open(bar("bar:panel", "Panel Placed"), { placement = "panel" })
end)

vimcode.command("OpenSplit", function()
    views.split = vimcode.ui.open(bar("bar:split", "Split Placed"), { placement = "split" })
end)

vimcode.command("OpenFloat", function()
    views.float = vimcode.ui.open(bar("bar:float", "Float Placed"), {
        placement = "float",
        anchor = { type = "cell", row = 2, col = 2 },
    })
end)

vimcode.command("UpdateTab", function()
    views.tab:update(bar("bar:tab2", "Tab Updated"))
end)

vimcode.command("CloseTab", function()
    views.tab:close()
end)
