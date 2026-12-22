-- Explicit targets keep queries valid from the automation root and modal focus.
local function gym<T>(call: CommandCall & { read result: T }): T
    local node = canopy.find_node("**/markdown_gym")
    if not node then error("the Markdown gym is not mounted") end
    return canopy.run(call, node)
end
local function reader<T>(call: CommandCall & { read result: T }): T
    local node = canopy.find_node("**/markdown")
    if not node then error("the document controller is not mounted") end
    return canopy.run(call, node)
end
local function cells<T>(call: CommandCall & { read result: T }): T
    local node = canopy.find_node("**/markdown_inspector/**/table_view")
    if not node then error("the shared table inspector is not mounted") end
    return canopy.run(call, node)
end

-- Every wait observes explicit worker/publication state. No guessed frame count.
local function ready()
    canopy.wait_for(function()
        return gym(command.markdown_gym.ready())
    end, 5000)
    canopy.prepare()
    canopy.assert(gym(command.markdown_gym.accepted_revision()) == gym(command.markdown_gym.displayed_revision()), "the current accepted revision is displayed")
end
local function close_inspector()
    canopy.send_key("Escape")
    canopy.wait_for(function() return not gym(command.markdown_gym.inspector_open()) end, 5000)
    canopy.prepare()
end
-- The run has no desktop, so each copy and each URL goes to the log. A worker
-- prepares the text of a copy. Return the copy that comes after `count` others.
local function copied(count: number): string
    canopy.wait_for(function() return #canopy.desktop_log().copied > count end, 5000)
    return canopy.desktop_log().copied[count + 1]
end

ready()
gym(command.markdown_gym.focus_reader())
canopy.assert(gym(command.markdown_gym.focused()), "the reading surface accepts focus")
canopy.assert(canopy.shows("A reader for"), "the realistic fixture is rendered")
local epoch = gym(command.markdown_gym.epoch())
local revision = gym(command.markdown_gym.displayed_revision())

-- An external link opens an inspectable modal. Only an explicit Open opens the
-- URL, and close restores the same reading surface.
reader(command.markdown.next_object(1))
reader(command.markdown.activate())
canopy.wait_for(function() return gym(command.markdown_gym.inspector_ready()) end, 5000)
canopy.assert(#canopy.desktop_log().opened == 0, "an inspected link waits for Open")
canopy.send_key("Ctrl+o")
canopy.wait_for(function() return #canopy.desktop_log().opened > 0 end, 5000)
canopy.assert(table.concat(canopy.desktop_log().opened, " ") == "https://example.com/releases?channel=stable#notes", "Open opens the resolved URL once")
close_inspector()
canopy.assert(gym(command.markdown_gym.focused()), "closing the inspector restores focus")

-- Object order follows source order: two more links, then the code card and
-- table card. Hidden lines and cells remain available through their inspectors.
reader(command.markdown.next_object(1))
reader(command.markdown.next_object(1))
reader(command.markdown.next_object(1))
reader(command.markdown.activate())
canopy.wait_for(function() return gym(command.markdown_gym.inspector_ready()) end, 5000)
canopy.send_key("y")
canopy.send_key("a")
local block = copied(0)
canopy.assert(block:find("acknowledge(revision);", 1, true) ~= nil, "Copy Block includes lines omitted from the code card")
canopy.assert(block:sub(-2) == "}\n", "Copy Block retains the final newline")
close_inspector()

reader(command.markdown.next_object(1))
reader(command.markdown.activate())
canopy.wait_for(function() return gym(command.markdown_gym.inspector_ready()) end, 5000)
canopy.send_key("Shift+Right")
canopy.send_key("Shift+Down")
canopy.send_key("y")
canopy.send_key("t")
local rectangle = copied(1)
canopy.assert(rectangle == "Source\tready\nParse\tready\n", "table rectangle copy uses full cells and TSV framing: " .. string.format("%q", rectangle))
cells(command.table_view.goto(1, 3))
canopy.send_key("Enter")
canopy.wait_for(function() return canopy.find_node("**/markdown_inspector/**/markdown_source") ~= nil and gym(command.markdown_gym.inspector_ready()) end, 5000)
canopy.send_key("y")
canopy.send_key("a")
canopy.assert(copied(2) == "CRLF, tabs, and final newlines remain exact", "cell detail copies the complete original value")
canopy.send_key("Escape")
canopy.prepare()
close_inspector()

-- A wikilink names a note for the host. Activating its search match inspects
-- it, and Open asks the host to follow it rather than opening a URL.
gym(command.markdown_gym.search("Verber"))
ready()
reader(command.markdown.search_next(1))
reader(command.markdown.activate())
canopy.wait_for(function() return gym(command.markdown_gym.inspector_ready()) end, 5000)
canopy.send_key("Ctrl+o")
canopy.wait_for(function() return gym(command.markdown_gym.last_local()) ~= "" end, 5000)
canopy.assert(gym(command.markdown_gym.last_local()) == "work/verber", "Open follows a wikilink locally: " .. gym(command.markdown_gym.last_local()))
canopy.assert(#canopy.desktop_log().opened == 1, "a wikilink opens no URL")
close_inspector()
reader(command.markdown.clear_search())
ready()

-- Search includes payload omitted from inline table and source-card previews.
gym(command.markdown_gym.search("hidden-card-needle"))
ready()
canopy.assert(gym(command.markdown_gym.matches()) >= 2, "rendered search includes hidden card payloads")
reader(command.markdown.clear_search())
ready()
canopy.send_key("Ctrl+r")
ready()
canopy.assert(gym(command.markdown_gym.view()) == "source", "CtrlR activates Source")
canopy.assert(gym(command.markdown_gym.epoch()) == epoch, "view switching retains the source epoch")
canopy.assert(gym(command.markdown_gym.displayed_revision()) == revision, "view switching retains the source revision")
canopy.assert(gym(command.markdown_gym.focused()), "view switching preserves the focused reading region")
canopy.send_key("Ctrl+r")
ready()
canopy.assert(gym(command.markdown_gym.view()) == "rendered", "CtrlR returns to Rendered")

-- Original CRLF, a tab, UTF-8, and the final newline reach the clipboard.
gym(command.markdown_gym.exact_source())
ready()
reader(command.markdown.copy_source())
canopy.assert(copied(3) == "# Exact source\r\n\r\n\tlet label = \"界\";\r\nfinal line\r\n", "Source copy preserves exact accepted bytes")

-- Controlled streaming keeps a literal trailing table until a following block.
gym(command.markdown_gym.begin_stream())
reader(command.markdown.set_view_type("rendered"))
ready()
gym(command.markdown_gym.focus_reader())
local stream_epoch = gym(command.markdown_gym.epoch())
gym(command.markdown_gym.append_chunk())
ready()
gym(command.markdown_gym.append_chunk())
ready()
gym(command.markdown_gym.append_chunk())
ready()
canopy.assert(canopy.shows("| Phase |"), "the open trailing table remains literal Markdown")
canopy.send_key("Home")
canopy.prepare()
canopy.assert(reader(command.markdown.follow_state()) == "paused", "an actual scroll pauses follow")
gym(command.markdown_gym.append_chunk())
ready()
canopy.assert(reader(command.markdown.follow_state()) == "paused", "background publication preserves paused follow")
canopy.assert(gym(command.markdown_gym.epoch()) == stream_epoch, "append keeps the source epoch")
canopy.assert(gym(command.markdown_gym.focused()), "background publication preserves focus")
reader(command.markdown.follow())
canopy.prepare()
canopy.assert(canopy.shows("Published tail"), "follow reveals the newly published tail")
gym(command.markdown_gym.append_chunk())
gym(command.markdown_gym.finish())
ready()
canopy.assert(canopy.shows("finished"), "Finish records EOF interpretation")

gym(command.markdown_gym.begin_stream())
ready()
gym(command.markdown_gym.abort())
ready()
canopy.assert(canopy.shows("aborted"), "abort retains accepted output with a visible outcome")
gym(command.markdown_gym.replace())
ready()
canopy.assert(gym(command.markdown_gym.epoch()) ~= stream_epoch, "replace creates a new epoch")
gym(command.markdown_gym.partial_source())
ready()
canopy.assert(not gym(command.markdown_gym.rendered_available()), "a partial file prefix cannot activate Rendered")
gym(command.markdown_gym.replace())
ready()
canopy.send_key("Ctrl+l")
canopy.send_key("Down")
canopy.send_key("Enter")
ready()
gym(command.markdown_gym.glyphs())
ready()
gym(command.markdown_gym.theme())
canopy.prepare()
canopy.assert(canopy.shows("ASCII"), "the geometry preset remains visible")

-- A reader that rests in the block cursor marks a unit at once. j moves it,
-- Escape keeps it, and select_block_at marks the unit that holds a byte.
gym(command.markdown_gym.block_cursor())
ready()
gym(command.markdown_gym.focus_reader())
local first = gym(command.markdown_gym.block())
canopy.assert(first ~= "", "a reader that rests in the block cursor marks a unit")
canopy.send_key("j")
canopy.prepare()
canopy.assert(gym(command.markdown_gym.block()) ~= first, "j marks the next unit")
canopy.send_key("Escape")
canopy.prepare()
canopy.assert(gym(command.markdown_gym.block()) ~= "", "Escape keeps the block cursor of a view that rests in it")
reader(command.markdown.select_block_at(0))
canopy.prepare()
canopy.assert(gym(command.markdown_gym.block()) == first, "select_block_at marks the unit that holds the byte")
local state: any = reader(command.markdown.state())
canopy.assert(state.rendered_mode == "interact" and state.block ~= nil, "state reports the marked unit")
