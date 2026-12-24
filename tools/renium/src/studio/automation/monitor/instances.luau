-- How many instances of each class stand in a place, for the places that hold
-- at least LEAST of one.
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
for what, count in counts do
	if count < LEAST then
		counts[what] = nil
	end
end
return counts
