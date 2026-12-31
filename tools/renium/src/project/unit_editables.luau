-- EditableMesh and EditableImage of a test without Studio, and what
-- AssetService makes of them. Loaded when a test asks for the first one.
local kit = ...
local HELD, needsStudio, typeof, rawType = kit.HELD, kit.needsStudio, kit.typeof, kit.rawType
local of, methods, get, put = kit.of, kit.methods, kit.get, kit.put

local CASTS = { number = "double", CFrame = "CoordinateFrame", boolean = "bool", table = "Dictionary" }
-- The argument, or Roblox's error for one of another kind.
local function need(value, kind, index, level)
	if rawType(value) == "vector" and kind == "Vector3" or typeof(value) == kind then
		return value
	end
	local given = if typeof(value) == "EnumItem" then tostring(value.EnumType) else CASTS[typeof(value)] or typeof(value)
	error(
		if value == nil then `Argument {index} missing or nil` else `Unable to cast {given} to {CASTS[kind] or kind}`,
		(level or 2) + 1
	)
end
local function half(number)
	return vector.create(number, 0, 0).x
end

-- Objects are no instances: they have no name and no parent.
local metas = {}
local function newObject(class, held)
	local meta = metas[class]
	if meta == nil then
		local own, info = of(methods, class), kit.classOf(class)
		meta = { __type = "Object" }
		function meta.__index(object, key)
			local method = own[key]
			if method then
				return method
			end
			local state = rawget(object, HELD)
			if key == "ClassName" then
				return class
			elseif state.shown[key] ~= nil then
				return state.shown[key]
			end
			local member = kit.memberOf(info, key)
			if not member then
				error(`{key} is not a valid member of {class}`, 2)
			elseif member.event then
				return kit.signalOf(state, key)
			end
			return member.method or member.closed or function()
				needsStudio(`{class}:{key}`, 2)
			end
		end
		function meta.__newindex(object, key)
			local member = kit.memberOf(info, key)
			error(
				if member and member.property
					then `Unable to assign property {key}. Property is read only`
					else `{key} is not a valid member of {class}`,
				2
			)
		end
		function meta.__tostring()
			return class
		end
		metas[class] = meta
	end
	held.class, held.shown, held.values = kit.classOf(class), held.shown or {}, {}
	return setmetatable({ [HELD] = held }, meta)
end

-- Meshes ---------------------------------------------------------------------

-- An id is the place of an element in its list, above it the kind and how
-- often the place was given anew.
local VERTEX, NORMAL, COLOR, UV, FACE, BONE = 1, 2, 3, 4, 5, 6
local NAMES = { "Vertex", "Normal", "Color", "UV", "Face", "Bone" }
local ABOVE = 2 ^ 32
local AGAIN = 8 * ABOVE
local MOST = { [VERTEX] = 60000, [FACE] = 20000 }

local Mesh = of(methods, "EditableMesh")

local function newList(kind)
	return { kind = kind, ids = {}, values = {}, order = {}, places = {}, free = {}, next = {} }
end
local function add(list, value)
	local slot = table.remove(list.free) or #list.ids + 1
	local id = list.next[slot] or list.kind * ABOVE + slot
	list.ids[slot], list.values[slot] = id, value
	table.insert(list.order, id)
	list.places[slot] = #list.order
	return id
end
local function forget(list, slot)
	list.next[slot] = list.ids[slot] + AGAIN
	list.ids[slot], list.values[slot] = false, false
	table.insert(list.free, slot)
end
-- The place of an element, or Studio's error for an id that is none.
local function slotOf(list, id, index, level)
	if rawType(id) ~= "number" then
		error(if id == nil then `Argument {index} missing or nil` else `Unable to cast {typeof(id)} to int64`, level + 1)
	end
	local slot = id % ABOVE
	if list.ids[slot] == id then
		return slot
	end
	local kind = id // ABOVE % 8
	if id == 0 or kind == list.kind then
		error("Invalid id", level + 1)
	end
	error(
		`Unexpected EditableMesh id type. Expected {NAMES[list.kind]} id, received {if NAMES[kind]
			then `{NAMES[kind]} id`
			else "value that doesn't appear to be an id"}`,
		level + 1
	)
end
local function newMesh(isFixed)
	local mesh = { shown = { FixedSize = isFixed == true } }
	for kind in NAMES do
		mesh[kind] = newList(kind)
	end
	-- By kind and the place of the face: the ids at its corners.
	mesh.corners = { [VERTEX] = {}, [NORMAL] = {}, [COLOR] = {}, [UV] = {} }
	-- By the place of the vertex: its faces.
	mesh.around, mesh.skins, mesh.poses, mesh.triangles = {}, {}, {}, 0
	return newObject("EditableMesh", mesh), mesh
end

local function addVertex(mesh, at, level)
	if #mesh[VERTEX].order >= MOST[VERTEX] then
		error("Vertex count above limit", level + 1)
	end
	local id = add(mesh[VERTEX], at)
	mesh.around[id % ABOVE] = {}
	return id
end
local function cornerOf(vertices, vertex)
	return table.find(vertices, vertex)
end
local function newAttribute(mesh, kind)
	-- A normal that is `false` follows from the faces around it.
	return add(mesh[kind], if kind == NORMAL then false elseif kind == UV then Vector2.zero else { Color3.new(1, 1, 1), 1 })
