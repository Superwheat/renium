-- What the plugin keeps, leaves out and answers between its modules: edits of a
-- published place that wait over a restart, what no pull takes, the state a
-- program asks for, and the notice of edits while none is connected.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau"), "\r\n", "\n")
local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end

-- Edits that wait for a program are kept for a published place, over a restart
-- of Studio too. What another Studio wrote meanwhile stays.
do
	local kept, ids = {}, 0
	local plugin = { GetSetting = function(_, name) return kept[name] end, SetSetting = function(_, name, value) kept[name] = value end }
	local function studio(runtimeId, gameId, placeId)
		local config = { bridgeRuntimeId = runtimeId }
		luau.load(slice("\tlocal pendingStudioChangesSettingPrefix", "\tConfig.collisionGroups ="), { environment = {
			Config = config, plugin = plugin, SETTINGS_PREFIX = "renium.", game = { GameId = gameId, PlaceId = placeId },
			HttpService = { GenerateGUID = function() ids += 1 return tostring(ids) end },
		} })()
		return config
	end
	local first = studio("one", 5, 7)
	equal(first.loadPendingStudioChanges(), nil, "nothing waits at first")
	local epoch = first.savePendingStudioChanges({ "Workspace", "Lighting" }, nil)
	local later = studio("two", 5, 7)
	local found = later.loadPendingStudioChanges()
	equal(`{found.epoch == epoch} {found.runtimeId} {table.concat(found.services, " ")}`, "true one Workspace Lighting", "what waits after a restart")
	equal(studio("two", 5, 8).loadPendingStudioChanges(), nil, "another place of the game")
	equal(later.savePendingStudioChanges({ "Players" }, "unknown"), nil, "somebody who knows of no newer state")
	equal(table.concat(later.loadPendingStudioChanges().services, " "), "Workspace Lighting", "what stands there after it")
	local newer = later.savePendingStudioChanges({ "Players" }, epoch)
	assert(newer ~= nil and newer ~= epoch, "each state has a name of its own")
	equal(first.savePendingStudioChanges({}, epoch), nil, "the end of an older state")
	equal(table.concat(first.loadPendingStudioChanges().services, " "), "Players", "the newer one stays")
	later.savePendingStudioChanges({}, newer)
	equal(next(kept), nil, "nothing is kept once all of it is synced")
	-- A file has no identity of its own: its edits are not kept for another one.
	local file = studio("three", 0, 0)
	equal(file.savePendingStudioChanges({ "Workspace" }, nil), nil, "a local file")
	equal(next(kept), nil, "nothing is kept for it")
	kept["renium.pendingStudioChanges:5:7"] = { version = 1, services = {} }
	equal(first.loadPendingStudioChanges(), nil, "what an old version kept")
	equal(next(kept), nil, "it is cleared")
end

