local BridgeSessionLock = {}

local LOCK_NAME = "__Renium_SessionLock"
local LOCK_MARKER = "ReniumSessionLock"
local LIVE_SYNC = "liveSync"
local ROJO_LOCK_NAME = "__Rojo_SessionLock"

-- A collaborator as the panel names them: display name, user name and id.
function BridgeSessionLock.personText(person: { [string]: any }?): string
	local userId = tonumber(person and person.userId) or 0
	local name = person and person.name
	if type(name) ~= "string" or name == "" then
		return if userId > 0 then `User {userId}` else "Another collaborator"
	end
	local display = person.displayName
	return if type(display) == "string" and display ~= "" and display ~= name
		then `{display} (@{name}, user {userId})`
		else `@{name} (user {userId})`
end

-- A Studio connects to its own Renium whoever else works in the place. In a
-- Team Create place one collaborator's Renium at a time runs Live Sync, and
-- the lock in ServerStorage says whose: an ObjectValue that points at that
-- collaborator's Player and carries when it was taken and by which Renium.
-- A Renium older than 0.7.1 took a lock with a `Runtime` attribute for being
-- connected at all; those say nothing about Live Sync and hold nothing here,
-- and a lock without that attribute holds nothing for them.
-- Rojo's plugin has such a lock too, an ObjectValue that stays in ServerStorage
-- and points at the Player whose Rojo syncs. A collaborator's Rojo keeps Live
-- Sync out, and Live Sync of a project that Rojo reads too keeps Rojo out.
function BridgeSessionLock.create(
	runtimeId: string,
	version: string,
	liveSyncLost: (details: { [string]: any }) -> (),
	useTeamCreateLock: boolean
)
	local Players = game:GetService("Players")
	local ServerStorage = game:GetService("ServerStorage")
	local ownershipGeneration = 0
	local active = false
	local liveSyncWanted = false
	local lost = nil
	local lostUnreported = false
	local sharesWithRojo = false

	-- An Edit window has a local player only in a Team Create session.
	local function teamCreateActive(): boolean
		return useTeamCreateLock and Players.LocalPlayer ~= nil
	end

	local function isSessionLock(value: Instance): boolean
		return value.Name == LOCK_NAME
			and (value:IsA("ObjectValue") or value:IsA("Folder") and value:GetAttribute(LOCK_MARKER) == true)
	end

	local function session(lock: Instance): string
		return tostring(lock:GetAttribute("Session") or "")
	end

	local function holdsLiveSync(lock: Instance): boolean
		return lock:GetAttribute("Purpose") == LIVE_SYNC and session(lock) ~= ""
	end

	local function since(lock: Instance): number
		return tonumber(lock:GetAttribute("Since")) or 0
	end

	local function person(lock: Instance): { [string]: any }
		local details: { [string]: any } = { userId = tonumber(lock:GetAttribute("UserId")) or 0 }
		local owner = if lock:IsA("ObjectValue") then lock.Value else nil
		if owner and owner:IsA("Player") then
			details.userId = owner.UserId
			details.name = owner.Name
			details.displayName = owner.DisplayName
		end
		return details
	end

	local function present(lock: Instance): boolean
		local owner = lock:IsA("ObjectValue") and lock.Value
		return owner ~= nil and owner ~= false and owner.Parent == Players
	end

	-- The locks of collaborators who are in the session: the Live Sync holder
	-- (the oldest claim, so two claims made at once settle on one) and the
	-- older Reniums. A lock whose collaborator left points at no Player and
	-- counts for nothing; nobody else removes it, so a Player that has not
	-- arrived yet never costs a collaborator their claim.
	local function current(): (Instance?, { Instance })
		local holder = nil
		local older = {}
		if not teamCreateActive() then
			return holder, older
		end
		for _, lock in ServerStorage:GetChildren() do
			if isSessionLock(lock) and present(lock) then
				if holdsLiveSync(lock) then
					if
						holder == nil
						or since(lock) < since(holder)
						or since(lock) == since(holder) and session(lock) < session(holder)
					then
						holder = lock
					end
				elseif tostring(lock:GetAttribute("Runtime") or "") ~= "" then
					older[#older + 1] = lock
				end
			end
		end
		return holder, older
	end

	local function rojoLock(): Instance?
		local lock = ServerStorage:FindFirstChild(ROJO_LOCK_NAME)
		return if lock and lock:IsA("ObjectValue") then lock else nil
	end

	-- Rojo's lock where another collaborator's Rojo holds it.
	local function foreignRojo(): Instance?
		local lock = rojoLock()
		return if lock and present(lock) and lock.Value ~= Players.LocalPlayer then lock else nil
	end

	local function claimFromRojo()
		local lock = rojoLock()
		if lock == nil then
			lock = Instance.new("ObjectValue")
			lock.Name = ROJO_LOCK_NAME
			lock.Archivable = false
			lock.Value = Players.LocalPlayer
			lock.Parent = ServerStorage
		else
			lock.Value = Players.LocalPlayer
		end
	end

	local function owned(): Instance?
		for _, lock in ServerStorage:GetChildren() do
			if isSessionLock(lock) and session(lock) == runtimeId then
				return lock
			end
		end
		return nil
	end

	local function removeOwnedLocks()
		for _, lock in ServerStorage:GetChildren() do
			if isSessionLock(lock) and session(lock) == runtimeId then
				lock:Destroy()
			end
		end
		if sharesWithRojo then
			sharesWithRojo = false
			local lock = rojoLock()
			if lock and lock.Value == Players.LocalPlayer then
				lock.Value = nil
			end
		end
	end

	local function describe(): { [string]: any }
		if not teamCreateActive() then
			return { teamCreate = false, held = liveSyncWanted }
		end
		local holder, older = current()
		local details: { [string]: any } = {
			teamCreate = true,
			held = holder ~= nil and session(holder) == runtimeId,
			lost = lost,
		}
		if holder then
			local described = person(holder)
			described.since = since(holder)
			described.version = tostring(holder:GetAttribute("Version") or "")
			details.holder = described
		else
			local rojo = foreignRojo()
			if rojo then
				details.holder = person(rojo)
				details.holder.program = "Rojo"
			end
		end
		if #older > 0 then
			details.olderSessions = {}
			for index, lock in older do
				details.olderSessions[index] = person(lock)
			end
		end
		return details
	end

	local api = {}

	function api.acquire(): (boolean, { [string]: any })
		active = true
		ownershipGeneration += 1
		return true, {}
	end

	function api.releaseLiveSync()
		liveSyncWanted = false
		lost = nil
		lostUnreported = false
		removeOwnedLocks()
	end

	function api.release()
		active = false
		ownershipGeneration += 1
		api.releaseLiveSync()
	end

	function api.owns(): boolean
		return active
	end

	-- Claims Live Sync of the place for this session. Another collaborator's
	-- claim stands unless `takeOver` removes it; theirs then ends. Rojo asks for
	-- its lock only as it connects, so a Rojo that syncs goes on beside.
	function api.holdLiveSync(takeOver: boolean?, withRojo: boolean?): { [string]: any }
		lost = nil
		lostUnreported = false
		if not teamCreateActive() then
			liveSyncWanted = true
			return describe()
		end
		local owner = Players.LocalPlayer
		for _, lock in ServerStorage:GetChildren() do
			if
				isSessionLock(lock)
				and not present(lock)
				and session(lock) ~= runtimeId
				and tonumber(lock:GetAttribute("UserId")) == owner.UserId
			then
				lock:Destroy()
			end
		end
		local holder = current()
		if holder and session(holder) ~= runtimeId then
			if not takeOver then
				liveSyncWanted = false
				return describe()
			end
			for _, lock in ServerStorage:GetChildren() do
				if isSessionLock(lock) and holdsLiveSync(lock) and session(lock) ~= runtimeId then
					lock:Destroy()
				end
			end
		elseif holder == nil and not takeOver and foreignRojo() then
			liveSyncWanted = false
			return describe()
		end
		local lock = owned()
		if lock == nil or not lock:IsA("ObjectValue") or not holdsLiveSync(lock) then
			if lock then
				lock:Destroy()
			end
			lock = Instance.new("ObjectValue")
			lock.Name = LOCK_NAME
			lock.Archivable = false
			lock:SetAttribute(LOCK_MARKER, true)
			lock:SetAttribute("Purpose", LIVE_SYNC)
			lock:SetAttribute("Session", runtimeId)
			lock:SetAttribute("UserId", owner.UserId)
			lock:SetAttribute("Since", os.time())
			lock:SetAttribute("Version", version)
			lock.Value = owner
			lock.Parent = ServerStorage
		else
			lock.Value = owner
		end
		liveSyncWanted = current() == lock
		if not liveSyncWanted then
			removeOwnedLocks()
		elseif withRojo then
			sharesWithRojo = true
			claimFromRojo()
		end
		return describe()
	end

	-- Renews this session's claim where nobody else holds Live Sync; a claim
	-- that was taken stays taken.
	function api.keepLiveSync()
		if lost == nil and teamCreateActive() and current() == nil then
			api.holdLiveSync(false, sharesWithRojo)
		end
	end

	function api.liveSync(): { [string]: any }
		lostUnreported = false
		return describe()
	end

	api.inspect = describe

	-- Whether this session's Live Sync was taken and no answer has said so yet.
	function api.liveSyncNews(): boolean
		return lostUnreported
	end

	function api.capture(): number?
		return if api.owns() then ownershipGeneration else nil
	end

	function api.validate(generation: number?): boolean
		return generation ~= nil and generation == ownershipGeneration and api.owns()
	end

	function api.isLockInstance(instance: Instance): boolean
		if instance.Name == ROJO_LOCK_NAME and instance:IsA("ObjectValue") and instance.Parent == ServerStorage then
			return true
		end
		local value = instance
		while value ~= nil and value ~= ServerStorage do
			if isSessionLock(value) then
				return true
			end
			value = value:FindFirstAncestor(LOCK_NAME)
		end
		return false
	end

	-- A lock and everything inside one lie under an instance of the lock's name.
	function api.holdsLock(root: Instance): boolean
		return root:FindFirstChild(LOCK_NAME, true) ~= nil or root == ServerStorage and rojoLock() ~= nil
	end

	local checkPending = false
	local function verifyLiveSync()
		if not liveSyncWanted or checkPending then
			return
		end
		checkPending = true
		task.defer(function()
			checkPending = false
			if not liveSyncWanted or not teamCreateActive() then
				return
			end
			local holder = current()
			local lock = owned()
			if lock ~= nil and holder == lock then
				return
			end
			liveSyncWanted = false
			removeOwnedLocks()
			lost = if holder then person(holder) else {}
			lost.at = os.time()
			lostUnreported = true
			liveSyncLost(describe())
		end)
	end

	ServerStorage.ChildAdded:Connect(function(child)
		if isSessionLock(child) then
			verifyLiveSync()
		end
	end)
	ServerStorage.ChildRemoved:Connect(function(child)
		if isSessionLock(child) then
			verifyLiveSync()
		end
	end)

	return api
end

return BridgeSessionLock
