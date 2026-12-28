local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local game = roblox.Instance.new("DataModel")
local storage = roblox.Instance.new("ServerStorage")
storage.Parent = game
local players = roblox.Instance.new("Players")
players.Parent = game
local function create(className, name, parent)
	local value = roblox.Instance.new(className)
	value.Name = name
	value.Parent = parent
	return value
end
local noSignal = { Connect = function() end }
local storageProxy = {
	ChildAdded = noSignal, ChildRemoved = noSignal,
	GetChildren = function() return {} end, FindFirstChild = function() return nil end,
}
local module = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeSessionLock.module.luau"), {
	environment = { game = { GetService = function(_, name)
		return if name == "ServerStorage" then storageProxy else players
	end } },
})()
local lock = module.create("test", "0.0.0", function() error("unexpected Live Sync change") end, false)
local root = create("Folder", "Ordinary", storage)
local leaf = root
for index = 1, 200 do leaf = create("Folder", `Level{index}`, leaf) end
assert(not lock.isLockInstance(leaf))
local marker = create("Folder", "__Renium_SessionLock", storage)
marker:SetAttribute("ReniumSessionLock", true)
root.Parent = marker
assert(lock.isLockInstance(root) and lock.isLockInstance(leaf))
local collision = create("Folder", "__Renium_SessionLock", root)
leaf.Parent = collision
assert(lock.isLockInstance(leaf), "an unmarked same-name folder must not hide the marked ancestor")
marker:SetAttribute("ReniumSessionLock", false)
assert(not lock.isLockInstance(leaf), "marker edits must not leave a cached exclusion")
local objectLock = create("ObjectValue", "__Renium_SessionLock", storage)
root.Parent = objectLock
assert(lock.isLockInstance(leaf) and lock.isLockInstance(objectLock))
root.Parent = storage
assert(not lock.isLockInstance(leaf), "moving out must immediately clear the exclusion")
objectLock.Name = "OrdinaryObject"
assert(not lock.isLockInstance(objectLock))
root.Parent = nil
assert(not lock.isLockInstance(leaf))
game:Destroy()
root:Destroy()
print("Session lock filtering: deep trees, name collisions, marker edits and reparenting passed")

-- Two Studios of one Team Create place share ServerStorage and Players; each
-- sees its own collaborator as the local player.
local Fake = {}
local methods = {}
Fake.__index = function(self, key)
	if key == "Parent" then return rawget(self, "parent") end
	return methods[key]
end
Fake.__newindex = function(self, key, value)
	if key ~= "Parent" then
		rawset(self, key, value)
		return
	end
	local old = rawget(self, "parent")
	if old then
		table.remove(old.children, table.find(old.children, self))
		if old.ChildRemoved then old.ChildRemoved.fire(self) end
	end
	rawset(self, "parent", value)
	if value then
		table.insert(value.children, self)
		if value.ChildAdded then value.ChildAdded.fire(self) end
	end
end
local function fake(className, name)
	return setmetatable({ ClassName = className, Name = name, attributes = {}, children = {} }, Fake)
end
function methods:IsA(className) return self.ClassName == className end
function methods:GetAttribute(name) return self.attributes[name] end
function methods:SetAttribute(name, value) self.attributes[name] = value end
function methods:GetChildren() return table.clone(self.children) end
function methods:Destroy() self.Parent = nil end
function methods:FindFirstChild(name)
	for _, child in self.children do if child.Name == name then return child end end
	return nil
