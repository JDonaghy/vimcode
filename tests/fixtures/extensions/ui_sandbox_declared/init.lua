-- Fixture extension for `tests/test_extension_harness.rs`: this manifest
-- declares an explicit `[ui]` section (`kinds = ["switch"]`, `services =
-- ["http"]`). A declared `ui.widget` kind must work; declaring `services`
-- explicitly switches off the "every host service allowed" default this
-- extension's `[ui]` section would otherwise get, so a service not in
-- that explicit list (`"process"`, for `vimcode.loop.spawn`) must still
-- be denied.

vimcode.command("TryWidget", function()
    local ok, err = pcall(function()
        ui.widget("switch", { id = "sw:1", value = false })
    end)
    if ok then
        vimcode.message("widget: allowed")
    else
        vimcode.message("widget: denied " .. tostring(err))
    end
end)

vimcode.command("TrySpawn", function()
    local ok, err = pcall(function()
        vimcode.loop.spawn("fakecmd", {}, {})
    end)
    if ok then
        vimcode.message("spawn: allowed")
    else
        local names_service = tostring(err):find("process", 1, true) ~= nil
        local names_section = tostring(err):find("%[ui%]") ~= nil
        vimcode.message(
            "spawn: denied service=" .. tostring(names_service) .. " section=" .. tostring(names_section)
        )
    end
end)
