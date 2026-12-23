# Options

`canopy-options` is Canopy's options manager. An application declares its
options as Rust structs. A store merges the defaults, the option files, and
the values of the run. The `Options` widget gives scripts the `options`
commands, and opens a panel that shows and changes every option.
[`examples/todo`](../examples/todo) is a small, complete user: see
`src/options.rs` and the `Todo` widget in `src/lib.rs`.

## Declaring options

A struct that derives `OptionGroup` is a group of options. Each field is a
leaf or a nested group, and its doc comment is the help text that the panel
shows:

```rust
/// Every option of the todo.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
pub struct TodoOptions {
    /// How the list orders and shows its todos. The panel shows them at its
    /// root, and their paths keep the group's name, such as `list.wrap`.
    #[option(inline)]
    pub list: ListOptions,
}

/// How the list orders and shows its todos.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
pub struct ListOptions {
    /// The order of the todos.
    pub order: TodoOrder,
    /// Wrap a long todo onto more rows. Off, a todo shows one row, cut at
    /// the width of the list.
    #[option(default = true)]
    pub wrap: bool,
}

/// The order of the todos.
#[derive(OptionEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TodoOrder {
    /// The todo added first comes first.
    #[default]
    OldestFirst,
    /// The todo added last comes first.
    NewestFirst,
}
```

The derive implements `Default` from the fields' defaults. A leaf's path is
the field names from the root, in `snake_case`, joined by dots, such as
`list.order`. Files and scripts name a choice by its variant's `snake_case`
name, such as `newest_first`.

The leaf kinds are:

- A bool.
- An integer: `i64`, `i32`, `u32`, `u16`, `u8`, or `usize`.
- A text: `String`.
- A choice: an enum that derives `OptionEnum`. Canopy's own `Glyphs` and
  `LineNumbers` are choices too. A command can take and return such an enum, so
  it does not derive `ScriptEnum` as well. `#[option(name = "Mode")]` on the
  enum gives its Luau type another name than that of the enum.
- A set of choices: `Set<E>`.
- An order of choices: `Order<E>`, which ranks every variant.
- A list of texts: `Vec<String>`.
- An optional value: `Option<T>` of a leaf kind, which can be unset.

The field attributes go inside `#[option(...)]`:

- `key = 'c'`: the accelerator of the field in the panel.
- `label = "text"`: the text that the panel shows. The default is the
  field name in lower-case words, such as `tab width` for `tab_width`.
- `default = expr`: the default value.
- `min = n`, `max = n`, `step = n`: the limits of an integer.
- `validate = path`: a `fn(&T) -> Result<(), String>` that checks a leaf.
- `global`: only the global file sets the option. Use this for an option
  that a directory must not choose, such as a program to run.
- `skip`: the field is not an option.
- `flatten`: the items of a group field join the parent, and their paths
  drop the field's name.
- `inline`: the panel shows the items of a group field in its parent. Their
  paths keep the field's name.

`OptionEnum` variants take `key` and `label` too.

## The store and its files

A `Store<T>` holds the options of the root group `T`. It merges these
layers, from the lowest precedence to the highest:

1. The declared defaults, and the defaults that a configuration script sets
   with `options.set_default(path, value)`.
2. The global file.
3. The local files, from the outermost directory to the nearest.
4. The live values of the run, which the panel, scripts, and widgets set.

An `OptionFiles` names the files. An application with only a global file
builds one by hand:

```rust
/// Load the options of a run. The global file is in `config_home`, and a run
/// without a config home keeps no files.
#[must_use]
pub fn load(config_home: Option<&Path>) -> Store<TodoOptions> {
    Store::load(&OptionFiles {
        global: config_home.map(|home| home.join(OPTIONS_FILE)),
        ..OptionFiles::default()
    })
}
```

`OptionFiles::discover` also finds local files. It takes a `FileSearch`,
which names the application's directory, the config home, the start
directory, the home directory, and the project root. Each local file is an
`options.toml` in the application's directory, such as `.fh`, in the start
directory or in an ancestor below the home directory.
`OptionFiles::default()` has no files, for a run that keeps none, such as
headless MCP.

An option file is TOML, with a table for each group:

```toml
[list]
order = "newest_first"
```

`default_document::<T>()` returns a file that lists every option with its
default, for a user to copy and edit. Each entry is a comment, so the file sets
nothing until the user removes a `#`.

Some entries do not load, such as an unknown option, a value of the wrong kind,
or a quoted name with a dot. Each becomes a warning notice as the `Options`
widget mounts. The other entries of the file still load. A file that is not
TOML loads nothing, and becomes one warning.

A save writes the live values to the global or the local file, and keeps
the rest of that file as it was, with its comments. A value that equals the
layers below it leaves the file. A save that would change nothing in the file
writes no file, and says that there is nothing to save.

## Handles

`Store::handle` returns an `OptionsHandle<T>` to the root group. A handle
hides the store's root type, so a reusable widget can take a handle to its
own group. `OptionsHandle::narrow` returns a handle to a group below. It takes
the name of the group's field, empty for a flattened field, and two functions
that borrow the field from its parent, for reading and for writing. A handle
can:

- `get` a snapshot of the group. A snapshot is `Send`, so a worker can keep
  it.
- `update` the group with a closure, as a live change.
- `subscribe` to the changes at or below a path.

Subscribers of one change run in a round, and see the same store. A change
that a subscriber makes, such as an update, a revert, a save, or a clear,
waits until the round ends, and the changes then run in the order of their
calls. A save or a clear that waits returns `"deferred"`, and posts its
outcome or its error as a notice when it runs. A toggle or a cycle that waits
starts from the value that the option then has, and also posts its notice when
it runs.

