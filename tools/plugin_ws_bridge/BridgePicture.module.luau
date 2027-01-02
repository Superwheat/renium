local AssetService = game:GetService("AssetService")
local CaptureService = game:GetService("CaptureService")
local CoreGui = game:GetService("CoreGui")
local EncodingService = game:GetService("EncodingService")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local StarterGui = game:GetService("StarterGui")
local StudioService = game:GetService("StudioService")

local BridgePicture = {}

local DRAW_SECONDS = 10

function BridgePicture.create(chunking, context)
	local picture = {}
	local held = ""

	local function take()
		local content
		CaptureService:CaptureScreenshot(function(taken)
			content = taken
		end)
		local deadline = os.clock() + DRAW_SECONDS
		while content == nil do
			if os.clock() > deadline then
				return { ok = false, error = `Studio drew no picture in {DRAW_SECONDS} s; make the 3D view the active tab and retry` }
			end
			task.wait()
		end
		return { ok = true, content = content }
	end

	-- Studio leaves CoreGui, where a preview stands, out of the picture.
	function picture.takePicture(params)
		local screen = context.preview(params.preview)
		if screen == nil then
			return take()
		end
		context.move(screen, if RunService:IsRunning() then Players.LocalPlayer.PlayerGui else StarterGui)
		local taken = take()
		context.move(screen, CoreGui)
		return taken
	end

	-- Only the Edit data model may read the content, also that of a client in its process.
	function picture.readPicture(params)
		if params.chunkStart == 1 then
			local shown = StudioService.ActiveScript
			if shown then
				error(
					`Studio shows the script {shown.Name} in front, and its 3D view draws no world behind it. In Play run \`rbx play -r\` and retry. In Edit the user may be writing in it: if they are not, \`rbx sp "{game.Name}"\` shows the 3D view, and \`rbx sp "{shown.Name}"\` then the script, which stays open`,
					0
				)
			end
			local image = AssetService:CreateEditableImageAsync(Content.fromUri(params.content))
			local size = image.Size
			local pixels = image:ReadPixelsBuffer(Vector2.zero, size)
			image:Destroy()
			local packed = EncodingService:CompressBuffer(pixels, Enum.CompressionAlgorithm.Zstd, 1)
			held = `{size.X} {size.Y}\n{buffer.tostring(EncodingService:Base64Encode(packed))}`
		end
		local chunk = chunking.chunkEncodedString(held, params.chunkStart, params.maxLen)
		if chunk.nextStart > chunk.total then
			held = ""
		end
		return chunk
	end

	return picture
end

return BridgePicture
