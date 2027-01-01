-- What a test finds in `rbx test --offline`: the project's instances to read,
-- Roblox's plain values, a clock that never makes anybody wait, and describe,
-- it and expect. `host` is Renium's side, `asked` the test scripts to run.
local host, asked = ...

local rawType, rawTypeof = type, typeof

local function needsStudio(what, level, member)
	local other = if member then `give the instance one: fake(instance, \{ {member} = ... })` else "keep it out of the module"
	error(`{what} needs Studio, and this test runs offline: test it with \`rbx test --server\`, or {other}`, (level or 2) + 1)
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

-- The functions of a kind of value; one it lacks is an error with its name.
local function library(name, members)
	return setmetatable(members, {
		__index = function(_, key)
			error(`{name}.{key} does not exist in a test without Studio`, 2)
		end,
	})
end
local function shown(number, digits)
	if number ~= number then
		return "NAN"
	elseif math.abs(number) == math.huge then
		return if number > 0 then "INF" else "-INF"
	end
	return string.format(digits or "%.9g", number)
end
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
		error(
			if rawType(key) == "string"
				then `{key} is not a valid member of {if name == "EnumItem" then `"{self}"` else name}`
				else `invalid argument #2 (string expected, got {typeof(key)})`,
			2
		)
	end
	function meta.__newindex(_, key)
		error(`{key} cannot be assigned to`, 2)
	end
	function meta.__eq(one, other)
		if parts.same then
			return parts.same(one, other)
		end
		for _, field in fields do
			if rawget(one, field) ~= rawget(other, field) then
				return false
			end
		end
		return true
	end
	function meta.__tostring(self)
		if parts.show then
			return parts.show(self)
		end
		local texts = {}
		for index, field in fields do
			local value = rawget(self, field)
			texts[index] = if rawType(value) == "number" then shown(value) else tostring(value)
		end
		return table.concat(texts, ", ")
	end
	local function make(...)
		local made = {}
		for index, field in fields do
			local value = (select(index, ...))
			-- Roblox keeps these numbers with half the digits.
			value = if rawType(value) == "number" then vector.create(value, 0, 0).x else value
			made[field] = if value == nil then parts.defaults and parts.defaults[field] else value
		end
		return table.freeze(setmetatable(made, meta))
	end
	return make
end
-- A kind that Renium's side holds, and here what is rarely asked of it.
local function heldType(name, fields, parts)
	local methods = parts.methods or {}
	local isField = {}
	for _, field in fields do
		isField[field] = true
	end
	local function absent(key)
		return if name == "UDim" then `'{key}' is not a valid member of UDim` else `{key} is not a valid member of {name}`
	end
	local function rare(self, key)
		if rawType(key) ~= "string" then
			error(`invalid argument #2 (string expected, got {typeof(key)})`, 3)
		end
		-- Roblox keeps the old names of some members, such as `cf.lookVector`.
		local proper = if parts.hasOldNames then (string.gsub(key, "^%l", string.upper)) else key
		if methods[proper] then
			return methods[proper]
		elseif proper ~= key and isField[proper] then
			return self[proper]
		end
		error(absent(key), 3)
	end
	host.kind(name, {
		__type = name,
		__newindex = function(_, key)
			error(if isField[key] then `{key} member of {name} is read-only and cannot be assigned to` else absent(key), 2)
		end,
		__tostring = parts.show or function(self)
			local texts = {}
			for index, field in fields do
				texts[index] = shown(self[field], parts.digits)
			end
			return table.concat(texts, ", ")
		end,
	}, rare, methods)
	return host.make[name]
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
	__tostring = function()
		return "Enums"
	end,
	__index = function(_, name)
		return enumOf(name) or error(`{name} is not a valid member of "Enum"`, 2)
	end,
})

-- Studio rounds each step to single precision.
local function single(number)
	return vector.create(number, 0, 0).x
end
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
	Angle = function(one, other, axis)
		return single(vector.angle(one, other, axis))
	end,
	FuzzyEq = function(one, other, off)
		return vector.magnitude(one - other) <= (off or 1e-5)
	end,
}
vectorMembers.IsClose = vectorMembers.FuzzyEq
host.kind("Vector3", {
	__type = "Vector3",
	__newindex = function(_, name)
		error(`{name} cannot be assigned to`, 2)
	end,
}, function(_, name)
	if rawType(name) ~= "string" then
		error(`invalid argument #2 (string expected, got {typeof(name)})`, 3)
	end
	return vectorMembers[(string.gsub(name, "^%l", string.upper))] or error(`{name} is not a valid member of Vector3`, 3)
end, vectorMembers)
local sidesByName = {
	Right = vector.create(1, 0, 0),
	Top = vector.create(0, 1, 0),
	Back = vector.create(0, 0, 1),
	Left = vector.create(-1, 0, 0),
	Bottom = vector.create(0, -1, 0),
	Front = vector.create(0, 0, -1),
	X = vector.create(1, 0, 0),
	Y = vector.create(0, 1, 0),
	Z = vector.create(0, 0, 1),
}
local function sideOf(item)
	return sidesByName[item.Name]
