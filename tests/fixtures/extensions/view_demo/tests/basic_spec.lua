-- Drives the `view_demo` fixture's v3 `vimcode.ui.open` placement: opens
-- it, checks the rendered screen, and asserts the counter's painted text
-- changes after `:ViewDemoIncrement` — a real before/after repaint, not
-- a tautology. Also exercises `t.keys`, `t.screen` and `t.cell`, which
-- `t.command`/`t.contains` alone never touch.

t.keys("<Esc>")
t.command(":ViewDemoOpen")

assert(t.contains("Counter"), "expected the 'Counter' label to be painted")
assert(t.contains("Increment"), "expected the 'Increment' label to be painted")

local screen = t.screen()
assert(type(screen) == "string", "t.screen() should return the rendered frame as a string")
assert(screen:find("Counter") ~= nil, "t.screen() should include the painted header")

local corner = t.cell(0, 0)
assert(corner ~= nil, "t.cell(0, 0) should return a painted cell table")
assert(type(corner.char) == "string", "t.cell(...).char should be a one-character string")

assert(t.contains("Count: 0"), "expected the counter to start at 0")

t.command(":ViewDemoIncrement")

-- A unique label, not the bare digit "1" the gutter already paints on
-- every frame regardless of the command — this is real evidence the
-- command caused a repaint, not a tautology that was already true
-- beforehand.
assert(
    t.contains("Count: 1"),
    "expected the incremented count to be painted on screen after :ViewDemoIncrement"
)
assert(not t.contains("Count: 0"), "expected the stale count to be gone after the update repaint")
