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

-- Which of Studio's sides the plugin runs on, and a name of its own for each start.
do
	local code = slice("\tlocal Config = {}\n", "\tConfig.editorReviewUploads = {}") .. "return Config"
	local function started(edit, client, id)
		return luau.load(code, { environment = {
			RunService = { IsEdit = function() return edit end, IsClient = function() return client end },
			HttpService = { GenerateGUID = function() return id end },
		} })()
	end
	for _, case in { { true, true, "edit" }, { true, false, "edit" }, { false, true, "play-client" }, { false, false, "play-server" } } do
		local config = started(case[1], case[2], "name")
		equal(config.bridgeRole, case[3], "the side")
		equal(config.startedInPlayMode, not case[1], "whether it is a test")
		equal(config.isPlayModeActiveForBridge(), not case[1], "whether it is a test now")
		equal(config.bridgeRuntimeId, "name", "its name")
	end
	for _, id in { "", false } do
		local ok, problem = pcall(started, true, true, id)
		assert(not ok and string.find(tostring(problem), "could not create a bridge runtime identity", 1, true), problem)
	end
end

-- What a pull saves of a service itself: each value that can be read and saved.
do
	local held = { ClassName = "Lighting", Brightness = 2, Ambient = "red", Handle = "handle", CurrentCamera = "camera" }
	local read = luau.load("local Config = {}\n" .. slice("\tfunction Config.readEditorBinaryRootProperties(", "\tlocal function enumDatabaseName(") .. "return Config.readEditorBinaryRootProperties", { environment = {
		game = { GetService = function() return held end },
		getClassPropertySchema = function() return { { "Brightness" }, { "Ambient" }, { "Handle" }, { "Secret" }, { "CollisionGroupData" } } end,
		tryRead = function(service, name) return service[name] ~= nil, service[name] or "no right to read" end,
		serializeValue = function(value) return if value == "handle" then nil else `<{value}>` end,
		CollisionGroupsModule = { read = function() return "groups" end, encode = function(groups) return `encoded {groups}` end },
	} })()
	local function told(service)
		local rows = {}
		for name, value in read(service, {}) do table.insert(rows, `{name}={value}`) end
		table.sort(rows)
		return table.concat(rows, " ")
	end
	equal(told("Lighting"), "Ambient=<red> Brightness=<2>", "the values of a service")
	equal(told("Workspace"), "Ambient=<red> Brightness=<2> CollisionGroupData=encoded groups CurrentCamera=<camera>", "those of the world")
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
	equal(config.includeExportInstance, included, "who else asks for it")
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
	local statue = thing("Player", "Statue", shared)
	assert(takes("ReplicatedStorage", statue) and #excluded("ReplicatedStorage", shared) == 0, "a player that is none of those who play")
	equal(config.exportInclusionUnder("Players", players), nil, "players are looked at one by one")
	equal(config.exportInclusionUnder("ServerStorage", storage), nil, "a service with the lock too")
	local all = config.exportInclusionUnder("ReplicatedStorage", shared)
	assert(all(kit, "Folder") and not all(kit, "Status"), "elsewhere the class tells it")
end

-- Which of Studio's three programs this is.
for role, runs in { edit = { true, false }, ["play-client"] = { false, true }, ["play-server"] = { false, false } } do
	local config = {}
	luau.load(slice("\tfunction Config.isPlayModeActiveForBridge()", "\tConfig.editorReviewUploads = {}"), { environment = {
		Config = config, RunService = { IsEdit = function() return runs[1] end, IsClient = function() return runs[2] end },
	} })()
	equal(`{config.bridgeRole} {config.startedInPlayMode}`, `{role} {role ~= "edit"}`, "where it runs")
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

-- An answer as it goes over the line: as JSON, and a piece of a file raw behind
-- one line that says which piece it is.
do
	local serde = require("@lune/serde")
	local HttpService = { JSONEncode = function(_, value)
		if value.result == "odd" then error("no") end
		return serde.encode("json", value)
	end }
	local transport = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeTransport.module.luau"), { environment = { game = { GetService = function() return HttpService end } } })()
	local sent
	local client = { Send = function(_, text) sent = text end }
	local function answer(method, result, ms)
		sent = nil
		local ok, err = transport.sendSuccessResponse(3, client, 7, method, result, ms or 1.5)
		return sent or `{ok} {err}`
	end
	local function piece(more)
		local made = { chunk = "a\0b\n", start = 5, nextStart = 9, total = 20 }
		for name, value in more or {} do made[name] = value end
		return made
	end
	local plain = serde.decode("json", answer("getBridgeInfo", { name = "Arena" }))
	equal(`{plain.id} {plain.ok} {plain.result.name} {plain.channel} {plain.timings.serverMs}`, "7 true Arena 3 1.5", "an answer")
	equal(answer("getBridgeInfo", "odd"), "false Failed to encode bridge response", "one that is no JSON")
	equal(answer("readPicture", piece()), "RBS2 7 5 9 20 1.500 0.000 0\na\0b\n", "a piece")
	equal(answer("readPicture", piece({ serializationComplete = true, pluginEncodeMs = 2, payloadHash = "abc", payloadCacheHit = true })),
		"RBS3 7 5 9 20 1.500 2.000 1 1 abc\na\0b\n", "a piece with the hash of the whole")
	equal(answer("readPicture", piece({ compression = "zstd", uncompressedBytes = 99 })), "RBS4 7 5 9 20 1.500 0.000 0 0 - zstd 99\na\0b\n", "a packed one")
	local head, body = answer("packModel", piece({ nativeProfile = { ms = 4 } })):match("^RBS5 ([^\n]+)\n(.*)$")
	local told = serde.decode("json", head)
	equal(`{told.id} {told.nativeProfile.ms} {told.nextStart} {told.chunk} {body}`, "7 4 9 nil a\0b\n", "one with the times of its making")
	assert(answer("other", piece({ chunk = "x" })):sub(1, 1) == "{", "another method answers in JSON")
	assert(answer("readPicture", { chunk = "x", nextStart = 1 }):sub(1, 1) == "{", "an answer without a total is no piece")
	local large = string.rep("x", 8 * 1024 * 1024 + 1)
	equal(answer("readPicture", piece({ chunk = large })), "false Bridge chunk exceeds safe size limit (8388609 bytes; maximum is 8388608)", "a piece that is too large")
	client.Send = function() error("closed", 0) end
	equal(answer("readPicture", piece()), "false closed", "a line that is gone")
end

source = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau"), "\r\n", "\n")

-- What a push writes counts as no edit until it has ended, and a command that
-- is broken off gives back all that it holds.
do
	local calls, later = {}, {}
	local function call(name, answer) return function(...) table.insert(calls, `{name} {table.concat({ tostring((...)) }, "")}`) return answer end end
	local config = {
		studioChanges = { beginSuppress = function(_, params) table.insert(calls, `begin {params.services[1]}`) end, endSuppress = "end", cancelWait = call("wait") },
		editorTransactionUploads = { cancelLease = call("uploads", 2) }, creatorApi = { cancelRequestLease = call("jobs", 1) }, view = { release = call("cameras", 3) },
		afterBridgeExclusiveIdle = function(run) table.insert(calls, "idle") run() end,
		cancelBridgeRequestLease = call("bridge", { active = false, queued = 4 }), bridgeMethodHandlers = {},
	}
	local expectations = {}
	local begin, finish = luau.load(slice("\tlocal function beginEditorTransactionExpectation(", "\tlocal networkSimulation =")
		.. slice("\tlocal function cancelRequestLeaseResources(", "\tConfig.bridgeMethodHandlers.setUpdateStatus =")
		.. "return beginEditorTransactionExpectation, finishEditorTransactionExpectation", { environment = {
		Config = config, transactionExpectations = expectations, task = { defer = function(what) table.insert(later, what) end },
		leases = { cancel = call("lease", true) },
		editorSync = { cancelRequestLease = call("edits"), finishRequestLeaseCancellation = function() return { transactionIds = { "push" } } end },
	} })()
	begin("push", { services = { "Workspace" } })
	finish("other")
	assert(expectations.push and #later == 0, "the end of another one")
	finish("push")
	assert(expectations.push == nil and #later == 1 and later[1] == "end", "its end")
	finish("push")
	equal(#later, 1, "it ends once")
	begin("push", { services = { "Lighting" } })
	table.clear(calls)
	local answer = config.bridgeMethodHandlers.cancelRequestLease({ leaseId = "command" })
	equal(`{answer.ok} {answer.active} {answer.queued} {answer.uploads} {answer.creatorJobs} {answer.cameras}`, "true true 4 2 1 3", "what was given back")
	equal(table.concat(calls, ", "), "bridge command, wait command, lease command, edits command, uploads command, jobs command, cameras command, idle", "all that it held")
	equal(next(expectations), nil, "its push")
	for _, odd in { 5, "", string.rep("x", 129) } do
		local ok, err = pcall(config.bridgeMethodHandlers.cancelRequestLease, { leaseId = odd })
		assert(not ok and tostring(err):find("Invalid request lease id", 1, true), "a name that is none")
	end
end

-- A sync that ended says when, and a place that changes says so.
do
	local stats, status, heard, told = {}, 0, {}, 0
	local function holder(name) return { ClassName = name, GetPropertyChangedSignal = function(_, property) return { Connect = function(_, callback) heard[`{name}.{property}`] = callback return {} end } end } end
	local players = holder("Players")
	local place = holder("DataModel")
	place.GetService = function(_, name) assert(name == "Players") return players end
	local config = {
		bridgeMethodHandlers = {}, updateStatusText = function() status += 1 end, notifyBridgeInfoChanged = function() told += 1 end,
		watchdog = { wrapCallback = function(_, callback) return callback end },
	}
	local connections = {}
	luau.load(slice("\tfunction Config.recordSyncCompletion()", "\tlocal refreshMatchedSettingsIds") .. slice("\tConfig.bridgeMethodHandlers.recordSyncCompletion = ", "\tConfig.bridgeMethodHandlers.getEditorBinaryOverlayChunk =")
		.. slice("\tfor property, holder in {\n\t\tName = game", "\tpause()\n\tConnectionModule.create("), { environment = {
		Config = config, editorSyncStats = stats, os = { time = function() return 1234 end }, lifetimeConnections = connections, game = place, workspace = holder("Workspace"),
	} })()
	assert(config.bridgeMethodHandlers.recordSyncCompletion().ok and stats.lastAtUnix == 1234 and stats.lastOk == true and status == 1, "the time of the sync")
	equal(#connections, 6, "what is watched")
	for _, name in { "DataModel.Name", "DataModel.PlaceId", "DataModel.GameId", "Workspace.StreamingEnabled", "Players.MaxPlayers", "Players.CharacterAutoLoads" } do
		local before = told
		heard[name]()
		equal(told, before + 1, name)
	end
end

-- The graphics level a test borrows is marked on Studio's own settings, so that
-- it is given back whoever ends it. And what a player sees comes with who they
-- are, where that is asked for.
do
	local marks, given = { ReniumLentLevel = true }, nil
	local isEdit, testing = true, false
	local service = { GetAttribute = function(_, name) return marks[name] end, SetAttribute = function(_, name, value) marks[name] = value end }
	local function load()
		luau.load("local api = api\n" .. slice("\tlocal renderSettings = ", "\tlocal BridgePerformance =") .. "RuntimeApi = api", { environment = {
			RunService = { IsEdit = function() return isEdit end, IsClient = function() return true end, RenderStepped = "before", PreAnimation = "after" },
			settings = function() return { GetService = function(_, name) assert(name == "RenderSettings") return service end } end, UserSettings = function() return { GetService = function(_, name) return name end } end,
			Enum = { QualityLevel = { GetEnumItems = function() return { "one", "two" } end } }, api = { isInTest = function() return testing end },
			requireChildModule = function(name) assert(name == "BridgeRenderQuality") return { create = function(...) given = { ... } return {} end } end,
		} })()
		return given[1](), given[2](), given[3], given[4], given[5]
	end
	local render, user, levels, frames, mark = load()
	assert(render == service, "what sets the level in Edit")
	equal(`{user} {#levels} {frames}`, "UserGameSettings 2 nil", "what sets it in a test")
	equal(marks.ReniumLentLevel, nil, "a mark that was left behind")
	mark.write(7)
	equal(`{marks.ReniumLentLevel} {mark.read()} {mark.inTest()}`, "7 7 false", "a level that is lent")
	testing, isEdit = true, false
	_, _, _, frames, mark = load()
	equal(`{frames.before} {frames.after} {mark.inTest()} {mark.read()}`, "before after true 7", "in a test")

	local config = { bridgeMethodHandlers = {} }
	local followed = 0
	luau.load(slice("\t\tConfig.bridgeMethodHandlers.getGuiInventory = function(p)", "\t\tfor _, method in { \"executeLuau\""), { environment = {
		Config = config, RuntimeApi = { getGuiInventory = function(p) return { items = p.items } end }, ownPlayer = { line = function() return "Ann, 100 health" end }, followScreen = function() followed += 1 end,
	} })()
	local listing = config.bridgeMethodHandlers.getGuiInventory({ items = 3, include = { "player" } })
	equal(`{listing.items} {listing.player} {followed}`, "3 Ann, 100 health 1", "a screen with its player")
	listing = config.bridgeMethodHandlers.getGuiInventory({ items = 3 })
	equal(`{listing.items} {listing.player} {followed}`, "3 nil 1", "the screen alone")
end

-- What happens in a Play is told at once while it is new, and rarely once it
-- comes again and again. What was told is not told twice.
do
	local later, flushed, told = {}, 0, {}
	local news = require("./bridge-news")({ delay = function(_, call) table.insert(later, call) end }).create()
	function news.flush()
		flushed += 1
		news.hand(function(list)
			for _, one in list do table.insert(told, `{one.kind} {one.message} x{one.count}`) end
			return true
		end)
	end
	local function happens(kind, message, times)
		for _ = 1, times do
			news.add(kind, { message = message })
			for _, call in table.clone(later) do call() end
			table.clear(later)
		end
	end
	news.add("player", { message = "Ann died" })
	news.add("error", { message = "Shop:3: no coins" })
	equal(#later, 1, "a burst is told at once, and together")
	later[1]()
	table.clear(later)
	table.sort(told)
	equal(table.concat(told, ", "), "error Shop:3: no coins x1, player Ann died x1", "what was told")
	table.clear(told)
	happens("error", "Shop:3: no coins", 98)
	equal(`{flushed} {told[#told]}`, "10 error Shop:3: no coins x10", "one that comes again and again")
	happens("error", "Shop:3: no coins", 1)
	equal(`{flushed} {told[#told]}`, "11 error Shop:3: no coins x100", "with how often it came")
	local held = {}
	news.hand(function(list) held = list return true end)
	equal(#held, 0, "nothing is told twice")
	news.add("sound", { message = "Bell is silent" })
	news.hand(function() return false end)
	news.hand(function(list) held = list return true end)
	equal(`{#held} {held[1].message}`, "1 Bell is silent", "what did not arrive is told again")
end

-- What a measurement asks the place for: whose script it is, how much memory
-- the scripts hold, how far the players are and what is drawn.
do
	local function context(role, run, people, own)
		local services = { Players = { LocalPlayer = own, GetPlayers = function() return people end }, ScriptProfilerService = "scripts", HeapProfilerService = "heap", MicroProfilerService = "micro", Stats = "stats" }
		local given
		luau.load(slice("\tlocal performance = BridgePerformance.create({", "\tfunction Config.applyBridgeRuntimeSettings("), { environment = {
			BridgePerformance = { create = function(context) given = context return {} end }, BridgePace = {}, BRIDGE_VERSION = "1", studioVersion = "2",
			RunService = "run", Config = { bridgeRole = role, bridgeRuntimeId = "here" }, gcinfo = function() return 50 end,
			Enum = { DeveloperMemoryTag = { GetEnumItems = function() return {} end } }, task = require("@lune/task"), os = os,
			requireChildModule = function() return { create = function(service) return service() end } end,
			RuntimeApi = { executeLuau = run }, renderQuality = { handle = function() return { settings = { edit = 21, play = 0 } } end },
			HttpService = { JSONDecode = function(_, text) return `read {text}` end, GenerateGUID = function(_, braces) return `id {braces}` end },
			workspace = { CurrentCamera = { ViewportSize = { X = 800, Y = 600 } }, GetServerTimeNow = function() return 77 end },
			game = { GetService = function(_, name) return services[name] end, FindFirstChild = function(_, name) return if name == "CoreGui" or name == "CorePackages" or name == "Workspace" then {} else nil end },
		} })()
		return given
	end
	local function player(name, ping) return { Name = name, GetNetworkPing = function() return ping end } end
	local asked
	local edit = context("edit", function() error("Edit has no runner") end, {})
	equal(`{edit.isGame("Workspace.Shop.Main:3")} {edit.isGame("CoreGui.Menu")} {edit.isGame("CorePackages.One")} {edit.isGame("user_Plugin.rbxm.Main")}`, "true false false false", "whose script it is")
	equal(`{edit.scriptMemoryKb()} {edit.viewport()} {edit.edit} {edit.client} {edit.trace}`, "50 800x600, quality 21 true false micro", "in Edit")
	equal(`{edit.heapProfiler()} {edit.scriptProfiler()} {edit.decode("x")} {edit.newId()} {edit.serverTime()}`, "heap scripts read x id false 77", "what it uses")
	local server = context("play-server", function(params) asked = params return { ok = true, results = { 90 } } end, { player("Ann", 0.0304), player("Bo", 0.1) })
	equal(`{server.scriptMemoryKb()} {asked.context} {asked.code} {server.viewport()}`, "90 plugin return gcinfo() 800x600", "on the server")
	local pings = server.pings()
	equal(`{pings.Ann} {pings.Bo}`, "30 100", "how far everybody is")
	local own = player("Ann", 0.02)
	local client = context("play-client", function(params) asked = params return { ok = false } end, { own, player("Bo", 0.1) }, own)
	equal(`{client.scriptMemoryKb()} {asked.context} {client.localPlayer() == own} {client.client}`, "nil client true true", "for a player")
	pings = client.pings()
	equal(`{pings.Ann} {pings.Bo}`, "20 nil", "a player knows only of itself")
end

-- What was read of a service holds until something in it changes: an instance
-- that comes, goes or moves, a name, a value, and whether it is saved at all.
do
	local structure, value, cleared, noted = nil, nil, {}, {}
	local function thing(className, parent) return { ClassName = className, Parent = parent, Archivable = true } end
	local place = {}
	local workspace, storage = thing("Workspace", place), thing("ServerStorage", place)
	place.GetService = function(_, name) return if name == "Workspace" then workspace else storage end
	local config = { studioChanges = {
		observeExports = function(onStructure, onValue) structure, value = onStructure, onValue return true end,
		trackedServiceRoot = function(one) return if one.tracked then workspace else nil end,
		noteExportChange = function(service, _, name) table.insert(noted, `{service} {name}`) end, invalidateExportCache = function(service) table.insert(cleared, service) end,
	} }
	local function load(started)
		config.startedInPlayMode = started
		return luau.load(slice("\tlocal nativeStructureGenerationByService:", "\tfunction Config.updateStatusText()")
			.. "return function() return `{hierarchyGeneration} {nativeStructureGenerationByService.Workspace} {nativeContentGenerationByService.Workspace} {nativeArchivableGenerationByService.Workspace or 0} {nativeLastChangeByService.Workspace}` end", { environment = {
			Config = config, ALLOWED_SERVICES = { Workspace = true, ServerStorage = true }, game = place, PropertySchemaModule = { makeExportPropertyFilter = function() return function(_, name) return name ~= "Odd" end end },
			includeExportInstance = function(_, one) return one.ClassName ~= "Player" end, typeof = function(one) return if type(one) == "table" then "Instance" else typeof(one) end,
		} })()
	end
	local told = load(false)
	local part = thing("Part", thing("Model", workspace))
	assert(structure("Workspace", part) == true and told() == "1 1 1 0 hierarchy", told())
	assert(structure("Workspace", thing("Player", workspace)) == false and told() == "2 1 1 0 hierarchy", `what no pull takes: {told()}`)
	value(part, "Size")
	equal(told(), "2 1 2 0 Size", "a value")
	value(part, "Odd")
	value(thing("Player", workspace), "Size")
	value(thing("Part", nil), "Size")
	value("no instance", "Size")
	equal(told(), "2 1 2 0 Size", "what is no value of a pull")
	value(part, "Name")
	equal(`{told()} {table.concat(cleared, " ")}`, "3 2 3 0 Name Workspace", "a name")
	value({ ClassName = "Part", tracked = true }, "Parent")
	equal(`{told()} {#cleared}`, "4 3 4 0 Parent 2", "one that moves")
	value(part, "Archivable")
	equal(told(), "4 3 4 1 Archivable", "one that is saved no longer")
	config.savedArchivable[part] = "writing"
	value(part, "Archivable")
	equal(told(), "4 3 4 1 Archivable", "what reading it writes for a moment")
	equal(table.concat(noted, ", "), "Workspace Size, Workspace Name, Workspace Parent, Workspace Archivable", "what the tracker hears")
	equal(`{config.exportProofGeneration("Workspace")} {(config.exportProofGeneration("ServerStorage"))}`, "5 0", "another service stays as it was read")
	structure = nil
	load(true)
	equal(structure, nil, "nothing is watched in a test")
end

-- Requests the plugin answers for the program it is in: what a transaction
-- takes back is no edit of anybody, a network setting goes to where it was
-- meant, and a wait lasts as long as asked.
do
	local said, waited = {}, nil
	local config = { bridgeMethodHandlers = {}, studioChanges = {
		beginSuppress = function() table.insert(said, "quiet") end, endSuppress = function() table.insert(said, "loud") end,
	} }
	local expected = { own = true }
	local edit, player = true, nil
	local env = {
		Config = config, transactionExpectations = expected, BridgePluginRuntime = {}, task = { defer = function(call) call() end, wait = function(seconds) waited = seconds end },
		editorSync = { rollbackTransaction = function(params) table.insert(said, `back {params.transactionId}`) return { ok = true } end, namesakes = function(parents) return `namesakes of {parents}` end },
		RunService = { IsEdit = function() return edit end, IsClient = function() return not edit end }, renderQuality = { expect = function() table.insert(said, "quality") end },
		pace = { keepReal = function() table.insert(said, "real") return function() table.insert(said, "own again") end end },
		requireChildModule = function() return { watch = function() return function() return "rows", 3 end end } end, os = os,
		game = { GetService = function() return { LocalPlayer = player } end }, networkSimulation = { handle = function(params) return { took = params.action } end },
	}
	local function load(role)
		config.bridgeRole, config.bridgeRuntimeId, edit = role, `id of {role}`, role == "edit"
		player = if role == "play-client" then {} else nil
		luau.load(slice("function BridgePluginRuntime.withSuppression(", "-- Runs an edit of Renium's own")
			.. slice("\tConfig.bridgeMethodHandlers.rollbackEditorTransaction = ", "\tConfig.bridgeMethodHandlers.getEditorTransactionState = ")
			.. slice("\tConfig.bridgeMethodHandlers.getEditorNamesakes = ", "\t-- A capture leaves out")
			.. slice("\tlocal endRealTime = nil", "\tConfig.bridgeMethodHandlers.renderQuality = ")
			.. slice("\tConfig.bridgeMethodHandlers.passTime = ", "\tConfig.bridgeMethodHandlers.captureViewportProbe = "), { environment = env })()
		return config.bridgeMethodHandlers
	end
	local function heard()
		local text = table.concat(said, ", ")
		table.clear(said)
		return text
	end
	local handlers = load("edit")
	assert(handlers.rollbackEditorTransaction({ transactionId = "own" }).ok and heard() == "back own", "one that is watched tells for itself")
	assert(handlers.rollbackEditorTransaction({ transactionId = "other" }).ok)
	equal(heard(), "quiet, back other, loud", "what is taken back is no edit")
	env.editorSync.rollbackTransaction = function() error("gone", 0) end
	local ok, problem = pcall(handlers.rollbackEditorTransaction, { transactionId = "other" })
	equal(`{ok} {problem} {heard()}`, "false gone quiet, loud", "also where that fails")
	equal(handlers.getEditorNamesakes({ parents = "Shop" }).namesakes, "namesakes of Shop", "what has the same name")
	handlers.passTime({ seconds = 4 })
	equal(waited, 4, "a wait")
	local set = handlers.networkSimulation({ action = "set", realTime = true })
	equal(`{set.took} {set.scope} {set.runtimeId} {heard()}`, "set studio-settings id of edit quality, real", "for all of Studio")
	handlers.networkSimulation({ action = "show", realTime = false })
	equal(heard(), "own again", "and back")
	assert(not pcall(handlers.networkSimulation, { action = "set", client = true }), "meant for a player")
	assert(not pcall(handlers.networkSimulation, { action = "watch" }), "nothing arrives in Edit")
	edit = false
	assert(not pcall(handlers.networkSimulation, { action = "set" }) and handlers.networkSimulation({ action = "show" }).took == "show", "in Play only for a player")
	handlers = load("play-client")
	local got = handlers.networkSimulation({ action = "watch", client = true })
	equal(`{got.rows} {got.age} {handlers.networkSimulation({ action = "set", client = true }).scope}`, "rows 3 client-process", "for a player")
	player = nil
	assert(not pcall(handlers.networkSimulation, { action = "set", client = true }), "who has left")
end

-- What the modules ask each other for goes to the one that knows it, and what
-- Renium changes for a moment in Edit is no edit: not for the files, not for
-- the user's undo.
do
	local said = {}
	local function told()
		local text = table.concat(said, ", ")
		table.clear(said)
		return text
	end
	local function speaks(name)
		return setmetatable({}, { __index = function(_, key)
			return function(...)
				local words = {}
				for _, one in { ... } do table.insert(words, if type(one) == "table" then one.Name or "table" elseif type(one) == "function" then "function" else tostring(one)) end
				table.insert(said, `{name}.{key}({table.concat(words, " ")})`)
				return `{name}.{key}`
			end
		end })
	end
	local function load(edit)
		local contexts, modules = {}, {}
		modules.BridgeRuntimeApi = { create = function(_, context)
			contexts.runtime = context
			return setmetatable({ enlarge = function(undo) table.insert(undo, function() table.insert(said, "size back") end) return { shown = "device" } end }, { __index = speaks("runtime") })
		end }
		modules.BridgePerformance = { watchDrawing = function() return "drawn" end }
		modules.BridgePace = { create = function() return { keepReal = "real" } end, watchRests = function() end, unixMillis = "ms" }
		modules.BridgeRun = { withoutTrace = function(change) table.insert(said, "no trace") change() end }
		local level = if edit then 0 else 4
		local config = { studioChanges = speaks("changes"), plugins = speaks("plugins"), serializeEditorValue = function(value) return `value {value}` end }
		luau.load(slice("function BridgePluginRuntime.withSuppression(", "-- Runs an edit of Renium's own")
			.. slice("\tlocal BridgePerformance = requireChildModule(", "\tConfig.creatorApi = whenNeeded("), { environment = {
			BridgePluginRuntime = {}, Config = config, plugin = {}, os = os, task = { defer = function(call) call() end }, editorSync = speaks("sync"), WatchdogModule = {}, ValueEqualityModule = {},
			leases = {}, sessionLock = { capture = function() return 5 end, validate = function(generation) return generation == 5 or generation == 6 end }, activeExclusiveSessionGeneration = nil, networkSimulation = {},
			RunService = { IsEdit = function() return edit end, IsClient = function() return not edit end },
			requireChildModule = function(name) return modules[name] or speaks(name) end,
			whenNeeded = function(name, context) contexts[name] = context return speaks(name) end,
			renderQuality = { maximum = 21, whileDrawn = function(_, lent) return `lent {lent}` end, putBack = function(set) table.insert(said, `level {set.before.edit} back`) end,
				handle = function(params)
					if params.values then table.insert(said, `level {params.values.edit}`) end
					return { settings = { edit = level, play = level }, before = {} }
				end },
		} })()
		told()
		return contexts, config
	end
	local contexts, config = load(true)
	local runtime, view = contexts.runtime, contexts.BridgeView
	runtime.keepFront()
	runtime.storedInstance("Workspace", 7)
	runtime.ownEdit("text")
	runtime.lookAt("Shop")
	runtime.closedIn("Shop", "Panel")
	runtime.copyOfPanel("Tool")
	contexts.BridgeMotion.find("Door")
	contexts.BridgeLooks.standIn("here", "how")
	contexts.BridgeShape.find("Box")
	contexts.BridgeShape.things("All")
	contexts.BridgeShape.partsOf("Car")
	contexts.BridgeShape.box("Car", "parts")
	view.sounds()
	equal(told(), "BridgeScriptDocuments.keepFront(), sync.storedInstance(Workspace 7), sync.ownEdit(text), BridgeLooks.ui(Shop), BridgeLooks.closed(Shop Panel), plugins.copy(Tool), BridgeLooks.find(Door), BridgeView.standIn(here how), "
		.. "BridgeLooks.find(Box), BridgeLooks.things(All), BridgeLooks.partsOf(Car), BridgeLooks.box(Car parts), BridgeSounds.follow(function)", "who answers")
	equal(runtime.serializeValue(3), "value 3", "a value")
	runtime.watchDrawing()()
	view.keepReal()()
	equal(`{told()} {view.level()}`, " 0", "Edit draws nothing that is counted and has no pace")
	runtime.assertSessionOwnership()
	runtime.assertSessionOwnership(6)
	assert(not pcall(runtime.assertSessionOwnership, 4), "a run that lost the place ends")

	local part, home = { Name = "Part" }, { Name = "Home" }
	config.moveQuietly(part, home)
	assert(part.Parent == home and told() == "changes.beginSuppress(), changes.expectParentChange(Part Home), no trace, changes.endSuppress()", "moved for a moment")
	view.set(part, "Size", 9)
	assert(part.Size == 9 and told() == "changes.beginSuppress(), changes.expectPropertyEvent(Part Size 9), no trace, changes.endSuppress()", "another value for a moment")
	contexts.BridgeMotion.move(part, nil)
	contexts.BridgeMotion.unseen(function() part.Size = 10 end)
	assert(part.Parent == nil and part.Size == 10 and told():match("no trace.*no trace$"), "for a motion too")
	local undo = {}
	local device = view.enlarge(undo, { 1, 2 }, nil)
	equal(`{device.quality.before.edit} {told()}`, "0 level 21", "a level that Studio chooses itself is read as such")
	for index = #undo, 1, -1 do undo[index]() end
	equal(told(), "level 0 back, size back, level 0 back", "before the size and after it")

	contexts, config = load(false)
	view = contexts.BridgeView
	config.moveQuietly(part, home)
	view.set(part, "Size", 11)
	config.unseen(function() part.Size += 1 end)
	assert(part.Parent == home and part.Size == 12 and told() == "", "in a test nothing is an edit")
	equal(`{contexts.runtime.watchDrawing()} {view.keepReal} {view.level()} {view.enlarge({}, { 1, 2 }).quality}`, "drawn real 4 lent 4", "what a player sees")
end

-- A model goes to the program in pieces, a whole place without what every
-- place has; a publish ends with the session that asked for it.
do
	local packed, made, published, looked = nil, nil, nil, 0
	local serialization = {
		SerializeInstancesAsync = function(_, roots)
			local names = {}
			for _, one in roots do table.insert(names, one.Name) end
			packed = (packed or 0) + 1
			return buffer.fromstring(table.concat(names, " "))
		end,
		DeserializeInstancesAsync = function(_, bytes) return { `made of {buffer.tostring(bytes)}` } end,
	}
	local game = { GetService = function() return serialization end }
	local function child(name, class, unsaved) return { Name = name, Archivable = not unsaved, Parent = game, IsA = function(_, asked) return asked == class end } end
	local service = child("Workspace", "Workspace")
	service.GetChildren = function() return { child("Shop", "Model"), child("Terrain", "Terrain"), child("Camera", "Camera"), child("Own", "Part", true), child("Base", "Part") } end
	local config = { bridgeMethodHandlers = {}, bridgeRuntimeId = "here", serializeEditorValue = function(value) return `value {value}` end, creatorApi = {}, moveQuietly = {},
		studioChanges = { quiet = { look = function() looked += 1 end } },
		looks = { find = function(path, whole)
			assert(whole)
			if path == "Workspace" then return service elseif path == "Workspace.Shop" then return { Name = "Shop", Parent = service } end
			return nil, `no {path}`
		end } }
	local function coded(mark) return function(_, bytes) return buffer.fromstring(mark .. buffer.tostring(bytes)) end end
	luau.load(slice("\tlocal playEdits = whenNeeded(", "\tConfig.bridgeMethodHandlers.recordSyncCompletion = ")
		.. slice("\tConfig.bridgeMethodHandlers.beginEditorBinaryExport = ", "\tConfig.bridgeMethodHandlers.awaitEditorBinaryExport = "), { environment = {
		Config = config, game = game, IdentityModule = {}, ValueEqualityModule = {}, leases = {}, RuntimeApi = {}, sessionLock = { validate = function(generation) return generation == 3 end },
		whenNeeded = function(_, context) made = context return {} end, editorSync = { storedInstance = function(service, id) return `{service} {id}` end, beginBinaryExport = function(params) return `{params} after {looked}` end },
		requireChildModule = function(name)
			return if name == "BridgePublish" then { run = function(params, context) published = context return params end } else { decodeValue = function(raw, as) return `{raw} as {as}` end }
		end,
		EncodingService = { Base64Encode = coded("+"), Base64Decode = coded("-") },
		ChunkingModule = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeChunking.module.luau"), { environment = { game = game, os = os } })(),
	} })()
	equal(`{made.storedInstance("Workspace", 7)}, {made.serializeValue(3)}, {made.decodeValue("raw", "Color3")}, {made.pack({ Name = "Shop" })}, {made.unpack("Shop")}`,
		"Workspace 7, value 3, raw as Color3, +Shop, made of -Shop", "what edits of a test go by")
	local handlers = config.bridgeMethodHandlers
	packed = nil
	local first = handlers.packModel({ path = "Workspace", chunkStart = 1, maxLen = 6 })
	local second = handlers.packModel({ path = "Workspace", chunkStart = first.nextStart, maxLen = 60 })
	equal(`{first.chunk}{second.chunk} {packed} {config.packedModel}`, "+Shop Base 1 nil", "a whole service, read once")
	equal(handlers.packModel({ path = "Workspace.Shop", chunkStart = 1, maxLen = 60 }).chunk, "+Shop", "one instance")
	local ok, problem = pcall(handlers.packModel, { path = "Workspace.Gone", chunkStart = 1, maxLen = 60 })
	equal(`{ok} {problem}`, "false no Workspace.Gone", "what is not there")
	equal(handlers.publishPlace("place", 3), "place", "a publish")
	published.assertSessionOwnership()
	handlers.publishPlace("place", 4)
	assert(not pcall(published.assertSessionOwnership), "a session that has ended publishes nothing")
	equal(handlers.beginEditorBinaryExport("asked"), "asked after 1", "values Studio changed without a word are looked for first")
end

-- The names of an enum's values come from the list of the types, and from
-- Studio for an enum that is newer than that list.
do
	local asked = 0
	local names = luau.load(slice("\tlocal function enumDatabaseName(", "\tConfig.getEditorBinaryEnumValueNames = ") .. "return getEnumValueNames", { environment = {
		ENUM_VALUE_NAMES_BY_TYPE_CACHE = {}, RbxDomDatabase = { Enums = { Material = { items = { Plastic = 256, Wood = 512 } } } },
		Enum = { Newer = { GetEnumItems = function()
			asked += 1
			return { { Value = 3, Name = "Third" } }
		end } },
	} })()
	equal(`{names("Enum.Material")["512"]} {names("Material")["256"]}`, "Wood Plastic", "one that is known")
	equal(`{names("Enum.Newer")["3"]} {names("Enum.Newer")["3"]} {asked}`, "Third Third 1", "one that Studio has alone, asked for once")
	equal(`{names("Enum.Nothing")} {names("Enum.Nothing")}`, "false false", "one that nobody knows")
end

-- What a walk and a look ask of the keyboard and say of the player, and how
-- one is put out of a test or leaves it.
do
	local runtime = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), "\r\n", "\n")
	local function part(first, after)
		local start = assert(runtime:find(first, 1, true), first)
		return runtime:sub(start, assert(runtime:find(after, start, true), after) - 1)
	end
	local held, told, deaf = {}, nil, false
	local hand = {}
	luau.load(part("\t\tfunction hand.key(", "\t\t-- Rests the view on a target"), { environment = {
		hand = hand, heldKeys = held, virtualInput = { SendKey = function() if deaf then error("no keyboard") end end }, news = { add = function(kind, entry) told = `{kind} {entry.message}` end },
	} })()
	hand.key(true, "W")
	assert(held.W == true, "a key that is down is let go at the end of a run")
	hand.key(false, "W")
	equal(held.W, nil, "one that is up")
	deaf = true
	hand.key(true, "W")
	equal(held.W, nil, "one that did not go down")
	hand.tell("Ann did not stay")
	equal(told, "player Ann did not stay", "what the next answer tells")

	local said, later = {}, {}
	local people = { { Name = "Ann", Kick = function(_, why) table.insert(said, `out: {why}`) end }, { Name = "Bo", Kick = function() error("not now", 0) end } }
	local function test(role, own)
		return luau.load(part("\tlocal function kickTestPlayer(", "\tfunction api.startStopPlay(") .. "return { kick = kickTestPlayer, leave = leaveTest }", { environment = {
			runtimeContext = { bridgeRole = role }, game = { GetService = function() return { LocalPlayer = own, GetPlayers = function() return people end } end },
			task = { defer = function(call) table.insert(later, call) end }, StudioTestService = { LeaveTest = function() table.insert(said, "left") end },
		} })()
	end
	local server, client = test("play-server"), test("play-client", people[1])
	assert(server.kick("Ann", "late").kicked and server.kick("Ann").kicked, "who is there")
	equal(`{server.kick("Bo", "late").kickError} {server.kick("Cy").kicked} {server.kick("").ok} {client.kick("Ann").ok} {server.leave().ok}`, "not now false false false false", "who cannot be put out, and by whom")
	equal(client.leave().player, "Ann", "who leaves")
	equal(table.concat(said, ", "), "out: late, out: nil", "the answer goes out before the player does")
	later[1]()
	equal(said[3], "left", "then the player is gone")
end
do
	local answers = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), "\r\n", "\n")
	local function part(first, after)
		local start = assert(answers:find(first, 1, true), first)
		return answers:sub(start, assert(answers:find(after, start, true), after) - 1)
	end
	local Material = require("@lune/roblox").Enum.Material
	local compares = luau.load(part("\tlocal ORDER = {", "\t-- Whether `part` holds now") .. "return compares", { environment = {} })()
	for _, case in {
		{ 5, "<", "6", true }, { 6, "<", "6", false }, { 6, "<=", "6", true }, { 7, "<=", "6", false },
		{ 7, ">", "6", true }, { 6, ">", "6", false }, { 6, ">=", "6", true }, { 5, ">=", "6", false },
		{ "12", "<", "13", true }, { "many", "<", "13", false }, { 5, "<", '"6"', false }, { 5, "<", "many", false },
		{ "Buy it", "~", "uy i", true }, { "Buy it", "~", "'.'", false },
		{ 5, "=", "5.0", true }, { "Buy", "==", "'Buy'", true }, { "Buy", "!=", "Buy", false }, { "Buy", "!=", "Sell", true },
		{ Material.Air, "=", "Air", true }, { Material.Air, "=", "Grass", false },
	} do
		equal(compares(case[1], case[2], case[3]), case[4], `{case[1]} {case[2]} {case[3]}`)
	end
	local api, session = {}, { launchNonce = "n1" }
	luau.load(part("\tfunction api.launchNonce(", "\tfunction api.studioState("), { environment = { api = api, playSession = session } })()
	equal(api.launchNonce(), "n1", "the test this window runs")
end
do
	local Config = { programConnected = function(program) return program == "b1" end, afterBridgeExclusiveIdle = function(call) return call() end }
	local given = luau.load(`return \{ {slice("\t\tprogramConnected = function", "\t\tcaptureSessionOwnership = ")} {slice("\t\tafterBridgeExclusiveIdle = function", "\t\tstudioChangeGeneration = ")} \}`, { environment = { Config = Config } })()
	assert(given.programConnected("b1") and not given.programConnected("b2"), "a transaction knows whether its program is still there")
	equal(given.afterBridgeExclusiveIdle(function() return "done" end), "done", "what waits for the running request")
	local network = luau.load(slice("\tlocal networkSimulation = ", "\t-- All of one Studio process") .. "return networkSimulation", { environment = {
		requireChildModule = function(name) return { create = function(settingsOf) return `{name} {settingsOf()}` end } end,
		settings = function() return { GetService = function(_, name) return name end } end,
	} })()
	equal(network, "BridgeNetworkSimulation NetworkSettings", "where the network settings are")
end

-- A module that asks for something it is not given goes without it in silence.
-- All that the two large ones read of their context is in it, or is set there
-- by themselves.
do
	local function namesIn(text, pattern)
		local names = {}
		for name in string.gmatch(text, pattern) do
			names[name] = true
		end
		return names
	end
	for _, one in {
		{ "BridgeEditorSync", "ctx", 'editorSync = forEditing("BridgeEditorSync", {\n' },
		{ "BridgeRuntimeApi", "runtimeContext", 'RuntimeApi = requireChildModule("BridgeRuntimeApi").create(plugin, {\n' },
	} do
		local module, context, start = one[1], one[2], one[3]
		local text = string.gsub(fs.readFile(`tools/plugin_ws_bridge/{module}.module.luau`), "\r\n", "\n")
		local given = namesIn(slice(start, "\n\t})\n"), "\n\t\t([%w_]+) = ")
		local own = namesIn(text, `{context}%.([%w_]+) = `)
		for left in string.gmatch(text, `\n\t+({context}%.[^\n]-) = `) do
			for name in string.gmatch(left, `{context}%.([%w_]+)`) do
				own[name] = true
			end
		end
		local count = 0
		for name in namesIn(text, `%f[%w_]{context}%.([%w_]+)`) do
			assert(given[name] or own[name], `{module} reads {context}.{name}, which nothing gives it`)
			count += 1
		end
		assert(count > 10, `{module}: {count} names read`)
	end
end
