# Markdown and source readers

`canopy-markdown` provides a terminal Markdown reader with Rendered and Source
views. Its table inspector, `canopy_widgets::TableView`, also works on its own,
and `canopy_widgets::TableReader` shows a standalone table in the layout the
reader gives an embedded one, with the same search.
Run the gyms with `cargo run -p gyms -- markdown` and
`cargo run -p gyms -- table`.

## Embed a reader

[`examples/reader`](../examples/reader) is a small application around one reader.
It shows a Markdown file, and follows a link to another file. Run it with
`cargo run -p reader -- FILE`. This page quotes its widget.

Register `Markdown` during setup:

```rust
impl Register for Reader {
    fn register(setup: &mut Setup) -> Result<()> {
        Markdown::register(setup)?;
        setup.add_commands::<Self>()
    }
}
```

Construct it with `Markdown::new(text, options)`, and mount it as a child. A host
that follows links also calls `serve`, which "Serve a reader" below describes:

```rust
fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
    let options = MarkdownOptions {
        follow_links: true,
        ..MarkdownOptions::default()
    };
    let mut reader = Markdown::new(read(&self.file)?, options)?;
    let wake = ctx.wake_handle(PollLifetime::Node)?;
    self.events = Some(reader.serve(&[EventKind::Follow, EventKind::Resource], wake));
    ctx.add_slot::<Document>(ctx.node_id(), reader)?;
    Ok(())
}
```

Preparation starts when layout gives the reader a width. A new width starts it
again before that frame paints, and the frame keeps the layout it has until the
new one is ready. A hidden reader keeps its layout too, so it prepares nothing
when it shows again at the same width.

Registration binds no keys. The reader's keys are a Luau script, which a host's
configuration runs with `markdown.default_bindings()`, or replaces with keymaps
of its own. The example runs it in `src/default_config.luau`, and binds one key
more, which returns to the file before. The script is
`crates/canopy-markdown/src/widget/bindings.luau`, and it lists every key that
this document names. It binds the navigation keys of the reader and of the table
that an inspector shows, because an inspector does not admit the keys of
`nav.default_bindings()`, which have no path. A TableView that a host mounts on
its own takes them from `nav.default_bindings()`.

The script also runs `table_view.default_bindings()`, which binds the other keys
of every TableView, in an inspector or on its own. A host that writes its own
keymaps calls that script itself, and calls it before it binds a key of an
inspector: at a table, the later of the two bindings wins. For the same reason, a
host that runs `markdown.default_bindings()` does not run the table's script
again, which would take `y` from the inspector's copy menu. A host with its own
keymaps also binds the navigation intents at
`**/markdown_inspector/**/table_view/**/`, but not for Home and End, which the
table's script gives to the ends of a row. The other keys of an inspector, apart
from its `y` and its copy menu, belong to its framework group, and bind at
registration. `ready()` reports whether the active view has caught up with
accepted input, geometry, and search. The outgoing view remains usable during
preparation.

Create one `MarkdownExecutor` per host and clone it into the `MarkdownOptions` of
all readers. The default options create a service for a single reader. Inspectors
share their reader's service. Hosts own shutdown; dropping a document cancels its
work without blocking the UI thread. A test takes `MarkdownExecutor::manual`
instead, which starts no thread, and finishes the waiting work itself with
`ManualExecutor::run_until_idle`.

For a stream, construct `Markdown::streaming(options)`, then call `append` with
complete UTF-8 chunks and `finish` with `FinishOutcome::Completed` or
`FinishOutcome::Aborted(reason)`. Append rejection leaves accepted input unchanged.
Finish interprets the final bytes as EOF; it does not invent a closing fence.
`replace` starts a new epoch and explicitly chooses Complete or Receiving input.

`replace` also says what to keep. With `Keep::Nothing`, the new text shows from
its start, or follows its tail while it still arrives. With `Keep::Place`, as
when a host loads a changed file again, the view, the block cursor, and the
current match return to the text that they were on, once the new text shows. A
reader that follows its tail goes on following. The reader finds a place by the
unchanged start and end of the two texts, and between them, by its line. The
place holds through several replacements before a text shows. The selection, an
inspector, a block editor with its draft, and the resources go in either case. A
text over the source limit is an error, and changes nothing.

