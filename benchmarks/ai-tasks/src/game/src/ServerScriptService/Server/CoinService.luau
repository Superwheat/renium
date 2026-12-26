local Players = game:GetService("Players")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")

local Config = require(ReplicatedStorage.Shared.Config)
local DataService = require(script.Parent.DataService)

local coinTemplate = ReplicatedStorage.Assets.Coin
local coinFolder = workspace.Coins
local random = Random.new()

local CoinService = {}

local function randomSpot(): CFrame
	local area = Config.CoinArea
	return CFrame.new(random:NextNumber(-area, area), Config.CoinHeight, random:NextNumber(-area, area))
end

local function spawnCoin()
	local coin = coinTemplate:Clone()
	coin:PivotTo(randomSpot())
	coin.Parent = coinFolder

	local removed = false
	local spin = RunService.Heartbeat:Connect(function(deltaTime)
		coin:PivotTo(coin:GetPivot() * CFrame.Angles(0, Config.CoinSpinSpeed * deltaTime, 0))
	end)

	local function remove()
		if removed then
			return
		end
		removed = true
		spin:Disconnect()
		coin:Destroy()
		spawnCoin()
	end

	coin.Hitbox.Touched:Connect(function(hit)
		local player = Players:GetPlayerFromCharacter(hit.Parent)
		if removed or not player or not DataService.get(player) then
			return
		end
		DataService.addCoins(player, Config.CoinValue)
		remove()
	end)

	task.delay(Config.CoinLifetime * random:NextNumber(0.5, 1.5), remove)
end

function CoinService.start()
	for _ = 1, Config.CoinCount do
		spawnCoin()
	end
end

return CoinService
