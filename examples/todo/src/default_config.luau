-- Todo's default configuration, which canopy.default_config() runs.
--
-- Your own configuration is ~/.todo/init.luau. The first interactive run writes
-- one that calls canopy.default_config(), and your changes go after that call.
-- Set TODO_CONFIG_HOME to read the file from another directory.
--
-- The o key opens the options panel, which shows and changes the order of the
-- list and whether a long todo wraps, and saves them to ~/.todo/options.toml.
-- A binding can change an option by its path, such as
-- command.options.toggle("list.wrap").

function setup()
    root.default_bindings()
    nav.default_bindings()

    canopy.keymap({
        { key = "ctrl-x", description = "Clear text", action = "canopy.clear" },
        { key = "d", description = "Delete item", action = command.todo.delete_item() },
        { key = "a", description = "Add item", action = command.todo.enter_item() },
        { key = "o", description = "Options", action = command.options.open() },
        {
            mouse = "ScrollUp",
            description = "Previous item",
            action = function()
                todo.select_by(-1)
            end,
        },
        {
            mouse = "ScrollDown",
            description = "Next item",
            action = function()
                todo.select_by(1)
            end,
        },
    })

    canopy.keymap({
        path = "input",
        phase = "before_widget",
        { key = "Left", description = "Cursor left", action = command.input.left() },
        { key = "Right", description = "Cursor right", action = command.input.right() },
        { key = "Backspace", description = "Delete char", action = command.input.backspace() },
        { key = "Enter", description = "Confirm new item", action = command.todo.accept_add() },
        { key = "Escape", description = "Cancel add", action = command.todo.cancel_add() },
    })
end
