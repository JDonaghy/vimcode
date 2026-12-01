-- This extension's manifest declares `[ui] kinds = ["switch"]` and
-- `services = ["http"]`. The declared `ui.widget` kind must work; the
-- undeclared service (`"process"`, for `vimcode.loop.spawn` — not in the
-- explicit `services` list) must still be denied, with a Lua error
-- naming it, even though an extension with no `[ui]` section at all
-- would have gotten it for free (`ui_sandbox_default`'s own spec) —
-- declaring `services` explicitly opts out of that default.

t.command(":TryWidget")
assert(t.contains("widget: allowed"), "a declared ui.widget kind must work")

t.command(":TrySpawn")
assert(
    t.contains("spawn: denied service=true section=true"),
    "a host service outside an explicitly declared [ui] services list must be denied, naming the service"
)
