-- Servers of the game inside one Edit chunk: every `server()` loads the game's
-- modules apart from the others, and all of them share memory stores, data
-- stores and messages that exist only for this chunk. Nothing here asks Roblox
-- for anything, and nobody is teleported.
local HttpService = game:GetService("HttpService")

local MAX_EXPIRATION = 3888000
local MAX_VALUE = 32768
local MAX_MESSAGE = 1024
local INVISIBLE = 30
local READ_AGAIN = 2

local function signal(spawn)
	local handlers = {}
	local event = {}
	function event.Connect(_, handler)
		local connection = { Connected = true }
		function connection.Disconnect()
			handlers[connection], connection.Connected = nil, false
		end
		handlers[connection] = handler
		return connection
	end
	function event.Once(_, handler)
		local connection
		connection = event:Connect(function(...)
			connection:Disconnect()
			handler(...)
		end)
		return connection
	end
	function event.Wait()
		local thread = coroutine.running()
		event:Once(function(...)
			spawn(thread, ...)
		end)
		return coroutine.yield()
	end
	return event, function(...)
		for _, handler in table.clone(handlers) do
			spawn(handler, ...)
		end
	end
end

local function plain(value, what, limit)
	local ok, text = pcall(HttpService.JSONEncode, HttpService, value)
	local copied = ok and HttpService:JSONDecode(`[{text}]`)[1]
	local function same(a, b)
		if type(a) ~= "table" or type(b) ~= "table" then
			return a == b or type(a) == "number" and type(b) == "number" and math.abs(a - b) <= math.abs(a) * 1e-12
		end
		for key, item in a do
			if not same(item, b[key]) then
				return false
			end
		end
		return true
	end
	if value == nil then
		error(`{what} got nil to keep`, 0)
	elseif not ok or not same(value, copied) then
		error(`{what} takes numbers, text, booleans and tables of them, as a list or with text keys; this one would not come back as it is`, 0)
	elseif #text > limit then
		error(`{what} takes at most {limit} bytes; this one has {#text}`, 0)
	end
	return copied
end

local function expiresIn(seconds, what)
	if type(seconds) ~= "number" or not (seconds > 0 and seconds <= MAX_EXPIRATION) then
		error(`{what}: the expiration is {seconds}; it is needed, in seconds, up to {MAX_EXPIRATION}`, 0)
	end
	return seconds
end

local function sortRank(key)
	return if type(key) == "number" then 0 elseif type(key) == "string" then 1 else 2
end

-- Items are ordered by sort key, numbers before text before none, then by key.
local function comesBefore(a, b)
	local rankA, rankB = sortRank(a.sortKey), sortRank(b.sortKey)
	if rankA ~= rankB then
		return rankA < rankB
	elseif a.sortKey ~= b.sortKey then
		return a.sortKey < b.sortKey
	end
	return a.key < b.key
end

local function pastBound(item, bound, above)
	if bound == nil then
		return true
	elseif bound.key and bound.sortKey == nil then
		return if above then item.key > bound.key else item.key < bound.key
	elseif bound.key == nil then
		if sortRank(item.sortKey) == sortRank(bound.sortKey) and item.sortKey == bound.sortKey then
			return false
		end
		local edge = { sortKey = bound.sortKey, key = "" }
		return if above then comesBefore(edge, item) else comesBefore(item, edge)
	end
	return if above then comesBefore(bound, item) else comesBefore(item, bound)
end

