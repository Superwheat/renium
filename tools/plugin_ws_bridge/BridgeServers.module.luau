-- Servers of the game inside one Edit chunk: every `server()` loads the game's
-- modules apart from the others, and all of them share memory stores, data
-- stores, messages, purchases, badges and teleports that exist only for this
-- chunk. None of these asks Roblox for anything.
local HttpService = game:GetService("HttpService")

local MAX_EXPIRATION = 3888000
local MAX_VALUE = 32768
local MAX_MESSAGE = 1024
local INVISIBLE = 30
local ROUTES = { "ReservedServerId", "VipServerId", "ReservedServerAccessCode", "ShouldReserveServer", "ServerInstanceId" }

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

local function copy(value)
	if type(value) ~= "table" then
		return value
	end
	local copied = {}
	for key, item in value do
		copied[key] = copy(item)
	end
	return copied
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

local NAME = "%f[%w_%.:][%a_]"
-- The module's calls on a real object cannot be answered in its place, so the
-- one that tells the time goes through a global. So does what gives a real object
-- one of these players, which are none to Roblox.
local function throughGlobals(source)
	for method, global in { ["GetServerTimeNow%(%)"] = "serverTimeNow(%s)", ["FireClient%("] = "fireClient(%s, " } do
		if not string.find(source, ":" .. method) then
			continue
		end
		for calls = 0, 3 do
			local receiver = NAME .. string.rep("[%w_%.:]*%b()", calls) .. "[%w_%.]*"
			source = string.gsub(source, `()({receiver}):{method}`, function(at, object)
				local defines = string.find(string.sub(source, math.max(at - 12, 1), at - 1), "function%s+$")
				return if defines then nil else string.format(global, object)
			end)
		end
	end
	return (string.gsub(source, `({NAME}[%w_%.]*)(%.Parent%s*=%s*)([%a_][%w_%.]*)()`, function(object, sets, parent, after)
		local goesOn = string.find(source, "^[ \t]*[%(%[:{\"'`]", after)
		return if goesOn or parent == "if" or parent == "not" then nil else `{object}{sets}bodyOf({parent}, {object})`
	end))
end

