-- How many instances of each class stand in a place: kept in the game at first,
-- and AFTER the runs told for those that LEAST or more came to.
local ROOTS = { "Workspace", "ReplicatedStorage", "ReplicatedFirst", "ServerStorage", "ServerScriptService", "Players", "Teams",
	"Lighting", "SoundService", "StarterGui", "StarterPack", "StarterPlayer", "TextChatService" }
local paths, counts = {}, {}
for _, name in ROOTS do
	for _, instance in game:GetService(name):GetDescendants() do
		local parent = instance.Parent
		if parent then
			local path = paths[parent] or parent:GetFullName()
			paths[parent] = path
			local what = `{instance.ClassName} in {path}`
			counts[what] = (counts[what] or 0) + 1
		end
	end
end
if not AFTER then
	shared.__reniumInstances = counts
	return nil
end
local before, was, now = shared.__reniumInstances or {}, {}, {}
shared.__reniumInstances = nil
for what, count in counts do
	if count - (before[what] or 0) >= LEAST then
		was[what], now[what] = before[what] or 0, count
	end
end
return { was = was, now = now }
