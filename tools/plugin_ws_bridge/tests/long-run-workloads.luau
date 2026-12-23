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
		defer = spawn,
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
	Invoke = function(self, ...)
		while self.OnInvoke == nil do coroutine.yield(math.huge) end
		return self.OnInvoke(...)
	end,
}
function newInstance(className)
	local fields = { ClassName = className, Name = className, children = {} }
	local instance = setmetatable({}, {
		__index = function(_, key) return if fields[key] ~= nil then fields[key] else methods[key] end,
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

local function run(role, code, timeoutSeconds)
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
		script = { Parent = { BridgeValueCodec = codec, BridgeWatchdog = watchdog } },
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

	local KEEPING = "local log = {} __reniumKeep(function() return {log = log} end) for i = 1, 9 do task.wait(10) table.insert(log, i) %s end return log"
	local cut = run(role, string.format(KEEPING, ""), 35)
	assert(cut.timedOut and #cut.kept.log == 3, `{role}: a run stopped at its limit gives what it had read`)
	local broke = run(role, string.format(KEEPING, "if i == 2 then error('broke') end"), 60)
	assert(not broke.ok and #broke.kept.log == 2, `{role}: a run that failed gives what it had read`)
	local whole = run(role, string.format(KEEPING, ""), 200)
	assert(whole.ok and whole.kept == nil and #whole.results[1] == 9, `{role}: {whole.error}`)
end
local failed = run("play-server", "print('before') _G.logError('broke') task.wait(60)", 200)
assert(string.find(failed.error, "broke", 1, true) and #failed.output == 1, "a run ended by a logged error keeps its output")
assert(run("play-server", "syntax error", 1).timedOut, "a chunk that never starts still ends at its limit")
assert(#services.ServerScriptService.children == 0 and #playerScripts.children == 0, "a finished run removes its runner")
print("Luau runs last as long as their limit and keep their output")
