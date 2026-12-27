**Hey curious person - if you've stumbled onto this project, please know that Canopy is not yet ready for human
consumption. I'll announce a release as soon as I feel it's worth anyone else's time.**

<center>
    <img width=350 src=".assets/shyness.jpg">
</center>


# Canopy: a terminal UI library for Rust

In a forest each tree spreads its branches wide to maximise access to sunlight, but also carefully avoids touching the
foliage of its neighbours. This phenomenon is called "crown shyness" - the forest canopy becomes an organic tiling of
the sky.

**Canopy** works just the same, but in your terminal. Interface elements are arranged in an ordered tree, with each node
managing only its children, who manage their own children in turn, until the leaf nodes tile the screen without overlap.
All interface operations are defined cleanly as traversals of this node tree.


# Widgets

Canopy draws these screenshots itself, from the gyms. `cargo xtask gallery`
captures them again: each script in `examples/gyms/gallery` drives its gym and
records its screens with `canopy.shot`, and `canopyctl gallery` draws them as
PNG images in [`docs/gallery`](./docs/gallery), beside a viewer.

<table>
    <tr>
        <td align="center" width="50%">
            <img src="./docs/gallery/widgets-110x36.png" />
            <p><b>Stock widgets</b>: Buttons in each look and state, inputs, a selector, and a dropdown.</p>
        </td>
        <td align="center" width="50%">
            <img src="./docs/gallery/chart-110x36.png" />
            <p><b>Charts</b>: Big numbers, meters, sparklines, and column charts.</p>
        </td>
    </tr>
    <tr>
        <td align="center" width="50%">
            <img src="./docs/gallery/big-text-110x36.png" />
            <p><b>Big text</b>: The faces of <code>BigText</code> at scale 1: Canopy's compact numerals, then the sizes of Tamzen.</p>
        </td>
        <td align="center" width="50%">
            <img src="./docs/gallery/font-110x36.png" />
            <p><b>Font banners</b>: TrueType fonts drawn as large text for banners and headers.</p>
        </td>
    </tr>
    <tr>
        <td align="center" width="50%">
            <img src="./docs/gallery/cedit-110x36.png" />
            <p><b>Code editor</b>: A source file with syntax colours and vi keys.</p>
        </td>
        <td align="center" width="50%">
            <img src="./docs/gallery/editor-110x36.png" />
            <p><b>Editor</b>: The editor in each mode: wrapping, line numbers, tab stops, and auto grow.</p>
        </td>
    </tr>
    <tr>
        <td align="center" width="50%">
            <img src="./docs/gallery/imgview-110x36.png" />
            <p><b>Image viewer</b>: An image drawn in the terminal.</p>
        </td>
        <td align="center" width="50%">
            <img src="./docs/gallery/palette-110x36.png" />
            <p><b>Themes</b>: The palette of a theme, and the roles that its rules colour.</p>
        </td>
    </tr>
    <tr>
        <td align="center" width="50%">
            <img src="./docs/gallery/syntax-110x36.png" />
            <p><b>Syntax</b>: Code in the syntax colours of the theme.</p>
        </td>
        <td align="center" width="50%">
            <img src="./docs/gallery/big-area-110x36.png" />
            <p><b>Big text gym</b>: Custom text in <code>BigText</code>, with every face, size, and setting to try.</p>
        </td>
    </tr>
</table>


# Documentation

- [Getting started](./docs/getting-started.md)
- [Architecture](./docs/architecture.md)
- [Scripting](./docs/scripting.md)
- [Agent loop](./docs/agent-loop.md)
- [Fixtures](./docs/fixtures.md)
- [Options](./docs/options.md)
- [Stock widget styles](./docs/styles.md)
- [Vi mode](./docs/vi.md)
- [Markdown and source readers](./docs/markdown.md)


# Demos

The gyms exercise each widget family. Run one by name:

```sh
cargo run -p gyms -- style
```

Run `cargo run -p gyms -- --help` to list them. Like `examples/hello`,
`examples/todo`, and `examples/reader`, the gyms launch through
`canopy_mcp::launch`, so `canopyctl` drives them: `--headless` serves MCP over
stdio, and `examples/gyms/.canopyctl.toml` points the smoke suite at the list gym.

Run `cargo run -p gyms -- box` to inspect connected frames. Tab or the
arrow keys move focus across the two shared dividers. The plus signs
mark the outermost content cells. The numbers between them report the
available width and height. Press `g` for clearance within a border cell,
`p` for extra cells of padding, `r` for corner radius and `w` for stroke
width. Clearance, radius and width use 256ths of a column. Press `f` to
toggle fills, `l` to compare open lines with boxes and `0` to reset.

In every gym, `Ctrl+l` opens the view selector. Choose Full (terminal size),
Narrow (up to 40 columns), or Short (up to 12 rows) with the arrows or `j`/`k`,
then press Enter. Esc cancels. The preset sizes the whole application, including
its footer, help, and inspectors, as a smaller terminal would, and fits within
the terminal. `Ctrl+g` shows contextual help, and `F1` the command palette.
