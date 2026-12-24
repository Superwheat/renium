local BridgeLooks = {}

-- The daemon tells six of them, the ones it did not tell before first.
local MOST_LINES = 12
local MOST_ELEMENTS = 2500
local MOST_THINGS = 200
local MOST_NAMED = 12
-- A model wider than this is a place that holds things, not one of them.
local ONE_THING = 80
local MOST_CHANGES = 2000
-- How far out an effect still is something around the thing.
local WIDEST_EFFECT = 16
local SEEN_EFFECT = 100
local MOST_LOADED = 300
-- What of a thing the picture has to wait for.
local CONTENTS = {
	MeshPart = { "MeshId", "TextureID" },
	SpecialMesh = { "MeshId", "TextureId" },
	Decal = { "Texture" },
	Texture = { "Texture" },
}
local ROBLOX_SCREENS = { TouchGui = true, Freecam = true, BubbleChat = true, Chat = true }
local DEFAULT_GRAY = Color3.fromRGB(163, 162, 165)

local function rounded(studs: number): string
	return string.format("%.1f", studs)
end

-- What is wrong with a thing in the world, from what was measured around it.
function BridgeLooks.wrongInWorld(thing, say)
	local height = thing.size.Y
	local deep = if thing.alive then 0.4
		elseif thing.named then math.max(0.25 * height, 0.4)
		else math.max(0.6 * height, 2)
	if thing.inside then
		say(90, "is completely inside %s, nobody can see it", thing.inside)
	elseif thing.depth and thing.depth < height and thing.depth >= deep then
		say(85, `{if thing.alive then "stands" else "is"} {rounded(thing.depth)} studs deep in %s`, thing.ground, thing.depth)
	elseif thing.ground and thing.anchored and not thing.touches then
		local most = if thing.listed or thing.named then math.huge elseif thing.alive then 6 else math.clamp(0.5 * height, 1, 6)
		local tall = if thing.listed then 0 elseif thing.alive then 2 else 4
		-- What is small and near the ground hovers to be picked up.
		if (height >= tall or thing.named and thing.gap > 4) and thing.gap >= (if thing.alive then 0.5 elseif thing.solid then 0.2 else 1) and thing.gap <= most then
			say(80, `floats {rounded(thing.gap)} studs above %s`, thing.ground, thing.gap)
		end
	end
	if thing.black then
		say(78, "all of its parts are black")
	end
	for _, face in thing.faces or {} do
		say(70, `the {face.side} side with its SurfaceGui is against %s`, face.by)
	end
	if thing.lost and thing.lost > 0 then
		say(66, `{if thing.lost == thing.meshes then "its" else `{thing.lost} of its {thing.meshes}`} meshes did not load, so nothing shows there`)
	end
	if thing.failed then
		say(65, `texture did not load ({thing.failed})`)
	elseif thing.gray and thing.gray > 0 then
		say(60, `{if thing.gray == thing.meshes then "its" else `{thing.gray} of its {thing.meshes}`} meshes have no texture and the default gray`)
	end
	if thing.spawn and thing.spawn.angle > 120 then
		say(40, `shows its back to %s, {math.round(thing.spawn.distance)} studs away`, thing.spawn.instance)
	end
end

local function withDescendants(thing)
	local all = thing:GetDescendants()
	table.insert(all, thing)
	return all
end

-- Where the particles of an emitter get to before they fade, from the place
-- they leave: their ways to the middle and the rim of the cone they fly in.
local function particleEnds(emitter, frame: CFrame): { Vector3 }
	local seconds, drag = 0.7 * emitter.Lifetime.Max, emitter.Drag
	local far = emitter.Speed.Max * (if drag > 0 then (1 - 2 ^ (-drag * seconds)) / (drag * math.log(2)) else seconds)
	local fall = emitter.Acceleration * seconds * seconds / 2
	local ends = { frame.Position }
	for across = -1, 1, 0.5 do
		for along = -1, 1, 0.5 do
			local spread = CFrame.Angles(math.rad(across * emitter.SpreadAngle.X), 0, math.rad(along * emitter.SpreadAngle.Y))
			local out = Vector3.FromNormalId(emitter.EmissionDirection)
			-- The spread is around the two axes beside the way out.
			local turned = CFrame.fromMatrix(Vector3.zero, Vector3.new(out.Y, out.Z, out.X), out) * spread * Vector3.yAxis
			local way = frame:VectorToWorldSpace(turned) * far + fall
			table.insert(ends, frame.Position + (if way.Magnitude > WIDEST_EFFECT then way.Unit * WIDEST_EFFECT else way))
		end
	end
	return ends
end

