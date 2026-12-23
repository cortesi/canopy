-- The Notes gym, at the note that shows a heading, a list, and an alert.
canopy.send_key("n")
canopy.prepare()
return {
    { id = "notes", title = "Markdown notes", caption = "Short Markdown texts at their natural height, in frames that fit them.", capture = canopy.capture() },
}
