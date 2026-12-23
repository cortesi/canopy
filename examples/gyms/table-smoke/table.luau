local function gym<T>(call: CommandCall & { read result: T }): T
    local node = canopy.find_node("**/table_gym")
    if not node then error("the table gym is not mounted") end
    return canopy.run(call, node)
end
local function state(): TableGymState
    return gym(command.table_gym.state())
end
-- Return the last text that the table copied. This headless run keeps it from
-- the clipboard.
local function last_copy(): string?
    local copied = canopy.desktop_log().copied
    return copied[#copied]
end
-- A standalone table host: input, exact copies, and publications are observable
-- without a background timer.
canopy.prepare()
local first = state()
canopy.assert(first.rows == 64 and first.revision == 1, "the deterministic table starts at revision one")
canopy.assert(first.row_key == "row-000" and first.column_key == "id", "the first cell is selected")

-- An application's key for a navigation intent moves the cursor, as the table's
-- own keys do.
canopy.bind({ key = "n", path = "table_gym", description = "Down", action = "canopy.nav.down" })
for _, key in { "j", "j", "j", "n", "n" } do canopy.send_key(key) end
canopy.prepare()
canopy.assert(state().row == 6, "j and an intent move one cursor: row " .. tostring(state().row))
canopy.send_key("Ctrl+Home")

-- The table's keys are bindings, so help lists them and a script rebinds them.
local function bound(key: string): string?
    for _, binding in canopy.available_bindings().bindings do
        if binding.input == key then return binding.description end
    end
    return nil
end
canopy.assert(bound("v") == "Select column", "the table's keys show as bindings")
canopy.unbind_key("v", { path = "**/table_view/" })
canopy.bind({ key = "c", path = "**/table_view/", description = "Select column", action = command.table_view.select_column() })
canopy.assert(bound("v") == nil and bound("c") == "Select column", "a script moves a table key")
canopy.send_key("c")
canopy.prepare()
canopy.assert(state().selected_rows == 64 and state().selected_columns == 1, "the new key selects the column")
canopy.send_key("Escape")
canopy.prepare()
canopy.assert(state().selected_rows == 0, "escape clears the selection")

canopy.send_key("Shift+Right")
canopy.send_key("Shift+Down")
canopy.send_key("y")
canopy.prepare()
local copied = state()
canopy.assert(last_copy() == "0\tAlpha 界\n1\tBeta é\n", "rectangle copy preserves exact Unicode and final LF")
local notices = canopy.notices()
canopy.assert(notices[#notices].message == "copied 2 lines", "the table says what it copied")
canopy.assert(copied.selected_rows == 2 and copied.selected_columns == 2, "selection records axis membership")

canopy.send_key("a")
canopy.send_key("r")
canopy.prepare()
local reordered = state()
canopy.assert(reordered.rows == 65 and reordered.revision == 3, "append and reorder publish revisions")
canopy.assert(reordered.row_key == copied.row_key and reordered.column_key == copied.column_key, "keyed cursor survives reorder")
canopy.assert(reordered.selected_rows == 2 and reordered.selected_columns == 2, "keyed membership survives reorder")
canopy.send_key("y")
canopy.prepare()
canopy.assert(last_copy() == "1\tBeta é\n0\tAlpha 界\n", "copy follows displayed row order")

-- Geometry publications retain the data revision and selected keys.
canopy.send_key("p")
canopy.send_key("g")
canopy.send_key("p")
canopy.send_key("w")
canopy.prepare()
local geometry = state()
canopy.assert(geometry.ascii and geometry.compact and geometry.revision == 3, "glyphs and widths change atomically at the same revision")
canopy.assert(geometry.geometry ~= reordered.geometry, "prepared geometry changes")
canopy.assert(geometry.row_key == copied.row_key, "geometry changes retain the keyed cursor")

-- Explicit public controls reveal a cursor on both axes.
gym(command.table_gym.cursor(40, 6))
canopy.prepare()
local scrolled = state()
canopy.assert(assert(scrolled.scroll_x) > 0 and assert(scrolled.scroll_y) > 0, "two-axis navigation reveals the cell")
canopy.send_key("Home")
canopy.send_key("Ctrl+Home")
canopy.prepare()
canopy.assert(state().scroll_x == 0 and state().scroll_y == 0, "navigation returns to the first viewport")

-- The original long cell is last after reversing; activation and copy expose
-- its full value instead of its one-line grid representation.
gym(command.table_gym.cursor(65, 6))
canopy.send_key("Enter")
canopy.send_key("y")
canopy.prepare()
local detail = state()
canopy.assert(detail.activations == 1 and #detail.detail > 2000, "activation records the complete long cell")
canopy.assert(last_copy() == detail.detail, "copy cell preserves every full-value byte")
canopy.assert(detail.detail:find("tabs\tand newlines\n", 1, true) ~= nil, "tabs and newlines remain unmodified")
