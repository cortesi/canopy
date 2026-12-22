-- The chart gym draws its widgets and primitives from live data, p pauses
-- it, Tab moves through its pages, and t moves through the themes.
local function frame()
    canopy.prepare()
    local snapshot = canopy.snapshot()
    assert(snapshot, "a frame is published")
    return snapshot
end

canopy.prepare()
local live = canopy.screen_text()
canopy.assert(canopy.shows("default dark · live"), "the gym starts live")
canopy.wait_for(function()
    return canopy.screen_text() ~= live
end, 5000)

canopy.send_key("p")
canopy.assert(canopy.shows("paused"), "p pauses the gym")
for _, part in { "tokens", "cache hit", "output", "context", "sparklines", "meters" } do
    canopy.assert(canopy.shows(part), "the widgets page shows " .. part)
end

-- The text page opens on the ladder of big text: this is the top row of
-- "12" in the compact face.
canopy.send_key("Tab")
canopy.assert(canopy.shows("▄█  ▀▀█"), "the text page draws big digits")

canopy.send_key("Tab")
for _, heading in { "stacked bars", "eighths", "gradient", "columns", "braille" } do
    canopy.assert(canopy.shows(heading), "the primitives page shows " .. heading)
end
for _, glyph in { "▏", "▎", "▍", "▌", "▋", "▊", "▉", "▁", "▂", "▃", "▄", "▅", "▆", "▇" } do
    canopy.assert(canopy.shows(glyph), "the ramps draw " .. glyph)
end

-- While the gym is paused, only the theme changes the bars.
local alpha = canopy.find_text("alpha")
assert(alpha, "the primitives page shows the alpha bar")
local row = alpha.y + 1
local first = frame()
canopy.send_key("t")
local second = frame()
canopy.assert(canopy.shows("solarized dark"), "t shows the next theme")
local changed = false
for x, cell in first.cells[row] do
    if cell.fg ~= second.cells[row][x].fg then
        changed = true
    end
end
canopy.assert(changed, "the next theme repaints the bars")

-- The columns page charts the attempts. The cursor starts off, and h puts it
-- on the attempt before the newest, which the inspector line describes.
canopy.send_key("Tab")
canopy.assert(canopy.shows("column chart"), "the columns page shows its chart")
canopy.assert(canopy.shows("┄"), "the chart marks the context window")
canopy.assert(canopy.shows("no attempt under the cursor"), "the inspector starts empty")
canopy.send_key("h")
canopy.assert(canopy.shows("cursor #"), "h moves the cursor onto an attempt")
canopy.assert(canopy.shows("▲"), "the axis marks the cursor")
