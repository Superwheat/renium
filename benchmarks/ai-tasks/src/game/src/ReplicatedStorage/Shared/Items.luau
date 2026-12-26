export type Item = {
	id: string,
	name: string,
	price: number,
	description: string,
	color: Color3,
}

local Items: { Item } = {
	{ id = "PartyHat", name = "Party Hat", price = 25, description = "It's always somebody's birthday.", color = Color3.fromRGB(255, 99, 146) },
	{ id = "Lantern", name = "Lantern", price = 40, description = "Lights up the ground around you.", color = Color3.fromRGB(255, 190, 92) },
	{ id = "RedTrail", name = "Red Trail", price = 60, description = "Leaves a trail when you run.", color = Color3.fromRGB(235, 64, 52) },
	{ id = "SpeedCoil", name = "Speed Coil", price = 100, description = "Run 50% faster.", color = Color3.fromRGB(74, 163, 255) },
	{ id = "JumpBoots", name = "Jump Boots", price = 100, description = "Jump twice as high.", color = Color3.fromRGB(98, 214, 140) },
	{ id = "GoldCrown", name = "Gold Crown", price = 500, description = "For the richest player on the island.", color = Color3.fromRGB(255, 215, 64) },
}

local byId: { [string]: Item } = {}
for _, item in Items do
	byId[item.id] = item
end

return {
	list = Items,
	byId = byId,
}
