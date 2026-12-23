local document = assert(canopy.find_node("**/markdown"), "the reader should be mounted")

-- A worker lays each page out, so wait until the page shows.
local function wait_for_page(text: string)
    canopy.wait_for(function()
        return canopy.shows(text) and canopy.run(command.markdown.ready(), document)
    end, 5000)
end

wait_for_page("This page shows in")

-- Tab selects the first link, and Enter follows it at once.
canopy.send_key("Tab")
canopy.send_key("Enter")
wait_for_page("A link to another file")

canopy.send_key("Backspace")
wait_for_page("This page shows in")

-- The page stays when a link names no file, and a notice says so.
for _, key in { "Tab", "Tab", "Tab", "Enter" } do canopy.send_key(key) end
canopy.wait_for(function() return canopy.shows("nothing named nowhere.md") end, 5000)
canopy.assert(canopy.shows("This page shows in"), "the page should stay")

-- A web link goes to the desktop, which this headless run keeps in a log.
canopy.send_key("shift-Tab")
canopy.send_key("shift-Tab")
canopy.send_key("Enter")
wait_for_page("A link to another file")
canopy.send_key("Tab")
canopy.send_key("Enter")
canopy.wait_for(function() return canopy.desktop_log().opened[1] == "https://commonmark.org/" end, 5000)
