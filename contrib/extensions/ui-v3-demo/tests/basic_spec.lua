-- Drives the UI v3 Demo extension (EXTENSIONS.md's worked example) through
-- `vimcode --test-extension`: placement, the [ui] allow-list, lifecycle
-- (update/close) and the event callback that drives all three -- each
-- asserted on real painted output, never on internal state.

t.command(":UiV3DemoOpen")
assert(t.contains("UI v3 Demo"), "expected the placed form's header to be painted")
assert(not t.contains("Hello, Ada!"), "no greeting should be painted before Say Hello is activated")

-- Tab order (non-interactive rows -- the Label and the two ReadOnly
-- fields -- are skipped): name, greet, try_denied, close. Nothing is
-- focused on a freshly opened view, so the first Tab lands on "name".
t.keys("<Tab>")
t.keys("Ada")
t.keys("<Tab>")
t.keys("<CR>")
assert(
    t.contains("Hello, Ada!"),
    "expected the event callback to set the greeting and view:update to repaint it"
)

-- From "greet" (activating a button does not move focus): one Tab
-- reaches "try_denied".
t.keys("<Tab>")
t.keys("<CR>")
assert(
    t.contains("denied kind=true section=true"),
    "expected the undeclared 'switch' kind to be refused by the [ui] allow-list, " ..
    "with the Lua error naming both the kind and the manifest's [ui] section"
)

t.command(":UiV3DemoClose")
assert(not t.contains("UI v3 Demo"), "expected vimcode.ui.close_view(name) to remove the tab's content")

t.command(":UiV3DemoOpen")
assert(t.contains("UI v3 Demo"), "expected reopening to place a fresh view")
assert(
    t.contains("Hello, Ada!"),
    "module state (the typed name and greeting) persists across opens even though vimcode.ui.open mints a fresh view name each time"
)

-- From "try_denied" (where the widget's own focus state was left,
-- unaffected by closing/reopening the view that merely hosts it): one
-- Tab reaches "close", activated with Enter -- the form's own button
-- closing its own view via view:close().
t.keys("<Tab>")
t.keys("<CR>")
assert(not t.contains("UI v3 Demo"), "expected the form's own Close button to close its view via view:close()")
