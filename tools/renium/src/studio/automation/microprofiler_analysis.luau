-- Snapshot-only analysis. Scopes are inclusive work per thread, never summed
-- into a claimed frame/critical-path time. The original capture keeps all data.
return function(lib, bytes, selectedFrame, top, scopeMask, threadMask, counterMask, closest)
	local function need(ok, message)
		if not ok then error(message, 0) end
	end
	local function rounded(value)
		return math.round(value * 1000) / 1000
	end
	local session = lib.Session.OpenFromBuffer(bytes)
	need(session and session:IsValid(), "Invalid or unsupported MicroProfiler capture")
	local first, last = session:GetFrameIdMin(), session:GetFrameIdMax()
	need(last >= first and first > 0, "LibMP found no usable frame range. The dump may contain timings without thread logs. Retry at a lighter moment or use perf start for frame timings.")
	need(not selectedFrame or (selectedFrame >= first and selectedFrame <= last), `Frame {selectedFrame} is not in this capture; it holds frames {first} to {last}`)
	local names = {}
	local function counterPath(id)
		if id == 0 then return "" end
		if names[id] then return names[id] end
		local desc = session:FetchCounterDesc(id)
		local parent = counterPath(desc.Parent)
		local name = if parent == "" then desc.CounterName else `{parent}/{desc.CounterName}`
		names[id] = name
		return name
	end
	-- LibMP matches masks with a wildcard; a plain word matches part of a name.
	local function matching(kind, mask, fetchIds, nameOf, find)
		if not mask then return nil end
		local ids, found = fetchIds(session), {}
		if string.find(mask, "*", 1, true) then
			found = find(session, mask, false)
		else
			for _, id in ids do
				local name = string.lower(nameOf(id))
				for word in string.gmatch(string.lower(mask), "[^|]+") do
					if string.find(name, word, 1, true) then
						table.insert(found, id)
						break
					end
				end
			end
		end
		if #found == 0 then
			local known = {}
			for _, id in ids do table.insert(known, nameOf(id)) end
			local near = closest(string.gsub(mask, "[*/|]+", ""), known)
			need(false, `No {kind} in this capture matches '{mask}'` .. (if near == "" then "" else `; near it: {near}`) .. ". * stands for any text, | separates names")
		end
		return found
	end
	local scale = session:FetchGlobalDesc()
	local descriptors, frames, ranked, durations, segments = {}, {}, {}, {}, {}
	local previousAbsolute = nil
	for id = first, last do
		local desc = session:FetchFrameDesc(id)
		descriptors[id] = desc
		if previousAbsolute == nil or desc.FrameAbsoluteId ~= previousAbsolute + 1 then
			segments[#segments + 1] = { firstFrame = id, firstAbsoluteId = desc.FrameAbsoluteId }
			table.clear(ranked)
			table.clear(durations)
		end
		previousAbsolute = desc.FrameAbsoluteId
		segments[#segments].lastFrame = id
		segments[#segments].lastAbsoluteId = desc.FrameAbsoluteId
		local row = {
			frameId = id, absoluteId = desc.FrameAbsoluteId,
			cpuMs = rounded((desc.TickEndCpu - desc.TickStartCpu) * scale.TickToMsCpu),
			incomplete = desc.IsIncomplete, paused = desc.IsPaused,
		}
		frames[#frames + 1] = row
		if row.cpuMs >= 0 and not row.incomplete and not row.paused then
			ranked[#ranked + 1] = row
			durations[#durations + 1] = row.cpuMs
		end
	end
	table.sort(ranked, function(a, b) return a.cpuMs > b.cpuMs end)
	table.sort(durations)
	local chosen = if selectedFrame then { frames[selectedFrame - first + 1] } else ranked
	local details = {}
	local timerIds = matching("scope", scopeMask, session.FetchTimerIds, function(id)
		return session:FetchTimerDesc(id).TimerName
	end, session.FindTimerIds)
	local threadIds = matching("thread", threadMask, session.FetchThreadIds, function(id)
		return session:FetchThreadDesc(id).ThreadName
	end, session.FindThreadIds)
	local counterIds = matching("counter", counterMask, session.FetchCounterIds, counterPath, session.FindCounterIds)
	for index = 1, math.min(if selectedFrame then 1 else 5, #chosen) do
		local frame = chosen[index]
		local desc = descriptors[frame.frameId]
		local iter = session:CreateLogIterator()
		iter:Configure({ SkipEvents = true, EmitThreadFrameEnd = true, TimerIds = timerIds, ThreadIds = threadIds })
		iter:RewindTo(frame.frameId, frame.frameId)
		local state = iter:GetState()
		local scopes, threads, intervals = {}, {}, {}
		local function add(timerId, threadId, beginTick, endTick)
			local thread = threads[threadId]
			if not thread then
				thread = session:FetchThreadDesc(threadId)
				assert(thread, `Capture omitted thread {threadId} metadata in frame {frame.frameId}`)
				threads[threadId] = thread
			end
			local start = if thread.IsGpu then desc.TickStartGpu else desc.TickStartCpu
			local finish = if thread.IsGpu then desc.TickEndGpu else desc.TickEndCpu
			if finish < start then return end
			local elapsed = (math.min(endTick, finish) - math.max(beginTick, start))
				* (if thread.IsGpu then scale.TickToMsGpu else scale.TickToMsCpu)
			if elapsed <= 0 then return end
			local key = `{threadId}:{timerId}`
			local item = scopes[key]
			if not item then
				local timer = session:FetchTimerDesc(timerId)
				local group = session:FetchGroupDesc(timer.GroupId)
				item = { name = timer.TimerName, group = group.GroupName, thread = thread.ThreadName,
					gpu = if thread.IsGpu then true else nil, inclusiveMs = 0, spans = 0 }
				scopes[key] = item
				intervals[key] = {}
			end
			item.inclusiveMs += elapsed
			item.spans += 1
			local ranges = intervals[key]
			ranges[#ranges + 1] = { math.max(beginTick, start), math.min(endTick, finish) }
		end
		local overflow = false
		while iter:Step() do
			if state:ThreadStackIsOverflowed() then overflow = true end
			if state:IsThreadFrameEnd() then
				for depth = state:ThreadStackDepth() - 1, 0, -1 do
					local element = iter:GetCurrentThreadStackElement(depth)
					if element then add(element:EnterTimerId(), state:ThreadId(), element:EnterTimestampFrameLocal(), state:Timestamp()) end
				end
			elseif state:IsExit() and not state:ThreadStackWasOverflowed() then
				local beginTick
				if state:ThreadStackIsUnderflowed() then
					beginTick = if state:IsGpuThread() then desc.TickStartGpu else desc.TickStartCpu
				else
					beginTick = iter:GetCurrentThreadStackElement(state:ThreadStackDepth()):EnterTimestampFrameLocal()
				end
				add(state:TimerId(), state:ThreadId(), beginTick, state:Timestamp())
			end
		end
		iter:Dispose()
		local ordered, idle = {}, {}
		for key, item in scopes do
			-- Recursive scopes can repeat the same timer on the same thread.
			-- Keep inclusive call time, but rank the occupied wall interval once.
			local ranges = intervals[key]
			table.sort(ranges, function(a, b)
				return a[1] < b[1]
			end)
			local covered, finish = 0, -math.huge
			for _, range in ranges do
				covered += math.max(0, range[2] - math.max(finish, range[1]))
				finish = math.max(finish, range[2])
			end
			item.wallMs = rounded(covered * (if item.gpu then scale.TickToMsGpu else scale.TickToMsCpu))
			item.inclusiveMs = rounded(item.inclusiveMs)
			if item.inclusiveMs == item.wallMs then item.inclusiveMs = nil end
			local target = if item.name == "Sleep" and not scopeMask then idle else ordered
			target[#target + 1] = item
		end
		table.sort(ordered, function(a, b)
			return a.wallMs > b.wallMs
		end)
		local count = #ordered
		while #ordered > top do table.remove(ordered) end
		details[#details + 1] = { frameId = frame.frameId, absoluteId = frame.absoluteId,
			cpuMs = frame.cpuMs, scopeCount = count, scopes = ordered, sleepingThreads = #idle, stackOverflow = if overflow then true else nil }
	end
	local counters = {}
	for _, id in counterIds or {} do
		local sample = session:FetchLastCounterSample(id)
		if sample and sample.Value ~= 0 then
			counters[#counters + 1] = { path = counterPath(id), value = sample.Value, frameId = sample.FrameId }
		end
	end
	table.sort(counters, function(a, b) return a.path < b.path end)
	local count = #counters
	while #counters > top do table.remove(counters) end
	session:Dispose()
	local total = 0
	for _, value in durations do total += value end
	return {
		frameCount = #frames, firstFrame = first, lastFrame = last,
		segments = segments, statisticsSegment = #segments, measuredFrameCount = #durations,
		cpuMs = if #durations > 0 then { mean = rounded(total / #durations), p50 = durations[math.ceil(#durations * 0.5)],
			p95 = durations[math.ceil(#durations * 0.95)], max = durations[#durations] } else nil,
		frames = details, counterCount = if counterIds then count else nil, counters = if counterIds then counters else nil,
		note = "wallMs is the time a scope occupied on its thread; scopes hold each other and threads overlap, so do not add them up",
	}
end
