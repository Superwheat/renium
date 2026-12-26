-- What the plugins in Studio show, their panels and what they put over the 3D
-- view, and the input into it.
local BridgePlugins = {}

local CoreGui = game:GetService("CoreGui")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local StarterGui = game:GetService("StarterGui")
local UserInputService = game:GetService("UserInputService")

-- The 3D view itself, where a plugin's tool takes clicks.
local VIEW = "view"
local STUDIOS_OWN = { RobloxGui = true, ViewSelectorScreenGui = true, ImageLoader = true }
local APPEAR_SECONDS = 5
local HEAR_SECONDS = 0.5
local SETTLE_SECONDS = 1.5
local MOST_LINES = 200
local MOST_NAMED = 15
local TEXT_CHARS = 120
local BUTTONS = {
	left = { input = Enum.UserInputType.MouseButton1, signal = "MouseButton1Down" },
	right = { input = Enum.UserInputType.MouseButton2, signal = "MouseButton2Down" },
}

local function takesInput(object): boolean
	return object:IsA("GuiButton") or object:IsA("TextBox")
end

local function within(seconds: number, ready: () -> any): any
	local till = os.clock() + seconds
	local found = ready()
	while not found and os.clock() < till do
		task.wait()
		found = ready()
	end
	return found
end

-- What each item is called: its name, with as many of those around it as tell
-- it from the others.
local function nameItems(panel, items, segment)
	local pending = items
	while #pending > 0 do
		local count = {}
		for _, item in pending do
			local name = segment(item.top)
			item.name = if item.name then `{name}.{item.name}` else name
			item.top = item.top.Parent
			count[item.name] = (count[item.name] or 0) + 1
		end
		local alike = {}
		for _, item in pending do
			if count[item.name] > 1 and item.top ~= panel then
				table.insert(alike, item)
			end
		end
		pending = alike
	end
end

local function lineOf(item): string
	local object = item.object
	local text = string.gsub(item.text, "%s*\n%s*", " / ")
	if #text > TEXT_CHARS then
		text = `{string.sub(text, 1, utf8.offset(text, -1, TEXT_CHARS) - 1)}...`
	end
	local kind = if object:IsA("TextBox") then " [box]" elseif takesInput(object) then " [button]" else ""
	local said = if text ~= item.name and (text ~= "" or object:IsA("TextBox")) then ` "{text}"` else ""
	local hint = if text == "" and object:IsA("TextBox") and object.PlaceholderText ~= ""
		then ` placeholder "{object.PlaceholderText}"`
		else ""
	return `{item.name}{kind}{said}{hint}`
end

