-- Renium's own windows in Studio as a person uses them: the real panel, its
-- settings, the connection behind them and the review of a push, on stand-ins
-- for the instances Studio draws them with.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")

local Vector2, UDim2, Color3, Enum = roblox.Vector2, roblox.UDim2, roblox.Color3, roblox.Enum
local EVENTS = {
	MouseButton1Click = true, MouseEnter = true, MouseLeave = true, Activated = true, Focused = true, FocusLost = true,
}

local function signal()
	local callbacks = {}
	local event = {}
	function event:Connect(callback)
		local entry = { callback = callback }
		table.insert(callbacks, entry)
		return { Disconnect = function()
			local at = table.find(callbacks, entry)
			if at then table.remove(callbacks, at) end
		end }
	end
	function event:Fire(...)
		for _, entry in table.clone(callbacks) do entry.callback(...) end
	end
	return event
end

local function gui(class)
	local object = { class = class, children = {} }
	local signals = {}
	local function on(name)
		signals[name] = signals[name] or signal()
		return signals[name]
	end
	local properties = {
		Name = class, Text = "", Visible = true, Enabled = true, Rotation = 0,
		AbsoluteSize = Vector2.new(400, 400), AbsolutePosition = Vector2.new(0, 0),
		CanvasPosition = Vector2.new(0, 0), AbsoluteContentSize = Vector2.new(0, 0),
	}
	function object:GetPropertyChangedSignal(name) return on(`{name} changed`) end
	function object:Destroy() self.Parent = nil end
	function object:RequestRaise() self.raised = (self.raised or 0) + 1 end
	return setmetatable(object, {
		__index = function(_, key) return if EVENTS[key] then on(key) else properties[key] end,
		__newindex = function(self, key, value)
			local before = properties[key]
			if before == value then return end
			if key == "Parent" and before then table.remove(before.children, table.find(before.children, self)) end
			properties[key] = value
			if key == "Parent" and value then table.insert(value.children, self) end
			on(`{key} changed`):Fire()
		end,
	})
end
local function inside(root, name)
	for _, child in root.children do
		if child.Name == name then return child end
		local deeper = inside(child, name)
		if deeper then return deeper end
	end
	return nil
end
local function find(root, ...)
	for _, name in { ... } do
		root = assert(inside(root, name), `no {name}`)
	end
	return root
end
local function seen(object)
	while object do
		if object.Visible == false or object.Enabled == false then return false end
		object = object.Parent
	end
	return true
end
local function press(button)
	assert(seen(button), `{button.Name} cannot be seen, so nobody can press it`)
	button.MouseButton1Click:Fire()
end

local clock, deferred, delayed, warned = 1_000, {}, {}, ""
local function settle()
	while #deferred > 0 do table.remove(deferred, 1)() end
end
local heartbeat = signal()
local function pass(seconds)
	clock += seconds
	for index = #delayed, 1, -1 do
		if delayed[index].at <= clock then table.remove(delayed, index).callback() end
	end
	heartbeat:Fire(seconds)
	settle()
end
local function tween(object, _, goal)
	return { Cancel = function() end, Play = function()
		for name, value in goal do object[name] = value end
	end }
