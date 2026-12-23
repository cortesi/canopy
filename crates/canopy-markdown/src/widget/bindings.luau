-- The reader's default keys, which a host takes with markdown.default_bindings().

-- The reader's own keys bind on the reader, which a host may focus, on its
-- search field, and on its rendered and source views. An open inspector lies
-- beside these, so the reader's keys never reach into it, and its commands
-- are disabled while an inspector covers it. The block editor lies outside
-- these paths too, so the reader's keys never reach the editor.
local reader_paths = {
    "**/markdown/",
    "**/markdown_reader/search_bar/**/",
    "**/markdown_body/markdown_rendered/",
    "**/markdown_body/markdown_source/",
}
canopy.keymap({
    path = reader_paths,
    { key = "i", description = "Block cursor", action = command.markdown.interact() },
    { key = "v", description = "Select text", action = command.markdown.select_text() },
    { key = "Escape", description = "Exit", action = command.markdown.escape() },
    { key = "/", description = "Search", action = command.markdown.start_search() },
    { key = "y", description = "Copy", action = canopy.menu("copy") },
    { key = "f", description = "Follow tail", action = command.markdown.follow() },
    { key = "n", description = "Next match", action = command.markdown.search_next(1) },
    { key = "N", description = "Previous match", action = command.markdown.search_next(-1) },
    { key = "e", description = "Edit block", action = command.markdown.edit_block() },
    { key = "a", description = "Add block", action = command.markdown.append_block() },
    { key = "d", description = "Delete block", action = command.markdown.delete_block() },
    -- Dormant intents let a source view keep the host's focus traversal,
    -- where a disabled command would take Tab.
    { key = "Enter", description = "Inspect", action = "markdown.activate" },
    { key = "Tab", description = "Next", action = "markdown.object_next" },
    {
        key = "shift-Tab",
        description = "Previous",
        action = "markdown.object_previous",
    },
})
canopy.keymap({
    path = reader_paths,
    phase = "before_widget",
    { key = "ctrl-r", description = "Rendered or source", action = command.markdown.toggle_view_type() },
    { key = "ctrl-s", description = "Inspect source", action = command.markdown.inspect_source() },
    { key = "ctrl-o", description = "Return from jump", action = command.markdown.return_from_jump() },
})
-- y opens the copy menu. It lists only what can be copied now: this is
-- the item the reader selects, and source is the whole document.
canopy.keymap({
    mode = "copy",
    path = reader_paths,
    { key = "t", description = "this", action = command.markdown.copy_item() },
    { key = "s", description = "source", action = command.markdown.copy_source() },
})

-- Navigation of the reader, its rendered view, and the table that an inspector
-- shows. An inspector is a scoped modal, which admits only bindings with a path,
-- so the keys of nav.default_bindings() do not reach its table.
canopy.keymap({
    path = { "**/markdown/", "**/markdown_rendered/", "**/markdown_inspector/**/table_view/**/" },
    { key = { "Up", "k" }, description = "Up", action = "canopy.nav.up" },
    { key = { "Down", "j" }, description = "Down", action = "canopy.nav.down" },
    { key = { "Left", "h" }, description = "Left", action = "canopy.nav.left" },
    { key = { "Right", "l" }, description = "Right", action = "canopy.nav.right" },
    { key = "PageUp", description = "Page up", action = "canopy.nav.page_up" },
    { key = { "PageDown", "Space" }, description = "Page down", action = "canopy.nav.page_down" },
    { key = "g", description = "First", action = "canopy.nav.first" },
    { key = "G", description = "Last", action = "canopy.nav.last" },
})
-- The path of the inspector's table would outrank the table's own Home and End,
-- which go to the ends of a row, so only the reader takes these two.
canopy.keymap({
    path = { "**/markdown/", "**/markdown_rendered/" },
    { key = "Home", description = "First", action = "canopy.nav.first" },
    { key = "End", description = "Last", action = "canopy.nav.last" },
})

-- The block editor's ctrl-x drops the edit before the editor reads the key,
-- so vi visual mode never takes it for x. It binds only while the editor is
-- open, so a host's ctrl-x reaches the host otherwise. Esc that the editor
-- leaves reaches the reader, whose escape commits.
canopy.keymap({
    path = "**/markdown_slot/**/",
    phase = "before_widget",
    { key = "ctrl-x", description = "Discard", action = command.markdown.discard_block(false) },
})

-- The keys of a table that an inspector shows.
table_view.default_bindings()

-- The inspector's copy menu. Its scoped modal admits these keys, and the
-- reader's, so a host can give y to its own menu, and source still copies
-- the whole document. The y binds after the table's keys, so it outranks
-- the table's own y. This is what the inspector selects, or else its whole
-- content, and all is the whole content.
canopy.keymap({
    path = "**/markdown_inspector/**/",
    phase = "before_widget",
    { key = "y", description = "Copy", action = canopy.menu("copy") },
})
canopy.keymap({
    mode = "copy",
    path = "**/markdown_inspector/**/",
    { key = "t", description = "this", action = command.markdown_inspector.copy_selection() },
    { key = "a", description = "all", action = command.markdown_inspector.copy_all() },
})
