# Vim-behaviour corpus: fixture format

This directory holds the engine-neutral Vim-conformance corpus — one TOML
file per area (`op.toml`, `vis.toml`, `word.toml`, …), each holding a list of
fixtures. The format is shared with the VS Code-mode corpus
(`JDonaghy/quadraui#3266`), decided 2026-12-08, so both corpora can be driven
by the same kind of runner and the same mental model of "position".

## Where the fixtures come from

Except for `nvim.toml` (below), the `*.toml` files are **generated — do
not edit them by hand**. Each one is
a `CATEGORIES` entry of `tests/nvim_conformance.rs` (its single-buffer
`CASES_*` arrays), run through the Neovim-backed `vim_driver::Nvim` driver,
with Neovim's end state recorded as `expect`. Regenerate after adding or
changing a case there:

```sh
VIM_CORPUS_EXPORT=1 cargo test --no-default-features --test nvim_conformance \
  export_vim_corpus -- --ignored --nocapture
```

The export is deterministic: re-running it on an unchanged corpus produces
no diff. Set `VIM_CORPUS_EXPORT` to a directory instead of `1` to write
somewhere else (e.g. to diff against the committed files). Every exported
`setup` starts with the option preamble the oracle harness applies to both
sides (`shiftwidth=4`, `expandtab`, `tabstop=4`, `wrap`), so a fixture alone
pins it. Registers are not exported (the oracle harness does not compare
them today), so no generated `expect` carries `regs`.

### The one hand-authored file: `nvim.toml`

`nvim.toml` is the exception: it is **not** exported, and is edited by
hand. It holds the single-buffer "keys → buffer + cursor" rows mined from
Neovim's own test suite (`test_normal.vim`, `test_textobjects.vim`, …),
each with an expectation checked against Neovim. Its `setup` is empty, so
it runs at vimcode's plain defaults rather than the oracle preamble.
`export_vim_corpus` writes only its `CATEGORIES` files and never touches
it. Its labels are `nvim:<name>`.

## Running the corpus