end
Vector3 = library("Vector3", {
	FromNormalId = sideOf,
	fromNormalId = sideOf,
	FromAxis = sideOf,
	fromAxis = sideOf,
	min = vector.min,
	max = vector.max,
	new = function(x, y, z)
		return vector.create(tonumber(x) or 0, tonumber(y) or 0, tonumber(z) or 0)
	end,
	zero = vector.zero,
	one = vector.one,
	xAxis = vector.create(1, 0, 0),
	yAxis = vector.create(0, 1, 0),
	zAxis = vector.create(0, 0, 1),
})

local function onEach2(operate)
	return function(one, other)
		return Vector2.new(operate(one.X, other and other.X), operate(one.Y, other and other.Y))
	end
end
local function most2(operate)
	return function(...)
		local x, y = (...).X, (...).Y
		for index = 2, select("#", ...) do
			local other = select(index, ...)
			x, y = operate(x, other.X), operate(y, other.Y)
		end
		return Vector2.new(x, y)
	end
end
local makeVector2 = heldType("Vector2", { "X", "Y" }, {
	hasOldNames = true,
	methods = {
		Angle = function(self, other, isSigned)
			local angle = single(math.atan2(self:Cross(other), self:Dot(other)))
			return if isSigned then angle else math.abs(angle)
		end,
		FuzzyEq = function(self, other, off)
			off = off or 1e-5
			return math.abs(self.X - other.X) <= off and math.abs(self.Y - other.Y) <= off
		end,
		Abs = onEach2(math.abs),
		Ceil = onEach2(math.ceil),
		Floor = onEach2(math.floor),
		Sign = onEach2(math.sign),
		Max = most2(math.max),
		Min = most2(math.min),
	},
})
Vector2 = library("Vector2", {
	new = makeVector2,
	min = most2(math.min),
	max = most2(math.max),
	zero = makeVector2(0, 0),
	one = makeVector2(1, 1),
	xAxis = makeVector2(1, 0),
	yAxis = makeVector2(0, 1),
})

local function byte(share)
	return math.clamp(math.round(share * 255), 0, 255)
end
local makeColor = heldType("Color3", { "R", "G", "B" }, {
	digits = "%.6g",
	hasOldNames = true,
	methods = {
		ToHex = function(self)
			return string.format("%02x%02x%02x", byte(self.R), byte(self.G), byte(self.B))
		end,
		ToHSV = function(self)
			local red, green, blue = self.R, self.G, self.B
			local high, low = math.max(red, green, blue), math.min(red, green, blue)
			local span = single(high - low)
			if span == 0 then
				return 0, 0, high
			end
			local function off(part)
				return single(single(high - part) / span)
			end
			local hue
			if high == red then
				hue = if low == green then 5 + off(blue) else 1 - off(green)
			elseif high == green then
				hue = if low == blue then 1 + off(red) else 3 - off(blue)
			else
				hue = if low == red then 3 + off(green) else 5 - off(red)
			end
			return single(single(hue) / 6), single(span / high), high
		end,
	},
})
Color3 = library("Color3", {
	new = makeColor,
	toHSV = function(color)
		return color:ToHSV()
	end,
	fromRGB = host.make.fromRGB,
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
		saturation, value = single(saturation), single(value)
		local sixths = single(single(hue) * 6)
		local whole = math.floor(sixths)
		local share = single(sixths - whole)
		local function less(by)
			return single(value * single(1 - single(saturation * by)))
		end
		local low, falling, rising = less(1), less(share), less(single(1 - share))
		local reds = { value, falling, low, low, rising, value }
		return makeColor(reds[whole % 6 + 1], reds[(whole + 4) % 6 + 1], reds[(whole + 2) % 6 + 1])
	end,
})

local makeUDim = heldType("UDim", { "Scale", "Offset" }, {})
UDim = library("UDim", { new = makeUDim })
local makeUDim2
makeUDim2 = heldType("UDim2", { "X", "Y" }, {
	show = function(self)
		return `\{{self.X}}, \{{self.Y}}`
	end,
	methods = {
		Lerp = function(self, other, share)
			local function between(one, two)
				return makeUDim(
					one.Scale + single(single(two.Scale - one.Scale) * single(share)),
					math.round(one.Offset + (two.Offset - one.Offset) * share)
				)
			end
			return makeUDim2(between(self.X, other.X), between(self.Y, other.Y))
		end,
	},
})
UDim2 = library("UDim2", { new = makeUDim2, fromScale = host.make.fromScale, fromOffset = host.make.fromOffset })

