local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Shared.Config)
local Items = require(ReplicatedStorage.Shared.Items)
local DataService = require(script.Parent.DataService)

local WORN_NAME = "EquippedItem"

local ItemService = {}

local function addHat(character: Model, folder: Folder, color: Color3, size: Vector3, meshType: Enum.MeshType)
	local head = character:WaitForChild("Head")
	local hat = Instance.new("Part")
	hat.Name = "Hat"
	hat.Size = size
	hat.Color = color
	hat.Material = Enum.Material.SmoothPlastic
	hat.CanCollide = false
	hat.CanTouch = false
	hat.Massless = true
	hat.CFrame = head.CFrame * CFrame.new(0, head.Size.Y / 2 + size.Y / 2, 0)

	local mesh = Instance.new("SpecialMesh")
	mesh.MeshType = meshType
	mesh.Parent = hat

	local weld = Instance.new("WeldConstraint")
	weld.Part0 = head
	weld.Part1 = hat
	weld.Parent = hat

	hat.Parent = folder
end

local effects = {
	PartyHat = function(character, folder)
		addHat(character, folder, Items.byId.PartyHat.color, Vector3.new(0.9, 1.4, 0.9), Enum.MeshType.Head)
	end,
	GoldCrown = function(character, folder)
		addHat(character, folder, Items.byId.GoldCrown.color, Vector3.new(1.4, 0.5, 1.4), Enum.MeshType.Cylinder)
	end,
	Lantern = function(character, folder)
		local glow = Instance.new("Part")
		glow.Name = "Lantern"
		glow.Size = Vector3.new(0.6, 0.8, 0.6)
		glow.Color = Items.byId.Lantern.color
		glow.Material = Enum.Material.Neon
		glow.CanCollide = false
		glow.CanTouch = false
		glow.Massless = true
		local root = character:WaitForChild("HumanoidRootPart")
		glow.CFrame = root.CFrame * CFrame.new(1.8, -0.4, 0)
		local light = Instance.new("PointLight")
		light.Color = glow.Color
		light.Range = 24
		light.Brightness = 2
		light.Parent = glow
		local weld = Instance.new("WeldConstraint")
		weld.Part0 = root
		weld.Part1 = glow
		weld.Parent = glow
		glow.Parent = folder
	end,
	RedTrail = function(character, folder)
		local root = character:WaitForChild("HumanoidRootPart")
		local top = Instance.new("Attachment")
		top.Name = "TrailTop"
		top.Position = Vector3.new(0, 1, 0.4)
		top.Parent = root
		local bottom = Instance.new("Attachment")
		bottom.Name = "TrailBottom"
		bottom.Position = Vector3.new(0, -1, 0.4)
		bottom.Parent = root
		local trail = Instance.new("Trail")
		trail.Color = ColorSequence.new(Items.byId.RedTrail.color)
		trail.Transparency = NumberSequence.new(0.2, 1)
		trail.Lifetime = 0.8
		trail.Attachment0 = top
		trail.Attachment1 = bottom
		trail.Parent = folder
		folder.Destroying:Once(function()
			top:Destroy()
			bottom:Destroy()
		end)
	end,
	SpeedCoil = function(character)
		character:WaitForChild("Humanoid").WalkSpeed = Config.WalkSpeed * 1.5
	end,
	JumpBoots = function(character)
		character:WaitForChild("Humanoid").JumpHeight = Config.JumpHeight * 2
	end,
}

function ItemService.apply(player: Player)
	local character = player.Character
	local data = DataService.get(player)
	if not character or not data then
		return
	end

	local humanoid = character:WaitForChild("Humanoid")
	humanoid.UseJumpPower = false
	humanoid.WalkSpeed = Config.WalkSpeed
	humanoid.JumpHeight = Config.JumpHeight

	local old = character:FindFirstChild(WORN_NAME)
	if old then
		old:Destroy()
	end

	if data.equipped then
		local folder = Instance.new("Folder")
		folder.Name = WORN_NAME
		folder.Parent = character
		effects[data.equipped](character, folder)
	end
end

function ItemService.equip(player: Player, itemId: string?)
	local data = DataService.get(player)
	if not data then
		return
	end
	if itemId ~= nil and (typeof(itemId) ~= "string" or not data.items[itemId]) then
		return
	end
	DataService.setEquipped(player, itemId)
	ItemService.apply(player)
end

return ItemService
