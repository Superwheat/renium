--!strict

local DEFAULT_LUAU_SLICE_SECONDS = 0.20
local DEFAULT_NON_YIELDABLE_ABORT_SECONDS = 3.0
local DEFAULT_SLOW_SLICE_WARN_SECONDS = 0.50
local DEFAULT_HEARTBEAT_STALL_SECONDS = 1.0
local DEFAULT_CIRCUIT_ERROR_LIMIT = 5
local DEFAULT_CIRCUIT_COOLDOWN_SECONDS = 15.0
local MAX_INCIDENTS = 64
local MAX_AUTO_YIELD_LOCATIONS = 5
local CHECK_SECONDS = 0.001
local MAX_STRIDE = 64
local WARN_COOLDOWN_SECONDS = 5.0

local TIMEOUT_MARKER = "__RENIUM_WATCHDOG_TIMEOUT__"
local STALL_MARKER = "__RENIUM_WATCHDOG_NON_YIELDABLE_STALL__"
local OWNERSHIP_MARKER = "__RENIUM_WATCHDOG_OWNERSHIP__"

local BridgeWatchdog = { SLICE_SECONDS = DEFAULT_LUAU_SLICE_SECONDS }

local UTF8_BOM = "\239\187\191"

local function isIdentStart(byte: number): boolean
	return (byte >= 65 and byte <= 90) or (byte >= 97 and byte <= 122) or byte == 95
end

local function isIdentPart(byte: number): boolean
	return isIdentStart(byte) or (byte >= 48 and byte <= 57)
end

local function matchLongBracket(source: string, pos: number): (number?, number?)
	if string.byte(source, pos) ~= 91 then
		return nil, nil
	end
	local cursor = pos + 1
	local len = #source
	while cursor <= len and string.byte(source, cursor) == 61 do
		cursor += 1
	end
	if cursor <= len and string.byte(source, cursor) == 91 then
		return cursor - pos - 1, cursor + 1
	end
	return nil, nil
end

local function skipLongBracket(source: string, startAfterOpen: number, equalsCount: number): number
	local closing = "]" .. string.rep("=", equalsCount) .. "]"
	local _, closeEnd = string.find(source, closing, startAfterOpen, true)
	if closeEnd then
		return closeEnd + 1
	end
	return #source + 1
end

local function skipQuotedString(source: string, quoteByte: number, startPos: number): number
	local len = #source
	local cursor = startPos + 1
	while cursor <= len do
		local b = string.byte(source, cursor)
		if b == 92 then
			if cursor + 2 <= len and string.byte(source, cursor + 1) == 13 and string.byte(source, cursor + 2) == 10 then
				cursor += 3
			else
				cursor += 2
			end
		elseif b == quoteByte or b == 10 or b == 13 then
			return cursor + 1
		else
			cursor += 1
		end
	end
	return len + 1
end

local function pickUniqueIdentifier(source: string, base: string): string
	if not string.find(source, base, 1, true) then
		return base
	end
	local suffix = 1
	while true do
		local candidate = base .. tostring(suffix)
		if not string.find(source, candidate, 1, true) then
			return candidate
		end
		suffix += 1
	end
end

local signalMethods: { [string]: boolean } = { Connect = true, connect = true, ConnectParallel = true, Once = true }
local keywords: { [string]: boolean } = {}
for word in string.gmatch("and break do else elseif end false for function if in local nil not or repeat return then true until while", "%a+") do
	keywords[word] = true
end

