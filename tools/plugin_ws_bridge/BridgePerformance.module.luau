local BridgePerformance = {}

-- Engine timings overlap and can describe different pipeline frames. They are
-- measurements, not additive slices of Heartbeat or proof of a lag cause.
local FRAME_FIELDS = { "HeartbeatTime", "PhysicsStepTime" }
local RENDER_FIELDS = { "FrameTime", "RenderCPUFrameTime", "RenderGPUFrameTime" }
local COUNTER_FIELDS = {
	"InstanceCount", "PrimitivesCount", "MovingPrimitivesCount", "ContactsCount",
	"DataReceiveKbps", "DataSendKbps", "PhysicsReceiveKbps", "PhysicsSendKbps",
}
local NETWORK_FIELDS = {
	DataReceiveKbps = "dataReceive", DataSendKbps = "dataSend",
	PhysicsReceiveKbps = "physicsReceive", PhysicsSendKbps = "physicsSend",
}
local DRAW_FIELDS = {
	"SceneDrawcallCount", "SceneTriangleCount", "ShadowsDrawcallCount", "ShadowsTriangleCount",
	"UI2DDrawcallCount", "UI2DTriangleCount", "UI3DDrawcallCount", "UI3DTriangleCount",
}
local MAX_FRAMES = 60000
local PAGE_SIZE = 1000
local MICRO_CHUNK_BYTES = 3 * 1024 * 1024
local MAX_HEAP_BYTES = 128 * 1024 * 1024
local HEAP_WAIT_SECONDS = 30
local SCRIPT_WAIT_SECONDS = 2
local TOP_CATEGORIES = 8
local TOP_SCRIPTS = 8
local TOP_FUNCTIONS = 3
local TOP_REMOTES = 8
local PLUGIN_FUNCTION = 2

local function rounded(value)
	return math.round(value * 100) / 100
end

