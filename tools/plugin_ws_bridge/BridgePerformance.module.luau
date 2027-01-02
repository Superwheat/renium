local BridgePerformance = {}

-- Engine timings overlap and can describe different pipeline frames. They are
-- measurements, not additive slices of Heartbeat or proof of a lag cause.
local FRAME_FIELDS = { "HeartbeatTime", "PhysicsStepTime" }
-- FrameTime is left out: the time between drawn frames, which one reading cannot
-- tell from that of a window Studio holds back.
local RENDER_FIELDS = { "RenderCPUFrameTime", "RenderGPUFrameTime" }
local COUNTER_FIELDS = {
	"InstanceCount", "PrimitivesCount", "MovingPrimitivesCount", "ContactsCount",
	"DataReceiveKbps", "DataSendKbps", "PhysicsReceiveKbps", "PhysicsSendKbps",
}
local DRAW_FIELDS = {
	"SceneDrawcallCount", "SceneTriangleCount", "ShadowsDrawcallCount", "ShadowsTriangleCount",
	"UI2DDrawcallCount", "UI2DTriangleCount", "UI3DDrawcallCount", "UI3DTriangleCount",
}
local PAGE_BYTES = 3 * 1024 * 1024
local MAX_HEAP_BYTES = 128 * 1024 * 1024
local HEAP_WAIT_SECONDS = 30
local SCRIPT_WAIT_SECONDS = 2
-- How many frames the start and the end of a recording can still hold up.
local SETTLES = 5
local TOP_CATEGORIES = 8
local MAX_SCRIPTS = 40
local TOP_FUNCTIONS = 3
local PLUGIN_FUNCTION = 2

local function rounded(value)
	return math.round(value * 100) / 100
end

-- The time of the game's functions, by script, in a report of Roblox's script
-- profiler. Every function counts with its own lines and the engine calls it
-- made; what plugins and Roblox's own scripts ran is left out.
local function functionTimes(report, isGame)
	local functions, nodes = report.Functions or {}, report.Nodes or {}
	local bySource = {}
	local function walk(nodeId, owner)
		local node = nodes[nodeId]
		local own = node.TotalDuration
		for index, childId in node.NodeIds or {} do
			local called = functions[node.FunctionIds[index]]
			own -= nodes[childId].TotalDuration
			walk(childId, if called.Source and called.Source ~= "[C]" then called else owner)
		end
		if own <= 0 or not owner or bit32.btest(owner.Flags or 0, PLUGIN_FUNCTION) or not isGame(owner.Source) then
			return
		end
		local times = bySource[owner.Source] or {}
		bySource[owner.Source] = times
		local label = `{owner.Name or "anonymous"}:{owner.Line or 0}`
		times[label] = (times[label] or 0) + own
	end
	for _, category in report.Categories or {} do
		walk(category.NodeId, nil)
	end
	return bySource
end