-- `context`: `rules` is BridgeUiFaults, `screenArea` and `pathOf` are the
-- runtime's own, `find(path)` gives an instance or nil and an error,
-- `rigFaults` is BridgeMotion's.
function BridgeLooks.create(context)
	local RunService = game:GetService("RunService")
	local ContentProvider = game:GetService("ContentProvider")
	local rests = setmetatable({}, { __mode = "k" })
	local images = {}
	local api = {}

	local function clearness(gui, transparency: number): number
		local gradient = gui:FindFirstChildWhichIsA("UIGradient")
		local through = 0
		if gradient and gradient.Enabled then
			local points = gradient.Transparency.Keypoints
			for _, point in points do
				through += point.Value / #points
			end
		end
		return (1 - transparency) * (1 - through)
	end

	local function channels(color: Color3)
		return { math.round(color.R * 255), math.round(color.G * 255), math.round(color.B * 255) }
	end

	local function fetchStatus(content: string): string?
		local ok, status = pcall(ContentProvider.GetAssetFetchStatus, ContentProvider, content)
		return if ok then status.Name else nil
	end

	local function fetchFailure(content: string): string?
		local status = fetchStatus(content)
		return if status == "Failure" or status == "TimedOut" then status else nil
	end

	-- Gives `use` the `ratio` of width to height of the whole image, and whether
	-- it is `boxed`: opaque and black in every corner. Nothing gives a plugin
	-- these but the pixels, so each image is decoded once.
	local function ask(content, jobs, use)
		if images[content] then
			use(images[content])
		elseif images[content] == nil and #jobs < 6 then
			table.insert(jobs, function()
				images[content] = false
				local pixels = game:GetService("AssetService"):CreateEditableImageAsync(Content.fromUri(content))
				local last, boxed = pixels.Size - Vector2.one, true
				for _, corner in { Vector2.zero, Vector2.xAxis, Vector2.yAxis, Vector2.one } do
					local color = pixels:ReadPixelsBuffer(corner * last, Vector2.one)
					boxed = boxed and buffer.readu8(color, 3) > 250
						and math.max(buffer.readu8(color, 0), buffer.readu8(color, 1), buffer.readu8(color, 2)) < 40
				end
				images[content] = { ratio = pixels.Size.X / pixels.Size.Y, boxed = boxed }
				pixels:Destroy()
				use(images[content])
			end)
		end
	end

	local function readText(gui, element, scale)
		local text = gui.ContentText
		if text == "" or gui.TextTransparency >= 0.9 or gui.MaxVisibleGraphemes >= 0 then
			return
		end
		local bounds = gui.TextBounds * math.min(scale, 1)
		element.text, element.tw, element.th = text, bounds.X, bounds.Y
		element.fits, element.wraps, element.shrinks = gui.TextFits, gui.TextWrapped, gui.TextScaled
		element.trims = gui.TextTruncate ~= Enum.TextTruncate.None
		element.size = if gui.TextScaled then nil else gui.TextSize * scale
		element.ax = if gui.TextXAlignment == Enum.TextXAlignment.Left then 0
			elseif gui.TextXAlignment == Enum.TextXAlignment.Right then 1
			else 0.5
		element.ay = if gui.TextYAlignment == Enum.TextYAlignment.Top then 0
			elseif gui.TextYAlignment == Enum.TextYAlignment.Bottom then 1
			else 0.5
		local pad = gui:FindFirstChildWhichIsA("UIPadding")
		if pad then
			element.pad = {
				l = pad.PaddingLeft.Scale * element.w + pad.PaddingLeft.Offset * scale,
				r = pad.PaddingRight.Scale * element.w + pad.PaddingRight.Offset * scale,
				t = pad.PaddingTop.Scale * element.h + pad.PaddingTop.Offset * scale,
				b = pad.PaddingBottom.Scale * element.h + pad.PaddingBottom.Offset * scale,
			}
		end
		if gui:FindFirstChildWhichIsA("UIGradient") == nil and gui.TextTransparency <= 0.2 then
			element.color = channels(gui.TextColor3)
		end
		element.outlined = gui.TextStrokeTransparency < 0.9 or gui.RichText or gui:FindFirstChildWhichIsA("UIStroke") ~= nil
	end

	local function outline(gui, element, scale)
		for _, stroke in gui:GetChildren() do
			if
				stroke:IsA("UIStroke")
				and stroke.Enabled
				and stroke.Transparency < 0.6
				and (stroke.ApplyStrokeMode == Enum.ApplyStrokeMode.Border or not gui:IsA("TextLabel") and not gui:IsA("TextButton") and not gui:IsA("TextBox"))
			then
				local thick = stroke.Thickness * scale
				if stroke.StrokeSizingMode == Enum.StrokeSizingMode.ScaledSize then
					thick = stroke.Thickness * math.min(element.w, element.h)
				end
				local place = stroke.BorderStrokePosition
				element.stroke = if place == Enum.BorderStrokePosition.Inner then 0
					elseif place == Enum.BorderStrokePosition.Center then thick / 2
					else thick
			end
		end
	end

	local function read(gui, parent, layer, scale, fade, placed, inset, index, jobs)
		local position, size = gui.AbsolutePosition + inset, gui.AbsoluteSize
		local element = {
			i = gui, parent = parent, layer = layer, index = index,
			x = position.X, y = position.Y, w = size.X, h = size.Y,
			z = gui.ZIndex,
			back = fade * clearness(gui, gui.BackgroundTransparency),
			art = 0,
			clips = gui.ClipsDescendants,
			turned = math.abs((gui.AbsoluteRotation + 45) % 90 - 45) > 0.5,
			placed = placed,
			press = (gui:IsA("GuiButton") or gui:IsA("TextBox")) and gui.Interactable,
			anchor = { gui.AnchorPoint.X, gui.AnchorPoint.Y },
		}
		local ownScale = gui:FindFirstChildWhichIsA("UIScale")
		element.scaled = ownScale ~= nil and ownScale.Scale == 1
		if gui:IsA("ImageLabel") or gui:IsA("ImageButton") then
			element.look = gui.Image
			if gui.Image ~= "" then
				element.art = fade * clearness(gui, gui.ImageTransparency)
				element.failed = not gui.IsLoaded and fetchFailure(gui.Image) or nil
				element.stretch = gui.ScaleType == Enum.ScaleType.Stretch
				if element.stretch and element.art >= 0.35 and element.h > 0 and math.abs(element.w / element.h - 1) > 0.05 then
					local part = gui.ImageRectSize
					if part.X > 0 and part.Y > 0 then
						element.ratio = part.X / part.Y
					else
						ask(gui.Image, jobs, function(image)
							element.ratio = image.ratio
						end)
					end
				end
			end
		elseif gui:IsA("ViewportFrame") or gui:IsA("VideoFrame") and gui.Video ~= "" then
			element.art = fade
		elseif gui:IsA("TextLabel") or gui:IsA("TextButton") or gui:IsA("TextBox") then
			if fade > 0.1 then
				readText(gui, element, scale)
			end
		elseif gui:IsA("ScrollingFrame") then
			element.clips = true
			local corner, canvas = position - gui.CanvasPosition, gui.AbsoluteCanvasSize:Max(gui.AbsoluteWindowSize)
			element.reach = { x = corner.X, y = corner.Y, w = canvas.X, h = canvas.Y }
			if
				canvas.Y > size.Y + 1
				and gui.VerticalScrollBarInset == Enum.ScrollBarInset.None
				and gui.VerticalScrollBarPosition == Enum.VerticalScrollBarPosition.Right
				and gui.ScrollBarImageTransparency < 0.9
				and gui.ScrollBarThickness > 0
			then
				element.bar = gui.ScrollBarThickness
			end
		end
		element.look = `{element.look or ""} {gui.BackgroundColor3}`
		element.ground = if gui:FindFirstChildWhichIsA("UIGradient") then nil else channels(gui.BackgroundColor3)
		if gui:IsA("CanvasGroup") then
			element.clips = true
		end
		outline(gui, element, scale)
		local corner = gui:FindFirstChildWhichIsA("UICorner")
		element.pill = corner ~= nil and corner.CornerRadius.Scale * math.min(size.X, size.Y) + corner.CornerRadius.Offset * scale >= 0.4 * size.Y
		return element
	end

	local function gather(layers, inset, jobs)
		local elements = {}
		local function visit(gui, parent, layer, scale, fade, placed)
			for _, child in gui:GetChildren() do
				if #elements >= MOST_ELEMENTS then
					return
				elseif child:IsA("GuiObject") then
					if not child.Visible then continue end
					local childFade = if child:IsA("CanvasGroup") then fade * (1 - child.GroupTransparency) else fade
					if childFade <= 0.05 then continue end
					local ownScale = child:FindFirstChildWhichIsA("UIScale")
					local childScale = scale * (if ownScale then ownScale.Scale else 1)
					local element = read(child, parent, layer, childScale, childFade, placed, inset, #elements, jobs)
					table.insert(elements, element)
					visit(child, element, layer, childScale, childFade, child:FindFirstChildWhichIsA("UIGridStyleLayout") ~= nil)
				elseif child:IsA("Folder") then
					visit(child, parent, layer, scale, fade, placed)
				end
			end
		end
		local safe = game:GetService("GuiService"):GetInsetArea(Enum.ScreenInsets.DeviceSafeInsets)
		local clip = { x = inset.X + safe.Min.X, y = inset.Y + safe.Min.Y, w = safe.Max.X - safe.Min.X, h = safe.Max.Y - safe.Min.Y }
		for index, screen in layers do
			local scale = screen:FindFirstChildWhichIsA("UIScale")
			visit(screen, nil, {
				order = screen.DisplayOrder,
				index = index,
				global = screen.ZIndexBehavior == Enum.ZIndexBehavior.Global,
				clip = if screen.ClipToDeviceSafeArea and screen.ScreenInsets ~= Enum.ScreenInsets.None then clip else nil,
			}, if scale then scale.Scale else 1, 1, screen:FindFirstChildWhichIsA("UIGridStyleLayout") ~= nil)
		end
		return elements
	end

	-- The height each text that does not fit would need.
	local function askNeeds(elements, jobs)
		local asked = 0
		for _, element in elements do
			local gui = element.i
			if element.text and not element.fits and not element.trims and element.wraps and asked < 12 then
				local size = gui.TextSize
				if element.shrinks then
					local limit = gui:FindFirstChildWhichIsA("UITextSizeConstraint")
					if limit == nil then continue end
					size = limit.MinTextSize
				end
				local scale = if element.size then element.size / gui.TextSize else 1
				local pad = element.pad or { l = 0, r = 0, t = 0, b = 0 }
				asked += 1
				table.insert(jobs, function()
					local ask = Instance.new("GetTextBoundsParams")
					ask.Text, ask.Font, ask.Size, ask.RichText = gui.Text, gui.FontFace, size, gui.RichText
					ask.Width = math.max((element.w - pad.l - pad.r) / scale, 1)
					element.need = game:GetService("TextService"):GetTextBoundsAsync(ask).Y * scale + pad.t + pad.b
				end)
			end
		end
	end

	local function run(jobs, seconds: number?)
		local open = #jobs
		for _, job in jobs do
			task.spawn(function()
				pcall(job)
				open -= 1
			end)
		end
		local deadline = os.clock() + (seconds or 0.3)
		while open > 0 and os.clock() < deadline do
			task.wait()
		end
	end

	-- What Roblox itself draws over a player's screen. TopbarInset counts from
	-- behind the device's cutouts, as AbsolutePosition does.
	local function takenAreas(playerGui, inset)
		local guiService = game:GetService("GuiService")
		local free = guiService.TopbarInset
		local safe = guiService:GetInsetArea(Enum.ScreenInsets.DeviceSafeInsets)
		local function buttons(from, to)
			return { x = inset.X + from, y = inset.Y - free.Height, w = to - from, h = free.Height, name = "Roblox's top bar buttons" }
		end
		local taken = { buttons(safe.Min.X, free.Min.X), buttons(free.Max.X, safe.Max.X) }
		local touch = playerGui:FindFirstChild("TouchGui")
		local jump = touch and touch:IsA("ScreenGui") and touch.Enabled and touch:FindFirstChild("JumpButton", true)
		if jump and jump.Visible then
			local corner, size = jump.AbsolutePosition + inset, jump.AbsoluteSize
			table.insert(taken, { x = corner.X, y = corner.Y, w = size.X, h = size.Y, name = "Roblox's jump button", order = touch.DisplayOrder })
		end
		local list = game:GetService("CoreGui"):FindFirstChild("PlayerList")
		if list and list.Enabled then
			local low, high = Vector2.one * math.huge, Vector2.one * -math.huge
			local function visit(parent)
				for _, child in parent:GetChildren() do
					if not child:IsA("GuiObject") or not child.Visible then
						continue
					elseif child:IsA("Frame") and child.BackgroundTransparency < 0.95 and child.AbsoluteSize.X > 1 then
						low, high = low:Min(child.AbsolutePosition), high:Max(child.AbsolutePosition + child.AbsoluteSize)
					else
						visit(child)
					end
				end
			end
			visit(list)
			if low.X < high.X then
				table.insert(taken, { x = low.X + inset.X, y = low.Y + inset.Y, w = high.X - low.X, h = high.Y - low.Y, name = "Roblox's player list" })
			end
		end
		return taken
	end

	-- Where each button was at the last look, unless what is around it moved.
	local function recallRests(elements, screen)
		for _, element in elements do
			if element.press then
				local parent = element.parent or screen
				local around = `{screen.w} {screen.h} {parent.x} {parent.y} {parent.w}`
				local rest = rests[element.i]
				element.rest = if rest and rest.around == around then rest else nil
				rests[element.i] = { x = element.x, y = element.y, w = element.w, h = element.h, around = around }
			end
		end
	end

	-- What looks wrong on the screen, or in `scope`, one of its elements.
	-- `inks` are the boxes whose letters or picture a capture can measure, and
	-- with `all` `boxes` is everything that is drawn.
	function api.ui(scope, all)
		local player = game:GetService("Players").LocalPlayer
		local insetX, insetY, area = context.screenArea()
		local inset = Vector2.new(insetX, insetY)
		local root = if player then player:FindFirstChildOfClass("PlayerGui") else game:GetService("StarterGui")
		local layers = {}
		if scope and scope ~= root then
			local layer = if scope:IsA("ScreenGui") then scope else scope:FindFirstAncestorOfClass("ScreenGui")
			if layer == nil or not layer.Enabled then
				return { lines = {}, inks = {}, boxes = {} }
			end
			layers = { layer }
		elseif root then
			for _, layer in root:GetChildren() do
				if layer:IsA("ScreenGui") and layer.Enabled and not ROBLOX_SCREENS[layer.Name] then
					table.insert(layers, layer)
				end
			end
		end
		local jobs = {}
		local elements = gather(layers, inset, jobs)
		local screen = {
			x = 0, y = 0, w = area.X, h = area.Y,
			touch = game:GetService("UserInputService").TouchEnabled,
			taken = if player and root then takenAreas(root, inset) else nil,
		}
		recallRests(elements, screen)
		askNeeds(elements, jobs)
		run(jobs)
		local faults, inks = context.rules.find(elements, screen)
		local function inScope(element)
			return element ~= nil and (scope == nil or element.i == scope or element.i:IsDescendantOf(scope))
		end
		local meant = {}
		for _, fault in faults do
			if inScope(fault.element) or inScope(fault.other) then
				table.insert(meant, fault)
			end
		end
		-- Something that is still moving is on its way, not out of place.
		if #meant + #inks > 0 then
			RunService.Heartbeat:Wait()
			RunService.Heartbeat:Wait()
		end
		local function still(element)
			if element == nil then
				return true
			end
			local position, size = element.i.AbsolutePosition + inset, element.i.AbsoluteSize
			return math.abs(position.X - element.x) + math.abs(position.Y - element.y) + math.abs(size.X - element.w) + math.abs(size.Y - element.h) < 0.6
		end
		local settled = {}
		for _, fault in meant do
			if still(fault.element) and still(fault.other) then
				table.insert(settled, fault)
			end
		end
		local function pathOf(element)
			return (string.gsub(context.pathOf(element.i), "^CoreGui%.", "StarterGui."))
		end
		local function sides(box)
			return if box then { box.x, box.y, box.w, box.h } else nil
		end
		local measured = {}
		for _, ink in inks do
			if #measured < 30 and inScope(ink.p) and still(ink.p) then
				table.insert(measured, {
					p = pathOf(ink.p), box = sides(ink.box), ink = sides(ink.ink),
					color = ink.color, text = ink.text, across = ink.w, down = ink.h,
				})
			end
		end
		local boxes = {}
		for _, element in if all then elements else {} do
			if #boxes < 300 and (element.drawn or element.ink) and element.whole and inScope(element) then
				table.insert(boxes, { p = pathOf(element), box = if element.drawn then sides(element) else nil, ink = sides(element.ink) })
			end
		end
		return { lines = context.rules.lines(settled, pathOf, MOST_LINES), inks = measured, boxes = boxes }
	end

	-- What keeps all of `screen` out of sight, as the settings that show it: nil
	-- where something of it is drawn. Those of `window` in it come first, with
	-- true as a second result.
	function api.closed(screen, window)
		local from = #context.pathOf(screen) + 2
		local closed = {}
		local function add(item): boolean
			local shrunk = item:FindFirstChildWhichIsA("UIScale")
			local setting = if item:IsA("GuiObject") and not item.Visible then "Visible=true"
				elseif item:IsA("CanvasGroup") and item.GroupTransparency >= 0.95 then "GroupTransparency=0"
				elseif shrunk and shrunk.Scale < 0.05 then `{shrunk.Name}.Scale=1`
				else nil
			if setting then
				table.insert(closed, `{string.sub(context.pathOf(item), from)}.{setting}`)
			end
			return setting ~= nil
		end
		while window and window ~= screen do
			add(window)
			window = window.Parent
		end
		if #closed > 0 then
			return closed, true
		end
		local insetX, insetY, area = context.screenArea()
		for _, element in gather({ screen }, Vector2.new(insetX, insetY), {}) do
			local drawn = math.max(element.back, element.art) > 0.05 or element.text or element.stroke
			if drawn and math.min(element.w, element.h) > 1 and element.x < area.X and element.y < area.Y and element.x + element.w > 0 and element.y + element.h > 0 then
				return nil
			end
		end
		local function visit(parent)
			for _, child in parent:GetChildren() do
				if (child:IsA("GuiObject") or child:IsA("Folder")) and not add(child) then
					visit(child)
				end
			end
		end
		visit(screen)
		return closed, false
	end

	-- A union or a mesh can have a hole where its box is asked about.
	local function fillsItsBox(part)
		return part:IsA("Part") and part.Shape == Enum.PartType.Block and part.Transparency < 0.1
	end

	local function partsOf(target)
		local parts = {}
		local function add(part)
			if part:IsA("BasePart") and part.Transparency < 0.95 and not part:IsA("Terrain") then
				table.insert(parts, part)
			end
		end
		add(target)
		for _, part in target:GetDescendants() do
			if #parts >= 3000 then
				break
			end
			add(part)
		end
		return parts
	end

	-- The upright box around the visible parts, turned the way the thing faces.
	local function boxOf(target, parts)
		if #parts == 0 then
			return nil
		end
		local facing = if target:IsA("PVInstance") then target:GetPivot().LookVector else -Vector3.zAxis
		local level = Vector3.new(facing.X, 0, facing.Z)
		local frame = if level.Magnitude > 0.05 then CFrame.lookAt(Vector3.zero, level) else CFrame.identity
		local low, high = Vector3.one * math.huge, Vector3.one * -math.huge
		for _, part in parts do
			local place = frame:ToObjectSpace(part.CFrame)
			local half = part.Size / 2
			local reach = (place.XVector * half.X):Abs() + (place.YVector * half.Y):Abs() + (place.ZVector * half.Z):Abs()
			low, high = low:Min(place.Position - reach), high:Max(place.Position + reach)
		end
		return frame * CFrame.new((low + high) / 2), high - low
	end

	-- What the effects of a thing fill, each as a box. One that is off belongs
	-- to it only when it is asked for by itself: `Emit` shows it.
	local function effectsOf(target, named: boolean)
		local boxes = {}
		local function add(points, reach: number)
			local low, high = points[1], points[1]
			for _, point in points do
				low, high = low:Min(point), high:Max(point)
			end
			table.insert(boxes, { CFrame = CFrame.new((low + high) / 2), Size = high - low + Vector3.one * 2 * reach })
		end
		local function widest(sequence): number
			local most = 0
			for _, point in sequence.Keypoints do
				most = math.max(most, point.Value + point.Envelope)
			end
			return most
		end
		for _, effect in withDescendants(target) do
			local holder = effect.Parent
			if effect:IsA("ParticleEmitter") and (named or effect.Enabled) and (holder:IsA("Attachment") or holder:IsA("BasePart")) then
				local part = holder:IsA("BasePart")
				local ends = particleEnds(effect, if part then holder.CFrame else holder.WorldCFrame)
				add(ends, widest(effect.Size) / 2 + (if part then holder.Size.Magnitude / 2 else 0))
			elseif (effect:IsA("Beam") or effect:IsA("Trail")) and (named or effect.Enabled) then
				local first, second = effect.Attachment0, effect.Attachment1
				if first == nil or second == nil then
					continue
				end
				local from, to = first.WorldPosition, second.WorldPosition
				if effect:IsA("Trail") then
					local base = first:FindFirstAncestorWhichIsA("BasePart")
					local behind = if base then base.AssemblyLinearVelocity * -effect.Lifetime else Vector3.zero
					behind = if behind.Magnitude > WIDEST_EFFECT then behind.Unit * WIDEST_EFFECT else behind
					add({ from, to, from + behind, to + behind }, 0)
				elseif named or (to - from).Magnitude <= WIDEST_EFFECT then
					local points = {}
					local bend, back = from + first.WorldAxis * effect.CurveSize0, to - second.WorldAxis * effect.CurveSize1
					for step = 0, 1, 0.25 do
						local start, turn, finish = from:Lerp(bend, step), bend:Lerp(back, step), back:Lerp(to, step)
						table.insert(points, start:Lerp(turn, step):Lerp(turn:Lerp(finish, step), step))
					end
					add(points, math.max(effect.Width0, effect.Width1) / 2)
				end
			end
		end
		return boxes
	end

	-- The place and size of the visible parts with their effects, and of the
	-- parts alone in the space of the first.
	function api.box(target)
		local parts = partsOf(target)
		if #parts == 0 and target:IsA("Attachment") then
			parts = { { CFrame = CFrame.new(target.WorldPosition), Size = Vector3.one * 4 } }
		end
		local place, size = boxOf(target, parts)
		local effects = effectsOf(target, place == nil or target:IsA("Attachment"))
		local box, whole = boxOf(target, table.move(effects, 1, #effects, #parts + 1, parts))
		if place == nil then
			return box, whole, Vector3.zero, Vector3.one
		end
		return box, whole, box:PointToObjectSpace(place.Position), size
	end

	-- Waits up to `seconds` for what `target` is drawn with. Returns how much of
	-- it is still on its way.
	function api.load(target, seconds: number): number
		local waiting, holders, asked = {}, {}, {}
		for _, part in partsOf(target) do
			for _, object in { part, table.unpack(part:GetChildren()) } do
				for _, property in CONTENTS[object.ClassName] or {} do
					local content = object[property]
					if content ~= "" and not asked[content] and #holders < MOST_LOADED then
						asked[content] = true
						local status = fetchStatus(content)
						if status == "None" or status == "Loading" then
							table.insert(waiting, content)
							table.insert(holders, object)
						end
					end
				end
			end
		end
		if #holders == 0 then
			return 0
		end
		local done, deadline = false, os.clock() + seconds
		task.spawn(function()
			pcall(ContentProvider.PreloadAsync, ContentProvider, holders)
			done = true
		end)
		while not done and os.clock() < deadline do
			task.wait()
		end
		-- What has just come is drawn a few frames later.
		task.wait(0.2)
		local left = 0
		for _, content in if done then {} else waiting do
			local status = fetchStatus(content)
			left += if status == "None" or status == "Loading" then 1 else 0
		end
		return left
	end

	-- The boxes of what is drawn but found by no query, read once for a look.
	local unqueried
	local function standsOnUnqueried(target, box, size): boolean
		if unqueried == nil then
			unqueried = {}
			for _, part in workspace:QueryDescendants("BasePart[CanQuery = false]") do
				if part.Transparency < 0.95 then
					local place, half = part.CFrame, part.Size / 2
					local reach = (place.XVector * half.X):Abs() + (place.YVector * half.Y):Abs() + (place.ZVector * half.Z):Abs()
					table.insert(unqueried, { part = part, low = place.Position - reach, high = place.Position + reach })
				end
			end
		end
		local half = size / 2
		local reach = (box.XVector * half.X):Abs() + (box.YVector * half.Y):Abs() + (box.ZVector * half.Z):Abs() + Vector3.one * 0.15
		local low, high = box.Position - reach, box.Position + reach
		for _, other in unqueried do
			local gap = other.low:Max(low) - other.high:Min(high)
			if math.max(gap.X, gap.Y, gap.Z) < 0 and other.part ~= target and not other.part:IsDescendantOf(target) then
				return true
			end
		end
		return false
	end

	-- `how` it was asked for: "named" itself, or "listed" by what holds it.
	local function measure(target, spawn, how: string?)
		local named = how == "named"
		local parts = partsOf(target)
		local box, size = boxOf(target, parts)
		if box == nil then
			return nil
		end
		local thing = { size = size, meshes = 0, gray = 0, lost = 0, anchored = true, named = named, listed = how == "listed" }
		local person = target:FindFirstChildWhichIsA("Humanoid", true)
		thing.alive = person ~= nil or target:FindFirstChildWhichIsA("AnimationController", true) ~= nil
		local dark, solid, opaque = 0, false, false
		for _, part in parts do
			local color = part.Color
			local mesh = part:IsA("MeshPart")
			local textured = mesh and (part.TextureID ~= "" or part:FindFirstChildWhichIsA("SurfaceAppearance") ~= nil)
			dark += if math.max(color.R, color.G, color.B) <= 3 / 255 and not textured then 1 else 0
			opaque = opaque or part.Transparency < 0.5
			solid = solid or part.CanCollide and part.Transparency < 0.5
			thing.anchored = thing.anchored and part.Anchored
			if mesh then
				thing.meshes += 1
				thing.lost += if part.MeshId ~= "" and fetchFailure(part.MeshId) then 1 else 0
				if part.TextureID ~= "" then
					thing.failed = thing.failed or fetchFailure(part.TextureID)
				end
				local plain = math.abs(color.R - DEFAULT_GRAY.R) + math.abs(color.G - DEFAULT_GRAY.G) + math.abs(color.B - DEFAULT_GRAY.B) < 0.02
				if not textured and plain and part.Material == Enum.Material.Plastic and part.MaterialVariant == "" then
					thing.gray += 1
				end
			end
		end
		thing.black = #parts >= 3 and dark == #parts and target:FindFirstChildWhichIsA("Clothing", true) == nil
		if not target:IsDescendantOf(workspace) then
			-- A stored one may get its colors when it is placed.
			thing.gray = 0
			return thing
		end
		local params = OverlapParams.new()
		params:AddToFilter(target)
		local rays = RaycastParams.new()
		rays.IgnoreWater = true
		rays.RespectCanCollide = true
		rays:AddToFilter(target)
		local half = size / 2
		-- A character stands on its feet, whatever it holds.
		local bottom = math.huge
		for _, name in if person then { "LeftFoot", "RightFoot", "Left Leg", "Right Leg" } else {} do
			local foot = target:FindFirstChild(name)
			if foot and foot:IsA("BasePart") then
				bottom = math.min(bottom, foot.Position.Y - foot.Size.Y / 2)
			end
		end
		-- The box of a rig of its own kind can reach lower than what is drawn.
		local footed = bottom < math.huge or person == nil or named or not RunService:IsRunning()
		if bottom == math.huge then
			bottom = box.Position.Y - half.Y
		end
		for _, other in workspace:GetPartBoundsInBox(box, size + Vector3.one * 0.3, params) do
			if other.Transparency < 0.95 and not other:IsA("Terrain") then
				thing.touches = true
				if fillsItsBox(other) then
					local place = other.CFrame:ToObjectSpace(box)
					local reach = (place.XVector * half.X):Abs() + (place.YVector * half.Y):Abs() + (place.ZVector * half.Z):Abs()
					local room = other.Size / 2 - place.Position:Abs() - reach
					if math.min(room.X, room.Y, room.Z) >= -0.01 then
						thing.inside = other
					end
				end
			end
		end
		pcall(function()
			local function voxel(point)
				local material, filled = workspace.Terrain:ReadVoxels(Region3.new(point, point):ExpandToGrid(4), 4)
				return material[1][1][1], filled[1][1][1]
			end
			local material, filled = voxel(box.Position)
			if half.Y < 8 and filled >= 0.99 and material ~= Enum.Material.Water then
				thing.inside = thing.inside or workspace.Terrain
			end
			thing.touches = thing.touches or voxel(box.Position - Vector3.yAxis * half.Y) == Enum.Material.Water
		end)
		if footed and (solid or thing.alive or how and opaque) then
			local depth, gap, ground = math.huge, math.huge, nil
			for _, spot in { { 0, 0 }, { 0.6, 0.6 }, { -0.6, 0.6 }, { 0.6, -0.6 }, { -0.6, -0.6 } } do
				local top = box * Vector3.new(half.X * spot[1], half.Y, half.Z * spot[2])
				local hit = workspace:Raycast(top, Vector3.new(0, -size.Y - 50, 0), rays)
				local below = if hit then bottom - hit.Position.Y else math.huge
				local floor = hit and hit.Instance
				local wide = floor
					and floor.Transparency < 0.95
					and (floor:IsA("Terrain") or math.min(floor.Size.X, floor.Size.Z) >= math.max(size.X, size.Z))
				depth = math.min(depth, if wide then -below else -math.huge)
				if below < gap then
					gap, ground = below, floor
				end
			end
			thing.solid = solid
			thing.depth, thing.gap, thing.ground = if solid or thing.alive or named then depth else nil, gap, ground
			thing.touches = thing.touches or ground and gap >= 0.2 and standsOnUnqueried(target, box, size)
			if person and (person.Sit or person.PlatformStand or person.Health <= 0 or person:GetState() == Enum.HumanoidStateType.Swimming) then
				thing.depth, thing.gap = nil, nil
			end
		end
		thing.faces = {}
		local front, signs = box.LookVector, 0
		for _, gui in target:GetDescendants() do
			if gui:IsA("SurfaceGui") and gui.Enabled then
				local plate = gui.Adornee or gui.Parent
				if plate and plate:IsA("BasePart") and gui:FindFirstChildWhichIsA("GuiObject") then
					local out = Vector3.FromNormalId(gui.Face)
					local side = plate.CFrame * (out * plate.Size / 2)
					local way = plate.CFrame:VectorToWorldSpace(out)
					signs += 1
					front = if person then front else way
					local near = OverlapParams.new()
					near:AddToFilter(plate)
					for _, by in workspace:GetPartBoundsInBox(CFrame.new(side + way * 0.3), Vector3.one * 0.05, near) do
						if fillsItsBox(by) then
							table.insert(thing.faces, { side = gui.Face.Name, by = by })
							break
						end
					end
				end
			end
		end
		if spawn and (person or signs == 1 and #thing.faces == 0 and math.abs(front.Y) < 0.5) then
			local to = (spawn.Position - box.Position) * Vector3.new(1, 0, 1)
			if to.Magnitude > 4 and to.Magnitude < 100 then
				local between = RaycastParams.new()
				between:AddToFilter({ target, spawn })
				if workspace:Raycast(box.Position, spawn.Position + Vector3.yAxis * 4 - box.Position, between) == nil then
					thing.spawn = { instance = spawn, distance = to.Magnitude, angle = math.deg(math.acos(math.clamp(front:Dot(to.Unit), -1, 1))) }
				end
			end
		end
		return thing
	end

	local function onlySpawn()
		local found
		for _, instance in workspace:QueryDescendants("SpawnLocation") do
			if found then
				return nil
			end
			found = instance
		end
		return found
	end

	local function linesFor(targets, spawn, how: string?)
		local faults = {}
		for _, target in targets do
			local thing = measure(target, spawn, how)
			if thing then
				BridgeLooks.wrongInWorld(thing, function(weight, text, other)
					table.insert(faults, { element = target, weight = weight, text = text, other = other, group = text })
				end)
			end
		end
		table.sort(faults, function(a, b)
			return a.weight > b.weight
		end)
		return context.rules.lines(faults, context.pathOf, MOST_LINES)
	end

	-- The emitters in `emitters` whose particles show as black squares.
	local function squares(emitters, seconds: number?)
		local jobs, faults = {}, {}
		for _, emitter in emitters do
			if emitter.LightEmission < 0.9 then
				ask(emitter.Texture, jobs, function(image)
					if image.boxed then
						table.insert(faults, {
							element = emitter, weight = 76, group = "squares",
							text = `each particle shows as a black square: its texture has a black background instead of a clear one, which LightEmission {rounded(emitter.LightEmission)} does not hide; LightEmission=1 does, or take a texture with a clear background`,
						})
					end
				end)
			end
		end
		run(jobs, seconds)
		return context.rules.lines(faults, context.pathOf, MOST_LINES)
	end

	local function withSquares(lines, emitters, seconds: number?)
		local more = squares(emitters, seconds)
		return table.move(more, 1, #more, #lines + 1, lines)
	end

	local function emittersIn(things)
		local found = {}
		for _, thing in things do
			if thing:IsA("ParticleEmitter") then
				table.insert(found, thing)
			end
			for _, emitter in thing:QueryDescendants("ParticleEmitter") do
				table.insert(found, emitter)
			end
		end
		return found
	end

	-- What of a thing gives light of its own, which can wash out its picture.
	local function glows(target): boolean
		for _, item in withDescendants(target) do
			if
				item:IsA("BasePart") and item.Material == Enum.Material.Neon
				or item:IsA("ParticleEmitter")
				or item:IsA("Beam")
				or item:IsA("Trail")
				or item:IsA("Light")
			then
				return true
			end
		end
		return false
	end

	-- A folder, a map or a village holds things: the models and parts in it.
	local function thingsIn(holder)
		local things = {}
		local function walk(parent)
			for _, child in parent:GetChildren() do
				local model = child:IsA("Model")
				if child:IsA("BasePart") and not child:IsA("Terrain") or model and child:GetExtentsSize().Magnitude <= ONE_THING then
					table.insert(things, child)
				elseif model or child:IsA("Folder") then
					walk(child)
				end
			end
		end
		walk(holder)
		return things
	end

	-- A line for each kind of fault: the thing it is worst for, how many more
	-- have it, and the next ones with their numbers.
	local function linesInside(holder)
		local kinds, order = {}, {}
		local deadline = os.clock() + 2
		local things = thingsIn(holder)
		local looked = 0
		for _, target in things do
			if os.clock() > deadline then
				break
			end
			looked += 1
			local thing = measure(target, nil, "listed")
			if thing == nil then
				continue
			end
			BridgeLooks.wrongInWorld(thing, function(weight, text, other, amount)
				if kinds[weight] == nil then
					kinds[weight] = {}
					table.insert(order, weight)
				end
				table.insert(kinds[weight], { element = target, weight = weight, text = text, other = other, amount = amount or 0 })
			end)
		end
		table.sort(order, function(a, b)
			return a > b
		end)
		local lines = {}
		for _, weight in order do
			local faults = kinds[weight]
			table.sort(faults, function(a, b)
				return a.amount > b.amount
			end)
			local line = context.rules.lines({ faults[1] }, context.pathOf, 1)[1]
			local names = {}
			for index = 2, math.min(#faults, MOST_NAMED) do
				local fault = faults[index]
				local name = string.gsub(context.pathOf(fault.element), "^.*%.", "")
				table.insert(names, if fault.amount > 0 then `{name} {rounded(fault.amount)}` else name)
			end
			if #names > 0 then
				local left = #faults - #names - 1
				line.t ..= `; {#faults - 1} more do: {table.concat(names, ", ")}`
				if left > 0 then
					local next = faults[MOST_NAMED + 1].amount
					line.t ..= `, {left} others{if next > 0 then ` by {rounded(next)} or less` else ""}`
				end
			end
			table.insert(lines, line)
		end
		if looked < #things then
			table.insert(lines, { t = `{context.pathOf(holder)}: only the first {looked} of {#things} things were looked at`, w = 1 })
		end
		return lines
	end

	-- Parts and models added or moved in Edit since the last picture. After
	-- too many at once (a pull, a loaded map) they are not a person's edits.
	local changes, watching = nil, {}
	local function unwatch()
		for _, connection in watching do
			connection:Disconnect()
		end
		table.clear(watching)
	end
	function api.watch()
		unwatch()
		changes = { added = {}, moved = {}, count = 0 }
		local function note(kind, instance)
			if changes[kind][instance] == nil then
				changes[kind][instance] = true
				changes.count += 1
				if changes.count > MOST_CHANGES then
					changes = nil
					unwatch()
				end
			end
		end
		watching = {
			workspace.DescendantAdded:Connect(function(instance)
				if instance:IsA("PVInstance") and not instance:IsA("Camera") or instance:IsA("ParticleEmitter") then
					note("added", instance)
				end
			end),
			(game :: any).ItemChanged:Connect(function(instance, property)
				if (property == "CFrame" or property == "Size") and instance:IsA("BasePart") and instance:IsDescendantOf(workspace) then
					note("moved", instance)
				end
			end),
		}
	end
	api.unwatch = unwatch

	local function changedThings()
		local known, seen, things = {}, {}, {}
		local function changed(part)
			return changes.added[part] or changes.moved[part]
		end
		-- Whether all of `model` is new or moved, and it is one thing.
		local function whole(model)
			if known[model] == nil then
				known[model] = model:IsA("Model") and model ~= workspace and model:GetExtentsSize().Magnitude <= ONE_THING
				for _, part in if known[model] and not changes.added[model] then model:QueryDescendants("BasePart") else {} do
					if not changed(part) then
						known[model] = false
						break
					end
				end
			end
			return known[model]
		end
		for _, kind in { changes.added, changes.moved } do
			for instance in kind do
				local top = instance
				while top.Parent and whole(top.Parent) do
					top = top.Parent
				end
				if not seen[top] and #things < MOST_THINGS and top:IsDescendantOf(workspace) and (whole(top) or not top:IsA("Model")) then
					seen[top] = true
					table.insert(things, top)
				end
			end
		end
		return things
	end

	-- What looks wrong in the world: for `target` or the things it holds, for
	-- what changed in Edit, or for the characters near the camera of a running
	-- game.
	function api.world(target)
		unqueried = nil
		if target then
			local holds = target:IsA("Folder") or target == workspace or target:IsA("Model") and target:GetExtentsSize().Magnitude > ONE_THING
			local lines = if holds then linesInside(target) else linesFor({ target }, onlySpawn(), "named")
			if not holds or target:FindFirstChildOfClass("Humanoid") or target:FindFirstChildOfClass("AnimationController") then
				table.move(context.rigFaults(target), 1, MOST_LINES, #lines + 1, lines)
			end
			return withSquares(lines, emittersIn({ target }), 1)
		elseif RunService:IsRunning() then
			local near = {}
			local eye = workspace.CurrentCamera.CFrame.Position
			for _, person in workspace:QueryDescendants("Humanoid") do
				local model = person.Parent
				if
					#near < 10
					and model:IsA("Model")
					and game:GetService("Players"):GetPlayerFromCharacter(model) == nil
					and (model:GetPivot().Position - eye).Magnitude < 150
				then
					table.insert(near, model)
				end
			end
			local emitters = {}
			for _, emitter in workspace:QueryDescendants("ParticleEmitter") do
				local holder = emitter:FindFirstAncestorWhichIsA("BasePart")
				if emitter.Enabled and holder and (holder.Position - eye).Magnitude < SEEN_EFFECT then
					table.insert(emitters, emitter)
				end
			end
			return withSquares(linesFor(near, nil), emitters)
		end
		local things = if changes and changes.count > 0 then changedThings() else {}
		api.watch()
		return withSquares(linesFor(things, onlySpawn()), emittersIn(things), 1)
	end

	-- Both halves for a picture that was just taken, with the size of the screen
	-- in the units a click takes. A fault in the looking never fails a picture.
	function api.looks(params)
		local _, _, screen = context.screenArea()
		local size = screen:Max(workspace.CurrentCamera.ViewportSize)
		local result = { ok = true, viewportWidth = size.X, viewportHeight = size.Y }
		if params.ui then
			local ok, looks = pcall(function()
				local preview = if params.token then assert(context.preview(params.token), "The preview is gone") else nil
				local player = game:GetService("Players").LocalPlayer
				return api.ui(if params.path then context.element(preview or player.PlayerGui, params.path) else preview, params.boxes)
			end)
			if ok then
				result.lines, result.inks, result.boxes = looks.lines, looks.inks, looks.boxes
			else
				result.problem = tostring(looks)
			end
		end
		if params.world then
			local ok, lines = pcall(function()
				local target = if params.target then assert(api.find(params.target)) else nil
				result.glows = if target and glows(target) then context.pathOf(target) else nil
				return api.world(target)
			end)
			unqueried = nil
			if ok then
				result.world = lines
			else
				result.problem = tostring(lines)
			end
		end
		return result
	end

	-- A path in Workspace or in another service, or the only instance of that
	-- name anywhere in Workspace. A part named like the model it is in is not
	-- another one.
	function api.find(path: string)
		local first = string.match(path, "^[^%.]+") or path
		local stored = workspace:FindFirstChild(first) == nil and game:FindFirstChild(first) ~= nil
		local target, problem = context.resolve(if stored then `game.{path}` else path)
		if target then
			return target, nil
		end
		if stored then
			return nil, problem
		end
		local name = string.gsub(string.match(path, "([^%.]+)$") or path, "%[%d+%]$", "")
		local places = {}
		for _, instance in workspace:GetDescendants() do
			if instance.Name == name and (instance:IsA("PVInstance") or instance:IsA("Folder")) and instance:FindFirstAncestor(name) == nil then
				table.insert(places, instance)
			end
		end
		if #places == 1 then
			return places[1], nil
		end
		local names = {}
		for index = 1, math.min(#places, 5) do
			table.insert(names, context.pathOf(places[index]))
		end
		return nil, if #names > 0 then `Name one of the {#places} {name}: {table.concat(names, ", ")}` else problem
	end

	return api
end

return BridgeLooks
