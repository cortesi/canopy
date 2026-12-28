-- The image viewer opens with native graphics. Compare it with block
-- elements and the chart of glyphs for each tier.
local function keys(list: { string })
    for _, key in list do
        canopy.send_key(key)
    end
    canopy.prepare()
end

canopy.shot("imgview", { title = "Image viewer", caption = "The terminal displays the photograph with Kitty graphics. Compare the fine detail with the block rendering on the next page." })
-- t steps the tier from the terminal's glyphs through half blocks and
-- quadrants to the block elements.
keys({ "t", "t", "t" })
canopy.shot("imgview-blocks", { title = "Image in block elements", caption = "The same photograph drawn with block elements. Look for the coarser edges along the diagonals." })
keys({ "c" })
canopy.shot("imgview-glyphs", { title = "Glyph chart", caption = "Every glyph of the full tier between bars, and runs that should join." })
