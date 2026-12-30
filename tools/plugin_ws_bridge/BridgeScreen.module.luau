local BridgeScreen = {}

local RunService = game:GetService("RunService")

local STILL_FRAMES = 4
local STILL_SECONDS = 0.1
local LIMIT_SECONDS = 1.5
-- How long an input has to show its effects, beside the way to the server.
local ANSWER_SECONDS = 0.3
local SAMPLE_SECONDS = 0.5
local SAMPLING_SECONDS = 30
local RESTLESS_SECONDS = 20
local MOVER_SECONDS = 5
local BASELINE_FRAMES = 6
-- A timer is known after a few ticks; until the screen was followed this
-- long, a number that went one up or down is given time to do so again.
local KNOWN_SECONDS = 3
local TICK_SECONDS = 1.15
-- An input that was sent this long after `watch` waited for its target.
local LATE_SECONDS = 0.25
local MAX_STATS = 300
local MAX_OTHERS = 40
local MAX_LINES = 12
local MAX_WEAK_LINES = 4
local MAX_BUTTONS = 6
local MAX_SOUNDS = 4
local MAX_GONE = 4
local MAX_SELECTED = 24
local MAX_BETWEEN = 10
local NOTHING_SELECTED = "nothing"
local TEXT_CHARS = 40

-- The settings a picture of an element depends on, by what a change in one
-- is: `look` alone neither keeps the screen moving nor counts as an effect on
-- the element that was pressed.
local FIELDS = {
	{ key = "text", kind = "text", name = "Text" },
	{ key = "typed", kind = "typed" },
	{ key = "place", kind = "place" },
	{ key = "size", kind = "place" },
	{ key = "back", kind = "fade", name = "BackgroundTransparency" },
	{ key = "fade", kind = "fade", name = "Transparency" },
	{ key = "paint", kind = "look", name = "BackgroundColor3" },
	{ key = "tint", kind = "look", name = "Color3" },
	{ key = "image", kind = "look", name = "Image" },
}

local function excerpt(line: string, from: number): string
	local cut = if #line - from < TEXT_CHARS then #line + 1 else utf8.offset(line, 0, from + TEXT_CHARS)
	return `'{if from > 1 then "..." else ""}{string.sub(line, from, cut - 1)}{if cut <= #line then "..." else ""}'`
end