function BridgePlugins.create(context)
	local plugins = {}

	local function canvasOf(panel)
		local x, y, screen = 0, 0, nil
		if panel and panel:IsA("PluginGui") then
			screen = panel.AbsoluteSize
		else
			x, y, screen = context.area()
		end
		return { inset = Vector2.new(x, y), screen = screen }
	end

	-- The middle of what can be seen of an object: docks are often narrower
	-- than what a plugin puts into them.
	local function middleOf(object, panel, canvas): Vector2?
		local low, high = object.AbsolutePosition, object.AbsolutePosition + object.AbsoluteSize
		local around = object
		repeat
			around = around.Parent
			if around == panel then
				low, high = low:Max(-canvas.inset), high:Min(canvas.screen - canvas.inset)
			elseif around:IsA("GuiObject") and around.ClipsDescendants then
				low, high = low:Max(around.AbsolutePosition), high:Min(around.AbsolutePosition + around.AbsoluteSize)
			end
		until around == panel
		return if high.X - low.X >= 1 and high.Y - low.Y >= 1 then (low + high) / 2 + canvas.inset else nil
	end

	local function itemsOf(panel)
		local canvas = canvasOf(panel)
		local items = {}
		for _, object in panel:GetDescendants() do
			if not object:IsA("GuiObject") or object.AbsoluteSize.X <= 0 or object.AbsoluteSize.Y <= 0 or not context.visible(object) then
				continue
			end
			local text = if object:IsA("TextBox")
				then object.Text
				elseif object:IsA("GuiButton") then table.concat(context.texts(object), ", ")
				elseif object:IsA("TextLabel") then object.ContentText
				else ""
			if takesInput(object) or text ~= "" and not object:FindFirstAncestorWhichIsA("GuiButton") then
				table.insert(items, { object = object, top = object, text = text, inView = middleOf(object, panel, canvas) ~= nil })
			end
		end
		nameItems(panel, items, function(object)
			return context.path(object.Parent, object)
		end)
		return items
	end

	local function named()
		local found, count = {}, {}
		local function add(panel, name)
			count[name] = (count[name] or 0) + 1
			table.insert(found, { panel = panel, name = if count[name] > 1 then `{name}[{count[name]}]` else name })
		end
		for _, panel in game:GetService("PluginGuiService"):GetChildren() do
			if panel:IsA("PluginGui") and (panel.Enabled or panel.Title ~= "") then
				add(panel, if panel.Title ~= "" then panel.Title else panel.Name)
			end
		end
		for _, layer in CoreGui:GetChildren() do
			if layer:IsA("ScreenGui") and layer.Enabled and not STUDIOS_OWN[layer.Name] and #itemsOf(layer) > 0 then
				add(layer, layer.Name)
			end
		end
		return found
	end

	local function find(name: string)
		local all = named()
		for _, alike in { function(text) return text end, string.lower } do
			for _, one in all do
				if alike(one.name) == alike(name) then
					return one.panel, one.name
				end
			end
		end
		local names = {}
		for index, one in all do
			names[index] = one.name
		end
		error(`No plugin has a panel called "{name}". There are: {table.concat(names, ", ")}`, 0)
	end

	local function open(panel, name: string)
		panel.Enabled = true
		local function hasRoom(): boolean
			return panel.AbsoluteSize.X > 1 and panel.AbsoluteSize.Y > 1
		end
		if not within(APPEAR_SECONDS, hasRoom) then
			error(`Studio shows nothing of the panel "{name}"; drag it out of the others in Studio or make its window larger`, 0)
		end
	end

	local function linesOf(panel, all: boolean?): ({ string }, number)
		local lines, away = {}, 0
		for _, item in itemsOf(panel) do
			if not item.inView and not all then
				away += 1
			elseif #lines < MOST_LINES then
				table.insert(lines, lineOf(item))
			end
		end
		return lines, away
	end

	-- The one that has the name or the text `wanted`; one that takes input
	-- before one that only says it.
	local function locate(panel, wanted: string): any
		local items = itemsOf(panel)
		for _, item in items do
			if item.name == wanted then
				return item.object
			end
		end
		for _, takes in { true, false } do
			local saying, names = {}, {}
			for _, item in items do
				if (item.text == wanted or item.object.Name == wanted) and takesInput(item.object) == takes then
					table.insert(saying, item.object)
					table.insert(names, item.name)
				end
			end
			if #saying > 1 then
				error(`{#saying} are called "{wanted}"; name one: {table.concat(names, ", ", 1, math.min(#names, MOST_NAMED))}`, 0)
			elseif #saying == 1 then
				return saying[1]
			end
		end
		local ok, object = pcall(context.resolve, panel, wanted)
		object = if ok then object else panel:FindFirstChild(wanted, true)
		return if object and object:IsA("GuiObject") then object else nil
	end

	local function changedLines(before: { string }, after: { string }): { string }
		local changed, had, has = {}, {}, {}
		for _, line in before do
			had[line] = true
		end
		for _, line in after do
			has[line] = true
			if not had[line] then
				table.insert(changed, line)
			end
		end
		local shown = `\n{table.concat(after, "\n")}`
		for _, line in before do
			local name = string.match(line, "^(.-) [%[\"]") or line
			if not has[line] and not string.find(shown, `\n{name} `, 1, true) then
				table.insert(changed, `{name} is gone`)
			end
		end
		return changed
	end

	local function play(panel, name: string, actions, hits: { string })
		local canvas = canvasOf(panel)
		local input = if panel and panel:IsA("PluginGui")
			then UserInputService:CreateVirtualInput(panel)
			else UserInputService:CreateVirtualInput()
		local at: Vector2? = nil
		local clicked: any = nil

		local function there(wanted: string): any
			return if panel then locate(panel, wanted) else (context.world(wanted))
		end

		local function holds(condition: string): boolean
			if there(condition) then
				return true
			end
			for alternative in string.gmatch(condition, "[^|]+") do
				local met = true
				for _, part in string.split(alternative, " and ") do
					part = string.match(part, "^%s*(.-)%s*$")
					local gone = string.match(part, "^not (.+)$")
					met = met and (there(gone or part) == nil) == (gone ~= nil)
				end
				if met then
					return true
				end
			end
			return false
		end

		local function await(wanted: string, seconds: number): any
			if not panel then
				local instance, why = context.world(wanted)
				return instance or error(why, 0)
			end
			local object = within(seconds, function()
				return locate(panel, wanted)
			end)
			if object then
				return object
			end
			local names = {}
			for _, item in itemsOf(panel) do
				if takesInput(item.object) and #names < MOST_NAMED then
					table.insert(names, item.name)
				end
			end
			error(`"{name}" shows no "{wanted}". It takes input at: {table.concat(names, ", ")}`, 0)
		end

		local function point(wanted: string?, x: number?, y: number?): any
			if not wanted then
				at = if x then Vector2.new(x, y) else at
				if not at then
					error("Say where: a name the panel shows, or X,Y", 0)
				end
				return nil
			end
			local object = await(wanted, APPEAR_SECONDS)
			if not panel then
				local place = if object:IsA("PVInstance") then object:GetPivot().Position else nil
				local seen, inView = workspace.CurrentCamera:WorldToViewportPoint(place or error(`{wanted} has no place in the world`, 0))
				if not inView then
					error(`{wanted} is out of view: rbx l --edit "workspace.CurrentCamera.CFrame = CFrame.lookAt(FROM, {wanted}:GetPivot().Position)"`, 0)
				end
				at = Vector2.new(seen.X, seen.Y)
				return nil
			end
			context.intoView(object)
			at = middleOf(object, panel, canvas)
			if not at or not context.visible(object) then
				error(`"{wanted}" is there but not in view`, 0)
			end
			return object
		end

		local function move()
			input:SendMousePosition(at)
			task.wait()
		end

		local function hold(button: string, down: boolean)
			input:SendMouseButton(at, BUTTONS[button].input, down, 0)
			task.wait()
		end

		local function focused(): any
			for _, box in (panel or CoreGui):GetDescendants() do
				if box:IsA("TextBox") and box:IsFocused() then
					return box
				end
			end
			return nil
		end

		local function click(action)
			if action.optional and not there(action.path) then
				return
			end
			local object = point(action.path, action.x, action.y)
			local heard, connection = true, nil
			if object and object:IsA("GuiButton") then
				heard = false
				connection = object[BUTTONS[action.button].signal]:Connect(function()
					heard = true
				end)
			end
			move()
			if not panel then
				local ray = workspace.CurrentCamera:ViewportPointToRay(at.X, at.Y)
				local hit = workspace:Raycast(ray.Origin, ray.Direction * 10000)
				table.insert(hits, if hit then context.pathOf(hit.Instance) else "nothing")
			end
			hold(action.button, true)
			task.wait((action.holdMs or 0) / 1000)
			hold(action.button, false)
			within(HEAR_SECONDS, function()
				return heard
			end)
			if connection then
				connection:Disconnect()
			end
			if not heard then
				error(`"{action.path}" did not hear the click; something lies over it, or it takes none now`, 0)
			end
			clicked = object
		end

		local does = {
			click = click,
			["right-click"] = click,
			move = function(action)
				point(action.path, action.x, action.y)
				move()
			end,
			button = function(action)
				point(action.path, action.x, action.y)
				move()
				hold(action.button, action.down)
			end,
			scroll = function(action)
				point(action.path, action.x, action.y)
				move()
				input:SendPointerAction(at, { Wheel = action.delta })
				task.wait()
			end,
			drag = function(action)
				point(action.path, action.x, action.y)
				local from = at
				move()
				hold(action.button, true)
				point(action.toPath, action.toX, action.toY)
				local to, started = at, os.clock()
				repeat
					local share = math.min((os.clock() - started) * 1000 / math.max(action.ms, 1), 1)
					at = from:Lerp(to, share)
					move()
				until share == 1
				hold(action.button, false)
			end,
			wait = function(action)
				task.wait(action.ms / 1000)
			end,
			["wait-for"] = function(action)
				local met = within(action.ms / 1000, function()
					return holds(action.path)
				end)
				if not met then
					local shows = if panel then `. "{name}" shows: {table.concat(linesOf(panel), ", ", 1)}` else ""
					error(`Waited {action.ms / 1000} s for {action.path}{shows}`, 0)
				end
			end,
			key = function(action)
				input:SendKey(action.down, Enum.KeyCode[action.key], false)
				task.wait()
			end,
			text = function(action)
				local box = within(HEAR_SECONDS, focused)
				if not box then
					error("No text box has the focus; click one first", 0)
				end
				-- Of a box that was clicked for it, the text is written anew.
				if box == clicked then
					box.SelectionStart, box.CursorPosition = 1, #box.Text + 1
				end
				local arrived = false
				local connection = box:GetPropertyChangedSignal("Text"):Connect(function()
					arrived = true
				end)
				for _ = 1, 2 do
					input:SendTextInput(action.text)
					if within(HEAR_SECONDS, function() return arrived or box.Text == action.text end) then
						break
					end
				end
				connection:Disconnect()
			end,
		}
		for _, action in actions do
			local ok, why = pcall(does[action.type], action)
			if not ok then
				error(if #actions > 1 then `Action {action.step}: {why}` else why, 0)
			end
			if action.type ~= "wait" and action.type ~= "click" then
				clicked = nil
			end
		end
	end

	function plugins.panels()
		local panels = {}
		for index, one in named() do
			panels[index] = { name = one.name, open = one.panel.Enabled }
		end
		return { ok = true, panels = panels }
	end

	-- Opens a panel, does what is asked in it and tells what it shows, or after
	-- input what changed in it.
	function plugins.panel(params)
		if params.panel == VIEW and params.actions then
			local hits = {}
			play(nil, VIEW, params.actions, hits)
			return { ok = true, panel = VIEW, hits = if #hits > 0 then hits else nil }
		end
		local panel, name = find(params.panel)
		if params.close then
			panel.Enabled = false
			return { ok = true, panel = name, closed = true }
		end
		open(panel, name)
		local answer: any = { ok = true, panel = name, width = panel.AbsoluteSize.X, height = panel.AbsoluteSize.Y }
		if not params.actions then
			answer.shows, answer.away = linesOf(panel, params.all)
			return answer
		end
		local before = linesOf(panel, true)
		local ok, why
		if panel:IsA("ScreenGui") then
			-- Studio takes no virtual input in CoreGui.
			local player = Players.LocalPlayer
			local order = panel.DisplayOrder
			context.move(panel, if player and RunService:IsRunning() then player.PlayerGui else StarterGui)
			panel.DisplayOrder = 1000000
			task.wait()
			ok, why = pcall(play, panel, name, params.actions, {})
			panel.DisplayOrder = order
			context.move(panel, CoreGui)
		else
			ok, why = pcall(play, panel, name, params.actions, {})
		end
		if not ok then
			error(why, 0)
		end
		local after = linesOf(panel, true)
		within(SETTLE_SECONDS, function()
			task.wait(0.1)
			local now = linesOf(panel, true)
			local still = table.concat(now, "\n") == table.concat(after, "\n")
			after = now
			return still
		end)
		answer.open = panel.Enabled and panel.Parent ~= nil
		answer.changed = changedLines(before, after)
		return answer
	end

	-- A copy of a panel to stand in the 3D view for a picture, in a frame of its
	-- name.
	function plugins.copy(wanted: string)
		local panel, name = find(wanted)
		open(panel, name)
		local size = panel.AbsoluteSize
		local copy = Instance.new("ScreenGui")
		copy.IgnoreGuiInset = true
		copy.DisplayOrder = 1000000
		copy.ZIndexBehavior = panel.ZIndexBehavior
		local frame = Instance.new("Frame")
		frame.Name = "Panel"
		frame.Size = UDim2.fromOffset(size.X, size.Y)
		frame.BorderSizePixel = 0
		frame.ClipsDescendants = true
		if panel:IsA("PluginGui") then
			frame.BackgroundColor3 = settings().Studio.Theme:GetColor(Enum.StudioStyleGuideColor.MainBackground)
			local view = workspace.CurrentCamera.ViewportSize
			local scale = Instance.new("UIScale")
			scale.Scale = math.min(1, view.X / size.X, view.Y / size.Y)
			scale.Parent = frame
		else
			frame.BackgroundTransparency = 1
		end
		for _, child in panel:GetChildren() do
			local twin = child:Clone()
			if twin then
				twin.Parent = frame
			end
		end
		frame.Parent = copy
		return copy
	end

	return plugins
end

return BridgePlugins
