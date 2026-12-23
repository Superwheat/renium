local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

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

local function complete(callback)
	local result = nil
	taskFor(nil).spawn(function()
		result = callback()
	end)
	while result == nil do
		table.sort(waiting, function(left, right) return left.at < right.at end)
		local entry = table.remove(waiting, 1)
		now = math.max(now, entry.at)
		step(entry.thread, entry.owner)
	end
	table.clear(waiting)
	return result
end

local logged = {}
-- Work without a yield: the clock moves on while nothing else runs.
local function busy(seconds)
	now += seconds
end

local newInstance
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
	Invoke = function(self)
		while self.OnInvoke == nil do coroutine.yield(math.huge) end
		return self.OnInvoke()
	end,
	SetAttribute = function(self, name, value) self[`@{name}`] = value end,
	GetAttribute = function(self, name) return self[`@{name}`] end,
}
-- Stands for the module that finds the names a chunk does not declare.
local function findNames(wanted, ...)
	local values = table.pack(...)
	for index, name in wanted do
		if values[index] == nil and name ~= "missing" then values[index] = `found {name}` end
	end
	return "missing is nil", table.unpack(values, 1, #wanted)
end
local lastSource = nil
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
				lastSource = fields.Source
				local environment = {
					script = self,
					require = function() return findNames end,
					task = taskFor(self),
					os = { clock = function() return now end },
					Instance = { new = newInstance },
					_G = {
						busy = busy,
						logError = function(message)
							for _, handler in logged do
								handler(`{self.Name}:1: {message}`, "Enum.MessageType.MessageError")
							end
						end,
					},
				}
				local compiled, chunk = pcall(luau.load, fields.Source, { environment = environment })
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
	Players = { LocalPlayer = { FindFirstChildOfClass = function() return playerScripts end } },
	HttpService = { GenerateGUID = function() return "guid" end },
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
local codec = {
	decodeNumber = function(value) return value end,
	encodeNumber = function(value) return value end,
}

local function loadModule(name, environment)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = environment })()
end
local watchdog = loadModule("BridgeWatchdog", { os = { clock = function() return now end }, task = taskFor(nil) })

local function run(role, code, timeoutSeconds, names)
	services.RunService = {
		IsRunning = function() return role ~= "edit" end,
		IsServer = function() return role == "play-server" end,
	}
	local environments = {}
	local environment = {
		game = { GetService = function(_, name) return services[name] or anyService end },
		Enum = roblox.Enum,
		Instance = { new = newInstance },
		os = { clock = function() return now end, time = function() return 0 end },
		task = taskFor(nil),
		script = {
			Parent = {
				BridgeValueCodec = codec,
				BridgeWatchdog = watchdog,
				BridgePlayNames = { Clone = function() return newInstance("ModuleScript") end },
			},
		},
		require = function(module) return module end,
		getfenv = function() return { busy = busy } end,
		setfenv = function(chunk, chunkEnvironment) environments[chunk] = chunkEnvironment end,
		loadstring = function(source)
			local chunk
			chunk = function()
				return luau.load(source, { environment = environments[chunk] })()
			end
			return chunk
		end,
	}
	local api = loadModule("BridgeRuntimeApi", environment).create({}, {
		bridgeRole = role,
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
		})
	end)
	return result, now - started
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
local failed = run("play-server", "print('before') _G.logError('broke') task.wait(60)", 200)
assert(string.find(failed.error, "broke", 1, true) and #failed.output == 1, "a run ended by a logged error keeps its output")
assert(run("play-server", "syntax error", 1).timedOut, "a chunk that never starts still ends at its limit")
assert(#services.ServerScriptService.children == 0 and #playerScripts.children == 0, "a finished run removes its runner")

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
for role, parent in { ["play-server"] = services.ServerScriptService, ["play-client"] = playerScripts } do
	for _ = 1, 2 do
		local named = run(role, NAMED, 10, { "me", "missing", "state" })
		assert(named.ok and named.unnamed == "missing is nil", named.error)
		assert(named.results[1] == "found me" and named.results[2] == "own", `{role}: the chunk's own local wins`)
		assert(named.results[3]._type == "Nil" and named.results[4] == true, `{role}: a name that exists stays`)
	end
	assert(#parent.children == 1, `{role}: one module serves every chunk`)
	local broken = run(role, "\nlocal who = me\nerror('broke at ' .. who)", 10, { "me" })
	local line = tonumber(string.match(broken.error, ":(%d+): broke at found me"))
	assert(line and line - broken.runnerOffset == 3, `{role}: {broken.error}`)
	run(role, "return 1", 10)
	assert(string.find(lastSource, "require", 1, true) == nil, `{role}: a chunk without such names is sent as it is`)
end
print("Luau runs last as long as their limit and keep their output")
