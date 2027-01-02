local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")
local bridgeRun = require("./bridge-run")

local FRAME = 0.25
local now = 0
local waiting = {}
local connection = { Disconnect = function() end }

local function step(thread, owner)
	local finished, wake = coroutine.resume(thread)
	assert(finished, wake)
	if coroutine.status(thread) ~= "dead" then
		table.insert(waiting, { thread = thread, owner = owner, at = wake })
	end
end

local function taskFor(owner)
	local function spawn(callback)
		local thread = coroutine.create(callback)
		step(thread, owner)
		return thread
	end
	return {
		spawn = spawn,
		defer = function(callback)
			return spawn(function()
				coroutine.yield(now)
				callback()
			end)
		end,
		wait = function(seconds)
			coroutine.yield(now + math.max(seconds or 0, FRAME))
		end,
		delay = function(seconds, callback)
			return spawn(function()
				coroutine.yield(now + seconds)
				callback()
			end)
		end,
		cancel = function(thread)
			for index, entry in waiting do
				if entry.thread == thread then
					table.remove(waiting, index)
					return
				end
			end
		end,
	}
end

local function resumeNext(till)
	table.sort(waiting, function(left, right) return left.at < right.at end)
	if waiting[1] == nil or waiting[1].at > till then
		return false
	end
	local entry = table.remove(waiting, 1)
	now = math.max(now, entry.at)
	step(entry.thread, entry.owner)
	return true
end

local function pass(seconds)
	local till = now + seconds
	while resumeNext(till) do end
	now = till
end

local function complete(callback, after)
	local result = nil
	taskFor(nil).spawn(function()
		result = callback()
	end)
	while result == nil do
		assert(resumeNext(math.huge), "nothing waits any more")
	end
	if after then
		after()
	end
	table.clear(waiting)
	return result
end

local logged = {}
local console, printLater = {}, nil
-- Work without a yield: the clock moves on while nothing else runs.
local function busy(seconds)
	now += seconds
end

local newInstance, requireIn
local function stopThreads(instance)
	for index = #waiting, 1, -1 do
		if waiting[index].owner == instance then
			table.remove(waiting, index)
		end
	end
