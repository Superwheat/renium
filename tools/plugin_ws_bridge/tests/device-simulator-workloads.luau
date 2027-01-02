local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector2 = roblox.Vector2
local now = 0
local waiting = {}
local mainThread = coroutine.running()

local function resume(thread, ...)
	local ok, message = coroutine.resume(thread, ...)
	assert(ok, message)
end

local function advance(seconds)
	local finish = now + seconds
	while now < finish do
		now += 0.05
		local threads = waiting
		waiting = {}
		for _, thread in threads do
			resume(thread)
		end
	end
end

local function waitFrame()
	if coroutine.running() == mainThread then
		advance(0.05)
	else
		table.insert(waiting, coroutine.running())
		coroutine.yield()
	end
end

local spawned = {}
local taskLibrary = {
	spawn = function(callback, ...)
		local thread = coroutine.create(callback)
		table.insert(spawned, thread)
		resume(thread, ...)
		return thread
	end,
	defer = function(callback, ...)
		return resume(coroutine.create(callback), ...)
	end,
	wait = function(seconds)
		local finish = now + (seconds or 0)
		repeat
			waitFrame()
		until now >= finish
		return seconds
	end,
	delay = function() end,
	cancel = function() end,
}

local function enumItems(name, items)
	local enum = {}
	local list = {}
	for _, item in items do
		list[#list + 1] = setmetatable({ Name = item }, {
			__tostring = function()
				return `Enum.{name}.{item}`
			end,
		})
		enum[item] = list[#list]
	end
	enum.GetEnumItems = function()
		return list
	end
	return enum
end
local ScreenOrientation =
	enumItems("ScreenOrientation", { "LandscapeLeft", "LandscapeRight", "LandscapeSensor", "Portrait", "Sensor" })
local ScalingMode =
	enumItems("DeviceSimulatorScalingMode", { "ScaleToPhysicalSize", "ActualResolution", "FitToWindow" })

local deviceIds = {}
local catalog = {}
for _, entry in
	{
		{ "custom_1", "My Phone", 667, 375, "Phone", true },
		{ "iphone_6_Plus", "iPhone 6 Plus", 736, 414, "Phone" },
		{ "iphone_7", "iPhone 7", 667, 375, "Phone" },
		{ "iphone_11", "iPhone 11", 896, 414, "Phone" },
		{ "iphone_16", "iPhone 16", 852, 393, "Phone" },
		{ "iphone_16_pro", "iPhone 16 Pro", 874, 402, "Phone" },
		{ "samsung_galaxy_a06", "Samsung Galaxy A06", 800, 360, "Phone" },
		{ "samsung_galaxy_a16", "Samsung Galaxy A16", 780, 360, "Phone" },
		{ "samsung_galaxy_s22_ultra", "Samsung Galaxy S22 Ultra", 772, 360, "Phone" },
		{ "ipad_10th", "iPad 10th Generation", 1180, 820, "Tablet" },
		{ "ipad_air_5th", "iPad Air 5th Generation", 1180, 820, "Tablet" },
		{ "samsung_galaxy_tab_a9", "Samsung Galaxy Tab A9", 1340, 800, "Tablet" },
		{ "samsung_galaxy_tab_a9+", "Samsung Galaxy Tab A9+", 960, 600, "Tablet" },
		{ "xbox", "Xbox One", 1920, 1080, "Console" },
		{ "generic_handheld_720", "Generic Handheld 720", 1280, 720, "Console" },
		{ "hd_1080", "HD 1080", 1920, 1080, "Desktop" },
	}
do
	deviceIds[#deviceIds + 1] = entry[1]
	catalog[entry[1]] = { name = entry[2], width = entry[3], height = entry[4], form = entry[5], custom = entry[6] }
end

local playRunning = false
local finishPlay = nil
local startError = nil
local screenLock = "Sensor"
local joined = true
local authorized = true

-- The simulator belongs to the Studio process; every data model in it shows the same device.
local function newSimulator()
	return { device = "default", orientation = "LandscapeRight", scalingMode = "ScaleToPhysicalSize", density = 1 }
end
local simulator = newSimulator()
local widest = math.huge
local models = {}
local changedAt = 0

local function layout(role)
	if simulator.device == "default" then
		return Vector2.new(1759, 709)
	end
	local size = Vector2.new(math.floor(simulator.width * 0.86), math.floor(simulator.height * 0.95))
	local portrait = simulator.orientation == "Portrait"
	if role == "play-client" and screenLock ~= "Sensor" then
		portrait = screenLock == "Portrait"
	end
	local form = catalog[simulator.device].form
	return if portrait and (form == "Phone" or form == "Tablet") then Vector2.new(size.Y, size.X) else size
end

local function viewport(model)
	return if now >= changedAt + 0.5 then layout(model.role) else model.shown
end

local levels = {}
for value = 0, 21 do
	levels[value] = { Value = value }
end
local renderSettings = { QualityLevel = levels[0], EditQualityLevel = levels[0] }
local levelFound, levelNoted, levelKept = nil, nil, nil
local function change(values)
	levelFound = levelFound or renderSettings.QualityLevel.Value
	renderSettings.QualityLevel = levelNoted or renderSettings.QualityLevel
	for _, model in models do
		model.shown = viewport(model)
	end
	changedAt = now
	for key, value in values do
		simulator[key] = value
	end
end

local simulatorService = {
	GetDeviceAsync = function()
		return simulator.device
	end,
	GetDeviceListAsync = function()
		return deviceIds
	end,
	GetDeviceInfoAsync = function(_, id)
		waitFrame()
		local device = catalog[id]
		return {
			DeviceId = id,
			Name = device.name,
			Width = device.width,
			Height = device.height,
			DeviceForm = `Enum.DeviceForm.{device.form}`,
			IsCustom = device.custom,
			PixelDensity = 400,
		}
	end,
	GetResolutionAsync = function()
		return Vector2.new(simulator.width, simulator.height)
	end,
	GetOrientationAsync = function()
		return ScreenOrientation[simulator.orientation]
	end,
	GetScalingModeAsync = function()
		return ScalingMode[simulator.scalingMode]
	end,
	GetPixelDensityAsync = function()
		return simulator.density
	end,
	-- Studio keeps the level of the last device it showed for the next one.
	SetDeviceAsync = function(_, id)
		if simulator.device == "default" and levelKept then
			renderSettings.QualityLevel, renderSettings.EditQualityLevel = levelKept, levelKept
		end
		change({ device = id, width = catalog[id].width, height = catalog[id].height, density = 400 })
	end,
	SetOrientationAsync = function(_, value)
		local form = simulator.device ~= "default" and catalog[simulator.device].form
		assert(form == "Phone" or form == "Tablet", "Orientation can only be set on phones and tablets")
		change({ orientation = value.Name })
	end,
	SetScalingModeAsync = function(_, value)
		change({ scalingMode = value.Name })
	end,
	SetResolutionAsync = function(_, width, height)
		if width <= widest then
			change({ width = width, height = height })
		end
	end,
	SetPixelDensityAsync = function(_, value)
		change({ density = value })
	end,
	StopSimulationAsync = function()
		if simulator.device ~= "default" then
			levelKept = renderSettings.QualityLevel
		end
		change({ device = "default" })
	end,
}

local lentMark, savedLevel, lagged = nil, 0, false
local function quality(frames)
	return luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRenderQuality.module.luau"), {
		environment = { task = taskLibrary, os = { clock = function()
			return now
		end } },
	})().create(function()
		return renderSettings
	end, function()
		return { SavedQualityLevel = { Value = savedLevel } }
	end, levels, frames, {
		read = function()
			return lentMark
		end,
		write = function(value)
			lentMark = value
		end,
		inTest = function()
			return frames ~= nil or playRunning
		end,
	})
