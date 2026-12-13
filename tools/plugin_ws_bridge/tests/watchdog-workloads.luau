local fs = require("@lune/fs")
local luau = require("@lune/luau")

local Watchdog = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeWatchdog.module.luau"), {
	chunkName = "BridgeWatchdog",
	environment = {
		os = os,
		task = { wait = function() end },
		coroutine = coroutine,
		debug = debug,
		math = math,
		string = string,
		table = table,
		type = type,
		tostring = tostring,
		tonumber = tonumber,
		pcall = pcall,
		xpcall = xpcall,
		error = error,
		ipairs = ipairs,
		pairs = pairs,
		warn = function() end,
	},
})()

local function countLines(text: string): number
	local _, n = string.gsub(text, "\n", "")
	return n + 1
end

-- 1. Loop-free code is untouched.
do
	local src = "local a = 1\nreturn a + 2"
	local out, guardLocal, count = Watchdog.instrumentLuau(src, "__wd")
	assert(out == src and guardLocal == nil and count == 0, "loop-free code must not be instrumented")
end

-- 2. Lexer ignores strings, interpolated strings, comments, long brackets, and preserves exact line numbers.
do
	local src = table.concat({
		"-- do repeat comment",
		"--[=[ multi do repeat ]=]",
		'local s1 = "do repeat \\"do\\""',
		"local s2 = [[do repeat]]",
		"local s3 = `hello do repeat {({ a = 1 }).a} do`",
		"local sum = 0",
		"for i = 1, 5 do",
		"\tsum += i",
		"end",
		"local n = 0",
		"repeat",
		"\tlocal step = 1",
		"\tn += step",
		"until n >= 3",
		"local f = function() return function() return 42 end end",
		"local r = 0",
		"while r == 0 do (f)() r = 1 end",
		"return sum, n, r, s1, s2, s3",
	}, "\n")
	local instrumented, guardLocal, count = Watchdog.instrumentLuau(src, "__wd")
	assert(count == 3, `expected exactly 3 loop injections, got {count}`)
	assert(guardLocal == "__rwd_g", `unexpected guard local {tostring(guardLocal)}`)
	assert(countLines(instrumented) == countLines(src), "instrumentation must preserve exact line count")

	local checks = 0
	local fn = luau.load(instrumented, {
		chunkName = "LexerTest",
		environment = {
			__wd = function()
				checks += 1
			end,
		},
	})
	local sum, n, r, s1, s2, s3 = fn()
	assert(sum == 15 and n == 3 and r == 1, "instrumented loops must preserve semantics")
	assert(s1 == 'do repeat "do"' and s2 == "do repeat" and s3 == "hello do repeat 1 do", "strings must remain intact")
	assert(checks == 5 + 3 + 1, `expected 9 loop checks, got {checks}`)
end

-- 3. Identifier collision avoidance.
do
	local src = "local __rwd_g = 10\nfor i = 1, 2 do __rwd_g += i end\nreturn __rwd_g"
	local instrumented, guardLocal, count = Watchdog.instrumentLuau(src, "__wd")
	assert(count == 1 and guardLocal == "__rwd_g1", `expected collision-safe local, got {tostring(guardLocal)}`)
	local fn = luau.load(instrumented, {
		chunkName = "CollisionTest",
		environment = { __wd = function() end },
	})
	assert(fn() == 13, "user variable named __rwd_g must not collide")
end

-- Track the connection itself, even in a module with no loops.
do
	local code = Watchdog.instrumentLuau("return get().Heartbeat:Connect(function() end)", "__wd")
	local signal = { Connect = function() return "connection" end }
	local env = {
		get = function() return { Heartbeat = signal } end,
		__wd_track = function(c) return "tracked " .. c end,
	}
	assert(luau.load(code, { environment = env })() == "tracked connection")
end

