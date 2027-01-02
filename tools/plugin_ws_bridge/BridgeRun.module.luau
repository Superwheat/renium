-- What a chunk runs with, in the Edit window and in Play: its `print`, the form
-- its values travel in and where it stands. The bridge clones this module next
-- to its Play runners, so there it runs in the game's own Luau.
local HttpService = game:GetService("HttpService")
local BridgeValueCodec = require(script.Parent.BridgeValueCodec)

-- What is kept of the first and of the last lines a chunk prints, each counted
-- with the JSON around it.
local OUTPUT_BYTES = 1024 * 1024
local LINE_BYTES = 40
local LONGEST_DRAG = 8
local BridgeRun = {}

-- Whether Studio still has the button held after the longest drag: it does not
-- hear of every release outside its window.
local stays = false

-- What a person drags in the 3D view is one step of Studio's undo only where
-- nothing else goes into the history meanwhile, and what moves under their mouse
-- is not where they see it. So this waits until they let go.
function BridgeRun.awaitDrag()
	local input = game:GetService("UserInputService")
	local function isHeld()
		return input:IsMouseButtonPressed(Enum.UserInputType.MouseButton1)
	end
	if stays or not isHeld() then
		stays = stays and isHeld()
		return
	end
	local deadline = os.clock() + LONGEST_DRAG
	repeat
		task.wait()
		stays = isHeld()
	until not stays or os.clock() > deadline
	-- Their step ends in the frame in which they let go.
	task.wait()
end

-- Runs `callback`, which may not yield, without a trace in Studio's undo. The
-- native helper acts on the two tokens; without it the changes are recorded.
function BridgeRun.withoutUndo(callback)
	local history = game:GetService("ChangeHistoryService")
	local paused =
		pcall(history.FinishRecording, history, "__ReniumPause", Enum.FinishRecordingOperation.Cancel)
	local results = table.pack(pcall(callback))
	if paused then
		pcall(history.FinishRecording, history, "__ReniumResume", Enum.FinishRecordingOperation.Commit)
	end
	if not results[1] then
		error(results[2], 0)
	end
	return table.unpack(results, 2, results.n)
end

-- Whether the native helper knows that what somebody presses in Studio goes to
-- no game.
function BridgeRun.isNobodyPlaying(): boolean
	local history = game:GetService("ChangeHistoryService")
	return (pcall(history.FinishRecording, history, "__ReniumPlays", Enum.FinishRecordingOperation.Cancel))
end

-- Asks the native helper about what Studio keeps of a place that was changed
-- since it was saved. Says whether it could.
local function mark(action: string): boolean
	local history = game:GetService("ChangeHistoryService")
	return (pcall(history.FinishRecording, history, `__ReniumMark:{action}`, Enum.FinishRecordingOperation.Cancel))
end

-- In a saved place the helper finds it by two changes and two more. Nobody
-- listens to what comes into this service.
local function learnMark(): boolean
	local thing = Instance.new("Folder")
	local function comesAndGoes()
		thing.Parent = game:GetService("Debris")
		thing.Parent = nil
	end
	if not mark("take") then
		return false
	end
	BridgeRun.withoutUndo(comesAndGoes)
	if not mark("find") then
		return false
	end
	BridgeRun.withoutUndo(comesAndGoes)
	return mark("prove")
end

-- Runs `callback`, which may not yield and whose change is taken back later the
-- same way: no undo has it, and a saved place stays saved, so that Studio does
-- not ask to save it.
function BridgeRun.withoutTrace(callback)
	local kept = mark("keep") or learnMark() and mark("keep")
	local results = table.pack(pcall(BridgeRun.withoutUndo, callback))
	if kept then
		mark("back")
	end
	if not results[1] then
		error(results[2], 0)
	end
	return table.unpack(results, 2, results.n)
end

function BridgeRun.escapeSegment(name)
	return (string.gsub(name, "[\\%.%[%]]", function(character)
		return "\\" .. character
	end))
end

