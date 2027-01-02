local fs = require("@lune/fs")
local luau = require("@lune/luau")
local serde = require("@lune/serde")
local scheduler = require("@lune/task")

local function signal()
	local callbacks = {}
	local event = {}
	function event:Connect(callback)
		callbacks[callback] = true
		return { Disconnect = function() callbacks[callback] = nil end }
	end
	function event:Fire(...)
		for callback in table.clone(callbacks) do
			callback(...)
		end
	end
	function event:Wait()
		local thread = coroutine.running()
		local connection
		connection = self:Connect(function(...)
			connection:Disconnect()
			scheduler.spawn(thread, ...)
		end)
		return coroutine.yield()
	end
	function event:Destroy()
		table.clear(callbacks)
	end
	return event
end

local timers = {}
local waiting = {}
local function framesOf(seconds, count)
	for _ = 1, count do
		local threads = waiting
		waiting = {}
		for _, thread in threads do
			scheduler.spawn(thread, seconds)
		end
	end
end
local destroyedSignals = 0
local Connection = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeConnection.module.luau"), {
	environment = {
		task = {
			spawn = scheduler.spawn,
			delay = function(seconds, callback)
				timers[#timers + 1] = { seconds = seconds, callback = callback }
			end,
			wait = function()
				table.insert(waiting, coroutine.running())
				return coroutine.yield()
			end,
		},
		Instance = { new = function(className)
			assert(className == "BindableEvent")
			local event = signal()
			return {
				Event = event,
				Fire = function() event:Fire() end,
				Destroy = function()
					event:Destroy()
					destroyedSignals += 1
				end,
			}
		end },
		Enum = { WebStreamClientType = { WebSocket = "WebSocket" } },
		game = { PlaceId = 7, Name = "Arena" },
	},
})()