end
local dark = true
local theme = { GetColor = function(_, style)
	local shade = if dark then 40 else 230
	if style == Enum.StudioStyleGuideColor.Button then shade += if dark then 20 else -20 end
	return if style == Enum.StudioStyleGuideColor.MainText then Color3.fromRGB(255 - shade, 255 - shade, 255 - shade)
		else Color3.fromRGB(shade, shade, shade)
end }
local studio = { Theme = theme, ThemeChanged = signal() }
local workspace = { Name = "Workspace", ClassName = "Workspace", GetChildren = function() return {} end }
local coreGui = gui("CoreGui")
local services = {
	RunService = { Heartbeat = heartbeat },
	TweenService = { Create = function(_, ...) return tween(...) end },
	StudioService = { GetClassIcon = function(_, class) return { Image = `icon of {class}` } end },
	CoreGui = coreGui,
	Workspace = workspace,
}
local environment = {
	script = { Parent = { BridgeReviewModel = "BridgeReviewModel" } },
	game = { PlaceId = 7, Name = "Arena", GetService = function(_, name) return services[name] or error(name) end },
	settings = function() return { Studio = studio } end,
	Instance = { new = gui },
	DockWidgetPluginGuiInfo = { new = function() return {} end },
	TweenInfo = { new = function(seconds) return { Time = seconds } end },
	Font = { fromName = function(...) return table.concat({ tostring(...) }, " ") end },
	Vector2 = Vector2, UDim2 = UDim2, UDim = roblox.UDim, Color3 = Color3, Enum = Enum,
	NumberSequence = roblox.NumberSequence, NumberSequenceKeypoint = roblox.NumberSequenceKeypoint,
	os = { time = function() return clock end, clock = function() return clock end },
	task = {
		defer = function(callback) table.insert(deferred, callback) end,
		spawn = function(callback, ...) coroutine.wrap(callback)(...) end,
		delay = function(seconds, callback) table.insert(delayed, { at = clock + seconds, callback = callback }) end,
		-- Only the connection waits, for an answer no test here gives.
		wait = function() return coroutine.yield() end,
	},
	typeof = typeof,
	warn = function(text) warned = text end,
}
local function module(name)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = environment })()
end
environment.require = module
local BridgeUi, Settings = module("BridgeUi"), module("BridgeSettings")
environment.Enum = setmetatable({ WebStreamClientType = { WebSocket = "WebSocket" } }, { __index = Enum })
local Connection = module("BridgeConnection")

-- One Studio with Renium's plugin in it.
local function opened(stored, info)
	local plugin = { stored = stored or {}, writes = 0, widgets = {}, Unloading = signal() }
	-- Studio keeps a copy of a value, never the table itself.
	local function copied(value) return if type(value) == "table" then table.clone(value) else value end
	function plugin:GetSetting(key) return copied(self.stored[key]) end
	function plugin:SetSetting(key, value)
		self.writes += 1
		self.stored[key] = copied(value)
	end
	function plugin:CreateDockWidgetPluginGuiAsync(id)
		self.widgets[id] = gui("DockWidgetPluginGui")
		return self.widgets[id]
	end
	function plugin:CreatePluginAction(id) return { id = id, Triggered = signal() } end
	local toolbar = { Click = signal(), SetActive = function(self, active) self.active = active end }
	function plugin:CreateToolbar() return { CreateButton = function() return toolbar end } end
	info = info or {}
	info.version = "1.2.3"
	local ui = BridgeUi.create(plugin, info)
	return plugin, ui, toolbar
end

-- The panel opens from the toolbar, shows how the connection stands and has
-- one button for it at a time.
do
	local plugin, ui, toolbar = opened(nil, { initiallyConnecting = true })
	ui.mount()
	settle()
	local status, options = plugin.widgets.ReniumStatus, plugin.widgets.ReniumSettings
	assert(status.Title == "Renium" and options.Title == "Renium Settings")
	assert(find(status, "Version").Text == "v1.2.3")
	local title, dot = find(status, "StatusTitle"), find(status, "Dot")
	assert(title.Text == "Connecting..." and seen(ui.panelDisconnectButton) and not seen(ui.panelConnectButton))
	assert(find(status, "StatusSubtitle").Text == " " and find(status, "SyncedAt").Text == "Waiting for sync", "nothing else is known yet")
	assert(toolbar.active == true and not seen(options))
	local colors = {}
	for _, case in {
		{ "connected", {}, "Disconnect" },
		{ "connected", { syncFailed = true }, "Disconnect" },
		{ "connecting", {}, "Disconnect" },
		{ "disconnected", {}, "Connect" },
		{ "disconnected", { connectionStatus = "Connection interrupted" }, "Connect" },
	} do
		local view = case[2]
		view.mode, view.title, view.subtitle, view.syncText = case[1], `is {case[1]}`, "", "3 changes"
		ui.updateStatus(view)
		assert(title.Text == `is {case[1]}` and find(status, "SyncedAt").Text == "3 changes")
		assert(seen(find(status, case[3])) and ui.panelConnectButton.Visible ~= ui.panelDisconnectButton.Visible)
		table.insert(colors, dot.BackgroundColor3)
	end
	assert(colors[1] ~= colors[2] and colors[2] == colors[5] and colors[3] ~= colors[4] and colors[4] ~= colors[5])

	press(find(status, "Actions", "Settings"))
	assert(seen(options) and options.raised == 1)
	toolbar.Click:Fire()
	assert(not seen(status) and not seen(options) and toolbar.active == false, "the button closes both windows")
	ui.actions.status.Triggered:Fire()
	assert(seen(status) and toolbar.active and status.raised == 1)
	status.Enabled = false
	assert(toolbar.active == false, "the button shows that the person closed the panel")
	toolbar.Click:Fire()
	assert(seen(status))

	local card = find(status, "Status")
	local before = card.BackgroundColor3
	dark = false
	studio.ThemeChanged:Fire()
	assert(card.BackgroundColor3 ~= before and title.TextColor3 == Color3.fromRGB(25, 25, 25))
	dark = true
	studio.ThemeChanged:Fire()
	assert(title.Text == "is disconnected", "another theme keeps what the panel said")
