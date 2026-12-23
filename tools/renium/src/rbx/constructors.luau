-- Roblox's value types as code writes them. A value is a table with its type
-- and the JSON of it: { Vector3 = { 1, 2, 3 } }.

local CFrameValue = {}

local function value(kind, held)
	return setmetatable({ [kind] = held }, if kind == "CFrame" then CFrameValue else nil)
end

local function held(given, kind, name)
	if type(given) ~= "table" or rawget(given, kind) == nil then
		error(`{name} needs a {kind} here`, 0)
	end
	return rawget(given, kind)
end

local function isKind(given, kind)
	return type(given) == "table" and rawget(given, kind) ~= nil
end

local function numbers(name, count, ...)
	local list = table.create(count, 0)
	for index = 1, count do
		local given = select(index, ...)
		if given ~= nil then
			if type(given) ~= "number" then
				error(`{name} takes numbers`, 0)
			end
			list[index] = given
		end
	end
	return list
end

local function colors(name, limit, ...)
	local list = numbers(name, 3, ...)
	for _, channel in list do
		if channel < 0 or channel > limit then
			local rgb = if limit == 1 then `; write Color3.fromRGB({table.concat(list, ", ")})` else ""
			error(`{name} takes channels from 0 to {limit}, got {channel}{rgb}`, 0)
		end
	end
	return value("Color3", { r = list[1] / limit, g = list[2] / limit, b = list[3] / limit })
end

local function product(left, right)
	local out = table.create(12, 0)
	for row = 0, 2 do
		local x, y, z = left[4 + row * 3], left[5 + row * 3], left[6 + row * 3]
		out[1 + row] = left[1 + row] + x * right[1] + y * right[2] + z * right[3]
		for column = 4, 6 do
			out[column + row * 3] = x * right[column] + y * right[column + 3] + z * right[column + 6]
		end
	end
	return out
end

function CFrameValue.__mul(left, right)
	return value("CFrame", product(held(left, "CFrame", "CFrame * CFrame"), held(right, "CFrame", "CFrame * CFrame")))
end

local function moved(sign)
	return function(left, right)
		local out = table.clone(held(left, "CFrame", "CFrame + Vector3"))
		for axis, distance in held(right, "Vector3", "CFrame + Vector3") do
			out[axis] += sign * distance
		end
		return value("CFrame", out)
	end
end

CFrameValue.__add = moved(1)
CFrameValue.__sub = moved(-1)

local function dot(a, b)
	return a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
end

local function cross(a, b)
	return { a[2] * b[3] - a[3] * b[2], a[3] * b[1] - a[1] * b[3], a[1] * b[2] - a[2] * b[1] }
end

local function unit(a, name)
	local length = math.sqrt(dot(a, a))
	if length < 1e-6 then
		error(`{name} has no direction from these arguments; give the turn with CFrame.Angles`, 0)
	end
	return { a[1] / length, a[2] / length, a[3] / length }
end

-- The place `at` with the columns of its rotation.
local function matrix(at, x, y, z)
	return value("CFrame", { at[1], at[2], at[3], x[1], y[1], z[1], x[2], y[2], z[2], x[3], y[3], z[3] })
end

local function looking(name, at, back, up)
	local z = unit(back, name)
	local x = unit(cross(if up then held(up, "Vector3", name) else { 0, 1, 0 }, z), name)
	return matrix(at, x, cross(z, x), z)
end

local function turned(axis, angle)
	local s, c = math.sin(angle), math.cos(angle)
	local x, y, z = axis[1], axis[2], axis[3]
	local t = 1 - c
	local out = {
		0, 0, 0,
		t * x * x + c, t * x * y - s * z, t * x * z + s * y,
		t * x * y + s * z, t * y * y + c, t * y * z - s * x,
		t * x * z - s * y, t * y * z + s * x, t * z * z + c,
	}
	for index, cell in out do
		out[index] = if math.abs(cell) < 1e-9 then 0 else cell
	end
	return out
end

local function angles(name, order)
	return function(...)
		local given = numbers(name, 3, ...)
		local turns = {
			X = turned({ 1, 0, 0 }, given[1]),
			Y = turned({ 0, 1, 0 }, given[2]),
			Z = turned({ 0, 0, 1 }, given[3]),
		}
		return value("CFrame", product(product(turns[order[1]], turns[order[2]]), turns[order[3]]))
	end
end

local function sequence(kind, item)
	return function(first, second)
		local keypoints = {}
		if type(first) == "table" and #first > 0 then
			for _, keypoint in first do
				table.insert(keypoints, held(keypoint, `{kind}Keypoint`, `{kind}.new`))
			end
		else
			keypoints[1] = { time = 0, value = item(first) }
			keypoints[2] = { time = 1, value = item(if second == nil then first else second) }
		end
		return value(kind, { keypoints = keypoints })
	end