-- How many loop turns may pass before the next check: about a millisecond of
-- them, so that a check costs the loop it interrupts next to nothing.
function BridgeWatchdog.nextStride(stride: number, elapsed: number): number
	return math.clamp(stride * CHECK_SECONDS // elapsed, 1, math.min(stride * 2, MAX_STRIDE))
end

function BridgeWatchdog.pausedWarning(count: number, seconds: number): string
	return (`The chunk's loops ran %.1f s without a yield, so Renium let %d frame(s) through: times measured across the whole chunk include %.0f ms of that. Time less than %.1f s at once, or yield between samples.`):format(
		DEFAULT_LUAU_SLICE_SECONDS,
		count,
		seconds * 1000,
		DEFAULT_LUAU_SLICE_SECONDS
	)
end

-- Insert loop checks, and with `trackConnections` track signal connections,
-- without changing line numbers. A loop counts its turns itself and calls the
-- guard, which returns the turns until the next call, only when they are over.
function BridgeWatchdog.instrumentLuau(
	source: string,
	guardGlobalName: string,
	trackConnections: boolean?
): (string, string?, number)
	if type(source) ~= "string" or source == "" then
		return source, nil, 0
	end
	local hasBom = string.sub(source, 1, 3) == UTF8_BOM
	local startPos = if hasBom then 4 else 1
	local len = #source

	local guardLocal = pickUniqueIdentifier(source, "__rwd_g")
	local turnsLocal = pickUniqueIdentifier(source, "__rwd_n")
	local loopCheck = ` {turnsLocal}-=1;if {turnsLocal}<1 then {turnsLocal}={guardLocal}()end;`
	local insertPositions: { number } = {}
	local snippets: { [number]: string } = {}
	local function insert(at: number, text: string)
		if not snippets[at] then
			table.insert(insertPositions, at)
		end
		snippets[at] = (snippets[at] or "") .. text
	end
	-- Remember the start of a receiver across calls and indexing, e.g.
	-- game:GetService("RunService").Heartbeat:Connect(callback).
	local receiver: number? = nil
	local receivers: { number } = {}
	local tracking: { [number]: boolean } = {}
	local declaration, signalMethod = false, false
	local interpDepth = 0
	local braceDepthStack: { number } = {}
	local prevSignificantByte = 0
	local pos = startPos

	while pos <= len do
		local b = string.byte(source, pos)
		if b == 45 and pos + 1 <= len and string.byte(source, pos + 1) == 45 then
			local eqCount, afterOpen = matchLongBracket(source, pos + 2)
			if eqCount ~= nil and afterOpen ~= nil then
				pos = skipLongBracket(source, afterOpen, eqCount)
			else
				local nl = string.find(source, "\n", pos + 2, true)
				pos = if nl then nl + 1 else len + 1
			end
		elseif b == 34 or b == 39 then
			prevSignificantByte = b
			pos = skipQuotedString(source, b, pos)
		elseif b == 91 then
			local eqCount, afterOpen = matchLongBracket(source, pos)
			if eqCount ~= nil and afterOpen ~= nil then
				prevSignificantByte = 93
				pos = skipLongBracket(source, afterOpen, eqCount)
			else
				table.insert(receivers, receiver or pos)
				receiver = nil
				prevSignificantByte = b
				pos += 1
			end
		elseif b == 96 then
			-- Interpolated string literal: scan until closing backtick or `{`.
			prevSignificantByte = b
			pos += 1
			while pos <= len do
				local ib = string.byte(source, pos)
				if ib == 92 then
					pos += 2
				elseif ib == 123 then
					interpDepth += 1
					braceDepthStack[interpDepth] = 0
					pos += 1
					break
				elseif ib == 96 then
					pos += 1
					break
				else
					pos += 1
				end
			end
		elseif interpDepth > 0 and b == 123 then
			braceDepthStack[interpDepth] += 1
			prevSignificantByte = b
			pos += 1
		elseif interpDepth > 0 and b == 125 then
			if braceDepthStack[interpDepth] > 0 then
				braceDepthStack[interpDepth] -= 1
				prevSignificantByte = b
				pos += 1
			else
				interpDepth -= 1
				pos += 1
				while pos <= len do
					local ib = string.byte(source, pos)
					if ib == 92 then
						pos += 2
					elseif ib == 123 then
						interpDepth += 1
						braceDepthStack[interpDepth] = 0
						pos += 1
						break
					elseif ib == 96 then
						prevSignificantByte = 96
						pos += 1
						break
					else
						pos += 1
					end
				end
			end
		elseif isIdentStart(b) then
			local wordStart = pos
			pos += 1
			while pos <= len and isIdentPart(string.byte(source, pos)) do
				pos += 1
			end
			local word = string.sub(source, wordStart, pos - 1)
			signalMethod = trackConnections == true and prevSignificantByte == 58 and signalMethods[word] == true
			if prevSignificantByte ~= 46 and prevSignificantByte ~= 58 then
				if word == "do" or word == "repeat" then
					insert(pos, loopCheck)
				end
				receiver = if declaration or keywords[word] then nil else wordStart
				declaration = word == "function"
			end
			prevSignificantByte = string.byte(source, pos - 1)
		elseif b == 32 or b == 9 or b == 10 or b == 13 or b == 12 or b == 11 then
			pos += 1
		else
			if b == 40 then
				table.insert(receivers, receiver or pos)
				if signalMethod and receiver then
					insert(receiver, " " .. guardGlobalName .. "_track(")
					tracking[#receivers] = true
				end
				receiver = nil
			elseif b == 41 or b == 93 then
				if tracking[#receivers] then
					insert(pos + 1, ")")
					tracking[#receivers] = nil
				end
				receiver = table.remove(receivers)
			elseif b ~= 46 and b ~= 58 then
				receiver = nil
			end
			signalMethod, declaration = false, false
			prevSignificantByte = b
			pos += 1
		end
	end

	if #insertPositions == 0 then
		return source, nil, 0
	end

	local parts = table.create(#insertPositions * 2 + 3)
	local outIndex = 1
	if hasBom then
		parts[outIndex] = UTF8_BOM
		outIndex += 1
	end
	parts[outIndex] = `local {guardLocal},{turnsLocal}={guardGlobalName},1;`
	outIndex += 1

	table.sort(insertPositions)
	local last = startPos
	for _, insertAt in ipairs(insertPositions) do
		parts[outIndex] = string.sub(source, last, insertAt - 1)
		outIndex += 1
		parts[outIndex] = snippets[insertAt]
		outIndex += 1
		last = insertAt
	end
	parts[outIndex] = string.sub(source, last)
	return table.concat(parts), guardLocal, #insertPositions
end

local function captureCallerLocation(): string
	local src, line = debug.info(3, "sl")
	if type(src) == "string" and type(line) == "number" and line > 0 then
		return `{src}:{line}`
	end
	local src2, line2 = debug.info(2, "sl")
	if type(src2) == "string" and type(line2) == "number" and line2 > 0 then
		return `{src2}:{line2}`
	end
	return "unknown"
end

function BridgeWatchdog.createExecutionGuard(options: {
	timeoutSeconds: number,
	sliceSeconds: number?,
	nonYieldableAbortSeconds: number?,
	chunkName: string?,
	clock: (() -> number)?,
	wait: (() -> ())?,
	isYieldable: (() -> boolean)?,
	checkOwnership: (() -> (boolean, string?))?,
	onIncident: ((any) -> ())?,
})
	local clock = options.clock or os.clock
	local waitFn = options.wait or function()
		task.wait()
	end
	local isYieldable = options.isYieldable or coroutine.isyieldable
	local checkOwnership = options.checkOwnership
	local timeoutSeconds = math.max(tonumber(options.timeoutSeconds) or 10, 0.05)
	local sliceSeconds = math.max(tonumber(options.sliceSeconds) or DEFAULT_LUAU_SLICE_SECONDS, 0.005)
	local nonYieldableAbortSeconds = math.max(
		tonumber(options.nonYieldableAbortSeconds) or DEFAULT_NON_YIELDABLE_ABORT_SECONDS,
		sliceSeconds
	)
	local chunkName = tostring(options.chunkName or "Renium")

	local startedAt = clock()
	local deadline = startedAt + timeoutSeconds
	local lastYieldAt = startedAt
	local maxNoYieldSeconds = 0
	local stride = 1
	local lastCheckAt = -math.huge
	local autoYieldCount = 0
	local pausedSeconds = 0
	local explicitYieldCount = 0
	local locations: { string } = {}
	local locationSeen: { [string]: boolean } = {}
	local abortedKind: string? = nil
	local abortedReason: string? = nil
	local abortedLocation: string? = nil
	local abortedTraceback: string? = nil
	local reportedAutoYield = false
	local suspended = false
	local frameSeconds = 0

	local function recordLocation(loc: string)
		if loc ~= "" and not locationSeen[loc] and #locations < MAX_AUTO_YIELD_LOCATIONS then
			locationSeen[loc] = true
			locations[#locations + 1] = loc
		end
	end

	local guard = {}

	function guard.noteYieldStart()
		local elapsed = clock() - lastYieldAt
		if elapsed > maxNoYieldSeconds then
			maxNoYieldSeconds = elapsed
		end
		suspended = false
	end

	function guard.noteYieldEnd()
		explicitYieldCount += 1
		lastYieldAt = clock()
		suspended = false
	end

	function guard.noteSuspended()
		local now = clock()
		if suspended then
			frameSeconds = now - lastYieldAt
		else
			guard.noteYieldStart()
		end
		lastYieldAt = now
		suspended = true
	end

	function guard.check(): number
		local now = clock()
		stride = BridgeWatchdog.nextStride(stride, now - lastCheckAt)
		lastCheckAt = now
		if suspended then
			lastYieldAt = math.min(now, lastYieldAt + frameSeconds)
			suspended = false
		end
		local sliceElapsed = now - lastYieldAt
		if sliceElapsed > maxNoYieldSeconds then
			maxNoYieldSeconds = sliceElapsed
		end
		if now >= deadline then
			local loc = captureCallerLocation()
			recordLocation(loc)
			abortedKind = "timeout"
			abortedLocation = loc
			abortedTraceback = debug.traceback("", 2)
			abortedReason = (`Luau execution timed out after %.1fs and was stopped by Renium sandbox at %s`):format(
				timeoutSeconds,
				loc
			)
			error(TIMEOUT_MARKER .. abortedReason, 0)
		end
		if sliceElapsed < sliceSeconds then
			return stride
		end
		local yieldable = if type(isYieldable) == "function" then isYieldable() else true
		if yieldable then
			local loc = captureCallerLocation()
			recordLocation(loc)
			autoYieldCount += 1
			if not reportedAutoYield and type(options.onIncident) == "function" then
				reportedAutoYield = true
				options.onIncident({
					kind = "auto_yield",
					source = "executeLuau",
					phase = chunkName,
					elapsedMs = math.floor((now - startedAt) * 1000 + 0.5),
					maxSliceMs = math.floor(maxNoYieldSeconds * 1000 + 0.5),
					autoYields = autoYieldCount,
					locations = table.clone(locations),
					details = {
						chunkName = chunkName,
						sliceLimitMs = math.floor(sliceSeconds * 1000 + 0.5),
					},
				})
			end
			waitFn()
			lastYieldAt = clock()
			lastCheckAt = lastYieldAt
			pausedSeconds += lastYieldAt - now
			suspended = false
			if checkOwnership then
				local owned, ownershipErr = checkOwnership()
				if not owned then
					abortedKind = "ownership"
					abortedReason = tostring(ownershipErr or "Renium session ownership changed")
					error(OWNERSHIP_MARKER .. abortedReason, 0)
				end
			end
			if lastYieldAt >= deadline then
				abortedKind = "timeout"
				abortedLocation = loc
				abortedTraceback = debug.traceback("", 2)
				abortedReason = (`Luau execution timed out after %.1fs and was stopped by Renium sandbox at %s`):format(
					timeoutSeconds,
					loc
				)
				error(TIMEOUT_MARKER .. abortedReason, 0)
			end
		elseif sliceElapsed >= nonYieldableAbortSeconds then
			local loc = captureCallerLocation()
			recordLocation(loc)
			abortedKind = "non_yieldable_stall"
			abortedLocation = loc
			abortedTraceback = debug.traceback("", 2)
			abortedReason = (`Luau execution stalled for %.2fs inside a non-yieldable boundary at %s and was stopped by Renium sandbox to protect Studio`):format(
				sliceElapsed,
				loc
			)
			error(STALL_MARKER .. abortedReason, 0)
		end
		return stride
	end

	function guard.classifyError(rawError: any): (string?, string?)
		local text = tostring(rawError or "")
		if string.sub(text, 1, #TIMEOUT_MARKER) == TIMEOUT_MARKER then
			return "timeout", string.sub(text, #TIMEOUT_MARKER + 1)
		end
		if string.sub(text, 1, #STALL_MARKER) == STALL_MARKER then
			return "non_yieldable_stall", string.sub(text, #STALL_MARKER + 1)
		end
		if string.sub(text, 1, #OWNERSHIP_MARKER) == OWNERSHIP_MARKER then
			return "ownership", string.sub(text, #OWNERSHIP_MARKER + 1)
		end
		return nil, nil
	end

	function guard.finish()
		local now = clock()
		local tail = now - lastYieldAt
		if tail > maxNoYieldSeconds then
			maxNoYieldSeconds = tail
		end
		local elapsedSeconds = now - startedAt
		local warning: string? = nil
		if autoYieldCount > 0 then
			warning = BridgeWatchdog.pausedWarning(autoYieldCount, pausedSeconds)
		elseif maxNoYieldSeconds >= 1.5 then
			warning = (`Chunk held Studio for %.2fs without yielding (chunk: %s). Break up long synchronous work or yield with task.wait() so Studio stays responsive.`):format(
				maxNoYieldSeconds,
				chunkName
			)
		end
		return {
			elapsedMs = math.floor(elapsedSeconds * 1000 + 0.5),
			maxSliceMs = math.floor(maxNoYieldSeconds * 1000 + 0.5),
			autoYields = autoYieldCount,
			explicitYields = explicitYieldCount,
			locations = table.clone(locations),
			abortedKind = abortedKind,
			abortedLocation = abortedLocation,
			abortedReason = abortedReason,
			abortedTraceback = abortedTraceback,
			warning = warning,
		}
	end

	return guard
end

function BridgeWatchdog.new(options: {
	clock: (() -> number)?,
	nowUnix: (() -> number)?,
	slowSliceWarnSeconds: number?,
	heartbeatStallSeconds: number?,
	circuitErrorLimit: number?,
	circuitCooldownSeconds: number?,
	onIncident: ((any) -> ())?,
	warnFn: ((string) -> ())?,
}?)
	local opts = options or {}
	local clock = opts.clock or os.clock
	local nowUnix = opts.nowUnix or os.time
	local slowSliceWarnSeconds = tonumber(opts.slowSliceWarnSeconds) or DEFAULT_SLOW_SLICE_WARN_SECONDS
	local heartbeatStallSeconds = tonumber(opts.heartbeatStallSeconds) or DEFAULT_HEARTBEAT_STALL_SECONDS
	local circuitErrorLimit = math.max(1, math.floor(tonumber(opts.circuitErrorLimit) or DEFAULT_CIRCUIT_ERROR_LIMIT))
	local circuitCooldownSeconds = tonumber(opts.circuitCooldownSeconds) or DEFAULT_CIRCUIT_COOLDOWN_SECONDS
	local onIncident = opts.onIncident
	local warnFn = opts.warnFn or function(message: string)
		warn(message)
	end

	local incidentSeq = 0
	local incidents: { any } = {}
	local activeSpans: { any } = {}
	local spanSeq = 0
	local lastFrameSpan: any = nil
	local lastWarnAtByKey: { [string]: number } = {}
	local circuitByName: { [string]: { errors: number, openUntil: number, trippedCount: number } } = {}
	local heartbeatConnection: RBXScriptConnection? = nil

	local watchdog = {}

	function watchdog.setIncidentSink(sink: ((any) -> ())?)
		onIncident = sink
	end

	function watchdog.recordIncident(raw: { [string]: any })
		incidentSeq += 1
		local entry = table.clone(raw)
		entry.id = incidentSeq
		entry.timestampUnix = entry.timestampUnix or nowUnix()
		if entry.activeSpans == nil and #activeSpans > 0 then
			local snapshot = table.create(#activeSpans)
			for i, span in ipairs(activeSpans) do
				snapshot[i] = {
					kind = span.kind,
					name = span.name,
					phase = span.phase,
					elapsedMs = math.floor((clock() - span.startedAt) * 1000 + 0.5),
				}
			end
			entry.activeSpans = snapshot
		end
		incidents[#incidents + 1] = entry
		if #incidents > MAX_INCIDENTS then
			table.remove(incidents, 1)
		end

		local now = clock()
		local warnKey = `{tostring(entry.kind)}:{tostring(entry.source)}`
		if entry.kind ~= "auto_yield" and (lastWarnAtByKey[warnKey] or -math.huge) + WARN_COOLDOWN_SECONDS <= now then
			lastWarnAtByKey[warnKey] = now
			local detailText = if entry.phase then ` ({entry.phase})` else ""
			local timingText = if type(entry.elapsedMs) == "number"
				then ` elapsed={entry.elapsedMs}ms`
				else ""
			local sliceText = if type(entry.maxSliceMs) == "number"
				then ` maxSlice={entry.maxSliceMs}ms`
				else ""
			local errText = if type(entry.error) == "string" and entry.error ~= ""
				then ` error={entry.error}`
				else ""
			pcall(
				warnFn,
				`[Renium Watchdog] {entry.kind} in {entry.source}{detailText}:{timingText}{sliceText}{errText}`
			)
		end

		if type(onIncident) == "function" then
			pcall(onIncident, entry)
		end
		return entry
	end

	function watchdog.pushSpan(kind: string, name: string, detail: any?): number
		spanSeq += 1
		local span = {
			token = spanSeq,
			kind = kind,
			name = name,
			phase = if type(detail) == "string" then detail else nil,
			detail = detail,
			startedAt = clock(),
		}
		activeSpans[#activeSpans + 1] = span
		lastFrameSpan = span
		return spanSeq
	end

	function watchdog.setPhase(token: number, phase: string)
		for i = #activeSpans, 1, -1 do
			if activeSpans[i].token == token then
				activeSpans[i].phase = phase
				return
			end
		end
	end

	function watchdog.popSpan(token: number)
		for i = #activeSpans, 1, -1 do
			if activeSpans[i].token == token then
				table.remove(activeSpans, i)
				return
			end
		end
	end

	function watchdog.observeSlice(source: string, phase: string?, elapsedSeconds: number, details: any?)
		if elapsedSeconds < slowSliceWarnSeconds then
			return
		end
		watchdog.recordIncident({
			kind = "slow_slice",
			source = source,
			phase = phase,
			elapsedMs = math.floor(elapsedSeconds * 1000 + 0.5),
			maxSliceMs = math.floor(elapsedSeconds * 1000 + 0.5),
			details = details,
		})
	end

	function watchdog.runSandboxed(kind: string, name: string, fn: (...any) -> ...any, ...: any): (boolean, ...any)
		local token = watchdog.pushSpan(kind, name)
		local started = clock()
		local results = table.pack(xpcall(fn, function(err)
			return {
				message = tostring(err),
				traceback = debug.traceback(tostring(err), 2),
			}
		end, ...))
		local elapsed = clock() - started
		watchdog.popSpan(token)
		if not results[1] then
			local errInfo = results[2]
			local message = if type(errInfo) == "table" then errInfo.message else tostring(errInfo)
			local trace = if type(errInfo) == "table" then errInfo.traceback else debug.traceback(message, 2)
			watchdog.recordIncident({
				kind = "callback_error",
				source = `{kind}:{name}`,
				elapsedMs = math.floor(elapsed * 1000 + 0.5),
				error = message,
				traceback = trace,
			})
			return false, message
		end
		if elapsed >= slowSliceWarnSeconds then
			watchdog.recordIncident({
				kind = "slow_slice",
				source = `{kind}:{name}`,
				elapsedMs = math.floor(elapsed * 1000 + 0.5),
				maxSliceMs = math.floor(elapsed * 1000 + 0.5),
			})
		end
		return true, table.unpack(results, 2, results.n)
	end

	function watchdog.wrapCallback(
		name: string,
		fn: (...any) -> ...any,
		callbackOptions: { circuitBreaker: boolean?, warnThresholdSeconds: number? }?
	): (...any) -> ()
		local useCircuit = callbackOptions ~= nil and callbackOptions.circuitBreaker == true
		local warnThreshold = if callbackOptions and callbackOptions.warnThresholdSeconds
			then callbackOptions.warnThresholdSeconds
			else slowSliceWarnSeconds
		return function(...: any)
			local state = if useCircuit then circuitByName[name] else nil
			if state ~= nil and state.openUntil > clock() then
				return
			end
			local token = watchdog.pushSpan("callback", name)
			local started = clock()
			local ok, errInfo = xpcall(fn, function(err)
				return {
					message = tostring(err),
					traceback = debug.traceback(tostring(err), 2),
				}
			end, ...)
			local elapsed = clock() - started
			watchdog.popSpan(token)
			if not ok then
				local message = if type(errInfo) == "table" then errInfo.message else tostring(errInfo)
				local trace = if type(errInfo) == "table" then errInfo.traceback else ""
				watchdog.recordIncident({
					kind = "callback_error",
					source = name,
					elapsedMs = math.floor(elapsed * 1000 + 0.5),
					error = message,
					traceback = trace,
				})
				if useCircuit then
					if state == nil then
						state = { errors = 0, openUntil = 0, trippedCount = 0 }
						circuitByName[name] = state
					end
					state.errors += 1
					if state.errors >= circuitErrorLimit then
						state.errors = 0
						state.trippedCount += 1
						state.openUntil = clock() + circuitCooldownSeconds
						watchdog.recordIncident({
							kind = "circuit_open",
							source = name,
							error = message,
							details = {
								cooldownSeconds = circuitCooldownSeconds,
								trippedCount = state.trippedCount,
							},
						})
					end
				end
				return
			end
			if state ~= nil then
				state.errors = 0
			end
			if elapsed >= warnThreshold then
				watchdog.recordIncident({
					kind = "slow_slice",
					source = name,
					elapsedMs = math.floor(elapsed * 1000 + 0.5),
					maxSliceMs = math.floor(elapsed * 1000 + 0.5),
				})
			end
		end
	end

	function watchdog.startHeartbeatMonitor(runService: any)
		if heartbeatConnection ~= nil or runService == nil or runService.Heartbeat == nil then
			return function() end
		end
		local lastBeat = clock()
		heartbeatConnection = runService.Heartbeat:Connect(function()
			local now = clock()
			local gap = now - lastBeat
			lastBeat = now
			if gap >= heartbeatStallSeconds then
				local culprit = activeSpans[#activeSpans] or lastFrameSpan
				if culprit ~= nil then
					watchdog.recordIncident({
						kind = "heartbeat_stall",
						source = `{culprit.kind}:{culprit.name}`,
						phase = culprit.phase,
						elapsedMs = math.floor(gap * 1000 + 0.5),
						maxSliceMs = math.floor(gap * 1000 + 0.5),
					})
				end
			end
			lastFrameSpan = activeSpans[#activeSpans]
		end)
		return function()
			if heartbeatConnection ~= nil then
				heartbeatConnection:Disconnect()
				heartbeatConnection = nil
			end
		end
	end

	function watchdog.getReport()
		local active = table.create(#activeSpans)
		local now = clock()
		for i, span in ipairs(activeSpans) do
			active[i] = {
				kind = span.kind,
				name = span.name,
				phase = span.phase,
				elapsedMs = math.floor((now - span.startedAt) * 1000 + 0.5),
			}
		end
		local tripped = {}
		for name, state in pairs(circuitByName) do
			if state.openUntil > now or state.trippedCount > 0 then
				tripped[name] = {
					open = state.openUntil > now,
					trippedCount = state.trippedCount,
				}
			end
		end
		return {
			incidentCount = incidentSeq,
			activeSpans = active,
			recentIncidents = table.clone(incidents),
			circuits = tripped,
		}
	end

	return watchdog
end

return BridgeWatchdog