`position` returns the place of the view, and `restore_position` returns to it.
A host can restore a place directly after `replace`: the position waits for the
text of its epoch to show. `select_block_at` waits in the same way, so a host
that opens a document at a place calls both at once. While a position waits,
another one, a move of the reader, or `follow` drops it. A reader that is hidden,
or that a modal covers, takes its position once it shows again. Until then,
`position` returns the one that waits, and a `replace` keeps it.

A host gives the keys to the reader itself, with `focus_when_admitted` or
`set_focus`. The reader passes them to the part that takes them: the open block
editor, or else the view that shows. Under a modal it chooses as the modal
closes, so a view or an editor that changed while the modal was open counts.
After a `replace` in Source, no view shows until the new text does. The reader
keeps the keys itself for that time, and then the view takes them.

Rendered is the default. `set_view_type` and `toggle_view_type` request a switch;
`view_type` reports the displayed view and `requested_view_type` reports its target.
An inspector, the block editor, and a pointer drag disable switching while they
last. A paused round trip restores the original position unless navigation
supersedes it. Following reveals the new view's tail. A parse failure still
permits an explicit Source view.

A status row below the document holds the Rendered / Source control, the
navigation mode, the lifecycle, and an action in progress. A host that
sets `MarkdownOptions::status_row` to false hides it, and shows what matters of
the same state from the reader's `Widget::status` items: a partial render, an
aborted or receiving stream, new bytes past a paused view, an action in
progress, and where a selected link leads. A notice reports a copy and a
failure, and the host reports a local link that it followed. A whole, current
document reports nothing.

## Show a short text

`MarkdownText` shows a short Markdown text at its natural height, such as a
note in a dialog. The host registers it with `MarkdownText::register`, and
changes it with `set_text`. The `notes` gym puts each of its texts in a frame of
the text's height:

```rust
let frame = ctx.add_child(parent, Frame::new().with_title(title))?;
let size = LayoutOverride::new()
    .flex_horizontal(1)
    .height(Sizing::Measure);
ctx.set_layout_override(frame, size)?;
ctx.add_child(frame, MarkdownText::new(text))
```

The text takes the width that its parent offers. Where the parent sets no
bound, it takes the width of a prose column. Its height is that of its lines,
with no blank row at the end, and an empty text has no rows. It lays out in
place, not on a worker, so a long document belongs in a reader. It takes no
focus and no keys: its links, images, and tables only show.

## Paint documents yourself

A host that lays out many documents in one canvas, such as a transcript, uses
the pipeline under the reader. It keeps two values for each document. A
`SourceStore` accepts the text, complete or as a stream. A `PreparedDocument`
parses the accepted text and lays it out for a `GeometryKey`.

`SourceStore::set_text` takes the whole text so far. A text that extends a
stream is appended, and any other text starts a new epoch. A host that receives
only the new part calls `append` with it. `finish` ends the stream.

`PreparedDocument::prepare` returns a `PresentationSnapshot`. It returns the
same one when neither the text nor the geometry changed. An append keeps the
parse of the blocks before it where it can, and only the blocks that changed lay
out again. So a host can call `prepare` for each document at each frame.

`PresentationSnapshot::paint_at` paints a document rectangle with its top-left
cell at a render point, so each document can sit below the one before it.
`end_caret` gives the cell after the last grapheme, where a stream's marker
goes. The host registers the styles with `canopy_markdown::register_styles`,
and wraps a paint in `Render::with_effect` to tint one document, such as
muted reasoning. Such a host shows the document only: objects, links, search,
and selection are the reader's.

## Reading and actions

The rendered view has two modes. Scroll moves the document. Interact is the
block cursor. A bar in the left margin, in the style `markdown/block/bar`,
marks each content row of one edit unit. At a width of three columns or less,
blocks have no margin. The unit's rows then take the cursor's ground,
`markdown/block`, instead.

