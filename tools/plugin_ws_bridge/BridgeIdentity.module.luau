local BridgeIdentity = {}

BridgeIdentity.PATH_SEPARATOR = "\0"

function BridgeIdentity.pathKey(pathSegments: any): string
	if type(pathSegments) ~= "table" then
		return ""
	end
	local out = table.create(#pathSegments)
	for i = 1, #pathSegments do
		out[i] = tostring(pathSegments[i])
	end
	return table.concat(out, BridgeIdentity.PATH_SEPARATOR)
end

local function pathOrdinalsKey(pathOrdinals: any): string
	if type(pathOrdinals) ~= "table" then
		return ""
	end
	local out = table.create(#pathOrdinals)
	for i = 1, #pathOrdinals do
		out[i] = tostring(tonumber(pathOrdinals[i]) or 1)
	end
	return table.concat(out, ",")
end

function BridgeIdentity.pathCacheKey(pathSegments: any, pathOrdinals: any): string
	local base = BridgeIdentity.pathKey(pathSegments)
	local ordinals = pathOrdinalsKey(pathOrdinals)
	if ordinals == "" then
		return base
	end
	local separator = BridgeIdentity.PATH_SEPARATOR
	return base .. separator .. "ord" .. separator .. ordinals
end

export type ChildIndex = { [Instance]: { [string]: { Instance } } }

-- FindFirstChild walks a parent's children: a few lookups of a first child
-- cost less than listing them all, many under one parent cost more.
local LISTED_AFTER_LOOKUPS = 8

-- How often each parent's first child of a name was asked for through an
-- index before its children were listed. The index itself holds nothing but
-- listed children: callers share it with listings of their own.
local firstChildLookups: { [ChildIndex]: { [Instance]: number } } = setmetatable({}, { __mode = "k" }) :: any

-- Lists each parent's children by name, so resolving many paths costs one
-- child scan per parent: on the first ordinal path through it, or once its
-- first child of a name was asked for several times. Discard it before any
-- instance is added, removed, renamed or reparented.
function BridgeIdentity.newChildIndex(): ChildIndex
	return {}
end

function BridgeIdentity.resolveOrdinalChild(
	parent: Instance,
	childName: string,
	ordinal: number,
	childIndex: ChildIndex?
): Instance?
	if childIndex == nil and ordinal <= 1 then
		return parent:FindFirstChild(childName)
	end
	if childIndex ~= nil then
		local childrenByName = childIndex[parent]
		if childrenByName == nil then
			if ordinal <= 1 then
				local lookups = firstChildLookups[childIndex]
				if lookups == nil then
					lookups = {}
					firstChildLookups[childIndex] = lookups
				end
				local asked = (lookups[parent] or 0) + 1
				if asked < LISTED_AFTER_LOOKUPS then
					lookups[parent] = asked
					return parent:FindFirstChild(childName)
				end
				lookups[parent] = nil
			end
			childrenByName = {}
			for _, child in ipairs(parent:GetChildren()) do
				local name = child.Name
				local named = childrenByName[name]
				if named == nil then
					named = {}
					childrenByName[name] = named
				end
				named[#named + 1] = child
			end
			childIndex[parent] = childrenByName
		end
		local named = childrenByName[childName]
		return if named ~= nil then named[math.max(ordinal, 1)] else nil
	end
	local seen = 0
	for _, child in ipairs(parent:GetChildren()) do
		if child.Name == childName then
			seen += 1
			if seen == ordinal then
				return child
			end
		end
	end
	return nil
end

function BridgeIdentity.resolvePathSegments(
	pathSegments: any,
	resolveCache: { [string]: any }?,
	pathOrdinals: any?,
	childIndex: ChildIndex?
): Instance?
	if type(pathSegments) ~= "table" or #pathSegments == 0 then
		return nil
	end

	local cacheKey = nil
	if resolveCache ~= nil then
		cacheKey = BridgeIdentity.pathCacheKey(pathSegments, pathOrdinals)
		local cached = resolveCache[cacheKey]
		if cached ~= nil then
			if cached == false then
				return nil
			end
			if typeof(cached) == "Instance" and cached.Parent ~= nil and cached:IsDescendantOf(game) then
				return cached
			end
		end
	end

	local current = game:GetService(tostring(pathSegments[1]))
	for i = 2, #pathSegments do
		local ordinal = if type(pathOrdinals) == "table" then tonumber(pathOrdinals[i]) or 1 else 1
		current = BridgeIdentity.resolveOrdinalChild(current, tostring(pathSegments[i]), ordinal, childIndex)
		if current == nil then
			if resolveCache ~= nil and cacheKey ~= nil then
				resolveCache[cacheKey] = false
			end
			return nil
		end
	end
	if resolveCache ~= nil and cacheKey ~= nil then
		resolveCache[cacheKey] = current
	end
	return current
end

function BridgeIdentity.liveInstance(value: any): Instance?
	if typeof(value) == "Instance" and value.Parent ~= nil and value:IsDescendantOf(game) then
		return value
	end
	return nil
end

function BridgeIdentity.getDebugId(instance)
	local debugId = instance:GetDebugId(32)
	return if type(debugId) == "string" and #debugId > 0 then debugId else nil
end

local function siblingOrdinal(instance, ordinalsByParent)
	local parent = instance.Parent
	if parent == nil or parent == game then
		return 1
	end
	if ordinalsByParent ~= nil then
		local ordinals = ordinalsByParent[parent]
		if ordinals == nil then
			ordinals = {}
			local counts = {}
			for _, sibling in parent:GetChildren() do
				local name = sibling.Name
				local ordinal = (counts[name] or 0) + 1
				counts[name] = ordinal
				ordinals[sibling] = ordinal
			end
			ordinalsByParent[parent] = ordinals
		end
		return ordinals[instance] or 1
	end
	local ordinal = 0
	for _, sibling in ipairs(parent:GetChildren()) do
		if sibling.Name == instance.Name then
			ordinal += 1
		end
		if sibling == instance then
			return ordinal
		end
	end
	return 1
end

-- A path names its service by class: `resolvePathSegments` finds the root with
-- GetService, and a service can carry any Name.
function BridgeIdentity.rootSegment(instance)
	local className = instance.ClassName
	local found, service = pcall(function()
		return game:FindService(className)
	end)
	return if found and service == instance then className else instance.Name
end

-- Scope to one hierarchy snapshot; discard before changing names or parents.
function BridgeIdentity.newPathSnapshot()
	return { pathSegmentsByInstance = {}, pathOrdinalsByInstance = {}, siblingOrdinalsByParent = {} }
end

function BridgeIdentity.getRefPathParts(instance, snapshot)
	if snapshot ~= nil then
		return BridgeIdentity.getCachedRefPathParts(snapshot, instance)
	end
	if instance == game then
		return {}, {}
	end
	if not instance:IsDescendantOf(game) then
		return nil, nil
	end

	local segments = {}
	local ordinals = {}
	local current = instance
	while current ~= nil and current ~= game do
		local parent = current.Parent
		segments[#segments + 1] = if parent == game then BridgeIdentity.rootSegment(current) else current.Name
		ordinals[#ordinals + 1] = siblingOrdinal(current)
		current = parent
	end
	for left = 1, math.floor(#segments / 2) do
		local right = #segments - left + 1
		segments[left], segments[right] = segments[right], segments[left]
		ordinals[left], ordinals[right] = ordinals[right], ordinals[left]
	end
	return segments, ordinals
end

function BridgeIdentity.getCachedRefPathParts(state, instance)
	if instance == game then
		return {}, {}
	end
	local cachedSegments = state.pathSegmentsByInstance[instance]
	local cachedOrdinals = state.pathOrdinalsByInstance[instance]
	if cachedSegments ~= nil and cachedOrdinals ~= nil then
		return cachedSegments, cachedOrdinals
	end
	if not instance:IsDescendantOf(game) then
		return nil, nil
	end

	local parent = instance.Parent
	local segments = {}
	local ordinals = {}
	if parent ~= nil and parent ~= game then
		local parentSegments, parentOrdinals = BridgeIdentity.getCachedRefPathParts(state, parent)
		if parentSegments == nil or parentOrdinals == nil then
			return nil, nil
		end
		for i, segment in ipairs(parentSegments) do
			segments[i] = segment
			ordinals[i] = parentOrdinals[i]
		end
	end
	segments[#segments + 1] = if parent == game then BridgeIdentity.rootSegment(instance) else instance.Name
	ordinals[#ordinals + 1] = siblingOrdinal(instance, state.siblingOrdinalsByParent)
	state.pathSegmentsByInstance[instance] = segments
	state.pathOrdinalsByInstance[instance] = ordinals
	return segments, ordinals
end

-- Whether one of the `outside` instances, which a kept `state` refers to,
-- stands elsewhere now than the state says; it then has the paths of now.
function BridgeIdentity.followMovedPaths(state, outside: { [Instance]: boolean }): boolean
	local now, moved = BridgeIdentity.newPathSnapshot(), false
	for instance in pairs(outside) do
		local segments, ordinals = BridgeIdentity.getCachedRefPathParts(now, instance)
		local heldSegments = state.pathSegmentsByInstance[instance]
		local heldOrdinals = state.pathOrdinalsByInstance[instance]
		local same = segments == nil and heldSegments == nil
		if segments ~= nil and heldSegments ~= nil and #segments == #heldSegments then
			same = true
			for index, segment in ipairs(segments) do
				same = same and heldSegments[index] == segment and heldOrdinals[index] == ordinals[index]
			end
		end
		moved = moved or not same
	end
	if moved then
		state.pathSegmentsByInstance = now.pathSegmentsByInstance
		state.pathOrdinalsByInstance = now.pathOrdinalsByInstance
	end
	return moved
end

-- Whether an instance and those above it have the names of a path.
function BridgeIdentity.hasPathNames(instance: Instance?, pathSegments: { any }): boolean
	for index = #pathSegments, 2, -1 do
		if instance == nil or instance.Name ~= pathSegments[index] then
			return false
		end
		instance = instance.Parent
	end
	return true
end

function BridgeIdentity.serializeRefValue(state, instance)
	if state ~= nil then
		local cachedInstanceId = state.instanceIdByInstance[instance]
		if type(cachedInstanceId) == "number" then
			cachedInstanceId = string.format("%x", cachedInstanceId)
			state.instanceIdByInstance[instance] = cachedInstanceId
		end
		if type(cachedInstanceId) == "string" and #cachedInstanceId > 0 then
			return {
				_type = "Ref",
				instanceId = cachedInstanceId,
			}
		end

		local pathSegments, pathOrdinals = BridgeIdentity.getCachedRefPathParts(state, instance)
		if pathSegments == nil or pathOrdinals == nil or #pathSegments == 0 then
			return nil
		end

		local out = {
			_type = "Ref",
			pathSegments = pathSegments,
			pathOrdinals = pathOrdinals,
		}
		local cachedDebugId = state.debugIdByInstance[instance]
		if cachedDebugId == nil then
			local debugId = BridgeIdentity.getDebugId(instance)
			if debugId ~= nil and #debugId > 0 then
				state.debugIdByInstance[instance] = debugId
				cachedDebugId = debugId
			else
				state.debugIdByInstance[instance] = false
				cachedDebugId = false
			end
		end
		if type(cachedDebugId) == "string" and #cachedDebugId > 0 then
			out.debugId = cachedDebugId
			local exported = state.exportedInstances and state.exportedInstances[instance]
			if not exported and state.isExportedInstance then
				exported = state.isExportedInstance(instance, pathSegments[1])
			end
			if #pathSegments > 1 and exported then
				out.settingsId = "debug:" .. cachedDebugId
			end
		end
		return out
	end

	local pathSegments, pathOrdinals = BridgeIdentity.getRefPathParts(instance)
	if pathSegments == nil or pathOrdinals == nil or #pathSegments == 0 then
		return nil
	end

	local out = {
		_type = "Ref",
		pathSegments = pathSegments,
		pathOrdinals = pathOrdinals,
	}
	local debugId = BridgeIdentity.getDebugId(instance)
	if debugId ~= nil and #debugId > 0 then
		out.debugId = debugId
	end
	return out
end

function BridgeIdentity.getCachedInstancePath(state, instance)
	local cached = state.pathByInstance[instance]
	if cached then
		return cached
	end
	local parent = instance.Parent
	local path = if parent == nil
		then instance.Name
		elseif parent == game then BridgeIdentity.rootSegment(instance)
		else BridgeIdentity.getCachedInstancePath(state, parent) .. "." .. instance.Name
	state.pathByInstance[instance] = path
	return path
end

function BridgeIdentity.getCachedDebugId(state, instance)
	local cached = state.debugIdByInstance[instance]
	if cached ~= nil then
		if cached == false then
			return nil
		end
		return cached
	end

	local index = state.instanceIdByInstance[instance]
	local debugId = if type(index) == "number" and state.nativeDebugIds
		then state.nativeDebugIds[index]
		else BridgeIdentity.getDebugId(instance)
	if debugId then
		state.debugIdByInstance[instance] = debugId
		return debugId
	end
	state.debugIdByInstance[instance] = false
	return nil
end

function BridgeIdentity.getCachedInstanceId(state, instance)
	local cached = state.instanceIdByInstance[instance]
	if cached ~= nil then
		if cached == false then
			return nil
		end
		if type(cached) == "string" then
			return cached
		end
		if type(cached) == "number" then
			local instanceId = string.format("%x", cached)
			state.instanceIdByInstance[instance] = instanceId
			return instanceId
		end
	end
	state.instanceIdByInstance[instance] = false
	return nil
end

function BridgeIdentity.getCachedInstanceIndex(state, instance)
	local indexByInstance = state.instanceIndexByInstance
	if indexByInstance ~= nil then
		local cached = indexByInstance[instance]
		if cached ~= nil then
			return cached
		end
	end
	local cachedId = state.instanceIdByInstance[instance]
	if type(cachedId) == "number" then
		return cachedId
	end
	if type(cachedId) == "string" and cachedId ~= "" then
		return tonumber(cachedId, 16)
	end
	return nil
end

function BridgeIdentity.parseInstanceIndexId(value)
	if type(value) == "number" then
		return value
	end
	if type(value) == "string" and value ~= "" then
		return tonumber(value, 16)
	end
	return nil
end

function BridgeIdentity.compactClassValue(state, className)
	local classId = state.classIdByName[className]
	if classId ~= nil then
		return classId
	end
	return className
end

function BridgeIdentity.getCachedScriptSourceKey(state, instance)
	local cached = state.scriptKeyByInstance[instance]
	if cached ~= nil then
		return cached
	end

	local instanceId = BridgeIdentity.getCachedInstanceId(state, instance)
	local key = if instanceId ~= nil and #instanceId > 0
		then "id:" .. instanceId
		else "path:" .. BridgeIdentity.getCachedInstancePath(state, instance)

	state.scriptKeyByInstance[instance] = key
	return key
end

return BridgeIdentity
