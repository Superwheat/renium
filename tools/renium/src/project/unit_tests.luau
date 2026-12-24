-- What a test finds in `rbx test --offline`: the project's instances to read,
-- Roblox's plain values, a clock that never makes anybody wait, and describe,
-- it and expect. `host` is Renium's side, `asked` the test scripts to run.
local host, asked = ...

local rawType, rawTypeof = type, typeof

local function needsStudio(what, level)
	error(`{what} needs Studio, and this test runs offline: test it with \`rbx test --server\`, or keep it out of the module`, (level or 2) + 1)
end

function typeof(value)
	if rawType(value) == "vector" then
		return "Vector3"
	end
	local meta = if rawType(value) == "table" then getmetatable(value) else nil
	return if rawType(meta) == "table" and meta.__type then meta.__type else rawTypeof(value)
end
function type(value)
	local kind = rawType(value)
	return if kind == "table" and typeof(value) ~= "table" then "userdata" else kind
end

-- Values ---------------------------------------------------------------------

local function valueType(name, fields, parts)
	parts = parts or {}
	local meta = parts.operators or {}
	meta.__type = name
	function meta.__index(self, key)
		local method = parts.methods and parts.methods[key]
		if method then
			return method
		elseif parts.getters and parts.getters[key] then
			return parts.getters[key](self)
		end
		error(`{key} is not a valid member of {name}`, 2)
	end
	function meta.__eq(one, other)
		for _, field in fields do
			if rawget(one, field) ~= rawget(other, field) then
				return false
			end
		end
		return true
	end
	function meta.__tostring(self)
		local texts = {}
		for index, field in fields do
			local value = rawget(self, field)
			texts[index] = if rawType(value) == "number" then string.format("%.6g", value) else tostring(value)
		end
		return table.concat(texts, ", ")
	end
	return function(...)
		local made = {}
		for index, field in fields do
			local value = (select(index, ...))
			-- Roblox keeps these numbers with half the digits.
			value = if rawType(value) == "number" then vector.create(value, 0, 0).x else value
			made[field] = if value == nil then parts.defaults and parts.defaults[field] else value
		end
		return table.freeze(setmetatable(made, meta))
	end
end

local enums = {}
local makeItem = valueType("EnumItem", { "EnumType", "Name", "Value" })
local function enumOf(name)
	if enums[name] == nil then
		local values = host.enum(name)
		if values == nil then
			return nil
		end
		local items, ordered = {}, {}
		local meta = { __type = "Enum" }
		local enum = setmetatable({}, meta)
		for item, value in values do
			items[item] = makeItem(enum, item, value)
			table.insert(ordered, items[item])
		end
		table.sort(ordered, function(one, other)
			return one.Value < other.Value
		end)
		local methods = {
			GetEnumItems = function()
				return table.clone(ordered)
			end,
			FromName = function(_, item)
				return items[item]
			end,
			FromValue = function(_, value)
				for _, item in ordered do
					if item.Value == value then
						return item
					end
				end
				return nil
			end,
		}
		function meta.__index(_, item)
			return items[item] or methods[item] or error(`{item} is not a valid member of "Enum.{name}"`, 2)
		end
		function meta.__tostring()
			return name
		end
		enums[name] = enum
	end
	return enums[name]
end
getmetatable(makeItem(nil, "", 0)).__tostring = function(item)
	return `Enum.{item.EnumType}.{item.Name}`
end
Enum = setmetatable({}, {
	__type = "Enums",
	__index = function(_, name)
		return enumOf(name) or error(`{name} is not a valid member of "Enum"`, 2)
	end,
})

local vectorMembers = {
	Dot = vector.dot,
	Cross = vector.cross,
	Lerp = function(one, other, share)
		return one + (other - one) * share
	end,
	Max = vector.max,
	Min = vector.min,
	Abs = vector.abs,
	Floor = vector.floor,
	Ceil = vector.ceil,
	Sign = vector.sign,
	Angle = vector.angle,
	FuzzyEq = function(one, other, off)
		return vector.magnitude(one - other) <= (off or 1e-5)
	end,
}
host.vectors({
	__index = function(value, name)
		if name == "Magnitude" then
			return vector.magnitude(value)
		elseif name == "Unit" then
			return vector.normalize(value)
		end
		local axis = ({ X = "x", Y = "y", Z = "z" })[name]
		return axis and value[axis] or vectorMembers[name] or error(`{name} is not a valid member of Vector3`, 2)
	end,
})
Vector3 = {
	new = function(x, y, z)
		return vector.create(x or 0, y or 0, z or 0)
	end,
	zero = vector.zero,
	one = vector.one,
	xAxis = vector.create(1, 0, 0),
	yAxis = vector.create(0, 1, 0),
	zAxis = vector.create(0, 0, 1),
}

