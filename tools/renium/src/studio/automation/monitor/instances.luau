-- How many instances of each class stand in a place: kept in the game at LOOK 1
-- and 2, and told at the third for what grew.
local ROOTS = { "Workspace", "ReplicatedStorage", "ReplicatedFirst", "ServerStorage", "ServerScriptService", "Players", "Teams",
	"Lighting", "SoundService", "StarterGui", "StarterPack", "StarterPlayer", "TextChatService" }
local paths, counts = {}, {}
for _, name in ROOTS do
	for _, instance in game:GetService(name):GetDescendants() do
		local parent = instance.Parent
		if parent and not string.find(instance.Name, "^__Renium") then
			local path = paths[parent] or parent:GetFullName()
			paths[parent] = path
			local what = `{instance.ClassName} in {path}`
			counts[what] = (counts[what] or 0) + 1
		end
	end
end
if LOOK == 1 then
	shared.__reniumInstances = { was = counts, half = {} }
	return nil
end
local kept = shared.__reniumInstances or { was = {}, half = {} }
if LOOK == 2 then
	for what, count in counts do
		if count ~= kept.was[what] then
			kept.half[what] = count
		end
	end
	return nil
end
shared.__reniumInstances = nil
local was, half, now = {}, {}, {}
for what, count in counts do
	local before = kept.was[what] or 0
	if count > before and not string.find(what, "__Renium", 1, true) then
		was[what], half[what], now[what] = before, kept.half[what] or before, count
	end
end
return { was = was, half = half, now = now }
