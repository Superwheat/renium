local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local scheduler = require("@lune/task")
local virtualClock = 100
local virtualOs = setmetatable({
	clock = function()
		return virtualClock
	end,
}, { __index = os })
local virtualTask = {
	wait = function(seconds)
		local step = if type(seconds) == "number" and seconds > 0 then seconds else 1 / 60
		virtualClock += step
		return step
	end,
	spawn = scheduler.spawn,
	defer = scheduler.defer,
	delay = scheduler.delay,
	cancel = scheduler.cancel,
}

local Vector2, Vector3, CFrame = roblox.Vector2, roblox.Vector3, roblox.CFrame
-- Roblox hands out one object per enum item, Lune a new one each time.
local Enum = setmetatable({}, {
	__index = function(enums, name)
		local items, byName = roblox.Enum[name]:GetEnumItems(), {}
		for _, item in items do
			byName[item.Name] = item
		end
		byName.GetEnumItems = function()
			return items
		end
		enums[name] = byName
		return byName
	end,
})
local INSET = Vector2.new(0, 58)
local CENTER = Vector2.new(640, 360)

local SUPERCLASS = {
	CoreGui = "BasePlayerGui",
	PlayerGui = "BasePlayerGui",
	ScreenGui = "LayerCollector",
	Frame = "GuiObject",
	TextLabel = "GuiObject",
	TextBox = "GuiObject",
	ImageButton = "GuiButton",
	ImageLabel = "GuiObject",
	TextButton = "GuiButton",
	ViewportFrame = "GuiObject",
	GuiButton = "GuiObject",
	Part = "BasePart",
	Workspace = "Model",
	DragDetector = "ClickDetector",
}

-- What the engine does, as read from Studio's VirtualInput: pointer events
-- refuse a point over a CoreGui GuiButton or Active element, keys refuse while
-- a menu is open, a CoreGui TextBox is focused or a rendered CoreGui object is
-- selected. That a hidden selection stops counting, that a left click on a
-- game TextBox focuses it and that a press elsewhere releases that focus are
-- assumptions the maintainer verifies live.
local engine = { frame = 0 }
local BOUND = "VirtualInput::SendKey: key is permanently bound to a CoreGUI core action. VirtualInput cannot process this key."
local coreGui
local playerGui

local Fake = {}
Fake.__index = function(instance, key)
	local value = rawget(instance, "props")[key]
	if value ~= nil then
		return value
	end
	return Fake[key]
end
Fake.__newindex = function(instance, key, value)
	local props = rawget(instance, "props")
	if key == "Parent" then
		if props.Destroyed then
			error(`The Parent property of {props.Name} is locked`)
		end
		if
			engine.refuseCoreMoves
			and instance:IsDescendantOf(coreGui)
			and value ~= nil
			and value ~= coreGui
			and not value:IsDescendantOf(coreGui)
		then
			error(`The Parent property of {props.Name} is locked`)
		end
		local previous = props.Parent
		if previous ~= nil then
			local siblings = rawget(previous, "children")
			table.remove(siblings, table.find(siblings, instance))
		end
		if value ~= nil then
			table.insert(rawget(value, "children"), instance)
		end
	end
	props[key] = value
end
function Fake:IsA(className)
	local current = self.ClassName
	while current ~= nil do
		if current == className then
			return true
		end
		current = SUPERCLASS[current]
	end
	return className == "Instance"
end
function Fake:GetChildren()
	return table.clone(rawget(self, "children"))
