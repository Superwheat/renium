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

local Vector2, CFrame = roblox.Vector2, roblox.CFrame
-- Lune's own fromNormalId swaps Left and Right.
local NORMALS = {
	Right = roblox.Vector3.new(1, 0, 0),
	Left = roblox.Vector3.new(-1, 0, 0),
	Top = roblox.Vector3.new(0, 1, 0),
	Bottom = roblox.Vector3.new(0, -1, 0),
	Back = roblox.Vector3.new(0, 0, 1),
	Front = roblox.Vector3.new(0, 0, -1),
}
local Vector3 = setmetatable({
	FromNormalId = function(face)
		return NORMALS[face.Name]
	end,
}, { __index = roblox.Vector3 })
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
	ModuleScript = "LuaSourceContainer",
	CoreGui = "BasePlayerGui",
	PlayerGui = "BasePlayerGui",
	ScreenGui = "LayerCollector",
	BillboardGui = "LayerCollector",
	SurfaceGui = "LayerCollector",
	Frame = "GuiObject",
	TextLabel = "GuiObject",
	TextBox = "GuiObject",
	ImageButton = "GuiButton",
	ImageLabel = "GuiObject",
	TextButton = "GuiButton",
	ViewportFrame = "GuiObject",
	GuiButton = "GuiObject",
	Part = "BasePart",
	BasePart = "PVInstance",
	Model = "PVInstance",
	Workspace = "Model",
	DragDetector = "ClickDetector",
	IntValue = "ValueBase",
	UIListLayout = "UIBase",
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
local services

local Fake = {}
local OPTIONAL = { Attributes = true, Active = true, Parent = true, Adornee = true, Destroyed = true, Character = true, PlayerToHideFrom = true, CurrentCamera = true }
Fake.__index = function(instance, key)
	local value = rawget(instance, "props")[key]
	if value ~= nil then
		return value
	end
	if Fake[key] == nil and string.find(key, "^%u") and not OPTIONAL[key] then
		error(`{key} is not a valid member of {rawget(instance, "props").ClassName}`)
	end
	return Fake[key]
end
Fake.__newindex = function(instance, key, value)
	local props = rawget(instance, "props")
	if key == "Visible" and props.Kept then
		error("The current thread cannot write 'Visible'")
	end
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
	if key == "Text" then
		props.ContentText = value
		if props.ClassName == "TextBox" then
			props.TextChanged:Fire()
		end
	end
end
function Fake:GetPivot()
	return self.CFrame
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
function Fake:FindFirstChild(name, recursive)
	for _, child in if recursive then self:GetDescendants() else self:GetChildren() do
		if child.Name == name then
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
function Fake:FindFirstAncestor(name)
	local parent = self.Parent
	while parent and parent.Name ~= name do
		parent = parent.Parent
	end
	return parent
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
function Fake:GetAttributes()
	return self.Attributes or {}
end
function Fake:GetAttribute(name)
	return self:GetAttributes()[name]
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
function Fake:GetPropertyChangedSignal(name)
	assert(name == "Text")
	return self.TextChanged
end
function Fake:ReleaseFocus(submitted)
	if engine.focusedTextBox == self then
		engine.focusedTextBox = nil
		self.Submitted = submitted
		self.FocusLost:Fire()
	end
end
function Fake:CaptureFocus()
	engine.focusedTextBox = self
	engine.focusFrame = engine.frame
end
function Fake:QueryDescendants(selector)
	local found = {}
	for _, object in self:GetDescendants() do
		if object:IsA(selector) or selector == "GuiButton[Modal = true]" and object:IsA("GuiButton") and object.Modal then
			table.insert(found, object)
		end
		for outer, inner in string.gmatch(selector, "(%w+) >> (%w+)") do
			if object:IsA(inner) and object:FindFirstAncestorWhichIsA(outer) then
				table.insert(found, object)
				break
			end
		end
	end
	return found
end
local function rendered(object)
	local current = object
	while current ~= nil do
		if current:IsA("GuiObject") then
			if not current.Visible then
				return false
			end
		elseif current:IsA("LayerCollector") then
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
			if child:IsA("LayerCollector") then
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
				local position, size = layer.Shown + object.AbsolutePosition, object.AbsoluteSize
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
		Once = function(self, handler)
			local connection
			connection = self:Connect(function(...)
				connection.Disconnect()
				handler(...)
			end)
			return connection
		end,
		Fire = function(_, ...)
			for _, handler in table.clone(handlers) do
				handler(...)
			end
		end,
	}
end

local WHITE = roblox.Color3.new(1, 1, 1)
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
		raw.GuiState = Enum.GuiState.Hover
		raw.ClipsDescendants = false
		raw.ZIndex = 1
		raw.BackgroundTransparency = 1
		raw.Image = ""
		raw.ImageTransparency, raw.ImageColor3, raw.IsLoaded = 0, WHITE, true
		raw.TextTransparency, raw.TextColor3, raw.MaxVisibleGraphemes = 0, WHITE, -1
		raw.BackgroundColor3 = WHITE
		raw.Transparency = 0
		raw.Text = ""
		raw.AbsolutePosition = Vector2.new(0, 0)
		raw.AbsoluteSize = Vector2.new(0, 0)
	end
	if className == "TextBox" then
		raw.FocusLost, raw.TextChanged = newSignal(), newSignal()
	end
	if instance:IsA("GuiButton") then
		raw.Active, raw.Interactable, raw.Modal = true, true, false
		for _, event in { "Activated", "MouseButton1Click", "MouseEnter", "MouseLeave" } do
			raw[event] = newSignal()
		end
	end
	-- `Shown` is where the engine draws the corner of a gui's canvas.
	if instance:IsA("LayerCollector") then
		raw.Enabled = true
		raw.DisplayOrder = 0
		raw.Shown = Vector2.new(0, 0)
	end
	if className == "BillboardGui" or className == "SurfaceGui" then
		raw.DisplayOrder = -1000
		raw.Active = true
		raw.AlwaysOnTop = false
		raw.ClipsDescendants = false
		raw.MaxDistance = 1000
		raw.Face = Enum.NormalId.Front
		raw.AbsolutePosition, raw.SizeOffset = Vector2.new(0, 0), Vector2.new(0, 0)
		for _, offset in { "StudsOffset", "StudsOffsetWorldSpace", "ExtentsOffset", "ExtentsOffsetWorldSpace" } do
			raw[offset] = Vector3.new(0, 0, 0)
		end
	end
	raw.ContentText = props and props.Text or ""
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
local function guiUnder(position)
	for _, root in { playerGui, services.Workspace } do
		for _, object in root:GetGuiObjectsAtPosition(position.X - INSET.X, position.Y - INSET.Y) do
			local layer = object:FindFirstAncestorWhichIsA("LayerCollector")
			local deaf = layer.Active == false or (root ~= playerGui and not engine.workspaceGuis)
			if (object:IsA("GuiButton") or object:IsA("TextBox")) and not deaf then
				return object
			end
		end
	end
	return nil
end
local virtualInput = {}
function virtualInput:SendMouseButton(position, button, down)
	if services.UserInputService.MouseBehavior == Enum.MouseBehavior.LockCenter then
		position = CENTER
	end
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
		local target = guiUnder(position)
		local lost = down and engine.losesPress
		if target ~= nil then
			target.GuiState = if down and not lost then Enum.GuiState.Press else Enum.GuiState.Hover
		end
		if down then
			engine.losesPress = false
			engine.pressTarget = if lost then nil else target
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
local mouse = { UserInputType = Enum.UserInputType.MouseMovement, UserInputState = Enum.UserInputState.Change }
local function mouseMoves(way)
	local begins = mouse.UserInputState == Enum.UserInputState.End
	mouse.UserInputState = if begins then Enum.UserInputState.Begin else Enum.UserInputState.Change
	if begins then
		return
	end
	engine.turned += way
	if engine.onTurn then
		engine.onTurn()
	end
	services.UserInputService.InputChanged:Fire(mouse)
end
function virtualInput:SendMouseDelta(way)
	assert(services.UserInputService.MouseBehavior ~= Enum.MouseBehavior.Default, "VirtualInput::SendMouseDelta: cursor is not locked.")
	mouseMoves(way)
end
function virtualInput:SendPointerAction(_, _)
	table.insert(engine.delivered, "wheel")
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
-- Text reaches a game TextBox only from the frame after its focus landed, on
-- the frame after it was sent, and `dropTextSends` emulates the engine
-- dropping that many sends outright.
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
	table.insert(engine.nextFrame, function()
		if engine.focusedTextBox == box then
			box.Text ..= text
		end
	end)
end

local players = new("Players", nil, { Name = "Players" })
local localPlayer = new("Player", players, {
	Name = "Player1",
	DevComputerCameraMode = roblox.Enum.DevComputerCameraMovementMode.Classic,
	DevTouchCameraMode = roblox.Enum.DevTouchCameraMovementMode.Classic,
})
function localPlayer:GetNetworkPing()
	return 0.03
end
local guiService = setmetatable({
	GetGuiInset = function()
		return INSET, Vector2.new(0, 0)
	end,
	GetPropertyChangedSignal = function(_, name)
		assert(name == "SelectedObject")
		return { Connect = function(_, heard)
			engine.reselected = heard
			return { Disconnect = function() engine.reselected = nil end }
		end }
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
				if enabled or not engine.slowOverlays then
					overlay.Visible = enabled
				else
					table.insert(engine.nextFrame, function()
						table.insert(engine.nextFrame, function()
							overlay.Visible = false
						end)
					end)
				end
			end
		end
	end,
}
local consoleMessage
services = {
	HttpService = { GenerateGUID = function() return "test-runtime" end },
	LogService = {
		MessageOut = { Connect = function(_, callback) consoleMessage = callback return { Disconnect = function() end } end },
		GetLogHistory = function() return {} end,
	},
	UserInputService = {
		MouseBehavior = Enum.MouseBehavior.Default,
		PreferredInput = { Name = "KeyboardAndMouse" },
		CreateVirtualInput = function()
			return virtualInput
		end,
		GetFocusedTextBox = function()
			return engine.focusedTextBox
		end,
		GetMouseLocation = function()
			return engine.lastMove
		end,
		InputChanged = newSignal(),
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
			local due = engine.nextFrame
			engine.nextFrame = {}
			for _, happens in due do
				happens()
			end
		end },
	},
	StudioTestService = { EditModeActive = false, CanLeaveTest = function() return false end },
	Players = players,
	GuiService = guiService,
	GamepadService = {
		GetPropertyChangedSignal = function()
			return { Connect = function(_, heard)
				engine.recursored = heard
				return { Disconnect = function() engine.recursored = nil end }
			end }
		end,
	},
	TestService = {},
	ProximityPromptService = { PromptButtonHoldBegan = newSignal(), PromptTriggered = newSignal() },
	Workspace = new("Workspace", nil, { CurrentCamera = { ViewportSize = Vector2.new(1280, 720), CFrame = CFrame.new() } }),
}
players.LocalPlayer = localPlayer
rawget(localPlayer, "props").GetMouse = function()
	return { X = engine.lastMove.X - INSET.X, Y = engine.lastMove.Y - INSET.Y }
