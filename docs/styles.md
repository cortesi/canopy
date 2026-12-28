# Stock widget styles

One rule names every stock widget's styles:

- A widget's style prefix is its own node name, also when its parent gives the
  node another name.
- Leaves, composites, and surfaces push that name as a layer and paint bare
  part roles beneath it.
- Containers around foreign content push nothing and paint `<name>/<part>`,
  so the content keeps its own resolution.
- A widget never does both.
- Cursor rows paint `roles::selection(active)`.

`canopy::style::roles` holds the shared part names:

| Role constant | Paint path | Example rule |
| --- | --- | --- |
| `roles::TEXT` | `text` | `button/focused/face/text` |
| `roles::BACKGROUND` | `background` | `input/focused/background` |
| `roles::BORDER` | `border` | `button/focused/border` |
| `roles::KEY` | `key` | `status_bar/key` |
| `roles::PROMPT` | `prompt` | `input/focused/prompt` |
| `roles::TITLE` | `title` | |
| `roles::THUMB` | `thumb` | |

Widgets that push their layer: `button`, `input`, `picker`, `menu`, `palette`,
`confirm`, `prompt`, `help`, `dialog`, `notice_log`, `status_bar`, `search_bar`,
`search_progress`, `selector`, `dropdown`, `dropdown_popup`, `editor`,
`diff_view`, `spans`, `sparkline`, `meter`, `big_text`, `column_chart`, `pane`,
`inspector`, and `logs`. Widgets that paint prefixed paths: `frame`, `tabs`,
`columns`, `table`, and `root`.

A parent can put a layer around a child with `Child::with_layer`. The layer is
outside the layers that the child pushes, and it covers the descendants of the
child. Use it to style a part that is a plain `Container`, which pushes nothing.
`Picker` puts the `picker` layer around the column in its dialog in this way, so
the frame of the dialog keeps the `dialog` rules.

`pane` is a surface for foreign content. It pushes `pane` to fill its
`background`, and then the name that its host gave it, so its content resolves
under that name.

`logs` is the log panel of the inspector. It paints `error` for an update that
failed.

The built-in themes are captured in `crates/canopy/src/core/style/themes.golden`.
Set `UPDATE_GOLDEN` when running the style tests to rewrite that capture from
the themes rather than editing it.

## Styled text

`canopy::text::Span` is text in one style, and `SpanLine` is a line of spans.
`Span::new(style, text)` names a style path, and `Span::plain(text)` takes the
`text` part. Every API that takes styled text takes spans. The two painters
differ in what a style gives:

- `Render::spans` paints each span as `Render::text` does, with the ground and
  the attributes of its own style.
- `Render::spans_over` takes the foreground from each span, and the ground and
  the attributes from one base style. Use it for a row that keeps its ground,
  such as a selected one.

Both cut at the end of the line and return the columns that they painted.
`SpanLine::fit` cuts a line to a width at either end, by the same rules as
`Truncate`. The marker of the cut takes the style of the span beside it.
`SpanLine::pad` adds blanks up to a width.

## Cursor roles

A cursor names what it means with a role, and the theme decides how the role
looks. A role resolves like a style path: `cursor/vi/insert` falls back to
`cursor/vi`, then to `cursor`. Each `CursorLook` has a shape, a color, and a
motion:

| Role | Shape | Color | Motion |
| --- | --- | --- | --- |
| `cursor` | block | `fg` | blink |
| `cursor/text` | block | `fg` | blink |
| `cursor/vi/insert` | block | `green` | blink |
| `cursor/vi/normal` | block | `blue` | steady |
| `cursor/vi/visual` | block | `magenta` | steady |
| `cursor/inactive` | block | `fg` mixed 35% into `bg` | steady |
| `cursor/terminal` | block | set by the child program | set by the child program |

Canopy draws only shapes that it can draw exactly on every cell. A block fills
the cell with the cursor color, and the grapheme takes the candidate color with
the highest WCAG contrast: the ground, the text color, black, or white. An
underline colors the grapheme and underlines it. A child terminal program's bar
becomes an underline.

Add looks for a theme with `Setup::cursor_looks`. The rules apply over the
built-in looks now and after every theme switch. `Canopy::set_cursor_look`
and Luau `canopy.set_cursor_look(role, look)` replace parts of a look in every
theme. Luau `canopy.cursor_look(role)` returns the look of a role in the current
theme. A role without a look of its own has that of its parent role.

