-- Undo and redo of a push select what they bring back: the user's own selection
-- returns. And what "Reveal Script in Editor" does with that selection.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local now = 0
local function signal()
	local heard = {}
	return { Connect = function(_, callback) table.insert(heard, callback) return {} end, Fire = function(...) for _, callback in heard do callback(...) end end }
end
local function thing(name, isScript)
	return { Name = name, here = true, IsDescendantOf = function(self) return self.here end, IsA = function(_, className) return isScript and className == "LuaSourceContainer" end }
end
local selected, changed = {}, signal()
local Selection = { SelectionChanged = changed, Get = function() return table.clone(selected) end }
function Selection.Set(_, instances)
	selected = table.clone(instances)
	changed.Fire()
end
local function is(...)
	local wanted = { ... }
	for index = 1, math.max(#wanted, #selected) do
		if wanted[index] ~= selected[index] then return false end
	end
	return true
end
local history = { OnUndo = signal(), OnRedo = signal() }
local shown, notes, revealed, inTree = 0, {}, {}, true
local ui = { actions = { reveal = { Triggered = signal() } }, showWidget = function() shown += 1 end, notify = function(_, title) table.insert(notes, title) end }
luau.load(slice("\tlocal function selectedScriptAction()", "\tlocal function settleEditorActions(")
	.. slice("\tlifetimeConnections[#lifetimeConnections + 1] = ui.actions.reveal", "\tConfig.bridgeConnectRequested = false"), { environment = {
	lifetimeConnections = {}, Selection = Selection, os = { clock = function() return now end }, ui = ui,
	Config = { startedInPlayMode = false, watchdog = { wrapCallback = function(_, callback) return callback end } },
	game = { GetService = function(_, name) assert(name == "ChangeHistoryService") return history end },
	revealScript = function(script)
		if inTree then table.insert(revealed, script) end
		return inTree
	end,
} })()

local mine, yours, pushed = thing("Mine"), thing("Yours"), thing("Pushed")
local function rest() now += 10 end
-- Studio selects after it tells of the undo, or before.
Selection:Set({ mine, yours })
rest()
history.OnUndo.Fire("Renium: push")
Selection:Set({ pushed })
assert(is(mine, yours), "an undo of a push leaves the selection")
rest()
Selection:Set({ pushed })
history.OnRedo.Fire("Renium: push")
assert(is(mine, yours), "a redo too")
-- Once only, and not long after it: then somebody selected it.
Selection:Set({ pushed })
assert(is(pushed), "what somebody selects after it stays")
rest()
history.OnUndo.Fire("Renium: push")
now += 2
Selection:Set({ mine })
assert(is(mine))
rest()
history.OnUndo.Fire("Move part")
Selection:Set({ pushed })
assert(is(pushed), "an undo of the user's own work selects as Studio does")
rest()
Selection:Set({ mine, yours })
rest()
mine.here = false
history.OnUndo.Fire("Renium: push")
Selection:Set({ yours, pushed })
assert(is(yours), "what is gone cannot be selected again")

local script = thing("Main", true)
Selection:Set({ yours, script })
ui.actions.reveal.Triggered.Fire()
assert(#revealed == 1 and revealed[1] == script and shown == 0 and #notes == 0, "the script among what is selected")
inTree = false
ui.actions.reveal.Triggered.Fire()
assert(notes[1] == "Selected script is outside the synced tree" and shown == 1)
Selection:Set({ yours })
ui.actions.reveal.Triggered.Fire()
assert(notes[2] == "No script is selected" and shown == 2 and #revealed == 1)
print("User selection: kept through undo and redo of a push, and its script revealed")
