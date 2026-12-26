local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Items = require(ReplicatedStorage.Shared.Items)
local DataService = require(script.Parent.DataService)
local ItemService = require(script.Parent.ItemService)

local Remotes = ReplicatedStorage.Remotes

local ShopService = {}

local function buy(player: Player, itemId: unknown): (boolean, string)
	local item = typeof(itemId) == "string" and Items.byId[itemId]
	if not item then
		return false, "That item doesn't exist."
	end
	if not DataService.spendCoins(player, item.price) then
		return false, "You don't have enough coins."
	end
	DataService.addItem(player, item.id, 1)
	return true, `You bought a {item.name}!`
end

function ShopService.start()
	Remotes.BuyItem.OnServerInvoke = buy
	Remotes.GetData.OnServerInvoke = DataService.get
	Remotes.EquipItem.OnServerEvent:Connect(ItemService.equip)
end

return ShopService
