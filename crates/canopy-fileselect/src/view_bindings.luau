-- Call file_select.default_bindings() after markdown.default_bindings().
-- The host supplies its own keys to enter and leave the view.
local fs = command.file_select
local iv = command.image_view

-- The same keys move a file in the view or a pinned file in the tabs column.
-- A more specific path lets a child such as the video player take a key first.
canopy.keymap({
    path = { "view", "tabs" },
    { key = { "j", "down" }, description = "Down", action = fs.pan_view("down") },
    { key = { "k", "up" }, description = "Up", action = fs.pan_view("up") },
    { key = "pagedown", description = "Page down", action = fs.page_view(1) },
    { key = "space", description = "Play / pause or page down", action = fs.play_or_page() },
    { key = "pageup", description = "Page up", action = fs.page_view(-1) },
    { key = { "g", "home" }, description = "Top of the file", action = fs.view_top() },
    { key = { "G", "end" }, description = "End of the file", action = fs.view_bottom() },
    { key = "+", description = "Zoom an image in", action = iv.zoom("in") },
    { key = "-", description = "Zoom an image out", action = iv.zoom("out") },
    { key = ",", description = "Previous animation frame", action = fs.step_media_frame(-1) },
    { key = ".", description = "Next animation frame", action = fs.step_media_frame(1) },
    { key = "]", description = "Next page", action = fs.step_page(1) },
    { key = "[", description = "Previous page", action = fs.step_page(-1) },
    { key = "i", description = "Interact", action = fs.interact() },
})

canopy.keymap({
    path = "view",
    { key = "/", description = "Find", action = fs.start_search() },
    { key = "n", description = "Next search match", action = fs.search_next(1) },
    { key = "N", description = "Previous search match", action = fs.search_next(-1) },
})

-- Enter starts playback only on the contact sheet.
canopy.keymap({
    path = "**/filmstrip",
    { key = "enter", description = "Play video", action = fs.start_playback() },
})

-- Focused animated image pin controls.
local anim = command.animated_image_pane
canopy.keymap({
    path = "**/animated_image",
    { key = "space", description = "Play / pause", action = anim.toggle_play() },
    { key = ",", description = "Previous frame", action = anim.step_frame(-1) },
    { key = ".", description = "Next frame", action = anim.step_frame(1) },
    { key = "+", description = "Zoom in", action = iv.zoom("in") },
    { key = "-", description = "Zoom out", action = iv.zoom("out") },
})

-- While the player has focus, its keys also appear in contextual help.
local vp = command.video_player_pane
canopy.keymap({
    path = "**/video_player",
    { key = { "space", "k" }, description = "Play / pause", action = vp.toggle_play() },
    { key = { "left", "h" }, description = "Seek -5s", action = vp.seek_by(-5) },
    { key = { "right", "l" }, description = "Seek +5s", action = vp.seek_by(5) },
    { key = { "shift-left", "H" }, description = "Seek -30s", action = vp.seek_by(-30) },
    { key = { "shift-right", "L" }, description = "Seek +30s", action = vp.seek_by(30) },
    { key = { "up", "+" }, description = "Volume +10%", action = vp.adjust_volume(0.1) },
    { key = { "down", "-" }, description = "Volume -10%", action = vp.adjust_volume(-0.1) },
    { key = "m", description = "Mute", action = vp.toggle_mute() },
    { key = ",", description = "Previous frame", action = vp.step_frame(-1) },
    { key = ".", description = "Next frame", action = vp.step_frame(1) },
    { key = "g", description = "Start of video", action = vp.seek_percent(0) },
    { key = "G", description = "End of video", action = vp.seek_percent(100) },
    { key = { "esc", "q" }, description = "Stop playback", action = vp.stop_playback() },
})

-- Keep the view switcher available in a Markdown inspector. Leave the
-- inspector's own navigation and search keys alone.
canopy.keymap({
    path = "**/view/markdown_pane/markdown/**/",
    phase = "before_widget",
    { key = "v", description = "View", action = fs.view_switcher() },
})

canopy.keymap({
    path = {
        "**/view/markdown_pane/markdown/",
        "**/view/markdown_pane/markdown/markdown_layers/markdown_reader/**/",
    },
    phase = "before_widget",
    { key = "/", description = "Find", action = fs.start_search() },
    { key = "n", description = "Next search match", action = fs.search_next(1) },
    { key = "N", description = "Previous search match", action = fs.search_next(-1) },
    { key = { "g", "home" }, description = "Top of the file", action = fs.view_top() },
    { key = { "G", "end" }, description = "End of the file", action = fs.view_bottom() },
    { key = "space", description = "Page down", action = fs.page_view(1) },
    { key = "V", description = "Select rendered text", action = command.markdown.select_text() },
    { key = "ctrl-f", description = "Follow Markdown tail", action = command.markdown.follow() },
})
