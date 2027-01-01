-- Thousands of same-named siblings that come or go in one frame: the tracker
-- names each by its ordinal and walks their parent once, not once for each.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

local SIBLINGS = 3000
local source = fs.readFile("tools/plugin_ws_bridge/BridgeStudioChanges.module.luau")
local first = assert(source:find("\tlocal function invalidateSiblingOrdinals(", 1, true))
local after = assert(source:find("\tlocal function pathSegmentsAndOrdinalsForInstance(", first, true))
local state = {
	ordinalCacheByParent = {},
	ordinalFrame = 0,
	ordinalUnobserved = 0,
	itemChangedAvailable = true,
}
local nextFrame
local game = { GetService = function(_, name)
	assert(name == "RunService")
	return { Heartbeat = { Connect = function(_, callback)
		nextFrame = callback
		return {}
	end } }
end }
local invalidate, append, ordinalOf = luau.load(
	`local state, game = ...\n{source:sub(first, after - 1)}\nreturn invalidateSiblingOrdinals, appendSiblingOrdinal, siblingOrdinal`
)(state, game)

local walks = 0
local parent = { children = {} }
function parent.GetChildren()
	walks += 1
	return table.clone(parent.children)
end
local function add(name: string)
	local child = { Name = name, Parent = parent }
	table.insert(parent.children, child)
	return child
end
local parts = {}
for index = 1, SIBLINGS do
	parts[index] = add(if index % 3 == 0 then "Lamp" else "Part")
end
local function nth(index: number): number
	return if index % 3 == 0 then index // 3 else index - index // 3
end
for index, part in parts do
	assert(ordinalOf(part, parent) == nth(index))
end
assert(walks == 1, `{walks} walks to name {SIBLINGS} siblings`)

-- Removed from the front, in one frame: each goes by the name it had before.
for index = 1, SIBLINGS - 10 do
	parts[index].Parent = nil
	invalidate(parent, "removal")
	assert(ordinalOf(parts[index], parent) == nth(index), `the removed {index} is named as another`)
end
parent.children = table.move(parts, SIBLINGS - 9, SIBLINGS, 1, {})
assert(walks == 1, `{walks} walks for a removal within one frame`)
nextFrame()
for index, part in parent.children do
	assert(ordinalOf(part, parent) == (if part.Name == "Lamp" then (index + 2) // 3 else index - (index + 2) // 3))
end
assert(walks == 2, "what is left is numbered anew once")

-- Added in one frame: each takes the next number of its name.
local left = { Part = 0, Lamp = 0 }
for _, part in parent.children do
	left[part.Name] += 1
end
for index = 1, SIBLINGS do
	append(add("Part"), parent)
	assert(ordinalOf(parent.children[#parent.children], parent) == left.Part + index)
end
assert(walks == 2, `{walks - 2} walks for an addition within one frame`)

-- A rename among them cannot be told from the numbers before, so it counts.
parent.children[1].Name = "Renamed"
invalidate(parent, "change")
assert(ordinalOf(parent.children[1], parent) == 1 and walks == 3)
print("Sibling burst: a parent is walked once a frame, and everybody keeps the name the last capture has")