local makeRect = valueType("Rect", { "Min", "Max" }, {
	getters = {
		Width = function(self)
			return self.Max.X - self.Min.X
		end,
		Height = function(self)
			return self.Max.Y - self.Min.Y
		end,
	},
})
Rect = library("Rect", {
	new = function(a, b, c, d)
		if typeof(a) == "Vector2" then
			return makeRect(a, b)
		end
		return makeRect(makeVector2(a, b), makeVector2(c, d))
	end,
})

local makeFrame = host.make.CFrame
local frameMethods = {}
function frameMethods.Components(frame)
	return frame:GetComponents()
end
-- A rotation is the product of one about each axis, in the order of the
-- letters of `Enum.RotationOrder`.
local function anglesOf(frame, order)
	local names = string.split(if order then order.Name else "XYZ", "")
	local a, b, c = string.byte(names[1]) - 88, string.byte(names[2]) - 88, string.byte(names[3]) - 88
	local parts = { frame:GetComponents() }
	local function at(row, column)
		return parts[4 + row * 3 + column]
	end
	local way = if (b - a) % 3 == 1 then 1 else -1
	local angles = {}
	angles[b] = math.asin(math.clamp(way * at(a, c), -1, 1))
	if math.abs(at(a, c)) < 0.999999 then
		angles[a] = math.atan2(-way * at(b, c), at(c, c))
		angles[c] = math.atan2(-way * at(a, b), at(a, a))
	else
		angles[a], angles[c] = math.atan2(way * at(c, b), at(b, b)), 0
	end
	return single(angles[0]), single(angles[1]), single(angles[2])
end
function frameMethods.ToEulerAngles(frame, order)
	return anglesOf(frame, order)
end
function frameMethods.ToEulerAnglesXYZ(frame)
	return anglesOf(frame)
end
function frameMethods.ToEulerAnglesYXZ(frame)
	return anglesOf(frame, Enum.RotationOrder.YXZ)
end
frameMethods.ToOrientation = frameMethods.ToEulerAnglesYXZ
-- The rotation as x, y, z and w of a quaternion, from its largest part.
local function quaternionOf(frame)
	local _, _, _, r00, r01, r02, r10, r11, r12, r20, r21, r22 = frame:GetComponents()
	local parts
	if r00 + r11 + r22 > 0 then
		parts = { r21 - r12, r02 - r20, r10 - r01, 1 + r00 + r11 + r22 }
	elseif r00 >= r11 and r00 >= r22 then
		parts = { 1 + r00 - r11 - r22, r01 + r10, r02 + r20, r21 - r12 }
	elseif r11 >= r22 then
		parts = { r01 + r10, 1 + r11 - r00 - r22, r12 + r21, r02 - r20 }
	else
		parts = { r02 + r20, r12 + r21, 1 + r22 - r00 - r11, r10 - r01 }
	end
	local size = math.sqrt(parts[1] ^ 2 + parts[2] ^ 2 + parts[3] ^ 2 + parts[4] ^ 2)
	size = if parts[4] < 0 then -size else size
	return parts[1] / size, parts[2] / size, parts[3] / size, parts[4] / size
end
function frameMethods.ToAxisAngle(frame)
	local x, y, z, w = quaternionOf(frame)
	local size = math.sqrt(x * x + y * y + z * z)
	if size < 1e-6 then
		return Vector3.xAxis, 0
	end
	return vector.create(x / size, y / size, z / size), 2 * math.atan2(size, w)
end
function frameMethods.AngleBetween(frame, other)
	return (select(2, (frame:Inverse() * other):ToAxisAngle()))
end
function frameMethods.Lerp(frame, goal, share)
	local at = frame.Position:Lerp(goal.Position, share)
	local axis, angle = (frame:Inverse() * goal):ToAxisAngle()
	return frame.Rotation * CFrame.fromAxisAngle(axis, angle * share) + at
end
function frameMethods.Orthonormalize(frame)
	local right = vector.normalize(frame.XVector)
	local back = vector.normalize(vector.cross(right, frame.YVector))
	return CFrame.fromMatrix(frame.Position, right, vector.cross(back, right), back)
end
function frameMethods.FuzzyEq(frame, other, off)
	off = off or 1e-5
	local parts = { other:GetComponents() }
	for index, part in { frame:GetComponents() } do
		if math.abs(part - parts[index]) > off then
			return false
		end
	end
	return true
end
heldType("CFrame", { "X", "Y", "Z", "Position", "Rotation", "LookVector", "RightVector", "UpVector" }, {
	methods = frameMethods,
	hasOldNames = true,
	show = function(frame)
		return (string.gsub(string.format(string.rep("%.9g, ", 11) .. "%.9g", frame:GetComponents()), "%-?%a+", { nan = "NAN", ["-nan"] = "NAN", inf = "INF", ["-inf"] = "-INF" }))
	end,
})
local inOrder = {}
local function fromAngles(x, y, z, order)
	local name = if order then order.Name else "XYZ"
	inOrder[name] = inOrder[name] or host.angles(name)
	return inOrder[name](x, y, z)
