--!strict
-- What a proof holds of Terrain, whose voxels change with no event: a hash of
-- all it saves, for which Studio stands still. Where the native observer tells
-- of every change of voxels, a large Terrain is hashed again only after one.
local CollectionService = game:GetService("CollectionService")
local EncodingService = game:GetService("EncodingService")
local SerializationService = game:GetService("SerializationService")
local Workspace = game:GetService("Workspace")

local BridgeTerrainProof = {}

-- Below it a hash takes less than the frame that a kept one waits for.
local LARGE_BYTES = 8 * 1024 * 1024
local RETRY_SECONDS = 60
local WATCHED_MOST = 64

type Held = { digest: string, silent: string, connections: { RBXScriptConnection } }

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
	local large, offeredAt = false, -math.huge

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
		if not large or changing ~= nil or os.clock() - offeredAt < RETRY_SECONDS then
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

	function api.capture(): string
		local terrain = Workspace.Terrain
		if changing ~= nil and large then
			-- Studio reports the last writes of a push by the next frame.
			task.wait()
			if held ~= nil and observed == terrain and changing ~= nil and not changing()
				and held.silent == silentValues(terrain) then
				return held.digest
			end
		end
		api.forget()
		local before = generation
		local connections = if changing ~= nil and large and not changing() and observed == terrain
			then watch(terrain)
			else nil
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
		large = bytes >= LARGE_BYTES
		if connections ~= nil then
			if generation == before and changing ~= nil and not changing() and silent == silentValues(terrain) then
				held = { digest = digest, silent = silent, connections = connections }
			else
				release(connections)
			end
		end
		return digest
	end

	return api
end

return BridgeTerrainProof
