-- What a world file has beside Luau itself, and how its functions are asked.
-- `host` is Renium's side, `materials` the numbers of the terrain materials.
local host, materials = ...

local VectorValue = {}
function VectorValue.Dot(a, b)
	return vector.dot(a, b)
end
function VectorValue.Cross(a, b)
	return vector.cross(a, b)
end
function VectorValue.Lerp(a, b, t)
	return a + (b - a) * t
end
host.vectors({
	__index = function(value, name)
		if name == "Magnitude" then
			return vector.magnitude(value)
		elseif name == "Unit" then
			return vector.normalize(value)
		end
		return VectorValue[name] or error(`a vector has no {name} here`, 2)
	end,
})
local function newVector(x, y, z)
	return vector.create(x or 0, y or 0, z or 0)
end
Vector3 = { new = newVector, zero = vector.zero, one = vector.one }
Vector2 = { new = newVector, zero = vector.zero, one = vector.create(1, 1, 0) }
Enum = { Material = setmetatable({}, {
	__index = function(_, name)
		return name
	end,
}) }

Random = {}
function Random.new(seed)
	local nextNumber = host.random(seed or 0)
	local random = {}
	function random.NextNumber(_, low, high)
		return if low then low + (high - low) * nextNumber() else nextNumber()
	end
	function random.NextInteger(_, low, high)
		return low + math.floor((high - low + 1) * nextNumber())
	end
	return random
end

-- The brightness of a picture laid over the world, and its red, green, blue
-- and alpha, from 0 to 1. A first run, which tells where the world is, sees
-- black.
function image(file)
	local sample, area = host.image(file), host.area
	return function(x, z)
		if area == nil then
			return 0, 0, 0, 0, 1
		end
		return sample((x - area[1]) / area[3], (z - area[2]) / area[4])
	end
end

-- A smooth way through points of {x, z} or {x, y, z}: how far x, z is from
-- its middle, how high it runs there and how far along that is. `ground(x, z)`
-- gives the height of the points that have none.
function path(points, ground)
	local ways = {}
	for index, point in points do
		local x, y, z
		if type(point) == "vector" then
			x, y, z = point.x, point.y, point.z
		elseif #point == 2 then
			x, z = point[1], point[2]
			y = if ground then ground(x, z) else 0
		else
			x, y, z = point[1], point[2], point[3]
		end
		if type(x) ~= "number" or type(y) ~= "number" or type(z) ~= "number" then
			error(`point {index} of a path is no \{x, z} or \{x, y, z}`, 2)
		end
		ways[index] = vector.create(x, y, z)
	end
	if #ways < 2 then
		error("a path needs two points", 2)
	end
	local dense = { ways[1] }
	for index = 1, #ways - 1 do
		local a, b = ways[index], ways[index + 1]
		local before, after = ways[index - 1] or a, ways[index + 2] or b
		local steps = math.max(math.ceil(vector.magnitude(b - a) / 8), 1)
		for step = 1, steps do
			local t = step / steps
			table.insert(dense, 0.5 * (2 * a + (b - before) * t + (2 * before - 5 * a + 4 * b - after) * t * t + (3 * a - before - 3 * b + after) * t * t * t))
		end
	end
	return host.path(dense)
end

local asked = {}
local height, surface

function asked.begin(world)
	surface = world.surface
	height = world.height or surface and function(_, _, y)
		return y
	end
	return height ~= nil and debug.info(height, "a") < 3
end

local function number(material)
	return materials[material] or error(host.unknown(tostring(material)), 0)
end

-- Calls `column` for the columns of 4 studs from `left` to `right` and `top` to
-- `bottom` of a tile whose corner is x0, z0.
local function each(name, x0, z0, left, right, top, bottom, column)
	local x, z
	local ok, problem = pcall(function()
		for row = top, bottom do
			z = z0 + row * 4 + 2
			for at = left, right do
				x = x0 + at * 4 + 2
				column(x, z, row * 32 + at)
			end
		end
	end)
	if not ok then
		error(`{problem} ({name} at {x}, {z})`, 0)
	end
end

-- The heights of a tile; `had` holds the ground there is.
function asked.fill(x0, z0, left, right, top, bottom, had, out)
	if height == nil then
		return
	end
	each("height", x0, z0, left, right, top, bottom, function(x, z, index)
		local at = index * 12
		local was, of = buffer.readf32(had, at), nil
		if was == was then
			of = asked.names[buffer.readu8(had, at + 8)]
		else
			was = nil
		end
		local y, material, water = height(x, z, was, of)
		if y == nil then
			return
		elseif type(y) ~= "number" or y ~= y then
			error(`height gives {if y ~= y then "no number" else typeof(y)}; it returns the height, a material and maybe a water level, or nil where the ground stays`, 0)
		end
		buffer.writef32(out, at, y)
		buffer.writeu8(out, at + 8, if material then number(material) elseif surface then 0 else number(of or "Grass"))
		if water then
			buffer.writef32(out, at + 4, water)
		end
	end)
end

-- The materials `height` left open.
function asked.paint(x0, z0, left, right, top, bottom, slopes, out)
	if surface == nil then
		return
	end
	each("surface", x0, z0, left, right, top, bottom, function(x, z, index)
		local y = buffer.readf32(out, index * 12)
		if y == y and buffer.readu8(out, index * 12 + 8) == 0 then
			local material = surface(x, z, y, buffer.readf32(slopes, index * 4))
			buffer.writeu8(out, index * 12 + 8, number(material or "Grass"))
		end
	end)
end

return asked
