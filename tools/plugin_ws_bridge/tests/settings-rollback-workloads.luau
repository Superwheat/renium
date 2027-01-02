-- Several settings of Studio given at once are one change: where Studio refuses
-- one of them, those before it get back what they had.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

local function load(name)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`))()
end

-- Settings that take what `takes` makes of a value.
local function settingsOf(values, takes)
	return setmetatable({}, {
		__index = values,
		__newindex = function(_, name, value)
			values[name] = takes(name, value)
		end,
	})
end

do
	local network = {}
	for _, direction in { "Inbound", "Outbound" } do
		network[`{direction}NetworkMinDelayMs`], network[`{direction}NetworkJitterMs`], network[`{direction}NetworkLossPercent`] = 5, 0, 0
	end
	local stuck = false
	local service = settingsOf(network, function(name, value)
		return if name == "OutboundNetworkMinDelayMs" and value > 50 then 50 elseif stuck and value == 5 then 6 else value
	end)
	local api = load("BridgeNetworkSimulation").create(function()
		return service
	end)
	local change = { action = "set", values = { inDelay = 100, outDelay = 90 } }
	local ok, problem = pcall(api.handle, change)
	assert(not ok and string.find(problem, "Studio did not apply OutboundNetworkMinDelayMs$"), problem)
	assert(network.InboundNetworkMinDelayMs == 5 and network.OutboundNetworkMinDelayMs == 5, "both are as they were")
	stuck = true
	ok, problem = pcall(api.handle, change)
	assert(not ok and string.find(problem, "rollback failed: .*did not roll back InboundNetworkMinDelayMs"), problem)
end

do
	local levels = { { Value = 0 }, { Value = 1 }, { Value = 2 } }
	local quality = { EditQualityLevel = levels[1], QualityLevel = levels[2] }
	local stuck = false
	local service = settingsOf(quality, function(name, value)
		if name == "QualityLevel" and value.Value == 2 or stuck and value.Value == 0 then
			error(`{name} is locked`, 0)
		end
		return value
	end)
	local api = load("BridgeRenderQuality").create(function()
		return service
	end, function()
		return { SavedQualityLevel = levels[1] }
	end, levels, nil, { read = function()
		return nil
	end })
	local change = { action = "set", values = { edit = 2, play = 2 } }
	local ok, problem = pcall(api.handle, change)
	assert(not ok and problem == "QualityLevel is locked", problem)
	assert(quality.EditQualityLevel.Value == 0 and quality.QualityLevel.Value == 1, "both are as they were")
	stuck = true
	ok, problem = pcall(api.handle, change)
	assert(not ok and problem == "QualityLevel is locked; rollback failed: EditQualityLevel is locked", problem)
end
print("Settings that Studio refuses halfway are put back")