`i` enters the block cursor. It marks the unit it marked before, if that unit
still shows, or else the first unit with a row in view. `j` and `k` move to the
next or previous unit, and `g` and `G` to the first or last. A unit that fits
in the view scrolls into view by the smallest move. A taller unit entered going
down shows its top at the top of the view. Entered going up, it shows its
bottom at the bottom of the view.

While the marked unit continues past the view, `j` or `k` scrolls and the
cursor stays. The step is a page less two rows, and at least one row. Page
keys, `Space`, and the wheel scroll freely. When the marked unit leaves the
view, the cursor marks the first unit with a row in view. A resize or a new
layout keeps the marked unit on its screen row where it can, and in view. A
click on a unit, and a search match that becomes current, move the cursor to
that unit.

`MarkdownOptions::resting_mode` sets where the view rests. With Scroll, the
default, `Esc` leaves the block cursor. With Interact, a new document opens in
the block cursor, and `Esc` keeps it.

`select_block_at` marks the unit that `units::unit_at` finds for a source
byte, and shows it. Before the document shows, the reader marks the unit once it
does. `selected_block` returns the marked unit.

The object cursor works inside the block cursor. `Tab` and `shift-Tab` move
it through the links, cards, and tables of the document, in source order, and
enter the block cursor from Scroll. The block cursor follows to the object's
unit, and a move to another unit drops the object. The active object takes an
accent-tinted ground, which spans the full width of a card or table.

`Enter` opens the active object. With none, it opens the marked unit's own
card, such as its code or table, or else the first object in the unit. `y`
opens the copy menu, which lists only what can be copied now. Its `t` (this)
and `Markdown::copy_item` copy the text selection, else the active object,
else the marked unit's exact source, and show only when there is one. Its `s`
(source) copies the whole document's exact source. `v` starts a text selection at the active
object, or else at the start of the marked unit. `Esc` clears the text
selection first, and then the active object. It then leaves the block cursor
if the view rests in Scroll.

A link opens an inspector first, which shows where it leads. The inspector's
Open key, `ctrl-o`, then follows it. With `MarkdownOptions::follow_links`, the
reader follows a link at once, and opens the inspector only for a link that it
cannot follow. The rendered view never cuts content vertically. Code and
source cards show every line; a line wider than its card clips at the card's
edge, and the pinned code inspector shows it whole. A table preview shows
every row and fits the reading width. Long values wrap within their columns
over as many lines as they need, while short and single-word columns keep their
widths. Accent labels and a heavy rule mark the header, and light rules separate
rows when any of them wraps. When prose would need columns too narrow to hold
it, the preview keeps the leading columns that fit, marks each line at its
broken right margin, and labels the table with the columns it shows. Completed
tables open a keyed TableView; a receiving trailing table remains literal source
until it closes. The table inspector shows every value in full: values wrap
within their columns, the columns fit the inspector's width, and the grid
scrolls sideways only when even narrowed columns do not fit.

A quote's rail runs unbroken down its whole length, through the blank rows
between its blocks and beside the code cards, tables, and rules it holds.
Adjacent quotes keep a gap between their rails.

Alerts take the colour of their tone on their rail and label. GitHub's five
kinds set the tones, and the common labels of other tools, such as Obsidian's
`info`, `success`, `question`, and `danger`, take the tone of the closest
kind. The docs of the `AlertTone` variants list them. The label stands before
the first line of text. It takes rows of its own above a card, an image, or
big text, and when it is wider than half the line. A marker must stand alone
on the quote's first line, as GitHub requires; an unknown label stays quote
text.