end
local methods = {
	FindFirstChild = function(self, name)
		for _, child in self.children do
			if child.Name == name then return child end
		end
		return nil
	end,
	GetChildren = function(self) return self.children end,
	Destroy = function(self)
		self.Parent = nil
		stopThreads(self)
	end,
	Fire = function(self, ...)
		if self.handler then self.handler(...) end
	end,
	Invoke = function(self, ...)
		while self.OnInvoke == nil do coroutine.yield(math.huge) end
		return self.OnInvoke(...)
	end,
	SetAttribute = function(self, name, value) self[`@{name}`] = value end,
	GetAttribute = function(self, name) return self[`@{name}`] end,
}
local codec = {
	decodeNumber = function(value) return value end,
	encodeNumber = function(value) return value end,
}
local HttpService = {
	GenerateGUID = function() return "guid" end,
	JSONEncode = function(_, value) return serde.encode("json", value) end,
}
local runGame = { GetService = function() return HttpService end }
-- What the runners require: the real BridgeRun, and in place of the module that
-- finds the names a chunk does not declare one that knows all but `missing`.
local shop = roblox.Instance.new("ModuleScript")
shop.Name, shop.Source = "Shop", "return price"
local modules = {
	BridgeValueCodec = function() return codec end,
	BridgePlayNames = function()
		return function(_, wanted, ...)
			local values = table.pack(...)
			for index, name in wanted do
				if name == "apart" then
					values[index] = wanted.apart({ price = 5 }, function(source) return `{source} + 1` end)(shop)
				elseif values[index] == nil and name ~= "missing" then values[index] = `found {name}` end
			end
			return { { name = "missing" } }, table.unpack(values, 1, #wanted)
		end
	end,
}
function requireIn(owner)
	return function(module)
		local made = modules[module.Name]
		return made and made() or bridgeRun(codec, {
			game = runGame,
			Instance = { new = newInstance },
			task = taskFor(owner),
			os = { clock = function() return now end },
			script = module,
			print = function(line) table.insert(console, line) end,
			require = requireIn(owner),
		})
	end
end
function newInstance(className)
	local fields = { ClassName = className, Name = className, children = {} }
	local instance = setmetatable({}, {
		__index = function(self, key)
			if fields[key] ~= nil then return fields[key] end
			return methods[key] or (key ~= "Parent" and methods.FindFirstChild(self, key)) or nil
		end,
		__newindex = function(self, key, value)
			if key == "Parent" then
				if fields.Parent then
					table.remove(fields.Parent.children, table.find(fields.Parent.children, self))
				end
				if value then table.insert(value.children, self) end
			end
			fields[key] = value
			if key == "Enabled" and value == false then stopThreads(self) end
			if key == "Enabled" and value and fields.Source then
				local environment = {
					script = self,
					require = requireIn(self),
					task = taskFor(self),
					os = { clock = function() return now end },
					Instance = { new = newInstance },
					_G = {
						busy = busy,
						keep = function(writer) printLater = writer end,
						logError = function(message)
							for _, handler in logged do
								handler(`{self.Name}:1: {message}`, "Enum.MessageType.MessageError")
							end
						end,
					},
				}
				local compiled, chunk = pcall(luau.load, fields.Source, { environment = environment, debugName = `={self.Name}` })
				-- Studio starts an enabled script on a later step.
				if compiled then environment.task.delay(0, chunk) end
			end
		end,
	})
	if className == "BindableEvent" then
		fields.Event = {
			Connect = function(_, handler)
				fields.handler = handler
				return connection
			end,
		}
	end
	return instance
end

local playerScripts = newInstance("PlayerScripts")
local services = {
	ServerScriptService = newInstance("ServerScriptService"),
	TestService = newInstance("TestService"),
	Players = {
		LocalPlayer = { FindFirstChildOfClass = function() return playerScripts end },
		PlayerRemoving = { Connect = function() end },
	},
	ChangeHistoryService = { GetCanRedo = function() return false end, GetCanUndo = function() return false end, SetWaypoint = function() end },
	InsertService = { FindFirstChild = function() return nil end },
	HttpService = HttpService,
	LogService = {
		MessageOut = {
			Connect = function(_, handler)
				table.insert(logged, handler)
				return { Disconnect = function() table.remove(logged, table.find(logged, handler)) end }
			end,
		},
		GetLogHistory = function() return {} end,
	},
}
local anyService = setmetatable({}, { __index = function() return { Connect = function() return connection end } end })
local function moduleNamed(name)
	return {
		Clone = function()
			local clone = newInstance("ModuleScript")
			clone.Name = name
			return clone
		end,
	}
end

local function loadModule(name, environment)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = environment })()
end
local watchdog = loadModule("BridgeWatchdog", { os = { clock = function() return now end, time = function() return 0 end }, task = taskFor(nil) })

-- Lune gives a chunk only what its environment holds itself.
local function flat(environment)
	local above = getmetatable(environment)
	local all = if above and type(above.__index) == "table" then flat(above.__index) else {}
	for key, value in environment do
		all[key] = value
	end
	return all
