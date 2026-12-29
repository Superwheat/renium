local BridgeLooks = {}

-- The daemon tells six of them, the ones it did not tell before first.
local MOST_LINES = 12
local MOST_ELEMENTS = 2500
local MOST_THINGS = 200
local MOST_NAMED = 12
local MOST_KINDS = 6
local MOST_APART = 30
local MOST_SECONDS = 2
-- What sets things down has to see all of them first.
local GROUND_SECONDS = 8
-- What stands within this far of each other is compared.
local AROUND = 50
-- So many make a kind, or a neighborhood, that has a usual gap.
local MANY = 5
-- A model wider than this is a place that holds things, not one of them.
local ONE_THING = 80
-- What rests on uneven ground and is this wide can hang over it on one side.
local WIDE = 8
local SPOTS = { { 0, 0 }, { 0.6, 0.6 }, { -0.6, 0.6 }, { 0.6, -0.6 }, { -0.6, -0.6 } }
local FLOATS = 80
-- Has more air below than its kind and only touches something beside it.
local LEANS = 81
local MOST_CHANGES = 2000
-- What is at least this high, wide and near the ground stops a player, unless
-- it is one of several alike: those are grass and bushes.
local STOPS = Vector3.new(1.5, 3, 1.5)
local NEAR_GROUND = 6
local ALIKE = 4
-- How many emitters a look follows through the walls around them.
local MOST_FLOWN = 20
local FLOWN_SECONDS = 0.01
-- How far around the camera a client looks for what lets players through, how
-- many parts it looks at, and how many it asks the server about.
local WALKED = 60
local MOST_WALKED = 600
local MOST_SOFT = 100
-- How far off particles are still looked at for a picture of a running game.
local SEEN_EFFECT = 100
local MOST_LOADED = 300
-- Two faces this close are drawn in turn.
local SAME_PLANE = 0.002
local FLICKER_SECONDS = 0.05
-- The least studs on a side of what flickers, and the share of a picture.
local FLICKER_STUDS = 0.1
local FLICKER_SEEN = 0.002
-- What fills most of a picture from this near is in the way.
local NEAR_WALL = 4
-- The middle and what is near the corners, whichever axis a face is square to.
local CORNERS = { Vector3.zero, Vector3.one, Vector3.new(1, -1, -1), Vector3.new(-1, 1, -1), Vector3.new(-1, -1, 1) }
-- Nobody looks at a face with less room than this before it.
local CAMERA_ROOM = 2.5
-- What of a thing the picture has to wait for.
local CONTENTS = {
	MeshPart = { "MeshId", "TextureID" },
	SpecialMesh = { "MeshId", "TextureId" },
	Decal = { "Texture" },
	Texture = { "Texture" },
	ParticleEmitter = { "Texture" },
	Beam = { "Texture" },
	Trail = { "Texture" },
}
-- What of Lighting a game fades. Its clock always runs, so it counts only
-- where a night falls within some seconds.
local LIGHT = {
	Ambient = true,
	OutdoorAmbient = true,
	Brightness = true,
	ExposureCompensation = true,
	EnvironmentDiffuseScale = true,
	EnvironmentSpecularScale = true,
	FogColor = true,
	FogEnd = true,
	FogStart = true,
}
local HOURS_A_SECOND = 0.2
-- Its texts are the names of the pictures it draws.
local ICON_FONT = "Icons"
local ROBLOX_SCREENS = { TouchGui = true, Freecam = true, BubbleChat = true, Chat = true }
local DEFAULT_GRAY = Color3.fromRGB(163, 162, 165)
-- Materials without a grain, what gives a part a look beside its color, and
-- up to how many studs a side a thing is one that somebody made to be seen.
local BARE = { Plastic = true, SmoothPlastic = true, Neon = true }
local MARKS = { "Decal", "SurfaceGui", "BillboardGui", "SurfaceAppearance", "ParticleEmitter", "Light", "Highlight", "Clothing", "Beam", "Trail", "SelectionBox" }
local MADE = 24
-- What nobody expects to be stopped by.
local UNSOLID = {
	Neon = true,
	ForceField = true,
	Glass = true,
	Water = true,
	Grass = true,
	LeafyGrass = true,
}

local function rounded(studs: number): string
	return string.format("%.1f", studs)
end

-- A name without its number.
local function plainName(target): string
	local name = string.match(target.Name, "^(.-)[%d_ ]*$")
	return if name == "" then target.Name else name
end

-- Whether it reaches deeper into the ground than things are let into it.
local function isBuried(thing): boolean
	local height = thing.size.Y
	local deep = if thing.alive then 0.4
		elseif thing.named then math.max(0.25 * height, 0.4)
		else math.max(0.6 * height, 2)
	return thing.depth ~= nil and thing.depth < height and thing.depth >= deep
end

-- What is wrong with a thing in the world, from what was measured around it.
function BridgeLooks.wrongInWorld(thing, say)
	local height = thing.size.Y
	if thing.inside then
		say(90, "is completely inside %s, nobody can see it", thing.inside)
	elseif isBuried(thing) then
		say(85, `{if thing.alive then "stands" else "is"} {rounded(thing.depth)} studs deep in %s`, thing.ground, thing.depth)
	elseif thing.ground and thing.anchored and not thing.touches then
		local most = if thing.listed or thing.named then math.huge elseif thing.alive then 6 else math.clamp(0.5 * height, 1, 6)
		local tall = if thing.listed then 0 elseif thing.alive then 2 else 4
		-- What is small and near the ground hovers to be picked up.
		if (height >= tall or thing.named and thing.gap > 4) and thing.gap >= (if thing.alive then 0.5 elseif thing.solid then 0.2 else 1) and thing.gap <= most then
			say(FLOATS, `floats {rounded(thing.gap)} studs above %s`, thing.ground, thing.gap)
		elseif thing.hangs then
			say(79, `rests on %s on one side and hangs {rounded(thing.hangs)} studs above the ground on the other`, thing.ground, thing.hangs)
		end
	end
	if thing.soft and (thing.gap or math.huge) < NEAR_GROUND then
		say(62, "players walk through it: CanCollide is off on every part of it")
	end
	if thing.black then
		say(78, "all of its parts are black")
	end
	for _, face in thing.faces or {} do
		say(70, `the {face.side} side with its {face.with} is against %s`, face.by)
	end
	if thing.lost and thing.lost > 0 then
		say(66, `{if thing.lost == thing.meshes then "its" else `{thing.lost} of its {thing.meshes}`} meshes did not load, so nothing shows there`)
	end
	if thing.failed then
		say(65, `texture did not load ({thing.failed})`)
	elseif thing.gray and thing.gray > 0 then
		say(60, `{if thing.gray == thing.meshes then "its" else `{thing.gray} of its {thing.meshes}`} meshes have no texture and the default gray`)
	end
	if thing.flat then
		say(20, `is one plain color all over ({thing.flat}) and looks like a placeholder: a second color, a rim, a mark or a material would make it look finished`)
	end
	if thing.spawn and thing.spawn.angle > 120 then
		say(40, `shows its back to %s, {math.round(thing.spawn.distance)} studs away`, thing.spawn.instance)
	end
end

