local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgeRun.module.luau")

-- BridgeRun as a test's modules require it.
return function(codec, environment)
	environment.script = environment.script or { Parent = { BridgeValueCodec = codec } }
	environment.require = environment.require or function(module) return module end
	return luau.load(source, { environment = environment, debugName = "=__Renium.BridgeRun" })()
end