local function noop() end
local tracker = { signalled = 0 }
function tracker.signalChange() tracker.signalled += 1 end
local config = { bridgeConnectSession = 0, bridgeConnectRequested = false, studioChanges = tracker }
local sockets = {}
local failSend = false
local failMethod = false
local lastResponse, lastRefusal
local settings = { autoConnect = false, autoReconnect = true, logLevel = "off" }
local pluginSettings = {}
local liveSyncReleases = 0
local tellIncident, heldNews = nil, {}
local context = {
	news = { hand = function(send)
		if #heldNews > 0 and send(table.clone(heldNews)) then table.clear(heldNews) end
	end },
	watchdog = setmetatable({ setIncidentSink = function(sink) tellIncident = sink end }, { __index = function() return noop end }),
	config = config,
	plugin = {
		GetSetting = function(_, key) return pluginSettings[key] end,
		SetSetting = function(_, key, value) pluginSettings[key] = value end,
		Unloading = signal(),
	},
	ui = {
		hostBox = {}, portsBox = {},
		panelConnectButton = { MouseButton1Click = signal() },
		panelDisconnectButton = { MouseButton1Click = signal() },
		actions = { connect = { Triggered = signal() }, disconnect = { Triggered = signal() }, lock = { Triggered = signal() } },
		settingOptionButtons = {}, settingToggles = {}, settingInputs = {}, conflictOptionButtons = {},
		setRuntimeSettingActive = noop, setRuntimeSettingText = noop, setConflictResolutionActive = noop,
		mount = noop, dismissNotification = noop,
	},
	settingsModule = { loadHost = function() return "127.0.0.1" end, loadPorts = function() return { 8781 } end, loadConflictResolution = noop },
	runtimeSettings = settings,
	settingsPrefix = "test",
	httpService = {
		JSONDecode = function(_, text) return serde.decode("json", text) end,
		CreateWebStreamClient = function()
			local socket = { Opened = signal(), Closed = signal(), Error = signal(), MessageReceived = signal(), closes = 0 }
			function socket:Close()
				self.closes += 1
				self.Closed:Fire()
			end
			sockets[#sockets + 1] = socket
			return socket
		end,
	},
	transportModule = {
		sendEnvelope = function(_, envelope)
			lastRefusal = envelope
			return not failSend, "test send failure"
		end,
		sendSuccessResponse = function(_, _, _, method, result)
			lastResponse = { method = method, result = result }
			return not failSend, "test send failure"
		end,
	},
	updateStatusText = noop, onRuntimeSettingsChanged = noop,
	acquireSessionLock = function() return true end,
	captureSessionLock = function() return 1 end,
	validateSessionLock = function() return true end,
	releaseSessionLock = noop,
	releaseLiveSyncLock = function() liveSyncReleases += 1 end,
	inspectSessionLock = function() return { teamCreate = false, held = false } end,
	sessionPersonText = function() return "" end,
	requestShutdown = function() return noop end,
	onRequestLeaseDisconnected = noop,
	isReplayProtectedMethod = function() return false end,
	isExclusiveMethod = function() return false end,
	isSessionOwnedMethod = function() return false end,
	handleMethod = function()
		if failMethod then error("test method failure", 0) end
		return { ok = true }
	end,
	connectSessionTimeoutSeconds = 8, fastReconnectWindowSeconds = 2,
	fastReconnectSeconds = 0.1, reconnectSeconds = 0.5,
	maxQueuedExclusiveRequests = 16,
}
context.settingsModule.formatWebSocketUrl = function(host, port) return `ws://{host}:{port}` end
Connection.create(context)
assert(#sockets == 0, "autoConnect=false must not open a socket")
local function panelReason()
	local record = (pluginSettings.testpanelState or {})["7:Arena"]
	return record and record.reason
end
assert(panelReason() == "autoConnectOff", "a Studio that waits for Connect must say so on disk")
assert(pluginSettings.testpanelState["7:Arena"].place == "Arena")
config.connectAll()
assert(pluginSettings.testpanelState == nil, "connecting clears the record of the place")
sockets[1].Opened:Fire()
assert(config.hasOpenChannel())
assert(not config.bridgeChannels[1].ready, "an open socket is not a registered runtime")
sockets[1].MessageReceived:Fire('{"id":1,"session_id":"new","method":"getBridgeInfo","params":{"registrationAck":true,"program":"one"}}')
assert(config.programConnected("one") and not config.programConnected("two"))
assert(lastResponse.method == "getBridgeInfo" and lastResponse.result.registrationAck == true,
	"the real handshake response must advertise the acknowledgement it waits for")
assert(not config.bridgeChannels[1].ready, "new daemon registration needs its acknowledgement")
sockets[1].MessageReceived:Fire('{"id":0,"session_id":"wrong","method":"bridgeRegistered","params":{}}')
assert(not config.bridgeChannels[1].ready)
sockets[1].MessageReceived:Fire('{"id":0,"session_id":"new","method":"bridgeRegistered","params":{}}')
assert(config.bridgeChannels[1].ready)

local awayTimers = {}
local function reconnectTimer()
	local reconnects = {}
	for _, timer in timers do
		table.insert(if timer.seconds < 30 then reconnects else awayTimers, timer)
	end
	return #reconnects == 1 and reconnects[1].seconds < 1 and reconnects[1]
end
for _, failure in { "success-send", "error-send", "error-event", "closed-event" } do
	local socket = sockets[#sockets]
	table.clear(timers)
	failSend = true
	failMethod = failure == "error-send"
	if failure == "error-event" then
		socket.Error:Fire(0, "test connection failure")
	elseif failure == "closed-event" then
		socket.Closed:Fire()
	else
		socket.MessageReceived:Fire('{"id":1,"method":"test","params":{}}')
	end
	assert(not config.hasOpenChannel(), `{failure} must clear the dead channel`)
	assert(config.bridgeConnectionStatus == "Connecting...", config.bridgeConnectionStatus)
	assert(not config.programConnected("one"), "a Renium without a connection is gone")
	assert(not config.bridgeChannels[1].ready, "reconnect must not retain the previous registration")
	local reconnect = assert(reconnectTimer(), `{failure} must schedule one reconnect`)
	assert(reconnect.seconds == context.fastReconnectSeconds, `{failure} must try again fast`)
	failSend = false
	reconnect.callback()
	sockets[#sockets].Opened:Fire()
	assert(config.hasOpenChannel(), `{failure} must recover`)
end
assert(#awayTimers == 1, "one stay-away check waits at a time")
awayTimers[1].callback()
assert(liveSyncReleases == 0, "a daemon that came back keeps its Live Sync claim")
table.clear(timers)
table.clear(awayTimers)
sockets[#sockets].Closed:Fire()
local reconnect = assert(reconnectTimer())
awayTimers[1].callback()
assert(liveSyncReleases == 1, "a daemon that stays away gives up its Live Sync claim")
config.bridgeChannels[1].fastReconnectUntil = 0
for _ = 1, 8 do
	reconnect.callback()
	table.clear(timers)
	sockets[#sockets].Error:Fire(0, "nothing listens")
	reconnect = nil
	for _, timer in timers do
		if timer.seconds < 30 then reconnect = timer end
	end
	assert(reconnect and reconnect.seconds <= 2, "a command that starts Renium waits at most two seconds for Studio")
end
assert(reconnect.seconds == 2, "tries without an answer become rarer")
reconnect.callback()
sockets[#sockets].Opened:Fire()
assert(config.hasOpenChannel())
for _, seconds in { 1, 0.05 } do
	table.clear(timers)
	sockets[#sockets].Closed:Fire()
	reconnectTimer().callback()
	local slow = sockets[#sockets]
	table.clear(timers)
	framesOf(seconds, if seconds < 0.1 then 159 else 79)
	assert(slow.closes == 0, "few frames went by, however long they took")
	framesOf(seconds, 3)
	assert(slow.closes == 1, "a connection that never opens is given up")
	reconnectTimer().callback()
	sockets[#sockets].Opened:Fire()
	framesOf(seconds, 200)
	assert(config.hasOpenChannel(), "one that opened stays")
end
failMethod = false
sockets[#sockets].MessageReceived:Fire('{"id":2,"method":"getBridgeInfo","params":{}}')
assert(config.bridgeChannels[1].ready, "legacy daemons become ready after the successful handshake")

do
	local mine = config.getBridgeSettings()
	assert(mine.autoReconnect == true and mine.logLevel == "off")
	mine.autoReconnect = false
	assert(config.getBridgeSettings().autoReconnect == true, "the settings are handed out as a copy")
end

-- What nobody asked for goes to the program by itself: another name of the
-- place, a part of the plugin that hangs and what happens in a Play.
do
	config.getBridgeInfo = function() return { placeName = "Arena 2" } end
	lastRefusal = nil
	config.notifyBridgeInfoChanged()
	assert(lastRefusal.event == "bridgeInfoChanged" and lastRefusal.result.placeName == "Arena 2")
	assert(tellIncident({ kind = "slow" }) and lastRefusal.event == "watchdogIncident" and lastRefusal.result.kind == "slow")
	table.insert(heldNews, "Player1 died")
	context.news.flush()
	assert(lastRefusal.event == "news" and lastRefusal.result[1] == "Player1 died" and #heldNews == 0)
	-- One that does not arrive waits for the next time, and one before the handshake too.
	failSend = true
	table.insert(heldNews, "Player2 died")
	context.news.flush()
	failSend = false
	config.bridgeChannels[1].ready, lastRefusal = false, nil
	context.news.flush()
	assert(lastRefusal == nil and #heldNews == 1)
	config.bridgeChannels[1].ready = true
	context.news.flush()
	assert(lastRefusal.result[1] == "Player2 died")
	local client = config.bridgeChannels[1].client
	config.bridgeChannels[1].client, lastRefusal = nil, nil
	config.notifyBridgeInfoChanged()
	context.news.flush()
	assert(not tellIncident({ kind = "slow" }) and lastRefusal == nil, "nobody is there to hear it")
	config.bridgeChannels[1].client = client
end

local returned = false
scheduler.spawn(function()
	local first, second, third = config.afterBridgeExclusiveIdle(function() return 42, nil, "done" end)
	assert(first == 42 and second == nil and third == "done")
	returned = true
end)
assert(returned, "already-idle cleanup must return without a lost wake")
local ok, message = pcall(config.afterBridgeExclusiveIdle, function() error("cleanup failed", 0) end)
assert(not ok and message == "cleanup failed")
local resume
returned = false
scheduler.spawn(function()
	config.afterBridgeExclusiveIdle(function()
		resume = coroutine.running()
		coroutine.yield()
	end)
	returned = true
end)
assert(not returned and resume ~= nil)
scheduler.spawn(resume)
assert(returned and destroyedSignals == 3, "yielded cleanup must wake and dispose its signal")

-- Use the shipped method classifications: a profiler read must run during a
-- yielding commit without admitting another mutation or losing its fences.
local runtimeSource = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local exclusiveMethods = luau.load("return " .. assert(runtimeSource:match("Config.bridgeExclusiveMethods = (%b{})")))()
local ownedMethods = luau.load("return " .. assert(runtimeSource:match("Config.bridgeSessionOwnedMethods = (%b{})")))()
local replayMethods = luau.load("return " .. assert(runtimeSource:match("Config.bridgeReplayProtectedMethods = (%b{})")))()
do
	local given, compared = {}, 0
	local methods = { studioChanges = { noteCollisionGroups = function() compared += 1 end }, bridgeMethodHandlers = {
		give = function(params) table.insert(given, params.item); return { item = params.item } end,
		fail = function() error("refused", 0) end,
	} }
	local source = assert(runtimeSource:match("function Config%.handleMethod%b().-\n\tend\n"))
	local ends = assert(runtimeSource:match("\tlocal LEFT_TO_RENIUM = .-\n\tfunction Config%.endPush.-\n\tend\n"))
	luau.load(`local Config, ParallelModule, leases, editorSync, commitPush = ... {ends} {source}`)(methods, { allowLongRun = function() end }, {
		with = function(lease, _, handler, params) assert(lease == "lease"); return handler(params) end,
	})
	local function following(method) return { item = 1, next = { method = method, params = { item = 2 } } } end
	local answer = methods.handleMethod("give", following("give"), nil, "lease")
	assert(answer.item == 1 and answer.next.item == 2 and answer.next.next == nil)
	assert(compared == 2, "each method must see the collision groups as they are")
	assert(not pcall(methods.handleMethod, "fail", following("give"), nil, "lease") and #given == 2,
		"nothing follows a method that failed")
	local kept
	methods.bridgeMethodHandlers.tell = function(params) return params end
	methods.bridgeMethodHandlers.keep = function(params) kept = params.commit; return { ok = true } end
	for _, case in {
		{ told = { ok = true, errors = 0, followers = {} }, commit = true },
		{ told = { ok = true, errors = 0, followers = { {} } }, commit = nil },
	} do
		kept = nil
		case.told.next = { method = "keep", params = { commit = true } }
		assert(methods.handleMethod("tell", case.told, nil, "lease").next.ok and kept == case.commit,
			"a push stays open where Renium has something to do about one of its steps")
	end
	for _, failed in { { ok = false }, { ok = true, errors = 1 } } do
		failed.next = { method = "give", params = { item = 9 } }
		methods.handleMethod("tell", failed, nil, "lease")
		assert(#given == 2, "nothing follows a step that was refused")
	end
	local began
	methods.bridgeMethodHandlers.beginEditorTransaction = function() return began end
	local function begin(answer, method)
		began = answer
		local first = { method = method, params = { item = 3 } }
		return methods.handleMethod("beginEditorTransaction", { first = first }, nil, "lease")
	end
	assert(begin({ ok = true, packageMutation = false }, "give").first.answer.item == 3)
	assert(begin({ ok = true }, "fail").first.error == "refused", "a push stays open where its first change fails")
	assert(#given == 3)
	assert(begin({ ok = true, packageMutation = true }, "give").first == nil)
	assert(begin({ ok = false, studioChanged = true }, "give").first == nil)
	assert(#given == 3, "a package leaves its sync before a push goes into it")

	local checked, commits = nil, 0
	source = assert(runtimeSource:match("(\tlocal function commitPush.-\n\tend\n)\tConfig%.bridgeMethodHandlers%.rollback"))
	local applied = {}
	local told = {}
	methods.studioChanges.getState = function() return { ok = true, released = true } end
	luau.load(`local Config, editorSync, transactionExpectations, task = ... local endingTerrain {source} {ends}`)(methods, {
		applyChanges = function(check) assert(check.verifyOnly); return checked end,
		commitTransaction = function() commits += 1; return { state = "committed" } end,
	}, { push = true }, { defer = function(thread) table.insert(told, thread) end })
	local function commit(answer)
		checked = answer
		return methods.bridgeMethodHandlers.commitEditorTransaction({ transactionId = "push", releaseTracking = {},
			check = if answer then { verifyOnly = true } else nil })
	end
	local held = commit({ ok = true, errors = 0, verifyMismatches = {} })
	assert(held.state == "committed" and held.checked == checked and held.releaseResult.released and commits == 1)
	assert(commit(nil).state == "committed" and commits == 2)
	for _, other in { { ok = true, errors = 0, verifyMismatches = { "Part.Size" } }, { ok = false, errors = 1, verifyMismatches = {} } } do
		local open = commit(other)
		assert(open.state == "open" and open.checked == other and commits == 2, "a push that Studio does not hold stays open")
	end

	-- A change takes the commit of its push along where nothing is left to do.
	local function change(result, answer)
		checked = answer or { ok = true, errors = 0, verifyMismatches = {} }
		applied = { ok = true, errors = 0, sourcesHeld = 0, protectedWrites = {} }
		for name, value in result do applied[name] = value end
		local push = coroutine.create(methods.endPush)
		local before = commits
		assert(coroutine.resume(push, { transactionId = "push", sourceChanges = {}, commit = { releaseTracking = {}, check = { verifyOnly = true } } }, applied))
		if coroutine.status(push) == "suspended" then
			assert(commits == before and table.remove(told) == push, "what others in Studio do about it comes first")
			assert(coroutine.resume(push))
		end
		return commits > before
	end
	assert(change({}) and applied.commitResult.checked == checked and applied.commitResult.releaseResult.released)
	for _, left in { { followers = 2 }, { protectedWrites = { {} } }, { nativeRootWrites = { {} } }, { nativeGeometryWrites = { {} } },
		{ errors = 1 }, { ok = false }, { sourcesHeld = 1 }, { fallbackFullCapture = true } } do
		assert(not change(left) and applied.commitResult == nil, "Renium has something to do before the commit")
	end
	assert(not change({}, { ok = true, errors = 0, verifyMismatches = { "Part.Size" } }) and applied.commitResult == nil)
end
do
	local loaded = 0
	local source = assert(runtimeSource:match("local function whenNeeded%b().-\n\tend\n"))
	local view = luau.load(`local requireChildModule = ... {source} return whenNeeded("BridgeView", "seen ")`)(function(name)
		assert(name == "BridgeView")
		loaded += 1
		return { create = function(seen)
			return { release = function() return 2 end, look = function(at) return seen .. at end }
		end }
	end)
	local look = view.look
	assert(view.release() == 0 and loaded == 0, "letting go of nothing must load nothing")
	assert(look("A") == "seen A" and view.look("B") == "seen B" and view.release() == 2 and loaded == 1)
end
context.isExclusiveMethod = function(method) return exclusiveMethods[method] == true end
context.isSessionOwnedMethod = function(method) return ownedMethods[method] == true end
context.isReplayProtectedMethod = function(method) return replayMethods[method] == true end
context.setExclusiveSessionGeneration = noop
local sessionOwned = true
context.captureSessionLock = function() return if sessionOwned then 1 else nil end
context.validateSessionLock = function() return sessionOwned end
local commits, captures = 0, 0
local suspendedCommit
context.handleMethod = function(method)
	if method == "commitEditorTransaction" then
		commits += 1
		if commits == 1 then
			suspendedCommit = coroutine.running()
			coroutine.yield()
		end
	elseif method == "performance" then
		captures += 1
	end
	return { ok = true }
end
local socket = sockets[#sockets]
local function request(id, method, leaseId)
	socket.MessageReceived:Fire(serde.encode("json", {
		id = id, session_id = "profile-test", lease_id = leaseId, method = method, params = {},
	}))
end
request(300, "commitEditorTransaction", "commit")
request(301, "commitEditorTransaction", "next-commit")
assert(commits == 1 and suspendedCommit ~= nil)
request(302, "performance", "capture")
assert(captures == 1 and commits == 1, "profiling must not wait behind or release the mutation queue")
request(302, "performance", "capture")
assert(captures == 1, "profiling must remain replay protected")
config.cancelBridgeRequestLease("revoked-capture")
request(303, "performance", "revoked-capture")
assert(captures == 1, "cancelled profiler leases must not execute")
sessionOwned = false
request(304, "performance", "lost-owner")
assert(captures == 1, "profiling must keep its Studio session ownership check")
sessionOwned = true
-- One that waits behind another is answered when its lease ends, and never runs.
request(305, "commitEditorTransaction", "withdrawn")
local withdrawn = config.cancelBridgeRequestLease("withdrawn")
assert(withdrawn.queued == 1 and not withdrawn.active)
assert(lastRefusal.id == 305 and lastRefusal.ok == false and lastRefusal.error == "Renium request lease was cancelled")
lastRefusal = nil
request(305, "commitEditorTransaction", "withdrawn")
assert(lastRefusal.id == 305 and lastRefusal.ok == false, "asked again it is the same answer")
scheduler.spawn(suspendedCommit)
assert(commits == 2, "the next mutation must resume only after the first completes")

table.clear(timers)
context.ui.panelDisconnectButton.MouseButton1Click:Fire()
assert(not config.hasOpenChannel() and not config.bridgeConnectRequested)
assert(#timers == 0, "intentional disconnect must not schedule a reconnect")
assert(panelReason() == "user", "a pressed Disconnect must be on disk for the daemon")

local previous, createClient = #sockets, context.httpService.CreateWebStreamClient
settings.autoConnect = true
settings.notifications = true
context.ui.mount = function()
	assert(#sockets == previous + 1, "Edit must connect before creating dock widgets")
end
Connection.create(context)
local notices = {}
context.ui.setWebsocketWarning = function(message)
	table.insert(notices, message ~= nil)
end
context.httpService.CreateWebStreamClient = function() error("Too many WebStreamClients active") end
config.connectAll()
config.connectAll()
assert(#notices == 1 and notices[1] and panelReason() == "websocketLimit")
context.httpService.CreateWebStreamClient = createClient
config.connectAll()
sockets[#sockets].Opened:Fire()
assert(config.hasOpenChannel() and notices[2] == false and panelReason() == nil)
config.startedInPlayMode = true
context.ui.mount = function() error("Play created editor widgets") end
Connection.create(context)
assert(#sockets == previous + 3, "Play must connect without widgets")
-- A plugin that is unloaded closes its line and tries no other one.
sockets[#sockets].Opened:Fire()
assert(config.hasOpenChannel())
table.clear(timers)
context.plugin.Unloading:Fire()
assert(not config.hasOpenChannel() and #timers == 0 and sockets[#sockets].closes == 1, "the plugin is gone")
config.connectAll()
assert(not config.bridgeConnectRequested, "and connects no more")

local Status = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeStatus.module.luau"), {
	environment = { DateTime = { fromUnixTimestamp = function()
		return { FormatLocalTime = function() return "12:00" end }
	end } },
})()
local state = {
	channels = { { open = true, ready = false } },
	editorSyncStats = { lastAtUnix = 100, lastOk = true },
	connectionStatus = "Registering Studio...", connectRequested = true, pendingEditCount = 42,
}
assert(Status.view(state).mode == "connecting")
state.channels[1].ready = true
local status = Status.view(state)
assert(status.mode == "connected" and status.subtitle == "42 Studio edits are waiting to sync.")
assert(status.syncText == "Syncing")
state.pendingEditCount = 0
assert(Status.view(state).syncText == "Synced at 12:00")
state.editorSyncStats.liveSync = { running = true, resolutionRequired = true, error = "Conflicting Size" }
assert(Status.view(state).title == "Sync needs a decision")
assert(not Status.view(state).syncFailed, "a conflict must not be presented as a failed transfer")
state.editorSyncStats.liveSync = { running = true, error = "Export failed" }
assert(Status.view(state).title == "Sync failed")
assert(Status.view(state).syncFailed)

-- Every stored setting reaches each open Studio, so only a change is stored.
local uiSource = fs.readFile("tools/plugin_ws_bridge/BridgeUi.module.luau")
local first = assert(string.find(uiSource, "\tlocal function clearNotification(", 1, true))
local last = assert(string.find(uiSource, "\n\tend", first, true))
local stores, snoozed = 0, { snoozed = os.time() + 300 }
local clear = luau.load(string.sub(uiSource, first, last + 4) .. "\nreturn clearNotification", {
	environment = {
		notificationPayloads = {}, scheduledSnoozes = {}, notificationSnoozeUntil = snoozed,
		notificationSnoozeSetting = "snoozed", hideNotification = noop,
		plugin = { SetSetting = function() stores += 1 end },
	},
})()
clear("another")
assert(stores == 0, "a push that ends stores nothing")
clear("snoozed")
assert(stores == 1 and next(snoozed) == nil)
print("Renium connection lifecycle tests passed")

-- What is set in Studio without an editor waits for the next one, over a
-- restart of Studio too. What nobody touched says nothing to it.
do
	local real = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeSettings.module.luau"))()
	context.settingsModule.saveRuntimeSetting = real.saveRuntimeSetting
	context.settingsModule.normalizeRuntimeSetting = real.normalizeRuntimeSetting
	config.startedInPlayMode = false
	assert(select(3, config.getPendingBridgeSettingChanges()) == 0 and not config.hasNewsForEditor())
	assert(config.setBridgeSetting("noSuchSetting", 1) == nil)
	assert(config.setBridgeSetting("changesThreshold", "7") == 7)
	assert(config.setBridgeSetting("autoReconnect", false) == false)
	assert(config.hasNewsForEditor() and tracker.signalled == 2, "an editor that waits is told at once")
	local later = { bridgeConnectSession = 0, bridgeConnectRequested = false, studioChanges = tracker }
	context.config = later
	context.ui.mount = noop
	Connection.create(context)
	for _, studio in { config, later } do
		local changes, newest, count = studio.getPendingBridgeSettingChanges()
		assert(count == 2 and changes.changesThreshold == 7 and changes.autoReconnect == false)
		studio.ackPendingBridgeSettingChanges(newest - 1)
		changes, newest, count = studio.getPendingBridgeSettingChanges()
		assert(count == 1 and changes.autoReconnect == false, "what came after the answer is still to be told")
		studio.ackPendingBridgeSettingChanges(newest)
		assert(select(3, studio.getPendingBridgeSettingChanges()) == 0)
	end
	assert(pluginSettings.testpendingRuntimeSettingChanges == nil)
	assert(pluginSettings.testchangesThreshold == 7, "the setting itself stays")
end

-- A Studio that connects by itself does so while it starts.
do
	settings.autoConnect = true
	context.config = { bridgeConnectSession = 0, bridgeConnectRequested = false }
	local before = #sockets
	Connection.create(context)
	assert(#sockets == before + 1 and context.config.bridgeConnectRequested)
	assert(context.config.bridgeConnectionStatus == "Connecting...")
end
-- A setting works at once and is told to the next editor under a number above
-- all that were told before.
do
	local applied, stored = 0, 0
	context.onRuntimeSettingsChanged = function() applied += 1 end
	local setSetting = context.plugin.SetSetting
	context.plugin.SetSetting = function(self, key, value)
		stored += if key == "testpendingRuntimeSettingChanges" then 1 else 0
		setSetting(self, key, value)
	end
	pluginSettings.testpendingRuntimeSettingChanges = { changes = { changesThreshold = { seq = 8, value = 9 }, gone = { seq = 12, value = true } } }
	settings.autoConnect = false
	local own = { bridgeConnectSession = 0, bridgeConnectRequested = false, studioChanges = tracker }
	context.config = own
	Connection.create(context)
	local changes, newest, count = own.getPendingBridgeSettingChanges()
	assert(count == 1 and newest == 8 and changes.changesThreshold == 9, "what a later Renium has no more is left out")
	own.ackPendingBridgeSettingChanges(7)
	assert(stored == 0, "an old answer stores nothing")
	applied = 0
	own.setBridgeSetting("autoReconnect", true)
	assert(applied == 1, "it works at once")
	changes, newest = own.getPendingBridgeSettingChanges()
	assert(newest == 9 and changes.autoReconnect == true, `number {newest}`)
	context.plugin.SetSetting = setSetting
end

-- A switch that turns connecting by itself on connects at once, once, and no
-- other setting does.
do
	settings.autoConnect, settings.autoReconnect = false, true
	local studio = { bridgeConnectSession = 0, bridgeConnectRequested = false, studioChanges = tracker }
	context.config = studio
	Connection.create(context)
	local before = #sockets
	studio.setBridgeSetting("changesThreshold", "9")
	studio.setBridgeSetting("autoConnect", false)
	assert(#sockets == before and not studio.bridgeConnectRequested, "a setting that connects nothing")
	assert(studio.setBridgeSetting("autoConnect", true) == true)
	assert(#sockets == before + 1 and studio.bridgeConnectRequested, "connecting by itself waits for a button")
	studio.setBridgeSetting("autoConnect", true)
	assert(#sockets == before + 1 and studio.bridgeConnectSession == 1, "set once more it connects anew")
	studio.disconnectAll()
	settings.autoConnect = false
end

-- Several lines to one Renium: the others open once the first did, and wait for
-- it again when it is gone.
do
	local loadPorts = context.settingsModule.loadPorts
	context.settingsModule.loadPorts = function() return { 8781, 8782, 8783 } end
	local studio = { bridgeConnectSession = 0, bridgeConnectRequested = false, studioChanges = tracker }
	context.config = studio
	Connection.create(context)
	local channels, before = studio.bridgeChannels, #sockets
	studio.connectAll()
	assert(#sockets == before + 1 and channels[1].client and not channels[2].client, "the first line comes before the others")
	sockets[#sockets].Opened:Fire()
	assert(#sockets == before + 3 and channels[2].client and channels[3].client, "the others follow it")
	channels[3].client.Closed:Fire()
	assert(channels[3].client == nil)
	local again = table.clone(timers)
	table.clear(timers)
	channels[2].client.Opened:Fire()
	assert(#sockets == before + 3 and channels[3].client == nil, "only the first line brings the others")
	channels[1].client.Closed:Fire()
	for _, timer in again do if timer.seconds < 30 then timer.callback() end end
	assert(channels[3].client == nil, "a line that waited opens before the first is back")
	table.clear(timers)
	channels[2].client.Closed:Fire()
	for _, timer in timers do assert(timer.seconds >= 30, "the second line tries again without the first") end

	-- What went wrong is told as long as somebody wants the connection.
	settings.autoReconnect = false
	local told = {}
	context.updateStatusText = function() table.insert(told, studio.bridgeConnectionStatus) end
	studio.connectAll()
	sockets[#sockets].Error:Fire(0, "nothing listens")
	assert(table.find(told, "Connection failed on channel 1: nothing listens"), table.concat(told, ", "))
	settings.autoReconnect = true
	studio.connectAll()
	studio.bridgeConnectRequested, studio.bridgeConnectionStatus = false, "Disconnected"
	sockets[#sockets].Error:Fire(0, "nothing listens")
	assert(studio.bridgeConnectionStatus == "Disconnected", "nobody asked for a connection")
	context.updateStatusText = noop

	context.plugin.Unloading:Fire()
	local opened, session = #sockets, studio.bridgeConnectSession
	studio.connectAll()
	assert(#sockets == opened and studio.bridgeConnectSession == session and not studio.bridgeConnectRequested, "a plugin that is gone connects")
	context.settingsModule.loadPorts = loadPorts
end