end

local function dataModel(role)
	local isEdit = role == "edit"
	local model = { role = role, calls = {}, fault = {}, shown = Vector2.new(1759, 709) }
	table.insert(models, model)
	local deviceService = setmetatable({}, {
		__index = function(_, name)
			return function(...)
				model.calls[#model.calls + 1] = name
				if model.fault.stall == name then
					coroutine.yield()
				elseif model.fault.freeze == name then
					now += 8
				elseif model.fault.fail == name then
					model.fault.fail = nil
					error(`{name} failed`, 0)
				end
				if string.find(name, "^S") then
					assert(not (isEdit and playRunning), "Edit cannot change the device while a test runs")
				end
				return simulatorService[name](...)
			end
		end,
	})
	local gui = setmetatable({}, {
		__index = function()
			return ScreenOrientation[screenLock]
		end,
	})
	local services = {
		StudioDeviceSimulatorService = deviceService,
		StarterGui = gui,
		Players = setmetatable({}, {
			__index = function()
				return if joined
					then {
						FindFirstChildOfClass = function()
							return gui
						end,
					}
					else nil
			end,
		}),
		RunService = {
			Heartbeat = { Wait = waitFrame },
			RunState = "Stopped",
			IsEdit = function()
				return isEdit
			end,
			IsRunning = function()
				return not isEdit
			end,
			IsRunMode = function() end,
		},
		UserInputService = {
			TouchEnabled = true,
			KeyboardEnabled = false,
			MouseEnabled = false,
			GamepadEnabled = false,
			PreferredInput = "Enum.PreferredInput.Touch",
		},
		HttpService = {
			GenerateGUID = function()
				return "guid"
			end,
		},
		LogService = {
			MessageOut = { Connect = function() end },
			GetLogHistory = function()
				return {}
			end,
		},
		TestService = {},
		StudioTestService = setmetatable({
			ExecutePlayModeAsync = function()
				if startError then
					error(startError, 0)
				end
				playRunning = true
				finishPlay = coroutine.running()
				coroutine.yield()
			end,
			ExecuteMultiplayerTestAsync = function()
				playRunning = true
				finishPlay = coroutine.running()
				coroutine.yield()
			end,
		}, {
			__index = function()
				return not playRunning
			end,
		}),
	}
	local codec = {}
	local RuntimeApi = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), {
		environment = {
			game = {
				Name = "Test",
				GetService = function(_, name)
					return assert(services[name], name)
				end,
				FindService = function(_, name)
					return if name == "PlayerEmulatorService" then { PlayerEmulationEnabled = true, EmulatedCountryCode = "DE" } else nil
				end,
			},
			workspace = {
				CurrentCamera = setmetatable({}, {
					__index = function()
						return viewport(model)
					end,
				}),
			},
			Enum = {
				RunState = { Stopped = "Stopped" },
				ScreenOrientation = ScreenOrientation,
				DeviceSimulatorScalingMode = ScalingMode,
			},
			Vector2 = Vector2,
			os = {
				clock = function()
					return now
				end,
				time = os.time,
			},
			script = { Parent = { BridgeValueCodec = codec, BridgeNews = require("./bridge-news")(), BridgeRun = { encode = function(value) return value end } } },
			task = taskLibrary,
			require = function(module) return module end,
		},
	})()
	model.api = RuntimeApi.create({}, {
		runtimeId = role,
		bridgeRole = role,
		changedAt = function() end,
		ownEdit = function() end,
		networkSimulation = {
			restore = function() end,
			isActive = function()
				return lagged
			end,
		},
		renderQuality = quality(),
		keepFront = function() return function() end end,
		assertRequestLeaseActive = function()
			assert(authorized, "cancelled lease")
		end,
		assertSessionOwnership = function() end,
	})
	return model
