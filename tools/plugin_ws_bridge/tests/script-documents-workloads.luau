local fs = require("@lune/fs")
local luau = require("@lune/luau")

-- A script and its tab as Studio has them: a source the script is given
-- reaches its readers but not the open tab. An update replaces as much of the
-- tab as the script has, and an edit that changes no text of the tab does not
-- reach the script.
local function load(tabText: string?)
	local instance = { Source = "print(1)" }
	function instance.IsDescendantOf()
		return true
	end
	local tab = { text = tabText, edits = 0 }
	function tab.GetText()
		return tab.text
	end
	function tab.GetLineCount()
		return #string.split(tab.text, "\n")
	end
	function tab.GetLine(_, line)
		return string.split(tab.text, "\n")[line]
	end
	function tab.GetSelection()
		return 1, 1, 1, 1
	end
	function tab.RequestSetSelectionAsync()
		return true
	end
	function tab.EditTextAsync(_, text)
		if tab.text ~= text then
			tab.text, instance.Source = text, text
		end
		tab.edits += 1
		return true
	end
	local service = {}
	function service.FindScriptDocument()
		return if tab.text then tab else nil
	end
	function service.GetEditorSource()
		return instance.Source
	end
	function service.UpdateSourceAsync(_, _, callback)
		local text = callback(instance.Source)
		if tab.text then
			text ..= string.sub(tab.text, #instance.Source + 1)
			tab.text = text
		end
		instance.Source = text
	end
	local environment = {
		game = { GetService = function() return service end },
		script = { Parent = {} },
		require = function() return {} end,
	}
	local source = fs.readFile("tools/plugin_ws_bridge/BridgeScriptDocuments.module.luau")
	return luau.load(source, { environment = environment })(), instance, tab
end

local documents, instance, tab = load("print(1)")
assert(documents.setSource(instance, "print(2)"))
assert(instance.Source == "print(2)" and tab.text == "print(2)" and tab.edits == 1)

-- Somebody's Luau gives the script another text, then the old one is sent back.
instance.Source = "print(3)"
assert(documents.setSource(instance, "print(2)"))
assert(instance.Source == "print(2)" and tab.text == "print(2)", "the script has the text its tab showed all along")
instance.Source = "wait"
assert(documents.setSource(instance, "print(2)"))
assert(instance.Source == "print(2)" and tab.text == "print(2)", "nor does the end of a longer tab stay")

local _
documents, instance, _ = load(nil)
assert(documents.setSource(instance, "print(2)\r\n") and instance.Source == "print(2)\r\n")

-- A tab with other line ends holds the same text.
documents, instance, tab = load("print(1)\n")
instance.Source = "print(1)\n"
local written = 0
assert(documents.setSource(instance, "print(2)\r\n", nil, function() written += 1 end))
assert(written == 1 and tab.edits == 1)

-- `rbx me` on a script whose tab still shows a longer text.
documents, instance, tab = load('print("main")')
instance.Source, instance.Name = "print(1) a a", "Main"
instance.Parent = { GetChildren = function() return { instance } end }
function instance.IsA()
	return true
end
function instance.GetFullName()
	return "Workspace.Main"
end
local environment = {
	game = {
		GetService = function()
			return instance.Parent
		end,
	},
}
local creator = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeCreatorApi.module.luau"), { environment = environment })()
	.create({ assertRequestLeaseActive = function() end, scriptDocuments = documents })
local edited = creator.multiEdit({ filePath = "Workspace.Main", edits = { { oldString = "print(1)", newString = "print(2)" } } })
assert(edited.ok, edited.error)
assert(instance.Source == "print(2) a a" and tab.text == "print(2) a a", instance.Source)
edited = creator.multiEdit({ filePath = "Workspace.Main", edits = { { oldString = "absent", newString = "b" } } })
assert(not edited.ok and instance.Source == "print(2) a a")

print("Script documents: a script gets the text its open tab already shows")
