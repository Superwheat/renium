-- How Renium reads what Studio wrote of its services: in pieces, several
-- services at once, by what it has already, and while Studio is still writing.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local source = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")

local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end
local function refuses(text, label, call, ...)
	local ok, err = pcall(call, ...)
	assert(not ok, `{label} is refused`)
	assert(tostring(err):find(text, 1, true), `{label}: {err}`)
end

local function studio()
	local made = { clock = 0, timers = {}, lease = nil, generations = {}, serialized = {}, failures = {}, ended = nil }
	local event = function()
		local waiting = {}
		return {
			Event = { Wait = function()
				table.insert(waiting, coroutine.running())
				return coroutine.yield()
			end },
			Fire = function()
				local now = waiting
				waiting = {}
				for _, thread in now do assert(coroutine.resume(thread)) end
			end,
		}
	end
	made.event = event
	local function start(call, ...)
		local thread = coroutine.create(call)
		local ok, err = coroutine.resume(thread, ...)
		assert(ok, err)
		return thread
	end
	made.start = start
	function made.pass(seconds)
		local til = made.clock + seconds
		while true do
			table.sort(made.timers, function(a, b) return a.at < b.at end)
			local timer = made.timers[1]
			if timer == nil or timer.at > til then break end
			table.remove(made.timers, 1)
			made.clock = timer.at
			start(timer.call)
		end
		made.clock = til
	end
	local exports, proofs = {}, {}
	made.exports, made.proofs = exports, proofs
	local code = table.concat({
		"local api = {}\n",
		slice("local function binaryReadRange(", "local function countEntries("),
		"local armSessionExpiry\nlocal beginSessionOperation, endSessionOperation\n",
		slice("local function nativeWorkPending(", "local armSessionExpiry"),
		slice("local function beginSessionOperation(", "local function runWithStudioChangeSuppression("),
		slice("local function runSessionOperation(", "local function pruneCompletedBinaryImports("),
		slice("armSessionExpiry = function(", "BridgeEditorSync._undoHistory = {"),
		slice("local NativeSerialization = {}", "function NativeSerialization.appendJob("),
		slice("\tfunction api.getBinaryExportState(", "\tlocal function validatedBinaryImportSize("),
		"\nreturn api, NativeSerialization",
	})
	made.api, made.native = luau.load(code, { environment = {
		os = { clock = function() return made.clock end },
		task = {
			delay = function(seconds, call)
				local timer = { at = made.clock + seconds, call = call }
				timer.thread = coroutine.create(function() end)
				table.insert(made.timers, timer)
				return timer.thread
			end,
			cancel = function(thread)
				for index, timer in made.timers do
					if timer.thread == thread then table.remove(made.timers, index) return end
				end
			end,
			spawn = start,
		},
		SESSION_TTL_SECONDS = 120, PATH_SEPARATOR = "\0",
		Enum = { HashAlgorithm = { Blake3 = 1 } },
		EncodingService = {
			Base64Encode = function(_, bytes) return bytes end,
			ComputeBufferHash = function(_, bytes) return buffer.fromstring(`hash of {buffer.tostring(bytes)}`) end,
		},
		denseArrayLength = function(list) return type(list) == "table", if type(list) == "table" then #list else 0 end,
		recordCleanupFailure = function(_, err) table.insert(made.failures, err) end,
		binaryExports = exports, nativePayloadProofs = proofs,
		currentRequestLeaseId = function() return made.lease end,
		assertRequestLeaseActive = function(lease) assert(lease == nil or lease ~= made.ended, "the lease has ended") end,
		serializeSnapshotRoots = function(roots)
			table.insert(made.serialized, roots)
			return if type(roots) == "function" then roots() else buffer.fromstring(roots)
		end,
		ReferenceOverlay = {
			assertNativeGuard = function(guard) assert(guard == nil or guard.changed == nil, "Studio changed") end,
			changedNativeService = function(guard) return guard.changed end,
		},
	} })()
	-- An export of the services that `held` names, with their bytes, or false
	-- where Studio is still writing one.
	function made.export(id, held, more)
		local session = {
			partitioned = true, status = "ready", updatedAt = made.clock, payloads = {}, payloadHashes = {}, payloadErrors = {}, payloadSizes = {},
			payloadKeys = {}, cachedPayloadProofs = {}, binaryBatchPayloads = {}, nativeStates = {}, serviceNames = {}, groups = {},
			pendingPayloads = 0, serializationScheduleReady = true, serializationJobs = {}, activeSerializations = 0, activeInstances = 0,
			payloadReadyEvent = event(),
			ctx = {
				isStudioChangeTracking = function() return made.untracked ~= true end,
				nativeExportGeneration = function(name) return made.generations[name] or 0 end,
			},
		}
		for name, bytes in held do
			session.payloadKeys[name], session.nativeStates[name] = true, { name = name }
			table.insert(session.serviceNames, name)
			if bytes then
				session.payloads[name], session.payloadHashes[name] = buffer.fromstring(bytes), `hash of {bytes}`
			else
				session.pendingPayloads += 1
				session.status = "pending"
			end
		end
		for name, value in more or {} do session[name] = value end
		exports[id] = session
		return session
	end
	-- What `call` gives, once it has gone through.
	function made.later(call, params)
		local result = {}
		start(function()
			result.ok, result.value = pcall(call, params)
			result.done = true
		end)
		return result
	end
	return made