An inspector takes the reader's place: it covers the whole reader, its status
row included, with no frame or buttons of its own, and leaves the rest of the
host visible. A status row shows a prompt or the outcome of an action, and
hides otherwise. The inspector takes focus until it closes, and the document's
scrollbars hide while it covers the document. Its modal admits the host's
bindings scoped to the reader, and the keys of a menu they open, so a host's
menus still reach it; bindings with no path stay out, so a table keeps its own
keys. Its `y` opens the copy menu, where `t` (this) copies what it selects, or
else its whole content, `a` (all) copies its whole content, and the reader's
`s` (source) still copies the whole document. These, and the keys of its table,
are application bindings scoped to it, so a host can take the keys; its other
keys belong to its framework group. Its `Esc` clears a table's selection first,
and then closes the inspector. A menu the host opens over it shows its keys as
it does over the reader. A table numbers its rows while source shows line
numbers, so one preference toggles both. `Markdown::has_item` reports whether the reader has
an item to copy: its text selection, the active object, the unit the block
cursor marks, or what an open inspector selects, such as a table's cells.
`Markdown::copy_item` copies it.

Source preserves Markdown syntax, tabs, CRLF, and final-newline bytes. Its display
substitutes unsafe terminal controls, but exact copy uses accepted source ranges.

The reader copies through `Context::copy`, and opens a web or `mailto:` link
through `Context::open_url`. It asks the host for nothing. "Desktop" in
[architecture.md](architecture.md) says where each call goes: a test and a
headless run keep them in a log. A notice counts the lines of a copy, and an
error notice says why a copy or a link failed. A worker prepares the text of a
copy, so a large one does not block the UI. The text is what the user copied,
whatever arrives or changes before it is ready, but `replace` cancels a copy
that is not ready. A copy over `MarkdownOptions::copy_limit` bytes is refused
whole. The table inspector copies its cells at once, as a `TableView` on its own
does.

Only a local link needs a host: a wikilink, a `file:` URL, or a relative path
when the reader has no `base_url`. "Serve a reader" below says how a host takes
it. A link of any other scheme, such as `ftp:` or `javascript:`, opens nowhere,
and a warning notice says so. Parsing, painting, switching, and link inspection
never copy or follow anything.

The built-in search field matches case-sensitive literal text. A host with its
own search field, such as fh, sets `external_search` and drives the reader as
any `Searchable` view: `set_search`, `search_next`, and `search_status` of
`canopy_widgets::view_search`. A query is a `SearchQuery` of
`canopy_widgets::regex_search`, the one engine of the editor, the diff view, the
table reader, and a file search, so one query finds the same text in each. A
match lies in one line. A query that does not compile, is longer than 4096
bytes, or has a line break finds nothing, and the status gives the reason in one
line.

Rendered searches readable text, including omitted code and table cells; Source
searches raw Markdown. A worker finds the matches, so a search is pending until
they publish. The reader holds the query, and searches each new text and each
view that it switches to by itself.

When the matches of a new query publish in Rendered, the first match at or below
the top of the view becomes current, and the reader centres it, unless the
reader has moved or follows its tail since the query. A complete text without a
match ends the search for the first match, so the reader does not move when a
later text has one. While a text still arrives, the reader moves to the first
match that arrives, unless a `replace` puts another text in its place first.
With `Keep::Place`, a new query does not move the reader, and the match that was
current stays current, or the next one does. A position that a host restores
before the matches publish wins over the reveal. The first match still becomes
current when both wait for a new text.

The current match paints apart from the others, and the scrollbar
marks every row that holds a match. A match in a code line or a table cell
marks only the text it found, a match in a column the preview cuts marks the
margin that stands for it, and a table inspector opened on a match shows
the table's matches too. Source keeps no place, and does not jump until the
reader activates a match. Local fragment and footnote jumps keep a return
position.

## Serve a reader

A reader sends events to its hosts. `Markdown::serve` takes the kinds of event
that a host wants, and the wake handle of the host's node. It returns a
`ReaderEvents`, which the host keeps, and whose `take` returns the events that
wait, oldest first. A host can call `serve` before it mounts the reader.

| Kind | An event | With no host |
| --- | --- | --- |
| `Edit` | A `BlockEdit`, which the host applies to its own copy of the text | The text changes, and the reader records nothing |
| `Follow` | A local link that the user followed | The inspector shows where a local link leads, and cannot follow it |
| `Resource` | An image, the note of an `![[embed]]`, or a check of whether a local link names anything | Images and embeds show their text, and every link shows alike |
| `Jump` | The position that a jump within the document left, for the host's own history | The reader records nothing |