-- Whether the test asked for this in `counts`, which holds how often still.
local function due(counts, what)
	local left = counts[what] or 0
	if left > 0 then
		counts[what] = left - 1
	end
	return left > 0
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
	local spawn, wait = context.task.spawn, context.task.wait
	local random = Random.new(1)
	local skipped, serial = 0, 0
	local servers, stores = {}, {}
	local receipts, badges, reserved = {}, {}, {}
	local newServer
	-- The instance that holds what the game puts into a player.
	local bodies = setmetatable({}, { __mode = "k" })

	local function now()
		return os.clock() + skipped
	end

	local function dateNow()
		return DateTime.fromUnixTimestampMillis(DateTime.now().UnixTimestampMillis + math.floor(skipped * 1000))
	end

	local function nextId()
		serial += 1
		return serial
	end

	local function trip()
		wait(random:NextNumber(0.01, 0.06))
	end

	-- Nothing runs on in a server that is gone.
	local function alive(server)
		if server.gone then
			coroutine.yield()
		end
	end

	-- A call of the server `from`: counted, late, refused or left without its
	-- answer when the test asked for that.
	local function called(from, name, act)
		return function(...)
			alive(from)
			from.calls[name] = (from.calls[name] or 0) + 1
			trip()
			if due(from.fail, name) then
				error(`{name}: the test made this call fail`, 0)
			end
			local results = table.pack(act(...))
			trip()
			alive(from)
			if due(from.lose, name) then
				error(`{name}: the test lost the answer of this call`, 0)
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
		key = tostring(key)
		local item = items[key]
		if item and item.expires <= now() then
			items[key] = nil
			return nil
		end
		return item
	end

	local function put(items, key, value, sortKey, expires)
		key = tostring(key)
		items[key] = { key = key, value = value, sortKey = sortKey, expires = expires, version = nextId() }
	end

	-- Reads, lets the function decide and writes only what nobody changed since.
	local function update(from, items, key, decide)
		while true do
			alive(from)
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
				return copy(value), sortKey
			end
		end
	end

	local function pagesOf(from, name, list, count)
		local at = 0
		local pages = { IsFinished = #list <= count }
		function pages.GetCurrentPage()
			local page = {}
			for index = at + 1, math.min(at + count, #list) do
				table.insert(page, { key = list[index].key, value = copy(list[index].value) })
			end
			return page
		end
		pages.AdvanceToNextPageAsync = called(from, name, function()
			assert(not pages.IsFinished, "No pages to advance to")
			at += count
			pages.IsFinished = #list <= at + count
		end)
		return pages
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
					return copy(item.value), item.sortKey
				end
				return nil
			end),
			SetAsync = called(from, "SetAsync", function(_, key, value, expiration, sortKey)
				return write(key, value, expiration, sortKey)
			end),
			RemoveAsync = called(from, "RemoveAsync", function(_, key)
				items[tostring(key)] = nil
			end),
			UpdateAsync = called(from, "UpdateAsync", function(_, key, transform, expiration)
				expiresIn(expiration, `{kind} {name}/{key}`)
				return update(from, items, key, function(item)
					local value, sortKey = transform(item and copy(item.value), item and item.sortKey)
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
						table.insert(range, { key = item.key, value = copy(item.value), sortKey = item.sortKey })
					end
				end
				return range
			end)
		else
			map.ListItemsAsync = called(from, "ListItemsAsync", function(_, count)
				assert(count >= 1 and count <= 200, "ListItemsAsync reads pages of 1 to 200 items")
				return pagesOf(from, "ListItemsAsync", all(), count)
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
					alive(from)
					local found = visible(false)
					if #found >= count or #found > 0 and not allOrNothing or now() - started >= seconds then
						if #found == 0 or #found < count and allOrNothing then
							return {}, nil
						end
						local id, values = `read-{nextId()}`, {}
						for index = 1, math.min(count, #found) do
							found[index].hiddenUntil, found[index].read = now() + (invisible or INVISIBLE), id
							values[index] = copy(found[index].value)
						end
						return values, id
					end
					wait()
				end
			end),
			RemoveAsync = called(from, "RemoveAsync", function(_, id)
				for index = #items, 1, -1 do
					if items[index].read == id and items[index].hiddenUntil > now() then
						table.remove(items, index)
					end
				end
			end),
			GetSizeAsync = called(from, "GetSizeAsync", function(_, excludeInvisible)
				return #visible(not excludeInvisible)
			end),
		}
	end

	local function dataStore(from, name, scope, ordered)
		local kind = if ordered then "OrderedDataStore" else "DataStore"
		local items = itemsOf(kind, `{name}/{scope or "global"}`)
		local function kept(key, value)
			if ordered and (type(value) ~= "number" or value % 1 ~= 0) then
				error(`{kind} {name}/{key} takes whole numbers; this one is {value}`, 0)
			end
			return plain(value, `{kind} {name}/{key}`, 4194304)
		end
		local function read(key)
			local item = live(items, key)
			return item and copy(item.value)
		end
		local store = {
			GetAsync = called(from, "GetAsync", function(_, key)
				return read(key)
			end),
			SetAsync = called(from, "SetAsync", function(_, key, value)
				put(items, key, kept(key, value), nil, math.huge)
			end),
			RemoveAsync = called(from, "RemoveAsync", function(_, key)
				local value = read(key)
				items[tostring(key)] = nil
				return value
			end),
			UpdateAsync = called(from, "UpdateAsync", function(_, key, transform)
				return (update(from, items, key, function(item)
					local value = transform(item and copy(item.value))
					return if value == nil then nil else kept(key, value), nil, math.huge
				end))
			end),
			IncrementAsync = called(from, "IncrementAsync", function(_, key, delta)
				put(items, key, kept(key, (read(key) or 0) + (delta or 1)), nil, math.huge)
				return read(key)
			end),
		}
		if ordered then
			store.GetSortedAsync = called(from, "GetSortedAsync", function(_, ascending, count, lowest, highest)
				count = count or 50
				assert(count >= 1 and count <= 100, "GetSortedAsync reads pages of 1 to 100 entries")
				local list = {}
				for _, item in items do
					if item.value >= (lowest or -math.huge) and item.value <= (highest or math.huge) then
						table.insert(list, item)
					end
				end
				table.sort(list, function(a, b)
					if a.value == b.value then
						return a.key < b.key
					end
					return (a.value < b.value) == ascending
				end)
				return pagesOf(from, "GetSortedAsync", list, count)
			end)
		end
		return store
	end

	local function badgeService(from)
		local function datesOf(userId)
			badges[userId] = badges[userId] or {}
			return badges[userId]
		end
		local service = {
			AwardBadgeAsync = called(from, "AwardBadgeAsync", function(_, userId, id)
				local dates = datesOf(userId)
				if dates[id] or not from.Players:GetPlayerByUserId(userId) then
					return false
				end
				dates[id] = dateNow()
				return true
			end),
			UserHasBadgeAsync = called(from, "UserHasBadgeAsync", function(_, userId, id)
				return datesOf(userId)[id] ~= nil
			end),
			CheckUserBadgesAsync = called(from, "CheckUserBadgesAsync", function(_, userId, ids)
				local found = {}
				for _, id in ids do
					if datesOf(userId)[id] then
						table.insert(found, id)
					end
				end
				return found
			end),
			GetUserBadgesAsync = called(from, "GetUserBadgesAsync", function(_, userId, ids)
				local found = {}
				for _, id in ids do
					if datesOf(userId)[id] then
						table.insert(found, { BadgeId = id, AwardedDate = datesOf(userId)[id] })
					end
				end
				return found
			end),
			GetBadgeInfoAsync = called(from, "GetBadgeInfoAsync", function(_, id)
				return { Name = `Badge {id}`, Description = "", IconImageId = 0, IsEnabled = true }
			end),
		}
		service.AwardBadge, service.UserHasBadge = service.AwardBadgeAsync, service.UserHasBadgeAsync
		return service
	end

	local function newPlayer(server, name, userId, joinData)
		local values = Instance.new("Configuration")
		local player = { Name = name, DisplayName = name, UserId = userId, PartyId = "", Parent = server.Players }
		function player.GetJoinData()
			return copy(joinData or {})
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
		bodies[player] = values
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
							spawn(callback, { Data = copy(message), Sent = sent })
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

	-- Where a teleport ends: the server with that id, else a new one that starts
	-- as the first of its place did. A JobId nobody has gives none.
	local function serverFor(from, placeId, count, private, jobId)
		local like = nil
		for _, server in servers do
			if server.game.PlaceId ~= placeId then
				continue
			end
			like = like or server.options
			local room = server.Players.MaxPlayers - #server.Players:GetPlayers()
			local wanted = if jobId then server.game.JobId == jobId else private or server ~= from and room >= count
			if wanted and not server.gone and server.game.PrivateServerId == (private or "") then
				return server
			end
		end
		if jobId then
			return nil
		end
		like = table.clone(like or {})
		like.PlaceId, like.PrivateServerId = placeId, private
		return newServer(like)
	end

	local function teleportService(from)
		local failed, failedFor = signal(spawn)
		local function reserve()
			local id = nextId()
			local code = `access-code-{id}`
			reserved[code] = `reserved-{id}`
			return code, reserved[code]
		end
		local function move(placeId, players, route, data)
			if #players < 1 or #players > 50 then
				error(`a teleport takes 1 to 50 players, not {#players}`, 0)
			end
			local members = {}
			for index, player in players do
				if player.Parent ~= from.Players then
					error(`{player} is not in this server, which cannot teleport them`, 0)
				end
				members[index] = player.UserId
			end
			local code = route.ReservedServerAccessCode or route.ShouldReserveServer and reserve()
			if code and not reserved[code] then
				error(`no server is reserved with the access code {code}`, 0)
			end
			local private = route.ReservedServerId or route.VipServerId or code and reserved[code]
			local target = serverFor(from, placeId, #players, private, route.ServerInstanceId)
			local joinData = copy({
				SourceGameId = game.GameId,
				SourcePlaceId = from.game.PlaceId,
				Members = if #players > 1 then members else nil,
				TeleportData = data,
			})
			for _, player in players do
				spawn(function()
					trip()
					if from.gone or player.Parent == nil then
						return
					end
					local problem = if due(from.fail, player)
						then "Failure"
						elseif target == nil or target.gone then "GameEnded"
						elseif #target.Players:GetPlayers() >= target.Players.MaxPlayers then "GameFull"
						else nil
					if problem == nil then
						from.leave(player)
						trip()
						if not target.gone then
							target.join(player.Name, player.UserId, joinData)
						end
						return
					end
					local again = Instance.new("TeleportOptions")
					if data ~= nil then
						again:SetTeleportData(data)
					end
					if code then
						again.ReservedServerAccessCode = code
					elseif route.ReservedServerId then
						again.ReservedServerId = private
					elseif route.VipServerId then
						again.VipServerId = private
					elseif #players > 1 or route.ServerInstanceId then
						again.ServerInstanceId = route.ServerInstanceId or target.game.JobId
					end
					failedFor(player, Enum.TeleportResult[problem], `the teleport of {player} failed: {problem}`, placeId, again)
				end)
			end
			return target, private, code
		end
		return before(game:GetService("TeleportService"), {
			TeleportInitFailed = failed,
			TeleportAsync = called(from, "TeleportAsync", function(_, placeId, players, options)
				local route, routes = {}, {}
				for _, name in if options then ROUTES else {} do
					local value = options[name]
					if value and value ~= "" then
						route[name] = value
						table.insert(routes, name)
					end
				end
				if #routes > 1 then
					error(`Incompatible Parameters: only one of {table.concat(routes, " and ")} can say where to`, 0)
				end
				local _, private, code = move(placeId, players, route, options and options:GetTeleportData())
				return if private then { PrivateServerId = private, ReservedServerAccessCode = code or "" } else nil
			end),
			ReserveServerAsync = called(from, "ReserveServerAsync", reserve),
			ReserveServer = called(from, "ReserveServer", reserve),
			Teleport = called(from, "Teleport", function(_, placeId, player, data)
				move(placeId, { player }, {}, data)
			end),
			TeleportToPlaceInstance = called(from, "TeleportToPlaceInstance", function(_, placeId, jobId, player, _, data)
				move(placeId, { player }, { ServerInstanceId = jobId }, data)
			end),
			TeleportToPrivateServer = called(from, "TeleportToPrivateServer", function(_, placeId, code, players, _, data)
				move(placeId, players, { ReservedServerAccessCode = code }, data)
			end),
			TeleportPartyAsync = called(from, "TeleportPartyAsync", function(_, placeId, players, data)
				return move(placeId, players, {}, data).game.JobId
			end),
			GetPlayerPlaceInstanceAsync = called(from, "GetPlayerPlaceInstanceAsync", function(_, userId)
				for _, server in servers do
					if not server.gone and server.Players:GetPlayerByUserId(userId) then
						return server == from, "", server.game.PlaceId, server.game.JobId
					end
				end
				error(`the user {userId} is on no server`, 0)
			end),
		})
	end

	-- ProcessReceipt for one purchase; whether it is acknowledged now.
	local function process(server, receipt)
		while rawget(server.game.MarketplaceService, "ProcessReceipt") == nil do
			wait()
			alive(server)
		end
		server.calls.ProcessReceipt = (server.calls.ProcessReceipt or 0) + 1
		local decision = server.game.MarketplaceService.ProcessReceipt(table.clone(receipt))
		trip()
		if not server.gone and not due(server.lose, "ProcessReceipt") and decision == Enum.ProductPurchaseDecision.PurchaseGranted then
			receipts[receipt.PurchaseId] = nil
		end
		return receipts[receipt.PurchaseId] == nil
	end

	local function processOpen(server, player)
		for _, receipt in receipts do
			if receipt.PlayerId == player.UserId then
				spawn(process, server, receipt)
			end
		end
	end

	function newServer(options)
		options = options or {}
		local id = nextId()
		local present, closing = {}, {}
		local added, addedFor = signal(spawn)
		local removing, removingFor = signal(spawn)
		local server = { options = options, calls = {}, fail = {}, lose = {}, topics = {}, said = {}, gone = false }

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
			processOpen(server, player)
			return player
		end
		-- The player pays for a developer product. A receipt that nobody
		-- acknowledges comes again with the next purchase and the next join.
		function server.buy(player, productId, robux)
			if rawget(server.game.MarketplaceService, "ProcessReceipt") == nil then
				error("no module of this server has set MarketplaceService.ProcessReceipt yet", 0)
			end
			processOpen(server, player)
			local receipt = {
				PurchaseId = `purchase-{nextId()}`,
				PlayerId = player.UserId,
				ProductId = productId,
				PlaceIdWherePurchased = server.game.PlaceId,
				CurrencySpent = robux or 0,
				CurrencyType = Enum.CurrencyType.Robux,
			}
			receipts[receipt.PurchaseId] = receipt
			return process(server, receipt)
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
			TeleportService = teleportService(server),
			BadgeService = badgeService(server),
			MarketplaceService = before(game:GetService("MarketplaceService"), {}),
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
				GetOrderedDataStore = function(_, name, scope)
					return dataStore(server, name, scope, true)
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
			PrivateServerOwnerId = options.PrivateServerOwnerId or 0,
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
		-- The waits of a server end by the skipped time too, and never once it is gone.
		local function sleep(seconds)
			local started = now()
			repeat
				wait()
				alive(server)
			until now() - started >= (seconds or 0)
			return now() - started
		end
		local function later(seconds, callback, ...)
			return spawn(function(...)
				sleep(seconds)
				callback(...)
			end, ...)
		end
		local load = context.load({
			game = server.game,
			task = setmetatable({ wait = sleep, delay = later }, { __index = context.task }),
			wait = sleep,
			delay = later,
			time = now,
			tick = function()
				return tick() + skipped
			end,
			os = setmetatable({
				time = function(...)
					return if ... then os.time(...) else os.time() + skipped
				end,
				date = function(format, time)
					return os.date(format, time or os.time() + skipped)
				end,
				clock = now,
			}, { __index = os }),
			DateTime = setmetatable({ now = dateNow }, { __index = DateTime }),
			serverTimeNow = function()
				return dateNow().UnixTimestampMillis / 1000
			end,
			bodyOf = function(parent, object)
				return if typeof(object) == "Instance" then bodies[parent] or parent else parent
			end,
			Instance = setmetatable({
				new = function(class, parent)
					local instance = Instance.new(class)
					instance.Parent = bodies[parent] or parent
					return instance
				end,
			}, { __index = Instance }),
			fireClient = function(remote, player, ...)
				if not bodies[player] or typeof(remote) ~= "Instance" then
					return remote:FireClient(player, ...)
				end
			end,
		}, throughGlobals)
		-- The module of that name, or the ModuleScript itself, as this server has it.
		function server.require(module)
			return if type(module) == "string" then context.module(module, load) else load(module)
		end
		table.insert(servers, server)
		if options.run then
			spawn(options.run, server)
		end
		return server
	end

	-- A new server, or for a player the one they are on now.
	return function(options)
		local name = if type(options) == "table" then options.Name else options
		if name == nil then
			return newServer(options)
		end
		for _, server in servers do
			if not server.gone and server.Players:FindFirstChild(name) then
				return server
			end
		end
		return nil
	end, function(seconds)
		skipped += seconds
	end
end
