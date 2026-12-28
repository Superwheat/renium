-- Stands in for DataStoreService while a game is scored, so every game starts with empty saves and leaves none behind.
-- It behaves like Roblox's: calls take a moment, values are copied, what Roblox cannot store is an error.
-- Each write is printed; play.py carries the contents over to the next start of the same game.
local HttpService = game:GetService("HttpService")
local LATENCY = 0.15
local FILLER = string.rep("-", 1000) -- Studio holds the last lines of its log back until enough follows them
local run, writes = script:GetAttribute("Run"), 0
local held = script:FindFirstChild("Held")
local data = if held and held.Value ~= "" then HttpService:JSONDecode(held.Value) else {}

local function check(value, path)
	local kind = typeof(value)
	if kind == "table" then
		local numbers, names = 0, 0
		for k, v in value do
			if type(k) == "number" then numbers += 1 elseif type(k) == "string" then names += 1 else error(`104: Cannot store Dictionary with a {typeof(k)} key at {path}`, 0) end
			check(v, path .. "." .. tostring(k))
		end
		if numbers > 0 and (names > 0 or numbers ~= #value) then error(`104: Cannot store mixed or sparse tables at {path}`, 0) end
	elseif kind == "number" then
		if value ~= value or math.abs(value) == math.huge then error(`104: Cannot store {value} at {path}`, 0) end
	elseif kind ~= "string" and kind ~= "boolean" and kind ~= "nil" and kind ~= "buffer" then
		error(`104: Cannot store {kind} in data store at {path}`, 0)
	end
end
local function copy(value) return if type(value) == "table" then HttpService:JSONDecode(HttpService:JSONEncode(value)) else value end
local function keyOf(key)
	assert(type(key) == "string" or type(key) == "number", "Argument 1 missing or nil")
	key = tostring(key)
	if key == "" then error("102: Key name can't be empty.", 0) end
	if #key > 50 then error("103: Key name exceeds the 50 character limit.", 0) end
	return key
end

local function store(name)
	local self, listeners = {}, {}
	local function put(key, value)
		data[name] = data[name] or {}
		data[name][key] = value
		writes += 1
		print("TESTSTORE " .. HttpService:JSONEncode({ run = run, n = writes, s = name, k = key, v = value, gone = value == nil }))
		for i = 1, 16 do print(i, FILLER) end
		for _, f in listeners[key] or {} do task.spawn(f, copy(value)) end
	end
	local function info() return { CreatedTime = 0, UpdatedTime = 0, Version = "1", GetUserIds = function() return {} end, GetMetadata = function() return {} end } end
	function self:GetAsync(key) key = keyOf(key) task.wait(LATENCY) return copy(data[name] and data[name][key]), info() end
	function self:SetAsync(key, value) key = keyOf(key) assert(value ~= nil, "Argument 2 missing or nil") check(value, key) value = copy(value) task.wait(LATENCY) put(key, value) return "1" end
	function self:UpdateAsync(key, change)
		key = keyOf(key)
		task.wait(LATENCY)
		local value = change(copy(data[name] and data[name][key]), info())
		if value == nil then return nil end
		check(value, key)
		value = copy(value)
		put(key, value)
		return copy(value), info()
	end
	function self:IncrementAsync(key, by) key = keyOf(key) task.wait(LATENCY) local value = ((data[name] and data[name][key]) or 0) + (by or 1) put(key, value) return value end
	function self:RemoveAsync(key) key = keyOf(key) task.wait(LATENCY) local old = data[name] and data[name][key] put(key, nil) return old end
	function self:OnUpdate(key, f) listeners[key] = listeners[key] or {} table.insert(listeners[key], f) return { Disconnect = function() end } end
	return setmetatable(self, { __index = function(_, k) error("TESTSTORE MISSING DataStore." .. tostring(k), 0) end })
end

local stores = {}
local service = { AutomaticRetry = true, Name = "DataStoreService", ClassName = "DataStoreService" }
function service:GetDataStore(name, scope)
	assert(type(name) == "string" and name ~= "" and #name <= 50, "DataStore name must be 1 to 50 characters")
	local full = if scope and scope ~= "global" and scope ~= "" then name .. "/" .. scope else name
	stores[full] = stores[full] or store(full)
	return stores[full]
end
function service:GetOrderedDataStore(name, scope) return service:GetDataStore("ordered " .. name, scope) end
function service:GetGlobalDataStore() return service:GetDataStore("global") end
function service:GetRequestBudgetForRequestType() return 100 end
function service:IsA(class) return class == "DataStoreService" or class == "Instance" end
return setmetatable(service, { __index = function(_, k) error("TESTSTORE MISSING DataStoreService." .. tostring(k), 0) end })
