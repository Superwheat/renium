-- What the plugin's panel tells without being asked: that a newer Renium is
-- out, and that Live Sync went to somebody else.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local function module(name)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = {
		game = { GetService = function() return {} end },
	} })()
end
local told = {}
local ui = { notify = function(id, title, body, action, callback)
	table.insert(told, { id = id, title = title, body = body, action = action, press = callback })
end }

do
	local config, stored, queued = { bridgeMethodHandlers = {} }, {}, {}
	luau.load(slice("\tConfig.bridgeMethodHandlers.setUpdateStatus = ", "\tConfig.bridgeMethodHandlers.beginEditorPushReview = "), { environment = {
		Config = config, ui = ui, UpdateModule = module("BridgeUpdate"), BRIDGE_VERSION = "0.8.2", SETTINGS_PREFIX = "Renium_",
		plugin = { GetSetting = function(_, name) return stored[name] end },
		queueEditorAction = function(action) table.insert(queued, action) end,
		configurePropertyCandidates = function() end,
	} })()
	local newest = config.bridgeMethodHandlers.setUpdateStatus
	for _, version in { "0.8.2", "0.8.1", "soon" } do
		assert(newest({ latestVersion = version }).available == false and #told == 0, `{version} is not newer`)
	end
	assert(newest({ latestVersion = "0.10.0" }).available and #told == 1)
	assert(told[1].title == "Renium 0.10.0 is available" and told[1].action == "Update")
	told[1].press()
	assert(#queued == 1 and queued[1].type == "installUpdate" and queued[1].version == "0.10.0", "the button asks for that version")
	stored.Renium_notifications = false
	assert(newest({ latestVersion = "0.11.0" }).available == false and #told == 1, "notices are off")
	stored.Renium_notifications = nil
	config.startedInPlayMode = true
	assert(newest({ latestVersion = "0.11.0" }).available == false and #told == 1, "no notice in a running test")
end

do
	table.clear(told)
	local config, settings, lost, signals = { bridgeRuntimeId = "r" }, {}, nil, 0
	local lock = module("BridgeSessionLock")
	local code = "local reportLiveSyncMoved local sessionLock\n" .. slice("\tsessionLock = SessionLockModule.create(", "\tlocal ui = UiModule.create(")
		.. slice("\treportLiveSyncMoved = function(details)", "\tConfig.bridgeHost = DEFAULT_HOST")
	luau.load(code, { environment = {
		Config = config, ui = ui, BRIDGE_VERSION = "0.8.2",
		SessionLockModule = { personText = lock.personText, create = function(_, _, callback)
			lost = callback
			return {}
		end },
	} })()
	config.getBridgeSettings = function() return settings end
	local details = { lost = { name = "ada", displayName = "Ada", userId = 7 } }
	lost(details)
	assert(#told == 1 and told[1].id == "live-sync-moved" and string.find(told[1].body, "Ada (@ada, user 7) runs it now", 1, true), "who has it")
	config.studioChanges = { signalChange = function() signals += 1 end }
	settings.notifications = false
	lost(details)
	assert(#told == 1 and signals == 1, "without notices only Renium hears of it")
end
print("Notices: a newer Renium and Live Sync at somebody else are told, where notices are on")
