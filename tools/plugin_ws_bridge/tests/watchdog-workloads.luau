local fs = require("@lune/fs")
local luau = require("@lune/luau")

local console = {}
local function toConsole(text)
	table.insert(console, text)
end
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
		warn = toConsole,
		print = toConsole,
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
	assert(not string.find(Watchdog.instrumentLuau("for i = 1, 5 do signal:Connect(f) end", "__wd"), "_track", 1, true))
	assert(countLines(instrumented) == countLines(src), "instrumentation must preserve exact line count")

	local checks = 0
	local fn = luau.load(instrumented, {
		chunkName = "LexerTest",
		environment = {
			__wd = function()
				checks += 1
				return 1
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
		environment = { __wd = function() return 1 end },
	})
	assert(fn() == 13, "user variable named __rwd_g must not collide")
end

-- Track the connection itself, even in a module with no loops.
do
	local code = Watchdog.instrumentLuau("return get().Heartbeat:Connect(function() end)", "__wd", true)
	local signal = { Connect = function() return "connection" end }
	local env = {
		get = function() return { Heartbeat = signal } end,
		__wd_track = function(c) return "tracked " .. c end,
	}
	assert(luau.load(code, { environment = env })() == "tracked connection")
end

-- A check comes about every millisecond of a loop, whatever one turn costs.
for turnSeconds, expected in { [0.05] = 100, [0.00001] = 50, [0.0000001] = 40 } do
	local now, checks = 0, 0
	local guard = Watchdog.createExecutionGuard({ timeoutSeconds = 10, clock = function() return now end, wait = function() end })
	local turns = if turnSeconds > 0.01 then 100 else 2000
	luau.load(Watchdog.instrumentLuau(`for _ = 1, {turns} do turn() end`, "__wd"), {
		environment = {
			__wd = function()
				checks += 1
				return guard.check()
			end,
			turn = function()
				now += turnSeconds
			end,
		},
	})()
	assert(checks <= expected, `{checks} checks of {turns} turns of {turnSeconds} s`)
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
	assert(summary.warning ~= nil and string.find(summary.warning, `let {waits} frame(s) through`, 1, true) ~= nil, "expected warning")
	assert(string.find(summary.warning, `include {16 * waits} ms`, 1, true), summary.warning)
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
	})

	wd.recordIncident({ kind = "auto_yield", source = "executeLuau" })
	assert(emitted[1].kind == "auto_yield")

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
	assert(sawCircuit, "expected a circuit breaker incident")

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
	-- A request that only waits is not what held Studio up.
	tok = wd.pushSpan("request", "getStudioChangeState")
	wd.setWaiting(true)
	now += 0.1
	beatCb()
	now += 1.5
	beatCb()
	assert(emitted[#emitted].source == "none" and emitted[#emitted].activeSpans[1].waits == true)
	local busy = wd.pushSpan("request", "startStopPlay")
	wd.setWaiting(false)
	wd.popSpan(busy)
	now += 1.5
	beatCb()
	assert(emitted[#emitted].source == "request:getStudioChangeState")
	wd.popSpan(tok)
	now += 1.5
	beatCb()
	local count = #emitted
	now += 1.5
	beatCb()
	assert(#emitted == count, "a stall with nothing of Renium open stays out of the log")
	local report = wd.getReport()
	assert(report.incidentCount == #emitted and #report.activeSpans == 0)
	stopBeat()
	assert(disconnected)
end

-- 9. An Edit run is warned about time its own code held, not about calls it waited for.
do
	local now, frame = 0, 1 / 60
	local main = coroutine.running()
	local sleeping: { [thread]: number } = {}
	local function sleep(seconds: number?)
		sleeping[coroutine.running()] = now + (seconds or 0)
		coroutine.yield()
	end
	local virtualOs = setmetatable({ clock = function() return now end }, { __index = os })
	local virtualTask = {
		defer = function(callback)
			local worker = coroutine.create(callback)
			sleeping[worker] = now
			return worker
		end,
		wait = function(seconds)
			if coroutine.running() ~= main then
				return sleep(seconds)
			end
			for worker, wakeAt in table.clone(sleeping) do
				if wakeAt <= now then
					sleeping[worker] = nil
					assert(coroutine.resume(worker))
				end
			end
			now += frame
		end,
		cancel = coroutine.close,
	}
	local function load(file: string, extra: { [string]: any }?): any
		local environment: { [string]: any } = { os = virtualOs, task = virtualTask }
		for key, value in extra or {} do
			environment[key] = value
		end
		return luau.load(fs.readFile(`tools/plugin_ws_bridge/{file}.module.luau`), { environment = environment })()
	end
	local canRedo, step, changed, seen, recording = false, nil, false, {}, {}
	local signal = {
		Connect = function(_, callback)
			seen[callback] = true
			return { Disconnect = function() seen[callback] = nil end }
		end,
	}
	local scriptLimit = 7
	local services = {
		ChangeHistoryService = {
			GetCanRedo = function() return canRedo end,
			GetCanUndo = function() return step ~= nil, step end,
			SetWaypoint = function(_, name)
				if changed or step == nil then
					step = name
				end
				changed, canRedo = false, false
			end,
			FinishRecording = function(_, token) table.insert(recording, token) end,
		},
		HttpService = { GenerateGUID = function() return "watchdog-test" end },
		LogService = { MessageOut = { Connect = function() end }, GetLogHistory = function() return {} end },
		RunService = { IsRunning = function() return false end },
		ScriptContext = { SetTimeout = function(_, seconds) scriptLimit = seconds end },
		StudioTestService = {},
		TestService = {},
		UserInputService = {},
	}
	local codec = { decodeNumber = tonumber }
	local game = {
		GetService = function(_, name) return assert(services[name], name) end,
		ItemChanged = signal,
		DescendantAdded = signal,
		DescendantRemoving = signal,
	}
	local api = load("BridgeRuntimeApi", {
		game = game,
		loadstring = function(source, name) return luau.load(source, { debugName = name }) end,
		script = {
			Parent = {
				BridgeValueCodec = codec,
				BridgeWatchdog = load("BridgeWatchdog"),
				BridgeParallel = load("BridgeParallel", {
					game = game,
					settings = function() return { Studio = { ScriptTimeoutLength = 7 } } end,
				}),
				BridgeNews = require("./bridge-news")(),
				BridgeRun = require("./bridge-run")(codec, {
					game = game,
					Enum = { FinishRecordingOperation = { Cancel = "Cancel", Commit = "Commit" } },
				}),
			},
		},
		require = function(module) return module end,
	}).create({
		fetch = sleep,
		hold = function(seconds)
			assert(scriptLimit == 90, "a chunk ran under Studio's short limit")
			now += seconds
		end,
		change = function()
			changed = true
			for callback in seen do callback() end
		end,
		-- As a window of Studio does by itself.
		changeWindow = function()
			for callback in seen do callback("window") end
		end,
		Undo = function(to)
			local below, own = string.gsub(step, " %(read%)$", "")
			step, canRedo, changed = if own == 1 then below else to, true, false
			for callback in seen do callback() end
		end,
	}, {
		runtimeId = "watchdog-test",
		changedAt = function() end,
		undoStep = function() return if step == "rbx (read)" then nil else step and string.gsub(step, " %(read%)$", "") end,
		isSavedChange = function(item) return item ~= "window" end,
		ownEdit = function() end,
		bridgeRole = "edit",
		assertRequestLeaseActive = function() end,
		assertSessionOwnership = function() end,
	})
	local function warningOf(code: string): string?
		local run = api.executeLuau({ code = `local fetch, hold = plugin.fetch, plugin.hold {code}`, timeoutSeconds = 30 })
		assert(run.ok, run.error)
		assert(scriptLimit == 7, "the user's script limit did not come back after a chunk")
		return run.warning
	end
	for _, seconds in { 1 / 60, 0.3 } do
		frame = seconds
		for _, code in {
			"for i = 1, 5 do fetch(0.9) end",
			"for i = 1, 3 do task.wait() fetch(0.9) end",
			"fetch(4)",
			"fetch(2) for i = 1, 3 do hold(0.05) end",
		} do
			local warning = warningOf(code)
			assert(warning == nil, `{code} held nothing at {seconds} s a frame: {warning}`)
		end
	end
	frame = 1 / 60
	for code, expected in {
		["fetch(1) for i = 1, 6 do hold(0.25) end"] = "let 5 frame(s) through",
		["for i = 1, 3 do fetch(0.9) hold(0.3) end"] = "let 2 frame(s) through",
		["hold(2) fetch(1)"] = "held Studio for 2",
		["fetch(1) hold(2)"] = "held Studio for 2",
		["fetch(1) hold(2) task.wait()"] = "held Studio for 2",
	} do
		local warning = warningOf(code)
		assert(warning and string.find(warning, expected, 1, true), `{code}: {warning}`)
	end
	-- Each run is an undo step; one that only reads keeps what the user can redo.
	-- What Studio changed before it is named after the step below.
	for _, case in {
		{ false, nil, "local read = 1", "rbx (read)" },
		{ false, nil, "local read = 1", "rbx (read)", own = true },
		{ false, "rbx (read)", "local read = 1", "rbx (read)", own = true },
		{ false, "rbx (read)", "plugin.change()", "rbx l", own = true },
		{ false, "Move", "local read = 1", "Move" },
		{ false, nil, "plugin.change()", "rbx l" },
		{ false, "rbx l", "plugin.change()", "rbx l " },
		{ false, "Move", "local read = 1", "Move (read)", own = true },
		{ false, "Move (read)", "local read = 1", "Move (read)", own = true },
		{ false, "Move (read)", "plugin.change()", "rbx l" },
		{ false, "rbx l", "local read = 1", "rbx l (read)", own = true },
		{ false, "rbx l", "plugin.change()", "rbx l ", own = true },
		{ false, "rbx l (read)", "plugin.change()", "rbx l " },
		{ true, "Move", "local read = 1", "Move", redo = true },
		{ true, "Move", "plugin.changeWindow()", "Move", redo = true },
		{ true, "Move", "plugin.change()", "rbx l" },
		{ true, "Move", "plugin.change() error('no')", "rbx l" },
		{ false, "rbx l", "plugin.Undo('Move')", "Move", redo = true },
		{ false, "rbx l", "plugin.Undo('Move')", "Move", redo = true, own = true },
		{ true, "Move", "plugin.Undo('Jump')", "Jump", redo = true },
	} do
		canRedo, step, changed = case[1], case[2], case.own == true
		api.executeLuau({ code = case[3] })
		assert(step == case[4] and next(seen) == nil and canRedo == (case.redo == true), `{case[3]} after {case[2]} with redo {case[1]} left {step}`)
	end
	-- A read of Renium's own is no step, also where it is the first to use a service.
	canRedo, step, changed = false, "Move", false
	api.executeLuau({ code = "plugin.change()", ownRead = true })
	assert(step == "Move", `Renium's own read left {step}`)
	-- Renium's own edits leave Studio's undo alone, also where one fails.
	for _, code in { "plugin.change()", "error('no')" } do
		canRedo, step, recording = false, nil, {}
		api.executeLuau({ code = code, nativeHistorySuppress = true })
		assert(step == nil and table.concat(recording, " ") == "__ReniumPause __ReniumResume", `{code} left {step}`)
	end
end

assert(#console == 0, `the console of the game shows {table.concat(console, ", ")}`)
print("watchdog sandboxing, auto-yielding, circuit breaking and stall attribution work")