end
CFrame = library("CFrame", {
	identity = makeFrame(),
	new = makeFrame,
	Angles = host.angles("XYZ"),
	fromEulerAngles = fromAngles,
	fromEulerAnglesXYZ = host.angles("XYZ"),
	fromEulerAnglesYXZ = host.angles("YXZ"),
	fromOrientation = host.angles("YXZ"),
	fromAxisAngle = host.make.fromAxisAngle,
	fromRotationBetweenVectors = function(from, to)
		local axis = vector.cross(from, to)
		if vector.magnitude(axis) < 1e-6 * vector.magnitude(from) * vector.magnitude(to) then
			local other = if math.abs(from.x) < 0.9 * vector.magnitude(from) then Vector3.xAxis else Vector3.yAxis
			return if vector.dot(from, to) >= 0 then makeFrame() else CFrame.fromAxisAngle(vector.cross(from, other), math.pi)
		end
		return CFrame.fromAxisAngle(axis, vector.angle(from, to))
	end,
	lookAlong = host.make.lookAlong,
	lookAt = host.make.lookAt,
	fromMatrix = host.make.fromMatrix,
})

-- Each number with a blank behind it, as Studio shows ranges and sequences.
local function numbers(...)
	return (string.rep("%.9g ", select("#", ...))):format(...)
end
local makeRange = valueType("NumberRange", { "Min", "Max" }, {
	show = function(self)
		return numbers(self.Min, self.Max)
	end,
})
NumberRange = library("NumberRange", {
	new = function(low, high)
		return makeRange(low, high or low)
	end,
})
local makeRay = valueType("Ray", { "Origin", "Direction" }, {
	show = function(self)
		local from, way = self.Origin, self.Direction
		return string.format("{%.9g, %.9g, %.9g}, {%.9g, %.9g, %.9g}", from.x, from.y, from.z, way.x, way.y, way.z)
	end,
	getters = {
		Unit = function(ray)
			return Ray.new(ray.Origin, vector.normalize(ray.Direction))
		end,
	},
	methods = {
		ClosestPoint = function(ray, point)
			local along = vector.dot(point - ray.Origin, ray.Direction) / vector.dot(ray.Direction, ray.Direction)
			return ray.Origin + ray.Direction * math.max(along, 0)
		end,
		Distance = function(ray, point)
			return vector.magnitude(point - ray:ClosestPoint(point))
		end,
	},
})
Ray = library("Ray", { new = makeRay })
NumberSequenceKeypoint = { new = valueType("NumberSequenceKeypoint", { "Time", "Value", "Envelope" }, {
	defaults = { Envelope = 0 },
	show = function(self)
		return numbers(self.Time, self.Value, self.Envelope)
	end,
}) }
ColorSequenceKeypoint = { new = valueType("ColorSequenceKeypoint", { "Time", "Value" }, {
	show = function(self)
		return numbers(self.Time, self.Value.R, self.Value.G, self.Value.B, 0)
	end,
}) }
local function sequenceOf(name, keypoint)
	local make = valueType(name, { "Keypoints" }, {
		show = function(self)
			local texts = {}
			for index, point in self.Keypoints do
				texts[index] = tostring(point)
			end
			return table.concat(texts)
		end,
		same = function(one, other)
			for index, point in one.Keypoints do
				if point ~= other.Keypoints[index] then
					return false
				end
			end
			return #one.Keypoints == #other.Keypoints
		end,
	})
	return {
		new = function(first, last)
			if typeof(first) == "table" then
				if #first < 2 then
					error(`{name}: requires at least 2 keypoints`, 2)
				elseif first[1].Time ~= 0 then
					error(`{name} must start at time=0.0`, 2)
				elseif first[#first].Time ~= 1 then
					error(`{name} must end at time=1.0`, 2)
				end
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
		show = function(self)
			local reverses = if self.Reverses then "True" else "False"
			return `Time:{self.Time} DelayTime:{self.DelayTime} RepeatCount:{self.RepeatCount} Reverses:{reverses} EasingDirection:{self.EasingDirection.Name} EasingStyle:{self.EasingStyle.Name}`
		end,
	}),
}

local RANDOM_END = 8 + 4 * 64
local function draw(state)
	local at = state.at
	if at == RANDOM_END then
		host.draw(state.numbers)
		at = 8
	end
	state.at = at + 4
	return buffer.readu32(state.numbers, at)
