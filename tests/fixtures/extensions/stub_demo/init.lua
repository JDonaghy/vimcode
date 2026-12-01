-- Fixture extension for `tests/test_extension_harness.rs`: wraps a
-- `kubectl`-shaped CLI the way the real k8s/sql-tool extensions do, so a
-- spec can prove the wrapping logic without the real tool installed —
-- `t.stub_command("kubectl", ...)` puts a fake one on `PATH` first.
-- Displays the stubbed output through the v3 `ui.widget`/`vimcode.ui.
-- open` placement API rather than a registered View.

local output = ""
local view = nil

local function tree()
    local lines = {}
    for line in (output .. "\n"):gmatch("(.-)\n") do
        lines[#lines + 1] = { spans = { { text = line } } }
    end
    return ui.widget("text_display", {
        id = "stub_demo:output",
        lines = lines,
        title = { spans = { { text = "kubectl get pods" } } },
    })
end

vimcode.command("StubDemoFetch", function()
    vimcode.loop.spawn("kubectl", { "get", "pods" }, {
        on_stdout = function(chunk)
            output = output .. chunk
        end,
        on_exit = function(code, signal)
            if view == nil then
                view = vimcode.ui.open(tree(), { placement = "tab" })
            else
                view:update(tree())
            end
        end,
    })
end)
