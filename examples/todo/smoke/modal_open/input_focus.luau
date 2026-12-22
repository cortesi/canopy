canopy.prepare()
local frame = canopy.snapshot()
if frame == nil then error("missing completed frame") end
local prompt = canopy.find_node("**/prompt")
if prompt == nil then error("missing prompt") end
local input = frame.focus
canopy.assert(input ~= nil, "modal_open must give the keyboard to a node")
local found = false
for _, node in frame.nodes do
    if node.id == input then
        found = true
        canopy.assert(node.attached and node.displayed and node.intersects_viewport)
        canopy.assert(node.semantics.role == "input")
        canopy.assert(node.semantics.label == "New todo item")
        canopy.assert(node.semantics.value == "")
    end
end
canopy.assert(found, "the field must appear in the completed frame")
canopy.assert(canopy.shows("Add item", prompt), "the prompt must show its title")
