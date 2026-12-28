-- Float each look over the panes, in glyphs and in rules, and put it back.
canopy.prepare()
local gym = assert(canopy.find_node("**/box_gym"))
local function press(keys: { string })
    for _, key in keys do
        canopy.send_key(key)
        canopy.prepare()
    end
end

for _ = 1, 2 do
    canopy.run(command.box_gym.toggle_glyphs(), gym)
    canopy.prepare()
    local before = canopy.screen_text()
    local rows = {
        { "Solid", "Double", "Dashed", "Dotted" },
        { "Mixed", "Bands", "Group", "Open", "ASCII" },
    }
    for _, looks in rows do
        press({ "j" })
        for index, look in looks do
            if index > 1 then
                press({ "l" })
            end
            local resting = canopy.screen_text()
            local source = canopy.focused()
            press({ "Enter", "h", "j", "L" })
            canopy.assert(canopy.focused() ~= source, look .. " floats with the focus")
            canopy.assert(canopy.screen_text() ~= resting, look .. " covers the panes")
            press({ "Esc" })
            canopy.assert(canopy.focused() == source, look .. " returns the focus")
            canopy.assert(canopy.screen_text() == resting, look .. " uncovers every cell")
        end
        press({ "h", "h", "h", "h" })
    end
    press({ "0" })
    canopy.assert(canopy.screen_text() == before, "reset returns to the first pane")
end