local makeVector2
local function each2(one, other, operate)
	local a = if rawType(one) == "number" then { X = one, Y = one } else one
	local b = if rawType(other) == "number" then { X = other, Y = other } else other
	return makeVector2(operate(a.X, b.X), operate(a.Y, b.Y))
end
makeVector2 = valueType("Vector2", { "X", "Y" }, {
	defaults = { X = 0, Y = 0 },
	getters = {
		Magnitude = function(self)
			return math.sqrt(self.X ^ 2 + self.Y ^ 2)
		end,
		Unit = function(self)
			return self / self.Magnitude
		end,
	},
	methods = {
		Dot = function(self, other)
			return self.X * other.X + self.Y * other.Y
		end,
		Lerp = function(self, other, share)
			return self + (other - self) * share
		end,
	},
	operators = {
		__add = function(one, other)
			return each2(one, other, function(a, b)
				return a + b
			end)
		end,
		__sub = function(one, other)
			return each2(one, other, function(a, b)
				return a - b
			end)
		end,
		__mul = function(one, other)
			return each2(one, other, function(a, b)
				return a * b
			end)
		end,
		__div = function(one, other)
			return each2(one, other, function(a, b)
				return a / b
			end)
		end,
		__unm = function(one)
			return makeVector2(-one.X, -one.Y)
		end,
	},
})
Vector2 = {
	new = makeVector2,
	zero = makeVector2(0, 0),
	one = makeVector2(1, 1),
	xAxis = makeVector2(1, 0),
	yAxis = makeVector2(0, 1),
}

local function byte(share)
	return math.clamp(math.round(share * 255), 0, 255)
