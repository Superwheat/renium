--!strict
-- What a proof holds of Terrain, whose voxels change with no event: a hash of
-- all it saves, for which Studio stands still. Where the native observer tells
-- of every change of voxels, Terrain is hashed again only after one, and one
-- that has none is hashed again once it has some.
local CollectionService = game:GetService("CollectionService")
local EncodingService = game:GetService("EncodingService")
local SerializationService = game:GetService("SerializationService")
local Workspace = game:GetService("Workspace")

local BridgeTerrainProof = {}

-- A Terrain that saves more has voxels, without a count of them.
local EMPTY_BYTES = 64 * 1024
local RETRY_SECONDS = 60
local WATCHED_MOST = 1024

type Held = { digest: string, silent: string, isEmpty: boolean, connections: { RBXScriptConnection } }

local coloredMaterials: { Enum.Material } = {}

local function colorsOf(terrain: Terrain): string
	if #coloredMaterials == 0 then
		for _, material in Enum.Material:GetEnumItems() do
			if pcall(terrain.GetMaterialColor, terrain, material) then
				table.insert(coloredMaterials, material)
			end
		end
	end
	local values = {}
	for _, material in coloredMaterials do
		table.insert(values, terrain:GetMaterialColor(material):ToHex())
	end
	return table.concat(values)
end

-- What Terrain saves and changes with no event, apart from its voxels.
local function silentValues(terrain: Terrain): string
	local values = { colorsOf(terrain) }
	for _, instance in { terrain :: Instance, table.unpack(terrain:GetDescendants()) } do
		table.insert(values, table.concat(CollectionService:GetTags(instance), "\0"))
	end
	return table.concat(values, "\1")
end

function BridgeTerrainProof.create(profileStep: (string, number, { [string]: any }?) -> ())
	local api = {}
	local changing: (() -> boolean)? = nil
	local observed: Terrain? = nil
	local held: Held? = nil
	local generation = 0
	local hasVoxels: boolean? = nil
	local offeredAt = -math.huge

	local function release(connections: { RBXScriptConnection })
		for _, connection in connections do
			connection:Disconnect()
		end
	end

	-- Terrain changed, or something wrote its voxels without the observer.
	function api.forget()
		generation += 1
		if held ~= nil then
			release(held.connections)
			held = nil
		end
	end

	-- `isChanging` says whether the observer has told of a change that is not
	-- noted yet; nil once nobody observes.
	function api.observe(isChanging: (() -> boolean)?)
		api.forget()
		changing = isChanging
		observed = Workspace.Terrain
	end

	-- Whether to look for the native observer now.
	function api.wantsObserver(): boolean
		if not hasVoxels or changing ~= nil or os.clock() - offeredAt < RETRY_SECONDS then
			return false
		end
		offeredAt = os.clock()
		return true
	end

	local function watch(terrain: Terrain): { RBXScriptConnection }?
		local descendants = terrain:GetDescendants()
		if #descendants > WATCHED_MOST then
			return nil
		end
		local connections = { terrain.DescendantAdded:Connect(api.forget), terrain.DescendantRemoving:Connect(api.forget) }
		for _, instance in { terrain :: Instance, table.unpack(descendants) } do
			table.insert(connections, instance.Changed:Connect(api.forget))
			table.insert(connections, instance.AttributeChanged:Connect(api.forget))
		end
		return connections
	end

	-- The colors of the materials, which change with no event either.
	function api.colors(): string
		return colorsOf(Workspace.Terrain)
	end

	-- Whether the voxels stay as they are until this says no.
	local function keepsVoxels(terrain: Terrain, isEmpty: boolean): boolean
		if isEmpty then
			return terrain:CountCells() == 0
		end
		return changing ~= nil and not changing() and observed == terrain
	end

	function api.capture(): string
		local terrain = Workspace.Terrain
		if held ~= nil then
			-- What was written before this is reported first.
			task.defer(coroutine.running())
			coroutine.yield()
		end
		if held ~= nil and keepsVoxels(terrain, held.isEmpty) and held.silent == silentValues(terrain) then
			return held.digest
		end
		api.forget()
		local before = generation
		local isEmpty = hasVoxels == false and terrain:CountCells() == 0
		local connections = if keepsVoxels(terrain, isEmpty) then watch(terrain) else nil
		local silent = if connections ~= nil then silentValues(terrain) else ""
		local started = os.clock()
		local ok, payload = pcall(SerializationService.SerializeInstancesAsync, SerializationService, { terrain })
		if not ok then
			release(connections or {})
			error(payload, 0)
		end
		local bytes = buffer.len(payload)
		profileStep("Terrain proof serialization", started, { instances = 1, bytes = bytes })
		started = os.clock()
		local digest = buffer.tostring(
			EncodingService:Base64Encode(EncodingService:ComputeBufferHash(payload, Enum.HashAlgorithm.Blake3))
		)
		profileStep("Terrain proof hash", started, { bytes = bytes })
		hasVoxels = bytes > EMPTY_BYTES or terrain:CountCells() > 0
		if connections ~= nil then
			if generation == before and keepsVoxels(terrain, isEmpty) and silent == silentValues(terrain) then
				held = { digest = digest, silent = silent, isEmpty = isEmpty, connections = connections }
			else
				release(connections)
			end
		end
		return digest
	end

	return api
end

return BridgeTerrainProof
