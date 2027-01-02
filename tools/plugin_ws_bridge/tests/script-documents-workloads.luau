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
-- nobody chose another tab, closed it or plays.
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
	{ "Shop", "view", true, "", true },
	{ "Shop", "view", false, "", true },
} do
	local documents, service, seen = studio()
	service.shows(case[1])
	local isOver = documents.keepFront(function() return not case[5] end)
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
	local isOver = documents.keepFront(function() return true end)
	service.shows("view")
	service.closed = true
	isOver()
	assert(#service.opened == 0, "a closed script stays closed")
end
do
	local documents, service = studio()
	local function told(name: string?): boolean
		return documents.cameBack(name)
	end
	assert(not told("Shop") and not told(nil), "somebody opened it")
	service.shows("Shop")
	local isOver = documents.keepFront(function() return true end)
	service.shows("view")
	assert(not told(nil))
	isOver()
	assert(not told(nil), "Studio tells late that the view was in front")
	assert(told("Shop") and told("Shop"), "nobody opened the script that came back")
	assert(not told(nil) and not told("Shop"), "once the view was in front, somebody opens it")
	service.shows("Shop")
	isOver = documents.keepFront(function() return true end)
	service.shows("view")
	isOver()
	assert(not told("Other") and not told("Shop"), "somebody was faster and opened both")
end
print("Script documents: the script in front before a test is in front after it")

-- The tabs of Studio's script editor around a push that replaces, moves and removes scripts.
local function editor()
	local tabs, service, place, refuses = {}, {}, {}, {}
	local function open(script, text, selection)
		local shown = { text = text or script.Source, selection = selection or { 1, 1, 1, 1 } }
		function shown.IsCommandBar() return script.bar == true end
		function shown.GetScript() return script end
		function shown.GetText() return shown.text end
		function shown.GetLineCount() return #string.split(shown.text, "\n") end
		function shown.GetLine(_, line) return string.split(shown.text, "\n")[line] end
		function shown.GetSelection() return table.unpack(shown.selection) end
		function shown.RequestSetSelectionAsync(_, ...)
			shown.selection = { ... }
			return true
		end
		function shown.EditTextAsync(_, edited, startLine, startCharacter, endLine, endCharacter)
			local lines = string.split(shown.text, "\n")
			local function before(line, character)
				return #table.concat(lines, "\n", 1, line - 1) + (if line > 1 then 1 else 0) + character - 1
			end
			local rest = string.sub(shown.text, before(endLine, endCharacter) + 1)
			shown.text = string.sub(shown.text, 1, before(startLine, startCharacter)) .. edited .. rest
			return true
		end
		function shown.CloseAsync()
			if refuses.throw then error(refuses.throw, 0) end
			if refuses.close then return false, refuses.close end
			table.remove(tabs, assert(table.find(tabs, shown)))
			return true
		end
		table.insert(tabs, shown)
		return shown
	end
	local function of(script)
		for _, shown in tabs do
			if shown.GetScript() == script then return shown end
		end
		return nil
	end
	function service.GetScriptDocuments() return table.clone(tabs) end
	function service.FindScriptDocument(_, script) return of(script) end
	function service.OpenScriptDocumentAsync(_, script)
		if refuses.open then return false, refuses.open end
		if not refuses.silent then open(script) end
		return true
	end
	function service.GetEditorSource() error("no editor source here") end
	local identity = {
		getRefPathParts = function(script) return script.path, { 1, 1 } end,
		pathCacheKey = function(path) return table.concat(path, "/") end,
		liveInstance = function(script) return if script and not script.gone then script else nil end,
		resolvePathSegments = function(path) return place[table.concat(path, "/")] end,
	}
	local function script(name, source, props)
		local made = { path = { "Workspace", name }, Source = source, id = `id of {name}` }
		for key, value in props or {} do made[key] = value end
		function made.GetDebugId() return made.id end
		function made.GetFullName() return table.concat(made.path, ".") end
		function made.IsA() return not made.isFolder end
		return made
	end
	local made = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeScriptDocuments.module.luau"), {
		environment = {
			game = { GetService = function() return service end },
			script = { Parent = {} },
			require = function() return identity end,
		},
	})()
	return made, { open = open, of = of, script = script, tabs = tabs, place = place, refuses = refuses }
end
local function fails(part, callback, ...)
	local ok, problem = pcall(callback, ...)
	assert(not ok and string.find(problem, part, 1, true), `"{part}" is not in {problem}`)
end

