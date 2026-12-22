canopy.assert(canopy.shows("Buy milk"), "fixture should render the first item")
canopy.assert(
    canopy.shows("Ship fixture-driven smoke tests"),
    "fixture should render the second item"
)

canopy.send_key("d")

canopy.assert(
    not canopy.shows("Buy milk"),
    "delete should remove the selected item from the rendered buffer"
)
canopy.assert(
    canopy.shows("Ship fixture-driven smoke tests"),
    "delete should keep the remaining fixture items visible"
)
