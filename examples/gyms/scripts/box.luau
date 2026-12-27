-- Replay a failed borders-help action on a fresh scene, then try another mode.
canopy.prepare()
local gym = assert(canopy.find_node("**/box_gym"))
local function action(name: string)
    canopy.run(command.box_gym.action(name), gym)
    canopy.prepare()
end

local middle = canopy.focused()
for _, mode in { "glyphs", "gutters", "precise" } do
    canopy.run(command.box_gym.mode(mode), gym)
    canopy.prepare()
    action("base")
    local before = canopy.screen_text()
    action("help")
    canopy.assert(canopy.shows("Help"), "the dialog is visible")
    action("thumb")
    action("blank")
    action("move")
    action("nested")
    canopy.assert(canopy.shows("Details"), "a second dialog covers Help")
    action("close")
    action("dismiss")
    action("idle")
    canopy.assert(canopy.focused() == middle, "the same pane retains focus")
    canopy.assert(canopy.screen_text() == before, "all covered cells reappear")
end

-- The fixture keeps a separate header. The interactive lab starts inline.
canopy.run(command.box_gym.adjust("reset"), gym)
action("toggle")
canopy.assert(canopy.shows("body 11 rows"), "inline Help gains a row")
canopy.run(command.box_gym.adjust("caption"), gym)
canopy.prepare()
canopy.assert(canopy.shows("body 10 rows"), "the separate title reserves its own row")
canopy.run(command.box_gym.adjust("tab"), gym)
canopy.prepare()
canopy.assert(canopy.shows("k Amber"), "a second style is active")
