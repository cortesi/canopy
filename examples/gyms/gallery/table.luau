local function gym<T>(call: CommandCall & { read result: T }): T
    local node = canopy.find_node("**/table_gym")
    if not node then error("the table gym is not mounted") end
    return canopy.run(call, node)
end
canopy.prepare()
local shots = {
    { id = "table", title = "TableView", caption = "Fixed headers and row numbers over a keyed table, with full Unicode cell values.", capture = canopy.capture() },
}
canopy.send_key("Shift+Right")
canopy.send_key("Shift+Down")
canopy.prepare()
table.insert(shots, { id = "table-selection", title = "Table selection", caption = "Rectangle membership spans rows and columns; TSV copy preserves the full values.", capture = canopy.capture() })
gym(command.table_gym.cursor(40, 6))
canopy.prepare()
table.insert(shots, { id = "table-scrolled", title = "Table scrolling", caption = "The body scrolls on both axes while the header and gutter remain fixed.", capture = canopy.capture() })
canopy.send_key("p")
canopy.send_key("g")
canopy.send_key("p")
canopy.send_key("w")
canopy.prepare()
table.insert(shots, { id = "table-ascii", title = "ASCII table", caption = "The same data revision uses compact widths and the ASCII glyph preset.", capture = canopy.capture() })
gym(command.table_gym.cursor(1, 1))
canopy.send_key("Ctrl+l")
canopy.prepare()
table.insert(shots, { id = "gym-view", title = "Gym view selector", caption = "Every gym shares Full, Narrow, and Short views through Ctrl+l.", capture = canopy.capture() })
canopy.send_key("Down")
canopy.send_key("Enter")
canopy.prepare()
table.insert(shots, { id = "table-narrow", title = "Narrow gym", caption = "The table, status, and footer share the 40-column viewport.", capture = canopy.capture() })
canopy.send_key("Ctrl+l")
canopy.send_key("Down")
canopy.send_key("Enter")
canopy.prepare()
table.insert(shots, { id = "table-short", title = "Short gym", caption = "The whole gym fits within 12 rows, leaving horizontal navigation unchanged.", capture = canopy.capture() })
return shots