The reader wakes the host for each of its events. It also wakes every host for
each publication: a layout, matches, a change of view, or a failure. So a host
with its own search or status bar refreshes it without a timer. Read-only
queries do not wake a host.

One host at a time takes a kind, and several hosts can share a reader. A later
`serve` takes its kinds from the host before, which can still take the events
that wait for it. A host that drops its `ReaderEvents` ends its kinds.

A followed link and a resource request each have an id, which the host answers
with `Markdown::reply`. Keep the id through asynchronous work. The reader
ignores a second answer, and an answer for a replaced document.

The example takes the events in the `poll` of its widget. The reader makes no
request for a heading of another document. So the example holds the heading of a
link until the new text shows, and then calls `reveal_anchor`:

```rust
fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
    let events = self.events.as_ref().map(ReaderEvents::take);
    for event in events.into_iter().flatten() {
        match event {
            // The links after one that shows a file belong to the text
            // before.
            ReaderEvent::Follow(request) => {
                if self.follow(ctx, request)? {
                    break;
                }
            }
            ReaderEvent::Resource(request) => {
                self.resource(ctx, &request)?;
            }
            ReaderEvent::Edit(_) | ReaderEvent::Jump(_) => {}
        }
    }
    // The reader also wakes its host when a text shows.
    let anchor = &mut self.anchor;
    ctx.with_slot::<Document, _>(ctx.node_id(), |reader, ctx| {
        if reader.ready()
            && let Some(anchor) = anchor.take()
        {
            reader.reveal_anchor(ctx, &anchor)?;
        }
        Ok(())
    })?;
    Ok(None)
}
```

To follow a link, the example reads the file that the link names, relative to the
file that shows. The files are small and local, so it reads them in place. A host
of large or remote documents reads them on a worker, and answers later.

```rust
/// Show the file that a link names, or say why it does not show. Return
/// whether it does.
fn follow(&mut self, ctx: &mut dyn Context, request: FollowRequest) -> Result<bool> {
    let directory = self.file.parent().unwrap_or(Path::new(""));
    let file = directory.join(request.link.path);
    let reply = if file.is_file() {
        match self.show(ctx, file, request.link.fragment) {
            Ok(before) => {
                self.left.push(before);
                // The request went with the text that held the link.
                return Ok(true);
            }
            Err(error) => Reply::Failed(error.to_string()),
        }
    } else {
        Reply::Missing
    };
    ctx.with_slot::<Document, _>(ctx.node_id(), |reader, ctx| {
        reader.reply(ctx, request.id, reply)
    })?;
    Ok(false)
}
```

Here `show` reads the file and calls `replace`, which drops the open requests of
the text before. So only a link that shows no file needs a reply. A user reads the
reason in a notice, and the text stays.

| Reply | To a followed link | To a link check | To an image or a note |
| --- | --- | --- | --- |
| `Found` | The action ends | The link shows as live | The block says "nothing to show" |
| `Missing` | An error notice, "nothing named PATH" | The link shows faint | The block says "not found" |
| `Image`, `Text` | As `Found` | As `Found` | The block shows the image, or the section of the note that the link's anchor names |
| `Refused` | A warning notice with the reason | As `Found` | The block says the reason |
| `Failed` | An error notice with the reason | As `Found` | The block says the reason |

The reader asks for each resource once, when a Rendered layout first needs it,
and never asks for a remote one. `recheck_resources` asks again for the
resources that the host picks, by kind and destination, as when files change.
What shows stays until the new answers come. A followed link waits for the
copies before it, because the host can replace the document to follow it.

At most 16 copies and followed links wait together, and 32 jumps. At most 8
resource requests wait, and a document asks for at most 512. `replace` removes
the waiting events of the old document, except the edits. An edit of the text
removes the followed links and the jumps.

## Edit units

`canopy_markdown::units` divides a document into edit units for editing a
block at a time. An edit unit is the whole source lines of one block of a
`DocumentSnapshot`. So it keeps the markers of the block's quotes and lists.
Blocks whose lines overlap make one unit of kind `Merged`. Text with no block,
such as a link reference definition or a lone block id, has no unit.