-- A way through several elements, which names what they all stand in only once.
local function wayOf(went: { string }): string
	local within
	for _, path in went do
		if path ~= NOTHING_SELECTED then
			within = within or path
			while string.sub(path, 1, #within) ~= within do
				within = string.match(within, "^(.*%.)[^.]+%.?$") or ""
			end
		end
	end
	local shared = string.match(within or "", "^.+%.$") or ""
	local steps = {}
	for index, path in went do
		steps[index] = if path == NOTHING_SELECTED then path else string.sub(path, #shared + 1)
	end
	if #steps > MAX_SELECTED then
		steps = { steps[1], `{#steps - MAX_SELECTED + 1} more`, table.unpack(steps, #steps - MAX_SELECTED + 3) }
	end
	return `{if shared == "" then "" else `in {string.sub(shared, 1, -2)}: `}{table.concat(steps, " -> ")}`
end

local function brief(value): string
	if type(value) == "string" then
		return excerpt((string.gsub(value, "%s+", " ")), 1)
	elseif type(value) == "number" then
		return tostring(math.round(value * 1000) / 1000)
	elseif typeof(value) == "Color3" then
		return "#" .. value:ToHex()
	elseif typeof(value) == "Vector3" then
		return `{math.round(value.X)},{math.round(value.Y)},{math.round(value.Z)}`
	end
	return tostring(value)
end

-- A long text starts at the word that differs.
local function transition(before, after): string
	if type(before) ~= "string" or type(after) ~= "string" then
		return `{brief(before)} -> {brief(after)}`
	end
	before, after = string.gsub(before, "%s+", " "), string.gsub(after, "%s+", " ")
	local from = 1
	if math.max(#before, #after) > TEXT_CHARS then
		local same = 0
		while same < #before and string.byte(before, same + 1) == string.byte(after, same + 1) do
			same += 1
		end
		local words = string.match(string.sub(before, 1, same), "^.* ") or ""
		from = if same - #words < TEXT_CHARS / 2 then #words + 1 else utf8.offset(before, 0, same + 1)
	end
	return `{excerpt(before, from)} -> {excerpt(after, from)}`
end

local function differs(before, after): boolean
	if typeof(before) == "Vector3" and typeof(after) == "Vector3" then
		return (after - before).Magnitude >= 1
	end
	return before ~= after
end

-- `0:59` and `Ends in 59 s` as one number.
local function counted(text: string): number
	local total = 0
	for digits in string.gmatch(text, "%d+") do
		total = total * 60 + tonumber(digits)
	end
	return total
end

local function keyOf(entry, kind: string): string
	local names = { kind }
	while entry do
		table.insert(names, entry.name)
		entry = entry.parent
	end
	return table.concat(names, "/")
end

function BridgeScreen.create(gui, followSounds, followed)
	local classes = {}
	local function classOf(object)
		local class = classes[object.ClassName]
		if class == nil then
			class = {
				layer = object:IsA("LayerCollector"),
				gui = object:IsA("GuiObject"),
				folder = object:IsA("Folder"),
				button = object:IsA("GuiButton"),
				group = object:IsA("CanvasGroup"),
				scrolls = object:IsA("ScrollingFrame"),
				picture = object:IsA("ViewportFrame") or object:IsA("VideoFrame"),
				ink = if object:IsA("TextLabel") or object:IsA("TextButton") or object:IsA("TextBox")
					then "Text"
					elseif object:IsA("ImageLabel") or object:IsA("ImageButton") then "Image"
					else nil,
			}
			classes[object.ClassName] = class
		end
		return class
	end

	local layersInWorld = {}

	-- What the player sees now: every element that is not hidden, in tree
	-- order, with whether it or something in it is drawn on the screen.
	local function look()
		local insetX, insetY, screen = gui.area()
		local state = { at = os.clock(), entries = {}, order = {}, inset = Vector2.new(insetX, insetY) }
		local visitChildren
		local function add(object, class, parent, inWorld)
			local entry: any = { object = object, class = class, parent = parent, name = object.Name, inWorld = inWorld }
			state.entries[object] = entry
			table.insert(state.order, entry)
			return entry
		end
		local function visit(object, class, parent, low, high)
			local entry = add(object, class, parent, parent.inWorld)
			local place, size = object.AbsolutePosition, object.AbsoluteSize
			entry.place, entry.size = place, size
			entry.back, entry.paint = object.BackgroundTransparency, object.BackgroundColor3
			local drawn = entry.back < 1 or class.picture
			if class.ink == "Text" then
				entry.text, entry.typed = object.ContentText, object.MaxVisibleGraphemes
				entry.fade, entry.tint = object.TextTransparency, object.TextColor3
				drawn = drawn or entry.text ~= "" and entry.fade < 1
			elseif class.ink == "Image" then
				entry.image, entry.fade, entry.tint = object.Image, object.ImageTransparency, object.ImageColor3
				drawn = drawn or entry.image ~= "" and entry.fade < 1
			elseif class.group then
				entry.fade = object.GroupTransparency
				if entry.fade >= 1 then
					entry.shown = false
					return false
				end
			end
			if not drawn and class.ink == nil then
				drawn = object:FindFirstChildOfClass("UIStroke") ~= nil
			end
			local far = place + size
			entry.drawn = drawn
				and size.X > 0
				and size.Y > 0
				and place.X < high.X
				and place.Y < high.Y
				and far.X > low.X
				and far.Y > low.Y
			if class.scrolls or object.ClipsDescendants then
				low, high = low:Max(place), high:Min(far)
			end
			entry.shown = visitChildren(object, entry, low, high) or entry.drawn
			return entry.shown
		end
		function visitChildren(object, parent, low, high): boolean
			local shown = false
			for _, child in object:GetChildren() do
				local class = classOf(child)
				if class.gui and parent and child.Visible then
					shown = visit(child, class, parent, low, high) or shown
				elseif class.layer and child.Enabled then
					local inWorld = gui.inWorld(child)
					local entry = add(child, class, parent, inWorld)
					local reach = Vector2.one * math.huge
					entry.shown =
						visitChildren(child, entry, if inWorld then -reach else low, if inWorld then reach else high)
					shown = entry.shown or shown
				elseif class.folder then
					shown = visitChildren(child, parent, low, high) or shown
				end
			end
			return shown
		end
		local corner = -state.inset
		visitChildren(gui.root(), nil, corner, corner + screen)
		for layer in layersInWorld do
			if layer.Enabled and layer:IsDescendantOf(workspace) then
				local entry = add(layer, classOf(layer), nil, true)
				entry.shown = visitChildren(layer, entry, Vector2.one * -math.huge, Vector2.one * math.huge)
			end
		end
		return state
	end

	-- The other characters in the world, whose health an input may change.
	local others = {}
	local function meetOthers()
		table.clear(others)
		local own, count = game:GetService("Players").LocalPlayer.Character, 0
		for _, humanoid in workspace:QueryDescendants("Humanoid") do
			local model = humanoid.Parent
			if model ~= own and count < MAX_OTHERS then
				count += 1
				others[`{gui.pathOf(model)} health`] = humanoid
			end
		end
	end

	local function listed(names, limit: number): { string }
		if #names > limit then
			local rest = #names - limit + 1
			names = table.move(names, 1, limit - 1, 1, {})
			table.insert(names, `+{rest} more`)
		end
		return names
	end

	local toldWrong = {}

	-- The sounds that begin and the prompts that are pressed from now on, and
	-- what is wrong with them, each fault once.
	local function listen()
		local from, start = os.clock(), 0
		local tell, stop = followSounds()
		local service, pressed, took, paths = game:GetService("ProximityPromptService"), {}, {}, {}
		-- A game may remove a prompt as soon as it is triggered.
		local function press(prompt)
			if paths[prompt] == nil then
				paths[prompt] = gui.pathOf(prompt)
				table.insert(pressed, prompt)
			end
		end
		local held = service.PromptButtonHoldBegan:Connect(press)
		local triggered = service.PromptTriggered:Connect(function(prompt)
			took[prompt] = true
			press(prompt)
		end)
		local heard = {}
		function heard.stop()
			stop()
			held:Disconnect()
			triggered:Disconnect()
		end
		function heard.forget()
			start = os.clock() - from
			table.clear(pressed)
			table.clear(took)
			table.clear(paths)
		end
		function heard.addPrompts(lines)
			for _, prompt in pressed do
				table.insert(lines, if took[prompt]
					then `triggered {paths[prompt]}`
					else `{paths[prompt]} was let go too early; it takes \`hold {prompt.KeyboardKeyCode.Name} {math.ceil(prompt.HoldDuration * 1000) + 200}\``)
			end
		end
		function heard.addSounds(lines)
			local sounds, faults = tell(start, math.huge, true)
			local wrong = {}
			for _, fault in faults do
				local known = string.gsub(string.gsub(fault, " %([^%(]*%)$", ""), "[%d%.]+", "")
				if not toldWrong[known] then
					toldWrong[known] = true
					table.insert(wrong, fault)
				end
			end
			for index, said in { sounds, wrong } do
				if #said > 0 then
					table.insert(lines, `{if index == 1 then "played" else "wrong with the sounds:"} {table.concat(listed(said, MAX_SOUNDS), "; ")}`)
				end
			end
		end
		return heard
	end

	local function stats()
		local player = game:GetService("Players").LocalPlayer
		local values, count = {}, 0
		local function add(name, value)
			count += 1
			if count <= MAX_STATS then
				values[name] = value
			end
		end
		for name, value in player:GetAttributes() do
			if name == "_ReniumFacing" then continue end
			add(`me@{name}`, value)
		end
		local function addValues(object, path)
			if object:IsA("ValueBase") then
				add(path, object.Value)
			end
			for _, child in object:GetChildren() do
				addValues(child, `{path}.{child.Name}`)
			end
		end
		for _, child in player:GetChildren() do
			if child.Name == "leaderstats" or child:IsA("Folder") or child:IsA("ValueBase") then
				addValues(child, `me.{child.Name}`)
			end
		end
		local character = player.Character
		if character then
			local humanoid = character:FindFirstChildOfClass("Humanoid")
			local tool = character:FindFirstChildOfClass("Tool")
			values.Character = character:GetPivot().Position
			values["Character.Humanoid.Health"] = humanoid and humanoid.Health
			values["Character tool"] = tool and tool.Name
		end
		values["the camera follows"] = followed(workspace.CurrentCamera)
		for name, humanoid in others do
			-- What was killed goes too, and says so by its health.
			values[name] = if humanoid:IsDescendantOf(workspace) or humanoid.Health <= 0 then humanoid.Health else "gone"
		end
		return values
	end

	-- What differs from `before` to `after`. An element the game built anew
	-- under the same name is the one it replaced.
	local function changesBetween(before, after)
		local found, replaced, kept = {}, {}, {}
		for _, old in before.order do
			if after.entries[old.object] == nil then
				local key = keyOf(old, "")
				replaced[key] = replaced[key] or {}
				table.insert(replaced[key], old)
			end
		end
		for _, entry in after.order do
			local old = before.entries[entry.object]
			if old == nil and next(replaced) then
				local same = replaced[keyOf(entry, "")]
				old = if same then table.remove(same, 1) else nil
				kept[old or entry] = true
			end
			local was = old and old.shown or false
			if was ~= entry.shown then
				table.insert(found, { kind = "shown", entry = entry, old = old })
			elseif was then
				for _, field in FIELDS do
					if entry[field.key] ~= old[field.key] and not (entry.inWorld and field.kind ~= "text") then
						table.insert(found, { kind = field.kind, entry = entry, old = old, field = field })
					end
				end
			end
		end
		for _, old in before.order do
			if old.shown and after.entries[old.object] == nil and not kept[old] then
				table.insert(found, { kind = "shown", old = old })
			end
		end
		for _, change in found do
			change.key = keyOf(change.entry or change.old, change.kind)
		end
		return found
	end

	local restlessUntil = {}
	local function isRestless(key: string): boolean
		return (restlessUntil[key] or 0) > os.clock()
	end

	local sampling, samplingSince, samplingUntil = false, 0, 0
	local quietFrom = 0

	-- Follows the screen between requests and remembers what keeps changing by
	-- itself: a timer, a shine, a counter.
	local function keepSampling()
		samplingUntil = os.clock() + SAMPLING_SECONDS
		if sampling then
			return
		end
		sampling, samplingSince = true, os.clock()
		task.spawn(function()
			local times = {}
			local function note(key)
				local now = os.clock()
				local seen = times[key] or {}
				times[key] = seen
				table.insert(seen, now)
				while now - seen[1] > RESTLESS_SECONDS do
					table.remove(seen, 1)
				end
				if #seen >= 3 and now - seen[1] >= 1 then
					restlessUntil[key] = now + RESTLESS_SECONDS
				end
			end
			local previous, held = look(), stats()
			while os.clock() < samplingUntil do
				task.wait(SAMPLE_SECONDS)
				if gui.root() == nil then
					break
				end
				local current, holds = look(), stats()
				if previous.at > quietFrom then
					local noted = {}
					for _, change in changesBetween(previous, current) do
						if change.kind ~= "look" and not noted[change.key] then
							noted[change.key] = true
							note(change.key)
						end
					end
					local character = game:GetService("Players").LocalPlayer.Character
					local humanoid = character and character:FindFirstChildOfClass("Humanoid")
					local walks = humanoid ~= nil and humanoid.MoveDirection.Magnitude > 0
					for name, value in holds do
						if differs(held[name], value) and not (walks and name == "Character") then
							note(name)
						end
					end
				end
				previous, held = current, holds
			end
			sampling = false
		end)
	end

	local function movementBetween(before, after)
		local moved = {}
		for _, change in changesBetween(before, after) do
			if change.kind ~= "look" and not isRestless(change.key) then
				table.insert(moved, change)
			end
		end
		return moved
	end

	local function pathOfEntry(entry): string
		if entry.object.Parent then
			return gui.pathOf(entry.object)
		end
		local names = {}
		local current = entry
		while current do
			table.insert(names, 1, current.name)
			current = current.parent
		end
		return table.concat(names, ".")
	end

	local watched
	local function within(object, scope): boolean
		return scope ~= nil and (object == scope or object:IsDescendantOf(scope))
	end

	local function placeText(entry, inset): string
		local center = entry.place + inset + entry.size / 2
		return `{math.round(entry.size.X)}x{math.round(entry.size.Y)}@{math.round(center.X)},{math.round(center.Y)}`
	end

	-- What an input did since `watch`: the lines that say it, and the element
	-- that was pressed when only its look changed.
	local function effects(after, held)
		local shown, texts, weak, restless, ownLook = {}, {}, {}, {}, nil
		for _, change in changesBetween(watched.state, after) do
			local entry = change.entry or change.old
			if isRestless(change.key) or change.kind == "typed" then
				if change.kind == "text" then
					table.insert(restless, `{pathOfEntry(entry)}.Text {transition(change.old.text, entry.text)}`)
				end
			elseif change.kind == "shown" then
				-- Roblox's own chat fades out while nobody uses it.
				local opens = change.entry and change.entry.shown
				if opens or not string.find(change.key, "ParentFrame/Frame/Chat$") then
					table.insert(shown, change)
				end
			elseif change.kind == "text" then
				table.insert(texts, change)
			elseif within(entry.object, gui.lastPress.object) then
				ownLook = gui.lastPress.object
			elseif
				not within(entry.object, watched.pressed)
				and (change.kind ~= "place" or placeText(change.old, after.inset) ~= placeText(entry, after.inset))
			then
				table.insert(weak, change)
			end
		end
		local values, gone = {}, {}
		local function compare(name, before, now)
			if others[name] and now == "gone" then
				table.insert(gone, (string.gsub(name, " health$", "")))
			elseif differs(before, now) then
				table.insert(if isRestless(name) then restless else values, `{name} {transition(before, now)}`)
			end
		end
		for name, value in held do
			compare(name, watched.stats[name], value)
		end
		for name, value in watched.stats do
			if held[name] == nil then
				compare(name, value, nil)
			end
		end
		table.sort(values)
		table.sort(gone)
		local menu = gui.menuOpen()
		return {
			shown = shown,
			texts = texts,
			weak = weak,
			values = values,
			gone = gone,
			restless = restless,
			ownLook = ownLook,
			menu = if menu ~= watched.menu then menu else nil,
		}
	end

	local function promptSince(before): string?
		local open = gui.prompts()
		for layer, buttons in open do
			if not before[layer] then
				return `a Roblox prompt opened over the game with {buttons}; \`inp press BUTTON\` or \`inp dismiss\` answers it`
			end
		end
		for layer in before do
			if not open[layer] then
				return "the Roblox prompt closed"
			end
		end
		return nil
	end

	-- What a gamepad has selected, where its virtual cursor is, and whether the
	-- one or the other changed.
	local function selection(): (string?, boolean)
		local went, cursor, told = watched.selected, watched.cursor, {}
		local reselected, switched = #went > 1, #cursor > 1
		local inUse, on = gui.padInUse(), cursor[#cursor] == "on"
		if reselected then
			table.insert(told, `selected {wayOf(went)}`)
		elseif inUse and (not on or went[1] ~= NOTHING_SELECTED) then
			table.insert(told, `selected {went[1]}, as before`)
		end
		if inUse or on or switched then
			table.insert(told, `virtual cursor {table.concat(cursor, " -> ")}{if on then ` {gui.cursorPlace()}` else ""}`)
		end
		return if #told > 0 then table.concat(told, "; ") else nil, reselected or switched
	end

	-- Finds out whether the numbers that went one up or down since `watch` do
	-- so by themselves, while the screen was not followed long enough to know.
	local function awaitTicks(state)
		if sampling and os.clock() - samplingSince >= KNOWN_SECONDS then
			return
		end
		local ticking = {}
		for _, change in changesBetween(watched.state, state) do
			if
				change.kind == "text"
				and not isRestless(change.key)
				and math.abs(counted(change.entry.text) - counted(change.old.text)) == 1
			then
				ticking[change.entry] = change.key
			end
		end
		local deadline = os.clock() + TICK_SECONDS
		while next(ticking) and os.clock() < deadline do
			RunService.Heartbeat:Wait()
			for entry, key in ticking do
				if entry.object.ContentText ~= entry.text then
					restlessUntil[key] = os.clock() + RESTLESS_SECONDS
					ticking[entry] = nil
				end
			end
		end
	end

	local givenUp = {}
	local function loadingImages(state)
		local loading = {}
		for _, entry in state.order do
			if entry.drawn and entry.image and entry.image ~= "" and not givenUp[entry.object] then
				if gui.imageState(entry.object) == "pending" then
					table.insert(loading, entry)
				end
			end
		end
		return loading
	end

	-- Waits until nothing on the screen moves but what does so by itself and
	-- its images are loaded, and returns the state it stopped in with the paths
	-- of what kept it waiting. An input gets time to show an effect first.
	local function settle(answers: boolean)
		local since = os.clock()
		if answers and (gui.lastPress.at or 0) > watched.state.at then
			since = gui.lastPress.at
		end
		local answered = since + ANSWER_SECONDS + game:GetService("Players").LocalPlayer:GetNetworkPing()
		local deadline = os.clock() + LIMIT_SECONDS
		local state = look()
		local stillAt, frames, moved = state.at, 0, {}
		local waiting
		repeat
			RunService.Heartbeat:Wait()
			local current = look()
			local movement = movementBetween(state, current)
			state = current
			if #movement > 0 then
				moved, stillAt, frames = movement, current.at, 0
			else
				frames += 1
			end
			waiting = frames < STILL_FRAMES or current.at - stillAt < STILL_SECONDS
			if not waiting then
				moved = {}
				-- The Roblox menu takes longer than that to close.
				waiting = answers and (current.at < answered or (watched.menu and gui.menuOpen()))
				if not waiting then
					moved = loadingImages(state)
					waiting = #moved > 0
				end
			end
		until not waiting or current.at >= deadline
		local names, among = {}, {}
		for _, change in moved do
			among[change.entry or change.old or change] = true
		end
		for _, change in moved do
			local entry = change.entry or change.old or change
			if change.key then
				restlessUntil[change.key] = os.clock() + MOVER_SECONDS
			else
				givenUp[entry.object] = true
			end
			if among[entry] and not (entry.parent and among[entry.parent]) then
				among[entry] = nil
				table.insert(names, if change.key then pathOfEntry(entry) else `{pathOfEntry(entry)} (image loading)`)
			end
		end
		return state, if answers then stats() else nil, if #names > 0 then listed(names, 4) else nil
	end

	-- What one press opened or closed and a later one put back: the screen looks
	-- as before, and both did their work.
	local function addReturned(after, add)
		local told = {}
		for _, state in watched.between do
			local covered = {}
			for _, change in changesBetween(watched.state, state) do
				if change.kind ~= "shown" then
					continue
				end
				local opens = change.entry ~= nil and change.entry.shown
				local entry = if opens then change.entry else change.old
				covered[entry] = true
				local last = after.entries[entry.object]
				local isBack = (last ~= nil and last.shown) ~= opens
				if isBack and not (entry.parent and covered[entry.parent]) and not told[entry.object] and not isRestless(change.key) then
					told[entry.object] = true
					local path = pathOfEntry(entry)
					add(1, entry, if opens then `opened {path} and closed it again` else `closed {path} and opened it again`)
				end
			end
		end
	end

	local function describe(found, after): any
		local steps, depth = {}, 0
		local current = gui.lastPress.object
		while current do
			steps[current] = depth
			depth += 1
			current = current.Parent
		end
		local lines = {}
		local function add(rank: number, entry, text: string)
			local away, holder = 0, entry
			while holder and steps[holder.object] == nil do
				away += 1
				holder = holder.parent
			end
			table.insert(lines, {
				rank = rank,
				away = away + (if holder then steps[holder.object] else depth),
				index = #lines,
				text = text,
			})
		end

		local covered, groups, siblings = {}, {}, { opened = {}, closed = {} }
		for _, change in found.shown do
			local opens = change.entry ~= nil and change.entry.shown
			local entry, other = change.entry, change.old
			if not opens then
				entry, other = change.old, change.entry
			end
			if entry.parent and covered[entry.parent] then
				covered[entry] = true
			elseif other == nil or entry.drawn or entry.place ~= other.place or entry.size ~= other.size then
				covered[entry] = true
				local verb = if opens then "opened" else "closed"
				local group = siblings[verb][entry.parent or false]
				if group == nil then
					group = { verb = verb, entries = {}, names = {} }
					siblings[verb][entry.parent or false] = group
					table.insert(groups, group)
				end
				table.insert(group.entries, entry)
				table.insert(group.names, entry.name)
			end
		end
		for _, group in groups do
			local first = group.entries[1]
			if #group.entries > 3 then
				local holder = if first.parent then pathOfEntry(first.parent) else "PlayerGui"
				add(1, first, `{group.verb} {#group.entries} in {holder}: {table.concat(listed(group.names, 5), ", ")}`)
				continue
			end
			for _, entry in group.entries do
				local path = pathOfEntry(entry)
				local label = if entry.object.Parent then gui.label(entry.object) else entry.text
				local text = `{group.verb} {path}`
				if label and label ~= "" and label ~= entry.name then
					text ..= ` {brief(label)}`
				end
				if group.verb == "opened" then
					local buttons = {}
					for _, inner in after.order do
						if inner.class.button and inner.shown and inner ~= entry and inner.object:IsDescendantOf(entry.object) then
							table.insert(buttons, (string.gsub(pathOfEntry(inner), "^" .. string.gsub(path, "%p", "%%%0") .. "%.", "")))
						end
					end
					if #buttons > 0 then
						text ..= `; buttons: {table.concat(listed(buttons, MAX_BUTTONS), ", ")}`
					end
				end
				add(1, entry, text)
			end
		end
		addReturned(after, add)
		for _, change in found.texts do
			add(1, change.entry, `{pathOfEntry(change.entry)}.Text: {transition(change.old.text, change.entry.text)}`)
		end
		local strong = #lines
		local moved = {}
		for _, change in found.weak do
			local entry, old = change.entry, change.old
			if change.kind == "place" then
				if not moved[entry] and not (entry.parent and moved[entry.parent]) then
					add(2, entry, `{pathOfEntry(entry)} {placeText(old, after.inset)} -> {placeText(entry, after.inset)}`)
				end
				moved[entry] = true
			else
				local name, key = change.field.name, change.field.key
				if key == "fade" or key == "tint" then
					name = `{if entry.class.group then "Group" else entry.class.ink}{name}`
				end
				add(2, entry, `{pathOfEntry(entry)}.{name} {transition(old[key], entry[key])}`)
			end
		end
		table.sort(lines, function(a, b)
			if a.rank ~= b.rank then
				return a.rank < b.rank
			elseif a.away ~= b.away then
				return a.away < b.away
			end
			return a.index < b.index
		end)
		local texts = {}
		for index, line in lines do
			if line.rank == 1 or strong == 0 or index - strong <= MAX_WEAK_LINES then
				table.insert(texts, line.text)
			end
		end
		local values = listed(found.values, MAX_LINES // 2)
		watched.heard.addPrompts(values)
		texts = listed(texts, MAX_LINES - #values)
		table.move(values, 1, #values, #texts + 1, texts)
		-- What chance has a part in takes no line from the rest.
		if #found.gone > 0 then
			table.insert(texts, `gone from the world: {table.concat(listed(found.gone, MAX_GONE), ", ")}`)
		end
		watched.heard.addSounds(texts)
		-- What the menu brings along would pass for a prompt.
		local over = if found.menu == nil then promptSince(watched.prompts)
			elseif found.menu then `a Roblox menu opened over the game and has the keyboard; {gui.menuWay}`
			else "the Roblox menu closed"
		if over then
			table.insert(texts, 1, over)
		end
		local selected, reselected = selection()
		if #texts > 0 or reselected then
			table.insert(texts, selected)
			return texts
		end
		local turned = (workspace.CurrentCamera.CFrame.LookVector - watched.facing).Magnitude > 0.01
		local nothing = if turned then "only the camera turned"
			elseif found.ownLook then `nothing but the look of {gui.pathOf(found.ownLook)}`
			elseif #found.restless > 0 then `nothing but what changes by itself: {table.concat(listed(found.restless, 4), "; ")}`
			else "nothing on screen or on the player"
		return if selected then `{nothing}; {selected}` else nothing
	end

	local following = {}
	local function follow(read: () -> string, onChange): { string }
		local went = { read() }
		local connection = onChange(function()
			local now = read()
			if now ~= went[#went] then
				table.insert(went, now)
			end
		end)
		table.insert(following, connection)
		return went
	end

	local function forget()
		if watched then
			watched.heard.stop()
			for _, connection in following do
				connection:Disconnect()
			end
			table.clear(following)
			watched = nil
		end
	end

	local function watch(paths)
		forget()
		local fresh = not sampling or os.clock() - samplingSince < 3 * SAMPLE_SECONDS
		quietFrom = os.clock() + SAMPLING_SECONDS
		table.clear(layersInWorld)
		for _, path in paths do
			local target = gui.find({ path = path })
			local layer = if target then gui.layerOf(target) else nil
			if layer and layer:IsDescendantOf(workspace) then
				layersInWorld[layer] = true
			end
		end
		meetOthers()
		local state = look()
		if fresh then
			local moves = {}
			for _ = 1, BASELINE_FRAMES do
				RunService.Heartbeat:Wait()
				local current = look()
				local moved = {}
				for _, change in changesBetween(state, current) do
					if not moved[change.key] then
						moved[change.key] = true
						moves[change.key] = (moves[change.key] or 0) + 1
					end
				end
				state = current
			end
			for key, count in moves do
				if count >= BASELINE_FRAMES / 2 then
					restlessUntil[key] = os.clock() + MOVER_SECONDS
				end
			end
		end
		watched = {
			state = state,
			stats = stats(),
			facing = workspace.CurrentCamera.CFrame.LookVector,
			menu = gui.menuOpen(),
			prompts = gui.prompts(),
			selected = follow(gui.selected, gui.onSelected),
			cursor = follow(gui.cursor, gui.onCursor),
			pressed = gui.lastPress.object,
			heard = listen(),
			between = {},
		}
		gui.lastPress.object = nil
		local presses = 0
		-- What came while the first press waited for its target is no effect of it.
		gui.lastPress.begins = function()
			presses += 1
			if watched == nil or presses > MAX_BETWEEN then
				gui.lastPress.begins = nil
			elseif presses > 1 then
				table.insert(watched.between, look())
			elseif os.clock() - watched.state.at > LATE_SECONDS and (gui.lastPress.at or 0) < watched.state.at then
				watched.state, watched.stats, watched.prompts = look(), stats(), gui.prompts()
				watched.heard.forget()
			end
		end
	end

	-- One request reads the screen in this order: `watch` keeps it for the next
	-- request to compare with, `wait` waits for a condition, `settle` until it is
	-- still, `changed` says what an input did since `watch`, `read` reads paths.
	local function respond(params)
		if gui.root() == nil then
			return { ok = false, error = "PlayerGui is not available" }
		end
		local result: any = { ok = true }
		if params.watch then
			watch(params.watch)
			keepSampling()
			return result
		end
		if params.wait then
			local deadline = os.clock() + params.seconds
			local polls = 0
			repeat
				if polls > 0 then
					RunService.Heartbeat:Wait()
				end
				polls += 1
				local met, state, missing, several = gui.meets(params.wait)
				result.met, result.state = met ~= nil, state
				result.missing = if met or several then nil else missing
				if polls == 1 and params.first and missing then
					if met then
						result.note = `it was not there before either: {missing.problem}`
					elseif missing.unrooted then
						result.unrooted = missing.unrooted
						return result
					end
				end
			until result.met or os.clock() >= deadline
			if not result.met then
				return result
			end
		end
		if params.settle then
			local answers = params.changed == true and watched ~= nil
			local state, held
			state, held, result.stillMoving = settle(answers)
			if answers then
				awaitTicks(state)
				result.changed = describe(effects(state, held), state)
				forget()
			end
			quietFrom = os.clock() + 1
			keepSampling()
		end
		if params.read then
			result.values = {}
			for _, path in params.read do
				result.values[path] = gui.read(path)
			end
		end
		return result
	end
	return respond, keepSampling
end

return BridgeScreen