`tests/vim_corpus.rs` loads every `*.toml` here and runs each fixture
through two drivers, each no `nvim` needed: `Builtin` (vimcode's own
`Engine`) and `Quadraui` (`quadraui_vim::VimEngine` driving that same
`Engine` through `src/core/vim_bridge.rs` — see that module's doc comment),
comparing lines, selections and mode against `expect`. Cases a driver does
not yet match are listed per area in `known_deviations/<driver>/<area>.txt`
(`builtin` or `quadraui`), one label per line (`#` comments). The gate is
bidirectional, per driver: an unlisted failure is a regression, and a listed
label that starts passing must be deleted from its file.

## Positions are 0-based char columns

Every position in a fixture is `{ line, col }`, both **0-based**. `line` is
a line index. `col` counts **`char`s** (Unicode scalar values) — *never*
bytes, and never a display/virtual column (tab stops, double-width CJK
glyphs, etc. do not affect it). This is `quadraui_text::Pos`'s own
convention, and this format exists so the engine-neutral corpus can map
straight onto it.

This is a deliberate break from `tests/nvim_conformance.rs`'s existing
harness, whose `cursor_line_1`/`cursor_col_1` are 1-indexed (Vim's own
convention, and Neovim's `nvim_win_set_cursor`). Do not mix the two: a
fixture under this directory is always 0-based/char; `run_in_vimcode`'s
1-based args stay 1-based.

### The byte→char rule, for the nvim side

Neovim's own APIs (`nvim_win_set_cursor`, `nvim_buf_get_mark`, the `'<`/`'>`
marks `nvim_input` leaves behind for `gv`) report columns as **byte**
offsets into the line, not char counts. A line with any multi-byte UTF-8
character (accented Latin, CJK, emoji, …) will disagree between Neovim's
byte column and this format's char column from that character onward.

The Neovim-backed `Nvim` driver converts at its own edge: take the
line's text up to Neovim's reported byte offset and count the `char`s in
that prefix (`line[..byte_offset].chars().count()` in Rust terms) to get
this format's `col`. Converting the other direction (char → byte) for
sending a position *into* Neovim is the same operation inverted: take the
first `col` chars of the line and measure their UTF-8 byte length. Getting
this backwards silently misplaces every selection on any fixture whose line
contains a multi-byte character. `tests/common/vim_driver.rs`'s self-tests
round-trip multi-byte lines through both `Builtin` and `Nvim` to catch
exactly that.

## Fixture shape

```toml
[[case]]
label = "visual: v3l selects three chars"
lines = ["café 日本語 end"]
keys = "v3l"
setup = ""                      # optional; see "setup" below

[[case.selections]]             # the starting selection(s)
anchor = { line = 0, col = 3 }
head   = { line = 0, col = 3 }  # anchor == head: a plain cursor, no open Visual range

[case.expect]
lines = ["café 日本語 end"]      # unchanged — v3l only selects, it doesn't edit
mode = "visual"

[[case.expect.selections]]
anchor = { line = 0, col = 3 }  # fixed — where `v` was pressed
head   = { line = 0, col = 6 }  # moved three chars right by `3l`
```

- **`label`** — a short, stable, human-readable name for the case. Shows up
  in failure output; grep-able.
- **`lines`** — the initial buffer content, one string per line. No trailing
  newline bookkeeping: a one-line buffer is `["foo"]`, not `["foo", ""]`.
- **`selections`** — a list of `{ anchor, head }` positions describing the
  starting cursor/selection state. Today this is always exactly one entry.
  A plain cursor is `anchor == head`; starting mid-Visual-selection sets a
  real, distinct `anchor`. There is no separate initial-`mode` field: a
  `head` distinct from its `anchor` starts the case in **char-wise** Visual
  mode. Write `keys` from Normal mode instead (e.g. `"V3j"`, `"<C-v>3l"`)
  when a fixture needs to start in `VisualLine`/`VisualBlock` specifically,
  or needs Normal-mode `setup` to run before entering Visual at all.
- **`keys`** — the key sequence to send, in Vim notation: literal
  characters, `<Esc>`, `<CR>`/`<Enter>`, `<BS>`, `<Tab>`, `<Del>`/`<Delete>`,
  the four arrows, `<Home>`/`<End>`, and `<C-x>` for any Ctrl-chord. This is
  the same grammar `tests/nvim_conformance.rs`'s cases already use.
- **`setup`** — optional. One statement per line, from the narrow Lua subset
  `tests/common/vim_driver.rs`'s `apply_setup` understands:
  `vim.o.<name>=<value>` (long or short option name), `vim.g.mapleader =
  '...'`, and `vim.keymap.set('mode', 'lhs', 'rhs' [, {remap = true}])`. No
  Lua interpreter is involved on the vimcode side; an option this subset
  doesn't recognise is a hard parse error, not a silent no-op — see
  `apply_setup`'s own doc comment for why. Leave unset (or `""`) to run at
  vimcode's plain defaults.
- **`expect`** — what the case asserts after `keys` runs:
  - **`lines`** — required; the buffer's lines after `keys`.
  - **`selections`** — required; same shape as the top-level `selections`.
  - **`mode`** — required; one of `"normal"`, `"insert"`, `"replace"`,
    `"command"`, `"search"`, `"visual"`, `"visual_line"`, `"visual_block"`
    (`tests/common/vim_driver.rs`'s `mode_name`). Lowercase and spelled out
    rather than Neovim's own short codes (`"n"`, `"v"`, `"V"`, `CTRL-V`),
    since this format is shared with the engine-neutral VS Code-mode corpus
    and makes no attempt to mirror `nvim_get_mode()`.
  - **`regs`** — optional; a table of register name → `{ text, type }`
    (`type` one of `"charwise"`, `"linewise"`, `"blockwise"`). Omit entirely
    to assert nothing about registers; a case that sets `regs` only
    constrains the registers it names, not every register vimcode happens
    to hold.
  - **`effects`** — optional; reserved for side-effect assertions that
    aren't buffer/selection/mode/register state (e.g. a status message, a
    mark). Not yet given a concrete shape: `tests/vim_corpus.rs` parses it
    but asserts nothing about it.

## The `VimDriver` trait

`tests/common/vim_driver.rs` defines:

```rust
pub trait VimDriver {
    fn from_fixture(fixture: &Fixture) -> Self;
    fn feed_keys(&mut self, keys: &str);
    fn lines(&self) -> Vec<String>;
    fn selections(&self) -> Vec<Selection>;
    fn mode(&self) -> String;
    fn regs(&self) -> HashMap<char, (String, RegType)>;
}
```

An engine-neutral way to build a driver from a `Fixture`, feed it keys, and
read back the state `expect` asserts on. `Builtin` runs the fixture through
vimcode's own `Engine`; `Quadraui` runs it through `quadraui_vim::VimEngine`
driving that same `Engine` (`src/core/vim_bridge.rs`); `Nvim` runs it
through a real `nvim --embed` (what the exporter uses to record `expect`).
All three drivers present the same 80-column, 22-line window, so
screen-relative keys mean the same thing on any of them.

## Shadow mode (`vim_engine = "shadow"`)

`tests/vim_differential.rs` runs every fixture with the built-in engine
authoritative and `quadraui_vim` shadowing it key by key
(`src/core/vim_bridge.rs`). It asserts the shadow never changes the
built-in result, and that every fixture whose keys make the two engines
differ is listed in `known_deviations/shadow/<area>.txt` (bidirectional, like
the per-driver lists above). `VIM_SHADOW_VERBOSE=1` prints each difference.

### Turning a shadow log entry into a fixture

With `vim_engine = "shadow"` set, differences are appended as JSON lines to
`<data dir>/vim_shadow/differences.jsonl` (Linux:
`~/.local/share/vimcode/vim_shadow/`). They contain buffer text and stay
local. `:VimShadowReport` summarises them by key. For an entry:

1. `before.lines` becomes the case's `lines`; `before.cursor` (and
   `before.anchor` in a Visual mode) its `selections`. If `before.mode` isn't
   `normal`, start from Normal and prefix `keys` with whatever enters it.
2. The last key of `key_seq_tail` is the one that differed; put it in
   `keys`, with as much of the preceding tail as it depends on (a pending
   operator, count or register).
3. Record `expect` from Neovim (`export_vim_corpus`, or by hand) — never
   from `builtin_after`/`crate_after`, which are only what each engine did.
4. Add it to the matching `<area>.toml`, then list the label under whichever
   driver is wrong (`quadraui/` plus `shadow/` and a quadraui issue for the
   shared engine; `builtin/` for vimcode).