Units come from the document alone, not from its layout. `edit_units` reads
them from a document. `parse_units` parses raw text into them, as for an
editor's text.

A unit's range starts at the start of its first line. It ends at the end of
the text of its last line, before that line's terminator. So a splice of a unit
never splits a CRLF pair, and the terminators inside the unit are part of it.
`unit_at` returns the unit that holds a byte, or else the next unit, or else
the one before. The end of a unit's last line counts as inside it. `unit_at`
returns none only for text with no units.

Each unit has a kind and its own text: the bytes that a spoken replace
changes. `replace_own_text` builds the splice that replaces them, and keeps the
structure of the block:

| Kind | Own text | A replacement |
| --- | --- | --- |
| Paragraph, list item, footnote | The text after the markers of the first line | New lines take the prefix of continuation lines |
| ATX heading | The text between the `#` marks and any closing marks | Line breaks become spaces |
| Setext heading | The text lines, without the underline | Line breaks become spaces |
| Callout of only its title | The title | Line breaks become spaces |
| Fenced code | The lines between the fences | New lines take the prefix of code lines |
| Indented code | The code lines | New lines take the indent |

The prefix of continuation lines keeps quote markers. It turns a list marker,
a task box, or a footnote label into blanks, so each column stays where it
was. Line breaks take the unit's terminator, and line breaks at the end of a
replacement go, except in code. Tables, rules, HTML blocks, front matter,
images and embeds alone in their paragraphs, source cards, and merged units
have no own text. An edit of the whole unit still works on them.

An editor counts in lines and columns, not in bytes. `block_at` returns the
`Block` at a cursor: the range of its whole lines, and the range of its own text.
In a Markdown text, the block is the edit unit whose lines hold the cursor, and
`Block::of` makes one from a unit, such as the one that `selected_block`
returns. In any other text, the block is the paragraph at the cursor, the lines
between blank lines, and all of it is its own text. A cursor on a blank line has
no block. `replace_block` returns the range that a replace of a block's own text
changes, and the text that goes there. It returns none when a Markdown text no
longer holds the block. `paragraph` and `range_of` are the parts of these
functions that take bytes.

Markdown is not local, so an edit can change the kinds of the units before
it. For example, a `===` line under a paragraph makes it a heading. The bytes before the edited
unit do not change.

## Edit a block

`MarkdownOptions::block_editor` holds the `EditorConfig` of an editor that
edits one unit in place. Without it, the reader cannot edit. The editor is
Canopy's own `Editor`, with Markdown highlighting. Run the example with
`cargo run -p gyms -- blocks`.

`e`, or `edit_block`, opens the editor on the marked unit's source, at the
start of the unit's own text, and a vi editor in normal mode. While the editor is open,
the reader's body is a column of three parts: rows of the rendered document
above, the editor, and rendered rows below. The editor takes the screen row
of the unit's first row, so the text does not jump. It moves up only as far
as it must to fit, and grows with its text up to the height of the view. A
bar in the style `markdown/block/editing` marks its rows. A unit that starts
above the view puts the editor at the top, on the line of the first row that
showed, or, when the reader cannot map that row to its source, on the line
at the same fraction of the unit. With no unit, `e` opens an empty editor at
the end of the text, and its commit adds the line breaks that start a new
block. A resize lays out the same text again around the editor.

The editor wraps prose where the reader wraps it: at the prose width, and only
after blanks. A paragraph of plain text keeps its rows. Code, tables, and
the other cards take the body width. Source that the reader shows otherwise,
such as inline markup or the line breaks inside a paragraph, shows as written.

