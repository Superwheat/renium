local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local scheduler = require("@lune/task")

local SOURCE = fs.readFile("tools/plugin_ws_bridge/BridgeCreatorApi.module.luau")

-- A place whose services answer with what `services` says, and the plugin's
-- part for assets in it.
local function studio(services)
	local world = roblox.Instance.new("DataModel")
	local game = { objects = {}, leaseEnds = false }
	services = services or {}
	services.HttpService = { GenerateGUID = function() game.ids = (game.ids or 0) + 1 return `job-{game.ids}` end }
	function game:GetService(name) return services[name] or world:GetService(name) end
	function game:GetChildren() return world:GetChildren() end
	function game:GetFullName() return "game" end
	function game:GetObjects(uri)
		game.asked = uri
		return game.objects
	end
	local environment = {
		game = game,
		Instance = roblox.Instance,
		Vector3 = roblox.Vector3,
		Content = {
			fromAssetId = function(id) return `asset {id}` end,
			fromUri = function(uri) return uri end,
		},
		Enum = { AssetType = { Image = "Image" }, CreateAssetResult = { Success = "Success" } },
		task = scheduler,
	}
	local api = luau.load(SOURCE, { environment = environment })().create({
		withoutUndo = function(change) return change() end,
		assertRequestLeaseActive = function()
			if game.leaseLeft then game.leaseLeft -= 1 end
			if game.leaseEnds or game.leaseLeft == 0 then error("the request has ended", 0) end
		end,
	})
	return api, world:GetService("Workspace"), game
end
local function refuses(result, text)
	assert(result.ok == false, "it went through")
	assert(string.find(result.error, text, 1, true), result.error)
end
local function part(name, parent)
	local made = roblox.Instance.new("Part")
	made.Name = name
	made.Parent = parent
	return made
end

