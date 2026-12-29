local fs = require("@lune/fs")

-- A module that the package does not name is missing in Studio only.
local plugin = "tools/plugin_ws_bridge"
local listed = fs.readFile(`{plugin}/Renium.project.json`)
for _, name in fs.readDir(plugin) do
	if name:match("%.module%.luau$") then
		assert(listed:find(`"{name}"`, 1, true), `{name} is not in Renium.project.json`)
	end
end
