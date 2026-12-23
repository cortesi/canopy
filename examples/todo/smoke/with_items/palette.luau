local origin = canopy.focused()
canopy.assert(origin ~= nil, "the app must have an initial focus")

canopy.send_key("F1")
canopy.assert(
    canopy.available_bindings().framework_group == "root.palette",
    "F1 must open the command palette"
)
canopy.assert(canopy.shows("Add item"), "the palette must list the commands of the app")
canopy.assert(canopy.shows("Show notices"), "the palette must list a command without a key")

canopy.send_key("Esc")
canopy.assert(canopy.focused() == origin, "closing the palette must restore exact focus")
canopy.assert(canopy.shows("Buy milk"), "closing the palette must run no command")

canopy.send_key("F1")
canopy.send_text("delete")
canopy.assert(not canopy.shows("Add item"), "the query must narrow the list")
canopy.send_key("Enter")
-- The item that had the focus is gone, so its neighbor has it.
local focus = canopy.focused()
canopy.assert(focus ~= nil, "the command must run with the focus back")
if focus ~= nil then
    canopy.assert(
        canopy.node_info(focus).name == "todo_entry",
        "the focus must be on the next item"
    )
end
canopy.assert(not canopy.shows("Buy milk"), "the palette must run the selected command")
canopy.assert(
    canopy.shows("Ship fixture-driven smoke tests"),
    "the command must run once"
)
