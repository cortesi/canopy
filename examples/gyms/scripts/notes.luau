-- The notes gym: each frame takes the height of its Markdown text, n changes
-- the first text, and the second frame moves with it.
local function row(text: string): number
    canopy.prepare()
    local at = canopy.find_text(text)
    assert(at, text .. " shows")
    return at.y
end

local short = row("Press n for the next note")
canopy.assert(canopy.shows("2.1 fixes the paste"), "the first note shows without its markers")
canopy.assert(not canopy.shows("**2.1"), "strong text shows no markers")

canopy.send_key("n")
local tall = row("Press n for the next note")
canopy.assert(tall > short, "a taller note moves the next frame down")
canopy.assert(canopy.shows("Esc keeps the change"), "the new note shows whole")
canopy.assert(not canopy.shows("2.1 fixes the paste"), "the old note is gone")

canopy.send_key("n")
canopy.assert(row("Press n for the next note") < tall, "a shorter note moves it back up")
canopy.assert(canopy.shows("Harbor"), "a note shows its table")

canopy.send_key("n")
canopy.assert(row("Press n for the next note") == short, "the first note takes its first height")

-- In twelve rows the page scrolls, and the notes keep their heights.
canopy.send_key("n")
for _, key in { "Ctrl+l", "Down", "Down", "Enter" } do
    canopy.send_key(key)
end
canopy.prepare()
canopy.assert(not canopy.shows("Press n for the next note"), "the second note starts below the view")
canopy.send_key("PageDown")
canopy.send_key("PageDown")
canopy.assert(row("Press n for the next note") >= 0, "the page scrolls to it")