`a`, or `append_block`, opens an empty editor after the marked unit, in insert
mode for a vi editor. The editor takes the screen row where the next unit
started, with the rows between the two units above and below it, so it shows
as a block of its own. Its commit puts the text after the unit as a new block,
with a blank line between them, and a blank line after it when a line follows
with none. Each line takes the prefix of the containers of the unit's first
block: a marker for each quote, the indent of a list item's text, and four
blanks for a footnote. So a new block after a quoted paragraph is a paragraph of
the same quote, also when the paragraph leaves out the quote markers. The indent
of the block itself, as of indented code, is no part of the prefix. After the
text of a list item, the new block is the next item of the list instead, and the
editor opens with its marker; a text without that marker is a paragraph after
the item. A blank text adds nothing. A fence or raw HTML block that runs to the
end of its container takes the new block in, as it would take any text after it.
The block cursor then marks the new block. With no unit, `a` opens the editor at
the end of the text, as `e` does.

`d`, or `delete_block`, deletes the marked unit as one edit, with the blank
lines that set it apart on one side. With blank lines on both sides, the side
with fewer quote markers stays, as it sets apart more blocks. With text on both
sides, a blank line of the unit's quotes takes its place, unless the unit is a
list item right after another. A blank line after a fence that nothing closes
joins its code and sets nothing apart. So after such a fence, only a blank line
that ends the quote or the list item of the fence stays or takes the unit's
place. Only the unit's own lines go, so a nested list loses its parent item. The
block cursor then marks the next unit, on the deleted unit's row, or else the
unit before it.

The editor sits outside the paths of the reader's bindings, so the reader's
keys never reach it, and `/` and `ctrl-r` are the editor's. The reader's own
search field closes, and its search, Source view, and inspectors wait until
the editor closes. `Esc` that the editor does not take commits: in vi normal
mode with nothing pending, and in a text editor at any time. `ctrl-x` in
the editor discards the changes, and asks first when there are any. It acts
before the editor reads the key, and elsewhere the key stays the host's. The
reader owns the question, so it works in any host.

A host drives the editor from its own commands too. `block_editor` returns
the editor while it is open, so a host can put text in it. `commit_block`
and `discard_block` end the edit. `block_draft` returns the edit that a
commit would make now, so a host can save the document as it would be after
it. `checkpoint_block` then marks the editor's text as kept: a later discard
returns to it, and commits it when it differs from the text before the edit.
`lock_blocks` with a notice stops every change through the reader, which
includes opening the editor, while a host needs the text to stay as it is,
and `None` lifts the lock. Each change of the user that the lock refuses,
from `e`, `a`, `d`, `Esc`, `ctrl-x`, or a script's `edit_block`,
`append_block`, `delete_block`, `commit_block`, or `discard_block`, shows the
notice as an info notice, so the user learns why nothing happened. A refused
`apply_edit` returns its error to its caller and shows nothing. The lock is the
host's alone: no script command sets or clears it, and a script reads it with
`blocks_locked`.

A commit with changes sends a `BlockEdit` to the host that takes `Edit` events:
the epoch of the text that its range addresses, the byte range, and the new
text. A commit with no change sends nothing. `apply_edit` makes the same edit
with no editor, for a host that edits a block another way, such as by voice. An
edit of an old epoch, a range off character boundaries or across a CRLF pair, or
a text past the source limit changes nothing and returns an error. The host
applies each edit to its own copy of the text, in order. An edit waits for its
host even when the dispatch that made it fails. `accepted_source` returns the
reader's text, with every edit in it.

A host that cannot take an edit puts its own text back:
`replace(ctx, DocumentInput::Complete(text), Keep::Place)`. The view and the
block cursor stay where they are, on the text without the edit. `replace` keeps
the edits that still wait, and returns the new epoch. An edit of an earlier
epoch is for the text that went, so the host drops it. The words that the user
wrote are in the refused `BlockEdit`, and only there, so the host says why it
refused them. When a host knows beforehand that it can take no edit, it locks
the reader instead, so the user writes nothing in vain.

An edit does not go through `replace`. The reader takes the new text as a
new epoch, but keeps the frame on screen: the editor, or the rendered rows
of a direct edit. When the new layout shows, the block cursor marks the unit
at the edit's first byte, or at the first line of a new block, on the screen row where the frame showed the edited
block, and the editor closes. That is the editor's row, which it may have
left to fit its text, or the unit's row, which is the top row for a unit
that starts above the view. Until then, `j`, `k`, `e`, and the pointer do
nothing. When the edit leaves no units, the cursor marks none. Each edit
parses and lays out the whole document again.