end
local function text(reply) return if type(reply.data or reply.chunk) == "buffer" then buffer.tostring(reply.data or reply.chunk) else reply.chunk end

-- Pieces of one service.
do
	local made = studio()
	made.export("one", { Lighting = "0123456789" })
	local read = function(params)
		params.exportId, params.service = "one", "Lighting"
		return made.api.readBinaryExport(params)
	end
	equal(text(read({ offset = 0, length = 10 })), "0123456789", "the whole")
	equal(text(read({ offset = 3, length = 4 })), "3456", "a piece")
	equal(text(read({ offset = 8, length = 50, clampLength = true })), "89", "the last piece, asked for longer")
	refuses("range exceeds its payload", "more than there is", read, { offset = 8, length = 50 })
	refuses("Invalid Native export offset", "a place before the start", read, { offset = -1, length = 5 })
	refuses("Invalid Native export length", "nothing", read, { offset = 0, length = 0 })
	local first = read({ offset = 0, length = 4, rawBase64 = true, supportsPayloadCache = true, knownPayloadHash = "another" })
	equal(text(first), "0123", "a piece as text")
	equal(`{first.start} {first.nextStart} {first.total} {first.payloadHash}`, "1 5 10 hash of 0123456789", "where it stands")
	local known = read({ offset = 0, length = 4, rawBase64 = true, supportsPayloadCache = true, knownPayloadHash = "hash of 0123456789" })
	equal(`{known.chunk}|{known.payloadCacheHit}|{known.total}`, "|true|10", "what Renium has is not sent again")
	refuses("service is required", "a read of no service", made.api.readBinaryExport, { exportId = "one", offset = 0, length = 1 })
	refuses("session was not found", "an export nobody began", made.api.readBinaryExport, { exportId = "two", service = "Lighting", offset = 0, length = 1 })
	equal(made.api.getBinaryExportState("one", "Lighting").name, "Lighting", "what is known of a service")
	refuses("state was not found", "a service that is not in it", made.api.validateBinaryExportState, "one", "Teams")
end

-- An export ends with the request that began it, and is nobody else's.
do
	local made = studio()
	made.export("mine", { Lighting = "x" }, { leaseId = "a" })
	made.lease = "b"
	local params = { exportId = "mine", service = "Lighting", offset = 0, length = 1 }
	refuses("another request lease", "another request's read", made.api.readBinaryExport, params)
	refuses("another request lease", "another request's end", made.api.finishBinaryExport, params)
	refuses("another request lease", "another request's look", made.api.getBinaryExportState, "mine", "Lighting")
	made.lease, made.ended = "a", "a"
	refuses("lease has ended", "a read after the end", made.api.readBinaryExport, params)
	made.ended = nil
	equal(made.api.finishBinaryExport(params).found, true, "its own end")
	equal(made.exports.mine, nil, "what is left of it")
	equal(made.api.finishBinaryExport(params).found, false, "a second end")
	local session = made.export("idle", { Lighting = "x" })
	session.onExpire = function() made.expired = true end
	made.api.readBinaryExport({ exportId = "idle", service = "Lighting", offset = 0, length = 1 })
	made.pass(119)
	equal(made.expired, nil, "gone before two idle minutes")
	made.pass(2)
	equal(made.expired, true, "gone after two idle minutes")
end

