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
	tab.cursor = { 1, 1, 1, 1 }
	function tab.GetSelection()
		return table.unpack(tab.cursor)
	end
	function tab.RequestSetSelectionAsync(_, ...)
		tab.cursor, tab.moved = { ... }, true
		return true
	end
	local function offset(line, character)
		local lines = string.split(tab.text, "\n")
		return #table.concat(lines, "\n", 1, line - 1) + (if line > 1 then 1 else 0) + character - 1
	end
	function tab.EditTextAsync(_, new, startLine, startCharacter, endLine, endCharacter)
		local first, last = offset(startLine, startCharacter), offset(endLine, endCharacter)
		tab.replaced = string.sub(tab.text, first + 1, last)
		local text = string.sub(tab.text, 1, first) .. new .. string.sub(tab.text, last + 1)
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

-- Who types in the tab keeps the cursor and the lines around: only what differs
-- is edited, and whole lines where a line has letters of more than one byte.
for _, case in {
	{ "a\nb\nc\n", "a\nB\nc\n", "b" },
	{ "a\nb\nc\n", "a\nb\nnew\nc\n", "" },
	{ "a\nb\nc\n", "a\nc\n", "b\n" },
	{ "a\nb", "a\nb\nc", "" },
	{ "local a = 1", "local a = 21", "" },
	{ "aaaa", "aa", "aa" },
	{ "", "print(1)", "" },
	{ "print(1)", "", "print(1)" },
	{ "a\n-- \u{e9} 1\nc\n", "a\n-- \u{e9} 2\nc\n", "-- \u{e9} 1\n" },
	{ "a\n-- \u{e9}", "a\n-- \u{e8}", "-- \u{e9}" },
	{ "x = '\u{e9}' -- 1\ny = 2\n", "x = '\u{e9}' -- 1\ny = 3\n", "2" },
} do
	documents, instance, tab = load(case[1])
	instance.Source = case[1]
	assert(documents.setSource(instance, case[2]))
	assert(tab.text == case[2] and instance.Source == case[2], `{case[1]} became {tab.text}`)
	assert(tab.edits == 1 and tab.replaced == case[3], `{case[1]}: replaced "{tab.replaced}"`)
end

-- A change on both sides of the cursor: it stays in its line, or where that was.
local function lines(...)
	return table.concat({ ... }, "\n")
end
local before = lines("local a = 1", "", "local function b()", "\treturn 1", "end", "", "local function c()", "\treturn 1", "end", "", "return c")
for _, case in {
	{ 8, lines("-- new", "local a = 2", "", "local function b()", "\treturn 1", "end", "", "local function c()", "\treturn 1", "end", "", "return b"), 9 },
	{ 9, lines("local a = 2", "", "local function c()", "\treturn 1", "end", "", "return b"), 5 },
	{ 4, lines("local a = 2", "", "local function b()", "\treturn 3", "end", "", "return b"), 4 },
	{ 4, "nothing of it", 1 },
} do
	documents, instance, tab = load(before)
	instance.Source, tab.cursor = before, { case[1], 2, case[1], 1 }
	assert(documents.setSource(instance, case[2]) and tab.text == case[2])
	assert(tab.moved and tab.cursor[1] == case[3] and tab.cursor[3] == case[3], `line {case[1]} is {tab.cursor[1]} now, not {case[3]}`)
end
documents, instance, tab = load(before)
instance.Source, tab.cursor = before, { 8, 2, 8, 2 }
assert(documents.setSource(instance, (string.gsub(before, "a = 1", "a = 2"))) and not tab.moved, "Studio moves it itself")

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

print("Script documents: a script gets the text its open tab already shows, and a tab only what differs")

-- Studio leaves its 3D view in front after a test. The script that was there
-- before comes back once, when Studio opens its command bar again, and only where
-- nobody chose another tab or closed it.
local function studio()
	local seen = {}
	local service = { ActiveScript = nil :: string?, opened = {}, closed = false }
	service.TextDocumentDidOpen = {
		Connect = function(_, handler)
			local connection = { Connected = true }
			function connection.Disconnect()
				connection.Connected, seen[connection] = false, nil
			end
			seen[connection] = handler
			return connection
		end,
	}
	function service.shows(name)
		service.ActiveScript = if name == "view" then nil else name
	end
	function service.opens(isCommandBar)
		for _, handler in table.clone(seen) do
			handler({ IsCommandBar = function() return isCommandBar end })
		end
	end
	function service.FindScriptDocument()
		return if service.closed then nil else {}
	end
	function service.OpenScriptDocumentAsync(_, script)
		table.insert(service.opened, script)
		service.shows(script)
	end
	local environment = {
		game = { GetService = function() return service end },
		script = { Parent = {} },
		require = function() return {} end,
		task = { spawn = function(act, ...) act(...) end },
	}
	local source = fs.readFile("tools/plugin_ws_bridge/BridgeScriptDocuments.module.luau")
	return luau.load(source, { environment = environment })(), service, seen
end
for _, case in {
	{ "Shop", "view", true, "Shop" },
	{ "Shop", "view", false, "Shop" },
	{ "Shop", "Other", true, "" },
	{ "Shop", "Shop", true, "" },
	{ "view", "view", true, "" },
} do
	local documents, service, seen = studio()
	service.shows(case[1])
	local isOver = documents.keepFront()
	service.shows("view")
	service.opens(false)
	assert(#service.opened == 0, "no tab moves while the test runs")
	service.shows(case[2])
	if case[3] then
		service.opens(true)
		service.shows("view")
	end
	isOver()
	local opened = table.concat(service.opened, ",")
	assert(opened == case[4], `{case[1]} in front, then {case[2]}: opened "{opened}"`)
	assert(next(seen) == nil, "nothing keeps listening after the test")
end
do
	local documents, service = studio()
	service.shows("Shop")
	local isOver = documents.keepFront()
	service.shows("view")
	service.closed = true
	isOver()
	assert(#service.opened == 0, "a closed script stays closed")
end
print("Script documents: the script in front before a test is in front after it")
