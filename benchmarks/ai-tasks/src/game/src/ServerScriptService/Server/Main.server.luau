local Players = game:GetService("Players")
local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Shared.Config)
local CoinService = require(script.Parent.CoinService)
local DataService = require(script.Parent.DataService)
local ItemService = require(script.Parent.ItemService)
local ShopService = require(script.Parent.ShopService)

local function onPlayerAdded(player: Player)
	player.CharacterAdded:Connect(function()
		ItemService.apply(player)
	end)
	DataService.load(player)
	ItemService.apply(player)
end

Players.PlayerAdded:Connect(onPlayerAdded)
for _, player in Players:GetPlayers() do
	task.spawn(onPlayerAdded, player)
end

Players.PlayerRemoving:Connect(DataService.unload)

game:BindToClose(DataService.unloadAll)

ShopService.start()
CoinService.start()

while true do
	task.wait(Config.AutosaveInterval)
	for _, player in Players:GetPlayers() do
		DataService.save(player)
	end
end
