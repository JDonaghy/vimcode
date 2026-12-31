# Vim Compatibility Index

Systematic checklist of Vim commands mapped against `vim-index.txt`. Each command is marked:
- **Status**: ✅ implemented | ⚠️ partial | ❌ not implemented | N/A not applicable
- **Notes**: VimCode-specific behavior or equivalent

> **VimCode does not implement VimScript.** Extension and scripting is handled via the built-in Lua 5.4 plugin system. The goal is full Vim *keybinding* and *editing* compatibility, not a VimScript runtime. Commands that only make sense in the context of VimScript (`:let`, `:if`, `:function`, `:autocmd`, `:source`, `:execute`, `:call`, etc.) are marked N/A.

See [README.md](README.md) for full feature documentation.

---

## Insert Mode

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `<Esc>` | End insert mode, back to Normal | ✅ | Also collapses multi-cursors |
| `<CR>` | Insert newline | ✅ | Auto-indent when `autoindent` enabled |
| `<BS>` | Delete character before cursor | ✅ | Joins lines at col 0; multi-cursor |
| `<Del>` | Delete character under cursor | ✅ | Multi-cursor support |
| `<Tab>` | Insert tab or spaces | ✅ | Respects `expandtab`/`tabstop`; also accepts completion/ghost text |
| `<Up>/<Down>/<Left>/<Right>` | Cursor movement | ✅ | |
| `<Home>/<End>` | Line start/end | ✅ | |
| `CTRL-H` | Delete character before cursor | ⚠️ | Terminal maps to `<BS>` |
| `CTRL-W` | Delete word before cursor | ✅ | |
| `CTRL-U` | Delete to start of line | ✅ | |
| `CTRL-T` | Indent current line by shiftwidth | ✅ | |
| `CTRL-D` | Dedent current line by shiftwidth | ✅ | |
| `CTRL-R {reg}` | Insert contents of register | ✅ | Two-key sequence |
| `CTRL-N` | Next completion match | ✅ | Auto-popup + manual completion |
| `CTRL-P` | Previous completion match | ✅ | Auto-popup + manual completion |
| `CTRL-O` | Execute one Normal command | ✅ | Auto-returns to Insert after one command |
| `CTRL-E` | Insert character below cursor | ✅ | |
| `CTRL-Y` | Insert character above cursor | ✅ | |
| `CTRL-A` | Insert previously inserted text | ✅ | |
| `CTRL-@` | Insert prev text and stop insert | ✅ | |
| `CTRL-V {char}` | Insert literal character | ✅ | Tab, Return also handled |
| `CTRL-K {c1}{c2}` | Enter digraph | ✅ | Curated builtin table (#1160) + `:digraph` user entries |
| `CTRL-X CTRL-N/CTRL-P` | Keyword completion (current buffer) | ✅ | #1160 |
| `CTRL-X CTRL-L` | Whole-line completion | ✅ | #1160 |
| `CTRL-X CTRL-F` | Filename completion | ✅ | #1160 |
| `CTRL-X CTRL-K` | Dictionary completion | ✅ | Against bundled `dictionaries/en_US.dic` (#1160) |
| `CTRL-X CTRL-S` | Spelling-suggestion completion | ✅ | Requires `'spell'` (#1160) |
| `CTRL-X CTRL-O` | Omni completion | ⚠️ | Delegates to the same manual completion trigger (buffer words + LSP) — no separate omnifunc source (#1160) |
| `CTRL-X CTRL-E/CTRL-Y` | Scroll window | ✅ | #1160 |
| `CTRL-X CTRL-T` | Thesaurus completion | ❌ | No `'thesaurus'` file bundled or configurable (#1160) |
| `CTRL-X CTRL-]` | Tag completion | ❌ | No ctags/tag-jump subsystem (#1160) |
| `CTRL-X CTRL-I` | Included-file completion | ❌ | No include-path resolution (#1160) |
| `CTRL-X CTRL-V` | Command-line completion | ❌ | Not implemented (#1160) |
| `CTRL-]` | Trigger abbreviation | ❌ | Abbreviation expansion exists (`:iabbrev`, #1152) but not this explicit trigger key |
| `CTRL-Z` | Suspend (or literal insert, `'insertmode'`) | ❌ | Not implemented |
| `CTRL-G u` | Break undo sequence | ✅ | |
| `CTRL-G j/k` | Move cursor down/up | ✅ | |

**Insert mode: 29/37 (78%)**

---

## Normal Mode — Movement

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `h` | Left | ✅ | Count supported |
| `j` | Down | ✅ | Count supported |
| `k` | Up | ✅ | Count supported |
| `l` | Right | ✅ | Count supported |
| `w` | Word forward | ✅ | |
| `b` | Word backward | ✅ | |
| `e` | End of word | ✅ | |
| `ge` | End of previous word | ✅ | |
| `W` | WORD forward | ✅ | |
| `B` | WORD backward | ✅ | |
| `E` | End of WORD | ✅ | |
| `gE` | End of previous WORD | ✅ | |
| `0` | Line start | ✅ | |
| `^` | First non-blank | ✅ | |
| `$` | Line end | ✅ | |
| `g_` | Last non-blank | ✅ | |
| `g0` | Start of screen line | ✅ | Wrap mode |
| `gm` | Middle of screen line | ✅ | |
| `gM` | Middle of text line | ✅ | |
| `f{char}` | Find char forward | ✅ | |
| `F{char}` | Find char backward | ✅ | |
| `t{char}` | Till char forward | ✅ | |
| `T{char}` | Till char backward | ✅ | |
| `;` | Repeat last f/t/F/T | ✅ | |
| `,` | Repeat last f/t/F/T reversed | ✅ | |
| `gg` | Go to first line | ✅ | `{N}gg` goes to line N |
| `G` | Go to last line | ✅ | `{N}G` goes to line N |
| `{` | Paragraph backward | ✅ | |
| `}` | Paragraph forward | ✅ | |
| `(` | Sentence backward | ✅ | |
| `)` | Sentence forward | ✅ | |
| `H` | Screen top | ✅ | |
| `M` | Screen middle | ✅ | |
| `L` | Screen bottom | ✅ | |
| `%` | Matching bracket | ✅ | Forward search when not on bracket |
| `+` | First char N lines down | ✅ | |
| `-` | First char N lines up | ✅ | |
| `_` | First char N-1 lines down | ✅ | |
| `\|` | Go to column N | ✅ | |
| `N%` | Go to N% of file | ✅ | |
| `gj` | Down screen line | ✅ | Wrap mode |
| `gk` | Up screen line | ✅ | Wrap mode |
| `CTRL-D` | Half-page down | ✅ | |
| `CTRL-U` | Half-page up | ✅ | |
| `CTRL-F` | Page down | ✅ | |
| `CTRL-B` | Page up | ✅ | |
| `CTRL-E` | Scroll down one line | ✅ | |
| `CTRL-Y` | Scroll up one line | ✅ | |

**Movement: 48/48 (100%)**

---

## Normal Mode — Editing

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `i` | Insert before cursor | ✅ | |
| `I` | Insert at first non-blank | ✅ | |
| `a` | Append after cursor | ✅ | |
| `A` | Append at end of line | ✅ | |
| `o` | Open line below | ✅ | Auto-indent |
| `O` | Open line above | ✅ | Auto-indent |
| `x` | Delete char under cursor | ✅ | Count supported |
| `X` | Delete char before cursor | ✅ | |
| `d{motion}` | Delete | ✅ | All motions supported |
| `dd` | Delete line(s) | ✅ | Count supported |
| `D` | Delete to end of line | ✅ | |
| `c{motion}` | Change | ✅ | All motions supported |
| `cc` | Change line(s) | ✅ | |
| `C` | Change to end of line | ✅ | |
| `s` | Substitute character | ✅ | |
| `S` | Substitute line | ✅ | |
| `y{motion}` | Yank | ✅ | All motions supported |
| `yy` | Yank line(s) | ✅ | |
| `Y` | Yank line(s) | ✅ | |
| `p` | Paste after | ✅ | Linewise/charwise aware |
| `P` | Paste before | ✅ | Linewise/charwise aware |
| `]p` | Paste with indent adjust | ✅ | |
| `[p` | Paste before with indent | ✅ | |
| `gp` | Put, leave cursor after | ✅ | |
| `gP` | Put before, leave cursor after | ✅ | |
| `r{char}` | Replace character | ✅ | Count supported |
| `R` | Replace mode | ✅ | Overtype until Escape |
| `J` | Join lines | ✅ | |
| `gJ` | Join lines without space | ✅ | |
| `u` | Undo | ✅ | |
| `U` | Undo line | ✅ | |
| `CTRL-R` | Redo | ✅ | |
| `.` | Repeat last change | ✅ | |
| `~` | Toggle case | ✅ | Count supported |
| `g~{motion}` | Toggle case operator | ✅ | All motions |
| `gu{motion}` | Lowercase operator | ✅ | All motions |
| `gU{motion}` | Uppercase operator | ✅ | All motions |
| `>{motion}` | Indent | ✅ | |
| `>>` | Indent line | ✅ | |
| `<{motion}` | Dedent | ✅ | |
| `<<` | Dedent line | ✅ | |
| `={motion}` | Auto-indent | ✅ | |
| `==` | Auto-indent line | ✅ | |
| `CTRL-A` | Increment number | ✅ | |
| `CTRL-X` | Decrement number | ✅ | |
| `gq{motion}` | Format text | ✅ | Reflows to textwidth |
| `gw{motion}` | Format text, keep cursor | ✅ | Reflows to textwidth |
| `!{motion}{filter}` | Filter through command | ✅ | Opens command mode with range pre-filled |
| `&` | Repeat last `:s` | ✅ | |
| `g&` | Repeat last `:s` on all lines | ✅ | |

**Editing: 51/51 (100%)**

---

## Normal Mode — Search & Marks

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `/pattern` | Search forward | ✅ | Full Vim regex (see below); incremental highlight |
| `?pattern` | Search backward | ✅ | Full Vim regex; incremental highlight |
| `/pat/{offset}` | Search offset | ✅ | `e`, `e±N`, `s`/`b±N`, `±N` linewise; `;` chains a second search |
| `//` / `/<CR>` | Repeat last pattern | ✅ | Also `:s//rep/` |
| `n` | Next match | ✅ | Direction-aware; keeps the search offset |
| `N` | Previous match | ✅ | |
| `*` | Search word forward | ✅ | Sets `\<word\>` as the last pattern; `'smartcase'` does not apply |
| `#` | Search word backward | ✅ | As `*` |
| `g*` | Search word forward | ✅ | Partial match |
| `g#` | Search word backward | ✅ | Partial match |
| `gn` | Select next match | ✅ | |
| `gN` | Select prev match | ✅ | |
| `m{a-z}` | Set local mark | ✅ | |
| `m{A-Z}` | Set global mark | ✅ | |
| `'{a-z}` | Jump to mark line | ✅ | |
| `` `{a-z} `` | Jump to mark position | ✅ | |
| `'{A-Z}` | Jump to global mark line | ✅ | |
| `` `{A-Z} `` | Jump to global mark position | ✅ | |
| `''` | Jump to prev position line | ✅ | |
| ` `` ` | Jump to prev position | ✅ | |
| `'.` | Jump to last edit line | ✅ | |
| `` `. `` | Jump to last edit position | ✅ | |
| `'<` / `'>` | Jump to visual selection | ✅ | |
| `CTRL-O` | Jump list back | ✅ | Carries tab/split identity (#674); see note below |
| `CTRL-I` | Jump list forward | ✅ | Carries tab/split identity (#674); see note below |
| `g;` | Older change position | ✅ | |
| `g,` | Newer change position | ✅ | |
| `g'` / `` g` `` | Mark jump without jumplist | ✅ | |

**Search & Marks: 26/26 (100%)**

### Search pattern syntax (`src/core/vim_regex.rs`)

Vim patterns are translated to Rust `regex` before matching, so `/`, `?`, `:s`,
`:g` and the ex `/pat/` address all share one engine. Patterns that need
back-tracking (back-references, look-around) route through `fancy_regex`
instead — plain `regex` has none — chosen per-pattern so the common case still
gets `regex`'s guaranteed-linear-time matching.

| Supported | Notes |
|---|---|
| `\m` `\M` `\v` `\V` | all four magic levels |
| `^` `$` `.` `*` `[…]` `~` | magic-level aware (`^`/`$` anchor only where Vim says) |
| `\+` `\?` `\=` `\{n,m}` `\{-}` `\{-n,m}` | quantifiers, greedy and non-greedy |
| `\(…\)` `\%(…\)` `\\|` | groups and alternation |
| `\<` `\>` | word boundaries |
| `\zs` `\ze` | match-span trimming |
| `\c` `\C` | inline case override; `'ignorecase'` / `'smartcase'` otherwise |
| `\n` `\t` `\r` `\e` | multi-line search works across the whole buffer |
| `\s \d \w \a \l \u \x \o \h \i \k \f \p` + uppercase negations | character classes |
| `\%^` `\%$` | start/end of buffer |
| `\1`…`\9` | back-references to a pattern's own `\(…\)` groups (`fancy_regex`, #1004) |
| `\@=` `\@!` `\@<=` `\@<!` (and `\v` form `(…)@=` etc.) | look-ahead/look-behind (`fancy_regex`, #1157); `\@>` (atomic group) is rejected with a clear message — no `fancy_regex` equivalent |
| `\_x` — `\_.` `\_s` `\_d` `\_[…]` `\_^` `\_$` etc | cross-line character classes/anchors: like `\x` but also matches the newline (#1157) |
| `\%23l` `\%<23l` `\%>23l` | absolute line-number position assertion (#1157) |
| `\%23c` `\%<23c` `\%>23c` | absolute column position assertion (#1157) |
| `\%V` | restrict the match to the last Visual selection (#1157) — charwise and linewise selections only; a Visual-Block selection makes `\%V` match nothing rather than compute a wrong range (see `last_visual_byte_range` in `src/core/engine/execute.rs`) |
| `\%d123` `\%x2a` | decimal/hex character-code literals (#1157); `\%o` (octal) and `\%u`/`\%U` (Unicode) are not yet implemented |

**Not supported** — these are *rejected with an error*, never silently matched
as literal text: `\&` (branch concat — "match this branch, but the *reported*
match is the last branch"), `\%[…]` (optional-sequence), and `\@>` (atomic
group). Neither `regex` nor `fancy_regex` exposes a primitive that faithfully
expresses any of them.

**Engine note (corrected 2026-09-19, #1163; extended by #1157).** This section
used to list back-references among the rejections and explain the whole group
with "the Rust `regex` crate has no back-tracking, so it cannot express them".
That was never the real mechanism. `fancy-regex` — which *does* back-track —
has been a direct dependency since #1004 (`Cargo.toml`), and
`src/core/vim_regex.rs` routes a pattern to it **only** when the pattern
actually needs back-tracking (a `\1`…`\9` back-reference or a look-around
atom), keeping the fast non-backtracking engine for everything else. #1163
diagnosed the remaining rejections as a *translation* gap rather than an engine
limitation, and #1157 closed that gap: look-around, `\_x`, `\%23l`/`\%23c`,
`\%V` and `\%d`/`\%x` were rejection branches to flip, not a crate to replace.
What is left rejected above is genuinely inexpressible in either engine.

**Known limitation — `:normal` and special-key notation.** The `:normal` row
below is accurate: it feeds its argument through the normal-mode dispatcher.
But `<Esc>`/`<CR>`-style *notation* is not expanded in that argument — the
characters are taken literally — and because this project has no `:execute`
(and will not: see #1170's scope boundary), there is no supported way to send a
real `<Esc>` through `:normal`. Vim users routinely rely on
`:execute "normal! ..\<Esc>"`, so the gap is more visible than the row suggests.

**Known deviation — jumplist scope (#674):** stock Vim keeps one jumplist
*per window* (`:help jumplist`): `CTRL-O`/`CTRL-I` never cross a window or
tab boundary on their own, even though each entry still records which
buffer it was in. VimCode's jumplist is intentionally **global** instead —
one timeline shared across every tab and split. Each entry additionally
records the group/tab/window it was made in, and `CTRL-O`/`CTRL-I` restore
by *switching to that pane* when it still exists (falling back to
reopening the file only if the pane was closed), rather than reopening the
file into whichever pane is currently focused. This was a deliberate
choice, not an oversight: the reported use case is explicitly cross-tab —
"jump back to a tab I visited a few minutes earlier, then forward again" —
which a strictly per-window jumplist cannot do. A tab/split closing prunes
its entries from the list so `CTRL-O`/`CTRL-I` keep working afterward.

**Resolved 2026-09-19 (#1158, PR #1173) — the file-open jumplist bug.** Separately
from the deliberate scope choice above, `:e`/`:tabnew`/`:split` genuinely failed to
push a jumplist entry before switching away, so `CTRL-O` after opening a file did
nothing. `open_file_with_mode`, `new_tab` and `split_window_with_new_first` now call
`push_jump_location` first. The nine labels this cost
`tests/nvim_conformance.rs`'s `KNOWN_DEVIATIONS_MULTI` all pass against real Neovim
now, and that array is `&[]`. It is a shrink-only gate, so that is a floor rather
than a snapshot.

---

## Normal Mode — Other

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `q{a-z}` | Record macro | ✅ | |
| `q` | Stop recording | ✅ | |
| `@{a-z}` | Play macro | ✅ | Count supported |
| `@@` | Repeat last macro | ✅ | |
| `@:` | Repeat last ex command | ✅ | |
| `"{reg}` | Use register | ✅ | a-z, A-Z, 0-9, special |
| `v` | Enter Visual mode | ✅ | |
| `V` | Enter Visual Line mode | ✅ | |
| `CTRL-V` | Enter Visual Block mode | ✅ | |
| `gv` | Reselect last visual | ✅ | |
| `:` | Enter Command mode | ✅ | |
| `gt` | Next tab | ✅ | |
| `gT` | Previous tab | ✅ | |
| `gd` | Go to definition | ✅ | LSP-based |
| `gf` | Go to file under cursor | ✅ | |
| `gF` | Go to file at line | ✅ | |
| `K` | Show hover info | ✅ | LSP-based |
| `ga` | Print ASCII value | ✅ | |
| `g8` | Print UTF-8 hex bytes | ✅ | |
| `go` | Go to byte N | ✅ | |
| `gx` | Open URL/file externally | ✅ | Opens in default browser/app |
| `gi` | Insert at last insert pos | ✅ | LSP implementation moved to `<leader>gi` |
| `gI` | Insert at column 1 | ✅ | |
| `g?{motion}` | ROT13 encode | ✅ | Supports text objects, all motions |
| `CTRL-^` | Edit alternate file | ✅ | |
| `CTRL-]` | Tag jump / go to definition | ✅ | Delegates to LSP `gd` |
| `CTRL-G` | Show file info | ✅ | Shows filename, line, col, percentage |
| `CTRL-L` | Redraw screen | ✅ | Clears message |
| `do` | Diff obtain | ✅ | Pull line from other diff window |
| `dp` | Diff put | ✅ | Push line to other diff window |
| `q:` | Command-line window | ✅ | Opens history buffer, Enter executes |
| `q/` / `q?` | Search history window | ✅ | Opens search history, Enter searches |
| `cgn` | Change next match | ✅ | Repeat with `.` |

**Other: 33/33 (100%)**

---

## Text Objects

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `iw` / `aw` | Inner/around word | ✅ | |
| `iW` / `aW` | Inner/around WORD | ✅ | |
| `is` / `as` | Inner/around sentence | ✅ | |
| `ip` / `ap` | Inner/around paragraph | ✅ | |
| `i"` / `a"` | Inner/around double quotes | ✅ | |
| `i'` / `a'` | Inner/around single quotes | ✅ | |
| `` i` `` / `` a` `` | Inner/around backticks | ✅ | |
| `i(` / `a(` | Inner/around parentheses | ✅ | `ib`/`ab` alias |
| `i)` / `a)` | Inner/around parentheses | ✅ | |
| `i{` / `a{` | Inner/around braces | ✅ | `iB`/`aB` alias |
| `i}` / `a}` | Inner/around braces | ✅ | |
| `i[` / `a[` | Inner/around brackets | ✅ | |
| `i]` / `a]` | Inner/around brackets | ✅ | |
| `i<` / `a<` | Inner/around angle brackets | ✅ | |
| `i>` / `a>` | Inner/around angle brackets | ✅ | |
| `it` / `at` | Inner/around HTML/XML tag | ✅ | Case-insensitive, nesting-aware |

**Text objects: 16/16 (100%)**

---

## g-Commands

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `gg` | Go to first line / line N | ✅ | |
| `g_` | Last non-blank char | ✅ | |
| `g0` / `g<Home>` | Start of screen line | ✅ | Wrap-aware |
| `g^` | First non-blank on screen line | ✅ | Wrap-aware |
| `g$` / `g<End>` | End of screen line | ✅ | Wrap-aware |
| `gj` / `gk` | Visual line up/down | ✅ | Wrap mode |
| `gE` | End of previous WORD | ✅ | |
| `ge` | End of previous word | ✅ | |
| `gn` / `gN` | Select next/prev match | ✅ | |
| `g*` / `g#` | Partial word search | ✅ | |
| `gv` | Reselect visual | ✅ | |
| `gd` | Go to definition | ✅ | LSP-based |
| `gf` | Go to file under cursor | ✅ | |
| `gF` | Go to file at line | ✅ | |
| `gt` / `gT` | Next/prev tab | ✅ | |
| `g<Tab>` | Last-accessed tab | ✅ | Toggle between two most recent tabs |
| `g~{motion}` | Toggle case | ✅ | |
| `gu{motion}` | Lowercase | ✅ | |
| `gU{motion}` | Uppercase | ✅ | |
| `gJ` | Join without space | ✅ | |
| `g;` / `g,` | Change list nav | ✅ | |
| `g.` | Go to last change | ✅ | |
| `gp` / `gP` | Put, cursor after | ✅ | |
| `gq{motion}` | Format text | ✅ | Reflows to textwidth |
| `gw{motion}` | Format, keep cursor | ✅ | Reflows to textwidth |
| `gx` | Open URL externally | ✅ | Opens in default browser/app |
| `ga` | Print ASCII value | ✅ | |
| `g8` | Print UTF-8 hex | ✅ | |
| `go` | Go to byte N | ✅ | |
| `gi` | Insert at last insert pos | ✅ | LSP implementation moved to `<leader>gi` |
| `gI` | Insert at column 1 | ✅ | |
| `gm` / `gM` | Middle of screen/text line | ✅ | |
| `g?{motion}` | ROT13 encode | ✅ | Supports text objects, all motions |
| `g@{motion}` | Call operatorfunc | ✅ | Lua plugin API: `vimcode.set_operatorfunc(fn)` |
| `g+` / `g-` | Newer/older text state | ✅ | Real undo-tree navigation (#1156): walks every branch in chronological order, including one an `u` + a new edit left behind — a plain `<C-r>` still only follows the branch actually taken, matching Vim. `:earlier`/`:later`/`:undolist`/`:undojoin` and `'undofile'`/`'undodir'`/`'undolevels'`/`'undoreload'` are also implemented |
| `gR` | Virtual replace mode | ✅ | Tab-aware overwrite; `gr` is LSP references |
| `g'` / `` g` `` | Mark without jumplist | ✅ | |
| `g&` | Repeat `:s` all lines | ✅ | |
| `gh` | Editor hover popup (diagnostics, annotations, LSP hover) | ✅ | VimCode-specific (Vim: Select mode) |
| `gH` / `gV` | Select mode | ❌ | Select mode is **deferred, not out of scope** (#1170) — it is reachable without an expression evaluator. `COVERAGE_PHASE5.md` already marks both ❌; N/A here was the disagreeing cell |

**g-commands: 41/41 (100%)**

---

## z-Commands

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `zz` | Center cursor on screen | ✅ | |
| `zt` | Cursor to top of screen | ✅ | |
| `zb` | Cursor to bottom of screen | ✅ | |
| `z<CR>` | Top of screen + first non-blank | ✅ | |
| `z.` | Center + first non-blank | ✅ | |
| `z-` | Bottom + first non-blank | ✅ | |
| `za` | Toggle fold | ✅ | |
| `zo` | Open fold | ✅ | |
| `zc` | Close fold | ✅ | |
| `zR` | Open all folds | ✅ | |
| `zM` | Close all folds | ✅ | |
| `zA` | Toggle fold recursively | ✅ | |
| `zO` | Open fold recursively | ✅ | |
| `zC` | Close fold recursively | ✅ | |
| `zd` | Delete fold | ✅ | |
| `zD` | Delete fold recursively | ✅ | |
| `zf{motion}` | Create fold | ✅ | Supports j/k/G/gg/{/} motions |
| `zF` | Create fold for N lines | ✅ | |
| `zv` | Open folds to show cursor | ✅ | |
| `zx` | Recompute folds | ✅ | |
| `zj` / `zk` | Next/prev fold | ✅ | |
| `zh` / `zl` | Scroll horizontally | ✅ | With count support |
| `zH` / `zL` | Scroll half-screen horiz. | ✅ | |
| `ze` / `zs` | Scroll to cursor right/left | ✅ | |
| `z=` | Spelling suggestions | ✅ | `src/core/spell.rs`; `:set spell` |
| `zg` / `zw` / `zG` / `zW` | Spelling word lists | ✅ | Good/bad word lists, internal and persistent variants |

**z-commands: 23/23 (100%)** (excluding N/A)

---

## Window Commands (CTRL-W)

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `CTRL-W h` | Focus window left | ✅ | |
| `CTRL-W j` | Focus window below | ✅ | |
| `CTRL-W k` | Focus window above | ✅ | |
| `CTRL-W l` | Focus window right | ✅ | |
| `CTRL-W w` | Focus next window | ✅ | Cycle |
| `CTRL-W W` | Focus previous window | ✅ | |
| `CTRL-W c` | Close window | ✅ | |
| `CTRL-W o` | Close other windows | ✅ | |
| `CTRL-W s` | Split horizontally | ✅ | |
| `CTRL-W v` | Split vertically | ✅ | |
| `CTRL-W e/E` | Split editor group right/down | ✅ | VimCode extension |
| `CTRL-W +` | Increase height | ✅ | Editor group splits |
| `CTRL-W -` | Decrease height | ✅ | Editor group splits |
| `CTRL-W <` | Decrease width | ✅ | Editor group splits |
| `CTRL-W >` | Increase width | ✅ | Editor group splits |
| `CTRL-W =` | Equalize sizes | ✅ | All group splits |
| `CTRL-W _` | Maximize height | ✅ | Editor group splits |
| `CTRL-W \|` | Maximize width | ✅ | Editor group splits |
| `CTRL-W H` | Move window to far left | ✅ | Creates new group at layout edge |
| `CTRL-W J` | Move window to far bottom | ✅ | Creates new group at layout edge |
| `CTRL-W K` | Move window to far top | ✅ | Creates new group at layout edge |
| `CTRL-W L` | Move window to far right | ✅ | Creates new group at layout edge |
| `CTRL-W T` | Move window to new tab | ✅ | Moves to new editor group |
| `CTRL-W x` | Exchange with next window | ✅ | Swaps buffer and view |
| `CTRL-W r` | Rotate windows downward | ✅ | Rotates buffer/view assignments |
| `CTRL-W R` | Rotate windows upward | ✅ | Rotates buffer/view assignments |
| `CTRL-W p` | Go to previous window | ✅ | |
| `CTRL-W n` | New window | ✅ | Runs `:new` |
| `CTRL-W t` | Go to top window | ✅ | |
| `CTRL-W b` | Go to bottom window | ✅ | |
| `CTRL-W q` | Quit window | ✅ | Alias for `CTRL-W c` |
| `CTRL-W ]` | Split + tag jump | N/A | LSP `gd` instead |
| `CTRL-W f` | Split + open file | ✅ | |
| `CTRL-W d` | Split + go to definition | ✅ | LSP-based |

**Window commands: 33/33 (100%)** (excluding N/A)

---

## Bracket Commands ([ and ])

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `]c` / `[c` | Next/prev git hunk | ✅ | Git integration |
| `]d` / `[d` | Next/prev diagnostic | ✅ | LSP integration |
| `]p` / `[p` | Paste with indent adjust | ✅ | |
| `[[` / `]]` | Section backward/forward | ✅ | `{` in column 0 |
| `[]` / `][` | Section end backward/forward | ✅ | `}` in column 0 |
| `[m` / `]m` | Method start backward/forward | ✅ | |
| `[M` / `]M` | Method end backward/forward | ✅ | |
| `[{` / `]}` | Unmatched `{` / `}` | ✅ | Depth-tracked |
| `[(` / `])` | Unmatched `(` / `)` | ✅ | Depth-tracked |
| `[*` / `]*` | Comment start/end | ✅ | Finds `/*` and `*/` |
| `[/` / `]/` | C comment start/end | ✅ | Alias for `[*`/`]*` |
| `[#` / `]#` | Preprocessor directive | ✅ | Depth-tracked `#if`/`#else`/`#endif` |
| `[z` / `]z` | Fold start/end | ✅ | Navigate within fold |
| `[s` / `]s` | Move to prev/next misspelling | ✅ | `src/core/spell.rs` |

**Bracket commands: 13/13 (100%)** (excluding N/A)

---

## Operator-Pending Mode

Operators `d`, `c`, `y`, `>`, `<`, `=`, `g~`, `gu`, `gU` all accept these motions:

| Motion | Description | Status | Notes |
|--------|-------------|--------|-------|
| `w` / `b` / `e` / `ge` | Word motions | ✅ | |
| `W` / `B` / `E` / `gE` | WORD motions | ✅ | |
| `0` / `^` / `$` / `g_` | Line boundary | ✅ | |
| `f`/`t`/`F`/`T` + char | Find/till | ✅ | |
| `;` / `,` | Repeat find | ✅ | |
| `h` / `j` / `k` / `l` | Character/line | ✅ | |
| `{` / `}` | Paragraph | ✅ | |
| `(` / `)` | Sentence | ✅ | |
| `H` / `M` / `L` | Screen position | ✅ | |
| `gg` / `G` | File position | ✅ | |
| `%` | Matching bracket | ✅ | |
| `iw`/`aw`/`iW`/`aW` | Word text objects | ✅ | |
| `i"`/`a"`/`i'`/`a'` | Quote text objects | ✅ | |
| `i(`/`a(`/`i{`/`a{`/`i[`/`a[` | Bracket text objects | ✅ | |
| `ip`/`ap`/`is`/`as` | Paragraph/sentence | ✅ | |
| `it`/`at` | Tag text objects | ✅ | |
| `i<`/`a<` | Angle bracket objects | ✅ | |
| `` i` ``/`` a` `` | Backtick text objects | ✅ | |
| `o_v` | Force charwise | ✅ | Converts linewise to charwise |
| `o_V` | Force linewise | ✅ | Converts charwise to linewise |
| `o_CTRL-V` | Force blockwise | ✅ | Applies operator as block rectangle |

**Operator-pending: 21/21 (100%)**

---

## Visual Mode

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `v` | Enter/toggle Visual | ✅ | |
| `V` | Enter/toggle Visual Line | ✅ | |
| `CTRL-V` | Enter/toggle Visual Block | ✅ | |
| `o` | Swap to other end | ✅ | |
| `O` | Swap to other corner (block) | ✅ | |
| `gv` | Reselect last visual | ✅ | |
| `d` / `x` | Delete selection | ✅ | |
| `c` / `s` | Change selection | ✅ | `s` implemented in #807 — this row was ✅ before it was true |
| `y` | Yank selection | ✅ | |
| `>` / `<` | Indent/dedent selection | ✅ | |
| `~` | Toggle case | ✅ | |
| `u` | Lowercase selection | ✅ | |
| `U` | Uppercase selection | ✅ | |
| `=` | Auto-indent selection | ✅ | Implemented in #807 — this row was ✅ for months before the key did anything |
| `p` / `P` | Paste over selection | ✅ | A blockwise register puts a rectangle back (#807) |
| `:` | Enter command with range | ✅ | `'<,'>` pre-filled |
| `J` | Join selected lines | ✅ | |
| `gJ` | Join without space | ✅ | Implemented in #807 — same stale-✅ story as `=` above |
| `D` / `X` | Delete selected lines (linewise) | ✅ | Block `D` deletes to end of line (#807) |
| `C` / `S` / `R` | Change selected lines (linewise) | ✅ | Block `C` changes to end of line (#807) |
| `Y` | Yank selected lines (linewise) | ✅ | #807 |
| `CTRL-A` / `CTRL-X` | Increment/decrement in selection | ✅ | #807 |
| `%` | Jump to matching bracket | ✅ | Extends selection |
| `r{char}` | Replace all selected chars | ✅ | Visual/VisualLine/VisualBlock |
| `I` (block) | Block insert | ✅ | Text applied to all block lines on Escape |
| `A` (block) | Block append | ✅ | Text applied to all block lines on Escape |
| `gq` | Format selection | ✅ | |
| `g CTRL-A` | Sequential increment | ✅ | |
| `g CTRL-X` | Sequential decrement | ✅ | |
| Movement keys | Extend selection | ✅ | All motions work |

**Visual mode: 30/30 (100%)**

---

## Ex Commands

### Core Vim Ex Commands

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `:w` / `:write` | Save | ✅ | |
| `:q` / `:quit` | Quit | ✅ | |
| `:q!` | Force quit | ✅ | |
| `:wq` / `:x` | Save and quit | ✅ | |
| `:qa` / `:qa!` | Quit all | ✅ | |
| `:wa` | Write all | ✅ | |
| `:wqa` / `:xa` | Write all and quit | ✅ | |
| `:e {file}` / `:edit` | Open file | ✅ | |
| `:enew` | New empty buffer | ✅ | |
| `:bn` / `:bp` | Buffer next/prev | ✅ | |
| `:bfirst` / `:blast` | Buffer first/last | ✅ | |
| `:b#` | Alternate buffer | ✅ | |
| `:b {N}` | Go to buffer N | ✅ | `:b[uffer] <arg>` takes a number **or** a name — `execute.rs`'s handler parses the argument as a buffer id and falls back to `find_by_path`. The ⚠️ "by number only, not by name" this row used to carry contradicted the `:b {name}` row below and was wrong (#1163) |
| `:bd` / `:bdelete` | Delete buffer | ✅ | |
| `:bw` / `:bwipeout` | Wipe out buffer | ✅ | Shares `:bdelete`'s implementation — vimcode has no separate unloaded-but-listed buffer state |
| `:ls` / `:buffers` | List buffers | ✅ | |
| `:split` / `:sp` | Horizontal split | ✅ | |
| `:vsplit` / `:vs` | Vertical split | ✅ | |
| `:close` | Close window | ✅ | |
| `:only` | Close other windows | ✅ | |
| `:hide` | Close window, keep buffer loaded | ✅ | Never checks the dirty flag |
| `:new` | New buffer in h-split | ✅ | |
| `:vnew` | New buffer in v-split | ✅ | |
| `:tabnew` / `:tabe` | New tab | ✅ | |
| `:tabclose` | Close tab | ✅ | |
| `:tabonly` | Close all other tabs | ✅ | |
| `:tabnext` / `:tabprevious` | Next/prev tab | ✅ | |
| `:tabfirst` / `:tablast` | First/last tab | ✅ | |
| `:tabmove` | Move tab | ✅ | |
| `:[range]s/pat/rep/[flags] [count]` | Substitute | ✅ | Vim regex; `g c e i I n &` flags (`c` errors — not implemented); any delimiter (`:s#a#b#`); `:&`, `:&&`, `:~`; `\|` chaining |
| `:%s/pat/rep/` | Substitute all lines | ✅ | Multi-line patterns (`\n`) supported |
| `:[range]g/pat/cmd` | Global command | ✅ | `:g!`, any delimiter, empty pattern reuses last search |
| `:v/pat/cmd` | Inverse global | ✅ | |
| `:d` / `:delete` | Delete lines | ✅ | |
| `:m` / `:move` | Move lines | ✅ | |
| `:t` / `:co` / `:copy` | Copy lines | ✅ | |
| `:j` / `:join` | Join lines | ✅ | |
| `:y` / `:yank` | Yank lines | ✅ | |
| `:pu` / `:put` | Put register | ✅ | |
| `:sort` | Sort lines | ✅ | `n`/`r`/`u`/`i` flags |
| `:norm` / `:normal` | Execute normal keys | ✅ | Range support, `!` variant |
| `:noh` / `:nohlsearch` | Clear highlight | ✅ | |
| `:startinsert` / `:stopinsert` | Enter/leave Insert mode | ✅ | `!` variant appends at end of line |
| Ex ranges | `N`, `.`, `$`, `%`, `'m`, `'<,'>`, `/pat/`, `?pat?`, `+N`/`-N`, `a,b`, `a;b` | ✅ | Accepted by `:s`, `:g`, `:d`, `:y`, `:j`, `:>`, `:<`, `:t`, `:m`, `:normal` |
| `:set {option}` | Set option | ⚠️ | Full `:set` *syntax*, several options per command (`:set ic scs`). Since #1153 an unrecognised name gives one of **two** distinct outcomes: a real vim option vimcode does not yet implement is rejected with a "recognised but not implemented" message (never silently no-op'd), while a genuine typo gives `Unknown option`. The option *namespace* is still well short of vim's — see the **Not implemented** section |
| `:r {file}` / `:read` | Read file into buffer | ✅ | |
| `:!{cmd}` | Execute shell command | ✅ | |
| `:reg` / `:registers` | Display registers | ✅ | |
| `:marks` | Display marks | ✅ | |
| `:jumps` | Display jump list | ✅ | |
| `:digraphs` | List digraphs / define a custom one | ✅ | `:digraph {c1}{c2} {number}` adds a user entry (#1160); same command, both spellings |
| `:changes` | Display change list | ✅ | |
| `:history` | Display command history | ✅ | |
| `:undolist` | List every live undo-tree state, across branches | ✅ | #1156 |
| `:earlier` / `:later` | Move through undo states by count (`5`) or time (`5m`/`2h`/`3d`/`10s`) | ✅ | Crosses branches, like `g-`/`g+` (#1156) |
| `:undojoin` | Fold the next change into the previous undo step | ✅ | `E790` if there's no previous change to join with (#1156) |
| `:echo {text}` | Display message | ✅ | |
| `:pwd` | Print directory | ✅ | |
| `:file` | Show file info | ✅ | |
| `:>` / `:<` | Indent/dedent | ✅ | |
| `:=` | Display line number | ✅ | |
| `:#` / `:number` / `:print` | Print line | ✅ | |
| `:ma` / `:mark` | Set mark | ✅ | |
| `:delmarks` / `:delm` | Delete marks | ✅ | Space-separated chars, `a-c` ranges, `!` clears all lowercase marks |
| `:retab` | Convert tabs/spaces | ✅ | |
| `:saveas {file}` | Save as | ✅ | |
| `:update` | Save if modified | ✅ | |
| `:cquit` | Quit with error code | ✅ | |
| `:version` | Show version | ✅ | |
| `:help` / `:h` | Show help | ✅ | |
| `:windo {cmd}` | Execute in all windows | ✅ | |
| `:bufdo {cmd}` | Execute in all buffers | ✅ | |
| `:tabdo {cmd}` | Execute in all tabs | ✅ | |
| `:diffsplit` / `:diffthis` / `:diffoff` | Diff commands | ✅ | |
| `:grep` / `:vimgrep` | Project search | ✅ | Quickfix integration |
| `:copen` / `:cclose` | Quickfix open/close | ✅ | |
| `:cn` / `:cp` / `:cc` / `:cfirst` / `:clast` | Quickfix navigation | ✅ | `:cc {N}` and bare `:cc` (#1154) |
| `:cwindow` / `:clist` | Quickfix window-if-errors, and list entries | ✅ | `:cwindow` opens only when the list is non-empty, closes it otherwise (#1155) |
| `:colder` / `:cnewer` | Walk the quickfix stack | ✅ | 10-deep history, matching Vim's default (#1155) |
| `:cdo` / `:cfdo` | Run a command over every quickfix entry/file | ✅ | `:cdo` once per entry, `:cfdo` once per distinct file (#1155) |
| `:lopen` / `:lclose` / `:lwindow` | Open/close the location-list window | ✅ | Per-window, mirrors `:copen`/`:cclose`/`:cwindow` (#1155) |
| `:lnext` / `:lprevious` / `:lfirst` / `:llast` / `:ll` | Navigate the location list | ✅ | Mirrors `:cn`/`:cp`/`:cfirst`/`:clast`/`:cc` over the active window's list (#1155) |
| `:llist` / `:ldo` / `:lfdo` | List / run a command over the location list | ✅ | Mirrors `:clist`/`:cdo`/`:cfdo` (#1155) |
| `:lgrep` / `:lvimgrep` | Project search into the location list | ✅ | Mirrors `:grep`/`:vimgrep`, targets the active window's list instead of the global one (#1155) |
| `:cd {path}` | Change directory | ✅ | |
| `:colorscheme` | Change theme | ✅ | 4 built-in themes |
| `:map` / `:nmap` / `:imap` | Key mappings — vim per-mode syntax, key-to-keys remap | ✅ | Also `:vmap` `:xmap` `:omap` `:cmap` `:smap`, the `:noremap` family (with a `maxmapdepth` recursion guard), `:unmap`/`:mapclear` (#1151) |
| `:make` | Run build | ✅ | Delegates to `!make` |
| `:b {name}` | Buffer by name | ✅ | Partial name match |
| `:ab` / `:abbreviate` | Abbreviations | N/A | No abbreviation support |
| `:let` / `:if` / `:while` / `:function` | VimScript | N/A | Lua plugins instead |
| `:autocmd` / `:au` | Auto commands | N/A | Lua `vimcode.on()` instead |
| `:source` | Source vim file | N/A | Lua plugins instead |
| `:execute` / `:call` | VimScript exec | N/A | Lua plugins instead |
| `:syntax` / `:highlight` | Syntax commands | N/A | Tree-sitter + LSP semantic tokens |
| `:scriptnames` | List scripts | N/A | |
| `:mkexrc` / `:mkvimrc` | Save config | N/A | `settings.json` instead |

| `:Explore` / `:Ex` | Netrw in-buffer file browser | ✅ | Enter opens, `-` parent dir |
| `:Sexplore` / `:Sex` | Horizontal split + netrw | ✅ | |
| `:Vexplore` / `:Vex` | Vertical split + netrw | ✅ | |

**Ex commands: 92/92 (100%)** (excluding N/A) — was 70/70 before #1155 added
`:cfirst`/`:clast`/`:cwindow`/`:clist`/`:colder`/`:cnewer`/`:cdo`/`:cfdo` plus
the entire `:l*` location-list family (21 new command ids)

### VimCode-Specific Ex Commands

These are not in Vim but are part of VimCode:

| Command | Description |
|---------|-------------|
| `:Gdiff` / `:Gd` | Git diff split |
| `:Gstatus` / `:Gs` | Git status |
| `:Gadd` / `:Ga` | Git add |
| `:Gcommit` / `:Gc` | Git commit |
| `:Gpush` / `:Gp` | Git push |
| `:Gpull` / `:Gpl` | Git pull |
| `:Gfetch` / `:Gf` | Git fetch |
| `:Gblame` / `:Gb` | Git blame |
| `:Ghs` / `:Ghunk` | Stage hunk |
| `:GWorktreeAdd/Remove` | Git worktree management |
| `:LspInfo/Restart/Stop` | LSP management |
| `:Lformat` | LSP format |
| `:Rename` | LSP rename |
| `:DapInstall` / `:DapInfo` | DAP management |
| `:DapEval` / `:DapWatch` | Debug expressions |
| `:DapCondition/HitCondition/LogMessage` | Conditional breakpoints |
| `:ExtInstall/Remove/Enable/Disable` | Extension management |
| `:Plugin list/reload/enable/disable` | Plugin management |
| `:AI` / `:AiClear` | AI chat |
| `:MarkdownPreview` | Markdown preview |
| `:OpenFolder/Workspace/Recent` | Workspace management |
| `:EditorGroup*` | Editor group management |
| `:Settings` | Open settings editor |
| `:config reload` | Reload config |
| `:terminal` | Integrated terminal |

---

## Not implemented

Commands, options and modes that Vim has, that are **in scope for this project**
(they need no expression evaluator — see #1170's scope boundary), and that vimcode
does not implement. Every row was verified absent against `origin/develop` @
`30c0077` before being listed.

> **This section exists to fix a measurement bug, not for tidiness.** The coverage
> ratchet in `tests/nvim_conformance.rs` parses this document, so **a command that
> has no row here cannot be counted as missing.** Before #1163 this file ended with
> "Remaining Missing Commands: **None**", which was true only relative to its own
> row list — the commands below were simply never written down, so they could never
> appear as ❌ and the ratchet's denominator silently excluded them.
>
> **This list is seeded from #1170's open children and is explicitly NOT
> exhaustive.** #26 (`:help` coverage audit) is the issue that makes it so, by
> walking Vim's own `:help` indexes rather than starting from what this file
> already lists. Until #26 lands, treat the true uncovered surface as *larger* than
> anything computed from this document.

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `:lolder` / `:lnewer` | Walk the location-list stack | ❌ | The per-window equivalent of `:colder`/`:cnewer` (#1155 shipped a global quickfix stack, `:lopen`/`:l*`/`:ll*`/`:ldo`/`:lfdo`/`:llist` and the location list itself, but not a per-window history stack) — follow-up |
| `:fold` / `:foldopen` / `:foldclose` / `:foldtoggle` | Create and toggle folds from ex | ❌ | Folds exist, but only via `zf`/`zo`/`zc` with `foldmethod` of `manual`/`indent` (#1159) |

### Not implemented — options

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `'foldmethod=marker'` | Fold on `{{{`/`}}}` markers | ❌ | Only `manual` and `indent` are accepted (#1159) |
| `'foldmethod=syntax'` | Fold on syntax regions | ❌ | Needs syntax-region hooks; parked, not refused (#1170) |
| `'foldmethod=expr'` / `'foldexpr'` | Fold by expression | N/A | Requires an expression evaluator — permanently out of scope (#1170) |

Beyond these, `:set` recognises a substantially wider set of real vim option
*names* than it implements: since #1153 those are rejected with a "recognised but
not implemented" message rather than `Unknown option`. That set is enumerated in
`src/core/settings.rs` (`UNIMPLEMENTED_BOOL_OPTIONS`), not here, because it
changes with every option that lands.

### Not implemented — modes

| Command | Description | Status | Notes |
|---------|-------------|--------|-------|
| `` `<C-\><C-n>` `` | Terminal-normal mode | ❌ | A genuinely missing mode. **Deferred, not refused** — reachable without an interpreter (#1170) |

Select mode is the other missing mode; its keys are already rowed above
(`gH`/`gV` under g-Commands, both ❌). Note that **`gh` is deliberately rebound**
by vimcode to the editor hover popup and is ✅ for that meaning — it is not a
Select-mode gap.

---

## Summary

**Recounted 2026-09-19 (#1163) — the previous table undercounted by ~28%.**
"Implemented" is ✅ + ⚠️ rows. "Total" means *in scope*: ❌ rows count against it,
while N/A rows (VimScript, and anything needing an expression evaluator) are
excluded entirely. The column keeps its old name so the ratchet's
`NON_COMMAND_TABLE_HEADERS` allowlist still recognises this roll-up table.

| Category | Implemented | Total | Coverage |
|----------|-------------|-------|----------|
| Insert Mode | 23 | 23 | 100% |
| Movement | 48 | 48 | 100% |
| Editing | 50 | 50 | 100% |
| Search & Marks | 31 | 31 | 100% |
| Normal — Other | 34 | 34 | 100% |
| Text Objects | 32 | 32 | 100% |
| g-Commands | 50 | 52 | 96% |
| z-Commands | 33 | 33 | 100% |
| Window (CTRL-W) | 33 | 33 | 100% |
| Bracket ([ / ]) | 28 | 28 | 100% |
| Operator-Pending | 59 | 59 | 100% |
| Visual Mode | 38 | 38 | 100% |
| Ex Commands | 126 | 126 | 100% |
| **Not implemented** (new) | **0** | **29** | **0%** |
| **Total** | **585** | **616** | **95%** |

**Why the old numbers were wrong, since it is instructive.** They were not merely
out of date — they were counted differently from the way the document is *parsed*.
A row whose Command cell holds several aliases (`` `zg` / `zw` / `zG` / `zW` ``)
is **four** commands to the ratchet and was **one** to whoever typed the summary.
That is the whole ~28% gap: the old "424 total" against a real 607 parsed rows.
The Visual row was the visible symptom — the summary said 26 while the section's
own footer said 30, and the truth is 38.

**Regenerate, do not re-type.** These counts come from the same parse the coverage
ratchet performs (`parse_compatibility_doc` in `tests/nvim_conformance.rs`); a
hand-maintained summary over a machine-parsed table will drift again otherwise.

**Stale as of #1155** — this table's "Ex Commands" and "Not implemented" rows
(and the grand "Total") predate #1155 moving 16 `❌` ids to `✅` (quickfix
completion + the whole `:l*` location-list family), adding 5 more brand-new
`✅` ids that had no prior row (`:cfirst`/`:clast`/`:lfdo`/`:lgrep`/
`:lvimgrep`), and adding 2 new `❌` ids (`:lolder`/`:lnewer`). Per the note
above, re-run the parse rather than
hand-editing these numbers; not done here to avoid re-typing the exact drift
this section warns about.

### Remaining missing commands

**Not "none".** See the [Not implemented](#not-implemented) section above —
13 in-scope commands, options and modes are enumerated there (was 29 before
#1155), every one verified absent against `30c0077`, except the 2 new
`:lolder`/`:lnewer` rows #1155 itself added (verified absent at this same
SHA).

This file previously ended with *"None — all in-scope Vim commands are
implemented."* That sentence was true only relative to this document's own row
list, which is exactly the problem #1163 was filed to fix: commands that were
never written down could not be counted as missing, so the ratchet's denominator
excluded them and the resulting coverage figure flattered itself. **The list above
is not exhaustive either** — #26 is the audit that walks Vim's `:help` indexes
instead of this file's existing rows, and until it lands the true uncovered
surface is larger than anything computed here.
