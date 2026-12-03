-- Drives the `ui_widget_key_demo` fixture's form through real Tab and
-- Enter keystrokes (`t.keys`, straight into `Engine::feed_keys`, the
-- same entry point `vimcode.feedkeys` uses) and asserts the resulting
-- `FormEvent::ToggleChanged` was actually delivered back to Lua and
-- painted — proof the key reached the widget's own `DynWidget::handle`
-- through `Engine::handle_plugin_view_key`'s `"widget"` arm, not just
-- that some engine state changed.

t.command(":OpenWidgetKeyDemo")

-- The first Tab has nothing focused yet, so it lands on the first field
-- ("first"); Enter then toggles it.
t.keys("<Tab>")
t.keys("<CR>")
assert(
    t.contains("toggled: first=true"),
    "expected Tab to focus the form's first field and Enter to toggle it"
)

-- A second Tab must move focus on to the second field, not re-toggle
-- the first one again.
t.keys("<Tab>")
t.keys("<CR>")
assert(
    t.contains("toggled: second=true"),
    "expected a second Tab to move focus to the form's second field and Enter to toggle it"
)
