-- A plugin's panel and one it puts over the 3D view, read and used through
-- BridgePlugins.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector2 = roblox.Vector2
local clock = 0
local focus = nil
local SUPERCLASS = {
	TextButton = "GuiButton",
	GuiButton = "GuiObject",
	TextBox = "GuiObject",
	TextLabel = "GuiObject",
	Frame = "GuiObject",
	DockWidgetPluginGui = "PluginGui",
}

local function signal()
	local listeners = {}
	return {
		Connect = function(_, listener)
			listeners[listener] = true
			return {
				Disconnect = function()
					listeners[listener] = nil
				end,
			}
		end,
		Fire = function()
			for listener in table.clone(listeners) do
				listener()
			end
		end,
	}
end

local Object = {}
Object.__index = function(object, key)
	if key == "ContentText" then
		return object.Text
	end
	return Object[key]
end

function Object:IsA(className)
	local current = self.ClassName
	while current and current ~= className do
		current = SUPERCLASS[current]
	end
	return current ~= nil
end

function Object:GetChildren()
	return table.clone(self.children)
end

function Object:GetDescendants()
	local found = {}
	for _, child in self.children do
		table.insert(found, child)
		table.move(child:GetDescendants(), 1, #child:GetDescendants(), #found + 1, found)
	end
	return found
end

function Object:FindFirstChild(name)
	for _, object in self:GetDescendants() do
		if object.Name == name then
			return object
		end
	end
	return nil
end

function Object:FindFirstAncestorWhichIsA(className)
	local parent = self.Parent
	while parent and not parent:IsA(className) do
		parent = parent.Parent
	end
	return parent
end

function Object:IsFocused()
	return focus == self
end

function Object:GetPropertyChangedSignal()
	return self.changed
end

local function make(className, name, fields, children)
	local object = setmetatable({ ClassName = className, Name = name, Enabled = true, children = children or {} }, Object)
	object.changed, object.MouseButton1Down, object.clicked = signal(), signal(), signal()
	for key, value in fields or {} do
		object[key] = value
	end
	for _, child in object.children do
		child.Parent = object
	end
	return object
end

local function box(className, name, y, text, children)
	local fields = { AbsolutePosition = Vector2.new(0, y), AbsoluteSize = Vector2.new(100, 20), Text = text, PlaceholderText = "" }
	return make(className, name, fields, children)
end

local function moveTo(object, parent)
	table.remove(object.Parent.children, table.find(object.Parent.children, object))
	table.insert(parent.children, object)
	object.Parent = parent
end

local grown = box("TextLabel", "Said", 60, "nothing yet")
local fruit = box("TextBox", "Fruit", 20, "Apple")
local grow = box("TextButton", "Grow", 40, "Grow it")
local covered = box("TextButton", "Covered", 80, "Under it")
covered.deaf = true
local panel = make("DockWidgetPluginGui", "FruitPanel", { Title = "Fruit Panel", Enabled = false, AbsoluteSize = Vector2.new(100, 160) }, {
	box("TextLabel", "Heading", 0, "What to grow"),
	fruit,
	grow,
	grown,
	covered,
	box("Frame", "Row1", 100, nil, { box("TextButton", "Eat", 100, "Eat Kiwi") }),
	box("Frame", "Row2", 120, nil, { box("TextButton", "Eat", 120, "Eat Plum") }),
	box("TextButton", "Edge", 155, "Cut off"),
	box("TextButton", "Below", 200, "Out of view"),
})
grow.clicked:Connect(function()
	grown.Text = `grew {fruit.Text}`
end)
local harvest = box("TextButton", "Harvest", 0, "Harvest")
local layer = make("ScreenGui", "FruitHud", { DisplayOrder = 3, AbsoluteSize = Vector2.new(800, 600) }, { harvest })
local services = {
	PluginGuiService = make("PluginGuiService", "PluginGuiService", nil, { panel }),
	CoreGui = make("CoreGui", "CoreGui", nil, { make("ScreenGui", "RobloxGui", nil, { box("TextButton", "Own", 0, "Studio's own") }), make("ScreenGui", "PlayerList", nil, { box("TextLabel", "Player", 0, "Ann") }), layer }),
	StarterGui = make("StarterGui", "StarterGui", { ProcessUserInput = false }),
	Players = {},
	RunService = {
		IsRunning = function()
			return false
		end,
	},
	UserInputService = {},
}
local stoodIn = nil
local sent = {}
harvest.clicked:Connect(function()
	stoodIn = services.StarterGui.ProcessUserInput and layer.Parent
end)

function services.UserInputService:CreateVirtualInput(target)
	local input = {}
	local function under(at)
		for _, object in (target or layer):GetDescendants() do
			local from = object.AbsolutePosition
			if (object:IsA("GuiButton") or object:IsA("TextBox")) and at.Y >= from.Y and at.Y < from.Y + 20 then
				return object
			end
		end
		return nil
	end
	function input:SendMousePosition(at) table.insert(sent, `to {at.X},{at.Y}`) end
	function input:SendPointerAction(at, action) table.insert(sent, `wheel {action.Wheel} at {at.X},{at.Y}`) end
	function input:SendKey(down, key) table.insert(sent, `{key.Name} {if down then "down" else "up"}`) end
	function input:SendMouseButton(at, button, down)
		table.insert(sent, `{button.Name} {if down then "down" else "up"}`)
		local object = under(at)
		if not object or object.deaf then
			return
		elseif down then
			focus = if object:IsA("TextBox") then object else nil
			object.MouseButton1Down:Fire()
		else
			object.clicked:Fire()
		end
	end
	function input:SendTextInput(text)
		focus.Text = if focus.SelectionStart == 1 and focus.CursorPosition == #focus.Text + 1 then text else focus.Text .. text
		focus.SelectionStart = nil
		focus.changed:Fire()
	end
	return input
end

-- A thing in the 3D view.
local door = { pivot = Vector2.new(300, 200), inView = true }
function door:IsA(className) return className == "PVInstance" end
function door:GetPivot() return { Position = self } end

local BridgePlugins = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgePlugins.module.luau"), {
	debugName = "BridgePlugins",
	environment = {
		Enum = roblox.Enum,
		Vector2 = Vector2,
		workspace = {
			CurrentCamera = {
				WorldToViewportPoint = function(_, place) return place.pivot, place.inView end,
				ViewportPointToRay = function(_, x, y) return { Origin = Vector2.new(x, y), Direction = Vector2.new(0, 0) } end,
			},
			Raycast = function(_, from) return if from == door.pivot then { Instance = "Door" } else nil end,
		},
		game = {
			GetService = function(_, name)
				return services[name]
			end,
		},
		os = {
			clock = function()
				return clock
			end,
		},
		task = {
			wait = function(seconds)
				clock += seconds or 1 / 60
				if clock > 100 and fruit.Text == "Plum" then
					grown.Text = "Plum is ripe"
				end
			end,
		},
	},
})()

