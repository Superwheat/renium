-- What a side holds by asset, largest first, with the instances that use it.
-- The sizes are the engine's own.
local BridgeAssets = {}

local MB = 1024 * 1024
local PAGE = 500
local IMAGES = {
	Decal = { "Texture" }, Texture = { "Texture" }, MeshPart = { "TextureID" }, SpecialMesh = { "TextureId" },
	SurfaceAppearance = { "ColorMap", "NormalMap", "RoughnessMap", "MetalnessMap" },
	MaterialVariant = { "ColorMap", "NormalMap", "RoughnessMap", "MetalnessMap" },
	ImageLabel = { "Image" }, ImageButton = { "Image" }, ParticleEmitter = { "Texture" }, Beam = { "Texture" }, Trail = { "Texture" },
	Sky = { "SkyboxBk", "SkyboxDn", "SkyboxFt", "SkyboxLf", "SkyboxRt", "SkyboxUp", "SunTextureId", "MoonTextureId" },
	Shirt = { "ShirtTemplate" }, Pants = { "PantsTemplate" }, ShirtGraphic = { "Graphic" },
}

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

function BridgeAssets.list(root, top)
	local stats, analysis = root:GetService("Stats"), root:GetService("SceneAnalysisService")
	return {
		textures = textures(root, stats, Enum.TextureQueryType:GetEnumItems(), top),
		meshes = meshes(root, math.round(stats:GetMemoryUsageMbForTag(Enum.DeveloperMemoryTag.GraphicsMeshParts) * 10) / 10, top),
		sounds = tree(analysis:GetAudioMemoryAsync(), top),
		animations = tree(analysis:GetAnimationMemoryAsync(), top),
	}
end

return BridgeAssets
