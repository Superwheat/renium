local DataStoreService = game:GetService("DataStoreService")
local Players = game:GetService("Players")
local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Config = require(ReplicatedStorage.Shared.Config)
local DataChanged = ReplicatedStorage.Remotes.DataChanged

local LOAD_ATTEMPTS = 3

export type Data = {
	coins: number,
	items: { [string]: number },
	equipped: string?,
}

type Session = {
	data: Data,
	dirty: boolean,
	canSave: boolean,
}

local DataService = {}

local store = nil
local sessions: { [Player]: Session } = {}
local savesRunning = 0

local function keyFor(player: Player): string
	return "player_" .. player.UserId
end

local function getStore()
	if not store then
		store = DataStoreService:GetDataStore(Config.DataStoreName)
	end
	return store
end

local function publish(player: Player)
	local data = sessions[player].data
	local leaderstats = player:FindFirstChild("leaderstats")
	if leaderstats then
		leaderstats.Coins.Value = data.coins
	end
	DataChanged:FireClient(player, data)
end

local function createLeaderstats(player: Player, data: Data)
	local leaderstats = Instance.new("Folder")
	leaderstats.Name = "leaderstats"

	local coins = Instance.new("IntValue")
	coins.Name = "Coins"
	coins.Value = data.coins
	coins.Parent = leaderstats

	leaderstats.Parent = player
end

function DataService.load(player: Player)
	local loaded, saved
	for attempt = 1, LOAD_ATTEMPTS do
		loaded, saved = pcall(function()
			return getStore():GetAsync(keyFor(player))
		end)
		if loaded then
			break
		end
		warn(`Loading {player.Name} failed (attempt {attempt}): {saved}`)
		task.wait(attempt)
	end
	if player.Parent ~= Players then
		return
	end

	local data: Data = { coins = 0, items = {}, equipped = nil }
	if loaded and saved then
		data.coins = saved.coins or 0
		data.items = saved.items or {}
		data.equipped = saved.equipped
	end

	sessions[player] = { data = data, dirty = false, canSave = loaded }
	createLeaderstats(player, data)
	publish(player)
end

function DataService.save(player: Player)
	local session = sessions[player]
	if not session or not session.canSave or not session.dirty then
		return
	end

	session.dirty = false
	savesRunning += 1
	local saved, problem = pcall(function()
		getStore():SetAsync(keyFor(player), session.data)
	end)
	savesRunning -= 1
	if not saved then
		session.dirty = true
		warn(`Saving {player.Name} failed: {problem}`)
	end
end

function DataService.unload(player: Player)
	DataService.save(player)
	sessions[player] = nil
end

function DataService.unloadAll()
	for player in sessions do
		task.spawn(DataService.unload, player)
	end
	while savesRunning > 0 do
		task.wait()
	end
end

function DataService.get(player: Player): Data?
	local session = sessions[player]
	return session and session.data
end

function DataService.addCoins(player: Player, amount: number)
	local session = sessions[player]
	if not session then
		return
	end
	session.data.coins += amount
	session.dirty = true
	publish(player)
end

function DataService.spendCoins(player: Player, amount: number): boolean
	local session = sessions[player]
	if not session or session.data.coins < amount then
		return false
	end
	session.data.coins -= amount
	session.dirty = true
	publish(player)
	return true
end

function DataService.addItem(player: Player, itemId: string, count: number)
	local session = sessions[player]
	if not session then
		return
	end
	local owned = (session.data.items[itemId] or 0) + count
	session.data.items[itemId] = if owned > 0 then owned else nil
	session.dirty = true
	publish(player)
end

function DataService.setEquipped(player: Player, itemId: string?)
	local session = sessions[player]
	if not session then
		return
	end
	session.data.equipped = itemId
	session.dirty = true
	publish(player)
end

return DataService
