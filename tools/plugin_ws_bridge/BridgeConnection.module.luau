local BridgeConnection = {}

local LONGEST_FRAME = 0.1

-- Request-local clocks: yielding overlay workers must never share a timeline.
-- These measurements authorize nothing and are sent only to an opted-in host.
local profiles = setmetatable({}, { __mode = "k" })
function BridgeConnection.profileStart(started: number?)
	if started ~= nil then
		profiles[coroutine.running()] = { started = started, spans = {} }
	end
end

function BridgeConnection.profileStep(label: string, started: number, counts: any?)
	local profile = profiles[coroutine.running()]
	if profile ~= nil and #profile.spans < 4096 then
		profile.spans[#profile.spans + 1] = {
			label, (started - profile.started) * 1000, (os.clock() - profile.started) * 1000, counts,
		}
	end
end

-- Child workers yield on separate coroutines. Keep their waits in the request
-- that started them without changing which coroutine owns the request clock.
function BridgeConnection.profileWaitObserver(label: string, workLabel: string?)
	local profile = profiles[coroutine.running()]
	if profile == nil then return nil end
	local resumed = os.clock()
	local function workUntil(finished: number)
		if workLabel ~= nil and #profile.spans < 4096 then
			profile.spans[#profile.spans + 1] = {
				workLabel, (resumed - profile.started) * 1000, (finished - profile.started) * 1000,
			}
		end
	end
	return function(started: number)
		workUntil(started)
		resumed = os.clock()
		if #profile.spans < 4096 then
			profile.spans[#profile.spans + 1] = {
				label, (started - profile.started) * 1000, (resumed - profile.started) * 1000,
			}
		end
	end, function()
		workUntil(os.clock())
	end
end

function BridgeConnection.profileFinish(): any
	local thread = coroutine.running()
	local profile = profiles[thread]
	profiles[thread] = nil
	if profile == nil then return nil end
	return { version = 1, elapsedMs = (os.clock() - profile.started) * 1000, spans = profile.spans }
end