local plugins = BridgePlugins.create({
	world = function(wanted)
		if wanted == "Workspace.Door" then return door end
		return nil, `{wanted} is not there`
	end,
	pathOf = function(instance) return `Workspace.{instance}` end,
	area = function()
		return 0, 0, Vector2.new(800, 600)
	end,
	intoView = function() end,
	move = moveTo,
	path = function(_, object)
		return object.Name
	end,
	resolve = function()
		error("not a path")
	end,
	texts = function(object)
		return { object.Text }
	end,
	visible = function()
		return true
	end,
})

local function lines(...)
	return table.concat({ ... }, "\n")
end

local function same(what, got, expected)
	if got ~= expected then
		error(`{what}:\n{got}\ninstead of:\n{expected}`)
	end
end

local function act(name, actions)
	for step, action in actions do
		action.step, action.button = step, action.button or "left"
	end
	return plugins.panel({ panel = name, actions = actions })
end

local function refused(name, actions)
	local ok, why = pcall(act, name, actions)
	assert(not ok, `{name} took it`)
	return why
end

local listed = {}
for _, one in plugins.panels().panels do
	table.insert(listed, `{one.name} {one.open}`)
end
same("the panels", table.concat(listed, ", "), "Fruit Panel false, FruitHud true")

local shown = plugins.panel({ panel = "fruit panel" })
assert(panel.Enabled and shown.away == 1, "a look opens the panel and counts what is out of view")
same(
	"what the panel shows",
	table.concat(shown.shows, "\n"),
	lines(
		'Heading "What to grow"',
		'Fruit [box] "Apple"',
		'Grow [button] "Grow it"',
		'Said "nothing yet"',
		'Covered [button] "Under it"',
		'Row1.Eat [button] "Eat Kiwi"',
		'Row2.Eat [button] "Eat Plum"',
		'Edge [button] "Cut off"'
	)
)

