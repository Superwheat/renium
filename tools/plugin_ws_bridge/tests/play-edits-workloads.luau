-- What a running Play shows of an edit of StarterGui: the same element, the
-- clones scripts made of a template, and nothing a script has changed.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local Identity = require("../BridgeIdentity.module")

local UDim2 = roblox.UDim2

-- Lune gives an instance another handle each time, which is no key of a table.
local Element = {}
Element.__index = Element
function Element:GetChildren()
	return table.clone(self.children)
end
function Element:GetDescendants()
	local found = {}
	for _, child in self.children do
		table.insert(found, child)
		for _, below in child:GetDescendants() do
			table.insert(found, below)
		end
	end
	return found
end
function Element:FindFirstChild(name)
	for _, child in self.children do
		if child.Name == name then
			return child
		end
	end
	return nil
end
function Element:IsA(class)
	return class == "GuiObject" and self.Visible ~= nil or class == "LuaSourceContainer" and self.Source ~= nil
end
function Element:FindFirstChildWhichIsA(class)
	for _, below in self:GetDescendants() do
		if below:IsA(class) then return below end
	end
	return nil
end
function Element:IsDescendantOf() return true end
function Element:GetAttribute(name)
	return self.attributes[name]
end
function Element:add(child)
	child.Parent = self
	table.insert(self.children, child)
end

local function build(class, name, fields, ...)
	local made = setmetatable(table.clone(fields), Element)
	made.ClassName, made.Name, made.children = class, name, {}
	if made.Visible == nil and string.find(class, "^Text") or class == "Frame" then
		made.Visible = true
	end
	for _, child in { ... } do
		made:add(child)
	end
	return made
end

local NARROW, WIDE = UDim2.new(1, 0, 0, 20), UDim2.new(1, 0, 0, 34)
local function slot(name, shown)
	return build("TextButton", name, { Visible = shown }, build("Frame", "Icon", { Size = NARROW }, build("UICorner", "Corner", {})), build("TextLabel", "Label", { TextSize = 18, Size = NARROW }))
end
local function trade()
	return build("ScreenGui", "Trade", {},
		build("Frame", "Window", { Size = NARROW },
			slot("Template", false),
			build("TextLabel", "Title", { TextSize = 18, Size = NARROW }),
			build("Frame", "Mine", {}, build("TextLabel", "Ready", { TextSize = 18 })),
			build("Frame", "Theirs", {}, build("TextLabel", "Ready", { TextSize = 18 }))))
end

local function shop()
	return build("ScreenGui", "Shop", {}, build("Frame", "Grid", {}, slot("Card", false)))
end

local starter = build("StarterGui", "StarterGui", {}, trade(), shop())
local shown = build("PlayerGui", "PlayerGui", {}, trade(), shop())
shown:FindFirstChild("Shop"):FindFirstChild("Grid"):add(slot("PartyHat", true))
local window = shown:FindFirstChild("Trade"):FindFirstChild("Window")
local mine = window:FindFirstChild("Mine")
for index = 1, 3 do
	mine:add(slot(`Slot{index}`, true))
end
mine:add(build("TextLabel", "Row", { TextSize = 18, Size = NARROW }))
window.Size = WIDE

local function luaScript(name, source)
	return build("Script", name, { Source = source })
end
local services = {
	ServerScriptService = build("ServerScriptService", "Scripts", {}, luaScript("Main", "new"), luaScript("Twice", "old"), luaScript("Twice", "new"), build("Folder", "Shop", {}, luaScript("Prices", "old"))),
	StarterGui = starter,
	Players = { LocalPlayer = { FindFirstChildOfClass = function() return shown end } },
}
local PlayEdits = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgePlayEdits.module.luau"), {
	debugName = "BridgePlayEdits",
	environment = { game = { GetService = function(_, name) return services[name] end, FindService = function(_, name) return services[name] end }, typeof = typeof },
})()
local stored = {}
local api = PlayEdits.create({
	storedInstance = function(service, id)
		assert(service == "StarterGui")
		return stored[id]
	end,
	serializeValue = function(value) return { sent = value } end,
	pack = function(instance) return `{instance.Name} packed` end,
	pathOf = Identity.getRefPathParts,
	childOf = Identity.resolveOrdinalChild,
	decodeValue = function(raw) return true, raw end,
	valuesEqual = function(left, right) return left == right end,
	unpack = function(name)
		return setmetatable({}, { __newindex = function(_, _, parent) parent:add(build("UIPadding", name, {})) end })
	end,
})

local function give(path, values)
	local segments = string.split(`StarterGui.Trade.{path}`, ".")
	return api.showEditedInterface({ edits = { { segments = segments, ordinals = {}, values = values } }, added = {} })
end

