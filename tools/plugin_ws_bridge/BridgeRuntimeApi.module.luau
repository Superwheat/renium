local BridgeRuntimeApi = {}
local BridgeValueCodec = require(script.Parent.BridgeValueCodec)
local BridgeRun = require(script.Parent.BridgeRun)
local BridgeGaze = require(script.Parent.BridgeGaze)
local BridgeNews = require(script.Parent.BridgeNews)
local BridgePace = require(script.Parent.BridgePace)
local BridgeParallel = require(script.Parent.BridgeParallel)
local BridgeWatchdog = if type(script.Parent) == "table"
	then (if script.Parent.BridgeWatchdog ~= nil then require(script.Parent.BridgeWatchdog) else nil)
	else (if script.Parent and script.Parent:FindFirstChild("BridgeWatchdog")
		then require(script.Parent.BridgeWatchdog)
		else nil)

local STUDIO_HISTORY_LINES = 512
local CONSOLE_BUFFER_LIMIT = 1000
local CONSOLE_MESSAGE_BYTE_LIMIT = 256 * 1024
local STACK_FRAMES = 4
local CLIENT_RUNNER_NAME = "__ReniumClientRunner"
local SERVER_RUNNER_NAME = "__ReniumServerRunner"
local RUN_MODULES_NAME = "__Renium"
local MOUSE_PROBE_NAME = "__ReniumMouseProbe"
local KEY_OBSERVE_SECONDS = 0.5
local DRAG_MIN_MOVES = 4
local MOST_TOUCH_MOVE_SECONDS = 10
local RELEASE_OBSERVE_FRAMES = 6
local POINTER_OBSERVE_SECONDS = 0.25
local COVER_DEPTH_STUDS = 0.05
local MOUSE_RAY_STUDS = 10000
local MOUSE_HOLD_STEP = "ReniumMouseHold"
local MENU_WAY = "`inp dismiss` closes it"
local AIM_GRID = 8
local LOOK_SECONDS = 1.5
local OVER_THE_HEAD = 0.18
local MOUSE_BUTTON_NAMES = { MouseButton1 = "left", MouseButton2 = "right", MouseButton3 = "middle" }
-- The dismissing labels that acknowledge instead of declining.
local CORE_GUI_ACKNOWLEDGE_LABELS = { "ok", "okay", "got it", "done" }
-- Labels of the buttons that close a Roblox prompt without accepting it,
-- most preferred first.
local CORE_GUI_DISMISS_LABELS = {
	"cancel",
	"no",
	"not now",
	"no thanks",
	"maybe later",
	"later",
	"close",
	"deny",
	"decline",
	"dismiss",
	"skip",
	"ok",
	"okay",
	"got it",
}
-- How many clickable paths a refused click names.
local CLICKABLE_PATH_LIMIT = 12
local MENU_CLOSE_LABELS = { "x", "\u{D7}", "\u{2715}", "\u{2716}", "\u{274C}", "exit" }
local ON_SCREEN_ACTIONS = { "click", "right-click", "button", "move", "drag", "scroll", "touch", "touch-move", "look", "press", "focus" }
local BUTTON_WORDS = { "button", "btn", "image", "text", "icon" }
-- The part of the screen from which on an element counts as covering it.
local COVER_SHARE = 0.9
local HUD_WORDS = { "gui", "frame", "screen", "main", "game", "player" }
local ENGINE_NAMES = {
	"SeatWeld",
	"RightGrip",
	"TouchInterest",
	"ForceField",
	"TouchGui",
	"ProximityPrompts",
	"HumanoidDescription",
}
local MODULE_HOMES = {
	"ReplicatedStorage",
	"ReplicatedFirst",
	"ServerScriptService",
	"ServerStorage",
	"StarterPlayer",
	"StarterGui",
	"StarterPack",
	"Workspace",
}
local PLAYER_MOVES = {
	"pivotto",
	"moveto",
	":move%(",
	"cframe%s*=[^=]",
	"%.position%s*=[^=]",
	"primarypartcframe",
	"loadcharacter",
	"respawnlocation",
	"requeststreamaround",
	"replicationfocus",
	"velocity",
}
local OUTSIDE_NAMES_SECONDS = 20
local PREVIOUS_TEST_END_SECONDS = 5
local DEVICE_RESTORE_DELAY_SECONDS = 2
local KNOWN_SCREENS = {
	{ form = "Phone", width = 480, height = 320, models = "iphone4" },
	{ form = "Phone", width = 568, height = 320, models = "iphone5 iphonese1st" },
	{ form = "Phone", width = 667, height = 375, models = "iphone6 iphone7 iphone8 iphonese" },
	{ form = "Phone", width = 736, height = 414, models = "iphone6plus iphone6splus iphone7plus iphone8plus" },
	{ form = "Phone", width = 812, height = 375, models = "iphonex iphone11pro iphone12mini iphone13mini" },
	{ form = "Phone", width = 896, height = 414, models = "iphonexr iphonexsmax iphone11 iphone11promax" },
	{ form = "Phone", width = 844, height = 390, models = "iphone12 iphone13 iphone14 iphone16e iphone17e" },
	{ form = "Phone", width = 926, height = 428, models = "iphone12promax iphone13promax iphone14plus" },
	{ form = "Phone", width = 852, height = 393, models = "iphone14pro iphone15 iphone16" },
	{ form = "Phone", width = 932, height = 430, models = "iphone14promax iphone15plus iphone15promax iphone16plus" },
	{ form = "Phone", width = 874, height = 402, models = "iphone16pro iphone17" },
	{ form = "Phone", width = 912, height = 420, models = "iphoneair iphone17air" },
	{ form = "Phone", width = 956, height = 440, models = "iphone16promax iphone17promax" },
	{ form = "Phone", width = 740, height = 360, models = "galaxys8 galaxys9" },
	{ form = "Phone", width = 846, height = 412, models = "galaxys8plus galaxys9plus" },
	{ form = "Phone", width = 760, height = 360, models = "galaxys10" },
	{ form = "Phone", width = 869, height = 412, models = "galaxys10plus" },
	{ form = "Phone", width = 800, height = 360, models = "galaxys20 galaxys21 galaxya0 galaxya1 galaxya2 galaxya3" },
	{ form = "Phone", width = 854, height = 384, models = "galaxys20plus galaxys21plus galaxys21ultra" },
	{ form = "Phone", width = 780, height = 360, models = "galaxys22 galaxys23 galaxys24 galaxys25" },
	{ form = "Phone", width = 772, height = 360, models = "galaxys22ultra galaxys23ultra" },
	{ form = "Phone", width = 832, height = 384, models = "galaxys22plus galaxys23plus galaxys24plus galaxys25plus" },
	{ form = "Phone", width = 915, height = 412, models = "galaxya5 galaxynote galaxys20ultra motog oneplus pixel6 pixel7 pixel8 pixel9 pixel10" },
	{ form = "Phone", width = 892, height = 412, models = "pixel6pro pixel7pro" },
	{ form = "Phone", width = 851, height = 393, models = "pixel5" },
	{ form = "Phone", width = 952, height = 427, models = "pixel9pro pixel10pro" },
	{ form = "Phone", width = 998, height = 448, models = "pixel8pro pixel9proxl pixel10proxl" },
	{ form = "Phone", width = 873, height = 393, models = "redminote" },
	{ form = "Tablet", width = 1024, height = 768, models = "ipad5 ipad6 ipadair2 ipadmini4 ipadmini5 ipadpro97" },
	{ form = "Tablet", width = 1080, height = 810, models = "ipad7 ipad8 ipad9" },
	{ form = "Tablet", width = 1112, height = 834, models = "ipadair3 ipadpro105" },
	{ form = "Tablet", width = 1133, height = 744, models = "ipadmini" },
	{ form = "Tablet", width = 1180, height = 820, models = "ipad10 ipad11 ipada16 ipadair" },
	{ form = "Tablet", width = 1194, height = 834, models = "ipadpro" },
	{ form = "Tablet", width = 1210, height = 834, models = "ipadpro11inchm4 ipadpro11inchm5" },
	{ form = "Tablet", width = 1366, height = 1024, models = "ipadair13 ipadpro12" },
	{ form = "Tablet", width = 1376, height = 1032, models = "ipadpro13" },
	{ form = "Tablet", width = 1280, height = 800, models = "galaxytabs7 galaxytabs8 galaxytabs9 galaxytabs10 galaxytabs11 pixeltablet" },
	{ form = "Tablet", width = 1400, height = 876, models = "galaxytabs7plus galaxytabs8plus galaxytabs9plus galaxytabs10plus" },
	{ form = "Tablet", width = 1480, height = 924, models = "galaxytabs8ultra galaxytabs9ultra galaxytabs10ultra galaxytabs11ultra" },
	{ form = "Tablet", width = 960, height = 600, models = "amazonfire firehd" },
	{ form = "Console", width = 1280, height = 800, models = "steamdeck" },
	{ form = "Console", width = 1920, height = 1080, models = "rogally xboxseries" },
	{ form = "VR", width = 640, height = 611, models = "quest3s" },
}
local runnerSequence = 0