end
local makeColor
makeColor = valueType("Color3", { "R", "G", "B" }, {
	defaults = { R = 0, G = 0, B = 0 },
	methods = {
		Lerp = function(self, other, share)
			return makeColor(
				self.R + (other.R - self.R) * share,
				self.G + (other.G - self.G) * share,
				self.B + (other.B - self.B) * share
			)
		end,
		ToHex = function(self)
			return string.format("%02x%02x%02x", byte(self.R), byte(self.G), byte(self.B))
		end,
		ToHSV = function(self)
			local high, low = math.max(self.R, self.G, self.B), math.min(self.R, self.G, self.B)
			local span, hue = high - low, 0
			if span > 0 then
				if high == self.R then
					hue = (self.G - self.B) / span % 6
				elseif high == self.G then
					hue = (self.B - self.R) / span + 2
				else
					hue = (self.R - self.G) / span + 4
				end
			end
			return hue / 6, if high == 0 then 0 else span / high, high
		end,
	},
})
Color3 = {
	new = makeColor,
	fromRGB = function(r, g, b)
		return makeColor((r or 0) / 255, (g or 0) / 255, (b or 0) / 255)
	end,
	fromHex = function(text)
		local digits = string.match(text, "^#?(%x+)$") or ""
		if #digits == 3 then
			digits = string.gsub(digits, "%x", "%0%0")
		end
		if #digits ~= 6 then
			error("Unable to convert characters to hex value", 2)
		end
		local number = tonumber(digits, 16)
		return makeColor((number // 65536) / 255, (number // 256 % 256) / 255, (number % 256) / 255)
	end,
	fromHSV = function(hue, saturation, value)
		local function part(offset)
			local at = (offset + hue * 6) % 6
			return value - value * saturation * math.clamp(math.min(at, 4 - at), 0, 1)
		end
		return makeColor(part(5), part(3), part(1))
	end,
}

local makeUDim
makeUDim = valueType("UDim", { "Scale", "Offset" }, {
	defaults = { Scale = 0, Offset = 0 },
	operators = {
		__add = function(one, other)
			return makeUDim(one.Scale + other.Scale, one.Offset + other.Offset)
		end,
		__sub = function(one, other)
			return makeUDim(one.Scale - other.Scale, one.Offset - other.Offset)
		end,
	},
})
UDim = { new = makeUDim }
local makeUDim2
makeUDim2 = valueType("UDim2", { "X", "Y" }, {
	getters = {
		Width = function(self)
			return self.X
		end,
		Height = function(self)
			return self.Y
		end,
	},
	methods = {
		Lerp = function(self, other, share)
			local function between(one, two)
				return makeUDim(
					one.Scale + (two.Scale - one.Scale) * share,
					one.Offset + (two.Offset - one.Offset) * share
				)
			end
			return makeUDim2(between(self.X, other.X), between(self.Y, other.Y))
		end,
	},
	operators = {
		__add = function(one, other)
			return makeUDim2(one.X + other.X, one.Y + other.Y)
		end,
		__sub = function(one, other)
			return makeUDim2(one.X - other.X, one.Y - other.Y)
		end,
	},
})
UDim2 = {
	new = function(a, b, c, d)
		if typeof(a) == "UDim" then
			return makeUDim2(a, b)
		end
		return makeUDim2(makeUDim(a, b), makeUDim(c, d))
	end,
	fromScale = function(x, y)
		return makeUDim2(makeUDim(x, 0), makeUDim(y, 0))
	end,
	fromOffset = function(x, y)
		return makeUDim2(makeUDim(0, x), makeUDim(0, y))
	end,
}

local makeFrame
local turns = { "R00", "R01", "R02", "R10", "R11", "R12", "R20", "R21", "R22" }
local function turned(frame, value)
	return vector.create(
		frame.R00 * value.x + frame.R01 * value.y + frame.R02 * value.z,
		frame.R10 * value.x + frame.R11 * value.y + frame.R12 * value.z,
		frame.R20 * value.x + frame.R21 * value.y + frame.R22 * value.z
	)
end
local function place(frame)
	return vector.create(frame.X, frame.Y, frame.Z)
end
local function framed(at, right, up, back)
	return makeFrame(at.x, at.y, at.z, right.x, up.x, back.x, right.y, up.y, back.y, right.z, up.z, back.z)
end
local function sides(frame)
	return vector.create(frame.R00, frame.R10, frame.R20),
		vector.create(frame.R01, frame.R11, frame.R21),
		vector.create(frame.R02, frame.R12, frame.R22)
end
local frameMethods = {}
function frameMethods.Inverse(frame)
	local right, up, back = sides(frame)
	local at = -place(frame)
	return makeFrame(
		vector.dot(right, at),
		vector.dot(up, at),
		vector.dot(back, at),
		right.x,
		right.y,
		right.z,
		up.x,
		up.y,
		up.z,
		back.x,
		back.y,
		back.z
	)
end
function frameMethods.ToWorldSpace(frame, other)
	return frame * other
end
function frameMethods.ToObjectSpace(frame, other)
	return frame:Inverse() * other
end
function frameMethods.PointToWorldSpace(frame, point)
	return frame * point
end
function frameMethods.PointToObjectSpace(frame, point)
	return frame:Inverse() * point
end
function frameMethods.VectorToWorldSpace(frame, value)
	return turned(frame, value)
end
function frameMethods.VectorToObjectSpace(frame, value)
	return turned(frame:Inverse(), value)
end
function frameMethods.GetComponents(frame)
	local parts = { frame.X, frame.Y, frame.Z }
	for _, name in turns do
		table.insert(parts, frame[name])
	end
	return table.unpack(parts)
end
makeFrame = valueType("CFrame", { "X", "Y", "Z", table.unpack(turns) }, {
	defaults = { X = 0, Y = 0, Z = 0, R00 = 1, R01 = 0, R02 = 0, R10 = 0, R11 = 1, R12 = 0, R20 = 0, R21 = 0, R22 = 1 },
	methods = frameMethods,
	getters = {
		Position = place,
		Rotation = function(frame)
			return frame - place(frame)
		end,
		RightVector = function(frame)
			return (sides(frame))
		end,
		UpVector = function(frame)
			return (select(2, sides(frame)))
		end,
		LookVector = function(frame)
			return -select(3, sides(frame))
		end,
	},
	operators = {
		__mul = function(one, other)
			if rawType(other) == "vector" then
				return place(one) + turned(one, other)
			end
			local right, up, back = sides(other)
			return framed(
				place(one) + turned(one, place(other)),
				turned(one, right),
				turned(one, up),
				turned(one, back)
			)
		end,
		__add = function(frame, by)
			return framed(place(frame) + by, sides(frame))
		end,
		__sub = function(frame, by)
			return framed(place(frame) - by, sides(frame))
		end,
	},
})
CFrame = {
	identity = makeFrame(),
	new = function(x, y, ...)
		if rawType(x) == "vector" then
			return if y then CFrame.lookAt(x, y) else makeFrame(x.x, x.y, x.z)
		end
		return makeFrame(x, y, ...)
	end,
	Angles = function(x, y, z)
		local function about(a, b, c, d, e, f, g, h, i)
			return makeFrame(0, 0, 0, a, b, c, d, e, f, g, h, i)
		end
		local sx, cx, sy, cy, sz, cz = math.sin(x), math.cos(x), math.sin(y), math.cos(y), math.sin(z), math.cos(z)
		return about(1, 0, 0, 0, cx, -sx, 0, sx, cx)
			* about(cy, 0, sy, 0, 1, 0, -sy, 0, cy)
			* about(cz, -sz, 0, sz, cz, 0, 0, 0, 1)
	end,
	lookAt = function(at, target, up)
		local back = vector.normalize(at - target)
		local right = vector.cross(up or Vector3.yAxis, back)
		right = if vector.magnitude(right) < 1e-6 then Vector3.xAxis else vector.normalize(right)
		return framed(at, right, vector.cross(back, right), back)
	end,
	fromMatrix = function(at, right, up, back)
		return framed(at, right, up, back or vector.cross(right, up))
	end,
}
CFrame.fromEulerAnglesXYZ = CFrame.Angles

local makeRange = valueType("NumberRange", { "Min", "Max" })
NumberRange = {
	new = function(low, high)
		return makeRange(low, high or low)
	end,
}
NumberSequenceKeypoint = { new = valueType("NumberSequenceKeypoint", { "Time", "Value", "Envelope" }, { defaults = { Envelope = 0 } }) }
ColorSequenceKeypoint = { new = valueType("ColorSequenceKeypoint", { "Time", "Value" }) }
local function sequenceOf(name, keypoint)
	local make = valueType(name, { "Keypoints" })
	return {
		new = function(first, last)
			if typeof(first) == "table" then
				return make(table.freeze(table.clone(first)))
			end
			return make(table.freeze({ keypoint.new(0, first), keypoint.new(1, if last == nil then first else last) }))
		end,
	}
end
NumberSequence = sequenceOf("NumberSequence", NumberSequenceKeypoint)
ColorSequence = sequenceOf("ColorSequence", ColorSequenceKeypoint)
TweenInfo = {
	new = valueType("TweenInfo", { "Time", "EasingStyle", "EasingDirection", "RepeatCount", "Reverses", "DelayTime" }, {
		defaults = {
			Time = 1,
			EasingStyle = Enum.EasingStyle.Quad,
			EasingDirection = Enum.EasingDirection.Out,
			RepeatCount = 0,
			Reverses = false,
			DelayTime = 0,
		},
	}),
}

local randomMethods = {}
function randomMethods.NextNumber(self, low, high)
	local state = getmetatable(self).state
	state.at = (state.at * 1103515245 + 12345) % 2147483648
	local share = state.at / 2147483648
	return if low then low + (high - low) * share else share
end
function randomMethods.NextInteger(self, low, high)
	return low + math.floor((high - low + 1) * self:NextNumber())
end
function randomMethods.Shuffle(self, list)
	for index = #list, 2, -1 do
		local other = self:NextInteger(1, index)
		list[index], list[other] = list[other], list[index]
	end
end
function randomMethods.Clone(self)
	return Random.new(getmetatable(self).state.at)
end
Random = {
	new = function(seed)
		local state = { at = math.floor(seed or os.clock() * 1000) % 2147483648 }
		return setmetatable({}, { __type = "Random", __index = randomMethods, state = state })
	end,
}

for _, name in { "Instance", "BrickColor", "Region3", "Ray", "RaycastParams", "OverlapParams", "PhysicalProperties", "Font", "DateTime", "Rect" } do
	getfenv()[name] = setmetatable({}, {
		__index = function(_, member)
			needsStudio(`{name}.{member}`)
		end,
	})
end

-- Time -----------------------------------------------------------------------

local realOs = os
local now, order = 0, 0
local startedAt, startedClock = os.time(), os.clock()
local sleeping, stray = {}, {}
local FRAME = 1 / 60
local frames, frameAt = {}, FRAME
local PATIENCE = 24 * 3600

local function located(problem)
	return if rawType(problem) == "string" then problem else tostring(problem)
end
local function resume(thread, ...)
	local works, problem = coroutine.resume(thread, ...)
	if not works then
		table.insert(stray, located(problem))
	end
end
local function sleep(thread, seconds, ...)
	order += 1
	table.insert(sleeping, { at = now + math.max(seconds, 0), order = order, thread = thread, given = table.pack(...) })
end
local function threadOf(what)
	return if rawType(what) == "thread" then what else coroutine.create(what)
end
local function step()
	local first
	for index, one in sleeping do
		local best = first and sleeping[first]
		if best == nil or one.at < best.at or one.at == best.at and one.order < best.order then
			first = index
		end
	end
	if next(frames) and (first == nil or sleeping[first].at >= frameAt) then
		now = frameAt
		frameAt += FRAME
		for connection in table.clone(frames) do
			connection.fire(FRAME)
		end
		return true
	end
	if first == nil then
		return false
	end
	local one = table.remove(sleeping, first)
	now = math.max(now, one.at)
	resume(one.thread, table.unpack(one.given, 1, one.given.n))
	return true
end
-- Runs what is due now, and hands over the errors no test has claimed yet.
local function takeStray()
	for _ = 1, 1000 do
		local isDue = false
		for _, one in sleeping do
			isDue = isDue or one.at <= now
		end
		if not isDue then
			break
		end
		step()
	end
	local taken = stray
	stray = {}
	return taken
end
-- Runs a function to its end, whatever it waits for.
local function complete(run, ...)
	local outcome
	resume(
		coroutine.create(function(...)
			outcome = table.pack(xpcall(run, located, ...))
		end),
		...
	)
	local since = now
	while outcome == nil do
		if not step() or now - since > PATIENCE then
			return false, "it waits for something that never happens offline"
		end
	end
	return table.unpack(outcome, 1, outcome.n)
end

task = {
	spawn = function(what, ...)
		local thread = threadOf(what)
		resume(thread, ...)
		return thread
	end,
	defer = function(what, ...)
		local thread = threadOf(what)
		sleep(thread, 0, ...)
		return thread
	end,
	delay = function(seconds, what, ...)
		local thread = threadOf(what)
		sleep(thread, seconds, ...)
		return thread
	end,
	wait = function(seconds)
		local since = now
		sleep(coroutine.running(), math.max(seconds or 0, FRAME))
		coroutine.yield()
		return now - since
	end,
	cancel = function(thread)
		for index, one in sleeping do
			if one.thread == thread then
				table.remove(sleeping, index)
				break
			end
		end
		pcall(coroutine.close, thread)
	end,
	synchronize = function() end,
	desynchronize = function() end,
}
wait, spawn, delay = task.wait, task.defer, task.delay
local function clock()
	return startedClock + now
end
local function epoch()
	return startedAt + now
end
time = function()
	return now
end
tick = epoch
os = table.freeze({
	clock = clock,
	time = function(date)
		return if date then realOs.time(date) else math.floor(epoch())
	end,
	date = function(format, at)
		return realOs.date(format, at or math.floor(epoch()))
	end,
	difftime = realOs.difftime,
})

local function frameSignal(name)
	local signal = {}
	function signal.Connect(_, run)
		local connection = { Connected = true }
		function connection.fire(passed)
			task.spawn(run, passed)
		end
		function connection.Disconnect()
			connection.Connected = false
			frames[connection] = nil
		end
		if next(frames) == nil then
			frameAt = now + FRAME
		end
		frames[connection] = true
		return connection
	end
	function signal.Once(_, run)
		local connection
		connection = signal:Connect(function(passed)
			connection:Disconnect()
			run(passed)
		end)
		return connection
	end
	function signal.Wait()
		return task.wait()
	end
	return setmetatable(signal, {
		__type = "RBXScriptSignal",
		__tostring = function()
			return `Signal {name}`
		end,
	})
end

-- Instances ------------------------------------------------------------------

local nodes, changed = {}, {}
local ids = setmetatable({}, { __mode = "k" })
local methods, services = {}, {}
local instanceMeta = { __type = "Instance" }
local makers = {
	Color3 = makeColor,
	Vector2 = makeVector2,
	CFrame = makeFrame,
	UDim2 = function(...)
		return UDim2.new(...)
	end,
	UDim = makeUDim,
	EnumItem = function(enum, item)
		return enumOf(enum)[item]
	end,
}

local function nodeOf(id)
	if id == nil then
		return nil
	end
	if nodes[id] == nil then
		local node = setmetatable({}, instanceMeta)
		nodes[id], ids[node] = node, id
	end
	return nodes[id]
end
makers.Instance = nodeOf
local function classOf(node)
	return (select(2, host.describe(ids[node])))
end
local function childNamed(node, name)
	return nodeOf(host.child(ids[node], name))
end
local function valueOf(kind, ...)
	if kind == nil or kind == "value" then
		return ...
	end
	return makers[kind](...)
end
local function readMember(node, name)
	local id = ids[node]
	local own, class, parent = host.describe(id)
	if name == "Name" then
		return own
	elseif name == "ClassName" then
		return class
	elseif name == "Parent" then
		return nodeOf(parent)
	end
	local service = services[class]
	if service and service[name] then
		return service[name]
	elseif methods[name] then
		return methods[name]
	elseif changed[id] and changed[id][name] ~= nil then
		return changed[id][name]
	end
	local held = table.pack(host.property(id, name))
	if held[1] == "unread" then
		needsStudio(`{class}.{name} (a {held[2]})`, 3)
	elseif held[1] then
		return valueOf(table.unpack(held, 2, held.n))
	end
	return childNamed(node, name)
end
function instanceMeta.__index(node, name)
	local value = readMember(node, name)
	if value == nil and not host.property(ids[node], name) and name ~= "Parent" then
		error(`{name} is not a valid member of {classOf(node)} "{node:GetFullName()}"; events and what a running game makes need Studio`, 2)
	end
	return value
end
function instanceMeta.__newindex(node, name, value)
	if name == "Parent" or name == "Name" or not host.property(ids[node], name) then
		needsStudio(`Setting {classOf(node)}.{name}`)
	end
	changed[ids[node]] = changed[ids[node]] or {}
	changed[ids[node]][name] = value
end
function instanceMeta.__tostring(node)
	return (host.describe(ids[node]))
end

function methods.GetChildren(node)
	local children = {}
	for index, id in host.children(ids[node]) do
		children[index] = nodeOf(id)
	end
	return children
end
function methods.GetDescendants(node)
	local found = {}
	local function gather(one)
		for _, child in one:GetChildren() do
			table.insert(found, child)
			gather(child)
		end
	end
	gather(node)
	return found
end
function methods.FindFirstChild(node, name, everywhere)
	local child = childNamed(node, name)
	if child == nil and everywhere then
		for _, one in node:GetDescendants() do
			if one.Name == name then
				return one
			end
		end
	end
	return child
end
function methods.WaitForChild(node, name, patience)
	local child = childNamed(node, name)
	if child == nil and patience == nil then
		error(`{node:GetFullName()} has no {name} in the project`, 2)
	end
	return child
end
local function firstChild(matches)
	return function(node, class)
		for _, child in node:GetChildren() do
			if matches(child, class) then
				return child
			end
		end
		return nil
	end
end
local function firstAncestor(matches)
	return function(node, what)
		local above = node.Parent
		while above and not matches(above, what) do
			above = above.Parent
		end
		return above
	end
end
local function isOfClass(node, class)
	return node.ClassName == class
end
function methods.IsA(node, class)
	return host.is_a(classOf(node), class)
end
methods.FindFirstChildOfClass = firstChild(isOfClass)
methods.FindFirstChildWhichIsA = firstChild(methods.IsA)
methods.FindFirstAncestorOfClass = firstAncestor(isOfClass)
methods.FindFirstAncestorWhichIsA = firstAncestor(methods.IsA)
methods.FindFirstAncestor = firstAncestor(function(node, name)
	return node.Name == name
end)
function methods.IsDescendantOf(node, above)
	local parent = node.Parent
	while parent and parent ~= above do
		parent = parent.Parent
	end
	return parent ~= nil
end
function methods.IsAncestorOf(node, below)
	return below:IsDescendantOf(node)
end
function methods.GetFullName(node)
	local parent = node.Parent
	return if parent == nil or parent == game then node.Name else `{parent:GetFullName()}.{node.Name}`
end
function methods.GetAttributes(node)
	local own = changed[ids[node]]
	if own and own["@"] then
		return table.clone(own["@"])
	end
	local attributes = {}
	for name, value in host.attributes(ids[node]) do
		attributes[name] = valueOf(table.unpack(value))
	end
	return attributes
end
function methods.GetAttribute(node, name)
	return node:GetAttributes()[name]
end
function methods.SetAttribute(node, name, value)
	local attributes = node:GetAttributes()
	attributes[name] = value
	changed[ids[node]] = changed[ids[node]] or {}
	changed[ids[node]]["@"] = attributes
end
function methods.GetTags(node)
	return host.tags(ids[node])
end
function methods.HasTag(node, tag)
	return table.find(node:GetTags(), tag) ~= nil
end

services.DataModel = {
	GetService = function(_, name)
		return nodeOf(host.service(name)) or error(`{name} is not a service`, 2)
	end,
	IsLoaded = function()
		return true
	end,
	PlaceId = 0,
	GameId = 0,
	JobId = "",
}
services.DataModel.FindService = services.DataModel.GetService
services.RunService = {}
for name, answer in { IsStudio = true, IsRunning = true, IsServer = true, IsClient = false, IsEdit = false, IsRunMode = true } do
	services.RunService[name] = function()
		return answer
	end
end
for _, name in { "Heartbeat", "Stepped", "RenderStepped", "PreRender", "PreAnimation", "PreSimulation", "PostSimulation" } do
	services.RunService[name] = frameSignal(name)
end
services.HttpService = {
	JSONEncode = function(_, value)
		return host.encode(value)
	end,
	JSONDecode = function(_, text)
		return host.decode(text)
	end,
	GenerateGUID = function(_, braces)
		local text = string.gsub("xxxxxxxx-xxxx-4xxx-8xxx-xxxxxxxxxxxx", "x", function()
			return string.format("%X", math.random(0, 15))
		end)
		return if braces == false then text else `\{{text}}`
	end,
}
services.Workspace = {
	GetServerTimeNow = epoch,
}
services.CollectionService = {
	GetTagged = function(_, tag)
		local found = {}
		for index, id in host.tagged(tag) do
			found[index] = nodeOf(id)
		end
		return found
	end,
	HasTag = function(_, node, tag)
		return node:HasTag(tag)
	end,
	GetTags = function(_, node)
		return node:GetTags()
	end,
}
game = nodeOf(1)
workspace = game:GetService("Workspace")
_G, shared = {}, {}

local printed = {}
function print(...)
	local words = table.pack(...)
	for index = 1, words.n do
		words[index] = tostring(words[index])
	end
	table.insert(printed, table.concat(words, " "))
end
warn = print

-- Tests ----------------------------------------------------------------------

local function show(value, depth)
	if rawType(value) == "string" then
		return string.format("%q", value)
	elseif rawType(value) ~= "table" or typeof(value) ~= "table" then
		return tostring(value)
	elseif (depth or 0) > 2 then
		return "{…}"
	end
	local parts, count = {}, 0
	for key, item in value do
		count += 1
		if count > 8 then
			table.insert(parts, "…")
			break
		end
		local text = show(item, (depth or 0) + 1)
		table.insert(parts, if key == count then text else `{if rawType(key) == "string" then key else `[{show(key)}]`} = {text}`)
	end
	return `\{{table.concat(parts, ", ")}}`
end
-- Whether two values hold the same; of `some` only what the second one has.
local function alike(one, other, some)
	if one == other then
		return true
	elseif typeof(one) ~= "table" or typeof(other) ~= "table" then
		return one ~= one and other ~= other
	end
	for key, value in other do
		if not alike(one[key], value, some) then
			return false
		end
	end
	for key in one do
		if not some and other[key] == nil then
			return false
		end
	end
	return true
end

local checks = {}
function checks.toBe(value, other)
	return value == other, `be {show(other)}`
end
function checks.toEqual(value, other)
	return alike(value, other), `equal {show(other)}`
end
function checks.toMatchObject(value, other)
	return alike(value, other, true), `hold {show(other)}`
end
function checks.ok(value)
	return value ~= nil, "be there"
end
function checks.toBeTruthy(value)
	return value and true or false, "be truthy"
end
function checks.toBeFalsy(value)
	return not value, "be falsy"
end
function checks.toBeNil(value)
	return value == nil, "be nil"
end
function checks.a(value, kind)
	return typeof(value) == kind or type(value) == kind, `be a {kind}`
end
function checks.near(value, other, off)
	return math.abs(value - other) <= (off or 0.001), `be near {show(other)}`
end
function checks.toBeCloseTo(value, other, digits)
	return math.abs(value - other) < 10 ^ -(digits or 2) / 2, `be close to {show(other)}`
end
function checks.toBeGreaterThan(value, other)
	return value > other, `be greater than {show(other)}`
end
function checks.toBeGreaterThanOrEqual(value, other)
	return value >= other, `be at least {show(other)}`
end
function checks.toBeLessThan(value, other)
	return value < other, `be less than {show(other)}`
end
function checks.toBeLessThanOrEqual(value, other)
	return value <= other, `be at most {show(other)}`
end
function checks.toHaveLength(value, length)
	return #value == length, `have {length} items, it has {#value}`
end
function checks.toContain(value, item)
	local holds = if rawType(value) == "string"
		then string.find(value, item, 1, true) ~= nil
		else table.find(value, item) ~= nil
	return holds, `contain {show(item)}`
end
function checks.toMatch(value, pattern)
	return string.find(value, pattern) ~= nil, `match {show(pattern)}`
end
function checks.throw(value, text)
	local works, problem = pcall(value)
	problem = if works then "it did not" else located(problem)
	local holds = not works and (text == nil or string.find(problem, tostring(text), 1, true) ~= nil)
	return holds, if text then `throw {show(text)}: {problem}` else "throw"
end
for other, name in
	{
		equal = "toBe",
		eq = "toBe",
		an = "a",
		toStrictEqual = "toEqual",
		toBeUndefined = "toBeNil",
		toBeDefined = "ok",
		toThrow = "throw",
		toThrowError = "throw",
	}
do
	checks[other] = checks[name]
end
local filler = { to = true, be = true, been = true, have = true, was = true, at = true }

local function expect(value, isNegated)
	return setmetatable({}, {
		__index = function(self, name)
			if filler[name] then
				return self
			elseif name == "never" then
				return expect(value, not isNegated)
			end
			local check = checks[name]
			if check == nil then
				local names = {}
				for known in checks do
					table.insert(names, known)
				end
				table.sort(names)
				error(`expect has no {name} offline; it has never, {table.concat(names, ", ")}`, 2)
			end
			return function(first, ...)
				local holds, what
				if first == self then
					holds, what = check(value, ...)
				else
					holds, what = check(value, first, ...)
				end
				if holds == (isNegated == true) then
					error(`expected {show(value)} {if isNegated then "not " else ""}to {what}`, 2)
				end
				return self
			end
		end,
	})
end

local scope, listed, failures
local function newScope(name, mode)
	return { name = name, mode = mode, parent = scope, beforeAll = {}, beforeEach = {}, afterEach = {}, afterAll = {} }
end
local function titled(one, name)
	local names = { name }
	while one do
		table.insert(names, 1, one.name)
		one = one.parent
	end
	return table.concat(names, " > ")
end
local function fail(title, problem)
	table.insert(failures, { test = title, error = problem })
end
local function withModes(add)
	return setmetatable({
		skip = function(name, run)
			add(name, run, "skip")
		end,
		only = function(name, run)
			add(name, run, "only")
		end,
	}, {
		__call = function(_, name, run)
			add(name, run)
		end,
	})
end
local framework = { expect = expect }
framework.describe = withModes(function(name, run, mode)
	local outer = scope
	scope = newScope(name, mode or outer.mode)
	local works, problem = complete(run)
	if not works then
		fail(titled(scope), problem)
	end
	scope = outer
end)
framework.it = withModes(function(name, run, mode)
	table.insert(listed, { scope = scope, name = name, run = run, mode = mode or scope.mode })
end)
framework.test = framework.it
framework.describeSKIP, framework.describeFOCUS = framework.describe.skip, framework.describe.only
framework.itSKIP, framework.itFIXME, framework.itFOCUS = framework.it.skip, framework.it.skip, framework.it.only
for _, name in { "beforeAll", "beforeEach", "afterEach", "afterAll" } do
	framework[name] = function(run)
		table.insert(scope[name], run)
	end
end
for name, value in framework do
	getfenv()[name] = value
end

local globals = getfenv()
local loaded = {}
local load
local function stepped(from, route)
	local at = from
	for index, name in string.split(route, "/") do
		if index == 1 and name == "@self" then
			at = from
		elseif index == 1 and name == "@game" then
			at = game
		elseif name == "." then
			at = if index == 1 then from.Parent else at
		elseif name == ".." then
			at = if index == 1 then from.Parent.Parent else at.Parent
		elseif index == 1 then
			return nil
		else
			at = if at == game then game:GetService(name) else childNamed(at, name)
		end
		if at == nil then
			return nil
		end
	end
	return at
end
local function run(name, source, own)
	local env = setmetatable({ script = own }, { __index = globals })
	function env.require(target)
		local found = target
		if rawType(target) == "string" then
			found = if own then stepped(own, target) else nodeOf(host.beside(name, target))
		end
		if typeof(found) ~= "Instance" then
			error(`require({show(target)}) leads to no module`, 2)
		elseif found.Name == "JestGlobals" then
			return framework
		elseif not found:IsA("ModuleScript") then
			error(`require takes a ModuleScript, and {found:GetFullName()} is a {found.ClassName}`, 2)
		end
		local result = load(found)
		if result.problem then
			error(result.problem, 0)
		end
		return result.value
	end
	return complete(host.compile(name, source, env))
end
function load(node)
	local id = ids[node]
	if loaded[id] == nil then
		loaded[id] = { problem = `{node:GetFullName()} is required again while it still loads: its requires go in a circle` }
		local name, source = host.script(id)
		local results = table.pack(run(name, source, node))
		if not results[1] then
			loaded[id] = { problem = results[2] }
		elseif results.n ~= 2 then
			loaded[id] = { problem = `{name} returned {results.n - 1} values; a module returns exactly one` }
		else
			loaded[id] = { value = results[2] }
		end
	end
	return loaded[id]
end

local report = { passed = 0, skipped = 0, failures = {} }
failures = report.failures
for _, file in asked do
	scope, listed = nil, {}
	scope = newScope(file.name)
	local top = scope
	local name, source = file.name, file.source
	if file.id then
		name, source = host.script(file.id)
	end
	local loads, value = run(name, source, file.id and nodeOf(file.id))
	local before = #failures
	if not loads then
		fail(file.name, value)
	elseif #listed == 0 and typeof(value) == "function" then
		local works, problem = complete(value)
		if not works then
			fail(file.name, problem)
		end
	elseif #listed == 0 and typeof(value) == "table" then
		local names = {}
		for name, test in value do
			if typeof(test) == "function" then
				table.insert(names, tostring(name))
				framework.it(tostring(name), test)
			end
		end
		table.sort(listed, function(one, other)
			return one.name < other.name
		end)
	end
	for _, problem in takeStray() do
		fail(file.name, problem)
	end
	if #listed == 0 and #failures == before then
		report.passed += 1
	end
	local isFocused = false
	for _, one in listed do
		isFocused = isFocused or one.mode == "only"
	end
	local entered = {}
	for _, one in listed do
		if one.mode == "skip" or isFocused and one.mode ~= "only" then
			report.skipped += 1
			continue
		end
		local scopes, problems = {}, {}
		local above = one.scope
		while above do
			table.insert(scopes, 1, above)
			above = above.parent
		end
		local function each(hooks)
			for _, hook in hooks do
				local works, problem = complete(hook)
				if not works then
					table.insert(problems, problem)
				end
			end
		end
		for _, inside in scopes do
			if not table.find(entered, inside) then
				table.insert(entered, inside)
				each(inside.beforeAll)
			end
			each(inside.beforeEach)
		end
		if #problems == 0 then
			each({ one.run })
		end
		for index = #scopes, 1, -1 do
			each(scopes[index].afterEach)
		end
		for _, problem in takeStray() do
			table.insert(problems, problem)
		end
		if #problems == 0 then
			report.passed += 1
		else
			fail(titled(one.scope, one.name), table.concat(problems, "\n"))
		end
	end
	for index = #entered, 1, -1 do
		for _, hook in entered[index].afterAll do
			local works, problem = complete(hook)
			if not works then
				fail(titled(entered[index]), problem)
			end
		end
	end
	for _, problem in takeStray() do
		fail(file.name, problem)
	end
	scope = top
end
report.printed = printed
return report
