# Vi mode

Reference for Canopy `Editor` in `EditMode::Vi`.

Numeric counts are not supported yet.

## Modes

| Key | From | To | Behavior |
|---|---|---|---|
| `i` / `a` | Normal | Insert | Insert before / after cursor |
| `I` / `A` | Normal | Insert | Insert at logical line start / end |
| `o` / `O` | Normal | Insert | Open line below / above |
| `s` / `S` | Normal | Insert | Substitute char under cursor / whole logical line |
| `C` | Normal | Insert | Change to end of logical line |
| `c<target>` / `cc` | Normal | Insert | Change motion, text object, or logical line |
| `v` / `V` | Normal | Visual | Character-wise (inclusive) / line-wise selection |
| `v` / `V` | Visual | Normal or switch | Same key exits; other key switches kind |
| `o` / `O` | Visual | Visual | Swap anchor and cursor |
| `Esc` | Insert / Visual | Normal | Exit mode |
| `Esc` | Normal / Visual (pending) | Same | Cancel pending operator or prefix |
| `Esc` | Normal (idle) | Host | Passes through to host bindings |

While an operator or a prefix waits for its next key, the editor takes every key, chords included. A key that completes nothing cancels the prefix and does nothing else, as in Vim. With nothing pending, a chord that the editor does not use passes to the host.

An operator or a prefix waits for the next input only. A host binding that runs before the editor, an intent, a click, a wheel step, or a paste is another command: it cancels the prefix, and the key after it starts a new command. Vim does the same, except that an operator takes the text up to a click. A move of the pointer cancels nothing. A host binding whose script sends keys sends a whole command, as with `:normal`: a prefix that it leaves waiting ends with the binding. A call of the host that changes the text or moves the cursor also cancels the prefix, which was typed for the text before the call.

## Pointer

The left button moves the cursor and selects, as in Vim.

| Action | From | To | Behavior |
|---|---|---|---|
| Click | Normal / Visual | Normal | Move the cursor to the character under the pointer, or to the last one of a shorter line |
| Drag | Normal / Visual | Visual | Select characters from the press to the pointer, both inclusive |
| Double click | Normal / Visual | Visual | Select the word, the blanks, or the operator such as `->`; a drag adds whole words |
| Triple click | Normal / Visual | Visual | Select the line; a drag adds whole lines |

The vertical moves that follow keep to the column of the pointer, also from past the end of a line. A drag inside the cell of its press selects nothing. The editor captures the pointer at the press, so a drag goes on outside the editor, where it scrolls, until the release.

While a prompt is open, the pointer moves nothing: the search or the replacement works from the cursor.

An editor with `Interaction::Display` leaves the pointer to its parent.

## Motions

Motions work in **Normal**, **Visual** (`v`/`V`, e.g. `vw`, `v$`, `vt.`, `v}`), and after **operators** (`d`, `c`, `y`, `>`, `<`).

| Key | Movement | Operator kind | Notes |
|---|---|---|---|
| `h` / `Left` | One grapheme left | Exclusive | Normal crosses lines; Visual/operator stays in line |
| `l` / `Right` | One grapheme right | Exclusive | Normal crosses lines; Visual reaches EOL; operator stays in line |
| `j` / `Down` | Down one display row (`Normal`, `v`) or logical line (`V`, operator) | Linewise | Follows wrapped rows in `Normal` and `v`; logical in `V` and after operators |
| `k` / `Up` | Up one display row (`Normal`, `v`) or logical line (`V`, operator) | Linewise | Follows wrapped rows in `Normal` and `v`; logical in `V` and after operators |
| `gj` / `gk` | Down / up one logical line | Linewise | Jumps across wrapped paragraphs |
| `0` / `^` / `$` | Logical line start / first non-blank / end | Excl / Excl / Incl | `$` sticks to row and line ends on vertical moves |
| `g0` / `g^` / `g$` | Display row start / first non-blank / end | Excl / Excl / Incl | `g$` sticks to row ends on display-row moves |
| `w` / `b` / `e` | Next word start / prev word start / word end | Excl / Excl / Incl | `cw` stops at word end, keeping trailing blanks |
| `W` / `B` / `E` | Next WORD start / prev WORD start / WORD end | Excl / Excl / Incl | Whitespace-delimited; `cW` stops at WORD end |
| `{` / `}` | Previous / next blank-line paragraph boundary | Exclusive (linewise at col 0) | |
| `gg` / `G` | First / last logical line | Linewise | |
| `f<c>` / `F<c>` | Next / previous `<c>` on current line | Incl / Excl | |
| `t<c>` / `T<c>` | Before next / after previous `<c>` on current line | Incl / Excl | |
| `;` / `,` | Repeat last `f`/`F`/`t`/`T` same / opposite direction | Matches find | |
| `/` / `?` | Search forward / backward | — | Prompt; works in Normal and Visual |
| `n` / `N` | Next / previous search match | — | Works in Normal and Visual |

