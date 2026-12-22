local root = canopy.node_info(canopy.root())
canopy.assert(root.name == "root", "expected the framework root")

local node = canopy.find_node("**/hello")
canopy.assert(node ~= nil, "hello widget should be mounted")
canopy.assert(canopy.focused() == node, "hello widget should have focus")

canopy.assert(canopy.shows("Hello, Canopy!"), "greeting should render")
canopy.assert(canopy.shows("count: 0"), "counter should start at zero")

hello.bump(2)
canopy.assert(canopy.shows("count: 2"), "a command call should update the counter")

canopy.send_key("+")
canopy.assert(canopy.shows("count: 3"), "a bound key should run the command")

canopy.send_key("-")
canopy.assert(canopy.shows("count: 2"), "the counter should go back down")
