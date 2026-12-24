-- What a side holds by asset, largest first, with the instances that use it.
-- The sizes are the engine's own.
local BridgeAssets = {}

local MB = 1024 * 1024
local PAGE = 500
local IMAGES = {
	Decal = { "Texture" }, MeshPart = { "TextureID" }, SpecialMesh = { "TextureId" },
	SurfaceAppearance = { "ColorMap", "NormalMap", "RoughnessMap", "MetalnessMap" },
	MaterialVariant = { "ColorMap", "NormalMap", "RoughnessMap", "MetalnessMap" },
	ImageLabel = { "Image" }, ImageButton = { "Image" }, ParticleEmitter = { "Texture" }, Beam = { "Texture" }, Trail = { "Texture" },
	Sky = { "SkyboxBk", "SkyboxDn", "SkyboxFt", "SkyboxLf", "SkyboxRt", "SkyboxUp", "SunTextureId", "MoonTextureId" },
	Shirt = { "ShirtTemplate" }, Pants = { "PantsTemplate" }, ShirtGraphic = { "Graphic" },
}
-- Where an instance shows what a script made.
local MADE = {
	MeshPart = { "MeshContent", "TextureContent" }, Decal = { "TextureContent" }, FileMesh = { "MeshContent", "TextureContent" },
	SurfaceAppearance = { "ColorMapContent", "NormalMapContent", "RoughnessMapContent", "MetalnessMapContent" },
	ImageLabel = { "ImageContent" }, ImageButton = { "ImageContent" }, ParticleEmitter = { "TextureContent" }, Beam = { "TextureContent" }, Trail = { "TextureContent" },
}
-- An EditableMesh takes 0.5 to 0.7 KB of memory for each vertex, by how much a
-- server grows with many of them; an EditableImage four bytes for each pixel.
local VERTEX_BYTES = 600

-- One name for an asset, however its address is written.
local function named(id)
	local number = string.match(id, "^rbxassetid://(%d+)") or string.match(id, "[?&]id=(%d+)")
	return if number then "rbxassetid://" .. number else id
end

local function users(first, count)
	return `{first}{if count > 1 then ` and {count - 1} more` else ""}`
end

local function size(bytes)
	return if bytes >= MB / 10 then string.format("%.1f MB", bytes / MB) else string.format("%.1f KB", bytes / 1024)
end