-- About what a remote's argument takes on the wire.
local function wireBytes(value, depth)
	local kind = typeof(value)
	if kind == "buffer" then
		return buffer.len(value) + 3
	elseif kind == "string" then
		return #value + 2
	elseif kind == "table" and depth < 8 then
		local bytes = 2
		for key, item in value do
			bytes += wireBytes(item, depth + 1) + (if type(key) == "string" then #key + 2 else 0)
		end
		return bytes
	end
	return if kind == "number" then 9
		elseif kind == "boolean" or kind == "nil" then 2
		elseif kind == "CFrame" then 20
		elseif kind == "Vector3" then 13
		else 5
end

-- The scripts that took the most time in a report of Roblox's script profiler.
-- Every function counts with its own lines and the engine calls it made; what
-- plugins ran is left out.
local function slowestScripts(report, frames)
	local functions, nodes = report.Functions or {}, report.Nodes or {}
	local scripts, bySource = {}, {}
	local function walk(nodeId, owner)
		local node = nodes[nodeId]
		local own = node.TotalDuration
		for index, childId in node.NodeIds or {} do
			local called = functions[node.FunctionIds[index]]
			own -= nodes[childId].TotalDuration
			walk(childId, if called.Source and called.Source ~= "[C]" then called else owner)
		end
		if own <= 0 or not owner or bit32.btest(owner.Flags or 0, PLUGIN_FUNCTION) then
			return
		end
		local entry = bySource[owner.Source]
		if not entry then
			entry = { script = owner.Source, total = 0, functions = {} }
			bySource[owner.Source] = entry
			scripts[#scripts + 1] = entry
		end
		local label = `{owner.Name or "anonymous"}:{owner.Line or 0}`
		entry.total += own
		entry.functions[label] = (entry.functions[label] or 0) + own
	end
	for _, category in report.Categories or {} do
		walk(category.NodeId, nil)
	end
	local function msPerFrame(microseconds)
		return math.round(microseconds / frames) / 1000
	end
	table.sort(scripts, function(a, b)
		return a.total > b.total
	end)
	local result = {}
	for index = 1, math.min(#scripts, TOP_SCRIPTS) do
		local entry = scripts[index]
		local labels = {}
		for label in entry.functions do
			labels[#labels + 1] = label
		end
		table.sort(labels, function(a, b)
			return entry.functions[a] > entry.functions[b]
		end)
		local slowest = {}
		for position = 1, math.min(#labels, TOP_FUNCTIONS) do
			local label = labels[position]
			slowest[position] = `{label} {msPerFrame(entry.functions[label])}`
		end
		result[index] = { script = entry.script, msPerFrame = msPerFrame(entry.total), functions = slowest }
	end
	return result
end

function BridgePerformance.create(context)
	local stats = context.stats
	local runService = context.runService
	local clock = context.clock or os.clock
	local capture = nil
	local microCapture = nil
	local microTimer = nil
	local api = {}
	local function metadata()
		return { studioVersion = context.studioVersion, bridgeVersion = context.bridgeVersion,
			capturedAt = context.timestamp(), runtimeId = context.runtimeId }
	end

	local function selectFields(fields, missing)
		local available = {}
		for _, name in fields do
			-- Stats members vary with the installed engine and runtime role.
			local ok, value = pcall(function()
				return stats[name]
			end)
			if ok and type(value) == "number" then
				available[#available + 1] = name
			else
				missing[#missing + 1] = name
			end
		end
		return available
	end

	local function fields()
		local missing, notes = {}, {}
		local frames = table.clone(FRAME_FIELDS)
		local counters = table.clone(COUNTER_FIELDS)
		if context.client or context.edit then
			table.move(RENDER_FIELDS, 1, #RENDER_FIELDS, #frames + 1, frames)
			table.move(DRAW_FIELDS, 1, #DRAW_FIELDS, #counters + 1, counters)
		else
			notes[1] = "render times, draw calls and triangles exist only in Edit and on a play client (--player 1)"
		end
		frames, counters = selectFields(frames, missing), selectFields(counters, missing)
		if #missing > 0 then
			notes[#notes + 1] = `this Studio does not report {table.concat(missing, ", ")}`
		end
		return frames, counters, if #notes > 0 then table.concat(notes, "; ") else nil
	end

	local function processMemory()
		local result = { covers = "the whole Studio process: Edit, server and clients in it together",
			totalMb = rounded(stats:GetTotalMemoryUsageMb()) }
		if stats.MemoryTrackingEnabled then
			local categories = {}
			for index, tag in context.memoryTags do
				categories[index] = { name = tag.Name, mb = stats:GetMemoryUsageMbForTag(tag) }
			end
			table.sort(categories, function(a, b)
				return a.mb > b.mb
			end)
			result.largestMb = {}
			for index = 1, math.min(#categories, TOP_CATEGORIES) do
				result.largestMb[categories[index].name] = rounded(categories[index].mb)
			end
		end
		return result
	end

	local function memory()
		local scriptKb = context.scriptMemoryKb()
		return { luauMb = if scriptKb then rounded(scriptKb / 1024) else nil, studioProcess = processMemory() }
	end

	local function readFields(names, scale)
		local result = {}
		for _, name in names do
			result[name] = rounded(stats[name] * scale)
		end
		return result
	end

	function api.snapshot()
		local frames, counters, unavailable = fields()
		return {
			ok = true, runtimeId = context.runtimeId,
			timingsMs = readFields(frames, 1000), counters = readFields(counters, 1),
			memory = memory(), unavailable = unavailable,
			networkRateUnit = "kilobytes/second",
		}
	end

	local function clearMicro()
		microCapture = nil
		if microTimer then
			context.cancel(microTimer)
			microTimer = nil
		end
	end

	function api.microRead(params)
		local current = microCapture
		assert(current and current.id == params.captureId, "MicroProfiler snapshot expired or changed")
		local page = params.page
		local pages = math.ceil(current.bytes / MICRO_CHUNK_BYTES)
		assert(type(page) == "number" and page % 1 == 0 and page >= 1 and page <= pages, "Invalid MicroProfiler snapshot page")
		local start = (page - 1) * MICRO_CHUNK_BYTES
		local length = math.min(MICRO_CHUNK_BYTES, current.bytes - start)
		local part = buffer.create(length)
		buffer.copy(part, 0, current.data, start, length)
		return { ok = true, runtimeId = context.runtimeId, captureId = current.id, bytes = current.bytes,
			data = context.encodeBuffer(part), page = page, nextPage = if page < pages then page + 1 else nil,
			format = current.format or "gprx", target = current.target, metadata = current.metadata }
	end

	-- The report behind Studio's Luau Heap tool. HeapProfilerService answers
	-- only inside a play DataModel: a play client reports itself or asks the
	-- server over replication, the play server reports itself.
	function api.heap(params)
		local target = params.target
		assert(target == "server" or target == "client", "Heap target must be server or client")
		assert(not context.edit, "Luau heap snapshots need a running Play session; pass --server or --player")
		local service = context.heapProfiler()
		local request
		if target == "client" then
			assert(context.client, "Client heap snapshots come from a play client; pass --player")
			local player = context.localPlayer()
			assert(player, "The play client has no LocalPlayer yet")
			request = function()
				return service:ClientRequestDataAsync(player)
			end
		else
			request = function()
				return service:ServerRequestDataAsync()
			end
		end
		local finished, ok, data = false, false, nil
		context.spawn(function()
			ok, data = pcall(request)
			finished = true
		end)
		local deadline = clock() + HEAP_WAIT_SECONDS
		while not finished and clock() < deadline do
			context.wait()
		end
		assert(finished, `Studio did not answer the Luau heap request within {HEAP_WAIT_SECONDS} s`)
		assert(ok, `Luau heap request failed: {data}`)
		assert(type(data) == "string" and #data > 0, "Luau heap request returned no data")
		assert(#data <= MAX_HEAP_BYTES, "Luau heap report exceeds 128 MiB")
		clearMicro()
		microCapture = { id = context.newId(), data = buffer.fromstring(data), bytes = #data,
			metadata = metadata(), format = "luau-heap-json", target = target }
		microTimer = context.delay(60, function()
			microTimer = nil
			microCapture = nil
		end)
		return api.microRead({ captureId = microCapture.id, page = 1 })
	end

	function api.micro(params)
		-- Take one immutable snapshot without yielding between the size and copy.
		-- Parsing and aggregation belong in the host, never the Studio frame loop.
		local service = context.microProfiler()
		local size = service:GetDataSize(0)
		assert(size > 0 and size <= 128 * 1024 * 1024, "MicroProfiler capture is empty or exceeds 128 MiB")
		local data = buffer.create(size)
		local copied = service:GetDataInRange(0, 0, size, data, 0)
		assert(copied == size, "MicroProfiler snapshot was incomplete; no capture was returned")
		if params and params.chunked then
			clearMicro()
			microCapture = { id = context.newId(), data = data, bytes = size, metadata = metadata() }
			microTimer = context.delay(60, function()
				microTimer = nil
				microCapture = nil
			end)
			return api.microRead({ captureId = microCapture.id, page = 1 })
		end
		return { ok = true, runtimeId = context.runtimeId, bytes = size, data = context.encodeBuffer(data), format = "gprx", metadata = metadata() }
	end

	local function summary(current)
		return {
			ok = true, captureId = current.id, runtimeId = context.runtimeId,
			state = if current.active then "recording" else "complete",
			seconds = rounded((current.finished or clock()) - current.started),
			frameCount = #current.frames, stopReason = current.stopReason,
		}
	end

	local function profileScripts(action)
		local service = context.scriptProfiler()
		if context.client then
			service["Client" .. action](service, context.localPlayer())
		else
			service["Server" .. action](service)
		end
	end

	local function settle(current)
		while current.profiling and not current.active do
			context.wait()
		end
	end

	-- The report is asked for while the profiler still runs: a server drops it
	-- when the profiler stops.
	local function collectScripts(current)
		local connection
		local function finish(scripts, problem)
			if current.profiling then
				current.profiling = false
				connection:Disconnect()
				pcall(profileScripts, "Stop")
				current.scripts, current.scriptsMissing = scripts, problem
			end
		end
		connection = context.scriptProfiler().OnNewData:Connect(function(player, report)
			if (player ~= nil) == context.client then
				local ok, result = pcall(function()
					return slowestScripts(context.decode(report), math.max(#current.frames, 1))
				end)
				finish(if ok then result else nil, if ok then nil else `Studio's script profile could not be read: {result}`)
			end
		end)
		context.delay(SCRIPT_WAIT_SECONDS, function()
			finish(nil, "Studio's script profiler did not answer")
		end)
		profileScripts("RequestData")
	end

	-- What arrives here through each remote that is there when it starts.
	local function countRemotes(current)
		for _, remote in if context.edit then {} else context.remotes() do
			local count = { remote = remote:GetFullName(), events = 0, bytes = 0 }
			current.remotes[#current.remotes + 1] = count
			local signal = if context.client then remote.OnClientEvent else remote.OnServerEvent
			current.listening[#current.listening + 1] = signal:Connect(function(...)
				local values = table.pack(...)
				count.events += 1
				for index = if context.client then 1 else 2, values.n do
					count.bytes += wireBytes(values[index], 0)
				end
			end)
		end
	end

	local function network(current)
		local result = { unit = "kilobytes/second" }
		for column, name in current.counterColumns do
			local label = NETWORK_FIELDS[name]
			if label then
				local total, most = 0, 0
				for _, row in current.counters do
					total += row[column]
					most = math.max(most, row[column])
				end
				if most > 0 then
					result[label] = { mean = rounded(total / #current.counters), max = rounded(most) }
				end
			end
		end
		local seconds = math.max(current.finished - current.started, 0.1)
		local remotes = {}
		table.sort(current.remotes, function(a, b)
			return a.bytes > b.bytes
		end)
		for index = 1, math.min(#current.remotes, TOP_REMOTES) do
			local count = current.remotes[index]
			if count.events > 0 then
				remotes[index] = {
					remote = count.remote, perSecond = rounded(count.events / seconds),
					bytesEach = math.round(count.bytes / count.events), kbPerSecond = rounded(count.bytes / 1000 / seconds),
				}
			end
		end
		result.arrivesByRemote = if #remotes > 0 then remotes else nil
		result.pingMs = context.pings()
		return result
	end

	local function stop(current, reason)
		if current.active then
			current.active = false
			current.finished = clock()
			current.stopReason = reason
			current.connection:Disconnect()
			for _, connection in current.listening do
				connection:Disconnect()
			end
			if current.timer then
				context.cancel(current.timer)
				current.timer = nil
			end
			if current.profiling then
				context.spawn(collectScripts, current)
			end
		end
	end

	function api.start(params)
		local seconds = params.seconds or 10
		assert(type(seconds) == "number" and seconds >= 0.1 and seconds <= 120, "Capture duration must be 0.1–120 seconds")
		assert(not capture or not capture.active, "A performance capture is already recording here; `rbx perf stop` ends it and returns what it measured")
		if capture then
			settle(capture)
		end
		local frameFields, counterFields, unavailable = fields()
		local columns = { "elapsedMs", "heartbeatIntervalMs" }
		for _, name in frameFields do
			columns[#columns + 1] = name .. "Ms"
		end
		local counterColumns = { "elapsedMs", "totalMemoryMb" }
		for _, name in counterFields do
			counterColumns[#counterColumns + 1] = name
		end
		local current = {
			id = context.newId(), active = true, started = clock(), frames = {}, counters = {},
			columns = columns, counterColumns = counterColumns, unavailable = unavailable, remotes = {}, listening = {},
			overheadMs = 0, memoryStart = processMemory(), nextCounter = 0,
			metadata = metadata(),
		}
		current.connection = runService.Heartbeat:Connect(function(delta)
			local started = clock()
			local elapsed = started - current.started
			local row = { elapsed * 1000, delta * 1000 }
			for _, name in frameFields do
				row[#row + 1] = stats[name] * 1000
			end
			current.frames[#current.frames + 1] = row
			if elapsed >= current.nextCounter then
				local counter = { elapsed * 1000, stats:GetTotalMemoryUsageMb() }
				for _, name in counterFields do
					counter[#counter + 1] = stats[name]
				end
				current.counters[#current.counters + 1] = counter
				current.nextCounter = elapsed + 0.2
			end
			current.overheadMs += (clock() - started) * 1000
			if #current.frames >= MAX_FRAMES then
				stop(current, "frame-limit")
			elseif elapsed >= seconds then
				stop(current, "duration")
			end
		end)
		capture = current
		countRemotes(current)
		-- Also bounds captures while Play is paused (no Heartbeat).
		current.timer = context.delay(seconds, function()
			current.timer = nil
			if capture == current and current.active then
				stop(current, "duration")
			end
		end)
		if not context.edit then
			local ok, problem = pcall(profileScripts, "Start")
			current.profiling = ok
			current.scriptsMissing = if ok then nil else `Studio's script profiler did not start: {problem}`
		end
		return { ok = true, captureId = current.id, runtimeId = context.runtimeId, state = "recording", seconds = seconds }
	end

	local function selected(params)
		assert(capture, "Nothing was measured in this runtime; `rbx perf --seconds 5` with --player 1, --server or neither (Edit) measures")
		assert(params.captureId == nil or params.captureId == capture.id, `This runtime holds capture {capture.id}, not {params.captureId}; leave --capture out to use it`)
		return capture
	end

	function api.stop(params)
		stop(selected(params), "requested")
		return api.read(params)
	end

	function api.read(params)
		local current = selected(params)
		settle(current)
		local result = summary(current)
		if params.page ~= nil then
			result.columns, result.counterColumns = current.columns, current.counterColumns
			result.unavailable, result.overheadMs = current.unavailable, current.overheadMs
			result.metadata = current.metadata
			local page = params.page
			assert(type(page) == "number" and page >= 1 and page <= MAX_FRAMES / PAGE_SIZE and page % 1 == 0, "Page must be an integer from 1 to 60")
			local start = (page - 1) * PAGE_SIZE + 1
			local finish = math.min(start + PAGE_SIZE - 1, #current.frames)
			result.frames = table.create(math.max(0, finish - start + 1))
			for index = start, finish do
				result.frames[#result.frames + 1] = current.frames[index]
			end
			result.page = page
			result.nextPage = if finish < #current.frames then page + 1 else nil
			if page == 1 then
				result.counters = table.clone(current.counters)
				result.memoryStart = current.memoryStart
			end
			return result
		end
		local intervals = table.create(#current.frames)
		local total = 0
		local slowest = {}
		for index, row in current.frames do
			local interval = row[2]
			intervals[index] = interval
			total += interval
			local position = #slowest + 1
			while position > 1 and interval > slowest[position - 1].intervalMs do
				position -= 1
			end
			if position <= 5 then
				local frame = { frame = index, elapsedMs = rounded(row[1]), intervalMs = rounded(interval) }
				for column = 3, #row do
					frame[current.columns[column]] = rounded(row[column])
				end
				table.insert(slowest, position, frame)
				if #slowest > 5 then
					table.remove(slowest)
				end
			end
		end
		table.sort(intervals)
		if #intervals > 0 then
			result.fps = rounded(#intervals * 1000 / total)
			result.heartbeatMs = {
				mean = rounded(total / #intervals), p50 = rounded(intervals[math.ceil(#intervals * 0.5)]),
				p95 = rounded(intervals[math.ceil(#intervals * 0.95)]), max = rounded(intervals[#intervals]),
			}
		end
		result.slowestFrames = slowest
		if not current.active then
			result.slowestScripts, result.scriptsMissing = current.scripts, current.scriptsMissing
			result.memory = memory()
			result.network = if context.edit then nil else network(current)
		end
		return result
	end

	function api.cleanup()
		clearMicro()
		if capture then
			if capture.profiling then
				capture.profiling = false
				pcall(profileScripts, "Stop")
			end
			stop(capture, "runtime-ended")
		end
		capture = nil
	end

	return api
end

return BridgePerformance