## Motion

`Paint::Animated` holds an `Animation`: colors at stops over one run, like the
stops of a gradient over space. `Repeat` sets what follows a run, `Easing` how
time maps to the stops, and `AnimationStart` when the first run starts: at the
epoch that all animations share, or at the first frame that shows the animation.
`Easing::Hold` keeps each stop until the next one. `Animation::fade`,
`Animation::pulse`, and `Animation::blink` build the common cases.

`GradientSpec::with_drift` moves a gradient across its rectangle. A
`Drift::Slide` gradient slides across once in each period and wraps around. A
`Drift::Sweep` gradient swings to and fro, and slows at each edge. A sweep of
a gradient whose ends match shows a crest that runs back and forth, which suits
a busy indicator.

Repeating motion holds at rest while the terminal lacks focus, and after five
minutes without input, so an application left open wakes for nothing. An
operator who reads or thinks gives no input, so the idle pause is long. The
primary cursor stops blinking and shows steady after ten seconds without input,
as desktop cursors do. A busy indicator must move while the operator waits, so
its animation or gradient takes `with_pause(Pause::Never)`.

A rule takes an animation where it takes a color. This rule of the motion gym
fades from one color of the palette to another and back every two seconds:

```rust
.bg(
    "motion/pulse",
    Animation::pulse(p.blue, p.magenta, secs(2.0)),
)
```

Frames show every animation at rest: the last stop of a single run, and the
first stop of a repeating one. Colors mix in OKLab by default, so equal steps
look equal. `Mix::Oklch` takes the shorter way around the hue circle, and
`Mix::Rgb` mixes the sRGB channels. `Color::mix` mixes two colors in any of
these spaces.

`Context::set_effect` changes the colors or attributes of a node and its
descendants, and `None` removes the change. Each owner of an effect sets it
under a key of its own, so two owners can change one node without a conflict.
The effects of a node apply in the order in which their keys were first set. A
replacement keeps the place of its key, and a key that is set again after its
removal goes last. The style gym uses this to dim its pages after the effect
that the operator chose for them:

```rust
ctx.set_effect(pages, EFFECT, chosen)?;
if self.modal_visible {
    // The modal dims the pages as the chosen effect shows them, so
    // the dim applies last.
    ctx.set_effect(pages, DIM, None)?;
    ctx.set_effect(pages, DIM, Some(effects::brightness(0.5)))?;
}
```

The runtime applies `effects::modal_dim()` after the widget's effects. The
covered view reaches `effects::MODAL_DIM` brightness in the frame that opens
the modal. Closing it restores the view in the same way.

`effects::transition(effect, duration)` fades each color from its value to the
value of another effect. The fade starts with the first frame that shows it,
so set the effect once, and keep it for as long as it applies. Reserve
transitions for animation that leaves interaction feedback immediate.

## Themes and widget styles

`canopy::style::themes` holds the built-in themes: `default_dark`, `dracula`,
`gruvbox_dark`, `solarized_dark`, and `solarized_light`. Each returns a
`Palette` of role colours, such as `fg`, `accent`, `panel_bg`, and the named
`green` and `red`. `Palette::style_map` builds the rule set every built-in
theme shares. The `Theme` enum names the same themes: `Theme::ALL` lists them for
a choice of themes, `Theme::palette` returns the palette of one, and Luau
`canopy.set_theme("dracula")` switches to one.

Style application and widget-crate paths from the palette rather than from
colour constants. An application passes a function of the palette to
`Setup::widget_styles`, as `examples/hello` does with
`setup.widget_styles(install_styles)`:

```rust
/// Install the per-element styles from the active palette.
fn install_styles(palette: &Palette, rules: StyleRules<'_>) {
    rules.fg("hello/greeting", palette.accent).apply();
}
```

The rules apply over the theme at once, and again after every
`Setup::set_theme` or `Context::set_theme`, so a switch keeps them. Edits made
through `Canopy::style_mut` do not survive a theme switch.

A rule that puts one color on another can derive the pair from the palette and
a contrast target, so it reads in every theme. `Color::contrast_ratio` gives
the WCAG ratio of two colors. `Color::with_contrast(others, ratio)` moves a
color's OKLCH lightness away from `others`, just far enough that it reaches
`ratio` on each of them. It keeps the hue, and gives up chroma only where sRGB
cannot show it. Where white or black still falls short of `ratio`, the color
becomes white or black. So the style gym asks its badge for no more contrast
than the theme gives its own text:

