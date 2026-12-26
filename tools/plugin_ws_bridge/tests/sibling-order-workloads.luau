local fs = require("@lune/fs")
local luau = require("@lune/luau")

-- A large upsert reaches the plugin in 5,000-entry batches that share no
-- resolved-entry map: the later batches find their parents live, by identity
-- or, without one, by name and sibling ordinal. The sorted order must therefore
-- create same-named siblings in ordinal order, so the live order matches the
-- ordinals the store assigned.
local mockGame = {}
local Identity = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeIdentity.module.luau"), {
	environment = { game = mockGame },
})()
local source = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")
local function extract(first, after, environment, returned)
	local start = assert(source:find(first, 1, true))
	local finish = assert(source:find(after, start, true))
	return luau.load(source:sub(start, finish - 1) .. "\nreturn " .. returned, { environment = environment })()
end
local cloneArray = extract("local function cloneArray(", "local function denseArrayLength(", {}, "cloneArray")
local sortedInstanceEntries = extract("local function entryApplyOrder(", "local function syncDesiredEntry(", {
	cloneArray = cloneArray,
	pathKey = Identity.pathKey,
	pathCacheKey = Identity.pathCacheKey,
	settingsIdText = function(raw) return if type(raw) == "string" then raw else nil end,
	BridgeEditorSync = {},
	BridgeInstanceSwap = { load = function(model) return model end },
}, "sortedInstanceEntries")

local function node(name)
	local children = {}
	return {
		Name = name,
		children = children,
		GetChildren = function() return table.clone(children) end,
		IsA = function() return false end,
		FindFirstChild = function(_, childName)
			for _, child in children do
				if child.Name == childName then
					return child
				end
			end
			return nil
		end,
	}
end
local service = node("ServerStorage")
mockGame.GetService = function(_, name)
	assert(name == "ServerStorage", name)
	return service
end