-- No pull takes players, the lock of a shared place and what Studio never saves.
do
	local function thing(className, name, parent)
		local made = { ClassName = className, Name = name, Parent = parent, children = {} }
		function made.IsA(_, class) return class == className end
		function made.GetChildren() return made.children end
		function made.FindFirstAncestorWhichIsA(_, class)
			local above = made.Parent
			while above and above.ClassName ~= class do above = above.Parent end
			return above
		end
		if parent then table.insert(parent.children, made) end
		return made
	end
	local config = {}
	local excluded, included = luau.load(slice("local NEVER_SERIALIZED_CLASSES = {", "function BridgePluginRuntime.withSuppression(")
		.. slice("\tlocal function excludedExportRoots(", "\tConfig.profileStep =") .. "return excludedExportRoots, includeExportInstance", { environment = {
		Config = config,
		sessionLock = { isLockInstance = function(one) return one.Name == "Lock" end, holdsLock = function(service) return service.Name == "ServerStorage" end },
	} })()
	local players, storage, shared = thing("Players", "Players"), thing("ServerStorage", "ServerStorage"), thing("ReplicatedStorage", "ReplicatedStorage")
	local somebody, setting = thing("Player", "Somebody", players), thing("Folder", "Setting", players)
	local theirs = thing("Folder", "Backpack", somebody)
	local lock, kit = thing("Folder", "Lock", storage), thing("Folder", "Kit", storage)
	local roots = excluded("Players", players)
	assert(#roots == 1 and roots[1] == somebody, "the players are left out")
	roots = excluded("ServerStorage", storage)
	assert(#roots == 1 and roots[1] == lock, "the lock is left out")
	thing("Folder", "Lock", shared)
	equal(#excluded("ReplicatedStorage", shared), 0, "a folder of that name elsewhere")
	local function takes(service, one) return included(service, one) end
	assert(not takes("Players", somebody) and not takes("Players", theirs) and takes("Players", setting), "what stands below Players")
	assert(not takes("ServerStorage", lock) and takes("ServerStorage", kit), "what stands below ServerStorage")
	assert(not takes("ReplicatedStorage", thing("Status", "Status", shared)) and takes("ReplicatedStorage", thing("Folder", "Status", shared)), "what Studio never saves")
	equal(config.exportInclusionUnder("Players", players), nil, "players are looked at one by one")
	equal(config.exportInclusionUnder("ServerStorage", storage), nil, "a service with the lock too")
	local all = config.exportInclusionUnder("ReplicatedStorage", shared)
	assert(all(kit, "Folder") and not all(kit, "Status"), "elsewhere the class tells it")
end

-- The state a program asks for: with Live Sync's claim on a shared place, and
-- with what waits for an editor.
do
	local calls, holder, settings = {}, { teamCreate = true, held = false, holder = "Ann" }, { twoWaySync = true }
	local stats, asked, status = {}, nil, 0
	local news = false
	local config = {
		bridgeRuntimeId = "here", bridgeRole = "edit", bridgeMethodHandlers = {}, newsForEditor = 4,
		updateStatusText = function() status += 1 end,
		recordSyncCompletion = function() table.insert(calls, "synced") end,
		getBridgeSettings = function() return settings end,
		ackPendingBridgeSettingChanges = function(seq) table.insert(calls, `ack {seq}`) end,
		getPendingBridgeSettingChanges = function() return { twoWaySync = false }, 9, 1 end,
		studioChanges = { getState = function(params, lease)
			asked = params
			asked.lease = lease
			return { ok = true, seq = 3, pushProofMatches = true, snapshotSeq = 2, pendingEpoch = "epoch", waitCancelled = params.cancelled, dirtyServices = { "Workspace" } }
		end },
	}
	local function lockCall(name) return function(...) table.insert(calls, `{name} {table.concat({ ... } :: any, " ", 1, 0)}`) end end
	luau.load(slice("\tConfig.bridgeMethodHandlers.getStudioChangeState = ", "\tConfig.bridgeMethodHandlers.getConsoleOutput ="), { environment = {
		Config = config, editorSyncStats = stats,
		sessionLock = {
			holdLiveSync = function(takeOver, shares)
				table.insert(calls, `hold {takeOver} {shares}`)
				holder.held = holder.held or takeOver
				return holder
			end,
			keepLiveSync = lockCall("keep"), releaseLiveSync = lockCall("release"),
			liveSyncNews = function() return news end, liveSync = function() return holder end,
		},
		ui = { dismissNotification = function(name) table.insert(calls, `dismiss {name}`) end },
		settleEditorActions = function(acked, failed, runtimeId) table.insert(calls, `settle {acked} {failed} {runtimeId}`) end,
		editorActions = { "open" },
		editorSync = { operationState = function() return "idle" end, serializedCopies = function(copies) return #copies end },
		getClassPropertySchema = function(className) return if className == "Part" then { "Size" } else nil end,
		RuntimeApi = { isPlayModeRunning = function() return true end },
	} })()
	local function ask(params)
		table.clear(calls)
		return config.bridgeMethodHandlers.getStudioChangeState(params, 1, "lease"), table.concat(calls, ", ")
	end
	-- Somebody else has Live Sync of the place: that alone is the answer.
	asked = nil
	local answer, told = ask({ liveSyncLock = "acquire" })
	assert(answer.ok and answer.liveSyncLock == holder and answer.changes == nil and asked == nil, "a claim somebody else has")
	equal(told, "hold false false, dismiss live-sync-moved", "what it did")
	answer, told = ask({ liveSyncLock = "takeOver", sharesWithRojo = true, runtimeId = "here", ackRuntimeSettingsSeq = 8, ackEditorActions = "a", failedEditorActions = "f" })
	equal(told, "hold true true, dismiss live-sync-moved, ack 8, settle a f here", "a claim taken over")
	equal(`{answer.seq} {answer.liveSyncLock.held} {answer.operation} {answer.twoWaySyncEnabled} {asked.lease}`, "3 true idle true lease", "the state then")
	equal(`{answer.runtimeSettingChanges.twoWaySync} {answer.runtimeSettingsSeq} {answer.runtimeSettingChangeCount} {answer.editorActions[1]} {answer.editorActionCount}`, "false 9 1 open 1", "what waits for an editor")
	equal(select(2, ask({ liveSyncLock = "keep", runtimeId = "elsewhere" })), "keep , settle nil nil elsewhere", "a claim that is kept")
	equal(select(2, ask({ liveSyncLock = "release" })), "release , settle nil nil nil", "a claim given up")
	local before = status
	answer, told = ask({ liveSyncStatus = { running = false } })
	assert(told:find("release", 1, true) and stats.liveSync.running == false and status == before + 1, "Live Sync that stopped")
	equal(answer.liveSyncLock, nil, "no word of the claim where nobody asked")
	news = true
	equal(ask({ liveSyncStatus = { running = true } }).liveSyncLock, holder, "a claim that moved meanwhile")
	news = false
	-- A wait that ended has told the news; one that was cancelled has not.
	config.newsForEditorTold = nil
	ask({ waitSeconds = 5, cancelled = true })
	equal(config.newsForEditorTold, nil, "after a wait that was cancelled")
	ask({ waitSeconds = 5 })
	equal(config.newsForEditorTold, 4, "after a wait")
	answer = ask({ compact = true, copies = { "one", "two" }, propertySchemaClasses = { "Part", "Odd" }, nativeTerrainRelay = true })
	equal(`{#answer.editorActions} {answer.editorActionCount} {answer.copies} {answer.propertySchemaByClass.Part[1]} {next(answer.propertySchemaByClass.Odd)} {answer.nativeTerrainPaused}`, "0 1 2 Size nil true", "what else was asked for")
	assert(select(2, ask({ recordSyncCompletion = true })):find("synced", 1, true), "a pull that finds all as it left it")
	-- Two-way sync is off: no edits are told and none are tracked, but a push has its guards.
	settings.twoWaySync = false
	answer = ask({ liveSyncLock = "keep" })
	equal(`{answer.twoWaySyncEnabled} {#answer.dirtyServices} {answer.tracking} {answer.seq} {answer.snapshotSeq} {answer.pendingEpoch} {answer.operation} {answer.liveSyncLock == holder}`,
		"false 0 false 3 2 epoch idle true", "the state without two-way sync")
	equal(`{asked.start} {asked.compact}`, "false true", "what is tracked for it")
	ask({ trackingGuardId = "push" })
	equal(asked.start, nil, "a push tracks")
end

-- Terrain is read once for a push that ends, and again after it.
do
	local reads, workspace = 0, {}
	local content, last = { Workspace = 1 }, {}
	local config = { terrainProof = { capture = function() reads += 1 return `proof {reads}` end } }
	local ending = luau.load(slice("\tConfig.invalidateTerrainExport = ", "\tlocal function markStructureChanged(") .. "return function(value) endingTerrain = value end", { environment = {
		Config = config, nativeContentGenerationByService = content, nativeLastChangeByService = last, workspace = workspace,
	} })()
	equal(`{config.captureTerrainProof()} {config.captureTerrainProof()}`, "proof 1 proof 2", "outside a push")
	ending({})
	equal(`{config.captureTerrainProof()} {config.captureTerrainProof()}`, "proof 3 proof 3", "while one ends")
	ending({ digest = "known" })
	equal(config.captureTerrainProof(), "known", "one that took it before")
	ending(nil)
	equal(config.captureTerrainProof(), "proof 4", "after it")
	config.invalidateTerrainExport()
	equal(`{content.Workspace} {last.Workspace}`, "2 SmoothGrid", "a change of the terrain is one of Workspace")
end

-- Edits that no program hears of: a notice says how many, until one connects.
do
	local changed, later, status = nil, {}, 0
	local settings, connected, pending = {}, false, 1
	local notes = {}
	luau.load(slice("\tlocal studioChangeStatusUpdatePending = false", "\nend\n\nreturn BridgePluginRuntime"), { environment = {
		Config = {
			studioChanges = { onChanged = function(call) changed = call end, pendingChangeCount = function() return pending end },
			updateStatusText = function() status += 1 end, getBridgeSettings = function() return settings end,
			hasOpenChannel = function() return connected end, connectAll = "connect",
		},
		ui = {
			notify = function(name, title, detail, button, action) table.insert(notes, `{name}: {title}. {detail} {button} {action}`) end,
			dismissNotification = function(name) table.insert(notes, `no {name}`) end,
		},
		task = { defer = function(call) table.insert(later, call) end }, tonumber = tonumber,
	} })()
	local function told()
		table.clear(notes)
		changed()
		changed()
		equal(#later, 1, "a burst is told once")
		table.remove(later)()
		return table.concat(notes, ", ")
	end
	equal(told(), "disconnected-dirty: Studio changes are waiting. One edit is waiting to sync. Connect connect", "one edit")
	pending = 5
	equal(told(), "disconnected-dirty: Studio changes are waiting. 5 edits are waiting to sync. Connect connect", "some")
	pending = 6
	equal(told(), "disconnected-dirty: Studio changes are waiting. 6 edits are waiting, above the review threshold of 5. Connect connect", "many")
	settings.changesThreshold = 10
	assert(told():find("6 edits are waiting to sync.", 1, true), "a threshold of one's own")
	equal(status, 4, "the status follows")
	pending = 0
	equal(told(), "no disconnected-dirty", "none is left")
	pending, connected = 3, true
	equal(told(), "no disconnected-dirty", "a program hears of them")
	connected, settings.notifications = false, false
	equal(told(), "no disconnected-dirty", "notices are off")
end

source = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), "\r\n", "\n")

-- What a detached chunk has come to, and which ones run where there is none of
-- that name.
do
	local clock, runners, dropped = 10, {}, {}
	local api = {}
	luau.load(slice("\tlocal function detachedRunnerNames()", "\tlocal function currentRunStateText()"), { environment = {
		api = api, detachedRunners = runners, dropDetachedRunner = function(name) table.insert(dropped, name) runners[name] = nil end, os = { clock = function() return clock end },
	} })()
	local function runner(collect) return { collect = { Invoke = collect }, startedAt = 8.5, path = "Chunk", context = "server" } end
	equal(api.collectLuauRunner({ name = "farm" }).error, 'No detached runner named "farm" is running here', "none at all")
	runners.zoo = runner(function() return { done = false, output = { "one" }, state = { coins = 3 } } end)
	runners.ant = runner(function() return { done = true, error = "it broke" } end)
	equal(api.collectLuauRunner({ name = "farm" }).error, 'No detached runner named "farm"; running: ant, zoo', "others")
	local found = api.collectLuauRunner({ name = "zoo" })
	equal(`{found.ok} {found.done} {found.status} {found.output[1]} {found.state.coins} {found.elapsedSeconds} {found.path} {found.context} {found.stopped} {#found.results}`,
		"true false nil one 3 1.5 Chunk server false 0", "one that runs")
	equal(#dropped, 0, "it goes on")
	found = api.collectLuauRunner({ name = "ant", stop = true })
	equal(`{found.ok} {found.status} {found.error} {found.stopped} {table.concat(dropped)}`, "true error it broke true ant", "one that failed, taken away")
	runners.odd = runner(function() error("gone", 0) end)
	equal(api.collectLuauRunner({ name = "odd" }).error, 'Could not read runner "odd": gone', "one that cannot be read")
	runners.none = runner(function() return nil end)
	equal(api.collectLuauRunner({ name = "none" }).error, 'Runner "none" returned no state', "one that says nothing")
	runners.fine = runner(function() return { done = true, results = { 4 } } end)
	found = api.collectLuauRunner({ name = "fine" })
	equal(`{found.status} {found.results[1]}`, "ok 4", "one that is done")
end

-- A chunk for a player waits until the server has run what was sent before it,
-- and no longer than two seconds.
do
	local clock, seen, frames = 0, 0, 0
	local api = {}
	local environment
	environment = {
		api = api, SERVER_CHUNKS = "Chunks", serverChunks = 0, os = { clock = function() return clock end },
		TestService = { GetAttribute = function(_, name) return if name == "Chunks" and seen > 0 then seen else nil end },
		task = { wait = function()
			clock += 0.1
			frames += 1
			if frames == 3 then seen = 2 end
		end },
	}
	luau.load(slice("\tfunction api.awaitServer(", "\tfunction api.executeLuau("), { environment = environment })()
	api.awaitServer(0)
	equal(frames, 0, "nothing was sent before it")
	api.awaitServer(2)
	equal(frames, 3, "until the server is that far")
	api.awaitServer(2)
	equal(frames, 3, "once for each")
	api.awaitServer(5)
	assert(clock > 2.2 and clock < 2.5, `a server that stands still: {clock}`)
end

-- How Studio stands: in Edit or in a test, with whom, and how it draws.
do
	local isEdit, players = true, {}
	local api = {}
	luau.load(slice("\tfunction api.studioState()", "\tfunction api.requestCancellation()"), { environment = {
		api = api,
		playStatus = function(action) assert(action == "status") return { running = not isEdit, starting = false, launchNonce = "nonce" } end,
		RunService = { IsRunning = function() return not isEdit end, IsEdit = function() return isEdit end, IsClient = function() return true end, IsServer = function() return isEdit end },
		currentRunStateText = function() return "Stopped" end,
		game = { PlaceVersion = 12, GetService = function(_, name) assert(name == "Players") return { GetChildren = function() return players end } end },
		runtimeContext = { renderQuality = { told = function() return "level 21" end }, changedAt = function() return 99 end },
	} })()
	local state = api.studioState()
	equal(`{state.ok} {state.running} {state.isEdit} {state.isClient} {state.isServer} {state.runState} {state.playRunning} {state.playStarting} {state.launchNonce} {state.placeVersion} {state.changedAt}`,
		"true false true true true Stopped false false nonce 12 99", "in Edit")
	equal(`{state.teamCreate} {state.graphics}`, "false level 21", "alone")
	players = { "somebody" }
	equal(api.studioState().teamCreate, true, "people in a shared place")
	isEdit = false
	state = api.studioState()
	equal(`{state.teamCreate} {state.graphics} {state.playRunning}`, "false nil true", "in a test")
end