```rust
/// Style the badge sample, which puts the theme's text on its accent.
fn badge_rule(palette: &Palette, rules: StyleRules<'_>) {
    // The ground is the accent, light or dark enough that the text reads on it
    // as well as on the theme's own ground, up to WCAG AA.
    let target = palette.fg.contrast_ratio(palette.bg).min(4.5);
    let ground = palette.accent.with_contrast(&[palette.fg], target);
    rules
        .fg("app/badge", palette.fg)
        .bg("app/badge", ground)
        .apply();
}
```

## Fields and results

A text field beside a result list must show which part takes the keyboard.
Retain the query and selected row when focus moves between them:

- The active field paints its whole row, including empty space. Its prompt
  uses the accent and bold text, and its caret marks where typing lands.
- The inactive field keeps its text visible with subdued colors and no caret.
- The active list gives its selected row the accent background. An inactive
  list retains that row with a subdued background.

`Input` applies the field treatment automatically from its actual focus. All
built-in themes supply both states. Use `Input::new("").with_prompt(" Glob: ")`
to add a visible, noneditable prompt. The prompt participates in measurement
and cursor placement but does not change the value or semantic label.
`Input::set_active` lights a field that a composite writes into while its
focus stays elsewhere; without focus the field draws its own caret.

A field whose value the owner cannot use is invalid. `Input::set_error` shows
what is wrong in a second row under the field, until the next edit.
`Input::set_invalid` marks the field with no message. The value takes the
foreground of `input/invalid/text`, and the message that of
`input/invalid/message`. While the field takes keys, the paths are
`input/focused/invalid/text` and `input/focused/invalid/message`. The ground and
the attributes stay those of the field. The built-in themes give all four paths
the red of the palette.

A `SearchProgress` row under the results keeps the count in sight while the
results scroll. It pushes `search_progress` and paints `text`: a spinner while
the search runs, then what the search found. The built-in themes give the text
a quiet colour and no ground, so the row takes the ground of the pane that
holds it.

Custom lists can paint their selected row with `roles::selection(active)`.
It returns `selection` or `selection/dimmed`, both supplied by the built-in
themes. Usually `active` is `context.is_focused()`. A composite that routes
keys through an owner must instead use that owner's actual active part. Being
an ancestor of the focused field does not make the result list active.
Unselected rows keep their normal item styles. In a list on
`canopy_widgets::rows::Rows`, `VisibleRow::selected` names the selected row.

`Picker` follows this pattern for its filter and list. Its list uses the
shared selection role, and its filter is an `Input` the list lights while it
takes filter text, so it resolves `picker/input/*` before the plain `input/*`
paths. Use the standard roles instead of copying a
second focus state into every row or resetting selection when focus moves.

An item of a `Picker`, a `Selector`, or a `Dropdown` can show its label in styled
spans through `ItemLabel::spans`, such as a name in one colour and a badge in
another. The style of a span is a role, and the list paints the span with that
role beneath the style of the row: `text/<role>`, `muted/<role>`,
`selection/<role>`, or `chosen/<role>` in a `Selector`. A span takes its
foreground from that path and the ground of the row. A role without a rule
takes the style of the row, so a muted or selected row reads as one unless a
rule such as `muted/badge` keeps a colour. In a label too wide for the list,
the spans keep their roles up to the cut. Spans that do not join to the label
do not show, and the label shows as one span.

## Tabs

`Tabs` paints a bar above its pages, and `TabBar` paints the bar alone. Both draw
one of two looks, chosen with `with_look`:

- `TabsLook::Solid`, the default, is one row tall. The bar fill uses `tabs/bar`,
  each label uses `tabs/tab`, and the active label uses `tabs/tab/active`.
- `TabsLook::Bordered` is three rows tall, with a box of the given glyphs around
  each label. The bar fill uses `tabs/box`, each label uses `tabs/box/label`, and
  each box uses `tabs/box/border`. The parts of the active tab add `active`, such
  as `tabs/box/border/active`.

A bar wider than its view scrolls to show the active tab whole, and by no more
than that takes.

While focus is within the tabs, the paths of the active tab add `focused`, such
as `tabs/tab/active/focused`, which falls back to `tabs/tab/active`.

## Tables