end

local edit = dataModel("edit")
local client = dataModel("play-client")

local function device(model, params)
	local result = model.api.deviceSimulator(params)
	assert(result.ok, result.error)
	return result
end

local function refused(model, params, expected)
	local result = model.api.deviceSimulator(params)
	assert(not result.ok and string.find(result.error, expected, 1, true), `expected '{expected}', got {result.error}`)
end

local function same(actual, expected, label)
	assert(actual == expected, `{label}: expected {expected}, got {actual}`)
end

local function screen(result)
	return `{result.viewport.width}x{result.viewport.height} {result.orientation}`
end

local function endPlay()
	playRunning = false
	resume(finishPlay)
end

local function own(params)
	params.action, params.orientation = "set", "portrait"
	device(edit, params)
end

local function startPlay()
	advance(3)
	local started = edit.api.startStopPlay({ start = true, launchNonce = "launch" })
	assert(started.ok, started.error)
	advance(0.2)
	return edit.api.startStopPlay({})
end

local function switch(name, orientation)
	device(edit, { action = "session" })
	local result = device(client, { action = "set", device = name, orientation = orientation })
	device(edit, { action = "session", current = result.configuration })
	return result
end

local function stopPlay()
	local stopping = edit.api.startStopPlay({ stop = true, waitForStopped = false, launchNonce = "launch" })
	assert(stopping.ok, stopping.error)
	endPlay()
	advance(0.2)
	return edit.api.startStopPlay({})
end

own({ device = "iPhone 7", pixelDensity = 326 })
same(startPlay().sessionDevice, nil, "a session that changed no device")
refused(edit, { action = "set", device = "iPhone 16 Pro" }, "rbx cs")
local captured = device(edit, { action = "capture-status" })
assert(captured.simulating and captured.playRunning, "a capture during Play knows Studio's own device")

local switchedFrom = now
local switched = switch("iPhone 16 Pro", "landscape")
assert(switched.playRunning and switched.device.name == "iPhone 16 Pro" and switched.device.form == "Phone")
assert(now - switchedFrom < 1.2, "the devices are looked up together")
same(screen(switched), "751x381 LandscapeRight", "the screen the running client ended up with")
assert(switched.inputCapabilities.touch and switched.inputCapabilities.preferred == "Touch")
same(screen(switch("iPhone 16")), "732x373 LandscapeRight", "a device whose screen nearly fits the previous one")
same(screen(switch("iPhone 16", "portrait")), "373x732 Portrait", "a turn")
same(screen(device(client, { action = "status" })), "373x732 Portrait", "status")

local desktop = switch("HD 1080", "portrait")
same(screen(desktop), "1651x1026 Landscape", "a desktop")
same(desktop.deviceNote, "HD 1080 does not rotate", "an orientation for a desktop")
same(simulator.orientation, "Portrait", "the orientation phones keep")
local large = { action = "set", device = "hd_1080", width = 3840, height = 2160 }
same(device(client, large).deviceNote, nil, "a size that is shown")
widest = 3300
same(device(client, large).deviceNote, "Studio shows 1651x1026 instead of 3840x2160", "a size that Studio does not show")
widest = math.huge

screenLock = "LandscapeSensor"
local locked = switch("Samsung Galaxy A06", "portrait")
same(screen(locked), "688x342 Landscape", "a game that locks the screen")
assert(
	string.find(locked.orientationNote, "locks the screen to landscape (StarterGui.ScreenOrientation is LandscapeSensor)", 1, true),
	locked.orientationNote
)
local started = now
same(screen(switch("Samsung Galaxy A06", "landscape")), "688x342 LandscapeRight", "a turn the lock already shows")
assert(now - started < 0.8, "a turn that changes nothing does not wait for a change")
screenLock = "Sensor"
same(switch("iPhone 7", "portrait").orientationNote, nil, "an orientation the game shows")

for _, case in
	{
		{ "iPhone SE", "iPhone 7", "This Studio has no iPhone SE (667x375); iPhone 7 (667x375) has the closest screen" },
		{ "iPhone 6", "iPhone 7", "This Studio has no iPhone 6 (667x375); iPhone 7 (667x375) has the closest screen" },
		{ "Galaxy S24", "Samsung Galaxy A16", "This Studio has no Galaxy S24 (780x360); Samsung Galaxy A16 (780x360) has the closest screen" },
		{ "Samsung Galaxy S22", "Samsung Galaxy A16", "This Studio has no Samsung Galaxy S22 (780x360); Samsung Galaxy A16 (780x360) has the closest screen" },
		{ "Steam Deck", "Generic Handheld 720", "This Studio has no Steam Deck (1280x800); Generic Handheld 720 (1280x720) has the closest screen" },
		{ "Galaxy Tab A9", "Samsung Galaxy Tab A9" },
		{ "Galaxy Tab A9+", "Samsung Galaxy Tab A9+" },
		{ "S22 Ultra", "Samsung Galaxy S22 Ultra" },
		{ "iPad Air", "iPad Air 5th Generation" },
		{ "iphone_6_Plus", "iPhone 6 Plus" },
	}