-- 4. Execution guard: auto-yields long loop, records location, emits warning and incident.
do
	local now = 0
	local waits = 0
	local incidents = {}
	local guard = Watchdog.createExecutionGuard({
		timeoutSeconds = 10,
		sliceSeconds = 0.2,
		nonYieldableAbortSeconds = 3.0,
		chunkName = "AutoYieldTest",
		clock = function()
			return now
		end,
		wait = function()
			waits += 1
			now += 0.016
		end,
		isYieldable = function()
			return true
		end,
		onIncident = function(inc)
			table.insert(incidents, inc)
		end,
	})
	local src = "local count = 0\nwhile step() do count += 1 end\nreturn count"
	local instrumented = Watchdog.instrumentLuau(src, "__wd")
	local iters = 0
	local fn = luau.load(instrumented, {
		debugName = "AutoYieldTest",
		environment = {
			__wd = guard.check,
			step = function()
				iters += 1
				now += 0.05
				return iters <= 12
			end,
		},
	})
	assert(fn() == 12)
	local summary = guard.finish()
	assert(waits >= 2 and summary.autoYields == waits, `expected auto-yields, got {summary.autoYields}`)
	assert(summary.warning ~= nil and string.find(summary.warning, "auto-yielded", 1, true) ~= nil, "expected warning")
	assert(#summary.locations >= 1, "expected hotspot location")
	assert(
		string.find(summary.locations[1], "AutoYieldTest", 1, true) ~= nil
			and string.sub(summary.locations[1], -2) == ":2",
		`expected caller hotspot AutoYieldTest line 2, got {tostring(summary.locations[1])}`
	)
	assert(#incidents == 1 and incidents[1].kind == "auto_yield", "expected auto_yield incident")
end

-- 5. Execution guard: hard timeout stops a non-yielding infinite loop cleanly.
do
	local now = 0
	local guard = Watchdog.createExecutionGuard({
		timeoutSeconds = 1.0,
		sliceSeconds = 0.2,
		chunkName = "InfiniteLoopTest",
		clock = function()
			return now
		end,
		wait = function()
			now += 0.02
		end,
		isYieldable = function()
			return true
		end,
	})
	local src = "while true do tick() end"
	local instrumented = Watchdog.instrumentLuau(src, "__wd")
	local fn = luau.load(instrumented, {
		debugName = "InfiniteLoopTest",
		environment = {
			__wd = guard.check,
			tick = function()
				now += 0.1
			end,
		},
	})
	local ok, err = pcall(fn)
	assert(not ok, "infinite loop must be aborted by timeout")
	local kind, cleanMsg = guard.classifyError(err)
	assert(kind == "timeout", `expected timeout abort, got {tostring(kind)} ({tostring(err)})`)
	assert(cleanMsg ~= nil and string.find(cleanMsg, "stopped by Renium sandbox", 1, true) ~= nil)
end

-- 6. Execution guard: non-yieldable boundary never yields and aborts before Studio hang threshold.
do
	local now = 0
	local waits = 0
	local guard = Watchdog.createExecutionGuard({
		timeoutSeconds = 20,
		sliceSeconds = 0.2,
		nonYieldableAbortSeconds = 1.0,
		chunkName = "NonYieldableTest",
		clock = function()
			return now
		end,
		wait = function()
			waits += 1
		end,
		isYieldable = function()
			return false
		end,
	})
	local src = "while true do tick() end"
	local instrumented = Watchdog.instrumentLuau(src, "__wd")
	local fn = luau.load(instrumented, {
		debugName = "NonYieldableTest",
		environment = {
			__wd = guard.check,
			tick = function()
				now += 0.25
			end,
		},
	})
	local ok, err = pcall(fn)
	assert(not ok, "non-yieldable stall must abort")
	assert(waits == 0, "must never call wait() when coroutine is not yieldable")
	local kind = guard.classifyError(err)
	assert(kind == "non_yieldable_stall", `expected non_yieldable_stall, got {tostring(kind)}`)
end

-- 7. Explicit yields keep max slice low with zero auto-yields and zero warnings.
do
	local now = 0
	local guard = Watchdog.createExecutionGuard({
		timeoutSeconds = 10,
		sliceSeconds = 0.2,
		chunkName = "GoodYieldTest",
		clock = function()
			return now
		end,
		wait = function()
			error("should not auto-yield")
		end,
		isYieldable = function()
			return true
		end,
	})
	for _ = 1, 5 do
		now += 0.05
		guard.check()
		guard.noteYieldStart()
		now += 0.016
		guard.noteYieldEnd()
	end
	local summary = guard.finish()
	assert(summary.autoYields == 0 and summary.explicitYields == 5 and summary.warning == nil)
end

-- 8. Watchdog callback sandbox, circuit breaker, slow-slice detection, and Heartbeat stall attribution.
do
	local now = 100
	local emitted = {}
	local warned = false
	local wd = Watchdog.new({
		clock = function()
			return now
		end,
		nowUnix = function()
			return 1700000000
		end,
		slowSliceWarnSeconds = 0.5,
		heartbeatStallSeconds = 1.0,
		circuitErrorLimit = 3,
		circuitCooldownSeconds = 10,
		onIncident = function(inc)
			table.insert(emitted, inc)
		end,
		warnFn = function() warned = true end,
	})

	wd.recordIncident({ kind = "auto_yield", source = "executeLuau" })
	assert(not warned and emitted[1].kind == "auto_yield", "auto-yields should only appear in diagnostics")

	local runs = 0
	local flaky = wd.wrapCallback("TestCallback", function()
		runs += 1
		error("boom")
	end, { circuitBreaker = true })
	for _ = 1, 5 do
		flaky()
	end
	assert(runs == 3, `circuit breaker must stop invoking after 3 errors, ran {runs}`)
	local sawCircuit = false
	for _, inc in ipairs(emitted) do
		if inc.kind == "circuit_open" and inc.source == "TestCallback" then
			sawCircuit = true
		end
	end
	assert(sawCircuit and warned, "expected circuit breaker incident and warning")

	now += 11
	flaky()
	assert(runs == 4, "circuit breaker must recover after cooldown")

	-- Slow slice callback
	local slow = wd.wrapCallback("SlowHandler", function()
		now += 0.65
	end)
	slow()
	assert(emitted[#emitted].kind == "slow_slice" and emitted[#emitted].source == "SlowHandler")

	-- Heartbeat stall attribution to active span
	local beatCb = nil
	local disconnected = false
	local stopBeat = wd.startHeartbeatMonitor({
		Heartbeat = {
			Connect = function(_, cb)
				beatCb = cb
				return {
					Disconnect = function()
						disconnected = true
					end,
				}
			end,
		},
	})
	assert(type(beatCb) == "function")
	local tok = wd.pushSpan("request", "getStudioChangeState")
	now += 1.5
	beatCb()
	wd.popSpan(tok)
	assert(
		emitted[#emitted].kind == "heartbeat_stall" and emitted[#emitted].source == "request:getStudioChangeState",
		"expected heartbeat stall attributed to active request span"
	)
	local report = wd.getReport()
	assert(report.incidentCount == #emitted and #report.activeSpans == 0)
	stopBeat()
	assert(disconnected)
end

print("watchdog sandboxing, auto-yielding, circuit breaking and stall attribution work")