local rows = {}
local function row(segments, ordinals, className)
	rows[#rows + 1] = {
		pathSegments = segments,
		pathOrdinals = ordinals,
		className = className,
		settingsId = string.format("%x", #rows + 1),
	}
end
local props = { "ServerStorage", "Maps", "Village", "Props" }
row({ "ServerStorage", "Maps" }, { 1, 1 }, "Folder")
row({ "ServerStorage", "Maps", "Village" }, { 1, 1, 1 }, "Model")
row(props, { 1, 1, 1, 1 }, "Model")
-- Twelve same-named siblings: ordinals 10..12 sort before 2 as text. Each
-- holds a different number of same-named parts so the live order matters.
for model = 1, 12 do
	row({ "ServerStorage", "Maps", "Village", "Props", "Model" }, { 1, 1, 1, 1, model }, "Model")
	for part = 1, (model % 3) + 1 do
		row({ "ServerStorage", "Maps", "Village", "Props", "Model", "Part" }, { 1, 1, 1, 1, model, part }, "Part")
		row(
			{ "ServerStorage", "Maps", "Village", "Props", "Model", "Part", "Texture" },
			{ 1, 1, 1, 1, model, part, 1 },
			"Texture"
		)
	end
	row({ "ServerStorage", "Maps", "Village", "Props", "Model", "Model" }, { 1, 1, 1, 1, model, 1 }, "Model")
end
local shuffled = table.clone(rows)
for index = #shuffled, 2, -1 do
	local swap = (index * 7919) % index + 1
	shuffled[index], shuffled[swap] = shuffled[swap], shuffled[index]
end

local entries = sortedInstanceEntries({ instances = shuffled, model = { ["5"] = "the fifth" } }, "ServerStorage")
assert(#entries == #rows, `Expected {#rows} entries, got {#entries}`)
for _, entry in entries do
	assert(entry.loaded == if entry.settingsId == shuffled[5].settingsId then "the fifth" else nil,
		"What Studio loaded goes by the number of its row in the request")
end

local function parentParts(entry)
	local segments, ordinals = {}, {}
	for i = 1, #entry.pathSegments - 1 do
		segments[i] = entry.pathSegments[i]
		ordinals[i] = entry.pathOrdinals[i]
	end
	return segments, ordinals
end

local seen = {}
local created = {}
local batchBoundary = math.floor(#entries / 2)
for index, entry in entries do
	local parentSegments, parentOrdinals = parentParts(entry)
	local parentKey = Identity.pathCacheKey(parentSegments, parentOrdinals)
	if #parentSegments > 1 then
		assert(seen[parentKey], `{entry.key} arrived before its parent`)
	end
	-- The first batch keeps the parents it created; the second batch only
	-- has the live tree.
	local parent = if index <= batchBoundary then created[parentKey] else nil
	parent = parent or Identity.resolvePathSegments(parentSegments, nil, parentOrdinals)
	assert(parent ~= nil, `Live lookup found no parent for {entry.key}`)
	local instance = node(entry.pathSegments[#entry.pathSegments])
	instance.Parent = parent
	parent.children[#parent.children + 1] = instance
	seen[entry.key] = true
	created[entry.key] = instance
end

for _, entry in entries do
	local live = Identity.resolvePathSegments(entry.pathSegments, nil, entry.pathOrdinals)
	assert(live == created[entry.key], `Live ordinals of {entry.key} name another sibling`)
end
print("Sibling order: same-named siblings are created in ordinal order so later batches resolve parents live")

-- A later batch names what it moves by its place before the first one, which
-- took same-named siblings away and renamed their parent.
local InstanceSwap = require("../BridgeInstanceSwap.module")
local box, shelf, pillars = node("Box"), node("Shelf"), {}
for _, parent in { box, shelf } do
	parent.Parent = service
	table.insert(service.children, parent)
end
for index = 1, 6 do
	pillars[index] = node("Pillar")
	pillars[index].Parent = box
	table.insert(box.children, pillars[index])
end
local placements = InstanceSwap.placements()
for _, index in { 1, 3, 6, 2, 5, 4 } do
	local pillar = Identity.resolvePathSegments({ "ServerStorage", "Box", "Pillar" }, nil, { 1, 1, index }, placements.named)
	assert(pillar == pillars[index], `The place before the push of pillar {index} names another one`)
	InstanceSwap.remember(placements, pillar)
	table.remove(box.children, table.find(box.children, pillar))
	table.insert(shelf.children, pillar)
	pillar.Parent, pillar.Name = shelf, "Post"
	InstanceSwap.remember(placements, box)
	box.Name = "Crate"
end
print("Sibling order: later batches find what they move by its place before the push")

-- Studio takes the place of one that leaves more than 20 children with the last
-- of them. What `jumped` tells is enough to know every order then: the ones of a
-- name that stayed, those that came in turn, and each that jumped at its number.
local place = node("Place")
local Swap = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeInstanceSwap.module.luau"), {
	environment = { game = place },
})()
local function instance(name, parent)
	local made = node(name)
	made.ClassName, made.Parent = name, parent
	made.IsDescendantOf = function(self, above)
		return self.Parent == above or self.Parent ~= nil and self.Parent:IsDescendantOf(above)
	end
	if parent ~= nil and parent ~= place then
		table.insert(parent.children, made)
	end
	return made
end
local function put(child, parent)
	if child.Parent ~= nil then
		local siblings = child.Parent.children
		local at, last = table.find(siblings, child), #siblings
		if last > 20 then
			siblings[at] = siblings[last]
			table.remove(siblings)
		else
			table.remove(siblings, at)
		end
	end
	child.Parent = parent
	if parent ~= nil then
		table.insert(parent.children, child)
	end
end
local jumps = 0
for seed = 1, 300 do
	math.randomseed(seed)
	local top = instance("ServerStorage", place)
	local parents, all, before = {}, {}, {}
	for index = 1, 3 do
		parents[index] = instance("Box", top)
		for _ = 1, math.random(15, 40) do
			table.insert(all, instance(if math.random(1, 4) == 1 then "Door" else "Car", parents[index]))
		end
	end
	for _, parent in { top, table.unpack(parents) } do
		before[parent] = {}
		for _, child in parent.children do
			table.insert(before[parent], { child, child.Name })
		end
	end
	local came, ids = {}, {}
	local own = Swap.watched({
		move = put,
		rename = function(child, name)
			child.Name = name
		end,
	})
	for step = 1, math.random(1, 12) do
		local parent = parents[math.random(1, 3)]
		local kind, child = math.random(1, 6), all[math.random(1, #all)]
		if kind == 1 then
			child = instance("Car")
			ids[child] = `made {step}`
			table.insert(all, child)
			own.move(child, parent)
			table.insert(came, child)
		elseif kind == 6 then
			own.move(parent.children[#parent.children - math.random(0, 3)], nil)
		elseif child.Parent == nil then
			continue
		elseif kind == 2 then
			own.rename(child, "Bus")
		elseif kind == 3 and child.Parent ~= parent and ids[child] == nil and not table.find(came, child) then
			own.move(child, parent)
			table.insert(came, child)
		elseif ids[child] == nil then
			own.move(child, nil)
		end
	end
	local function found(jump)
		if jump.names == nil then
			for child, id in ids do
				if id == jump.id then
					return child
				end
			end
		end
		local at = top
		for level = 2, #jump.names do
			local number = 0
			local parent = at
			at = nil
			for _, stood in before[parent] do
				number += if stood[2] == jump.names[level] then 1 else 0
				if stood[2] == jump.names[level] and number == jump.ordinals[level] then
					at = stood[1]
				end
			end
		end
		return at
	end
	local jumped = {}
	for _, jump in own.jumped(ids) or {} do
		jumped[assert(found(jump), "A jump names nothing")] = jump.now
		jumps += 1
	end
	for _, parent in parents do
		local live, told, put = {}, {}, {}
		local function see(child, list)
			if child.Parent == parent then
				list[child.Name] = list[child.Name] or {}
				table.insert(list[child.Name], child)
			end
		end
		for _, child in parent.children do
			see(child, live)
		end
		for _, stood in before[parent] do
			if not table.find(came, stood[1]) then
				see(stood[1], if jumped[stood[1]] then put else told)
			end
		end
		for _, child in came do
			see(child, if jumped[child] then put else told)
		end
		for name, wanted in live do
			local list, late = told[name] or {}, put[name] or {}
			table.sort(late, function(left, right)
				return jumped[left] < jumped[right]
			end)
			for _, child in late do
				table.insert(list, jumped[child], child)
			end
			for index, child in wanted do
				assert(list[index] == child, `Seed {seed}: number {index} of {name} is another one`)
			end
		end
	end
end
assert(jumps > 300, `Only {jumps} jumped`)
print("Sibling order: Studio's own order after a change is known from what it tells")

-- A pull asks for the order of children that share their names by the ids of
-- their parents: those of the same path are told apart, and one that is gone
-- has none.
local storage = instance("ServerStorage", place)
place.FindService = function(_, name)
	return if name == "ServerStorage" then storage else nil
end
local count = 0
local function known(name, parent)
	local made = instance(name, parent)
	count += 1
	local id = `0_{count}`
	made.GetDebugId = function()
		return id
	end
	return id
end
known("Box", storage)
local box = known("Box", storage)
local second = storage.children[2]
known("Lamp", second)
local cars = { known("Car", second), known("Car", second) }
local asked = {
	{ pathSegments = { "ServerStorage", "Box" }, debugId = box },
	{ pathSegments = { "ServerStorage", "Box" }, debugId = "gone" },
	{ pathSegments = { "ServerStorage" } },
}
local lists = Swap.namesakes(asked)
assert(table.concat(lists[1], " ") == table.concat(cars, " "))
assert(lists[2] == false and #lists[3] == 2 and lists[3][2] == box)
print("Sibling order: children that share their names are told in Studio's order")