act("Fruit Panel", { { type = "click", path = "Fruit" }, { type = "text", text = "Kiwi" }, { type = "click", path = "Grow it" } })
local open = plugins.panels().panels[1]
assert(open.shows[2] == 'Fruit [box] "Kiwi"' and open.shows[4] == 'Said "grew Kiwi"', "the panels tell what the open ones show")
assert(string.find(refused("Fruit Panel", { { type = "text", text = "s" } }), "No text box has the focus", 1, true))
act("Fruit Panel", { { type = "click", path = "Fruit" } })
act("Fruit Panel", { { type = "text", text = "s" } })
same("text in a box clicked before", fruit.Text, "Kiwis")

grown.Text = string.rep("é", 100)
same("a long text, cut between two letters", plugins.panel({ panel = "Fruit Panel" }).shows[4], `Said "{string.rep("é", 59)}..."`)

clock = 95
act("Fruit Panel", { { type = "click", path = "Fruit" }, { type = "text", text = "Plum" }, { type = "wait-for", path = "Plum is ripe and not grew Kiwi", ms = 20000 } })
assert(clock < 105, "a wait ends with its condition")

act("Fruit Panel", { { type = "click", path = "Edge" } })
assert(string.find(refused("Fruit Panel", { { type = "click", path = "Covered" } }), "did not hear the click", 1, true))
assert(string.find(refused("Fruit Panel", { { type = "click", path = "Pear" } }), 'shows no "Pear". It takes input at: Fruit, Grow', 1, true))
assert(string.find(refused("Fruit Panel", { { type = "click", path = "Eat" } }), '2 are called "Eat"; name one: Row1.Eat, Row2.Eat', 1, true))
assert(string.find(refused("Nothing", {}), "There are: Fruit Panel, FruitHud", 1, true))

act("FruitHud", { { type = "click", path = "Harvest" } })
assert(stoodIn == services.StarterGui, "Studio takes no virtual input in CoreGui")
refused("FruitHud", { { type = "click", path = "Pear" } })
assert(layer.Parent == services.CoreGui and layer.DisplayOrder == 3 and not services.StarterGui.ProcessUserInput, "the layer is back as it was")

local function sends(name, actions)
	table.clear(sent)
	act(name, actions)
	return table.concat(sent, ", ")
