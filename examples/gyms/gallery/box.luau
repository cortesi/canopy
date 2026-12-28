-- One scene shows every look. Settings apply to all of them, and a look can
-- float over the others.
local function press(keys: { string })
    for _, key in keys do
        canopy.send_key(key)
        canopy.prepare()
    end
end

canopy.shot("box", { title = "The box model", caption = "Three connected panes share their dividers. Each frame below them shows one look. The digits and letters mark the edges of the content." })
press({ "j", "j" })
canopy.shot("box-focus", { title = "Focus", caption = "Focus recolors the rules and the ground of a box and moves nothing. The two colors of this box meet in square corners between its round ones." })
press({ "0", "w", "w", "c", "c", "r", "r" })
canopy.shot("box-wide", { title = "Wide rules", caption = "Wider rules with more clearance and larger corners leave the same number of content cells." })
press({ "0", "r", "r", "r", "f", "s" })
canopy.shot("box-clear", { title = "Clear boxes", caption = "Square corners, no grounds and no scrollbars. The open look then has nothing on its right and bottom sides." })
press({ "0", "p", "t" })
canopy.shot("box-padding", { title = "Padding and separate titles", caption = "A cell of padding surrounds the content, and each title takes a row of its own under an unbroken rule." })
press({ "0", "m" })
canopy.shot("box-glyphs", { title = "Glyphs", caption = "The same boxes on a terminal without borders. Every box keeps its size." })

-- The looks float over both dividers of the panes. Find the first divider
-- and the box, since the gallery captures more than one size.
press({ "0", "m" })
local gym = assert(canopy.find_node("**/box_gym"))
local function rect(path: string)
    local id = assert(canopy.find_node(path))
    for _, node in assert(canopy.snapshot()).nodes do
        if node.id == id then
            return assert(node.rect)
        end
    end
    error("no view for " .. path)
end
local function float(keys: { string })
    press({ "0" })
    press(keys)
    press({ "Enter" })
end
-- Put a column of the box, counted from its left side, on the first divider.
local function align(column: number)
    local divider = rect("**/columns/image_view").x - 1
    canopy.run(command.box_gym.nudge(divider - rect("**/floating/frame").x - column, 0), gym)
    canopy.prepare()
end
local function thumb_end(): number
    return 1 + math.floor((rect("**/floating/frame").w - 2) / 4)
end

float({ "j" })
align(thumb_end())
canopy.shot("box-float", { title = "Over a divider", caption = "The thumb of the floating box ends inside the cell of the first divider. The divider stays thin, and the text on both sides keeps its clear space." })
press({ "L" })
canopy.shot("box-float-step", { title = "One column later", caption = "The rulers have advanced by one. The thumb has moved by a quarter of a cell and kept its length." })
float({ "t", "j", "l" })
align(thumb_end())
press({ "L", "L", "L" })
canopy.shot("box-float-double", { title = "Double rails", caption = "Each divider meets the outer rail in a T, and the channel between the rails stays open. The thumb of the left pane reaches the upper rail without widening it." })
float({ "j", "l", "l" })
canopy.shot("box-float-dashed", { title = "Dashes", caption = "The dashes keep their spacing where the thumb covers a part of a cell." })
float({ "j", "l", "l", "l" })
canopy.shot("box-float-dotted", { title = "Dots", caption = "Compare the dots beside the thumbs with those farther along the rules." })
float({ "j", "j", "l" })
align(4)
canopy.shot("box-float-title", { title = "Title over a divider", caption = "The title interrupts its rule and the divider behind it. Its ground covers the blank cell on either side of the text." })
float({ "j", "j", "l", "l", "l" })
press({ "L", "J" })
canopy.shot("box-float-open", { title = "Bare thumbs", caption = "The right and bottom thumbs have no rules. Look for stray ink or patches of background at their ends." })