function BridgeConnection.removeQueuedRequestsByLease(queue, leaseId: string): { any }
	local removed = {}
	local retainedIndex = 1
	for _, request in ipairs(queue) do
		if request.leaseId == leaseId then
			removed[#removed + 1] = request
		else
			queue[retainedIndex] = request
			retainedIndex += 1
		end
	end
	for index = retainedIndex, #queue do
		queue[index] = nil
	end
	return removed
end

local REQUEST_LEASE_CANCELLATION_TTL_SECONDS = 120

-- What runs for a client carries its lease. One that is cancelled, or whose
-- client is gone, stops what still runs for it.
function BridgeConnection.createRequestLeases()
	local currentByThread, cancelledAllowedByThread, activeCounts, cancelled = {}, {}, {}, {}
	local leases = {}

	local function prune()
		local now = os.clock()
		for leaseId, expiresAt in pairs(cancelled) do
			if expiresAt <= now then
				cancelled[leaseId] = nil
			end
		end
	end

	function leases.current(requestThread: thread?): string?
		return currentByThread[requestThread or coroutine.running()]
	end

	function leases.assertActive(leaseId: string?)
		prune()
		if
			leaseId ~= nil
			and cancelled[leaseId] ~= nil
			and cancelledAllowedByThread[coroutine.running()] ~= leaseId
		then
			error("Renium request lease was cancelled")
		end
	end

	function leases.assertCurrentActive(requestThread: thread?)
		leases.assertActive(leases.current(requestThread))
	end

	function leases.with(leaseId: string?, allowCancelled: boolean, operation, ...)
		if leaseId ~= nil and (type(leaseId) ~= "string" or leaseId == "" or #leaseId > 128) then
			error("Invalid request lease id")
		end
		local thread = coroutine.running()
		local previousLeaseId = currentByThread[thread]
		local previousCancelledLease = cancelledAllowedByThread[thread]
		local arguments = table.pack(...)
		currentByThread[thread] = leaseId
		cancelledAllowedByThread[thread] = if allowCancelled and leaseId ~= nil then leaseId else nil
		if leaseId ~= nil then
			activeCounts[leaseId] = (activeCounts[leaseId] or 0) + 1
		end
		local results = table.pack(xpcall(function()
			leases.assertActive(leaseId)
			local operationResults = table.pack(operation(table.unpack(arguments, 1, arguments.n)))
			if not allowCancelled then
				leases.assertActive(leaseId)
			end
			return table.unpack(operationResults, 1, operationResults.n)
		end, debug.traceback))
		if leaseId ~= nil then
			local remaining = activeCounts[leaseId] - 1
			activeCounts[leaseId] = if remaining > 0 then remaining else nil
		end
		currentByThread[thread] = previousLeaseId
		cancelledAllowedByThread[thread] = previousCancelledLease
		if not results[1] then
			error(results[2], 0)
		end
		return table.unpack(results, 2, results.n)
	end

	-- Whether something still runs for the lease.
	function leases.cancel(leaseId: string): boolean
		if leaseId == "" or #leaseId > 128 then
			error("Invalid request lease id")
		end
		prune()
		cancelled[leaseId] = os.clock() + REQUEST_LEASE_CANCELLATION_TTL_SECONDS
		return activeCounts[leaseId] ~= nil
	end

	return leases
end

function BridgeConnection.createTransactionOutcomeStore(ttlSeconds: number, maxRecords: number, clock)
	local records = {}
	local now = clock or os.clock

	local function prune()
		local current = now()
		local retained = {}
		for transactionId, record in pairs(records) do
			if record.expiresAt <= current then
				records[transactionId] = nil
			else
				retained[#retained + 1] = record
			end
		end
		if #retained <= maxRecords then
			return
		end
		table.sort(retained, function(a, b)
			return a.completedAt < b.completedAt
		end)
		for index = 1, #retained - maxRecords do
			records[retained[index].transactionId] = nil
		end
	end

	local store = {}
	function store.record(transactionId: string, state: string, response: { [string]: any }): { [string]: any }
		local completedAt = now()
		local storedResponse = table.clone(response)
		storedResponse.ok = true
		storedResponse.found = true
		storedResponse.transactionId = transactionId
		storedResponse.state = state
		storedResponse.committed = state == "committed"
		storedResponse.rolledBack = state == "rolledBack"
		records[transactionId] = {
			transactionId = transactionId,
			response = storedResponse,
			completedAt = completedAt,
			expiresAt = completedAt + ttlSeconds,
		}
		prune()
		return table.clone(storedResponse)
	end

	function store.get(transactionId: string): { [string]: any }?
		prune()
		local record = records[transactionId]
		return if record then table.clone(record.response) else nil
	end

	function store.clear()
		table.clear(records)
	end

	return store
end

function BridgeConnection.create(context)
	local plugin = context.plugin
	local Config = context.config
	local ui = context.ui
	local SettingsModule = context.settingsModule
	local TransportModule = context.transportModule
	local HttpService = context.httpService

	local host = SettingsModule.loadHost(plugin, context.settingsPrefix, context.defaultHost)
	local ports = context.launchPorts or SettingsModule.loadPorts(plugin, context.settingsPrefix, context.defaultPorts)
	local runtimeSettings = context.runtimeSettings or SettingsModule.loadRuntimeSettings(plugin, context.settingsPrefix)
	local pendingRuntimeSettingsKey = context.settingsPrefix .. "pendingRuntimeSettingChanges"
	local pendingRuntimeSettingChanges = {}
	local runtimeSettingsSeq = 0
	do
		local stored = plugin:GetSetting(pendingRuntimeSettingsKey)
		if type(stored) == "table" then
			runtimeSettingsSeq = math.max(0, math.floor(tonumber(stored.seq) or 0))
			if type(stored.changes) == "table" then
				for key, entry in pairs(stored.changes) do
					if type(key) == "string" and type(entry) == "table" then
						local seq = math.max(0, math.floor(tonumber(entry.seq) or 0))
						local value = SettingsModule.normalizeRuntimeSetting(key, entry.value)
						if seq > 0 and value ~= nil then
							pendingRuntimeSettingChanges[key] = { seq = seq, value = value }
							runtimeSettingsSeq = math.max(runtimeSettingsSeq, seq)
						end
					end
				end
			end
		end
	end
	local channels = {}
	function Config.notifyBridgeInfoChanged()
		local info = Config.getBridgeInfo()
		for _, channel in ipairs(channels) do
			if channel.open and channel.client then
				TransportModule.sendEnvelope(channel.client, { event = "bridgeInfoChanged", result = info })
			end
		end
	end
	local function sendWatchdogIncident(incident)
		for _, channel in ipairs(channels) do
			if channel.open and channel.client then
				TransportModule.sendEnvelope(channel.client, { event = "watchdogIncident", result = incident })
				return true
			end
		end
		return false
	end
	if context.watchdog then
		context.watchdog.setIncidentSink(sendWatchdogIncident)
	end
	local function handNews(client)
		context.news.hand(function(news)
			return (TransportModule.sendEnvelope(client, { event = "news", result = news }))
		end)
	end
	if context.news then
		function context.news.flush()
			for _, channel in ipairs(channels) do
				if channel.ready and channel.client then
					handNews(channel.client)
					return
				end
			end
		end
	end
	local connectChannel
	local releaseClient
	local recoverClient
	local pluginUnloading = false
	local stableConnectionSeconds = 1
	local LONGEST_RECONNECT_SECONDS = 2
	local maxQueuedExclusiveRequests = context.maxQueuedExclusiveRequests
	local connectionSessionGeneration = nil
	local exclusiveRequestBusy = false
	local activeExclusiveRequest = nil
	local exclusiveRequestQueue = {}
	local exclusiveIdleCallbacks = {}
	local replayRequestsByKey = {}
	local completedReplayRequests = {}
	local cancelledRequestLeases = {}
	local replayRequestTtlSeconds = 120
	local maxCompletedReplayRequests = 64
	local logLevelRank = {
		off = 0,
		error = 1,
		warn = 2,
		info = 3,
		debug = 4,
		trace = 5,
	}

	local function autoReconnectEnabled(): boolean
		return runtimeSettings.autoConnect or runtimeSettings.autoReconnect
	end

	local function bridgeLogEnabled(level: string): boolean
		local configured = tostring(runtimeSettings.logLevel or "warn")
		return (logLevelRank[configured] or logLevelRank.warn) >= (logLevelRank[level] or logLevelRank.warn)
	end

	local function bridgeLog(level: string, message: string)
		if bridgeLogEnabled(level) then
			warn("[Renium] " .. message)
		end
	end

	local function applyRuntimeSettingsToUi()
		if not ui.setRuntimeSettingActive then return end
		for key, value in pairs(runtimeSettings) do
			ui.setRuntimeSettingActive(key, value)
		end
		ui.setRuntimeSettingText("changesThreshold", runtimeSettings.changesThreshold)
		ui.setRuntimeSettingText("diffLinesLimit", runtimeSettings.diffLinesLimit)
	end

	local function applyRuntimeSettings()
		Config.bridgeSettings = runtimeSettings
		context.onRuntimeSettingsChanged(runtimeSettings)
	end

	local function savePendingRuntimeSettingChanges()
		if next(pendingRuntimeSettingChanges) == nil then
			plugin:SetSetting(pendingRuntimeSettingsKey, nil)
			return
		end
		plugin:SetSetting(pendingRuntimeSettingsKey, {
			seq = runtimeSettingsSeq,
			changes = pendingRuntimeSettingChanges,
		})
	end

	local function queueRuntimeSettingChange(key, value)
		runtimeSettingsSeq += 1
		pendingRuntimeSettingChanges[key] = {
			seq = runtimeSettingsSeq,
			value = value,
		}
		savePendingRuntimeSettingChanges()
		Config.newsForEditor += 1
		if Config.studioChanges then
			Config.studioChanges.signalChange()
		end
	end

	function Config.getBridgeSettings()
		return table.clone(runtimeSettings)
	end

	function Config.getPendingBridgeSettingChanges(): ({ [string]: any }?, number?, number)
		local changes = nil
		local maxSeq = nil
		local count = 0
		for key, entry in pairs(pendingRuntimeSettingChanges) do
			changes = changes or {}
			changes[key] = entry.value
			maxSeq = math.max(maxSeq or 0, entry.seq)
			count += 1
		end
		return changes, maxSeq, count
	end

	-- Changed settings and scripts to open stay in every answer until an editor
	-- takes them, which may be never. They end a wait only once.
	Config.newsForEditor = 0
	Config.newsForEditorTold = 0
	function Config.hasNewsForEditor(): boolean
		return Config.newsForEditor > Config.newsForEditorTold
	end

	function Config.ackPendingBridgeSettingChanges(value)
		local ackSeq = math.max(0, math.floor(tonumber(value) or 0))
		if ackSeq == 0 then
			return
		end
		local changed = false
		for key, entry in pairs(pendingRuntimeSettingChanges) do
			if entry.seq <= ackSeq then
				pendingRuntimeSettingChanges[key] = nil
				changed = true
			end
		end
		if changed then
			savePendingRuntimeSettingChanges()
		end
	end

	function Config.setBridgeSetting(key, value)
		local normalized = SettingsModule.saveRuntimeSetting(plugin, context.settingsPrefix, key, value)
		if normalized == nil then
			return nil
		end
		runtimeSettings[key] = normalized
		applyRuntimeSettingsToUi()
		applyRuntimeSettings()
		queueRuntimeSettingChange(key, normalized)
		if key == "autoConnect" and normalized and not Config.bridgeConnectRequested then
			Config.connectAll()
		end
		return normalized
	end

	local function syncConfigState()
		Config.bridgeHost = host
		Config.bridgePorts = ports
		Config.bridgeChannels = channels
	end

	local function updateStatusText()
		syncConfigState()
		context.updateStatusText()
	end

	local function debugBridgeConnection(message)
		if context.debugBridgeConnection or bridgeLogEnabled("debug") then
			bridgeLog("debug", "bridge debug: " .. message)
		end
	end

	-- Why this Studio serves no Renium, for the daemon to read from the plugin
	-- settings file: a Studio that is not connected cannot say it any other
	-- way. One record per place, cleared when the place connects again.
	local panelStateKey = context.settingsPrefix .. "panelState"
	local function recordPanelState(reason: string?)
		if Config.startedInPlayMode then
			return
		end
		local stored = plugin:GetSetting(panelStateKey)
		local records = if type(stored) == "table" then stored else {}
		local place = `{game.PlaceId}:{game.Name}`
		if reason == nil and records[place] == nil then
			return
		end
		local kept = {}
		for key, record in pairs(records) do
			if key ~= place and type(record) == "table" and os.time() - (tonumber(record.at) or 0) < 7 * 86400 then
				kept[key] = record
			end
		end
		if reason ~= nil then
			kept[place] = { reason = reason, at = os.time(), place = game.Name, placeId = game.PlaceId }
		end
		plugin:SetSetting(panelStateKey, if next(kept) == nil then nil else kept)
	end

	local function conciseConnectionError(reason)
		local text = string.gsub(tostring(reason or "connection failed"), "[%c\r\n]+", " ")
		return if #text > 140 then string.sub(text, 1, 137) .. "..." else text
	end

	local websocketLimited = false
	local function setWebsocketLimit(limited)
		if websocketLimited == limited then return end
		websocketLimited = limited
		if not limited then
			ui.setWebsocketWarning(nil)
			recordPanelState(nil)
		elseif runtimeSettings.notifications then
			local message = "Disconnect other plugins that use WebSockets to free a connection for Renium."
			bridgeLog("warn", "Studio WebSocket limit reached. " .. message)
			ui.setWebsocketWarning(message)
		end
	end

	local function markConnectionFailure(channel, reason)
		channel.lastError = conciseConnectionError(reason)
		if Config.bridgeConnectRequested then
			if autoReconnectEnabled() then
				Config.bridgeConnectionStatus = "Connecting..."
			else
				Config.bridgeConnectionStatus = ("Connection failed on channel %d: %s"):format(
					channel.id,
					channel.lastError
				)
			end
		end
		local lowered = string.lower(channel.lastError)
		if
			runtimeSettings.notifications
			and (
				string.find(lowered, "protocol", 1, true)
				or string.find(lowered, "codec", 1, true)
				or string.find(lowered, "version", 1, true)
				or string.find(lowered, "stale", 1, true)
				or string.find(lowered, "unsupported", 1, true)
			)
		then
			ui.notify(
				"component-mismatch",
				"Renium components do not match",
				channel.lastError,
				"Status",
				ui.showWidget,
				true
			)
		end
	end

	local function sendRequestError(channelId, client, id, message)
		TransportModule.sendEnvelope(client, {
			id = id,
			ok = false,
			error = message,
			channel = channelId,
		})
	end

	local function isJsonObject(value)
		if type(value) ~= "table" then
			return false
		end
		for key in pairs(value) do
			if type(key) ~= "string" then
				return false
			end
		end
		return true
	end

	local function isReplayProtectedMethod(method)
		return context.isReplayProtectedMethod(method)
	end

	local function pruneReplayRequests()
		local now = os.clock()
		local firstRetained = 1
		for index, completed in ipairs(completedReplayRequests) do
			if
				index <= #completedReplayRequests - maxCompletedReplayRequests
				or now - completed.completedAt > replayRequestTtlSeconds
			then
				if replayRequestsByKey[completed.key] == completed then
					replayRequestsByKey[completed.key] = nil
				end
				firstRetained = index + 1
			else
				break
			end
		end
		if firstRetained > 1 then
			table.move(completedReplayRequests, firstRetained, #completedReplayRequests, 1, completedReplayRequests)
			for index = #completedReplayRequests - firstRetained + 2, #completedReplayRequests do
				completedReplayRequests[index] = nil
			end
		end
	end

	local function pruneCancelledRequestLeases()
		local now = os.clock()
		for leaseId, expiresAt in pairs(cancelledRequestLeases) do
			if expiresAt <= now then
				cancelledRequestLeases[leaseId] = nil
			end
		end
	end

	local function addReplayRecipient(request, channel, client)
		for _, recipient in ipairs(request.recipients) do
			if recipient.client == client then
				return
			end
		end
		request.recipients[#request.recipients + 1] = {
			channel = channel,
			client = client,
		}
	end

	local function markChannelReady(channel)
		channel.ready = true
		Config.bridgeConnectionStatus = "Connected"
		updateStatusText()
		if context.news then
			context.news.flush()
		end
	end

	local function sendRequestResult(channel, client, id, method, okCall, result, serverMs)
		if context.news and channel.ready then
			handNews(client)
		end
		if okCall then
			if method == "getBridgeInfo" then
				result.registrationAck = true
			end
			local sent, sendError =
				TransportModule.sendSuccessResponse(channel.id, client, id, method, result, serverMs)
			if sent then
				if method == "getBridgeInfo" and not channel.registrationAckExpected then
					markChannelReady(channel)
				end
				return
			end
			local responseError = conciseConnectionError(sendError or "could not send bridge response")
			local errorSent = TransportModule.sendEnvelope(client, {
				id = id,
				ok = false,
				error = responseError,
				channel = channel.id,
				timings = {
					serverMs = serverMs,
				},
			})
			if not errorSent then
				recoverClient(channel, client, true, responseError)
			end
			return
		end
		local sent, sendError = TransportModule.sendEnvelope(client, {
			id = id,
			ok = false,
			error = tostring(result),
			channel = channel.id,
			timings = {
				serverMs = serverMs,
			},
		})
		if not sent then
			recoverClient(channel, client, true, sendError or "could not send bridge error response")
		end
	end

	local function finishQueuedRequestAsCancelled(request)
		local replayRequest = request.replayRequest
		if replayRequest then
			if replayRequest.completed then
				return
			end
			replayRequest.completed = true
			replayRequest.okCall = false
			replayRequest.result = "Renium request lease was cancelled"
			replayRequest.serverMs = 0
			replayRequest.completedAt = os.clock()
			completedReplayRequests[#completedReplayRequests + 1] = replayRequest
			for _, recipient in ipairs(replayRequest.recipients) do
				sendRequestResult(
					recipient.channel,
					recipient.client,
					replayRequest.id,
					replayRequest.method,
					false,
					replayRequest.result,
					0
				)
			end
			replayRequest.recipients = {}
			pruneReplayRequests()
			return
		end
		sendRequestResult(
			request.channel,
			request.client,
			request.id,
			request.method,
			false,
			"Renium request lease was cancelled",
			0
		)
	end

	function Config.cancelBridgeRequestLease(leaseId: string): { [string]: any }
		pruneCancelledRequestLeases()
		cancelledRequestLeases[leaseId] = os.clock() + replayRequestTtlSeconds
		local removed = BridgeConnection.removeQueuedRequestsByLease(exclusiveRequestQueue, leaseId)
		for _, request in ipairs(removed) do
			finishQueuedRequestAsCancelled(request)
		end
		local active = activeExclusiveRequest ~= nil and activeExclusiveRequest.leaseId == leaseId
		if active then
			activeExclusiveRequest.cancelled = true
		end
		return {
			active = active,
			queued = #removed,
		}
	end

	local function executeRequest(channel, client, id, method, params, replayRequest, sessionGeneration, leaseId)
		if pluginUnloading or (not replayRequest and channel.client ~= client) then
			return
		end
		local started = os.clock()
		local exclusive = context.isExclusiveMethod(method, params)
		BridgeConnection.profileStart(params.__reniumProfileStarted)
		if params.__reniumProfileStarted ~= nil then
			BridgeConnection.profileStep("request decode and plugin admission", params.__reniumProfileStarted)
		end
		local sessionOwned = exclusive or context.isSessionOwnedMethod(method)
		local ownsSession = not sessionOwned or context.validateSessionLock(sessionGeneration)
		local okCall, result
		if leaseId ~= nil and cancelledRequestLeases[leaseId] ~= nil then
			okCall = false
			result = "Renium request lease was cancelled"
		elseif sessionOwned and not ownsSession then
			okCall = false
			result = "Renium session ownership was lost"
		else
			if exclusive then
				context.setExclusiveSessionGeneration(sessionGeneration)
			end
			local watchdog = context.watchdog
			local spanToken = if watchdog ~= nil then watchdog.pushSpan("request", method) else nil
			okCall, result = pcall(context.handleMethod, method, params, sessionGeneration, leaseId)
			if spanToken ~= nil and watchdog ~= nil then
				watchdog.popSpan(spanToken)
			end
			if exclusive then
				context.setExclusiveSessionGeneration(nil)
			end
		end
		local serverMs = (os.clock() - started) * 1000
		BridgeConnection.profileStep("plugin handler", started)
		local profile = BridgeConnection.profileFinish()
		if profile ~= nil and okCall and type(result) == "table" then
			result = table.clone(result)
			result.nativeProfile = profile
		end
		local recipients
		if replayRequest then
			replayRequest.completed = true
			replayRequest.okCall = okCall
			replayRequest.result = result
			replayRequest.serverMs = serverMs
			replayRequest.completedAt = os.clock()
			completedReplayRequests[#completedReplayRequests + 1] = replayRequest
			recipients = replayRequest.recipients
			pruneReplayRequests()
		else
			recipients = {
				{
					channel = channel,
					client = client,
				},
			}
		end
		for _, recipient in ipairs(recipients) do
			sendRequestResult(recipient.channel, recipient.client, id, method, okCall, result, serverMs)
		end
		if replayRequest then
			replayRequest.recipients = {}
		end
	end

	local drainExclusiveRequestQueue
	local function drainExclusiveIdleCallbacks()
		if exclusiveRequestBusy then
			return false
		end
		local callbacks = exclusiveIdleCallbacks
		exclusiveIdleCallbacks = {}
		if #callbacks == 0 then
			return false
		end
		exclusiveRequestBusy = true
		task.spawn(function()
			for _, callback in ipairs(callbacks) do
				local ok, callbackError = pcall(callback)
				if not ok then
					warn("[Renium] exclusive cleanup failed: " .. tostring(callbackError))
				end
			end
			exclusiveRequestBusy = false
			drainExclusiveRequestQueue()
		end)
		return true
	end

	function Config.afterBridgeExclusiveIdle(callback)
		local completed = Instance.new("BindableEvent")
		local result = nil
		exclusiveIdleCallbacks[#exclusiveIdleCallbacks + 1] = function()
			result = table.pack(pcall(callback))
			completed:Fire()
		end
		drainExclusiveIdleCallbacks()
		if result == nil then
			completed.Event:Wait()
		end
		completed:Destroy()
		if not result[1] then
			error(result[2], 0)
		end
		return table.unpack(result, 2, result.n)
	end

	drainExclusiveRequestQueue = function()
		if exclusiveRequestBusy then
			return
		end
		if drainExclusiveIdleCallbacks() then
			return
		end
		local request = table.remove(exclusiveRequestQueue, 1)
		if request == nil then
			return
		end
		exclusiveRequestBusy = true
		activeExclusiveRequest = request
		task.spawn(function()
			executeRequest(
				request.channel,
				request.client,
				request.id,
				request.method,
				request.params,
				request.replayRequest,
				request.sessionGeneration,
				request.leaseId
			)
			if activeExclusiveRequest == request then
				activeExclusiveRequest = nil
			end
			exclusiveRequestBusy = false
			drainExclusiveRequestQueue()
		end)
	end

	local function validatedRequest(channelId, client, message)
		local received = os.clock()
		if type(message) ~= "string" then
			sendRequestError(channelId, client, nil, "Bridge request must be text")
			return nil
		end
		local okDecode, payload = pcall(HttpService.JSONDecode, HttpService, message)
		if not okDecode or not isJsonObject(payload) then
			sendRequestError(channelId, client, nil, "Invalid JSON payload")
			return nil
		end

		local id = payload.id
		if type(id) ~= "number" or id < 0 or id ~= math.floor(id) then
			sendRequestError(channelId, client, nil, "Bridge request has an invalid id")
			return nil
		end
		local sessionId = payload.session_id
		if sessionId == nil then
			sessionId = ""
		elseif type(sessionId) ~= "string" or #sessionId > 128 then
			sendRequestError(channelId, client, id, "Bridge request has an invalid session id")
			return nil
		end
		local leaseId = payload.lease_id
		if leaseId == nil or leaseId == "" then
			leaseId = nil
		elseif type(leaseId) ~= "string" or #leaseId > 128 then
			sendRequestError(channelId, client, id, "Bridge request has an invalid lease id")
			return nil
		end
		local method = payload.method
		if type(method) ~= "string" or method == "" or #method > 96 then
			sendRequestError(channelId, client, id, "Missing or invalid bridge method")
			return nil
		end
		if method ~= "bridgeRegistered" and type(context.allowedMethods) == "table" and not context.allowedMethods[method] then
			sendRequestError(channelId, client, id, "Unsupported bridge method")
			return nil
		end
		local params = payload.params
		if params == nil then
			params = {}
		elseif not isJsonObject(params) then
			sendRequestError(channelId, client, id, "Bridge request params must be an object")
			return nil
		end
		pruneCancelledRequestLeases()
		-- Never accept an epoch supplied by the caller.
		params.__reniumProfileStarted = if payload.profile == true then received else nil
		if leaseId ~= nil and cancelledRequestLeases[leaseId] ~= nil then
			sendRequestError(channelId, client, id, "Renium request lease was cancelled")
			return nil
		end
		return {
			id = id,
			sessionId = sessionId,
			leaseId = leaseId,
			method = method,
			params = params,
		}
	end

	local function prepareReplayRequest(channel, client, request, message)
		if not isReplayProtectedMethod(request.method) then
			return nil, false
		end
		pruneReplayRequests()
		local replayKey = ("%d:%s:%d"):format(#request.sessionId, request.sessionId, request.id)
		local replayRequest = replayRequestsByKey[replayKey]
		if replayRequest then
			if replayRequest.signature ~= message then
				sendRequestError(channel.id, client, request.id, "Bridge request id was reused for different content")
			elseif replayRequest.completed then
				sendRequestResult(
					channel,
					client,
					request.id,
					request.method,
					replayRequest.okCall,
					replayRequest.result,
					replayRequest.serverMs
				)
			else
				addReplayRecipient(replayRequest, channel, client)
			end
			return nil, true
		end
		replayRequest = {
			id = request.id,
			key = replayKey,
			method = request.method,
			signature = message,
			recipients = {},
			completed = false,
		}
		addReplayRecipient(replayRequest, channel, client)
		replayRequestsByKey[replayKey] = replayRequest
		return replayRequest, false
	end

	local function discardReplayRequest(replayRequest)
		if replayRequest then
			replayRequestsByKey[replayRequest.key] = nil
		end
	end

	local function onMessage(channel, client, message)
		local channelId = channel.id
		local request = validatedRequest(channelId, client, message)
		if request == nil then
			return
		end
		if request.method == "getBridgeInfo" then
			channel.registrationSession = request.sessionId
			channel.registrationAckExpected = request.params.registrationAck == true
			channel.program = request.params.program
		elseif request.method == "bridgeRegistered" then
			if channel.registrationAckExpected and channel.registrationSession == request.sessionId then
				markChannelReady(channel)
			end
			return
		end
		if request.leaseId ~= nil then
			channel.lastRequestLeaseId = request.leaseId
		end
		local replayRequest, replayHandled = prepareReplayRequest(channel, client, request, message)
		if replayHandled then
			return
		end
		local exclusive = context.isExclusiveMethod(request.method, request.params)
		local sessionOwned = exclusive or context.isSessionOwnedMethod(request.method)
		local sessionGeneration = nil
		if sessionOwned then
			sessionGeneration = context.captureSessionLock()
			if sessionGeneration == nil then
				discardReplayRequest(replayRequest)
				sendRequestError(channelId, client, request.id, "Renium session ownership was lost")
				return
			end
		end
		if exclusive then
			if #exclusiveRequestQueue >= maxQueuedExclusiveRequests then
				discardReplayRequest(replayRequest)
				sendRequestError(channelId, client, request.id, "Bridge mutation queue is full; retry shortly")
				return
			end
			table.insert(exclusiveRequestQueue, {
				channel = channel,
				client = client,
				id = request.id,
				method = request.method,
				params = request.params,
				replayRequest = replayRequest,
				sessionGeneration = sessionGeneration,
				leaseId = request.leaseId,
			})
			drainExclusiveRequestQueue()
			return
		end
		if request.method == "cancelRequestLease" then
			executeRequest(
				channel,
				client,
				request.id,
				request.method,
				request.params,
				replayRequest,
				sessionGeneration,
				request.leaseId
			)
			return
		end
		task.spawn(
			executeRequest,
			channel,
			client,
			request.id,
			request.method,
			request.params,
			replayRequest,
			sessionGeneration,
			request.leaseId
		)
	end

	local function reconnectAllowed(channel): boolean
		return not pluginUnloading
			and Config.bridgeConnectRequested
			and channel.shouldReconnect
	end

	local function scheduleReconnect(channel)
		if not reconnectAllowed(channel) then
			return
		end
		if not autoReconnectEnabled() then
			channel.shouldReconnect = false
			channel.reconnectScheduled = false
			if not Config.hasOpenChannel() then
				Config.bridgeConnectRequested = false
				Config.bridgeConnectedOnce = false
				Config.bridgeConnectDeadline = 0
				Config.bridgeConnectionStatus = "Disconnected (auto reconnect is off)"
				recordPanelState(if websocketLimited then "websocketLimit" else "autoReconnectOff")
				updateStatusText()
			end
			return
		end
		if channel.reconnectScheduled then
			return
		end
		if channel.id ~= 1 and channels[1] ~= nil and not channels[1].open then
			return
		end
		local now = os.clock()
		local channelCount = math.max(#channels, 1)
		local failures = math.max(0, tonumber(channel.reconnectFailureCount) or 0)
		local period = if channel.fastReconnectUntil > now
			then context.fastReconnectSeconds
			else math.min((tonumber(context.reconnectSeconds) or 0.5) * 2 ^ math.max(failures - 1, 0), LONGEST_RECONNECT_SECONDS)
		local phase = ((channel.id - 1) % channelCount) * (period / channelCount)
		channel.reconnectScheduled = true
		task.delay(period + phase, function()
			if
				pluginUnloading
				or not Config.bridgeConnectRequested
				or not channel.shouldReconnect
				or not autoReconnectEnabled()
			then
				channel.reconnectScheduled = false
				return
			end
			channel.reconnectScheduled = false
			if channel.id ~= 1 and channels[1] ~= nil and not channels[1].open then
				return
			end
			if channel.client ~= nil then
				return
			end
			connectChannel(channel)
		end)
	end

	local function recordReconnectFailure(channel)
		channel.reconnectFailureCount = math.min((tonumber(channel.reconnectFailureCount) or 0) + 1, 8)
	end

	local function recordReconnectClose(channel, wasOpen)
		if not wasOpen then
			recordReconnectFailure(channel)
			return
		end
		local openedAt = tonumber(channel.openedAt) or 0
		if openedAt <= 0 or os.clock() - openedAt < stableConnectionSeconds then
			recordReconnectFailure(channel)
		end
	end

	local function resetReconnectFailures(channel)
		channel.reconnectFailureCount = 0
	end

	releaseClient = function(channel, client, closeClient)
		if channel.client ~= client then
			return false
		end
		local leaseId = channel.lastRequestLeaseId
		channel.lastRequestLeaseId = nil
		channel.client = nil
		channel.connecting = false
		channel.open = false
		channel.ready = false
		channel.registrationSession = nil
		channel.program = nil
		channel.registrationAckExpected = false
		local connections = channel.clientConnections
		channel.clientConnections = nil
		if connections then
			for _, connection in ipairs(connections) do
				connection:Disconnect()
			end
		end
		if closeClient then
			pcall(client.Close, client)
		end
		if leaseId ~= nil then
			Config.cancelBridgeRequestLease(leaseId)
			task.spawn(context.onRequestLeaseDisconnected, leaseId)
		end
		return true
	end

	local function closeChannel(channel)
		local wasOpen = channel.open
		if channel.client ~= nil then
			debugBridgeConnection(
				("closeChannel channel %d wasOpen=%s shouldReconnect=%s connecting=%s"):format(
					channel.id,
					tostring(wasOpen),
					tostring(channel.shouldReconnect),
					tostring(channel.connecting)
				)
			)
		end
		channel.reconnectScheduled = false
		if wasOpen then
			channel.fastReconnectUntil = os.clock() + context.fastReconnectWindowSeconds
		end
		local client = channel.client
		if client then
			releaseClient(channel, client, true)
		else
			channel.connecting = false
			channel.open = false
		end
		if not pluginUnloading then
			updateStatusText()
		end
	end

	function Config.hasOpenChannel()
		for _, channel in ipairs(channels) do
			if channel.open then
				return true
			end
		end
		return false
	end

	function Config.programConnected(program: string): boolean
		for _, channel in ipairs(channels) do
			if channel.program == program then
				return true
			end
		end
		return false
	end

	local function shutdownRequests(unloading: boolean)
		local cleanup = context.requestShutdown(unloading)
		for _, request in exclusiveRequestQueue do
			if request.replayRequest then
				replayRequestsByKey[request.replayRequest.key] = nil
			end
		end
		table.clear(exclusiveRequestQueue)
		exclusiveIdleCallbacks[#exclusiveIdleCallbacks + 1] = function()
			local cleanupOk, cleanupError = pcall(cleanup)
			local releaseOk, releaseError = pcall(context.releaseSessionLock)
			if not cleanupOk then
				error(cleanupError, 0)
			end
			if not releaseOk then
				error(releaseError, 0)
			end
		end
		drainExclusiveIdleCallbacks()
	end

	-- A daemon that stays away runs no Live Sync, so its claim on a Team
	-- Create place ends; the daemon claims again when it starts Live Sync.
	local liveSyncReleasePending = false
	local function releaseLiveSyncWhenDaemonStaysAway()
		if liveSyncReleasePending then
			return
		end
		liveSyncReleasePending = true
		task.delay(30, function()
			liveSyncReleasePending = false
			if not pluginUnloading and not Config.hasOpenChannel() then
				context.releaseLiveSyncLock()
			end
		end)
	end

	function Config.disconnectAll(reason, unloading)
		local isUnloading = unloading == true
		setWebsocketLimit(false)
		shutdownRequests(isUnloading)
		Config.bridgeConnectRequested = false
		Config.bridgeConnectedOnce = false
		Config.bridgeConnectSession += 1
		Config.bridgeConnectDeadline = 0
		Config.bridgeConnectionStatus = reason or "Disconnected"
		connectionSessionGeneration = nil
		for _, channel in ipairs(channels) do
			channel.shouldReconnect = false
			closeChannel(channel)
		end
		updateStatusText()
	end

	local function handleConnectionInterruption()
		if not autoReconnectEnabled() then
			return
		end
		if
			Config.bridgeConnectRequested
			and Config.bridgeConnectedOnce
			and not Config.hasOpenChannel()
		then
			Config.bridgeConnectionStatus = "Connecting..."
			Config.bridgeConnectedOnce = false
			Config.bridgeConnectDeadline = os.clock() + context.connectSessionTimeoutSeconds
			for _, channel in ipairs(channels) do
				if channel.client == nil and not channel.connecting then
					channel.shouldReconnect = true
					channel.reconnectScheduled = false
				end
			end
			updateStatusText()
		end
	end

	recoverClient = function(channel, client, closeClient, message)
		if channel.client ~= client then
			return
		end
		local wasOpen = channel.open
		debugBridgeConnection(`channel {channel.id} closed wasOpen={wasOpen} error={message}`)
		releaseClient(channel, client, closeClient)
		if pluginUnloading then
			return
		end
		recordReconnectClose(channel, wasOpen)
		if message ~= nil then
			markConnectionFailure(channel, message)
		elseif not wasOpen and Config.bridgeConnectRequested then
			markConnectionFailure(channel, "connection closed before opening")
		end
		if wasOpen then
			channel.fastReconnectUntil = os.clock() + context.fastReconnectWindowSeconds
		end
		updateStatusText()
		handleConnectionInterruption()
		if not Config.hasOpenChannel() then
			releaseLiveSyncWhenDaemonStaysAway()
		end
		scheduleReconnect(channel)
	end

	connectChannel = function(channel)
		if not reconnectAllowed(channel) then
			return
		end
		local now = os.clock()
		if
			Config.bridgeConnectDeadline > 0
			and now >= Config.bridgeConnectDeadline
			and not Config.bridgeConnectedOnce
		then
			Config.bridgeConnectDeadline = 0
			markConnectionFailure(channel, "connection timed out")
			updateStatusText()
		end
		if channel.client ~= nil or channel.connecting then
			return
		end

		channel.reconnectScheduled = false
		channel.connecting = true
		channel.open = false
		channel.connectAttempt += 1
		local attempt = channel.connectAttempt
		if not pluginUnloading then
			updateStatusText()
		end

		local url = SettingsModule.formatWebSocketUrl(host, channel.port)
		local ok, client = pcall(HttpService.CreateWebStreamClient, HttpService, Enum.WebStreamClientType.WebSocket, {
			Url = url,
		})

		if not ok or not client then
			channel.connecting = false
			channel.open = false
			if string.find(tostring(client), "Too many WebStreamClients active", 1, true) then
				if not websocketLimited and not Config.hasOpenChannel() then
					recordPanelState("websocketLimit")
				end
				setWebsocketLimit(true)
			end
			recordReconnectFailure(channel)
			markConnectionFailure(channel, client or "could not create WebSocket client")
			if not pluginUnloading then
				updateStatusText()
			end
			scheduleReconnect(channel)
			return
		end

		channel.client = client
		if websocketLimited then
			if channels[1].client and channels[#channels].client then
				setWebsocketLimit(false)
			else
				recordPanelState(nil)
			end
		end
		local clientConnections = {}
		channel.clientConnections = clientConnections
		channel.open = false
		channel.ready = false

		clientConnections[#clientConnections + 1] = client.Opened:Connect(function(_statusCode, _headers)
			if pluginUnloading then
				releaseClient(channel, client, true)
				return
			end
			if channel.client ~= client or not Config.bridgeConnectRequested then
				releaseClient(channel, client, true)
				return
			end
			if
				connectionSessionGeneration == nil
				or not context.validateSessionLock(connectionSessionGeneration)
			then
				context.acquireSessionLock()
				connectionSessionGeneration = context.captureSessionLock()
			end
			channel.connecting = false
			channel.open = true
			channel.openedAt = os.clock()
			channel.reconnectScheduled = false
			channel.shouldReconnect = Config.bridgeConnectRequested
			resetReconnectFailures(channel)
			channel.lastError = nil
			debugBridgeConnection(("channel %d opened attempt=%d"):format(channel.id, attempt))
			channel.fastReconnectUntil = os.clock() + context.fastReconnectWindowSeconds
			Config.bridgeConnectedOnce = true
			Config.bridgeConnectionStatus = "Registering Studio..."
			updateStatusText()
			if channel.id == 1 then
				task.spawn(function()
					for _, otherChannel in ipairs(channels) do
						if
							otherChannel ~= channel
							and otherChannel.client == nil
							and not otherChannel.connecting
						then
							connectChannel(otherChannel)
						end
					end
				end)
			end
			TransportModule.sendEnvelope(client, {
				id = nil,
				ok = true,
				event = "hello",
				chunkSliceBudgetKb = 437,
			})
		end)

		clientConnections[#clientConnections + 1] = client.MessageReceived:Connect(function(message)
			if pluginUnloading or channel.client ~= client then
				return
			end
			onMessage(channel, client, message)
		end)

		clientConnections[#clientConnections + 1] = client.Error:Connect(function(_statusCode, _errorMessage)
			recoverClient(channel, client, true, _errorMessage or "WebSocket error")
		end)

		clientConnections[#clientConnections + 1] = client.Closed:Connect(function()
			recoverClient(channel, client, false)
		end)

		-- A connection opens within a few frames, which come seconds apart on a
		-- computer with too much to do: so each counts for LONGEST_FRAME at most.
		task.spawn(function()
			local waited = 0
			while waited < context.connectSessionTimeoutSeconds do
				waited += math.min(task.wait(), LONGEST_FRAME)
				if pluginUnloading or channel.client ~= client or channel.open then
					return
				end
			end
			releaseClient(channel, client, true)
			recordReconnectFailure(channel)
			markConnectionFailure(channel, "connection timed out")
			updateStatusText()
			scheduleReconnect(channel)
		end)

		if not pluginUnloading then
			updateStatusText()
		end
	end

	function Config.connectAll()
		if pluginUnloading then
			return
		end
		Config.bridgeConnectRequested = true
		Config.bridgeConnectedOnce = false
		Config.bridgeConnectSession += 1
		local session = Config.bridgeConnectSession
		Config.bridgeConnectionStatus = "Connecting..."
		if not websocketLimited then
			recordPanelState(nil)
		end
		updateStatusText()
		Config.bridgeConnectDeadline = os.clock() + context.connectSessionTimeoutSeconds
		for _, channel in ipairs(channels) do
			channel.shouldReconnect = true
			closeChannel(channel)
			resetReconnectFailures(channel)
			if channel.id == 1 then
				connectChannel(channel)
			end
		end
		task.delay(context.connectSessionTimeoutSeconds, function()
			if pluginUnloading or session ~= Config.bridgeConnectSession or not Config.bridgeConnectRequested then
				return
			end
			if Config.bridgeConnectedOnce and Config.hasOpenChannel() then
				Config.bridgeConnectDeadline = 0
				for _, channel in ipairs(channels) do
					channel.shouldReconnect = Config.bridgeConnectRequested
					channel.reconnectScheduled = false
				end
			else
				Config.bridgeConnectDeadline = 0
				if channels[1] ~= nil then
					markConnectionFailure(channels[1], "connection timed out")
				else
					Config.bridgeConnectionStatus = "Connecting..."
				end
				for _, channel in ipairs(channels) do
					channel.shouldReconnect = Config.bridgeConnectRequested
					if channel.client == nil and not channel.connecting and not channel.reconnectScheduled then
						scheduleReconnect(channel)
					end
				end
				updateStatusText()
			end
		end)
		updateStatusText()
	end

	-- A daemon other than the one on the saved ports launched this Studio and
	-- asks for it: the channels move to that daemon's ports for this session
	-- only; the saved setting stays what the user chose.
	function Config.redirectBridgePorts(list)
		local nextPorts = SettingsModule.parsePortsCsv(table.concat(list, ","))
		if nextPorts == nil then
			return false
		end
		-- Each of the two channels is asked, and the first answer moves both.
		if table.concat(nextPorts, ",") == table.concat(ports, ",") then
			return true
		end
		ports = nextPorts
		Config.resetChannels()
		updateStatusText()
		Config.connectAll()
		return true
	end

	function Config.resetChannels()
		for _, channel in ipairs(channels) do
			channel.shouldReconnect = false
			closeChannel(channel)
		end
		table.clear(channels)
		for i, port in ipairs(ports) do
			channels[i] = {
				id = i,
				port = port,
				client = nil,
				clientConnections = nil,
				lastRequestLeaseId = nil,
				open = false,
				connecting = false,
				reconnectScheduled = false,
				shouldReconnect = Config.bridgeConnectRequested,
				connectAttempt = 0,
				reconnectFailureCount = 0,
				fastReconnectUntil = 0,
				openedAt = 0,
			}
		end
		syncConfigState()
	end

	syncConfigState()
	applyRuntimeSettings()
	plugin.Unloading:Connect(function()
		pluginUnloading = true
		Config.disconnectAll("Plugin unloading", true)
		table.clear(channels)
		syncConfigState()
	end)

	Config.resetChannels()
	updateStatusText()
	if runtimeSettings.autoConnect then
		Config.connectAll()
	else
		recordPanelState("autoConnectOff")
	end

	local function connect()
		if not pluginUnloading and (not Config.applyWidgetSettings or Config.applyWidgetSettings(false)) then
			Config.connectAll()
		end
	end
	local function disconnect()
		if not pluginUnloading then
			Config.disconnectAll("Disconnected")
			recordPanelState("user")
		end
	end
	ui.actions.connect.Triggered:Connect(connect)
	ui.actions.disconnect.Triggered:Connect(disconnect)
	if Config.startedInPlayMode then return end

	-- CreateDockWidgetPluginGuiAsync yields. The sockets and request handlers
	-- must already be running, including when a review comes in immediately.
	ui.mount()
	if pluginUnloading then return end

	function Config.applyWidgetSettings(reconnectIfRequested)
		local rawHost = string.gsub(ui.hostBox.Text or "", "^%s*(.-)%s*$", "%1")
		local typedHost = if rawHost == "" then context.defaultHost else rawHost
		local nextHost = SettingsModule.normalizeLoopbackHost(typedHost)
		if nextHost == nil then
			bridgeLog("warn", "bridge host must be loopback (127.0.0.1 or ::1)")
			ui.hostBox.Text = host
			return false
		end

		local parsedPorts = SettingsModule.parsePortsCsv(ui.portsBox.Text or "")
		if parsedPorts == nil then
			bridgeLog("warn", "ports must be exactly 2 unique comma-separated integers from 1 through 65535")
			ui.portsBox.Text = table.concat(ports, ",")
			return false
		end

		host = nextHost
		ports = parsedPorts
		if not SettingsModule.saveHostPorts(plugin, context.settingsPrefix, host, ports) then
			bridgeLog("warn", "refused to save a non-loopback bridge host")
			ui.hostBox.Text = host
			return false
		end

		Config.resetChannels()
		updateStatusText()
		if reconnectIfRequested ~= false and Config.bridgeConnectRequested then
			Config.connectAll()
		end
		return true
	end

	ui.hostBox.Text = host
	ui.portsBox.Text = table.concat(ports, ",")
	applyRuntimeSettingsToUi()
	updateStatusText()

	ui.panelConnectButton.MouseButton1Click:Connect(connect)
	ui.panelDisconnectButton.MouseButton1Click:Connect(disconnect)
	ui.actions.lock.Triggered:Connect(function()
		if not pluginUnloading then
			local details = context.inspectSessionLock()
			if not details.teamCreate then
				ui.notify(
					"session-info",
					"This place is not in Team Create",
					"Only this Studio's Renium works on it.",
					nil,
					nil,
					false
				)
			elseif details.held then
				ui.notify(
					"session-info",
					"This Studio runs Live Sync for the place",
					"Collaborators' Reniums stay connected and see the edits through Team Create.",
					nil,
					nil,
					false
				)
			elseif details.holder and details.holder.program then
				ui.notify(
					"session-info",
					"A collaborator syncs the place with " .. details.holder.program,
					context.sessionPersonText(details.holder)
						.. ". Live Sync can start here once they disconnect; everything else works.",
					nil,
					nil,
					false
				)
			elseif details.holder then
				ui.notify(
					"session-info",
					"A collaborator runs Live Sync for the place",
					context.sessionPersonText(details.holder)
						.. ". This Studio stays connected; rbx lon --take-over moves Live Sync here.",
					nil,
					nil,
					false
				)
			else
				ui.notify(
					"session-info",
					"Nobody runs Live Sync for the place",
					"rbx lon starts it from this Studio's project.",
					nil,
					nil,
					false
				)
			end
			ui.showWidget()
		end
	end)

	for setting, buttons in pairs(ui.settingOptionButtons) do
		for rawValue, optionButton in pairs(buttons) do
			optionButton.MouseButton1Click:Connect(function()
				if pluginUnloading then
					return
				end
				local value: any = if rawValue == "true" then true elseif rawValue == "false" then false else rawValue
				Config.setBridgeSetting(setting, value)
			end)
		end
	end

	for setting, toggle in pairs(ui.settingToggles) do
		toggle.button.MouseButton1Click:Connect(function()
			if pluginUnloading then
				return
			end
			Config.setBridgeSetting(setting, not toggle.get())
		end)
	end

	for setting, input in pairs(ui.settingInputs) do
		input.FocusLost:Connect(function()
			if pluginUnloading then
				return
			end
			local normalized = Config.setBridgeSetting(setting, input.Text)
			if normalized == nil then
				applyRuntimeSettingsToUi()
			end
		end)
	end

	for value, optionButton in pairs(ui.conflictOptionButtons) do
		optionButton.MouseButton1Click:Connect(function()
			if pluginUnloading then
				return
			end
			Config.studioChanges.setConflictResolution(value)
			SettingsModule.saveConflictResolution(plugin, context.settingsPrefix, value)
			ui.setConflictResolutionActive(value)
		end)
	end
	ui.setConflictResolutionActive(SettingsModule.loadConflictResolution(plugin, context.settingsPrefix, nil))
end

return BridgeConnection