end
local function run(role, code, timeoutSeconds, names, file, later)
	services.RunService = {
		IsRunning = function() return role ~= "edit" end,
		IsServer = function() return role == "play-server" end,
	}
	local environments = {}
	local parent = {
		BridgeValueCodec = moduleNamed("BridgeValueCodec"),
		BridgeWatchdog = moduleNamed("BridgeWatchdog"),
		BridgePlayNames = moduleNamed("BridgePlayNames"),
		BridgeMachines = moduleNamed("BridgeMachines"),
		BridgeUnits = moduleNamed("BridgeUnits"),
		BridgeRun = moduleNamed("BridgeRun"),
		BridgeParallel = moduleNamed("BridgeParallel"),
		BridgeNews = moduleNamed("BridgeNews"),
	}
	local values = {
		[parent.BridgeValueCodec] = codec,
		[parent.BridgeWatchdog] = watchdog,
		[parent.BridgePlayNames] = modules.BridgePlayNames(),
		[parent.BridgeRun] = bridgeRun(codec, { game = runGame }),
		[parent.BridgeParallel] = { beginLongRun = function() return function() end end },
		[parent.BridgeNews] = require("./bridge-news")(),
	}
	local environment = {
		game = { GetService = function(_, name) return services[name] or anyService end, BindToClose = function() end },
		Enum = roblox.Enum,
		Instance = { new = newInstance },
		os = { clock = function() return now end, time = function() return 0 end },
		task = taskFor(nil),
		script = { Parent = parent },
		require = function(module) return values[module] end,
		getfenv = function() return { busy = busy } end,
		setfenv = function(chunk, chunkEnvironment) environments[chunk] = chunkEnvironment end,
		loadstring = function(source, name)
			local chunk
			chunk = function()
				return luau.load(source, { environment = flat(environments[chunk]), debugName = name })()
			end
			return chunk
		end,
	}
	local api = loadModule("BridgeRuntimeApi", environment).create({}, {
		bridgeRole = role,
		watchdog = watchdog.new(),
		changedAt = function() end,
		undoStep = function() end,
		ownEdit = function() end,
		assertRequestLeaseActive = function() end,
		assertSessionOwnership = function() end,
	})
	local started = now
	local result = complete(function()
		return api.executeLuau({
			code = code,
			context = if role == "play-client" then "client" else "plugin",
			timeoutSeconds = timeoutSeconds,
			names = names,
			file = file,
			by = "ann",
			keepAliveSeconds = later and later.keepAliveSeconds,
			detach = later and later.detach,
			goesOn = later and later.goesOn,
		})
	end, later and later.after and function() later.after(api) end)
	return result, now - started, api
end