end
same("a wheel over a name", sends("Fruit Panel", { { type = "scroll", path = "Said", delta = -2 } }), "to 50,70, wheel -2 at 50,70")
same("a place by numbers", sends("Fruit Panel", { { type = "move", x = 7, y = 9 } }), "to 7,9")
same(
	"a button held while a key is pressed",
	sends("Fruit Panel", {
		{ type = "button", x = 7, y = 9, button = "right", down = true },
		{ type = "key", key = "A", down = true },
		{ type = "key", key = "A", down = false },
		{ type = "button", x = 7, y = 9, button = "right", down = false },
	}),
	"to 7,9, MouseButton2 down, A down, A up, to 7,9, MouseButton2 up"
)
local started = clock
local dragged = sends("Fruit Panel", { { type = "drag", path = "Heading", toX = 50, toY = 110, ms = 100 } })
assert(clock - started >= 0.1, "a drag takes its time")
assert(string.find(dragged, "^to 50,10, MouseButton1 down, to ") and string.find(dragged, "to 50,110, MouseButton1 up$"), dragged)
assert(#string.split(dragged, "to 50,") > 5, "and passes what lies between")
started = clock
act("Fruit Panel", { { type = "wait", ms = 1500 }, { type = "click", path = "Pear", optional = true } })
assert(clock - started >= 1.5, "a click that may be missing is left out")
assert(string.find(refused("Fruit Panel", { { type = "move" } }), "Say where", 1, true))
assert(string.find(refused("Fruit Panel", { { type = "wait", ms = 1 }, { type = "text", text = "s" } }), "^Action 2: "))

-- The 3D view: a click says what stands there.
local looked = act("view", { { type = "click", path = "Workspace.Door" }, { type = "click", x = 5, y = 6 } })
same("what was hit", table.concat(looked.hits, ", "), "Workspace.Door, nothing")
assert(string.find(refused("view", { { type = "click", path = "Workspace.Gone" } }), "Workspace.Gone is not there", 1, true))
act("view", { { type = "click", path = "Workspace.Gone", optional = true }, { type = "wait-for", path = "Workspace.Door", ms = 1000 }, { type = "wait-for", path = "not Workspace.Gone", ms = 1000 } })
same("a wait in the 3D view", refused("view", { { type = "wait-for", path = "Workspace.Gone", ms = 1000 } }), "Waited 1 s for Workspace.Gone")
door.inView = false
assert(string.find(refused("view", { { type = "click", path = "Workspace.Door" } }), "out of view: rbx l --edit", 1, true))

assert(plugins.panel({ panel = "Fruit Panel", close = true }).closed and not panel.Enabled)

-- A picture of a panel is taken of a copy of it over the 3D view, which is no
-- larger than that; what cannot be copied is left out.
do
	local source = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgePlugins.module.luau"), "\r\n", "\n")
	local first = assert(source:find("\tfunction plugins.copy(", 1, true))
	local function thing(class)
		return setmetatable({ ClassName = class, children = {} }, { __newindex = function(one, key, value)
			if key == "Parent" then table.insert(value.children, one) else rawset(one, key, value) end
		end })
	end
	local function panel(isWindow, x, y)
		return { AbsoluteSize = Vector2.new(x, y), ZIndexBehavior = "Sibling", IsA = function(_, class) return class == "PluginGui" and isWindow end, GetChildren = function()
			return { { Clone = function() return thing("TextLabel") end }, { Clone = function() return nil end } }
		end }
	end
	local opened, panels = nil, { Wide = panel(true, 1600, 600), Small = panel(true, 200, 100), Hud = panel(false, 800, 600) }
	local copy = luau.load("local plugins = {}\n" .. source:sub(first, assert(source:find("\n\treturn plugins\n", first, true))) .. "\nreturn plugins.copy", { environment = {
		find = function(wanted) return panels[wanted], wanted end,
		open = function(_, name) opened = name end,
		Instance = { new = thing },
		UDim2 = roblox.UDim2, Enum = { StudioStyleGuideColor = { MainBackground = "background" } },
		settings = function() return { Studio = { Theme = { GetColor = function(_, which) return `Studio's {which}` end } } } end,
		workspace = { CurrentCamera = { ViewportSize = Vector2.new(800, 600) } },
	} })()
	local function look(name)
		local screen = copy(name)
		assert(opened == name and screen.ClassName == "ScreenGui" and screen.IgnoreGuiInset and screen.ZIndexBehavior == "Sibling", "it is open and stands in front")
		local frame, inside = screen.children[1], {}
		for _, child in frame.children do table.insert(inside, if child.ClassName == "UIScale" then `{child.Scale}` else child.ClassName) end
		return `{frame.Name} {frame.Size.X.Offset}x{frame.Size.Y.Offset} {frame.BackgroundColor3 or frame.BackgroundTransparency}: {table.concat(inside, " ")}`
	end
	same("a window wider than the view", look("Wide"), "Panel 1600x600 Studio's background: 0.5 TextLabel")
	same("a small one", look("Small"), "Panel 200x100 Studio's background: 1 TextLabel")
	same("one over the view", look("Hud"), "Panel 800x600 1: TextLabel")
end