do
	local made, studio = editor()
	local old, new = studio.script("Main", "a\nbc"), studio.script("Main", "a\nbc")
	studio.open(old, "a\nbc draft", { 2, 9, 2, 1 })
	studio.open(studio.script("Bar", "", { bar = true }))
	studio.open(studio.script("Else", "", { path = { "Lighting", "Else" } }))
	assert(made.isOpen(old) and not made.isOpen(new))
	local unsaved = made.unsaved()
	assert(unsaved[old] == "a\nbc draft")
	unsaved[old] = nil
	assert(next(unsaved) == nil, "only a tab with other text is unsaved")
	local entries = made.capture({ "Workspace" })
	assert(#entries == 1 and entries[1].dirty and entries[1].key == "Workspace/Main" and entries[1].debugId == "id of Main")
	assert(#made.capture({ "Workspace" }, { ["Workspace/Other"] = true }) == 0)

	made.apply(entries, nil, nil, { [old] = new })
	local shown = studio.of(new)
	assert(shown.text == "a\nbc draft" and table.concat(shown.selection, " ") == "2 9 2 1", "the draft and the cursor go with the script")
	assert(studio.of(old) == nil and #studio.tabs == 3, "the tab of the old one is closed")

	-- One the push gave another source shows that, with the cursor inside it.
	local pushed = studio.script("Main", "x")
	made.apply(made.capture({ "Workspace" }), { [new] = true }, nil, { [new] = pushed })
	assert(studio.of(pushed).text == "x" and table.concat(studio.of(pushed).selection, " ") == "1 2 1 1" and not studio.of(new))

	-- One that left is looked for by its path, in the staged ones first, and is it only with the same id.
	pushed.gone = true
	local staged, again = studio.script("Main", "x"), studio.script("Main", "x")
	entries = made.capture({ "Workspace" })
	assert(not entries[1].dirty)
	made.apply(entries, nil, nil, nil, function(path) return if path[2] == "Main" then staged else nil end)
	assert(studio.of(staged) and not studio.of(pushed))
	staged.gone = true
	studio.place["Workspace/Main"] = again
	made.apply(made.capture({ "Workspace" }))
	assert(studio.of(again) and not studio.of(staged))
	again.gone = true
	studio.place["Workspace/Main"] = studio.script("Main", "x", { id = "another" })
	made.apply(made.capture({ "Workspace" }))
	assert(#studio.tabs == 2, "the tab of a removed script closes")

	local folder = studio.script("Kind", "")
	studio.open(folder)
	entries = made.capture({ "Workspace" })
	folder.isFolder = true
	fails("Could not restore open script document Workspace.Kind", made.apply, entries)
	folder.isFolder = false
	local next = studio.script("Kind", "")
	studio.refuses.open = "no room"
	fails("Could not open replacement script document Workspace.Kind: no room", made.apply, entries, nil, nil, { [folder] = next })
	studio.refuses.open, studio.refuses.silent = nil, true
	fails("did not open for Workspace.Kind", made.apply, entries, nil, nil, { [folder] = next })
	studio.refuses.silent, studio.refuses.close = nil, "busy"
	fails("Could not close replaced script document: busy", made.apply, entries, nil, nil, { [folder] = next })
	studio.refuses.close = nil
	studio.refuses.throw = "Studio is closing"
	fails("Could not close replaced script document: Studio is closing", made.apply, entries, nil, nil, { [folder] = next })
	studio.refuses.throw = nil
	made.close(folder)
	assert(not made.isOpen(folder) and made.isOpen(next))
	made.close(folder)
	-- A tab that its user closed while the push ran is closed.
	local gone, new = studio.script("Gone", "y"), studio.script("Gone", "y")
	studio.open(gone)
	entries = made.capture({ "Workspace" }, { ["Workspace/Gone"] = true })
	table.remove(studio.tabs, table.find(studio.tabs, entries[1].document))
	made.apply(entries, nil, nil, { [gone] = new })
	assert(studio.of(new) and not studio.of(gone), "the new script has the tab")
	local read, source = made.readSource(studio.script("Plain", "print(5)"))
	assert(read and source == "print(5)", "a script is read without the editor's help")
end

-- A script that comes anew takes over the tab of the one it replaces: with the
-- text and the place of that tab, or with what was known of it where Studio has
-- closed it meanwhile.
do
	local parent = {}
	local function script(name)
		local made = { Name = name, Source = "", Parent = parent }
		function made.IsA() return true end
		function made.GetFullName() return `Workspace.{name}` end
		return made
	end
	local open, documents, opened = {}, {}, 0
	local function tab(text, ...)
		local made = { text = text, cursor = { ... } }
		function made.GetText() return assert(made.text, "the tab is closed") end
		function made.GetSelection() return table.unpack(made.cursor) end
		function made.GetLineCount() return #string.split(made.text, "\n") end
		function made.GetLine(_, line) return string.split(made.text, "\n")[line] end
		function made.RequestSetSelectionAsync(_, ...) made.cursor = { ... } return true end
		function made.EditTextAsync(_, new) made.text = new return true end
		function made.CloseAsync() made.closed = made.text return true end
		return made
	end
	local service = {
		FindScriptDocument = function(_, one) return open[one] end,
		OpenScriptDocumentAsync = function(_, one) opened += 1 open[one] = tab("", 1, 1, 1, 1) return true end,
		GetEditorSource = function(_, one) return one.Source end, GetScriptDocuments = function() return documents end,
		UpdateSourceAsync = function(_, one, change) one.Source = change(one.Source) end,
	}
	local identity = { liveInstance = function(one) return if one and one.Parent then one else nil end, resolvePathSegments = function() return nil end }
	local own = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeScriptDocuments.module.luau"), { environment = {
		game = { GetService = function() return service end }, script = { Parent = {} }, require = function() return identity end,
	} })()
	for _, case in {
		{ "a tab that is still there", "mine", nil, "mine", 1 },
		{ "a tab that Studio has closed", nil, nil, "kept", 1 },
		{ "a script whose tab is open already", "mine", true, "mine", 0 },
	} do
		local old, new = script("Main"), script("Main")
		old.Parent, opened = nil, 0
		table.clear(open)
		if case[3] then open[new] = tab("", 1, 1, 1, 1) end
		local document = tab(case[2], 1, 3, 1, 2)
		documents = if case[2] then { document } else {}
		own.apply({ { instance = old, document = document, key = "k", source = "kept", pathSegments = { "Workspace", "Main" } } }, nil, nil, { [old] = new })
		assert(open[new].text == case[4], `{case[1]}: {open[new].text}`)
		assert(opened == case[5] and document.closed == case[2], `{case[1]}: {opened} tabs opened`)
	end
end
print("Script documents: a script gets the text its open tab already shows")