do
	local found = device(client, { action = "set", device = case[1] })
	same(found.device.name, case[2], case[1])
	same(found.deviceNote, case[3], case[1])
end
refused(client, { action = "set", device = "iPhone 99" }, "this Studio has iPhone 6 Plus, iPhone 7, iPhone 11, iPhone 16, iPhone 16 Pro; `rbx dev list`")
refused(client, { action = "set", device = "iPhone 1" }, "ambiguous")
refused(client, { action = "set", device = "iPhone 7", orientation = "sideways" }, "Unknown orientation 'sideways'")

switch("Samsung Galaxy A06", "portrait")
client.fault.fail = "SetPixelDensityAsync"
refused(client, { action = "set", device = "iPhone 7", pixelDensity = 2 }, "SetPixelDensityAsync failed")
assert(simulator.device == "samsung_galaxy_a06" and simulator.orientation == "Portrait")
same(edit.api.startStopPlay({}).sessionDevice.device, "samsung_galaxy_a06", "the device a restart keeps")

local off = device(client, { action = "stop" })
device(edit, { action = "session", current = off.configuration })
assert(not off.simulating and not off.alreadyStopped)
same(off.viewport.width, 1759, "the screen without a device")
assert(not device(edit, { action = "capture-status" }).simulating)
assert(device(client, { action = "stop" }).alreadyStopped)

local function ownDeviceIsBack(label)
	assert(simulator.device == "iphone_7" and simulator.orientation == "Portrait" and simulator.density == 326, label)
end

local stopped = stopPlay()
assert(not stopped.running and not stopped.executing, "a stop does not wait for the device")
device(edit, { action = "restore" })
ownDeviceIsBack("the daemon puts Studio's own device back after the stop")
same(edit.api.startStopPlay({}).sessionDevice, nil, "nothing left to restore")

device(edit, { action = "set", device = "iPad 10th Generation", orientation = "landscape", session = true })
same(startPlay().sessionDevice.device, "ipad_10th", "the device a session started with")
switch("iPhone 16 Pro")
client.fault.stall = "SetScalingModeAsync"
device(edit, { action = "session" })
assert(client.api.deviceSimulator({ action = "set", device = "iPhone 11", scalingMode = "fit" }).timedOut)
client.fault.stall = nil
endPlay()
advance(1)
same(simulator.device, "iphone_11", "the closing test keeps its device")
advance(1.5)
ownDeviceIsBack("a test ended in Studio gets Studio's own device back, also after a change that timed out")

startError = "Studio refused the test"
device(edit, { action = "set", device = "iPhone 16 Pro", session = true })
assert(startPlay().restoringDevice, "the next start waits for the device")
advance(3)
ownDeviceIsBack("a start that failed")
assert(not edit.api.startStopPlay({}).restoringDevice)

device(edit, { action = "set", device = "iPhone 16 Pro", session = true })
startPlay()
edit.fault.stall = "SetDeviceAsync"
advance(3)
assert(edit.api.startStopPlay({}).restoringDevice, "a start during the restore would lose the device")
advance(5)
assert(not edit.api.startStopPlay({}).restoringDevice, "a restore Studio never answers does not block the next start")
edit.fault.stall = nil
startError = nil
own({ device = "iPhone 7", pixelDensity = 326 })

edit.fault.fail = "SetDeviceAsync"
refused(edit, { action = "set", device = "iPhone 16 Pro", session = true }, "SetDeviceAsync failed")
same(edit.api.startStopPlay({}).sessionDevice, nil, "a launch device that was refused")
edit.fault.stall = "SetScalingModeAsync"
assert(edit.api.deviceSimulator({ action = "set", device = "iPhone 11", scalingMode = "fit", session = true }).timedOut)
edit.fault.stall = nil
device(edit, { action = "restore" })
ownDeviceIsBack("a launch device that timed out")

startPlay()
switch("iPhone 16 Pro")
authorized = false
edit.api.cleanup()
endPlay()
advance(3)
ownDeviceIsBack("a test that ended after the connection did")
authorized = true

playRunning = true
refused(edit, { action = "session" }, "Renium did not start this Play session")
refused(edit, { action = "session", launchNonce = "somebody's" }, "Renium did not start this Play session")
lentMark, renderSettings.QualityLevel = nil, levels[4]
local seen = client.api.enlarge({}, { 3840, 2160 })
same(simulator.device, "iphone_7", "a phone that is recorded in a size of its own")
seen.quality = quality().handle({ action = "set", values = { play = 21 } })
device(edit, { action = "session", restore = seen })
playRunning = false
levelFound, levelNoted = nil, levels[0]
advance(3)
levelNoted = nil
ownDeviceIsBack("a Play somebody else ended while it was recorded")
same(renderSettings.QualityLevel.Value, 4, "its graphics level")
same(levelFound, 4, "the level that Studio finds as its simulator ends")

-- What the daemon does with Studio's bar once a device is off.
local function closeBar()
	if device(edit, { action = "capture-status" }).keepsBar then
		return false
	end
	renderSettings.EditQualityLevel, renderSettings.QualityLevel, savedLevel = levels[0], levels[0], 0
	device(edit, { action = "capture-status", closed = true })
	return true
end

