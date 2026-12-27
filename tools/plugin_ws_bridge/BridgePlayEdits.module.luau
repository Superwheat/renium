-- What an edit gave the interface in StarterGui, carried into the windows of a
-- Play that runs: its look can be judged there without another start.
local BridgePlayEdits = {}

local INTERFACE = "StarterGui"
-- What stands for another instance or other code: only a start shows it.
local NEEDS_A_START = { Name = true, Parent = true, ClassName = true, Source = true }
local REMOVED = "what the edit removed gone"

local function read(instance, name: string): (boolean, any)
	if string.sub(name, 1, 1) == "@" then
		return true, instance:GetAttribute(string.sub(name, 2))
	end
	return pcall(function()
		return (instance :: any)[name]
	end)
end

local function write(instance, name: string, value: any): boolean
	return (pcall(function()
		if string.sub(name, 1, 1) == "@" then
			instance:SetAttribute(string.sub(name, 2), value)
		else
			(instance :: any)[name] = value
		end
	end))
end

local function kind(instance): string
	return `{instance.ClassName} {instance.Name}`
end

-- How many children of `template` stand in `made` too, or nil where one is
-- missing or the classes differ: `made` is no clone of it then.
local function sharedChildren(template, made): number?
	if template.ClassName ~= made.ClassName then
		return nil
	end
	local left, count = {}, 0
	for _, child in made:GetChildren() do
		left[kind(child)] = (left[kind(child)] or 0) + 1
	end
	for _, child in template:GetChildren() do
		local there = left[kind(child)] or 0
		if there == 0 then
			return nil
		end
		left[kind(child)] = there - 1
		count += 1
	end
	return count
end

local function isTemplate(instance): boolean
	return string.find(string.lower(instance.Name), "template", 1, true) ~= nil
		or instance:IsA("GuiObject") and not instance.Visible
end

-- Whether a script cloned `made` from `template`. One of the template's
-- siblings that fits better is the more likely one.
local function isClone(template, made): boolean
	local shared = sharedChildren(template, made)
	if shared == nil or shared == 0 and template.Name ~= made.Name and not isTemplate(template) then
		return false
	end
	for _, sibling in template.Parent:GetChildren() do
		local other = if sibling == template then nil else sharedChildren(sibling, made)
		if other ~= nil and (other > shared or other == shared and sibling.Name == made.Name) then
			return false
		end
	end
	return true
end

-- Where the client shows each original of `wanted`: `follow` goes through
-- `shown` beside the `original` it comes from and calls `found` for each.
local function follow(shown, original, templates, found, isMade: boolean)
	if original ~= nil then
		found(original, shown, isMade)
	end
	local originals = {}
	for _, child in if original then original:GetChildren() else {} do
		local alike = originals[kind(child)]
		if alike == nil then
			alike = {}
			originals[kind(child)] = alike
		end
		table.insert(alike, child)
	end
	for _, child in shown:GetChildren() do
		local alike = originals[kind(child)]
		local source = if alike then table.remove(alike, 1) else nil
		local made = isMade
		if source == nil then
			for _, template in templates do
				if isClone(template, child) then
					source, made = template, true
					break
				end
			end
		end
		follow(child, source, templates, found, made)
	end
end

local function hasScripts(instance): boolean
	return instance:IsA("LuaSourceContainer") or instance:FindFirstChildWhichIsA("LuaSourceContainer", true) ~= nil
end