-- A read that comes before Studio is through waits for it, as long as it was told.
do
	local made = studio()
	local session = made.export("slow", { Lighting = false, Teams = "teams" })
	local params = { exportId = "slow", service = "Lighting", offset = 0, length = 5, waitForReady = true, timeoutSeconds = 10 }
	refuses("not ready", "a read that does not wait", made.api.readBinaryExport, { exportId = "slow", service = "Lighting", offset = 0, length = 5 })
	local read = made.later(made.api.readBinaryExport, params)
	made.pass(9)
	equal(read.done, nil, "an answer before the bytes")
	made.native.completePayload(session, "Lighting", nil, true, buffer.fromstring("light"))
	equal(text(read.value), "light", "the bytes once they are there")
	equal(session.status, "ready", "the export")
	local late = made.export("late", { Lighting = false })
	read = made.later(made.api.readBinaryExport, { exportId = "late", service = "Lighting", offset = 0, length = 5, waitForReady = true, timeoutSeconds = 10 })
	made.pass(9)
	equal(read.done, nil, "given up too early")
	made.pass(2)
	equal(read.ok, false, "a read of what never comes")
	assert(tostring(read.value):find("timed out", 1, true), read.value)
	read = made.later(made.api.awaitBinaryExport, { exportId = "late", service = "Lighting" })
	made.native.completePayload(late, "Lighting", nil, false, "out of memory")
	assert(read.ok == false and tostring(read.value):find("out of memory", 1, true), "what went wrong is told")
	equal(late.status, "failed", "an export with a service that failed")
	local ended = made.export("ended", { Lighting = false })
	read = made.later(made.api.awaitBinaryExport, { exportId = "ended", service = "Lighting" })
	made.api.finishBinaryExport({ exportId = "ended" })
	assert(read.ok == false and tostring(read.value):find("was cancelled", 1, true), "a wait for a cancelled export")
	made.native.completePayload(ended, "Lighting", nil, true, buffer.fromstring("late"))
	equal(ended.payloads.Lighting, nil, "what comes after the end is dropped")
	local whole = made.export("whole", {}, { partitioned = false, status = "pending", pendingPayloads = 1 })
	read = made.later(made.api.awaitBinaryExport, { exportId = "whole" })
	made.native.completePayload(whole, nil, nil, true, buffer.fromstring("all of it"))
	equal(read.value.totalBytes, 9, "an export in one piece")
	equal(text(made.api.readBinaryExport({ exportId = "whole", offset = 7, length = 2 })), "it", "a piece of it")
end

-- Several services in one answer: their count and lengths, then their bytes.
do
	local made = studio()
	local session = made.export("many", { Lighting = "light", Teams = "team", Chat = false })
	local function batch(services, offset, length, more)
		local params = { exportId = "many", services = services, offset = offset, length = length }
		for name, value in more or {} do params[name] = value end
		return made.api.readBinaryExportBatch(params)
	end
	local head = text(batch({ "Lighting", "Teams" }, 0, 12))
	equal(`{string.unpack("<I4I4I4", head)}`, "2", "services")
	equal(select(2, string.unpack("<I4I4I4", head)), 5, "the first length")
	equal(select(3, string.unpack("<I4I4I4", head)), 4, "the second length")
	equal(text(batch({ "Lighting", "Teams" }, 12, 9)), "lightteam", "the bytes")
	equal(text(batch({ "Lighting", "Teams" }, 15, 4)), "htte", "a piece over the border")
	equal(text(batch({ "Lighting", "Teams" }, 10, 4)), "\0\0li", "a piece over the head")
	equal(batch({ "Lighting", "Teams" }, 0, 90, { clampLength = true }).nextStart, 22, "where the next one starts")
	for label, services in { ["one service"] = { "Teams" }, ["a service twice"] = { "Teams", "Teams" }, ["one that is not in it"] = { "Teams", "Players" } } do
		refuses("Invalid native export batch", label, batch, services, 0, 1)
	end
	local read = made.later(made.api.readBinaryExportBatch, { exportId = "many", services = { "Teams", "Chat" }, offset = 12, length = 8 })
	equal(read.done, nil, "an answer before the last service")
	made.native.completePayload(session, "Chat", nil, true, buffer.fromstring("chat"))
	equal(text(read.value), "teamchat", "both once they are there")
	session.payloads.Teams = nil
	local nextPiece = made.later(made.api.readBinaryExportBatch, { exportId = "many", services = { "Teams", "Chat" }, offset = 16, length = 4 })
	assert(nextPiece.ok and text(nextPiece.value) == "chat", "the next piece comes from what was put together for the first")
	local late = made.export("late", { Teams = "team", Chat = false })
	read = made.later(made.api.readBinaryExportBatch, { exportId = "late", services = { "Teams", "Chat" }, offset = 0, length = 1, timeoutSeconds = 5 })
	made.pass(6)
	assert(read.ok == false and tostring(read.value):find("timed out", 1, true), "a service that never comes")
	late.payloadErrors.Chat = "no chat"
	read = made.later(made.api.readBinaryExportBatch, { exportId = "late", services = { "Teams", "Chat" }, offset = 0, length = 1 })
	assert(read.ok == false and tostring(read.value):find("no chat", 1, true), "a service that failed")
	local large = made.export("large", { Teams = "t", Chat = "c" })
	large.payloads.Teams, large.payloads.Chat = buffer.create(40000000), buffer.create(40000000)
	equal(made.api.readBinaryExportBatch({ exportId = "large", services = { "Teams", "Chat" }, offset = 0, length = 1 }).total, 40000008, "only as much as one answer may hold")