do
	local function hasLevels(moment)
		same(`{renderSettings.EditQualityLevel.Value} {renderSettings.QualityLevel.Value}`, "12 9", moment)
	end
	device(edit, { action = "stop" })
	renderSettings.EditQualityLevel, renderSettings.QualityLevel = levels[12], levels[9]
	device(edit, { action = "set", device = "iPhone 11" })
	hasLevels("the levels on a device")
	device(edit, { action = "stop" })
	assert(not closeBar(), "a bar that shows a level set by hand")
	hasLevels("the levels after `rbx dev stop`")
	levelKept = levels[3]
	device(edit, { action = "set", device = "iPhone 11" })
	hasLevels("the levels where Studio kept others for its devices")
	device(edit, { action = "stop" })
	device(edit, { action = "set", device = "iPhone 11", session = true })
	startPlay()
	stopPlay()
	device(edit, { action = "restore" })
	closeBar()
	hasLevels("the levels after a Play on a device")
	local undo = {}
	edit.api.enlarge(undo, { 1920, 1080 })
	undo[1]()
	closeBar()
	hasLevels("the levels after a picture in a size of its own")
	renderSettings.EditQualityLevel, renderSettings.QualityLevel = levels[0], levels[0]
	own({ device = "iPhone 7", pixelDensity = 326 })
end

-- Studio's own look at the level, twice a second or more rarely.
do
	local steps = { 1, 1, 2, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10 }
	local looking, noted, pause = true, 0, 0.5
	taskLibrary.spawn(function()
		while looking do
			taskLibrary.wait(pause)
			local level = renderSettings.QualityLevel.Value
			local step = steps[level] or 0
			if step == savedLevel then
				renderSettings.QualityLevel = levels[noted]
			else
				savedLevel, noted = step, level
			end
		end
	end)
	local graphics = quality()
	for _, level in { 9, 8, 20, 21, 3, 4 } do
		same(graphics.handle({ action = "set", values = { play = level } }).settings.play, level, "the level at once")
		advance(1.1)
		same(renderSettings.QualityLevel.Value, level, "a level that comes from the one beside it")
	end
	pause = 6
	advance(1.1)
	graphics.handle({ action = "set", values = { play = 5 } })
	advance(4)
	same(graphics.handle({}).settings.play, 5, "the level that Studio has not looked at for long")
	advance(14)
	same(renderSettings.QualityLevel.Value, 5, "that level after Studio's look")
	pause = 0.5
	advance(6)
	graphics.handle({ action = "set", values = { play = 12 } })
	graphics.arrive()
	same(savedLevel, 6, "what a test that starts right after `rbx gfx` takes over")
	graphics.handle({ action = "set", values = { play = 4 } })
	graphics.arrive()
	same(renderSettings.QualityLevel.Value, 4, "the level of a test that starts right after `rbx gfx`")
	advance(1.1)
	graphics = quality()
	graphics.handle({ action = "set", values = { play = 5 } })
	advance(1.1)
	graphics.handle({ action = "restore" })
	advance(1.1)
	same(renderSettings.QualityLevel.Value, 4, "the level that `rbx gfx restore` brings back")

	graphics, lentMark = quality(), nil
	same(graphics.told(), nil, "a level that nobody set through Renium")
	graphics.handle({ action = "set", values = { play = 9 } })
	advance(1.1)
	local told = graphics.told()
	assert(string.find(told, "Play draws at level 9 of 21 since `rbx gfx` set it, 4 before", 1, true), told)
	playRunning = true
	same(graphics.told(), nil, "whose level it is while a test runs")
	graphics.handle({ action = "set", values = { play = 3, edit = 2 } })
	advance(1.1)
	graphics.handle({ action = "set", values = { play = 5 } })
	advance(1.1)
	graphics.comeBack()
	same(renderSettings.QualityLevel.Value, 5, "a level set in Edit while the test runs")
	playRunning = false
	graphics.comeBack()
	advance(1.1)
	same(renderSettings.QualityLevel.Value, 9, "the level after a test in which Edit was given another")
	same(renderSettings.EditQualityLevel.Value, 0, "the level of Edit after that test")
	graphics.handle({ action = "restore" })
	advance(1.1)
	same(renderSettings.QualityLevel.Value, 4, "the level from before all of it")
	same(graphics.told(), nil, "a level that was put back")

	savedLevel, noted, renderSettings.QualityLevel = 0, 0, levels[0]
	graphics, playRunning = quality(), true
	graphics.handle({ action = "set", values = { play = 5 } })
	advance(1.1)
	playRunning = false
	graphics.comeBack()
	same(renderSettings.QualityLevel.Value, 0, "automatic graphics after a test in which Edit was given a level")
	assert(graphics.isLeft(), "what Studio saved of it ends with a simulated device")
	same(graphics.told(), nil, "automatic graphics that Studio has not ended yet")
	local function isTold(moment)
		told = graphics.told()
		assert(told and string.find(told, "Play draws at level 5 of 21, which Studio saved during a test", 1, true), `{moment}: {told}`)
		assert(graphics.handle({ action = "restore" }).left, moment)
	end
	renderSettings.QualityLevel = levels[5]
	isTold("the level that Studio goes back to")
	graphics.forgetLeft()
	renderSettings.QualityLevel = levels[5]
	isTold("the same where no simulated device could end it")
	savedLevel, renderSettings.QualityLevel = 0, levels[0]
	same(graphics.told(), nil, "the level once it is automatic")
	lentMark = nil
	looking = false
	advance(0.6)
	savedLevel, renderSettings.QualityLevel = 0, levels[0]
