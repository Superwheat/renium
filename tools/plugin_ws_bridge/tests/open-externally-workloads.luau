local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local identity = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeIdentity.module.luau"))()

local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true))
	return source:sub(start, assert(source:find(after, start, true)) - 1)
end

-- "Open scripts externally" with the shipped handler, and a Studio that brings
-- another open script to the front when one closes.
local function studio()
	local made = { open = {}, closed = {}, notices = {}, later = {}, ids = {} }
	local service = {}
	local settings = { openScriptsExternally = true }
	local stats = { liveSync = { running = true } }
	local config = {
		newsForEditor = 0,
		bridgeRuntimeId = "here",
		studioChanges = { signalChange = function() end },
		getBridgeSettings = function() return settings end,
	}
	local function active(opened)
		service.ActiveScript = opened
		made.changed()
	end
	local documents = {
		isOpen = function(script) return table.find(made.open, script) ~= nil end,
		cameBack = function(script) return script ~= nil and script == made.back end,
		close = function(script)
			table.remove(made.open, assert(table.find(made.open, script)))
			made.closed[#made.closed + 1] = script.name
			active(made.open[#made.open])
		end,
	}
	function made.closes(script)
		table.remove(made.open, assert(table.find(made.open, script)))
		active(made.open[#made.open])
	end
	function service.GetPropertyChangedSignal(_, name)
		assert(name == "ActiveScript")
		return { Connect = function(_, call) made.changed = call end }
	end
	local parts = luau.load(
		"return function(editorSyncStats)\n"
			.. slice("\tlocal editorActions = {}", "\tlocal function selectedScriptAction()")
			.. slice("\tlocal function settleEditorActions(", "\tlifetimeConnections[#lifetimeConnections + 1] = ui.actions.reveal")
			.. slice('\t\tlocal StudioService = game:GetService("StudioService")', "\tend\n\tlocal getClassPropertySchema")
			.. "\nreturn settleEditorActions, function() return editorActions end\nend",
		{ environment = {
			Config = config,
			ALLOWED_SERVICES = { ServerStorage = true },
			IdentityModule = {
				getRefPathParts = function(script) return { script.service, script.name }, { 1, 1 } end,
				getCachedInstanceId = identity.getCachedInstanceId,
			},
			stateByService = { ServerStorage = { instanceIdByInstance = made.ids, debugIdByInstance = {} } },
			requireChildModule = function(name)
				assert(name == "BridgeScriptDocuments")
				return documents
			end,
			ui = { notify = function(...) made.notices[#made.notices + 1] = { ... } end },
			editorSync = { operationState = function() return made.syncing end },
			lifetimeConnections = {},
			game = { GetService = function() return service end },
			task = {
				spawn = function(call) coroutine.wrap(call)() end,
				wait = function()
					made.later[#made.later + 1] = coroutine.running()
					coroutine.yield()
				end,
			},
		} }
	)()
	local settle, actions = parts(stats)
	function made.asked()
		local names = {}
		for _, action in actions() do
			assert(action.type == "revealScript" and action.service == "ServerStorage")
			names[#names + 1] = action.pathSegments[2] .. (if action.settingsId then ` {action.settingsId}` else "")
		end
		return table.concat(names, " ")
	end
	function made.opens(script)
		if not table.find(made.open, script) then
			made.open[#made.open + 1] = script
		end
		active(script)
	end
	function made.answer(failure: string?)
		local id = actions()[1].id
		settle(if failure then {} else { id }, if failure then { { id = id, error = failure } } else nil, "here")
		for _, thread in made.later do
			coroutine.resume(thread)
		end
		made.later = {}
	end
	made.settings, made.stats = settings, stats
	return made
end

local function script(name: string, service: string?)
	return { name = name, service = service or "ServerStorage" }
end

local made = studio()
local first, second, third = script("First"), script("Second"), script("Third")
made.settings.openScriptsExternally = false
made.opens(first)
made.opens(second)
assert(made.asked() == "", "without the setting scripts open in Studio alone")
made.settings.openScriptsExternally = true

made.opens(third)
made.opens(third)
assert(made.asked() == "Third", "a script that opens goes to the editor once")
made.answer()
assert(table.concat(made.closed, " ") == "Third", "it closes in Studio once an editor has it")
assert(made.asked() == "", "the open script that comes to the front then stays in Studio")

made.opens(third)
made.answer("No program opens it")
assert(made.asked() == "" and #made.closed == 1, "a script nothing opened stays open in Studio")
assert(made.notices[1][2] == "No editor opened ServerStorage.Third" and made.notices[1][3] == "No program opens it")
made.opens(second)
made.answer()
made.opens(third)
assert(made.asked() == "", "and is not asked for while it stays open")
made.open = { third }
made.closes(third)
made.opens(third)
assert(made.asked() == "Third", "opened anew it goes to the editor again")
made.answer()

made.back = second
made.opens(second)
assert(made.asked() == "", "a script that a test's end brings to the front stays in Studio")
made.back = nil
made.opens(second)
assert(made.asked() == "Second", "and goes to the editor once somebody opens it")
made.answer()

made.opens(script("Far", "CoreGui"))
assert(made.asked() == "", "a script no file holds stays in Studio")
made.syncing = {}
made.opens(second)
assert(made.asked() == "", "nor does one go that a sync opens again")
made.syncing = nil
made.stats.liveSync.running = false
made.opens(second)
assert(made.asked() == "", "nor one while Live Sync is off")
made.stats.liveSync.running = true
made.opens(third)
made.answer()
local numbered, named = script("Numbered"), script("Named")
made.ids[numbered], made.ids[named] = 26, "1f"
made.opens(numbered)
made.opens(named)
assert(made.asked() == "Numbered 1a Named 1f", `what the store calls them goes with it: {made.asked()}`)
