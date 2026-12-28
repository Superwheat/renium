-- In Edit, on a copy of the game: puts the test store in the place of DataStoreService. Returns what it changed.
local changed, left = {}, {}
local old = game:GetService("ServerStorage"):FindFirstChild("TestStore")
if old then old:Destroy() end
local module = Instance.new("ModuleScript")
module.Name = "TestStore"
module.Source = STORE_SOURCE
local held = Instance.new("StringValue")
held.Name = "Held"
held.Parent = module
module.Parent = game:GetService("ServerStorage")
local NEW = 'require(game:GetService("ServerStorage"):WaitForChild("TestStore"))'
for _, d in game:GetDescendants() do
	local ok, is = pcall(function() return d:IsA("LuaSourceContainer") and d ~= module end)
	if ok and is then
		local source = d.Source
		if source:find("DataStoreService", 1, true) then
			local new = source:gsub("[%w_]+%s*:%s*GetService%s*%(?%s*[\"']DataStoreService[\"']%s*%)?", function(all) return if all:match("^game") or all:match("^Game") then NEW else nil end)
			if new == source then new = source:gsub("game%.DataStoreService", function() return NEW end) end
			if new ~= source then d.Source = new table.insert(changed, d:GetFullName()) else table.insert(left, d:GetFullName()) end
		end
	end
end
return { changed = changed, left = left }