end
-- A whole number from 0 up to but not `range`, as Studio takes it from what
-- its generator draws.
local function drawn(state, range)
	if range <= 4294967296 then
		local number = draw(state)
		return (number * (range // 65536) + number * (range % 65536) // 65536) // 65536
	end
	-- Of so many, Studio never draws the last one.
	local low = draw(state)
	return host.wide(low, draw(state), range - 1)
end
local randomMethods = {}
function randomMethods.NextNumber(self, low, high)
	local state = getmetatable(self).state
	local at, first, second = state.at, nil, nil
	if at < RANDOM_END - 4 then
		state.at = at + 8
		first, second = buffer.readu32(state.numbers, at), buffer.readu32(state.numbers, at + 4)
	else
		first, second = draw(state), draw(state)
	end
	local share = first / 2 ^ 64 + second / 2 ^ 32
	return if low then low * (1 - share) + high * share else share
end
function randomMethods.NextInteger(self, low, high)
	if high < low then
		low, high = high, low
	end
	return low + drawn(getmetatable(self).state, high - low + 1)
end
function randomMethods.Shuffle(self, list)
	local state = getmetatable(self).state
	for index = #list, 2, -1 do
		local other = drawn(state, index) + 1
		list[index], list[other] = list[other], list[index]
	end
end
function randomMethods.NextUnitVector(self)
	local state = getmetatable(self).state
	local angle = single(single(draw(state) / 2 ^ 32) * single(2 * math.pi))
	local height = single(single(draw(state) / 2 ^ 32) * 2 - 1)
	local wide = single(math.sqrt(single(1 - single(height * height))))
	return vector.create(wide * single(math.cos(angle)), wide * single(math.sin(angle)), height)
end
local function newRandom(numbers, at)
	return setmetatable({}, {
		__type = "Random",
		__index = randomMethods,
		__tostring = function()
			return "Random"
		end,
		state = { numbers = numbers, at = at },
	})
end
function randomMethods.Clone(self)
	local state = getmetatable(self).state
	local numbers = buffer.create(RANDOM_END)
	buffer.copy(numbers, 0, state.numbers)
	return newRandom(numbers, state.at)
end
library("Random", randomMethods)
Random = library("Random", {
	new = function(seed)
		return newRandom(host.seeded(seed or math.random(0, 2 ^ 31 - 1)), 8)
	end,
})

local kit = { fieldsOf = setmetatable({}, { __mode = "k" }) }
kit.host, kit.rawType, kit.typeof, kit.type = host, rawType, typeof, type
kit.valueType, kit.library, kit.enumOf, kit.needsStudio, kit.realOs = valueType, library, enumOf, needsStudio, os
local makers = {
	Color3 = makeColor,
	Vector2 = makeVector2,
	CFrame = makeFrame,
	UDim2 = function(...)
		return UDim2.new(...)
	end,
	UDim = makeUDim,
	Rect = function(...)
		return Rect.new(...)
	end,
	Ray = makeRay,
	NumberRange = makeRange,
	NumberSequence = function(...)
		local points = {}
		for index = 1, select("#", ...), 3 do
			local time, value, envelope = select(index, ...)
			table.insert(points, NumberSequenceKeypoint.new(time, value, envelope))
		end
		return NumberSequence.new(points)
	end,
	ColorSequence = function(...)
		local points = {}
		for index = 1, select("#", ...), 4 do
			local time, r, g, b = select(index, ...)
			table.insert(points, ColorSequenceKeypoint.new(time, makeColor(r, g, b)))
		end
		return ColorSequence.new(points)
	end,
	EnumItem = function(enum, item)
		return enumOf(enum)[item]
	end,
}
kit.makers = makers
-- The kinds of value fewer scripts use are made when one asks for the first.
local LATER = {}
for _, name in
	{
		"BrickColor",
		"Region3",
		"Region3int16",
		"Vector2int16",
		"Vector3int16",
		"RaycastParams",
		"OverlapParams",
		"PhysicalProperties",
		"PathWaypoint",
		"Font",
		"DateTime",
		"Content",
		"Axes",
		"Faces",
		"SharedTable",
		"UserSettings",
	}
do
	LATER[name] = true
end
local globals = host.globals
local function makeLater()
	setmetatable(globals, nil)
	setmetatable(makers, nil)
	for name, value in host.part("values")(kit) do
		globals[name] = value
	end
end
local function later(held)
	setmetatable(held, {
		__index = function(_, name)
			if LATER[name] then
				makeLater()
				return held[name]
			end
			return nil
		end,
	})
end
later(globals)
later(makers)
for _, name in { "settings" } do
	globals[name] = setmetatable({}, {
		__index = function(_, member)
			needsStudio(`{name}.{member}`)
		end,
		__call = function()
			needsStudio(name)
		end,
	})
end

-- Time -----------------------------------------------------------------------

local realOs = os
local now, order = 0, 0
local startedAt, startedClock = os.time(), os.clock()
local stray = {}
-- Who sleeps, as a heap whose first is the next to wake.
local sleeping, sleeperOf = {}, setmetatable({}, { __mode = "k" })
-- What runs once the script that runs now rests: `task.defer` and the events
-- of a place with deferred signals, in one line.
local waiting, waitingFrom, waitingTo, depth = {}, 1, 0, 0
local frame = 1 / 60
-- How many hear of frames; without any, time jumps to the next who wakes.
local listeners, frameAt = 0, frame
local PATIENCE, FRAMES_PATIENCE = 24 * 3600, 3600
local DEEPEST = 80

local function located(problem)
	return if rawType(problem) == "string" then problem else tostring(problem)
end
local function resume(thread, ...)
	local works, problem = coroutine.resume(thread, ...)
	if not works then
		table.insert(stray, located(problem))
	end
end
local function isSooner(one, other)
	return one.at < other.at or one.at == other.at and one.order < other.order
end
local function sleep(thread, seconds, ...)
	order += 1
	local one = { at = now + math.max(seconds, frame), order = order, thread = thread, given = table.pack(...) }
	sleeperOf[thread] = one
	local at = #sleeping + 1
	while at > 1 and isSooner(one, sleeping[at // 2]) do
		sleeping[at] = sleeping[at // 2]
		at //= 2
	end
	sleeping[at] = one
end
local function wakeFirst()
	local first, last = sleeping[1], table.remove(sleeping)
	local count, at = #sleeping, 1
	while count > 0 do
		local child = at * 2
		if child < count and isSooner(sleeping[child + 1], sleeping[child]) then
			child += 1
		end
		if child > count or not isSooner(sleeping[child], last) then
			sleeping[at] = last
			break
		end
		sleeping[at] = sleeping[child]
		at = child
	end
	return first
end
local function nextSleeper()
	while sleeping[1] and sleeping[1].isDropped do
		wakeFirst()
	end
	return sleeping[1]
end
local function wake()
	local one = wakeFirst()
	sleeperOf[one.thread] = nil
	resume(one.thread, table.unpack(one.given, 1, one.given.n))
end
local function defer(what, ...)
	local one = table.pack(...)
	one.what, one.depth = what, depth + 1
	waitingTo += 1
	waiting[waitingTo] = one
	return one
end
local function drain()
	local before = depth
	while waitingFrom <= waitingTo do
		local one = waiting[waitingFrom]
		waiting[waitingFrom] = nil
		waitingFrom += 1
		depth = one.depth
		if one.isDropped then
			continue
		elseif rawType(one.what) == "thread" then
			sleeperOf[one.what] = nil
			resume(one.what, table.unpack(one, 1, one.n))
		else
			one.what(table.unpack(one, 1, one.n))
		end
	end
	waitingFrom, waitingTo, depth = 1, 0, before
end
local function threadOf(what)
	return if rawType(what) == "thread" then what else coroutine.create(what)
end
local function step()
	if waitingFrom <= waitingTo then
		drain()
		return true
	end
	local first = nextSleeper()
	if listeners > 0 then
		now = math.max(now, frameAt)
		frameAt = now + frame
		kit.beforeWaits(frame)
		local last = order
		first = nextSleeper()
		while first and first.at <= now + 1e-6 and first.order <= last do
			wake()
			drain()
			first = nextSleeper()
		end
		kit.afterWaits(frame)
		return true
	elseif first == nil then
		return false
	end
	now = math.max(now, first.at)
	wake()
	return true
end
-- Runs what is due now, and hands over the errors no test has claimed yet.
local function takeStray()
	local last = now + frame
	for _ = 1, 1000 do
		local first = nextSleeper()
		if waitingFrom > waitingTo and not (listeners == 0 and first and first.at <= last) then
			break
		end
		step()
	end
	local taken = stray
	stray = {}
	return taken
end
-- Where a script waits, as far as it is not one of Renium's own.
local function placeIn(thread)
	local level = 0
	repeat
		level += 1
		local source, line = debug.info(thread, level, "sl")
		if source and line > 0 and string.sub(source, 1, 4) ~= "rbx " then
			return `{source}:{line}`
		end
	until source == nil
	return "it"
end
-- Runs a function to its end, whatever it waits for.
local function complete(run, ...)
	local outcome
	local thread = coroutine.create(function(...)
		outcome = table.pack(xpcall(run, located, ...))
	end)
	resume(thread, ...)
	local since = now
	while outcome == nil do
		if not step() then
			return false, `{placeIn(thread)} waits for something that never happens offline`
		elseif now - since > (if listeners > 0 then FRAMES_PATIENCE else PATIENCE) then
			return false, `{placeIn(thread)} still waits after {math.round((now - since) / 3600)} h of the test's time, in which {if listeners > 0 then "every frame came" else "every wait ended"}`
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
		sleeperOf[thread] = defer(thread, ...)
		return thread
	end,
	delay = function(seconds, what, ...)
		local thread = threadOf(what)
		sleep(thread, seconds, ...)
		return thread
	end,
	wait = function(seconds)
		local since = now
		sleep(coroutine.running(), seconds or 0)
		coroutine.yield()
		return now - since
	end,
	cancel = function(thread)
		if sleeperOf[thread] then
			sleeperOf[thread].isDropped = true
			sleeperOf[thread] = nil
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
elapsedTime, ElapsedTime = time, time

kit.epoch, kit.now, kit.drain = epoch, time, drain
function kit.count()
	order += 1
	return order
end
function kit.joinFrames()
	if listeners == 0 then
		frameAt = now + frame
	end
	listeners += 1
end
function kit.leaveFrames()
	listeners -= 1
end
-- Runs `what` for an event once the script that runs now rests, but not
-- without end when events set each other off.
function kit.deferEvent(name, what, ...)
	if depth >= DEEPEST then
		warn(`Maximum event re-entrancy depth exceeded for {name}`)
	else
		defer(what, ...)
	end
end

-- Instances ------------------------------------------------------------------

local notes = {}
function kit.note(text)
	table.insert(notes, text)
end
host.instances(kit)
host.services(kit)
local nodeOf, childNamed = kit.nodeOf, kit.childNamed
game = nodeOf(1)
Game = game
workspace = game:GetService("Workspace")
Workspace = workspace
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

local function show(value, depth, most, deepest)
	most, deepest = most or 8, deepest or 2
	if rawType(value) == "string" then
		return string.format("%q", value)
	elseif rawType(value) ~= "table" or typeof(value) ~= "table" then
		return tostring(value)
	elseif (depth or 0) > deepest then
		return "{…}"
	end
	local parts, count = {}, 0
	for key, item in value do
		count += 1
		if count > most then
			table.insert(parts, "…")
			break
		end
		local text = show(item, (depth or 0) + 1, most, deepest)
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
	globals[name] = value
end

-- A module that a test stands in for makes the next file load all anew.
local loaded, isFaked
local load
local SIDES = {
	StarterPlayer = "client",
	StarterGui = "client",
	StarterPack = "client",
	ReplicatedFirst = "client",
	ServerScriptService = "server",
	ServerStorage = "server",
}
-- Whether a test runs as a script of the client or the server: by its name,
-- then by where it lies. One that could be either is the server's.
local function sideOf(file, own)
	local named = string.match(`{file.name}.`, "%.(client)%.") or string.match(`{file.name}.`, "%.(server)%.")
	while named == nil and own and own ~= game do
		named = SIDES[own.ClassName]
		own = own.Parent
	end
	return named
end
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
-- The value of the module called so, for a script outside the project.
local modules
local function moduleCalled(name)
	if modules == nil then
		modules = {}
		for _, home in { "ReplicatedStorage", "ReplicatedFirst", "ServerScriptService", "ServerStorage", "StarterPlayer", "StarterGui", "StarterPack" } do
			for _, one in game:GetService(home):GetDescendants() do
				if one:IsA("ModuleScript") and not one:FindFirstAncestor("_Index") then
					modules[one.Name] = modules[one.Name] or {}
					table.insert(modules[one.Name], one)
				end
			end
		end
	end
	local same = modules[name]
	if same and #same > 1 then
		local paths = {}
		for index, one in same do
			paths[index] = one:GetFullName()
		end
		error(`{#same} modules are called {name}: {table.concat(paths, ", ")}; require the one you mean by its path`, 3)
	end
	return same and same[1]
end
local function bodyPart(find)
	return function(who)
		who = who or kit.playerAt(1)
		local model = if who:IsA("Player") then who.Character else who
		return model and find(model)
	end
end
-- How long a function takes, or each of several that take turns, in
-- milliseconds by the real clock.
local function took(ways)
	local isOne = typeof(ways) == "function"
	local all, results = {}, {}
	for name, way in if isOne then { it = ways } else ways do
		table.insert(all, { name = tostring(name), key = name, way = way, runs = 1, each = {} })
	end
	table.sort(all, function(a, b)
		return a.name < b.name
	end)
	local function timed(one)
		local way, since = one.way, realOs.clock()
		for _ = 1, one.runs do
			way()
		end
		return realOs.clock() - since
	end
	for _, one in all do
		while timed(one) < 0.005 do
			one.runs *= 2
		end
	end
	local since = realOs.clock()
	repeat
		for _, one in all do
			table.insert(one.each, timed(one) / one.runs * 1000)
		end
	until realOs.clock() - since > 1 and #all[1].each >= 5
	for _, one in all do
		local each = one.each
		table.sort(each)
		local function at(share)
			return each[math.ceil(#each * share)]
		end
		one.ms, one.off = at(0.5), (at(0.75) - at(0.25)) / 2
		results[one.key] = one.ms
	end
	table.sort(all, function(a, b)
		return a.ms < b.ms
	end)
	local least = all[1]
	for index, one in all do
		local than = if index == 1
			then ""
			elseif one.ms - least.ms <= one.off + least.off then `, no sure difference to {least.name}`
			else string.format(", %.2f times ", one.ms / least.ms) .. least.name
		print(string.format("%s took %.3g ms \u{b1}%.0f%%", one.name, one.ms, one.off / one.ms * 100) .. than)
	end
	return if isOne then least.ms else results
end
local names = {
	took = took,
	fire = kit.fireAny,
	fake = function(node, members)
		if typeof(node) == "Instance" and node:IsA("ModuleScript") then
			loaded[node], isFaked = { value = members }, true
			return node
		end
		return kit.fake(node, members)
	end,
	-- From here on so many frames come in a second.
	fps = function(rate)
		if rawType(rate) ~= "number" or not (rate > 0) then
			error(`fps takes the frames of a second, and got {show(rate)}`, 2)
		end
		frame = 1 / rate
		frameAt = now + frame
	end,
	model = kit.model,
	char = bodyPart(function(model)
		return model
	end),
	root = bodyPart(function(model)
		return model:FindFirstChild("HumanoidRootPart")
	end),
	hum = bodyPart(function(model)
		return model:FindFirstChildOfClass("Humanoid")
	end),
}
local isLoading = false
-- What the scripts a test run was asked for know beside the globals, as live
-- Luau does.
local function named(required, isOutside)
	return function(_, name)
		local value = globals[name]
		if value ~= nil then
			return value
		elseif names[name] then
			return names[name]
		elseif isLoading then
			-- Who that is shows once the script asks for it.
			return nil
		end
		local number = if name == "me" then 1 else tonumber(string.match(name, "^p([1-9]%d?)$"))
		if number then
			return kit.playerAt(number)
		elseif not isOutside then
			return nil
		end
		local module = moduleCalled(name)
		if module then
			return required(module, debug.info(2, "l"))
		end
		local service = host.service(name)
		return service and game:GetService(name)
	end
end
local function run(name, source, own, route)
	local env = { script = own }
	local function required(found, line)
		local result = load(found, route or { from = if line > 0 then `{name}:{line}` else name, through = {} })
		if result.problem then
			error(result.problem, 0)
		end
		return result.value
	end
	setmetatable(env, { __index = if route == nil then named(required, own == nil) else globals })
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
		return required(found, debug.info(2, "l"))
	end
	isLoading = true
	local works, chunk = pcall(host.compile, name, source, env)
	isLoading = false
	if not works then
		return false, (string.match(tostring(chunk), "^[^\n]*"))
	end
	return complete(chunk)
end
-- Why a module did not load, with the way from the script that was asked for to
-- it. Those on the way fail with the same words.
local explained = {}
local function onItsWay(problem, route)
	if explained[problem] then
		return problem
	end
	local through = if #route.through == 0 then "" else ` through {table.concat(route.through, " > ")}`
	local told = `{problem}; {route.from} loads it{through}`
	explained[told] = true
	return told
end
function load(node, route)
	local id = node[kit.HELD].row
	if loaded[node] == nil then
		if id == nil then
			error(`{node:GetFullName()} has no source`, 0)
		end
		loaded[node] = { problem = `{node:GetFullName()} is required again while it still loads: its requires go in a circle` }
		local name, source = host.script(id)
		local further = { from = route.from, through = table.clone(route.through) }
		table.insert(further.through, node.Name)
		local results = table.pack(run(name, source, node, further))
		if not results[1] then
			loaded[node] = { problem = onItsWay(results[2], route) }
		elseif results.n ~= 2 then
			loaded[node] = { problem = `{name} returned {results.n - 1} values; a module returns exactly one` }
		else
			loaded[node] = { value = results[2] }
		end
	end
	return loaded[node]
end

-- Renium's side reads it as it is when a run ends before its time.
local report = { passed = 0, skipped = 0, failures = {}, returned = {}, printed = printed, notes = notes }
host.report = report
failures = report.failures
-- Each side has modules of its own, as in a game.
local bySide = { client = {}, server = {} }
for _, file in asked do
	report.at, frame = file.name, 1 / 60
	if isFaked then
		bySide, isFaked = { client = {}, server = {} }, false
	end
	local own = file.id and nodeOf(file.id)
	kit.side = sideOf(file, own)
	loaded = bySide[if kit.side == "client" then "client" else "server"]
	kit.start()
	scope, listed = nil, {}
	scope = newScope(file.name)
	local top = scope
	local name, source = file.name, file.source
	if file.id then
		name, source = host.script(file.id)
	end
	local results = table.pack(run(name, source, own))
	local loads, value = results[1], results[2]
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
	-- A script without tests may be asked for what it returns.
	if loads and #listed == 0 and results.n > 1 and typeof(value) ~= "function" then
		local texts = {}
		for index = 2, results.n do
			table.insert(texts, show(results[index], 0, 1000, 8))
		end
		local isText = results.n == 2 and rawType(value) == "string"
		table.insert(report.returned, { file = file.name, text = if isText then value else table.concat(texts, ", ") })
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
		report.at = titled(one.scope, one.name)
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
			fail(report.at, table.concat(problems, "\n"))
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
