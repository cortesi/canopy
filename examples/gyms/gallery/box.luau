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