end
function Fake:GetDescendants()
	local result = {}
	local function walk(node)
		for _, child in rawget(node, "children") do
			result[#result + 1] = child
			walk(child)
		end
	end
	walk(self)
	return result
end
function Fake:FindFirstChildOfClass(className)
	for _, child in rawget(self, "children") do
		if child.ClassName == className then
			return child
		end
	end
	return nil
end
function Fake:FindFirstChildWhichIsA(className, recursive)
	for _, child in if recursive then self:GetDescendants() else self:GetChildren() do
		if child:IsA(className) then
			return child
		end
	end
	return nil
end
function Fake:FindFirstAncestorWhichIsA(className)
	local current = self.Parent
	while current ~= nil and not current:IsA(className) do
		current = current.Parent
	end
	return current
end
function Fake:FindFirstAncestorOfClass(className)
	local current = self.Parent
	while current ~= nil and current.ClassName ~= className do
		current = current.Parent
	end
	return current
end
function Fake:IsDescendantOf(ancestor)
	local current = self.Parent
	while current ~= nil do
		if current == ancestor then
			return true
		end
		current = current.Parent
	end
	return false
end
function Fake:GetFullName()
	local parts = {}
	local current = self
	while current ~= nil do
		table.insert(parts, 1, current.Name)
		current = current.Parent
	end
	return table.concat(parts, ".")
end
function Fake:GetDebugId()
	return rawget(self, "debugId")
end
function Fake:Destroy()
	self.Parent = nil
	rawget(self, "props").Destroyed = true
end
function Fake:WaitForChild()
	return nil
end
function Fake:ReleaseFocus()
	if engine.focusedTextBox == self then
		engine.focusedTextBox = nil
	end
end
function Fake:CaptureFocus()
	engine.focusedTextBox = self
	engine.focusFrame = engine.frame
end
local function rendered(object)
	local current = object
	while current ~= nil do
		if current:IsA("GuiObject") then
			if not current.Visible then
				return false
			end
		elseif current:IsA("ScreenGui") then
			return current.Enabled
		end
		current = current.Parent
	end
	return false
end
function Fake:GetGuiObjectsAtPosition(x, y)
	local layers = {}
	local function collect(node)
		for _, child in rawget(node, "children") do
			if child:IsA("ScreenGui") then
				if child.Enabled then
					layers[#layers + 1] = child
				end
			elseif not child:IsA("GuiObject") then
				collect(child)
			end
		end
	end
	collect(self)
	table.sort(layers, function(a, b)
		return a.DisplayOrder > b.DisplayOrder
	end)
	local hits = {}
	for _, layer in layers do
		local layerHits = {}
		for _, object in layer:GetDescendants() do
			if object:IsA("GuiObject") and rendered(object) then
				local position, size = object.AbsolutePosition, object.AbsoluteSize
				if x >= position.X and y >= position.Y and x <= position.X + size.X and y <= position.Y + size.Y then
					table.insert(layerHits, 1, object)
				end
			end
		end
		table.move(layerHits, 1, #layerHits, #hits + 1, hits)
	end
	return hits
end

local function newSignal()
	local handlers = {}
	return {
		Connect = function(_, handler)
			handlers[#handlers + 1] = handler
			return {
				Disconnect = function()
					local index = table.find(handlers, handler)
					if index then
						table.remove(handlers, index)
					end
				end,
			}
		end,
		Fire = function(_, ...)
			for _, handler in table.clone(handlers) do
				handler(...)
			end
		end,
	}
end

local nextDebugId = 0
local function new(className, parent, props)
	nextDebugId += 1
	local instance = setmetatable({
		props = { Name = className, ClassName = className },
		children = {},
		debugId = `debug-{nextDebugId}`,
	}, Fake)
	local raw = rawget(instance, "props")
	if instance:IsA("GuiObject") then
		raw.Visible = true
		raw.Active = false
		raw.ClipsDescendants = false
		raw.BackgroundTransparency = 1
		raw.Image = ""
		raw.ImageTransparency = 0
		raw.ContentText = ""
		raw.Transparency = 0
		raw.Text = ""
		raw.AbsolutePosition = Vector2.new(0, 0)
		raw.AbsoluteSize = Vector2.new(0, 0)
	end
	if instance:IsA("GuiButton") then
		raw.Activated = newSignal()
		raw.MouseButton1Click = newSignal()
	end
	if instance:IsA("ScreenGui") then
		raw.Enabled = true
		raw.DisplayOrder = 0
	end
	for key, value in props or {} do
		raw[key] = value
	end
	if parent ~= nil then
		instance.Parent = parent
	end
	return instance
end
local function at(x, y, width, height)
	return Vector2.new(x, y), Vector2.new(width, height)
end

local function coreGuiHit(position)
	for _, object in coreGui:GetGuiObjectsAtPosition(position.X - INSET.X, position.Y - INSET.Y) do
		if object:IsA("GuiButton") or object.Active then
			return true
		end
	end
	return false
end
local function coreKeyboardFocus()
	local selected = engine.selectedCore
	return engine.menuOpen
		or (selected ~= nil and selected:IsDescendantOf(coreGui) and rendered(selected))
		or (engine.focusedTextBox ~= nil and engine.focusedTextBox:IsDescendantOf(coreGui))
end
local virtualInput = {}
function virtualInput:SendMouseButton(position, button, down)
	if coreGuiHit(position) then
		error(("VirtualInput::SendMouseButton: position (%.1f, %.1f) hits CoreGUI."):format(position.X, position.Y))
	end
	if (engine.buttons[button.Name] or false) == down then
		error("VirtualInput::SendMouseButton: duplicate button state.")
	end
	engine.buttonChanges[button.Name] = { frame = engine.frame, before = engine.buttons[button.Name] == true }
	engine.buttons[button.Name] = down
	table.insert(engine.delivered, `{button.Name} {if down then "down" else "up"}`)
	table.insert(engine.pointerFrames, engine.frame)
	engine.lastButton = position
	if button == Enum.UserInputType.MouseButton1 then
		local target = nil
		for _, object in playerGui:GetGuiObjectsAtPosition(position.X - INSET.X, position.Y - INSET.Y) do
			if object:IsA("GuiButton") or object:IsA("TextBox") then
				target = object
				break
			end
		end
		if down then
			engine.pressTarget = target
			local focused = engine.focusedTextBox
			if focused ~= nil and focused ~= target and focused:IsDescendantOf(playerGui) then
				engine.focusedTextBox = nil
			end
		elseif target ~= nil and target == engine.pressTarget then
			if target:IsA("TextBox") then
				if not engine.refuseFocus then
					target:CaptureFocus()
				end
			elseif not engine.swallowClicks then
				target.MouseButton1Click:Fire()
				target.Activated:Fire()
			end
		end
	end
end
function virtualInput:SendMousePosition(position)
	if coreGuiHit(position) then
		error(("VirtualInput::SendMousePosition: position (%.1f, %.1f) hits CoreGUI."):format(position.X, position.Y))
	end
	table.insert(engine.delivered, "move")
	table.insert(engine.pointerFrames, engine.frame)
	engine.lastMove = position
end
function virtualInput:SendKey(down, keyCode, repeated)
	if coreKeyboardFocus() then
		error(engine.focusRefusal)
	end
	local bound = engine.boundKeys[keyCode.Name]
	if bound and not (keyCode.Name == "One" and engine.hiddenCore.Backpack) then
		error(bound)
	end
	if repeated and keyCode ~= Enum.KeyCode.Backspace then
		error("VirtualInput::SendKey: isRepeatedKey is only valid for text manipulation keys.")
	end
	table.insert(engine.delivered, `{keyCode.Name} {if down then "down" else "up"}`)
	engine.keysDown[keyCode.Name] = if down then true else nil
end
-- Text reaches a game TextBox only from the frame after its focus landed,
-- and `dropTextSends` emulates the engine dropping that many sends outright.
function virtualInput:SendTextInput(text)
	if coreKeyboardFocus() then
		error("VirtualInput::SendTextInput: CoreGUI has keyboard focus. VirtualInput cannot process this key.")
	end
	table.insert(engine.delivered, `text {text}`)
	local box = engine.focusedTextBox
	if box == nil or box:IsDescendantOf(coreGui) or engine.frame <= (engine.focusFrame or -1) then
		return
	end
	if engine.dropTextSends > 0 then
		engine.dropTextSends -= 1
		return
	end
	box.Text = box.Text .. text
end

local players = new("Players", nil, { Name = "Players" })
local localPlayer = new("Player", players, { Name = "Player1" })
local guiService = setmetatable({
	GetGuiInset = function()
		return INSET, Vector2.new(0, 0)
	end,
}, {
	__index = function(_, key)
		if key == "MenuIsOpen" then
			return engine.menuOpen
		end
		return nil
	end,
})
local starterGui = {
	GetCoreGuiEnabled = function(_, kind)
		return not engine.hiddenCore[kind.Name]
	end,
	SetCoreGuiEnabled = function(_, kind, enabled)
		engine.toggles += 1
		for name, overlay in engine.overlays do
			if kind == Enum.CoreGuiType.All or kind.Name == name then
				engine.hiddenCore[name] = not enabled
				overlay.Visible = enabled
			end
		end
	end,
}
local consoleMessage
local services = {
	HttpService = { GenerateGUID = function() return "test-runtime" end },
	LogService = {
		MessageOut = { Connect = function(_, callback) consoleMessage = callback return { Disconnect = function() end } end },
		GetLogHistory = function() return {} end,
	},
	UserInputService = {
		MouseBehavior = Enum.MouseBehavior.Default,
		CreateVirtualInput = function()
			return virtualInput
		end,
		GetFocusedTextBox = function()
			return engine.focusedTextBox
		end,
		IsMouseButtonPressed = function(_, button)
			local change = engine.buttonChanges[button.Name]
			if change ~= nil and engine.frame - change.frame < 2 then
				return change.before
			end
			return engine.buttons[button.Name] == true
		end,
	},
	RunService = {
		RunState = "running",
		IsEdit = function() return false end,
		IsRunning = function() return true end,
		IsClient = function() return true end,
		IsStudio = function() return not engine.published end,
		Heartbeat = { Wait = function()
			engine.frame += 1
			virtualClock += 1 / 60
		end },
	},
	StudioTestService = { EditModeActive = false, CanLeaveTest = function() return false end },
	Players = players,
	GuiService = guiService,
	Workspace = new("Workspace", nil, { CurrentCamera = { ViewportSize = Vector2.new(1280, 720) } }),
}
players.LocalPlayer = localPlayer
local runtimeGame = {
	GetService = function(_, name)
		return assert(services[name], name)
	end,
	FindFirstChild = function(_, name)
		return services[name]
	end,
	GetAttribute = function() return nil end,
	SetAttribute = function() end,
}
local codec = {}
local RuntimeApi = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), {
	environment = {
		game = runtimeGame,
		workspace = services.Workspace,
		Enum = Enum,
		Vector2 = Vector2,
		Vector3 = Vector3,
		RaycastParams = {
			new = function()
				return {
					ignored = {},
					AddToFilter = function(self, instance)
						table.insert(self.ignored, instance)
					end,
				}
			end,
		},
		Instance = { new = function(className)
			assert(className ~= "PlayerGui", "cannot be created")
			return new(className, nil)
		end },
		os = virtualOs,
		task = virtualTask,
		DateTime = { now = function() return { UnixTimestampMillis = math.round(virtualClock * 1000) } end },
		script = { Parent = { BridgeValueCodec = codec } },
		require = function(module)
			assert(module == codec)
			return module
		end,
	},
})()
local api = RuntimeApi.create({}, {
	runtimeId = "test-runtime",
	bridgeRole = "play-client",
	assertRequestLeaseActive = function() end,
	assertSessionOwnership = function() end,
	valuesEqual = function(a, b)
		return a == b
	end,
	serializeValue = function(value)
		assert(value ~= "unreadable")
		return `<{value}>`
	end,
})

local function reset(options)
	coreGui = new("CoreGui", nil, { Name = "CoreGui" })
	services.CoreGui = coreGui
	services.StarterGui = starterGui
	if playerGui ~= nil then
		playerGui:Destroy()
	end
	playerGui = new("PlayerGui", localPlayer, { Name = "PlayerGui" })
	local hud = new("ScreenGui", playerGui, { Name = "Hud", DisplayOrder = 5 })
	local hudPosition, hudSize = at(0, -58, 1280, 720)
	new("Frame", hud, { Name = "Backdrop", Active = true, AbsolutePosition = hudPosition, AbsoluteSize = hudSize })
	engine.menuOpen = false
	engine.selectedCore = nil
	engine.focusedTextBox = nil
	engine.focusFrame = nil
	engine.dropTextSends = 0
	engine.refuseFocus = false
	engine.swallowClicks = false
	engine.refuseCoreMoves = options and options.refuseCoreMoves or false
	engine.delivered = {}
	engine.pointerFrames = {}
	engine.buttons = {}
	engine.buttonChanges = {}
	engine.pressTarget = nil
	engine.published = false
	engine.boundKeys = { Escape = BOUND }
	engine.focusRefusal = "VirtualInput::SendKey: CoreGUI has keyboard focus. VirtualInput cannot process this key."
	engine.keysDown = {}
	engine.overlays = {}
	engine.hiddenCore = {}
	engine.toggles = 0
end

local function favoritePrompt(name)
	local layer = new("ScreenGui", coreGui, { Name = name or "AvatarEditorPrompts", DisplayOrder = -1 })
	local framePosition, frameSize = at(0, -58, 1280, 720)
	local frame = new("Frame", layer, { Name = "PromptFrame", AbsolutePosition = framePosition, AbsoluteSize = frameSize })
	local alertPosition, alertSize = at(440, 200, 400, 220)
	local alert = new("ImageButton", frame, { Name = "Prompt", AbsolutePosition = alertPosition, AbsoluteSize = alertSize })
	local titlePosition, titleSize = at(460, 210, 360, 30)
	new("TextLabel", alert, { Name = "Title", ContentText = "Favorite Item?", AbsolutePosition = titlePosition, AbsoluteSize = titleSize })
	local prompt = { layer = layer, answers = {} }
	for index, text in { "No", "Yes" } do
		local position, size = at(460 + (index - 1) * 190, 360, 170, 48)
		local button = new("ImageButton", alert, { Name = tostring(index), AbsolutePosition = position, AbsoluteSize = size })
		new("TextLabel", button, { Name = "ButtonText", ContentText = text, AbsolutePosition = position, AbsoluteSize = size })
		button.Activated:Connect(function()
			table.insert(prompt.answers, text)
			engine.menuOpen = false
			engine.selectedCore = nil
			layer:Destroy()
		end)
		prompt[text] = button
	end
	return prompt
end

local function send(actions)
	return api.sendVirtualInput({ actions = actions })
end
-- The message of a batch that fails: raised, or returned by a refused click.
local function failure(actions)
	local ok, outcome = pcall(send, actions)
	if not ok then
		return tostring(outcome)
	end
	assert(outcome.ok == false, "the input batch should fail")
	return tostring(outcome.error)
end
local function delivered()
	return table.concat(engine.delivered, ",")
end

-- Studio's purchase dialog stands in an overlay of its own beside a style
-- link: a close button with an icon, Buy, an upsell banner, and the line
-- that says a test purchase charges nothing. Buy is pressed only where that
-- line shows, in Studio. A plain click on a prompt's button says how to
-- press it.
local TEST_PURCHASE = "This is a test purchase. Your account will not be charged."
local function purchasePrompt(disclaimer, itemName)
	local layer = new("ScreenGui", coreGui, { Name = "FoundationOverlay" })
	new("StyleLink", layer, { Name = "FoundationStyleLink" })
	local framePosition, frameSize = at(0, -58, 1280, 720)
	local frame = new("Frame", layer, { Name = "SafeAreaFrame", AbsolutePosition = framePosition, AbsoluteSize = frameSize })
	local dialogPosition, dialogSize = at(400, 125, 480, 313)
	local dialog = new("ImageButton", frame, { Name = "DialogInner", Active = true, AbsolutePosition = dialogPosition, AbsoluteSize = dialogSize })
	local purchase = { layer = layer, answers = {} }
	local function label(parent, name, text, x, y, width, height)
		local position, size = at(x, y, width, height)
		return new("TextLabel", parent, { Name = name, ContentText = text, AbsolutePosition = position, AbsoluteSize = size })
	end
	local function button(name, x, y, width, height)
		local position, size = at(x, y, width, height)
		local made = new("ImageButton", dialog, { Name = name, Active = true, AbsolutePosition = position, AbsoluteSize = size })
		made.Activated:Connect(function()
			table.insert(purchase.answers, name)
			layer:Destroy()
		end)
		purchase[name] = made
		return made
	end
	label(button("CloseAffordance", 824, 141, 40, 40), "Icon", "x", 832, 149, 24, 24)
	label(dialog, "Title", "Buy item", 420, 145, 384, 32)
	label(dialog, "ItemName", itemName or "Kitty Ears", 500, 211, 362, 18)
	label(dialog, "ItemCost", "robux 25", 500, 237, 40, 18)
	label(button("1-Buy", 420, 289, 440, 40), "Text", "Buy", 626, 301, 27, 16)
	local banner = button("BlackbirdUpsellBanner", 420, 341, 440, 44)
	label(banner, "BlackbirdIcon", "roblox-plus", 432, 353, 20, 20)
	label(banner, "BannerText", "Get 20% off with Roblox Plus", 460, 354, 291, 17)
	if disclaimer ~= nil then
		purchase.disclaimer = label(dialog, "TestDisclaimer", disclaimer, 420, 405, 440, 13)
	end
	return purchase
end
do
	reset()
	local inventory = api.getGuiInventory({ path = "Hud", depth = 1, include = { "visibility", "overlaps" } })
	assert(inventory.ok and inventory.count == 2 and inventory.items[1].p == "Hud" and inventory.items[1].x == nil)
	assert(inventory.items[2].p == "Hud.Backdrop" and inventory.items[2].parent == 0)
	assert(inventory.items[2].visible and inventory.items[2].displayOrder == 5)
	local miss = failure({ { type = "wait-for", path = "Hud.Wrong", ms = 15 } })
	assert(string.find(miss, "15ms", 1, true) and string.find(miss, "Backdrop", 1, true), miss)
	local result = send({
		{ type = "wait-for", path = "A|B", alternatives = { "Missing", "Hud.Backdrop" }, ms = 10 },
		{ type = "click", path = "Hud.Optional", optional = true },
		{ type = "move", x = 640, y = 310 },
		{ type = "button", button = "left", down = true, x = 620, y = 320 },
		{ type = "button", button = "left", down = false, x = 620, y = 320 },
	})
	assert(result.ok and result.matches[1].path == "Hud.Backdrop")
	assert(result.skipped[1] == "Hud.Optional" and result.hits[1].path == "Hud.Backdrop")
	assert(#result.hits == 2 and result.hits[2].x == 620 and result.hits[2].path == "Hud.Backdrop")
	consoleMessage("during start", "MessageError")
	local startup = api.getConsoleOutput({ markStep = true })
	assert(startup.entries[#startup.entries].message == "during start")
	consoleMessage("ignored", "MessageWarning")
	consoleMessage("bad input", "MessageError")
	local errors = api.getConsoleOutput({ stepErrors = true }).errors
	assert(#errors == 1 and errors[1].message == "bad input")
	assert(#api.getConsoleOutput({ stepErrors = true }).errors == 0)
end

do
	reset()
	local hud = playerGui:FindFirstChildOfClass("ScreenGui")
	local backdrop = hud:FindFirstChildOfClass("Frame")
	local titlePosition, titleSize = at(100, 100, 200, 40)
	local title = new("TextLabel", backdrop, { Name = "Title", Text = "Item Shop", Visible = false, AbsolutePosition = titlePosition, AbsoluteSize = titleSize })
	new("UIStroke", title, { Name = "Stroke" })
	local preview = new("ViewportFrame", hud, { Name = "Preview", Text = "unreadable", Transparency = 1, AbsolutePosition = Vector2.new(5000, 0), AbsoluteSize = titleSize })
	for _ = 1, 3 do new("Part", preview) end
	local function lines(params)
		params.properties = { "DisplayOrder", "Text", "Transparency", "Visible", "Missing" }
		local inventory = api.getGuiInventory(params)
		assert(inventory.ok and inventory.count == #inventory.items, inventory.error)
		local out = {}
		for _, item in inventory.items do
			local props = {}
			for name, value in item.props do table.insert(props, `{name}={value}`) end
			table.sort(props)
			table.insert(out, `{item.parent or "-"} {item.n} {item.c}{if item.more then ` +{item.more}` else ""} {table.concat(props, ",")}`)
		end
		return table.concat(out, "|"), inventory
	end
	local whole, inventory = lines({ path = "StarterGui.Hud" })
	assert(whole == "- Hud ScreenGui DisplayOrder=<5>|0 Backdrop Frame |0 Preview ViewportFrame +3 Text=string|1 Title TextLabel Text=<Item Shop>,Visible=<false>|3 Stroke UIStroke ", whole)
	assert(not inventory.truncated and inventory.items[2].onScreen and not inventory.items[3].onScreen)
	assert(inventory.items[4].reason == "it has Visible=false" and inventory.items[4].w == 200 and inventory.items[4].x == 200)
	assert(lines({ path = "PlayerGui", depth = 1 }) == "- PlayerGui PlayerGui |0 Hud ScreenGui +2 DisplayOrder=<5>")
	local cut
	cut, inventory = lines({ path = "Hud", limit = 2 })
	assert(cut == "- Hud ScreenGui +1 DisplayOrder=<5>|0 Backdrop Frame +1 " and inventory.truncated, cut)
	services.ReplicatedStorage = new("ReplicatedStorage", nil)
	local card = new("Frame", new("Folder", services.ReplicatedStorage, { Name = "UI" }), { Name = "Card", AbsoluteSize = titleSize })
	new("Frame", card)
	inventory = select(2, lines({ path = "ReplicatedStorage.UI.Card", include = { "overlaps" } }))
	assert(inventory.items[2].p == "ReplicatedStorage.UI.Card.Frame" and inventory.items[1].w == 200)
	assert(inventory.items[1].visible == nil and inventory.items[1].x == nil and inventory.items[1].overlaps == nil)
	inventory = api.getGuiInventory({ path = "Shop" })
	assert(not inventory.ok and inventory.absent and string.find(inventory.error, "Run rbx ui PlayerGui", 1, true), inventory.error)
	assert(api.getGuiInventory({}).count == 0)
end

do
	reset()
	local hud = playerGui:FindFirstChildOfClass("ScreenGui")
	local moving
	for i, text in { "Buy", "Sell" } do
		local position, size = at(200 * i, 100, 150, 50)
		local button = new("ImageButton", hud, { Name = "Action", Active = true, AbsolutePosition = position, AbsoluteSize = size })
		if i == 1 then moving = button end
		new("TextLabel", button, { Name = "Caption", Text = text, AbsolutePosition = position, AbsoluteSize = size })
	end
	local heartbeat = services.RunService.Heartbeat
	local ticks = 0
	services.RunService.Heartbeat = { Wait = function()
		ticks += 1
		if ticks == 2 then moving.AbsolutePosition = Vector2.new(205, 100) end
	end }
	local buy = api.getGuiBounds({ path = "Hud::Buy", rest = true })
	services.RunService.Heartbeat = heartbeat
	assert(buy.ok and ticks == 5, buy.error)
	local sell = api.getGuiBounds({ path = "Hud::Sell" })
	assert(sell.ok, sell.error)
	local action = { type = "wait-for", path = "Hud::Sell", actionable = true, ms = 10 }
	assert(send({ action }).ok)
	local cover = new("Frame", hud, { Name = "Overlay", Active = true, ZIndex = 99, AbsolutePosition = Vector2.new(400, 100), AbsoluteSize = Vector2.new(150, 50) })
	assert(string.find(failure({ action }), "Overlay", 1, true))
	cover:Destroy()
	local choices = api.getGuiInventory({ path = "Hud", label = "Sell" })
	assert(choices.count == 1 and choices.items[1].p == "Hud.Action[2]", choices.items[1].p)
	local other = new("TextButton", hud, { Name = "More", Text = "Sell", AbsolutePosition = CENTER, AbsoluteSize = Vector2.new(120, 40) })
	local refusal = api.getGuiBounds({ path = "Hud::Sell" })
	assert(not refusal.ok and string.find(refusal.error, "found 2", 1, true))
	other.Visible = false
	assert(api.getGuiBounds({ path = "Hud::Sell" }).ok)
	for _, child in hud:GetChildren() do child.Visible = false end
	local skipped = send({
		{ type = "click", path = "Popup::Close", optional = true },
		{ type = "click", path = "Hud::Sell", optional = true },
		{ type = "click", path = "Hud.Action", optional = true },
	})
	assert(skipped.ok and table.concat(skipped.skipped, ",") == "Popup::Close,Hud::Sell,Hud.Action", skipped.error)
end

do
	reset()
	playerGui:FindFirstChildOfClass("ScreenGui"):Destroy()
	local function gui(className, parent, name, x, y, width, height, props)
		local instance = new(className, parent, props)
		instance.Name = name
		instance.AbsolutePosition, instance.AbsoluteSize = at(x, y, width, height)
		return instance
	end
	local function screen()
		return api.getGuiInventory({ limit = 1, include = { "screen" } }).screen
	end
	local main = new("ScreenGui", playerGui, { Name = "Main" })
	local hud = gui("Frame", main, "HUD", 0, -58, 1280, 720)
	gui("TextButton", hud, "Shop", 10, 300, 80, 40, { Text = "Shop" })
	gui("TextButton", hud, "CloseChat", 20, 500, 40, 40, { Text = "X" })
	gui("Frame", hud, "Notice", 440, 200, 400, 200, { BackgroundTransparency = 0.4 })
	gui("ImageLabel", hud, "Vignette", 0, -58, 1280, 720, { Image = "vignette" })
	gui("Frame", main, "VehicleHUD", 0, -58, 1280, 720, { Visible = false })
	assert(screen() == nil, screen())

	local daily = gui("Frame", main, "DailyRewards", 0, -58, 1280, 720)
	local body = gui("Frame", daily, "Body", 340, 100, 600, 400, { BackgroundTransparency = 0 })
	gui("ImageButton", body, "Day4", 600, 250, 80, 80)
	local header = gui("Frame", daily, "Header", 340, 40, 600, 60)
	local exit = gui("ImageButton", header, "Exit", 900, 45, 40, 40)
	assert(api.getGuiInventory({ limit = 1 }).screen == nil, "a listing says it only when asked")
	hud.Visible = false
	local open = "Main.DailyRewards is open; inp click Main.DailyRewards.Header.Exit closes it"
	assert(screen() == `{open}; Main.HUD is hidden`, screen())
	local unmet = failure({ { type = "wait-for", path = "Main.HUD.Shop", ms = 15 } })
	assert(string.find(unmet, `Main.HUD has Visible=false. {open}; Main.HUD is hidden. Visible: `, 1, true), unmet)
	hud.Visible = true
	assert(screen() == open, screen())
	exit.Visible = false
	assert(screen() == "Main.DailyRewards.Body is open; its buttons: Main.DailyRewards.Body.Day4", screen())
	daily.Visible = false

	local loading = new("ScreenGui", playerGui, { Name = "Loading", DisplayOrder = 9 })
	local cover = gui("Frame", loading, "Cover", 0, -58, 1280, 720, { BackgroundTransparency = 0, Active = true })
	assert(screen() == "Loading.Cover covers the screen", screen())
	gui("TextButton", cover, "Play", 600, 500, 80, 40, { Text = "Play" })
	assert(screen() == "Loading.Cover is open; its buttons: Loading.Cover.Play", screen())
end

do
	reset()
	local frames, callbacks = newSignal(), {}
	services.RunService.RenderStepped = frames
	local wait, delay = virtualTask.wait, virtualTask.delay
	virtualTask.delay = function(_, callback) table.insert(callbacks, callback) end
	virtualTask.wait = function(seconds)
		if seconds and seconds >= 0.25 and seconds < 1 then
			if #callbacks == 0 then
				frames:Fire(0.016)
			else
				frames:Fire(0.09)
				frames:Fire(0.02)
				callbacks[1]()
				frames:Fire(0.018)
				callbacks[2]()
				frames:Fire(1)
			end
		end
		return wait(seconds)
	end
	local started = virtualClock
	local result = send({
		{ type = "wait", ms = 3000, timed = true, profileSeconds = 0.25 },
		{ type = "move", x = 640, y = 310 },
	})
	assert(result.actionUnixMs == math.round((started + 3.25) * 1000), result.error or "timing began during a wait")
	callbacks = {}
	local begin = api.sendVirtualInput({ gamepadProfile = "A", seconds = 0.25 })
	assert(begin.ok, begin.error)
	assert(not api.sendVirtualInput({ gamepadProfile = "other" }).ok)
	local sample = api.sendVirtualInput({ gamepadProfile = "A" })
	assert(sample.ok and sample.profile.action.samples == 2 and sample.profile.baseline.samples == 1, sample.error)
	virtualTask.wait, virtualTask.delay = wait, delay
	local stats = result.profile
	assert(stats.baseline.p50Ms == 16 and stats.steady.maxMs == 18)
	assert(stats.action.p95Ms == 90 and stats.action.samples == 2 and stats.action.fps < stats.steady.fps)
end

do
	reset()
	local levels = { { Value = 0 }, { Value = 1 }, { Value = 2 } }
	local rendering = { EditQualityLevel = levels[1], QualityLevel = levels[2] }
	local RenderQuality = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRenderQuality.module.luau"))()
	local graphics = RenderQuality.create(function() return rendering end, function() return {} end, levels)
	local change = graphics.handle({ action = "set", values = { edit = 2, play = 2 } })
	rendering.QualityLevel = levels[1]
	local restored = graphics.handle({ action = "restore", guard = change })
	assert(restored.restored[1] == "edit" and restored.skipped[1] == "play")
	assert(rendering.EditQualityLevel.Value == 0 and rendering.QualityLevel.Value == 0)
end

do
	reset()
	local original, cloned
	local oldDelay = virtualTask.delay
	virtualTask.delay = function() end
	local starter = new("StarterGui")
	services.StarterGui = starter
	local source = new("ScreenGui", starter, { Name = "Menu", Enabled = false })
	original = new("Frame", source, { Name = "Panel", Visible = false })
	source.Clone = function()
		cloned = new("ScreenGui", nil, { Name = "Menu" })
		local pos, size = at(30, 50, 180, 90)
		local panel = new("Frame", cloned, { Name = "Panel", Visible = false, AbsolutePosition = pos, AbsoluteSize = size })
		for _, name in { "Ok", "Waiting", "Broken", "Hidden" } do
			new("ImageLabel", panel, { Name = name, Image = name, IsLoaded = name == "Ok", Visible = name ~= "Hidden" })
		end
		return cloned
	end
	services.ContentProvider = { GetAssetFetchStatus = function(_, id) return { Name = if id == "Broken" then "Failure" else "Loading" } end }
	local running = services.RunService.IsRunning
	services.RunService.IsRunning = function() return false end
	local prepared = api.captureGui({ preview = "StarterGui.Menu", overrides = { "Panel.Visible=true" }, crop = "Panel", waitAssets = 0 })
	assert(prepared.ok, prepared.error)
	assert(not prepared.persistentTouched and not original.Visible and not source.Enabled)
	assert(prepared.assets.loaded == 1 and prepared.assets.pending == 1 and prepared.assets.failed == 1 and prepared.assets.warning)
	assert(prepared.crop.x == 120 and prepared.crop.y == 153)
	assert(cloned.Parent == coreGui and api.captureGui({ remove = prepared.token }).ok and cloned.Parent == nil)
	assert(not api.captureGui({ preview = "Menu", overrides = { "Missing.Visible=false" } }).ok and cloned.Destroyed)
	local set = { "Enabled=false", "StarterGui.Menu.DisplayOrder=7", "StarterGui.Menu.Panel.Visible=true", "Menu.Name=Shop", "Panel.Ok.Image=a.b=c" }
	prepared = api.captureGui({ preview = "Menu", overrides = set, waitAssets = 0 })
	assert(prepared.ok, prepared.error)
	assert(cloned.Enabled == false and cloned.DisplayOrder == 7 and cloned.Name == "Shop")
	local panel = cloned:GetChildren()[1]
	assert(panel.Visible and panel:GetChildren()[1].Image == "a.b=c" and not source.Enabled)
	assert(api.captureGui({ remove = prepared.token }).ok)
	for assignment, said in { ["Enabled=yes"] = "Use Enabled=true or Enabled=false", ["DisplayOrder=top"] = "takes a number", ["Enabled"] = "Enabled=true or Frame.Visible=true" } do
		local refused = api.captureGui({ preview = "Menu", overrides = { assignment } })
		assert(not refused.ok and string.find(refused.error, said, 1, true) and cloned.Destroyed, refused.error)
	end
	services.RunService.IsRunning = running
	virtualTask.delay = oldDelay
	local camera, uncut = services.Workspace.CurrentCamera, services.Workspace.CurrentCamera.ViewportSize
	camera.ViewportSize = Vector2.new(749, 389)
	guiService.GetInsetArea = function() return roblox.Rect.new(-47, -58, 796, 331) end
	local phone = api.captureGui({})
	assert(phone.viewportWidth == 843 and phone.viewportHeight == 389, "a picture of a phone shows its cutouts too")
	camera.ViewportSize, guiService.GetInsetArea = uncut, nil
end

local BUY_POINT = { x = 640, y = 367 }
reset()
local purchase = purchasePrompt(TEST_PURCHASE)
result = send({ { type = "press", label = "Buy" } })
assert(purchase.answers[1] == "1-Buy" and #purchase.answers == 1, "a test purchase is confirmed")
assert(result.coreGui.pressed[1].button == "CoreGui.FoundationOverlay.SafeAreaFrame.DialogInner.1-Buy", "pressed path")
assert(result.coreGui.pressed[1].label == "Buy", "pressed label")
for _, action in {
	{ type = "press", label = "Buy" },
	{ type = "press", x = BUY_POINT.x, y = BUY_POINT.y },
	{ type = "press", label = "roblox-plus" },
} do
	reset()
	purchase = purchasePrompt(nil)
	message = failure({ action })
	assert(string.find(message, "is not pressed: it", 1, true), message)
	assert(#purchase.answers == 0 and purchase.layer.Parent == coreGui, "a purchase that charges is never confirmed")
	assert(delivered() == "", "and nothing is sent: " .. delivered())
	result = send({ { type = "dismiss", x = 640, y = 300 } })
	assert(purchase.answers[1] == "CloseAffordance", "its close button answers it all the same")
end
-- Of a dialog that sells, the line lets its Buy be pressed and nothing
-- else that could spend: the banner beside it sells a subscription.
reset()
purchase = purchasePrompt(TEST_PURCHASE)
message = failure({ { type = "press", label = "roblox-plus" } })
assert(string.find(message, "is not pressed: its dialog sells", 1, true) and #purchase.answers == 0, message)
message = failure({ { type = "button", x = 640, y = 421, down = true } })
assert(string.find(message, "The Roblox prompt button 'roblox-plus' (", 1, true), message)
assert(string.find(message, "inp press", 1, true) == nil, "no press is named for a button that is refused: " .. message)
reset()
purchase = purchasePrompt(nil)
message = failure({ { type = "button", x = BUY_POINT.x, y = BUY_POINT.y, down = true } })
assert(string.find(message, "The Roblox prompt button 'Buy' (", 1, true) and string.find(message, "inp press", 1, true) == nil, message)
-- A second dialog of the overlay does not borrow the first one's line.
reset()
purchase = purchasePrompt(TEST_PURCHASE)
local second = new("ImageButton", purchase.layer:FindFirstChildWhichIsA("Frame"), { Name = "SecondDialog", Active = true })
second.AbsolutePosition, second.AbsoluteSize = at(400, 500, 480, 120)
local subscribe = new("TextButton", second, { Name = "Join", ContentText = "Subscribe" })
subscribe.AbsolutePosition, subscribe.AbsoluteSize = at(420, 520, 440, 40)
subscribe.Activated:Connect(function()
	table.insert(purchase.answers, "Subscribe")
end)
message = failure({ { type = "press", label = "Subscribe" } })
assert(string.find(message, "is not pressed: it may confirm a purchase", 1, true) and #purchase.answers == 0, message)
-- What the game names cannot pass for Studio's line, nor can a line that is
-- not shown, nor any prompt outside Studio.
for _, itemName in { "Test Purchase Pack", "Your latest purchase" } do
	reset()
	purchase = purchasePrompt(nil, itemName)
	message = failure({ { type = "press", label = "Buy" } })
	assert(string.find(message, "is not pressed: ", 1, true), itemName .. ": " .. message)
	assert(#purchase.answers == 0, "an item's name confirms nothing")
end
reset()
purchase = purchasePrompt(TEST_PURCHASE)
purchase.disclaimer.Visible = false
message = failure({ { type = "press", label = "Buy" } })
assert(string.find(message, "is not pressed: ", 1, true) and #purchase.answers == 0, "a hidden line: " .. message)
reset()
engine.published = true
purchase = purchasePrompt(TEST_PURCHASE)
message = failure({ { type = "press", label = "Buy" } })
assert(string.find(message, "is not pressed: outside Studio", 1, true) and #purchase.answers == 0, "outside Studio: " .. message)
result = send({ { type = "dismiss", x = 640, y = 300 } })
assert(purchase.answers[1] == "CloseAffordance", "its close button still answers it")
-- A button that buys is known by its word, its price or its prompt.
local function worded(layerName, labels, footer)
	local layer = new("ScreenGui", coreGui, { Name = layerName })
	local framePosition, frameSize = at(440, 200, 400, 220)
	local frame = new("Frame", layer, { Name = "Alert", Active = true, AbsolutePosition = framePosition, AbsoluteSize = frameSize })
	if footer ~= nil then
		local footerPosition, footerSize = at(460, 320, 360, 30)
		new("TextLabel", frame, { Name = "Footer", ContentText = footer, AbsolutePosition = footerPosition, AbsoluteSize = footerSize })
	end
	local answers = {}
	for index, text in labels do
		local position, size = at(460 + (index - 1) * 190, 360, 170, 48)
		local made = new("TextButton", frame, { Name = "Button" .. index, ContentText = text, AbsolutePosition = position, AbsoluteSize = size })
		made.Activated:Connect(function()
			table.insert(answers, text)
			layer:Destroy()
		end)
	end
	return answers
end
for _, case in {
	{ "MarketplacePrompt", { "Cancel", "Buy Now" }, { type = "press", label = "Buy Now" } },
	{ "MarketplacePrompt", { "Cancel", "R$ 25" }, { type = "press", x = 735, y = 442 } },
	{ "MarketplacePrompt", { "Cancel", "1.2K" }, { type = "press", label = "1.2K" } },
	{ "MarketplacePrompt", { "Cancel", "4,99 \226\130\172" }, { type = "press", x = 735, y = 442 } },
	{ "MarketplacePrompt", { "Buy", "Maybe" }, { type = "press", label = "Maybe" } },
	{ "PurchasePromptApp", { "Cancel", "Continue" }, { type = "press", label = "Continue" } },
	{ "PurchasePromptApp", { "Cancel", "OK" }, { type = "press", label = "OK" } },
	{ "PurchasePromptApp", { "X", "OK" }, { type = "press", label = "OK" }, true },
	{ "FavoritePrompt", { "No", "Yes" }, { type = "press", label = "Yes" }, true },
	{ "MarketplacePrompt", { "Cancelar", "Comprar" }, { type = "press", label = "Comprar" }, true },
	{ "Dialogo", { "Cancelar", "Comprar" }, { type = "press", label = "Comprar" }, false, "robux 25" },
	{ "FoundationOverlay", { "Cancel", "Continue" }, { type = "press", label = "Continue" }, false, "$4.99/mo" },
	{ "FoundationOverlay", { "Not now", "Join Roblox Plus" }, { type = "press", label = "Join Roblox Plus" }, false, "9,99 \226\130\172/month" },
} do
	reset()
	engine.published = case[4] == true
	local answers = worded(case[1], case[2], case[5])
	message = failure({ case[3] })
	assert(string.find(message, "is not pressed: ", 1, true), case[2][2] .. ": " .. message)
	assert(#answers == 0, case[2][2] .. " is not pressed")
end
reset()
engine.published = true
local closing = worded("PurchasePromptApp", { "", "OK" }, nil)
result = send({ { type = "dismiss", x = 640, y = 300 } })
assert(#closing == 0 and result.coreGui.hidden ~= nil, "dismiss presses no OK that may buy; it hides the prompt")
for _, case in {
	{ "PurchasePromptApp", { "OK" }, "OK" },
	{ "PurchasePromptApp", { "", "OK" }, "OK" },
	{ "PurchasePromptApp", { "", "Done" }, "Done" },
	{ "PermissionPrompt", { "Cancel", "OK" }, "OK" },
	{ "TeleportPrompt", { "Cancel", "Continue (5)" }, "Continue (5)" },
	{ "TeleportPrompt", { "Cancel", "OK (5)" }, "OK (5)" },
	{ "FavoritePrompt", { "No", "Yes" }, "Yes" },
	{ "PurchasePromptApp", { "Cancel", "OK" }, "OK", TEST_PURCHASE },
} do
	reset()
	local answers = worded(case[1], case[2], case[4])
	result = send({ { type = "press", label = case[3] } })
	assert(answers[1] == case[3], case[3] .. " buys nothing in Studio and is pressed")
end
reset()
engine.published = true
local declined = worded("FavoritePrompt", { "No", "Yes" }, nil)
result = send({ { type = "press", label = "No" } })
assert(declined[1] == "No", "outside Studio a prompt is still declined")
reset()
favoritePrompt()
message = failure({ { type = "press", label = "Buy" } })
assert(string.find(message, "No visible Roblox button is labelled or named 'Buy'; the open Roblox prompts have 'No', 'Yes'", 1, true), message)

api.getMouseLocation = function()
	local held = {}
	for name in engine.keysDown do
		held[#held + 1] = name
	end
	return { ok = true, answered = true, heldKeys = table.concat(held, ",") }
end
local KEY_NAMES = {}
for _, keyCode in Enum.KeyCode:GetEnumItems() do
	KEY_NAMES[keyCode.Value] = keyCode.Name
end
local MOUSE_BUTTONS = { [0] = "MouseButton1", [1] = "MouseButton2", [2] = "MouseButton3" }
local native, nativeHeld = {}, {}
local function playNatively(event, down)
	local name = if event.x then MOUSE_BUTTONS[event.code] else KEY_NAMES[event.code]
	nativeHeld[name] = if down then event else nil
	native[#native + 1] = `{name} {if down then "down" else "up"}`
	assert(not engine.hiddenCore.Backpack and not engine.hiddenCore.Chat, "Roblox UI stands while it takes an input")
	if event.x == nil then
		engine.keysDown[name] = if down then true else nil
		if name == "Escape" and down then
			engine.menuOpen = not engine.menuOpen
		end
		return
	end
	native[#native] ..= ` {event.x},{event.y}`
	engine.buttons[name] = down
	local top = coreGui:GetGuiObjectsAtPosition(event.x - INSET.X, event.y - INSET.Y)[1]
	if down then
		engine.pressTarget = top
	elseif top ~= nil and top == engine.pressTarget and event.code == 0 then
		top.MouseButton1Click:Fire()
	end
end
local function releaseNatively()
	for _, event in table.clone(nativeHeld) do
		playNatively(event, false)
	end
end
-- Sends a request the way the daemon does, and lets go of what it holds
-- itself when the request fails.
local function daemon(actions, unavailable)
	native = {}
	local rest, answers = actions, {}
	while true do
		local ok, answer = pcall(send, rest)
		if not ok then
			answer = { ok = false, error = tostring(answer) }
		end
		answers[#answers + 1] = answer
		local event = answer.native
		if event ~= nil and unavailable then
			assert(send({ { type = "release" } }).ok)
			answer, event = { ok = false }, nil
		end
		if event == nil then
			if not answer.ok then
				releaseNatively()
			end
			return answer, answers
		end
		playNatively(event, event.down)
		rest = table.move(rest, event.index + 1, #rest, 1, {})
		rest[1] = table.clone(rest[1])
		rest[1].sent = event
	end
end
local function played()
	return table.concat(native, ",")
end
local function press(key)
	return { type = "key", key = key, down = true }, { type = "key", key = key, down = false }
end
local function chain(...)
	local all = {}
	for _, list in { ... } do
		table.move(list, 1, #list, #all + 1, all)
	end
	return all
end

for name, refusal in { One = BOUND, Tab = BOUND, Escape = BOUND, F7 = BOUND, F9 = "Roblox took this key." } do
	reset()
	engine.boundKeys[name] = refusal
	local down, up = press(name)
	result = daemon({ down, { type = "wait", ms = 60 }, up })
	assert(result.ok, result.error)
	assert(played() == `{name} down,{name} up` and delivered() == "", played() .. "; " .. delivered())
	assert(result.keysObserved[name] == true and result.heldKeys == nil, "the key is seen pressed and let go of")
end
do
	reset()
	engine.boundKeys.Tab = BOUND
	local tab, tabUp = press("Tab")
	result = daemon({ press("W"), tab })
	assert(result.ok and table.concat(result.heldKeys, ",") == "Tab,W" and result.keysObserved.Tab, result.error)
	assert(played() == "Tab down" and delivered() == "W down", "a key Roblox leaves alone stays with VirtualInput")
	result = daemon({ tabUp })
	assert(result.ok and played() == "Tab up" and table.concat(result.heldKeys, ",") == "W", played())
	engine.boundKeys.Tab = nil
	result = daemon({ tab, tabUp, { type = "key", key = "W", down = false } })
	assert(result.ok and played() == "" and delivered() == "W down,Tab down,Tab up,W up", delivered())
end
do
	reset()
	local down, up = press("Escape")
	result = daemon({ down, up })
	assert(result.ok and engine.menuOpen, "Escape opens the menu")
	engine.boundKeys.Tab = BOUND
	for _, name in { "Return", "Tab" } do
		result = daemon({ (press(name)) })
		assert(not result.ok and string.find(result.error, "`inp dismiss`", 1, true) and played() == "", "no other key reaches the menu")
	end
	engine.focusRefusal = "Roblox takes the keys now."
	result = daemon({ (press("Return")) })
	assert(not result.ok and played() == "", "whatever words the engine refuses every key with")
	result = daemon({ down, up })
	assert(result.ok and not engine.menuOpen and played() == "Escape down,Escape up", "Escape closes the menu")
	local e, eUp = press("E")
	send({ e })
	engine.menuOpen = true
	result = daemon({ eUp })
	assert(result.ok and result.heldKeys == nil and played() == "E up", "a key held since before the menu is let go of under it")
end
for _, unavailable in { false, true } do
	reset()
	engine.boundKeys.Tab = BOUND
	if unavailable then
		result = daemon({ press("W"), (press("Tab")) }, true)
	else
		daemon({ (press("Tab")) })
		result = daemon({ press("Q"), { type = "click", path = "Hud.Missing", step = 2 } })
	end
	assert(not result.ok and next(engine.keysDown) == nil, "a request that fails holds nothing")
	assert(send({ { type = "wait", ms = 0 } }).heldKeys == nil, "and reports nothing held")
end
do
	reset()
	engine.boundKeys.One = BOUND
	daemon({ (press("One")) })
	api.requestCancellation()
	result = send({ { type = "wait", ms = 0 } })
	assert(result.heldKeys[1] == "One", "a key only the daemon can let go of stays listed")
	releaseNatively()
	assert(send({ { type = "wait", ms = 0 } }).heldKeys == nil, "until the game no longer holds it")
end
for _, waited in { {}, { { type = "wait", ms = 1000 } } } do
	reset()
	engine.boundKeys.One = BOUND
	services.RunService.RenderStepped = newSignal()
	local delay = virtualTask.delay
	virtualTask.delay = function() end
	local started = virtualClock + 0.25 + #waited
	local actions = chain(waited, { press("One") })
	actions[1].timed, actions[1].profileSeconds = true, 0.25
	local _, answers = daemon(actions)
	virtualTask.delay = delay
	assert(#answers == 3 and answers[1].actionUnixMs == math.round(started * 1000), "the first key times the request")
	assert(answers[2].actionUnixMs == nil and answers[3].actionUnixMs == nil)
	assert(answers[1].profile == nil and answers[2].profile == nil and answers[3].profile ~= nil, "one profile spans the request")
end

local function overlay(kind, x, y, width, height)
	local layer = coreGui:FindFirstChildOfClass("ScreenGui") or new("ScreenGui", coreGui, { Name = "RobloxGui" })
	local position, size = at(x, y, width, height)
	engine.overlays[kind] = new("Frame", layer, { Name = kind, AbsolutePosition = position, AbsoluteSize = size })
	return engine.overlays[kind]
end
local chosen
local function hotbar()
	reset()
	engine.boundKeys.One = BOUND
	chosen = {}
	local bar = overlay("Backpack", 500, 580, 280, 60)
	for index = 1, 3 do
		local position, size = at(500 + (index - 1) * 70, 580, 60, 60)
		local slot = new("TextButton", bar, { Name = tostring(index), Active = true, AbsolutePosition = position, AbsoluteSize = size })
		slot.MouseButton1Click:Connect(function()
			chosen[#chosen + 1] = index
		end)
	end
	local position, size = at(10, -48, 300, 200)
	new("Frame", overlay("Chat", 0, -58, 320, 220), { Name = "Log", Active = true, AbsolutePosition = position, AbsoluteSize = size })
end
local function clickPoint(x, y, unmarked)
	local function pressed(isDown)
		return { type = "button", button = "left", x = x, y = y, down = isDown }
	end
	return { { type = "move", x = x, y = y, hotbar = not unmarked }, pressed(true), { type = "wait", ms = 30 }, pressed(false) }
end
local GAME_CLICK = "move,MouseButton1 down,MouseButton1 up"

hotbar()
for _, toggles in { 2, 0 } do
	engine.toggles = 0
	chosen = {}
	result = daemon(clickPoint(600, 660))
	assert(result.ok and #chosen == 1 and chosen[1] == 2, result.error or "a click on a slot selects it once")
	assert(engine.toggles == toggles, "the backpack is hidden once to know the slot")
	assert(played() == "MouseButton1 down 600,660,MouseButton1 up 600,660" and delivered() == "", played() .. "; " .. delivered())
	assert(result.heldButtons == nil and result.throughSystemUi == nil and engine.overlays.Backpack.Visible)
end

hotbar()
result = daemon(clickPoint(100, 100))
assert(result.ok and played() == "" and delivered() == GAME_CLICK, "a click under the chat reaches the game: " .. delivered())
assert(engine.overlays.Backpack.Visible and engine.overlays.Chat.Visible, "and Roblox UI is back")

hotbar()
daemon(chain(clickPoint(100, 100), { press("One") }))
assert(played() == "One down,One up" and delivered() == GAME_CLICK, "a hotbar key works after a click under the chat: " .. played())
hotbar()
local _, answers = daemon(chain(clickPoint(100, 100), clickPoint(670, 660)))
assert(chosen[1] == 3 and delivered() == GAME_CLICK, "and so does a slot: " .. delivered())
assert(#answers[1].hits == 2 and answers[1].hits[2].path == "CoreGui.RobloxGui.Backpack.3", "the slot is named")
for index = 2, #answers do
	assert(answers[index].hits == nil, "once")
end

hotbar()
local click = clickPoint(530, 660)
result = daemon({ click[1], click[2] })
assert(result.ok and result.heldButtons[1] == "left" and #chosen == 0, result.error)
result = daemon({ { type = "move", x = 530, y = 660 }, click[4] })
assert(result.ok and result.heldButtons == nil and chosen[1] == 1 and delivered() == "", "down and up in two requests select the slot")
daemon({ click[1], click[2] })
result = daemon({ { type = "move", x = 900, y = 300 }, { type = "button", button = "left", x = 900, y = 300, down = false } })
assert(result.ok and #chosen == 1 and played() == "MouseButton1 up 900,300" and delivered() == "move", "a press can be let go of elsewhere")
daemon({ click[1], click[2] })
result = daemon(clickPoint(900, 300))
assert(result.ok and #chosen == 1 and result.heldButtons == nil and played() == "", "and a click elsewhere lets go of it first")

hotbar()
result = daemon(clickPoint(530, 660, true))
assert(result.ok and #chosen == 0 and played() == "" and delivered() == GAME_CLICK, "a click aimed at the game goes through the hotbar")

hotbar()
services.StarterGui:SetCoreGuiEnabled(Enum.CoreGuiType.Backpack, false)
result = daemon(clickPoint(530, 660))
assert(result.ok and #chosen == 0 and played() == "" and delivered() == GAME_CLICK, "a hotbar the game switched off takes no click")
daemon(clickPoint(100, 100))
assert(not engine.overlays.Backpack.Visible, "and stays off")

hotbar()
purchase = purchasePrompt(TEST_PURCHASE)
local cover = new("ImageButton", purchase.layer, { Name = "Cover", Active = true })
cover.AbsolutePosition, cover.AbsoluteSize = at(400, 560, 480, 120)
purchase.layer.DisplayOrder = 10
daemon(clickPoint(530, 660))
assert(#chosen == 0 and played() == "" and #purchase.answers == 0, "a prompt over the hotbar gets no click")

hotbar()
result = daemon(clickPoint(530, 660), true)
assert(not result.ok and #chosen == 0 and delivered() == "" and send({ { type = "wait", ms = 0 } }).heldButtons == nil, "a slot that cannot be clicked is no click on the game")

local workspace = services.Workspace
local camera, userInput = workspace.CurrentCamera, services.UserInputService
local scene
camera.CFrame = CFrame.new(0, 0, 0)
function camera:WorldToViewportPoint(point)
	return point, point.Z > 0
end
function camera:ViewportPointToRay(x, y)
	return { Origin = Vector3.new(x, y, 0), Direction = Vector3.new(0, 0, 1) }
end
local function frontPart(position, passes)
	local front = nil
	for _, part in workspace:GetDescendants() do
		if part:IsA("BasePart") and part.CanQuery and part.Position.Z > 0 and not passes(part) then
			local offset, half = part.Position - Vector3.new(position.X, position.Y, 0), part.Size / 2
			if math.abs(offset.X) <= half.X and math.abs(offset.Y) <= half.Y then
				front = if front == nil or part.Position.Z < front.Position.Z then part else front
			end
		end
	end
	return front
end
rawget(workspace, "props").Raycast = function(_, origin, _, params)
	local part = frontPart(origin, function(part)
		for _, ignored in params.ignored do
			if part == ignored or part:IsDescendantOf(ignored) then
				return true
			end
		end
		return false
	end)
	return if part then { Instance = part, Position = Vector3.new(origin.X, origin.Y, part.Position.Z) } else nil
end
Fake.GetBoundingBox = function(model)
	local low, high = Vector3.new(1, 1, 1) * math.huge, -Vector3.new(1, 1, 1) * math.huge
	for _, part in model:GetDescendants() do
		if part:IsA("BasePart") then
			low, high = low:Min(part.Position - part.Size / 2), high:Max(part.Position + part.Size / 2)
		end
	end
	return CFrame.new((low + high) / 2), high - low
end
local function ownPart(part)
	return localPlayer.Character ~= nil and part:IsDescendantOf(localPlayer.Character)
end
rawget(localPlayer, "props").GetMouse = function()
	return { X = scene.mouse.X, Y = scene.mouse.Y - INSET.Y, Target = frontPart(scene.mouse, ownPart) }
end
rawget(localPlayer, "props").DistanceFromCharacter = function(_, point)
	return (point - Vector3.new(640, 360, 0)).Magnitude
end
local function detectorAt(position)
	for _, object in playerGui:GetGuiObjectsAtPosition(position.X, position.Y - INSET.Y) do
		if object:IsA("GuiButton") or object.Active then
			return nil
		end
	end
	local node = frontPart(position, function(part)
		local unseen = part.Transparency > 0.95 and not part.CanCollide
		return ownPart(part) or (unseen and part:FindFirstChildWhichIsA("ClickDetector") == nil)
	end)
	local away = if node then localPlayer:DistanceFromCharacter(node.Position) else 0
	while node ~= nil and node ~= workspace do
		local found = node:FindFirstChildWhichIsA("ClickDetector")
		if found then
			return if away <= found.MaxActivationDistance then found else nil
		end
		node = node.Parent
	end
	return nil
end
local function hover()
	local at = detectorAt(scene.mouse)
	if at ~= scene.hovered then
		if scene.hovered then
			scene.hovered.MouseHoverLeave:Fire(localPlayer)
		end
		scene.hovered = at
		if at then
			at.MouseHoverEnter:Fire(localPlayer)
		end
	end
end
local function step()
	scene.frame += 1
	if scene.move then
		scene.move()
	end
	if scene.frame % scene.inputEvery ~= 0 then
		return
	end
	scene.settled = scene.mouse
	for _, event in scene.queue do
		scene.mouse = event.position
		if event.button then
			scene.pressed[event.button] = event.down
			if event.down then
				scene.armed = scene.hovered
				if scene.armed and scene.armed.ClassName == "DragDetector" then
					scene.armed.DragStart:Fire(localPlayer)
				end
			else
				scene.releasedAfter = scene.settled
				if scene.armed and scene.armed == scene.hovered and detectorAt(event.position) == scene.armed then
					scene.armed[if event.button == "MouseButton2" then "RightMouseClick" else "MouseClick"]:Fire(localPlayer)
				end
			end
		end
	end
	table.clear(scene.queue)
	hover()
end
local sendMousePosition, sendMouseButton = virtualInput.SendMousePosition, virtualInput.SendMouseButton
function virtualInput:SendMousePosition(position)
	sendMousePosition(self, position)
	table.insert(scene.queue, { position = position })
end
function virtualInput:SendMouseButton(position, button, down)
	sendMouseButton(self, position, button, down)
	table.insert(scene.queue, { position = position, button = button.Name, down = down })
end
userInput.IsMouseButtonPressed = function(_, button)
	return scene.pressed[button.Name] == true
end
local heartbeat, waitTask = services.RunService.Heartbeat, virtualTask.wait
services.RunService.Heartbeat = {
	Wait = function()
		heartbeat:Wait()
		step()
	end,
}
virtualTask.wait = function(seconds)
	for _ = 1, math.max(1, math.ceil((seconds or 0) * 60)) do
		step()
	end
	return waitTask(seconds)
end

local function part(name, parent, x, y, z, width, props)
	local made = new("Part", parent, {
		Name = name,
		Transparency = 0,
		CanCollide = true,
		CanQuery = true,
		Size = Vector3.new(width, width, 4),
	})
	for key, value in props or {} do
		made[key] = value
	end
	made.Position, made.CFrame = Vector3.new(x, y, z), CFrame.new(x, y, z)
	return made
end
local function detector(parent, className, reach)
	local made = new(className or "ClickDetector", parent, { MaxActivationDistance = reach or 900 })
	for _, event in { "MouseHoverEnter", "MouseHoverLeave", "MouseClick", "RightMouseClick", "DragStart" } do
		made[event] = newSignal()
	end
	for _, event in { "MouseClick", "RightMouseClick", "DragStart" } do
		made[event]:Connect(function()
			table.insert(scene.took, `{made.Parent.Name} {event}`)
		end)
	end
	return made
end
local function character(name, x, z)
	local model = new("Model", workspace, { Name = name })
	new("Humanoid", model)
	part("HumanoidRootPart", model, x, 300, z, 60, { Transparency = 1, CanCollide = false })
	part("Torso", model, x, 300, z - 1, 60)
	part("Head", model, x, 250, z, 40)
	return model
end
local function stage(inputEvery)
	reset()
	playerGui:FindFirstChildOfClass("ScreenGui"):Destroy()
	for _, child in workspace:GetChildren() do
		child:Destroy()
	end
	localPlayer.Character = nil
	scene = { inputEvery = inputEvery or 1, frame = 0, queue = {}, took = {}, pressed = {}, mouse = Vector2.new(5, 300) }
	part("Baseplate", workspace, 640, 500, 900, 4000)
end
local function onPath(kind, path, props)
	local action = { type = kind, path = path, world = true, holdMs = 30, step = 3 }
	for key, value in props or {} do
		action[key] = value
	end
	return action
end
local function clickPath(path, props)
	return onPath("click", path, props)
end
local function took()
	return table.concat(scene.took, ",")
end
local function seconds(actions)
	local started = virtualClock
	local answer = send(actions)
	return virtualClock - started, answer
end
local elapsed

for _, inputEvery in { 1, 2, 9 } do
	stage(inputEvery)
	detector(part("Crate", workspace, 300, 300, 100, 60))
	result = send({ clickPath("Workspace.Crate") })
	assert(took() == "Crate MouseClick" and result.verifiedClicks == 1, `input every {inputEvery} frames: {took()}`)
	assert(#result.hits == 1 and result.hits[1].path == "Workspace.Crate" and result.hits[1].note == nil)
	elapsed, result = seconds({ clickPath("Workspace.Crate"), clickPath("Workspace.Crate", { button = "right" }) })
	assert(took() == "Crate MouseClick,Crate MouseClick,Crate RightMouseClick" and result.verifiedClicks == 2, took())
	assert(elapsed < 1, `a pointer already on the part waits for no second hover: {elapsed} s`)

	stage(inputEvery)
	detector(part("Crate", workspace, 300, 300, 100, 60))
	result = send(clickPoint(310, 290, true))
	assert(took() == "Crate MouseClick" and result.verifiedClicks == 1, `a point, input every {inputEvery} frames: {took()}`)
	assert(delivered() == GAME_CLICK and #result.hits == 1 and result.hits[1].path == "Workspace.Crate")
	detector(part("Ball", workspace, 500, 300, 100, 60))
	send({ { type = "move", x = 510, y = 290 }, { type = "wait", ms = 200 } })
	elapsed = seconds({ clickPath("Workspace.Ball") })
	assert(elapsed < 1, `nor does one an earlier request left there: {elapsed} s`)

	stage(inputEvery)
	detector(part("Crate", workspace, 300, 300, 100, 60))
	assert(send({ onPath("button", "Workspace.Crate", { down = true }) }).heldButtons[1] == "left")
	result = send({ onPath("move", "Workspace.Crate"), onPath("button", "Workspace.Crate", { down = false }) })
	assert(took() == "Crate MouseClick" and result.verifiedClicks == 1, "down and up in two requests: " .. took())

	stage(inputEvery)
	local shared = detector(part("Crate", workspace, 300, 300, 100, 60))
	scene.move = function()
		shared.MouseHoverEnter:Fire(players)
	end
	send({ clickPath("Workspace.Crate") })
	assert(took() == "Crate MouseClick", "another player's pointer over the part is not this one's")

	stage(inputEvery)
	detector(part("Knob", workspace, 300, 300, 100, 60), "DragDetector")
	part("Slot", workspace, 600, 300, 100, 60)
	result = send({ onPath("drag", "Workspace.Knob", { toPath = "Workspace.Slot", toWorld = true, ms = 200 }), { type = "wait", ms = 200 } })
	assert(took() == "Knob DragStart" and result.hits[1].note == nil and result.verifiedClicks == 1, "a drag grabs the part: " .. took())
	assert(scene.releasedAfter == Vector2.new(600, 300), "and is let go of once the game has it at the end")

	stage(inputEvery)
	local mover = part("Mover", workspace, 300, 300, 100, 80)
	detector(mover)
	local held = false
	scene.move = function()
		if scene.frame == 1 or (scene.pressed.MouseButton1 and not held) then
			held = scene.frame > 1
			mover.Position += Vector3.new(150, 0, 0)
			mover.CFrame = CFrame.new(mover.Position)
		end
	end
	result = send({ clickPath("Workspace.Mover", { holdMs = 250 }) })
	assert(mover.Position.X == 600 and took() == "Mover MouseClick" and result.verifiedClicks == 1, `a part that moves, input every {inputEvery} frames`)
end

stage(4)
local me = character("Player1", 400, 100)
detector(character("Player2", 400, 200))
localPlayer.Character = me
result = send({ clickPath("Workspace.Player2.HumanoidRootPart") })
assert(took() == "Player2 MouseClick" and result.hits[1].path == "Workspace.Player2.Torso", "the mouse passes through the player's own character")
message = failure({ clickPath("Workspace.Player1") })
assert(string.find(message, "The mouse passes through Workspace.Player1: it is the player's own character", 1, true), message)
localPlayer.Character = nil
engine.delivered = {}
send({ { type = "move", x = 5, y = 5 } })
message = failure({ clickPath("Workspace.Player2.Torso") })
assert(message == "Workspace.Player2.Torso is covered by Workspace.Player1.Torso", message)
for _, action in {
	onPath("button", "Workspace.Player2", { down = true }),
	onPath("drag", "Workspace.Player2", { toX = 5, toY = 5 }),
} do
	result = send({ action })
	assert(not result.ok and result.failedStep == 3 and string.find(result.error, "is covered by Workspace.Player1", 1, true))
end
assert(delivered() == "move" and #scene.took == 1, "what stands in front gets no press: " .. delivered())
result = send({ onPath("move", "Workspace.Player2.Torso") })
assert(result.hits[1].path == "Workspace.Player1.Torso", "a move names what is in front")
me:Destroy()
part("Fence", workspace, 360, 290, 50, 90)
send({ clickPath("Workspace.Player2") })
assert(#scene.took == 2 and engine.lastButton.X > 415, `a target is clicked where it shows: {engine.lastButton}`)

stage()
detector(part("Crate", workspace, 300, 300, 100, 60))
local zone = part("Zone", workspace, 300, 300, 50, 200, { Transparency = 1, CanCollide = false })
for _ = 1, 2 do
	elapsed, result = seconds({ clickPath("Workspace.Crate") })
	assert(result.ok and result.verifiedClicks == 1 and elapsed < 0.5, result.error or `an unseen zone lets a click through: {elapsed} s`)
end
part("Statue", workspace, 330, 300, 80, 10)
result = send({ clickPath("Workspace.Statue") })
assert(result.hits[1].note == "no ClickDetector; Mouse.Target was Workspace.Zone", result.hits[1].note)
zone.CanCollide = true
message = failure({ clickPath("Workspace.Crate") })
assert(message == "Workspace.Crate is covered by Workspace.Zone", message)

stage()
detector(part("Crate", workspace, 640, 360, 45, 60), nil, 32)
result = send({ clickPath("Workspace.Crate") })
assert(result.ok and result.verifiedClicks == 0 and result.unconfirmedClicks == 1 and took() == "")
assert(result.hits[1].note == "its ClickDetector reaches 32 studs; the player is 45 away", result.hits[1].note)

stage()
detector(part("Crate", workspace, 300, 300, 100, 60))
elapsed, result = seconds({ { type = "drag", x = 300, y = 300, toX = 700, toY = 300, button = "right", ms = 100 } })
assert(elapsed < 0.5 and result.hits[1].note == nil and result.unconfirmedClicks == nil, "a drag off a part is no click that failed")

stage()
local pickup = detector(part("Coin", workspace, 300, 300, 100, 60))
pickup.MouseClick = {
	Connect = pickup.MouseHoverEnter.Connect,
	Fire = function()
		pickup:Destroy()
	end,
}
elapsed, result = seconds({ clickPath("Workspace.Coin") })
assert(elapsed < 0.5 and result.verifiedClicks == 1 and result.hits[1].note == nil, "a detector its click destroys took it")

stage()
character("Npc", 700, 100)
result = send({ clickPath("Workspace.Npc.HumanoidRootPart") })
assert(result.ok and result.hits[1].path == "Workspace.Npc.Torso", result.error or "a character is clicked as a whole")
part("Wall", workspace, 300, 300, 100, 60)
result = send({ clickPath("Workspace.Wall") })
assert(result.verifiedClicks == 0 and result.unconfirmedClicks == nil and result.hits[1].note == "no ClickDetector")
engine.pointerFrames = {}
result = send(clickPoint(320, 300, true))
assert(result.hits[1].path == "Workspace.Wall" and result.hits[1].note == nil, "a point names the part it hits")
assert(engine.pointerFrames[2] - engine.pointerFrames[1] == 1, "and is pressed in the frame after the game took the move")
userInput.MouseBehavior = Enum.MouseBehavior.LockCenter
scene.mouse = Vector2.new(640, 360)
virtualInput.SendMousePosition = sendMousePosition
elapsed = seconds(clickPoint(300, 300, true))
assert(elapsed < 0.3, `a locked mouse goes nowhere, so nothing waits for it: {elapsed} s`)
userInput.MouseBehavior = Enum.MouseBehavior.Default
part("Behind", workspace, 300, 300, -50, 60)
part("Aside", workspace, -200, 300, 50, 60)
part("Glow", workspace, 300, 300, 50, 60, { CanQuery = false })
for _, name in { "Behind", "Aside" } do
	message = failure({ clickPath("Workspace." .. name) })
	assert(message == `Workspace.{name} is not on screen; turn the camera or go there first (rbx go)`, message)
end
message = failure({ clickPath("Workspace.Glow") })
assert(string.find(message, "The mouse passes through Workspace.Glow: ", 1, true), message)
result = send({ clickPath("Workspace.Behind", { optional = true }), clickPath("Workspace.Gone", { optional = true }) })
assert(table.concat(result.skipped, ",") == "Workspace.Behind,Workspace.Gone", "click-if-visible skips what is not in view")

local buttonPosition, buttonSize = at(200, 142, 200, 200)
new("TextButton", new("ScreenGui", playerGui, { Name = "Shop" }), { Name = "Buy", AbsolutePosition = buttonPosition, AbsoluteSize = buttonSize })
message = failure({ clickPath("Workspace.Wall") })
assert(message == "Workspace.Wall is covered by Shop.Buy", message)
engine.pointerFrames, engine.delivered = {}, {}
scene.inputEvery = 2
local move, down, _, up = table.unpack(clickPoint(300, 300, true))
result = send({ move, down, up, down, up })
assert(result.hits[1].path == "Shop.Buy" and engine.pointerFrames[2] - engine.pointerFrames[1] == 1, "a GUI click waits for nothing")
assert(delivered() == GAME_CLICK .. ",MouseButton1 down,MouseButton1 up", "nor moves the pointer first: " .. delivered())
assert(engine.pointerFrames[5] > engine.pointerFrames[4], "a press that waited keeps its release a frame away")

print("Renium CoreGui purchase-prompt guard, Roblox key, hotbar and world click tests passed")
