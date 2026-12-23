-- The default configuration of the reader, which canopy.default_config() runs.
--
-- Your own configuration is ~/.reader/init.luau. The first interactive run writes
-- one that calls canopy.default_config(), and your changes go after that call.
-- Set READER_CONFIG_HOME to read the file from another directory.

function setup()
    root.default_bindings()
    markdown.default_bindings()

    canopy.keymap({
        path = "reader",
        { key = "Backspace", description = "Page before", action = command.reader.back() },
    })
end