end
local function childSignal()
	local handlers = {}
	return {
		Connect = function(_, handler) handlers[#handlers + 1] = handler end,
		fire = function(child) for _, handler in handlers do handler(child) end end,
	}
end
local sharedStorage = fake("ServerStorage", "ServerStorage")
sharedStorage.ChildAdded, sharedStorage.ChildRemoved = childSignal(), childSignal()
local sharedPlayers = fake("Players", "Players")
local function player(userId, name, displayName)
	local value = fake("Player", name)
	value.UserId, value.DisplayName = userId, displayName
	return value
end
local deferred = {}
local clock = 1000
local function studio(runtimeId, localPlayer)
	local self = { losses = {} }
	local function enter() sharedPlayers.LocalPlayer = localPlayer end
	local source = fs.readFile("tools/plugin_ws_bridge/BridgeSessionLock.module.luau")
	local api = luau.load(source, { environment = {
		game = { GetService = function(_, name)
			return if name == "ServerStorage" then sharedStorage else sharedPlayers
		end },
		Instance = { new = function(className) return fake(className, className) end },
		os = { time = function() return clock end },
		task = { defer = function(callback) deferred[#deferred + 1] = { enter, callback } end },
	} })().create(runtimeId, "0.7.1", function(details) self.losses[#self.losses + 1] = details end, true)
	return setmetatable(self, { __index = function(_, key)
		return function(...)
			enter()
			return api[key](...)
		end
	end })
end
local function settle()
	while #deferred > 0 do
		local entry = table.remove(deferred, 1)
		entry[1]()
		entry[2]()
	end
end
local function locks() return #sharedStorage:GetChildren() end

local alice, bob = player(11, "alice", "Alice"), player(22, "bob", "bob")
local a, b = studio("a", alice), studio("b", bob)
alice.Parent, bob.Parent = sharedPlayers, sharedPlayers
-- Outside Team Create an Edit window has no local player: nothing is
-- written and Live Sync is this Studio's, whatever the place holds.
local solo = studio("solo", nil)
local alone = solo.holdLiveSync(false)
assert(alone.teamCreate == false and alone.held and locks() == 0)
solo.releaseLiveSync()
assert(solo.inspect().held == false)
-- Both collaborators connect; connecting writes nothing.
assert(a.acquire() and b.acquire() and a.owns() and b.owns() and locks() == 0)
assert(a.validate(a.capture()) and b.validate(b.capture()))
local free = a.inspect()
assert(free.teamCreate and not free.held and free.holder == nil)
-- The first claim holds, and says who holds it, since when and on which Renium.
local held = a.holdLiveSync(false)
assert(held.held and held.holder.userId == 11 and held.holder.name == "alice")
assert(held.holder.displayName == "Alice" and held.holder.since == 1000 and held.holder.version == "0.7.1")
local claim = sharedStorage:GetChildren()[1]
assert(locks() == 1 and claim:GetAttribute("Runtime") == nil, "older Reniums must not read the claim as theirs")
assert(lock.isLockInstance ~= nil and claim.Archivable == false)
-- A second collaborator is refused with the holder and stays connected.
clock = 1060
local refused = b.holdLiveSync(false)
assert(not refused.held and refused.holder.userId == 11 and refused.holder.since == 1000)
assert(b.inspect().holder.name == "alice" and locks() == 1 and b.owns())
settle()
assert(#a.losses == 0 and not a.liveSyncNews())
-- Taking over moves the claim and tells the Studio that held it.
local taken = b.holdLiveSync(true)
assert(taken.held and taken.holder.userId == 22 and locks() == 1)
settle()
assert(#a.losses == 1 and a.losses[1].lost.userId == 22 and a.losses[1].lost.at == 1060)
assert(a.liveSyncNews() and a.owns(), "losing Live Sync must not disconnect the Studio")
a.keepLiveSync()
assert(a.liveSyncNews(), "the loss waits for the answer that reports it")
local moved = a.liveSync()
assert(not moved.held and moved.lost.name == "bob" and moved.holder.userId == 22 and not a.liveSyncNews())
-- A claim that was taken is not taken back by itself once the place is free.
b.releaseLiveSync()
settle()
assert(locks() == 0 and #b.losses == 0)
a.keepLiveSync()
assert(not a.liveSync().held and locks() == 0)
assert(a.holdLiveSync(false).held and locks() == 1)
-- A claim that went away with nobody taking it is renewed by the next wait.
sharedStorage:GetChildren()[1].Parent = nil
a.releaseLiveSync()
a.keepLiveSync()
assert(a.liveSync().held and locks() == 1)
-- The oldest claim holds where two were made at once.
local early = fake("ObjectValue", "__Renium_SessionLock")
early.attributes = { ReniumSessionLock = true, Purpose = "liveSync", Session = "b2", UserId = 22, Since = 999 }
early.Value = bob
early.Parent = sharedStorage
settle()
assert(#a.losses == 2 and a.losses[2].lost.userId == 22 and locks() == 1)
early:Destroy()
a.holdLiveSync(false)
-- An older Renium's lock holds nothing, is left alone and is named.
local legacy = fake("ObjectValue", "__Renium_SessionLock")
legacy.attributes = { ReniumSessionLock = true, Runtime = "0", UserId = 22 }
legacy.Value = bob
legacy.Parent = sharedStorage
settle()
local beside = a.inspect()
assert(beside.held and beside.olderSessions[1].userId == 22 and locks() == 2 and #a.losses == 2)
assert(b.holdLiveSync(false).held == false and locks() == 2)
-- An older Renium that removes the claim ends it, with nobody to name.
for _, value in sharedStorage:GetChildren() do
	if value ~= legacy then value:Destroy() end
end
settle()
assert(#a.losses == 3 and a.losses[3].lost.userId == nil and a.losses[3].holder == nil)
legacy:Destroy()
a.liveSync()
-- A claim whose collaborator left counts for nothing: the next claim of the
-- same collaborator removes their own, and one of another stays for them.
local leftover = fake("ObjectValue", "__Renium_SessionLock")
leftover.attributes = { ReniumSessionLock = true, Purpose = "liveSync", Session = "old", UserId = 11, Since = 1 }
leftover.Parent = sharedStorage
bob.Parent = nil
local gone = fake("ObjectValue", "__Renium_SessionLock")
gone.attributes = { ReniumSessionLock = true, Purpose = "liveSync", Session = "b", UserId = 22, Since = 3 }
gone.Value = bob
gone.Parent = sharedStorage
local clear = a.inspect()
assert(clear.holder == nil and locks() == 2, "looking removes nothing")
assert(a.holdLiveSync(false).held and locks() == 2 and leftover.Parent == nil and gone.Parent == sharedStorage)
-- A second Studio of the same collaborator is a holder like any other.
a.releaseLiveSync()
local second = fake("ObjectValue", "__Renium_SessionLock")
second.attributes = { ReniumSessionLock = true, Purpose = "liveSync", Session = "a2", UserId = 11, Since = 2 }
second.Value = alice
second.Parent = sharedStorage
assert(a.holdLiveSync(false).holder.userId == 11 and not a.inspect().held and second.Parent == sharedStorage)
assert(a.holdLiveSync(true).held and second.Parent == nil and locks() == 1)
-- Live Sync of a project that Rojo reads too holds Rojo's lock with its own,
-- and gives it back. The lock object stays, as Rojo leaves it.
bob.Parent = sharedPlayers
gone:Destroy()
a.releaseLiveSync()
assert(sharedStorage:FindFirstChild("__Rojo_SessionLock") == nil, "a project without Rojo never makes Rojo's lock")
assert(a.holdLiveSync(false, true).held)
local rojo = sharedStorage:FindFirstChild("__Rojo_SessionLock")
assert(rojo.Value == alice and rojo.Archivable == false and a.isLockInstance(rojo))
assert(b.holdLiveSync(true, true).held and rojo.Value == bob)
settle()
assert(rojo.Value == bob, "whoever lost Live Sync leaves the lock of the one who has it")
b.releaseLiveSync()
assert(rojo.Value == nil and rojo.Parent == sharedStorage)
-- A collaborator's Rojo keeps Live Sync out until it lets go or is overruled.
rojo.Value = bob
local besideRojo = a.holdLiveSync(false)
assert(not besideRojo.held and besideRojo.holder.program == "Rojo" and besideRojo.holder.name == "bob")
assert(a.holdLiveSync(true).held and rojo.Value == bob and a.inspect().holder.program == nil)
a.releaseLiveSync()
bob.Parent = nil
assert(a.holdLiveSync(false).held, "the lock of a collaborator who left holds nothing")
a.releaseLiveSync()
rojo:Destroy()
bob.Parent = sharedPlayers
a.holdLiveSync(false)
-- Disconnecting ends the claim and the requests of the connection.
local generation = a.capture()
a.release()
assert(not a.owns() and not a.validate(generation) and locks() == 0)
assert(module.personText({ userId = 11, name = "alice", displayName = "Alice" }) == "Alice (@alice, user 11)")
assert(module.personText({ userId = 22, name = "bob", displayName = "bob" }) == "@bob (user 22)")
assert(module.personText({ userId = 22 }) == "User 22" and module.personText(nil) == "Another collaborator")
print("Live Sync claims: refusal, take-over, loss, older Reniums and leftovers passed")