`TableView` and `TableReader` push no layer. Both fill their area with `table`,
paint cells with `table/cell`, the cell under the cursor with `table/cursor`, and
the lines between cells with `table/separator`. The rest differs:

- `TableView` paints its header with `table/header` and its row numbers with
  `table/gutter`. Selected cells use `table/selection`. The scroll bars use
  `table/scrollbar` and `table/scrollbar/thumb`, and the field that takes a row
  and a column uses `table/prompt`.
- `TableReader` paints its header with `table/flow/header`. The line that names
  the columns in view uses `table/label`, and a mark of cut columns uses
  `table/more`.

Each widget installs rules for these paths from the palette when it registers.
`table/cell` has no rule, so a cell takes the style of `table`.

## Charts

The `chart` module paints stacked bars and columns to an eighth of a cell, and
the chart widgets build on it. A segment of a bar takes the foreground of its
style path. Where two segments meet inside a cell, the cell shows the first as
its foreground and the next as its background. A column that grows down swaps
the two, because it draws the top of a cell with the lower block of the rest of
the cell. Cells that no segment fills are blank on the ground: the background of
the empty path beneath the layers. A gradient on a segment's style spans the
whole bar, so its colour at a cell tells how far along the cell is. A segment
built `with_shade(Shade::Value)` takes one colour instead: the colour of that
gradient at the segment's exact end. A gradient along the bar then maps values
to colours finer than a cell, so a sparkline three rows high still shows each
level in its own colour. `Paint::resolve_within` resolves a paint anywhere in a
cell for such uses.

- `Sparkline` pushes `sparkline`. Its bars paint `bar`, and a missing value
  paints `·` in `gap` among them. `Sparkline::with_shade` sets the shade of
  the bars. Its braille line paints `line`, and a missing value breaks the
  line.
- `Meter` pushes `meter`. A single value paints `fill`, the rest of the bar
  paints `track`, and the label paints `label`. Stacked values and markers
  paint the style paths they name, such as `marker`. The block look draws to
  an eighth of a cell, and a gradient on `fill` spans the whole bar. The line
  look, `MeterLook::Line`, draws a heavy line in whole cells over a line
  track, and each run takes the paint of its own path.
- `Spans` pushes `spans`. Each span paints the style path it names, and the
  fill between the left and right spans paints its own path, such as `rule`.