In **Insert** mode, `Left`/`Right` move by grapheme and `Up`/`Down` move by display row.

## Text objects

Text objects work in **Visual** mode (`viw`, `va"`, `vi(`, …) and after **operators** (`diw`, `ci"`, `ya(`, `dip`, …).

| Inner | Around | Scope | Operator kind |
|---|---|---|---|
| `iw` | `aw` | Word (Neovim character classes) | Charwise |
| `iW` | `aW` | WORD (non-blank run) | Charwise |
| `is` | `as` | Sentence | Charwise |
| `ip` | `ap` | Paragraph | Linewise |
| `i"` `i'` `` i` `` | `a"` `a'` `` a` `` | Quoted string on current line (`\` escapes) | Charwise |
| `i(` `i)` `ib` | `a(` `a)` `ab` | Parentheses `(...)` (nested, multi-line) | Charwise |
| `i[` `i]` | `a[` `a]` | Brackets `[...]` (nested, multi-line) | Charwise |
| `i{` `i}` `iB` | `a{` `a}` `aB` | Braces `{...}` (nested, multi-line) | Charwise |

## Operators

`<op><motion>`, `<op><text-object>`, or `<op><op>` (current logical line). In Visual mode, press `<op>` directly on the selection.

| Key | Action | Linewise behavior | Visual |
|---|---|---|---|
| `d` | Delete into yank register | Removes whole lines with break | `d` or `x` |
| `c` | Delete into yank register and enter Insert | Clears lines, keeping one empty line | `c` |
| `y` | Yank into register, move cursor to start | Sets linewise yank | `y` |
| `>` | Indent affected lines by one tab stop | Always linewise (skips empty lines) | `>` |
| `<` | Outdent affected lines by up to one tab stop | Always linewise | `<` |

## Standalone edits

| Key | Mode | Action |
|---|---|---|
| `x` / `X` | Normal | Delete grapheme under / before cursor |
| `s` / `S` | Normal | Substitute grapheme under cursor / whole logical line |
| `D` / `C` / `Y` | Normal | Delete to line end / change to line end / yank whole line |
| `r<c>` | Normal, Visual | Replace grapheme under cursor (or every non-newline char in selection) with `<c>` |
| `J` | Normal | Join current line with next (single space, strips leading blanks on joined line) |
| `~` | Normal, Visual | Toggle case of grapheme under cursor (and advance) or of selection |
| `p` / `P` | Normal | Put yank register after / before cursor (linewise puts below / above) |
| `R` | Normal | Open find-and-replace prompt |
| `u` / `ctrl-r` | Normal | Undo / redo |
| `.` | Normal | Repeat last edit (excludes `y`) |

## Pastes

A paste of the terminal is text, and never runs a command.

| Where | What a paste does |
|---|---|
| Insert | Inserts the text, with its line breaks |
| Normal, Visual | Changes nothing, and a notice says so. Press `i` first |
| Search and replace prompts | Adds the text to the field, as one line |
| Replace confirmation | Gives no answer, and a notice says so |
| Read-only editor | Leaves the paste to the host. An open search prompt still takes it |

## Notes & deliberate differences from Vim

- **Pastes in Normal mode:** Vim inserts a bracketed paste in Normal mode. This editor does not, because it takes text only in Insert mode.

- **Wrapped movement:** `j`/`k` and `Down`/`Up` move by wrapped display rows in Normal, Insert, and character-wise Visual (`v`), while `gj`/`gk` jump logical lines. Line-wise Visual (`V`) and operator-pending motions (`dj`, `dk`, `cj`, `yj`) always operate on logical lines so edits do not depend on viewport width.
- **Insert exit:** `Esc` leaves the cursor after typed text rather than stepping back one character.
- **Undo cursor:** `u` restores the cursor saved by the undone edit step.
- **`R` prompt:** `R` opens the editor's search-and-replace prompt rather than Vim's overwrite Replace mode. The match that it asks about is the current search match, with the cursor on it. After the question, the cursor stays there.
- **Pointer in Insert mode:** A drag, a double click, or a triple click selects a plain range and stays in Insert mode, as in a text editor, where Vim enters its `(insert) VISUAL` mode. Typed text replaces the range.
- **Click after an operator:** It cancels the operator. Vim takes the click as the motion, so `d` and a click delete up to the pointer.
- **Double click on a bracket:** It selects the bracket. Vim selects to the matching one.
- **Quadruple click:** It selects the line, as the third click does. Vim selects a block, which the editor does not have.
- **Read-only editors:** Edit commands and edit operators decline input so host bindings see their keys; motions, search, Visual selection, and `y` still work. An editor that a host makes read-only in Insert mode stays in it: arrows and `Esc` work, and the host sees the other keys and a paste.
