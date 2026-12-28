-- Focus moves without remounting the Columns widget.
local function keys(sequence: { string })
    for _, key in sequence do
        canopy.send_key(key)
        canopy.prepare()
    end
end

canopy.shot("box-middle", { title = "Connected boxes", caption = "Follow the middle frame into the two shared dividers. Each label gives the available content size in cells." })
keys({ "Left" })
canopy.shot("box-left", { title = "Left pane", caption = "The left pane owns one arm at each end of the first divider." })
keys({ "Right", "Right" })
canopy.shot("box-right", { title = "Right pane", caption = "The second divider follows focus. The first divider returns to its resting color." })
keys({ "0", "g", "r", "w" })
canopy.shot("box-wide", { title = "Wide lines", caption = "Greater clearance and a larger corner radius leave the same number of content cells." })
keys({ "l" })
canopy.shot("box-lines", { title = "Line styles", caption = "The lower samples have just two horizontal rules. Plus signs mark the four corners of each pane’s content area." })
keys({ "l", "p", "r", "r", "f" })
canopy.shot("box-padding", { title = "Padded boxes", caption = "A cell of padding on every side makes the bodies two columns narrower and two rows shorter." })
keys({ "0", "1", "k" })
canopy.shot("box-inline", { title = "Inline title", caption = "Help interrupts the top rule. The amber tab covers the text behind it, including a blank cell at either end. Eleven rows remain for content." })
keys({ "c" })
canopy.shot("box-separate", { title = "Separate title", caption = "The dialog stays the same size. A continuous rule now runs above the title, leaving ten rows for content." })

-- Each column on the wide canvas moves the thumb by a quarter of a cell.
local gym = assert(canopy.find_node("**/box_gym"))
local function move(dx: number, dy: number)
    canopy.run(command.box_gym.nudge(dx, dy, false), gym)
    canopy.prepare()
end

keys({ "0", "h", "k", "." })
canopy.assert(canopy.shows("Horizontal scroll"), "the scrolling dialog is open")
move(-10, 0)
canopy.shot("box-scroll", { title = "Thumb over text", caption = "Check both ends of the bottom thumb. The letters behind the dialog should stay visible with a strip of clear space next to the ink." })
keys({ "." })
canopy.shot("box-scroll-edge", { title = "One column later", caption = "The ruler has advanced one digit. The thumb has moved a quarter cell and its right end now lands on a cell boundary." })
keys({ "g", "g", "g" })
canopy.shot("box-scroll-tight", { title = "Minimum clearance", caption = "With the smallest gap the thumb gets thinner. Check for space between the ink and the text on both sides of the rule." })

-- Align the moving end with the first divider at both gallery sizes.
keys({ "0", "h", "c" })
canopy.assert(canopy.shows("column 1"), "reset returns the thumb to the start")
local size = assert(canopy.snapshot()).size
local shift = math.floor((size.w - 80) / 3)
move(shift, 0)
canopy.shot("box-scroll-join", { title = "Over a divider", caption = "The bottom thumb ends halfway across the first divider cell. The top rule meets the same divider in a T." })
keys({ "." })
canopy.shot("box-scroll-cross", { title = "Across the divider", caption = "Watch the right end advance another quarter cell across the divider. It should keep its length and leave the divider thin." })
keys({ ".", ".", "r", "r", "r", "s" })
canopy.shot("box-scroll-double", { title = "Double track", caption = "Both lines resume at the end of the solid thumb. Follow the two lines into the corners." })
keys({ "s" })
canopy.shot("box-scroll-dashed", { title = "Dashed track", caption = "Only the exposed part of each end cell shows the track. The dashes keep their spacing." })
keys({ "s" })
canopy.shot("box-scroll-dotted", { title = "Dotted track", caption = "Compare the dots around the thumb with those farther along the bottom edge." })
keys({ "s", "h" })
canopy.shot("box-scroll-bare", { title = "Bare scrollbars", caption = "The bottom and right thumbs have no rails. Check for stray ink or patches of background color at their ends." })
keys({ "0", "h", "c", "t" })
move(shift * 2 + 2, math.floor((size.h - 24) / 4))
canopy.shot("box-scroll-stem", { title = "Thumb behind a dialog", caption = "Follow the vertical thumb down the right divider. The top rule of the dialog stays thin and joins the exposed end of the thumb in a T." })
