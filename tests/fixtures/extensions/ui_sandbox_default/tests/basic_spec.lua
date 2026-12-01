-- No `[ui]` section is declared in this extension's manifest. A host
-- service that predates the v3 UI sandbox (`vimcode.loop.spawn`) must
-- stay allowed under that default, while an undeclared `ui.widget` kind
-- must be denied with a Lua error naming it — both proved through the
-- real `Engine::plugin_init` load path (`vimcode --test-extension`), not
-- a direct `PluginManager` call.

t.stub_command("fakecmd", "fixtures/fake_cmd.lua")

t.command(":TrySpawn")
assert(
    t.contains("spawn: allowed"),
    "a host service that predates the sandbox must stay allowed with no [ui] section"
)

t.command(":TryWidget")
assert(
    t.contains("widget: denied kind=true section=true"),
    "an undeclared ui.widget kind must raise a Lua error naming the kind and the [ui] section"
)
