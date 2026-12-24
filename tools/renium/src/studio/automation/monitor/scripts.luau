-- Where the game's scripts of some names are; Roblox's own and plugins' are not
-- in these services.
local paths, counts = {}, {}
for _, name in { "Workspace", "ReplicatedFirst", "ReplicatedStorage", "ServerScriptService", "ServerStorage", "StarterGui", "StarterPack", "StarterPlayer" } do
	for _, script in game:GetService(name):QueryDescendants("LuaSourceContainer") do
		if table.find(NAMES, script.Name) then
			counts[script.Name] = (counts[script.Name] or 0) + 1
			paths[script.Name] = paths[script.Name] or script:GetFullName()
		end
	end
end
for name, count in counts do
	if count > 1 then
		paths[name] ..= ` or another of {count} called {name}`
	end
end
return paths
