local studioOwn = { CoreGui = true, CorePackages = true, PluginDebugService = true, PluginGuiService = true }
local stores = {
	{ "a distributed counter", "GetDistributedCounter%f[^%w_]" },
	{ "QueueService", "GetService%s*%(?%s*[\"']QueueService[\"']" },
	{ "PlayerDataService", "GetService%s*%(?%s*[\"']PlayerDataService[\"']" },
	{ "SavePlaceAsync", "AssetService[\"')%s]*:%s*SavePlaceAsync" },
	{ "CreatePlaceAsync", "AssetService[\"')%s]*:%s*CreatePlace" },
}
local web = {
	{ "PostAsync", "%f[%w_]PostAsync%f[^%w_]" },
	{ "RequestAsync", "%f[%w_]RequestAsync%f[^%w_]" },
	{ "CreateWebStreamClient", "CreateWebStreamClient%f[^%w_]" },
}
local readable, enabled = pcall(function() return game:GetService("HttpService").HttpEnabled end)
local kinds = if readable and not enabled then { stores } else { stores, web }
local found = { {}, {} }
local function blank(text) return (string.gsub(text, "[^\n]", "")) end
for _, service in game:GetChildren() do
	local named, class = pcall(function() return service.ClassName end)
	if not named or studioOwn[class] then continue end
	for _, item in service:GetDescendants() do
		local ok, source = pcall(function()
			return if item:IsA("LuaSourceContainer") then item.Source else nil
		end)
		if not ok or source == nil then continue end
		source = string.gsub(source, "(%-%-%[(=*)%[.-%]%2%])", blank)
		source = string.gsub(source, "%-%-[^\n]*", "")
		for index, uses in kinds do
			for _, use in uses do
				local at = string.find(source, use[2])
				if not at then continue end
				local _, lines = string.gsub(string.sub(source, 1, at), "\n", "")
				table.insert(found[index], `{item:GetFullName()}:{lines + 1} uses {use[1]}`)
			end
		end
	end
end
local published = game.PlaceId > 0 and game.GameId > 0
return { table.concat(found[1], "; "), table.concat(found[2], "; "), if published then string.format("%d", game.GameId) else "", string.format("%d", game:GetService("StudioService"):GetUserId()) }