end

do
	local function frames()
		local job
		return { Connect = function(_, run)
			job = run
			return { Disconnect = function()
				job = nil
			end }
		end }, function()
			return job and job()
		end
	end
	local before, begin = frames()
	local after, over = frames()
	local undo = {}
	renderSettings.QualityLevel = levels[0]
	local player = quality({ before = before, after = after })
	local lent = player.whileDrawn(undo, 21)
	begin()
	same(renderSettings.QualityLevel.Value, 21, "the level of a frame that is drawn")
	over()
	same(renderSettings.QualityLevel.Value, 0, "the level between two frames, where Studio would keep another one")
	begin()
	quality().putBack(table.clone(lent))
	same(renderSettings.QualityLevel.Value, 0, "the level after a Play that ended with a frame")
	begin()
	undo[1]()
	begin()
	same(renderSettings.QualityLevel.Value, 0, "the level after the picture")

	local function levelAt(moment)
		moment()
		return renderSettings.QualityLevel.Value
	end
	player.handle({ action = "set", values = { play = 5 } })
	same(player.handle({}).settings.play, 5, "the level that `rbx gfx 5 -p 1` tells")
	same(levelAt(begin), 5, "the level of a frame after it")
	same(levelAt(over), 0, "the level between two frames after it")
	local film = player.handle({ action = "set", values = { play = 21 } })
	same(levelAt(begin), 21, "the level of a film after it")
	over()
	player.putBack(film)
	same(levelAt(begin), 5, "the level after that film")
	player.handle({ action = "restore" })
	same(renderSettings.QualityLevel.Value, 0, "the level after `rbx gfx restore`")
	begin()
	same(renderSettings.QualityLevel.Value, 0, "the level of a frame after `rbx gfx restore`")
	renderSettings.QualityLevel = levels[3]
	before, begin = frames()
	player = quality({ before = before, after = after })
	lentMark = nil
	player.handle({ action = "set", values = { play = 7 } })
	same(renderSettings.QualityLevel.Value, 3, "a level that Studio keeps itself, between two frames")
	same(levelAt(begin), 7, "a level of a test over that one")
	assert(player.isManual() and not player.isLeft(), "Studio's own level is one set by hand")
	over()
	undo = {}
	same(player.whileDrawn(undo, 21).before.play, 3, "the level that Studio has after a film cut short")
	same(levelAt(begin), 21, "the level of a film over both")
	undo[1]()
	same(levelAt(over), 3, "the level between two frames after that film")
	same(levelAt(begin), 7, "the level of the test after that film")
	over()
	renderSettings.QualityLevel = levels[12]
	same(levelAt(begin), 7, "the level of the test after somebody set Studio's")
	same(levelAt(over), 12, "the level that somebody set")
	begin()
	player.handle({ action = "restore" })
	same(renderSettings.QualityLevel.Value, 12, "somebody's level after `rbx gfx restore`")
	renderSettings.QualityLevel = levels[3]
	same(levelAt(begin), 3, "a level that somebody sets after that")
	player.handle({ action = "set", values = { play = 4 } })
	begin()
	renderSettings.QualityLevel = levels[4]
	same(levelAt(over), 3, "the level between two frames where Studio saw the one beside it")
	renderSettings.QualityLevel = levels[4]
	begin()
	same(levelAt(over), 3, "the level between two frames where Studio kept the one beside it")
	savedLevel = 2
	playRunning = true
	local studio = quality()
	same(studio.handle({}).settings.play, 3, "Studio's own level, asked in Edit while a test has another")
	studio.handle({ action = "set", values = { play = 4 } })
	advance(0.4)
	begin()
	same(levelAt(over), 4, "Studio's own level, set in Edit while a test has another beside it")
	studio.handle({ action = "set", values = { play = 3 } })
	begin()
	studio.comeBack()
	same(levelAt(over), 3, "Studio's own level while the test still runs")
	playRunning = false
	studio.comeBack()
	same(studio.handle({}).settings.play, 3, "the level that Studio has after the test")
	advance(0.4)
	begin()
	over()
	player.restore(true)
	advance(0.4)
	same(renderSettings.QualityLevel.Value, 15, "the step before that level, written over by the client that ends")
	savedLevel = 7
	advance(0.4)
	same(renderSettings.QualityLevel.Value, 3, "that level once Studio has saved another step")
	savedLevel = 2
	studio.handle({ action = "set", values = { play = 4 } })
	studio.restore(true)
	same(renderSettings.QualityLevel.Value, 3, "the level of a Studio that closes before it saw another step")
	lentMark, renderSettings.QualityLevel = nil, levels[12]
	player = quality({ before = before, after = after })
	player.handle({ action = "set", values = { play = 3 } })
	same(levelAt(begin), 3, "the level of a test")
	over()
	lentMark = nil
	same(levelAt(begin), 12, "the level of a test that Edit has ended")
	same(player.handle({}).settings.play, 12, "the level it is told to have then")
	player.handle({ action = "set", values = { play = 3 } })
	same(levelAt(begin), 3, "the level that it is given again")
	over()
	lentMark = nil
	begin()
	renderSettings.QualityLevel = levels[3]
	savedLevel = 0
	player = quality({ before = before, after = after })
	player.expect()
	same(levelAt(begin), 3, "the level of a frame where somebody set it")
	renderSettings.QualityLevel = levels[0]
	player.expect()
	renderSettings.QualityLevel = levels[8]
	same(levelAt(begin), 0, "the level of a frame after Studio's bar brought back its own")

	local function restoring()
		return edit.api.startStopPlay({}).restoringDevice
	end
	device(edit, { action = "stop" })
	player.whileDrawn({}, 3)
	savedLevel, renderSettings.QualityLevel, renderSettings.EditQualityLevel = 2, levels[3], levels[12]
	assert(restoring(), "Studio kept a level that a test had lent")
	local calls = #edit.calls
	device(edit, { action = "restore" })
	assert(table.find(edit.calls, "SetDeviceAsync", calls + 1), "a simulated device ends such a level")
	assert(closeBar())
	same(renderSettings.QualityLevel.Value, 0, "the level of tests after that")
	same(renderSettings.EditQualityLevel.Value, 12, "the level of Edit after that")
	assert(not restoring())
	renderSettings.QualityLevel = levels[5]
	assert(not restoring(), "a level that somebody set by hand")
	calls = #edit.calls
	device(edit, { action = "restore" })
	assert(not table.find(edit.calls, "SetDeviceAsync", calls + 1), "no device without such a level")
	renderSettings.EditQualityLevel, renderSettings.QualityLevel = levels[0], levels[0]
	device(edit, { action = "set", device = "iPhone 11" })
	savedLevel, renderSettings.QualityLevel = 3, levels[7]
	device(edit, { action = "stop" })
	lagged = true
	assert(not closeBar(), "a bar that shows a network set by hand")
	assert(not restoring(), "a level left stays as long as the network needs the bar")
	lagged = false
	assert(closeBar(), "a level that came with the bar goes with it")
	same(renderSettings.QualityLevel.Value, 0, "the level once the bar is closed")

	savedLevel, renderSettings.QualityLevel = 10, levels[21]
	local automatic = quality()
	assert(automatic.handle({ action = "set", values = { play = 0, edit = 0 } }).left, "Studio goes back to a level that it saved")
	calls = #edit.calls
	device(edit, { action = "restore" })
	assert(table.find(edit.calls, "SetDeviceAsync", calls + 1) and closeBar(), "only a simulated device ends it")
	local now = automatic.handle({})
	same(`{now.settings.play} {now.settings.game}`, "0 0", "the level some time after `rbx gfx auto`")
	assert(not automatic.handle({ action = "set", values = { edit = 3 } }).left, "nothing is left to end")
	automatic.handle({ action = "restore" })
	savedLevel, renderSettings.QualityLevel = 10, levels[21]
	automatic = quality()
	assert(automatic.handle({ action = "set", values = { play = 0 } }).left)
	renderSettings.QualityLevel = levels[14]
	assert(not automatic.handle({ action = "restore" }).left, "a level that is wanted again is none to end")
	advance(0.4)
	savedLevel = 2
	advance(0.4)
	same(automatic.handle({}).settings.play, 21, "the level from before `rbx gfx auto`")
	savedLevel, renderSettings.QualityLevel = 0, levels[0]
	own({ device = "iPhone 7", pixelDensity = 326 })
