local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgeNews.module.luau")

-- BridgeNews as a test's modules require it; `task` may be the test's own.
return function(task)
	return luau.load(source, { environment = { task = task or { delay = function() end } }, debugName = "=BridgeNews" })()
end
