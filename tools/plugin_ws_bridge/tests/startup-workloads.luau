local fs = require("@lune/fs")
local luau = require("@lune/luau")
local serde = require("@lune/serde")

local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")

-- Stands for whatever the start asks Studio for and does not look at.
local anything
anything = setmetatable({}, {
	__index = function() return anything end,
	__newindex = function() end,
	__call = function() return anything end,
	__iter = function() return function() end end,
	__len = function() return 0 end,
	__tostring = function() return "anything" end,
	__concat = function() return "anything" end,
})

local function startedAfter(place)
	local now, disconnected, added = 0, 0, nil
	local game = {
		PlaceId = place.id,
		IsLoaded = function() return place.loadedAt ~= nil and now >= place.loadedAt end,
		GetService = function(_, name)
			return if name == "RunService" then { IsEdit = function() return place.edit end } else {}
		end,
		DescendantAdded = { Connect = function(_, callback)
			added = callback
			return { Disconnect = function() disconnected += 1 end }
		end },
	}
	local runtime = luau.load(source, { environment = {
		game = game,
		os = { clock = function() return now end },
		task = { wait = function(seconds)
			now += seconds
			assert(now < 600, "The start waits without end")
			if added and now <= (place.busyUntil or 0) then added() end
		end },
	} })()
	local ok, message = pcall(runtime.start, {})
	assert(not ok and string.find(message, "must run as a Studio plugin", 1, true), message)
	assert(disconnected == (if added then 1 else 0), "The start leaves its watch on the place behind")
	return now
end
for _, case in {
	{ "a place from a file", { edit = true, id = 0 }, 0, 0 },
	{ "a place that is loaded", { edit = true, id = 5, loadedAt = 0 }, 0, 0 },
	{ "the server of a test", { edit = false, id = 5, busyUntil = 100 }, 0, 0 },
	{ "a place that loads for a while", { edit = true, id = 5, loadedAt = 10, busyUntil = 100 }, 10, 10.25 },
	{ "a place that never says it is loaded", { edit = true, id = 5 }, 3, 3.5 },
	{ "one that goes on for a while and never says so", { edit = true, id = 5, busyUntil = 20 }, 23, 23.5 },
} do
	local after = startedAfter(case[2])
	assert(after >= case[3] and after <= case[4], `The plugin started {after} seconds into {case[1]}`)
end

-- The whole start, as far as it runs without Studio: it pauses between its
-- heavy steps and reads no class of the property list before one is asked for.
local database = serde.decode("json", fs.readFile("tools/vendor/rbx-dom/rbx_dom_lua/src/database.json"))
local read = {}
local classes = database.Classes
database.Classes = setmetatable({}, { __index = function(_, className)
	read[className] = true
	return classes[className]
end })
local steps = {}
local connected
local function tells(name, method)
	return setmetatable({
		create = function()
			return setmetatable({ [method] = function() table.insert(steps, `{name} {method}`) end }, getmetatable(anything))
		end,
	}, getmetatable(anything))
end
local modules = {
	BridgeRenderQuality = tells("graphics", "restore"),
	BridgeView = tells("view", "release"),
	BridgeParallel = setmetatable({
		allowLongRun = function() table.insert(steps, "long run") end,
		newWorkBudget = function(seconds)
			return function()
				if seconds == 1 then table.insert(steps, "pause") end
			end
		end,
	}, getmetatable(anything)),
	BridgeConnection = setmetatable({
		createRequestLeases = function()
			return setmetatable({ with = function(_, _, handler, params) return handler(params) end }, getmetatable(anything))
		end,
		create = function(options)
			table.insert(steps, "connection")
			connected = options
		end,
	}, getmetatable(anything)),
	BridgeStudioChanges = setmetatable({
		create = function()
			table.insert(steps, "changes")
			return anything
		end,
	}, getmetatable(anything)),
	RbxDom = setmetatable({ database = database }, getmetatable(anything)),
	BridgePropertySchema = require("../BridgePropertySchema.module"),
}
local function service(name)
	return setmetatable({
		ClassName = name,
		IsEdit = function() return true end,
		GenerateGUID = function() return "runtime" end,
	}, getmetatable(anything))
end
local runtime = luau.load(source, { environment = {
	game = setmetatable({
		ClassName = "DataModel",
		PlaceId = 0,
		GetService = function(_, name) return service(name) end,
	}, getmetatable(anything)),
	workspace = service("Workspace"),
	script = anything,
	settings = anything,
	version = function() return "0.1.2.3" end,
	typeof = type,
	Enum = anything,
	Instance = anything,
	Vector2 = anything,
	Vector3 = anything,
	CFrame = anything,
	Color3 = anything,
	ColorSequence = anything,
	ColorSequenceKeypoint = anything,
	NumberSequence = anything,
	NumberSequenceKeypoint = anything,
	NumberRange = anything,
	UDim = anything,
	UDim2 = anything,
	Rect = anything,
	Font = anything,
	BrickColor = anything,
	PhysicalProperties = anything,
	Axes = anything,
	Faces = anything,
	Ray = anything,
	Random = anything,
	DateTime = anything,
	task = { wait = function() end, delay = function() end, defer = function() end, spawn = function() end },
	require = function(child) return modules[child.name] or anything end,
} })()
runtime.start({
	plugin = anything,
	rootScript = { FindFirstChild = function(_, name)
		return { name = name, IsA = function() return true end }
	end },
})
assert(connected and connected.allowedMethods and connected.handleMethod, "The start ends without a connection")
-- What the queues and the answers that are kept know by name has someone who does it.
for _, list in { "bridgeExclusiveMethods", "bridgeSessionOwnedMethods", "bridgeReplayProtectedMethods", "methodsAfterDrag" } do
	for method in luau.load(`return {assert(source:match(`Config.{list} = (%b\{})`))}`)() do
		assert(connected.allowedMethods[method], `{list} names {method}, which nothing handles`)
	end
end
assert(
	table.concat(steps, ", ") == "long run, pause, changes, pause, pause, connection",
	"The start does not pause between its heavy steps: " .. table.concat(steps, ", ")
)
assert(connected.handleMethod("sendVirtualInput", {}) == anything, "keys and clicks go nowhere")
assert(require("../BridgeStudioApiSchema.module").AnimationPlayer[2][1] == "TimePosition", "A pull leaves out what Studio 0.751 added")

-- A view that ends may still draw, so the graphics level it was lent is given back first.
connected.handleMethod("cameraCapture", {})
table.clear(steps)
connected.requestShutdown(true)()
assert(table.concat(steps, ", ") == "graphics restore, view release", table.concat(steps, ", "))
table.clear(steps)
connected.requestShutdown(false)()
assert(table.concat(steps, ", ") == "view release", "A lost connection gives the graphics level back")
assert(next(read) == nil, `The start reads the property list of {next(read)}`)
