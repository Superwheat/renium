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
	return { order = {}, before = before, children = children, named = named, primaryParts = {} }
end

function BridgeInstanceSwap.remember(placements: { [string]: any }, instance: Instance)
	if placements.before[instance] ~= nil then
		return
	end
	local parent = instance.Parent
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