end

-- What Studio wrote before and has not changed since is not written again.
do
	local made = studio()
	local function cached()
		local session = made.export("again", { Teams = false }, { status = "ready", pendingPayloads = 0 })
		local proof = { payloadHash = "hash of old", totalBytes = 3, generations = { Teams = 4 } }
		made.proofs.Teams = proof
		session.cachedPayloadProofs.Teams = { proof = proof, job = { payloadKey = "Teams", instanceCount = 1, roots = "old", generations = { Teams = 4 } } }
		session.payloadSizes.Teams = 3
		return session
	end
	made.generations.Teams = 4
	local params = { exportId = "again", service = "Teams", offset = 0, length = 3, rawBase64 = true, supportsPayloadCache = true, knownPayloadHash = "hash of old" }
	cached()
	equal(made.api.awaitBinaryExport({ exportId = "again", service = "Teams" }).totalBytes, 3, "its size")
	equal(made.api.readBinaryExport(params).payloadCacheHit, true, "what Renium has")
	equal(#made.serialized, 0, "written again though Renium has it")
	params.knownPayloadHash = "another"
	equal(text(made.api.readBinaryExport(params)), "old", "what Renium does not have")
	equal(#made.serialized, 1, "written for it")
	local session = cached()
	made.generations.Teams = 5
	refuses("Studio changed the place", "what has changed since", made.api.readBinaryExport, params)
	equal(made.proofs.Teams, nil, "the old bytes are not offered again")
	session = cached()
	refuses("Studio changed the place", "what has changed since, before it is written", made.native.materializeCachedPayload, session, "Teams")
	-- A change while it is written leaves no proof.
	made.proofs.Teams = nil
	session.pendingPayloads = 2
	made.native.completePayload(session, "Teams", { Teams = 4 }, true, buffer.fromstring("new"))
	equal(made.proofs.Teams, nil, "bytes from before a change count as the place")
	made.native.completePayload(session, "Teams", { Teams = 5 }, true, buffer.fromstring("new"))
	equal(made.proofs.Teams.payloadHash, "hash of new", "bytes of the place as it is")
	made.exports.again.nativeGuard = { changed = "Teams" }
	refuses("Studio changed Teams", "an export whose place changed", made.api.finishBinaryExport, { exportId = "again" })
	equal(made.proofs.Teams, nil, "its bytes afterwards")
	made.proofs.Teams = { generations = { Teams = 1 } }
	made.export("guard", { Teams = "t" }, { groups = { { service = "Teams" } } })
	made.api.finishBinaryExport({ exportId = "guard", nativeAttributeGuardFailed = true })
	equal(made.proofs.Teams, nil, "bytes whose attributes changed")
end

-- Studio writes in one frame what is asked for together, so a large part waits
-- until those before it are through.
do
	local made = studio()
	local running, most, gates = 0, 0, {}
	local function job(name, count)
		return { payloadKey = name, instanceCount = count, roots = function()
			running += 1
			most = math.max(most, running)
			table.insert(gates, coroutine.running())
			coroutine.yield()
			running -= 1
			if name == "Broken" then error("no memory") end
			return buffer.fromstring(name)
		end }
	end
	local session = made.export("jobs", { A = false, B = false, C = false, Broken = false })
	session.serializationJobs = { job("A", 30000), job("B", 5000), job("C", 30000), job("Broken", 1) }
	session.cleanupSnapshot = function() made.cleaned = true end
	made.native.startWorkers(session, 4)
	equal(running, 2, "parts at once, up to what fits in a frame")
	session.snapshotCleanupPending = true
	while #gates > 0 do assert(coroutine.resume(table.remove(gates, 1))) end
	equal(most <= 3, true, "parts at once")
	equal(`{session.payloads.A and true} {session.payloads.B and true} {session.payloads.C and true}`, "true true true", "all are written")
	assert(session.payloadErrors.Broken:find("no memory", 1, true), "the one that failed tells why")
	equal(session.status, "failed", "the export")
	equal(made.cleaned, true, "what was set aside goes with the last one")
	equal(`{session.activeSerializations} {session.activeInstances} {session.pendingPayloads}`, "0 0 0", "what is still going on")
	session.cancelled = true
	made.native.runJob(session, job("D", 1))
	equal(#gates, 0, "work begun after the end")
end

-- How a pull is packed: small services together up to a limit, a large one by
-- itself and a very large one in parts, all in their order.
do
	local first = assert(source:find("function NativeSerialization.appendServiceJobs(", 1, true))
	local last = assert(source:find("function BridgeEditorSync.create(", first, true)) - 1
	local native = {
		appendJob = function(session, id, services, roots, left, count)
			table.insert(session.jobs, `{id} = {table.concat(services, ",")}: {table.concat(roots, " ")} -{table.concat(left, " ")} x{count}`)
		end,
		nonArchivableInstances = function(_, services) return { `{#services} left` } end,
		updateStatus = function(session) session.status = #session.jobs end,
	}
	luau.load(source:sub(first, last), { environment = { NativeSerialization = native, NATIVE_SERIALIZATION_SERVICE_LIMIT = 10, NATIVE_SERIALIZATION_BATCH_LIMIT = 12 } })()
	local function packed(groups, parts, from)
		local session, roots = { jobs = {}, partsByService = parts or {}, serializationBatches = {}, fired = 0 }, {}
		session.payloadReadyEvent = { Fire = function() session.fired += 1 end }
		for index, group in groups do
			groups[index] = { service = group[1], instanceCount = group[2] }
			roots[group[1]] = { string.lower(group[1]) }
		end
		native.finishSchedule(session, groups, roots, from or 1)
		assert(session.serializationScheduleReady and session.status == #session.jobs and session.fired == 1, "who waits for it is told")
		return table.concat(session.jobs, "; "), session
	end
	local function is(actual, expected, label) assert(actual == expected, `{label}: {actual}`) end
	local jobs, session = packed({ { "A", 5 }, { "B", 7 }, { "C", 1 }, { "D", 10 }, { "E", 2 } })
	is(jobs, "A+B = A,B: a b -2 left x12; C = C: c -1 left x1; D = D: d -1 left x10; E = E: e -1 left x2", "small and large ones")
	is(`{#session.serializationBatches} {session.serializationBatches[1].id} {table.concat(session.serializationBatches[1].services, ",")}`, "1 A+B A,B", "those that share their bytes")
	is((packed({ { "A", 5 }, { "B", 7 } }, nil, 2)), "B = B: b -1 left x7", "the rest after the first ones")
	is((packed({})), "", "nothing at all")
	is((packed({ { "A", 30 } }, { A = {
		{ roots = { "one" }, nonArchivableInstances = { "x" }, instances = { 1, 2 } },
		{ roots = { "two", "three" }, nonArchivableInstances = {}, instances = { 1, 2, 3 } },
	} })), "A = A: one -x x2; A/2 = A: two three - x3", "one in parts")
end

-- The folder that stands for a service carries its attributes and tags as they are now.
do
	local native = {}
	local store = {}
	for _, name in { "GetTags", "HasTag", "AddTag", "RemoveTag" } do
		store[name] = function(_, instance, ...) return instance[name](instance, ...) end
	end
	luau.load(slice("function NativeSerialization.snapshotMarker(", "function NativeSerialization.appendServiceJobs("), { environment = {
		NativeSerialization = native, nativeSnapshotPools = {}, Instance = roblox.Instance, CollectionService = store,
	} })()
	local lighting = roblox.Instance.new("Folder")
	lighting:SetAttribute("Night", true)
	lighting:SetAttribute("Fog", 2)
	lighting:AddTag("Weather")
	lighting:AddTag("Old")
	local function carries()
		local marker = native.snapshotMarker("Lighting", lighting)
		local tags, attributes = marker:GetTags(), {}
		table.sort(tags)
		for name, value in marker:GetAttributes() do table.insert(attributes, `{name}={value}`) end
		table.sort(attributes)
		return `{marker.Name}: {table.concat(attributes, " ")} / {table.concat(tags, " ")}`, marker
	end
	local first, marker = carries()
	equal(first, "Lighting: Fog=2 Night=true / Old Weather", "what it has")
	lighting:SetAttribute("Night", nil)
	lighting:SetAttribute("Fog", 3)
	lighting:RemoveTag("Old")
	lighting:AddTag("New")
	local now, same = carries()
	equal(now, "Lighting: Fog=3 / New Weather", "after changes")
	equal(same, marker, "the folder is made once")
end
