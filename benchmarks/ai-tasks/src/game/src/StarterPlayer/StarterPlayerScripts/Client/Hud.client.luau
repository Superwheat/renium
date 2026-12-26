local Players = game:GetService("Players")

local DataClient = require(script.Parent.DataClient)

local playerGui = Players.LocalPlayer:WaitForChild("PlayerGui")
local hud = playerGui:WaitForChild("Hud")
local shop = playerGui:WaitForChild("Shop")

DataClient.observe(function(data)
	hud.Coins.Amount.Text = tostring(data.coins)
end)

hud.ShopButton.Activated:Connect(function()
	shop.Enabled = not shop.Enabled
end)