return function(context)
	local spawn, wait, delay = context.task.spawn, context.task.wait, context.task.delay
	local random = Random.new(1)
	local skipped, serial = 0, 0
	local servers, stores = {}, {}

	local function now()
		return os.clock() + skipped
	end

	local function nextId()
		serial += 1
		return serial
	end

	local function trip()
		wait(random:NextNumber(0.01, 0.06))
	end

	-- A call of the server `from`: counted, late, refused when the test asked for
	-- that, and without an answer once that server is gone.
	local function called(from, name, act)
		return function(...)
			from.calls[name] = (from.calls[name] or 0) + 1
			trip()
			local failing = from.fail[name]
			if failing and failing > 0 then
				from.fail[name] = failing - 1
				error(`{name}: the test made this call fail`, 0)
			end
			local results = table.pack(act(...))
			trip()
			if from.gone then
				coroutine.yield()
			end
			return table.unpack(results, 1, results.n)
		end
	end

	local function itemsOf(kind, name)
		local id = `{kind}/{name}`
		stores[id] = stores[id] or {}
		return stores[id]
	end

	local function live(items, key)
		local item = items[key]
		if item and item.expires <= now() then
			items[key] = nil
			return nil
		end
		return item
	end

	local function put(items, key, value, sortKey, expires)
		items[key] = { key = key, value = value, sortKey = sortKey, expires = expires, version = nextId() }
	end

	-- Reads, lets the function decide and writes only what nobody changed since.
	local function update(items, key, decide)
		while true do
			local item = live(items, key)
			local version = item and item.version
			local value, sortKey, expires = decide(item)
			if value == nil then
				return nil
			end
			trip()
			local current = live(items, key)
			if (current and current.version) == version then
				put(items, key, value, sortKey, expires)
				return value, sortKey
			end
		end
	end

	local function memoryMap(from, kind, name)
		local items = itemsOf(kind, name)
		local sorted = kind == "SortedMap"
		local function write(key, value, expiration, sortKey)
			put(items, key, plain(value, `{kind} {name}/{key}`, MAX_VALUE), sortKey, now() + expiresIn(expiration, `{kind} {name}/{key}`))
			return true
		end
		local map = {
			GetAsync = called(from, "GetAsync", function(_, key)
				local item = live(items, key)
				if item then
					return plain(item.value, name, math.huge), item.sortKey
				end
				return nil
			end),
			SetAsync = called(from, "SetAsync", function(_, key, value, expiration, sortKey)
				return write(key, value, expiration, sortKey)
			end),
			RemoveAsync = called(from, "RemoveAsync", function(_, key)
				items[key] = nil
			end),
			UpdateAsync = called(from, "UpdateAsync", function(_, key, transform, expiration)
				expiresIn(expiration, `{kind} {name}/{key}`)
				return update(items, key, function(item)
					local value, sortKey = transform(item and plain(item.value, name, math.huge), item and item.sortKey)
					if value == nil then
						return nil
					end
					return plain(value, `{kind} {name}/{key}`, MAX_VALUE), if sorted then sortKey else nil, now() + expiration
				end)
			end),
		}
		local function all()
			local list = {}
			for key in table.clone(items) do
				table.insert(list, live(items, key))
			end
			table.sort(list, comesBefore)
			return list
		end
		if sorted then
			map.GetSizeAsync = called(from, "GetSizeAsync", function()
				return #all()
			end)
			map.GetRangeAsync = called(from, "GetRangeAsync", function(_, direction, count, lower, upper)
				assert(count >= 1 and count <= 200, "GetRangeAsync reads 1 to 200 items")
				local range, list = {}, all()
				local descending = direction == Enum.SortDirection.Descending
				for index = if descending then #list else 1, if descending then 1 else #list, if descending then -1 else 1 do
					local item = list[index]
					if #range < count and pastBound(item, lower, true) and pastBound(item, upper, false) then
						table.insert(range, { key = item.key, value = plain(item.value, name, math.huge), sortKey = item.sortKey })
					end
				end
				return range
			end)
		else
			map.ListItemsAsync = called(from, "ListItemsAsync", function(_, count)
				assert(count >= 1 and count <= 200, "ListItemsAsync reads pages of 1 to 200 items")
				local list, at = all(), 0
				local pages = { IsFinished = #list <= count }
				function pages.GetCurrentPage()
					local page = {}
					for index = at + 1, math.min(at + count, #list) do
						table.insert(page, { key = list[index].key, value = plain(list[index].value, name, math.huge) })
					end
					return page
				end
				pages.AdvanceToNextPageAsync = called(from, "ListItemsAsync", function()
					assert(not pages.IsFinished, "No pages to advance to")
					at += count
					pages.IsFinished = #list <= at + count
				end)
				return pages
			end)
		end
		return map
	end

	local function memoryQueue(from, name, invisible)
		local items = itemsOf("Queue", name)
		local function visible(hiddenToo)
			local found = {}
			for index = #items, 1, -1 do
				local item = items[index]
				if item.expires <= now() then
					table.remove(items, index)
				elseif hiddenToo or item.hiddenUntil <= now() then
					table.insert(found, 1, item)
				end
			end
			return found
		end
		return {
			AddAsync = called(from, "AddAsync", function(_, value, expiration, priority)
				local item = {
					value = plain(value, `Queue {name}`, MAX_VALUE),
					expires = now() + expiresIn(expiration, `Queue {name}`),
					priority = priority or 0,
					hiddenUntil = 0,
				}
				local index = #items
				while index > 0 and items[index].priority < item.priority do
					index -= 1
				end
				table.insert(items, index + 1, item)
			end),
			ReadAsync = called(from, "ReadAsync", function(_, count, allOrNothing, waitTimeout)
				assert(count >= 1 and count <= 100, "ReadAsync reads 1 to 100 items")
				local seconds = if waitTimeout == nil or waitTimeout < 0 then math.huge else waitTimeout
				local started = now()
				while true do
					local found = visible(false)
					if #found >= count or #found > 0 and not allOrNothing or now() - started >= seconds then
						if #found == 0 or #found < count and allOrNothing then
							return {}, nil
						end
						local id, values = `read-{nextId()}`, {}
						for index = 1, math.min(count, #found) do
							found[index].hiddenUntil, found[index].read = now() + (invisible or INVISIBLE), id
							values[index] = plain(found[index].value, name, math.huge)
						end
						return values, id
					end
					wait(math.min(READ_AGAIN, seconds))
				end
			end),
			RemoveAsync = called(from, "RemoveAsync", function(_, id)
				for index = #items, 1, -1 do
					if items[index].read == id then
						table.remove(items, index)
					end
				end
			end),
			GetSizeAsync = called(from, "GetSizeAsync", function(_, excludeInvisible)
				return #visible(not excludeInvisible)
			end),
		}
	end

	local function dataStore(from, name, scope)
		local items = itemsOf("DataStore", `{name}/{scope or "global"}`)
		local function write(key, value)
			put(items, key, plain(value, `DataStore {name}/{key}`, 4194304), nil, math.huge)
		end
		local function read(key)
			return items[key] and plain(items[key].value, name, math.huge)
		end
		return {
			GetAsync = called(from, "GetAsync", function(_, key)
				return read(key)
			end),
			SetAsync = called(from, "SetAsync", function(_, key, value)
				write(key, value)
			end),
			RemoveAsync = called(from, "RemoveAsync", function(_, key)
				local value = read(key)
				items[key] = nil
				return value
			end),
			UpdateAsync = called(from, "UpdateAsync", function(_, key, transform)
				return (update(items, key, function(item)
					local value = transform(item and plain(item.value, name, math.huge))
					return if value == nil then nil else plain(value, `DataStore {name}/{key}`, 4194304), nil, math.huge
				end))
			end),
			IncrementAsync = called(from, "IncrementAsync", function(_, key, delta)
				write(key, (read(key) or 0) + (delta or 1))
				return read(key)
			end),
		}
	end

	local function newPlayer(server, name, userId, joinData)
		local values = Instance.new("Configuration")
		local player = { Name = name, DisplayName = name, UserId = userId, PartyId = "", Parent = server.Players }
		function player.GetJoinData()
			return if joinData then plain(joinData, "The join data", math.huge) else {}
		end
		function player.Kick(_, message)
			server.log(`{name} was kicked{if message then `: {message}` else ""}`)
			server.leave(player)
		end
		function player.IsA(_, class)
			return class == "Player" or class == "Instance"
		end
		function player.IsDescendantOf()
			return player.Parent ~= nil
		end
		return setmetatable(player, {
			__index = function(_, key)
				local value = (values :: any)[key]
				return if type(value) == "function"
					then function(_, ...)
						return value(values, ...)
					end
					else value
			end,
			__tostring = function()
				return name
			end,
		})
	end

	local function messagingService(from)
		return {
			SubscribeAsync = called(from, "SubscribeAsync", function(_, topic, callback)
				from.topics[topic] = from.topics[topic] or {}
				local heard = from.topics[topic]
				heard[callback] = true
				return {
					Disconnect = function()
						heard[callback] = nil
					end,
				}
			end),
			PublishAsync = called(from, "PublishAsync", function(_, topic, message)
				message = plain(message, `MessagingService {topic}`, MAX_MESSAGE)
				local sent = os.time() + skipped
				for _, server in servers do
					spawn(function()
						trip()
						for callback in if server.gone then {} else table.clone(server.topics[topic] or {}) do
							spawn(callback, { Data = if type(message) == "table" then table.clone(message) else message, Sent = sent })
						end
					end)
				end
			end),
		}
	end

	-- A stand-in in front of `real`: what is in `own` first, then what it has.
	local function before(real, own)
		return setmetatable(own, {
			__index = function(_, key)
				local value = real[key]
				return if type(value) == "function"
					then function(_, ...)
						return value(real, ...)
					end
					else value
			end,
		})
	end

	local function newServer(options)
		options = options or {}
		local id = nextId()
		local present, closing = {}, {}
		local added, addedFor = signal(spawn)
		local removing, removingFor = signal(spawn)
		local server = { calls = {}, fail = {}, topics = {}, said = {}, gone = false }

		server.Players = before(game:GetService("Players"), {
			MaxPlayers = options.MaxPlayers or game:GetService("Players").MaxPlayers,
			PlayerAdded = added,
			PlayerRemoving = removing,
			GetPlayers = function()
				return table.clone(present)
			end,
			GetPlayerByUserId = function(_, userId)
				for _, player in present do
					if player.UserId == userId then
						return player
					end
				end
				return nil
			end,
			FindFirstChild = function(_, name)
				for _, player in present do
					if player.Name == name then
						return player
					end
				end
				return nil
			end,
		})
		function server.log(text)
			table.insert(server.said, text)
		end
		function server.join(name, userId, joinData)
			local player = newPlayer(server, name, userId or nextId(), joinData)
			table.insert(present, player)
			addedFor(player)
			return player
		end
		function server.leave(player)
			local index = table.find(present, player)
			if index then
				removingFor(player)
				table.remove(present, index)
				player.Parent = nil
			end
		end
		-- An ordered end: BindToClose runs, and what is under way still arrives.
		function server.close()
			for _, player in table.clone(present) do
				server.leave(player)
			end
			local open = #closing
			for _, callback in closing do
				spawn(function()
					callback(Enum.CloseReason.DeveloperShutdown)
					open -= 1
				end)
			end
			local started = os.clock()
			while open > 0 and os.clock() - started < 30 do
				wait()
			end
			server.gone = true
		end
		-- The process is gone at once: no BindToClose, no answer to an open call.
		function server.crash()
			server.gone = true
		end

		local fakes = {
			Players = server.Players,
			TeleportService = setmetatable({}, {
				__index = function(_, key)
					error(`server() has no TeleportService.{key}: hand the module the function that moves players, and in the test one that calls join(name, userId, joinData) of the other server`, 0)
				end,
			}),
			MessagingService = messagingService(server),
			MemoryStoreService = {
				GetHashMap = function(_, name)
					return memoryMap(server, "HashMap", name)
				end,
				GetSortedMap = function(_, name)
					return memoryMap(server, "SortedMap", name)
				end,
				GetQueue = function(_, name, invisible)
					return memoryQueue(server, name, invisible)
				end,
			},
			DataStoreService = {
				GetDataStore = function(_, name, scope)
					return dataStore(server, name, scope)
				end,
				GetGlobalDataStore = function()
					return dataStore(server, "", nil)
				end,
			},
			RunService = before(game:GetService("RunService"), {
				IsServer = function() return true end,
				IsClient = function() return false end,
				IsStudio = function() return false end,
				IsRunning = function() return true end,
				IsEdit = function() return false end,
			}),
		}
		server.game = before(game, {
			JobId = `server-{id}`,
			PlaceId = options.PlaceId or game.PlaceId,
			PrivateServerId = options.PrivateServerId or "",
			PrivateServerOwnerId = 0,
			GetService = function(_, name)
				return fakes[name] or game:GetService(name)
			end,
			BindToClose = function(_, callback)
				table.insert(closing, callback)
			end,
		})
		for name, service in fakes do
			server.game[name] = service
		end
		local load = context.load({
			game = server.game,
			os = setmetatable({ time = function(...)
				return if ... then os.time(...) else os.time() + skipped
			end, clock = now }, { __index = os }),
		})
		-- The module of that name, or the ModuleScript itself, as this server has it.
		function server.require(module)
			return if type(module) == "string" then context.module(module, load) else load(module)
		end
		table.insert(servers, server)
		return server
	end

	return newServer, function(seconds)
		skipped += seconds
	end
end
