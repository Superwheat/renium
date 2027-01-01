local fs = require("@lune/fs")
local luau = require("@lune/luau")
local scheduler = require("@lune/task")

-- The part of the runtime that sends a script opened in Studio to the editor.
local runtime = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau"), "\r", "")
local function between(first, last)
	local start = assert(string.find(runtime, first, 1, true), first)
	return string.sub(runtime, start, assert(string.find(runtime, last, start, true), last) - 1)
end
local acts = between("\tlocal editorActions = {}\n", "\tlocal function selectedScriptAction(")
local settles = between("\tlocal function settleEditorActions(", "\n\tlifetimeConnections[")
local opens = between("\t\tlocal StudioService = game:GetService(\"StudioService\")\n", "\n\tend\n")

-- Studio's tabs: closing the one in front brings the one before it there.
local tabs = {}
local changed
local StudioService = {}
function StudioService:GetPropertyChangedSignal() return { Connect = function(_, callback) changed = callback end } end
local function show(script)
	table.insert(tabs, script)
	StudioService.ActiveScript = script
	changed()
end
local documents = {
	isOpen = function(script) return table.find(tabs, script) ~= nil end,
	close = function(script)
		table.remove(tabs, assert(table.find(tabs, script)))
		StudioService.ActiveScript = tabs[#tabs]
		changed()
	end,
}
local settings = { openScriptsExternally = true }
local told = {}
local environment = {
	game = { GetService = function() return StudioService end },
	task = { spawn = scheduler.spawn, wait = scheduler.wait },
	requireChildModule = function() return documents end,
	IdentityModule = {
		getRefPathParts = function(script) return { "Workspace", script.Name }, { 1, 1 } end,
		getCachedInstanceId = function() return nil end,
	},
	ALLOWED_SERVICES = { Workspace = true },
	stateByService = {},
	lifetimeConnections = {},
	editorSyncStats = { liveSync = { running = true } },
	editorSync = { operationState = function() return nil end },
	ui = { notify = function(_, title) table.insert(told, title) end },
	Config = {
		bridgeRuntimeId = "here",
		newsForEditor = 0,
		studioChanges = { signalChange = function() end },
		getBridgeSettings = function() return settings end,
	},
}
local editor = luau.load(
	`{acts}{settles}{opens}\nreturn \{ settle = settleEditorActions, waiting = function() return editorActions end }`,
	{ environment = environment }
)()
local function sent()
	local names = {}
	for _, action in editor.waiting() do table.insert(names, action.pathSegments[2]) end
	return table.concat(names, " ")
end

local first, second, third = { Name = "First" }, { Name = "Second" }, { Name = "Third" }
settings.openScriptsExternally = false
show(first)
show(second)
assert(sent() == "", "without the setting a script stays in Studio")
settings.openScriptsExternally = true
show(third)
assert(sent() == "Third", sent())
editor.settle({ editor.waiting()[1].id }, nil, "here")
scheduler.wait(0.05)
assert(#tabs == 2 and StudioService.ActiveScript == second)
assert(sent() == "", `the script behind the one that closed went to the editor too: {sent()}`)

-- One that no editor opened stays open, and is not sent again and again.
show(third)
editor.settle(nil, { { id = editor.waiting()[1].id, error = "no editor" } }, "here")
assert(told[1] == "No editor opened Workspace.Third" and documents.isOpen(third))
changed()
assert(sent() == "", "a script no editor opened is sent once")
documents.close(third)
changed()
assert(sent() == "Second", sent())
print("Scripts opened externally: only the one that was opened goes to the editor")
