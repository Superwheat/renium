local BridgeInstanceSwap = {}

-- New instances that hold a saved value no setter takes, such as the mesh of a
-- union, come in one model that Studio loads. Each has its number among the
-- instances of its request as its name there.
function BridgeInstanceSwap.load(model: string?): { [string]: Instance }
	local loaded = {}
	if model ~= nil then
		local saved = game:GetService("EncodingService"):Base64Decode(buffer.fromstring(model))
		for _, instance in ipairs(game:GetService("SerializationService"):DeserializeInstancesAsync(saved)) do
			loaded[instance.Name] = instance
		end
	end
	return loaded
end

function BridgeInstanceSwap.replace(
	instance: Instance,
	className: string,
	collectionService: any,
	removeInstance: (Instance) -> (),
	createInstance: ((string) -> Instance)?,
	assignParent: ((Instance, Instance?) -> ())?
): Instance
	local parent = instance.Parent
	if parent == nil then
		error("Cannot replace service root class for " .. instance:GetFullName())
	end

	local okCreate, replacement = pcall(createInstance or Instance.new, className)
	if not okCreate or replacement == nil then
		error(`Cannot create replacement {className} for {instance:GetFullName()}: {tostring(replacement)}`)
	end
	replacement.Name = instance.Name
	local movedChildren = {}
	local function setParent(target: Instance, nextParent: Instance?)
		if assignParent ~= nil then
			assignParent(target, nextParent)
		else
			target.Parent = nextParent
		end
	end
	local okSwap, swapErr = pcall(function()
		for attributeName, attributeValue in pairs(instance:GetAttributes()) do
			replacement:SetAttribute(attributeName, attributeValue)
		end
		for _, tag in ipairs(collectionService:GetTags(instance)) do
			collectionService:AddTag(replacement, tag)
		end
		for _, child in ipairs(instance:GetChildren()) do
			setParent(child, replacement)
			movedChildren[#movedChildren + 1] = child
		end
		removeInstance(instance)
		setParent(replacement, parent)
	end)
	if not okSwap then
		local rollbackErrors = {}
		local function rollback(operation, ...)
			local ok, result = pcall(operation, ...)
			if not ok then
				rollbackErrors[#rollbackErrors + 1] = tostring(result)
			end
		end
		rollback(setParent, replacement, nil)
		for index = #movedChildren, 1, -1 do
			rollback(setParent, movedChildren[index], instance)
		end
		rollback(setParent, instance, parent)
		rollback(replacement.Destroy, replacement)
		if #rollbackErrors > 0 then
			error(
				`Cannot replace {instance:GetFullName()} with {className}: {tostring(swapErr)}; rollback also failed: {table.concat(rollbackErrors, "; ")}`,
				0
			)
		end
		error(`Cannot replace {instance:GetFullName()} with {className}: {tostring(swapErr)}`, 0)
	end

	return replacement
end

-- A model lets go of its PrimaryPart when that leaves it: adds to `found` what
-- `instance` and the models above it name.
function BridgeInstanceSwap.primaryParts(instance: Instance?, found: { [Instance]: Instance }): { [Instance]: Instance }
	while instance ~= nil do
		if instance:IsA("Model") and found[instance] == nil then
			found[instance] = instance.PrimaryPart
		end
		instance = instance.Parent
	end
	return found
end

function BridgeInstanceSwap.restorePrimaryParts(
	found: { [Instance]: Instance },
	replacements: { [Instance]: Instance },
	writeProperty: (Instance, string, any) -> ()
)
	for model, primary in found do
		local part = replacements[primary] or primary
		if model.PrimaryPart ~= part and part:IsA("BasePart") then
			writeProperty(model, "PrimaryPart", part)
		end
	end
end

-- Where instances stood before a transaction first moved or renamed them. One
-- without a parent was made by it. `named` is a child index of that time: the
-- later requests of a push name what they move by its place before the first.
-- `left` has the parents that one of those that came since may have left.
function BridgeInstanceSwap.placements(): { [string]: any }
	local before, children = {}, {}
	local named = setmetatable({}, { __index = function(index, parent)
		if children[parent] == nil then
			return nil
		end
		local byName = {}
		for _, child in ipairs(children[parent]) do
			local name = if before[child] ~= nil then before[child].name else child.Name
			byName[name] = byName[name] or {}
			table.insert(byName[name], child)
		end
		index[parent] = byName
		return byName
	end })
	return { order = {}, before = before, children = children, named = named, left = {}, primaryParts = {} }
end

function BridgeInstanceSwap.remember(placements: { [string]: any }, instance: Instance)
	local parent, stood = instance.Parent, placements.before[instance]
	if stood ~= nil then
		if parent ~= nil and parent ~= stood.parent then
			placements.left[parent] = true
		end
		return
	end
	placements.before[instance] = { parent = parent, name = instance.Name }
	placements.order[#placements.order + 1] = instance
	if parent ~= nil and placements.children[parent] == nil then
		placements.children[parent] = parent:GetChildren()
		BridgeInstanceSwap.primaryParts(parent, placements.primaryParts)
	end
end

function BridgeInstanceSwap.made(placements: { [string]: any }, instance: Instance?): boolean
	local placement = placements.before[instance]
	return placement ~= nil and placement.parent == nil
end

-- Whether `instance` came under something the transaction made, and would go
-- with it.
function BridgeInstanceSwap.leaves(placements: { [string]: any }, instance: Instance): boolean
	local current: Instance? = instance
	while current ~= nil and placements.before[current] == nil do
		current = current.Parent
	end
	return BridgeInstanceSwap.made(placements, current)
end

-- Studio puts the last of more than 20 children in the place of one that
-- leaves. Gives the instances that stand before others of their name for that,
-- those that came last where one may have left right before them, and those
-- that got their name: each with its names and ordinals from before
-- the first change, unless it was made since, with its id where `ids` has one,
-- and its number among those of its name now.
function BridgeInstanceSwap.jumped(placements: { [string]: any }, ids: () -> { [Instance]: string }): { any }?
	local before, children = placements.before, placements.children
	local numbers, paths = {}, {}
	local function number(instance: Instance, parent: Instance): number?
		if numbers[parent] == nil then
			local counts, known = {}, {}
			for _, child in children[parent] or parent:GetChildren() do
				local name = if before[child] ~= nil then before[child].name else child.Name
				counts[name] = (counts[name] or 0) + 1
				known[child] = counts[name]
			end
			numbers[parent] = known
		end
		return numbers[parent][instance]
	end
	local function path(instance: Instance): any
		if paths[instance] == nil then
			local stood = before[instance]
			local parent = if stood ~= nil then stood.parent else instance.Parent
			local above = if parent == nil then false
				elseif parent == game then { names = {}, ordinals = {} }
				else path(parent)
			local at = if parent == game then 1 elseif above then number(instance, parent) else nil
			paths[instance] = if at == nil then false else {
				names = table.clone(above.names),
				ordinals = table.clone(above.ordinals),
			}
			if at ~= nil then
				local name = if parent == game then instance.ClassName
					elseif stood ~= nil then stood.name
					else instance.Name
				table.insert(paths[instance].names, name)
				table.insert(paths[instance].ordinals, at)
			end
		end
		return paths[instance]
	end

	local rows, known = {}, nil
	for parent, was in children do
		if not parent:IsDescendantOf(game) then
			continue
		end
		local now = parent:GetChildren()
		local least, places, jumpers = math.huge, nil, nil
		local came, last = 0, {}
		for at = #now, 1, -1 do
			local child = now[at]
			local stood = at
			if was[at] ~= child then
				if places == nil then
					places = {}
					for index, held in was do
						places[held] = index
					end
				end
				stood = places[child] or math.huge
			end
			local first = before[child]
			if stood > least or first ~= nil and first.parent == parent and first.name ~= child.Name then
				jumpers = jumpers or {}
				jumpers[child] = true
			end
			least = math.min(least, stood)
			if stood == math.huge then
				came += 1
				if least == math.huge then
					table.insert(last, child)
				end
			end
		end
		if #last > 1 and #was + came > 20 and (placements.left[parent] or #now - came < #was) then
			jumpers = jumpers or {}
			for _, child in last do
				jumpers[child] = true
			end
		end
		if jumpers == nil then
			continue
		end
		local counts = {}
		for _, child in now do
			local name = child.Name
			counts[name] = (counts[name] or 0) + 1
			if jumpers[child] then
				jumpers[child] = counts[name]
			end
		end
		known = known or ids()
		for child, at in jumpers do
			if counts[child.Name] > 1 then
				local stood = path(child) or {}
				rows[#rows + 1] = { names = stood.names, ordinals = stood.ordinals, id = known[child], now = at }
			end
		end
	end
	return if #rows > 0 then rows else nil
end

-- `edit`, which `jumped` tells what it put before others of their name.
function BridgeInstanceSwap.watched(edit: { [string]: (...any) -> () }): { [string]: any }
	local placements = BridgeInstanceSwap.placements()
	local own = {
		jumped = function(ids)
			return BridgeInstanceSwap.jumped(placements, function()
				return ids
			end)
		end,
	}
	for name, change in edit do
		own[name] = function(instance, value)
			BridgeInstanceSwap.remember(placements, instance)
			change(instance, value)
		end
	end
	return own
end

-- The children of each of `parents` that share their names with others, by
-- their debug ids in Studio's order, or false for one that is not there.
function BridgeInstanceSwap.namesakes(parents: { any }): { any }
	local lists = {}
	for index, parent in parents do
		local segments = parent.pathSegments
		local found = { game:FindService(segments[1]) }
		for level = 2, #segments do
			local below = {}
			for _, above in found do
				for _, child in above:GetChildren() do
					if child.Name == segments[level] then
						table.insert(below, child)
					end
				end
			end
			found = below
		end
		lists[index] = false
		for _, instance in found do
			if #segments == 1 or instance:GetDebugId(32) == parent.debugId then
				local children, counts, ids = instance:GetChildren(), {}, {}
				for _, child in children do
					counts[child.Name] = (counts[child.Name] or 0) + 1
				end
				for _, child in children do
					if counts[child.Name] > 1 then
						table.insert(ids, child:GetDebugId(32))
					end
				end
				lists[index] = ids
				break
			end
		end
	end
	return lists
end

-- Puts everything back, the viewport apart, and returns what the transaction
-- made, detached. Same-named siblings get their numbers back too.
function BridgeInstanceSwap.putBack(
	placements: { [string]: any },
	viewport: Instance?,
	assignParent: (Instance, Instance?) -> (),
	assignName: (Instance, string) -> (),
	pause: () -> any
): { Instance }
	local before = placements.before
	-- All leave their new places first, so that none goes under its own child.
	for _, instance in placements.order do
		pause()
		local parent = before[instance].parent
		if parent ~= nil and instance ~= viewport and instance.Parent ~= parent then
			assignParent(instance, nil)
		end
	end
	local made = {}
	for _, instance in placements.order do
		pause()
		local placement = before[instance]
		if placement.parent == nil then
			if instance.Parent ~= nil and not BridgeInstanceSwap.made(placements, instance.Parent) then
				made[#made + 1] = instance
			end
		else
			assignName(instance, placement.name)
			if instance ~= viewport then
				assignParent(instance, placement.parent)
			end
		end
	end
	for _, instance in made do
		assignParent(instance, nil)
	end
	for parent, children in placements.children do
		pause()
		local positions = {}
		for position, child in parent:GetChildren() do
			positions[child] = position
		end
		local last = {}
		for _, child in children do
			local position, name = positions[child], child.Name
			if position == nil then
				continue
			elseif position < (last[name] or 0) then
				last[name] = math.huge
				assignParent(child, nil)
				assignParent(child, parent)
			else
				last[name] = position
			end
		end
	end
	return made
end

return BridgeInstanceSwap
