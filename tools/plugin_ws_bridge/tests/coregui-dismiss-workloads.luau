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

local Vector2 = roblox.Vector2
local Enum = roblox.Enum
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
}

-- What the engine does, as read from Studio's VirtualInput: pointer events
-- refuse a point over a CoreGui GuiButton or Active element, keys refuse while
-- a menu is open, a CoreGui TextBox is focused or a rendered CoreGui object is
-- selected. That a hidden selection stops counting, that a left click on a
-- game TextBox focuses it and that a press elsewhere releases that focus are
-- assumptions the maintainer verifies live.
local engine = { frame = 0 }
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
		error("VirtualInput::SendKey: CoreGUI has keyboard focus. VirtualInput cannot process this key.")
	end
	if keyCode == Enum.KeyCode.Escape then
		error("VirtualInput::SendKey: key is permanently bound to a CoreGUI core action. VirtualInput cannot process this key.")
	end
	if repeated and keyCode ~= Enum.KeyCode.Backspace then
		error("VirtualInput::SendKey: isRepeatedKey is only valid for text manipulation keys.")
	end
	table.insert(engine.delivered, `{keyCode.Name} {if down then "down" else "up"}`)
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
local consoleMessage
local services = {
	HttpService = { GenerateGUID = function() return "test-runtime" end },
	LogService = {
		MessageOut = { Connect = function(_, callback) consoleMessage = callback return { Disconnect = function() end } end },
		GetLogHistory = function() return {} end,
	},
	UserInputService = {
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
	StarterGui = {
		GetCoreGuiEnabled = function() return true end,
		SetCoreGuiEnabled = function() end,
	},
	Players = players,
	GuiService = guiService,
	Workspace = { CurrentCamera = { ViewportSize = Vector2.new(1280, 720) } },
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
	services.RunService.IsRunning = running
	virtualTask.delay = oldDelay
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

print("Renium CoreGui purchase-prompt guard tests passed")
