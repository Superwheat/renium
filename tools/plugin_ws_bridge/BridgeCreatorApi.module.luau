local BridgeCreatorApi = {}

local function splitPath(text: string): { string }
	local segments = {}
	local start = 1
	local index = 1
	while index <= #text do
		local character = string.sub(text, index, index)
		if character == "\\" then
			index += 2
		elseif character == "." then
			segments[#segments + 1] = string.sub(text, start, index - 1)
			start = index + 1
			index += 1
		else
			index += 1
		end
	end
	segments[#segments + 1] = string.sub(text, start)
	return segments
end

local function parseSegment(text: string): (string, number?)
	local name, ordinal = string.match(text, "^(.*)%[(%d+)%]$")
	if name == nil then
		name = text
	end
	name = string.gsub(name, "\\(.)", "%1")
	return name, if ordinal then tonumber(ordinal) else nil
end

-- The deepest instance on the way to `path`, and the names missing below it.
local function reach(path: any): (Instance, { string })
	local text = tostring(path or "Workspace")
	local segments = splitPath(text)
	local current: Instance = game
	local index = 1
	local first = parseSegment(segments[1] or "")
	if first == "game" then
		index = 2
	elseif first == "Workspace" or first == "workspace" then
		current = game:GetService("Workspace")
		index = 2
	end
	while index <= #segments do
		local name, ordinal = parseSegment(segments[index])
		local matches = {}
		for _, child in ipairs(current:GetChildren()) do
			if child.Name == name then
				matches[#matches + 1] = child
			end
		end
		if ordinal == nil and #matches > 1 then
			error(
				("Path segment '%s' matched %d children under %s; add [n]"):format(
					name,
					#matches,
					current:GetFullName()
				)
			)
		end
		if matches[ordinal or 1] == nil then
			if current == game or ordinal ~= nil or table.find(segments, "") then
				error(("'%s' of %s wasn't found"):format(segments[index], text), 0)
			end
			local missing = {}
			for rest = index, #segments do
				missing[#missing + 1] = (parseSegment(segments[rest]))
			end
			return current, missing
		end
		current = matches[ordinal or 1]
		index += 1
	end
	return current, {}
end

local function resolvePath(path: any): Instance
	local found, missing = reach(path)
	if #missing > 0 then
		error(("'%s' wasn't found in %s"):format(missing[1], found:GetFullName()), 0)
	end
	return found
end

-- The instance at `path`; what is missing on the way becomes folders.
local function parentAt(path: any): Instance
	local parent, missing = reach(path)
	for _, name in missing do
		local folder = Instance.new("Folder")
		folder.Name = name
		folder.Parent = parent
		parent = folder
	end
	return parent
end

local function instanceResult(instance: Instance): { [string]: any }
	local path = instance:GetFullName()
	local ordinal, count = 0, 0
	for _, sibling in (instance.Parent :: Instance):GetChildren() do
		if sibling.Name == instance.Name then
			count += 1
			if sibling == instance then
				ordinal = count
			end
		end
	end
	return {
		name = instance.Name,
		className = instance.ClassName,
		path = if count > 1 then `{path}[{ordinal}]` else path,
	}
end

local function replaceText(source: string, old: string, new: string, replaceAll: boolean): string
	local start = string.find(source, old, 1, true)
	if start == nil then
		error("old_string was not found")
	end
	if not replaceAll then
		return string.sub(source, 1, start - 1) .. new .. string.sub(source, start + #old)
	end
	local output = {}
	local cursor = 1
	while start do
		output[#output + 1] = string.sub(source, cursor, start - 1)
		output[#output + 1] = new
		cursor = start + #old
		start = string.find(source, old, cursor, true)
	end
	output[#output + 1] = string.sub(source, cursor)
	return table.concat(output)
end

function BridgeCreatorApi.create(runtimeContext)
	local api = {}
	local withoutUndo = runtimeContext.withoutUndo
	local scriptDocuments = runtimeContext.scriptDocuments
	local HttpService = game:GetService("HttpService")
	local jobs = {}
	local jobOrder = {}

	local function assertRequestLeaseActive()
		runtimeContext.assertRequestLeaseActive()
	end

	local function startJob(callback, leaseId): string?
		if #jobOrder >= 32 then
			for index, existingId in ipairs(jobOrder) do
				if jobs[existingId].status ~= "running" then
					jobs[existingId] = nil
					table.remove(jobOrder, index)
					break
				end
			end
			if #jobOrder >= 32 then
				return nil
			end
		end
		local id = HttpService:GenerateGUID(false)
		jobs[id] = { status = "running", startedAt = os.clock(), leaseId = leaseId }
		jobOrder[#jobOrder + 1] = id
		jobs[id].thread = task.spawn(function()
			local ok, result = pcall(callback)
			local job = jobs[id]
			if job == nil then
				return
			end
			job.finishedAt = os.clock()
			if ok then
				job.status = "succeeded"
				job.result = result
			else
				job.status = "failed"
				job.error = tostring(result)
			end
		end)
		return id
	end

	function api.studioState()
		local RunService = game:GetService("RunService")
		return {
			ok = true,
			running = RunService:IsRunning(),
			isEdit = RunService:IsEdit(),
			isClient = RunService:IsClient(),
			isServer = RunService:IsServer(),
			runState = tostring(RunService.RunState),
		}
	end

	function api.creatorContext()
		return {
			ok = true,
			userId = game:GetService("StudioService"):GetUserId(),
			creatorId = game.CreatorId,
			creatorType = tostring(game.CreatorType),
			gameId = game.GameId,
			placeId = game.PlaceId,
		}
	end

	function api.insertAsset(params)
		assertRequestLeaseActive()
		local assetId = tonumber(params.assetId)
		if assetId == nil or assetId % 1 ~= 0 or assetId <= 0 then
			return { ok = false, error = "assetId must be a positive integer" }
		end
		local known, problem = pcall(reach, params.parentPath)
		if not known then
			return { ok = false, error = tostring(problem) }
		end
		local assetType = tostring(params.assetType or "")
		local name = tostring(params.assetName or params.name or ("Asset" .. assetId))
		local loadedInstance = nil
		local ok, result = pcall(function()
			local instance
			if assetType == "Image" then
				instance = Instance.new("Decal")
				instance.Texture = "rbxassetid://" .. assetId
			elseif assetType == "Audio" then
				instance = Instance.new("Sound")
				instance.SoundId = "rbxassetid://" .. assetId
			elseif assetType == "Video" then
				instance = Instance.new("VideoFrame")
				instance.Video = "rbxassetid://" .. assetId
			elseif assetType == "Animation" then
				instance = Instance.new("Animation")
				instance.AnimationId = "rbxassetid://" .. assetId
			else
				local objects = game:GetObjects("rbxassetid://" .. assetId)
				assertRequestLeaseActive()
				if #objects == 0 then
					error("Roblox returned no instances for the asset")
				elseif #objects == 1 then
					instance = objects[1]
				else
					instance = Instance.new("Model")
					for _, object in ipairs(objects) do
						object.Parent = instance
					end
				end
			end
			loadedInstance = instance
			assertRequestLeaseActive()
			return withoutUndo(function()
				instance.Name = name
				instance.Parent = parentAt(params.parentPath)
				return instanceResult(instance)
			end)
		end)
		if not ok then
			if loadedInstance ~= nil then
				withoutUndo(function()
					loadedInstance:Destroy()
				end)
			end
			return { ok = false, error = tostring(result) }
		end
		result.ok = true
		result.assetId = assetId
		return result
	end

	-- What a generator of Studio made, found by its tag or path. Without either
	-- it only tells whether the parent can be reached.
	function api.placeMade(params)
		local ok, result = pcall(function()
			if params.parentPath then
				reach(params.parentPath)
			end
			local made
			if params.tag then
				made = game:GetService("CollectionService"):GetTagged(params.tag)[1]
			end
			if made == nil and params.path then
				made = resolvePath(params.path)
			end
			if made == nil then
				return {}
			end
			withoutUndo(function()
				if params.name then
					made.Name = params.name
				end
				if params.parentPath then
					local from = made.Parent
					made.Parent = parentAt(params.parentPath)
					if from.Name == "RBX_ASSISTANT_ANIMGEN" and #from:GetChildren() == 0 then
						from:Destroy()
					end
				end
			end)
			return instanceResult(made)
		end)
		if not ok then
			return { ok = false, error = tostring(result) }
		end
		result.ok = true
		return result
	end

	function api.multiEdit(params)
		assertRequestLeaseActive()
		local path = tostring(params.filePath or params.path or "")
		local edits = params.edits
		if path == "" or type(edits) ~= "table" or #edits == 0 then
			return { ok = false, error = "multiEdit requires filePath and edits" }
		end
		local found, script = pcall(resolvePath, path)
		local created = false
		local createdParent = nil
		if not found then
			if type(edits[1]) == "table" and edits[1].oldString ~= "" then
				return { ok = false, error = tostring(script) }
			end
			local className = tostring(params.className or "")
			if className ~= "Script" and className ~= "LocalScript" and className ~= "ModuleScript" then
				return { ok = false, error = "className must be Script, LocalScript, or ModuleScript for a new script" }
			end
			local segments = splitPath(path)
			local leaf = table.remove(segments)
			local name, ordinal = parseSegment(leaf or "")
			if name == "" or ordinal ~= nil or #segments == 0 then
				return { ok = false, error = "New script path must end in one unambiguous name" }
			end
			local parentFound, parent = pcall(resolvePath, table.concat(segments, "."))
			if not parentFound then
				return { ok = false, error = tostring(parent) }
			end
			script = Instance.new(className)
			script.Name = name
			createdParent = parent
			created = true
		end
		if not script:IsA("LuaSourceContainer") then
			return { ok = false, error = path .. " is not a script" }
		end
		local originalSource = nil
		local function applyEdits(source)
			local output = source
			for index, edit in ipairs(edits) do
				if type(edit) ~= "table" then
					error(("edits[%d] must be an object"):format(index))
				end
				local old = edit.oldString or edit.old_string
				local new = edit.newString or edit.new_string
				if type(old) ~= "string" or type(new) ~= "string" or old == new then
					error(("edits[%d] needs different oldString and newString values"):format(index))
				end
				if old == "" then
					if not created or index ~= 1 or output ~= "" then
						error("An empty oldString is only valid for the first edit of a new empty script")
					end
					output = new
				else
					output = replaceText(output, old, new, edit.replaceAll == true or edit.replace_all == true)
				end
			end
			return output
		end
		local ok, result = pcall(function()
			if created then
				assertRequestLeaseActive()
				withoutUndo(function()
					local writableScript = script :: any
					writableScript.Source = applyEdits("")
					assertRequestLeaseActive()
					script.Parent = createdParent
				end)
			else
				local readable, source = scriptDocuments.readSource(script)
				if not readable then
					error(source)
				end
				local output = applyEdits(source)
				originalSource = source
				local written, problem = scriptDocuments.setSource(script, output, nil, assertRequestLeaseActive)
				if not written then
					error(problem)
				end
			end
			assertRequestLeaseActive()
			return instanceResult(script)
		end)
		if not ok then
			if created then
				withoutUndo(function()
					script:Destroy()
				end)
			elseif originalSource ~= nil then
				local restored, restoreError = scriptDocuments.setSource(script, originalSource)
				if not restored then
					result = tostring(result) .. "; script rollback failed: " .. tostring(restoreError)
				end
			end
			return { ok = false, error = tostring(result) }
		end
		result.ok = true
		result.edits = #edits
		return result
	end

	function api.generateModel(params, _sessionGeneration, leaseId)
		local prompt = tostring(params.prompt or params.textPrompt or "")
		local imageReference = params.imageAssetId or params.imageId or params.imageUri
		if prompt == "" and imageReference == nil then
			return { ok = false, error = "Generation requires prompt or imageAssetId" }
		end
		local parentPath = params.parentPath
		local known, problem = pcall(reach, parentPath)
		if not known then
			return { ok = false, error = tostring(problem) }
		end
		local name = tostring(params.name or "GeneratedModel")
		local jobId = startJob(function()
			local inputs = {}
			if prompt ~= "" then
				inputs.TextPrompt = prompt
			end
			if imageReference ~= nil then
				local imageAssetId = tonumber(imageReference)
					or tonumber(string.match(tostring(imageReference), "(%d+)$"))
				if imageAssetId == nil or imageAssetId % 1 ~= 0 or imageAssetId <= 0 then
					error("imageAssetId must be a positive integer")
				end
				inputs.Image = Content.fromAssetId(imageAssetId)
			end
			if params.size ~= nil then
				if type(params.size) ~= "table" then
					error("size must have three numbers")
				end
				local x = params.size[1] or params.size.x
				local y = params.size[2] or params.size.y
				local z = params.size[3] or params.size.z
				if type(x) ~= "number" or type(y) ~= "number" or type(z) ~= "number" then
					error("size must have three numbers")
				end
				inputs.Size = Vector3.new(x, y, z)
			end
			if params.maxTriangles ~= nil then
				local maxTriangles = tonumber(params.maxTriangles)
				if maxTriangles == nil or maxTriangles % 1 ~= 0 or maxTriangles < 12 or maxTriangles > 20000 then
					error("maxTriangles must be an integer from 12 through 20000")
				end
				inputs.MaxTriangles = maxTriangles
			end
			if params.generateTextures ~= nil then
				inputs.GenerateTextures = not not params.generateTextures
			end
			local parts = params.parts or params.partNames
			if type(parts) == "string" then
				local names = {}
				for part in string.gmatch(parts, "[^,]+") do
					local trimmed = string.match(part, "^%s*(.-)%s*$")
					if trimmed ~= "" then
						names[#names + 1] = trimmed
					end
				end
				parts = names
			end
			if params.segmentation == "explicit" and (type(parts) ~= "table" or #parts == 0) then
				error("Explicit segmentation requires parts")
			end
			local schema
			if type(parts) == "table" and #parts > 0 then
				if #parts > 8 then
					error("Generation supports at most eight named parts")
				end
				schema = { SchemaDefinition = { Groups = parts } }
			else
				schema = { PredefinedSchema = "Body1" }
			end
			local ok, generated, metadata = pcall(function()
				local model, generationMetadata = game:GetService("GenerationService")
					:GenerateModelAsync(inputs, schema)
				return withoutUndo(function()
					if params.anchored ~= false then
						for _, descendant in ipairs(model:GetDescendants()) do
							if descendant:IsA("BasePart") then
								descendant.Anchored = true
							end
						end
					end
					model.Name = name
					model.Parent = parentAt(parentPath)
					return model, generationMetadata
				end)
			end)
			if not ok then
				error(generated)
			end
			local result = instanceResult(generated)
			if type(metadata) == "table" then
				result.generationId = metadata.UUID or metadata.Uuid or metadata.uuid or metadata.GenerationId
			end
			return result
		end, leaseId)
		if jobId == nil then
			return { ok = false, error = "Too many generation jobs are still running" }
		end
		return { ok = true, jobId = jobId, status = "running" }
	end

	function api.uploadImages(params, _sessionGeneration, leaseId)
		local images = params.images or params.imagePaths
		if type(images) ~= "table" or #images == 0 or #images > 20 then
			return { ok = false, error = "uploadImages requires 1 through 20 image URIs" }
		end
		for index, source in ipairs(images) do
			if type(source) ~= "string" or not string.match(source, "^https?://") then
				return { ok = false, error = ("images[%d] must be an HTTP or HTTPS URI"):format(index) }
			end
		end
		local name = tostring(params.name or "Renium image")
		local description = tostring(params.description or "")
		local jobId = startJob(function()
			local AssetService = game:GetService("AssetService")
			local output = {}
			for index, source in ipairs(images) do
				local image = AssetService:CreateEditableImageAsync(Content.fromUri(source))
				if image == nil then
					error(("Roblox could not load images[%d]"):format(index))
				end
				local result, id = AssetService:CreateAssetAsync(image, Enum.AssetType.Image, {
					Name = if #images == 1 then name else name .. " " .. index,
					Description = description,
				})
				image:Destroy()
				if result ~= Enum.CreateAssetResult.Success then
					error(("Image upload %d failed: %s (%s)"):format(index, tostring(result), tostring(id)))
				end
				output[#output + 1] = {
					source = source,
					assetId = id,
					uri = "rbxassetid://" .. id,
				}
			end
			return { images = output }
		end, leaseId)
		if jobId == nil then
			return { ok = false, error = "Too many creator jobs are still running" }
		end
		return { ok = true, jobId = jobId, status = "running" }
	end

	function api.creatorJob(params)
		local id = tostring(params.jobId or "")
		local job = jobs[id]
		if job == nil then
			return {
				ok = false,
				error = "This Studio knows no such job. It keeps the last 32 until the place closes; what a finished one made is in the place",
			}
		end
		return {
			ok = true,
			jobId = id,
			status = job.status,
			result = job.result,
			error = job.error,
			elapsedSeconds = (job.finishedAt or os.clock()) - job.startedAt,
		}
	end

	function api.cancelRequestLease(leaseId)
		local cancelledJobs = 0
		for _, job in pairs(jobs) do
			if job.leaseId == leaseId and job.status == "running" then
				if coroutine.status(job.thread) ~= "dead" then
					pcall(task.cancel, job.thread)
				end
				job.status = "cancelled"
				job.error = "Renium request lease was cancelled"
				job.finishedAt = os.clock()
				cancelledJobs += 1
			end
		end
		return cancelledJobs
	end

	function api.cleanup()
		for _, job in pairs(jobs) do
			if job.status == "running" and coroutine.status(job.thread) ~= "dead" then
				task.cancel(job.thread)
			end
		end
		table.clear(jobs)
		table.clear(jobOrder)
	end

	return api
end

return BridgeCreatorApi