-- What the scripts took between two reports, slowest first. The profiler may
-- go on from an earlier session, whose time is in both.
local function slowestScripts(before, after, frames)
	local scripts = {}
	for source, times in after do
		local entry = { script = source, total = 0, functions = {} }
		for label, time in times do
			local own = time - (before[source] and before[source][label] or 0)
			if own > 0 then
				entry.total += own
				entry.functions[label] = own
			end
		end
		if entry.total > 0 then
			scripts[#scripts + 1] = entry
		end
	end
	local function msPerFrame(microseconds)
		return math.round(microseconds / frames) / 1000
	end
	table.sort(scripts, function(a, b)
		return a.total > b.total
	end)
	local result = {}
	for index = 1, math.min(#scripts, MAX_SCRIPTS) do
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
		result[index] = { script = entry.script, ms = msPerFrame(entry.total), functions = slowest }
	end
	return result
end

-- Studio draws one frame in four of a window that lost focus while Heartbeat
-- keeps its rate. The returned function ends the count and gives the frames a
-- second when most were not drawn. Edit draws nothing during Play.
function BridgePerformance.watchDrawing(runService, clock)
	local drawn, beats, started = 0, 0, clock()
	local connections = {
		runService.RenderStepped:Connect(function()
			drawn += 1
		end),
		runService.Heartbeat:Connect(function()
			beats += 1
		end),
	}
	return function()
		for _, connection in connections do
			connection:Disconnect()
		end
		local seconds = clock() - started
		return if beats >= 8 and drawn < beats * 0.75 and (drawn > 0 or runService:IsRunning())
			then { drawn = math.round(drawn / seconds), fps = math.round(beats / seconds) }
			else nil
	end
end

function BridgePerformance.create(context)
	local stats = context.stats
	local runService = context.runService
	local clock = context.clock or os.clock
	local capture = nil
	local pages = nil
	local pagesTimer = nil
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

	local function fields(undrawn)
		local missing, notes = {}, {}
		local frames = table.clone(FRAME_FIELDS)
		local counters = table.clone(COUNTER_FIELDS)
		if undrawn then
			notes[1] = undrawn
		elseif context.client or context.edit then
			table.move(RENDER_FIELDS, 1, #RENDER_FIELDS, #frames + 1, frames)
			table.move(DRAW_FIELDS, 1, #DRAW_FIELDS, #counters + 1, counters)
		else
			notes[1] = "counters of drawing: only with -p 1 and in Edit"
		end
		frames, counters = selectFields(frames, missing), selectFields(counters, missing)
		if context.client and table.find(counters, "DataReceiveKbps") and stats.DataReceiveKbps == 0 then
			for _, name in { "DataReceiveKbps", "PhysicsReceiveKbps" } do
				table.remove(counters, table.find(counters, name))
			end
			notes[#notes + 1] = "Studio does not measure here what this client receives; `rbx perf network -p 1` has what the server sends"
		end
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
				local mb = stats:GetMemoryUsageMbForTag(tag)
				if mb == 0 and tag.Name == "LuaHeap" then
					result.largestMb = "not counted yet: Studio counts the kinds of memory every 5 s from the first Play on, but not in a test server with a process of its own"
					return result
				end
				categories[index] = { name = tag.Name, mb = mb }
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

	local function luauMb()
		local kb = context.scriptMemoryKb()
		return if kb then rounded(kb / 1024) else nil
	end

	local function readFields(names, scale)
		local result = {}
		for _, name in names do
			result[name] = rounded(stats[name] * scale)
		end
		return result
	end

	function api.snapshot(params)
		local frames, counters, unavailable = fields(params.undrawn)
		return {
			ok = true, runtimeId = context.runtimeId,
			timingsMs = readFields(frames, 1000), counters = readFields(counters, 1),
			memory = { luauMb = luauMb(), studioProcess = processMemory() }, unavailable = unavailable,
			networkRateUnit = "kilobytes/second",
		}
	end

	local function clearPages()
		pages = nil
		if pagesTimer then
			context.cancel(pagesTimer)
			pagesTimer = nil
		end
	end

	-- What a capture or a heap report is fetched with, a page at a time.
	function api.page(params)
		local current = pages
		assert(current and current.id == params.captureId, "This capture is no longer in Studio; measure again")
		local page, last = params.page, math.ceil(current.bytes / PAGE_BYTES)
		assert(type(page) == "number" and page % 1 == 0 and page >= 1 and page <= last, "Invalid capture page")
		local start = (page - 1) * PAGE_BYTES
		local part = current.read(start, math.min(PAGE_BYTES, current.bytes - start))
		return { ok = true, runtimeId = context.runtimeId, captureId = current.id, bytes = current.bytes,
			data = context.encodeBuffer(part), page = page, nextPage = if page < last then page + 1 else nil }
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
		clearPages()
		local report = buffer.fromstring(data)
		pages = { id = context.newId(), bytes = #data, read = function(offset, length)
			local part = buffer.create(length)
			buffer.copy(part, 0, report, offset, length)
			return part
		end }
		pagesTimer = context.delay(60, function()
			pagesTimer = nil
			clearPages()
		end)
		local result = api.page({ captureId = pages.id, page = 1 })
		result.format, result.target, result.metadata = "luau-heap-json", target, metadata()
		return result
	end

	local function profileScripts(action)
		local service = context.scriptProfiler()
		if context.client then
			service["Client" .. action](service, context.localPlayer())
		else
			service["Server" .. action](service)
		end
	end

	local function startScripts(current)
		current.reports = {}
		current.reported = context.scriptProfiler().OnNewData:Connect(function(player, report)
			if (player ~= nil) == context.client then
				table.insert(current.reports, report)
			end
		end)
		profileScripts("Start")
		profileScripts("RequestData")
	end

	local function stopScripts(current)
		current.profiling = false
		current.reported:Disconnect()
		pcall(profileScripts, "Stop")
	end

	-- The report is asked for while the profiler still runs: a server drops it
	-- when the profiler stops.
	local function collectScripts(current)
		local reports = current.reports
		local deadline = clock() + SCRIPT_WAIT_SECONDS
		while #reports < 2 and clock() < deadline do
			context.wait()
		end
		assert(#reports > current.known, "it did not answer")
		local function times(report)
			return functionTimes(context.decode(report), context.isGame)
		end
		current.scripts = slowestScripts(if #reports > 1 then times(reports[1]) else {}, times(reports[#reports]), math.max(#current.intervals, 1))
	end

	-- Until what it returns is called, notes from when to when the recorder itself
	-- may hold frames up, and the longest of them. The frames right after still
	-- wait for what it did.
	local function watchRecorder()
		local held, began = { from = context.serverTime(), longestMs = 0 }, clock()
		local last, left = began, math.huge
		local connection
		local function note()
			held.seconds, held.longestMs = clock() - began, math.max(held.longestMs, rounded((clock() - last) * 1000))
		end
		connection = runService.Heartbeat:Connect(function()
			note()
			last = clock()
			left -= 1
			if left == 0 then
				connection:Disconnect()
			end
		end)
		return function()
			note()
			left = SETTLES
			return held
		end
	end

	local function finish(current)
		if not current.active then
			while not current.done do
				context.wait()
			end
			return
		end
		current.active = false
		current.seconds = rounded(clock() - current.started)
		current.connection:Disconnect()
		current.held = current.drawing and current.drawing()
		local ended = watchRecorder()
		if current.timer then
			context.cancel(current.timer)
			current.timer = nil
		end
		if current.profiling then
			current.known = #current.reports
			pcall(profileScripts, "RequestData")
		end
		if current.tracing then
			local ok, bytes = pcall(context.trace.stop, current.intervals)
			current.bytes, current.traceMissing = if ok then bytes else nil, if ok then nil else bytes
		end
		if current.profiling then
			local ok, problem = pcall(collectScripts, current)
			current.scriptsMissing = if ok then nil else `Studio's script profiler failed: {problem}`
			stopScripts(current)
		end
		for _ = 1, math.min(SETTLES, #current.intervals // 2) do
			table.remove(current.intervals, 1)
		end
		current.recorder.ended = ended()
		current.done = true
	end

	function api.start(params)
		local seconds = params.seconds or 10
		assert(type(seconds) == "number" and seconds >= 0.1 and seconds <= 120, "--seconds takes 0.1–120")
		if capture then
			assert(not capture.active, "A performance capture is already recording here; `rbx perf stop` ends it and returns what it measured")
			finish(capture)
		end
		clearPages()
		local current = { id = context.newId(), active = true, intervals = {}, metadata = metadata() }
		local began = watchRecorder()
		if not params.scriptsOnly then
			local ok, problem = pcall(context.trace.start)
			current.tracing, current.traceMissing = ok, if ok then nil else problem
		end
		current.recorder = { began = began() }
		current.startedAt = context.unixMs()
		if not context.edit then
			local ok, problem = pcall(startScripts, current)
			if ok then
				current.profiling = true
			else
				pcall(stopScripts, current)
				current.scriptsMissing = `Studio's script profiler did not start: {problem}`
			end
		end
		current.started = clock()
		if context.client or context.edit then
			current.viewport = context.viewport()
			current.drawing = BridgePerformance.watchDrawing(runService, clock)
		end
		current.connection = runService.Heartbeat:Connect(function(delta)
			current.intervals[#current.intervals + 1] = delta * 1000
			if current.tracing and not current.firstFrame then
				-- A recording begins with frames the profiler still had.
				current.firstFrame = context.trace.frame()
			end
		end)
		current.timer = context.delay(seconds, function()
			current.timer = nil
			finish(current)
		end)
		capture = current
		return { ok = true, captureId = current.id, runtimeId = context.runtimeId, state = "recording", seconds = seconds }
	end

	function api.stop(params)
		local current = capture
		assert(current, "Nothing was measured in this runtime; `rbx perf --seconds 5` with --player 1, --server or neither (Edit) measures")
		assert(params.captureId == nil or params.captureId == current.id, `This runtime holds capture {current.id}, not {params.captureId}; leave --capture out to use it`)
		-- Whoever stops after a start that failed would take the last answer for its own.
		assert(params.captureId or not current.told, `Nothing is recorded here: no recording has started since the last stop answered. rbx perf start begins one, and --capture {current.id} has stop answer with the last one again`)
		finish(current)
		local result = {}
		if current.bytes then
			pages = { id = current.id, bytes = current.bytes, read = context.trace.read }
			current.recorder.read = context.serverTime()
			result = api.page({ captureId = current.id, page = 1 })
		end
		result.ok, result.runtimeId, result.captureId, result.metadata = true, context.runtimeId, current.id, current.metadata
		local intervals, total = current.intervals, 0
		for _, interval in intervals do
			total += interval
		end
		table.sort(intervals)
		local _, counters, unavailable = fields(params.undrawn)
		result.measured = {
			seconds = current.seconds, side = if context.edit then "edit" elseif context.client then "client" else "server",
			viewport = current.viewport, held = current.held,
			heartbeat = if #intervals > 0 then {
				fps = rounded(#intervals * 1000 / total), p50Ms = rounded(intervals[math.ceil(#intervals * 0.5)]),
				p95Ms = rounded(intervals[math.ceil(#intervals * 0.95)]), maxMs = rounded(intervals[#intervals]),
			} else nil,
			counters = readFields(counters, 1), unavailable = unavailable, luauMb = luauMb(), totalMb = rounded(stats:GetTotalMemoryUsageMb()),
			pingMs = if context.edit then nil else context.pings(),
			recorder = if context.edit then nil else current.recorder,
			firstFrame = current.firstFrame, startedAt = current.startedAt, scripts = current.scripts, scriptsMissing = current.scriptsMissing, traceMissing = current.traceMissing,
		}
		current.told = true
		return result
	end

	function api.cleanup()
		clearPages()
		if capture and capture.active then
			capture.active = false
			capture.connection:Disconnect()
			if capture.drawing then
				capture.drawing()
			end
			if capture.timer then
				context.cancel(capture.timer)
			end
			if capture.profiling then
				stopScripts(capture)
			end
		end
		pcall(context.trace.release)
		capture = nil
	end

	return api
end

return BridgePerformance