end

local function number(given)
	return numbers("NumberSequence.new", 1, given)[1]
end

local function color(given)
	return { Color3 = held(given, "Color3", "ColorSequence.new") }
end

local function font(name, address)
	return function(family, weight, style)
		return value("Font", {
			family = address(family),
			weight = if weight then held(weight, "EnumItem", name).name else nil,
			style = if style then held(style, "EnumItem", name).name else nil,
		})
	end
end

local function items(kind, name)
	return function(...)
		local names = {}
		for _, item in { ... } do
			table.insert(names, held(item, "EnumItem", name).name)
		end
		return value(kind, names)
	end
end

local library = {
	Vector2 = {
		new = function(...)
			return value("Vector2", numbers("Vector2.new", 2, ...))
		end,
		zero = value("Vector2", { 0, 0 }),
		one = value("Vector2", { 1, 1 }),
		xAxis = value("Vector2", { 1, 0 }),
		yAxis = value("Vector2", { 0, 1 }),
	},
	Vector3 = {
		new = function(...)
			return value("Vector3", numbers("Vector3.new", 3, ...))
		end,
		zero = value("Vector3", { 0, 0, 0 }),
		one = value("Vector3", { 1, 1, 1 }),
		xAxis = value("Vector3", { 1, 0, 0 }),
		yAxis = value("Vector3", { 0, 1, 0 }),
		zAxis = value("Vector3", { 0, 0, 1 }),
	},
	UDim = {
		new = function(...)
			return value("UDim", numbers("UDim.new", 2, ...))
		end,
	},
	UDim2 = {
		new = function(first, second, ...)
			if isKind(first, "UDim") then
				local x, y = held(first, "UDim", "UDim2.new"), held(second, "UDim", "UDim2.new")
				return value("UDim2", { x[1], x[2], y[1], y[2] })
			end
			return value("UDim2", numbers("UDim2.new", 4, first, second, ...))
		end,
		fromScale = function(...)
			local scale = numbers("UDim2.fromScale", 2, ...)
			return value("UDim2", { scale[1], 0, scale[2], 0 })
		end,
		fromOffset = function(...)
			local offset = numbers("UDim2.fromOffset", 2, ...)
			return value("UDim2", { 0, offset[1], 0, offset[2] })
		end,
	},
	Color3 = {
		new = function(...)
			return colors("Color3.new", 1, ...)
		end,
		fromRGB = function(...)
			return colors("Color3.fromRGB", 255, ...)
		end,
		fromHSV = function(...)
			local list = numbers("Color3.fromHSV", 3, ...)
			local h, s, v = list[1], list[2], list[3]
			local function channel(shift)
				local k = (shift + h * 6) % 6
				return v - v * s * math.clamp(math.min(k, 4 - k), 0, 1)
			end
			return colors("Color3.fromHSV", 1, channel(5), channel(3), channel(1))
		end,
		fromHex = function(hex)
			if type(hex) ~= "string" or not hex:match("^#?%x+$") then
				error(`Color3.fromHex takes text such as "#ff8800"`, 0)
			end
			return value("Color3", `#{(hex:gsub("#", ""))}`)
		end,
	},
	BrickColor = {
		new = function(name)
			return value("BrickColor", name)
		end,
	},
	CFrame = {
		new = function(first, second, ...)
			if isKind(first, "Vector3") then
				local at = held(first, "Vector3", "CFrame.new")
				if second ~= nil then
					local to = held(second, "Vector3", "CFrame.new")
					return looking("CFrame.new", at, { at[1] - to[1], at[2] - to[2], at[3] - to[3] })
				end
				return matrix(at, { 1, 0, 0 }, { 0, 1, 0 }, { 0, 0, 1 })
			end
			local count = select("#", first, second, ...)
			local list = numbers("CFrame.new", 12, first, second, ...)
			if count == 12 then
				return value("CFrame", list)
			elseif count == 7 then
				local x, y, z, w = list[4], list[5], list[6], list[7]
				local s = 2 / (x * x + y * y + z * z + w * w)
				return value("CFrame", {
					list[1], list[2], list[3],
					1 - s * (y * y + z * z), s * (x * y - z * w), s * (x * z + y * w),
					s * (x * y + z * w), 1 - s * (x * x + z * z), s * (y * z - x * w),
					s * (x * z - y * w), s * (y * z + x * w), 1 - s * (x * x + y * y),
				})
			elseif count > 3 then
				error("CFrame.new takes a place, a place and a target, 7 or 12 numbers", 0)
			end
			return matrix(list, { 1, 0, 0 }, { 0, 1, 0 }, { 0, 0, 1 })
		end,
		identity = value("CFrame", { 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1 }),
		Angles = angles("CFrame.Angles", { "X", "Y", "Z" }),
		fromEulerAnglesXYZ = angles("CFrame.fromEulerAnglesXYZ", { "X", "Y", "Z" }),
		fromEulerAnglesYXZ = angles("CFrame.fromEulerAnglesYXZ", { "Y", "X", "Z" }),
		fromOrientation = angles("CFrame.fromOrientation", { "Y", "X", "Z" }),
		fromAxisAngle = function(axis, angle)
			local name = "CFrame.fromAxisAngle"
			return value("CFrame", turned(unit(held(axis, "Vector3", name), name), numbers(name, 1, angle)[1]))
		end,
		lookAt = function(at, target, up)
			local name = "CFrame.lookAt"
			local from, to = held(at, "Vector3", name), held(target, "Vector3", name)
			return looking(name, from, { from[1] - to[1], from[2] - to[2], from[3] - to[3] }, up)
		end,
		lookAlong = function(at, direction, up)
			local name = "CFrame.lookAlong"
			local along = held(direction, "Vector3", name)
			return looking(name, held(at, "Vector3", name), { -along[1], -along[2], -along[3] }, up)
		end,
		fromMatrix = function(at, x, y, z)
			local name = "CFrame.fromMatrix"
			local right, up = held(x, "Vector3", name), held(y, "Vector3", name)
			local back = if z then held(z, "Vector3", name) else unit(cross(right, up), name)
			return matrix(held(at, "Vector3", name), right, up, back)
		end,
	},
	NumberRange = {
		new = function(low, high)
			return value("NumberRange", numbers("NumberRange.new", 2, low, if high == nil then low else high))
		end,
	},
	NumberSequenceKeypoint = {
		new = function(...)
			local list = numbers("NumberSequenceKeypoint.new", 3, ...)
			return value("NumberSequenceKeypoint", { time = list[1], value = list[2], envelope = list[3] })
		end,
	},
	NumberSequence = { new = sequence("NumberSequence", number) },
	ColorSequenceKeypoint = {
		new = function(time, given)
			local at = numbers("ColorSequenceKeypoint.new", 1, time)[1]
			return value("ColorSequenceKeypoint", { time = at, value = color(given) })
		end,
	},
	ColorSequence = { new = sequence("ColorSequence", color) },
	Rect = {
		new = function(first, second, ...)
			if isKind(first, "Vector2") then
				local low, high = held(first, "Vector2", "Rect.new"), held(second, "Vector2", "Rect.new")
				return value("Rect", { low[1], low[2], high[1], high[2] })
			end
			return value("Rect", numbers("Rect.new", 4, first, second, ...))
		end,
	},
	PhysicalProperties = {
		new = function(...)
			local count = select("#", ...)
			if count ~= 3 and count ~= 5 and count ~= 6 then
				error("PhysicalProperties.new takes 3, 5 or 6 numbers here", 0)
			end
			return value("PhysicalProperties", numbers("PhysicalProperties.new", count, ...))
		end,
	},
	Font = {
		new = font("Font.new", function(family)
			return family
		end),
		fromName = font("Font.fromName", function(name)
			return name
		end),
		fromId = font("Font.fromId", function(id)
			return `rbxassetid://{id}`
		end),
	},
	Axes = { new = items("Axes", "Axes.new") },
	Faces = { new = items("Faces", "Faces.new") },
	Ray = {
		new = function(origin, direction)
			return value("Ray", {
				origin = held(origin, "Vector3", "Ray.new"),
				direction = held(direction, "Vector3", "Ray.new"),
			})
		end,
	},
	Content = {
		fromUri = function(uri)
			return uri
		end,
		fromAssetId = function(id)
			return `rbxassetid://{id}`
		end,
	},
	Enum = setmetatable({}, {
		__index = function(_, enum)
			return setmetatable({}, {
				__index = function(_, name)
					return value("EnumItem", { enumType = enum, name = name })
				end,
			})
		end,
	}),
}

for name, constructors in library do
	if name ~= "Enum" then
		setmetatable(constructors, {
			__index = function(_, missing)
				error(`Renium knows no {name}.{missing}`, 0)
			end,
		})
	end
end
library.math = math
setmetatable(library, {
	__index = function(_, missing)
		error(`{missing} has no value here; write constants`, 0)
	end,
})

-- JSON has no word for a number without end.
local function plain(given)
	if type(given) == "table" then
		local out = {}
		for key, item in given do
			out[key] = plain(item)
		end
		return out
	elseif type(given) == "number" and (given ~= given or math.abs(given) == math.huge) then
		return { _type = "Float", value = if given ~= given then "nan" elseif given > 0 then "inf" else "-inf" }
	end
	return given
end

return library, plain