end
local function addFace(mesh, vertices, level)
	local size = #vertices - 2
	for _, vertex in vertices do
		if rawType(vertex) ~= "number" or mesh[VERTEX].ids[vertex % ABOVE] ~= vertex then
			error(`Unable to add new {if size == 1 then "triangle" else "face"}, vertex id {vertex} is invalid`, level + 1)
		end
	end
	if mesh.triangles + size > MOST[FACE] then
		error("Triangle count above limit", level + 1)
	end
	local id = add(mesh[FACE], true)
	local slot = id % ABOVE
	for kind = NORMAL, UV do
		local corners = table.create(#vertices)
		for index, vertex in vertices do
			-- A corner takes what its vertex has at another face.
			local other = mesh.around[vertex % ABOVE][1]
			if other then
				local at = other % ABOVE
				corners[index] = mesh.corners[kind][at][cornerOf(mesh.corners[VERTEX][at], vertex)]
			else
				corners[index] = newAttribute(mesh, kind)
			end
		end
		mesh.corners[kind][slot] = corners
	end
	mesh.corners[VERTEX][slot] = vertices
	for index, vertex in vertices do
		if cornerOf(vertices, vertex) == index then
			table.insert(mesh.around[vertex % ABOVE], id)
		end
	end
	mesh.triangles += size
	mesh.isShaped = false
	return id
end
local function leave(mesh, vertices, face)
	for _, vertex in vertices do
		local around = mesh.around[vertex % ABOVE]
		local at = table.find(around, face)
		if at then
			table.remove(around, at)
		end
	end
end
local function removeFace(mesh, id, slot)
	leave(mesh, mesh.corners[VERTEX][slot], id)
	mesh.triangles -= #mesh.corners[VERTEX][slot] - 2
	for _, corners in mesh.corners do
		corners[slot] = false
	end
	-- The last face takes the place in the order.
	local faces = mesh[FACE]
	local last = table.remove(faces.order)
	if last ~= id then
		faces.order[faces.places[slot]] = last
		faces.places[last % ABOVE] = faces.places[slot]
	end
	forget(faces, slot)
	mesh.isShaped = false
end
-- Works out the normals that nobody set: what the faces around face, each by
-- the square of the sine of its corner.
local function shape(mesh)
	if mesh.isShaped then
		return
	end
	local at, normals = mesh[VERTEX].values, mesh[NORMAL]
	local sums = table.create(#normals.ids, vector.zero)
	for _, face in mesh[FACE].order do
		local slot = face % ABOVE
		local vertices, own = mesh.corners[VERTEX][slot], mesh.corners[NORMAL][slot]
		local size = #vertices
		local first = at[vertices[1] % ABOVE]
		local out = vector.cross(
			at[vertices[3] % ABOVE] - first,
			at[vertices[if size == 4 then 4 else 1] % ABOVE] - at[vertices[2] % ABOVE]
		)
		local size2 = vector.magnitude(out)
		out = if size2 > 0 then out / size2 else vector.zero
		for index = 1, size do
			local here = at[vertices[index] % ABOVE]
			local one = at[vertices[index % size + 1] % ABOVE] - here
			local other = at[vertices[(index - 2) % size + 1] % ABOVE] - here
			local by = vector.dot(one, one) * vector.dot(other, other)
			if by > 0 then
				sums[own[index] % ABOVE] += out * (1 - vector.dot(one, other) ^ 2 / by)
			end
		end
	end
	for slot, sum in sums do
		local size = vector.magnitude(sum)
		sums[slot] = if size > 0 then sum / size else vector.zero
	end
	mesh.shaped, mesh.isShaped = sums, true
end
local function normalAt(mesh, slot)
	local own = mesh[NORMAL].values[slot]
	if own then
		return own
	end
	shape(mesh)
	return mesh.shaped[slot] or vector.zero
end
-- A color keeps whole bytes.
local function byteOf(share)
	return math.clamp(share * 256, 0, 255) // 1
end
local function asBytes(color)
	return Color3.fromRGB(byteOf(color.R), byteOf(color.G), byteOf(color.B))
end

function Mesh.Destroy(object)
	local mesh = rawget(object, HELD)
	local _, empty = newMesh(true)
	for key, value in empty do
		mesh[key] = value
	end
end
function Mesh.Clear(object)
	local mesh = rawget(object, HELD)
	local _, empty = newMesh(mesh.shown.FixedSize)
	for key, value in empty do
		mesh[key] = value
	end
end
function Mesh.IdDebugString(_, id)
	need(id, "number", 1)
	local kind = id // ABOVE % 8
	local letter = string.sub("vncufb", kind, kind)
	if kind == 0 or letter == "" then
		return "Invalid"
	end
	local again = id // AGAIN
	return `{letter}{id % ABOVE}{if again > 0 then `,{again + 1}` else ""}`
end

function Mesh.AddVertex(object, at)
	local mesh = rawget(object, HELD)
	return addVertex(mesh, need(at, "Vector3", 1), 2)
end
function Mesh.AddNormal(object, normal)
	local mesh = rawget(object, HELD)
	return add(mesh[NORMAL], if normal == nil then false else need(normal, "Vector3", 1))
end
function Mesh.AddUV(object, uv)
	local mesh = rawget(object, HELD)
	return add(mesh[UV], need(uv, "Vector2", 1))
end
function Mesh.AddColor(object, color, alpha)
	local mesh = rawget(object, HELD)
	need(alpha, "number", 2)
	return add(mesh[COLOR], { asBytes(need(color, "Color3", 1)), byteOf(alpha) / 255 })
end
function Mesh.AddTriangle(object, one, two, three)
	local mesh = rawget(object, HELD)
	for index = 3, 1, -1 do
		need(select(index, one, two, three), "number", index)
	end
	return addFace(mesh, { one, two, three }, 2)
end
function Mesh.AddFace(object, ...)
	local mesh = rawget(object, HELD)
	local given = select("#", ...)
	for index = 1, given do
		local id = (select(index, ...))
		if rawType(id) ~= "number" then
			error(`invalid argument #{index + 1} to 'AddFace' (int64 expected, got {typeof(id)})`, 2)
		end
	end
	if given < 3 or given > 4 then
		error(`AddFace called with {given} vertices, currently only supports 3 or 4 vertices`, 2)
	end
	return addFace(mesh, { ... }, 2)
end
function Mesh.RemoveFace(object, id)
	local mesh = rawget(object, HELD)
	removeFace(mesh, id, slotOf(mesh[FACE], id, 1, 2))
end

function Mesh.GetPosition(object, id)
	local mesh = rawget(object, HELD)
	return mesh[VERTEX].values[slotOf(mesh[VERTEX], id, 1, 2)]
end
function Mesh.SetPosition(object, id, at)
	local mesh = rawget(object, HELD)
	need(at, "Vector3", 2)
	mesh[VERTEX].values[slotOf(mesh[VERTEX], id, 1, 2)] = at
	mesh.isShaped = false
end
function Mesh.GetNormal(object, id)
	local mesh = rawget(object, HELD)
	return normalAt(mesh, slotOf(mesh[NORMAL], id, 1, 2))
end
function Mesh.SetNormal(object, id, normal)
	local mesh = rawget(object, HELD)
	need(normal, "Vector3", 2)
	mesh[NORMAL].values[slotOf(mesh[NORMAL], id, 1, 2)] = normal
end
function Mesh.ResetNormal(object, id)
	local mesh = rawget(object, HELD)
	mesh[NORMAL].values[slotOf(mesh[NORMAL], id, 1, 2)] = false
end
function Mesh.GetUV(object, id)
	local mesh = rawget(object, HELD)
	return mesh[UV].values[slotOf(mesh[UV], id, 1, 2)]
end
function Mesh.SetUV(object, id, uv)
	local mesh = rawget(object, HELD)
	need(uv, "Vector2", 2)
	mesh[UV].values[slotOf(mesh[UV], id, 1, 2)] = uv
end
function Mesh.GetColor(object, id)
	local mesh = rawget(object, HELD)
	return mesh[COLOR].values[slotOf(mesh[COLOR], id, 1, 2)][1]
end
function Mesh.GetColorAlpha(object, id)
	local mesh = rawget(object, HELD)
	return half(mesh[COLOR].values[slotOf(mesh[COLOR], id, 1, 2)][2])
end
function Mesh.SetColor(object, id, color)
	local mesh = rawget(object, HELD)
	need(color, "Color3", 2)
	mesh[COLOR].values[slotOf(mesh[COLOR], id, 1, 2)][1] = asBytes(color)
end
function Mesh.SetColorAlpha(object, id, alpha)
	local mesh = rawget(object, HELD)
	need(alpha, "number", 2)
	mesh[COLOR].values[slotOf(mesh[COLOR], id, 1, 2)][2] = byteOf(alpha) / 255
end

-- The faces around a vertex, the newest first, or the ids at their corners.
local function aroundVertex(mesh, kind, id, slot)
	local around = mesh.around[slot]
	local found = table.create(#around)
	for index = #around, 1, -1 do
		local face = around[index]
		local at = face % ABOVE
		table.insert(found, if kind == FACE then face else mesh.corners[kind][at][cornerOf(mesh.corners[VERTEX][at], id)])
	end
	return found
end
-- The faces or the vertices of the corners that have an id.
local function having(mesh, id, isFace)
	local kind, found = id // ABOVE % 8, {}
	for _, face in mesh[FACE].order do
		local at = face % ABOVE
		for index, own in mesh.corners[kind][at] do
			if own == id then
				table.insert(found, if isFace then face else mesh.corners[VERTEX][at][index])
			end
		end
	end
	return found
end
local function setCorners(mesh, slot, face, ids, kind, wrong, level)
	local corners = mesh.corners[kind][slot]
	local size = #need(ids, "table", 2, level + 1)
	if size ~= #corners and (kind ~= VERTEX or size < 3 or size > 4) then
		error(wrong, level + 1)
	end
	for index, id in ids do
		if rawType(id) ~= "number" or mesh[kind].ids[id % ABOVE] ~= id or kind == VERTEX and table.find(ids, id) ~= index then
			error(wrong, level + 1)
		end
	end
	if kind == VERTEX then
		leave(mesh, corners, face)
		for _, vertex in ids do
			table.insert(mesh.around[vertex % ABOVE], face)
		end
		for other = NORMAL, UV do
			local own = mesh.corners[other][slot]
			own[4] = if size == 4 then own[4] or newAttribute(mesh, other) else nil
		end
		mesh.triangles += size - #corners
	end
	mesh.corners[kind][slot] = table.clone(ids)
	mesh.isShaped = false
end
-- The place of a face, for the functions that say no more than how they are
-- called.
local function faceAt(mesh, id, count, level)
	local slot = if rawType(id) == "number" then id % ABOVE else 0
	if mesh[FACE].ids[slot] ~= id or id == nil then
		if rawType(id) == "number" and id // ABOVE % 8 == FACE then
			error("Invalid id", level + 1)
		end
		error(`EditableMesh function: expects {count} argument{if count == 1 then "" else "s"}`, level + 1)
	end
	return slot
end
local function cornerAt(mesh, vertex, face, level)
	slotOf(mesh[VERTEX], vertex, 1, level + 1)
	local slot = slotOf(mesh[FACE], face, 2, level + 1)
	local index = cornerOf(mesh.corners[VERTEX][slot], vertex)
	if index == nil then
		error("vertexId not found on requested face", level + 1)
	end
	return slot, index
end
for kind, name in { [VERTEX] = "Vertices", [NORMAL] = "Normals", [COLOR] = "Colors", [UV] = "UVs", [FACE] = "Faces", [BONE] = "Bones" } do
	Mesh[`Get{name}`] = function(object)
		return table.clone(rawget(object, HELD)[kind].order)
	end
	if kind <= UV then
		Mesh[`GetFace{name}`] = function(object, id)
			local mesh = rawget(object, HELD)
			return table.clone(mesh.corners[kind][faceAt(mesh, id, 1, 2)])
		end
		Mesh[`SetFace{name}`] = function(object, id, ids)
			local mesh = rawget(object, HELD)
			local slot = faceAt(mesh, id, 2, 2)
			local wrong = if kind == VERTEX
				then `SetFaceVertices: expects {#mesh.corners[VERTEX][slot]} arguments`
				else "EditableMesh function: expects 2 arguments"
			setCorners(mesh, slot, id, ids, kind, wrong, 2)
		end
	end
	if kind ~= VERTEX and kind ~= BONE then
		Mesh[`GetVertex{name}`] = function(object, id)
			local mesh = rawget(object, HELD)
			return aroundVertex(mesh, kind, id, slotOf(mesh[VERTEX], id, 1, 2))
		end
	end
end
for kind = NORMAL, UV do
	local name = NAMES[kind]
	Mesh[`GetVertexFace{name}`] = function(object, vertex, face)
		local mesh = rawget(object, HELD)
		local slot, index = cornerAt(mesh, vertex, face, 2)
		return mesh.corners[kind][slot][index]
	end
	Mesh[`SetVertexFace{name}`] = function(object, vertex, face, id)
		local mesh = rawget(object, HELD)
		local slot, index = cornerAt(mesh, vertex, face, 2)
		slotOf(mesh[kind], id, 3, 2)
		mesh.corners[kind][slot][index] = id
		mesh.isShaped = false
	end
	Mesh[`GetFacesWith{name}`] = function(object, id)
		local mesh = rawget(object, HELD)
		slotOf(mesh[kind], id, 1, 2)
		return having(mesh, id, true)
	end
	Mesh[`GetVerticesWith{name}`] = function(object, id)
		local mesh = rawget(object, HELD)
		slotOf(mesh[kind], id, 1, 2)
		return having(mesh, id, false)
	end
end
function Mesh.GetFacesWithAttribute(object, id)
	return having(rawget(object, HELD), need(id, "number", 1), true)
end
function Mesh.GetVerticesWithAttribute(object, id)
	local mesh = rawget(object, HELD)
	if need(id, "number", 1) // ABOVE % 8 == FACE then
		return table.clone(mesh.corners[VERTEX][slotOf(mesh[FACE], id, 1, 2)])
	end
	return having(mesh, id, false)
end
-- An edge that two faces have in opposite directions counts once.
function Mesh.GetAdjacentVertices(object, id)
	local mesh = rawget(object, HELD)
	local found, before, after = {}, {}, {}
	for _, face in Mesh.GetVertexFaces(object, id) do
		local vertices = mesh.corners[VERTEX][face % ABOVE]
		local index, size = cornerOf(vertices, id), #vertices
		local one, other = vertices[(index - 2) % size + 1], vertices[index % size + 1]
		if not after[one] then
			table.insert(found, one)
		end
		before[one] = true
		if not before[other] then
			table.insert(found, other)
		end
		after[other] = true
	end
	return found
end
function Mesh.GetAdjacentFaces(object, id)
	local mesh = rawget(object, HELD)
	local vertices, found = mesh.corners[VERTEX][slotOf(mesh[FACE], id, 1, 2)], {}
	for index, vertex in vertices do
		local other = vertices[index % #vertices + 1]
		for _, face in mesh.around[vertex % ABOVE] do
			-- Beside is who has the edge the other way round.
			local own = mesh.corners[VERTEX][face % ABOVE]
			local after = cornerOf(own, other)
			if after and own[after % #own + 1] == vertex and not table.find(found, face) then
				table.insert(found, face)
			end
		end
	end
	return found
end
function Mesh.RemoveUnused(object)
	local mesh = rawget(object, HELD)
	local used, removed = {}, {}
	for _, corners in mesh.corners do
		for _, ids in corners do
			for _, id in ids or {} do
				used[id] = true
			end
		end
	end
	for kind = VERTEX, UV do
		local list = mesh[kind]
		local order = list.order
		list.order = table.create(#order)
		for _, id in order do
			local slot = id % ABOVE
			if used[id] then
				table.insert(list.order, id)
				list.places[slot] = #list.order
			else
				table.insert(removed, id)
				forget(list, slot)
			end
		end
	end
	return removed
end

-- What a mesh looks like -----------------------------------------------------

local function boundsOf(mesh)
	local low, high = vector.one * math.huge, vector.one * -math.huge
	for _, at in mesh[VERTEX].values do
		if at then
			low, high = vector.min(low, at), vector.max(high, at)
		end
	end
	return low, high
end
function Mesh.GetSize(object)
	local low, high = boundsOf(rawget(object, HELD))
	return high - low
end
function Mesh.GetCenter(object)
	local mesh = rawget(object, HELD)
	if #mesh[VERTEX].order == 0 then
		return vector.zero
	end
	local low, high = boundsOf(mesh)
	return (low + high) / 2
end
-- Calls `run` with each triangle: the face and the places at its corners.
local function eachTriangle(mesh, run)
	local at = mesh[VERTEX].values
	for _, face in mesh[FACE].order do
		local vertices = mesh.corners[VERTEX][face % ABOVE]
		for index = 3, #vertices do
			local one, two, three = vertices[1], vertices[index - 1], vertices[index]
			run(face, one, two, three, at[one % ABOVE], at[two % ABOVE], at[three % ABOVE])
		end
	end
end
function Mesh.RaycastLocal(object, from, way)
	need(way, "Vector3", 2)
	need(from, "Vector3", 1)
	local best, found = 1, nil
	eachTriangle(rawget(object, HELD), function(face, one, two, three, a, b, c)
		local ab, ac = b - a, c - a
		local out = vector.cross(way, ac)
		local size = vector.dot(ab, out)
		if size == 0 then
			return
		end
		local off = from - a
		local second = vector.dot(off, out) / size
		local side = vector.cross(off, ab)
		local third = vector.dot(way, side) / size
		local far = vector.dot(ac, side) / size
		if second >= 0 and third >= 0 and second + third <= 1 and far >= 0 and far <= best then
			if found == nil or far < best then
				best = far
				found = { face, from + way * far, vector.create(1 - second - third, second, third), one, two, three }
			end
		end
	end)
	if found then
		return table.unpack(found)
	end
	return
end
-- The shares of a triangle's corners at its place nearest to a point.
local function nearestIn(point, a, b, c)
	local ab, ac, ap = b - a, c - a, point - a
	local d1, d2 = vector.dot(ab, ap), vector.dot(ac, ap)
	if d1 <= 0 and d2 <= 0 then
		return 1, 0, 0
	end
	local bp = point - b
	local d3, d4 = vector.dot(ab, bp), vector.dot(ac, bp)
	if d3 >= 0 and d4 <= d3 then
		return 0, 1, 0
	end
	local vc = d1 * d4 - d3 * d2
	if vc <= 0 and d1 >= 0 and d3 <= 0 then
		local share = d1 / (d1 - d3)
		return 1 - share, share, 0
	end
	local cp = point - c
	local d5, d6 = vector.dot(ab, cp), vector.dot(ac, cp)
	if d6 >= 0 and d5 <= d6 then
		return 0, 0, 1
	end
	local vb = d5 * d2 - d1 * d6
	if vb <= 0 and d2 >= 0 and d6 <= 0 then
		local share = d2 / (d2 - d6)
		return 1 - share, 0, share
	end
	local va = d3 * d6 - d5 * d4
	if va <= 0 and d4 >= d3 and d5 >= d6 then
		local share = (d4 - d3) / (d4 - d3 + d5 - d6)
		return 0, 1 - share, share
	end
	local whole = va + vb + vc
	return va / whole, vb / whole, vc / whole
end
function Mesh.FindClosestPointOnSurface(object, point)
	need(point, "Vector3", 1)
	local best, found = math.huge, {}
	eachTriangle(rawget(object, HELD), function(face, one, two, three, a, b, c)
		local x, y, z = nearestIn(point, a, b, c)
		local at = a * x + b * y + c * z
		local off = vector.magnitude(point - at)
		if off < best then
			best, found = off, { face, at, vector.create(x, y, z), one, two, three }
		end
	end)
	return table.unpack(found)
end
function Mesh.FindClosestVertex(object, point)
	need(point, "Vector3", 1)
	local mesh = rawget(object, HELD)
	local best, found = math.huge, 0
	for _, id in mesh[VERTEX].order do
		local off = vector.magnitude(mesh[VERTEX].values[id % ABOVE] - point)
		if off < best then
			best, found = off, id
		end
	end
	return found
end
function Mesh.FindVerticesWithinSphere(object, center, radius)
	need(radius, "number", 2)
	need(center, "Vector3", 1)
	local mesh = rawget(object, HELD)
	local found = {}
	for _, id in mesh[VERTEX].order do
		if vector.magnitude(mesh[VERTEX].values[id % ABOVE] - center) <= radius then
			table.insert(found, id)
		end
	end
	return found
end
function Mesh.Triangulate(object)
	local mesh = rawget(object, HELD)
	local at = mesh[VERTEX].values
	for _, face in table.clone(mesh[FACE].order) do
		local slot = face % ABOVE
		local vertices = mesh.corners[VERTEX][slot]
		if #vertices == 4 then
			local own = {}
			for kind, corners in mesh.corners do
				own[kind] = corners[slot]
			end
			local function off(one, other)
				return vector.magnitude(at[vertices[one] % ABOVE] - at[vertices[other] % ABOVE])
			end
			local function piece(one, two, three)
				local made = addFace(mesh, { vertices[one], vertices[two], vertices[three] }, 3) % ABOVE
				for kind = NORMAL, UV do
					mesh.corners[kind][made] = { own[kind][one], own[kind][two], own[kind][three] }
				end
			end
			local isEven = off(1, 3) <= off(2, 4)
			mesh.triangles -= 2
			piece(1, 2, if isEven then 3 else 4)
			mesh.triangles += 2
			removeFace(mesh, face, slot)
			piece(3, 4, if isEven then 1 else 2)
		end
	end
end
-- The faces take the vertices that are left. As in Studio those merged stay,
-- and the answer names none.
function Mesh.MergeVertices(object, tolerance)
	local mesh = rawget(object, HELD)
	need(tolerance, "number", 1)
	local at, merged, cells = mesh[VERTEX].values, {}, {}
	local size = math.max(tolerance, 1e-6)
	for _, id in mesh[VERTEX].order do
		local here = at[id % ABOVE]
		local cell = vector.floor(here / size)
		local same
		for x = -1, 1 do
			for y = -1, 1 do
				for z = -1, 1 do
					for _, other in cells[cell + vector.create(x, y, z)] or {} do
						if vector.magnitude(at[other % ABOVE] - here) <= tolerance then
							same = same or other
						end
					end
				end
			end
		end
		if same then
			merged[id] = same
		else
			cells[cell] = cells[cell] or {}
			table.insert(cells[cell], id)
		end
	end
	for _, face in mesh[FACE].order do
		local slot = face % ABOVE
		local vertices = mesh.corners[VERTEX][slot]
		leave(mesh, vertices, face)
		for index, id in vertices do
			vertices[index] = merged[id] or id
		end
		for index, id in vertices do
			if cornerOf(vertices, id) == index then
				table.insert(mesh.around[id % ABOVE], face)
			end
		end
	end
	mesh.isShaped = false
	return {}
end

-- Many at once ---------------------------------------------------------------

local function kindNamed(attribute, name, isNot)
	local kind = if typeof(attribute) == "EnumItem" then table.find(NAMES, attribute.Name) else nil
	if kind == nil then
		error("Invalid value for enum 'MeshAttribute'", 3)
	elseif isNot[kind] then
		error(`{name}: {attribute} is not supported`, 3)
	end
	return kind
end
local function batched(value, kind)
	if typeof(value) ~= kind then
		error(`invalid argument #-1 ({kind} expected, got {typeof(value)})`, 3)
	end
	return value
end
function Mesh.BatchAdd(object, attribute, data, alphas)
	local mesh = rawget(object, HELD)
	local kind = kindNamed(attribute, "BatchAdd", {})
	need(data, "table", 2)
	local made = table.create(#data)
	if kind == COLOR and (rawType(alphas) ~= "table" or #alphas ~= #data) then
		error("BatchAdd(Enum.MeshAttribute.Color, ...): expects 2 arguments (colors, alphas)", 2)
	end
	-- Studio makes the faces from the last to the first.
	local isFace = kind == FACE
	for index = if isFace then #data else 1, if isFace then 1 else #data, if isFace then -1 else 1 do
		local value = data[index]
		if kind == VERTEX then
			made[index] = addVertex(mesh, batched(value, "Vector3"), 2)
		elseif kind == FACE then
			made[index] = addFace(mesh, table.clone(batched(value, "table")), 2)
		elseif kind == NORMAL then
			made[index] = add(mesh[NORMAL], batched(value, "Vector3"))
		elseif kind == UV then
			made[index] = add(mesh[UV], batched(value, "Vector2"))
		else
			made[index] = add(mesh[COLOR], { asBytes(batched(value, "Color3")), byteOf(batched(alphas[index], "number")) / 255 })
		end
	end
	return made
end
function Mesh.BatchRemove(object, ids)
	local mesh = rawget(object, HELD)
	for _, id in need(ids, "table", 1) do
		slotOf(mesh[FACE], id, 1, 2)
	end
	for _, id in ids do
		local slot = id % ABOVE
		if mesh[FACE].ids[slot] == id then
			removeFace(mesh, id, slot)
		end
	end
end
-- The kind all ids of a batch have.
local function kindOfAll(ids, name)
	need(ids, "table", 1, 3)
	local first = ids[1]
	local kind = if rawType(first) == "number" then first // ABOVE % 8 else VERTEX
	if kind < VERTEX or kind > UV then
		error(`{name}: unsupported ID type {kind}`, 3)
	end
	return kind
end
function Mesh.BatchGetValues(object, ids)
	local mesh = rawget(object, HELD)
	local kind = kindOfAll(ids, "BatchGetValues")
	local list, values, alphas = mesh[kind], table.create(#ids), nil
	for index, id in ids do
		local slot = slotOf(list, id, 1, 2)
		if kind == NORMAL then
			values[index] = normalAt(mesh, slot)
		elseif kind == COLOR then
			alphas = alphas or table.create(#ids)
			values[index], alphas[index] = list.values[slot][1], half(list.values[slot][2])
		else
			values[index] = list.values[slot]
		end
	end
	if alphas then
		return values, alphas
	end
	return values
end
local SETS = { [VERTEX] = "SetPosition", [NORMAL] = "SetNormal", [UV] = "SetUV" }
function Mesh.BatchSetValues(object, ids, values)
	local mesh = rawget(object, HELD)
	local kind = kindOfAll(ids, "BatchSetValues")
	if values == nil and kind == NORMAL then
		for _, id in ids do
			mesh[NORMAL].values[slotOf(mesh[NORMAL], id, 1, 2)] = false
		end
		return
	elseif #need(values, "table", 2) ~= #ids then
		error("BatchSetValues: ids and values arrays must be the same length", 2)
	end
	for index, id in ids do
		slotOf(mesh[kind], id, 1, 2)
		local value = values[index]
		local set = Mesh[SETS[kind] or if rawType(value) == "number" then "SetColorAlpha" else "SetColor"]
		set(object, id, need(value, if kind == UV then "Vector2" elseif kind ~= COLOR then "Vector3" else typeof(value), 2))
	end
end
function Mesh.BatchGetFaceAttributes(object, attribute, ids)
	local mesh = rawget(object, HELD)
	local kind = kindNamed(attribute, "BatchGetFaceAttributes", { [FACE] = true })
	local found = table.create(#need(ids, "table", 2))
	for index, id in ids do
		found[index] = table.clone(mesh.corners[kind][slotOf(mesh[FACE], id, 2, 2)])
	end
	return found
end
function Mesh.BatchSetFaceAttributes(object, faces, lists)
	local mesh = rawget(object, HELD)
	need(faces, "table", 1)
	if #need(lists, "table", 2) ~= #faces then
		error("BatchSetFaceAttributes: faceIds and attrIdArrays arrays must be the same length", 2)
	end
	for index, face in faces do
		local ids = need(lists[index], "table", 2)
		local slot = slotOf(mesh[FACE], face, 1, 2)
		local count = #mesh.corners[VERTEX][slot]
		local wrong = if #ids ~= count
			then `BatchSetFaceAttributes: inner array at index {index} has {#ids} elements but face has {count} corners`
			else "Invalid id"
		setCorners(mesh, slot, face, ids, kindOfAll(ids, "BatchSetFaceAttributes"), wrong, 2)
	end
end
function Mesh.BatchGetVertexAttributes(object, attribute, ids)
	local mesh = rawget(object, HELD)
	local kind = kindNamed(attribute, "BatchGetVertexAttributes", { [VERTEX] = true })
	local found = table.create(#need(ids, "table", 2))
	for index, id in ids do
		found[index] = aroundVertex(mesh, kind, id, slotOf(mesh[VERTEX], id, 2, 2))
	end
	return found
end
function Mesh.BatchGetVertexFaceAttributes(object, attribute, vertices, faces)
	local mesh = rawget(object, HELD)
	local kind = kindNamed(attribute, "BatchGetVertexFaceAttributes", { [VERTEX] = true, [FACE] = true })
	need(faces, "table", 3)
	local found = table.create(#need(vertices, "table", 2))
	for index, vertex in vertices do
		local slot, corner = cornerAt(mesh, vertex, faces[index], 2)
		found[index] = mesh.corners[kind][slot][corner]
	end
	return found
end
function Mesh.BatchSetVertexFaceAttributes(object, vertices, faces, ids)
	local mesh = rawget(object, HELD)
	need(ids, "table", 3)
	need(faces, "table", 2)
	for index, vertex in need(vertices, "table", 1) do
		local kind = kindOfAll(ids, "BatchSetVertexFaceAttributes")
		local slot, corner = cornerAt(mesh, vertex, faces[index], 2)
		slotOf(mesh[kind], ids[index], 3, 2)
		mesh.corners[kind][slot][corner] = ids[index]
	end
	mesh.isShaped = false
end

-- Bones ----------------------------------------------------------------------

local function boneNamed(mesh, name)
	for _, id in mesh[BONE].order do
		if mesh[BONE].values[id % ABOVE].Name == name then
			return id
		end
	end
	return nil
end
local function boneOf(mesh, id, level)
	return mesh[BONE].values[slotOf(mesh[BONE], id, 1, level + 1)]
end
function Mesh.AddBone(object, asked)
	local mesh = rawget(object, HELD)
	need(asked, "table", 1)
	for _, key in { "Name", "CFrame", "Virtual" } do
		if asked[key] == nil then
			error(`Missing bone {key} value`, 2)
		end
	end
	if boneNamed(mesh, asked.Name) then
		error("EditableMesh Error: Bone name already exists in the mesh", 2)
	end
	if asked.ParentId then
		slotOf(mesh[BONE], asked.ParentId, 1, 2)
	end
	return add(mesh[BONE], { Name = asked.Name, Parent = asked.ParentId or 0, CFrame = asked.CFrame, IsVirtual = asked.Virtual })
end
function Mesh.RemoveBone(object, id)
	local mesh = rawget(object, HELD)
	local bones = mesh[BONE]
	local slot = slotOf(bones, id, 1, 2)
	table.remove(bones.order, table.find(bones.order, id))
	forget(bones, slot)
	for _, other in bones.values do
		if other and other.Parent == id then
			other.Parent = 0
		end
	end
	for _, skin in mesh.skins do
		local at = table.find(skin.bones, id)
		if at then
			table.remove(skin.bones, at)
			table.remove(skin.weights, at)
		end
	end
end
for _, field in { "Name", "Parent", "CFrame", "IsVirtual" } do
	Mesh[`GetBone{field}`] = function(object, id)
		return boneOf(rawget(object, HELD), id, 2)[field]
	end
end
function Mesh.GetBoneByName(object, name)
	return boneNamed(rawget(object, HELD), need(name, "string", 1)) or error(`No bone named "{name}"`, 2)
end
function Mesh.SetBoneName(object, id, name)
	local mesh = rawget(object, HELD)
	need(name, "string", 2)
	local bone, other = boneOf(mesh, id, 2), boneNamed(mesh, name)
	if other and other ~= id then
		error("EditableMesh Error: Bone name already exists in the mesh", 2)
	end
	bone.Name = name
end
function Mesh.SetBoneParent(object, id, parent)
	local mesh = rawget(object, HELD)
	local bone = boneOf(mesh, id, 2)
	local above = parent
	while above and above ~= 0 do
		if above == id then
			error("EditableMesh Error: Invalid bone parent", 2)
		end
		above = boneOf(mesh, above, 2).Parent
	end
	bone.Parent = parent
end
function Mesh.SetBoneCFrame(object, id, frame)
	need(frame, "CFrame", 2)
	boneOf(rawget(object, HELD), id, 2).CFrame = frame
end
function Mesh.SetBoneIsVirtual(object, id, isVirtual)
	need(isVirtual, "boolean", 2)
	boneOf(rawget(object, HELD), id, 2).IsVirtual = isVirtual
end
local NONE = table.freeze({ bones = {}, weights = {} })
function Mesh.GetVertexBones(object, id)
	local mesh = rawget(object, HELD)
	return table.clone((mesh.skins[slotOf(mesh[VERTEX], id, 1, 2)] or NONE).bones)
end
function Mesh.GetVertexBoneWeights(object, id)
	local mesh = rawget(object, HELD)
	return table.clone((mesh.skins[slotOf(mesh[VERTEX], id, 1, 2)] or NONE).weights)
end
function Mesh.SetVertexBones(object, id, bones)
	local mesh = rawget(object, HELD)
	local slot = slotOf(mesh[VERTEX], id, 1, 2)
	for _, bone in need(bones, "table", 2) do
		slotOf(mesh[BONE], bone, 2, 2)
	end
	local old = (mesh.skins[slot] or NONE).weights
	local weights = table.create(#bones, 0)
	for index in bones do
		weights[index] = old[index] or 0
	end
	mesh.skins[slot] = { bones = table.clone(bones), weights = weights }
end
function Mesh.SetVertexBoneWeights(object, id, weights)
	local mesh = rawget(object, HELD)
	local skin = mesh.skins[slotOf(mesh[VERTEX], id, 1, 2)] or NONE
	if #need(weights, "table", 2) ~= #skin.bones then
		error("Number of bone weights provided does not match number of bone ids", 2)
	end
	for index, weight in weights do
		skin.weights[index] = half(math.clamp(need(weight, "number", 2), 0, 1))
	end
end
-- The poses of a face: by the action, where its bones go.
function Mesh.GetFacsPoses(object)
	local found = {}
	for action in rawget(object, HELD).poses do
		table.insert(found, action)
	end
	table.sort(found, function(one, other)
		return one.Value < other.Value
	end)
	return found
end
function Mesh.GetFacsPose(object, action)
	local pose = rawget(object, HELD).poses[need(action, "EnumItem", 1)] or NONE
	return table.clone(pose.bones), table.clone(pose.weights)
end
function Mesh.SetFacsPose(object, action, bones, frames)
	local mesh = rawget(object, HELD)
	need(frames, "table", 3)
	for _, bone in need(bones, "table", 2) do
		boneOf(mesh, bone, 2)
	end
	mesh.poses[need(action, "EnumItem", 1)] = { bones = table.clone(bones), weights = table.clone(frames) }
end
function Mesh.GetFacsCorrectivePoses()
	return {}
end

-- Images ---------------------------------------------------------------------

local Image = of(methods, "EditableImage")

local function newImage(width, height)
	return newObject("EditableImage", {
		shown = { Size = Vector2.new(width, height) },
		width = width,
		height = height,
		pixels = buffer.create(width * height * 4),
	})
end
function Image.Destroy(object)
	local image = rawget(object, HELD)
	image.width, image.height, image.pixels = 1, 1, buffer.create(4)
	image.shown.Size = Vector2.one
end
-- The rectangle a call is about in whole pixels, or Studio's error for one
-- that is not in the image.
local function areaOf(object, name, given, position, size)
	if position == nil or size == nil then
		error(`EditableImage:{name} expects {given} arguments`, 3)
	end
	need(position, "Vector2", 1, 3)
	need(size, "Vector2", 2, 3)
	local image = rawget(object, HELD)
	local x, y, width, height = position.X // 1, position.Y // 1, size.X // 1, size.Y // 1
	if x < 0 or y < 0 then
		error(`EditableImage:{name} expects position.X and position.Y to be greater than 0`, 3)
	elseif width <= 0 or height <= 0 then
		error(`EditableImage:{name} expects size.X and size.Y to be greater than 0`, 3)
	elseif x + width > image.width or y + height > image.height then
		error(`EditableImage:{name} expects position + size to be within EditableImage bounds`, 3)
	end
	return image, x, y, width, height
end
function Image.ReadPixelsBuffer(object, position, size)
	local image, x, y, width, height = areaOf(object, "ReadPixelsBuffer", 2, position, size)
	local read = buffer.create(width * height * 4)
	for row = 0, height - 1 do
		buffer.copy(read, row * width * 4, image.pixels, ((y + row) * image.width + x) * 4, width * 4)
	end
	return read
end
function Image.WritePixelsBuffer(object, position, size, pixels)
	if pixels == nil then
		error("EditableImage:WritePixelsBuffer expects 3 arguments", 2)
	end
	local image, x, y, width, height = areaOf(object, "WritePixelsBuffer", 3, position, size)
	if buffer.len(need(pixels, "buffer", 3)) ~= width * height * 4 then
		error("EditableImage:WritePixelsBuffer expects buffer length to equal size.X * size.Y * 4 bytes", 2)
	end
	for row = 0, height - 1 do
		buffer.copy(image.pixels, ((y + row) * image.width + x) * 4, pixels, row * width * 4, width * 4)
	end
end

-- How a drawn part of a color meets the one below it, both 0 to 255. Studio
-- rounds each of these its own way.
local function doubled(one, other)
	return if one < 128 then 2 * one * other // 255 else 255 - 2 * (255 - one) * (255 - other) // 255
end
local MIXES = {
	Multiply = function(below, own)
		return math.ceil(below * own / 255)
	end,
	Screen = function(below, own)
		return 255 - (255 - below) * (255 - own) // 255
	end,
	Overlay = doubled,
	HardLight = function(below, own)
		return doubled(own, below)
	end,
	SoftLight = function(below, own)
		local d, s = below / 255, own / 255
		if s <= 0.5 then
			return 255 * (d - (1 - 2 * s) * d * (1 - d)) // 1
		end
		local lit = if d <= 0.25 then ((16 * d - 12) * d + 4) * d else math.sqrt(d)
		return 255 * (d + (2 * s - 1) * (lit - d)) // 1
	end,
	Difference = function(below, own)
		return math.abs(below - own)
	end,
	Darken = math.min,
	Lighten = math.max,
}
local function toward(from: number, to: number, share: number): number
	local by = (to - from) * share
	return from + if by < 0 then math.ceil(by) else math.floor(by)
end
-- Draws one pixel with a color of 0 to 255 over what is there.
local function blend(pixels: buffer, at: number, r: number, g: number, b: number, a: number, how: string, alphas: string)
	local belowR, belowG = buffer.readu8(pixels, at), buffer.readu8(pixels, at + 1)
	local belowB, belowA = buffer.readu8(pixels, at + 2), buffer.readu8(pixels, at + 3)
	local share, alpha = a / 255, a
	if how == "BlendSourceOver" then
		local rest = belowA * (1 - share)
		alpha = a + rest
		if alpha > 0 then
			r, g, b = (r * a + belowR * rest) // alpha, (g * a + belowG * rest) // alpha, (b * a + belowB * rest) // alpha
		end
	elseif how == "AlphaBlend" then
		alpha = belowA + (a - belowA) * share
		r, g, b = belowR + (r - belowR) * share, belowG + (g - belowG) * share, belowB + (b - belowB) * share
	elseif how == "Add" then
		alpha = math.min(belowA + a, 255)
		r, g, b = math.min(belowR + r * share, 255), math.min(belowG + g * share, 255), math.min(belowB + b * share, 255)
	elseif how == "Subtract" then
		alpha = math.max(belowA - a, 0)
		r, g, b = math.max(math.ceil(belowR - r * share), 0), math.max(math.ceil(belowG - g * share), 0), math.max(math.ceil(belowB - b * share), 0)
	elseif how == "NormalMapBlend" then
		alpha = belowA + (a - belowA) * share
		local below = vector.create(belowR, belowG, belowB)
		local normal = vector.normalize(vector.floor(below + (vector.create(r, g, b) - below) * share) / 127.5 - vector.one)
		r, g, b = (normal.x + 1) * 127.5 + 0.5, (normal.y + 1) * 127.5 + 0.5, (normal.z + 1) * 127.5 + 0.5
	elseif how ~= "Overwrite" then
		local mix = MIXES[how]
		alpha = mix(belowA, a)
		r, g, b = mix(belowR, r), mix(belowG, g), mix(belowB, b)
		if how ~= "Multiply" then
			r, g, b = toward(belowR, r, share), toward(belowG, g, share), toward(belowB, b, share)
		end
	end
	if alphas ~= "LockCanvasColor" then
		buffer.writeu8(pixels, at, r // 1)
		buffer.writeu8(pixels, at + 1, g // 1)
		buffer.writeu8(pixels, at + 2, b // 1)
	end
	if alphas ~= "LockCanvasAlpha" then
		buffer.writeu8(pixels, at + 3, alpha // 1)
	end
end
local function nameOf(item, without, enum)
	if item == nil then
		return without
	elseif typeof(item) == "EnumItem" then
		return item.Name
	end
	local found = if type(item) == "number" then kit.enumOf(enum):FromValue(item) else kit.enumOf(enum):FromName(item)
	return if found then found.Name else error(`Invalid value for enum '{enum}'`, 3)
end
-- The parts of a color and how solid it is, as bytes.
local function inkOf(color, transparency)
	local clear = if transparency == nil then 0 else need(transparency, "number", 4, 3)
	return byteOf(color.R), byteOf(color.G), byteOf(color.B), byteOf(1 - clear)
end
function Image.DrawRectangle(object, position, size, color, transparency, how, alphas)
	need(color, "Color3", 3)
	need(size, "Vector2", 2)
	need(position, "Vector2", 1)
	local image = rawget(object, HELD)
	local x, y, width, height = position.X // 1, position.Y // 1, size.X // 1, size.Y // 1
	if x < 0 or y < 0 then
		error("EditableImage:DrawRectangle expects position.X and position.Y to be greater than or equal to 0", 2)
	elseif width <= 0 or height <= 0 then
		error("EditableImage:DrawRectangle expects size.X and size.Y to be greater than 0", 2)
	elseif x >= image.width or y >= image.height then
		error("EditableImage:DrawRectangle expects position to be within EditableImage bounds", 2)
	elseif x + width > image.width or y + height > image.height then
		error("EditableImage:DrawRectangle expects position + size to be within EditableImage bounds", 2)
	end
	local r, g, b, a = inkOf(color, transparency)
	local combine, alpha = nameOf(how, "Overwrite", "ImageCombineType"), nameOf(alphas, "Default", "ImageAlphaType")
	for row = y, y + height - 1 do
		for column = x, x + width - 1 do
			blend(image.pixels, (row * image.width + column) * 4, r, g, b, a, combine, alpha)
		end
	end
end
function Image.DrawCircle(object, center, radius, color, transparency, how, edge, alphas)
	need(color, "Color3", 3)
	need(radius, "number", 2)
	need(center, "Vector2", 1)
	if radius <= 0 then
		error("EditableImage:DrawCircle expects radius must be > 0", 2)
	end
	local image = rawget(object, HELD)
	local x, y = center.X // 1, center.Y // 1
	local r, g, b, a = inkOf(color, transparency)
	local combine, alpha, isSoft = nameOf(how, "Overwrite", "ImageCombineType"), nameOf(alphas, "Default", "ImageAlphaType"), nameOf(edge, "Enabled", "AntiAliasing") == "Enabled"
	for row = math.max(y - radius, 0), math.min(y + radius, image.height - 1) do
		for column = math.max(x - radius, 0), math.min(x + radius, image.width - 1) do
			local inside = radius - math.sqrt((column - x) ^ 2 + (row - y) ^ 2)
			if isSoft then
				inside = math.clamp(inside, 0, 1)
				inside = inside * inside * (3 - 2 * inside)
			end
			if inside > 0 or inside == 0 and not isSoft then
				blend(image.pixels, (row * image.width + column) * 4, r, g, b, if isSoft then a * inside // 1 else a, combine, alpha)
			end
		end
	end
end
function Image.DrawLine(object, from, to, color, transparency, how, edge, alphas)
	need(color, "Color3", 3)
	need(to, "Vector2", 2)
	need(from, "Vector2", 1)
	local image = rawget(object, HELD)
	for index, at in { from, to } do
		local name = `p{index}`
		if at.X < 0 or at.Y < 0 then
			error(`EditableImage:DrawLine expects {name} to be greater than or equal to 0, 0`, 2)
		elseif at.X >= image.width or at.Y >= image.height then
			error(`EditableImage:DrawLine expects {name} to be within EditableImage bounds`, 2)
		end
	end
	local x, y, wayX, wayY = from.X // 1, from.Y // 1, to.X // 1 - from.X // 1, to.Y // 1 - from.Y // 1
	local r, g, b, a = inkOf(color, transparency)
	local combine, alpha, isSoft = nameOf(how, "Overwrite", "ImageCombineType"), nameOf(alphas, "Default", "ImageAlphaType"), nameOf(edge, "Enabled", "AntiAliasing") == "Enabled"
	local isSteep = math.abs(wayY) > math.abs(wayX)
	local long, short = if isSteep then wayY else wayX, if isSteep then wayX else wayY
	local function dot(along, across, solid)
		local column, row = x + if isSteep then across else along, y + if isSteep then along else across
		if solid >= 1 and column >= 0 and row >= 0 and column < image.width and row < image.height then
			blend(image.pixels, (row * image.width + column) * 4, r, g, b, solid // 1, combine, alpha)
		end
	end
	for along = 0, long, if long < 0 then -1 else 1 do
		local across = if long == 0 then 0 else short * along / long
		if isSoft then
			local low = across // 1
			-- The ends count half, and a line of one pixel is two of them.
			local solid = if long == 0 then a * 0.75 elseif along == 0 or along == long then a / 2 else a
			dot(along, low, solid * (1 - (across - low)))
			dot(along, low + 1, solid * (across - low))
		else
			-- Halfway between two both are drawn.
			local one, other = math.ceil(across - 0.5), math.floor(across + 0.5)
			dot(along, one, a)
			if other ~= one then
				dot(along, other, a)
			end
		end
	end
end
-- What another image has, which may be this very one.
local function sourceOf(image, index, level)
	if typeof(image) ~= "Object" or image.ClassName ~= "EditableImage" then
		need(if typeof(image) == "Object" then image.ClassName else image, "EditableImage", index, level + 1)
	end
	local held = rawget(image, HELD)
	local pixels = buffer.create(buffer.len(held.pixels))
	buffer.copy(pixels, 0, held.pixels)
	return pixels, held.width, held.height
end
function Image.DrawImage(object, position, drawn, how, alphas)
	local source, wide, high = sourceOf(drawn, 2, 2)
	need(position, "Vector2", 1)
	local image = rawget(object, HELD)
	local x, y = position.X // 1, position.Y // 1
	local combine, alpha = nameOf(how, "AlphaBlend", "ImageCombineType"), nameOf(alphas, "Default", "ImageAlphaType")
	for row = math.max(y, 0), math.min(y + high, image.height) - 1 do
		for column = math.max(x, 0), math.min(x + wide, image.width) - 1 do
			local from = ((row - y) * wide + column - x) * 4
			blend(
				image.pixels,
				(row * image.width + column) * 4,
				buffer.readu8(source, from),
				buffer.readu8(source, from + 1),
				buffer.readu8(source, from + 2),
				buffer.readu8(source, from + 3),
				combine,
				alpha
			)
		end
	end
end
function Image.DrawImageTransformed(object, position, scale, rotation, drawn, options)
	local source, wide, high = sourceOf(drawn, 4, 2)
	need(rotation, "number", 3)
	need(scale, "Vector2", 2)
	need(position, "Vector2", 1)
	options = options or {}
	local image = rawget(object, HELD)
	local combine, isSmooth = nameOf(options.CombineType, "AlphaBlend", "ImageCombineType"), nameOf(options.SamplingMode, "Default", "ResamplerMode") == "Default"
	local pivot = options.PivotPoint or Vector2.new(wide / 2, high / 2)
	local alpha = nameOf(options.AlphaBlendType, "Default", "ImageAlphaType")
	local cos, sin = math.cos(math.rad(rotation)), math.sin(math.rad(rotation))
	-- The box around the drawn corners.
	local lowX, lowY, highX, highY = math.huge, math.huge, -math.huge, -math.huge
	for _, x in { 0, wide } do
		for _, y in { 0, high } do
			local offX, offY = (x - pivot.X) * scale.X, (y - pivot.Y) * scale.Y
			local atX, atY = position.X + offX * cos - offY * sin, position.Y + offX * sin + offY * cos
			lowX, lowY, highX, highY = math.min(lowX, atX), math.min(lowY, atY), math.max(highX, atX), math.max(highY, atY)
		end
	end
	local function part(x, y, at)
		return buffer.readu8(source, (math.clamp(y, 0, high - 1) * wide + math.clamp(x, 0, wide - 1)) * 4 + at)
	end
	for row = math.max(lowY // 1, 0), math.min(math.ceil(highY), image.height) - 1 do
		for column = math.max(lowX // 1, 0), math.min(math.ceil(highX), image.width) - 1 do
			local offX, offY = column + 0.5 - position.X, row + 0.5 - position.Y
			local x, y = (offX * cos + offY * sin) / scale.X + pivot.X, (offY * cos - offX * sin) / scale.Y + pivot.Y
			if x >= 0 and y >= 0 and x < wide and y < high then
				local r, g, b, a
				if isSmooth then
					local leftX, topY = (x - 0.5) // 1, (y - 0.5) // 1
					local shareX, shareY = x - 0.5 - leftX, y - 0.5 - topY
					local function between(at)
						local top = part(leftX, topY, at) * (1 - shareX) + part(leftX + 1, topY, at) * shareX
						local bottom = part(leftX, topY + 1, at) * (1 - shareX) + part(leftX + 1, topY + 1, at) * shareX
						return (top * (1 - shareY) + bottom * shareY + 0.5) // 1
					end
					r, g, b, a = between(0), between(1), between(2), between(3)
				else
					r, g, b, a = part(x // 1, y // 1, 0), part(x // 1, y // 1, 1), part(x // 1, y // 1, 2), part(x // 1, y // 1, 3)
				end
				blend(image.pixels, (row * image.width + column) * 4, r, g, b, a, combine, alpha)
			end
		end
	end
end

-- AssetService ---------------------------------------------------------------

-- What a content holds, or an error where that is no object of the class.
local function objectIn(content, class, level, wrong)
	need(content, "Content", 1, level + 1)
	local object = content.Object or content.Opaque
	if object == nil then
		if content.SourceType.Name == "None" then
			error(if class == "EditableImage" then "Failed to load texture " else "Invalid Content.SourceType (None)", level + 1)
		end
		needsStudio(`Loading {content.Uri}`, level + 1)
	elseif object.ClassName ~= class then
		error(wrong, level + 1)
	end
	return rawget(object, HELD)
end
local function copyOf(value)
	if rawType(value) ~= "table" or getmetatable(value) then
		return value
	end
	local copy = {}
	for key, item in value do
		copy[key] = copyOf(item)
	end
	return copy
end

local made = {}
function made.CreateEditableImage(asked)
	local size = asked and need(asked, "table", 1, 3).Size
	if size ~= nil and typeof(size) ~= "Vector2" then
		error("AssetService:CreateEditableImage: Size Val should be a Vector2", 3)
	end
	local width, height = if size then size.X // 1 else 512, if size then size.Y // 1 else 512
	if width <= 0 or height <= 0 then
		error("AssetService:CreateEditableImage expects size.X and size.Y to be positive", 3)
	elseif width > 2048 or height > 2048 then
		error("AssetService:CreateEditableImage expects size.X and size.Y to be less than 2048", 3)
	end
	return newImage(width, height)
end
function made.CreateEditableImageAsync(content)
	local image = objectIn(content, "EditableImage", 3, "AssetService:CreateEditableImageAsync: Object is expected to be an EditableImage.")
	local copy = newImage(image.width, image.height)
	buffer.copy(rawget(copy, HELD).pixels, 0, image.pixels)
	return copy
end
function made.CreateEditableMesh()
	return (newMesh(false))
end
function made.CreateEditableMeshAsync(content, options)
	local mesh = objectIn(content, "EditableMesh", 3, "AssetService:CreateEditableMeshAsync: Object is expected to be an EditableMesh.")
	local copy, into = newMesh(not options or options.FixedSize ~= false)
	for key, value in mesh do
		if key ~= "shown" and key ~= "class" and key ~= "values" and key ~= "signals" then
			into[key] = copyOf(value)
		end
	end
	return copy
end
function made.CreateDataModelContentAsync(content)
	need(content, "Content", 1, 3)
	local object = content.Object or content.Opaque
	if object == nil then
		return Enum.CreateContentResult.Success, content
	end
	local copy
	if object.ClassName == "EditableMesh" then
		copy = made.CreateEditableMeshAsync(content)
		copy:RemoveUnused()
	else
		copy = made.CreateEditableImageAsync(content)
	end
	return Enum.CreateContentResult.Success, kit.opaque(copy)
end
local CHOICES = { "CollisionFidelity", "RenderFidelity", "FluidFidelity" }
function made.CreateMeshPartAsync(content, options)
	local mesh = objectIn(content, "EditableMesh", 3, "Invalid Content.Object. Expected EditableMesh, got Object")
	if #mesh[FACE].order == 0 then
		error("Invalid mesh. Cannot create a MeshPart from an empty mesh. Mesh has no faces.", 3)
	end
	for name, value in options or {} do
		if not table.find(CHOICES, name) then
			error(`'{name}' is not a valid MeshPart creation option`, 3)
		elseif typeof(value) ~= "EnumItem" or tostring(value.EnumType) ~= name then
			error(`'{name}' should be of type 'Enum.{name}'`, 3)
		end
	end
	local part = kit.newNode("MeshPart")
	local low, high = boundsOf(mesh)
	local size = vector.max(high - low, vector.one * 0.001)
	put(part, "MeshContent", content)
	put(part, "Size", size)
	put(part, "CollisionFidelity", Enum.CollisionFidelity.Default)
	part[HELD].values.MeshSize = size
	part[HELD].values.HasSkinnedMesh = next(mesh.skins) ~= nil
	for name, value in options or {} do
		put(part, name, value)
	end
	return part
end
return made
