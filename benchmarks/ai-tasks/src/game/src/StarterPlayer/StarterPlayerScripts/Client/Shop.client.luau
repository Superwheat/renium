local Players = game:GetService("Players")
local ReplicatedStorage = game:GetService("ReplicatedStorage")

local DataClient = require(script.Parent.DataClient)
local Items = require(ReplicatedStorage.Shared.Items)

local Remotes = ReplicatedStorage.Remotes

local shop = Players.LocalPlayer:WaitForChild("PlayerGui"):WaitForChild("Shop")
local window = shop:WaitForChild("Window")
local template = window.Grid.Template
template.Parent = nil

local cards = {}
local latest = { coins = 0, items = {}, equipped = nil }
local messageId = 0

local function showMessage(text: string)
	messageId += 1
	local id = messageId
	window.Message.Text = text
	task.delay(3, function()
		if messageId == id then
			window.Message.Text = ""
		end
	end)
end

local function refresh(data)
	latest = data
	window.Balance.Text = `{data.coins} coins`
	for _, item in Items.list do
		local card = cards[item.id]
		local owned = data.items[item.id] or 0
		card.Owned.Text = `Owned: {owned}`
		card.Equip.Visible = owned > 0
		card.Equip.Text = if data.equipped == item.id then "Unequip" else "Equip"
		card.Buy.BackgroundColor3 = if data.coins >= item.price then Color3.fromRGB(46, 184, 92) else Color3.fromRGB(110, 116, 128)
	end
end

for order, item in Items.list do
	local card = template:Clone()
	card.Name = item.id
	card.LayoutOrder = order
	card.Title.Text = item.name
	card.Description.Text = item.description
	card.Icon.BackgroundColor3 = item.color
	card.Buy.Text = `Buy for {item.price}`
	card.Buy.Activated:Connect(function()
		local _, message = Remotes.BuyItem:InvokeServer(item.id)
		showMessage(message)
	end)
	card.Equip.Activated:Connect(function()
		Remotes.EquipItem:FireServer(if latest.equipped == item.id then nil else item.id)
	end)
	card.Parent = window.Grid
	cards[item.id] = card
end

window.Close.Activated:Connect(function()
	shop.Enabled = false
end)

DataClient.observe(refresh)