local label = give("Window.Template.Label", { TextSize = 11, Size = WIDE })
assert(label.shown == 8 and #label.kept == 0 and #label.missing == 0)
assert(#label.clones == 1 and label.clones[1] == "3 of Trade.Window.Template.Label")
for index = 1, 3 do
	local copy = mine:FindFirstChild(`Slot{index}`):FindFirstChild("Label")
	assert(copy.TextSize == 11 and copy.Size == WIDE)
end
assert(mine:FindFirstChild("Row").TextSize == 18, "an element a script made by itself stays")
assert(starter:FindFirstChild("Trade"):FindFirstChild("Window"):FindFirstChild("Template"):FindFirstChild("Label").TextSize == 11, "the next respawn has it")

local icon = give("Window.Template.Icon", { Size = WIDE })
assert(icon.shown == 4 and #icon.kept == 0 and icon.clones[1] == "3 of Trade.Window.Template.Icon")
local card = shown:FindFirstChild("Shop"):FindFirstChild("Grid"):FindFirstChild("PartyHat")
assert(card:FindFirstChild("Icon").Size == NARROW, "the clone of another window's template stays")

local function add(path)
	local segments = string.split(`StarterGui.Trade.{path}`, ".")
	return api.showEditedInterface({ edits = {}, added = { { segments = segments, ordinals = {}, model = segments[#segments] } } })
end
local padded = add("Window.Template.Padding")
assert(padded.shown == 4 and padded.clones[1] == "3 of Trade.Window.Template.Padding" and #padded.missing == 0)
assert(mine:FindFirstChild("Slot2"):FindFirstChild("Padding").ClassName == "UIPadding")
local template = starter:FindFirstChild("Trade"):FindFirstChild("Window"):FindFirstChild("Template")
assert(template:FindFirstChild("Padding") == nil, "the server gives the client's StarterGui the new element")
assert(add("Window.Title").missing[1] == "Trade.Window.Title", "one that is there already was remade")
assert(add("Window.Gone.Padding").missing[1] == "Trade.Window.Gone.Padding")

local ready = give("Window.Mine.Ready", { TextSize = 12 })
assert(ready.shown == 1 and #ready.clones == 0)
assert(window:FindFirstChild("Theirs"):FindFirstChild("Ready").TextSize == 18, "an element with the same name in StarterGui is no clone")

assert(give("Window.Tip", { Size = NARROW }).missing[1] == "Trade.Window.Tip")
local kept = give("Window", { Size = UDim2.new(0, 1, 0, 1) })
assert(kept.shown == 0 and kept.kept[1] == "Trade.Window.Size")
assert(window.Size == WIDE, "what a script has set stays")

local function others(...)
	local scripts = {}
	for _, path in { ... } do
		table.insert(scripts, { path = string.split(`ServerScriptService.{path}`, "."), class = "Script", source = "new" })
	end
	return table.concat(api.otherScripts({ scripts = scripts }).others, " ")
end
assert(others("Main", "Twice", "Gone", "Shop.Gone") == "", "a script that is right or gone is no other one")
assert(others("Main", "Shop.Prices") == "ServerScriptService.Shop.Prices")
-- What the edit itself says of them: what only a start shows is named.
do
	local made = trade()
	build("StarterGui", "StarterGui", {}, made)
	stored = { window = made:FindFirstChild("Window"), made = made, label = made:FindFirstChild("Window"):FindFirstChild("Title") }
	stored.window.attributes = { Shade = "dark" }
	local edited = api.editedInterface({
		edited = { { ids = { "window", "gone" }, names = { "Size", "@Shade", "Parent", "NoSuchName" } }, { ids = { "label" }, names = { "TextSize", "Name" } } },
		added = {},
	})
	assert(#edited.edits == 2 and table.concat(edited.edits[1].segments, ".") == "StarterGui.Trade.Window", table.concat(edited.edits[1].segments, "."))
	assert(edited.edits[1].values.Size.sent == NARROW and edited.edits[1].values["@Shade"].sent == "dark" and edited.edits[2].values.TextSize.sent == 18)
	assert(table.concat(edited.later, " ") == "Trade.Window.Parent Trade.Window.NoSuchName Trade.Window.Title.Name", table.concat(edited.later, " "))
	stored.coded = build("Frame", "Coded", {}, luaScript("Code", "return 1"))
	made:add(stored.coded)
	edited = api.editedInterface({ edited = {}, added = { "window", "label", "coded", "gone", "gone too" } })
	assert(#edited.added == 1 and edited.added[1].model == "Window packed", "what stands in another new one comes with it")
	table.sort(edited.later)
	assert(table.concat(edited.later, " | ") == "Trade.Coded | what the edit removed gone", table.concat(edited.later, " | "))
end
print("Edits of the interface reach a running Play: the element, the clones of a template, nothing a script holds")
