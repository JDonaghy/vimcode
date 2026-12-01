-- Drives the `ui_open_demo` fixture's four `vimcode.ui.open` placements
-- and asserts each one's widget is actually painted, then exercises the
-- returned view handle's `update`/`close`. The float (an overlay that,
-- once open, paints on every later frame regardless of what else is
-- being asserted) is opened last, so it can never cover the tab/split
-- content the earlier assertions depend on.

t.command(":OpenTab")
assert(t.contains("Tab Placed"), "expected the tab-placed widget's text to be painted")

t.command(":OpenPanel")
assert(t.contains("Panel Placed"), "expected the panel-placed widget's text to be painted")

t.command(":OpenSplit")
assert(t.contains("Split Placed"), "expected the split-placed widget's text to be painted")
assert(t.contains("Tab Placed"), "the tab's own pane should still be painted alongside the split")

t.command(":UpdateTab")
assert(t.contains("Tab Updated"), "expected view:update(tree) to repaint the tab with new content")
assert(not t.contains("Tab Placed"), "expected the tab's old content to be gone after update")

t.command(":CloseTab")
assert(not t.contains("Tab Updated"), "expected view:close() to remove the tab's content")

t.command(":OpenFloat")
assert(t.contains("Float Placed"), "expected the float-placed widget's text to be painted")