-- `game.Workspace.Door[2]`: every name on the way, numbered where siblings share it
-- or where it is empty.
function BridgeRun.pathOf(instance)
	local parts = {}
	local current = instance
	while current ~= nil and current ~= game do
		local parent = current.Parent
		local ordinal = 0
		local duplicateCount = 0
		if parent then
			for _, sibling in ipairs(parent:GetChildren()) do
				if sibling.Name == current.Name then
					duplicateCount += 1
					if sibling == current then
						ordinal = duplicateCount
					end
				end
			end
		end
		local segment = BridgeRun.escapeSegment(current.Name)
		if duplicateCount > 1 or current.Name == "" and ordinal > 0 then
			segment ..= ("[%d]"):format(ordinal)
		end
		table.insert(parts, 1, segment)
		current = current.Parent
	end
	return "game." .. table.concat(parts, ".")
end

function BridgeRun.encode(value, depth, seen)
	depth = depth or 0
	if depth > 6 then
		return { _type = "Truncated", value = tostring(value) }
	end
	local valueType = typeof(value)
	if value == nil then
		return { _type = "Nil" }
	end
	if valueType == "boolean" or valueType == "string" then
		return value
	end
	if valueType == "number" then
		return BridgeValueCodec.encodeNumber(value)
	end
	if valueType == "Instance" then
		return {
			_type = "Instance",
			name = value.Name,
			className = value.ClassName,
			path = BridgeRun.pathOf(value),
		}
	end
	if valueType == "Vector2" then
		local components = BridgeValueCodec.encodeComponents(value.X, value.Y)
		return { _type = "Vector2", x = components[1], y = components[2] }
	end
	if valueType == "Vector3" then
		local components = BridgeValueCodec.encodeComponents(value.X, value.Y, value.Z)
		return { _type = "Vector3", x = components[1], y = components[2], z = components[3] }
	end
	if valueType == "Color3" then
		local components = BridgeValueCodec.encodeComponents(value.R, value.G, value.B)
		return { _type = "Color3", r = components[1], g = components[2], b = components[3] }
	end
	if valueType == "CFrame" then
		return { _type = "CFrame", components = BridgeValueCodec.encodeComponents(value:GetComponents()) }
	end
	if valueType == "UDim" then
		local components = BridgeValueCodec.encodeComponents(value.Scale, value.Offset)
		return { _type = "UDim", scale = components[1], offset = components[2] }
	end
	if valueType == "UDim2" then
		local components =
			BridgeValueCodec.encodeComponents(value.X.Scale, value.X.Offset, value.Y.Scale, value.Y.Offset)
		return {
			_type = "UDim2",
			xScale = components[1],
			xOffset = components[2],
			yScale = components[3],
			yOffset = components[4],
		}
	end
	if valueType == "Rect" then
		local components = BridgeValueCodec.encodeComponents(value.Min.X, value.Min.Y, value.Max.X, value.Max.Y)
		return {
			_type = "Rect",
			minX = components[1],
			minY = components[2],
			maxX = components[3],
			maxY = components[4],
		}
	end
	if valueType == "NumberRange" then
		local components = BridgeValueCodec.encodeComponents(value.Min, value.Max)
		return { _type = "NumberRange", min = components[1], max = components[2] }
	end
	if valueType == "BrickColor" then
		return { _type = "BrickColor", number = value.Number }
	end
	if valueType == "PhysicalProperties" then
		local components = BridgeValueCodec.encodeComponents(
			value.Density,
			value.Friction,
			value.Elasticity,
			value.FrictionWeight,
			value.ElasticityWeight
		)
		return {
			_type = "PhysicalProperties",
			density = components[1],
			friction = components[2],
			elasticity = components[3],
			frictionWeight = components[4],
			elasticityWeight = components[5],
			acousticAbsorption = BridgeValueCodec.encodeNumber(value.AcousticAbsorption),
		}
	end
	if valueType == "ColorSequence" then
		local keypoints = table.create(#value.Keypoints)
		for index, keypoint in ipairs(value.Keypoints) do
			local components =
				BridgeValueCodec.encodeComponents(keypoint.Time, keypoint.Value.R, keypoint.Value.G, keypoint.Value.B)
			keypoints[index] = {
				time = components[1],
				color = {
					_type = "Color3",
					r = components[2],
					g = components[3],
					b = components[4],
				},
			}
		end
		return { _type = "ColorSequence", keypoints = keypoints }
	end
	if valueType == "NumberSequence" then
		local keypoints = table.create(#value.Keypoints)
		for index, keypoint in ipairs(value.Keypoints) do
			local components = BridgeValueCodec.encodeComponents(keypoint.Time, keypoint.Value, keypoint.Envelope)
			keypoints[index] = {
				time = components[1],
				value = components[2],
				envelope = components[3],
			}
		end
		return { _type = "NumberSequence", keypoints = keypoints }
	end
	if valueType == "EnumItem" then
		return { _type = "EnumItem", value = tostring(value) }
	end
	if valueType == "table" then
		seen = seen or {}
		if seen[value] then
			return { _type = "Cycle", value = tostring(value) }
		end
		seen[value] = true

		local length, count, dense, named = #value, 0, true, true
		for key in pairs(value) do
			count += 1
			dense = dense and type(key) == "number" and key % 1 == 0 and key >= 1 and key <= length
			named = named and type(key) == "string" and key ~= "_type"
		end
		if dense and count == length then
			local out = table.create(length)
			for index = 1, length do
				out[index] = BridgeRun.encode(value[index], depth + 1, seen)
			end
			seen[value] = nil
			return out
		end

		if named then
			local out = {}
			for key, nested in pairs(value) do
				out[key] = BridgeRun.encode(nested, depth + 1, seen)
			end
			seen[value] = nil
			return out
		end

		local entries = table.create(count)
		for key, nested in pairs(value) do
			entries[#entries + 1] = {
				key = BridgeRun.encode(key, depth + 1, seen),
				value = BridgeRun.encode(nested, depth + 1, seen),
			}
		end
		seen[value] = nil
		return { _type = "Table", entries = entries }
	end
	return { _type = valueType, value = tostring(value) }
end

function BridgeRun.encodeAll(...)
	local values = table.pack(...)
	for index = 1, values.n do
		values[index] = BridgeRun.encode(values[index])
	end
	values.n = nil
	return values
end

local function showsItself(value)
	local meta = getmetatable(value)
	return type(value) ~= "table" or type(meta) == "table" and meta.__tostring ~= nil
end

local function printed(kind, ...)
	local values = table.pack(...)
	local parts, plain = table.create(values.n), true
	for index = 1, values.n do
		local isText = showsItself(values[index])
		parts[index] = if isText then tostring(values[index]) else BridgeRun.encode(values[index])
		plain = plain and isText
	end
	if plain then
		local message = table.concat(parts, "\t")
		return { type = kind, message = message }, #message + LINE_BYTES
	end
	return { type = kind, values = parts }, #HttpService:JSONEncode(parts) + LINE_BYTES
end

-- A `print` and a `warn` that keep their lines: the first ones and the last.
function BridgeRun.output()
	local first, last, sizes = {}, {}, {}
	local firstBytes, lastBytes, from, to = 0, 0, 1, 0
	local function writer(kind)
		return function(...)
			local entry, size = printed(kind, ...)
			if to == 0 and firstBytes + size <= OUTPUT_BYTES then
				firstBytes += size
				table.insert(first, entry)
				return
			end
			to += 1
			lastBytes += size
			last[to], sizes[to] = entry, size
			while lastBytes > OUTPUT_BYTES and from < to do
				lastBytes -= sizes[from]
				last[from], sizes[from] = nil, nil
				from += 1
			end
		end
	end
	return {
		print = writer("print"),
		warn = writer("warn"),
		lines = function()
			local all = table.clone(first)
			if from > 1 then
				table.insert(all, { type = "warn", message = `... {from - 1} lines left out here ...` })
			end
			return table.move(last, from, to, #all + 1, all)
		end,
	}
end

local function framesOf(trace)
	local frames = {}
	for _, line in string.split(trace, "\n") do
		if line ~= "" and not string.find(line, "Renium%.Bridge%w+:%d+") then
			table.insert(frames, line)
		end
	end
	return frames
end

-- The error handler of a chunk: the message and the lines it came through.
function BridgeRun.trace(message)
	local text = if showsItself(message) then tostring(message) else HttpService:JSONEncode(BridgeRun.encode(message))
	local frames = framesOf(debug.traceback("", 2))
	if #frames == 1 and string.sub(text, 1, #frames[1] + 1) == `{frames[1]}:` then
		return text
	end
	table.insert(frames, 1, text)
	return table.concat(frames, "\n")
end

-- Where a chunk that did not end is: its frames, and the name of the engine
-- function it waits in ("" for a method of an instance).
function BridgeRun.standing(thread)
	local frames = framesOf(debug.traceback(thread))
	if coroutine.status(thread) ~= "suspended" or #frames == 0 then
		return nil
	end
	local source, call = debug.info(thread, 0, "sn")
	local waits = source == "[C]" and not string.find(debug.info(thread, 1, "s") or "", "Renium%.Bridge%w+$")
	return { frames = frames, call = if waits then call else nil }
end

-- What the loops of a chunk call: a loop holds the frame as in a game script
-- until it has run for a whole slice, which the deferred call ends when this
-- resumption ends. Answers after how many turns the loop is to call again.
local function turnsOf(sliceSeconds, paused)
	local sliceStart, lastCheck, turns = nil, 0, 1
	local function endSlice()
		sliceStart, turns = nil, 1
	end
	return function()
		local now = os.clock()
		if sliceStart == nil then
			sliceStart, lastCheck = now, now
			task.defer(endSlice)
			return turns
		elseif now - sliceStart >= sliceSeconds and coroutine.isyieldable() then
			task.wait()
			paused.pauses = (paused.pauses or 0) + 1
			paused.seconds += os.clock() - now
			return 1
		end
		turns = math.clamp(turns * 0.001 // (now - lastCheck), 1, math.min(turns * 2, 64))
		lastCheck = now
		return turns
	end
end

-- What the script of a Play runner works with. The bridge reads the outcome
-- through `__ReniumCollect` once the runner carries `Done`, or when it stops it.
function BridgeRun.play(runner, sliceSeconds)
	local output, answered = BridgeRun.output(), false
	-- What goes on after the answer writes to the console, as a script does.
	local function writer(kept, console)
		return function(...)
			local write = if answered then console else kept
			write(...)
		end
	end
	local paused = { pauses = nil, seconds = 0 }
	local run = {
		state = {},
		print = writer(output.print, print),
		warn = writer(output.warn, warn),
		turns = turnsOf(sliceSeconds, paused),
	}
	local thread, unnamed, results, problem = nil, nil, nil, nil

	function run.names(load, wanted, ...)
		local values = table.pack(require(script.Parent.BridgePlayNames)(load, wanted, ...))
		unnamed = values[1]
		return table.unpack(values, 2, #wanted + 1)
	end

	function run.run(chunk)
		local collect = Instance.new("BindableFunction")
		collect.Name = "__ReniumCollect"
		collect.OnInvoke = function(isAnswer)
			answered = isAnswer
			return {
				done = runner:GetAttribute("Done") == true,
				results = results,
				error = problem,
				unnamed = unnamed,
				standing = if thread then BridgeRun.standing(thread) else nil,
				output = output.lines(),
				pauses = paused.pauses,
				pausedSeconds = paused.seconds,
				state = BridgeRun.encode(run.state),
			}
		end
		collect.Parent = runner
		thread = task.spawn(function()
			local ok, failed = xpcall(function()
				results = BridgeRun.encodeAll(chunk())
			end, BridgeRun.trace)
			problem = if ok then nil else failed
			runner:SetAttribute("Done", true)
		end)
	end
	return run
end

return BridgeRun