- `BigText` pushes `big_text`. A plain span paints `text`, and a span with its
  own path paints that path, so a value can dim its unit with a rule such as
  `big_text/unit`. The `text` part also paints the rest of the area, and a
  gradient spans the whole block of text. See [Big text](#big-text).
- `ColumnChart` pushes `column_chart`. The axis rule paints `axis`, the axis
  and gutter labels paint `label`, a reference line paints `reference`, and the
  cursor and hover marks paint `cursor`. Segments and markers paint the style
  paths they name. The cursor column mixes its colours toward the foreground of
  the empty path, and a muted column mixes them toward the ground, so both keep
  the two tones of each cell.

The built-in themes paint bars, lines, and fills in the accent, tracks in a
faint tone near the ground, gaps, labels, and meter markers quietly, rules of
spans in the frame colour, and large text in the foreground. A column chart draws its axis in the frame colour, its reference
lines faint, and its cursor in the accent.

## Status bars

`StatusBar` is a container for one row. It pushes `status_bar`, fills its
`background` on the bar's ground, keeps the widgets added with
`StatusBar::with_left` at the start, and pins the widgets added with
`with_right` to the end. A bar too narrow for both cuts the status at the start,
and keeps one column blank between the two. Everything in the bar resolves
beneath that layer, so a plain `Text` resolves `status_bar/text` and inherits
the `status_bar` ground, and `KeyHint` paints `key` and `text` for its two
parts. The built-in themes give the bar the panel ground, its text a quiet
label, and hint keys the accent.

A `KeyHint` names an action, not a key. `KeyHint::for_command(call, label)` and
`KeyHint::for_intent(intent, label)` resolve the key through binding discovery
when the hint mounts and whenever a binding, the mode stack, or the focus
changes, so a rebind updates the hint. `Root::register` installs that resync; an
app without `Root` calls `KeyHint::register`. A hint whose action no key reaches
takes no room, and its gap goes too. `Context::set_hidden` hides a hint with a
key or without one. While a modal is open, the hints outside it keep their keys.

A widget exposes status through `Widget::status`, which returns
`canopy::status::StatusItem`s. An item is a line of spans that gathers at the
start or the end of a status line, keeps its place by its priority, and may
give a compact form. A `StatusLine` asks its
source widgets for their items as it renders, so it follows their state with no
update calls. When the items do not fit, it shortens the item of lowest priority
that has a compact form, and otherwise hides it. Each span resolves its style
path under the line's layer, so inside a `StatusBar` a span in the style
`value` resolves `status_bar/value`. The built-in themes style the roles `label`,
`value`, `unit`, `separator`, `warning`, and `badge`.

## Selectors and dropdowns

`Selector` pushes `selector`. The cursor row paints `roles::selection(active)`,
the chosen item paints `chosen`, a muted item paints `muted`, and other items
paint `text`. The built-in themes define `selector/chosen` and `selector/muted`;
the cursor takes the shared selection colours.

`Dropdown` pushes `dropdown`, and paints the chosen item as `text`, or as `muted`
for a muted item. The `▼` after it paints `text`, or `muted` in a dropdown
without items. The popup pushes `dropdown_popup` and fills `background`. It holds
a `Frame` and a `Selector`, so its parts resolve `dropdown_popup/frame` before
`frame`, and `dropdown_popup/selector/chosen` before `selector/chosen`.

## Diffs

`DiffView` pushes `diff_view` and paints `context`, `added`, `removed`,
`header`, `gap`, `missing`, `separator`, `message`, `text`, and `title`. The
built-in themes colour added rows green, removed rows red, headers with the
accent, and gaps muted. A view of several diffs names each with a `title`
line, which the themes draw bold on a band across the view. Text in place of
a diff, such as a commit message, takes the view's own colours.

## Notices

Every notice shows as a toast: a card that paints `root/toast/info`,
`root/toast/warning`, or `root/toast/error`, and its edge at the left with
the same path and `edge`, such as `root/toast/error/edge`. The built-in themes
give the card the raised element ground, so it reads as floating over the
application. The edge takes the level's color as its ground: the accent for
info, the yellow role for a warning, and the red role for an error. Info text
takes the foreground, warning text the yellow role, and error text the red
role. A repeated notice's count, such as `×3`, paints `root/toast/count`,
which the built-in themes give the accent so it reads apart from the message.

The notice log panel pushes `notice_log` and paints `panel`, `age`,
`placeholder`, `count`, and one role for each level: `info`, `warning`, and
`error`. The built-in themes set the panel on the panel ground like help, mute
the ages, color warnings yellow and errors red, and give a repeat's count the
accent.

The command palette pushes `palette`. Its frame takes the `dialog` rules, its
field those of `input`, and its rows those of `menu`.

## Images

`ImageView` draws its image in block mosaics. Each cell is an 8×8 matrix of the
image, and the view matches it to the symbol and the two colors that reproduce
it with the least error. The symbols come from the tier that the application's
glyph setting allows (see Block mosaics), or from the view's own tier, set with
`with_tier`.

`ImageView` keeps the alpha of its image. The view lays the image over the
ground of the `background` style, in linear light, so a transparent image, such
as a logo, shows the ground of whatever holds it, and so does the area around
an image that does not fill its view. The effect stack then acts on both colors
of each cell alike, so an effect that dims the view dims the whole image, and
the view does not match the image again for it. `ImageView::from_bytes`
decodes an image an application embeds, and `with_focusable(false)` keeps a
decorative image out of keyboard traversal.

## Block mosaics

Image views, font banners, and big text draw with block mosaic characters. The
symbols form tiers, each holding the one before it:

- `Halves`: the upper half block, two pixels to a cell.
- `Quadrants`: the quadrants and the left and right halves.
- `Blocks`: every block element of U+2580 to U+259F except the shades. Nearly
  every terminal font has them.
- `Full`: the block elements, plus the octants, sextants, one-eighth bars,
  and smooth mosaics of Symbols for Legacy Computing. They draw finer edges,
  and this is the default tier. Some fonts lack them.

Canopy cannot detect which symbols a terminal draws well, so the application
sets it with `Canopy::set_glyphs`, or `canopy.set_glyphs` in Luau: `full`,
the default, or `blocks`, for a font that lacks the mosaics. A widget with a tier of its own ignores the setting,
which lets a gym compare the tiers side by side. The image viewer gym,
`cargo run -p gyms -- imgview IMAGE`, also draws a chart of the glyphs that
each tier uses, where a glyph that the terminal draws at the wrong width breaks
its row.

## Big text

`BigText` draws text in bitmap faces with half blocks, or with octants where
the full glyphs allow them. The faces form a ladder: `BigFace::Compact`,
Canopy's own numerals five pixels high with the letters of Tamzen 5×9, then the
seven sizes of Tamzen, from 5×9 to 10×20. Each face draws at any integer scale,
where one font pixel is that many columns by that many half rows. On the octant
grid of `BigGrid::Octant`, one font pixel is that many half columns by that
many quarter rows, so the ladder gains a step between each two half-block
scales. At an even octant scale the text draws exactly as half blocks draw it,
so a fit takes octants only where an odd scale gives larger capitals. Every face and weight draws printable ASCII, the Latin-1
letters, the light box-drawing lines, and `× ÷ ≤ ≥ ° · — … ↑ ↓ ▲ ▼ ± µ €`.

`BigSize` chooses the size:

- `Fit`, the default, takes the rendering with the largest capitals that fits
  the offered area: the highest cap height at its scale. At equal size it
  takes the fewer rows, then the lower scale, then the narrower text, then the
  smaller face.
- `MaxRows(n)` fits within at most `n` rows.
- `LineRows(n)` fits each line within at most `n` rows. Every line takes that
  rendering, and the text takes the rows of all its lines.
- `Exact { face, scale }` takes one face at one scale, on the half grid.

`BigFace` and `BigWeight` implement `ScriptEnum`, so a command or a config file
can name one. The names are `compact`, `tamzen5x9` and so on to `tamzen10x20`,
and `bold` and `regular`. `ScriptEnum::ALL` lists the faces, smallest first.

A newline starts a line. With `with_wrap(true)`, a line also breaks at a space
where it would pass the width of the area. A word wider than the area breaks
between its characters. A fit then takes the largest capitals whose wrapped
lines fit the area. The Markdown reader draws a first-level heading this way.
It takes `LineRows(2)` where the octants allow it, so a long title wraps over
lines of big text.

A fit measures the text itself. A line box runs from the cap height down to the
baseline and grows for the ascenders and descenders that the text has, so a
dash or a space fits like a digit. A strut, set with `with_strut`, adds the
glyphs of more characters to the line box without drawing them. Tiles that
show different values with one strut and one rendering then stand on one
baseline, and a value that gains a taller glyph still rolls. Without a bound
on the height, as in a scrolling area, a fit takes the compact face at
scale 1. `BigWeight::Bold` is
the default weight, and `BigWeight::Regular` draws one-pixel strokes. Lines
align with `with_align`, and the block of lines with `with_vertical_align`, in
half rows. The Tamzen sources and their converter are in
`crates/canopy-widgets/assets/fonts/tamzen`. The big text gym,
`cargo run -p gyms -- big`, draws custom text with every setting, and in
every face.

## Font banners

`FontBanner` draws text from a font in block mosaics. It scales the line box of
the font to its height, and shrinks the text to its width when the text is
wider. A cell counts as square, so on cells twice as tall as wide a glyph draws
at twice its height. Each cell is an 8×8 matrix of the text's coverage, matched
to the symbol whose shape fits it best, so curves and diagonals take the octants
and smooth mosaics of the full tier where the glyph setting allows them.
`LayoutOptions` aligns the text in its area. Its `crisp` option draws each pixel
at full ink or bare ground, so edges are hard and there are no shades between
the text and the ground. A banner whose width a layout override measures is as
wide as its text at its height.

## Frames

`Frame` draws its border with `frame`, or `frame/focused` while focus is within
the frame, and its title with `frame/title`. Scroll thumbs on the right and
bottom borders use `frame/thumb`. While a drag holds a thumb, the thumb uses
`frame/thumb/active`, which falls back to `frame/thumb`. The built-in themes
tint the thumb toward the accent and give a held thumb the full accent.

On a terminal with `wide-junction`, a native thumb is up to half a column
thick. On a dialog's horizontal rail, Canopy moves the thumb inward and
narrows it only as needed to leave a pixel between its ends and the letters
behind the dialog. The same placement applies across the whole rail.
A thumb without a rail uses the dialog background across its strip.

With `junction-span`, both ends move in device pixels up to 256 steps per
cell. The thumb is at least one cell long. Its position uses the remaining
travel, so the first and last scroll offsets meet the ends of the track.
A drag uses the same positions. With `junction-stem`, a solid divider
meets a double, dashed or dotted dialog rule and follows the edge of
a moving thumb, even when the thumb ends partway across the divider.
Without this feature, the divider stops at the cell boundary in those
cases. An ordinary solid frame still forms a T over a scrolling pane.

Older terminals keep quarter-column
thumbs or whole-cell steps for the features they lack. Glyph mode keeps
its block characters.

## Buttons

`Button` draws one of four looks, chosen with `with_look`:

| Look | Rows | Shape |
| --- | --- | --- |
| `ButtonLook::Solid` | 1 | A filled row. The default. |
| `ButtonLook::Inset` | 3 | A filled row inside half-block edges, so the fill has rounded ends. |
| `ButtonLook::Bevel` | 3 | A filled block with a light hairline above and a dark one below. |
| `ButtonLook::Bordered` | 3 | A frame of the given box glyphs around the label. |

`ButtonLook::rows` gives the height of a look, and `Button::size` gives the
size of the whole button. The label keeps two columns of padding on each side.

The filled looks paint their parts under `face`: the fill with `face`, the
label with `face/text`, and the one label character an accelerator names with
`face/key`. Inset paints its edges with `face/edge`, whose foreground is the
face and whose background is the ground around the button. Bevel paints its
hairlines with `face/highlight` and `face/shadow`. The bordered look paints its
border with `border`, the inside with `fill`, its label with `text`, and the
accelerator with `key`.

All parts resolve beneath the `button` layer and one state layer: `disabled`,
then `active` while the button is pressed, then `focused`. A state layer hides
the plain paths beneath it, so a theme sets each part again under each state:
`button/focused/face/key` styles the accelerator of a focused filled button.
The built-in themes give the face a tint of the panel. The label and the
accelerator keep one color in every state, and the accelerator is bold. The
focused and pressed faces keep the accent's hue at the lightness that lets the
label and the accelerator read as well as the theme's text reads on its panel,
up to WCAG AA, and the pressed face moves further. Inset edges in a dialog take
the panel as their ground through `dialog/button/face/edge`.

## Dialogs

`Dialog` centres a titled frame that fits its body over what it covers,
keeps a margin clear around it, and swallows clicks there. It pushes
`dialog`, so the frame resolves `dialog/frame` and a body's `background`
resolves `dialog/background`, whatever host holds the dialog. Buttons in a
dialog resolve `dialog/button/...` before the plain `button` paths. The
built-in themes give a bordered answer the panel background, so the dialog
reads as one surface: an unfocused answer takes the border of an unfocused
frame, and the focused answer takes the accent. A filled answer keeps its
face, and its key keeps the key colour.

`Confirm`, `Picker`, `Prompt`, and the help overlay are dialogs. `Confirm` also
pushes `confirm` around its dialog, and its question paints `message`, which
resolves `confirm/message`. Its answers are an `Answers` row: a centred row of
buttons, which take the `dialog/button/...` paths. They are solid buttons,
unless `Confirm::with_look` gives another look; the dialog then takes the rows
of that look. A question in `Tone::Error` pushes `error` after `confirm`, so its
frame resolves `error/dialog/frame`, `error/dialog/frame/focused`, and
`error/dialog/frame/title`. The built-in themes give all three the red of the
palette on the panel, and make the title bold. `Picker` pushes `picker` on its
body, inside the dialog, so its list and filter keep the `picker/*` paths while
its frame takes the shared dialog rules. `Prompt` pushes `prompt` around its
dialog, and its message resolves `prompt/message`. Its field takes the `input/*`
paths.

## Columns

`Columns` draws the divider after each pane with `columns/divider`. Where a
pane's scrolling node reaches the divider, the divider beside its visible rows
is a track: the thumb uses `columns/thumb`, and `columns/thumb/active` while a
drag holds it. Thumbs follow the same tint-toward-accent rule as frame thumbs.
The trailing column after the last pane shows only a track. The built-in themes
define all three paths.

A framed row, built with `Columns::with_frame`, boxes each pane, and the
dividers become the boxes' shared sides. The box of the marked pane uses
`columns/divider/focused`. `Columns::marked_pane` names that pane: the pane on
the focus path, or the home pane while focus is on the columns or above them.
The built-in themes draw the box in the palette's `focus` colour on
`Palette::focus_bg`. Both vertical sides use `columns/divider/focused/thumb`
for the thumb, a higher-contrast shade of the focus colour. With custom
frames, the thumb uses the marked side's style plus `/thumb` and inherits
the side colour when that path has no rule. The pane on the left still
owns the scroll position and the drag. Explicit marks and held thumbs
retain their own colours.

`Pane` paints the same ground inside the box. It pushes `pane`, and `focused`
while it has the keys, and fills `background`. The built-in themes give
`pane/focused/background` the focus ground, so the box and the pane read as
one. Then the pane pushes its name, and `focused` again while it has the keys,
so its descendants resolve under `<name>/focused`. A child that paints its own
ground takes the focus ground through a rule such as
`app_pane/focused/editor/text`. A pane has the keys by `PaneKeys`: `Marked`
follows `Columns::marked_pane`, and `Within(node)` follows focus within a
region. `pane_has_keys` gives the same answer to a widget that paints its own
ground in place of a `Pane`.

## States and fallback

`canopy::style::WidgetState::layer()` maps states to ordinary layer strings:

| State | Layer |
| --- | --- |
| `Focused` | `focused` |
| `Selected` | `selected` |
| `Disabled` | `disabled` |
| `Pressed` | `active` |

Button pushes `button`, then at most one state layer: `disabled` when its
configured command is disabled, else `active` while it is pressed, else
`focused` when focus is within it. For example, `button/disabled/face/key`
targets the accelerator of a disabled filled button. Active state does not
imply command eligibility or selection. Input pushes `input`, then `focused` when it holds focus. Custom
widgets can use `selected` independently of focus.

The resolver searches paint-path prefixes from longest to shortest. For each
prefix, it tries the whole layer stack, then the stack with its outer layers
dropped one at a time, then the stack with its inner layers dropped, and
finally no layers. Each style component uses its first matching rule. So a
widget's own rules apply wherever it is mounted: an editor under a host's
layer still resolves `editor/text`. A context rule such as
`dialog/button/border` still beats `button/border`, and a host rule such as
`file_select/selection` still fills what an inner layer leaves unset.

## Semantic values

A stock control publishes what it holds in each frame snapshot, as
`WidgetSemantics`, so a script reads the control and not its cells:

| Control | `role` | `label` | `value` | `selected_keys` | `checked_keys` |
| --- | --- | --- | --- | --- | --- |
| `Button` | `button` | shown label | | | |
| `Input` | `input` | `with_label` | text, if exposed | | |
| `Editor` | `editor` | `with_label` | | | |
| `List` | `list` | `with_label` | | key of the selected row | keys of the checked rows |
| `TableView` | `table` | `with_label` | size, revision, and cursor | | |
| `Selector` | `selector` | `with_label` | label of the choice | key of the selected item | key of the choice |
| `Dropdown` | `dropdown` | `with_label` | label of the choice | | key of the choice |
| `PickerList` | `picker` | title | label of the selected item | key of the selected item | |
| `Menu` | `menu` | title | label of the selected row | index of the selected row | |
| `Tabs`, `TabBar` | `tabs` | | label of the active tab | index of the active tab | |
| `Confirm` | `confirm` | title | message | | |

The key of an item is that of `ItemLabel::key`. An index counts from 0, as the
arguments of `tabs.select` and `menu.activate` do. A field with nothing to tell
is empty: a picker whose filter matches nothing has no value and no selected key,
and a closed `Confirm` has a role alone. A `Button`, a `List`, and a `TableView`
with an action also publish the status of its command as `activation_status`.

A `Picker` and a `Menu` publish through the list inside them, which takes the
keys. The label of a picker is its title without the count and the note. The open
popup of a `Dropdown` holds a `Selector`, which has the label of the dropdown. The
panel that lists the keys of a waiting menu has the role `menu`, the name of the
mode as its label, and no selection.

An Editor never publishes its text, because each frame publishes a snapshot that
any script can read, and a text can be large or private. An application whose
scripts need the text gives them a command that returns it.

Input values are omitted by default. Use
`Input::with_value_exposure(ValueExposure::Public)` to publish a value.
`ValueExposure::Omit` and `ValueExposure::Sensitive` always omit it. This policy
controls semantic values; it does not mask text painted on screen. Snapshot
readers receive the published data without running widget hooks again.