end
local runtimeGame = {
	GetService = function(_, name)
		return (assert(services[name], name))
	end,
	FindFirstChild = function(_, name)
		return services[name]
	end,
	GetChildren = function() return { players, services.Workspace } end,
	GetAttribute = function() return nil end,
	SetAttribute = function() end,
}
local codec = {}
local Which = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeWhich.module.luau"), {
	environment = { game = runtimeGame, workspace = services.Workspace },
})()
local Gaze = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeGaze.module.luau"), {
	environment = { game = runtimeGame, workspace = services.Workspace, Enum = Enum, Vector2 = Vector2, Vector3 = Vector3, CFrame = CFrame },
})()
local RuntimeApi = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), {
	environment = {
		game = runtimeGame,
		workspace = services.Workspace,
		Enum = Enum,
		Vector2 = Vector2,
		Vector3 = Vector3,
		CFrame = CFrame,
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
		script = { Parent = { BridgePace = { unixMillis = function() return math.round(virtualClock * 1000) end },
			BridgeGaze = Gaze, BridgeWhich = Which, BridgeValueCodec = codec, BridgeNews = require("./bridge-news")(), BridgeRun = require("./bridge-run")(codec, { game = runtimeGame }) } },
		require = function(module) return module end,
	},
})()
local api = RuntimeApi.create({}, {
	runtimeId = "test-runtime",
	bridgeRole = "play-client",
	watchDrawing = function() return function() return { drawn = 15, fps = 60 } end end,
	assertRequestLeaseActive = function() end,
	assertSessionOwnership = function() end,
	lookAt = function(scope)
		return { lines = { { t = `{scope.Name}: 9 px off`, w = 40 } } }
	end,
	closedIn = function(screen, window)
		if window ~= screen and not window.Visible then
			return { `{window.Name}.Visible=true` }, true
		end
		local closed = {}
		for _, window in screen:GetChildren() do
			if window.Visible then
				return nil
			end
			table.insert(closed, `{window.Name}.Visible=true`)
		end
		return closed
	end,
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
	engine.nextFrame = {}
	engine.slowOverlays = false
	engine.refuseFocus = false
	engine.swallowClicks = false
	engine.workspaceGuis = false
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
	local unplaced = failure({ { type = "button", button = "left", down = false } })
	assert(unplaced == "The pointer has no place yet; name a PATH or X,Y", unplaced)
	local result = send({
		{ type = "wait-for", path = "Missing|Hud.Backdrop", ms = 10 },
		{ type = "click", path = "Hud.Optional", optional = true },
		{ type = "move", x = 640, y = 310 },
		{ type = "button", button = "left", down = true, x = 620, y = 320 },
		{ type = "button", button = "left", down = false, x = 620, y = 320 },
	})
	assert(result.ok and result.matches[1].path == "Hud.Backdrop")
	assert(result.skipped[1] == "Hud.Optional" and result.hits[1].path == "Hud.Backdrop")
	assert(#result.hits == 2 and result.hits[2].x == 620 and result.hits[2].path == "Hud.Backdrop")
	local function told()
		local news = {}
		api.news.hand(function(items)
			news = items
			return true
		end)
		return news
	end
	told()
	consoleMessage("ignored", "MessageWarning")
	for _ = 1, 3 do
		consoleMessage("bad input of 123456", "MessageError")
	end
	consoleMessage("bad input of 1234567", "MessageError")
	api.news.hand(function() return false end)
	local errors = told()
	assert(#errors == 1 and errors[1].message == "bad input of 123456" and errors[1].count == 4, "alike errors are one, and a failed send loses nothing")
	assert(#told() == 0, "nothing is told twice")
	for _, line in {
		{ "Script timeout: exhausted allowed execution time", "MessageError" },
		{ "Stack Begin", "MessageInfo" },
		{ "Script 'Workspace.Spin', Line 3 - function turn", "MessageInfo" },
		{ "Script 'Workspace.Spin', Line 9", "MessageInfo" },
		{ "Stack End", "MessageInfo" },
		{ "Workspace.Spin:4: attempt to index nil with 'X'", "MessageError" },
		{ "Stack Begin", "MessageInfo" },
		{ "Script 'Workspace.Spin', Line 4", "MessageInfo" },
		{ "Stack End", "MessageInfo" },
		{ "Script 'by the game'", "MessageInfo" },
	} do
		consoleMessage(table.unpack(line))
	end
	local logged = api.getConsoleOutput({ limit = 3 }).entries
	assert(logged[1].where == "Script 'Workspace.Spin', Line 3 - function turn\nScript 'Workspace.Spin', Line 9")
	assert(logged[2].where == nil and logged[3].message == "Script 'by the game'")
	local stacks = {}
	for _, item in told() do
		stacks[item.message] = item.where or ""
	end
	assert(stacks["Script timeout: exhausted allowed execution time"] == logged[1].where)
	assert(stacks["Workspace.Spin:4: attempt to index nil with 'X'"] == "")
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
	local rays, slots = new("Folder", hud, { Name = "Rays" }), new("Folder", hud, { Name = "Slots" })
	for index = 1, 12 do
		new("UICorner", new("Frame", rays, { Name = "Ray" }), { Name = "Corner" })
		new("TextLabel", new("Frame", slots, { Name = "Slot" }), { Name = "Count", Text = if index == 12 then "3" else "" })
	end
	whole, inventory = lines({ path = "Hud.Rays" })
	assert(whole == "- Rays Folder |0 Ray Frame |1 Corner UICorner " and inventory.items[2].alike == 12, whole)
	assert(lines({ path = "Hud.Rays", depth = 0 }) == "- Rays Folder +12 ")
	assert(api.getGuiInventory({ path = "Hud.Slots", depth = 1 }).count == 13, "what holds a text is listed")
	rays:Destroy()
	slots:Destroy()
	services.ReplicatedStorage = new("ReplicatedStorage", nil)
	local card = new("Frame", new("Folder", services.ReplicatedStorage, { Name = "UI" }), { Name = "Card", AbsoluteSize = titleSize })
	new("Frame", card)
	inventory = select(2, lines({ path = "ReplicatedStorage.UI.Card", include = { "overlaps" } }))
	assert(inventory.items[2].p == "ReplicatedStorage.UI.Card.Frame" and inventory.items[1].w == 200)
	assert(inventory.items[1].visible == nil and inventory.items[1].x == nil and inventory.items[1].overlaps == nil)
	inventory = api.getGuiInventory({ path = "Hud", look = true })
	assert(inventory.looksWrong[1].t == "Hud: 9 px off", "The tree says what looks wrong in it")
	assert(api.getGuiInventory({ path = "Hud" }).looksWrong == nil)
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
		local caption = new("TextLabel", button, { Name = "Caption", Text = `<b>{text}</b>`, AbsolutePosition = position, AbsoluteSize = size })
		caption.ContentText = text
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
	local camera, sized = services.Workspace.CurrentCamera, services.Workspace.CurrentCamera.ViewportSize
	assert(api.getGuiInventory({ limit = 1 }).withoutSize == nil)
	camera.ViewportSize = Vector2.new(1, 1)
	assert(api.getGuiInventory({ limit = 1 }).withoutSize, "what a screen of 1x1 lists is not what a player sees")
	for _, action in { { type = "click", path = "Main.HUD.Shop" }, { type = "move", x = 50, y = 320 } } do
		local refused = send({ { type = "wait", ms = 0 }, action })
		assert(not refused.ok and refused.withoutSize, `a {action.type} on a screen of 1x1 reaches nothing`)
	end
	assert(send({ { type = "wait", ms = 0 } }).ok, "what needs no screen goes on")
	camera.ViewportSize = sized
	hud.Visible = false
	local open = "Main.DailyRewards is open; inp click Main.DailyRewards.Header.Exit closes it"
	assert(screen() == `{open}; Main.HUD is hidden`, screen())
	local unmet = failure({ { type = "wait-for", path = "Main.HUD.Shop", ms = 15 } })
	assert(string.find(unmet, `Main.HUD has Visible=false. {open}; Main.HUD is hidden. Visible: `, 1, true), unmet)
	hud.Visible = true
	assert(screen() == open, screen())
	exit.Visible = false
	assert(screen() == "Main.DailyRewards.Body is open; its buttons: Main.DailyRewards.Body.Day4", screen())
	local back = gui("TextButton", gui("Frame", body, "Leave", 350, 440, 80, 40), "Btn", 350, 440, 80, 40, { Text = "Back" })
	assert(screen() == "Main.DailyRewards.Body is open; inp click Main.DailyRewards.Body.Leave.Btn closes it", screen())
	exit.Visible = true
	exit.Parent = body
	assert(screen() == "Main.DailyRewards.Body is open; inp click Main.DailyRewards.Body.Exit closes it", screen())
	back.Parent:Destroy()
	exit:Destroy()
	daily.Visible = false

	local loading = new("ScreenGui", playerGui, { Name = "Loading", DisplayOrder = 9 })
	local cover = gui("Frame", loading, "Cover", 0, -58, 1280, 720, { BackgroundTransparency = 0, Active = true })
	local gone = "Loading.Cover covers the screen; `rbx wait -p 1 'not Loading.Cover'` waits for the end of it"
	assert(screen() == gone, screen())
	local camera, uncut = services.Workspace.CurrentCamera, services.Workspace.CurrentCamera.ViewportSize
	camera.ViewportSize, cover.AbsoluteSize = Vector2.new(749, 389), Vector2.new(749, 389)
	guiService.GetInsetArea = function() return roblox.Rect.new(-47, -58, 796, 331) end
	assert(screen() == gone, `on a phone a cover ends at the cutouts: {screen()}`)
	camera.ViewportSize, cover.AbsoluteSize, guiService.GetInsetArea = uncut, uncut, nil
	gui("TextButton", cover, "Play", 600, 500, 80, 40, { Text = "Play" })
	assert(screen() == "Loading.Cover is open; its buttons: Loading.Cover.Play", screen())
	assert(api.coveredBy() == nil, "a menu with a button does not go by itself")
	cover:Destroy()
	local poster = gui("ImageLabel", loading, "Poster", 0, -58, 1280, 720, { Image = "poster" })
	gone = string.gsub(gone, "Cover", "Poster")
	assert(screen() == gone and api.coveredBy() == "Loading.Poster", screen())
	daily.Visible = true
	local leave = gui("TextButton", body, "Leave", 350, 440, 80, 40, { Text = "Back" })
	assert(screen() == gone, "a window under a loading screen is not seen: " .. screen())
	leave:Destroy()
	daily.Visible = false
	local play = gui("TextButton", loading, "Play", 600, 600, 80, 40, { Text = "Play" })
	assert(screen() == "Loading.Poster covers the screen" and api.coveredBy() == nil, "a menu with a button beside its picture does not go by itself")
	play:Destroy()
	assert(api.gui.read("Main") == "shown, behind Loading.Poster, which covers the screen", api.gui.read("Main"))
	assert(api.gui.read("Loading") == "shown" and string.find(api.gui.read("Main.HUD.Shop"), "@50,378, behind Loading.Poster", 1, true))
	loading.Name = "Effects"
	assert(screen() == nil and api.gui.read("Main") == "shown", "a picture by itself may be a vignette")
	local progress = gui("TextLabel", poster, "Progress", 600, 500, 80, 40, { Text = "30%" })
	assert(api.coveredBy() == "Effects.Poster", screen())
	local before = new("ScreenGui", playerGui, { Name = "Before", DisplayOrder = 10 })
	local icon = gui("TextButton", before, "Icon", 100, -50, 44, 44, { Text = "" })
	assert(api.coveredBy() == "Effects.Poster", "an icon in the top bar stands before a loading screen as well")
	icon.AbsolutePosition = Vector2.new(541, 299)
	assert(api.coveredBy() == nil and screen() == "Effects.Poster covers the screen", "a game drawn behind its menu does not go by itself")
	before.DisplayOrder = 8
	assert(api.coveredBy() == "Effects.Poster", "a button behind a loading screen is not seen")
	before:Destroy()
	poster.ImageTransparency = 0.8
	assert(screen() == nil, "it is fading out")
	progress:Destroy()
end

do
	local sampler
	local played, wrong = {}, {}
	local followed = "Player1"
	local readScreen, follow = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeScreen.module.luau"), {
		environment = {
			game = runtimeGame,
			workspace = services.Workspace,
			Vector2 = Vector2,
			os = virtualOs,
			task = {
				spawn = function(run)
					sampler = coroutine.create(run)
					assert(coroutine.resume(sampler))
				end,
				wait = coroutine.yield,
			},
		},
	})().create(api.gui, function()
		return function()
			return played, wrong
		end, function() end, function()
			return #played > 0
		end
	end, function()
		return followed
	end)
	local heartbeat = services.RunService.Heartbeat
	local onFrame, sampledAt
	local beat = newSignal()
	services.RunService.Heartbeat = { Connect = beat.Connect, Wait = function()
		heartbeat.Wait()
		beat:Fire()
		if onFrame then
			onFrame(virtualClock)
		end
		if sampler and coroutine.status(sampler) == "suspended" and virtualClock - (sampledAt or 0) >= 0.5 then
			sampledAt = virtualClock
			assert(coroutine.resume(sampler))
		end
	end }
	local function idle(seconds)
		local untilTime = virtualClock + seconds
		repeat services.RunService.Heartbeat:Wait() until virtualClock >= untilTime
	end
	local GREEN = roblox.Color3.new(0, 1, 0)
	local function gui(className, parent, name, x, y, width, height, props)
		local instance = new(className, parent, props)
		instance.Name = name
		instance.AbsolutePosition, instance.AbsoluteSize = at(x, y, width, height)
		return instance
	end
	local hud, main, buy, coins, timer, shop
	local function stage()
		reset()
		playerGui:FindFirstChildOfClass("ScreenGui"):Destroy()
		for _, child in localPlayer:GetChildren() do
			if child ~= playerGui then child:Destroy() end
		end
		rawget(localPlayer, "props").Attributes = { Gems = 5 }
		coins = new("IntValue", new("Folder", localPlayer, { Name = "leaderstats" }), { Name = "Coins", Value = 100 })
		main = new("ScreenGui", playerGui, { Name = "Main" })
		hud = gui("Frame", main, "HUD", 0, -58, 1280, 720)
		buy = gui("TextButton", hud, "Shop", 10, 300, 80, 40, { Text = "Shop", BackgroundTransparency = 0 })
		timer = gui("TextLabel", hud, "Timer", 600, 0, 80, 30, { Text = "0:59" })
		gui("TextLabel", hud, "Coins", 1100, 0, 80, 30, { Text = "100" })
		shop = gui("Frame", main, "Window", 340, 100, 600, 400, { BackgroundTransparency = 0, Visible = false })
		gui("TextLabel", shop, "Title", 340, 100, 600, 40, { Text = "Item Shop" })
		gui("TextButton", shop, "Close", 900, 105, 30, 30, { Text = "X" })
		gui("TextButton", shop, "Buy", 400, 300, 100, 40, { Text = "Buy" })
		onFrame = nil
	end
	local function input(...)
		assert(readScreen({ watch = {} }).ok)
		local sent = send({ ... })
		assert(sent.ok, sent.error)
		local started = virtualClock
		local result = readScreen({ settle = true, changed = true })
		return result, virtualClock - started
	end
	local function lines(result)
		return if type(result.changed) == "table" then table.concat(result.changed, "|") else result.changed
	end
	local click = { type = "click", path = "Main.HUD.Shop", step = 1 }
	local NOTHING = "nothing on screen or on the player"

	stage()
	local result, waited = input(click)
	assert(result.changed == NOTHING and result.stillMoving == nil, lines(result))
	assert(waited > 0.3 and waited < 0.4, "a dead button is given time for the server's answer")
	local HELD = 0.06
	result, waited = input({ type = "key", key = "E", down = true }, { type = "wait", ms = HELD * 1000 }, { type = "key", key = "E", down = false })
	assert(result.changed == NOTHING and waited < 0.4 - HELD, `a key counts from when it went down: {waited}`)

	-- What one press opens and the next one closes is no "nothing".
	stage()
	buy.MouseButton1Click:Connect(function()
		shop.Visible = not shop.Visible
	end)
	shop:FindFirstChild("Close").MouseButton1Click:Connect(function()
		shop.Visible = false
	end)
	local close = { type = "click", path = "Main.Window.Close", step = 2 }
	result = input(click, close)
	assert(lines(result) == "opened Main.Window and closed it again", lines(result))
	shop.Visible = true
	result = input(close, click)
	assert(lines(result) == "closed Main.Window and opened it again", lines(result))
	result = input(close)
	assert(lines(result) == "closed Main.Window", lines(result))

	-- What a gamepad selects and points at is told, also where nothing moved.
	stage()
	local function select(button)
		guiService.SelectedObject = button
		if engine.reselected then
			engine.reselected()
		end
	end
	select(buy)
	readScreen({ watch = {} })
	select(shop:FindFirstChild("Close"))
	select(shop:FindFirstChild("Buy"))
	result = readScreen({ settle = true, changed = true })
	assert(lines(result) == "selected in Main: HUD.Shop -> Window.Close -> Window.Buy", lines(result))
	assert(engine.reselected == nil and engine.recursored == nil, "the selection is followed for one input")
	services.UserInputService.PreferredInput = { Name = "Gamepad" }
	readScreen({ watch = {} })
	result = readScreen({ settle = true, changed = true })
	assert(result.changed == NOTHING .. "; selected Main.Window.Buy, as before; virtual cursor off", lines(result))
	readScreen({ watch = {} })
	for step = 1, 23 do
		select(shop:FindFirstChild(if step % 2 == 1 then "Close" else "Buy"))
	end
	result = readScreen({ settle = true, changed = true })
	local whole = "selected in Main.Window: Buy" .. string.rep(" -> Close -> Buy", 11) .. " -> Close; virtual cursor off"
	assert(lines(result) == whole, lines(result))
	readScreen({ watch = {} })
	select(nil)
	services.GamepadService.GamepadCursorEnabled = true
	engine.recursored()
	engine.lastMove = Vector2.new(50, 378)
	buy.Text = "Store"
	result = readScreen({ settle = true, changed = true })
	assert(
		lines(result)
			== "Main.HUD.Shop.Text: 'Shop' -> 'Store'|selected Main.Window.Close -> nothing; virtual cursor off -> on at 50,378 over Main.HUD.Shop",
		lines(result)
	)
	-- A mouse that takes over leaves the cursor on.
	services.UserInputService.PreferredInput = { Name = "KeyboardAndMouse" }
	readScreen({ watch = {} })
	result = readScreen({ settle = true, changed = true })
	assert(result.changed == NOTHING .. "; virtual cursor on at 50,378 over Main.HUD.Shop", lines(result))
	services.GamepadService.GamepadCursorEnabled = nil

	stage()
	local RULES = "The classic. Beat the 15:00 boss to win. Gives "
	timer.Text = RULES .. "1x rewards"
	buy.MouseButton1Click:Connect(function()
		engine.menuOpen = true
		timer.Text = RULES .. "5.6x rewards"
	end)
	result = input(click)
	assert(
		lines(result)
			== "a Roblox menu opened over the game and has the keyboard; `inp dismiss` closes it|Main.HUD.Timer.Text: '...1x rewards' -> '...5.6x rewards'",
		lines(result)
	)
	readScreen({ watch = {} })
	local closes = virtualClock + 0.6
	onFrame = function(now)
		engine.menuOpen = now < closes
	end
	result = readScreen({ settle = true, changed = true })
	assert(lines(result) == "the Roblox menu closed", lines(result))
	onFrame = nil

	stage()
	local pressed = buy.MouseButton1Click:Connect(function()
		local opened = virtualClock
		shop.Visible = true
		onFrame = function(now)
			local slid = math.min((now - opened) / 0.6, 1)
			shop.AbsolutePosition = Vector2.new(340, 900 - 800 * slid)
			if slid == 1 then
				hud:FindFirstChild("Coins").Text = "50"
				coins.Value = 50
				rawget(localPlayer, "props").Attributes = { Gems = 4, _ReniumFacing = "1,0,0" }
			end
		end
	end)
	result, waited = input(click)
	assert(shop.AbsolutePosition.Y == 100 and result.stillMoving == nil, "a window is read once it stopped sliding")
	assert(waited < 0.9, tostring(waited))
	assert(
		lines(result)
			== "Main.HUD.Coins.Text: '100' -> '50'|opened Main.Window 'Item Shop'; buttons: Close, Buy|me.leaderstats.Coins 100 -> 50|me@Gems 5 -> 4",
		lines(result)
	)
	pressed:Disconnect()
	onFrame = nil
	local close = shop:FindFirstChild("Close")
	close.MouseButton1Click:Connect(function()
		shop:Destroy()
	end)
	result = input({ type = "click", path = "StarterGui.Main.Window.Close" })
	assert(lines(result) == "closed Main.Window", lines(result))

	stage()
	buy.MouseButton1Click:Connect(function()
		played, wrong = { "Workspace.Click: 0.02, volume 0.25", "Workspace.Gone: 0.02, volume 0.5" }, { "Workspace.Gone: never loaded rbxassetid://3" }
	end)
	result = input(click)
	assert(lines(result) == "played Workspace.Click: 0.02, volume 0.25; Workspace.Gone: 0.02, volume 0.5|wrong with the sounds: Workspace.Gone: never loaded rbxassetid://3", lines(result))
	stage()
	buy.MouseButton1Click:Connect(function()
		wrong = { "Workspace.Gone: never loaded rbxassetid://4 (at 0.4 s)" }
	end)
	result = input(click)
	assert(lines(result) == "played Workspace.Click: 0.02, volume 0.25; Workspace.Gone: 0.02, volume 0.5", `a fault is told once: {lines(result)}`)
	played, wrong = {}, {}
	stage()
	local prompts = services.ProximityPromptService
	local prompt = new("ProximityPrompt", new("Part", services.Workspace, { Name = "Counter" }), { Name = "Sell", HoldDuration = 0.5, KeyboardKeyCode = { Name = "E" } })
	buy.MouseButton1Click:Connect(function()
		prompts.PromptButtonHoldBegan:Fire(prompt)
	end)
	result = input(click)
	assert(lines(result) == "Workspace.Counter.Sell was let go too early; it takes `hold E 700`", lines(result))
	buy.MouseButton1Click:Connect(function()
		prompts.PromptTriggered:Fire(prompt)
	end)
	result = input(click)
	assert(lines(result) == "triggered Workspace.Counter.Sell", lines(result))
	prompt.Parent:Destroy()
	stage()
	buy.MouseButton1Click:Connect(function()
		buy.BackgroundColor3 = GREEN
		buy.AbsoluteSize = Vector2.new(88, 44)
	end)
	result = input(click)
	assert(result.changed == "nothing but the look of Main.HUD.Shop", lines(result))
	stage()
	buy.MouseButton1Click:Connect(function()
		hud:FindFirstChild("Coins").AbsolutePosition += Vector2.new(0.3, 0)
		hud:FindFirstChild("Coins").AbsoluteSize -= Vector2.new(0.4, 0)
	end)
	result = input(click)
	assert(result.changed == NOTHING, `a place that reads the same: {lines(result)}`)
	assert(lines(input({ type = "move", path = "Main.HUD.Timer" })) == NOTHING)
	local userInput, camera = services.UserInputService, services.Workspace.CurrentCamera
	userInput.MouseBehavior, engine.turned = Enum.MouseBehavior.LockCenter, Vector2.new(0, 0)
	engine.onTurn = function()
		camera.CFrame *= CFrame.Angles(0, 0.5, 0)
	end
	assert(lines(input({ type = "move", path = "Main.HUD.Timer" })) == "only the camera turned")
	userInput.MouseBehavior, engine.onTurn = Enum.MouseBehavior.Default, nil

	idle(70)
	assert(coroutine.status(sampler) == "dead", "nothing follows the screen once no request does")
	stage()
	local shine = gui("ImageLabel", hud, "Shine", 0, 0, 40, 40, { Image = "shine" })
	local list = gui("Frame", hud, "List", 100, 100, 300, 300)
	local started = virtualClock
	onFrame = function(now)
		shine.AbsolutePosition = Vector2.new(now * 50 % 80, 0)
		timer.Text = `0:{59 - (now - started) // 2}`
		for _, row in list:GetChildren() do row:Destroy() end
		for index = 1, 3 do
			gui("TextLabel", list, "Row", 100, 100 * index, 300, 40, { Text = `Row {index}` })
		end
	end
	idle(0.1)
	result, waited = input(click)
	assert(result.changed == NOTHING, lines(result))
	assert(result.stillMoving == nil and waited < 0.8, "what moved before the click does not hold it up")
	idle(8)
	result = input(click, { type = "wait", ms = 2500 })
	assert(
		result.changed == "nothing but what changes by itself: Main.HUD.Timer.Text '0:55' -> '0:54'",
		lines(result)
	)
	assert(result.stillMoving == nil)
	onFrame = nil
	idle(70)

	stage()
	started = virtualClock
	onFrame = function(now)
		timer.Text = `Ends in {59 - (now - started + 0.8) // 1} s`
	end
	result, waited = input(click)
	assert(
		result.changed == "nothing but what changes by itself: Main.HUD.Timer.Text 'Ends in 59 s' -> 'Ends in 58 s'",
		lines(result)
	)
	assert(waited < 1.4, "a timer is told from an answer by its next tick")
	idle(70)
	stage()
	buy.MouseButton1Click:Connect(function() hud:FindFirstChild("Coins").Text = "101" end)
	result, waited = input(click)
	assert(lines(result) == "Main.HUD.Coins.Text: '100' -> '101'", lines(result))
	assert(waited > 1.15 and waited < 1.6, tostring(waited))
	idle(4)
	result, waited = input(click)
	hud:FindFirstChild("Coins").Text = "100"
	result, waited = input(click)
	assert(lines(result) == "Main.HUD.Coins.Text: '100' -> '101'" and waited < 0.5, lines(result))

	stage()
	started = virtualClock
	shop:FindFirstChild("Close").MouseButton1Click:Connect(function() shop.Visible = false end)
	onFrame = function(now)
		if now - started > 1 then
			onFrame = nil
			shop.Visible = true
		end
	end
	result = input({ type = "wait-for", path = "Main.Window", ms = 3000 }, { type = "click", path = "Main.Window.Close" })
	assert(lines(result) == "closed Main.Window", lines(result))
	idle(25)

	stage()
	local chat = gui("Frame", new("ScreenGui", playerGui, { Name = "Chat" }), "Frame", 0, 0, 400, 200)
	local bar = gui("Frame", gui("Frame", chat, "ChatBarParentFrame", 0, 160, 400, 40), "Frame", 0, 160, 400, 40, { BackgroundTransparency = 0.6 })
	buy.MouseButton1Click:Connect(function() bar.BackgroundTransparency = 1 end)
	result = input(click)
	assert(result.changed == NOTHING, lines(result))

	stage()
	local spinner = gui("ImageLabel", hud, "Spinner", 0, 0, 40, 40, { Image = "spin", Visible = false })
	buy.MouseButton1Click:Connect(function()
		spinner.Visible = true
		onFrame = function(now)
			spinner.AbsolutePosition = Vector2.new(now * 50 % 80, 0)
		end
	end)
	result, waited = input(click)
	assert(result.stillMoving[1] == "Main.HUD.Spinner" and waited > 1.4 and waited < 1.6, "the wait ends and names what moves")
	started = virtualClock
	assert(readScreen({ settle = true }).stillMoving == nil and virtualClock - started < 0.2, "and waits for it once")

	stage()
	services.ContentProvider = { GetAssetFetchStatus = function(_, id) return { Name = if id == "Broken" then "Failure" else "Loading" } end }
	local icon = gui("ImageLabel", hud, "Icon", 0, 0, 40, 40, { Image = "slow", IsLoaded = false })
	gui("ImageLabel", hud, "Bad", 0, 0, 40, 40, { Image = "Broken", IsLoaded = false })
	gui("ImageLabel", shop, "Unseen", 0, 0, 40, 40, { Image = "slow", IsLoaded = false })
	started = virtualClock
	onFrame = function(now)
		icon.IsLoaded = now - started > 0.5
	end
	assert(readScreen({ settle = true }).stillMoving == nil and icon.IsLoaded, "images on the screen are loaded first")
	onFrame = nil
	icon.IsLoaded = false
	assert(readScreen({ settle = true }).stillMoving[1] == "Main.HUD.Icon (image loading)")
	started = virtualClock
	assert(readScreen({ settle = true }).stillMoving == nil and virtualClock - started < 0.2)
	services.ContentProvider = nil

	stage()
	buy.MouseButton1Click:Connect(function()
		for index = 1, 20 do
			gui("TextButton", hud, `Item{index}`, 100, 100, 40, 40, { Text = `Item{index}` })
			gui("TextLabel", hud:FindFirstChild("Item1"), `Part{index}`, 100, 100, 40, 40, { Text = "x" })
		end
		buy.Text = "Close"
		timer.AbsolutePosition += Vector2.new(0, 50)
		timer.TextTransparency = 0.5
	end)
	result = input(click)
	assert(
		lines(result)
			== "Main.HUD.Shop.Text: 'Shop' -> 'Close'|opened 20 in Main.HUD: Item1, Item2, Item3, Item4, +16 more|Main.HUD.Timer 80x30@640,73 -> 80x30@640,123|Main.HUD.Timer.TextTransparency 0 -> 0.5",
		lines(result)
	)

	stage()
	local body = new("Model", services.Workspace, { Name = "Player1" })
	local humanoid = new("Humanoid", body, { Health = 100, MoveDirection = roblox.Vector3.zero })
	local x = 0
	function body:GetPivot()
		return roblox.CFrame.new(x, 3, 0)
	end
	rawget(localPlayer, "props").Character = body
	buy.MouseButton1Click:Connect(function()
		x += 0.5
	end)
	assert(input(click).changed == NOTHING, "standing still is not walking")
	buy.MouseButton1Click:Connect(function()
		x += 20
		humanoid.Health = 60
		followed = "Player2"
		new("Tool", body, { Name = "Sword" })
	end)
	result, waited = input(click)
	assert(lines(result) == "Character 1,3,0 -> 21,3,0|Character tool nil -> 'Sword'|Character.Humanoid.Health 100 -> 60|the camera follows 'Player1' -> 'Player2'", lines(result))
	assert(waited < 0.4)
	humanoid.MoveDirection = roblox.Vector3.new(1, 0, 0)
	onFrame = function() x += 0.3 end
	idle(4)
	onFrame, humanoid.MoveDirection = nil, roblox.Vector3.zero
	result = input(click)
	assert(string.find(lines(result), "^Character %d+,3,0 %-> %d+,3,0"), `a walk before an input is not the character's own way: {lines(result)}`)
	rawget(localPlayer, "props").Character = nil
	body:Destroy()

	stage()
	assert(api.resolveGui(playerGui, "main.WINDOW") == shop, "a path is found in any letter case")
	assert(api.resolveGui(playerGui, "Players.Player1.PlayerGui.Main.Window") == shop, "a path is taken as answers print it")
	local other = gui("Frame", main, "window", 0, 0, 10, 10)
	assert(api.resolveGui(playerGui, "Main.window") == other and api.resolveGui(playerGui, "Main.Window") == shop)
	other:Destroy()

	local overlay = new("ScreenGui", coreGui, { Name = "FoundationOverlay", Enabled = false })
	local dialog = gui("Frame", overlay, "Dialog", 400, 200, 300, 180, { BackgroundTransparency = 0 })
	gui("TextButton", dialog, "Buy", 420, 320, 100, 40, { Text = "Buy", BackgroundTransparency = 0 })
	gui("TextButton", dialog, "Close", 540, 320, 100, 40, { Text = "", BackgroundTransparency = 0 })
	buy.MouseButton1Click:Connect(function() overlay.Enabled = not overlay.Enabled end)
	result = input(click)
	assert(lines(result) == "a Roblox prompt opened over the game with Buy, Close; `inp press BUTTON` or `inp dismiss` answers it", lines(result))
	result = input(click)
	assert(lines(result) == "the Roblox prompt closed", lines(result))
	overlay:Destroy()

	stage()
	local npc = new("Humanoid", new("Model", services.Workspace, { Name = "Dummy" }), { Health = 100 })
	local fallen = new("Humanoid", new("Model", services.Workspace, { Name = "Dummy" }), { Health = 5 })
	buy.MouseButton1Click:Connect(function()
		npc.Health = 80
		fallen.Parent:Destroy()
	end)
	result = input(click)
	assert(lines(result) == "Workspace.Dummy[1] health 100 -> 80|gone from the world: Workspace.Dummy[2]", lines(result))
	stage()
	buy.MouseButton1Click:Connect(function()
		npc.Health = 0
		npc.Parent:Destroy()
	end)
	result = input(click)
	assert(lines(result) == "Workspace.Dummy health 80 -> 0", lines(result))

	idle(40)
	stage()
	assert(coroutine.status(sampler) == "dead")
	started = virtualClock
	onFrame = function(now)
		timer.Text = `0:{59 - (now - started) // 1}`
	end
	follow()
	idle(6)
	assert(string.find(input(click, { type = "wait", ms = 1000 }).changed, "by itself: Main.HUD.Timer.Text", 1, true), "a timer is known from the start of Play")
	onFrame = nil

	stage()
	hud.Visible = false
	shop.Visible = true
	local refusal = send({ click })
	assert(refusal.open == "Main.Window is open; inp click Main.Window.Close closes it; Main.HUD is hidden", tostring(refusal.open))
	assert(refusal.clickable == nil)
	shop.Visible = false
	refusal = send({ click })
	assert(refusal.ok == false and refusal.open == nil)

	stage()
	local function read(path)
		return readScreen({ read = { path } }).values[path]
	end
	assert(read("Main.HUD.Shop") == "shown 'Shop' 80x40@50,378", read("Main.HUD.Shop"))
	assert(read("Main.Window") == "hidden: it has Visible=false; 600x400@640,358", read("Main.Window"))
	assert(read("Main.Window.Buy") == "hidden: Main.Window has Visible=false; 'Buy' 100x40@450,378", read("Main.Window.Buy"))
	assert(read("PlayerGui.Main.HUD.Shop.Text") == "Shop" and read("game.Players.LocalPlayer.PlayerGui.Main.HUD.Visible") == true)
	assert(read("LocalPlayer@Gems") == 5 and read("LocalPlayer.leaderstats.Coins") == 100 and read("Main") == "shown")
	rawget(localPlayer, "props").Character = hud
	assert(read("me.Character.Shop.Text") == "Shop" and read("Players.Player1.Character@Gems") ~= nil)
	rawget(localPlayer, "props").Character = nil
	assert(read("Main.HUD.Shop.Wrong") == "missing: Path segment 'Wrong' matched nothing under Main.HUD.Shop", read("Main.HUD.Shop.Wrong"))
	local layout = new("UIListLayout", hud, { Name = "UIListLayout" })
	assert(
		read("Main.HUD.Close.Text")
			== "missing: Path segment 'Close' matched nothing under Main.HUD. Nearby: Main.HUD.Shop, Main.HUD.Timer, Main.HUD.Coins. Elsewhere: Main.Window.Close",
		read("Main.HUD.Close.Text")
	)
	assert(string.find(read("Main.HUD.List"), "Nearby: Main.HUD.UIListLayout,", 1, true), read("Main.HUD.List"))
	layout:Destroy()
	assert(read("Buy") == read("Main.Window.Buy") and read("Shop.Text") == "Shop")
	assert(read("Main.Buy") == read("Main.Window.Buy") and read("Main.Shop.Text") == "Shop", "a path may leave out the frames in between")
	assert(string.find(read("HUD.Shop"), "Path segment 'HUD' matched nothing under PlayerGui", 1, true), "a path starts at a screen")
	new("Folder", hud, { Name = "Rewards" })
	assert(string.find(read("Rewards"), "Path segment 'Rewards' matched nothing under PlayerGui", 1, true), "only what can be seen is meant")
	assert(string.find(read("Shop.IsOpen"), "Path segment 'Shop' matched nothing under PlayerGui", 1, true), read("Shop.IsOpen"))
	assert(string.find(read("PlayerGui.Buy"), "Path segment 'Buy' matched nothing under PlayerGui", 1, true), read("PlayerGui.Buy"))
	assert(readScreen({ wait = "Shop", seconds = 0 }).state == "Main.HUD.Shop is there")
	local second = gui("TextButton", shop, "Shop", 0, 0, 10, 10, { Text = "inner" })
	assert(read("Shop.Text") == "Shop", "the one on the screen is meant")
	shop.Visible = true
	assert(read("Shop.Text")["Main.Window.Shop.Text"] == "inner")
	shop.Visible = false
	second:Destroy()
	gui("TextLabel", hud, "Row", 0, 0, 10, 10, { Text = "a" })
	gui("TextLabel", hud, "Row", 0, 0, 10, 10, { Text = "b" })
	local rows = read("Main.HUD.Row.Text")
	assert(rows["Main.HUD.Row[1].Text"] == "a" and rows["Main.HUD.Row[2].Text"] == "b")
	assert(read("Main.HUD.Shop@Text") == "missing: Main.HUD.Shop has no attribute Text; read Main.HUD.Shop.Text", read("Main.HUD.Shop@Text"))
	assert(read("me@Coins") == 100 and readScreen({ wait = "me@Coins>=100", seconds = 0 }).ok, "leaderstats answer too")
	coins.Name = "💰 Coins"
	assert(
		read("me@Coins") == "missing: LocalPlayer has no attribute Coins. Nearby: LocalPlayer.leaderstats.💰 Coins, LocalPlayer@Gems",
		read("me@Coins")
	)
	local lacking = readScreen({ wait = "me@Coins>=1", seconds = 0 })
	assert(string.find(lacking.state, "has no attribute Coins. Nearby: LocalPlayer.leaderstats.💰 Coins", 1, true), lacking.state)
	assert(string.find(read("me.Coins"), "Nearby: LocalPlayer.leaderstats.💰 Coins, LocalPlayer@Gems", 1, true), read("me.Coins"))
	local asked = api.explainMissing({ asked = { { "Players.Player1", "@gem" } }, seconds = 5 }).answers[1]
	assert(string.find(asked.reason, "LocalPlayer has no attribute gem. Nearby: LocalPlayer@Gems", 1, true) and not asked.lasting)
	coins.Name = "Coins"

	for condition, met in {
		["Main.HUD.Shop"] = true,
		["Main.Window"] = false,
		["not Main.Window"] = true,
		["not Main.Nothing"] = true,
		["Main.Nothing.Text~=\"\""] = false,
		["Main.HUD.Shop.Text=Shop"] = true,
		["Main.HUD.Shop.Text ~= 'Shop'"] = false,
		["Main.HUD.Shop.Text~Sho"] = true,
		["LocalPlayer@Gems >= 5"] = true,
		["LocalPlayer@Gems<5"] = false,
		["LocalPlayer.leaderstats.Coins==100 and Main.HUD.Shop"] = true,
		["Main.HUD.Shop and Main.Window"] = false,
		["Main.Window|Main.HUD.Shop"] = true,
		["Main.HUD.Visible=true and not Main.Window.Visible"] = true,
		["Main.Window or Main.HUD.Shop"] = true,
		["Main.HUD.Shop.Text='Buy or sell' or not Main.HUD"] = false,
		["Main.Window and Main.HUD.Shop or me@Gems>4"] = true,
		["Main::Shop"] = true,
		["Main.HUD.Shop and not Main"] = false,
		["LocalPlayer@None==nil"] = true,
		["LocalPlayer@None ~= nil"] = false,
		["me@Gems ~= nil and me.leaderstats.Coins == 100"] = true,
		["Main.Nothing == nil"] = true,
		["not Main.Nothing == nil"] = false,
		["Main.Nothing ~= nil"] = false,
		["Main.HUD.Shop ~= nil"] = true,
		["Main.Window.Buy.Visible"] = false,
		["Main.HUD.Shop.Visible"] = true,
	} do
		local answer = readScreen({ wait = condition, seconds = 0.05 })
		assert(answer.met == met, `{condition}: {answer.state}`)
	end
	assert(readScreen({ wait = "LocalPlayer@Gems>9", seconds = 0 }).state == "LocalPlayer@Gems is 5")
	assert(readScreen({ wait = "LocalPlayer.leaderstats.Coins>100", seconds = 0 }).state == "LocalPlayer.leaderstats.Coins is 100")
	local lost = readScreen({ wait = "Main.HUD.Gone.Text=1", seconds = 0 }).missing
	assert(lost.parent == "Players.Player1.PlayerGui.Main.HUD" and lost.name == "Gone")
	assert(readScreen({ wait = "Main.HUD.Gone|Main.Window", seconds = 0 }).missing == nil, "another one may still come")
	assert(string.find(readScreen({ wait = "not Main.Gone", seconds = 1, first = true }).note, "'Gone' matched nothing", 1, true))
	for _, home in {
		"StarterGui", "StarterPlayer", "StarterPack", "ReplicatedStorage", "ReplicatedFirst", "ServerScriptService",
		"ServerStorage",
	} do
		services[home] = new(home, nil)
	end
	new("ModuleScript", new("Folder", services.ReplicatedStorage), { Name = "Round", Source = "return { over = false }" })
	new("ModuleScript", services.ReplicatedStorage, { Name = "Trade", Source = "return { over = false }" })
	new("ScreenGui", services.StarterGui, { Name = "Trade" })
	for path, module in
		{ ["Round.over"] = "true", ["Round.Window"] = "false", Round = "false", ["Trade.over"] = "true", ["Arena.over"] = "none" }
	do
		started = virtualClock
		local answer = readScreen({ wait = path, seconds = 5, first = true })
		local name, member = answer.unrooted.name, answer.unrooted.member
		assert(name == string.split(path, ".")[1] and member == string.split(path, ".")[2], path)
		local found = api.findModules({ name = name, member = member })
		assert((if #found.paths == 0 then "none" else tostring(found.spelled)) == module, path)
		assert(found.gui == (name == "Trade") and #found.names == (if module == "none" then 2 else 0), path)
		assert(virtualClock == started, "a name that is no GUI is told at once")
		assert(readScreen({ wait = path, seconds = 0.1 }).unrooted == nil, "and waited for when asked again")
	end
	local tally = new("ModuleScript", services.Workspace, { Name = "Tally", Source = "return { count = 0 }" })
	assert(api.findModules({ name = "Tally", member = "count" }).anywhere)
	assert(api.findModules({ name = "Tally", member = "cuont" }).anywhere == false, "nothing in the place has this member")
	tally:Destroy()
	gui("TextButton", hud, "Terms", 0, 0, 10, 10, { Text = "Terms and Conditions" })
	assert(readScreen({ wait = "Main::Terms and Conditions", seconds = 0 }).met, "a label may hold the word and")
	local gone = virtualClock + 0.2
	shop.Visible = true
	onFrame = function(now)
		shop.Visible = now < gone
	end
	local sent = send({ { type = "wait-for", path = "not Main.Window", ms = 1000, step = 1 } })
	assert(sent.ok and sent.matches == nil and not shop.Visible)
	assert(string.find(send({ { type = "wait-for", path = "not Main.Gone", ms = 1000, step = 1 } }).matches[1].note, "was not there before", 1, true))
	local late = failure({ { type = "wait-for", path = "Main.HUD.Shop.Text=Sold", ms = 50 } })
	assert(string.find(late, "waiting for Main.HUD.Shop.Text=Sold: Main.HUD.Shop.Text is 'Shop'", 1, true), late)
	services.RunService.Heartbeat = heartbeat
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
	assert(stats.baseline.p50Ms == 16 and stats.steady.maxMs == 18 and stats.held.drawn == 15)
	assert(stats.action.p95Ms == 90 and stats.action.samples == 2 and stats.action.fps < stats.steady.fps)
end

do
	reset()
	local levels = { { Value = 0 }, { Value = 1 }, { Value = 2 } }
	local rendering = { EditQualityLevel = levels[1], QualityLevel = levels[2] }
	local RenderQuality = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRenderQuality.module.luau"), { environment = { task = { spawn = function(run) coroutine.wrap(run)() end, wait = coroutine.yield } } })()
	local graphics = RenderQuality.create(function() return rendering end, function() return { SavedQualityLevel = levels[1] } end, levels, nil, { read = function() return nil end, write = function() end, inTest = function() return false end })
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
	local forgets = nil
	virtualTask.delay = function(_, call) forgets = call end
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
	assert(not original.Visible and not source.Enabled)
	assert(prepared.assets.loaded == 1 and prepared.assets.pending == 1 and prepared.assets.failed == 1 and prepared.assets.warning)
	assert(prepared.crop.x == 120 and prepared.crop.y == 153)
	assert(cloned.Parent == coreGui and api.previewOf(prepared.token) == cloned, "the picture finds its preview")
	assert(api.captureGui({ remove = prepared.token }).ok and cloned.Parent == nil and api.previewOf(prepared.token) == nil)
	assert(not api.captureGui({ preview = "Menu", overrides = { "Missing.Visible=false" } }).ok and cloned.Destroyed)
	local set = { "Enabled=false", "StarterGui.Menu.DisplayOrder=7", "StarterGui.Menu.Panel.Visible=true", "Menu.Name=Shop", "Panel.Ok.Image=a.b=c" }
	prepared = api.captureGui({ preview = "Menu", overrides = set, waitAssets = 0 })
	assert(prepared.ok, prepared.error)
	assert(cloned.Enabled == false and cloned.DisplayOrder == 7 and cloned.Name == "Shop")
	local panel = cloned:GetChildren()[1]
	assert(panel.Visible and panel:GetChildren()[1].Image == "a.b=c" and not source.Enabled)
	assert(api.captureGui({ remove = prepared.token }).ok)
	prepared = api.captureGui({ preview = "Menu" })
	assert(prepared.ok and prepared.opened[1] == "Panel.Visible=true" and cloned:GetChildren()[1].Visible, "the only closed window is opened")
	assert(prepared.assets.pending == 1, "its pictures were waited for")
	forgets()
	assert(api.previewOf(prepared.token) == nil and cloned.Destroyed, "a preview nobody takes away goes by itself")
	local clone = source.Clone
	source.Clone = function()
		new("Frame", clone(), { Name = "Help", Visible = false })
		return cloned
	end
	local several = api.captureGui({ preview = "Menu" })
	assert(not several.ok and string.find(several.error, "closed: Panel, Help%. .*%-%-preview Menu%.Panel`") and cloned.Destroyed, several.error)
	source.Clone = clone
	prepared = api.captureGui({ preview = "StarterGui.Menu.Panel", overrides = { "Panel.Ok.Visible=false" } })
	assert(prepared.ok and prepared.opened[1] == "Panel.Visible=true" and #prepared.opened == 1, "a named window is opened")
	assert(api.captureGui({ remove = prepared.token }).ok)
	local closed = api.captureGui({ crop = "Menu.Panel" })
	assert(not closed.ok and string.find(closed.error, "^Menu.Panel is not visible: it has Visible=false. `rbx sc %-%-preview Menu.Panel` opens it"), closed.error)
	local missing = api.captureGui({ preview = "StarterGui.Quests.Panel" })
	assert(not missing.ok and string.find(missing.error, "then `rbx sc -p 1 --preview StarterGui.Quests.Panel`", 1, true), missing.error)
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
-- One that stays open after the press goes back to where it stood.
do
	reset()
	local layer = new("ScreenGui", coreGui, { Name = "AvatarEditorPrompts", DisplayOrder = -1 })
	local position, size = at(460, 360, 170, 48)
	local button, presses = new("TextButton", layer, { Name = "Retry", ContentText = "Retry", AbsolutePosition = position, AbsoluteSize = size }), {}
	button.Activated:Connect(function()
		table.insert(presses, layer.Parent.Name)
	end)
	message = failure({ { type = "press", label = "Retry" } })
	assert(string.find(message, "the prompt stayed open after the click", 1, true), message)
	assert(table.concat(presses, " ") == playerGui.Name and layer.Parent == coreGui and layer.DisplayOrder == -1, "where it stands afterwards")
end
reset()
engine.published = true
local closing = worded("PurchasePromptApp", { "", "OK" }, nil)
result = send({ { type = "dismiss", x = 640, y = 300 } })
assert(#closing == 0 and result.coreGui.hidden ~= nil, "dismiss presses no OK that may buy; it hides the prompt")
-- A dismissal presses the button that declines, tells it, and hides only what
-- no button closes.
do
	local function prompt(buttons)
		reset()
		local layer = new("ScreenGui", coreGui, { Name = "AskPrompt" })
		local position, size = at(440, 200, 400, 220)
		local frame = new("Frame", layer, { Name = "Alert", Active = true, AbsolutePosition = position, AbsoluteSize = size })
		local made = {}
		for index, button in buttons do
			position, size = at(460 + (index - 1) * 90, 360, 80, 48)
			made[index] = new(button.class or "TextButton", frame, { Name = `Button{index}`, ContentText = button.text, AbsolutePosition = position, AbsoluteSize = size })
			for name, value in button.props or {} do made[index][name] = value end
			if button.press then made[index].Activated:Connect(function() button.press(layer) end) end
		end
		return layer, made
	end
	local function dismissed()
		local started = virtualClock
		local answer = send({ { type = "dismiss", x = 640, y = 300 } })
		assert(answer.ok, answer.error)
		return answer.coreGui, virtualClock - started
	end
	local taken = {}
	local function goes(name) return function(layer) table.insert(taken, name); layer:Destroy() end end
	prompt({
		{ text = "Cancel", class = "TextLabel" }, { text = "No", props = { Visible = false } }, { text = "Later", press = goes("first") }, { text = "Later", press = goes("second") },
	})
	local told = dismissed()
	assert(#told.pressed == 1 and told.pressed[1].button == "CoreGui.AskPrompt.Alert.Button3" and told.pressed[1].label == "Later", "which button it pressed")
	assert(table.concat(taken, " ") == "first" and told.hidden == nil and told.pressError == nil, "and that alone")

	local layer = prompt({ { text = "No" } })
	told = dismissed()
	assert(told.pressed == nil and told.pressError == "CoreGui.AskPrompt.Alert.Button1: the prompt stayed open after the click", told.pressError)
	assert(told.hidden[1] == "CoreGui.AskPrompt" and not layer.Enabled and layer.Parent == coreGui, "a prompt that stays open is hidden")
	prompt({ { text = "No", props = { Interactable = false } } })
	local _, took = dismissed()
	assert(took < 1, `no answer is waited for when nothing was clicked: {took} s`)

	layer = prompt({ { text = "No", press = function(gone) gone.Parent = nil end } })
	told = dismissed()
	assert(#told.pressed == 1 and layer.Parent == nil, "a prompt that took itself out stays out")

	layer = prompt({ { text = "No", press = function() api.requestCancellation() end } })
	assert(not pcall(send, { { type = "dismiss", x = 640, y = 300 } }) and layer.Enabled and layer.Parent == coreGui, "a request that ends meanwhile hides nothing")

	reset()
	local box = new("TextBox", new("ScreenGui", coreGui, { Name = "ExperienceChat" }), { Name = "ChatBox" })
	engine.focusedTextBox = box
	told = dismissed()
	assert(told.focusReleased == "CoreGui.ExperienceChat.ChatBox" and engine.focusedTextBox == nil, "the chat gives the keyboard back")
	assert(told.holdsKeyboard == false and told.menuOpen == nil, "and nothing of Roblox has it")

	reset()
	local shared = new("ScreenGui", coreGui, { Name = "RobloxGui" })
	local position, size = at(440, 200, 400, 220)
	local list = new("Frame", shared, { Name = "List", Active = true, AbsolutePosition = position, AbsoluteSize = size })
	local bar = new("Frame", shared, { Name = "Bar", Active = true })
	new("TextButton", list, { Name = "Open", ContentText = "Open", AbsolutePosition = position, AbsoluteSize = size })
	message = failure({ { type = "press", label = "Open" } })
	assert(string.find(message, "CoreGui.RobloxGui.List.Open shares its ScreenGui with other Roblox UI and cannot be pressed; dismiss hides it", 1, true), message)
	told = dismissed()
	assert(told.hidden[1] == "CoreGui.RobloxGui.List" and not list.Visible and bar.Visible and shared.Enabled, "only the one of them")
end
-- Where no click arrives although all there is hidden, it is shown again.
do
	reset()
	local bar = new("Frame", new("ScreenGui", coreGui, { Name = "Reserved" }), { Name = "Bar", Active = true })
	bar.AbsolutePosition, bar.AbsoluteSize = at(0, 0, 400, 200)
	local menu = new("ImageLabel", bar, { Name = "Menu" })
	menu.AbsolutePosition, menu.AbsoluteSize = at(0, 0, 90, 190)
	local sends, hides = virtualInput.SendMousePosition, 0
	virtualInput.SendMousePosition = function()
		hides += if bar.Visible and menu.Visible then 0 else 1
		error("VirtualInput::SendMousePosition: position (20.0, 70.0) hits CoreGUI.")
	end
	message = failure({ { type = "button", x = 20, y = INSET.Y + 20, down = true } })
	virtualInput.SendMousePosition = sends
	assert(string.find(message, "The engine keeps this point", 1, true), message)
	assert(hides == 2 and bar.Visible and menu.Visible, "what was hidden for it")
end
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
	engine.menuOpen = true
	result = daemon({ { type = "click", path = "Hud.Backdrop" } })
	assert(not result.ok and result.clickable == nil and string.find(result.error, "Hud.Backdrop is covered by the Roblox menu; `inp dismiss` closes it", 1, true), result.error)
	result = daemon({ { type = "dismiss" }, (press("E")) })
	assert(result.ok and not engine.menuOpen and played() == "Escape down,Escape up", result.error or played())
	assert(result.keysObserved.E and table.concat(result.heldKeys, ",") == "E", "a key after the dismissed menu reaches the game")
	daemon({ { type = "release" } })
	local e, eUp = press("E")
	send({ e })
	engine.menuOpen = true
	result = daemon({ eUp })
	assert(result.ok and result.heldKeys == nil and played() == "E up", "a key held since before the menu is let go of under it")
end
do
	reset()
	local chat = new("TextBox", new("ScreenGui", coreGui, { Name = "ExperienceChat" }), { Name = "Box", Text = "" })
	chat:CaptureFocus()
	result = daemon({ { type = "text", text = "hello", step = 1 }, { type = "key", key = "W", down = true, step = 2 } })
	assert(chat.Text == "hello" and result.failedStep == 2 and string.find(result.error, "CoreGui.ExperienceChat.Box has the keyboard focus", 1, true), result.error)
	result = daemon({ { type = "text", text = " team" }, press("Return") })
	assert(result.ok and chat.Text == "hello team" and chat.Submitted and engine.focusedTextBox == nil, result.error)
	assert(result.coreGui.submitted == "CoreGui.ExperienceChat.Box" and result.heldKeys == nil and delivered() == "" and played() == "")
	local slash, slashUp = press("Slash")
	send({ slash })
	chat:CaptureFocus()
	result = daemon({ slashUp, { type = "text", text = "!" } })
	assert(result.ok and result.heldKeys == nil and engine.focusedTextBox == chat and chat.Text == "hello team!", result.error)
	assert(delivered() == "Slash down" and played() == "", "the chat keeps the keyboard")
	chat:ReleaseFocus()
	assert(delivered() == "Slash down,Slash up", "the key that opened the chat goes up once the chat gives the keyboard back")
end
do
	reset()
	local typed = function(text)
		return { type = "text", text = text }
	end
	local box = new("TextBox", playerGui:FindFirstChildOfClass("ScreenGui"), { Name = "Name", Text = "" })
	box:CaptureFocus()
	result = send(chain({ typed("Sir "), typed("Lancelot") }, { press("Return") }))
	assert(result.ok and result.textObserved and box.Text == "Sir Lancelot", `each text is in the box before what follows it: {box.Text}`)
	engine.dropTextSends = 1
	assert(send({ typed("!") }).textObserved and box.Text == "Sir Lancelot!", "a text the engine dropped is sent again")
	engine.dropTextSends = 2
	assert(send({ typed("!") }).textObserved == false)
	engine.focusedTextBox = nil
	result = send({ typed("lost") })
	assert(not result.ok and string.find(result.error, "No text box has the focus", 1, true), "text with no box to take it fails")
	table.insert(engine.nextFrame, function()
		box:CaptureFocus()
	end)
	assert(send({ typed("?") }).ok and box.Text == "Sir Lancelot!?", "a box that the game focuses a frame later takes it")
	local function press(x, down)
		return send({ { type = "button", button = "left", x = x, y = 80, down = down } })
	end
	result = press(1300, true)
	assert(not result.ok and string.find(result.error, "1300,80 is outside the screen, which is 1280x720", 1, true), result.error)
	local camera, uncut = services.Workspace.CurrentCamera, services.Workspace.CurrentCamera.ViewportSize
	camera.ViewportSize = Vector2.new(749, 389)
	guiService.GetInsetArea = function() return roblox.Rect.new(-47, -58, 796, 331) end
	assert(press(840, true).ok and press(840, false).ok, "a phone's screen reaches past its cutouts")
	result = press(850, true)
	assert(not result.ok and string.find(result.error, "which is 843x389", 1, true), result.error)
	camera.ViewportSize, guiService.GetInsetArea = uncut, nil
end
do
	reset()
	local position, size = at(500, 300, 200, 100)
	local button = new("TextButton", playerGui:FindFirstChildOfClass("ScreenGui"), { Name = "Fire", AbsolutePosition = position, AbsoluteSize = size, ZIndex = 2 })
	new("Frame", playerGui:FindFirstChildOfClass("ScreenGui"), { Name = "Thumbstick", AbsolutePosition = position, AbsoluteSize = size, ZIndex = 3 })
	result = send({ { type = "button", button = "left", x = 600, y = 400, down = true }, { type = "button", button = "left", down = false } })
	assert(result.ok and result.hits[1].path == "Hud.Fire", `the button that takes the press is named, not the frame over it: {result.hits[1].path}`)
end
do
	reset()
	local nick = new("TextBox", new("ScreenGui", playerGui, { Name = "Form" }), { Name = "Nick", Text = "" })
	nick:CaptureFocus()
	result = daemon({ press("W") })
	assert(result.ok and string.find(result.keyboardIn, "Form.Nick has the keyboard focus", 1, true), "a key that the game does not get is told")
	nick:ReleaseFocus()
	result = daemon({ press("W") })
	assert(result.ok and result.keyboardIn == nil, result.keyboardIn)
	nick.Parent:Destroy()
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

for _, slow in { false, true } do
	hotbar()
	engine.slowOverlays = slow
	result = daemon(clickPoint(100, 100))
	assert(result.ok and played() == "" and delivered() == GAME_CLICK, "a click under the chat reaches the game: " .. delivered())
	assert(result.throughSystemUi == nil, "and names no other Roblox UI as hidden")
	assert(engine.overlays.Backpack.Visible and engine.overlays.Chat.Visible, "and Roblox UI is back")
end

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

-- Roblox UI over a point: the overlays go first, then what stands there, one by
-- one, and all of it is back after the batch.
do
	local function stands(name, x, y, width, height)
		local position, size = at(x, y - INSET.Y, width, height)
		return new("Frame", new("ScreenGui", coreGui, { Name = name }), { Name = "Bar", Active = true, AbsolutePosition = position, AbsoluteSize = size })
	end
	hotbar()
	local stays = stands("TopBarApp", 860, 280, 80, 40)
	local read, set, wrong = starterGui.GetCoreGuiEnabled, starterGui.SetCoreGuiEnabled, nil
	starterGui.GetCoreGuiEnabled = function(self, kind)
		if kind.Name == "Captures" then error("not for this one") end
		return read(self, kind)
	end
	starterGui.SetCoreGuiEnabled = function(self, kind, enabled)
		if type(enabled) ~= "boolean" then wrong = `{kind.Name} {enabled}` end
		return set(self, kind, enabled)
	end
	result = daemon(chain(clickPoint(100, 100), clickPoint(900, 300, true)))
	starterGui.GetCoreGuiEnabled, starterGui.SetCoreGuiEnabled = read, set
	assert(result.ok and delivered() == `{GAME_CLICK},{GAME_CLICK}`, result.error or delivered())
	assert(engine.overlays.Backpack.Visible and engine.overlays.Chat.Visible and stays.Visible, "all of it is back after two such points")
	assert(wrong == nil, `what could not be read is set: {wrong}`)
	local through = result.throughSystemUi[1]
	assert(through.hid == "CoreGui.TopBarApp.Bar" and through.x == 900 and through.y == 300, "and the answer says what was in the way")

	hotbar()
	result = daemon(chain(clickPoint(100, 100), { press("W") }, clickPoint(100, 100)))
	assert(result.ok and result.throughSystemUi == nil, "a key brings the overlays back, and the next point under them still works")

	reset()
	local top = stands("TopBarApp", 0, 10, 60, 40)
	stands("Below", 0, 68, 60, 40)
	result = daemon(clickPoint(30, 30))
	assert(result.ok and result.throughSystemUi[1].hid == "CoreGui.TopBarApp.Bar" and top.Visible, result.error or "what stands at a point in the top bar, not what stands below it")

	-- One that cannot be hidden is passed over, one that goes by itself meanwhile
	-- is not brought back, and a click waits for the frame after each.
	reset()
	stands("Last", 880, 280, 40, 40)
	local leaves = stands("Leaves", 880, 280, 40, 40)
	local first = stands("First", 880, 280, 40, 40)
	local held = stands("Held", 880, 280, 40, 40)
	held.Active = false
	rawget(held, "props").Kept = true
	for index, name in { "Held", "First", "Leaves", "Last" } do
		coreGui:FindFirstChild(name).DisplayOrder = 10 - index
	end
	local wait, sends = virtualTask.wait, virtualInput.SendMousePosition
	local lastRefused, firstAfter
	virtualTask.wait = function(seconds)
		if not first.Visible then leaves.Visible = false end
		return wait(seconds)
	end
	virtualInput.SendMousePosition = function(self, position)
		if first.Visible then lastRefused = virtualClock else firstAfter = firstAfter or virtualClock end
		return sends(self, position)
	end
	result = daemon({ { type = "move", x = 900, y = 300 } })
	virtualTask.wait, virtualInput.SendMousePosition = wait, sends
	assert(result.ok and result.throughSystemUi[1].hid == "CoreGui.Last.Bar", result.error or "the one whose going let it through is named")
	assert(firstAfter > lastRefused, "the engine sees it gone a frame later")
	assert(first.Visible and not leaves.Visible, "what went by itself stays away")
end

local workspace = services.Workspace
local camera, userInput = workspace.CurrentCamera, services.UserInputService
local workspace = services.Workspace
local camera, userInput = workspace.CurrentCamera, services.UserInputService
local scene
camera.CFrame = CFrame.fromMatrix(Vector3.new(0, 0, 0), Vector3.new(1, 0, 0), Vector3.new(0, -1, 0), Vector3.new(0, 0, -1))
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
			local tool = localPlayer.Character and localPlayer.Character:FindFirstChildOfClass("Tool")
			return if away <= found.MaxActivationDistance and tool == nil then found else nil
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
		if not event.button then
			scene.moved = event.position
		else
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
	-- A press alone gives no gui its enter or leave event.
	local over = if scene.moved then guiUnder(scene.moved) else nil
	if over ~= scene.entered then
		if scene.entered then
			scene.entered.MouseLeave:Fire()
		end
		scene.entered = over
		if over then
			over.MouseEnter:Fire()
		end
	end
end
local sendMousePosition, sendMouseButton = virtualInput.SendMousePosition, virtualInput.SendMouseButton
function virtualInput:SendMousePosition(position)
	sendMousePosition(self, position)
	table.insert(scene.queue, { position = position })
end
function virtualInput:SendMouseButton(position, button, down)
	scene.blind = scene.blind or (scene.mouse - position).Magnitude >= 2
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
	local action = { type = kind, path = path, holdMs = 30, step = 3 }
	for key, value in props or {} do
		action[key] = value
	end
	return action
end
local function clickPath(path, props)
	return onPath("click", path, props)
end
local function rightPath(path)
	return onPath("right-click", path, { button = "right" })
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
	elapsed, result = seconds({ clickPath("Workspace.Crate"), rightPath("Workspace.Crate") })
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
	result = send({ onPath("drag", "Workspace.Knob", { toPath = "Workspace.Slot", ms = 200 }), { type = "wait", ms = 200 } })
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
detector(part("Crate", workspace, 640, 360, 45, 60))
localPlayer.Character = character("Me", 640, 90)
new("Tool", localPlayer.Character, { Name = "Sword" })
result = send({ clickPath("Workspace.Crate") })
assert(result.verifiedClicks == 0 and took() == "" and string.find(result.hits[1].note, "while the player holds Sword", 1, true), result.hits[1].note)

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
camera.CameraType, camera.Focus = Enum.CameraType.Scriptable, CFrame.new()
userInput.MouseBehavior = Enum.MouseBehavior.LockCenter
scene.mouse = Vector2.new(640, 360)
local moveMouse = virtualInput.SendMousePosition
virtualInput.SendMousePosition = sendMousePosition
elapsed = seconds(clickPoint(300, 300, true))
assert(elapsed < 0.3, `a locked mouse goes nowhere, so nothing waits for it: {elapsed} s`)
engine.turned, engine.lastMove = Vector2.new(0, 0), Vector2.new(640, 360)
result = send({ { type = "move", x = 700, y = 300 }, { type = "move", x = 700, y = 300 } })
assert(result.ok and engine.turned == Vector2.new(120, -120), `each move turns the camera by the way from where the game holds the mouse: {engine.turned}`)
engine.turned = Vector2.new(0, 0)
result = send({ { type = "drag", x = 300, y = 300, toX = 500, toY = 340, button = "right", ms = 100 } })
assert(result.ok and (engine.turned - Vector2.new(200, 40)).Magnitude < 0.01, `a drag turns it by its own way: {engine.turned}`)

do
	-- In a view the user has left, each frame reads the behavior and drops what
	-- LockCenter would turn; then the game's camera script asks for it again.
	-- The view of a test's player keeps counting as focused, so it turns there.
	local frames, heartbeat, sendDelta = services.RunService.RenderStepped, services.RunService.Heartbeat, virtualInput.SendMouseDelta
	-- Roblox's camera remembers what it finds as the game's own behavior.
	local holds, steps, focused, locked, sent, remembered = {}, {}, false, false, nil, nil
	local function frame()
		locked = focused or userInput.MouseBehavior == Enum.MouseBehavior.LockCurrentPosition
		if locked and sent then
			mouseMoves(sent)
		end
		sent = nil
		for _, step in steps do
			step()
		end
		if userInput.MouseBehavior ~= Enum.MouseBehavior.LockCenter then
			remembered = userInput.MouseBehavior
		end
		userInput.MouseBehavior = Enum.MouseBehavior.LockCenter
	end
	services.RunService.BindToRenderStep = function(_, name, _, step)
		steps[name] = step
	end
	services.RunService.UnbindFromRenderStep = function(_, name)
		steps[name] = nil
	end
	local function beat()
		for callback in holds do
			callback()
		end
	end
	services.RunService.RenderStepped = { Wait = function()
		beat()
		frame()
	end }
	services.RunService.Heartbeat = {
		Connect = function(_, callback)
			holds[callback] = true
			return { Disconnect = function() holds[callback] = nil end }
		end,
		Wait = function()
			heartbeat.Wait()
			frame()
			beat()
		end,
	}
	virtualInput.SendMouseDelta = function(_, way)
		assert(locked, "VirtualInput::SendMouseDelta: cursor is not locked.")
		sent = (sent or Vector2.new(0, 0)) + way
	end
	engine.lastMove = Vector2.new(20, 20)
	for _, view in { "a game the user has left", "a player's window the user has left" } do
		focused, mouse.UserInputState, engine.turned = view ~= "a game the user has left", Enum.UserInputState.End, Vector2.new(0, 0)
		frame()
		result = send({ { type = "move", x = 700, y = 300 } })
		frame()
		assert(result.ok and engine.turned == Vector2.new(60, -60) and result.hits == nil, `the first move in {view} turns as before: {engine.turned}`)
		assert(next(holds) == nil and next(steps) == nil and userInput.MouseBehavior == Enum.MouseBehavior.LockCenter, "and the game gets its mouse back")
		assert(remembered == nil, `which never sees another behavior than its own: {remembered}`)
		result = send({ { type = "move", x = 700, y = 300 }, { type = "move", x = 700, y = 300 } })
		frame()
		assert(result.ok and engine.turned == Vector2.new(180, -180), `and so does each after it: {engine.turned}`)
		mouse.UserInputState, engine.turned = Enum.UserInputState.End, Vector2.new(0, 0)
		result = send({ { type = "drag", x = 300, y = 300, toX = 500, toY = 340, button = "right", ms = 100 } })
		frame()
		assert(result.ok and (engine.turned - Vector2.new(200, 40)).Magnitude < 0.01, `by a drag too: {engine.turned}`)
	end
	focused, engine.turned = false, Vector2.new(0, 0)
	frame()
	local menu = new("ScreenGui", playerGui, { Name = "Menu" })
	local close = new("TextButton", menu, { Name = "Close", Modal = true, AbsolutePosition = Vector2.new(900, 9000), AbsoluteSize = Vector2.new(20, 20) })
	result = send({ { type = "move", x = 700, y = 300 } })
	assert(result.ok and engine.turned == Vector2.new(60, -60) and result.hits == nil, "a menu that waits off the screen frees no mouse")
	engine.turned, close.AbsolutePosition = Vector2.new(0, 0), Vector2.new(900, 600)
	result = send({ { type = "move", x = 710, y = 300 } })
	assert(result.ok and engine.turned == Vector2.new(0, 0) and string.find(result.hits[1].note, "the camera did not turn", 1, true), "a menu of the game keeps the mouse free, and the move says so")
	result = send(clickPoint(720, 300))
	assert(result.ok and result.hits[1].note == nil, "a click there needs no camera")
	menu:Destroy()
	services.RunService.RenderStepped, services.RunService.Heartbeat, virtualInput.SendMouseDelta = frames, heartbeat, sendDelta
end
userInput.MouseBehavior, virtualInput.SendMousePosition = Enum.MouseBehavior.Default, moveMouse
part("Behind", workspace, 300, 300, -50, 60)
part("Aside", workspace, -200, 300, 50, 60)
part("Glow", workspace, 300, 300, 50, 60, { CanQuery = false })
for _, name in { "Behind", "Aside" } do
	message = failure({ clickPath("Workspace." .. name) })
	assert(message == `Workspace.{name} is not on screen; the game holds the camera, so look at it or go there first (look Workspace.{name}, rbx go)`, message)
end
local facing, behind = camera.CFrame, workspace:FindFirstChild("Behind")
camera.CameraType = Enum.CameraType.Custom
services.RunService.RenderStepped = { Wait = function()
	if camera.CFrame ~= facing then
		behind.Position, behind.CFrame = Vector3.new(500, 300, 50), CFrame.new(500, 300, 50)
	end
end }
result = send({ clickPath("Workspace.Behind") })
assert(result.ok and result.hits[1].path == "Workspace.Behind", result.error or `the camera turns to what is clicked behind it: {result.hits[1].path}`)
do
	local runs, bound, frames = services.RunService, {}, 0
	local binds, unbinds, heartbeat = runs.BindToRenderStep, runs.UnbindFromRenderStep, runs.Heartbeat
	runs.BindToRenderStep = function(_, name) bound[name] = true end
	runs.UnbindFromRenderStep = function(_, name) bound[name] = nil end
	runs.PreSimulation = newSignal()
	runs.Heartbeat = { Connect = runs.PreSimulation.Connect, Wait = function()
		frames += 1
		if frames == 2 then
			assert(next(bound), "a look turns the view frame by frame")
			api.requestCancellation()
		end
		heartbeat.Wait()
	end }
	local message = failure({ onPath("look", "Workspace.Aside") })
	assert(string.find(message, "cancelled", 1, true) and next(bound) == nil, `a cancelled look turns the view no further: {message}, {next(bound)}`)
	runs.BindToRenderStep, runs.UnbindFromRenderStep, runs.Heartbeat, runs.PreSimulation = binds, unbinds, heartbeat, nil
end
userInput.MouseBehavior = Enum.MouseBehavior.LockCenter
services.RunService.RenderStepped = { Wait = function()
	if camera.CFrame ~= facing then
		behind.Position, behind.CFrame = Vector3.new(640, 360, 50), CFrame.new(640, 360, 50)
	end
end }
for named, click in { path = { clickPath("Workspace.Behind") }, point = clickPoint(500, 300, true) } do
	camera.CFrame, behind.Position, behind.CFrame = facing, Vector3.new(500, 300, 50), CFrame.new(500, 300, 50)
	result = send(click)
	local hit = result.hits and result.hits[1]
	assert(result.ok and #result.hits == 1 and hit.path == "Workspace.Behind" and hit.x == 640 and hit.y == 360, result.error or `a held mouse clicks what a {named} names once the camera has turned to it: {hit.path} at {hit.x},{hit.y}`)
end
services.GuiService.GetInsetArea = function(_, insets)
	return if insets == Enum.ScreenInsets.None then roblox.Rect.new(-62, -58, 1280, 662) else roblox.Rect.new(0, -58, 1280, 662)
end
camera.CFrame = facing
result = send(clickPoint(562, 300, true))
assert(result.ok and result.hits[1].x == 702 and result.hits[1].y == 360, `a phone's middle lies behind its cutout: {result.error or result.hits[1].x}`)
services.GuiService.GetInsetArea = nil
local hud = new("ScreenGui", playerGui, { Name = "HUD" })
new("TextButton", hud, { Name = "Fire", AbsolutePosition = Vector2.new(20, 20), AbsoluteSize = Vector2.new(80, 40) })
engine.delivered = {}
result = send({ clickPath("HUD.Fire") })
assert(not result.ok and string.find(result.error, "The game holds the mouse in the middle of the view", 1, true) and result.clickable == nil and delivered() == "", `nobody clicks a button there: {result.error}, {delivered()}`)
hud:Destroy()
userInput.MouseBehavior = Enum.MouseBehavior.Default
camera.CameraType, camera.CFrame = Enum.CameraType.Scriptable, facing
behind.Position, behind.CFrame = Vector3.new(300, 300, -50), CFrame.new(300, 300, -50)
message = failure({ clickPath("Workspace.Glow") })
assert(string.find(message, "The mouse passes through Workspace.Glow: ", 1, true), message)
result = send({ clickPath("Workspace.Behind", { optional = true }), clickPath("Workspace.Gone", { optional = true }) })
assert(table.concat(result.skipped, ",") == "Workspace.Behind,Workspace.Gone", "click-if-visible skips what is not in view")

local buttonPosition, buttonSize = at(200, 142, 200, 200)
new("TextButton", new("ScreenGui", playerGui, { Name = "Shop" }), { Name = "Buy", AbsolutePosition = buttonPosition, AbsoluteSize = buttonSize })
message = failure({ clickPath("Workspace.Wall") })
assert(message == "Workspace.Wall is covered by Shop.Buy", message)
send({ { type = "move", x = 5, y = 5 }, { type = "wait", ms = 100 } })
engine.pointerFrames, engine.delivered = {}, {}
scene.inputEvery, scene.blind = 9, false
local move, down, _, up = table.unpack(clickPoint(300, 300, true))
result = send({ move, down, up, down, up })
assert(result.hits[1].path == "Shop.Buy" and not scene.blind, "a click on a GUI by point waits until the game has the pointer there")
assert(delivered() == GAME_CLICK .. ",MouseButton1 down,MouseButton1 up", "and moves it once: " .. delivered())
assert(engine.pointerFrames[5] > engine.pointerFrames[4], "a press that waited keeps its release a frame away")

local events
local function element(className, parent, name, x, y, width, height, props)
	local made = new(className, parent, props)
	made.Name = name
	made.AbsolutePosition, made.AbsoluteSize = at(x, y, width, height)
	for _, event in if made:IsA("GuiButton") then { "MouseEnter", "MouseLeave", "Activated" } else {} do
		made[event]:Connect(function()
			table.insert(events, `{name} {event}`)
		end)
	end
	return made
end
local function guiStage(inputEvery)
	stage(inputEvery)
	events = {}
end

for _, inputEvery in { 1, 2, 9 } do
	guiStage(inputEvery)
	local shop = new("ScreenGui", playerGui, { Name = "Shop" })
	local buy = element("TextButton", shop, "Buy", 200, 142, 100, 40, { Text = "Buy it" })
	element("TextButton", shop, "Sell", 500, 142, 100, 40)
	element("Frame", shop, "List", 200, 300, 100, 40)
	elapsed, result = seconds({ clickPath("Shop.Buy"), clickPath("Shop.Sell") })
	local seen = table.concat(events, ",")
	assert(seen == "Buy MouseEnter,Buy Activated,Buy MouseLeave,Sell MouseEnter,Sell Activated", `input every {inputEvery} frames: {seen}`)
	assert(result.verifiedClicks == 2 and result.hits == nil and elapsed < 0.3 + inputEvery / 20, `{elapsed} s`)
	for _, actions in {
		{ rightPath("Shop.Buy") },
		{ clickPath("Shop::Buy it") },
		{ clickPath(`#{buy:GetDebugId()}`) },
		{ onPath("button", "Shop.Sell", { down = true }), onPath("button", "Shop.Buy", { down = false }) },
		{ onPath("button", "Shop.Buy", { down = true }), onPath("move", "Shop.List"), onPath("button", "Shop.Buy", { down = false }) },
		{ onPath("button", "Shop.Buy", { down = true }), { type = "move" }, { type = "button", down = false } },
		{ onPath("drag", "Shop.Sell", { toPath = "Shop.List", ms = 100 }) },
	} do
		send({ { type = "move", x = 5, y = 5 }, { type = "wait", ms = 200 } })
		scene.blind = false
		result = send(actions)
		assert(result.ok and not scene.blind, result.error or "the game has the pointer before each press and release")
		assert(result.heldButtons == nil)
	end
	assert(send({ { type = "move", x = 5, y = 5 }, onPath("scroll", "Shop.List", { delta = 1 }) }).ok)
	assert(delivered():match("move,wheel$") and scene.mouse == Vector2.new(250, 378), "and before the wheel turns")
end

guiStage()
do
	local shop = new("ScreenGui", playerGui, { Name = "Shop" })
	element("TextButton", shop, "Buy", 200, 142, 100, 40)
	local follow = localPlayer.GetMouse
	rawget(localPlayer, "props").GetMouse = function()
		return { X = -1, Y = -1 }
	end
	elapsed, result = seconds({ clickPath("Shop.Buy") })
	rawget(localPlayer, "props").GetMouse = follow
	assert(result.verifiedClicks == 1 and elapsed < 0.5, `a device whose mouse does not follow delays a click only briefly: {elapsed} s`)

	element("Frame", shop, "Popup", 180, 120, 200, 90, { Active = true })
	element("TextButton", shop, "Close", 500, 142, 100, 40)
	engine.delivered = {}
	for _, action in {
		clickPath("Shop.Buy"),
		rightPath("Shop.Buy"),
		onPath("button", "Shop.Buy", { down = true }),
		onPath("drag", "Shop.Buy", { toX = 5, toY = 5 }),
	} do
		result = send({ action })
		assert(result.error == "GUI element Shop.Buy is covered by Shop.Popup" and result.failedStep == 3, result.error)
		assert(table.concat(result.clickable, ",") == "Shop.Close" and delivered() == "", "a covered element is not pressed")
	end
	local hit = send({ onPath("move", "Shop.Buy") }).hits[1]
	assert(hit.path == "Shop.Buy" and hit.note == "GUI element Shop.Buy is covered by Shop.Popup", "a move says what covers its target")
end

-- A UI kit draws a control and lays one clear button over it.
guiStage()
do
	local kit = new("ScreenGui", playerGui, { Name = "Kit" })
	local function drawn(parent, name, x, y, width, height, props)
		local frame = element("Frame", parent, name, x, y, width, height, props)
		frame.BackgroundTransparency = 0
		return frame
	end
	local function control(parent, name, x, y, width, height, text)
		local frame = element("Frame", parent, name, x, y, width, height)
		element("TextLabel", drawn(frame, "Body", x, y, width, height), "Txt", x, y, width, height, { Text = text })
		return element("TextButton", frame, "Btn", x, y, width, height)
	end
	element("TextLabel", kit, "Title", 100, 60, 200, 30, { Text = "Rewards" })
	control(kit, "Claim", 100, 142, 200, 40, "Claim reward")
	local track = element("Frame", kit, "Track", 500, 142, 200, 20)
	drawn(track, "Knob", 510, 142, 20, 20)
	element("TextButton", track, "Btn", 500, 142, 200, 20)
	for path, taker in {
		["Kit::Claim reward"] = false,
		["Kit.Claim"] = "Kit.Claim.Btn",
		["Kit.Claim.Body.Txt"] = "Kit.Claim.Btn",
		["Kit.Track.Knob"] = "Kit.Track.Btn",
	} do
		events = {}
		result = send({ clickPath(path) })
		assert(result.ok and result.verifiedClicks == 1 and events[#events] == "Btn Activated", result.error or path)
		assert((result.hits and result.hits[1].path or false) == taker, `{path} names the button that took the press`)
	end
	result = send({ clickPath("Kit.Title") })
	assert(result.verifiedClicks == 0 and result.hits[1].note == "no button there")
	result = send({ onPath("drag", "Kit.Track.Knob", { toX = 600, toY = 210, ms = 50 }) })
	assert(result.ok and engine.lastButton == Vector2.new(600, 210), result.error)

	local dim = drawn(kit, "Dim", 0, -58, 1280, 720)
	element("TextButton", dim, "Btn", 0, -58, 1280, 720)
	local window = element("Frame", kit, "Window", 340, 100, 600, 400)
	local body = drawn(window, "Body", 340, 100, 600, 400)
	element("TextButton", body, "Catch", 340, 100, 600, 400)
	element("TextButton", drawn(drawn(body, "Row", 350, 250, 580, 120), "Slider", 600, 300, 200, 20), "Btn", 600, 300, 200, 20)
	local close = control(window, "CloseBtn", 900, 90, 50, 50, "\u{2715}")
	result = send({ clickPath("Kit::Claim reward") })
	assert(result.error == "GUI element Kit.Claim.Btn is covered by Kit.Dim.Btn", result.error)
	assert(result.open == "Kit.Window is open; inp click Kit.Window.CloseBtn.Btn closes it", result.open)
	close.Parent:Destroy()
	result = send({ clickPath("Kit::Claim reward") })
	assert(result.open == "Kit.Window is open; its buttons: Kit.Window.Body.Row.Slider.Btn", result.open)
end

local TRADE = Vector2.new(550, 275)
local function trade(className, parent, props)
	local layer = new(className, parent, { Name = "Trade", AbsoluteSize = Vector2.new(200, 100), Shown = Vector2.new(500, 250 - INSET.Y) })
	for key, value in props or {} do
		layer[key] = value
	end
	element("TextButton", layer, "Ask", 0, 0, 100, 50, { Text = "Trade" })
	return layer
end
local function stand(props)
	return part("Stand", workspace, 600, 300, 100, 60, props)
end
local FRONT = CFrame.fromMatrix(Vector3.new(600, 300, 100), Vector3.new(-1, 0, 0), Vector3.new(0, -1, 0), Vector3.new(0, 0, 1))
local function board(props)
	local made = stand(props)
	made.Size, made.CFrame = Vector3.new(200, 100, 4), FRONT
	return made
end
local function pointed(actions)
	engine.delivered, scene.blind = {}, false
	result = send(actions)
	assert(result.ok, result.error)
	assert(engine.lastMove == TRADE and not scene.blind, `{engine.lastMove}: {delivered()}`)
	return result
end

for name, place in {
	["a billboard in PlayerGui"] = function()
		return trade("BillboardGui", playerGui, { Adornee = stand() })
	end,
	["a billboard in a part"] = function()
		return trade("BillboardGui", stand())
	end,
	["a billboard on an attachment"] = function()
		return trade("BillboardGui", new("Attachment", stand(), { WorldCFrame = CFrame.new(600, 300, 100) }))
	end,
	["a billboard in a character"] = function()
		local model = new("Model", workspace, { Name = "Player2" })
		new("Humanoid", model)
		part("Torso", model, 600, 300, 100, 60)
		return trade("BillboardGui", model)
	end,
	["a billboard partly behind its own character"] = function()
		local model = new("Model", workspace, { Name = "Player2" })
		new("Humanoid", model)
		part("Hat", model, 600, 300, 90, 200)
		return trade("BillboardGui", part("Head", model, 600, 300, 100, 60))
	end,
	["a surface in PlayerGui"] = function()
		return trade("SurfaceGui", playerGui, { Adornee = board() })
	end,
	["a surface in a part"] = function()
		return trade("SurfaceGui", board())
	end,
} do
	guiStage()
	engine.workspaceGuis = true
	local layer = place()
	local gui = if layer.Parent == playerGui then "Trade" else layer:GetFullName()
	local ask = `{gui}.Ask`
	local bounds = api.getGuiBounds({ path = ask, scroll = true, rest = true })
	assert(bounds.ok and bounds.refusal == nil and bounds.onScreen, `{name}: {bounds.error or bounds.refusal}`)
	assert(bounds.x == TRADE.X and bounds.y == TRADE.Y and bounds.ordinalPath == ask, `{name}: {bounds.ordinalPath} {bounds.x},{bounds.y}`)
	local listed = api.getGuiInventory({}).items
	assert(#listed == 1 and listed[1].p == ask and `{listed[1].w}x{listed[1].h}@{listed[1].x},{listed[1].y}` == "100x50@550,275", name)
	assert(api.getGuiInventory({ path = gui }).items[2].onScreen, name)
	for _, path in { ask, `{gui}::Trade`, `#{bounds.id}` } do
		local item = api.getGuiInventory({ path = path, include = { "overlaps" } }).items[1]
		assert(item.p == ask and item.x == TRADE.X and item.reason == nil, `{name}: ui {path}`)
		local clicks = #events
		pointed({
			{ type = "wait-for", path = path, ms = 10 },
			{ type = "wait-for", path = `Missing|{path}`, actionable = true, ms = 10 },
			clickPath(path),
		})
		assert(result.verifiedClicks == 1 and #events > clicks and result.matches[1].path == ask, `{name}: click {path}`)
		assert(pointed({ clickPath(path, { optional = true }) }).skipped == nil and result.verifiedClicks == 1, name)
		pointed({ rightPath(path) })
		assert(delivered() == "move,MouseButton2 down,MouseButton2 up", delivered())
		scene.mouse, engine.lastMove = Vector2.new(5, 5), nil
		pointed({ onPath("move", path) })
		assert(result.hits == nil and delivered() == "move")
		pointed({ onPath("scroll", path, { delta = 1 }) })
		pointed({ onPath("button", path, { down = true }) })
		pointed({ onPath("move", path), onPath("button", path, { down = false }) })
		pointed({ onPath("drag", path, { toPath = path, ms = 50 }) })
	end
end

guiStage()
do
	local follower = trade("BillboardGui", playerGui, { Adornee = stand() })
	scene.move = function()
		if follower.Shown.X < 700 then
			follower.Shown += Vector2.new(20, 0)
			follower.Adornee.CFrame += Vector3.new(20, 0, 0)
		end
	end
	result = send({ clickPath("Trade.Ask", { holdMs = 150 }) })
	assert(result.ok and result.verifiedClicks == 1 and follower.Shown.X == 700, result.error or "a button over a walking player is followed")
end

for _, case in {
	{ { StudsOffset = Vector3.new(30, 40, 0) }, 30, -40 },
	{ { StudsOffsetWorldSpace = Vector3.new(30, 40, 0) }, 30, 40 },
	{ { ExtentsOffset = Vector3.new(1, 1, 0) }, 30, -30 },
	{ { ExtentsOffsetWorldSpace = Vector3.new(0, 1, 0) }, 0, 30 },
	{ { SizeOffset = Vector2.new(0.5, 0.5) }, 100, -50 },
} do
	guiStage()
	local offset, x, y = table.unpack(case)
	offset.Adornee = stand()
	trade("BillboardGui", playerGui, offset)
	local bounds = api.getGuiBounds({ path = "Trade.Ask" })
	assert(bounds.x == TRADE.X + x and bounds.y == TRADE.Y + y, `{next(offset)}: {bounds.x},{bounds.y}`)
end

local X, Y, Z = Vector3.new(1, 0, 0), Vector3.new(0, 1, 0), Vector3.new(0, 0, 1)
for face, turned in {
	Front = { -X, -Y, Z, Vector3.new(200, 100, 4) },
	Back = { X, -Y, -Z, Vector3.new(200, 100, 4) },
	Right = { -Z, -Y, -X, Vector3.new(4, 100, 200) },
	Left = { Z, -Y, X, Vector3.new(4, 100, 200) },
	Top = { Y, -Z, -X, Vector3.new(100, 4, 200) },
	Bottom = { -Y, Z, -X, Vector3.new(100, 4, 200) },
} do
	guiStage()
	local shown = stand({ Size = turned[4] })
	shown.CFrame = CFrame.fromMatrix(Vector3.new(600, 300, 100), turned[1], turned[2], turned[3])
	trade("SurfaceGui", shown, { Face = Enum.NormalId[face] })
	local bounds = api.getGuiBounds({ path = "Workspace.Stand.Trade.Ask" })
	assert(bounds.ok and bounds.refusal == nil, `{face}: {bounds.error or bounds.refusal}`)
	assert(bounds.x == TRADE.X and bounds.y == TRADE.Y, `{face}: {bounds.x},{bounds.y}`)
end

for _, case in {
	{ "is covered by Workspace.Wall", function()
		part("Wall", workspace, 600, 300, 50, 200)
	end },
	{ "is covered by Menu.Cover", function()
		element("Frame", new("ScreenGui", playerGui, { Name = "Menu" }), "Cover", 400, 100, 400, 400, { Active = true })
	end },
	{ "is covered by Near.Card", function()
		local near = trade("BillboardGui", playerGui, { Name = "Near", Adornee = stand(), DisplayOrder = -999 })
		near:FindFirstChildOfClass("TextButton").Name = "Card"
	end },
	{ "takes no input: Trade has Active=false", function(layer)
		layer.Active = false
	end, "BillboardGui" },
	{ "takes no input: it has Active=false", function(layer)
		layer:FindFirstChildOfClass("TextButton").Active = false
	end, "BillboardGui" },
	{ "takes no input: Workspace.Stand has CanQuery=false", function(layer)
		layer.Adornee.CanQuery = false
	end, "SurfaceGui" },
	{ "is not visible: it is behind the camera; turn the camera or go there first (rbx go)", function(layer)
		layer.Adornee.CFrame -= Vector3.new(0, 0, 200)
	end, "BillboardGui" },
	{ "is not visible: its center -150,275 is outside the 1280x720 screen", function(layer)
		layer.Adornee.CFrame -= Vector3.new(700, 0, 0)
	end },
	{ "is not visible: its center is outside Trade, which clips its descendants", function(layer)
		layer.ClipsDescendants = true
		layer:FindFirstChildOfClass("TextButton").AbsolutePosition = Vector2.new(220, 0)
	end },
	{ "is not visible: Trade is 679 studs from the camera and has MaxDistance=100", function(layer)
		layer.MaxDistance = 100
	end, "BillboardGui" },
	{ "is not visible: Trade has no Adornee in Workspace", function(layer)
		layer.Adornee = nil
	end },
	{ "is not visible: Trade has Enabled=false", function(layer)
		layer.Enabled = false
	end },
	{ "is not visible: Trade has PlayerToHideFrom=Player1", function(layer)
		layer.PlayerToHideFrom = localPlayer
	end, "BillboardGui" },
	{ "is not visible: Trade faces away from the camera", function(layer)
		layer.Face = Enum.NormalId.Back
	end, "SurfaceGui" },
} do
	local problem, change, only = table.unpack(case)
	local unseen = string.match(problem, "^is not visible: (.+)$")
	for _, className in { "BillboardGui", "SurfaceGui" } do
		if only and only ~= className then
			continue
		end
		guiStage()
		change(trade(className, playerGui, { Adornee = if className == "SurfaceGui" then board() else stand() }))
		for _, action in {
			clickPath("Trade.Ask"),
			clickPath("Trade::Trade"),
			rightPath("Trade.Ask"),
			onPath("button", "Trade.Ask", { down = true }),
			onPath("drag", "Trade.Ask", { toX = 5, toY = 5 }),
		} do
			if action.path == "Trade::Trade" and problem == "is not visible: Trade has Enabled=false" then
				continue
			end
			message = failure({ action })
			assert(message == `GUI element Trade.Ask {problem}`, `{className} {action.type} {action.path}: {message}`)
		end
		assert(delivered() == "", delivered())
		message = failure({ { type = "wait-for", path = "Trade.Ask", actionable = true, ms = 10 } })
		assert(string.find(message, `waiting for Trade.Ask: {unseen or `GUI element Trade.Ask {problem}`}. `, 1, true), message)
		assert(send({ { type = "wait-for", path = "Trade.Ask", ms = 10 } }).ok == (unseen == nil), problem)
		assert((send({ clickPath("Trade.Ask", { optional = unseen ~= nil }) }).skipped ~= nil) == (unseen ~= nil), problem)
		if unseen then
			local item = api.getGuiInventory({ path = "Trade.Ask" }).items[1]
			assert(item.reason == unseen, item.reason)
		end
	end
end

guiStage()
trade("BillboardGui", playerGui, { Adornee = stand(), AlwaysOnTop = true })
part("Wall", workspace, 600, 300, 50, 200)
assert(pointed({ clickPath("Trade.Ask") }).verifiedClicks == 1, "a gui drawn on top is reached through a wall")

guiStage()
trade("BillboardGui", playerGui, { Adornee = stand(), DisplayOrder = 9 })
element("TextButton", new("ScreenGui", playerGui, { Name = "Shop" }), "Buy", 500, 192, 100, 50)
assert(api.getGuiBounds({ path = "Shop.Buy" }).refusal == nil, "no gui in the world covers one on the screen")
new("Frame", new("AdGui", playerGui, { Name = "Ad" }), { Name = "Banner" })
assert(api.getGuiInventory({ path = "PlayerGui" }).ok and api.getGuiInventory({}).ok, "any other layer is listed")

for _, className in { "BillboardGui", "SurfaceGui" } do
	guiStage()
	trade(className, if className == "SurfaceGui" then board() else stand())
	for _, lenient in { false, true } do
		message = failure({ clickPath("Workspace.Stand.Trade.Ask", { lenient = lenient }) })
		assert(string.find(message, `: Workspace.Stand.Trade is in Workspace, and a {className} takes input only under PlayerGui: put it in StarterGui with its Adornee set`, 1, true), message)
	end
end
guiStage()
trade("SurfaceGui", playerGui, { Adornee = board(), Active = false })
message = failure({ clickPath("Trade.Ask") })
assert(string.find(message, "got 0 and 0: Trade has Active=false", 1, true), message)

guiStage()
new("Folder", workspace, { Name = "Props" })
message = failure({ clickPath("Workspace.Props") })
assert(message == "Workspace.Props is not a BasePart, Model or GUI element", message)
message = failure({ clickPath("workspace.Gone") })
assert(message == "Path segment 'Gone' not found under Workspace", message)
for _, x in { 900, 610, 60 } do
	part("Coin", workspace, x, 300, 20, 20)
end
workspace.CurrentCamera.CFrame = CFrame.new(620, 300, 0)
assert(api.resolveWorldInstance("Workspace.Coin").Position.X == 610, "of alike siblings the nearest is meant")
assert(api.resolveWorldInstance("Workspace.Coin[3]").Position.X == 60)

local coins = new("Folder", workspace, { Name = "Coins" })
for _, x in { 40, 5, -20 } do
	new("Decal", part("Coin", coins, x, 0, 20, 20), { Name = if x == 5 then "Star" else "Face" })
end
local near = roblox.Vector3.new(30, 0, 0)
local first, _, several = api.resolveWorldInstance("Workspace.Coins.Coin", near)
assert(first == coins:GetChildren()[1] and several == 3)
assert(api.resolveWorldInstance("Coins.Coin", near, { [first] = true }) == coins:GetChildren()[2])
assert(api.resolveWorldInstance("Coins.Coin[3]", near) == coins:GetChildren()[3])
assert(api.resolveWorldInstance("Coins.Coin.Star") == coins:GetChildren()[2]:GetChildren()[1])
local star, _, stars = api.resolveWorldInstance("Coins name:Star")
assert(star == coins:GetChildren()[2] and stars == nil, "what has no place of its own is where its part is")
first, _, several = api.resolveWorldInstance("Coins name:c*n", near)
assert(first == coins:GetChildren()[1] and several == 3, "by what it is the nearest is meant too")
for x = 600, 700, 50 do
	part("Coin", workspace, x, 300, 20, 20)
end
local clicked = send({ clickPath("Workspace.Coin") })
assert(clicked.ok and #clicked.matches == 1 and clicked.matches[1].of == 6, clicked.error)
assert(string.find(clicked.matches[1].path, "^Workspace.Coin%[%d%]$"), clicked.matches[1].path)

-- Fingers go their own ways at once: the moves run beside the actions after them.
local main, waiting, fingers, touched = coroutine.running(), {}, {}, {}
local frame = services.RunService.Heartbeat.Wait
services.RunService.Heartbeat = {
	Wait = function(...)
		if coroutine.running() ~= main then
			table.insert(waiting, coroutine.running())
			return coroutine.yield()
		end
		frame(...)
		local ready = waiting
		waiting = {}
		for _, thread in ready do
			coroutine.resume(thread)
		end
	end,
}
virtualTask.wait = function(seconds)
	local from = virtualClock
	repeat
		services.RunService.Heartbeat:Wait()
	until virtualClock - from >= (seconds or 0)
end
Enum.UserInputState = { Begin = "Begin", Change = "Change", End = "End" }
function virtualInput:SendTouch(finger, state, position)
	assert((fingers[finger] == nil) == (state == "Begin"), `finger {finger} {state}`)
	fingers[finger] = if state == "End" then nil else position
	if touched[#touched] ~= `{finger} {state}` then
		table.insert(touched, `{finger} {state}`)
	end
end
local function finger(number, kind, rest)
	local action = { type = kind, finger = number }
	for key, value in rest or {} do
		action[key] = value
	end
	return action
end
guiStage()
element("TextButton", new("ScreenGui", playerGui, { Name = "Gun" }), "Fire", 900, 400, 100, 50)
local strafe = {
	finger(1, "touch", { down = true, x = 200, y = 600 }),
	finger(1, "touch-move", { byX = 0, byY = -80, ms = 1000 }),
	finger(2, "touch", { down = true, x = 700, y = 300 }),
	finger(2, "touch-move", { x = 900, y = 300, ms = 500 }),
	finger(3, "touch", { down = true, path = "Gun.Fire" }),
	finger(3, "touch", { down = false }),
	finger(2, "touch", { down = false }),
}
assert(string.find(failure(strafe), "`rbx play -r --device", 1, true), "a client without a touch screen")
userInput.TouchEnabled = true
elapsed, result = seconds(strafe)
assert(math.abs(elapsed - 1) < 0.1, `the list ends once every finger has arrived: {elapsed}`)
assert(fingers[1] == Vector2.new(200, 520) and next(fingers, 1) == nil, "one finger stays down")
assert(#result.heldTouches == 1 and result.heldTouches[1] == 1)
local order = table.concat(touched, ",")
assert(string.find(order, "1 Change,2 Change,3 Begin,1 Change,2 Change,3 End", 1, true), order)
message = failure({ finger(1, "touch", { down = true, x = 5, y = 5 }) })
assert(message == "Finger 1 is already down: `touch-up 1` lifts it" and next(fingers) == nil, message)
message = failure({ finger(1, "touch-move", { byX = 5, byY = 0, ms = 0 }) })
assert(message == "Finger 1 is not down: `touch 1 X,Y` puts it down", message)

do
	guiStage()
	userInput.TouchEnabled = true
	local scroller = element("ScrollingFrame", new("ScreenGui", playerGui, { Name = "ScrollShop" }), "List", 100, 100, 400, 200)
	scroller.AbsoluteCanvasSize, scroller.CanvasPosition = Vector2.new(400, 1200), Vector2.new(0, 0)
	local deepBtn = element("TextButton", scroller, "DeepBtn", 120, 950, 200, 50)
	deepBtn.Interactable = true
	local realSet = getmetatable(scroller).__newindex
	getmetatable(scroller).__newindex = function(self, key, value)
		realSet(self, key, value)
		if key == "CanvasPosition" then deepBtn.AbsolutePosition = Vector2.new(120, 950 - value.Y) end
	end
	assert(send({ { type = "move", path = "ScrollShop.List.DeepBtn" } }).ok and scroller.CanvasPosition.Y > 600)
	scroller.CanvasPosition = Vector2.new(0, 0)
	assert(send({ finger(1, "touch", { down = true, path = "ScrollShop.List.DeepBtn" }), finger(1, "touch", { down = false }) }).ok and scroller.CanvasPosition.Y > 600)
	scroller.CanvasPosition = Vector2.new(0, 0)
	local startClock = virtualClock
	local timedClick = send({ { type = "click", path = "ScrollShop.List.DeepBtn", timed = true } })
	assert(timedClick.ok and timedClick.actionUnixMs > math.round(startClock * 1000))
end

do
	guiStage()
	userInput.TouchEnabled = false
	element("TextButton", new("ScreenGui", playerGui, { Name = "Shop" }), "Close", 100, 100, 100, 50)
	local once = "MouseButton1 down,MouseButton1 up"
	for lost, presses in { [true] = `{once},{once}`, [false] = once } do
		engine.losesPress = lost
		engine.delivered = {}
		result = send({ clickPath("Shop.Close") })
		assert(result.verifiedClicks == 1, result.error)
		assert(string.gsub(delivered(), "move,", "") == presses, delivered())
	end
end

-- A walk and a look are actions of a batch like any other.
do
	guiStage()
	local walk, ground = api.walk, api.ground
	local answer
	api.walk = function(way, hand)
		assert(way == "north")
		hand.key(true, Enum.KeyCode.W)
		return answer
	end
	local function go(step) return { { type = "go", walk = "north", step = step } } end
	answer = { ok = true, arrived = true }
	result = send(go(2))
	assert(result.walks[1] == answer and answer.step == 2 and table.concat(result.heldKeys, ",") == "W", "a key that the walk holds is known")
	assert(api.walkCharacter("north") == answer, "a walk by itself answers as the walk does")
	answer = { ok = false, error = "No part" }
	rawget(workspace, "props").StreamingEnabled = true
	result = send(go(2))
	assert(result.error == "No part" and result.absent == nil and result.failedStep == 2 and engine.keysDown.W == nil, "a walk that fails lets go of it")
	answer.absent = true
	result = send(go(2))
	assert(result.absent and result.error == "No part; if only the server has it, `rbx go` finds it", result.error)
	assert(api.walkCharacter("north").error == "No part", "the daemon itself asks the server")
	rawget(workspace, "props").StreamingEnabled = false
	assert(send(go(2)).error == "No part", "where all is loaded the server has no more")
	api.walk = walk

	local create, firstPerson, within = Gaze.create, Gaze.isFirstPerson, Fake.IsDescendantOf
	local crate = part("Crate", workspace, 640, 360, 100, 60)
	local meanwhile
	Gaze.create = function()
		return { follow = function() end, stop = function() end, isHeld = function() return false end, settle = function() if meanwhile then meanwhile() end end }
	end
	Gaze.isFirstPerson = function() return false end
	Fake.IsDescendantOf = function(instance, ancestor) return within(instance, if ancestor == runtimeGame then workspace else ancestor) end
	api.ground = function() error("the height is given") end
	assert(send({ { type = "look", at = { 640, 360, 100 } } }).looks[1].view == "on Workspace.Crate", "a point with its height")
	local height
	api.ground = function(x, y) return if x == 640 then Vector3.new(x, y, height) else nil end
	height = 100
	assert(send({ { type = "look", at = { 640, 360 } } }).looks[1].view == "on Workspace.Crate", "a point on the ground")
	result = send({ { type = "look", at = { 9, 8 }, step = 4 } })
	assert(not result.ok and result.error == "There is no ground at 9,8" and result.failedStep == 4, result.error)
	result = send({ { type = "look", path = "Workspace.Crate" } })
	assert(result.looks[1].view == "on Workspace.Crate", result.looks[1].view)
	meanwhile = function() crate:Destroy() end
	result = send({ { type = "look", path = "Workspace.Crate" } })
	assert(result.ok and result.looks[1].view == nil, `one that was destroyed meanwhile: {result.error or result.looks[1].view}`)
	Gaze.create, Gaze.isFirstPerson, Fake.IsDescendantOf, api.ground = create, firstPerson, within, ground

	guiStage()
	element("TextButton", new("ScreenGui", playerGui, { Name = "Shop" }), "Buy", 500, 192, 100, 50)
	rawget(playerGui, "props").GetGuiObjectsAtPosition = function() return {} end
	message = failure({ clickPath("Shop.Buy") })
	assert(message == "GUI element Shop.Buy is not drawn yet: its window shows nothing of it at 550,275", message)
end

print("Renium CoreGui purchase-prompt guard, Roblox key, hotbar, world, GUI click and touch tests passed")