## Following options in a widget

A widget keeps the values it shows in fields of its own. A `Follower` links
the widget to its group, and remembers the values the widget applied last:

```rust
/// Load a todo widget from its database, with the options of `options`.
pub(crate) fn new(store: store::Store, options: OptionsHandle<TodoOptions>) -> Self {
    Self {
        store,
        prompt: Mount::new(()),
        adder: ModalSession::new(),
        options: Follower::new(options),
    }
}
```

As an option changes, the todo compares the values that it applied last with the
new ones, and applies the difference:

```rust
/// Apply the options that changed since the todo applied them last.
fn apply_options(&mut self, c: &mut dyn Context) -> Result<()> {
    let Some((previous, next)) = self.options.take_change() else {
        return Ok(());
    };
    if previous.list.order != next.list.order {
        // The list keeps each entry, and the selection, by its id.
        self.reconcile_items(c, self.store.todos().map_err(Error::app)?)?;
    }
    if previous.list.wrap != next.list.wrap {
        let wrap = next.list.wrap;
        self.with_list(c, |list, ctx| {
            for entry in (0..list.len()).filter_map(|index| list.item(index)) {
                ctx.update(entry, |entry: &mut TodoEntry| entry.wrap = wrap)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}
```

It follows its options from the moment that it mounts:

```rust
fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
    // The tree shows the options that loaded, so a file sets the first
    // frame, and the follower then hears the changes after it.
    self.ensure_tree(c)?;
    self.prompt.mount(|()| c.add_modal(Prompt::new()))?;
    self.options.follow(c, Self::apply_options)
}
```

- Build the widget's first state from `Follower::applied`, so the loaded
  files set the first frame.
- Call `Follower::follow` as the widget mounts. It calls the apply function
  after each change of the group.
- A widget can be busy when an option changes, such as when its own command
  writes an option through another handle. The change then applies as the
  outermost dispatch completes, through
  `Context::with_widget_mut_or_post`. The widget needs no poll for it.
- A widget that changes its own options calls `Follower::write`, then
  applies the change itself. `Follower::revert` removes live values in the
  same way.
- A widget that a host gives no store uses `Follower::standalone()`, which
  follows a store of its own.

The follower also polls the widget as the options panel closes, also a
widget that mounts while the panel is open. The panel holds the focus while
it is open, so a widget that moves the focus after a change does that in its
poll.

## The Options widget

`Options<T>` wraps the application, so that a binding anywhere in the
application finds the `options` commands. `T` is the root group. Register the
widget with `Options::<TodoOptions>::register`, and install it around the
application:

```rust
.assemble(move |cnpy| {
    let todo = Todo::new(store, options.handle());
    Root::new().install(cnpy, Options::new(&options, todo))?;
    Ok(())
})
```

The `options` commands take the dotted path of a leaf. `revert` takes a leaf or a
group, and `open` takes a group:

| Command | Effect |
| --- | --- |
| `get(path)` | Return the current value. |
| `set(path, value)` | Set a live value, and show it in a toast. |
| `set_default(path, value)` | Set a default, below the files. |
| `toggle(path)` | Toggle a bool, and show it in a toast. |
| `cycle(path, delta)` | Step a choice, wrapping, or an integer, and show it in a toast. |
| `revert(path)` | Remove the live values at or below a path, or every one if not given. |
| `clear(path)` | Remove the option from the nearest file that sets it. |
| `save(scope)` | Save the live values to the `"global"` or `"local"` file. Return the file, or nil if there was nothing to save. |
| `source(path)` | Return `"default"`, `"live"`, or the file that sets the value. |
| `open(path, quick)` | Open the panel at a group, or at the root if not given. |
| `close()` | Close the panel. |
| `is_open()` | Return whether the panel is open. |

A binding changes an option with a command value, such as
`command.options.toggle("list.wrap")`.

The script API declares the paths of the application's options:

```luau
type OptionPath = "list.order" | "list.wrap"
type OptionGroupPath = "list"
```

The type check of a script therefore finds a wrong path before the script runs,
also in the configuration of a user. A path that the check cannot see, such as
one that a script builds, needs a cast to `OptionPath`, and an unknown one fails
the call. A value stays `any`, and the store checks it. With no group,
`OptionGroupPath` is `never`.

In Rust, the commands take a `LeafPath<T>`, a `GroupPath<T>`, or an `AnyPath<T>`.
Only `FromArgValue` makes one, from a path that the options have. A widget
changes its options through a handle instead.

The panel lists each group's options with their values, and marks a value from a
file or a live value. Esc goes back one level, and `q` closes the panel from any
level, so no option can take `q` as its key. In quick mode,
`options.open(nil, true)`, the first change closes the panel. The panel's help
lists its keys.

The keys of the panel are in the framework groups `options.panel` and
`options.edit`, so `canopy.rebind("x", "F8", { group = "options.panel" })` moves
the key that reverts an option. The letter that a row shows is its accelerator,
and is no binding. It acts on its row also when a key of the panel has the same
letter, and that key then does nothing in the level. In an edit, a character is
text, whatever is bound to it. An edit also takes a paste, as one line. Outside
an edit, a paste does nothing.

A click on a row of the panel selects it, and a click on the selected row does
what Enter does. A click on a row during an edit ends the edit as Enter does,
and does no more. A panel that is taller than the screen scrolls with the wheel
and with the thumb on its frame. The next key that the panel takes, or a change
of the size of the panel, shows the selected row again.
