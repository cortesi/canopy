-- Hello's default configuration, which canopy.default_config() runs.
--
-- Your own configuration is ~/.hello/init.luau. The first interactive run writes
-- one that calls canopy.default_config(), and your changes go after that call.
-- Set HELLO_CONFIG_HOME to read the file from another directory.

function setup()
    root.default_bindings()

    canopy.keymap({
        { key = "+", description = "Count up", action = command.hello.bump(1) },
        { key = "-", description = "Count down", action = command.hello.bump(-1) },
    })
end
