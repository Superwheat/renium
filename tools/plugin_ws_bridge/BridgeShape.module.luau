local AssetService = game:GetService("AssetService")
local EncodingService = game:GetService("EncodingService")
local SerializationService = game:GetService("SerializationService")

local BridgeShape = {}

-- What is nearer to a thing than this leaves a camera no room between both.
local ROOM = 2.5
local MOST_PARTS = 3000
local MOST_NEAR = 400
-- One answer ends with the thing that goes beyond one of these.
local MOST_BYTES = 6 * 1024 * 1024
local MOST_UNIONS = 200
local MOST_SECONDS = 5
local MOST_RUNNING = 40
local READING_SECONDS = 20
local TERRAIN_SPOTS = {
	Vector3.zero,
	Vector3.new(0.5, 0, 0.5),
	Vector3.new(-0.5, 0, 0.5),
	Vector3.new(0.5, 0, -0.5),
	Vector3.new(-0.5, 0, -0.5),
}

-- The corners and triangles of a mesh, or nil where Studio does not give them.
local function trianglesOf(content): buffer?
	local ok, mesh = pcall(AssetService.CreateEditableMeshAsync, AssetService, content)
	if not ok or mesh == nil then
		return nil
	end
	local ids = mesh:GetVertices()
	local corners, faces = mesh:BatchGetValues(ids), mesh:BatchGetFaceAttributes(Enum.MeshAttribute.Vertex, mesh:GetFaces())
	mesh:Destroy()
	local numbers, count = {}, 0
	for index, id in ids do
		numbers[id] = index - 1
	end
	for _, face in faces do
		count += #face - 2
	end
	local data = buffer.create(8 + 12 * (#ids + count))
	buffer.writeu32(data, 0, #ids)
	buffer.writeu32(data, 4, count)
	local at = 8
	for _, corner in corners do
		buffer.writef32(data, at, corner.X)
		buffer.writef32(data, at + 4, corner.Y)
		buffer.writef32(data, at + 8, corner.Z)
		at += 12
	end
	for _, face in faces do
		for index = 3, #face do
			buffer.writeu32(data, at, numbers[face[1]])
			buffer.writeu32(data, at + 4, numbers[face[index - 1]])
			buffer.writeu32(data, at + 8, numbers[face[index]])
			at += 12
		end
	end
	return data
end

-- The unions among `parts` as a model file, which has their triangles.
local function saved(parts): string
	local copies = {}
	for index, part in parts do
		copies[index] = part:Clone()
		copies[index]:ClearAllChildren()
	end
	return buffer.tostring(EncodingService:Base64Encode(SerializationService:SerializeInstancesAsync(copies)))
end

local function kindOf(part): string
	if part:FindFirstChildWhichIsA("DataModelMesh") then
		return "Box"
	elseif part:IsA("MeshPart") then
		return "Mesh"
	elseif part:IsA("Part") then
		return part.Shape.Name
	end
	return if part:IsA("PartOperation") and part.Archivable then "Union"
		elseif part:IsA("WedgePart") then "Wedge"
		elseif part:IsA("CornerWedgePart") then "CornerWedge"
		elseif part:IsA("VehicleSeat") then "Block"
		else "Box"
end

-- `context`: `find(path)` gives an instance or nil and an error, `things(target)`
-- what a folder holds one by one, `partsOf(thing)` its visible parts, `box(thing,
-- parts)` the place and size of the box around them and `pathOf(part)` a path.
function BridgeShape.create(context)
	local api = {}

	local function entry(part, box: CFrame, near: boolean?)
		local surface = part:FindFirstChildWhichIsA("SurfaceAppearance")
		local texture = if surface then surface.ColorMap elseif part:IsA("MeshPart") then part.TextureID else ""
		local color = part.Color
		return {
			path = context.pathOf(part),
			kind = kindOf(part),
			at = { box:ToObjectSpace(part.CFrame):GetComponents() },
			size = { part.Size.X, part.Size.Y, part.Size.Z },
			color = { math.round(color.R * 255), math.round(color.G * 255), math.round(color.B * 255) },
			colored = part:IsA("PartOperation") and not part.UsePartColor or nil,
			look = `{part.Material.Name} {part.MaterialVariant} {texture}`,
			clear = part.Transparency >= 0.1
				or part.Material == Enum.Material.ForceField
				or surface ~= nil and surface.AlphaMode == Enum.AlphaMode.Transparency
				or nil,
			doubleSided = part:IsA("MeshPart") and part.DoubleSided or nil,
			near = near,
		}
	end

	-- What stands so near to a thing that no camera fits between, the ground
	-- under it too.
	local function around(thing, box: CFrame, size: Vector3, add)
		local params = OverlapParams.new()
		params:AddToFilter(thing)
		params.MaxParts = MOST_NEAR
		for _, part in workspace:GetPartBoundsInBox(box, size + Vector3.one * 2 * ROOM, params) do
			local over = part:FindFirstAncestorWhichIsA("Model")
			if part.Transparency < 0.95 and not part:IsA("Terrain") and not (over and over:FindFirstChildWhichIsA("Humanoid")) then
				add(part, true)
			end
		end
		local rays, top = RaycastParams.new(), -math.huge
		rays.FilterType = Enum.RaycastFilterType.Include
		rays:AddToFilter(workspace.Terrain)
		for _, spot in TERRAIN_SPOTS do
			local from = box * (size * (spot + Vector3.yAxis / 2))
			local hit = workspace:Raycast(from, -Vector3.yAxis * (size.Y + ROOM), rays)
			top = math.max(top, if hit then hit.Position.Y - box.Position.Y else -math.huge)
		end
		return top
	end

	-- `read` keeps the meshes and unions that this answer has read so far.
	local function shapeOf(thing, read)
		local parts = context.partsOf(thing)
		local told = { path = context.pathOf(thing), parts = {}, bytes = 0, data = "" }
		if #parts >= MOST_PARTS then
			told.large = true
			return told
		end
		local box, size = context.box(thing, parts)
		local used = {}
		local function add(part, near: boolean?)
			local one = entry(part, box, near)
			if one.kind == "Mesh" then
				local content = part.MeshContent
				-- A test's client does not get a mesh that a script made in Edit.
				local key = content.Uri or content.Object or ""
				if read.meshes[key] == nil then
					read.meshes[key] = { waits = true }
					task.spawn(function()
						read.meshes[key].data = trianglesOf(content)
						read.meshes[key].waits = nil
					end)
				end
				used[key] = used[key] or {}
				table.insert(used[key], one)
			elseif one.kind == "Union" then
				one.mesh = #read.unions
				table.insert(read.unions, part)
			end
			table.insert(told.parts, one)
		end
		for _, part in parts do
			add(part)
		end
		if thing:IsDescendantOf(workspace) then
			local top = around(thing, box, size, add)
			if top > -math.huge then
				table.insert(told.parts, {
					path = "Workspace.Terrain",
					kind = "Block",
					at = { 0, top - 4, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1 },
					size = { size.X + 200, 8, size.Z + 200 },
					look = "Terrain",
					near = true,
				})
			end
		end
		local deadline, meshes = os.clock() + READING_SECONDS, {}
		for key, users in used do
			local mesh = read.meshes[key]
			while mesh.waits and os.clock() < deadline do
				task.wait()
			end
			for _, one in users do
				one.kind = if mesh.data then "Mesh" else "Box"
				one.mesh = #meshes
			end
			if mesh.data then
				table.insert(meshes, mesh.data)
				told.bytes += buffer.len(mesh.data)
			end
		end
		local data, at = buffer.create(told.bytes), 0
		for _, mesh in meshes do
			buffer.copy(data, at, mesh)
			at += buffer.len(mesh)
		end
		local packed = EncodingService:CompressBuffer(data, Enum.CompressionAlgorithm.Zstd, 1)
		told.data = buffer.tostring(EncodingService:Base64Encode(packed))
		return told
	end

	-- The shapes of the thing at a path, or of the things in that folder from the
	-- one with the number `first` on, as many as go into one answer, and the
	-- number of the `next` one. Their meshes are read side by side.
	function api.shapes(params)
		local target, problem = context.find(params.shape)
		if target == nil then
			return { ok = false, error = problem }
		end
		local things, told, read = context.things(target), {}, { meshes = {}, unions = {} }
		local last = math.min(#things, if params.most then params.first + params.most - 1 else #things)
		local index, running, bytes, deadline = params.first, 0, 0, os.clock() + MOST_SECONDS
		while index <= last and bytes < MOST_BYTES and #read.unions < MOST_UNIONS and os.clock() < deadline do
			local place = index - params.first + 1
			index += 1
			running += 1
			task.spawn(function()
				local ok, shape = pcall(shapeOf, things[place + params.first - 1], read)
				told[place] = if ok then shape else {}
				problem = if ok then problem else shape
				bytes += if ok then #shape.data else 0
				running -= 1
			end)
			while running >= MOST_RUNNING do
				task.wait()
			end
		end
		while running > 0 do
			task.wait()
		end
		if problem then
			return { ok = false, error = tostring(problem) }
		end
		local ok, file = pcall(saved, read.unions)
		return {
			ok = true,
			things = told,
			unions = if ok and #read.unions > 0 then file else nil,
			next = if index <= last then index else nil,
		}
	end

	return api
end

return BridgeShape