function BridgePlayEdits.create(context)
	local api = {}

	-- In Edit: the paths of what the edit names by its ids, with the values it
	-- gave and the elements it added.
	function api.editedInterface(params)
		local edits, added, later = {}, {}, {}
		for _, edited in params.edited do
			for _, id in edited.ids do
				local instance = context.storedInstance(INTERFACE, id)
				if instance == nil then
					continue
				end
				local segments, ordinals = context.pathOf(instance)
				local values = {}
				for _, name in edited.names do
					local ok, value = read(instance, name)
					if NEEDS_A_START[name] or not ok or value == nil or typeof(value) == "Instance" then
						table.insert(later, `{table.concat(segments, ".", 2)}.{name}`)
					else
						values[name] = context.serializeValue(value)
					end
				end
				table.insert(edits, { segments = segments, ordinals = ordinals, values = values })
			end
		end
		local new = {}
		for _, id in params.added do
			local instance = context.storedInstance(INTERFACE, id)
			if instance ~= nil then
				new[instance] = true
			elseif not table.find(later, REMOVED) then
				table.insert(later, REMOVED)
			end
		end
		for instance in new do
			local above = instance.Parent
			while above ~= nil and not new[above] do
				above = above.Parent
			end
			if above ~= nil then
				continue
			end
			local segments, ordinals = context.pathOf(instance)
			if hasScripts(instance) then
				table.insert(later, table.concat(segments, ".", 2))
			else
				table.insert(added, { segments = segments, ordinals = ordinals, model = context.pack(instance) })
			end
		end
		return { ok = true, edits = edits, added = added, later = later }
	end

	-- In Play: gives them to the client's own StarterGui, to what it shows of
	-- it and to the clones scripts made. A value a script has changed since the
	-- start stays the script's.
	function api.showEditedInterface(params)
		local starter = game:GetService(INTERFACE)
		local player = game:GetService("Players").LocalPlayer
		local gui = if player then player:FindFirstChildOfClass("PlayerGui") else nil
		local wanted, templates, order = {}, {}, {}
		local missing, held, clones = {}, {}, {}
		local function originalOf(edit, depth: number)
			local original = starter
			for index = 2, depth do
				original = original and context.childOf(original, edit.segments[index], edit.ordinals[index] or 1)
			end
			return original
		end
		local function want(original)
			local entry = wanted[original]
			if entry == nil then
				entry = { values = {}, places = {} }
				wanted[original] = entry
				local above = original
				while above ~= starter and above.Parent ~= starter do
					if table.find(templates, above) == nil then
						table.insert(templates, above)
					end
					above = above.Parent
				end
			end
			return entry
		end
		local added = {}
		for _, edit in params.added do
			local parent = originalOf(edit, #edit.segments - 1)
			local path = table.concat(edit.segments, ".", 2)
			if parent == nil or originalOf(edit, #edit.segments) ~= nil then
				table.insert(missing, path)
			else
				table.insert(added, { path = path, model = edit.model, parent = parent, places = want(parent).places })
			end
		end
		for _, edit in params.edits do
			local original = originalOf(edit, #edit.segments)
			local path = table.concat(edit.segments, ".", 2)
			if original == nil or original == starter then
				table.insert(missing, path)
				continue
			end
			local entry = want(original)
			local values = entry.values
			for name, raw in edit.values do
				local ok, value = context.decodeValue(raw, name)
				local readable, before = read(original, name)
				if ok and readable then
					values[name] = { before = before, after = value }
				else
					table.insert(missing, `{path}.{name}`)
				end
			end
			entry.path = path
			table.insert(order, original)
		end
		if gui then
			follow(gui, starter, templates, function(original, shown, isMade)
				if wanted[original] then
					table.insert(wanted[original].places, { shown = shown, isMade = isMade })
				end
			end, false)
		end
		local shown = 0
		for _, original in order do
			local edit = wanted[original]
			local copies = 0
			for _, place in edit.places do
				local isCopy = false
				for name, value in edit.values do
					local ok, now = read(place.shown, name)
					if ok and context.valuesEqual(now, value.before) and write(place.shown, name, value.after) then
						isCopy = place.isMade
						shown += 1
					elseif ok and not context.valuesEqual(now, value.after) then
						held[`{edit.path}.{name}`] = true
					end
				end
				copies += if isCopy then 1 else 0
			end
			if copies > 0 then
				table.insert(clones, `{copies} of {edit.path}`)
			end
			for name, value in edit.values do
				write(original, name, value.after)
			end
		end
		for _, new in added do
			local copies = 0
			for _, place in new.places do
				context.unpack(new.model).Parent = place.shown
				copies += if place.isMade then 1 else 0
				shown += 1
			end
			if copies > 0 then
				table.insert(clones, `{copies} of {new.path}`)
			end
			-- The server's reaches the StarterGui of every client.
			if gui == nil then
				context.unpack(new.model).Parent = new.parent
			end
		end
		local kept = {}
		for name in held do
			table.insert(kept, name)
		end
		table.sort(kept)
		return { ok = true, shown = shown, clones = clones, kept = kept, missing = missing }
	end

	return api
end

return BridgePlayEdits