local function truncateText(text, maxBytes)
	if #text <= maxBytes then
		return text
	end
	local suffix = "\n[Renium truncated this message.]"
	local contentBytes = math.max(0, maxBytes - #suffix)
	local ok, boundary = pcall(utf8.offset, text, 0, contentBytes + 1)
	local finish = if ok and boundary then boundary - 1 else contentBytes
	return string.sub(text, 1, finish) .. suffix
end

local function consoleTypeName(messageType)
	local text = tostring(messageType or "")
	local dot = string.find(text, "%.[^%.]*$")
	if dot ~= nil then
		return string.sub(text, dot + 1)
	end
	return text
end

local function unescapePathSegment(text)
	local out = {}
	local index = 1
	while index <= #text do
		local character = string.sub(text, index, index)
		if character == "\\" and index < #text then
			index += 1
			character = string.sub(text, index, index)
		end
		out[#out + 1] = character
		index += 1
	end
	return table.concat(out)
end

local function splitAutomationPath(text)
	local segments = {}
	local segmentStart = 1
	local index = 1
	while index <= #text do
		local character = string.sub(text, index, index)
		if character == "\\" then
			index += 2
		elseif character == "." then
			segments[#segments + 1] = string.sub(text, segmentStart, index - 1)
			segmentStart = index + 1
			index += 1
		else
			index += 1
		end
	end
	segments[#segments + 1] = string.sub(text, segmentStart)
	return segments
end

local function reverseArray(values)
	for left = 1, math.floor(#values / 2) do
		local right = #values - left + 1
		values[left], values[right] = values[right], values[left]
	end
end

local function setRunnerSource(runner, code)
	runnerSequence += 1
	runner.Enabled = false
	runner.Source = code
	runner.Enabled = true
end

-- What an Edit chunk of the user changed becomes one step of Studio's undo.
-- What Renium's own changes stays out of it, as its pushes do, and its own
-- reads make no step: the first to ask for a service adds it. Studio also
-- records changes of its own, as after its first save or picture of a place.
-- They go into a step before the chunk, named after the one below it, unless
-- the chunk undoes: Studio then takes them back with that step. Studio drops a
-- step without a change, except a place's first. A waypoint also drops the
-- steps the user can still redo, so while there are some it takes a change that
-- was seen; reading then costs the user nothing. A chunk that undoes or redoes
-- itself gets no step while there is more to redo. Two steps in a row differ in
-- name, which is how `changedAt` tells that the second was kept.
local function beginUndoStep(
	history: ChangeHistoryService,
	step: string?,
	code: string,
	isSavedChange: (any, string?) -> boolean
): () -> ()
	local _, last = history:GetCanUndo()
	local name = if step == "rbx l" then "rbx l " else "rbx l"
	local canRedo = history:GetCanRedo()
	local changed = not canRedo
	local connections = {}
	if changed then
		if step == nil or not string.find(code, "%f[%w]Undo%s*%(") then
			history:SetWaypoint(`{step or "rbx"} (read)`)
		end
	else
		for _, signal in { (game :: any).ItemChanged, game.DescendantAdded, game.DescendantRemoving } do
			table.insert(connections, signal:Connect(function(instance, property)
				changed = changed or isSavedChange(instance, property)
			end))
		end
	end
	return function()
		for _, connection in connections do
			connection:Disconnect()
		end
		local _, now = history:GetCanUndo()
		if changed and (not history:GetCanRedo() or canRedo and now == last) then
			history:SetWaypoint(name)
		end
	end
end

local function stopEditWork(work)
	if work.closed then
		return
	end
	for item in pairs(work) do
		work[item] = nil
		if typeof(item) == "RBXScriptConnection" then
			item:Disconnect()
		elseif coroutine.status(item) ~= "dead" then
			pcall(task.cancel, item)
		end
	end
	work.closed = true
end

local MODULE_LOADING = {}

local function compileWithSandbox(source, chunkName, instrumentSource)
	if type(instrumentSource) == "function" then
		local instrumented, _, injected = instrumentSource(source)
		if injected and injected > 0 then
			local okInst, chunkInst = pcall(loadstring, instrumented, chunkName)
			if okInst and chunkInst ~= nil then
				return chunkInst, nil
			end
			if not okInst then
				local okRetry, chunkRetry = pcall(loadstring, instrumented)
				if okRetry and chunkRetry ~= nil then
					return chunkRetry, nil
				end
			end
		end
	end
	local loadOk, loadedChunk, loadedError = pcall(loadstring, source, chunkName)
	if not loadOk then
		local retryOk, retryChunk, retryError = pcall(loadstring, source)
		if retryOk then
			return retryChunk, retryError
		end
		return nil, retryChunk
	end
	return loadedChunk, loadedError
end

local function createRunRequire(env, baseRequire, instrumentSource, changeSource)
	local loaded = {}
	local function runRequire(target)
		if typeof(target) ~= "Instance" or not target:IsA("ModuleScript") then
			return baseRequire(target)
		end
		local cached = loaded[target]
		if cached == MODULE_LOADING then
			error(("Requested module was required recursively: %s"):format(target:GetFullName()), 2)
		end
		if cached ~= nil then
			return cached.value
		end
		local source = if changeSource then changeSource(target.Source) else target.Source
		local chunk, compileError = compileWithSandbox(source, "=" .. target:GetFullName(), instrumentSource)
		if chunk == nil then
			error(tostring(compileError), 2)
		end
		local moduleEnv = setmetatable({ script = target, require = runRequire }, { __index = env })
		setfenv(chunk, moduleEnv)
		loaded[target] = MODULE_LOADING
		local ok, result = pcall(chunk)
		if not ok then
			loaded[target] = nil
			error(result, 0)
		end
		if result == nil then
			loaded[target] = nil
			error(("Module code did not return exactly one value: %s"):format(target:GetFullName()), 2)
		end
		loaded[target] = { value = result }
		return result
	end
	return runRequire
end

local function createTrackedTaskProxy(trackedThreads, executionGuard, onError)
	local proxy = table.clone(task)
	if executionGuard ~= nil then
		local baseWait = task.wait
		proxy.wait = function(...)
			executionGuard.noteYieldStart()
			local res = table.pack(baseWait(...))
			executionGuard.noteYieldEnd()
			return table.unpack(res, 1, res.n)
		end
	end

	local function schedule(scheduleCallback, callback, ...)
		if type(callback) == "thread" then
			local scheduledThread = scheduleCallback(callback, ...)
			if coroutine.status(scheduledThread) ~= "dead" then
				trackedThreads[scheduledThread] = true
			end
			return scheduledThread
		end
		local completed = false
		local scheduledThread = nil
		local arguments = table.pack(...)
		scheduledThread = scheduleCallback(function()
			local result = table.pack(xpcall(callback, BridgeRun.trace, table.unpack(arguments, 1, arguments.n)))
			completed = true
			if scheduledThread then
				trackedThreads[scheduledThread] = nil
			end
			if not result[1] then
				onError(result[2])
			end
		end)
		if not completed then
			trackedThreads[scheduledThread] = true
		end
		return scheduledThread
	end

	proxy.spawn = function(callback, ...)
		return schedule(task.spawn, callback, ...)
	end
	proxy.defer = function(callback, ...)
		return schedule(task.defer, callback, ...)
	end
	proxy.delay = function(duration, callback, ...)
		return schedule(function(worker, ...)
			return task.delay(duration, worker, ...)
		end, callback, ...)
	end
	proxy.cancel = function(thread)
		trackedThreads[thread] = nil
		return task.cancel(thread)
	end
	return proxy
end

local function createTrackedCoroutineProxy(trackedThreads)
	local proxy = table.clone(coroutine)
	local baseCreate = coroutine.create
	local baseResume = coroutine.resume
	local baseClose = coroutine.close

	proxy.create = function(callback)
		local thread = baseCreate(callback)
		trackedThreads[thread] = true
		return thread
	end
	proxy.resume = function(thread, ...)
		local results = table.pack(baseResume(thread, ...))
		if coroutine.status(thread) == "dead" then
			trackedThreads[thread] = nil
		end
		return table.unpack(results, 1, results.n)
	end
	proxy.wrap = function(callback)
		local thread = proxy.create(callback)
		return function(...)
			local results = table.pack(proxy.resume(thread, ...))
			if not results[1] then
				error(results[2], 2)
			end
			return table.unpack(results, 2, results.n)
		end
	end
	proxy.close = function(thread)
		trackedThreads[thread] = nil
		return baseClose(thread)
	end
	return proxy
end

function BridgeRuntimeApi.create(plugin, runtimeContext)
	local HttpService = game:GetService("HttpService")
	local LogService = game:GetService("LogService")
	local RunService = game:GetService("RunService")
	local StudioTestService = game:GetService("StudioTestService")
	local UserInputService = game:GetService("UserInputService")
	local consoleBuffer = table.create(CONSOLE_BUFFER_LIMIT)
	local consoleStart = 1
	local consoleCount = 0
	local consoleSeq = 21335
	local consoleDropped = false
	local consoleEpoch = HttpService:GenerateGUID(false)
	local playSession = {
		token = 0,
		active = false,
		starting = false,
		owned = false,
		ownerGeneration = nil,
		ownerRuntimeId = nil,
		mode = nil,
		players = nil,
		engineStarted = false,
		lastError = nil,
		lastResult = nil,
		launchNonce = nil,
		endedLaunchNonce = nil,
		executionPending = false,
		stopRequested = false,
		testEnded = false,
		lastTest = nil,
	}
	local deviceSimulatorReadyAt = os.clock() + 4
	local editDevice = nil
	local deviceSession = nil
	-- Puts back the graphics levels from before the last change of the device.
	local deviceLevelsBack = nil
	local levelEnds = false
	-- Whether a level that nobody set is to end with a simulated device, which ends
	-- the simulated network too.
	local function hasLevelLeft()
		return not runtimeContext.networkSimulation.isActive() and runtimeContext.renderQuality.isLeft()
	end
	local endDeviceSession = nil
	local captureProbeGui = nil
	local captureProbeFrame = nil
	local editExecutionToken = 0
	local editGlobals = nil
	local activeEditExecutionThread = nil
	local cancellationGeneration = 0
	local retainedRunners = {}
	local detachedRunners = {}
	local sharedVirtualInput = nil
	local sharedMouse: InputObject? = nil
	local sharedHeldKeys = {}
	local sharedHeldButtons = {}
	local sharedTouches = {}
	local sharedPointerPosition = nil
	local watchedDetector = { over = false, taken = 0, connections = {} }
	local hotbarPaths = {}

	-- What the daemon pressed itself stays listed while the engine refuses its
	-- release here.
	local function releaseSharedInput()
		if sharedVirtualInput == nil then
			return
		end
		for keyCode, held in pairs(sharedHeldKeys) do
			local released = pcall(sharedVirtualInput.SendKey, sharedVirtualInput, false, keyCode, false)
			if released or held ~= "native" then
				sharedHeldKeys[keyCode] = nil
			end
		end
		for name, held in pairs(sharedHeldButtons) do
			local position = sharedPointerPosition or held.position
			local released =
				pcall(sharedVirtualInput.SendMouseButton, sharedVirtualInput, position, held.button, false, 0)
			if released or not held.slot then
				sharedHeldButtons[name] = nil
			end
		end
		for finger, touch in pairs(sharedTouches) do
			pcall(sharedVirtualInput.SendTouch, sharedVirtualInput, finger, Enum.UserInputState.End, touch.position)
			sharedTouches[finger] = nil
		end
	end

	local function assertOperationOwnership(operationGeneration, sessionGeneration, requestThread)
		if operationGeneration ~= cancellationGeneration then
			error("Renium operation was cancelled")
		end
		runtimeContext.assertRequestLeaseActive(requestThread)
		runtimeContext.assertSessionOwnership(sessionGeneration)
	end

	local function consoleEntryAt(position)
		if position < 1 or position > consoleCount then
			return nil
		end
		local index = ((consoleStart + position - 2) % CONSOLE_BUFFER_LIMIT) + 1
		return consoleBuffer[index]
	end

	-- Studio logs the stack of an error or a warning after it, a line to a
	-- frame. The entry keeps the frames its message does not name as `where`:
	-- the innermost ones and the outermost.
	local traced = nil
	local function takesStackLine(text: string, kind: string): boolean
		if kind ~= "MessageInfo" then
			traced = nil
			return false
		elseif text == "Stack Begin" then
			local last = consoleEntryAt(consoleCount)
			local has = last ~= nil and (last.type == "MessageError" or last.type == "MessageWarning")
			traced = if has then { entry = last, frames = {} } else nil
			return has
		elseif traced == nil then
			return false
		elseif text == "Stack End" then
			traced = nil
			return true
		end
		local path, line = string.match(text, "^Script '(.+)', Line (%d+)")
		if path == nil or not string.find(traced.entry.message, `{path}:{line}:`, 1, true) then
			traced.frames[math.min(#traced.frames + 1, STACK_FRAMES)] = text
			traced.entry.where = table.concat(traced.frames, "\n")
		end
		return true
	end

	local inPlay = runtimeContext.bridgeRole == "play-server" or runtimeContext.bridgeRole == "play-client"
	local news = BridgeNews.create()
	local function isError(entry): boolean
		return string.find(string.lower(entry.type), "error", 1, true) ~= nil
	end
	local function appendConsoleEntry(message, messageType)
		local text = truncateText(tostring(message), CONSOLE_MESSAGE_BYTE_LIMIT)
		if takesStackLine(text, consoleTypeName(messageType)) then
			return
		end
		consoleSeq += 1
		local entry = {
			seq = consoleSeq,
			time = math.floor(os.clock() * 1000 + 0.5) / 1000,
			unix = os.time(),
			message = text,
			type = consoleTypeName(messageType),
		}
		if consoleCount < CONSOLE_BUFFER_LIMIT then
			local index = ((consoleStart + consoleCount - 1) % CONSOLE_BUFFER_LIMIT) + 1
			consoleBuffer[index] = entry
			consoleCount += 1
		else
			consoleBuffer[consoleStart] = entry
			consoleStart = (consoleStart % CONSOLE_BUFFER_LIMIT) + 1
			consoleDropped = true
		end
		if inPlay and isError(entry) then
			news.add("error", entry)
		elseif runtimeContext.bridgeRole == "play-client" and string.find(text, "ContentId: .+HttpError: %a+") then
			local why = string.match(text, "HttpError: (%a+)")
			if why == "DnsResolve" or why == "ConnectFail" or why == "NetFail" then
				news.add("unreached", { key = "", message = why })
			end
		end
	end

	local historyLoading = true
	local pendingHistoryEntries = {}
	LogService.MessageOut:Connect(function(message, messageType)
		if historyLoading then
			pendingHistoryEntries[#pendingHistoryEntries + 1] = {
				message = message,
				messageType = messageType,
			}
		else
			appendConsoleEntry(message, messageType)
		end
	end)
	local history = LogService:GetLogHistory()
	if type(history) == "table" then
		for _, entry in ipairs(history) do
			if type(entry) == "table" then
				appendConsoleEntry(entry.message or entry.Message or "", entry.messageType or entry.MessageType)
			end
		end
	end
	if inPlay and type(history) == "table" and #history >= STUDIO_HISTORY_LINES then
		-- Studio keeps no more lines, and the game's scripts run before this.
		news.add("missed", { message = tostring(DateTime.now().UnixTimestampMillis) })
	end
	local overlap = 0
	if type(history) == "table" then
		local limit = math.min(#history, #pendingHistoryEntries)
		for count = limit, 1, -1 do
			local matches = true
			for offset = 1, count do
				local historyEntry = history[#history - count + offset]
				local pendingEntry = pendingHistoryEntries[offset]
				if
					type(historyEntry) ~= "table"
					or tostring(historyEntry.message or historyEntry.Message or "") ~= tostring(pendingEntry.message)
					or consoleTypeName(historyEntry.messageType or historyEntry.MessageType)
						~= consoleTypeName(pendingEntry.messageType)
				then
					matches = false
					break
				end
			end
			if matches then
				overlap = count
				break
			end
		end
	end
	for index = overlap + 1, #pendingHistoryEntries do
		local entry = pendingHistoryEntries[index]
		appendConsoleEntry(entry.message, entry.messageType)
	end
	historyLoading = false

	local api = { news = news }

	local function dropDetachedRunner(name)
		local entry = detachedRunners[name]
		if entry == nil then
			return
		end
		detachedRunners[name] = nil
		entry.instance:Destroy()
	end

	local function runModules(parent)
		local folder = parent:FindFirstChild(RUN_MODULES_NAME)
		if folder == nil then
			folder = Instance.new("Folder")
			folder.Name = RUN_MODULES_NAME
			for _, module in { "BridgeRun", "BridgePlayNames", "BridgeUnits", "BridgeMachines", "BridgeValueCodec" } do
				script.Parent[module]:Clone().Parent = folder
			end
			folder.Parent = parent
		end
		return folder
	end

	local leftNames = {}
	local closing = false
	if runtimeContext.bridgeRole == "play-server" then
		game:BindToClose(function()
			closing = true
		end)
		game:GetService("Players").PlayerRemoving:Connect(function(player)
			table.insert(leftNames, player.Name)
		end)
	end

	-- The chunk starts on the first line of its script, so every line number the
	-- engine tells is the caller's own.
	local function executeWithRunner(
		parent,
		className,
		baseName,
		runContext,
		params,
		timeoutSeconds,
		context,
		keepAliveSeconds,
		operationGeneration,
		detach
	)
		assertOperationOwnership(operationGeneration)
		if detach ~= nil then
			dropDetachedRunner(detach.name)
		end
		local names = params.names or {}
		local modules = runModules(parent)
		if params.stores then
			modules.BridgePlayNames:SetAttribute("Stores", params.stores)
		end
		local runner = Instance.new(className)
		runner.Name = `{baseName}_{runnerSequence + 1}{if params.file then ` {params.file}` else ""}`
		runner.Enabled = false
		if runContext ~= nil then
			runner.RunContext = runContext
		end
		news.sent(runnerSequence + 1, params.by)
		local logError = nil
		local runErrors = {}
		local logConnection = LogService.MessageOut:Connect(function(message, messageType)
			if not string.find(string.lower(consoleTypeName(messageType)), "error", 1, true) then
				return
			end
			if #runErrors < 5 then
				runErrors[#runErrors + 1] = truncateText(tostring(message), 2048)
			end
			if logError == nil and string.find(tostring(message), `{runner.Name}:`, 1, true) then
				logError = tostring(message)
			end
		end)
		runner.Parent = parent
		local path = BridgeRun.pathOf(runner)
		local declared = table.concat(names, ", ")
		setRunnerSource(
			runner,
			`local __renium = require(script.Parent.{RUN_MODULES_NAME}.BridgeRun).play(script, {BridgeWatchdog.SLICE_SECONDS}) `
				.. "local state, print, warn, __reniumTurns = __renium.state, __renium.print, __renium.warn, __renium.turns "
				.. "__renium.run(function(...) "
				.. (if #names > 0
					then `local {declared} = __renium.names(require, \{ "{table.concat(names, '", "')}"{if params.me then `, me = "{params.me}"` else ""}{if #leftNames > 0 then `, left = "{leftNames[#leftNames]}"` else ""} }, {declared}); `
					else "")
				.. `{BridgeWatchdog.instrumentLuau(params.code, "__reniumTurns")}\nend)`
		)
		local deadline = os.clock() + timeoutSeconds
		local function isRunning(): boolean
			return not runner:GetAttribute("Done") and (detach == nil or runner:FindFirstChild("__ReniumCollect") == nil)
		end
		while isRunning() and logError == nil and runner.Parent ~= nil and os.clock() < deadline do
			task.wait()
			local ownsSession, ownershipError = pcall(assertOperationOwnership, operationGeneration)
			if not ownsSession then
				logError = tostring(ownershipError)
			end
		end
		task.wait()
		local collect = runner:FindFirstChild("__ReniumCollect")
		local report: any = {}
		if collect ~= nil then
			local collected, answer = pcall(collect.Invoke, collect, detach == nil)
			report = if collected then answer else {}
		end
		if report.error and string.find(report.error, "Requested module", 1, true) then
			-- The engine prints the module's own error a frame or two after the
			-- runner reports; a loaded Studio takes longer.
			local errorsUntil = os.clock() + 0.5
			while #runErrors == 0 and os.clock() < errorsUntil do
				task.wait()
			end
		end
		logConnection:Disconnect()
		local ownsOperation, ownershipError = pcall(assertOperationOwnership, operationGeneration)
		if not ownsOperation then
			logError = tostring(ownershipError)
		end
		local problem = logError or report.error
		local timedOut = problem == nil and not report.done and not (detach and collect)
		if timedOut then
			problem = ("Luau runner timed out after %.1fs and was stopped"):format(timeoutSeconds)
		end
		local kept = false
		if problem == nil and detach ~= nil then
			local entry = {
				instance = runner,
				collect = collect,
				generation = operationGeneration,
				context = context,
				path = path,
				startedAt = os.clock(),
			}
			detachedRunners[detach.name] = entry
			task.delay(detach.lifetimeSeconds, function()
				if detachedRunners[detach.name] == entry then
					dropDetachedRunner(detach.name)
				end
			end)
		elseif problem == nil and keepAliveSeconds then
			kept = true
			retainedRunners[runner] = operationGeneration
			task.delay(keepAliveSeconds, function()
				retainedRunners[runner] = nil
				runner:Destroy()
				if params.goesOn then
					news.add("ended", { key = tostring(params.by), message = params.file or "a chunk" }, params.by)
				end
			end)
		else
			runner.Enabled = false
			runner:Destroy()
		end
		return {
			ok = problem == nil,
			error = problem,
			timedOut = timedOut or nil,
			stopped = timedOut or nil,
			standing = if timedOut then report.standing else nil,
			results = report.results,
			unnamed = report.unnamed,
			warning = if report.pauses
				then BridgeWatchdog.pausedWarning(report.pauses, report.pausedSeconds)
				else nil,
			output = report.output or {},
			consoleErrors = if problem ~= nil and #runErrors > 0 then runErrors else nil,
			runner = true,
			background = kept,
			detached = if detach ~= nil then detach.name else nil,
			running = if detach ~= nil then not report.done else nil,
			path = path,
			context = context,
		}
	end

	local function detachedRunnerNames()
		local names = {}
		for name in pairs(detachedRunners) do
			names[#names + 1] = name
		end
		table.sort(names)
		return names
	end

	function api.collectLuauRunner(params)
		local name = tostring(params.name or "")
		local entry = detachedRunners[name]
		if entry == nil then
			local names = detachedRunnerNames()
			return {
				ok = false,
				error = if #names == 0
					then `No detached runner named "{name}" is running here`
					else `No detached runner named "{name}"; running: {table.concat(names, ", ")}`,
			}
		end
		local invokeOk, snapshot = pcall(entry.collect.Invoke, entry.collect)
		if params.stop == true then
			dropDetachedRunner(name)
		end
		if not invokeOk then
			return { ok = false, error = `Could not read runner "{name}": {tostring(snapshot)}` }
		end
		if type(snapshot) ~= "table" then
			return { ok = false, error = `Runner "{name}" returned no state` }
		end
		return {
			ok = true,
			name = name,
			done = snapshot.done,
			status = if snapshot.error then "error" elseif snapshot.done then "ok" else nil,
			error = snapshot.error,
			results = snapshot.results or {},
			output = snapshot.output,
			state = snapshot.state,
			stopped = params.stop == true,
			elapsedSeconds = math.floor((os.clock() - entry.startedAt) * 1000 + 0.5) / 1000,
			path = entry.path,
			context = entry.context,
		}
	end

	local function currentRunStateText()
		return tostring(RunService.RunState)
	end

	local function currentStudioTestState()
		local editModeOk, editModeValue = pcall(function()
			return (StudioTestService :: any).EditModeActive
		end)
		local canLeaveOk, canLeaveValue = pcall((StudioTestService :: any).CanLeaveTest, StudioTestService)
		return {
			editModeActive = if editModeOk and type(editModeValue) == "boolean" then editModeValue else nil,
			canLeaveTest = if canLeaveOk and type(canLeaveValue) == "boolean" then canLeaveValue else nil,
		}
	end

	local function getInstanceDebugId(instance)
		local debugId = instance:GetDebugId(32)
		return if type(debugId) == "string" then debugId else nil
	end

	local function parseGuiSegment(text)
		local name, ordinalText = string.match(text, "^(.-)%[(%d+)%]$")
		if name ~= nil then
			return unescapePathSegment(name), tonumber(ordinalText)
		end
		return unescapePathSegment(text), nil
	end

	-- In any letter case where none has the very name.
	local function sameNameChildren(parent, name)
		local matches = {}
		for _, child in ipairs(parent:GetChildren()) do
			if child.Name == name then
				matches[#matches + 1] = child
			end
		end
		if #matches == 0 then
			local folded = string.lower(name)
			for _, child in parent:GetChildren() do
				if string.lower(child.Name) == folded then
					table.insert(matches, child)
				end
			end
		end
		return matches
	end

	-- Whether a player sees `instance`, and what decides it: the nearest of it
	-- and its ancestors with Visible=false, else its ScreenGui, BillboardGui or
	-- SurfaceGui. An instance outside all of them is not seen and has no second
	-- result.
	local function isEffectivelyVisible(instance)
		local current = instance
		while current ~= nil do
			if current:IsA("GuiObject") then
				if not current.Visible then
					return false, current
				end
			elseif current:IsA("LayerCollector") then
				return current.Enabled, current
			end
			current = current.Parent
		end
		return false, nil
	end

	local function layerOf(instance)
		return if instance:IsA("LayerCollector") then instance else instance:FindFirstAncestorWhichIsA("LayerCollector")
	end

	local function standsInWorld(layer): boolean
		return layer ~= nil and (layer:IsA("BillboardGui") or layer:IsA("SurfaceGui"))
	end

	-- Where GUI space starts on the screen, and the screen's size.
	-- AbsolutePosition counts from the corner of the area clear of the top bar
	-- and of the device's cutouts; input positions count from the screen's own
	-- corner. GetGuiInset leaves the cutouts out, and a simulated phone in
	-- landscape has one on the left: every click by path missed by its width.
	local function guiScreenArea(): (number, number, Vector2)
		local guiService = game:GetService("GuiService") :: any
		local okArea, area = pcall(function()
			return guiService:GetInsetArea(Enum.ScreenInsets.None)
		end)
		if okArea and typeof(area) == "Rect" then
			return -area.Min.X, -area.Min.Y, Vector2.new(area.Width, area.Height)
		end
		local insetX, insetY = 0, 0
		local topLeft = guiService:GetGuiInset()
		if typeof(topLeft) == "Vector2" then
			insetX, insetY = topLeft.X, topLeft.Y
		end
		local camera = game:GetService("Workspace").CurrentCamera
		return insetX, insetY, if camera ~= nil then camera.ViewportSize else Vector2.new(math.huge, math.huge)
	end

	-- Whether the center of `instance` is inside the screen and every ancestor
	-- that clips it; the second result is the ancestor that clips it away.
	local function guiCenterOnScreen(instance, canvas)
		if canvas.hidden then
			return false, nil
		end
		local center = instance.AbsolutePosition + instance.AbsoluteSize / 2
		local point, depth = canvas.show(center)
		if
			not (
				depth > 0
				and point.X >= 0
				and point.Y >= 0
				and point.X <= canvas.screen.X
				and point.Y <= canvas.screen.Y
			)
		then
			return false, nil
		end
		local current = instance
		repeat
			current = current.Parent
			if
				current:IsA("ScrollingFrame")
				or ((current:IsA("GuiObject") or standsInWorld(current)) and current.ClipsDescendants)
			then
				local low = if current:IsA("GuiObject") then current.AbsolutePosition else Vector2.zero
				local high = low + current.AbsoluteSize
				if center.X < low.X or center.X > high.X or center.Y < low.Y or center.Y > high.Y then
					return false, current
				end
			end
		until current:IsA("LayerCollector")
		return true, nil
	end

	local function scrollGuiIntoView(instance)
		for _ = 1, 3 do
			local changed = false
			local centerX = instance.AbsolutePosition.X + instance.AbsoluteSize.X / 2
			local centerY = instance.AbsolutePosition.Y + instance.AbsoluteSize.Y / 2
			local current = instance.Parent
			while current ~= nil and not current:IsA("ScreenGui") do
				if current:IsA("ScrollingFrame") then
					local framePos = current.AbsolutePosition
					local frameSize = current.AbsoluteSize
					if
						centerX < framePos.X
						or centerX > framePos.X + frameSize.X
						or centerY < framePos.Y
						or centerY > framePos.Y + frameSize.Y
					then
						local canvas = current.CanvasPosition
						local canvasSize = current.AbsoluteCanvasSize
						local targetX = canvas.X + (centerX - framePos.X) - frameSize.X / 2
						local targetY = canvas.Y + (centerY - framePos.Y) - frameSize.Y / 2
						local maxX = math.max(canvasSize.X - frameSize.X, 0)
						local maxY = math.max(canvasSize.Y - frameSize.Y, 0)
						current.CanvasPosition = Vector2.new(math.clamp(targetX, 0, maxX), math.clamp(targetY, 0, maxY))
						changed = true
					end
				end
				current = current.Parent
			end
			if not changed then
				break
			end
			task.wait()
		end
	end

	local function guiOrdinalPath(root, instance)
		local parts = {}
		local current = instance
		while current ~= nil and current ~= root do
			local parent = current.Parent
			if parent == nil then
				break
			end
			local siblings = sameNameChildren(parent, current.Name)
			local segment = BridgeRun.escapeSegment(current.Name)
			if #siblings > 1 or current.Name == "" then
				for position, sibling in ipairs(siblings) do
					if sibling == current then
						segment ..= ("[%d]"):format(position)
						break
					end
				end
			end
			parts[#parts + 1] = segment
			current = parent
		end
		reverseArray(parts)
		return table.concat(parts, ".")
	end

	local function pathOf(object): string
		local playerGui = object:FindFirstAncestorOfClass("PlayerGui")
		if playerGui then
			return guiOrdinalPath(playerGui, object)
		elseif object:IsDescendantOf(workspace) then
			return "Workspace." .. guiOrdinalPath(workspace, object)
		end
		local localPlayer = game:GetService("Players").LocalPlayer
		if object == localPlayer then
			return "LocalPlayer"
		elseif localPlayer and object:IsDescendantOf(localPlayer) then
			return "LocalPlayer." .. guiOrdinalPath(localPlayer, object)
		end
		return guiOrdinalPath(game, object)
	end

	local function worldBox(target)
		if target:IsA("Model") then
			return target:GetBoundingBox()
		elseif target:IsA("Attachment") then
			return target.WorldCFrame, Vector3.zero
		end
		return target.CFrame, target.Size
	end

	-- The camera's viewport starts behind the device's cutouts as well.
	local function viewportCutout(): Vector2
		local cutout = Vector2.new(0, 0)
		pcall(function()
			local guiService = game:GetService("GuiService") :: any
			cutout = guiService:GetInsetArea(Enum.ScreenInsets.DeviceSafeInsets).Min
				- guiService:GetInsetArea(Enum.ScreenInsets.None).Min
		end)
		return cutout
	end

	local function clickDetectorOf(part)
		while part ~= nil and part ~= workspace do
			local detector = part:FindFirstChildWhichIsA("ClickDetector")
			if detector ~= nil then
				return detector
			end
			part = part.Parent
		end
		return nil
	end

	local function clickScope(target)
		local detector = clickDetectorOf(target)
		if detector ~= nil then
			return detector.Parent
		end
		local character = target
		while character ~= nil and character:FindFirstChildOfClass("Humanoid") == nil do
			character = character.Parent
		end
		return character or target
	end

	local function within(part, scope): boolean
		return part ~= nil and scope ~= nil and (part == scope or part:IsDescendantOf(scope))
	end

	local function partUnder(position: Vector2, scope): (any, Vector3?)
		local localPlayer = game:GetService("Players").LocalPlayer
		local cutout = viewportCutout()
		local ray = workspace.CurrentCamera:ViewportPointToRay(position.X - cutout.X, position.Y - cutout.Y)
		local params = RaycastParams.new()
		params.IgnoreWater = true
		if localPlayer.Character then
			params:AddToFilter(localPlayer.Character)
		end
		while true do
			local hit = workspace:Raycast(ray.Origin, ray.Direction * MOUSE_RAY_STUDS, params)
			if hit == nil then
				return nil, nil
			end
			local part = hit.Instance
			local unseen = part.Transparency > 0.95 and not part.CanCollide
			if part == scope or not unseen or part:FindFirstChildWhichIsA("ClickDetector") then
				return part, hit.Position
			end
			params:AddToFilter(part)
		end
	end

	local function canvasOf(layer)
		local insetX, insetY, screen = guiScreenArea()
		local canvas: any = { inset = Vector2.new(insetX, insetY), screen = screen, inWorld = standsInWorld(layer) }
		if not canvas.inWorld then
			function canvas.show(point: Vector2): (Vector2, number)
				return point + canvas.inset, 1
			end
			return canvas
		end
		local name = pathOf(layer)
		local onFace = layer:IsA("SurfaceGui")
		local stand = layer.Adornee or layer.Parent
		if
			stand == nil
			or not stand:IsDescendantOf(workspace)
			or not (stand:IsA("BasePart") or not onFace and (stand:IsA("Model") or stand:IsA("Attachment")))
		then
			canvas.hidden = `{name} has no Adornee in Workspace`
			return canvas
		end
		local camera = workspace.CurrentCamera
		local eye, cutout = camera.CFrame, viewportCutout()
		local box, size = worldBox(stand)
		local function project(place: Vector3): (Vector2, number)
			local point = camera:WorldToViewportPoint(place)
			return Vector2.new(point.X, point.Y) + cutout, point.Z
		end
		local middle
		local facing = true
		if onFace then
			local out = Vector3.FromNormalId(layer.Face)
			local up = if out.Y == 0 then Vector3.yAxis else Vector3.new(-out.Y, 0, 0)
			local right = up:Cross(out)
			middle = box * (out * size / 2)
			facing = box:VectorToWorldSpace(out):Dot(eye.Position - middle) > 0
			function canvas.show(point: Vector2): (Vector2, number)
				local from = point / layer.AbsoluteSize * 2 - Vector2.one
				return project(box * ((out + right * from.X - up * from.Y) * size / 2))
			end
		else
			local turned = eye:ToObjectSpace(box)
			local extents = (turned.XVector * size.X):Abs()
				+ (turned.YVector * size.Y):Abs()
				+ (turned.ZVector * size.Z):Abs()
			middle = box * (layer.StudsOffsetWorldSpace + layer.ExtentsOffsetWorldSpace * size / 2)
				+ eye:VectorToWorldSpace(layer.StudsOffset + layer.ExtentsOffset * extents / 2)
			function canvas.show(point: Vector2): (Vector2, number)
				local center, depth = project(middle)
				local corner = layer.AbsoluteSize * (layer.SizeOffset * Vector2.new(1, -1) - Vector2.new(0.5, 0.5))
				return center + corner + point, depth
			end
		end
		local localPlayer = game:GetService("Players").LocalPlayer
		local distance = (eye.Position - middle).Magnitude
		if layer.MaxDistance > 0 and distance > layer.MaxDistance then
			canvas.hidden = `{name} is {math.ceil(distance)} studs from the camera and has MaxDistance={layer.MaxDistance}`
		elseif not facing then
			canvas.hidden = `{name} faces away from the camera`
		elseif not onFace and layer.PlayerToHideFrom == localPlayer then
			canvas.hidden = `{name} has PlayerToHideFrom={localPlayer.Name}`
		end
		if onFace and not stand.CanQuery then
			canvas.deaf = `{pathOf(stand)} has CanQuery=false`
		elseif not onFace and not layer.Active then
			canvas.deaf = `{name} has Active=false`
		end
		canvas.onFace = onFace
		canvas.stand = if layer.AlwaysOnTop then nil else stand
		return canvas
	end

	local function guiPlace(instance, canvas): (Vector2, Vector2, number)
		local corner, size = instance.AbsolutePosition, instance.AbsoluteSize
		local center, depth = canvas.show(corner + size / 2)
		if canvas.onFace then
			local low, high = center, center
			for _, share in { Vector2.zero, Vector2.xAxis, Vector2.yAxis, Vector2.one } do
				local point = canvas.show(corner + size * share)
				low, high = low:Min(point), high:Max(point)
			end
			size = high - low
		end
		return center, size, depth
	end

	-- Why a player cannot see `instance`, as the end of a "is not visible: "
	-- message, or nil when it is shown: the nearest of it and its ancestors
	-- with Visible=false, its gui with Enabled=false, no gui around it, what
	-- keeps a gui in the world from being drawn, an AbsoluteSize without area,
	-- or a center outside the screen or outside an ancestor that clips it.
	local function guiNotVisibleReason(instance, canvas): string?
		local visible, decider = isEffectivelyVisible(instance)
		if not visible then
			if decider == nil then
				return "it is not inside a ScreenGui, BillboardGui or SurfaceGui"
			elseif decider == instance then
				return "it has Visible=false"
			end
			local property = if decider:IsA("LayerCollector") then "Enabled" else "Visible"
			return `{pathOf(decider)} has {property}=false`
		elseif canvas.hidden then
			return canvas.hidden
		end
		local size = instance.AbsoluteSize
		local center, depth = canvas.show(instance.AbsolutePosition + size / 2)
		if depth <= 0 then
			return "it is behind the camera; turn the camera or go there first (rbx go)"
		elseif size.X <= 0 or size.Y <= 0 then
			return ("it has AbsoluteSize %gx%g"):format(size.X, size.Y)
		end
		local onScreen, clippedBy = guiCenterOnScreen(instance, canvas)
		if onScreen then
			return nil
		elseif clippedBy ~= nil then
			return `its center is outside {pathOf(clippedBy)}, which clips its descendants`
		end
		return ("its center %d,%d is outside the %dx%d screen"):format(
			math.round(center.X),
			math.round(center.Y),
			canvas.screen.X,
			canvas.screen.Y
		)
	end

	local function isControl(object): boolean
		return object:IsA("GuiButton") or object:IsA("TextBox")
	end

	local function takesPress(object): boolean
		local layer = layerOf(object)
		if layer and layer:IsA("BillboardGui") then
			return object:IsA("GuiObject") and object.Active and layer.Active
		end
		return isControl(object) or (object:IsA("GuiObject") and object.Active)
	end

	local function holdsCenter(object, inner): boolean
		local off = inner.AbsolutePosition + inner.AbsoluteSize / 2 - object.AbsolutePosition
		return off.X >= 0 and off.Y >= 0 and off.X <= object.AbsoluteSize.X and off.Y <= object.AbsoluteSize.Y
	end

	local function fits(object, panel): boolean
		local room = panel.AbsoluteSize * 1.2
		return object.AbsoluteSize.X <= room.X and object.AbsoluteSize.Y <= room.Y
	end

	local function isPicture(object): boolean
		return (object:IsA("ImageLabel") or object:IsA("ImageButton")) and object.Image ~= ""
	end

	local function draws(object): boolean
		if isPicture(object) then
			if object.ImageTransparency < 1 then
				return true
			end
		elseif object:IsA("TextLabel") or object:IsA("TextButton") or object:IsA("TextBox") then
			if object.Text ~= "" and object.TextTransparency < 1 then
				return true
			end
		end
		return object.BackgroundTransparency < 1
	end

	-- Whether an element of the screen's size keeps a player from seeing the game
	-- and every other gui. A picture does when other elements stand on it or its
	-- gui says that it is loading; one by itself may be a mere vignette.
	local function hidesScreen(object): boolean
		local group = if object:IsA("CanvasGroup") then object else object:FindFirstAncestorWhichIsA("CanvasGroup")
		if group and group.GroupTransparency >= 0.5 then
			return false
		elseif object.BackgroundTransparency < 0.5 then
			return true
		elseif not isPicture(object) or object.ImageTransparency >= 0.5 then
			return false
		elseif string.find(string.lower(layerOf(object).Name), "loading", 1, true) then
			return true
		end
		for _, inner in object:GetDescendants() do
			if inner:IsA("GuiObject") and draws(inner) and isEffectivelyVisible(inner) then
				return true
			end
		end
		return false
	end

	-- Of the viewport, which ends at the device's cutouts as most guis do.
	local function screenShare(object): number
		local size, screen = object.AbsoluteSize, workspace.CurrentCamera.ViewportSize
		return math.min(size.X, screen.X) * math.min(size.Y, screen.Y) / (screen.X * screen.Y)
	end

	-- What a player sees at the middle of the screen, topmost first.
	local function shownAtCenter(playerGui, canvas)
		local center = canvas.screen / 2 - canvas.inset
		local shown = {}
		for _, hit in playerGui:GetGuiObjectsAtPosition(center.X, center.Y) do
			if isEffectivelyVisible(hit) and not standsInWorld(layerOf(hit)) then
				table.insert(shown, hit)
			end
		end
		return shown
	end

	-- What a player sees in place of `object`, though nothing hides it itself.
	local function coverNote(object): string
		local layer = layerOf(object)
		local canvas = canvasOf(nil)
		for _, hit in shownAtCenter(game:GetService("Players").LocalPlayer:FindFirstChildOfClass("PlayerGui"), canvas) do
			local over = layerOf(hit)
			if over == layer then
				break
			elseif
				screenShare(hit) > COVER_SHARE
				and (standsInWorld(layer) or layer.DisplayOrder < over.DisplayOrder)
				and hidesScreen(hit)
			then
				return `, behind {pathOf(hit)}, which covers the screen`
			end
		end
		return ""
	end

	-- What a player sees of a button that draws nothing: the siblings it lies
	-- over, but for those that hold a button of their own.
	local function faceOf(button): { any }
		local face = {}
		if not isControl(button) or draws(button) or not button.Parent:IsA("GuiObject") then
			return face
		end
		local before = true
		for _, sibling in button.Parent:GetChildren() do
			if sibling == button then
				before = false
			elseif
				sibling:IsA("GuiObject")
				and sibling.Visible
				and (sibling.ZIndex < button.ZIndex or before and sibling.ZIndex == button.ZIndex)
				and not isControl(sibling)
				and sibling:FindFirstChildWhichIsA("GuiButton", true) == nil
				and sibling:FindFirstChildWhichIsA("TextBox", true) == nil
			then
				table.insert(face, sibling)
			end
		end
		return face
	end

	local function covers(hit, target): boolean
		if not takesPress(hit) or target:IsDescendantOf(hit) then
			return false
		end
		for _, part in faceOf(hit) do
			if within(target, part) then
				return false
			end
		end
		return true
	end

	-- What a click on `target` would meet instead. Studio finds elements where
	-- it drew them last, so one a slow window has yet to draw is not found.
	local NOT_DRAWN = ""
	local function coverOf(target, canvas, position: Vector2, depth: number): string?
		local playerGui = game:GetService("Players").LocalPlayer:FindFirstChildOfClass("PlayerGui")
		local listed, over = false, nil
		for _, hit in
			playerGui:GetGuiObjectsAtPosition(position.X - canvas.inset.X, position.Y - canvas.inset.Y)
		do
			if within(hit, target) then
				if not canvas.inWorld then
					return nil
				end
				listed = true
			elseif covers(hit, target) then
				if not standsInWorld(layerOf(hit)) then
					return pathOf(hit)
				elseif not listed then
					over = over or hit
				end
			end
		end
		if not canvas.inWorld then
			return NOT_DRAWN
		elseif listed and over then
			return pathOf(over)
		elseif canvas.stand then
			local part, point = partUnder(position)
			if
				part
				and not within(part, clickScope(canvas.stand))
				and workspace.CurrentCamera:WorldToViewportPoint(point).Z < depth - COVER_DEPTH_STUDS
			then
				return pathOf(part)
			end
		end
		return nil
	end

	local function aimAtGui(target, at: Vector2?)
		local layer = layerOf(target)
		local canvas = canvasOf(layer)
		local hidden = guiNotVisibleReason(target, canvas)
		if hidden then
			return { hidden = hidden, problem = `GUI element {pathOf(target)} is not visible: {hidden}` }
		end
		local center, size, depth = guiPlace(target, canvas)
		local aim: any = { center = Vector2.new(math.round(center.X), math.round(center.Y)), under = {} }
		local deaf = canvas.deaf
		if deaf == nil and layer:IsA("BillboardGui") and target:IsA("GuiButton") and not target.Active then
			deaf = "it has Active=false"
		end
		if deaf then
			aim.problem = `GUI element {pathOf(target)} takes no input: {deaf}`
			return aim
		end
		if at then
			local off = (at - center):Abs() * 2
			if off.X <= size.X and off.Y <= size.Y and coverOf(target, canvas, at, depth) == nil then
				aim.position = at
				return aim
			end
		end
		local cover = coverOf(target, canvas, aim.center, depth)
		if cover == NOT_DRAWN then
			aim.problem = `GUI element {pathOf(target)} is not drawn yet: its window shows nothing of it at {aim.center.X},{aim.center.Y}`
		elseif cover then
			aim.problem = `GUI element {pathOf(target)} is covered by {cover}`
		else
			aim.position = aim.center
		end
		return aim
	end

	-- The texts a player reads on `instance`, its own first. A button that draws
	-- nothing has those of its face that stand in its area.
	local function guiTexts(instance): { string }
		local texts = {}
		local function read(label)
			if label.ContentText ~= "" then
				table.insert(texts, string.sub(label.ContentText, 1, 80))
			end
		end
		if instance:IsA("TextButton") or instance:IsA("TextBox") or instance:IsA("TextLabel") then
			read(instance)
		end
		for _, label in instance:GetDescendants() do
			if label:IsA("TextLabel") and isEffectivelyVisible(label) then
				read(label)
			end
		end
		for _, part in faceOf(instance) do
			for _, label in { part, table.unpack(part:GetDescendants()) } do
				if label:IsA("TextLabel") and holdsCenter(instance, label) and isEffectivelyVisible(label) then
					read(label)
				end
			end
		end
		return texts
	end

	local function guiLabel(instance): string?
		return guiTexts(instance)[1]
	end

	-- Whether a button only catches the presses beside other buttons, as one
	-- behind a window does.
	local function isCatcher(button, buttons): boolean
		if guiLabel(button) then
			return false
		end
		for _, other in buttons do
			if other ~= button and fits(other, button) and not fits(button, other) and holdsCenter(button, other) then
				return true
			end
		end
		return false
	end

	local guiInventory

	local function viewportCenter(): Vector2
		local camera = game:GetService("Workspace").CurrentCamera
		local size = if camera ~= nil then camera.ViewportSize else Vector2.new(0, 0)
		return viewportCutout() + Vector2.new(math.floor(size.X / 2), math.floor(size.Y / 2))
	end

	local function modalButtonShown(): boolean
		for _, root in { game:GetService("Players").LocalPlayer:FindFirstChildOfClass("PlayerGui"), game:GetService("CoreGui") } do
			for _, button in root:QueryDescendants("GuiButton[Modal = true]") do
				if isEffectivelyVisible(button) and guiCenterOnScreen(button, canvasOf(layerOf(button))) then
					return true
				end
			end
		end
		return false
	end

	-- While the game holds the mouse, as in first person, a press lands in the
	-- middle of the view wherever it was sent.
	local function mouseHeld(): boolean
		return UserInputService.MouseBehavior == Enum.MouseBehavior.LockCenter and not modalButtonShown()
	end

	-- What a click can reach while `target` cannot take one: the paths of the
	-- `ui` listing that nothing covers, those under the nearest ancestor of
	-- `target` first, or nil when there is none.
	local function clickableGuiPaths(target)
		if mouseHeld() or game:GetService("GuiService").MenuIsOpen then
			return nil
		end
		local inventory, instances = guiInventory({ limit = 500 })
		if inventory.ok ~= true then
			return nil
		end
		local distance = {}
		local ancestor, steps = target, 0
		while ancestor ~= nil do
			distance[ancestor] = steps
			ancestor = ancestor.Parent
			steps += 1
		end
		local candidates = {}
		for index, instance in ipairs(instances) do
			local shared = instance.Parent
			while shared ~= nil and distance[shared] == nil do
				shared = shared.Parent
			end
			candidates[index] = { index = index, distance = if shared ~= nil then distance[shared] else math.huge }
		end
		table.sort(candidates, function(a, b)
			if a.distance ~= b.distance then
				return a.distance < b.distance
			end
			return a.index < b.index
		end)
		local paths = {}
		for _, candidate in ipairs(candidates) do
			local instance = instances[candidate.index]
			if aimAtGui(instance).position and not isCatcher(instance, instances) then
				paths[#paths + 1] = inventory.items[candidate.index].p
				if #paths >= CLICKABLE_PATH_LIMIT then
					break
				end
			end
		end
		return if #paths > 0 then paths else nil
	end

	-- An element that is sliding or scaling in is read once it has kept its
	-- place and size for three frames, within two seconds: a window that skips
	-- a render leaves one frame's bounds unchanged mid-move. A gui in the world
	-- follows the camera and may never rest.
	local function awaitGuiRest(instance)
		if standsInWorld(layerOf(instance)) then
			return
		end
		local deadline = os.clock() + 2
		local still = 0
		repeat
			local position, size = instance.AbsolutePosition, instance.AbsoluteSize
			RunService.Heartbeat:Wait()
			still = if instance.AbsolutePosition == position and instance.AbsoluteSize == size then still + 1 else 0
		until still == 3 or os.clock() >= deadline
	end

	local function bareName(instance, words): string
		local name = string.gsub(string.lower(instance.Name), "%A", "")
		for _, word in words do
			name = string.gsub(name, word, "")
		end
		return name
	end

	-- A button that draws nothing goes by the name of what it lies in as well.
	-- The second result is whether it only leads back, which a menu may have
	-- beside its close button.
	local function closesMenu(button): (boolean, boolean?)
		local label = string.match(string.lower(guiLabel(button) or ""), "^%s*(.-)%s*$")
		for _, named in if draws(button) then { button } else { button, button.Parent } do
			local name = bareName(named, BUTTON_WORDS)
			if string.find(name, "close", 1, true) then
				return true
			end
			for _, labels in { CORE_GUI_DISMISS_LABELS, MENU_CLOSE_LABELS } do
				if table.find(labels, name) or table.find(labels, label) then
					return true
				end
			end
			if name == "back" or label == "back" then
				return true, true
			end
		end
		return false
	end

	local function standsBeside(button, panel): boolean
		local center = button.AbsolutePosition + button.AbsoluteSize / 2
		local low = panel.AbsolutePosition - button.AbsoluteSize * 2
		local high = panel.AbsolutePosition + panel.AbsoluteSize + button.AbsoluteSize * 2
		return center.X >= low.X and center.Y >= low.Y and center.X <= high.X and center.Y <= high.Y
	end

	-- The menu that is open over the game with what closes it, a hidden HUD, and
	-- as further results the element the menu stands in and whether that is a
	-- cover without a button before it.
	local function guiScreenNote(playerGui): (string?, any, boolean?)
		local canvas = canvasOf(nil)
		local shown, buttons, closers, backs, hud, hudShown = {}, {}, {}, {}, nil, false
		for _, object in playerGui:GetDescendants() do
			if not object:IsA("GuiObject") and not object:IsA("ScreenGui") then
				continue
			end
			if bareName(object, HUD_WORDS) == "hud" then
				hud = hud or object
				hudShown = hudShown or isEffectivelyVisible(object)
			end
			if
				object:IsA("GuiButton")
				and isEffectivelyVisible(object)
				and not standsInWorld(layerOf(object))
				and guiCenterOnScreen(object, canvas)
			then
				table.insert(shown, object)
			end
		end
		for _, button in shown do
			if not isCatcher(button, shown) then
				local closes, back = closesMenu(button)
				table.insert(if back then backs elseif closes then closers else buttons, button)
			end
		end
		table.move(backs, 1, #backs, #closers + 1, closers)
		local function reachable(candidates, scope, limit, panel): { string }
			local paths = {}
			for _, button in candidates do
				if #paths == limit then
					break
				end
				if
					(button == scope or button:IsDescendantOf(scope))
					and (panel == nil or standsBeside(button, panel))
					and aimAtGui(button).position
				then
					paths[#paths + 1] = guiOrdinalPath(playerGui, button)
				end
			end
			return paths
		end
		-- Whether a button stands before `cover`, or is it. The icons in the top
		-- bar stand before a loading screen as well.
		local function isAnswerable(cover): boolean
			for _, button in shown do
				local center = button.AbsolutePosition + button.AbsoluteSize / 2
				local hits = if center.Y < 0 then {} else playerGui:GetGuiObjectsAtPosition(center.X, center.Y)
				local at = table.find(hits, button)
				if at and at <= (table.find(hits, cover) or at) then
					return true
				end
			end
			return false
		end
		local function openMenu(): (string?, any, boolean?)
			local covered, cover, bare
			for _, hit in shownAtCenter(playerGui, canvas) do
				local share = screenShare(hit)
				if share < 0.05 then
					continue
				end
				local window = hit
				while share < COVER_SHARE and window.Parent:IsA("GuiObject") and fits(window.Parent, hit) do
					window = window.Parent
				end
				local inside = reachable(buttons, window, 4)
				local hiding = share > COVER_SHARE and hidesScreen(hit)
				local pictured = isPicture(hit) and hit.ImageTransparency < 1
				local drawn = hit.BackgroundTransparency < 1 or pictured and (share < COVER_SHARE or #inside > 0)
				if not drawn and not hiding then
					continue
				end
				local scope = hit
				while scope ~= playerGui do
					local close = reachable(closers, scope, 1, hit)[1]
					if close ~= nil then
						return `{guiOrdinalPath(playerGui, scope)} is open; inp click {close} closes it`, scope
					end
					scope = scope.Parent
				end
				if #inside > 0 and (covered == nil or share < COVER_SHARE and cover:IsDescendantOf(window)) then
					covered, cover, bare = `{guiOrdinalPath(playerGui, window)} is open; its buttons: {table.concat(inside, ", ")}`, window, false
				elseif covered == nil and hiding then
					local path = guiOrdinalPath(playerGui, hit)
					covered, cover = `{path} covers the screen`, hit
					bare = not isAnswerable(hit)
					if bare then
						covered ..= `; \`rbx wait -p 1 'not {path}'\` waits for the end of it`
						break
					end
				end
			end
			return covered, cover, bare
		end
		local menu, scope, bare = openMenu()
		local notes = { menu }
		if hud ~= nil and not hudShown then
			notes[#notes + 1] = `{guiOrdinalPath(playerGui, hud)} is hidden`
		end
		return if #notes > 0 then table.concat(notes, "; ") else nil, scope, bare
	end

	-- The path of what lies over the whole screen with no button before it.
	function api.coveredBy(): string?
		local playerGui = api.gui.root()
		local _, cover, bare = guiScreenNote(playerGui)
		return if bare then guiOrdinalPath(playerGui, cover) else nil
	end

	local function guiElements(playerGui)
		local elements = playerGui:GetDescendants()
		local standing = workspace:QueryDescendants("BillboardGui >> GuiObject, SurfaceGui >> GuiObject")
		return table.move(standing, 1, #standing, #elements + 1, elements)
	end

	local SHOWN_ALIKE = 8

	local function hasContent(object): boolean
		local function tells(instance): boolean
			return instance:IsA("GuiButton")
				or instance:IsA("TextBox")
				or instance:IsA("ScrollingFrame")
				or instance:IsA("TextLabel") and instance.Text ~= ""
		end
		if tells(object) then
			return true
		end
		for _, below in object:GetDescendants() do
			if tells(below) then
				return true
			end
		end
		return false
	end

	-- The windows and controls called `name` at any depth of `root` that have
	-- `property`: those the player sees, or all when none shows.
	local function namedInside(root, name: string, property: string?): { any }
		local named, shown = {}, {}
		for _, object in if root:FindFirstChild(name, true) then root:GetDescendants() else {} do
			if
				object.Name == name
				and (object:IsA("GuiObject") or object:IsA("LayerCollector"))
				and (property == nil or not object:FindFirstChild(property) and pcall(function()
					return object[property]
				end))
			then
				table.insert(if isEffectivelyVisible(object) then shown else named, object)
			end
		end
		return if #shown > 0 then shown else named
	end

	-- What `pathText` names, from PlayerGui unless it starts at another root
	-- (StarterGui holds what the player's copy was made of):
	-- the instances its segments lead to, and the index of the first segment
	-- that named nothing under them, past the last when all did. The last name,
	-- or the one before a property, is found at any depth of what stands before
	-- it, alone at any depth of the GUI.
	local function locate(pathText: string)
		local localPlayer = game:GetService("Players").LocalPlayer
		local playerGui = localPlayer:FindFirstChildOfClass("PlayerGui")
		local segments = splitAutomationPath(pathText)
		local first = parseGuiSegment(segments[1])
		local roots = {
			game = game,
			Workspace = workspace,
			workspace = workspace,
			LocalPlayer = localPlayer,
			me = localPlayer,
			PlayerGui = playerGui,
			StarterGui = playerGui,
		}
		local root = roots[first]
		if root == nil and #sameNameChildren(playerGui, first) == 0 then
			root = if first == "Character" then localPlayer.Character
				elseif first == "Camera" then workspace.CurrentCamera
				else game:FindFirstChild(first)
		end
		local found = { root = root or playerGui, nodes = { root or playerGui }, segments = segments, index = if root then 2 else 1 }
		while found.index <= #segments do
			local name, ordinal = parseGuiSegment(segments[found.index])
			local matches = {}
			for _, node in found.nodes do
				local named = if name == "LocalPlayer" and node.ClassName == "Players"
					then { localPlayer }
					elseif name == "Character" and node.ClassName == "Player" then { node.Character }
					else sameNameChildren(node, name)
				if ordinal then
					named = { named[ordinal] }
				end
				table.move(named, 1, #named, #matches + 1, matches)
			end
			if #matches == 0 and ordinal == nil and #segments - found.index <= 1 then
				for _, node in found.nodes do
					local isProperty = pcall(function()
						return node[name]
					end)
					if found.index == 1 or not isProperty and (node:IsA("GuiObject") or node:IsA("LayerCollector")) then
						local inside = namedInside(node, name, segments[found.index + 1])
						table.move(inside, 1, #inside, #matches + 1, matches)
					end
				end
			end
			if #matches == 0 then
				break
			end
			found.nodes = matches
			found.index += 1
		end
		return found
	end

	-- What a game keeps on `object`: its leaderstats and the names of its
	-- attributes.
	local function valuesOn(object): { any }
		local names = {}
		for name in object:GetAttributes() do
			if not string.find(name, "^RBX") and not string.find(name, "^_") then
				table.insert(names, name)
			end
		end
		table.sort(names)
		local stats = object:FindFirstChild("leaderstats")
		local values = if stats then stats:GetChildren() else {}
		return table.move(names, 1, #names, #values + 1, values)
	end

	-- The paths of up to eight of `candidates`, the children of `object` and the
	-- names of its attributes, those called like `name` first. What lays out or
	-- decorates an element is named only for a name like its own.
	local function nearby(object, name: string, candidates: { any }): string
		local wanted = string.lower(name)
		local close, others = {}, {}
		for _, candidate in candidates do
			local other = string.lower(if type(candidate) == "string" then candidate else candidate.Name)
			local alike = string.find(other, wanted, 1, true) or string.find(wanted, other, 1, true)
			if alike or type(candidate) == "string" or not candidate:IsA("UIBase") then
				table.insert(if alike then close else others, candidate)
			end
		end
		table.move(others, 1, #others, #close + 1, close)
		local paths = {}
		for index = 1, math.min(#close, 8) do
			local candidate = close[index]
			paths[index] = if type(candidate) == "string" then `{pathOf(object)}@{candidate}` else pathOf(candidate)
		end
		return if #paths > 0 then `. Nearby: {table.concat(paths, ", ")}` else ""
	end

	-- An attribute of `object`, or what a player's leaderstats show under that name.
	local function attributeOf(object, name: string): any
		local value = object:GetAttribute(name)
		local stats = if value == nil and object:IsA("Player") then object:FindFirstChild("leaderstats") else nil
		local stat = if stats then stats:FindFirstChild(name) else nil
		return if stat and stat:IsA("ValueBase") then stat.Value else value
	end

	local function noAttribute(object, name: string): string
		local path = pathOf(object)
		local okRead, value = pcall(function()
			return object[name]
		end)
		return if okRead and value ~= nil
			then `{path} has no attribute {name}; read {path}.{name}`
			else `{path} has no attribute {name}{nearby(object, name, valuesOn(object))}`
	end

	local function absence(found): string
		local parent, root = found.nodes[1], found.root
		local segment = found.segments[found.index]
		local name = parseGuiSegment(segment)
		local candidates = if parent:IsA("Player") then valuesOn(parent) else {}
		local children = parent:GetChildren()
		table.move(children, 1, #children, #candidates + 1, candidates)
		local under = if parent == root then root.Name else guiOrdinalPath(root, parent)
		local elsewhere = root ~= game and root:FindFirstChild(name, true)
		return `Path segment '{segment}' matched nothing under {under}{nearby(parent, name, candidates)}{if elsewhere then `. Elsewhere: {pathOf(elsewhere)}` else ""}`
	end

	local function findGui(params): (any, any)
		local pathText = tostring(params.path or "")
		local scope, label = string.match(pathText, "^(.-)::(.+)$")
		if label then
			local inventory, instances = guiInventory({ path = scope, label = label })
			if not inventory.ok then
				return nil, inventory
			end
			if #instances == 0 then
				local _, unseen = guiInventory({ path = scope, label = label, includeOffscreen = true })
				instances = if #unseen == 1 then unseen else instances
			end
			local named = {}
			for _, instance in instances do
				table.insert(named, if guiLabel(instance) == label then instance else nil)
			end
			instances = if #named == 1 then named else instances
			if #instances ~= 1 then
				return nil, { ok = false, absent = #instances == 0, error = `Expected one visible control labeled '{label}' under {scope}, found {#instances}. Run rbx ui "{if string.find(scope, "^PlayerGui") or string.find(scope, "^[Ww]orkspace") then scope else `PlayerGui.{scope}`}"` }
			end
			return instances[1], 1
		end
		local localPlayer = game:GetService("Players").LocalPlayer
		if localPlayer == nil then
			return nil, { ok = false, error = "LocalPlayer is not available" }
		end
		local playerGui = localPlayer:FindFirstChildOfClass("PlayerGui")
		if playerGui == nil then
			return nil, { ok = false, error = "PlayerGui is not available" }
		end
		local idText = tostring(params.id or string.match(pathText, "^#(.+)$") or "")
		if idText ~= "" then
			for _, element in guiElements(playerGui) do
				if element:IsA("GuiObject") and getInstanceDebugId(element) == idText then
					return element, 1
				end
			end
			return nil, { ok = false, absent = true, error = `No GUI element has id {idText}` }
		end
		if pathText == "" then
			return nil, { ok = false, error = "Missing gui path or id" }
		end
		local found = locate(pathText)
		if found.index <= #found.segments then
			local parent, root = found.nodes[1], found.root
			local under = if parent == root then root.Name else guiOrdinalPath(root, parent)
			return nil, {
				ok = false,
				absent = true,
				error = `{absence(found)}. Run rbx ui "{if parent == root or root == game then under else `{root.Name}.{under}`}"`,
			}
		end
		if #found.nodes > 64 then
			return nil, {
				ok = false,
				error = `Path '{pathText}' is too ambiguous ({#found.nodes} matches); add [n] ordinals`,
			}
		end

		local candidates = {}
		for _, node in found.nodes do
			if node:IsA("GuiObject") then
				candidates[#candidates + 1] = node
			end
		end
		if #candidates == 0 then
			return nil, { ok = false, error = ("Path '%s' matched no GuiObject"):format(pathText) }
		end

		local matchedCount = #candidates
		local current
		if matchedCount == 1 then
			current = candidates[1]
		else
			local visibleCandidates = {}
			for _, candidate in ipairs(candidates) do
				if isEffectivelyVisible(candidate) then
					visibleCandidates[#visibleCandidates + 1] = candidate
				end
			end
			if #visibleCandidates == 1 then
				current = visibleCandidates[1]
			else
				local pool = if #visibleCandidates > 0 then visibleCandidates else candidates
				local listing = {}
				local candidateInfos = {}
				for _, candidate in ipairs(pool) do
					local candidateId = getInstanceDebugId(candidate)
					local candidateVisible = isEffectivelyVisible(candidate)
					local candidatePath = pathOf(candidate)
					local labelText = guiLabel(candidate)
					listing[#listing + 1] = ("%s (visible=%s, id=%s)"):format(
						if labelText then candidatePath .. " " .. labelText else candidatePath,
						tostring(candidateVisible),
						tostring(candidateId)
					)
					candidateInfos[#candidateInfos + 1] = {
						ordinalPath = candidatePath,
						id = candidateId,
						visible = candidateVisible,
						className = candidate.ClassName,
					}
				end
				local reason = if #visibleCandidates == 0
					then "none of them is visible"
					else ("%d of them are visible"):format(#visibleCandidates)
				return nil, {
					ok = false,
					error = ("Path '%s' matched %d elements and %s. Disambiguate with [n] ordinals or press by id: %s"):format(
						pathText,
						matchedCount,
						reason,
						table.concat(listing, "; ")
					),
					absent = #visibleCandidates == 0,
					candidates = candidateInfos,
				}
			end
		end
		return current, matchedCount
	end

	local function visibleAlone(nodes)
		local shown = {}
		for _, node in nodes do
			if isEffectivelyVisible(node) then
				table.insert(shown, node)
			end
		end
		return if #shown == 1 then shown else nodes
	end

	-- What `text` names on this client, each with the `object` it stands for,
	-- or with the `value` of the property or attribute the text ends in
	-- (`Shop.Title.Text`, `LocalPlayer@Coins`); or why it names nothing, with
	-- the parent and the name of the child that is missing there.
	local function readings(text: string): ({ any }?, string?, any)
		local base, attribute = string.match(text, "^(.*[^\\%.:])@([^@]+)$")
		base = base or text
		local nodes, names = {}, {}
		if string.find(base, "::", 1, true) or string.sub(base, 1, 1) == "#" then
			local target, missing = findGui({ path = base })
			if target == nil then
				return nil, missing.error
			end
			nodes = { target }
		else
			local found = locate(base)
			nodes = visibleAlone(found.nodes)
			table.move(found.segments, found.index, #found.segments, 1, names)
			if #names > 0 and (attribute or not pcall(function()
				return (nodes[1] :: any)[unescapePathSegment(names[1])]
			end)) then
				local name = parseGuiSegment(found.segments[found.index])
				local problem = absence(found)
				return nil, problem, {
					problem = problem,
					parent = found.nodes[1]:GetFullName(),
					name = name,
					unrooted = if found.index == 1 then { name = name, member = names[2] } else nil,
				}
			end
		end
		local results = {}
		for index = 1, math.min(#nodes, 12) do
			local node = nodes[index]
			local reading: any = { path = pathOf(node), object = node }
			local value: any = node
			for _, name in names do
				local plain = unescapePathSegment(name)
				local readable, inner = pcall(function()
					return value[plain]
				end)
				if not readable or type(inner) == "function" then
					return nil, `{reading.path} ({node.ClassName}) has no {table.concat(names, ".")}`
				end
				value = inner
			end
			if attribute then
				reading.path ..= `@{attribute}`
				reading.object, reading.value = nil, attributeOf(node, attribute)
				reading.absent = if reading.value == nil then noAttribute(node, attribute) else nil
			elseif typeof(value) == "Instance" then
				reading.object = value
			elseif #names > 0 then
				reading.path ..= `.{table.concat(names, ".")}`
				reading.object, reading.value = nil, value
			end
			table.insert(results, reading)
		end
		return results
	end

	local function describe(object): string
		if object:IsA("GuiObject") then
			local canvas = canvasOf(layerOf(object))
			local hidden = guiNotVisibleReason(object, canvas)
			local size = object.AbsoluteSize
			local center = object.AbsolutePosition + canvas.inset + size / 2
			if canvas.inWorld and not canvas.hidden then
				center, size = guiPlace(object, canvas)
			end
			local label = guiLabel(object)
			local drawn = `{if label then `'{label}' ` else ""}{math.round(size.X)}x{math.round(size.Y)}@{math.round(center.X)},{math.round(center.Y)}`
			return if hidden then `hidden: {hidden}; {drawn}` else `shown {drawn}{coverNote(object)}`
		elseif object:IsA("LayerCollector") then
			return if object.Enabled then `shown{coverNote(object)}` else "hidden: it has Enabled=false"
		elseif object:IsA("PVInstance") then
			local position = object:GetPivot().Position
			return ("%s at %.1f,%.1f,%.1f"):format(object.ClassName, position.X, position.Y, position.Z)
		end
		return object.ClassName
	end

	local function plainValue(value)
		if type(value) == "number" and math.abs(value) < 1e15 then
			return math.round(value * 1000) / 1000
		elseif type(value) == "string" or type(value) == "boolean" then
			return value
		end
		return if typeof(value) == "Color3" then "#" .. value:ToHex() else tostring(value)
	end

	local function read(text: string)
		local found, problem = readings(text)
		if found == nil then
			return `missing: {problem}`
		end
		local values = {}
		for _, reading in found do
			local object = reading.object
			if object and object:IsA("ValueBase") then
				reading.value = object.Value
			end
			values[reading.path] = if object and not object:IsA("ValueBase") then describe(object)
				elseif reading.absent then `missing: {reading.absent}`
				else plainValue(reading.value)
		end
		return if #found == 1 then values[found[1].path] else values
	end

	local function shownAs(value): string
		return if type(value) == "string" then `'{string.sub(value, 1, 80)}'` else tostring(value)
	end

	local ORDER = {
		["<"] = function(a, b) return a < b end,
		["<="] = function(a, b) return a <= b end,
		[">"] = function(a, b) return a > b end,
		[">="] = function(a, b) return a >= b end,
	}

	local function compares(value, operator: string, literal: string): boolean
		local quoted = string.match(literal, '^"(.*)"$') or string.match(literal, "^'(.*)'$")
		local wanted = quoted or literal
		if operator == "~" then
			return string.find(tostring(value), wanted, 1, true) ~= nil
		end
		local number, limit = tonumber(value), if quoted then nil else tonumber(literal)
		if ORDER[operator] then
			return number ~= nil and limit ~= nil and ORDER[operator](number, limit)
		end
		local equal = tostring(value) == wanted
			or number ~= nil and number == limit
			or typeof(value) == "EnumItem" and value.Name == wanted
		return equal == (operator == "=" or operator == "==")
	end

	-- Whether `part` holds now, what stands instead when it does not, and the
	-- child its path does not find.
	local function holds(part: string): (boolean, string, any)
		local negated = string.match(part, "^not%s+(.+)$")
		local path, operator, literal = string.match(negated or part, "^(.-[^\\%s])%s*([=~<>!]=?)%s*(.+)$")
		if operator == nil or operator == "!" then
			path, operator = negated or part, nil
			-- What is visible in a hidden menu is not on the screen.
			path = string.match(path, "^(.+)%.Visible$") or path
		end
		local isNil = if literal == "nil" and operator then operator == "=" or operator == "==" else nil
		local found, problem, missing = readings(path)
		if found == nil then
			local met = (isNil == true) == (negated == nil)
			return met, if met then `{path} is not there` else problem :: string, missing
		end
		local met, state = false, ""
		for _, reading in found do
			local object = reading.object
			local value = reading.value
			if isNil ~= nil then
				met = ((object or value) == nil) == isNil
				state = if reading.absent and not met
					then reading.absent
					else `{reading.path} is {if object then "there" else shownAs(value)}`
			elseif operator then
				if object then
					local readable, held = pcall(function()
						return if object:IsA("ValueBase") then object.Value else object.Text
					end)
					if not readable then
						error(`{reading.path} is a {object.ClassName}: compare one of its properties, for example {reading.path}.Visible=true`, 0)
					end
					value = held
				end
				met = compares(value, operator, literal)
				state = reading.absent or `{reading.path} is {shownAs(value)}`
			elseif object == nil then
				met = value ~= nil and value ~= false
				state = reading.absent or `{reading.path} is {shownAs(value)}`
			else
				local hidden = if object:IsA("GuiObject")
					then guiNotVisibleReason(object, canvasOf(layerOf(object)))
					elseif object:IsA("LayerCollector") and not object.Enabled then "it has Enabled=false"
					else nil
				met = hidden == nil
				state = if hidden then `{reading.path} is not visible: {hidden}` else `{reading.path} is there`
			end
			if met then
				break
			end
		end
		return met == (negated == nil), state
	end

	-- `text` at each `separator` that another path follows: a label may hold the
	-- word too.
	local function splitPaths(text: string, separator: string): { string }
		local parts, from = {}, 1
		local start, finish = string.find(text, separator, 1, true)
		while start do
			local words = string.match(text, "^%s*%S+%s*%S*", finish + 1) or ""
			if string.find(words, "[%.@=<>~]") or string.find(words, "^%s*not%s") then
				table.insert(parts, string.sub(text, from, start - 1))
				from = finish + 1
			end
			start, finish = string.find(text, separator, finish + 1, true)
		end
		table.insert(parts, string.sub(text, from))
		return parts
	end

	-- Whether a condition such as `Trade.Window and Trade.Ask.Text~=""` holds:
	-- the alternative that does, or nil, with what stands, the child that the
	-- last path looked at does not find, and whether there are alternatives.
	local function meets(condition: string): (string?, string, any, boolean)
		local state, missing = "", nil
		local alternatives = {}
		for written in string.gmatch(condition, "[^|]+") do
			for _, alternative in splitPaths(written, " or ") do
				table.insert(alternatives, string.match(alternative, "^%s*(.-)%s*$") :: string)
			end
		end
		for _, alternative in alternatives do
			local met = true
			for _, part in splitPaths(alternative, " and ") do
				if met then
					met, state, missing = holds(part)
				end
			end
			if met then
				return alternative, state, missing, false
			end
		end
		return nil, state, missing, #alternatives > 1
	end

	-- What a listing opens of `parent`: its children, but of more than
	-- `SHOWN_ALIKE` that share a name and a class and hold nothing to read or to
	-- press only the first, with how many they are.
	local function childrenToList(parent): ({ any }, { [any]: number })
		local named = {}
		for _, child in parent:GetChildren() do
			local alike = named[child.Name] or {}
			named[child.Name] = alike
			table.insert(alike, child)
		end
		local counts = {}
		for _, alike in named do
			local first = alike[1]
			local folds = #alike > SHOWN_ALIKE
			for _, child in if folds then alike else {} do
				folds = folds and child.ClassName == first.ClassName and not hasContent(child)
			end
			counts[first] = if folds then #alike else nil
		end
		local listed = {}
		for _, child in parent:GetChildren() do
			local first = named[child.Name][1]
			if child == first or counts[first] == nil then
				table.insert(listed, child)
			end
		end
		return listed, counts
	end

	-- The `ui` listing and, as a second result, the instance behind each item:
	-- the elements a player can press or type into, or for a path without a
	-- label that instance and everything below it, nearest levels first, each
	-- with those of `params.properties` it changed from its class's default.
	function guiInventory(params)
		local limit = math.max(tonumber(params.limit) or 200, 1)
		local localPlayer = game:GetService("Players").LocalPlayer
		if localPlayer == nil then
			return { ok = false, error = "LocalPlayer is not available" }
		end
		local playerGui = localPlayer:FindFirstChildOfClass("PlayerGui")
		if playerGui == nil then
			return { ok = false, error = "PlayerGui is not available" }
		end
		local canvasByLayer = {}
		local visibilityByInstance = { [playerGui] = true }
		local layerByInstance = { [playerGui] = false }
		local pathByInstance = { [playerGui] = "", [workspace] = "Workspace" }
		local ordinalSegmentByInstance = {}
		local ordinalReadyByParent = {}
		local clipByInstance = {}
		local clipReadyByInstance = {}

		local function inventoryVisibility(instance)
			local cached = visibilityByInstance[instance]
			if cached ~= nil then
				return cached, layerByInstance[instance] or nil
			end
			local parent = instance.Parent
			if not parent then
				return false, nil
			end
			local parentVisible, layer = inventoryVisibility(parent)
			local visible = parentVisible
			if instance:IsA("LayerCollector") then
				layer = instance
				visible = instance.Enabled
			elseif instance:IsA("GuiObject") then
				visible = parentVisible and layer ~= nil and instance.Visible
			end
			visibilityByInstance[instance] = visible
			layerByInstance[instance] = layer or false
			return visible, layer
		end

		local function ensureOrdinalSegments(parent)
			if ordinalReadyByParent[parent] then
				return
			end
			ordinalReadyByParent[parent] = true
			local children = parent:GetChildren()
			local totals = {}
			for _, child in ipairs(children) do
				totals[child.Name] = (totals[child.Name] or 0) + 1
			end
			local positions = {}
			for _, child in ipairs(children) do
				local name = child.Name
				positions[name] = (positions[name] or 0) + 1
				local escapedName = BridgeRun.escapeSegment(name)
				ordinalSegmentByInstance[child] = if totals[name] > 1 or name == ""
					then ("%s[%d]"):format(escapedName, positions[name])
					else escapedName
			end
		end

		local function inventoryPath(instance)
			local cached = pathByInstance[instance]
			if cached then
				return cached
			end
			local parent = instance.Parent
			if not parent then
				return instance.Name
			end
			ensureOrdinalSegments(parent)
			local parentPath = inventoryPath(parent)
			local segment = ordinalSegmentByInstance[instance] or instance.Name
			local path = if parentPath == "" then segment else parentPath .. "." .. segment
			pathByInstance[instance] = path
			return path
		end

		local function inheritedClip(instance)
			if clipReadyByInstance[instance] then
				local cached = clipByInstance[instance]
				return if cached then cached else nil
			end
			clipReadyByInstance[instance] = true
			local parent = instance.Parent
			local clip = if parent then inheritedClip(parent) else nil
			if parent and parent:IsA("GuiObject") and (parent.ClipsDescendants or parent:IsA("ScrollingFrame")) then
				local position = parent.AbsolutePosition
				local size = parent.AbsoluteSize
				local nextClip = {
					left = position.X,
					top = position.Y,
					right = position.X + size.X,
					bottom = position.Y + size.Y,
				}
				if clip then
					nextClip.left = math.max(nextClip.left, clip.left)
					nextClip.top = math.max(nextClip.top, clip.top)
					nextClip.right = math.min(nextClip.right, clip.right)
					nextClip.bottom = math.min(nextClip.bottom, clip.bottom)
				end
				clip = nextClip
			end
			clipByInstance[instance] = clip or false
			return clip
		end

		local items = {}
		local instances = {}
		local truncated = false
		local includeOffscreen = params.includeOffscreen == true or params.includeOffScreen == true
		local scope = playerGui
		local hierarchy = params.path ~= nil and params.label == nil
		local maxDepth = params.depth or 1000
		local include = params.include or {}
		local function wants(field)
			return table.find(include, field) ~= nil
		end
		if params.path and string.find(params.path, "^#") or hierarchy and string.find(params.path, "::", 1, true) then
			local target, missing = findGui(params)
			if target == nil then
				return missing
			end
			scope = target
		elseif params.path and params.path ~= "" then
			for i, segment in splitAutomationPath(params.path) do
				if i == 1 and (segment == "PlayerGui" or segment == "StarterGui") then continue end
				local name, ordinal = parseGuiSegment(segment)
				local matches = sameNameChildren(scope, name)
				local serviceName = if name == "workspace" then "Workspace" else name
				local service = if i == 1 and #matches == 0 then game:FindFirstChild(serviceName) else nil
				if service then
					scope = service
					pathByInstance[service] = segment
					continue
				end
				if (#matches > 1 and not ordinal) or not matches[ordinal or 1] then
					local children = {}
					for _, child in scope:GetChildren() do
						if #children >= 8 then break end
						table.insert(children, inventoryPath(child))
					end
					return { ok = false, absent = not matches[ordinal or 1], error = `Cannot resolve '{segment}' under {scope:GetFullName()}. Nearby: {table.concat(children, ", ")}. Run rbx ui PlayerGui` }
				end
				scope = matches[ordinal or 1]
			end
		end
		local defaultsByClass = {}
		local function classDefaults(className)
			local defaults = defaultsByClass[className]
			if defaults == nil then
				defaults = {}
				defaultsByClass[className] = defaults
				local created, fresh = pcall(Instance.new, className)
				for _, name in if created then params.properties or {} else {} do
					local readable, value = pcall(function()
						return fresh[name]
					end)
					if readable and not (name == "Transparency" and fresh:IsA("GuiObject")) then
						defaults[name] = value
					end
				end
			end
			return defaults
		end

		local function changedProperties(instance)
			local changed = {}
			for name, default in classDefaults(instance.ClassName) do
				local value = instance[name]
				if not runtimeContext.valuesEqual(value, default) then
					local serialized, encoded = pcall(runtimeContext.serializeValue, value)
					changed[name] = if serialized then encoded else typeof(value)
				end
			end
			return changed
		end

		local listed
		if hierarchy then
			listed = { scope }
		elseif params.path then
			listed = scope:GetDescendants()
			table.insert(listed, 1, scope)
		else
			listed = guiElements(playerGui)
		end
		local indexByInstance, alikeByInstance = {}, {}
		for _, descendant in ipairs(listed) do
			if not hierarchy and not descendant:IsA("GuiButton") and not descendant:IsA("TextBox") then
				continue
			end
			local isGuiObject = descendant:IsA("GuiObject")
			local visible, layer = inventoryVisibility(descendant)
			if not hierarchy and not visible then
				continue
			end
			local absSize = if isGuiObject then descendant.AbsoluteSize else Vector2.zero
			if not hierarchy and (absSize.X <= 0 or absSize.Y <= 0) then
				continue
			end
			local depth = 0
			local ancestor = descendant
			while ancestor and ancestor ~= scope do
				depth += 1
				ancestor = ancestor.Parent
			end
			if depth > maxDepth then continue end
			local canvas = if layer then canvasByLayer[layer] or canvasOf(layer) else nil
			if layer then
				canvasByLayer[layer] = canvas
			end
			local onScreen = isGuiObject and canvas ~= nil and guiCenterOnScreen(descendant, canvas)
			if not hierarchy and not includeOffscreen and not onScreen then
				continue
			end
			if params.label and not table.find(guiTexts(descendant), params.label) then continue end
			if #items >= limit then
				truncated = true
				break
			end
			local item: any = {
				p = inventoryPath(descendant),
				c = descendant.ClassName,
				t = if isGuiObject then guiLabel(descendant) else nil,
				id = getInstanceDebugId(descendant),
			}
			if hierarchy then
				indexByInstance[descendant] = #items
				item.n, item.depth, item.parent = descendant.Name, depth, indexByInstance[descendant.Parent]
				item.props = changedProperties(descendant)
				local children, counts = childrenToList(descendant)
				local opens = depth < maxDepth and (depth == 0 or not descendant:IsA("ViewportFrame"))
				local opened = if opens then math.min(#children, limit - #listed) else 0
				table.move(children, 1, opened, #listed + 1, listed)
				item.alike = alikeByInstance[descendant]
				local more = 0
				for at, child in children do
					alikeByInstance[child] = counts[child]
					more += if at > opened then counts[child] or 1 else 0
				end
				if more > 0 then
					item.more = more
					truncated = truncated or opens
				end
			end
			items[#items + 1] = item
			instances[#items] = descendant
			if not isGuiObject then
				item.reason = if descendant == layer then canvas.hidden else nil
				continue
			end
			if canvas and not canvas.hidden then
				local center, size, away = guiPlace(descendant, canvas)
				if away > 0 then
					absSize = size
					item.x = math.floor(center.X + 0.5)
					item.y = math.floor(center.Y + 0.5)
				end
			end
			item.w = math.floor(absSize.X + 0.5)
			item.h = math.floor(absSize.Y + 0.5)
			if canvas and (hierarchy or wants("visibility")) then
				item.depth, item.visible, item.onScreen = depth, visible, onScreen
				item.reason = guiNotVisibleReason(descendant, canvas)
				item.clip = if canvas.inWorld then nil else inheritedClip(descendant)
				item.displayOrder = if layer:IsA("ScreenGui") then layer.DisplayOrder else nil
				item.zIndex = descendant.ZIndex
			end
			if wants("layout") then
				item.order = descendant.LayoutOrder
				local grid = descendant:FindFirstChildWhichIsA("UIGridStyleLayout")
				if grid then
					item.content = { grid.AbsoluteContentSize.X, grid.AbsoluteContentSize.Y }
					if grid:IsA("UIGridLayout") then
						item.cell = { grid.AbsoluteCellSize.X, grid.AbsoluteCellSize.Y }
						item.grid = { grid.AbsoluteCellCount.X, grid.AbsoluteCellCount.Y }
					end
				end
			end
			if wants("canvas") and descendant:IsA("ScrollingFrame") then
				item.canvas = { descendant.AbsoluteCanvasSize.X, descendant.AbsoluteCanvasSize.Y }
				item.window = { descendant.AbsoluteWindowSize.X, descendant.AbsoluteWindowSize.Y }
			end
			if wants("overlaps") and onScreen then
				local hits = {}
				for _, other in playerGui:GetGuiObjectsAtPosition(item.x - canvas.inset.X, item.y - canvas.inset.Y) do
					if other ~= descendant then
						table.insert(hits, inventoryPath(other))
					end
					if #hits == 5 then break end
				end
				item.overlaps = hits
			end
		end
		return {
			ok = true,
			items = items,
			count = #items,
			truncated = truncated,
			screen = if wants("screen") then (guiScreenNote(playerGui)) else nil,
		},
			instances,
			scope
	end

	-- A window that was minimized before it ever had a size gives the game a
	-- screen of 1x1, on which nothing stands where a player would see it.
	local function withoutSize(): boolean
		local camera = game:GetService("Workspace").CurrentCamera
		return camera ~= nil and (camera.ViewportSize.X <= 1 or camera.ViewportSize.Y <= 1)
	end

	function api.getGuiInventory(params)
		local result, _, scope = guiInventory(params)
		if scope and params.look then
			local ok, looks = pcall(runtimeContext.lookAt, scope)
			result.looksWrong = if ok and #looks.lines > 0 then looks.lines else nil
		end
		result.withoutSize = withoutSize() or nil
		return result
	end

	api.guiScreenArea = guiScreenArea
	api.pathOf = pathOf
	-- What the last input pressed, and when its last action was sent.
	local lastPress: any = {}

	local previews = {}
	function api.previewOf(token)
		return previews[token]
	end
	local function resolveGui(root, path)
		local node = root
		path = string.match(path, "^.-%f[%w]PlayerGui%.(.+)$") or path
		for i, segment in splitAutomationPath(path) do
			local name, ordinal = parseGuiSegment(segment)
			if i == 1 and (name == root.Name or name == root.ClassName) then continue end
			local matches = sameNameChildren(node, name)
			if (not ordinal and #matches ~= 1) or not matches[ordinal or 1] then
				error(`Cannot resolve '{segment}' under {node:GetFullName()}. Add [n] ordinals or check rbx ui`, 0)
			end
			node = matches[ordinal or 1]
		end
		return node
	end
	api.resolveGui = resolveGui

	-- The topmost element that is drawn at a point of the screen, given as its
	-- share of the width and height.
	function api.elementAt(across: number, down: number): Instance?
		local player = game:GetService("Players").LocalPlayer
		local shown = player and player:FindFirstChildOfClass("PlayerGui") or game:GetService("StarterGui")
		local insetX, insetY, screen = guiScreenArea()
		for _, hit in shown:GetGuiObjectsAtPosition(across * screen.X - insetX, down * screen.Y - insetY) do
			if draws(hit) and isEffectivelyVisible(hit) then
				return hit
			end
		end
		return nil
	end

	-- Whether rbx put it into the running place: what its modules name is no
	-- sign of the game.
	local function isOwn(instance): boolean
		return string.sub(instance.Name, 1, #RUN_MODULES_NAME) == RUN_MODULES_NAME or instance.Parent.Name == RUN_MODULES_NAME
	end

	-- A child that scripts only wait for is in none of what makes it when
	-- `awaited` leaves out the names their `WaitForChild` calls give.
	local function placeText(awaited: boolean?)
		local names, classes, spelled, moves, unread = {}, {}, {}, false, false
		for _, service in game:GetChildren() do
			local readable, class = pcall(function()
				return service.ClassName
			end)
			if
				not readable
				or string.find(class, "Core") ~= nil
				or string.find(class, "Roblox") ~= nil
				or string.find(class, "Plugin") ~= nil
			then
				continue
			end
			for _, instance in service:GetDescendants() do
				if isOwn(instance) then
					continue
				end
				names[instance.Name] = instance
				classes[instance.ClassName] = instance
				for _, value in instance:GetAttributes() do
					if type(value) == "string" then
						spelled[value] = true
					end
				end
				if instance:IsA("StringValue") then
					spelled[instance.Value] = true
				elseif instance:IsA("LuaSourceContainer") then
					local source = string.lower(instance.Source)
					if awaited then
						source = string.gsub(source, "waitforchild%s*%b()", "")
					end
					spelled[source] = true
					unread = unread or source == ""
					if instance:FindFirstAncestor("PlayerModule") == nil then
						for _, pattern in PLAYER_MOVES do
							moves = moves or string.find(source, pattern) ~= nil
						end
					end
				end
			end
		end
		local lines = {}
		for _, set in { names, spelled } do
			for text in set do
				lines[#lines + 1] = text
			end
		end
		return {
			names = names,
			classes = classes,
			moves = moves,
			unread = unread and RunService:IsServer(),
			text = string.lower(table.concat(lines, "\n")),
		}
	end

	local function nameMayAppear(place, name, parent, seconds): boolean
		local players = game:GetService("Players")
		local function spells(text): boolean
			return string.find(place.text, text, 1, true) ~= nil
		end
		if place.loads == nil then
			place.loads = spells("loadasset") or string.find(place.text, "require%s*%(%s*%d") ~= nil
			place.fetches = spells("getasync") or spells("jsondecode")
			place.quoted = string.gsub(place.text, "getpropertychangedsignal%s*%b()", "")
		end
		if
			place.unread
			or place.names[name] ~= nil
			or table.find(ENGINE_NAMES, name) ~= nil
			or parent == players
			or place.loads
			or (seconds < OUTSIDE_NAMES_SECONDS and not (parent and parent:IsA("PlayerGui")) and place.fetches)
		then
			return true
		end
		local joined = players:GetPlayers()
		for _, player in joined do
			if player.Character == nil or player.Character == parent then
				return true
			end
		end
		if #joined == 0 then
			return true
		end
		for _, instance in place.classes do
			if pcall(function()
				return instance[name]
			end) then
				return string.find(place.quoted, `["'\`]{string.lower(name)}["'\`]`) ~= nil
			end
		end
		local words = string.gsub(string.gsub(name, "(%l)(%u)", "%1 %2"), "(%u)(%u%l)", "%1 %2")
		for word in string.gmatch(words, "%a+") do
			if not spells((string.gsub(string.lower(word), "(.)s$", "%1"))) then
				return false
			end
		end
		return true
	end

	local function missingOnClient(found, wholePlace)
		local workspaceService = game:GetService("Workspace")
		local path = found:GetFullName()
		if found:IsA("PlayerGui") then
			return `a client has only its own PlayerGui; wait with -p {found.Parent.Name}`, true
		elseif
			found:IsDescendantOf(game:GetService("ServerStorage"))
			or found:IsDescendantOf(game:GetService("ServerScriptService"))
		then
			return `only the server has {path}`, true
		end
		local body = if found:IsA("PVInstance") then found else found:FindFirstAncestorWhichIsA("PVInstance")
		local group, ancestor = body, body
		while ancestor ~= nil and ancestor ~= workspaceService do
			local mode = if ancestor:IsA("Model") then ancestor.ModelStreamingMode.Name else ""
			if string.find(mode, "Persistent", 1, true) then
				ancestor = nil
				break
			elseif mode == "Atomic" then
				group = ancestor
			end
			ancestor = ancestor.Parent
		end
		if not workspaceService.StreamingEnabled or ancestor == nil or group == workspaceService then
			return `{path} exists on the server but not on this client`, false
		end
		local center, size
		if group:IsA("Model") then
			center, size = group:GetBoundingBox()
		else
			center, size = group.CFrame, group.Size
		end
		local distance, standing = math.huge, true
		for _, player in game:GetService("Players"):GetPlayers() do
			local focus = player.ReplicationFocus or (player.Character and player.Character.PrimaryPart)
			if focus == nil then
				standing = false
				continue
			end
			distance = math.min(distance, (focus.Position - center.Position).Magnitude - size.Magnitude / 2)
			standing = standing and focus.AssemblyLinearVelocity.Magnitude < 1
		end
		local at = center.Position
		return `{path} exists on the server but is not streamed in on this client; bring the player near it with rbx go --pos {math.round(at.X)},{math.round(at.Y)},{math.round(at.Z)} --tp, or read it on the server`,
			standing and distance > workspaceService.StreamingTargetRadius and not wholePlace().moves
	end

	-- Where the place has ModuleScripts called `params.name`, or the names of all
	-- it has; whether their source has the word `params.member`, whether anything
	-- in the place has it, and whether a GUI of the game has the name.
	function api.findModules(params)
		local paths, names, spelled = {}, {}, false
		local word = `%f[%w_]{string.gsub(params.member or "", "%p", "%%%0")}%f[^%w_]`
		for _, home in MODULE_HOMES do
			for _, item in game:GetService(home):QueryDescendants("ModuleScript") do
				if isOwn(item) then
					continue
				end
				if item.Name == params.name and not item:FindFirstAncestor("_Index") then
					table.insert(paths, item:GetFullName())
					spelled = spelled or string.find(item.Source, word) ~= nil
				end
				names[item.Name] = true
			end
		end
		local all = {}
		for name in if #paths == 0 then names else {} do
			table.insert(all, name)
		end
		return {
			ok = true,
			paths = paths,
			names = all,
			spelled = spelled,
			anywhere = params.member and #paths > 0 and string.find(placeText().text, string.lower(params.member), 1, true) ~= nil,
			gui = game:GetService("StarterGui"):FindFirstChild(params.name) ~= nil,
		}
	end

	local function whyMissing(path, name, params, wholePlace)
		local parent = game
		for _, segment in string.split(path, ".") do
			local matches = if parent then sameNameChildren(parent, segment) else {}
			parent = if #matches == 1 then matches[1] else nil
		end
		local attribute = string.match(name, "^@(.+)$")
		if attribute then
			return { reason = if parent then noAttribute(parent, attribute) else nil, lasting = false }
		end
		local found = if parent then parent:FindFirstChild(name) else nil
		if found ~= nil then
			if not params.client then
				return {}
			end
			local reason, lasting = missingOnClient(found, wholePlace)
			return { found = true, reason = reason, lasting = lasting }
		end
		local place = wholePlace()
		local children = {}
		for _, child in if parent then parent:GetChildren() else {} do
			if #children == 8 then
				children[9] = "..."
				break
			end
			children[#children + 1] = child.Name
		end
		return {
			reason = if parent
				then `{parent:GetFullName()} has {if #children > 0 then table.concat(children, ", ") else "nothing"}, no {name}`
				else nil,
			elsewhere = if place.names[name] then place.names[name]:GetFullName() else nil,
			lasting = not nameMayAppear(place, name, parent, params.seconds),
		}
	end

	-- Why each child in `params.asked`, its parent's path and its name, is
	-- missing. The place is read once for all of them.
	function api.explainMissing(params)
		local place
		local function wholePlace()
			place = place or placeText(params.awaited)
			return place
		end
		local answers = {}
		for index, asked in params.asked do
			answers[index] = whyMissing(asked[1], asked[2], params, wholePlace)
		end
		return { ok = true, answers = answers }
	end

	local function imageState(image): string
		if image.IsLoaded then
			return "loaded"
		end
		local provider = game:GetService("ContentProvider")
		local known, status = pcall(provider.GetAssetFetchStatus, provider, image.Image)
		return if known and (status.Name == "Failure" or status.Name == "TimedOut") then "failed" else "pending"
	end

	local function imageReadiness(scope, seconds)
		local deadline = os.clock() + math.clamp(seconds, 0, 60)
		local images = scope:GetDescendants()
		table.insert(images, scope)
		local report
		repeat
			report = { loaded = 0, pending = 0, failed = 0, failures = {} }
			for _, image in images do
				if not (image:IsA("ImageLabel") or image:IsA("ImageButton")) or image.Image == "" or not isEffectivelyVisible(image) then continue end
				local state = imageState(image)
				report[state] += 1
				if state == "failed" and #report.failures < 20 then
					table.insert(report.failures, image:GetFullName())
				end
			end
			if report.pending == 0 or os.clock() >= deadline then break end
			task.wait(0.05)
		until false
		if report.pending + report.failed > 0 then
			report.warning = "Captured before all visible images loaded. Check paths or use rbx sc --wait-assets 10"
		end
		return report
	end

	function api.captureGui(params)
		local function remove(token)
			if token and previews[token] then
				previews[token]:Destroy()
				previews[token] = nil
			end
		end
		if params.remove then
			remove(params.remove)
			return { ok = true }
		elseif params.language then
			return runtimeContext.showLanguage(assert(previews[params.token], "The preview is gone"), params.language)
		end
		local token
		local ok, result = pcall(function()
			local player = if RunService:IsRunning() then game:GetService("Players").LocalPlayer else nil
			local root = if player then player:FindFirstChildOfClass("PlayerGui") else game:GetService("StarterGui")
			local opened = {}
			local function show(clone)
				token = game:GetService("HttpService"):GenerateGUID(false)
				previews[token] = clone
				task.delay(75, function()
					remove(token)
				end)
				for _, child in clone:GetDescendants() do
					if child:IsA("LuaSourceContainer") then
						child:Destroy()
					end
				end
			end
			local panel = params.preview and string.match(params.preview, "^PluginGuiService%.(.+)$")
			if panel then
				root = runtimeContext.copyOfPanel(panel)
				show(root)
				root.Parent = game:GetService("CoreGui")
				RunService.Heartbeat:Wait()
				RunService.Heartbeat:Wait()
			elseif params.preview then
				local asked = if player then (string.gsub(params.preview, "^StarterGui%.", "")) else params.preview
				local found, target = pcall(resolveGui, root, asked)
				if not found then
					error(if player then target else `{target}. What scripts build is there in Play only: \`rbx play -s\`, then \`rbx sc -p 1 --preview {asked}\``, 0)
				end
				local source = if target:IsA("ScreenGui") then target else target:FindFirstAncestorOfClass("ScreenGui")
				assert(source, "Use rbx sc --preview StarterGui.SCREEN, or .SCREEN.WINDOW for one of its windows")
				local way = {}
				while target ~= source do
					table.insert(way, 1, table.find(target.Parent:GetChildren(), target))
					target = target.Parent
				end
				local clone = assert(source:Clone(), "The preview source cannot be cloned. Check rbx tr StarterGui")
				local window = clone
				for _, index in way do
					window = window:GetChildren()[index]
				end
				show(clone)
				clone.Enabled = true
				if not player then
					clone.DisplayOrder = 1000000
				end
				local function assign(assignment)
					local path, key, value = string.match(string.gsub(assignment, "^StarterGui%.", ""), "^([^=]-)%.?(%w+)=(.*)$")
					assert(path, "Use rbx sc --preview-set Enabled=true or Frame.Visible=true")
					local item = if path == "" then clone else resolveGui(clone, path)
					local kind = type(item[key])
					if kind == "boolean" then
						assert(value == "true" or value == "false", `Use {key}=true or {key}=false in rbx sc --preview-set`)
						item[key] = value == "true"
					else
						item[key] = if kind == "number" then assert(tonumber(value), `{key} takes a number`) else value
					end
				end
				for _, assignment in params.overrides or {} do
					assign(assignment)
				end
				clone.Parent = game:GetService("CoreGui")
				root = clone
				RunService.Heartbeat:Wait()
				RunService.Heartbeat:Wait()
				local closed, named = runtimeContext.closedIn(clone, window)
				while closed do
					local path = pathOf(source)
					if #closed == 0 or #opened > 8 then
						error(if player
							then `{path} draws nothing on the screen now. Open it as a player does: \`rbx inp -p 1 click BUTTON --shot\``
							else `{path} shows nothing in Edit. What scripts put there is seen with \`rbx play -s\`, then \`rbx sc -p 1 --preview {path}\``, 0)
					elseif #closed > 1 and not named then
						local windows = {}
						for index = 1, math.min(#closed, 8) do
							windows[index] = string.gsub(closed[index], "%.%w+=%w+$", "")
						end
						error(`{path} shows nothing, its windows are closed: {table.concat(windows, ", ")}. Name the one to open: \`rbx sc {if player then "-p 1 " else ""}--preview {path}.{windows[1]}\``, 0)
					end
					for _, setting in closed do
						table.insert(opened, setting)
						assign(setting)
					end
					RunService.Heartbeat:Wait()
					RunService.Heartbeat:Wait()
					closed, named = runtimeContext.closedIn(clone, window)
				end
			end
			local dx, dy, screen = guiScreenArea()
			local size = screen:Max(workspace.CurrentCamera.ViewportSize)
			local info = { ok = true, token = token, opened = if #opened > 0 then opened else nil, viewportWidth = size.X, viewportHeight = size.Y }
			local scope = root
			for _, name in { "annotate", "crop" } do
				if params[name] then
					scope = resolveGui(root, params[name])
					if not (token or isEffectivelyVisible(scope)) then
						error(`{params[name]} is not visible: {guiNotVisibleReason(scope)}. \`rbx sc {if player then "-p 1 " else ""}--preview {params[name]}\` opens it for the picture`, 0)
					end
					local p, s = scope.AbsolutePosition, scope.AbsoluteSize
					info[name] = { path = params[name], left = p.X + dx, top = p.Y + dy, width = s.X, height = s.Y, x = p.X + dx + s.X / 2, y = p.Y + dy + s.Y / 2 }
				end
			end
			if params.waitAssets or token then
				local assets = imageReadiness(scope, params.waitAssets or 3)
				info.assets = if params.waitAssets or assets.pending > 0 then assets else nil
			end
			return info
		end)
		if not ok then
			remove(token)
			return { ok = false, error = tostring(result) }
		end
		return result
	end

	function api.operationGuard()
		local operationGeneration = cancellationGeneration
		return function()
			assertOperationOwnership(operationGeneration)
		end
	end

	-- The character that `me`, `p2` or, as a test names its players, `Player2`
	-- stands for where nothing in Workspace has that name.
	local function characterOf(name: string)
		local called = string.gsub(name, "^Player(%d)$", "p%1")
		if called ~= "me" and not string.match(called, "^p%d$") then
			return nil
		end
		local _, player = require(script.Parent.BridgePlayNames)(nil, { called })
		return player and player.Character
	end

	-- All that `pathText` names in the world, from Workspace unless it starts at
	-- `game`, or that has the traits it tells.
	function api.worldInstances(pathText: string): ({ any }?, string?)
		if pathText == "" then
			return nil, "Missing world instance path"
		end
		local segments = splitAutomationPath(pathText)
		local first = parseGuiSegment(segments[1])
		local found = { if first == "game" then game else workspace }
		for index = if first == "game" or first == "Workspace" or first == "workspace" then 2 else 1, #segments do
			local name, ordinal = parseGuiSegment(segments[index])
			local matches = {}
			for _, parent in found do
				local named = sameNameChildren(parent, name)
				if ordinal then
					named = { named[ordinal] }
				end
				table.move(named, 1, #named, #matches + 1, matches)
			end
			if #matches == 0 and found[1] == workspace and not ordinal then
				matches = { characterOf(name) }
			end
			if #matches == 0 then
				local things, problem = require(script.Parent.BridgeWhich).things(pathText, api.worldInstances)
				if things == nil or #things == 0 then
					return nil, problem or ("Path segment '%s' not found under %s"):format(segments[index], found[1]:GetFullName())
				end
				return things
			end
			found = matches
		end
		return found
	end

	-- What `pathText` names. Of several the one nearest to `from`, or to the
	-- player's character and else the camera, that is not in `passed`; and then how
	-- many there are.
	function api.resolveWorldInstance(pathText: string, from: Vector3?, passed: { [any]: boolean }?): (any, string?, number?)
		local found, problem = api.worldInstances(pathText)
		if found == nil or #found == 1 then
			return found and found[1], problem
		end
		local player = game:GetService("Players").LocalPlayer
		local character = player and player.Character
		local at = from or if character then character:GetPivot().Position else workspace.CurrentCamera.CFrame.Position
		local nearest, distance = nil, math.huge
		for _, instance in found do
			local place = not (passed and passed[instance]) and require(script.Parent.BridgeWhich).placeOf(instance)
			local away = if place then (place - at).Magnitude else math.huge
			if away < distance then
				nearest, distance = instance, away
			end
		end
		return nearest, `{#found} things are {pathText}; name one: {pathOf(found[1])}`, #found
	end

	local function underPointer(position: Vector2, scope)
		local localPlayer = game:GetService("Players").LocalPlayer
		local playerGui = localPlayer:FindFirstChildOfClass("PlayerGui")
		local under = {}
		if playerGui then
			local insetX, insetY = guiScreenArea()
			for _, object in playerGui:GetGuiObjectsAtPosition(position.X - insetX, position.Y - insetY) do
				under.top = under.top or object
				if takesPress(object) then
					under.gui = object
					return under
				end
			end
		end
		under.part, under.point = partUnder(position, scope)
		return under
	end

	-- Turns the camera to a place as the player would with the mouse. One the
	-- game moves itself stays as it is.
	local function turnCamera(camera, place: Vector3): boolean
		local way = place - camera.Focus.Position
		if camera.CameraType ~= Enum.CameraType.Custom or way.Magnitude < 1 then
			return false
		end
		BridgeGaze.turn(camera, way)
		return true
	end

	local function aimAtWorld(target, at: Vector2?, turned: boolean?)
		local camera = workspace.CurrentCamera
		local viewport, cutout = camera.ViewportSize, viewportCutout()
		local scope = clickScope(target)
		local cframe, size = worldBox(target)
		local function project(x: number, y: number, z: number): (Vector2, boolean)
			local point = camera:WorldToViewportPoint(cframe * (size * Vector3.new(x, y, z)))
			return Vector2.new(point.X, point.Y), point.Z > 0
		end
		local function look(point: Vector2)
			if point.X < 0 or point.Y < 0 or point.X > viewport.X or point.Y > viewport.Y then
				return nil
			end
			local position = Vector2.new(math.round(point.X + cutout.X), math.round(point.Y + cutout.Y))
			local under = underPointer(position, scope)
			return { position = position, under = under, shown = within(under.part, scope) }
		end
		if at then
			local under = underPointer(at, scope)
			if within(under.part, scope) then
				return { position = at, under = under }
			end
		end
		local middle, inFront = project(0, 0, 0)
		local center = if inFront then look(middle) else nil
		if center and center.shown then
			return center
		end
		local low, high = viewport, Vector2.new(0, 0)
		for corner = 0, 7 do
			local point, ahead = project(
				bit32.extract(corner, 0) - 0.5,
				bit32.extract(corner, 1) - 0.5,
				bit32.extract(corner, 2) - 0.5
			)
			if not ahead then
				low, high = Vector2.new(0, 0), viewport
				break
			end
			low, high = low:Min(point), high:Max(point)
		end
		low, high = low:Max(Vector2.new(0, 0)), high:Min(viewport)
		local shown, hidden = {}, {}
		for column = 1, AIM_GRID - 1 do
			for row = 1, AIM_GRID - 1 do
				local aim = look(low + (high - low) * Vector2.new(column / AIM_GRID, row / AIM_GRID))
				if aim then
					table.insert(if aim.shown then shown else hidden, aim)
				end
			end
		end
		local best, clearance = nil, -1
		for _, aim in shown do
			local nearest = math.huge
			for _, other in hidden do
				nearest = math.min(nearest, (aim.position - other.position).Magnitude)
			end
			if nearest > clearance then
				best, clearance = aim, nearest
			end
		end
		if best ~= nil then
			return best
		end
		if center == nil and not turned and turnCamera(camera, cframe.Position) then
			return aimAtWorld(target, nil, true)
		end
		local name = pathOf(target)
		local held = if turned then "" else "the game holds the camera, so "
		local problem = `{name} is not on screen; {held}look at it or go there first (look {name}, rbx go)`
		if center then
			local under, eye = center.under, camera.CFrame.Position
			local inTheWay = under.gui or under.part
			local behind = under.point and (under.point - eye).Magnitude > (cframe.Position - eye).Magnitude
			problem = if inTheWay == nil or behind
				then `The mouse passes through {name}: it is the player's own character, has CanQuery off or is invisible`
				else `{name} is covered by {pathOf(inTheWay)}`
		end
		return { hidden = problem, problem = problem, center = if center then center.position else nil }
	end

	-- Turns the camera to what the screen shows at `position`.
	local function turnTo(position: Vector2): boolean
		local camera, cutout = workspace.CurrentCamera, viewportCutout()
		local _, place = partUnder(position)
		if place == nil then
			local ray = camera:ViewportPointToRay(position.X - cutout.X, position.Y - cutout.Y)
			place = ray.Origin + ray.Direction * MOUSE_RAY_STUDS
		end
		return turnCamera(camera, place)
	end

	local function aimAt(target, at: Vector2?, byFinger: boolean?): any
		local gui = target:IsA("GuiObject")
		local middle = if not byFinger and mouseHeld() then viewportCenter() else nil
		local function aimed(): any
			return if gui then aimAtGui(target, middle or at) else aimAtWorld(target, middle or at)
		end
		local aim = aimed()
		if aim.position and game:GetService("GuiService").MenuIsOpen then
			return { center = aim.position, problem = `{pathOf(target)} is covered by the Roblox menu; {MENU_WAY}` }
		elseif aim.position == nil or middle == nil then
			return aim
		elseif gui and not standsInWorld(layerOf(target)) then
			local path = pathOf(target)
			local way = if UserInputService.TouchEnabled
				then `a finger can: \`touch 1 {path} touch-up 1\``
				else "first open the menu that frees it, which a visible GuiButton with Modal = true does"
			return {
				center = aim.position,
				problem = `The game holds the mouse in the middle of the view, as in first person, so nobody can click {path}; {way}`,
			}
		end
		for _ = 1, 2 do
			if aim.position == nil or aim.position == middle or not turnTo(aim.position) then
				break
			end
			aim = aimed()
		end
		if aim.position and aim.position ~= middle then
			return {
				center = aim.position,
				problem = `The game holds the mouse in the middle of the view and moves the camera itself, and {pathOf(target)} is not there; turn to it with \`move X,Y\``,
			}
		end
		return aim
	end

	local function findTarget(params): (any, any)
		local target, found = findGui(params)
		local path = tostring(params.path or "")
		local inWorld = string.find(path, "^[Ww]orkspace%f[^%w_]") or string.find(path, "^game%.[Ww]orkspace%f[^%w_]")
		if target or found.candidates or not inWorld or string.find(path, "::", 1, true) then
			return target, found
		end
		local object, problem, several = api.resolveWorldInstance(path)
		if object == nil then
			return nil, { ok = false, absent = several == nil, error = problem }
		elseif not (object:IsA("BasePart") or object:IsA("Model")) then
			return nil, { ok = false, error = `{object:GetFullName()} is not a BasePart, Model or GUI element` }
		end
		return object, several or 1
	end

	function api.getGuiBounds(params)
		local target, found = findTarget(params)
		if target == nil then
			return found
		end
		local gui = target:IsA("GuiObject")
		if gui and params.scroll == true then
			scrollGuiIntoView(target)
		end
		if gui and params.rest then
			awaitGuiRest(target)
		end
		local aim = aimAt(target)
		local position = aim.position or aim.center
		local viewport = workspace.CurrentCamera.ViewportSize
		return {
			ok = true,
			x = if position then position.X else nil,
			y = if position then position.Y else nil,
			onScreen = position ~= nil,
			refusal = aim.problem,
			clickable = if gui and aim.problem then clickableGuiPaths(target) else nil,
			viewportWidth = viewport.X,
			viewportHeight = viewport.Y,
			className = target.ClassName,
			fullName = target:GetFullName(),
			ordinalPath = pathOf(target),
			id = getInstanceDebugId(target),
			matchedCount = found,
		}
	end

	local function buttonLabel(button): string
		if button:IsA("TextButton") and button.ContentText ~= "" then
			return button.ContentText
		end
		for _, descendant in button:GetDescendants() do
			if
				descendant:IsA("TextLabel")
				and descendant.Visible
				and descendant.ContentText ~= ""
				and descendant:FindFirstAncestorWhichIsA("GuiButton") == button
			then
				return descendant.ContentText
			end
		end
		return ""
	end

	-- A Roblox element belongs to a prompt of its own when its branch is
	-- the only GUI in its ScreenGui; that ScreenGui is returned. Shared
	-- ScreenGuis such as RobloxGui return only the branch.
	local function coreGuiBranch(element)
		local layer = element:FindFirstAncestorWhichIsA("LayerCollector")
		if layer == nil then
			return element, nil
		end
		local branch = element
		local topGuiObject = element
		while branch.Parent ~= layer do
			branch = branch.Parent
			if branch:IsA("GuiObject") then
				topGuiObject = branch
			end
		end
		if not layer:IsA("ScreenGui") or branch ~= topGuiObject then
			return topGuiObject, nil
		end
		for _, child in layer:GetChildren() do
			if child ~= branch and child:IsA("GuiObject") then
				return topGuiObject, nil
			end
		end
		return topGuiObject, layer
	end

	-- The buttons of a prompt that hold no other button, each with its
	-- label: the frame of a prompt is often a button itself.
	local function promptButtons(layer)
		local buttons = {}
		for _, descendant in layer:GetDescendants() do
			if
				descendant:IsA("GuiButton")
				and isEffectivelyVisible(descendant)
				and descendant:FindFirstChildWhichIsA("GuiButton", true) == nil
			then
				buttons[#buttons + 1] = { button = descendant, label = buttonLabel(descendant) }
			end
		end
		return buttons
	end

	-- The prompts that stand in a ScreenGui of their own.
	local function openPrompts()
		local layers = {}
		for _, descendant in game:GetService("CoreGui"):GetDescendants() do
			if descendant:IsA("GuiButton") and isEffectivelyVisible(descendant) then
				local _, layer = coreGuiBranch(descendant)
				if layer ~= nil and table.find(layers, layer) == nil then
					layers[#layers + 1] = layer
				end
			end
		end
		return layers
	end

	api.gui = {
		area = guiScreenArea,
		root = function()
			local player = game:GetService("Players").LocalPlayer
			return if player then player:FindFirstChildOfClass("PlayerGui") else nil
		end,
		inWorld = standsInWorld,
		layerOf = layerOf,
		pathOf = pathOf,
		path = guiOrdinalPath,
		resolve = resolveGui,
		visible = isEffectivelyVisible,
		intoView = scrollGuiIntoView,
		label = guiLabel,
		texts = guiTexts,
		imageState = imageState,
		find = findTarget,
		read = read,
		meets = meets,
		lastPress = lastPress,
		menuWay = MENU_WAY,
		menuOpen = function(): boolean
			return game:GetService("GuiService").MenuIsOpen
		end,
		-- The buttons of each prompt that stands open, by its ScreenGui.
		prompts = function(): { [Instance]: string }
			local open = {}
			for _, layer in openPrompts() do
				local buttons = {}
				for index, entry in promptButtons(layer) do
					buttons[index] = if entry.label == "" then entry.button.Name else entry.label
				end
				open[layer] = table.concat(buttons, ", ")
			end
			return open
		end,
		selected = function(): string
			local button = game:GetService("GuiService").SelectedObject
			return if button then pathOf(button) else "nothing"
		end,
		onSelected = function(heard)
			return game:GetService("GuiService"):GetPropertyChangedSignal("SelectedObject"):Connect(heard)
		end,
		-- A gamepad's virtual cursor, and where it is.
		cursor = function(): string
			return if game:GetService("GamepadService").GamepadCursorEnabled then "on" else "off"
		end,
		onCursor = function(heard)
			return game:GetService("GamepadService"):GetPropertyChangedSignal("GamepadCursorEnabled"):Connect(heard)
		end,
		cursorPlace = function(): string
			local at = game:GetService("UserInputService"):GetMouseLocation()
			local under = underPointer(at)
			return `at {math.round(at.X)},{math.round(at.Y)} over {if under.gui then pathOf(under.gui) else "no button"}`
		end,
		padInUse = function(): boolean
			return game:GetService("UserInputService").PreferredInput.Name == "Gamepad"
		end,
	}

	local function watchDetector(detector)
		if detector == nil or detector == watchedDetector.detector then
			return
		end
		for _, connection in watchedDetector.connections do
			connection:Disconnect()
		end
		local watch = { detector = detector, over = false, taken = 0, connections = {} }
		watchedDetector = watch
		local localPlayer = game:GetService("Players").LocalPlayer
		local function listen(event, heard)
			local connection = event:Connect(function(player)
				if player == localPlayer then
					heard()
				end
			end)
			table.insert(watch.connections, connection)
		end
		local function take()
			watch.taken += 1
		end
		listen(detector.MouseHoverEnter, function()
			watch.over = true
		end)
		listen(detector.MouseHoverLeave, function()
			watch.over = false
		end)
		listen(detector.MouseClick, take)
		listen(detector.RightMouseClick, take)
		if detector:IsA("DragDetector") then
			listen(detector.DragStart, take)
		end
	end

	function api.getMouseLocation(_params)
		local localPlayer = game:GetService("Players").LocalPlayer
		if localPlayer == nil then
			return { ok = false, error = "LocalPlayer is not available" }
		end
		local playerScripts = localPlayer:FindFirstChildOfClass("PlayerScripts")
			or localPlayer:WaitForChild("PlayerScripts", 2)
		if playerScripts == nil then
			return { ok = false, error = "PlayerScripts is not available" }
		end
		local probe = playerScripts:FindFirstChild(MOUSE_PROBE_NAME)
		if probe and probe:GetAttribute("ProbeVersion") ~= 4 then
			probe:Destroy()
			probe = nil
		end
		if probe == nil then
			probe = Instance.new("LocalScript")
			probe.Name = MOUSE_PROBE_NAME
			setRunnerSource(
				probe,
				[==[
local probe = script
local UserInputService = game:GetService("UserInputService")
probe:SetAttribute("ProbeVersion", 4)
local function updateMouse()
	local location = UserInputService:GetMouseLocation()
	probe:SetAttribute("MouseX", location.X)
	probe:SetAttribute("MouseY", location.Y)
	local held = {}
	for _, input in UserInputService:GetKeysPressed() do
		held[#held + 1] = input.KeyCode.Name
	end
	table.sort(held)
	probe:SetAttribute("HeldKeys", table.concat(held, ","))
	probe:SetAttribute("ResponseSeq", probe:GetAttribute("RequestSeq") or 0)
end
probe:GetAttributeChangedSignal("RequestSeq"):Connect(updateMouse)
updateMouse()
]==]
			)
			probe.Parent = playerScripts
		end
		local requestSeq = (probe:GetAttribute("RequestSeq") or 0) + 1
		probe:SetAttribute("RequestSeq", requestSeq)
		local deadline = os.clock() + 1
		while probe.Parent and probe:GetAttribute("ResponseSeq") ~= requestSeq and os.clock() < deadline do
			task.wait()
		end
		local x = probe:GetAttribute("MouseX")
		local y = probe:GetAttribute("MouseY")
		local camera = game:GetService("Workspace").CurrentCamera
		local viewport = if camera ~= nil then camera.ViewportSize else Vector2.new(0, 0)
		-- With what a phone's notch takes at its sides, as a picture shows it.
		local _, _, screen = guiScreenArea()
		if type(x) ~= "number" or type(y) ~= "number" then
			return {
				ok = false,
				error = "Mouse probe is not ready yet",
				viewportWidth = viewport.X,
				viewportHeight = viewport.Y,
				screenWidth = screen.X,
			}
		end
		return {
			ok = true,
			x = x,
			y = y,
			heldKeys = tostring(probe:GetAttribute("HeldKeys") or ""),
			answered = probe:GetAttribute("ResponseSeq") == requestSeq,
			viewportWidth = viewport.X,
			viewportHeight = viewport.Y,
			screenWidth = screen.X,
		}
	end

	local function frameProfile(seconds)
		if not seconds then return nil end
		seconds = math.clamp(seconds, 0.25, 10)
		local baseline, action, steady = {}, {}, {}
		local phase = baseline
		local drawing = runtimeContext.watchDrawing()
		local connection = RunService.RenderStepped:Connect(function(dt)
			table.insert(phase, dt * 1000)
		end)
		local function stats(samples)
			local count, elapsed = #samples, 0
			table.sort(samples)
			for _, ms in samples do
				elapsed += ms
			end
			local function tenths(value)
				return if value then math.round(value * 10) / 10 else nil
			end
			return {
				samples = count, elapsedMs = math.round(elapsed), fps = tenths(if elapsed > 0 then 1000 * count / elapsed else 0),
				p50Ms = tenths(samples[math.ceil(count * 0.50)]), p95Ms = tenths(samples[math.ceil(count * 0.95)]), maxMs = tenths(samples[count]),
			}
		end
		local quality = {}
		pcall(function()
			quality.studio = tostring(Enum.QualityLevel:FromValue(runtimeContext.renderQuality.handle({}).settings.play))
		end)
		pcall(function()
			quality.game = tostring(UserSettings():GetService("UserGameSettings").SavedQualityLevel)
		end)
		task.wait(seconds)
		phase = action
		task.delay(seconds, function()
			phase = steady
		end)
		local untilTime = os.clock() + seconds * 2
		task.delay(seconds * 2, function()
			connection:Disconnect()
		end)
		return function()
			if os.clock() < untilTime then
				task.wait(untilTime - os.clock())
			end
			connection:Disconnect()
			return { baseline = stats(baseline), action = stats(action), steady = stats(steady), graphics = quality, held = drawing() }
		end
	end

	local function whyPaused(): string?
		return if RunService.RunState == Enum.RunState.Paused
			then "This test is paused in Studio and goes on once Resume is pressed there; `rbx play -r` starts a new one"
			else nil
	end

	local gamepadProfile, pausedProfile
	function api.sendVirtualInput(params)
		local operationGeneration = cancellationGeneration
		assertOperationOwnership(operationGeneration)
		if not RunService:IsRunning() or not RunService:IsClient() then
			return { ok = false, error = whyPaused() or "Virtual input requires a Play client" }
		end
		lastPress.touched = lastPress.touched or UserInputService.TouchEnabled
		if params.gamepadProfile then
			if params.seconds then
				gamepadProfile = { id = params.gamepadProfile, finish = frameProfile(params.seconds) }
				return { ok = true }
			end
			if not gamepadProfile or gamepadProfile.id ~= params.gamepadProfile then
				return { ok = false, error = "Gamepad profile expired. Repeat rbx inp --profile 1 key ButtonA" }
			end
			local finish = gamepadProfile.finish
			gamepadProfile = nil
			return { ok = true, profile = finish() }
		end
		local actions = params.actions
		if type(actions) ~= "table" or #actions < 1 or #actions > 1024 then
			return { ok = false, error = "Virtual input requires 1 through 1024 actions" }
		end
		if withoutSize() then
			for _, action in actions do
				if table.find(ON_SCREEN_ACTIONS, action.type) then
					return { ok = false, withoutSize = true, error = "The window of this player has no size yet, so nothing was sent" }
				end
			end
		end
		if sharedVirtualInput == nil then
			sharedVirtualInput = UserInputService:CreateVirtualInput()
			local hears
			hears = UserInputService.InputChanged:Connect(function(input)
				if input.UserInputType == Enum.UserInputType.MouseMovement then
					sharedMouse = input
					hears:Disconnect()
				end
			end)
		end
		local virtualInput = sharedVirtualInput
		local verifiedClicks = 0
		local unconfirmedClicks = 0
		local heldKeys = sharedHeldKeys
		local keysObserved = {}
		local heldButtons = sharedHeldButtons
		local pointerSentThisFrame = false
		local function awaitPointerFrame()
			if pointerSentThisFrame then
				RunService.Heartbeat:Wait()
				assertOperationOwnership(operationGeneration)
			end
			pointerSentThisFrame = true
		end
		local function observed(seconds: number, ready: () -> boolean): boolean
			local deadline = os.clock() + seconds
			local frames = 0
			while not ready() do
				if os.clock() >= deadline and frames >= RELEASE_OBSERVE_FRAMES then
					return false
				end
				RunService.Heartbeat:Wait()
				assertOperationOwnership(operationGeneration)
				pointerSentThisFrame = false
				frames += 1
			end
			return true
		end
		local textObserved = nil
		local StarterGui = game:GetService("StarterGui")
		local coreGuiStates = nil
		-- Roblox refuses a virtual pointer event under one of its own overlays
		-- (chat, player list, backpack). Hide them for the event, as a tester
		-- closing the chat would, and restore them when the batch ends.
		local function hideCoreGui(): boolean
			if coreGuiStates ~= nil then
				return false
			end
			coreGuiStates = {}
			for _, coreGuiType in Enum.CoreGuiType:GetEnumItems() do
				if coreGuiType ~= Enum.CoreGuiType.All then
					local okRead, enabled = pcall(StarterGui.GetCoreGuiEnabled, StarterGui, coreGuiType)
					if okRead then
						coreGuiStates[coreGuiType] = enabled
					end
				end
			end
			return (pcall(StarterGui.SetCoreGuiEnabled, StarterGui, Enum.CoreGuiType.All, false))
		end
		local function restoreCoreGui()
			if coreGuiStates == nil then
				return
			end
			for coreGuiType, enabled in coreGuiStates do
				pcall(StarterGui.SetCoreGuiEnabled, StarterGui, coreGuiType, enabled)
			end
			coreGuiStates = nil
			task.wait()
		end
		local CoreGui = game:GetService("CoreGui")
		local hiddenSystemUi = {}
		local throughSystemUi = {}
		-- Some system elements stay hittable with every overlay off. Hide the
		-- elements under the point one at a time until the event passes, keep
		-- them hidden until the batch ends, and report it: a player could not
		-- have clicked there. The engine reserves the Roblox menu button's own
		-- corner; nothing under it can be reached.
		local rememberPromptOf, rememberPromptAt, promptPressHint
		local seenPromptButtons = {}
		-- Set while `press` clicks a prompt's button in PlayerGui: that click
		-- is the caller's press, whatever other prompt stands under it.
		local pressingPrompt = false
		-- Whether nothing but this batch's own hiding keeps `object` off the
		-- screen.
		local function standsButForHiding(object): boolean
			local node = object
			while node ~= nil and node ~= CoreGui do
				if node:IsA("LayerCollector") then
					if not node.Enabled then
						return false
					end
				elseif node:IsA("GuiObject") and not node.Visible and table.find(hiddenSystemUi, node) == nil then
					return false
				end
				node = node.Parent
			end
			return node == CoreGui
		end
		-- A press on a prompt's own button is not sent to the game under it:
		-- the caller meant the button, which only `press` reaches. An earlier
		-- move or click hides the prompt, so its buttons are kept, each with
		-- the place it had before this batch hid anything of its prompt: a
		-- dialog lays its buttons out anew around what is hidden.
		local function refusePromptPress(position: Vector2)
			local insetX, insetY = guiScreenArea()
			local x, y = position.X - insetX, position.Y - insetY
			for button, seen in seenPromptButtons do
				local corner, size = seen.corner, seen.size
				if
					x >= corner.X
					and y >= corner.Y
					and x <= corner.X + size.X
					and y <= corner.Y + size.Y
					and standsButForHiding(button)
				then
					local point = `{position.X},{position.Y}`
					local named = if seen.label ~= "" then `'{seen.label}' ` else ""
					error(
						`The Roblox prompt button {named}({button:GetFullName()}) is at {point}, and virtual clicks do not reach Roblox prompts. {promptPressHint(button, seen.label, point)}`,
						0
					)
				end
			end
		end
		local function sendThroughSystemUi(position: Vector2, send: () -> (), press: boolean?): string?
			rememberPromptAt(position)
			if press then
				refusePromptPress(position)
			end
			local okList, objects = pcall(CoreGui.GetGuiObjectsAtPosition, CoreGui, position.X, position.Y)
			if not okList or type(objects) ~= "table" then
				return nil
			end
			for _, object in objects do
				rememberPromptOf(object)
			end
			local hidden = {}
			for _, object in objects do
				if object:IsA("GuiObject") and object.Visible then
					local okHide = pcall(function()
						object.Visible = false
					end)
					if okHide then
						hidden[#hidden + 1] = object
						task.wait()
						if pcall(send) then
							for _, element in hidden do
								hiddenSystemUi[#hiddenSystemUi + 1] = element
							end
							return object:GetFullName()
						end
					end
				end
			end
			for _, element in hidden do
				pcall(function()
					element.Visible = true
				end)
			end
			return nil
		end
		local function restoreSystemUi()
			for _, object in hiddenSystemUi do
				pcall(function()
					object.Visible = true
				end)
			end
			table.clear(hiddenSystemUi)
		end
		local function sendPointer(position: Vector2, send: () -> (), press: boolean?)
			press = press and not pressingPrompt
			if press then
				refusePromptPress(position)
			end
			local sendError
			local function passes(): boolean
				local okSend
				okSend, sendError = pcall(send)
				if not okSend and not string.find(tostring(sendError), "hits CoreGUI", 1, true) then
					error(sendError, 0)
				end
				return okSend
			end
			-- The chat window takes some frames to go.
			if passes() or (hideCoreGui() and observed(POINTER_OBSERVE_SECONDS, passes)) then
				return
			end
			local element = sendThroughSystemUi(position, send, press)
			if element == nil then
				error(`{tostring(sendError)} The engine reserves this point (the Roblox menu button): a click there never reaches the game, not even a player's.`, 0)
			end
			throughSystemUi[#throughSystemUi + 1] = { x = position.X, y = position.Y, hid = element }
		end
		local function turnBy(way: Vector2): boolean
			return (pcall(virtualInput.SendMouseDelta, virtualInput, way))
		end
		-- Roblox lets LockCenter hold the mouse only while it counts the view as
		-- focused, which ends when the user leaves this Studio. LockCurrentPosition
		-- needs no focus, and each frame reads it after the game's scripts set theirs.
		-- Those never see it: Roblox's camera would take it for the game's own and
		-- leave the mouse locked after first person.
		local mouseHold = nil
		local heldUnfocused = false
		local function holdUnfocused()
			if UserInputService.MouseBehavior == Enum.MouseBehavior.LockCenter then
				UserInputService.MouseBehavior = Enum.MouseBehavior.LockCurrentPosition
				heldUnfocused = true
			end
		end
		local function giveBackMouse()
			if heldUnfocused then
				UserInputService.MouseBehavior = Enum.MouseBehavior.LockCenter
				heldUnfocused = false
			end
		end
		-- A way arrives in the frame after it was sent, and only if the hold
		-- still stands then.
		local function endMouseHold()
			if mouseHold == nil then
				return
			end
			RunService.RenderStepped:Wait()
			mouseHold:Disconnect()
			mouseHold = nil
			RunService:UnbindFromRenderStep(MOUSE_HOLD_STEP)
			giveBackMouse()
			RunService.RenderStepped:Wait()
		end
		-- Once the mouse has left the view, its next way comes as InputBegan, and
		-- cameras turn by InputChanged. So a way of nothing brings it back first.
		local function takeMouse(): boolean
			if not turnBy(Vector2.zero) then
				if
					mouseHold ~= nil
					or UserInputService.MouseBehavior ~= Enum.MouseBehavior.LockCenter
					or modalButtonShown()
				then
					return false
				end
				holdUnfocused()
				mouseHold = RunService.Heartbeat:Connect(holdUnfocused)
				RunService:BindToRenderStep(MOUSE_HOLD_STEP, Enum.RenderPriority.First.Value, giveBackMouse)
			end
			return observed(POINTER_OBSERVE_SECONDS, function()
				return turnBy(Vector2.zero)
					and sharedMouse ~= nil
					and sharedMouse.UserInputState ~= Enum.UserInputState.End
			end)
		end
		-- What a walk and a look need to turn the view.
		local hand = { take = takeMouse, turnBy = turnBy, letGo = endMouseHold }
		function hand.key(down: boolean, keyCode)
			if pcall(virtualInput.SendKey, virtualInput, down, keyCode, false) then
				heldKeys[keyCode] = if down then true else nil
			end
		end
		function hand.tell(message: string)
			news.add("player", { message = message })
		end
		-- Rests the view on a target and says what it shows then.
		function hand.look(target, walking): string?
			local gaze = walking or BridgeGaze.create(hand)
			local isPoint = typeof(target) == "Vector3"
			local gui = not isPoint and target:IsA("GuiObject")
			local layer = if gui then layerOf(target) else nil
			gaze.follow(function(camera)
				local spot = target
				if gui then
					local center, _, depth = guiPlace(target, canvasOf(layer))
					local cutout = viewportCutout()
					if depth > 0 then
						return camera:ViewportPointToRay(center.X - cutout.X, center.Y - cutout.Y).Direction
					end
					spot = worldBox(layer.Adornee or layer.Parent).Position
				elseif not isPoint then
					spot = BridgeGaze.middleOf(target)
				end
				local toward = spot - BridgeGaze.pivot(camera)
				-- From behind, one looks over the head of one's character.
				if camera.CameraType ~= Enum.CameraType.Scriptable and not mouseHeld() and not BridgeGaze.isFirstPerson(camera) then
					toward -= Vector3.new(0, toward.Magnitude * OVER_THE_HEAD, 0)
				end
				return toward
			end, 0.16)
			local rested, problem = pcall(gaze.settle, LOOK_SECONDS, function()
				RunService.Heartbeat:Wait()
				assertOperationOwnership(operationGeneration)
			end)
			local camera = workspace.CurrentCamera
			local held = gaze.isHeld()
			gaze.stop()
			if not rested then
				error(problem, 0)
			end
			if not isPoint and not target:IsDescendantOf(game) then
				return nil
			end
			local middle = if mouseHeld() or camera.CameraType == Enum.CameraType.Scriptable or BridgeGaze.isFirstPerson(camera) then viewportCenter() else nil
			local aim = if isPoint then {} elseif gui then aimAtGui(target, middle) else aimAtWorld(target, middle, true)
			if aim.position and (middle == nil or aim.position == middle) then
				return `on {pathOf(target)}`
			elseif aim.problem and aim.position == nil and not (held and aim.center == nil) then
				return aim.problem
			end
			local under = underPointer(middle or viewportCenter())
			local seen = under.gui or under.part
			local sign = if under.gui then layerOf(under.gui) else nil
			local bearer = if sign and standsInWorld(sign) then sign.Adornee or sign.Parent else nil
			-- A prompt or a name over the target is part of it.
			if bearer and not isPoint and (bearer == target or bearer:IsDescendantOf(target)) then
				return `on {pathOf(target)}`
			end
			local on = `on {if seen then pathOf(seen) else "nothing"}`
			if held then
				return `the game moves the camera itself and takes no mouse now: its middle is {on}`
			end
			return if isPoint then on else `its middle is {on}, not on {pathOf(target)}`
		end
		-- While the game holds the mouse, the engine takes only how far it went.
		-- Returns whether it did.
		local function sendMousePosition(position, from: Vector2?): boolean
			awaitPointerFrame()
			if from and takeMouse() and turnBy(position - from) then
				return true
			end
			sendPointer(position, function()
				virtualInput:SendMousePosition(position)
			end)
			sharedPointerPosition = position
			return false
		end
		local function sayMouseFree(turned: boolean, hit)
			if not turned and hit and UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default then
				hit.note = hit.note
					or "the game holds the mouse, but Roblox leaves it free, as under an open menu or a Modal button, so the camera did not turn"
			end
		end
		local function gameHoldsKey(keyCode)
			local snapshot = api.getMouseLocation({})
			if snapshot.ok ~= true or not snapshot.answered then
				return nil
			end
			for name in string.gmatch(snapshot.heldKeys, "[^,]+") do
				if name == keyCode.Name then
					return true
				end
			end
			return false
		end
		local function robloxTextBox()
			local focused = UserInputService:GetFocusedTextBox()
			return if focused and focused:IsDescendantOf(CoreGui) then focused else nil
		end
		local function keyboardRefusal(message): string
			if not string.find(tostring(message), "CoreGUI has keyboard focus", 1, true) then
				return tostring(message)
			end
			local box = robloxTextBox()
			return if box
				then `Roblox's text box {box:GetFullName()} has the keyboard focus: \`text\` types into it, \`key Return\` sends it and \`inp dismiss\` leaves it`
				elseif game:GetService("GuiService").MenuIsOpen
				then `A Roblox menu is open and has the keyboard focus; {MENU_WAY}`
				else "A Roblox prompt has the keyboard focus; `inp dismiss` answers or hides it"
		end
		-- A repeated key that is not a text-editing key fails after the
		-- engine's CoreGui keyboard-focus check, so the probe never reaches the game.
		local function keyboardProbe(): string
			local _, probeError = pcall(virtualInput.SendKey, virtualInput, false, Enum.KeyCode.F15, true)
			return tostring(probeError)
		end
		-- Returns false, with nothing sent, for a key the daemon has to send:
		-- the engine refuses it here while it takes other keys, or it opens and
		-- closes the Roblox menu, or it lets go of a key under that menu. While a
		-- text box of Roblox, such as the chat that Slash opens, has the
		-- keyboard, a key goes up once the box gives it back.
		local function sendKey(down, keyCode, sent): boolean
			if not sent then
				restoreCoreGui()
				local okSend, sendError = pcall(virtualInput.SendKey, virtualInput, down, keyCode, false)
				local box = if okSend or down then nil else robloxTextBox()
				if box then
					box.FocusLost:Once(function()
						pcall(virtualInput.SendKey, virtualInput, false, keyCode, false)
					end)
					heldKeys[keyCode] = nil
					return true
				end
				if not okSend then
					if down and keyCode ~= Enum.KeyCode.Escape and tostring(sendError) == keyboardProbe() then
						error(keyboardRefusal(sendError), 0)
					end
					return false
				end
			end
			heldKeys[keyCode] = if not down then nil elseif sent then "native" else true
			-- The game takes a key on its next input step, which a busy client
			-- reaches some frames later.
			local pressed
			observed(KEY_OBSERVE_SECONDS, function()
				pressed = gameHoldsKey(keyCode)
				return pressed == down
			end)
			if pressed ~= nil then
				keysObserved[keyCode.Name] = pressed == down
			end
			return true
		end
		local function isPressed(button): boolean
			local okRead, state = pcall(UserInputService.IsMouseButtonPressed, UserInputService, button)
			return okRead and state == true
		end
		-- Returns false, with nothing sent, for a click on the hotbar's `slot`,
		-- which the daemon has to send.
		local function sendMouseButton(position, button, down, repeatCount, slot): boolean
			local held = heldButtons[button.Name] ~= nil
			if not down and not held then
				return true
			end
			if down and held then
				sendMouseButton(position, button, false, 0)
			end
			local name = MOUSE_BUTTON_NAMES[button.Name] or button.Name
			local heldOutside = `The {name} mouse button is already down in this window and Renium does not hold it (a person's mouse?); release it and send the action again.`
			if down and not observed(KEY_OBSERVE_SECONDS, function()
				return not isPressed(button)
			end) then
				error(heldOutside, 0)
			end
			awaitPointerFrame()
			if slot then
				return false
			end
			local at = if mouseHeld() then viewportCenter() else position
			local okSend, sendError = pcall(sendPointer, at, function()
				virtualInput:SendMouseButton(at, button, down, repeatCount)
			end, down)
			if not okSend then
				if string.find(tostring(sendError), "duplicate button state", 1, true) then
					error(heldOutside, 0)
				end
				error(sendError, 0)
			end
			heldButtons[button.Name] = if down then { button = button, position = position } else nil
			sharedPointerPosition = position
			return true
		end
		local function releaseHeldInput()
			for _, held in table.clone(heldButtons) do
				pcall(sendMouseButton, sharedPointerPosition or held.position, held.button, false, 0)
			end
			releaseSharedInput()
		end
		local function mouseButtonOf(name)
			if name == "right" then
				return Enum.UserInputType.MouseButton2
			elseif name == "middle" then
				return Enum.UserInputType.MouseButton3
			end
			return Enum.UserInputType.MouseButton1
		end
		local function awaitTouch(touch)
			observed(MOST_TOUCH_MOVE_SECONDS + 1, function()
				return not touch.moving
			end)
		end
		-- The finger goes its way while the next actions run.
		local function moveTouch(finger, touch, to, seconds)
			local from, started = touch.position, os.clock()
			touch.moving = true
			task.spawn(function()
				repeat
					RunService.Heartbeat:Wait()
					if sharedTouches[finger] ~= touch then
						break
					end
					local alpha = if seconds > 0 then math.min((os.clock() - started) / seconds, 1) else 1
					touch.position = from + (to - from) * alpha
					virtualInput:SendTouch(finger, Enum.UserInputState.Change, touch.position)
				until alpha >= 1
				touch.moving = false
			end)
		end
		local function refuse(action, problem: string, target)
			local gui = target and target:IsA("GuiObject")
			local note, menu
			if gui then
				note, menu = guiScreenNote(game:GetService("Players").LocalPlayer:FindFirstChildOfClass("PlayerGui"))
			end
			local open = menu and target ~= menu and not target:IsDescendantOf(menu)
			return {
				ok = false,
				error = problem,
				failedStep = tonumber(action.step),
				open = if open then note else nil,
				clickable = if gui and not open then clickableGuiPaths(target) else nil,
			}
		end
		local matches = {}
		local function noteNearest(action, target, count: number)
			if count > 1 then
				table.insert(matches, { step = action.step, path = pathOf(target), of = count })
			end
		end
		local actionUnixMs, timedAction
		local function actsNow(action)
			if action == timedAction then
				actionUnixMs = BridgePace.unixMillis()
			end
		end
		local function restGui(target, action)
			if target:IsA("GuiObject") and not action.rested then
				scrollGuiIntoView(target)
				awaitGuiRest(target)
				actsNow(action)
			end
		end
		local function pointerTarget(action, press: boolean?): (Vector2?, any, any, string?)
			if action.path == nil then
				local position = if action.x then Vector2.new(action.x, action.y) else sharedPointerPosition
				if position == nil then
					return nil, refuse(action, "The pointer has no place yet; name a PATH or X,Y")
				end
				local _, _, screen = guiScreenArea()
				if press and (position:Max(Vector2.zero) ~= position or position:Min(screen) ~= position) then
					return nil,
						refuse(
							action,
							`{position.X},{position.Y} is outside the screen, which is {screen.X}x{screen.Y}. A point on a picture is X,Y@WIDTH, as the reply with the picture says in clickAs`
						)
				end
				return position
			end
			local target, found = findTarget(action)
			if target == nil then
				return nil, refuse(action, found.error)
			end
			noteNearest(action, target, found)
			restGui(target, action)
			local aim = aimAt(target, nil, action.finger ~= nil)
			local position = aim.position or (if press then nil else aim.center)
			return position, if position then nil else refuse(action, aim.problem, target), target, aim.problem
		end
		local hits = {}
		local function recordHit(position, under, target, slot)
			local last = hits[#hits]
			if last ~= nil and last.x == position.X and last.y == position.Y then
				return last
			end
			local gui = under.gui or if target or clickDetectorOf(under.part) then nil else under.top
			local object = gui or under.part
			local hit = {
				x = position.X,
				y = position.Y,
				path = slot or (if object then pathOf(object) else false),
			}
			table.insert(hits, hit)
			return hit
		end
		local function localPlayerMouse()
			return game:GetService("Players").LocalPlayer:GetMouse()
		end
		local function pointerAt(position): boolean
			local mouse = localPlayerMouse()
			local insetX, insetY = guiScreenArea()
			return UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default
				or (Vector2.new(mouse.X + insetX, mouse.Y + insetY) - position).Magnitude < 2
		end
		local function movePointer(position)
			if mouseHeld() then
				return
			elseif position ~= sharedPointerPosition then
				sendMousePosition(position)
			end
			observed(POINTER_OBSERVE_SECONDS, function()
				return pointerAt(position)
			end)
		end
		local function pressAt(action, position, target): (Vector2?, any)
			local button = mouseButtonOf(action.button)
			local middle = if mouseHeld() then viewportCenter() else nil
			local at = middle or position
			local placed = (target == nil or middle ~= nil) and at == sharedPointerPosition
			local under, detector, problem
			local function ready(): boolean
				local aim = if target
					then aimAt(target, position)
					else { position = position, under = underPointer(at) }
				if aim.position == nil then
					problem = aim.problem
					return true
				end
				placed = placed and aim.position == position
				position, under = aim.position, aim.under
				at = middle or position
				detector = clickDetectorOf(under.part)
				watchDetector(detector)
				if not placed then
					placed = true
					sendMousePosition(at)
				end
				return if detector then watchedDetector.over else pointerAt(at)
			end
			if not observed(POINTER_OBSERVE_SECONDS, ready) and detector then
				observed(1, ready)
			end
			if problem ~= nil then
				return nil, refuse(action, problem, target)
			end
			local press = nil
			if target == nil or not target:IsA("GuiObject") then
				press = {
					hit = recordHit(at, under, target),
					target = target,
					under = under,
					mouseTarget = if under.part then localPlayerMouse().Target else nil,
					detector = detector,
					watch = watchedDetector,
					over = watchedDetector.over,
					taken = watchedDetector.taken,
				}
			end
			if lastPress.begins then
				lastPress.begins()
			end
			lastPress.object = target or under.gui or under.top
			sendMouseButton(position, button, true, 0)
			-- Once a finger tapped in a scrolling list and the touch screen went, the
			-- engine withholds one press from the element behind that list.
			local taker = if lastPress.touched and not UserInputService.TouchEnabled then underPointer(at).gui else nil
			if
				taker
				and observed(POINTER_OBSERVE_SECONDS, function()
					return isPressed(button)
				end)
				and taker.GuiState == Enum.GuiState.Hover
			then
				sendMouseButton(position, button, true, 0)
			end
			actsNow(action)
			heldButtons[button.Name].press = if under.part then press else nil
			return position, nil
		end
		local function missNote(press): string
			local detector = press.detector
			local player = game:GetService("Players").LocalPlayer
			local held = player.Character and player.Character:FindFirstChildOfClass("Tool")
			local note = if held then `the click went to {held.Name} in the hand` else "no ClickDetector"
			if detector ~= nil then
				local studs = player:DistanceFromCharacter(press.under.point)
				local reach = detector.MaxActivationDistance
				note = if studs > reach
					then `its ClickDetector reaches {reach} studs; the player is {math.round(studs)} away`
					elseif held then `its ClickDetector takes no clicks while the player holds {held.Name}; the tool's hotbar key puts it away`
					else "its ClickDetector did not take the click"
			end
			local seen = press.mouseTarget
			if seen ~= press.under.part and not (press.target and within(seen, clickScope(press.target))) then
				note ..= `; Mouse.Target was {if seen then pathOf(seen) else "nil"}`
			end
			return note
		end
		local function releaseAt(position, button, click: boolean?)
			local held = heldButtons[button.Name]
			local press = if held then held.press else nil
			if held and (position ~= held.position or position ~= sharedPointerPosition) then
				movePointer(position)
			end
			sendMouseButton(position, button, false, 0)
			if press == nil then
				return
			end
			if press.detector ~= nil then
				local function taken(): boolean
					return press.watch.taken > press.taken or press.detector.Parent == nil
				end
				local draggedOff = not click and press.over and not press.watch.over
				if taken() or (not draggedOff and observed(1, taken)) then
					verifiedClicks += 1
					return
				elseif draggedOff then
					return
				end
				unconfirmedClicks += 1
			elseif press.target == nil then
				return
			end
			press.hit.note = missNote(press)
			if table.find(hits, press.hit) == nil then
				table.insert(hits, press.hit)
			end
		end
		-- Text reaches a box from the frame after its focus landed; the text
		-- action then checks that it arrived in this box.
		local function awaitTextBoxFocus(target, refusal)
			local deadline = os.clock() + 1
			while UserInputService:GetFocusedTextBox() ~= target and os.clock() < deadline do
				RunService.Heartbeat:Wait()
				assertOperationOwnership(operationGeneration)
			end
			if UserInputService:GetFocusedTextBox() ~= target then
				error(refusal, 0)
			end
			RunService.Heartbeat:Wait()
			assertOperationOwnership(operationGeneration)
		end
		-- Why a press that fired no event may have missed, read after it, and
		-- whether no such press can arrive.
		local function missedPress(target): (string, boolean?)
			local aim = aimAtGui(target)
			if aim.hidden then
				return "the element went away on the press"
			elseif aim.problem then
				return aim.problem
			end
			local layer = layerOf(target)
			if standsInWorld(layer) and layer:FindFirstAncestorOfClass("PlayerGui") == nil then
				return `{pathOf(layer)} is in Workspace, and a {layer.ClassName} takes input only under PlayerGui: put it in StarterGui with its Adornee set`,
					true
			elseif layer:IsA("SurfaceGui") and not layer.Active then
				return `{pathOf(layer)} has Active=false`
			end
			if UserInputService.MouseBehavior == Enum.MouseBehavior.LockCurrentPosition then
				return "the game holds the mouse where it was, as while the right button turns the camera"
			end
			return "it is in place and uncovered, so the game reads the press another way (MouseButton1Down, InputBegan) or the element sits under a GUI that takes input"
		end
		-- Clicks what a path or id names where a player can see and reach it, a
		-- GUI element after scrolling it into view, and returns the refusal
		-- otherwise. A left click on a button counts as verified once it fired
		-- Activated or MouseButton1Click, neither more than once (a button the
		-- game turns inactive on the press fires only the second), on a text box
		-- once it took focus. `lenient` leaves a button that fired neither (one
		-- that opens a prompt or replaces itself on the press) unconfirmed, not
		-- failed.
		local function sendVerifiedClick(action): any
			assertOperationOwnership(operationGeneration)
			local target, found = findTarget(action)
			if target == nil then
				return refuse(action, found.error)
			end
			noteNearest(action, target, found)
			restGui(target, action)
			local aim = aimAt(target)
			if aim.position == nil then
				return refuse(action, aim.problem, target)
			end
			local taker = target
			if target:IsA("GuiObject") and not isControl(target) then
				local under = underPointer(aim.position).gui
				taker = if under and isControl(under) then under else nil
				table.insert(hits, {
					x = aim.position.X,
					y = aim.position.Y,
					path = pathOf(under or target),
					note = if taker then nil else "no button there",
				})
			end
			local pressed = taker ~= nil and taker:IsA("GuiButton")
			if pressed and taker.Interactable == false then
				return refuse(action, `GUI element {pathOf(taker)} is disabled (Interactable is false); nothing was pressed`)
			end
			local button = mouseButtonOf(action.button)
			local left = button == Enum.UserInputType.MouseButton1
			local activated, clicked = 0, 0
			local connections = {}
			if left and pressed then
				connections[1] = taker.Activated:Connect(function()
					activated += 1
				end)
				connections[2] = taker.MouseButton1Click:Connect(function()
					clicked += 1
				end)
			end
			local okClick, refused = pcall(function()
				local position, refusal = pressAt(action, aim.position, target)
				if refusal then
					return refusal
				end
				task.wait(math.clamp((tonumber(action.holdMs) or 30) / 1000, 0, 10))
				assertOperationOwnership(operationGeneration)
				releaseAt(aimAt(target, position).position or position, button, true)
				if left and pressed then
					observed(1, function()
						return activated > 0 and clicked > 0
					end)
				end
				return nil
			end)
			for _, connection in connections do
				connection:Disconnect()
			end
			if not okClick then
				error(refused, 0)
			elseif refused or not left or taker == nil then
				return refused
			elseif taker:IsA("TextBox") then
				awaitTextBoxFocus(taker, `TextBox {pathOf(taker)} did not take focus after the click`)
			elseif not pressed then
				return nil
			elseif activated > 1 or clicked > 1 then
				error(`Expected one Activated and MouseButton1Click event, got {activated} and {clicked}`, 0)
			elseif activated == 0 and clicked == 0 then
				local reason, certain = missedPress(taker)
				if action.lenient and not certain then
					unconfirmedClicks += 1
					return nil
				end
				error(`Expected one Activated and MouseButton1Click event, got 0 and 0: {reason}`, 0)
			end
			verifiedClicks += 1
			return nil
		end
		local GuiService = game:GetService("GuiService")
		local coreGuiReport = nil
		-- Releasing a middle button that is not held fails after the engine's
		-- CoreGui hit test ("duplicate button state"), so this asks the engine
		-- whether Roblox UI takes a point without delivering anything.
		local function coreGuiTakesPoint(position: Vector2): boolean
			local okProbe, probeError = pcall(
				virtualInput.SendMouseButton,
				virtualInput,
				position,
				Enum.UserInputType.MouseButton3,
				false,
				0
			)
			return not okProbe and string.find(tostring(probeError), "hits CoreGUI", 1, true) ~= nil
		end
		local function coreGuiObjectsAt(position: Vector2)
			local insetX, insetY = guiScreenArea()
			local okList, objects =
				pcall(CoreGui.GetGuiObjectsAtPosition, CoreGui, position.X - insetX, position.Y - insetY)
			return if okList and type(objects) == "table" then objects else {}
		end
		-- The path of the hotbar element a click at `position` lands on: what
		-- Roblox shows topmost there and hides with the backpack.
		local function hotbarSlotAt(position: Vector2): string?
			restoreCoreGui()
			local function topmost(): string?
				for _, object in coreGuiObjectsAt(position) do
					if takesPress(object) then
						return object:GetFullName()
					end
				end
				return nil
			end
			local path = topmost()
			if path == nil or hotbarPaths[path] then
				return path
			end
			if not StarterGui:GetCoreGuiEnabled(Enum.CoreGuiType.Backpack) then
				return nil
			end
			local function follows(shown: boolean): boolean
				StarterGui:SetCoreGuiEnabled(Enum.CoreGuiType.Backpack, shown)
				for _ = 1, RELEASE_OBSERVE_FRAMES do
					RunService.Heartbeat:Wait()
					if (topmost() == path) == shown then
						return true
					end
				end
				return false
			end
			local hides = follows(false)
			if not follows(true) or not hides then
				return nil
			end
			hotbarPaths[path] = true
			return path
		end
		local function normalizedLabel(text: string): string
			return string.lower(string.match(text, "^%s*(.-)%s*$") or "")
		end
		rememberPromptOf = function(object)
			local _, layer = coreGuiBranch(object)
			if layer == nil then
				return
			end
			local whole = true
			for _, hidden in hiddenSystemUi do
				whole = whole and not hidden:IsDescendantOf(layer)
			end
			for _, entry in promptButtons(layer) do
				if seenPromptButtons[entry.button] == nil or whole then
					seenPromptButtons[entry.button] =
						{ label = entry.label, corner = entry.button.AbsolutePosition, size = entry.button.AbsoluteSize }
				end
			end
		end
		rememberPromptAt = function(position: Vector2)
			for _, object in coreGuiObjectsAt(position) do
				rememberPromptOf(object)
			end
		end
		local function openPromptButtonsNote(): string
			local labels = {}
			for _, layer in openPrompts() do
				for _, entry in promptButtons(layer) do
					if #labels < 8 then
						labels[#labels + 1] = if entry.label ~= "" then `'{entry.label}'` else entry.button:GetFullName()
					end
				end
			end
			return if #labels > 0 then `; the open Roblox prompts have {table.concat(labels, ", ")}` else ""
		end
		-- A purchase is a test purchase where Studio's dialog says so.
		local function showsTestPurchase(scope): boolean
			for _, descendant in scope:GetDescendants() do
				if
					(descendant:IsA("TextLabel") or descendant:IsA("TextButton"))
					and isEffectivelyVisible(descendant)
					and string.find(string.lower(descendant.ContentText), "this is a test purchase", 1, true) ~= nil
				then
					return true
				end
			end
			return false
		end
		-- Whether a label declines: one of the dismissing labels that does not
		-- acknowledge.
		local function declines(text: string): boolean
			return table.find(CORE_GUI_DISMISS_LABELS, text) ~= nil
				and table.find(CORE_GUI_ACKNOWLEDGE_LABELS, text) == nil
		end
		-- Whether a label says that its button buys, or shows a price: digits
		-- with at most a currency or magnitude letter.
		local function sells(text: string): boolean
			local letters = string.gsub(text, "[%d%p%s\128-\255]", "")
			return (string.find(text, "%d") ~= nil and table.find({ "", "k", "m", "b", "r", "rk", "rm", "rb" }, letters) ~= nil)
				or string.find(text, "buy", 1, true) ~= nil
				or string.find(text, "purchase", 1, true) ~= nil
				or string.find(text, "subscribe", 1, true) ~= nil
		end
		-- Whether a text names an amount to pay: Robux, or digits beside a
		-- currency mark.
		local function prices(text: string): boolean
			if string.find(text, "robux", 1, true) ~= nil then
				return true
			end
			if string.find(text, "%d") == nil then
				return false
			end
			for _, mark in { "$", "\226\130\172", "\194\163", "\194\165" } do
				if string.find(text, mark, 1, true) ~= nil then
					return true
				end
			end
			return false
		end
		-- A dialog's own close button carries an icon, not a word.
		local function closes(button, text: string): boolean
			return string.find(string.lower(button.Name), "close", 1, true) ~= nil and not sells(text)
		end
		-- The dialog a button belongs to: the outermost button around it, as
		-- the frame of a dialog is, in an overlay that several dialogs share;
		-- else its whole prompt.
		local function dialogOf(button, layer)
			local scope = layer
			local node = button.Parent
			while node ~= nil and node ~= layer do
				if node:IsA("GuiButton") then
					scope = node
				end
				node = node.Parent
			end
			return scope
		end
		-- Why a button is not pressed for the caller: its press could spend
		-- Robux. A button that declines or closes never does, nor one that
		-- stands alone to acknowledge. Outside Studio every other button
		-- could. In Studio a dialog sells where a button of it says that it
		-- buys or shows a price, where it shows an amount to pay, or in a
		-- purchase prompt. Of such a dialog the button that buys is pressed
		-- where the dialog says the purchase is a test, as is an
		-- acknowledgement that stands beside a button that declines; an
		-- acknowledgement alone is a notice; nothing else of it is pressed.
		local function purchaseRefusal(layer, button, label: string): string?
			local text = normalizedLabel(label)
			local acknowledges = table.find(CORE_GUI_ACKNOWLEDGE_LABELS, text) ~= nil
			local scope = dialogOf(button, layer)
			local buttons = {}
			for _, entry in promptButtons(layer) do
				if scope == layer or entry.button:IsDescendantOf(scope) then
					buttons[#buttons + 1] = entry
				end
			end
			if declines(text) or closes(button, text) or (acknowledges and #buttons == 1) then
				return nil
			end
			if not RunService:IsStudio() then
				return "outside Studio a Roblox prompt is only declined, closed or acknowledged for you"
			end
			local chooses = false
			local selling = sells(text) or string.find(string.lower(layer.Name), "purchase", 1, true) ~= nil
			for _, entry in buttons do
				local other = normalizedLabel(entry.label)
				chooses = chooses or declines(other)
				selling = selling or sells(other)
			end
			for _, descendant in scope:GetDescendants() do
				if
					not selling
					and (descendant:IsA("TextLabel") or descendant:IsA("TextButton"))
					and isEffectivelyVisible(descendant)
					and prices(string.lower(descendant.ContentText))
				then
					selling = true
				end
			end
			if not selling or (acknowledges and not chooses) then
				return nil
			end
			if not sells(text) and not acknowledges then
				return "its dialog sells, and of such a dialog only the button that buys and those that decline or close are pressed for you"
			end
			if not showsTestPurchase(scope) then
				return 'it may confirm a purchase, which is done for you only on a dialog that shows "This is a test purchase"'
			end
			return nil
		end
		promptPressHint = function(button, label: string, point: string): string
			restoreSystemUi()
			local _, layer = coreGuiBranch(button)
			local declined = "`inp dismiss` declines or hides the prompt."
			if layer == nil or purchaseRefusal(layer, button, label) ~= nil then
				return declined
			end
			local pressBy = if label ~= "" and string.find(label, "[%s,]") == nil then label else point
			return `\`inp press {pressBy}\` presses it; {declined}`
		end
		-- The button that answers a prompt without accepting it: one that
		-- declines before the prompt's own close button, and that before one
		-- that acknowledges.
		local function dismissButton(layer)
			local best, bestRank, bestLabel = nil, math.huge, ""
			for _, descendant in layer:GetDescendants() do
				if descendant:IsA("GuiButton") and isEffectivelyVisible(descendant) then
					local label = buttonLabel(descendant)
					local text = normalizedLabel(label)
					local rank = table.find(CORE_GUI_DISMISS_LABELS, text)
					if rank ~= nil and not declines(text) then
						rank += #CORE_GUI_DISMISS_LABELS + 1
					elseif rank == nil and closes(descendant, text) then
						rank = #CORE_GUI_DISMISS_LABELS + 1
					end
					if rank ~= nil and rank < bestRank then
						best, bestRank, bestLabel = descendant, rank, label
					end
				end
			end
			return best, bestLabel
		end
		-- Virtual input never reaches Roblox UI, so the prompt's ScreenGui moves
		-- into PlayerGui for the click and the prompt handles it as a player's;
		-- it goes back if it is still open afterwards. A prompt that works on
		-- its answer (a purchase) keeps the button for `answerSeconds` more.
		local function pressCoreGuiButton(button, layer, answerSeconds: number): (boolean, string?)
			local localPlayer = game:GetService("Players").LocalPlayer
			local playerGui = if localPlayer then localPlayer:FindFirstChildOfClass("PlayerGui") else nil
			if playerGui == nil then
				return false, "PlayerGui is not available"
			end
			local parent = layer.Parent
			local displayOrder = layer.DisplayOrder
			local topOrder = displayOrder
			for _, child in playerGui:GetChildren() do
				if child:IsA("ScreenGui") then
					topOrder = math.max(topOrder, child.DisplayOrder + 1)
				end
			end
			local moved = false
			local okClick, clickError = pcall(function()
				layer.Parent = playerGui
				moved = true
				layer.DisplayOrder = topOrder
				pressingPrompt = true
				local refused = sendVerifiedClick({ id = getInstanceDebugId(button), holdMs = 30 })
				if refused then
					error(refused.error, 0)
				end
			end)
			pressingPrompt = false
			if okClick then
				local deadline = os.clock() + 1
				while layer.Parent == playerGui and isEffectivelyVisible(button) and os.clock() < deadline do
					RunService.Heartbeat:Wait()
				end
			end
			local closed = moved and not (layer.Parent == playerGui and isEffectivelyVisible(button))
			if layer.Parent == playerGui then
				pcall(function()
					layer.Parent = parent
				end)
			end
			pcall(function()
				layer.DisplayOrder = displayOrder
			end)
			if okClick and not closed then
				local deadline = os.clock() + answerSeconds
				while isEffectivelyVisible(button) and os.clock() < deadline do
					RunService.Heartbeat:Wait()
				end
				closed = not isEffectivelyVisible(button)
			end
			assertOperationOwnership(operationGeneration)
			if closed then
				return true, nil
			end
			return false, if okClick then "the prompt stayed open after the click" else tostring(clickError)
		end
		local function coreGuiResult()
			if coreGuiReport == nil then
				coreGuiReport = {}
			end
			return coreGuiReport
		end
		local function appendReport(report, key, value)
			report[key] = report[key] or {}
			table.insert(report[key], value)
		end
		local function finishCoreGui(report)
			local focused = robloxTextBox()
			if focused then
				local path = focused:GetFullName()
				local okRelease, releaseError = pcall(focused.ReleaseFocus, focused)
				if not okRelease then
					error(`Could not release keyboard focus from {path}: {tostring(releaseError)}`, 0)
				end
				report.focusReleased = path
				RunService.Heartbeat:Wait()
			end
			report.holdsKeyboard = string.find(keyboardProbe(), "keyboard focus", 1, true) ~= nil
			report.menuOpen = if report.holdsKeyboard and GuiService.MenuIsOpen then true else nil
		end
		local function dismissCoreGui(position: Vector2)
			restoreSystemUi()
			local report = coreGuiResult()
			for _ = 1, 4 do
				if not coreGuiTakesPoint(position) then
					break
				end
				local element = nil
				for _, object in coreGuiObjectsAt(position) do
					if object:IsA("GuiButton") or (object:IsA("GuiObject") and object.Active) then
						element = object
						break
					end
					element = element or (if object:IsA("GuiObject") then object else nil)
				end
				if element == nil then
					break
				end
				local branch, layer = coreGuiBranch(element)
				local pressed = false
				local button, label = nil, ""
				if layer ~= nil then
					button, label = dismissButton(layer)
					if button ~= nil and purchaseRefusal(layer, button, label) ~= nil then
						button = nil
					end
				end
				if button ~= nil then
					local path = button:GetFullName()
					local pressError
					pressed, pressError = pressCoreGuiButton(button, layer, 0)
					if pressed then
						appendReport(report, "pressed", { button = path, label = label })
					else
						report.pressError = `{path}: {pressError}`
					end
				end
				if not pressed then
					local target = layer or branch
					local path = target:GetFullName()
					local okHide, hideError = pcall(function()
						if layer ~= nil then
							layer.Enabled = false
						else
							branch.Visible = false
						end
					end)
					if not okHide then
						error(`Could not hide {path}: {tostring(hideError)}`, 0)
					end
					appendReport(report, "hidden", path)
				end
				task.wait()
				assertOperationOwnership(operationGeneration)
			end
			finishCoreGui(report)
		end
		-- Escape closes the Roblox menu, and only the daemon can send it there:
		-- returns the press or release still to play, or nil once it is closed.
		local function closeRobloxMenu(sent)
			if sent then
				sendKey(sent.down, Enum.KeyCode.Escape, sent)
			end
			if not sent or sent.down then
				return { code = Enum.KeyCode.Escape.Value, name = "Escape", down = not sent }
			end
			if not observed(KEY_OBSERVE_SECONDS, function()
				return not GuiService.MenuIsOpen
			end) then
				error("The Roblox menu stays open after Escape", 0)
			end
			coreGuiResult().menuClosed = true
			return nil
		end
		local function pressCoreGui(label: string?, position: Vector2)
			restoreSystemUi()
			local button = nil
			if label ~= nil then
				local wanted = normalizedLabel(label)
				local named = {}
				for _, descendant in CoreGui:GetDescendants() do
					if
						descendant:IsA("GuiButton")
						and isEffectivelyVisible(descendant)
						and (normalizedLabel(buttonLabel(descendant)) == wanted or string.lower(descendant.Name) == wanted)
					then
						named[#named + 1] = descendant:GetFullName()
						button = descendant
					end
				end
				if #named == 0 then
					error(`No visible Roblox button is labelled or named '{label}'{openPromptButtonsNote()}`, 0)
				elseif #named > 1 then
					error(`'{label}' matches {#named} Roblox buttons: {table.concat(named, "; ")}`, 0)
				end
			else
				for _, object in coreGuiObjectsAt(position) do
					if object:IsA("GuiButton") then
						button = object
						break
					end
				end
				if button == nil then
					error(`No Roblox button is at {position.X},{position.Y}`, 0)
				end
			end
			local path = button:GetFullName()
			local _, layer = coreGuiBranch(button)
			if layer == nil then
				error(
					if GuiService.MenuIsOpen
						then `{path} belongs to the Roblox menu and cannot be pressed; {MENU_WAY}`
						else `{path} shares its ScreenGui with other Roblox UI and cannot be pressed; dismiss hides it`,
					0
				)
			end
			local buttonText = buttonLabel(button)
			local refusal = purchaseRefusal(layer, button, buttonText)
			if refusal ~= nil then
				error(`{path} is not pressed: {refusal}. \`inp dismiss\` declines or hides the prompt`, 0)
			end
			local answerSeconds = if sells(normalizedLabel(buttonText)) then 15 else 0
			local pressed, pressError = pressCoreGuiButton(button, layer, answerSeconds)
			if not pressed then
				error(`Could not press {path}: {pressError}`, 0)
			end
			local report = coreGuiResult()
			appendReport(report, "pressed", { button = path, label = buttonText })
			for _, open in openPrompts() do
				for _, entry in promptButtons(open) do
					appendReport(report, "buttonsNow", if entry.label ~= "" then entry.label else entry.button.Name)
				end
			end
			finishCoreGui(report)
		end
		local skipped, walks, looks = {}, {}, {}
		local step
		local ok, result = xpcall(function()
			local hotbarSlot, native, submittedBy
			local resumed = actions[1].sent ~= nil
			local finishProfile = if resumed then pausedProfile else nil
			pausedProfile = nil
			local measure = not resumed and (actions[1].timed or actions[1].profileSeconds)
			if not resumed then
				for keyCode, held in table.clone(heldKeys) do
					if held == "native" and gameHoldsKey(keyCode) == false then
						heldKeys[keyCode] = nil
					end
				end
				for name, held in table.clone(heldButtons) do
					if held.slot and not isPressed(held.button) then
						heldButtons[name] = nil
					end
				end
			end
			for index, action in actions do
				assertOperationOwnership(operationGeneration)
				local actionType = tostring(action.type or "")
				step = action.step
				if action.optional then
					local target, found = findTarget(action)
					local hidden = if target then aimAt(target).hidden else found.absent
					if hidden then
						table.insert(skipped, action.path)
						continue
					end
				end
				if measure and actionType ~= "wait" and actionType ~= "wait-for" then
					finishProfile = frameProfile(actions[1].profileSeconds)
					assertOperationOwnership(operationGeneration)
					if actions[1].timed then
						actionUnixMs, timedAction = BridgePace.unixMillis(), action
					end
					measure = false
				end
				if actionType == "wait" then
					task.wait(math.clamp((tonumber(action.ms) or 0) / 1000, 0, 10))
					assertOperationOwnership(operationGeneration)
					pointerSentThisFrame = false
				elseif actionType == "wait-for" then
					local path = tostring(action.path or "")
					if path == "" then
						error("wait-for requires a GUI path", 0)
					end
					local timeoutSeconds = math.clamp((tonumber(action.ms) or 5000) / 1000, 0, 60)
					local deadline = os.clock() + timeoutSeconds
					local lastRefusal, matched, missing
					local polls = 0
					repeat
						if action.actionable then
							for candidate in string.gmatch(path, "[^|]+") do
								local target, found = findTarget({ path = string.match(candidate, "^%s*(.-)%s*$") })
								local aim = if target then aimAt(target) else { problem = found.error }
								if aim.position then
									matched = pathOf(target)
									break
								end
								lastRefusal = aim.hidden or aim.problem
							end
						else
							matched, lastRefusal, missing = meets(path)
						end
						polls += 1
						if matched or os.clock() >= deadline then break end
						RunService.Heartbeat:Wait()
						assertOperationOwnership(operationGeneration)
					until false
					if not matched then
						local visible = guiInventory({ limit = 6, include = { "screen" } })
						local alternatives = {}
						for _, item in visible.items or {} do
							table.insert(alternatives, item.p)
						end
						local duration = if timeoutSeconds < 1 then `{math.round(timeoutSeconds * 1000)}ms` else `{timeoutSeconds}s`
						return {
							ok = false,
							error = `Timed out after {duration} waiting for {path}: {lastRefusal}. {if visible.screen then `{visible.screen}. ` else ""}Visible: {table.concat(alternatives, ", ")}. Run rbx ui`,
							failedStep = tonumber(action.step),
						}
					end
					local note = if missing and polls == 1 then `it was not there before either: {lastRefusal}` else nil
					if note or matched ~= path then
						table.insert(matches, { step = action.step, path = matched, note = note })
					end
					pointerSentThisFrame = false
				elseif actionType == "key" then
					local keyCode = Enum.KeyCode[tostring(action.key or "")]
					if keyCode == nil then
						error("Unknown key " .. tostring(action.key), 0)
					end
					local box = if keyCode == Enum.KeyCode.Return or keyCode == Enum.KeyCode.KeypadEnter then robloxTextBox() else nil
					if box and action.down then
						box:ReleaseFocus(true)
						coreGuiResult().submitted = box:GetFullName()
						submittedBy = keyCode
					elseif submittedBy == keyCode then
						submittedBy = nil
					elseif not sendKey(action.down == true, keyCode, action.sent) then
						native = { code = keyCode.Value, name = keyCode.Name }
					end
				elseif actionType == "text" then
					local text = tostring(action.text or "")
					-- A game may focus the box some frames after the action before.
					observed(KEY_OBSERVE_SECONDS, function()
						return UserInputService:GetFocusedTextBox() ~= nil
					end)
					local box = UserInputService:GetFocusedTextBox()
					if box and box:IsDescendantOf(CoreGui) then
						box.Text ..= text
						box.CursorPosition = #box.Text + 1
						coreGuiResult().typedInto = box:GetFullName()
					else
						local function sendText()
							local okSend, sendError = pcall(virtualInput.SendTextInput, virtualInput, text)
							if not okSend then
								error(keyboardRefusal(sendError), 0)
							end
						end
						sendText()
						if box == nil then
							error("No text box has the focus, so nothing took the text; click one first", 0)
						end
						-- The engine types on a later frame, before which a Return
						-- would close the box, and drops text sent in the frame the
						-- box took focus. A handler that puts the old text back
						-- changed it all the same: the signal sees that.
						local arrived = text == ""
						local connection = box:GetPropertyChangedSignal("Text"):Connect(function()
							arrived = true
						end)
						local function hasArrived(): boolean
							return arrived
						end
						textObserved = observed(KEY_OBSERVE_SECONDS, hasArrived)
						if not textObserved then
							box:CaptureFocus()
							RunService.Heartbeat:Wait()
							assertOperationOwnership(operationGeneration)
							sendText()
							textObserved = observed(KEY_OBSERVE_SECONDS, hasArrived)
						end
						connection:Disconnect()
					end
				elseif actionType == "release" then
					releaseHeldInput()
				elseif actionType == "go" then
					local walked = api.walk(action.walk, hand)
					if not walked.ok then
						local refusal = refuse(action, walked.error)
						refusal.absent = walked.absent
						if walked.absent and action.step and workspace.StreamingEnabled then
							refusal.error ..= "; if only the server has it, `rbx go` finds it"
						end
						return refusal
					end
					walked.step = action.step
					table.insert(walks, walked)
					pointerSentThisFrame = false
				elseif actionType == "look" then
					local target, found
					if action.at then
						local x, y, z = table.unpack(action.at)
						target = if z then Vector3.new(x, y, z) else api.ground(x, y)
						if target == nil then
							return refuse(action, `There is no ground at {x},{y}`)
						end
					else
						target, found = findTarget(action)
					end
					if target == nil then
						return refuse(action, found.error)
					elseif typeof(target) == "Instance" and target:IsA("GuiObject") and not standsInWorld(layerOf(target)) then
						return refuse(action, `{pathOf(target)} is on the screen, not in the world; \`move\` puts the pointer on it`)
					end
					if found then
						noteNearest(action, target, found)
					end
					table.insert(looks, { step = action.step, view = hand.look(target) })
					pointerSentThisFrame = false
				elseif actionType == "dismiss" and (action.sent or GuiService.MenuIsOpen) then
					native = closeRobloxMenu(action.sent)
				elseif actionType == "dismiss" or actionType == "press" then
					local position = if action.x ~= nil and action.y ~= nil
						then Vector2.new(tonumber(action.x) or 0, tonumber(action.y) or 0)
						else viewportCenter()
					if actionType == "dismiss" then
						dismissCoreGui(position)
					else
						pressCoreGui(if action.label ~= nil then tostring(action.label) else nil, position)
					end
				elseif actionType == "focus" then
					local target = findGui(action)
					if target == nil or not target:IsA("TextBox") then
						error("The requested TextBox is no longer available", 0)
					end
					target:CaptureFocus()
					awaitTextBoxFocus(target, "The requested TextBox did not receive focus")
				elseif actionType == "click" or actionType == "right-click" then
					-- A click that cannot be verified ends the batch with the
					-- sender's `step` for it and what can be clicked instead.
					local okClick, refused = pcall(sendVerifiedClick, action)
					if not okClick then
						assertOperationOwnership(operationGeneration)
						refused = refuse(action, tostring(refused))
					end
					if refused then
						return refused
					end
				elseif actionType == "touch" or actionType == "touch-move" then
					local finger = action.finger
					local touch = sharedTouches[finger]
					local begins = actionType == "touch" and action.down
					if begins and touch then
						error(`Finger {finger} is already down: \`touch-up {finger}\` lifts it`, 0)
					elseif not begins and not touch then
						error(`Finger {finger} is not down: \`touch {finger} X,Y\` puts it down`, 0)
					elseif begins and not UserInputService.TouchEnabled then
						error('This client has no touch screen: `rbx play -r --device "iPhone 16 Pro"` starts its test as a phone', 0)
					end
					if touch then
						awaitTouch(touch)
					end
					if actionType == "touch" and not begins then
						awaitPointerFrame()
						virtualInput:SendTouch(finger, Enum.UserInputState.End, touch.position)
						sharedTouches[finger] = nil
					else
						local position, refused, target = touch and touch.position, nil, nil
						if action.path or action.x then
							position, refused, target = pointerTarget(action, begins)
						end
						if refused ~= nil then
							assertOperationOwnership(operationGeneration)
							return refused
						end
						position += Vector2.new(action.byX or 0, action.byY or 0)
						if begins then
							if target == nil then
								recordHit(position, underPointer(position))
							end
							awaitPointerFrame()
							sendPointer(position, function()
								virtualInput:SendTouch(finger, Enum.UserInputState.Begin, position)
							end, true)
							sharedTouches[finger] = { position = position }
						else
							moveTouch(finger, touch, position, math.min(action.ms / 1000, MOST_TOUCH_MOVE_SECONDS))
						end
					end
				elseif actionType == "drag" then
					local from, refused, target = pointerTarget(action, true)
					local to = nil
					if refused == nil then
						to, refused =
							pointerTarget({ path = action.toPath, x = action.toX, y = action.toY, step = action.step })
					end
					if refused == nil then
						from, refused = pressAt(action, from, target)
					end
					if refused ~= nil then
						assertOperationOwnership(operationGeneration)
						return refused
					end
					local button = mouseButtonOf(action.button)
					local seconds = math.clamp((tonumber(action.ms) or 300) / 1000, 0, 10)
					local started = os.clock()
					local moves = 0
					local at = from
					local alpha, turned
					repeat
						moves += 1
						alpha = if seconds > 0 then math.min((os.clock() - started) / seconds, 1) else 1
						alpha = math.min(alpha, moves / DRAG_MIN_MOVES)
						local last = at
						at = from + (to - from) * alpha
						turned = sendMousePosition(at, last)
					until alpha >= 1
					sayMouseFree(turned, if target and target:IsA("GuiObject") then nil else hits[#hits])
					releaseAt(to, button)
				else
					local down = actionType == "button" and action.down == true
					local position, refused, target, problem = pointerTarget(action, down)
					if refused ~= nil then
						assertOperationOwnership(operationGeneration)
						return refused
					end
					local button = mouseButtonOf(action.button)
					local held = heldButtons[button.Name]
					if actionType == "move" then
						local hit = nil
						local after = actions[index + 1]
						local presses = after ~= nil and after.type == "button"
						local mouseIsHeld = mouseHeld()
						if held and held.slot and held.position == position then
							hotbarSlot = held.slot
						else
							hotbarSlot = if action.hotbar then hotbarSlotAt(position) else nil
						end
						if target and target:IsA("GuiObject") then
							if problem then
								table.insert(hits, { x = position.X, y = position.Y, path = pathOf(target), note = problem })
							end
						elseif not mouseIsHeld then
							local under = underPointer(position, if target then clickScope(target) else nil)
							hit = recordHit(position, under, target, hotbarSlot)
							if next(heldButtons) == nil then
								watchDetector(clickDetectorOf(under.part))
							end
						end
						if hotbarSlot then
							sharedPointerPosition = position
						elseif mouseIsHeld and presses and target == nil then
							if (position - viewportCenter()).Magnitude > 1 then
								turnTo(position)
							end
						else
							local from = if UserInputService.MouseBehavior == Enum.MouseBehavior.LockCenter
								then viewportCenter()
								else UserInputService:GetMouseLocation()
							local turned = sendMousePosition(position, from)
							if not presses then
								sayMouseFree(turned, hit)
							end
						end
					elseif actionType == "button" then
						local slot = if down then hotbarSlot else held and held.slot
						if action.sent then
							heldButtons[button.Name] =
								if down then { button = button, position = position, slot = action.sent.slot } else nil
							sharedPointerPosition = position
						elseif slot then
							if not sendMouseButton(position, button, down, 0, slot) then
								native = { code = button.Value, name = button.Name, x = position.X, y = position.Y, slot = slot }
							end
						elseif down then
							position, refused = pressAt(action, position, target)
							if refused ~= nil then
								return refused
							end
						else
							releaseAt(position, button)
						end
					elseif actionType == "scroll" then
						movePointer(position)
						virtualInput:SendPointerAction(position, { Wheel = tonumber(action.delta) or 0 })
					else
						error("Unknown virtual input action " .. actionType, 0)
					end
				end
				endMouseHold()
				local released = actionType == "key" and not action.down
				if not released and actionType ~= "wait" and actionType ~= "wait-for" then
					lastPress.at = os.clock()
				end
				if native then
					native.index = index - 1
					native.down = if native.down == nil then action.down == true else native.down
					pausedProfile, finishProfile = finishProfile, nil
					break
				end
			end
			for _, touch in if native then {} else sharedTouches do
				awaitTouch(touch)
			end
			task.wait()
			assertOperationOwnership(operationGeneration)
			return {
				ok = true,
				actions = if native then native.index else #actions,
				native = native,
				hits = if #hits > 0 then hits else nil,
				matches = if #matches > 0 then matches else nil,
				skipped = if #skipped > 0 then skipped else nil,
				walks = if #walks > 0 then walks else nil,
				looks = if #looks > 0 then looks else nil,
				profile = if finishProfile then finishProfile() else nil,
				actionUnixMs = actionUnixMs,
				verifiedClicks = verifiedClicks,
				unconfirmedClicks = if unconfirmedClicks > 0 then unconfirmedClicks else nil,
				textObserved = textObserved,
				throughSystemUi = if #throughSystemUi > 0 then throughSystemUi else nil,
				coreGui = coreGuiReport,
			}
		end, function(message)
			return message
		end)
		if not ok or result.ok ~= true then
			releaseHeldInput()
		end
		endMouseHold()
		restoreCoreGui()
		restoreSystemUi()
		if not ok then
			assertOperationOwnership(operationGeneration)
			return { ok = false, error = tostring(result), failedStep = step }
		end
		if type(result) == "table" then
			local held = {}
			for keyCode in pairs(heldKeys) do
				held[#held + 1] = keyCode.Name
			end
			table.sort(held)
			if #held > 0 then
				result.heldKeys = held
			end
			local buttons = {}
			for name in pairs(heldButtons) do
				buttons[#buttons + 1] = MOUSE_BUTTON_NAMES[name] or name
			end
			table.sort(buttons)
			if #buttons > 0 then
				result.heldButtons = buttons
			end
			local fingers = {}
			for finger in pairs(sharedTouches) do
				fingers[#fingers + 1] = finger
			end
			table.sort(fingers)
			if #fingers > 0 then
				result.heldTouches = fingers
			end
			if next(keysObserved) ~= nil then
				result.keysObserved = keysObserved
				local box = UserInputService:GetFocusedTextBox()
				result.keyboardIn = if box then `{pathOf(box)} has the keyboard focus, so the game gets no keys; \`key Return\` leaves it` else nil
			end
		end
		return result
	end

	function api.walkCharacter(params)
		local result = api.sendVirtualInput({ actions = { { type = "go", walk = params } } })
		return if result.ok then result.walks[1] else result
	end

	function api.getConsoleOutput(params)
		local sinceSeq = tonumber(params.sinceSeq) or tonumber(params.since) or tonumber(params.cursorSeq) or 0
		local limit = if params.clear == true
			then CONSOLE_BUFFER_LIMIT
			else math.clamp(tonumber(params.limit) or 200, 1, CONSOLE_BUFFER_LIMIT)
		local entries = {}
		local truncated = false
		local hasMore = false
		local nextSeq = consoleSeq

		if params.cursorOnly ~= true then
			if sinceSeq > 0 then
				local oldest = consoleEntryAt(1)
				truncated = oldest ~= nil and sinceSeq < oldest.seq - 1
				for position = 1, consoleCount do
					local entry = consoleEntryAt(position)
					if entry and entry.seq > sinceSeq then
						if #entries >= limit then
							hasMore = true
							break
						end
						entries[#entries + 1] = entry
					end
				end
				if #entries > 0 then
					nextSeq = entries[#entries].seq
				end
			else
				local startPosition = if params.fromOldest == true then 1 else math.max(1, consoleCount - limit + 1)
				truncated = consoleDropped or params.fromOldest ~= true and startPosition > 1
				for position = startPosition, consoleCount do
					if #entries >= limit then
						hasMore = true
						break
					end
					entries[#entries + 1] = consoleEntryAt(position)
				end
				if #entries > 0 then
					nextSeq = entries[#entries].seq
				end
			end
		end
		if params.clear == true then
			table.clear(consoleBuffer)
			consoleStart = 1
			consoleCount = 0
			consoleDropped = false
		end
		return {
			ok = true,
			entries = entries,
			count = #entries,
			nextSeq = nextSeq,
			truncated = truncated,
			hasMore = hasMore,
			epoch = consoleEpoch,
		}
	end

	function api.captureViewportProbe(params)
		local operationGeneration = cancellationGeneration
		assertOperationOwnership(operationGeneration)
		local action = string.lower(tostring(params.action or "start"))
		if action == "stop" or action == "clear" then
			if captureProbeGui ~= nil then
				captureProbeGui:Destroy()
			end
			captureProbeGui = nil
			captureProbeFrame = nil
			return { ok = true, action = "stop" }
		end
		local colors = params.colors
		if type(colors) ~= "table" or #colors ~= 16 then
			return { ok = false, error = "Capture probe requires 16 colors" }
		end
		local packedColors = table.create(16)
		for index = 1, 16 do
			local packed = tonumber(colors[index])
			if not packed or packed % 1 ~= 0 or packed < 0 or packed > 0xFFFFFF then
				return { ok = false, error = ("Capture probe color %d must be a 24-bit integer"):format(index) }
			end
			packedColors[index] = packed
		end
		if action == "start" then
			local previousGui = captureProbeGui
			local screen = Instance.new("ScreenGui")
			screen.Name = "__ReniumCaptureProbe"
			screen.Archivable = false
			screen.DisplayOrder = 2147483647
			screen.IgnoreGuiInset = true
			screen.ResetOnSpawn = false
			screen.ZIndexBehavior = Enum.ZIndexBehavior.Global
			screen.ScreenInsets = Enum.ScreenInsets.None
			screen.ClipToDeviceSafeArea = false
			screen.SafeAreaCompatibility = Enum.SafeAreaCompatibility.None
			local frame = Instance.new("Frame")
			frame.Name = "Probe"
			frame.Archivable = false
			frame.BackgroundTransparency = 1
			frame.BorderSizePixel = 0
			frame.ClipsDescendants = true
			frame.Size = UDim2.fromScale(1, 1)
			frame.ZIndex = 2147483647
			for index = 1, 16 do
				local packed = packedColors[index]
				local tile = Instance.new("Frame")
				tile.Name = tostring(index)
				tile.Archivable = false
				tile.BackgroundColor3 = Color3.fromRGB(
					bit32.extract(packed, 16, 8),
					bit32.extract(packed, 8, 8),
					bit32.extract(packed, 0, 8)
				)
				tile.BackgroundTransparency = 0.98
				tile.BorderSizePixel = 0
				tile.Position = UDim2.fromScale(((index - 1) % 4) / 4, math.floor((index - 1) / 4) / 4)
				tile.Size = UDim2.fromScale(0.25, 0.25)
				tile.ZIndex = 2147483647
				tile.Parent = frame
			end
			frame.Parent = screen
			screen.Parent = game:GetService("CoreGui")
			task.wait()
			local okLease, leaseError = pcall(assertOperationOwnership, operationGeneration)
			if not okLease then
				screen:Destroy()
				error(leaseError, 0)
			end
			if previousGui ~= nil then
				previousGui:Destroy()
			end
			captureProbeGui = screen
			captureProbeFrame = frame
		elseif action == "phase" then
			if captureProbeFrame == nil or captureProbeFrame.Parent == nil then
				return { ok = false, error = "Capture probe is not active" }
			end
			local previousColors = table.create(16)
			for index = 1, 16 do
				local packed = packedColors[index]
				local tile = captureProbeFrame:FindFirstChild(tostring(index))
				if tile == nil then
					return { ok = false, error = "Capture probe tile is missing" }
				end
				previousColors[index] = tile.BackgroundColor3
				tile.BackgroundColor3 = Color3.fromRGB(
					bit32.extract(packed, 16, 8),
					bit32.extract(packed, 8, 8),
					bit32.extract(packed, 0, 8)
				)
			end
			task.wait()
			local okLease, leaseError = pcall(assertOperationOwnership, operationGeneration)
			if not okLease then
				for index = 1, 16 do
					local tile = captureProbeFrame and captureProbeFrame:FindFirstChild(tostring(index))
					if tile ~= nil then
						tile.BackgroundColor3 = previousColors[index]
					end
				end
				error(leaseError, 0)
			end
		else
			return { ok = false, error = `Unknown capture probe action '{action}'` }
		end
		return { ok = true, action = action }
	end

	local function runDeviceSimulator(params, operation, assertOwned)
		local function assertDeviceActive()
			assert(not operation.cancelled, "Device simulation request expired")
			assertOwned()
		end
		assertDeviceActive()
		local action = string.lower(tostring(params.action or "status"))
		local isClient = runtimeContext.bridgeRole == "play-client"
		local playRunning = api.isPlayModeRunning()
		if action == "session" then
			-- Studio takes this test for ended once another place ends one of its
			-- own; its windows have devices that nothing here has to restore.
			local lastTest = playSession.lastTest
			if not playSession.owned and lastTest and params.launchNonce == playSession.endedLaunchNonce then
				lastTest.sessionDevice = params.current or lastTest.sessionDevice
				return { ok = true, action = action }
			end
			assert(
				playSession.owned or params.restore,
				"Renium did not start this Play session, so its device stays as it is. When it ends, start your own with `rbx play -s --device NAME`"
			)
			deviceSession = deviceSession
				or if playSession.mode == "multi"
					then {}
					else {
						restore = assert(
							playSession.owned and editDevice or params.restore,
							"Studio's own device is unknown. Retry after `rbx play -r --device NAME`"
						),
					}
			deviceSession.current = params.current or deviceSession.current
			deviceSession.quality = params.restore and params.restore.quality or deviceSession.quality
			if not playSession.owned then
				endDeviceSession()
			end
			return { ok = true, action = action }
		end
		if playRunning and not isClient and action ~= "list" then
			assert(action == "capture-status", "Play is running without a connected client. Retry when `rbx cs` lists one")
			local shown = deviceSession and deviceSession.restore and deviceSession.current or editDevice
			return {
				ok = true,
				action = "status",
				playRunning = true,
				simulating = shown ~= nil and shown.action == "set",
			}
		end
		local engineService = game:GetService("StudioDeviceSimulatorService")
		-- Even if Studio refuses coroutine cancellation while an Async call is
		-- suspended, its eventual return cannot start another setter or rollback.
		local service = setmetatable({}, { __index = function(_, method)
			return function(_, ...)
				assertDeviceActive()
				local values = table.pack(engineService[method](engineService, ...))
				assertDeviceActive()
				return table.unpack(values, 1, values.n)
			end
		end })

		local function enumName(value)
			local text = tostring(value)
			return string.match(text, "[^%.]+$") or text
		end

		local function normalized(value)
			return (string.gsub(string.gsub(string.lower(tostring(value or "")), "%+", "plus"), "[^%w]", ""))
		end

		local function enumItem(enum, label, value, aliases)
			if value == nil then
				return nil
			end
			local key = normalized(value)
			for _, item in enum:GetEnumItems() do
				if normalized(item.Name) == (aliases[key] or key) then
					return item
				end
			end
			error(`Unknown {label} '{value}'`, 0)
		end
		local orientation = enumItem(Enum.ScreenOrientation, "orientation", params.orientation, { landscape = "landscaperight" })
		local scalingMode = enumItem(Enum.DeviceSimulatorScalingMode, "scaling mode", params.scalingMode, {
			physical = "scaletophysicalsize",
			actual = "actualresolution",
			fit = "fittowindow",
		})

		local function deviceInfo(deviceId)
			local info = service:GetDeviceInfoAsync(deviceId)
			return {
				id = tostring(info.DeviceId or deviceId),
				name = tostring(info.Name or deviceId),
				form = enumName(info.DeviceForm),
				custom = not not info.IsCustom,
				nativeWidth = tonumber(info.Width),
				nativeHeight = tonumber(info.Height),
				nativeResolutionOrientation = if info.Width >= info.Height then "Landscape" else "Portrait",
				nativePixelDensity = tonumber(info.PixelDensity),
				resolutionScale = tonumber(info.ResolutionScale),
				portraitKeyboardHeight = tonumber(info.PortraitKeyboardHeight),
				landscapeKeyboardHeight = tonumber(info.LandscapeKeyboardHeight),
			}
		end

		local function listDevices()
			local deviceIds = service:GetDeviceListAsync()
			local infos, waiting = table.create(#deviceIds, false), #deviceIds
			for index, deviceId in deviceIds do
				task.spawn(function()
					local readable, info = pcall(deviceInfo, deviceId)
					infos[index] = readable and info
					waiting -= 1
				end)
			end
			while waiting > 0 do
				RunService.Heartbeat:Wait()
				assertDeviceActive()
			end
			local devices = {}
			for _, info in infos do
				if info then
					table.insert(devices, info)
				end
			end
			return devices
		end

		local function sides(width, height)
			return math.max(width, height), math.min(width, height)
		end

		local function resolveDevice(requested)
			local devices = listDevices()
			local key = normalized(requested)
			assert(key ~= "", "Missing device name or id")
			local matches, endings = {}, {}
			for _, device in devices do
				local id, name = normalized(device.id), normalized(device.name)
				if id == key or name == key then
					return device
				elseif string.find(id, key, 1, true) or string.find(name, key, 1, true) then
					matches[#matches + 1] = device
					if string.sub(id, -#key) == key or string.sub(name, -#key) == key then
						endings[#endings + 1] = device
					end
				end
			end
			if #endings == 1 then
				return endings[1]
			end
			local known, model = nil, ""
			for _, screen in KNOWN_SCREENS do
				for name in string.gmatch(screen.models, "%w+") do
					if #name > #model and string.find(key, name, 1, true) then
						known, model = screen, name
					end
				end
			end
			if known and (#matches == 0 or string.sub(key, -#model) == model) then
				local closest, distance = nil, math.huge
				for _, device in devices do
					if device.form == known.form and not device.custom then
						local long, short = sides(device.nativeWidth, device.nativeHeight)
						local difference = math.abs(long - known.width) + math.abs(short - known.height)
							- (if table.find(matches, device) then 0.5 else 0)
						if difference < distance then
							closest, distance = device, difference
						end
					end
				end
				if closest then
					return closest,
						if distance < 0
							then nil
							else `This Studio has no {requested} ({known.width}x{known.height}); {closest.name} ({closest.nativeWidth}x{closest.nativeHeight}) has the closest screen`
				end
			end
			if #matches == 1 then
				return matches[1]
			elseif #matches > 1 then
				local names = {}
				for _, device in matches do
					names[#names + 1] = `{device.name} ({device.id})`
				end
				error(`Device '{requested}' is ambiguous: {table.concat(names, ", ")}`, 0)
			end
			local family = normalized(string.match(requested, "^%s*(%S+)"))
			local near = {}
			for _, device in devices do
				if #near < 12 and string.find(normalized(device.name), family, 1, true) == 1 then
					near[#near + 1] = device.name
				end
			end
			local hint = if #near > 0 then `; this Studio has {table.concat(near, ", ")}` else ""
			error(`Unknown device '{requested}'{hint}; \`rbx dev list\` lists every device`, 0)
		end

		local function configuration()
			local deviceId = service:GetDeviceAsync()
			local configured, info = { action = "stop" }, nil
			if type(deviceId) == "string" and deviceId ~= "" and deviceId ~= "default" then
				local resolution = service:GetResolutionAsync()
				info = deviceInfo(deviceId)
				configured = {
					action = "set",
					device = deviceId,
					orientation = if info.form == "Phone" or info.form == "Tablet"
						then enumName(service:GetOrientationAsync())
						else nil,
					scalingMode = enumName(service:GetScalingModeAsync()),
					width = resolution.X,
					height = resolution.Y,
					pixelDensity = service:GetPixelDensityAsync(),
				}
			end
			if not isClient then
				editDevice = configured
			end
			return configured, info
		end

		local function apply(target)
			if target.action == "stop" then
				service:StopSimulationAsync()
				local deadline = os.clock() + 1
				while configuration().action ~= "stop" do
					assert(os.clock() < deadline, "Studio did not stop device simulation")
					RunService.Heartbeat:Wait()
				end
				return
			end
			if target.device then
				service:SetDeviceAsync(target.device)
			end
			local current = configuration()
			assert(current.action == "set", "No device is simulated. Name one with `rbx dev set NAME`")
			if target.orientation and current.orientation and target.orientation ~= current.orientation then
				service:SetOrientationAsync(Enum.ScreenOrientation[target.orientation])
			end
			if target.scalingMode and target.scalingMode ~= current.scalingMode then
				service:SetScalingModeAsync(Enum.DeviceSimulatorScalingMode[target.scalingMode])
			end
			if target.width and (target.width ~= current.width or target.height ~= current.height) then
				service:SetResolutionAsync(target.width, target.height)
			end
			if target.pixelDensity and target.pixelDensity ~= current.pixelDensity then
				service:SetPixelDensityAsync(target.pixelDensity)
			end
		end

		local function viewportSize()
			local camera = workspace.CurrentCamera
			return if camera then camera.ViewportSize else Vector2.zero
		end

		local function axis(value)
			local name = enumName(value)
			return string.match(name, "^Portrait") or string.match(name, "^Landscape")
		end

		local function shownAxis(size)
			return if size.Y > size.X then "Portrait" else "Landscape"
		end

		local function screenLock()
			local starter = game:GetService("StarterGui")
			local player = isClient and game:GetService("Players").LocalPlayer
			local gui = player and player:FindFirstChildOfClass("PlayerGui") or starter
			return gui.ScreenOrientation, if gui.ScreenOrientation == starter.ScreenOrientation then "StarterGui" else "PlayerGui"
		end

		local function hasSize(size, width, height)
			local long, short = sides(width, height)
			local shownLong, shownShort = sides(size.X, size.Y)
			return shownLong <= long + 2 and shownLong >= long * 0.7 and shownShort <= short + 2 and shownShort >= short * 0.7
		end

		local function settleViewport(before, after, size, limit)
			local lock = isClient and axis(screenLock())
			local function layout(configured)
				return configured.width, configured.height, configured.orientation and (lock or axis(configured.orientation))
			end
			local width, height, wanted = layout(after)
			local widthBefore, heightBefore, wantedBefore = layout(before)
			local moved = width == widthBefore and height == heightBefore and wanted == wantedBefore
			local started = os.clock()
			local changed = started
			local arrived
			repeat
				RunService.Heartbeat:Wait()
				assertDeviceActive()
				local now, previous = os.clock(), size
				size = viewportSize()
				if size ~= previous then
					changed, moved = now, true
				end
				arrived = not width or hasSize(size, width, height) and (wanted == nil or wanted == shownAxis(size))
			until now - changed >= (if width then 0.3 else 0.1) and moved and arrived or now - started >= limit
		end

		local function report(configured, info)
			local viewport = viewportSize()
			local result = {
				ok = true,
				action = if action == "capture-status" then "status" else action,
				playRunning = playRunning,
				simulating = configured.action == "set",
				viewport = { width = math.round(viewport.X), height = math.round(viewport.Y) },
			}
			if params.includeSettle == true then
				result.settleSeconds = math.max(0, deviceSimulatorReadyAt - os.clock())
			end
			if isClient then
				result.inputCapabilities = {
					touch = UserInputService.TouchEnabled,
					keyboard = UserInputService.KeyboardEnabled,
					mouse = UserInputService.MouseEnabled,
					gamepad = UserInputService.GamepadEnabled,
					preferred = enumName(UserInputService.PreferredInput),
				}
			end
			if info == nil then
				return result
			end
			local shown = shownAxis(viewport)
			result.orientation = if axis(configured.orientation) == shown then configured.orientation else shown
			result.scalingMode = configured.scalingMode
			result.device = { id = info.id, name = info.name, form = info.form }
			if params.details == true then
				result.device = info
				result.resolution = {
					width = if shown == "Portrait" then configured.height else configured.width,
					height = if shown == "Portrait" then configured.width else configured.height,
				}
				result.effectivePixelDensity = configured.pixelDensity
			end
			local lock, owner = screenLock()
			local locked, wanted = axis(lock), axis(configured.orientation)
			if locked and wanted and locked ~= wanted and not (isClient and shown == wanted) then
				result.orientationNote =
					`The game locks the screen to {string.lower(locked)} ({owner}.ScreenOrientation is {enumName(lock)}), so {string.lower(wanted)} has no effect in Play`
			end
			return result
		end

		if action == "status" or action == "capture-status" then
			if params.closed and deviceLevelsBack then
				deviceLevelsBack()
				levelEnds = false
			end
			local configured, info = configuration()
			if action == "status" and params.includeSettle == true then
				settleViewport(configured, configured, viewportSize(), 1)
			end
			local result = report(configured, info)
			if action == "capture-status" then
				-- Studio's bar holds the graphics level and the network as well, and
				-- both end as it closes.
				result.keepsBar = not levelEnds
					and (runtimeContext.networkSimulation.isActive() or runtimeContext.renderQuality.isManual())
			elseif not playRunning then
				local fields = {}
				local available, emulator = pcall(function()
					return game:FindService("PlayerEmulatorService")
				end)
				if available and emulator then
					for _, name in { "PlayerEmulationEnabled", "EmulatedCountryCode", "EmulatedGameLocale", "PrerollAdEnabled" } do
						local readable, value = pcall(function()
							return emulator[name]
						end)
						if readable then
							fields[name] = value
						end
					end
				end
				result.playerEmulator = {
					settings = fields,
					prerollReadable = fields.PrerollAdEnabled ~= nil,
					prerollWritable = false,
					next = "In Studio's Player Emulator, enable Show Preroll Ad. Run rbx test --client-until 'game:IsLoaded()' to repeat the join check.",
				}
			end
			return result
		elseif action == "list" then
			local devices = listDevices()
			if params.details == true then
				return { ok = true, action = action, count = #devices, devices = devices }
			end
			local names = {}
			for _, device in devices do
				names[device.form] = names[device.form] or {}
				table.insert(names[device.form], device.name)
			end
			return { ok = true, action = action, count = #devices, devices = names }
		elseif action == "restore" then
			local session = deviceSession
			local quality = session and session.quality
			if quality then
				runtimeContext.renderQuality.putBack(quality)
			end
			deviceLevelsBack = runtimeContext.renderQuality.noted()
			if not session and hasLevelLeft() then
				runtimeContext.renderQuality.forgetLeft()
				levelEnds = true
				service:SetDeviceAsync("hd_1080")
				apply({ action = "stop" })
			elseif session then
				local before, size = configuration(), viewportSize()
				apply(session.restore)
				if quality then
					settleViewport(before, session.restore, size, 2)
				end
				deviceLevelsBack()
				if deviceSession == session then
					deviceSession = nil
				end
			end
			return { ok = true, action = action, simulating = configuration().action == "set" }
		elseif action ~= "set" and action ~= "stop" and action ~= "check" then
			error(`Unknown device action '{action}'`, 0)
		end

		local target, deviceNote = { action = action }, nil
		if action ~= "stop" then
			if params.device ~= nil then
				local device, note = resolveDevice(params.device)
				target.device, deviceNote = device.id, note
			end
			local locked = if orientation == nil and params.device ~= nil then axis(screenLock()) else nil
			target.orientation = if orientation then orientation.Name elseif locked == "Landscape" then "LandscapeRight" else locked
			target.scalingMode = scalingMode and scalingMode.Name
			target.width, target.height = params.width, params.height
			target.pixelDensity = params.pixelDensity
			assert(
				target.device or orientation or scalingMode or target.width or target.pixelDensity,
				"Set requires a device or configuration option"
			)
		end
		if action == "check" then
			return { ok = true, action = action }
		end
		local before = configuration()
		if params.keep and before.action == "set" then
			target.device = nil
			if before.orientation then
				target.width, target.height = sides(target.width, target.height)
			end
		end
		local size = viewportSize()
		deviceLevelsBack = runtimeContext.renderQuality.noted()
		if action == "set" then
			runtimeContext.renderQuality.expect()
		end
		local pendingSession = deviceSession
		if not isClient then
			deviceSession = if params.session == true then pendingSession or { restore = before } else nil
		end
		local applied, problem = pcall(apply, target)
		if not applied then
			assertDeviceActive()
			local restored, restoreProblem = pcall(apply, before)
			deviceLevelsBack()
			if not restored then
				error(`{problem}; device simulator rollback failed: {restoreProblem}`, 0)
			end
			deviceSession = pendingSession
			error(problem, 0)
		end
		local after, info = configuration()
		if deviceSession then
			deviceSession.current = after
		else
			settleViewport(before, after, size, 2)
		end
		deviceLevelsBack()
		local result = report(after, info)
		if orientation and not after.orientation then
			local fixed = `{info.name} does not rotate`
			deviceNote = if deviceNote then `{deviceNote}. {fixed}` else fixed
		elseif params.width and not deviceSession and not hasSize(viewportSize(), params.width, params.height) then
			deviceNote = `Studio shows {result.viewport.width}x{result.viewport.height} instead of {params.width}x{params.height}`
		end
		result.deviceNote = deviceNote
		if action == "stop" then
			result.alreadyStopped = before.action == "stop"
		end
		result.configuration = after
		result.before = if params.keep then before else nil
		return result
	end

	local function simulateDevice(params, assertOwned)
		-- Studio's device service can leave an Async call suspended indefinitely.
		-- Reply before the bridge gives up and retire the worker so it cannot
		-- resume the remaining setters or rollback after a later call.
		-- Loading a device freezes Studio, sometimes for longer than the limit,
		-- so a frame counts for at most a tenth of a second.
		local limit = if params.action == "set" or params.action == "stop" or params.action == "restore" then 5 else 1.5
		local waited, frame = 0, os.clock()
		assertOwned()
		local result = nil
		local operation = { cancelled = false }
		task.spawn(function()
			result = table.pack(pcall(runDeviceSimulator, params, operation, assertOwned))
		end)
		local cancellationError = nil
		while result == nil and waited < limit do
			RunService.Heartbeat:Wait()
			local now = os.clock()
			waited, frame = waited + math.min(now - frame, 0.1), now
			local owned, message = pcall(assertOwned)
			if not owned then
				cancellationError = tostring(message)
				break
			end
		end
		if result == nil or cancellationError ~= nil then
			-- A worker suspended inside an engine Async call is left to finish on
			-- its own: cancelling that suspension can take Studio down, and the
			-- cancelled flag already turns its late return into a no-op.
			operation.cancelled = true
			deviceSimulatorReadyAt = 0
			return {
				ok = false,
				error = cancellationError or `Studio device simulation timed out after {limit}s; its state may have changed`,
				timedOut = cancellationError == nil,
			}
		end
		if not result[1] then
			deviceSimulatorReadyAt = 0
			return { ok = false, error = tostring(result[2]) }
		end
		return result[2]
	end

	function api.deviceSimulator(params)
		local operationGeneration = cancellationGeneration
		local requestThread = coroutine.running()
		return simulateDevice(params, function()
			assertOperationOwnership(operationGeneration, nil, requestThread)
		end)
	end

	-- Draws the view in `size`, on the device it shows or a plain desktop, and
	-- tells which one it showed.
	function api.enlarge(undo, size)
		local shown = api.deviceSimulator({
			action = "set",
			device = "hd_1080",
			keep = true,
			scalingMode = "actual",
			width = size[1],
			height = size[2],
		})
		assert(shown.ok, shown.error)
		table.insert(undo, function()
			local back = api.deviceSimulator(shown.before)
			assert(back.ok, back.error)
		end)
		return shown.before
	end

	-- What the server changes arrives at a client in the order of the changes, so
	-- once this number is there, everything the chunks before it did is too.
	-- Games have no use for TestService, whose attributes clients get.
	local SERVER_CHUNKS = "__ReniumServerChunks"
	local TestService = game:GetService("TestService")
	local serverChunks = 0
	function api.awaitServer(chunks: number)
		if chunks <= serverChunks then
			return
		end
		local deadline = os.clock() + 2
		while (TestService:GetAttribute(SERVER_CHUNKS) or 0) < chunks and os.clock() < deadline do
			task.wait()
		end
		serverChunks = chunks
	end

	function api.executeLuau(params)
		local operationGeneration = cancellationGeneration
		assertOperationOwnership(operationGeneration)
		if (runtimeContext.bridgeRole == "play-server" or runtimeContext.bridgeRole == "play-client")
			and not RunService:IsRunning() then
			return { ok = false, error = whyPaused() or "This Play runtime is stopping or restarting",
				context = if runtimeContext.bridgeRole == "play-server" then "server" else "client" }
		end
		local code = tostring(params.code or "")
		if code == "" then
			return { ok = false, error = "Missing Luau code" }
		end
		local timeoutSeconds = tonumber(params.timeoutSeconds) or 10
		-- Play runners only: a chunk run in the Edit window ends with its threads.
		local keepAliveSeconds = BridgeValueCodec.decodeNumber(params.keepAliveSeconds)
		local detach = nil
		if params.detach ~= nil then
			detach = {
				name = tostring(params.detach),
				lifetimeSeconds = math.clamp(BridgeValueCodec.decodeNumber(params.lifetimeSeconds) or 600, 1, 3600),
			}
		end

		local context = string.lower(tostring(params.context or "plugin"))
		if context == "client" then
			local players = game:GetService("Players")
			local localPlayer = players.LocalPlayer
			if localPlayer == nil then
				return { ok = false, error = "Play client LocalPlayer is not available" }
			end
			local playerScripts = localPlayer:FindFirstChildOfClass("PlayerScripts")
				or localPlayer:WaitForChild("PlayerScripts", 2)
			if playerScripts == nil then
				return { ok = false, error = "PlayerScripts is not available on the play client" }
			end

			return executeWithRunner(
				playerScripts,
				"LocalScript",
				CLIENT_RUNNER_NAME,
				nil,
				params,
				timeoutSeconds,
				"client",
				keepAliveSeconds,
				operationGeneration,
				detach
			)
		end

		if RunService:IsRunning() and RunService:IsServer() then
			local answer = executeWithRunner(
				game:GetService("ServerScriptService"),
				"Script",
				SERVER_RUNNER_NAME,
				Enum.RunContext.Server,
				params,
				timeoutSeconds,
				"server",
				keepAliveSeconds,
				operationGeneration,
				detach
			)
			serverChunks += 1
			TestService:SetAttribute(SERVER_CHUNKS, serverChunks)
			answer.serverChunks = serverChunks
			return answer
		end

		if detach ~= nil then
			return { ok = false, error = "Detached runners need Play; the Edit window runs code to completion" }
		end

		if type(loadstring) ~= "function" then
			return { ok = false, error = "loadstring is not available in this Studio session" }
		end

		local chunkName = `{params.chunkName or "Renium"}{if params.file then ` {params.file}` else ""}`

		local baseEnv = getfenv(0)
		-- `_G` is one table for every Edit run of this Studio session, as it
		-- is for a game's own scripts, so a helper stored in it is there for
		-- the next run.
		editGlobals = editGlobals or setmetatable({}, { __index = baseEnv })
		editExecutionToken += 1
		local executionToken = editExecutionToken
		local watchdog = runtimeContext.watchdog
		local watchdogModule = runtimeContext.watchdogModule or BridgeWatchdog
		local executionGuard = if watchdogModule ~= nil
			then watchdogModule.createExecutionGuard({
				timeoutSeconds = timeoutSeconds,
				chunkName = chunkName,
				checkOwnership = function()
					return pcall(assertOperationOwnership, operationGeneration)
				end,
				onIncident = function(incident)
					if watchdog ~= nil then
						watchdog.recordIncident(incident)
					end
				end,
			})
			else nil
		local guardGlobalName = `__renium_wd_check_{executionToken}`
		local instrumentSource = if watchdogModule ~= nil and executionGuard ~= nil
			then function(source)
				return watchdogModule.instrumentLuau(source, guardGlobalName, true)
			end
			else nil

		local chunk, compileError = compileWithSandbox(code, chunkName, instrumentSource)
		if chunk == nil then
			return { ok = false, error = tostring(compileError), context = "edit" }
		end

		local output = BridgeRun.output()
		local unnamed, threadError = nil, nil
		local editWork = {}
		local trackedTask = createTrackedTaskProxy(editWork, executionGuard, function(problem)
			local _, stopped = nil, nil
			if executionGuard ~= nil then
				_, stopped = executionGuard.classifyError(problem)
			end
			threadError = threadError or stopped or problem
		end)
		local trackedCoroutine = createTrackedCoroutineProxy(editWork)
		local baseGetfenv = getfenv
		local baseSetfenv = setfenv
		local env = setmetatable({}, { __index = baseEnv })
		env.plugin = plugin
		env.storedInstance = runtimeContext.storedInstance
		env.ownEdit = runtimeContext.ownEdit(params.tracking ~= nil)
		env.task = trackedTask
		env.coroutine = trackedCoroutine
		env.spawn = trackedTask.spawn
		env.delay = trackedTask.delay
		if executionGuard ~= nil then
			env[guardGlobalName] = executionGuard.check
			env[guardGlobalName .. "_track"] = function(...)
				local connection = ...
				if typeof(connection) == "RBXScriptConnection" then
					-- An already running callback can resume after disconnection.
					if editWork.closed then
						connection:Disconnect()
					else
						editWork[connection] = true
					end
				end
				return ...
			end
			if type(baseEnv.wait) == "function" then
				local baseLegacyWait = baseEnv.wait
				env.wait = function(...)
					executionGuard.noteYieldStart()
					local res = table.pack(baseLegacyWait(...))
					executionGuard.noteYieldEnd()
					return table.unpack(res, 1, res.n)
				end
			end
		end
		env.print = output.print
		env.warn = output.warn
		env._G = editGlobals
		-- A level counts from whoever calls, and this function is one more.
		local function oneUp(target)
			return if target == nil then 2 elseif type(target) == "number" and target >= 1 then target + 1 else target
		end
		env.getfenv = function(target)
			local resolved = baseGetfenv(oneUp(target))
			return if resolved == baseEnv then env else resolved
		end
		env.setfenv = function(target, replacement)
			if replacement == baseEnv then
				error("The Studio global environment cannot be assigned to Renium automation", 2)
			end
			return baseSetfenv(oneUp(target), replacement)
		end
		env.require = createRunRequire(env, baseEnv.require, instrumentSource)
		setfenv(chunk, env)

		local spanToken = if watchdog ~= nil then watchdog.pushSpan("luau", chunkName) else nil
		local packed = nil
		local finishedAt = nil
		local deadline = os.clock() + timeoutSeconds
		local cancelDeadline = if executionGuard ~= nil then deadline + 0.05 else deadline
		local changedBefore = runtimeContext.changedAt()
		local finishUndoStep = function() end
		if params.nativeHistorySuppress == true then
			local ownEdit = chunk
			chunk = function()
				return BridgeRun.withoutUndo(ownEdit)
			end
		elseif params.ownRead ~= true then
			finishUndoStep = beginUndoStep(
				game:GetService("ChangeHistoryService"), runtimeContext.undoStep(), code, runtimeContext.isSavedChange)
		end
		local endLongRun = BridgeParallel.beginLongRun(timeoutSeconds)
		local executionThread = task.defer(function()
			packed = table.pack(xpcall(function()
				local names = params.names or {}
				if #names > 0 then
					local wanted = table.clone(names)
					wanted.task = trackedTask
					wanted.apart = function(globals, changeSource)
						return createRunRequire(setmetatable(globals, { __index = env }), baseEnv.require, instrumentSource, changeSource)
					end
					local given = table.create(#names)
					for index, name in names do
						given[index] = env[name]
					end
					local values = table.pack(
						require(script.Parent.BridgePlayNames)(env.require, wanted, table.unpack(given, 1, #names))
					)
					unnamed = values[1]
					for index, name in names do
						env[name] = values[index + 1]
					end
				end
				return BridgeRun.encodeAll(chunk())
			end, function(message)
				if executionGuard ~= nil and executionGuard.classifyError(message) ~= nil then
					return tostring(message)
				end
				return BridgeRun.trace(message)
			end))
			finishedAt = os.clock()
		end)
		activeEditExecutionThread = executionThread
		local cancellationError = nil
		while packed == nil and os.clock() < cancelDeadline do
			task.wait()
			if packed == nil and executionGuard ~= nil then
				executionGuard.noteSuspended()
			end
			local ownsOperation, ownershipError = pcall(assertOperationOwnership, operationGeneration)
			if not ownsOperation then
				cancellationError = tostring(ownershipError)
				break
			end
		end
		finishUndoStep()
		if spanToken ~= nil and watchdog ~= nil then
			watchdog.popSpan(spanToken)
		end
		local sandboxSummary = if executionGuard ~= nil then executionGuard.finish() else nil
		local function watchdogPayload(summary)
			if summary == nil then
				return nil
			end
			return {
				elapsedMs = summary.elapsedMs,
				maxSliceMs = summary.maxSliceMs,
				autoYields = summary.autoYields,
				explicitYields = summary.explicitYields,
				locations = summary.locations,
			}
		end
		local function recordFinalWatchdog(summary, kindOverride)
			if summary == nil or watchdog == nil then
				return
			end
			if kindOverride ~= nil then
				watchdog.recordIncident({
					kind = kindOverride,
					source = "executeLuau",
					phase = chunkName,
					elapsedMs = summary.elapsedMs,
					maxSliceMs = summary.maxSliceMs,
					autoYields = summary.autoYields,
					locations = summary.locations,
					error = summary.abortedReason,
					traceback = summary.abortedTraceback,
				})
			elseif summary.warning ~= nil then
				watchdog.recordIncident({
					kind = if summary.autoYields > 0 then "auto_yield" else "slow_slice",
					source = "executeLuau",
					phase = chunkName,
					elapsedMs = summary.elapsedMs,
					maxSliceMs = summary.maxSliceMs,
					autoYields = summary.autoYields,
					locations = summary.locations,
				})
			end
		end

		activeEditExecutionThread = nil
		local sandboxKind, problem = nil, cancellationError
		if packed ~= nil and not packed[1] and executionGuard ~= nil then
			sandboxKind, problem = executionGuard.classifyError(packed[2])
		end
		local ownsOperation, ownershipError = pcall(assertOperationOwnership, operationGeneration)
		if not ownsOperation then
			problem = problem or tostring(ownershipError)
		end
		local timedOut = sandboxKind == "timeout"
		if problem == nil and (packed == nil or finishedAt > cancelDeadline) then
			timedOut = true
			problem = ("Luau execution timed out after %.1fs and was stopped"):format(timeoutSeconds)
		end
		local standing = BridgeRun.standing(executionThread)
		if coroutine.status(executionThread) ~= "dead" then
			pcall(task.cancel, executionThread)
		end
		stopEditWork(editWork)
		endLongRun()
		recordFinalWatchdog(sandboxSummary, if timedOut or sandboxKind then "sandbox_abort" else nil)
		if problem == nil then
			problem = if packed[1] then threadError else packed[2]
		end
		local warning = sandboxSummary and sandboxSummary.warning
		return {
			ok = problem == nil,
			error = problem,
			timedOut = timedOut or nil,
			stopped = timedOut or nil,
			standing = standing,
			results = if packed and packed[1] then packed[2] else nil,
			unnamed = unnamed,
			output = output.lines(),
			context = "edit",
			changed = runtimeContext.changedAt() ~= changedBefore,
			warning = warning,
			watchdog = if warning then watchdogPayload(sandboxSummary) else nil,
		}
	end

	function api.isPlayModeRunning()
		if runtimeContext.bridgeRole == "play-server" or runtimeContext.bridgeRole == "play-client" then
			return RunService:IsRunning() or RunService.RunState ~= Enum.RunState.Stopped
		end
		local editModeOk, editModeActive = pcall(function()
			return (StudioTestService :: any).EditModeActive
		end)
		return not RunService:IsEdit()
			or RunService:IsRunning()
			or RunService.RunState ~= Enum.RunState.Stopped
			or (editModeOk and editModeActive == false)
	end

	-- Edit of a Studio without a window does not notice a test with processes of
	-- its own.
	function api.isInTest()
		return playSession.active or api.isPlayModeRunning()
	end

	local function releasePlayOwnership()
		playSession.mode = nil
		playSession.players = nil
		playSession.launchNonce = nil
		playSession.owned = false
		playSession.ownerGeneration = nil
		playSession.ownerRuntimeId = nil
	end

	function endDeviceSession()
		local session = deviceSession
		if session == nil or session.ended then
			return
		end
		if session.restore == nil then
			deviceSession = nil
			return
		end
		session.ended = true
		task.spawn(function()
			repeat
				task.wait(DEVICE_RESTORE_DELAY_SECONDS)
			until not api.isPlayModeRunning()
			if deviceSession == session then
				simulateDevice({ action = "restore" }, function() end)
			end
			if deviceSession == session then
				deviceSession = nil
			end
		end)
	end

	-- What a client changed in this process comes back later than its own plugin.
	local function putBackLater()
		runtimeContext.networkSimulation.restore(true)
		task.delay(DEVICE_RESTORE_DELAY_SECONDS, function()
			if not playSession.active then
				runtimeContext.networkSimulation.restore()
				runtimeContext.renderQuality.comeBack()
			end
		end)
	end

	local function markPlayStopped()
		playSession.active = false
		playSession.starting = false
		playSession.stopRequested = false
		if playSession.launchNonce then
			playSession.endedLaunchNonce = playSession.launchNonce
			playSession.lastTest = if playSession.mode == "multi"
				then {
					mode = playSession.mode,
					players = playSession.players,
					sessionDevice = deviceSession and deviceSession.current,
				}
				else nil
		end
		releasePlayOwnership()
		endDeviceSession()
		putBackLater()
	end

	local function playStatus(action)
		local engineRunning = api.isPlayModeRunning()
		local running = (engineRunning or playSession.active) and not closing
		runtimeContext.renderQuality.comeBack()
		return {
			ok = true,
			action = action,
			running = running,
			starting = playSession.starting,
			restoringDevice = if deviceSession
				then deviceSession.ended
				else not running
					and not (editDevice and editDevice.action == "set")
					and hasLevelLeft(),
			-- The daemon tells a start Studio ignored (the call returned or never
			-- showed the test) from one that is still coming up.
			engineRunning = engineRunning,
			engineStarted = playSession.engineStarted,
			executing = playSession.executionPending,
			sessionDevice = deviceSession and deviceSession.current,
			mode = playSession.mode or (if RunService:IsRunMode() then "run" else nil),
			players = playSession.players,
			launchNonce = playSession.launchNonce,
			endedLaunchNonce = playSession.endedLaunchNonce,
			lastTest = playSession.lastTest,
			lastError = playSession.lastError,
			lastResult = playSession.lastResult,
			runState = currentRunStateText(),
			studioTest = currentStudioTestState(),
			changedAt = runtimeContext.changedAt(),
		}
	end

	local function executeStudioTest(token, mode, testArgs, firstPlayers)
		-- Two players and more have windows of their own.
		local isOver = if mode == "multi" then nil else runtimeContext.keepFront()
		local function execute()
			if mode == "run" then
				return StudioTestService:ExecuteRunModeAsync(testArgs)
			elseif mode == "multi" then
				return (StudioTestService :: any):ExecuteMultiplayerTestAsync(firstPlayers, testArgs)
			end
			return StudioTestService:ExecutePlayModeAsync(testArgs)
		end
		local ok, result = pcall(execute)
		local giveUpAt = os.clock() + PREVIOUS_TEST_END_SECONDS
		while
			not ok
			and string.find(tostring(result), "previous one is still in progress", 1, true)
			and os.clock() < giveUpAt
		do
			task.wait()
			if playSession.token ~= token or playSession.stopRequested or api.isPlayModeRunning() then
				break
			end
			ok, result = pcall(execute)
		end
		if isOver then
			isOver()
		end
		playSession.executionPending = false
		if playSession.token ~= token then
			return
		end
		if ok then
			playSession.lastResult = BridgeRun.encode(result)
		else
			playSession.lastError = tostring(result)
		end
		markPlayStopped()
	end

	local function monitorStudioTest(token)
		while playSession.token == token and playSession.active and not api.isPlayModeRunning() do
			task.wait()
		end
		if playSession.token ~= token or not playSession.active then
			return
		end
		playSession.engineStarted = true
		playSession.starting = false
		while playSession.token == token and api.isPlayModeRunning() do
			task.wait()
		end
		if playSession.token == token and playSession.active then
			markPlayStopped()
		end
	end

	local function testPlayerNames()
		local names = {}
		for _, player in game:GetService("Players"):GetPlayers() do
			names[#names + 1] = player.Name
		end
		return names
	end

	-- Those whose client gets a character by itself: Roblox still loads the first
	-- one, or it stands here already and is on its way.
	local function playersToSpawn()
		local names = {}
		local Players = game:GetService("Players")
		for _, player in if Players.CharacterAutoLoads then Players:GetPlayers() else {} do
			local character = player.Character
			if BridgePace.isNew(player) or character and character:IsDescendantOf(workspace) then
				table.insert(names, player.Name)
			end
		end
		return names
	end

	local function addTestPlayers(count)
		if runtimeContext.bridgeRole ~= "play-server" then
			return { ok = false, error = "Clients can only be added from the play server of a running test" }
		end
		if type(count) ~= "number" or count % 1 ~= 0 or count < 1 then
			return { ok = false, error = "addPlayers must be a whole number of clients" }
		end
		local names = testPlayerNames()
		-- Studio takes 8 a call, and calls right after each other must name the same
		-- number.
		local group = math.min(count, 8)
		while count % group ~= 0 do
			group -= 1
		end
		local finished, callOk, callError = false, nil, nil
		task.spawn(function()
			while not RunService:IsRunning() do
				task.wait()
			end
			callOk, callError = pcall(function()
				for _ = 1, count // group do
					(StudioTestService :: any):AddPlayers(group)
				end
			end)
			finished = true
		end)
		-- A slow AddPlayers keeps running after this reply; only a prompt failure is
		-- reported here.
		local deadline = os.clock() + 0.5
		while not finished and os.clock() < deadline do
			task.wait()
		end
		if finished and not callOk then
			return { ok = false, error = `AddPlayers failed: {tostring(callError)}`, players = names }
		end
		return { ok = true, action = "addPlayers", requested = count, players = names }
	end

	local function kickTestPlayer(name, reason)
		if runtimeContext.bridgeRole ~= "play-server" then
			return { ok = false, error = "Players can only be kicked from the play server of a running test" }
		end
		if type(name) ~= "string" or name == "" then
			return { ok = false, error = "kickPlayer must be a player name" }
		end
		for _, player in game:GetService("Players"):GetPlayers() do
			if player.Name == name then
				local kicked, kickError = pcall(player.Kick, player, if type(reason) == "string" then reason else nil)
				return {
					ok = true,
					action = "kick",
					player = name,
					kicked = kicked,
					kickError = if kicked then nil else tostring(kickError),
				}
			end
		end
		return { ok = true, action = "kick", player = name, kicked = false }
	end

	local function leaveTest()
		if runtimeContext.bridgeRole ~= "play-client" then
			return { ok = false, error = "Only a play client can leave the test" }
		end
		local localPlayer = game:GetService("Players").LocalPlayer
		-- LeaveTest closes this DataModel, so the reply has to go out first.
		task.defer(function()
			pcall((StudioTestService :: any).LeaveTest, StudioTestService)
		end)
		return { ok = true, action = "leave", player = if localPlayer then localPlayer.Name else nil }
	end

	function api.startStopPlay(params)
		if next(params) == nil then
			return playStatus("status")
		end
		if params.listPlayers == true then
			return {
				ok = true,
				action = "players",
				running = RunService:IsRunning(),
				paused = whyPaused(),
				players = testPlayerNames(),
				left = leftNames,
				spawns = game:GetService("Players").CharacterAutoLoads,
				comes = playersToSpawn(),
			}
		end
		local operationGeneration = cancellationGeneration
		assertOperationOwnership(operationGeneration)
		if params.addPlayers ~= nil then
			return addTestPlayers(params.addPlayers)
		end
		if params.kickPlayer ~= nil then
			return kickTestPlayer(params.kickPlayer, params.reason)
		end
		if params.leave == true then
			return leaveTest()
		end
		if playSession.active and api.isPlayModeRunning() then
			playSession.engineStarted = true
			playSession.starting = false
		end
		local shouldStart = params.start == true
		local shouldStop = params.stop == true
		if shouldStart and shouldStop then
			return { ok = false, error = "Conflicting play state request" }
		end

		local action = "status"
		if shouldStart then
			action = "start"
			-- A switch of the device during the test needs Studio's own, which Studio
			-- tells only before.
			if not deviceSession and not api.isPlayModeRunning() then
				api.deviceSimulator({ action = "capture-status" })
			end
			local requestedLaunchNonce = tostring(params.launchNonce or "")
			if
				requestedLaunchNonce ~= ""
				and (api.isPlayModeRunning() or playSession.starting)
				and (not playSession.owned or playSession.launchNonce ~= requestedLaunchNonce)
			then
				return { ok = false, error = "A different Renium test session is already active" }
			end
			if not api.isPlayModeRunning() and not playSession.starting and not playSession.executionPending then
				local numPlayers = tonumber(params.players)
				if numPlayers and (numPlayers % 1 ~= 0 or numPlayers < 1) then
					return { ok = false, error = "A test needs a whole number of players" }
				end
				runtimeContext.renderQuality.arrive()
				runtimeContext.networkSimulation.restore()
				if params.network then
					runtimeContext.networkSimulation.handle({ action = "set", values = params.network, test = true })
				end
				playSession.token += 1
				playSession.executionPending = true
				playSession.stopRequested = false
				playSession.active = true
				playSession.starting = true
				playSession.engineStarted = false
				playSession.players = numPlayers
				if params.mode == "run" then
					playSession.mode = "run"
				elseif numPlayers then
					playSession.mode = "multi"
				else
					playSession.mode = "play"
				end
				playSession.lastError = nil
				playSession.lastResult = nil
				if requestedLaunchNonce == "" then
					requestedLaunchNonce = HttpService:GenerateGUID(false)
				end
				playSession.launchNonce = requestedLaunchNonce
				playSession.ownerRuntimeId = tostring(runtimeContext.runtimeId or "")
				playSession.owned = true
				playSession.ownerGeneration = operationGeneration
				local token = playSession.token
				local mode = playSession.mode
				local testArgs = {
					__renium = {
						nonce = requestedLaunchNonce,
						editRuntimeId = playSession.ownerRuntimeId,
						placeName = game.Name,
						bridgePorts = if runtimeContext.bridgePorts then runtimeContext.bridgePorts() else nil,
					},
					value = params.args,
				}
				task.spawn(executeStudioTest, token, mode, testArgs, params.first)
				task.spawn(monitorStudioTest, token)
			end
		elseif shouldStop then
			action = "stop"
			if
				type(params.launchNonce) == "string"
				and params.launchNonce ~= ""
				and playSession.owned
				and playSession.launchNonce ~= params.launchNonce
			then
				return { ok = false, error = "The active Studio test does not match this Renium launch" }
			end
			playSession.stopRequested = true
			if not api.isPlayModeRunning() and not playSession.executionPending then
				markPlayStopped()
			end
			-- Only the test's own DataModels can end it. Edit would just mark itself
			-- as editing, and a test that is still coming up would run unseen.
			task.defer(function()
				if
					runtimeContext.bridgeRole == "edit"
					or operationGeneration ~= cancellationGeneration
					or playSession.testEnded
				then
					return
				end
				local studioTestService = StudioTestService :: any
				if runtimeContext.bridgeRole == "play-client" then
					local canLeaveOk, canLeave = pcall(studioTestService.CanLeaveTest, studioTestService)
					if canLeaveOk and canLeave then
						pcall(studioTestService.LeaveTest, studioTestService)
						return
					end
				end
				-- A second stop call destroys the game's scripts before BindToClose can save.
				if pcall(studioTestService.EndTest, studioTestService, true) then
					playSession.testEnded = runtimeContext.bridgeRole == "play-server"
					return
				end
				pcall(function()
					studioTestService.EditModeActive = true
				end)
				pcall(RunService.Stop, RunService)
			end)
		end

		assertOperationOwnership(operationGeneration)
		local result = playStatus(action)
		if action == "status" and playSession.owned and not result.running and not result.starting then
			releasePlayOwnership()
		end
		return result
	end

	-- The test that this Edit window runs for Renium. A note of it on the place
	-- would count as a change that Studio wants to save.
	function api.launchNonce(): string?
		return playSession.launchNonce
	end

	function api.studioState()
		local status = playStatus("status")
		return {
			ok = true,
			running = RunService:IsRunning(),
			isEdit = RunService:IsEdit(),
			isClient = RunService:IsClient(),
			isServer = RunService:IsServer(),
			runState = currentRunStateText(),
			playRunning = status.running,
			playStarting = status.starting,
			launchNonce = status.launchNonce,
			teamCreate = RunService:IsEdit() and #game:GetService("Players"):GetChildren() > 0,
			placeVersion = game.PlaceVersion,
			graphics = if RunService:IsEdit() then runtimeContext.renderQuality.told() else nil,
			changedAt = runtimeContext.changedAt(),
		}
	end

	function api.requestCancellation()
		local cancelledGeneration = cancellationGeneration
		cancellationGeneration += 1
		editExecutionToken += 1
		if activeEditExecutionThread ~= nil and coroutine.status(activeEditExecutionThread) ~= "dead" then
			pcall(task.cancel, activeEditExecutionThread)
		end
		activeEditExecutionThread = nil
		for runner, generation in pairs(retainedRunners) do
			if generation == cancelledGeneration then
				retainedRunners[runner] = nil
				runner:Destroy()
			end
		end
		for name, entry in pairs(detachedRunners) do
			if entry.generation == cancelledGeneration then
				detachedRunners[name] = nil
				entry.instance:Destroy()
			end
		end
		releaseSharedInput()
		sharedVirtualInput = nil
		playSession.token += 1
		return cancelledGeneration
	end

	function api.cleanup(ownerGeneration)
		local cleanupGeneration = ownerGeneration or api.requestCancellation()
		if captureProbeGui ~= nil then
			captureProbeGui:Destroy()
		end
		captureProbeGui = nil
		captureProbeFrame = nil
		if playSession.owned and playSession.ownerGeneration == cleanupGeneration then
			playSession.active = false
			playSession.starting = false
			releasePlayOwnership()
		end
		endDeviceSession()
	end

	return api
end

return BridgeRuntimeApi