-- An asset of the store: each kind becomes the instance that shows it.
do
	local api, workspace, game = studio()
	for _, id in { "crate", 0, 1.5, -4 } do
		refuses(api.insertAsset({ assetId = id }), "assetId must be a positive integer")
	end
	refuses(api.insertAsset({ assetId = 5, parentPath = "Nowhere.Made" }), "'Nowhere' of Nowhere.Made wasn't found")
	refuses(api.insertAsset({ assetId = 5, parentPath = "Workspace..Made" }), "'' of Workspace..Made wasn't found")
	for kind, class in { Image = "Decal", Audio = "Sound", Video = "VideoFrame", Animation = "Animation" } do
		local made = api.insertAsset({ assetId = 5, assetType = kind, assetName = kind, parentPath = "Workspace.Made.Media" })
		assert(made.ok, made.error)
		assert(made.className == class and made.path == `Workspace.Made.Media.{kind}`, made.path)
	end
	assert(#workspace:GetChildren() == 1 and workspace.Made.ClassName == "Folder", "missing folders are made once")
	game.objects = { part("Loaded") }
	local made = api.insertAsset({ assetId = 77, parentPath = "Workspace" })
	assert(game.asked == "rbxassetid://77" and made.path == "Workspace.Asset77" and made.className == "Part")
	game.objects = { part("One"), part("Two") }
	made = api.insertAsset({ assetId = 77 })
	assert(made.className == "Model" and made.path == "Workspace.Asset77[2]", made.path)
	assert(#workspace:GetChildren()[3]:GetChildren() == 2, "several objects go into one model")
	refuses(api.insertAsset({ assetId = 77, parentPath = "Workspace.Asset77" }), "matched 2 children under Workspace; add [n]")
	game.objects = { part("Inner") }
	made = api.insertAsset({ assetId = 78, name = "Inner", parentPath = "Workspace.Asset77[2]" })
	assert(made.ok and workspace:GetChildren()[3]:FindFirstChild("Inner"), "the second of two names")
	game.objects = {}
	refuses(api.insertAsset({ assetId = 78 }), "no instances")
	local before = #workspace:GetDescendants()
	game.GetObjects = function()
		game.leaseEnds = true
		return { part("Late") }
	end
	refuses(api.insertAsset({ assetId = 79 }), "the request has ended")
	assert(#workspace:GetDescendants() == before, "a request that has ended leaves nothing behind")
end

-- What a generator of Studio made goes where the command wants it.
do
	local tagged = {}
	local api, workspace = studio({ CollectionService = { GetTagged = function(_, tag) return { tagged[tag] } end } })
	local nothing = api.placeMade({ parentPath = "Workspace.Made" })
	assert(nothing.ok and nothing.path == nil and #workspace:GetChildren() == 0, "a look makes no folder")
	refuses(api.placeMade({ parentPath = "Nowhere" }), "wasn't found")
	local own = roblox.Instance.new("Folder")
	own.Name = "RBX_ASSISTANT_ANIMGEN"
	own.Parent = workspace
	tagged.clip = part("Raw", own)
	local placed = api.placeMade({ tag = "clip", name = "Walk", parentPath = "Workspace.Made" })
	assert(placed.path == "Workspace.Made.Walk", placed.error or placed.path)
	assert(workspace:FindFirstChild("RBX_ASSISTANT_ANIMGEN") == nil, "the folder of the generator goes once it is empty")
	placed = api.placeMade({ path = "Workspace.Made.Walk", name = "Run" })
	assert(placed.path == "Workspace.Made.Run")
	refuses(api.placeMade({ path = "Workspace.Made.Walk" }), "'Walk' wasn't found in Workspace.Made")
end

-- A model of Roblox's generator, as a job that goes on beside its command.
do
	local asked, answer
	local service = {
		GenerateModelAsync = function(_, inputs, schema)
			asked = { inputs = inputs, schema = schema }
			while answer == nil do scheduler.wait() end
			if type(answer) == "string" then error(answer, 0) end
			return answer, { UUID = "made-1" }
		end,
	}
	local api, workspace = studio({ GenerationService = service })
	local function model()
		local made = roblox.Instance.new("Model")
		part("Lid", made)
		return made
	end
	local function ended(started)
		assert(started.ok and started.status == "running", started.error)
		for _ = 1, 200 do
			local job = api.creatorJob({ jobId = started.jobId })
			if job.status ~= "running" then return job end
			scheduler.wait()
		end
		error("the job never ends")
	end
	refuses(api.generateModel({}), "requires prompt or imageAssetId")
	refuses(api.generateModel({ prompt = "a box", parentPath = "Nowhere" }), "wasn't found")
	refuses(api.creatorJob({ jobId = "job-0" }), "knows no such job")

	local started = api.generateModel({
		prompt = "a box",
		name = "Box",
		parentPath = "Workspace.Made",
		size = { 1, 2, 3 },
		maxTriangles = 500,
		generateTextures = false,
		imageAssetId = 9,
		parts = "Lid, Hinge ,",
	})
	local running = api.creatorJob({ jobId = started.jobId })
	assert(running.status == "running" and running.result == nil)
	answer = model()
	local job = ended(started)
	assert(job.status == "succeeded" and job.result.path == "Workspace.Made.Box", job.error)
	assert(job.result.generationId == "made-1" and workspace.Made.Box.Lid.Anchored == true)
	local inputs = asked.inputs
	assert(inputs.TextPrompt == "a box" and inputs.Image == "asset 9" and inputs.MaxTriangles == 500)
	assert(inputs.Size == roblox.Vector3.new(1, 2, 3) and inputs.GenerateTextures == false)
	assert(table.concat(asked.schema.SchemaDefinition.Groups, "|") == "Lid|Hinge")

	answer = model()
	job = ended(api.generateModel({ prompt = "a box", anchored = false }))
	assert(job.result.path == "Workspace.GeneratedModel" and workspace.GeneratedModel.Lid.Anchored == false)
	assert(asked.schema.PredefinedSchema == "Body1")
	answer = "Roblox is busy"
	for _, case in {
		{ { prompt = "x" }, "Roblox is busy" },
		{ { prompt = "x", maxTriangles = 11 }, "from 12 through 20000" },
		{ { prompt = "x", size = { 1, 2 } }, "size must have three numbers" },
		{ { prompt = "x", segmentation = "explicit" }, "requires parts" },
		{ { prompt = "x", parts = { "1", "2", "3", "4", "5", "6", "7", "8", "9" } }, "at most eight" },
		{ { imageAssetId = "none" }, "imageAssetId must be a positive integer" },
	} do
		job = ended(api.generateModel(case[1]))
		assert(job.status == "failed" and string.find(job.error, case[2], 1, true), job.error)
	end

	-- At most 32 are kept, ended ones make room, and the end of a request ends
	-- its own jobs.
	answer = nil
	local first = api.generateModel({ prompt = "x" }, nil, "mine")
	for _ = 2, 32 do assert(api.generateModel({ prompt = "x" }, nil, "other").ok) end
	refuses(api.generateModel({ prompt = "x" }), "Too many generation jobs")
	assert(api.cancelRequestLease("mine") == 1 and api.cancelRequestLease("mine") == 0)
	job = api.creatorJob({ jobId = first.jobId })
	assert(job.status == "cancelled" and job.error == "Renium request lease was cancelled")
	assert(api.generateModel({ prompt = "x" }).ok)
	refuses(api.creatorJob({ jobId = first.jobId }), "knows no such job")
	api.cleanup()
	assert(api.generateModel({ prompt = "x" }).ok)
	api.cleanup()
end

-- Pictures from the web, uploaded through the login of this Studio.
do
	local uploaded = {}
	local api = studio({
		AssetService = {
			CreateEditableImageAsync = function(_, uri)
				return if string.find(uri, "none") then nil else { Destroy = function() end }
			end,
			CreateAssetAsync = function(_, _, _, about)
				table.insert(uploaded, `{about.Name}: {about.Description}`)
				if about.Name == "Refused" then return "Moderated", 0 end
				return "Success", 100 + #uploaded
			end,
		},
	})
	local function job(params)
		local started = api.uploadImages(params)
		assert(started.ok, started.error)
		return api.creatorJob({ jobId = started.jobId })
	end
	refuses(api.uploadImages({ images = {} }), "1 through 20")
	refuses(api.uploadImages({ images = { "C:/a.png" } }), "images[1] must be an HTTP or HTTPS URI")
	local done = job({ images = { "https://a/1.png", "https://a/2.png" }, name = "Tree", description = "green" })
	assert(table.concat(uploaded, ", ") == "Tree 1: green, Tree 2: green")
	assert(done.result.images[2].uri == "rbxassetid://102" and done.result.images[2].source == "https://a/2.png")
	done = job({ images = { "https://a/1.png" } })
	assert(uploaded[3] == "Renium image: ")
	assert(string.find(job({ images = { "https://a/none.png" } }).error, "could not load images[1]", 1, true))
	assert(string.find(job({ images = { "https://a/1.png" }, name = "Refused" }).error, "failed: Moderated", 1, true))
end

-- Wherever a request ends on the way, nothing of it stays in the place.
do
	local api, workspace, game = studio()
	game.CreatorId, game.CreatorType, game.GameId, game.PlaceId = 11, "Group", 22, 33
	local holder = part("Holder", workspace)
	for _, try in {
		function()
			game.objects = { part("Loaded", holder) }
			return api.insertAsset({ assetId = 77, parentPath = "Workspace" })
		end,
		function() return api.multiEdit({ path = "Workspace.Made", className = "Script", edits = { { oldString = "", newString = "return 1" } } }) end,
	} do
		local ends, result = 0, nil
		repeat
			ends += 1
			game.leaseLeft = ends
			local ok
			ok, result = pcall(try)
			result = if ok then result else { ok = false, error = result }
			if not result.ok then
				assert(string.find(tostring(result.error), "the request has ended", 1, true), tostring(result.error))
				assert(#workspace:GetChildren() == 1, `{#workspace:GetChildren() - 1} left behind at {ends}`)
				if #holder:GetChildren() > 0 then
					holder:ClearAllChildren()
					assert(ends <= 2, "what had come is left where it was")
				end
			end
		until result.ok
		assert(ends > 2 and #workspace:GetChildren() == 2, `it goes through at {ends}`)
		workspace:GetChildren()[2]:Destroy()
	end
end

-- Whose place it is, for what is uploaded to it.
do
	local api, _, game = studio({ StudioService = { GetUserId = function() return 9 end } })
	game.CreatorId, game.CreatorType, game.GameId, game.PlaceId = 11, "Group", 22, 33
	local context = api.creatorContext()
	assert(context.ok and context.userId == 9 and context.creatorId == 11 and context.creatorType == "Group" and context.gameId == 22 and context.placeId == 33)
end

print("Creator: assets, generated models and uploads go where the command says, and their jobs end")
