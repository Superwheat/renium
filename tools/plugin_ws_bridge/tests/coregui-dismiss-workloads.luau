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
	TextButton = "GuiButton",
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
local services = {
	HttpService = { GenerateGUID = function() return "test-runtime" end },
	LogService = {
		MessageOut = { Connect = function() return { Disconnect = function() end } end },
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
		os = virtualOs,
		task = virtualTask,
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

reset()
local prompt = favoritePrompt()
engine.menuOpen = true
engine.selectedCore = prompt.No
local result = send({
	{ type = "dismiss" },
	{ type = "key", key = "E", down = true },
	{ type = "key", key = "E", down = false },
})
assert(result.ok and result.verifiedClicks == 1, "dismiss presses the prompt's own button with a verified click")
assert(prompt.answers[1] == "No" and #prompt.answers == 1, "dismiss answers No, not Yes")
assert(prompt.layer.Parent == nil, "the prompt closed itself")
assert(result.coreGui.pressed[1].button == "CoreGui.AvatarEditorPrompts.PromptFrame.Prompt.1", "pressed path")
assert(result.coreGui.pressed[1].label == "No" and result.coreGui.hidden == nil, "nothing hidden when the press worked")
assert(result.coreGui.holdsKeyboard == false and result.coreGui.menuOpen == nil, "keys reach the game again")
assert(delivered() == "MouseButton1 down,MouseButton1 up,E down,E up", "probes deliver nothing: " .. delivered())

reset({ refuseCoreMoves = true })
prompt = favoritePrompt()
engine.selectedCore = prompt.No
local chat = new("ScreenGui", coreGui, { Name = "ExperienceChat" })
local chatBox = new("TextBox", chat, { Name = "ChatInputBar" })
engine.focusedTextBox = chatBox
result = send({ { type = "dismiss" }, { type = "key", key = "E", down = true }, { type = "key", key = "E", down = false } })
assert(#prompt.answers == 0 and prompt.layer.Parent == coreGui, "a refused move leaves the prompt in CoreGui")
assert(prompt.layer.Enabled == false and prompt.layer.DisplayOrder == -1, "the prompt's ScreenGui is disabled, its order kept")
assert(result.coreGui.hidden[1] == "CoreGui.AvatarEditorPrompts" and #result.coreGui.hidden == 1, "hidden path")
assert(string.find(result.coreGui.pressError, "locked", 1, true), "the press failure is reported: " .. tostring(result.coreGui.pressError))
assert(result.coreGui.focusReleased == "CoreGui.ExperienceChat.ChatInputBar" and engine.focusedTextBox == nil, "CoreGui focus released")
assert(result.coreGui.holdsKeyboard == false, "hiding the selected prompt frees the keyboard")
assert(delivered() == "E down,E up", "keys after the dismiss reach the game: " .. delivered())

reset({ refuseCoreMoves = true })
prompt = favoritePrompt()
engine.menuOpen = true
result = send({ { type = "dismiss" } })
assert(result.coreGui.hidden[1] == "CoreGui.AvatarEditorPrompts", "the prompt is hidden")
assert(result.coreGui.holdsKeyboard == true and result.coreGui.menuOpen == true, "an open Roblox menu still holds the keyboard")
local message = failure({ { type = "key", key = "E", down = true } })
assert(string.find(message, "CoreGUI has keyboard focus", 1, true) and string.find(message, "inp dismiss", 1, true), message)
engine.menuOpen = false
message = failure({ { type = "key", key = "Escape", down = true } })
assert(string.find(message, "Roblox keeps this key", 1, true), message)
assert(delivered() == "", "refused input delivers nothing: " .. delivered())

reset()
local robloxGui = new("ScreenGui", coreGui, { Name = "RobloxGui" })
local topBarPosition, topBarSize = at(0, -58, 1280, 58)
local topBar = new("Frame", robloxGui, { Name = "TopBar", Active = true, AbsolutePosition = topBarPosition, AbsoluteSize = topBarSize })
local toastPosition, toastSize = at(500, 250, 280, 120)
local toast = new("Frame", robloxGui, { Name = "Toast", Active = true, AbsolutePosition = toastPosition, AbsoluteSize = toastSize })
local cancel = new("TextButton", toast, { Name = "Cancel", ContentText = "Cancel", AbsolutePosition = toastPosition, AbsoluteSize = Vector2.new(280, 40) })
local cancelled = 0
cancel.Activated:Connect(function()
	cancelled += 1
end)
result = send({ { type = "dismiss" } })
assert(result.coreGui.hidden[1] == "CoreGui.RobloxGui.Toast" and #result.coreGui.hidden == 1, "only the covering branch is hidden")
assert(toast.Visible == false and topBar.Visible and robloxGui.Enabled and robloxGui.Parent == coreGui, "shared Roblox UI stays")
assert(cancelled == 0 and result.coreGui.pressed == nil, "a shared ScreenGui is never moved to press its buttons")
toast.Visible = true
message = failure({ { type = "press", label = "Cancel" } })
assert(string.find(message, "shares its ScreenGui", 1, true), message)

reset()
local folder = new("Folder", coreGui, { Name = "Prompts" })
local notice = new("ScreenGui", folder, { Name = "Notice", DisplayOrder = 3 })
local panelPosition, panelSize = at(540, 250, 200, 100)
local panel = new("ImageButton", notice, { Name = "Panel", AbsolutePosition = panelPosition, AbsoluteSize = panelSize })
local confirmPosition, confirmSize = at(560, 290, 160, 40)
local confirm = new("TextButton", panel, { Name = "Confirm", ContentText = "OK", AbsolutePosition = confirmPosition, AbsoluteSize = confirmSize })
local confirmed = 0
confirm.Activated:Connect(function()
	confirmed += 1
end)
result = send({ { type = "dismiss" } })
assert(confirmed == 1 and result.verifiedClicks == 1, "the prompt's OK button was pressed")
assert(notice.Parent == folder and notice.DisplayOrder == 3, "a prompt that stays open goes back where it was")
assert(notice.Enabled == false and result.coreGui.hidden[1] == "CoreGui.Prompts.Notice", "and is then hidden")
assert(string.find(result.coreGui.pressError, "stayed open", 1, true), tostring(result.coreGui.pressError))

reset()
result = send({ { type = "dismiss" } })
assert(result.coreGui.holdsKeyboard == false and result.coreGui.pressed == nil and result.coreGui.hidden == nil, "nothing to dismiss")
assert(delivered() == "", "an idle dismiss delivers nothing: " .. delivered())

reset()
prompt = favoritePrompt()
result = send({ { type = "press", label = "yes" } })
assert(prompt.answers[1] == "Yes" and result.coreGui.pressed[1].label == "Yes", "press by label")
reset()
prompt = favoritePrompt()
result = send({ { type = "press", x = 545, y = 442 } })
assert(prompt.answers[1] == "No" and result.coreGui.pressed[1].button == "CoreGui.AvatarEditorPrompts.PromptFrame.Prompt.1", "press by point")
reset()
favoritePrompt("First")
favoritePrompt("Second")
message = failure({ { type = "press", label = "No" } })
assert(string.find(message, "matches 2 Roblox buttons", 1, true), message)
message = failure({ { type = "press", label = "Maybe" } })
assert(string.find(message, "No visible Roblox button", 1, true), message)

local function gameTextBox()
	return new("TextBox", playerGui:FindFirstChildOfClass("ScreenGui"), { Name = "Box", Text = "" })
end
reset()
local box = gameTextBox()
result = send({ { type = "focus", id = box:GetDebugId() }, { type = "text", text = "hello" } })
assert(box.Text == "hello" and result.textObserved == true, "text lands from the frame after the focus: " .. tostring(box.Text))
assert(delivered() == "text hello", "one send when the text arrives: " .. delivered())
reset()
box = gameTextBox()
engine.dropTextSends = 1
result = send({ { type = "focus", id = box:GetDebugId() }, { type = "text", text = "hello" } })
assert(box.Text == "hello" and result.textObserved == true, "a dropped send is repeated after refocusing: " .. tostring(box.Text))
assert(delivered() == "text hello,text hello" and engine.focusedTextBox == box, delivered())
reset()
box = gameTextBox()
engine.dropTextSends = 2
result = send({ { type = "focus", id = box:GetDebugId() }, { type = "text", text = "hello" } })
assert(box.Text == "" and result.textObserved == false, "a second drop is reported, not retried again")
reset()
result = send({ { type = "text", text = "free" } })
assert(result.textObserved == nil and delivered() == "text free", "text without a focus action is sent once, unchecked")

-- A click on an element a player cannot see names what hides it, with paths
-- as the command takes them, and sends nothing.
local function configMenu()
	reset()
	local main = new("ScreenGui", playerGui, { Name = "Main", DisplayOrder = 10 })
	local hudPosition, hudSize = at(100, 100, 400, 300)
	local hud = new("Frame", main, { Name = "HUD", AbsolutePosition = hudPosition, AbsoluteSize = hudSize })
	local buttons = new("Frame", hud, { Name = "Buttons", AbsolutePosition = hudPosition, AbsoluteSize = hudSize })
	local configPosition, configSize = at(200, 200, 100, 40)
	local config = new("TextButton", buttons, { Name = "Config", AbsolutePosition = configPosition, AbsoluteSize = configSize })
	return { main = main, hud = hud, buttons = buttons, config = config }
end
local CONFIG = "Main.HUD.Buttons.Config"
local function refusal(hide, expected)
	local menu = configMenu()
	hide(menu)
	local text = failure({ { type = "click", path = CONFIG } })
	assert(text == `GUI element {CONFIG} is not visible: {expected}`, text)
	assert(delivered() == "", "a refused click sends nothing: " .. delivered())
end
configMenu()
result = send({ { type = "click", path = CONFIG } })
assert(result.verifiedClicks == 1 and delivered() == "MouseButton1 down,MouseButton1 up", "a visible element is clicked")
refusal(function(menu)
	menu.hud.Visible = false
end, "Main.HUD has Visible=false")
refusal(function(menu)
	menu.hud.Visible = false
	menu.buttons.Visible = false
end, "Main.HUD.Buttons has Visible=false")
refusal(function(menu)
	menu.hud.Visible = false
	menu.config.Visible = false
end, "it has Visible=false")
refusal(function(menu)
	menu.main.Enabled = false
end, "Main has Enabled=false")
refusal(function(menu)
	menu.config.AbsoluteSize = Vector2.new(0, 40)
end, "it has AbsoluteSize 0x40")
refusal(function(menu)
	menu.config.AbsolutePosition = Vector2.new(1400, 200)
end, "its center 1450,278 is outside the 1280x720 screen")
refusal(function(menu)
	menu.buttons.ClipsDescendants = true
	menu.config.AbsolutePosition = Vector2.new(600, 200)
end, "its center is outside Main.HUD.Buttons, which clips its descendants")
local twins = configMenu()
twins.config.Visible = false
new("TextButton", twins.buttons, { Name = "Config", Visible = false })
for _, action in { { type = "click", path = CONFIG .. "[1]" }, { type = "click", id = twins.config:GetDebugId() } } do
	message = failure({ action })
	assert(message == `GUI element {CONFIG}[1] is not visible: it has Visible=false`, message)
end
reset()
local loosePosition, looseSize = at(200, 200, 100, 40)
new("TextButton", new("Folder", playerGui, { Name = "Loose" }), { Name = "Button", AbsolutePosition = loosePosition, AbsoluteSize = looseSize })
message = failure({ { type = "click", path = "Loose.Button" } })
assert(message == "GUI element Loose.Button is not visible: it is not inside a ScreenGui", message)

-- A click on a GUI path is verified wherever it stands in a batch: a text
-- box takes focus, a button fires once, and the first click a player could
-- not make ends the batch with its step and what can be clicked instead.
local function shop()
	reset()
	local topbar = new("ScreenGui", playerGui, { Name = "Topbar", DisplayOrder = 20 })
	local menuPosition, menuSize = at(10, 0, 40, 40)
	new("TextButton", topbar, { Name = "Menu", AbsolutePosition = menuPosition, AbsoluteSize = menuSize })
	local main = new("ScreenGui", playerGui, { Name = "Main", DisplayOrder = 10 })
	local panelPosition, panelSize = at(100, 100, 600, 400)
	local panel = new("Frame", main, { Name = "Shop", AbsolutePosition = panelPosition, AbsoluteSize = panelSize })
	local codesPosition, codesSize = at(120, 120, 200, 40)
	local codes = new("TextBox", panel, { Name = "Codes", AbsolutePosition = codesPosition, AbsoluteSize = codesSize })
	local redeemPosition, redeemSize = at(120, 180, 100, 40)
	local redeem = new("TextButton", panel, { Name = "Redeem", AbsolutePosition = redeemPosition, AbsoluteSize = redeemSize })
	local closePosition, closeSize = at(640, 110, 40, 40)
	new("TextButton", panel, { Name = "Close", AbsolutePosition = closePosition, AbsoluteSize = closeSize })
	local hudPosition, hudSize = at(100, 520, 600, 60)
	local hud = new("Frame", main, { Name = "HUD", AbsolutePosition = hudPosition, AbsoluteSize = hudSize })
	local cashPosition, cashSize = at(120, 530, 100, 40)
	new("TextButton", hud, { Name = "Cash", AbsolutePosition = cashPosition, AbsoluteSize = cashSize })
	local fixture = { main = main, panel = panel, codes = codes, redeem = redeem, hud = hud, redeemed = {} }
	redeem.Activated:Connect(function()
		table.insert(fixture.redeemed, codes.Text)
		codes.Text = ""
	end)
	return fixture
end
local CLICK = "MouseButton1 down,MouseButton1 up"

local store = shop()
result = send({
	{ type = "click", path = "Main.Shop.Codes", step = 1 },
	{ type = "text", text = "ABC" },
	{ type = "wait", ms = 0 },
	{ type = "click", path = "Main.Shop.Redeem", step = 3 },
	{ type = "text", text = "late" },
})
assert(result.ok and result.verifiedClicks == 2, "the box and the button are both verified")
assert(store.redeemed[1] == "ABC" and #store.redeemed == 1 and result.textObserved == true, "typed, then redeemed")
assert(delivered() == `{CLICK},text ABC,{CLICK},text late`, "actions keep their order: " .. delivered())
assert(store.codes.Text == "", "text after the box lost focus is sent once and not retyped into it")

store = shop()
result = send({ { type = "click", path = "Main.Shop" } })
assert(result.ok and result.verifiedClicks == 0 and delivered() == CLICK, "a plain element is clicked, not counted")

store = shop()
engine.refuseFocus = true
message = failure({ { type = "click", path = "Main.Shop.Codes" } })
assert(message == "TextBox Main.Shop.Codes did not take focus after the click", message)

store = shop()
local popupPosition, popupSize = at(0, -58, 1280, 720)
local popup = new("Frame", store.main, { Name = "DailyRewards", Active = true, AbsolutePosition = popupPosition, AbsoluteSize = popupSize })
local exitPosition, exitSize = at(900, 100, 40, 40)
new("TextButton", popup, { Name = "Exit", AbsolutePosition = exitPosition, AbsoluteSize = exitSize })
result = send({
	{ type = "move", x = 5, y = 500 },
	{ type = "wait", ms = 0 },
	{ type = "click", path = "Main.Shop.Redeem", step = 3 },
	{ type = "text", text = "never" },
})
assert(result.ok == false and result.failedStep == 3, "the covered click ends the batch at its step")
assert(
	result.error == "GUI element Players.Player1.PlayerGui.Main.Shop.Redeem is covered by Players.Player1.PlayerGui.Main.DailyRewards",
	result.error
)
local uncovered = table.concat(result.clickable, ",")
assert(uncovered == "Main.DailyRewards.Exit,Topbar.Menu", "the buttons under the popup are not offered: " .. uncovered)
assert(delivered() == "move", "what stood before the click ran, the rest did not: " .. delivered())

store = shop()
store.hud.Visible = false
result = send({ { type = "click", path = "Main.HUD.Cash" } })
assert(result.ok == false and result.failedStep == nil, "a click without a step fails without one")
assert(result.error == "GUI element Main.HUD.Cash is not visible: Main.HUD has Visible=false", result.error)
local nearestFirst = "Main.Shop.Codes,Main.Shop.Redeem,Main.Shop.Close,Topbar.Menu"
assert(table.concat(result.clickable, ",") == nearestFirst, table.concat(result.clickable, ","))
local bounds = api.getGuiBounds({ path = "Main.HUD.Cash", scroll = true })
assert(table.concat(bounds.clickable, ",") == nearestFirst, "a press reads the same list")
assert(api.getGuiBounds({ path = "Main.Shop.Redeem" }).clickable == nil, "a reachable element carries no list")
-- A simulated phone's cutout stands left of GUI space; GetGuiInset leaves it out.
local redeem = api.getGuiBounds({ path = "Main.Shop.Redeem" })
rawset(guiService, "GetInsetArea", function()
	return roblox.Rect.new(-62, -INSET.Y, 1218, 720 - INSET.Y)
end)
local behindCutout = api.getGuiBounds({ path = "Main.Shop.Redeem" })
rawset(guiService, "GetInsetArea", nil)
assert(
	behindCutout.x == redeem.x + 62 and behindCutout.y == redeem.y and behindCutout.onScreen,
	`a device cutout moves a click by its width: {redeem.x} -> {behindCutout.x}`
)
for index = 1, 20 do
	local position, size = at(120 + (index - 1) % 10 * 45, 250 + (index - 1) // 10 * 45, 40, 40)
	new("TextButton", store.panel, { Name = `Item{index}`, AbsolutePosition = position, AbsoluteSize = size })
end
result = send({ { type = "click", path = "Main.HUD.Cash" } })
assert(#result.clickable == 12 and result.clickable[12] == "Main.Shop.Item9", "twelve paths at most")

store = shop()
store.panel.Visible = false
local openPosition, openSize = at(300, 530, 100, 40)
local open = new("TextButton", store.hud, { Name = "Open", AbsolutePosition = openPosition, AbsoluteSize = openSize })
open.Activated:Connect(function()
	store.panel.Visible = true
end)
result = send({
	{ type = "click", path = "Main.HUD.Open", step = 1 },
	{ type = "move", path = "Main.Shop.Redeem", step = 2 },
})
assert(result.ok, "a path the first click opened is found at its turn: " .. tostring(result.error))
assert(delivered() == `{CLICK},move`, "the move follows the click: " .. delivered())
store = shop()
store.panel.Visible = false
result = send({
	{ type = "move", x = 5, y = 500 },
	{ type = "scroll", path = "Main.Shop.Redeem", step = 2, delta = -1 },
})
assert(result.ok == false and result.failedStep == 2, "a hidden scroll target ends the batch at its step")
assert(result.error == "GUI element Main.Shop.Redeem is not visible: Main.Shop has Visible=false", result.error)

-- A button that answers its press without firing its events (it opens a
-- prompt or replaces itself) fails a strict click and is left unconfirmed
-- by a lenient one, which lets the rest of the batch run.
store = shop()
engine.swallowClicks = true
result = send({
	{ type = "click", path = "Main.Shop.Redeem", step = 1, lenient = true },
	{ type = "move", x = 5, y = 500 },
})
assert(result.ok and result.verifiedClicks == 0 and result.unconfirmedClicks == 1, "an unconfirmed click does not end the batch")
assert(delivered() == `{CLICK},move`, "the batch went on: " .. delivered())
store = shop()
engine.swallowClicks = true
message = failure({ { type = "click", path = "Main.Shop.Redeem" } })
assert(message == "Expected one Activated and MouseButton1Click event, got 0 and 0", message)
store = shop()
result = send({ { type = "click", path = "Main.Shop.Redeem", lenient = true } })
assert(result.ok and result.verifiedClicks == 1 and result.unconfirmedClicks == nil, "a button that fires is verified either way")

-- A disabled button (a purchase sheet fills its Buy button before it takes
-- a press) is refused at once by name, strict or lenient, and pressed once
-- it is enabled.
store = shop()
store.redeem.Interactable = false
for _, lenient in { false, true } do
	local frame = engine.frame
	message = failure({ { type = "click", path = "Main.Shop.Redeem", lenient = lenient } })
	assert(message == "GUI element Main.Shop.Redeem is disabled (Interactable is false); nothing was pressed", message)
	assert(delivered() == "" and engine.frame == frame, "a disabled button is refused without a press or a wait: " .. delivered())
end
store.redeem.Interactable = true
result = send({ { type = "click", path = "Main.Shop.Redeem" } })
assert(result.ok and result.verifiedClicks == 1, "the button is pressed once it is enabled")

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
-- A click as the command line sends it: the move, then the button.
reset()
local covered = purchasePrompt(TEST_PURCHASE)
message = failure({ { type = "move", x = BUY_POINT.x, y = BUY_POINT.y }, { type = "button", x = BUY_POINT.x, y = BUY_POINT.y, down = true } })
assert(string.find(message, "The Roblox prompt button 'Buy' (CoreGui.FoundationOverlay.SafeAreaFrame.DialogInner.1-Buy) is at 640,367", 1, true), message)
assert(string.find(message, "`inp press Buy` presses it", 1, true), message)
assert(string.find(delivered(), "MouseButton1", 1, true) == nil and #covered.answers == 0, "a click on a prompt's button is not sent to the game under it: " .. delivered())
for _, descendant in covered.layer:GetDescendants() do
	assert(descendant.Visible ~= false, descendant.Name .. " is shown again")
end
reset()
covered = purchasePrompt(TEST_PURCHASE)
message = failure({ { type = "button", x = 844, y = 219, down = true } })
assert(string.find(message, "The Roblox prompt button 'x' (", 1, true) and string.find(message, "`inp press x` presses it", 1, true), message)
result = send({ { type = "move", x = BUY_POINT.x, y = BUY_POINT.y } })
assert(result.ok and result.throughSystemUi ~= nil, "the mouse still moves over a prompt")
-- A move over the prompt's body hides all of it; its buttons are known still.
for _, first in {
	{ { type = "move", x = 640, y = 300 } },
	{ { type = "button", x = 640, y = 300, down = true }, { type = "button", x = 640, y = 300, down = false } },
} do
	reset()
	covered = purchasePrompt(TEST_PURCHASE)
	local actions = table.clone(first)
	table.insert(actions, { type = "move", x = BUY_POINT.x, y = BUY_POINT.y })
	table.insert(actions, { type = "button", x = BUY_POINT.x, y = BUY_POINT.y, down = true })
	message = failure(actions)
	assert(string.find(message, "`inp press Buy` presses it", 1, true), message)
	assert(#covered.answers == 0, "nothing is answered")
end
-- A press is the caller's own, whatever other prompt stands under it.
reset()
local under = favoritePrompt()
covered = purchasePrompt(TEST_PURCHASE)
covered.layer.DisplayOrder = 10
for _, button in { under.No, under.Yes } do
	button.AbsolutePosition, button.AbsoluteSize = covered["1-Buy"].AbsolutePosition, covered["1-Buy"].AbsoluteSize
end
result = send({ { type = "move", x = BUY_POINT.x, y = BUY_POINT.y }, { type = "press", label = "Buy" } })
assert(covered.answers[1] == "1-Buy", "the prompt on top is answered, shown again for the press")
-- A prompt answered since the mouse moved over its button holds no click back.
reset()
covered = purchasePrompt(TEST_PURCHASE)
result = send({
	{ type = "move", x = BUY_POINT.x, y = BUY_POINT.y },
	{ type = "dismiss", x = 640, y = 300 },
	{ type = "move", x = BUY_POINT.x, y = BUY_POINT.y },
	{ type = "button", x = BUY_POINT.x, y = BUY_POINT.y, down = true },
	{ type = "button", x = BUY_POINT.x, y = BUY_POINT.y, down = false },
})
assert(covered.answers[1] == "CloseAffordance", "dismiss closes it")
assert(result.ok and string.find(delivered(), "MouseButton1", 1, true) ~= nil, "the game takes the click: " .. delivered())

reset()
result = send({
	{ type = "move", x = 140, y = 430 },
	{ type = "button", x = 140, y = 430, down = true },
	{ type = "move", x = 200, y = 430 },
	{ type = "move", x = 260, y = 430 },
})
assert(delivered() == "move,MouseButton1 down,move,move", "the press and the moves arrive: " .. delivered())
for index = 2, #engine.pointerFrames do
	assert(engine.pointerFrames[index] > engine.pointerFrames[index - 1], "each pointer event has a frame of its own")
end
assert(result.heldButtons[1] == "left" and engine.buttons.MouseButton1 == true, "the button stays down after the call")
result = send({ { type = "button", x = 315, y = 430, down = false }, { type = "button", x = 315, y = 430, down = false } })
assert(result.heldButtons == nil and engine.buttons.MouseButton1 == false, "a later call releases it")
assert(delivered() == "move,MouseButton1 down,move,move,MouseButton1 up", "a release of a button that is up sends nothing: " .. delivered())

reset()
result = send({
	{ type = "button", x = 140, y = 430, down = true },
	{ type = "button", x = 200, y = 430, down = true },
	{ type = "button", x = 200, y = 430, down = false },
})
assert(delivered() == "MouseButton1 down,MouseButton1 up,MouseButton1 down,MouseButton1 up", "a second press releases the first: " .. delivered())

reset()
engine.buttons.MouseButton1 = true
message = failure({ { type = "button", x = 140, y = 430, down = true } })
assert(string.find(message, "left mouse button is already down", 1, true) ~= nil, "a button held outside Renium is named: " .. message)
assert(delivered() == "", "nothing is sent over a button held outside Renium")

reset()
result = send({ { type = "drag", x = 140, y = 430, toX = 340, toY = 430, ms = 0, step = 1 } })
assert(
	delivered() == "move,MouseButton1 down,move,move,move,move,MouseButton1 up",
	"a drag presses, moves and releases: " .. delivered()
)
assert(engine.lastMove == Vector2.new(340, 430), "the last move is the drag's end")
for index = 2, #engine.pointerFrames do
	assert(engine.pointerFrames[index] > engine.pointerFrames[index - 1], "each event of a drag has a frame of its own")
end
assert(result.ok and result.heldButtons == nil, "a drag leaves nothing held")
result = send({ { type = "button", x = 140, y = 430, down = true }, { type = "move", x = 260, y = 430 } })
assert(result.heldButtons[1] == "left", "the button is held for the next call")
result = send({ { type = "move", path = "Missing.Knob", step = 1 } })
assert(result.ok == false and engine.buttons.MouseButton1 == false, "a refused action lets go of a button an earlier call pressed")
assert(engine.lastButton == Vector2.new(260, 430), "the button comes up where the pointer was left")
result = send({ { type = "move", x = 300, y = 430 } })
assert(result.heldButtons == nil, "nothing is held after the refusal")

reset()
result = send({ { type = "drag", x = 140, y = 430, toX = 340, toY = 430, ms = 0, step = 1 } })
result = send({ { type = "drag", path = "Missing.Knob", toX = 340, toY = 430, ms = 0, step = 3 } })
assert(result.ok == false and result.failedStep == 3 and delivered() == "move,MouseButton1 down,move,move,move,move,MouseButton1 up", "a drag from a missing path is refused before it presses")

store = shop()
store.panel.Visible = false
result = send({ { type = "wait-for", path = "Main.Shop.Redeem", ms = 10, step = 1 } })
assert(
	result.ok == false
		and result.failedStep == 1
		and string.find(tostring(result.error), "Main.Shop has Visible=false", 1, true) ~= nil,
	"wait-for times out with the visibility reason when the target stays hidden: " .. tostring(result.error)
)

store = shop()
store.panel.Visible = true
result = send({
	{ type = "wait-for", path = "Main.Shop.Redeem", ms = 200, step = 1 },
	{ type = "click", path = "Main.Shop.Redeem", step = 2 },
})
assert(result.ok and result.verifiedClicks == 1, "wait-for proceeds immediately when visible: " .. tostring(result.error))

print("Renium CoreGui dismiss tests passed")