local SAMPLER = "for sample = 1, 8 do task.wait(50) print(sample) end return 'measured'"
for _, role in { "edit", "play-server", "play-client" } do
	local measured, seconds = run(role, SAMPLER, 500)
	assert(measured.ok and measured.results[1] == "measured", `{role}: a 400 s run ended with {measured.error}`)
	assert(#measured.output == 8 and seconds >= 400, `{role}: {#measured.output} samples in {seconds} s`)

	local stopped, stoppedAfter = run(role, SAMPLER, 220)
	assert(stopped.timedOut and string.find(stopped.error, "timed out after 220.0s", 1, true), `{role}: {stopped.error}`)
	assert(math.abs(stoppedAfter - 220) <= 2, `{role}: stopped after {stoppedAfter} s`)
	assert(#stopped.output == 4 and stopped.output[4].message == "4", `{role}: {#stopped.output} samples kept`)

	local late = run(role, "print('before') _G.busy(5) task.wait(60)", 3)
	assert(late.timedOut and #late.output == 1, `{role}: a run that worked past its limit before it yielded keeps its output`)
end
local failed, _, api = run("play-server", "print('before') _G.logError('broke') task.wait(60)", 200)
api.news.hand(function(news)
	assert(#news == 1 and news[1].by == "ann", "an error names who sent its chunk")
	return true
end)
assert(string.find(failed.error, "broke", 1, true) and #failed.output == 1, "a run ended by a logged error keeps its output")
assert(run("play-server", "syntax error", 1).timedOut, "a chunk that never starts still ends at its limit")
for _, parent in { services.ServerScriptService, playerScripts } do
	assert(#parent.children == 1 and parent.children[1].Name == "__Renium", "a finished run removes its runner")
end

-- A loop holds the frame for as long as it runs, up to a slice of 0.2 s.
for _, role in { "play-server", "play-client" } do
	for turns, frames in { [15] = 0, [45] = 2 } do
		local timed = run(role, `local t = os.clock() for _ = 1, {turns} do _G.busy(0.01) end return os.clock() - t`, 60)
		local expected = turns * 0.01 + frames * FRAME
		assert(math.abs(timed.results[1] - expected) < 0.001, `{role}: {turns} turns took {timed.results[1]} s, not {expected}`)
		assert((timed.warning ~= nil) == (frames > 0), `{role}: {timed.warning}`)
		assert(frames == 0 or string.find(timed.warning, `let {frames} frame(s) through`, 1, true), timed.warning)
	end
end

local NAMED = "local before = me\nlocal me = 'own'\nreturn before, me, missing, state ~= nil"
for role, parent in { edit = false, ["play-server"] = services.ServerScriptService, ["play-client"] = playerScripts } do
	for _ = 1, 2 do
		local named = run(role, NAMED, 10, { "me", "missing", "state" })
		assert(named.ok and named.unnamed[1].name == "missing", named.error)
		assert(named.results[1] == "found me" and named.results[2] == "own", `{role}: the chunk's own local wins`)
		assert(named.results[3]._type == "Nil" and named.results[4] == true, `{role}: a name that exists stays`)
	end
	assert(not parent or #parent.children == 1, `{role}: one set of modules serves every chunk`)
	for _, names in { { "me" }, {} } do
		local bracket = run(role, "(_G.kept or _G).value = 7 return _G.value", 10, names)
		assert(bracket.ok and bracket.results[1] == 7, `{role}: a chunk may begin with a bracket: {bracket.error}`)
	end
	local count = run(role, "return select('#', ...)", 10)
	assert(count.ok and count.results[1] == 0, `{role}: a chunk takes ... like a script: {count.error}`)
	local broken = run(role, "\nlocal who = me\nerror('broke at ' .. who)", 10, { "me" }, "probe.luau")
	assert(string.find(broken.error, "probe%.luau\"?%]?:3: broke at found me"), `{role}: {broken.error}`)
	assert(role == "edit" or not string.find(broken.error, "\n"), `{role}: no line of Renium's own: {broken.error}`)

	local whole = run(role, [[
		local rows = table.create(200)
		for row = 1, 200 do rows[row] = row end
		print("rows", rows, 5)
		for line = 1, 300 do print(line) end
		return rows, { 1, 2, named = 3 }
	]], 10)
	assert(#whole.results[1] == 200 and #whole.output == 301, `{role}: {#whole.results[1]} rows, {#whole.output} lines`)
	assert(#whole.output[1].values[2] == 200 and whole.output[1].values[3] == "5", `{role}: a printed table is shown`)
	assert(#whole.results[2].entries == 3, `{role}: a mixed table keeps all its keys`)
	local long = run(role, "for line = 1, 30 do print(string.rep(line % 10, 100000)) end", 10).output
	assert(string.find(long[11].message, "10 lines left out here", 1, true) and #long == 21, `{role}: {#long} lines`)
	assert(string.sub(long[21].message, 1, 1) == "0" and string.sub(long[12].message, 1, 1) == "1", role)

	local thrown = run(role, "error({ code = 7 })", 10)
	assert(string.find(thrown.error, '{"code":7}', 1, true), `{role}: {thrown.error}`)
	local slow = run(role, "local a = 1\ntask.wait(99)", 3)
	assert(slow.timedOut and string.find(table.concat(slow.standing.frames, "\n"), "nium[^\n]*:2%f[%D]"), `{role}: a stopped run tells its line`)
end
local late = run("edit", "task.spawn(function() task.wait(1) error('late') end) task.wait(2) return 'done'", 10)
assert(not late.ok and string.find(late.error, ":1: late", 1, true) and late.results[1] == "done", late.error)
local apart = run("edit", "return apart", 10, { "apart" })
assert(apart.ok and apart.results[1] == 6, `a module for a server apart has globals of its own: {apart.error}`)
-- What goes on after the answer writes to the console; a detached run keeps it.
for _, later in { { keepAliveSeconds = 60, lines = 1 }, { detach = "probe", lines = 0 } } do
	table.clear(console)
	local answer = run("play-server", "print('before') _G.keep(print)", 10, nil, nil, later)
	printLater("after")
	assert(answer.ok and #console == later.lines, `{later.detach}: {#console} lines in the console, {answer.error}`)
	assert(#console == 0 or console[1] == "after", `{console[1]} in the console`)
end
-- What a chunk leaves running ends with its time to live, and whoever sent the chunk hears of it.
for _, goesOn in { true, false } do
	local runners = services.ServerScriptService.children
	local before = #runners
	run("play-server", "task.delay(3000, print)", 10, nil, "probe.luau", { keepAliveSeconds = 60, goesOn = goesOn, after = function(kept)
		pass(59)
		assert(#runners == before + 1, `{#runners - before} runners within the time`)
		pass(2)
		assert(#runners == before, `{#runners - before} runners after it`)
		local told = {}
		kept.news.hand(function(news)
			told = news
			return true
		end)
		assert(#told == (if goesOn then 1 else 0), `{#told} notes`)
		assert(not goesOn or told[1].message == "probe.luau" and told[1].by == "ann", serde.encode("json", told))
	end })
end
print("Luau runs last as long as their limit and keep their output")
