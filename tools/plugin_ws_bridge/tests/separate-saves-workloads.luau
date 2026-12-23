local fs = require("@lune/fs")
local luau = require("@lune/luau")

local scan = luau.compile(fs.readFile("tools/renium/src/studio/automation/saves/uses.luau"))

local function scanned(scripts, http)
	local function service(class, own)
		local items = {}
		for name, source in own do
			items[#items + 1] = setmetatable({
				IsA = function()
					return true
				end,
				GetFullName = function()
					return `{class}.{name}`
				end,
			}, {
				__index = function()
					return assert(source, "The current thread cannot read 'Source'")
				end,
			})
		end
		return {
			ClassName = class,
			GetDescendants = function()
				return items
			end,
		}
	end
	local game = {
		PlaceId = 7,
		GameId = if http then 90071992547409 else 0,
		GetChildren = function()
			return {
				service("ServerScriptService", scripts),
				service("PluginDebugService", { Plugin = "HttpService:PostAsync(url)" }),
			}
		end,
		GetService = function(_, name)
			if name == "StudioService" then
				return {
					GetUserId = function()
						return 71234567890
					end,
				}
			end
			return setmetatable({}, {
				__index = function()
					return assert(http, "HttpEnabled cannot be read").enabled
				end,
			})
		end,
	}
	local found = luau.load(scan, { environment = { game = game }, injectGlobals = true })()
	assert(found[3] == (if http then "90071992547409" else ""), found[3])
	assert(found[4] == "71234567890", found[4])
	return found[1], found[2]
end

for source, expected in {
	["local n = 1\nstore:GetDistributedCounter('Sold')"] = "ServerScriptService.A:2 uses a distributed counter",
	["local queue = game:GetService('QueueService')"] = "ServerScriptService.A:1 uses QueueService",
	['game:GetService("PlayerDataService")'] = "ServerScriptService.A:1 uses PlayerDataService",
	["--[[\nold\n]]\ngame:GetService('AssetService'):SavePlaceAsync()"] = "ServerScriptService.A:4 uses SavePlaceAsync",
	["AssetService:CreatePlaceInPlayerInventoryAsync(player, name, id)"] = "ServerScriptService.A:1 uses CreatePlaceAsync",
	["local QueueService = require(script.QueueService)\nPlots:SavePlaceAsync()"] = "",
	["-- store:GetDistributedCounter('Sold')\n--[==[ game:GetService('QueueService') ]==]"] = "",
	["local d = game:GetService('DataStoreService'):GetOrderedDataStore('Top')"] = "",
} do
	local stores, web = scanned({ A = source, Locked = false }, { enabled = true })
	assert(stores == expected, `{source}: {stores}`)
	assert(web == "", `{source}: {web}`)
end

local sends = { Shop = "\nHttpService:PostAsync(url, body)", Own = "MyRequestAsyncer() -- RequestAsync" }
for _, case in {
	{ { enabled = true }, "ServerScriptService.Shop:2 uses PostAsync" },
	{ { enabled = false }, "" },
	{ false, "ServerScriptService.Shop:2 uses PostAsync" },
} do
	local stores, web = scanned(sends, case[1])
	assert(stores == "" and web == case[2], web)
end