end

-- Every setting has its control, and a press on it changes what is stored.
do
	local plugin, ui = opened({ Renium_twoWaySync = false, Renium_logLevel = "debug", Renium_ports = { 9001, 9002 } })
	local sent = {}
	local config = { bridgeConnectSession = 0, bridgeConnectRequested = false }
	local current = Settings.loadRuntimeSettings(plugin, "Renium_")
	assert(current.twoWaySync == false and current.logLevel == "debug" and current.autoReconnect == true)
	current.autoConnect = false
	local resolution
	local function nothing() end
	Connection.create({
		config = config, plugin = plugin, ui = ui, settingsModule = Settings, runtimeSettings = current,
		settingsPrefix = "Renium_", defaultHost = "127.0.0.1", defaultPorts = { 8781, 8782 },
		httpService = {
			JSONDecode = function(_, text) return serde.decode("json", text) end,
			CreateWebStreamClient = function(_, _, options)
				table.insert(sent, options.Url)
				return {
					Opened = signal(), Closed = signal(), Error = signal(), MessageReceived = signal(), Close = nothing,
				}
			end,
		},
		transportModule = {},
		updateStatusText = nothing, onRuntimeSettingsChanged = nothing, releaseSessionLock = nothing,
		releaseLiveSyncLock = nothing, acquireSessionLock = function() return true end,
		inspectSessionLock = function() return { teamCreate = true, holder = { program = "Rojo" } } end,
		sessionPersonText = function() return "Ada" end, requestShutdown = function() return nothing end,
		onRequestLeaseDisconnected = nothing,
		connectSessionTimeoutSeconds = 8, fastReconnectWindowSeconds = 2, fastReconnectSeconds = 0.1,
		reconnectSeconds = 0.5, maxQueuedExclusiveRequests = 16,
	})
	config.studioChanges = {
		signalChange = nothing,
		setConflictResolution = function(value) resolution = value end,
	}
	local options = plugin.widgets.ReniumSettings
	press(find(plugin.widgets.ReniumStatus, "Actions", "Settings"))
	settle()
	for name, value in current do
		local toggle, buttons, input = ui.settingToggles[name], ui.settingOptionButtons[name], ui.settingInputs[name]
		assert(toggle or buttons or input, `{name} has no control`)
		if toggle then
			assert(toggle.get() == value, `{name} shows another value than it has`)
			press(toggle.button)
			assert(plugin.stored[`Renium_{name}`] == not value and toggle.get() == not value, name)
			press(toggle.button)
			assert(plugin.stored[`Renium_{name}`] == value and toggle.get() == value, name)
		elseif buttons then
			local shown = assert(buttons[value], `{name} has no entry {value}`)
			local menu = shown.Parent
			assert(not seen(menu))
			for choice, button in buttons do
				-- The list opens by its field, one at a time, and closes with a choice.
				local field
				for _, dropdown in { "Initial sync", "Conflict preference", "Display prompts", "Log level" } do
					local candidate = find(options, `Row_{dropdown}`, "Dropdown")
					press(candidate)
					if seen(menu) then field = candidate end
					press(candidate)
				end
				press(assert(field, `nothing opens the list of {name}`))
				press(button)
				assert(plugin.stored[`Renium_{name}`] == choice and not seen(menu), `{name}: {choice}`)
				assert(find(field, "Value").Text == button.Text, `{name} shows {find(field, "Value").Text}`)
			end
		else
			assert(input.Text == tostring(value), `{name} shows {input.Text}`)
			input.Text = "250.5"
			input.FocusLost:Fire()
			assert(plugin.stored[`Renium_{name}`] == 250 and input.Text == "250", name)
			input.Text = "many"
			input.FocusLost:Fire()
			assert(input.Text == tostring(plugin.stored[`Renium_{name}`]) and input.Text ~= "many")
		end
	end
	local conflict = find(options, "Row_Conflict resolution", "Dropdown")
	assert(find(conflict, "Value").Text == "Editor setting", "nothing was chosen in this Studio yet")
	press(conflict)
	press(ui.conflictOptionButtons.prompt)
	assert(resolution == "prompt" and plugin.stored.Renium_conflictResolution == "prompt")
	-- A section is as high as what it holds, and the page as long as all of them.
	local clip, page = find(options, "ContentClip"), find(options, "Root", "Content")
	find(clip, "Content").AbsoluteSize = Vector2.new(400, 333)
	assert(clip.Size.Y.Offset == 333, `a section: {clip.Size.Y.Offset}`)
	for _, child in page.children do
		if child.class == "UIListLayout" then child.AbsoluteContentSize = Vector2.new(0, 900) end
	end
	assert(page.CanvasSize.Y.Offset == 932, `the page: {page.CanvasSize.Y.Offset}`)
	assert(find(conflict, "Value").Text == "Ask me")
	assert(Settings.loadConflictResolution(plugin, "Renium_", nil) == "prompt")

	-- Connect takes the address as it stands in the fields.
	assert(ui.hostBox.Text == "127.0.0.1" and ui.portsBox.Text == "9001,9002")
	config.disconnectAll("Disconnected")
	table.clear(sent)
	local connect = ui.panelConnectButton
	ui.hostBox.Text = "example.com"
	press(connect)
	assert(#sent == 0 and ui.hostBox.Text == "127.0.0.1", "only this computer")
	assert(string.find(warned, "must be loopback", 1, true), warned)
	ui.portsBox.Text = "9003"
	press(connect)
	assert(#sent == 0 and ui.portsBox.Text == "9001,9002", "two ports")
	ui.hostBox.Text, ui.portsBox.Text = " localhost ", "9003, 9004"
	press(connect)
	assert(sent[1] == "ws://127.0.0.1:9003", sent[1])
	assert(Settings.loadHost(plugin, "Renium_", "") == "127.0.0.1")
	assert(table.concat(Settings.loadPorts(plugin, "Renium_", {}), ",") == "9003,9004")

	ui.actions.lock.Triggered:Fire()
	local notice = plugin.widgets.ReniumStatus
	assert(find(notice, "NotificationTitle").Text == "A collaborator syncs the place with Rojo")
	assert(string.find(find(notice, "NotificationBody").Text, "Ada", 1, true))

	-- What the pointer is on and what somebody types in stands out.
	local field = find(options, "Row_Log level", "Dropdown")
	local function stands(object, name, enter, leave, label)
		local plain = object[name]
		object[enter]:Fire()
		assert(object[name] ~= plain, `{label} looks as before`)
		object[leave]:Fire()
		assert(object[name] == plain, `{label} stays as it was`)
	end
	stands(field, "BackgroundColor3", "MouseEnter", "MouseLeave", "a list under the pointer")
	press(field)
	for choice, button in ui.settingOptionButtons.logLevel do
		stands(button, "BackgroundColor3", "MouseEnter", "MouseLeave", `its entry {choice} under the pointer`)
	end
	press(field)
	local stroke = find(ui.hostBox.Parent, "UIStroke")
	local plain = stroke.Color
	ui.hostBox.Focused:Fire()
	assert(stroke.Color ~= plain)
	ui.hostBox.FocusLost:Fire()
	assert(stroke.Color == plain)

	-- A section folds to its headline and opens again.
	local section = find(options, "Section_Sync")
	local clip = find(section, "ContentClip")
	press(find(section, "Header"))
	for _ = 1, 5 do pass(0.1) end
	assert(clip.Size == UDim2.new(1, 0, 0, 0), "it folds")
	press(find(section, "Header"))
	for _ = 1, 5 do pass(0.1) end
	assert(clip.Size.Y.Offset == find(clip, "Content").AbsoluteSize.Y, "it opens")
end

-- Notices: what comes before the panel waits for it, and each can be acted
-- on, put off for five minutes or sent away.
do
	local earlier, earlierUi = opened()
	earlierUi.notify("port", "Port taken", "")
	earlierUi.dismissNotification("port")
	earlierUi.mount()
	assert(not seen(find(earlier.widgets.ReniumStatus, "Notification")), "it was over before the panel came")
	local plugin, ui = opened()
	ui.notify("port", "Port taken", "by another program")
	ui.mount()
	local status = plugin.widgets.ReniumStatus
	local card = find(status, "Notification")
	local function button(name) return find(card, name) end
	assert(seen(card) and find(card, "NotificationTitle").Text == "Port taken")
	assert(not seen(button("Action")) and not seen(button("Snooze")))
	press(button("Dismiss"))
	assert(not seen(card) and plugin.writes == 0, "a notice that was never put off stores nothing")

	local acted = 0
	local function notify(body) return ui.notify("review", "Changes", body, "Review", function() acted += 1 end, true) end
	assert(notify("one") and button("Action").Text == "Review")
	press(button("Action"))
	assert(acted == 1 and not seen(card))
	notify("two")
	press(button("Snooze"))
	settle()
	assert(not seen(card) and notify("three") == false and not seen(card), "put off")
	assert(ui.notify("other", "Other", "") and seen(card), "other notices still come")
	press(button("Dismiss"))
	pass(290)
	assert(not seen(card))
	pass(11)
	assert(seen(card) and find(card, "NotificationBody").Text == "three", "the newest comes back after five minutes")
	for name, value in plugin.stored do assert(type(value) ~= "table" or value.review == nil, `{name} still puts it off`) end
	press(button("Dismiss"))

	notify("four")
	press(button("Snooze"))
	settle()
	local later, laterUi = opened(plugin.stored)
	laterUi.mount()
	assert(laterUi.notify("review", "Changes", "five") == false, "a Studio opened anew keeps it put off")
	ui.dismissNotification("review")
	local _, newest = opened(plugin.stored)
	newest.mount()
	assert(newest.notify("review", "Changes", "six"), "what is dealt with is no longer put off in any Studio")
	pass(301)
	assert(not seen(card), "nor does it come back")
	assert(seen(find(later.widgets.ReniumStatus, "Notification")))
end

-- The warning over the 3D view when Studio has no connection left.
do
	local _, ui = opened()
	ui.setWebsocketWarning("Close other plugins")
	ui.setWebsocketWarning("Close other programs")
	assert(#coreGui.children == 1 and find(coreGui, "Message").Text == "Close other programs")
	find(coreGui, "Dismiss").Activated:Fire()
	assert(#coreGui.children == 0)
end

-- The review of a push.
do
	local function rows(count)
		local made = {}
		for index = 1, count do
			made[index] = {
				service = "Workspace",
				pathSegments = { "Workspace", "Yard", `Crate <{index}>` },
				pathOrdinals = { 1, 1, 1 },
				className = "Part",
				entries = { { kind = "instanceAdd" }, { kind = "property", name = "Size", value = "4, 1, 2" } },
			}
		end
		return made
	end
	local helpers = {
		resolveInstance = function() return nil end,
		decodeValue = function(raw) return true, raw end,
		readProperty = function() return true, nil end,
		valuesEqual = function(left, right) return left == right end,
		yieldForBudget = function() end,
	}
	local settings = { changesThreshold = 5, displayPrompts = "always", notifications = true }
	local plugin, ui = opened()
	ui.mount()
	local function ask(count, changes)
		local params = { changeCount = count, rows = rows(count) }
		for name, value in changes or {} do params[name] = value end
		return ui.requestEditorPushReview(params, settings, helpers)
	end
	assert(ask(5).required == false and ask(1, { changeCount = 99, rows = {} }).required == false)
	assert(ask(9, { changesThreshold = 100 }).required == false, "the project's limit goes first")
	settings.displayPrompts = "never"
	assert(ask(9).required == false)
	settings.displayPrompts = "always"
	assert(plugin.widgets.ReniumReview == nil)

	local told = ask(9, { report = true })
	assert(told.required and told.report and #told.lines > 0 and plugin.widgets.ReniumReview == nil, "a report waits for nobody")

	local asked = ask(9)
	local window = plugin.widgets.ReniumReview
	assert(asked.required and seen(window))
	assert(string.find(find(window, "Subtitle").Text, `{asked.effectiveCount} changes across`, 1, true))
	assert(seen(find(plugin.widgets.ReniumStatus, "Notification")))
	assert(not pcall(ask, 9), "one review at a time")
	local list = find(window, "Rows")
	local function lines()
		local shown = {}
		for _, row in list.children do
			if row.Name == "PooledRow" and row.Visible then
				table.insert(shown, (string.gsub(find(row, "Label").Text, "<[^>]*>", "")))
			end
		end
		return shown
	end
	local function press_line(text)
		for _, row in list.children do
			if row.Name == "PooledRow" and string.find(find(row, "Label").Text, text, 1, true) then return press(row) end
		end
		error(`no line with {text}: {table.concat(lines(), ", ")}`)
	end
	assert(table.concat(lines(), ", ") == "Workspace › Yard  9", "a large review begins folded")
	press_line("Yard")
	assert(#lines() == 10 and string.find(lines()[10], "Crate &lt;9&gt;", 1, true), table.concat(lines(), ", "))
	press_line("Crate &lt;3&gt;")
	assert(string.find(table.concat(lines(), ", "), "Size [string]  4, 1, 2", 1, true), table.concat(lines(), ", "))
	find(window, "Field").Text = "crate <7"
	assert(#lines() == 1 and string.find(lines()[1], "7", 1, true), table.concat(lines(), "\n"))
	find(window, "Field").Text = ""

	-- A long list draws what is scrolled to.
	local first = lines()[1]
	list.AbsoluteSize = Vector2.new(400, 60)
	settle()
	assert(#lines() < 10 and lines()[1] == first, table.concat(lines(), ", "))
	list.CanvasPosition = Vector2.new(0, 200)
	settle()
	assert(lines()[1] ~= first, table.concat(lines(), ", "))
	list.CanvasPosition, list.AbsoluteSize = Vector2.zero, Vector2.new(400, 400)
	settle()

	window.Enabled = false
	press(find(plugin.widgets.ReniumStatus, "Action"))
	assert(seen(window), "its notice opens the review")

	local function decided() return ui.getEditorPushReviewDecision({ reviewId = asked.reviewId }) end
	assert(decided().decided == false)
	press(find(window, "Apply"))
	assert(not seen(window))
	assert(not seen(find(plugin.widgets.ReniumStatus, "Notification")), "its notice goes with it")
	local answer = decided()
	assert(answer.decided and answer.decision == "apply")
	assert(decided().error == "Review id was not found", "an answer is given once")

	asked = ask(9)
	press(find(window, "Skip"))
	assert(decided().decision == "skip")
	asked = ask(9)
	press(find(window, "Apply"))
	local first = asked.reviewId
	asked = ask(9)
	assert(ui.getEditorPushReviewDecision({ reviewId = first }).decision == "apply", "kept while the next one is open")
	window.Enabled = false
	ui.actions.review.Triggered:Fire()
	assert(seen(window), "a closed review comes back by its command")
	pass(60)
	assert(find(window, "CountdownLabel").Text == "Skips in 30s" and not decided().decided)
	pass(31)
	assert(not seen(window) and decided().decision == "skip", "nobody answered")
	ui.actions.review.Triggered:Fire()
	assert(find(plugin.widgets.ReniumStatus, "NotificationTitle").Text == "No review is waiting")

	-- `rbx rv` decides as well.
	assert(ui.setEditorPushReviewDecision({ decision = "apply" }).error == "No review is awaiting a decision")
	asked = ask(9)
	assert(ui.setEditorPushReviewDecision({ decision = "maybe" }).error == "Decision must be apply or skip")
	assert(ui.setEditorPushReviewDecision({ reviewId = "x", decision = "apply" }).ok == false)
	assert(ui.setEditorPushReviewDecision({ reviewId = asked.reviewId, decision = "apply" }).ok)
	assert(not seen(window) and decided().decision == "apply")

	-- What needs Studio to restart goes ahead when nobody is there.
	asked = ui.requestProtectedWriteReview({ rows = rows(1) }, helpers)
	assert(asked.required and find(window, "Title").Text == "Some changes need Studio to restart")
	assert(find(window, "Apply").Text == "Apply anyway")
	pass(91)
	assert(decided().decision == "apply")
	assert(ui.requestProtectedWriteReview({ rows = {} }, helpers).required == false)

	local _, playUi = opened(nil, { play = true })
	assert(playUi.requestEditorPushReview({ changeCount = 9, rows = rows(9) }, settings, helpers).required == false)
end

print("Panel: the windows, settings, notices and reviews of Renium's plugin do what a person presses")