end

do
	local ownSimulator = simulator
	local callsBefore = #edit.calls
	refused(edit, { action = "check", device = "iPhone 99" }, "Unknown device")
	device(edit, { action = "check", device = "HD 1080", orientation = "portrait" })
	for index = callsBefore + 1, #edit.calls do
		assert(string.find(edit.calls[index], "^Get"), `{edit.calls[index]} while only looking a device up`)
	end

	local started = edit.api.startStopPlay({ start = true, players = 2, launchNonce = "launch" })
	assert(started.ok, started.error)
	advance(0.2)
	same(edit.api.startStopPlay({}).mode, "multi", "a test with its own client processes")
	local noticed = playRunning
	playRunning = false
	assert(edit.api.isInTest() and not edit.api.isPlayModeRunning(), "a test that Edit itself does not notice")
	playRunning = noticed
	simulator, joined = newSimulator(), false
	local shown = switch("iPhone 16 Pro", "portrait")
	same(screen(shown), "381x751 Portrait", "a client whose player has not joined yet")
	joined = true
	same(edit.api.startStopPlay({}).sessionDevice.device, "iphone_16_pro", "the device a restart keeps")
	simulator = ownSimulator
	assert(device(edit, { action = "capture-status" }).simulating, "Edit still shows its own device")
	device(edit, { action = "session", current = { action = "stop" } })
	assert(device(edit, { action = "capture-status" }).simulating, "clients without a device leave Edit's alone")

	callsBefore = #edit.calls
	local ended = stopPlay()
	assert(not ended.restoringDevice and ended.sessionDevice == nil, "nothing to restore in Edit")
	same(ended.lastTest.mode, "multi", "a test that Studio may have ended for another place's")
	same(ended.lastTest.sessionDevice.action, "stop", "its device")
	refused(edit, { action = "session" }, "Renium did not start this Play session")
	device(edit, { action = "session", launchNonce = "launch", current = { action = "set", device = "iphone_7" } })
	same(edit.api.startStopPlay({}).lastTest.sessionDevice.device, "iphone_7", "the device it got since")
	advance(3)
	same(#edit.calls, callsBefore, "device calls in Edit after a test with its own client processes")
end

device(edit, { action = "set", device = "HD 1080" })
startPlay()
stopPlay()
advance(3)
same(simulator.device, "hd_1080", "a device set outside Play")

for _, case in
	{
		{ { action = "stop" }, { 3840, 2160 }, "hd_1080 3840x2160" },
		{ { action = "set", device = "HD 1080", scalingMode = "fit" }, { 2560, 1440 }, "hd_1080 2560x1440" },
		{ { action = "set", device = "iPhone 7", orientation = "portrait", scalingMode = "fit" }, { 1080, 1920 }, "iphone_7 1920x1080" },
	}
do
	device(edit, case[1])
	local before, undo = table.clone(simulator), {}
	local shown = edit.api.enlarge(undo, case[2])
	same(`{simulator.device} {simulator.width}x{simulator.height} {simulator.scalingMode}`, `{case[3]} ActualResolution`, "a view with a size of its own")
	same(shown.action, case[1].action, "what it showed before")
	undo[1]()
	for _, key in if before.device == "default" then { "device" } else { "device", "width", "height", "scalingMode", "orientation" } do
		same(simulator[key], before[key], `{key} after the recording`)
	end
end

local grouped = device(edit, { action = "list" })
assert(grouped.count == #deviceIds and table.concat(grouped.devices.Desktop, ",") == "HD 1080")
same(table.concat(grouped.devices.Console, ","), "Xbox One,Generic Handheld 720", "names grouped by form")
same(device(edit, { action = "list", details = true }).devices[3].nativeWidth, 667, "details")

local emulator = device(edit, { action = "status" }).playerEmulator
assert(emulator.prerollWritable == false and emulator.prerollReadable == false and emulator.next)
assert(emulator.settings.PlayerEmulationEnabled and emulator.settings.EmulatedCountryCode == "DE", "what Studio's Player Emulator is set to")

edit.fault.freeze = "SetDeviceAsync"
device(edit, { action = "set", device = "iPhone 16 Pro" })
same(simulator.device, "iphone_16_pro", "a device whose loading froze Studio for longer than the limit")
edit.fault.freeze = nil

for _, scenario in
	{
		{ "GetDeviceAsync", "status", 1.7 },
		{ "GetResolutionAsync", "status", 1.7 },
		{ "SetDeviceAsync", "set", 5.2 },
		{ "StopSimulationAsync", "stop", 5.2 },
	}
do
	edit.fault.stall = scenario[1]
	local began, before = now, #spawned
	local result = edit.api.deviceSimulator({ action = scenario[2], device = "iPhone 16 Pro", pixelDensity = 2 })
	assert(not result.ok and result.timedOut and now - began < scenario[3], `{scenario[1]}: {result.error}`)
	local expiredWorker = spawned[before + 1]
	edit.fault.stall = nil
	local recovered = device(edit, { action = "status", includeSettle = true })
	assert(recovered.simulating and recovered.settleSeconds == 0, "a timeout must allow the next request")
	local callsBefore = #edit.calls
	resume(expiredWorker)
	same(#edit.calls, callsBefore, "engine calls by a worker that timed out")
	same(coroutine.status(expiredWorker), "dead", "a worker that timed out")
end

edit.fault.stall = "GetDeviceInfoAsync"
local lister = #spawned + 1
refused(edit, { action = "list" }, "timed out after 1.5s")
edit.fault.stall = nil
advance(0.1)
same(coroutine.status(spawned[lister]), "dead", "a worker that waited for devices Studio never told it of")

edit.fault.stall = "GetDeviceAsync"
taskLibrary.spawn(function()
	waitFrame()
	authorized = false
end)
local cancelled = edit.api.deviceSimulator({ action = "status" })
assert(not cancelled.ok and not cancelled.timedOut and string.find(cancelled.error, "cancelled lease", 1, true))
local cancelledWorker = spawned[#spawned]
edit.fault.stall = nil
local callsAfterCancel = #edit.calls
resume(cancelledWorker)
same(#edit.calls, callsAfterCancel, "engine calls after the lease ended")
same(coroutine.status(cancelledWorker), "dead", "a cancelled worker")

authorized = true
taskLibrary.spawn(function()
	repeat waitFrame() until simulator.device == "iphone_11"
	taskLibrary.wait(0.3)
	authorized = false
end)
local workers = #spawned
refused(edit, { action = "set", device = "iPhone 11" }, "cancelled lease")
advance(0.1)
same(coroutine.status(spawned[workers + 1]), "dead", "a worker that waited for the screen when its lease ended")
authorized = true

-- The first capture waits for the seconds in which Studio still sets itself up,
-- unless a request has shown that it is past them.
for _, fault in { "none", "fail", "stall" } do
	local young = dataModel("edit")
	local waits = device(young, { action = "status", includeSettle = true }).settleSeconds
	assert(waits > 2 and waits < 4, waits)
	if fault ~= "none" then
		young.fault[fault] = "GetDeviceAsync"
		refused(young, { action = "status" }, if fault == "fail" then "GetDeviceAsync failed" else "timed out after 1.5s")
		young.fault[fault] = nil
		same(device(young, { action = "status", includeSettle = true }).settleSeconds, 0, `what is left of them after a {fault}`)
	end
end

authorized = true
simulator = newSimulator()
simulator.orientation = "Portrait"
screenLock = "LandscapeSensor"
local autoLandscape = device(edit, { action = "set", device = "Samsung Galaxy A06" })
same(screen(autoLandscape), "688x342 LandscapeRight", "omitted orientation aligns to locked landscape")
same(autoLandscape.orientationNote, nil, "aligned orientation has no note")
screenLock = "Sensor"

print("Devices switch inside a running test and Studio gets its own device back")
