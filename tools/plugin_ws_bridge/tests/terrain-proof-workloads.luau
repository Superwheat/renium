-- The hash of Terrain that a proof holds, kept while the native observer tells
-- of no change or while there are no voxels: after every kind of edit, in
-- random order, it is the hash of what Terrain saves then, and an unchanged
-- Terrain is serialized once.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

local deferred = {}
local function flush()
	while #deferred > 0 do
		local callbacks = deferred
		deferred = {}
		for _, callback in callbacks do
			callback()
		end
	end
end

local function signal()
	local callbacks = {}
	return {
		Count = function()
			local count = 0
			for _ in callbacks do
				count += 1
			end
			return count
		end,
		Connect = function(_, callback)
			local key = {}
			callbacks[key] = callback
			return { Disconnect = function()
				callbacks[key] = nil
			end }
		end,
		Fire = function(_, ...)
			local arguments = { ... }
			for key, callback in callbacks do
				table.insert(deferred, function()
					if callbacks[key] then
						callback(table.unpack(arguments))
					end
				end)
			end
		end,
	}
end

local function node()
	return { Changed = signal(), AttributeChanged = signal(), DescendantAdded = signal(), DescendantRemoving = signal(),
		water = 0, attribute = 0, tags = {} }
end

for seed = 1, 120 do
	local isLarge = seed % 2 == 0
	local random = Random and Random.new(seed) or nil
	local state = seed * 7919
	local function below(count: number): number
		if random then
			return random:NextInteger(0, count - 1)
		end
		state = (state * 1103515245 + 12345) % 2147483648
		return state // 65536 % count
	end
	local terrain = node()
	local voxels, color, children, serialized = if seed % 3 == 0 then 32 else 0, 0, {}, 0
	local notify, during = false, nil
	function terrain:GetDescendants()
		return table.clone(children)
	end
	function terrain:CountCells()
		return voxels
	end
	function terrain:GetMaterialColor(material)
		assert(material == "Grass", "no color of its own")
		return { ToHex = function()
			return tostring(color)
		end }
	end
	local function saved(): string
		local parts = { voxels, color }
		for _, instance in { terrain, table.unpack(children) } do
			table.insert(parts, instance.water)
			table.insert(parts, instance.attribute)
			table.insert(parts, table.concat(instance.tags, "+"))
		end
		return table.concat(parts, ",")
	end
	local services = {
		Workspace = { Terrain = terrain },
		CollectionService = { GetTags = function(_, instance)
			return instance.tags
		end },
		EncodingService = {
			ComputeBufferHash = function(_, payload)
				return buffer.fromstring((string.unpack("z", buffer.readstring(payload, 0, buffer.len(payload)))))
			end,
			Base64Encode = function(_, payload)
				return payload
			end,
		},
		SerializationService = { SerializeInstancesAsync = function()
			serialized += 1
			local payload = saved()
			if during then
				during()
				during = nil
			end
			flush()
			return buffer.fromstring(payload .. "\0" .. string.rep(" ", if isLarge then 64 * 1024 else 0))
		end },
	}
	local proof = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeTerrainProof.module.luau"), { environment = {
		game = { GetService = function(_, name)
			return services[name]
		end },
		Enum = { Material = { GetEnumItems = function()
			return { "Air", "Grass" }
		end }, HashAlgorithm = {} },
		task = { wait = flush, defer = function() end },
		coroutine = { running = function() end, yield = flush },
	} })().create(function() end)
	local observed = false
	local function told()
		if observed and not notify then
			notify = true
			table.insert(deferred, function()
				proof.forget()
				table.insert(deferred, function()
					proof.forget()
					notify = false
				end)
			end)
		end
	end
	local edits = {
		function()
			voxels += 1
			told()
		end,
		function()
			-- Two strokes in one frame, the second before the first is noted.
			voxels += 1
			told()
			voxels += 1
			told()
		end,
		function()
			voxels += 1
			proof.forget()
		end,
		function()
			voxels = 0
			told()
		end,
		function()
			color += 1
		end,
		function()
			terrain.water += 1
			terrain.Changed:Fire("WaterColor")
		end,
		function()
			terrain.attribute += 1
			terrain.AttributeChanged:Fire("Seed")
		end,
		function()
			table.insert(terrain.tags, "T" .. #terrain.tags)
		end,
		function()
			local child = node()
			table.insert(children, child)
			terrain.DescendantAdded:Fire(child)
		end,
		function()
			local child = children[#children]
			if child then
				child.water += 1
				child.Changed:Fire("Cover")
			end
		end,
		function()
			local child = table.remove(children)
			if child then
				terrain.DescendantRemoving:Fire(child)
			end
		end,
		function()
			flush()
			observed = not observed
			notify = false
			proof.observe(if observed
				then function()
					return notify
				end
				else nil)
		end,
	}
	local function check()
		flush()
		assert(proof.capture() == saved(), `seed {seed}: the hash is not that of Terrain`)
	end
	assert(not proof.wantsObserver(), "an empty Terrain needs no observer")
	proof.capture()
	assert(proof.wantsObserver() == (isLarge or voxels > 0), "the observer is asked for where there are voxels")
	assert(not proof.wantsObserver(), "the observer is asked for once at a time")
	for _ = 1, 40 do
		local edit = edits[1 + below(#edits)]
		if below(4) == 0 then
			during = edit
			proof.forget()
			proof.capture()
		else
			edit()
		end
		check()
		if observed or not isLarge and voxels == 0 then
			check()
			local before = serialized
			check()
			check()
			assert(serialized == before, `seed {seed}: an unchanged Terrain was serialized again`)
			assert(terrain.Changed:Count() == 1, "one set of listeners stays")
		end
	end
	proof.observe(nil)
	flush()
	assert(terrain.Changed:Count() == 0 and terrain.DescendantAdded:Count() == 0, "listeners stayed")
end
print("Terrain proof: 120 random histories of voxels, colors, values, tags, children and lost observers keep the right hash")