## Bounds and automation

Options bound accepted source, semantic nodes/depth/table cells, automatic syntax
work, search results, copied payloads, and inactive layout caches. An oversized inactive layout is evicted while semantic
identity and view positions are retained. The cache budget is separate from active
source, semantic models, Editor buffers, in-flight jobs, inspectors, and host
payloads.

The commands `state`, `object_window`, and `search_window` return bounded,
revision-addressed records: a `MarkdownState`, an `ObjectWindow`, and a
`SearchWindow`. The records are Rust structs in `canopy_markdown::records`, and
Luau types of the same names. A window holds at most 128 items, and a text in a
record at most 256 bytes. A field is nil when the reader has nothing for it.

State includes publication, follow, the marked unit, inspector readiness, search
coverage, and conservative resource categories. The marked unit gives its range,
own text, kind, and rows. State also gives the range of an open block editor, the
number of edits that wait, and whether the host locks blocks. It never returns
the full source; `accepted_source` does, in Rust. Each match has an address of
one shape in both views, whose `kind` is `source_bytes`, `unit`, `line`, or
`table_cell`. The `select_block_at` command marks a unit from a script.

The default crate feature enables syntax highlighting. With default features
removed, both views retain reading, search, selection, and copy. The crate
enables the `graphics` feature of `canopy-widgets`, which draws its images, and
does not require the `terminal-widget` feature.

Built-in syntax colors follow the current palette in both views and code
inspectors. Theme changes reuse prepared text and geometry. Fence grammar
selection uses the shared resolver, including Luau, grammar names, and fence
attributes such as `rust,ignore`; unknown languages remain plain text.

## What a host owns

A host uses the crate at one of four levels:

| A host that | uses |
| --- | --- |
| Shows documents to read, such as fh | `Markdown`, with one `MarkdownExecutor` for all of its readers, and `Markdown::serve` for the links and the images |
| Edits documents, by hand or by voice | The same, with `block_editor` or `apply_edit`, and `units` for its own copy of the text |
| Shows a note in a dialog or a panel | `MarkdownText` |
| Lays out many documents in one canvas, such as a transcript | `SourceStore`, `PreparedDocument`, and `register_styles` |

At every level the host owns the text: it loads and saves files, bounds what it
reads, and decides what a local link may reach. A file that a host reads in
part shows in Source, and the host says outside the text that it is partial.
The worker lane, the search, and the Source view have no API of their own: a host
drives them through the reader.

## Checks

The `testing` feature shares Proptest strategies with other tests: a grammar
of documents, hostile edits, and the parser's spec examples. Its `check_units`
and `check_edit` check the invariants of edit units against a slow reference,
and `EditCheck` checks a direct edit through a reader: its refusals, its new
text, the edit it sends, and the block cursor's new place. The fuzz
targets `markdown_units` and `markdown_edit` run these checks on any text,
with `cargo xtask fuzz TARGET`, from seeds of the spec examples and of the
regressions of the property tests. Its `Schedule` drives a harness with the manual
executor and a manual clock: `schedule` generates steps that run turns,
start, finish, or reject held work, and advance the clock, and `pump`
finishes all work until each reader shows its current text. Its module `lane`
exports the worker lane and the Source view for the qualification bench, and
for nothing else. Routine runs use a fixed seed. `cargo xtask soak` runs the
property tests with many cases and random seeds, and keeps each failure in the
test's `proptest-regressions` file.

The tracked gym smoke suites live in `examples/gyms/markdown-smoke` and
`examples/gyms/table-smoke`, and `examples/gyms/scripts/notes.luau` checks the
notes gym. Gallery scripts cover both representations, inspectors, streaming
transitions, narrow sizes, and TableView. See the
[qualification harness](../crates/canopy-markdown/benches/README.md) for
reproducible latency and memory workloads. Correctness tests use controlled
work completion; performance measurements run separately in release mode.
