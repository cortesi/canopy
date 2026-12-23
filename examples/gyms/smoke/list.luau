-- The list gym drives like any other app: the root's defaults and the gym's
-- own keys reach the list.
local function count(path: string): number
    return #canopy.find_nodes(path)
end

local items = count("**/list_gym/**/list_entry")
canopy.assert(count("**/list_gym/**/list") == 1, "the list gym mounts one list")
canopy.assert(items > 1, `the list has items to move between, not {items}`)

canopy.send_key("s")
canopy.assert(count("**/list_gym/**/list") == 2, "s adds a column")
canopy.send_key("a")
canopy.send_key("a")
canopy.assert(count("**/list_gym/**/list_entry") == 2 * items + 2, "a adds an item to the new column")
canopy.prepare()

canopy.send_key("g")
local first = canopy.focused()
canopy.send_key("G")
local last = canopy.focused()
canopy.assert(first ~= nil and last ~= first, "G moves to the last item")
canopy.send_key("g")
canopy.assert(canopy.focused() == first, "g moves back to the first item")
canopy.send_key("j")
local second = canopy.focused()
canopy.assert(second ~= first and second ~= last, "j moves to the next item")

local footer = canopy.find_node("**/demo_shell/**/status_bar")
canopy.assert(footer ~= nil, "the gym has a footer")
canopy.assert(canopy.shows("list_gym", footer), "the footer names the gym")

canopy.send_key("ctrl-g")
canopy.assert(canopy.available_bindings().framework_group == "root.help", "the root's help opens")
canopy.send_key("ctrl-g")
canopy.assert(canopy.available_bindings().framework_group == nil, "help closes again")
