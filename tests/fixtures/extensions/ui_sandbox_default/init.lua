-- Fixture extension for `tests/test_extension_harness.rs`: this manifest
-- has no `[ui]` section at all, so it exercises the v3 UI sandbox's
-- default allow-list (`crate::core::extensions::UiConfig`) through the
-- real `Engine::plugin_init` load path rather than a direct
-- `PluginManager::load_extension_dir` call. `vimcode.loop.spawn` (a host
-- service that predates the sandbox) must stay allowed by the default;
-- `ui.widget` (a kind nothing declared) must be denied.

vimcode.command("TrySpawn", function()
    local ok, err = pcall(function()
        vimcode.loop.spawn("fakecmd", {}, {})
    end)
    if ok then
        vimcode.message("spawn: allowed")
    else
        local names_service = tostring(err):find("process", 1, true) ~= nil
        vimcode.message("spawn: denied service=" .. tostring(names_service))
    end
end)

vimcode.command("TryWidget", function()
    local ok, err = pcall(function()
        ui.widget("switch", { id = "sw:1", value = false })
    end)
    if ok then
        vimcode.message("widget: allowed")
    else
        local names_kind = tostring(err):find("switch", 1, true) ~= nil
        local names_section = tostring(err):find("%[ui%]") ~= nil
        vimcode.message(
            "widget: denied kind=" .. tostring(names_kind) .. " section=" .. tostring(names_section)
        )
    end
end)