-- `context`: `rules` is BridgeUiFaults and `effects` BridgeEffects,
-- `screenArea` and `pathOf` are the runtime's own, `resolve(path)` gives an
-- instance or nil and an error, `rigFaults` is BridgeMotion's and
-- `jointFaults` that of BridgeMachines, `followed` that of BridgeUnits.
-- `standIn(place, make)` gives the copy
-- of a stored place that stands in Workspace, what each instance of it is a
-- copy of, and what removes it.
function BridgeLooks.create(context)
	local RunService = game:GetService("RunService")
	local ContentProvider = game:GetService("ContentProvider")
	local rests = setmetatable({}, { __mode = "k" })
	-- How many things of a place the last look got to, if not to all.
	local reached = setmetatable({}, { __mode = "k" })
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
		element.darkens = element.press and gui:IsA("GuiButton") and gui.AutoButtonColor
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
			if string.find(gui.FontFace.Family, ICON_FONT) then
				element.look, element.icon = gui.Text, gui.Text
				element.art = if gui.Text == "" then 0 else fade * clearness(gui, gui.TextTransparency)
			elseif fade > 0.1 then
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
					local text = Instance.new("GetTextBoundsParams")
					text.Text, text.Font, text.Size, text.RichText = gui.Text, gui.FontFace, size, gui.RichText
					text.Width = math.max((element.w - pad.l - pad.r) / scale, 1)
					element.need = game:GetService("TextService"):GetTextBoundsAsync(text).Y * scale + pad.t + pad.b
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
		-- The box around each `class` that shows below `root`.
		local function take(root, class: string, name: string)
			local low, high = Vector2.one * math.huge, Vector2.one * -math.huge
			local function visit(parent)
				for _, child in parent:GetChildren() do
					if not child:IsA("GuiObject") or not child.Visible then
						continue
					elseif child:IsA(class) and child.BackgroundTransparency < 0.95 and child.AbsoluteSize.X > 1 then
						low, high = low:Min(child.AbsolutePosition), high:Max(child.AbsolutePosition + child.AbsoluteSize)
					else
						visit(child)
					end
				end
			end
			visit(root)
			if low.X < high.X then
				table.insert(taken, { x = low.X + inset.X, y = low.Y + inset.Y, w = high.X - low.X, h = high.Y - low.Y, name = name })
			end
		end
		local core = game:GetService("CoreGui")
		local list, own = core:FindFirstChild("PlayerList"), core:FindFirstChild("RobloxGui")
		if list and list.Enabled then
			take(list, "Frame", "Roblox's player list")
		end
		local bag = own and own:FindFirstChild("Backpack")
		local slots = bag and bag.Visible and bag:FindFirstChild("Hotbar")
		if slots and slots.Visible then
			take(slots, "GuiButton", "Roblox's tool slots")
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
					color = ink.color, text = ink.text, across = ink.w, down = ink.h, even = ink.even, bare = ink.bare,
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

	-- What stands right in front of a whole side of a part with this picture.
	local function coverOf(plate, side: Enum.NormalId, picture)
		local out, cover = Vector3.FromNormalId(side), nil
		local others = OverlapParams.new()
		others:AddToFilter(plate)
		for _, spot in SPOTS do
			local along = Vector3.new(out.Y, out.Z, out.X) * spot[1] + Vector3.new(out.Z, out.X, out.Y) * spot[2]
			local place = CFrame.new(plate.CFrame * (plate.Size / 2 * (out + along) + out * 0.3))
			cover = nil
			for _, part in workspace:GetPartBoundsInBox(place, Vector3.one * 0.05, others) do
				cover = if fillsItsBox(part) then part else cover
			end
			if cover == nil then
				return nil
			end
		end
		return { side = side.Name, by = cover, with = picture.ClassName }
	end

	-- A decal shows on a part that is itself clear.
	local function isSeen(part): boolean
		local decal = if part.Transparency < 0.95 then nil else part:FindFirstChildWhichIsA("FaceInstance")
		return part.Transparency < 0.95 or decal ~= nil and decal.Transparency < 0.95
	end

	local function partsOf(target)
		local parts = {}
		local function add(part)
			if part:IsA("BasePart") and isSeen(part) and not part:IsA("Terrain") then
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

	api.partsOf = partsOf

	-- What a folder holds, one thing after the other, or the thing itself.
	function api.things(target)
		if not (target:IsA("Folder") or target == workspace) or context.effects.isOne(target) then
			return { target }
		end
		local things = {}
		for _, child in target:GetChildren() do
			if child:IsA("Folder") then
				local inner = api.things(child)
				table.move(inner, 1, #inner, #things + 1, things)
			elseif #partsOf(child) > 0 then
				table.insert(things, child)
			end
		end
		return things
	end

	-- How far a box of `size` at `place` reaches along each axis.
	local function reachOf(place: CFrame, size: Vector3): Vector3
		local half = size / 2
		return (place.XVector * half.X):Abs() + (place.YVector * half.Y):Abs() + (place.ZVector * half.Z):Abs()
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
			local reach = reachOf(place, part.Size)
			low, high = low:Min(place.Position - reach), high:Max(place.Position + reach)
		end
		return frame * CFrame.new((low + high) / 2), high - low
	end

	-- The box around what of a thing reaches down to its bottom: the trunk of
	-- a tree, the legs of a table.
	local function baseOf(target, parts, box: CFrame, size: Vector3)
		local near = {}
		for _, part in if #parts > 1 then parts else {} do
			local place = box:ToObjectSpace(part.CFrame)
			if place.Position.Y - reachOf(place, part.Size).Y <= math.max(0.5, 0.1 * size.Y) - size.Y / 2 then
				table.insert(near, part)
			end
		end
		if #near == 0 then
			return box, size
		end
		return boxOf(target, near)
	end

	-- How wide the ground is that a part gives: the narrower side of its top.
	local function breadth(part): number
		local place, size = part.CFrame, part.Size
		local x, y, z = math.abs(place.XVector.Y), math.abs(place.YVector.Y), math.abs(place.ZVector.Y)
		return if y >= x and y >= z then math.min(size.X, size.Z)
			elseif x >= z then math.min(size.Y, size.Z)
			else math.min(size.X, size.Y)
	end

	-- Whether a folder or model is one place, whose things stand on a ground
	-- that one of them is, and not a row of things or of whole places.
	function api.isPlace(holder): boolean
		if not (holder:IsA("Folder") or holder:IsA("Model")) then
			return false
		end
		local kids, widest = {}, nil
		for _, child in holder:GetChildren() do
			local parts = partsOf(child)
			local kid = { child = child, broad = 0, box = boxOf(child, parts) }
			for _, part in parts do
				local broad = breadth(part)
				if broad > kid.broad then
					kid.broad, kid.ground = broad, part
				end
			end
			if kid.ground then
				table.insert(kids, kid)
				widest = if widest and widest.broad >= kid.broad then widest else kid
			end
		end
		if widest == nil or widest.broad <= ONE_THING then
			return false
		elseif #kids == 1 then
			return api.isPlace(widest.child)
		end
		local places, over = 0, 0
		local reach = reachOf(widest.ground.CFrame, widest.ground.Size)
		for _, kid in kids do
			local away = (kid.box.Position - widest.ground.Position):Abs()
			if kid ~= widest and away.X <= reach.X and away.Z <= reach.Z then
				over += 1
				places += if kid.broad > ONE_THING and api.isPlace(kid.child) then 1 else 0
			end
		end
		return 2 * over >= #kids - 1 and 2 * places <= #kids - 1
	end

	-- The box of `only`, or of all that shows of `target` with what its effects
	-- reach, as far as the thing itself stays easy to see, and then the middle
	-- and size of the thing alone in that box.
	function api.box(target, only)
		local parts = only or partsOf(target)
		local box, size = boxOf(target, parts)
		local low, high = context.effects.reach(if only then {} else context.effects.of(target))
		if low == nil then
			return box, size
		elseif #parts == 0 then
			return CFrame.new((low + high) / 2), high - low, Vector3.zero, Vector3.one
		end
		local half = size / 2
		local most = half + Vector3.one * math.max(size.X, size.Y, size.Z)
		local least, greatest = -half, half
		for corner = 0, 7 do
			local at = box:PointToObjectSpace(Vector3.new(
				if corner % 2 == 0 then low.X else high.X,
				if corner // 2 % 2 == 0 then low.Y else high.Y,
				if corner // 4 == 0 then low.Z else high.Z
			))
			at = at:Max(-most):Min(most)
			least, greatest = least:Min(at), greatest:Max(at)
		end
		local middle = (least + greatest) / 2
		return box * CFrame.new(middle), greatest - least, -middle, size
	end

	-- Waits up to `seconds` for what `target` is drawn with. Returns how much of
	-- it is still on its way.
	function api.load(target, seconds: number): number
		local waiting, holders, asked = {}, {}, {}
		local function need(object)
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
		for _, part in partsOf(target) do
			need(part)
			for _, object in part:GetChildren() do
				need(object)
			end
		end
		for _, effect in context.effects.of(target) do
			need(effect)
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

	-- What one look reads once: the boxes of what is drawn but found by no
	-- query, the sizes of models, the things it measured, and what the copy of a
	-- stored place is a copy of.
	local look
	local function begin()
		look = { sizes = {}, things = {} }
	end
	begin()

	-- What an instance is a copy of, for the time of a look, else itself.
	local function realOf(instance)
		return look.originals and look.originals[instance] or instance
	end

	local function sizeOf(model): Vector3
		look.sizes[model] = look.sizes[model] or model:GetExtentsSize()
		return look.sizes[model]
	end

	-- What a part is seen as: the outermost model around it that is no place.
	local function thingOf(part)
		local thing, over = part, part.Parent
		while over and over ~= workspace do
			if over:IsA("Model") then
				if sizeOf(over).Magnitude > ONE_THING then
					break
				end
				thing = over
			end
			over = over.Parent
		end
		return thing
	end

	-- Ground made of parts: a floor as wide as a place, and the triangles that a
	-- landscape is built of.
	local function isGround(part): boolean
		return part:IsA("Terrain") or breadth(part) > ONE_THING or part:IsA("WedgePart") and thingOf(part) == part
	end

	local function standsOnUnqueried(target, box, size): boolean
		local unqueried = look.unqueried
		if unqueried == nil then
			unqueried = {}
			look.unqueried = unqueried
			for _, part in workspace:QueryDescendants("BasePart[CanQuery = false]") do
				if part.Transparency < 0.95 then
					local at, reach = part.CFrame.Position, reachOf(part.CFrame, part.Size)
					table.insert(unqueried, { part = part, low = at - reach, high = at + reach })
				end
			end
		end
		local reach = reachOf(box, size) + Vector3.one * 0.15
		local low, high = box.Position - reach, box.Position + reach
		for _, other in unqueried do
			local gap = other.low:Max(low) - other.high:Min(high)
			if math.max(gap.X, gap.Y, gap.Z) < 0 and other.part ~= target and not other.part:IsDescendantOf(target) then
				return true
			end
		end
		return false
	end

	local function isUpright(size: Vector3): boolean
		local wide, narrow = math.max(size.X, size.Z), math.min(size.X, size.Z)
		return size.Y >= 4 and size.Y >= 0.8 * wide and narrow >= 0.6 * wide
	end

	-- Trees and posts beside each other do not hold each other up.
	local function standsBeside(target, size: Vector3, part): boolean
		if not isUpright(size) then
			return false
		end
		local thing = thingOf(part)
		local other = if thing == part or target:IsDescendantOf(thing) then part.Size else sizeOf(thing)
		return isUpright(other) and other.Y > size.Y / 2 and other.Y < size.Y * 2
	end

	-- Measures how a thing stands: `gap`, the air under it, or `depth` in the
	-- ground, `ground`, `hangs`, the air under its other side where it rests on
	-- one, and its `holders`: what it stands on and the parts beside it that can
	-- hold it. Where the ground is uneven only the spots count at
	-- which the thing itself reaches down.
	local function stand(thing, parts, box: CFrame, size: Vector3)
		local target, bottom, beside = thing.target, thing.bottom, thing.beside
		local rays = RaycastParams.new()
		rays.IgnoreWater = true
		rays.RespectCanCollide = true
		rays:AddToFilter(target)
		local base, baseSize = baseOf(target, parts, box, size)
		local top = math.max(box.Position.Y + size.Y / 2, thing.over or -math.huge)
		local function below(x: number, z: number)
			local at = base * Vector3.new(x * baseSize.X / 2, 0, z * baseSize.Z / 2)
			at = Vector3.new(at.X, top, at.Z)
			local hit = workspace:Raycast(at, Vector3.new(0, bottom - top - 50, 0), rays)
			return { x = x, z = z, at = at, air = if hit then bottom - hit.Position.Y else math.huge, floor = hit and hit.Instance }
		end
		local depth, least, most = math.huge, math.huge, -math.huge
		local spots = {}
		for _, spot in SPOTS do
			local under = below(spot[1], spot[2])
			local floor = under.floor
			local wide = floor
				and floor.Transparency < 0.95
				and (floor:IsA("Terrain") or math.min(floor.Size.X, floor.Size.Z) >= math.max(size.X, size.Z))
			depth = math.min(depth, if wide then -under.air else -math.huge)
			least, most = math.min(least, under.air), math.max(most, under.air)
			table.insert(spots, under)
		end
		local uphill = {}
		if least < 0.2 and most >= 0.2 and not thing.alive then
			local own = RaycastParams.new()
			own.FilterType = Enum.RaycastFilterType.Include
			own:AddToFilter(target)
			local feet = {}
			for _, spot in spots do
				local from = Vector3.new(spot.at.X, bottom - 0.1, spot.at.Z)
				if workspace:Raycast(from, Vector3.yAxis * math.max(0.6, 0.1 * size.Y), own) then
					table.insert(feet, spot)
				elseif spot.air < 0.2 then
					uphill[spot.floor] = true
				end
			end
			spots = if #feet > 0 then feet else spots
		end
		local gap, ground, hangs = math.huge, nil, nil
		thing.holders = {}
		for _, spot in spots do
			if spot.air < gap then
				gap, ground = spot.air, spot.floor
			end
			if spot.air < 0.2 then
				table.insert(thing.holders, spot.floor)
			end
		end
		thing.depth, thing.gap, thing.ground = if thing.solid or thing.alive or thing.named then depth else nil, gap, ground
		for _, other in if ground then beside else {} do
			if not uphill[other] and not standsBeside(target, size, other) then
				table.insert(thing.holders, other)
			end
		end
		if gap >= 0.2 then
			thing.held = thing.held or ground and standsOnUnqueried(target, box, size) or nil
			return
		end
		-- A pillar, a wall or the next piece of a bridge can bear the other side.
		local wide = math.max(baseSize.X, baseSize.Z)
		if thing.alive or wide < WIDE or not (ground:IsA("Terrain") or breadth(ground) >= 4) then
			return
		end
		for _, spot in spots do
			local corner = spot.x ~= 0 and spot.air < math.huge and spot.air >= math.max(1, 0.1 * wide)
			for _, out in if corner then { { 1.1, 0.6 }, { 0.6, 1.1 }, { 0.9, 0.9 }, { 0.9, 0.3 }, { 0.3, 0.9 } } else {} do
				corner = corner and below(math.sign(spot.x) * out[1], math.sign(spot.z) * out[2]).air > spot.air / 4
			end
			if corner and spot.air > (hangs or 0) then
				hangs = spot.air
			end
		end
		for _, other in if hangs then beside else {} do
			local above = other.Position.Y + reachOf(other.CFrame, other.Size).Y
			hangs = if breadth(other) < 4 and above < bottom + 0.5 then nil else hangs
		end
		thing.hangs = hangs
	end

	-- Whether players walk through something large that looks solid and stays
	-- where it is. Who turned CanQuery off too, as for a pet, meant it.
	local function isSoft(thing, parts, looksSolid: number): boolean
		local over = thing.target.Parent
		if not thing.anchored or not thing.queried or thing.solid or thing.blocked or thing.alive or thing.size:Min(STOPS) ~= STOPS or 2 * looksSolid < #parts or over == nil then
			return false
		end
		for _, part in thing.target:GetDescendants() do
			if part:IsA("BasePart") and part.CanCollide then
				return false
			end
		end
		local alike, name = 0, plainName(thing.target)
		for _, other in over:GetChildren() do
			alike += if plainName(other) == name then 1 else 0
		end
		return alike < ALIKE
	end

	-- The one color of a thing whose parts have nothing else to look at.
	local function plainColor(target, parts, size: Vector3): string?
		local first = parts[1]
		if first == nil or target:IsA("SpawnLocation") or math.max(size.X, size.Y, size.Z) > MADE then
			return nil
		end
		for _, part in parts do
			local textured = part:IsA("MeshPart") and part.TextureID ~= ""
			if textured or part.Color ~= first.Color or part.MaterialVariant ~= "" or not BARE[part.Material.Name] then
				return nil
			end
		end
		for _, class in MARKS do
			if target:FindFirstChildWhichIsA(class, true) then
				return nil
			end
		end
		return `#{string.lower(first.Color:ToHex())}`
	end

	-- `how` it was asked for: "named" itself, "listed" by what holds it, or as
	-- the "whole" whose parts are listed too.
	local function measure(target, spawn, how: string?)
		if look.things[target] then
			return look.things[target]
		end
		local named = how == "named"
		local parts = partsOf(target)
		local box, size = boxOf(target, parts)
		if box == nil then
			return nil
		end
		local thing = { target = target, size = size, meshes = 0, gray = 0, lost = 0, anchored = true, named = named, listed = how == "listed" or how == "whole" }
		local person = target:FindFirstChildWhichIsA("Humanoid", true)
		thing.alive = person ~= nil or target:FindFirstChildWhichIsA("AnimationController", true) ~= nil
		local dark, solid, opaque, looksSolid = 0, false, false, 0
		for _, part in parts do
			local color = part.Color
			local mesh = part:IsA("MeshPart")
			local textured = mesh and (part.TextureID ~= "" or part:FindFirstChildWhichIsA("SurfaceAppearance") ~= nil)
			dark += if math.max(color.R, color.G, color.B) <= 3 / 255 and not textured then 1 else 0
			opaque = opaque or part.Transparency < 0.5
			solid = solid or part.CanCollide and part.Transparency < 0.5
			looksSolid += if part.Transparency < 0.5 and not UNSOLID[part.Material.Name] then 1 else 0
			thing.anchored = thing.anchored and realOf(part).Anchored
			thing.queried = thing.queried or part.CanQuery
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
		thing.flat = named and plainColor(target, parts, size)
		thing.black = #parts >= 3 and dark == #parts and target:FindFirstChildWhichIsA("Clothing", true) == nil
		thing.solid, thing.place = solid, box.Position
		look.things[target] = thing
		if not target:IsDescendantOf(workspace) then
			-- A stored one may get its colors when it is placed.
			thing.gray, thing.flat = 0, nil
			return thing
		end
		local params = OverlapParams.new()
		params:AddToFilter(target)
		local half = size / 2
		-- A character stands on its feet, whatever it holds.
		local bottom = math.huge
		for _, name in if person then { "LeftFoot", "RightFoot", "Left Leg", "Right Leg" } else {} do
			local foot = target:FindFirstChild(name)
			if foot and foot:IsA("BasePart") and foot:FindFirstChildWhichIsA("Bone", true) == nil then
				bottom = math.min(bottom, foot.Position.Y - foot.Size.Y / 2)
			end
		end
		-- The box of a rig of its own kind can reach lower than what is drawn, and
		-- bones move what is drawn out of the box.
		local footed = bottom < math.huge or not (thing.alive and RunService:IsRunning())
		if bottom == math.huge then
			bottom = box.Position.Y - half.Y
		end
		thing.beside = {}
		for _, other in workspace:GetPartBoundsInBox(box, size + Vector3.one * 0.3, params) do
			if other.Transparency >= 0.95 then
				thing.blocked = thing.blocked or other.CanCollide
			elseif not other:IsA("Terrain") then
				table.insert(thing.beside, other)
				if fillsItsBox(other) then
					local place = other.CFrame:ToObjectSpace(box)
					local room = other.Size / 2 - place.Position:Abs() - reachOf(place, size)
					if math.min(room.X, room.Y, room.Z) >= -0.01 then
						thing.inside = other
					end
				end
			end
		end
		pcall(function()
			local function voxel(point)
				local material, filled = workspace.Terrain:ReadVoxels(Region3.new(point, point + Vector3.one * 0.01):ExpandToGrid(4), 4)
				return material[1][1][1], filled[1][1][1]
			end
			local material, filled = voxel(box.Position)
			if half.Y < 8 and filled >= 0.99 and material ~= Enum.Material.Water then
				thing.inside = thing.inside or workspace.Terrain
				local over = box.Position
				while named and filled >= 0.5 and over.Y < box.Position.Y + 400 do
					over += Vector3.yAxis * 4
					_, filled = voxel(over)
				end
				thing.over = over.Y + 4
			end
			thing.held = voxel(box.Position - Vector3.yAxis * half.Y) == Enum.Material.Water or nil
		end)
		if footed and (solid or thing.alive or how and opaque) then
			thing.bottom = bottom
			stand(thing, parts, box, size)
			if person and (person.Sit or person.PlatformStand or person.Health <= 0 or person:GetState() == Enum.HumanoidStateType.Swimming) then
				thing.depth, thing.gap, thing.ground = nil, nil, nil
			end
		end
		thing.soft = how ~= "whole" and isSoft(thing, parts, looksSolid)
		if how == "whole" then
			thing.black, thing.gray, thing.lost, thing.failed, thing.inside = nil, 0, 0, nil, nil
			return thing
		end
		local shown = {}
		thing.faces = {}
		local front, signs = box.LookVector, 0
		for _, gui in target:GetDescendants() do
			if gui:IsA("SurfaceGui") and gui.Enabled then
				local plate = gui.Adornee or gui.Parent
				if plate and plate:IsA("BasePart") and gui:FindFirstChildWhichIsA("GuiObject") then
					signs += 1
					front = if person then front else plate.CFrame:VectorToWorldSpace(Vector3.FromNormalId(gui.Face))
					table.insert(thing.faces, coverOf(plate, gui.Face, gui))
				end
			elseif gui:IsA("Decal") and gui.Transparency < 0.95 and gui.Parent:IsA("Part") and shown[gui.Parent] ~= false then
				-- A crate stands on one of its pictures, and the others show.
				shown[gui.Parent] = coverOf(gui.Parent, gui.Face, gui) or false
			end
		end
		for _, face in shown do
			table.insert(thing.faces, face or nil)
		end
		local isPlayer = person and game:GetService("Players"):GetPlayerFromCharacter(target)
		if spawn and not isPlayer and (person or signs == 1 and #thing.faces == 0 and math.abs(front.Y) < 0.5) then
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

	-- Whether something that stands holds a thing up that has air below it: what
	-- it touches, or what that stands on or touches in turn.
	local function isHeld(thing): boolean
		local queue, seen, index = { thing }, { [thing] = true }, 1
		while thing.held == nil and queue[index] do
			local one = queue[index]
			for _, part in one.holders do
				local other = if isGround(part) then nil else measure(thingOf(part), nil, "listed")
				if other == nil or other.ground == nil or other.held then
					thing.held = true
				elseif other.held == nil and not seen[other] then
					seen[other] = true
					table.insert(queue, other)
				end
			end
			index += 1
		end
		if thing.held == nil then
			for _, one in queue do
				one.held = false
			end
		end
		return thing.held
	end

	-- Measures a thing and tells `say` what is wrong with it.
	local function judge(target, spawn, how: string?, say)
		local thing = measure(target, spawn, how)
		if thing then
			thing.touches = thing.ground ~= nil and thing.gap >= 0.2 and isHeld(thing)
			BridgeLooks.wrongInWorld(thing, say)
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
		local function add(weight, element, text, other)
			table.insert(faults, { element = element, weight = weight, text = text, other = other, group = text })
		end
		for _, target in targets do
			judge(target, spawn, how, function(weight, text, other)
				add(weight, target, text, other)
			end)
			context.jointFaults(target, add)
		end
		table.sort(faults, function(a, b)
			return a.weight > b.weight
		end)
		return context.rules.lines(faults, context.pathOf, MOST_LINES)
	end

	local function holdsThings(target): boolean
		return target:IsA("Folder") or target == workspace or target:IsA("Model") and sizeOf(target).Magnitude > ONE_THING
	end

	local function pathOf(instance): string
		return context.pathOf(realOf(instance))
	end

	local function looksLike(one, other): boolean
		local a, b = one.Color, other.Color
		return one.Material == other.Material
			and one.MaterialVariant == other.MaterialVariant
			and math.abs(one.Transparency - other.Transparency) < 0.05
			and math.abs(a.R - b.R) + math.abs(a.G - b.G) + math.abs(a.B - b.B) < 0.04
	end

	-- The part of two faces in one plane that both cover, in studs along the
	-- block of the first one, and its middle and places near its corners in the
	-- world.
	local function shared(one, other)
		local place = one.part.CFrame:ToObjectSpace(other.part.CFrame)
		for _, axis in { place.XVector, place.YVector } do
			if math.max(math.abs(axis.X), math.abs(axis.Y), math.abs(axis.Z)) < 0.9999 then
				return nil
			end
		end
		local own, reach = one.part.Size / 2, reachOf(place, other.part.Size)
		local low, high = (-own):Max(place.Position - reach), own:Min(place.Position + reach)
		local flat = Vector3.one - one.normal:Abs()
		local size = (high - low) * flat
		local sides = {}
		for _, side in { size.X, size.Y, size.Z } do
			if side >= FLICKER_STUDS then
				table.insert(sides, side)
			end
		end
		if #sides < 2 then
			return nil
		end
		local middle, spots = (low + high) / 2 * flat + one.normal * own, {}
		for _, corner in CORNERS do
			table.insert(spots, one.part.CFrame * (middle + size * 0.4 * corner))
		end
		return sides, spots
	end

	-- Whether something that one does not see through is between two points.
	local function isHidden(from: Vector3, to: Vector3): boolean
		local params = RaycastParams.new()
		params.IgnoreWater = true
		for _ = 1, 10 do
			local hit = workspace:Raycast(from, to - from, params)
			if hit == nil then
				return false
			elseif hit.Instance.Transparency < 0.1 and hit.Instance.LocalTransparencyModifier < 0.5 then
				return true
			end
			params:AddToFilter(hit.Instance)
		end
		return true
	end

	-- Where faces of blocks lie in one plane, look different and show, so that
	-- now one of them is drawn and now the other: both, what they share and
	-- which side of the first it is.
	local function flickering(parts, seconds: number)
		local planes, found, sides = {}, {}, Enum.NormalId:GetEnumItems()
		local deadline = os.clock() + seconds
		for index, part in parts do
			if index % 100 == 0 and os.clock() > deadline then
				break
			elseif not (part:IsA("Part") and part.Shape == Enum.PartType.Block and part.Transparency < 0.95) then
				continue
			end
			local place, half = part.CFrame, part.Size / 2
			for _, side in sides do
				local normal = Vector3.FromNormalId(side)
				local out = place:VectorToWorldSpace(normal)
				local away = out:Dot(place.Position) + normal:Abs():Dot(half)
				-- The odd shift keeps what lies on round numbers off the edge of a cell.
				local key = 0
				for _, number in { out.X * 50, out.Y * 50, out.Z * 50 } do
					key = key * 128 + math.floor(number + 50.637)
				end
				key = key * 2 ^ 22 + math.floor(away * 10 + 0.637) % 2 ^ 22
				local along = if math.abs(out.X) > 0.7 then Vector3.zAxis else Vector3.xAxis
				local reach = reachOf(place, part.Size):Dot(along)
				planes[key] = planes[key] or {}
				table.insert(planes[key], { part = part, normal = normal, side = side, out = out, away = away, low = place.Position:Dot(along) - reach, high = place.Position:Dot(along) + reach })
			end
		end
		for _, faces in planes do
			if #faces < 2 then
				continue
			end
			table.sort(faces, function(a, b)
				return a.low < b.low
			end)
			for index, one in faces do
				if os.clock() > deadline + seconds then
					break
				end
				for number = index + 1, #faces do
					local other = faces[number]
					if other.low >= one.high then
						break
					elseif math.abs(one.away - other.away) > SAME_PLANE or one.out:Dot(other.out) < 0.99999 or looksLike(one.part, other.part) then
						continue
					end
					local both, spots = shared(one, other)
					if both then
						table.insert(found, { one = one.part, other = other.part, side = one.side.Name, otherSide = other.side.Name, sides = both, area = both[1] * both[2], spots = spots, out = one.out })
					end
				end
			end
		end
		return found
	end

	-- Lines for what flickers among `parts` where `counts` says it matters and
	-- one of its places `shows`.
	local function flickerLines(parts, seconds: number, counts, shows)
		local found, seen, names, known = flickering(parts, seconds), {}, {}, {}
		table.sort(found, function(a, b)
			return a.area > b.area
		end)
		for _, place in found do
			-- Two blocks in one place share more than one side.
			local met = known[place.one] or {}
			if met[place.other] or not counts(place) then
				continue
			end
			local open = false
			for _, spot in place.spots do
				local covered = false
				for _, by in workspace:GetPartBoundsInRadius(spot + place.out * 0.05, 0.02) do
					covered = covered or by.Transparency < 0.1
				end
				open = open or not covered and shows(spot + place.out * 0.05, place.out)
			end
			if open then
				known[place.one], known[place.other] = met, known[place.other] or {}
				met[place.other], known[place.other][place.one] = true, true
				table.insert(seen, place)
			end
		end
		local worst = seen[1]
		if worst == nil then
			return {}
		end
		local told = { [worst.one] = true, [worst.other] = true }
		for index = 2, math.min(#seen, MOST_KINDS) do
			local place = seen[index]
			local part = if told[place.one] then place.other else place.one
			if not told[part] then
				told[part] = true
				table.insert(names, pathOf(part))
			end
		end
		local more = if #names > 0 then `; {#seen - 1} more: {table.concat(names, ", ")}{if #seen > MOST_KINDS then ", ..." else ""}` else ""
		return {
			{
				w = 74,
				t = `{pathOf(worst.one)}: its {worst.side} side lies in the same plane as {pathOf(worst.other)} over {rounded(worst.sides[1])} x {rounded(worst.sides[2])} studs and looks different, so both flicker there; move one by 0.05{more}`,
			},
		}
	end

	-- The parts of `things` and those that touch them.
	local function withNeighbors(things)
		local own, all, params = {}, {}, OverlapParams.new()
		params.MaxParts = 200
		for _, thing in things do
			for _, part in partsOf(thing) do
				if own[part] == nil then
					own[part] = true
					table.insert(all, part)
				end
			end
		end
		local known, deadline = table.clone(own), os.clock() + FLICKER_SECONDS
		for index = 1, #all do
			if os.clock() > deadline then
				break
			end
			for _, part in workspace:GetPartBoundsInBox(all[index].CFrame, all[index].Size, params) do
				if not known[part] then
					known[part] = true
					table.insert(all, part)
				end
			end
		end
		return all, own
	end

	local function flickersOf(things)
		local parts, own = withNeighbors(things)
		return flickerLines(parts, FLICKER_SECONDS, function(place)
			if not own[place.one] then
				place.one, place.other, place.side = place.other, place.one, place.otherSide
			end
			return own[place.one]
		end, function(spot, out)
			local across = CFrame.lookAt(Vector3.zero, out)
			for _, way in { out, out + across.XVector, out - across.XVector, out + across.YVector, out - across.YVector } do
				if not isHidden(spot, spot + way.Unit * CAMERA_ROOM) then
					return true
				end
			end
			return false
		end)
	end

	-- What flickers in view, as far as it is large enough to be seen there and
	-- nothing stands before it.
	local function flickersInView(camera)
		local eye, params = camera.CFrame.Position, OverlapParams.new()
		params.MaxParts = 1500
		local parts = {}
		for _, part in workspace:GetPartBoundsInRadius(eye, 80, params) do
			local to = part.Position - eye
			if part.Size:Dot(part.Size) / to:Dot(to) > FLICKER_SEEN then
				table.insert(parts, part)
			end
		end
		return flickerLines(parts, FLICKER_SECONDS / 8, function(place)
			local to = place.spots[1] - eye
			return place.out:Dot(to) < 0 and place.area * -place.out:Dot(to.Unit) / to:Dot(to) > FLICKER_SEEN
		end, function(spot)
			local _, shown = camera:WorldToViewportPoint(spot)
			return shown and not isHidden(eye, spot)
		end)
	end

	-- What is so near to the camera, or to the view lent to it from `place` with
	-- `fov`, that it fills most of the picture.
	function api.inTheWay(camera, place: CFrame?, fov: number?): string?
		local from = place or camera.CFrame
		local eye, counts = from.Position, {}
		local tall = math.tan(math.rad(fov or camera.FieldOfView) / 2)
		local wide = tall * camera.ViewportSize.X / math.max(camera.ViewportSize.Y, 1)
		for _, part in workspace:GetPartBoundsInRadius(eye, 0.05) do
			if part:IsA("Part") and part.Shape == Enum.PartType.Block and part.Transparency < 0.5 and part.LocalTransparencyModifier < 0.5 then
				return `it is inside {context.pathOf(part)}`
			end
		end
		local params = RaycastParams.new()
		params.IgnoreWater = true
		for across = -4, 4, 2 do
			for up = -4, 4, 2 do
				local way = from:VectorToWorldSpace(Vector3.new(wide * across / 5, tall * up / 5, -1))
				local hit = workspace:Raycast(eye, way.Unit * NEAR_WALL, params)
				local part = hit and hit.Instance
				if part and part.Transparency < 0.5 and part.LocalTransparencyModifier < 0.5 then
					counts[part] = (counts[part] or 0) + 1
				end
			end
		end
		for part, count in counts do
			if count >= 15 then
				return `{context.pathOf(part)} is right in front of it and fills {count * 4} % of the picture`
			end
		end
		return nil
	end

	-- The emitters in `emitters` whose particles show as black squares, or fly
	-- through walls.
	local function particles(emitters, seconds: number?)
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
		local deadline = os.clock() + FLOWN_SECONDS
		for index, emitter in emitters do
			if index > MOST_FLOWN or os.clock() > deadline then
				break
			elseif emitter:IsDescendantOf(workspace) then
				context.effects.pass(emitter, function(weight, text, other)
					table.insert(faults, { element = emitter, weight = weight, text = text, other = other, group = "through" })
				end)
			end
		end
		return context.rules.lines(faults, context.pathOf, MOST_LINES)
	end

	local function withParticles(lines, emitters, seconds: number?)
		local more = particles(emitters, seconds)
		return table.move(more, 1, #more, #lines + 1, lines)
	end

	local function emittersIn(things)
		local found = {}
		for _, thing in things do
			for _, effect in context.effects.of(thing) do
				if effect:IsA("ParticleEmitter") then
					table.insert(found, effect)
				end
			end
		end
		return found
	end

	-- What an effect or a material of `target` was meant to show and does not.
	local function unshown(target)
		local faults = {}
		local function sayOf(element)
			return function(weight, text)
				table.insert(faults, { element = element, weight = weight, text = text, group = text })
			end
		end
		local stored = not target:IsDescendantOf(workspace)
		for _, effect in context.effects.of(target) do
			context.effects.wrong(effect, stored, fetchFailure, sayOf(effect))
		end
		for _, surface in target:QueryDescendants("SurfaceAppearance") do
			if not surface.Parent:IsA("MeshPart") then
				sayOf(surface)(68, `draws nothing: only a MeshPart takes a SurfaceAppearance, and its parent is a {surface.Parent.ClassName}`)
			end
		end
		local materials, known = game:GetService("MaterialService"), {}
		for _, part in partsOf(target) do
			local variant = part.MaterialVariant
			if variant ~= "" then
				local key = `{part.Material.Name} {variant}`
				if known[key] == nil then
					known[key] = materials:GetMaterialVariant(part.Material, variant) ~= nil
				end
				if not known[key] then
					sayOf(part)(66, `MaterialVariant {variant} does not show: MaterialService has none of that name for {part.Material.Name}`)
				end
			end
		end
		table.sort(faults, function(a, b)
			return a.weight > b.weight
		end)
		return context.rules.lines(faults, context.pathOf, MOST_LINES)
	end

	-- What `holder` holds, the smallest folders first: the models and parts in
	-- it, without the pieces of its ground, which are counted. A model as wide as
	-- a place is one of them as a whole, and so is what it holds.
	local function thingsIn(holder)
		local groups, ground = {}, 0
		local function walk(parent)
			local group = {}
			for _, child in parent:GetChildren() do
				local model = child:IsA("Model")
				local holds = (model or child:IsA("Folder")) and holdsThings(child)
				if child:IsA("Terrain") then
					continue
				elseif child:IsA("BasePart") and isGround(child) then
					ground += 1
				elseif model or child:IsA("BasePart") then
					table.insert(group, { target = child, how = if holds then "whole" else "listed" })
				end
				if holds then
					walk(child)
				end
			end
			table.insert(groups, group)
		end
		walk(holder)
		if holder:IsA("Model") and holder ~= workspace then
			table.insert(groups, { { target = holder, how = "whole" } })
		end
		table.sort(groups, function(a, b)
			return #a < #b
		end)
		local things = {}
		for _, group in groups do
			table.move(group, 1, #group, #things + 1, things)
		end
		return things, ground
	end

	-- What it is one of: its plain name, or the mesh of what has no name of its
	-- own.
	local function kindOf(target): string?
		local name = plainName(target)
		if name ~= target.ClassName and name ~= "Union" then
			return name
		end
		return if target:IsA("MeshPart") and target.MeshId ~= "" then target.MeshId else nil
	end

	-- The gap that is usual for a thing: what four of five of its kind stay
	-- under, with a word on these. Of what is no one of many, what touches
	-- something is held against all that do, and what does not against the middle
	-- one of those within some AROUND studs.
	local function usualGap(things)
		local kinds, leaning, cells, usual = {}, {}, {}, {}
		local function cellOf(thing, x: number, z: number): string
			return `{thing.place.X // AROUND + x} {thing.place.Z // AROUND + z}`
		end
		local function add(groups, key: string, gap: number)
			groups[key] = groups[key] or {}
			table.insert(groups[key], gap)
		end
		-- What touches something floats as little as what stands, but counts with
		-- the air below it among those that touch something too.
		local function kindKey(thing, leans: boolean): string
			return `{leans} {kindOf(thing.target)}`
		end
		for _, thing in things do
			local gap = if thing.anchored and thing.ground then math.max(thing.gap, 0) else 0
			if kindOf(thing.target) and (thing.ground or thing.held) then
				add(kinds, kindKey(thing, true), gap)
				add(kinds, kindKey(thing, false), if thing.touches then 0 else gap)
			end
			if gap > 0 and thing.touches then
				table.insert(leaning, gap)
			elseif thing.ground and thing.anchored then
				add(cells, cellOf(thing, 0, 0), gap)
			end
		end
		table.sort(leaning)
		for _, gaps in kinds do
			table.sort(gaps)
		end
		return function(thing): (number, string?)
			local own, who = kinds[kindKey(thing, thing.touches)], "of its kind"
			if thing.touches and (own == nil or #own < MANY) then
				own, who = leaning, "that touch something"
			end
			if own and #own >= MANY then
				return own[#own - #own // 5], `{#own} {who}`
			end
			local key = cellOf(thing, 0, 0)
			if usual[key] == nil then
				local gaps = {}
				for x = -1, 1 do
					for z = -1, 1 do
						local near = cells[cellOf(thing, x, z)] or {}
						table.move(near, 1, #near, #gaps + 1, gaps)
					end
				end
				table.sort(gaps)
				usual[key] = if #gaps < MANY then 0 else gaps[math.ceil(#gaps / 2)]
			end
			return usual[key]
		end
	end

	-- Measures what `holder` holds, as much as it can until `deadline`; the next
	-- look at it goes on there. Gives the faults by their weight, the worst first,
	-- the things, how many pieces the ground is made of, and how many things it
	-- did not get to, and where. Of what floats comes first what is `odd` for its
	-- kind, then what else stands out, then what is `alike` its kind or the things
	-- around it.
	local function survey(holder, deadline: number)
		local all, ground = thingsIn(holder)
		local things, faults, floating = {}, {}, {}
		local function add(weight, element, text, other, amount)
			table.insert(faults, { element = element, weight = weight, text = text, other = other, amount = amount or 0 })
		end
		local from, looked = reached[realOf(holder)] or 0, 0
		while looked < #all and os.clock() < deadline do
			local one = all[(from + looked) % #all + 1]
			looked += 1
			table.insert(things, judge(one.target, nil, one.how, function(weight, text, other, amount)
				add(weight, one.target, text, other, amount)
				floating[one.target] = one.how == "whole" and weight == FLOATS or nil
			end))
			if one.how == "listed" then
				-- What does not work once it runs comes after what looks wrong.
				context.jointFaults(realOf(one.target), function(weight, ...)
					add(weight - 50, ...)
				end)
			end
		end
		reached[realOf(holder)] = if looked < #all then (from + looked) % #all else nil

		local kinds, usual = {}, usualGap(things)
		local function compare(fault)
			local gap, others = usual(look.things[fault.element])
			fault.alike = fault.amount <= 2 * gap + 0.2
			fault.odd = others ~= nil and fault.amount > 2 * gap + 1
			if fault.odd then
				fault.text ..= `, while most of the {others} {if gap < 0.2 then "stand" else `are {rounded(gap)} up or less`}`
			end
			return fault.odd
		end
		for _, thing in things do
			local text = `has {rounded(thing.gap or 0)} studs of air above %s and only touches something beside it`
			local fault = { element = thing.target, weight = LEANS, text = text, other = thing.ground, amount = thing.gap }
			if thing.touches and thing.anchored and compare(fault) then
				table.insert(faults, fault)
			end
		end
		for _, fault in faults do
			local over = if fault.weight == FLOATS then fault.element.Parent else nil
			while over and not floating[over] do
				over = over.Parent
			end
			if over then
				continue
			end
			if fault.weight == FLOATS then
				compare(fault)
			end
			kinds[fault.weight] = kinds[fault.weight] or {}
			table.insert(kinds[fault.weight], fault)
		end
		for _, kind in kinds do
			table.sort(kind, function(a, b)
				if a.odd ~= b.odd then
					return a.odd
				elseif a.alike ~= b.alike then
					return b.alike
				end
				return a.amount > b.amount
			end)
		end
		if looked == #all then
			return kinds, things, ground, 0, ""
		end
		local counts, left = {}, {}
		for index = looked, #all - 1 do
			local parent = all[(from + index) % #all + 1].target.Parent
			if counts[parent] == nil then
				table.insert(left, parent)
			end
			counts[parent] = (counts[parent] or 0) + 1
		end
		local places = {}
		for index = 1, math.min(#left, 5) do
			table.insert(places, `{counts[left[index]]} in {pathOf(left[index])}`)
		end
		return kinds, things, ground, #all - looked, `{table.concat(places, ", ")}{if #left > 5 then ", ..." else ""}`
	end

	-- Where what is alike begins in the floating `faults`, how many it is, and
	-- how many of each kind float how far.
	local function alikeIn(faults)
		local first, kinds, order = #faults + 1, {}, {}
		for index = #faults, 1, -1 do
			local fault = faults[index]
			if not fault.alike then
				break
			end
			local name = plainName(fault.element)
			if kinds[name] == nil then
				kinds[name] = { name = name, count = 0, low = fault.amount }
				table.insert(order, kinds[name])
			end
			kinds[name].count += 1
			kinds[name].high, first = fault.amount, index
		end
		table.sort(order, function(a, b)
			return a.count > b.count
		end)
		local told = {}
		for index = 1, math.min(#order, MOST_KINDS) do
			local kind = order[index]
			local low, high = rounded(kind.low), rounded(kind.high)
			table.insert(told, `{kind.count} {kind.name} by {if low == high then low else `{low} to {high}`}`)
		end
		if #order > MOST_KINDS then
			table.insert(told, `{#order - MOST_KINDS} other kinds`)
		end
		return first, #faults - first + 1, `like others of their kind or what is around them: {table.concat(told, ", ")}`
	end

	-- The faults from `first` to `last` by their path in `holder`, with how far
	-- each is off, and how many more there are.
	local function named(holder, faults, first: number, last: number): string
		local told, from = {}, #pathOf(holder) + 2
		for index = first, math.min(last, #faults) do
			local name, amount = string.sub(pathOf(faults[index].element), from), faults[index].amount
			table.insert(told, if amount > 0 then `{name} {rounded(amount)}` else name)
		end
		if last < #faults then
			local next = faults[last + 1].amount
			table.insert(told, `and {#faults - last} more{if next > 0 then ` by {rounded(next)} or less` else ""}`)
		end
		return table.concat(told, ", ")
	end

	-- How the things of a place stand, those too that are not called faults.
	local function standsInside(holder, things, ground: number): string?
		local judged, stands, void, loose, held = 0, 0, 0, {}, {}
		for _, thing in things do
			if thing.gap == nil then
				continue
			end
			judged += 1
			if thing.ground == nil then
				void += 1
			elseif thing.gap < 0.2 then
				stands += 1
			elseif not thing.anchored then
				table.insert(loose, { element = thing.target, amount = thing.gap })
			elseif thing.touches then
				table.insert(held, { element = thing.target, amount = thing.gap })
			end
		end
		for _, up in { loose, held } do
			table.sort(up, function(a, b)
				return a.amount > b.amount
			end)
		end
		local told = { `{stands} of {judged} things stand on or in what is below them` }
		if #held > 0 then
			table.insert(told, `air below, but touching something: {#held} ({named(holder, held, 1, 5)})`)
		end
		if #loose > 0 then
			table.insert(told, `air below, but not anchored: {#loose} ({named(holder, loose, 1, 5)})`)
		end
		if void > 0 then
			table.insert(told, `nothing within 50 studs below: {void}`)
		end
		if ground > 0 then
			table.insert(told, `wide floors and loose wedges taken for the ground: {ground}`)
		end
		return if judged > 0 then table.concat(told, "; ") else nil
	end

	-- A line for each kind of fault: the thing it is worst for, how many more
	-- have it, and the next ones with their numbers. Then how the rest stands.
	local function linesInside(holder)
		local kinds, things, ground, unseen, places = survey(holder, os.clock() + MOST_SECONDS)
		local lines = {}
		for weight, faults in kinds do
			local alike, others, usual = alikeIn(faults)
			local line = { t = `{pathOf(holder)}: {others} things float {usual}`, w = weight }
			if alike > 1 then
				line = context.rules.lines({ faults[1] }, pathOf, 1)[1]
				local apart = table.move(faults, 1, alike - 1, 1, {})
				if #apart > 1 then
					line.t ..= `; {#apart - 1} more: {named(holder, apart, 2, if weight == FLOATS then MOST_APART else MOST_NAMED)}`
				end
				if others > 0 then
					line.t ..= `; {others} further float {usual}`
				end
				if weight == FLOATS and not RunService:IsRunning() then
					line.t ..= `; \`rbx bs "{pathOf(holder)}" --ground --push\` sets down what stands out`
				end
			end
			table.insert(lines, line)
		end
		table.sort(lines, function(a, b)
			return a.w > b.w
		end)
		local rest = standsInside(holder, things, ground)
		if unseen > 0 then
			local later = `{unseen} more were not looked at in {MOST_SECONDS} seconds ({places}); the same look again goes on with them`
			rest = if rest then `{rest}; {later}` else later
		end
		return lines, rest
	end

	-- The instance at `path`, or where that is stored in a place, its copy.
	local function standing(path: string)
		local target, problem = api.find(path, true)
		if target == nil then
			error(problem, 0)
		elseif target == workspace or target:IsDescendantOf(workspace) then
			return target
		end
		local place = target
		while place and place ~= look.place and not api.isPlace(place) do
			place = place.Parent
		end
		if place == nil then
			error(`{context.pathOf(target)} is in no map that has a ground, so there is nothing to stand on`, 0)
		elseif place ~= look.place then
			if look.place then
				error("Things of two stored maps go into two calls", 0)
			end
			look.place = place
			look.copy, look.originals, look.release = context.standIn(place, true)
		end
		for copy, original in look.originals do
			if original == target then
				return copy
			end
		end
		error(`{context.pathOf(target)} cannot be copied`, 0)
	end

	-- What a call to set things down is about: the things at `paths`, and of a
	-- folder or a map those that stand out from the rest. Of what a search `found` only
	-- the outermost, and what something beside it holds stays where it is.
	local function toGround(params)
		local things, left, targets, asked = {}, {}, {}, {}
		local deadline = os.clock() + GROUND_SECONDS
		for _, path in params.paths do
			local target = standing(path)
			if not asked[target] then
				asked[target] = true
				table.insert(targets, target)
			end
		end
		for _, target in targets do
			local over = target.Parent
			while over and params.found and not asked[over] do
				over = over.Parent
			end
			if params.found and over then
				continue
			elseif target:IsA("Folder") or api.isPlace(target) then
				local kinds, _, _, unseen, places = survey(target, deadline)
				if unseen > 0 then
					table.insert(left, `{pathOf(target)}: nothing was set down, {unseen} of its things were not looked at in {GROUND_SECONDS} seconds ({places}); name folders or things in it`)
					continue
				end
				local faults = kinds[FLOATS] or {}
				local alike, others, usual = alikeIn(faults)
				for index = 1, alike - 1 do
					table.insert(things, look.things[faults[index].element])
				end
				if others > 0 then
					table.insert(left, `{pathOf(target)}: {others} further things float {usual}; \`--where 'NAME'\` sets a kind down too`)
				end
				if kinds[LEANS] then
					table.insert(left, `{pathOf(target)}: up, but touching something beside it, so set down only by name: {named(target, kinds[LEANS], 1, MOST_NAMED)}`)
				end
				continue
			end
			local thing = measure(target, nil, "named")
			local why = if thing == nil then "it has no visible parts"
				elseif thing.ground == nil then "nothing is within 50 studs below it"
				elseif params.found and thing.gap >= 0.2 and isHeld(thing) then `{rounded(thing.gap)} studs up, but touches something beside it`
				elseif params.found and thing.gap >= 0.2 and not thing.anchored then `{rounded(thing.gap)} studs up, but not anchored`
				else nil
			if why then
				table.insert(left, `{pathOf(target)}: {why}`)
			else
				table.insert(things, thing)
			end
		end
		return things, left
	end

	-- How far each thing goes down, or up out of the ground, to stand on what is
	-- below it. What stands on one of them goes along.
	local function groundMoves(params)
		local things, left = toGround(params)
		local known, index = {}, 1
		for _, thing in things do
			known[thing.target] = true
		end
		while things[index] do
			for _, part in things[index].beside do
				local target = if isGround(part) then nil else thingOf(part)
				local thing = if target and not known[target] then measure(target, nil, "listed") else nil
				local under = thing and thing.ground
				if under and thing.gap < 0.2 and (under == things[index].target or under:IsDescendantOf(things[index].target)) then
					known[target] = true
					table.insert(things, thing)
				end
			end
			index += 1
		end
		table.sort(things, function(a, b)
			return a.bottom < b.bottom
		end)
		local moves, went, stands = {}, {}, 0
		for _, thing in things do
			local under = thing.ground
			while under and went[under] == nil do
				under = under.Parent
			end
			local by = (if thing.gap >= 0.2 or thing.over or isBuried(thing) then -thing.gap else 0) + (went[under] or 0)
			went[thing.target] = by
			if math.abs(by) < 0.01 then
				stands += 1
				continue
			end
			local target = realOf(thing.target)
			local parts = {}
			for _, part in { target, table.unpack(target:GetDescendants()) } do
				if part:IsA("BasePart") then
					table.insert(parts, { part.Position.X, part.Position.Y, part.Position.Z })
				end
			end
			table.insert(moves, { p = context.pathOf(target), by = by, parts = parts, on = pathOf(thing.ground) })
		end
		return { ok = true, moves = moves, stands = stands, left = left }
	end

	function api.ground(params)
		begin()
		local ok, result = pcall(groundMoves, params)
		if look.release then
			look.release()
		end
		begin()
		return if ok then result else { ok = false, error = tostring(result) }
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
	-- game. Faces in one plane are judged with the shape where it is `shaped`.
	function api.world(target, shaped: boolean?)
		begin()
		if target then
			local holds, lines, rest = holdsThings(target), nil, nil
			if holds then
				local copy, originals = context.standIn(target)
				look.originals = originals
				lines, rest = linesInside(copy or target)
			else
				lines = linesFor({ target }, onlySpawn(), "named")
			end
			table.move(unshown(target), 1, MOST_LINES, #lines + 1, lines)
			if target:IsDescendantOf(workspace) and not shaped then
				table.move(flickersOf({ target }), 1, 1, #lines + 1, lines)
			end
			if not holds or target:FindFirstChildOfClass("Humanoid") or target:FindFirstChildOfClass("AnimationController") then
				table.move(context.rigFaults(target), 1, MOST_LINES, #lines + 1, lines)
			end
			return withParticles(lines, emittersIn({ target }), 1), rest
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
			local lines = linesFor(near, nil)
			local follows, astray = context.followed(workspace.CurrentCamera)
			if astray then
				table.insert(lines, { t = `the camera follows {follows}`, w = 88 })
			end
			table.move(flickersInView(workspace.CurrentCamera), 1, 1, #lines + 1, lines)
			return withParticles(lines, emitters)
		end
		local things = if changes and changes.count > 0 then changedThings() else {}
		api.watch()
		local lines = linesFor(things, onlySpawn())
		table.move(flickersOf(things), 1, 1, #lines + 1, lines)
		return withParticles(lines, emittersIn(things), 1)
	end

	-- What near the camera of a client looks solid and lets players through: the
	-- middle of each part and its path.
	local function softNear()
		local params, soft = OverlapParams.new(), {}
		params.MaxParts = MOST_WALKED
		for _, part in workspace:GetPartBoundsInRadius(workspace.CurrentCamera.CFrame.Position, WALKED, params) do
			if not part.CanCollide and part.Anchored and part.Transparency < 0.5 and #soft < MOST_SOFT then
				local at, size, wide = part.Position, part.Size, STOPS.X
				if (if size.X < wide then 1 else 0) + (if size.Y < wide then 1 else 0) + (if size.Z < wide then 1 else 0) < 2 then
					table.insert(soft, { at.X, at.Y, at.Z, context.pathOf(part) })
				end
			end
		end
		return if #soft > 0 then soft else nil
	end

	-- Which of the parts that a client named are solid here.
	local function solidOf(soft)
		local solid = {}
		for index, one in soft do
			local at = Vector3.new(one[1], one[2], one[3])
			for _, part in workspace:GetPartBoundsInRadius(at, 0.05) do
				if part.CanCollide and (part.Position - at).Magnitude < 0.05 then
					table.insert(solid, index)
					break
				end
			end
		end
		return solid
	end

	-- What of the light changed last, each with the two last moments.
	local fades = {}
	function api.watchLight()
		local Lighting = game:GetService("Lighting")
		local hour, hourAt = Lighting.ClockTime, time()
		local function note(name)
			local fade, now = fades[name], time()
			fades[name] = { at = now, before = if fade then fade.at else 0 }
		end
		Lighting.Changed:Connect(function(property)
			if LIGHT[property] then
				note(property)
			elseif property == "ClockTime" then
				local now = time()
				if math.abs(Lighting.ClockTime - hour) > HOURS_A_SECOND * math.max(now - hourAt, 0.001) then
					note(property)
				end
				hour, hourAt = Lighting.ClockTime, now
			end
		end)
		local function follow(effect)
			effect.Changed:Connect(function(property)
				note(`{effect.Name}.{property}`)
			end)
		end
		Lighting.ChildAdded:Connect(follow)
		for _, effect in Lighting:GetChildren() do
			follow(effect)
		end
	end

	-- What makes a picture of a running game show something else than it seems.
	local function sayView(lines)
		local names, now = {}, time()
		for name, fade in fades do
			if now - fade.at < 0.15 and fade.at - fade.before < 0.2 then
				table.insert(names, name)
			end
		end
		if #names > 0 then
			table.sort(names)
			table.insert(lines, { w = 87, t = `the light: {table.concat(names, ", ")} still changing, so take the picture again once it has settled` })
		end
		local way = api.inTheWay(workspace.CurrentCamera)
		if way then
			table.insert(lines, { w = 89, t = `the camera: {way}` })
		end
	end

	-- Both halves for a picture that was just taken, with the size of the screen
	-- in the units a click takes, or which of the `soft` parts of a client the
	-- server has solid. A fault in the looking never fails a picture.
	function api.looks(params)
		if params.soft then
			return { ok = true, solid = solidOf(params.soft) }
		elseif params.shape then
			return context.shapes(params)
		end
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
			local ok, lines, rest = pcall(function()
				return api.world(if params.target then assert(api.find(params.target)) else nil, params.shaped)
			end)
			begin()
			if ok then
				if params.target == nil and RunService:IsRunning() and RunService:IsClient() then
					sayView(lines)
					result.soft = softNear()
				end
				result.world, result.looked = lines, rest
			else
				result.problem = tostring(lines)
			end
		end
		return result
	end

	-- A path in Workspace or in another service, or where it is not `whole` the
	-- nearest of several at that path or the only instance of that name anywhere
	-- in Workspace. A part named like the model it is in is not another one.
	function api.find(path: string, whole: boolean?)
		local first = string.match(path, "^[^%.]+") or path
		local stored = (whole or workspace:FindFirstChild(first) == nil) and game:FindFirstChild(first) ~= nil
		local target, problem, several = context.resolve(if stored then `game.{path}` else path)
		if target and not (whole and several) then
			return target, nil
		end
		if stored or whole or several then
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