local function largest(entries, top)
	table.sort(entries, function(a, b)
		return a.bytes > b.bytes
	end)
	local total, lines = 0, {}
	for index, entry in entries do
		total += entry.bytes
		if index <= top then
			lines[index] = `{size(entry.bytes)} {entry.name}: {entry.users}`
		end
	end
	return { count = #entries, mb = math.round(total / MB * 10) / 10, largest = lines }
end

-- Every asset the instances of some classes name, with its first user.
local function named_by(root, classes)
	local found = {}
	for class, properties in classes do
		for _, instance in root:QueryDescendants(class) do
			for _, property in properties do
				local id = instance[property]
				if id ~= "" then
					id = named(id)
					local entry = found[id] or { first = instance, count = 0 }
					entry.count += 1
					found[id] = entry
				end
			end
		end
	end
	return found
end

local function textures(root, stats, kinds, top)
	local use, entries = named_by(root, IMAGES), {}
	local unused, characters = 0, { name = "textures combined for characters", bytes = 0, count = 0 }
	for _, kind in kinds do
		local page, read = 0, 0
		repeat
			local answer = stats:GetPaginatedMemoryByTexture(kind, page, PAGE)
			page, read = page + 1, read + #answer.Results
			for _, texture in answer.Results do
				if string.find(texture.TextureId, "^TexComp") then
					characters.bytes += texture.MemoryInBytes
					characters.count += 1
					continue
				end
				local id = named(texture.TextureId)
				local user = use[id]
				local idle = string.find(kind.Name, "Orphaned") ~= nil
				if idle then
					unused += texture.MemoryInBytes
				end
				entries[#entries + 1] = { name = id, bytes = texture.MemoryInBytes,
					users = (if idle then "shown by nothing now" else "shown")
						.. (if user then ", named by " .. users(user.first:GetFullName(), user.count) else ", named by no instance") }
			end
		until read >= answer.TotalCount or #answer.Results == 0
	end
	if characters.count > 0 then
		characters.users = tostring(characters.count)
		entries[#entries + 1] = characters
	end
	local result = largest(entries, top)
	result.shownByNothingMb = math.round(unused / MB * 10) / 10
	return result
end

-- The assets in one of the engine's memory trees.
local function tree(root, top)
	local entries = {}
	local function visit(node)
		if node.AssetId and node.Size > 0 then
			local owners = node.Owners
			entries[#entries + 1] = { name = node.AssetId, bytes = node.Size,
				users = if owners and #owners > 0 then users(owners[1].Name, #owners) else node.Name }
		end
		for _, child in node.Children or {} do
			visit(child)
		end
	end
	visit(root)
	return largest(entries, top)
end

-- Meshes of one exact size under several IDs are most often one mesh that was
-- uploaded again and again; each is loaded, and drawn, on its own.
local function meshes(root, mb, top)
	local ids, count, shapes = {}, 0, {}
	for _, part in root:QueryDescendants("MeshPart") do
		local id = named(part.MeshId)
		if id == "" then
			continue
		end
		if not ids[id] then
			ids[id] = { id = id, first = part, count = 0 }
			count += 1
			local key = string.format("%.3f, %.3f, %.3f", part.MeshSize.X, part.MeshSize.Y, part.MeshSize.Z)
			shapes[key] = shapes[key] or { size = key }
			table.insert(shapes[key], ids[id])
		end
		ids[id].count += 1
	end
	local twice = {}
	for _, shape in shapes do
		if #shape > 1 then
			twice[#twice + 1] = shape
		end
	end
	table.sort(twice, function(a, b)
		return #a > #b
	end)
	local lines = {}
	for index = 1, math.min(#twice, top) do
		local shape, names = twice[index], {}
		for position = 1, math.min(#shape, 3) do
			local entry = shape[position]
			names[position] = `{entry.id} of {users(entry.first:GetFullName(), entry.count)}`
		end
		lines[index] = `{#shape} IDs for size {shape.size}: {table.concat(names, "; ")}`
	end
	return { count = count, mb = mb, sameSize = #twice, perhapsOneMesh = lines }
end

-- Each mesh and image that a script made, once however many show it, and how
-- many Roblox refused because the client's budget for them was used up.
local function made(root, top)
	local use, entries = {}, {}
	for class, properties in MADE do
		for _, instance in root:QueryDescendants(class) do
			for _, property in properties do
				local object = instance[property].Object
				if object and use[object] then
					use[object].count += 1
				elseif object then
					use[object] = { first = instance, count = 1 }
				end
			end
		end
	end
	local replicated = {}
	for object, user in use do
		local entry = { users = users(user.first:GetFullName(), user.count) }
		if object.ClassName == "EditableImage" then
			entry.bytes, entry.name = object.Size.X * object.Size.Y * 4, `image of {object.Size.X}x{object.Size.Y}`
		else
			-- A client holds a mesh of the server's, but every call on it fails.
			local own, vertices = pcall(object.GetVertices, object)
			if not own then
				replicated[#replicated + 1] = entry.users
				continue
			end
			entry.bytes, entry.name = #vertices * VERTEX_BYTES, `mesh of {#vertices} vertices, {#object:GetFaces()} triangles`
		end
		entries[#entries + 1] = entry
	end
	local refused = 0
	for _, line in root:GetService("LogService"):GetLogHistory() do
		if string.find(line.message, "^Failed to create.*Editable.*memory budget") then
			refused += 1
		end
	end
	local result = largest(entries, top)
	result.refused = if refused > 0
		then `{refused} times this client had no memory left of its budget for made meshes and images, and the call that makes one returned nil`
		else nil
	result.ofTheServer = if #replicated > 0
		then `{users(replicated[1], #replicated)}: meshes the server made; a client draws them as a plain box, so make them on the client`
		else nil
	return result
end

function BridgeAssets.list(root, top, server)
	if server then
		return { made = made(root, top), note = "a server loads no textures, meshes, sounds or animations, only what its scripts made" }
	end
	local stats, analysis = root:GetService("Stats"), root:GetService("SceneAnalysisService")
	return {
		textures = textures(root, stats, Enum.TextureQueryType:GetEnumItems(), top),
		meshes = meshes(root, math.round(stats:GetMemoryUsageMbForTag(Enum.DeveloperMemoryTag.GraphicsMeshParts) * 10) / 10, top),
		made = made(root, top),
		sounds = tree(analysis:GetAudioMemoryAsync(), top),
		animations = tree(analysis:GetAnimationMemoryAsync(), top),
	}
end

return BridgeAssets
