-- Copies everything a player has on the screen as text (take) and draws it again on another screen of the same size (draw).
-- Needed where a test client has a window of its own that must not be photographed.
local HttpService = game:GetService("HttpService")
local COMMON = { "Visible", "Active", "AnchorPoint", "AutomaticSize", "BackgroundColor3", "BackgroundTransparency", "BorderColor3", "BorderSizePixel", "ClipsDescendants", "LayoutOrder", "Position", "Rotation", "Size", "SizeConstraint", "ZIndex" }
local TEXT = { "Text", "TextColor3", "TextSize", "TextScaled", "TextWrapped", "TextTransparency", "TextStrokeColor3", "TextStrokeTransparency", "TextTruncate", "TextXAlignment", "TextYAlignment", "FontFace", "RichText", "LineHeight", "MaxVisibleGraphemes" }
local IMAGE = { "Image", "ImageColor3", "ImageTransparency", "ScaleType", "SliceCenter", "SliceScale", "ImageRectOffset", "ImageRectSize" }
local LAYOUT = { "Padding", "FillDirection", "HorizontalAlignment", "VerticalAlignment", "SortOrder", "Wraps", "HorizontalFlex", "VerticalFlex", "ItemLineAlignment" }
local OWN = {
	Frame = {}, CanvasGroup = { "GroupColor3", "GroupTransparency" }, TextLabel = TEXT, TextBox = TEXT, TextButton = TEXT, ImageLabel = IMAGE, ImageButton = IMAGE,
	ScrollingFrame = { "CanvasSize", "CanvasPosition", "AutomaticCanvasSize", "ScrollBarThickness", "ScrollBarImageColor3", "ScrollBarImageTransparency", "ScrollingDirection", "VerticalScrollBarInset", "HorizontalScrollBarInset" },
	ViewportFrame = { "Ambient", "LightColor", "LightDirection", "ImageColor3", "ImageTransparency" },
	UICorner = { "CornerRadius" }, UIStroke = { "Color", "Thickness", "Transparency", "ApplyStrokeMode", "LineJoinMode", "Enabled" }, UIGradient = { "Color", "Transparency", "Rotation", "Offset", "Enabled" },
	UIListLayout = LAYOUT, UIGridLayout = { "CellPadding", "CellSize", "FillDirection", "FillDirectionMaxCells", "HorizontalAlignment", "VerticalAlignment", "SortOrder", "StartCorner" },
	UIPadding = { "PaddingLeft", "PaddingRight", "PaddingTop", "PaddingBottom" }, UIScale = { "Scale" }, UIAspectRatioConstraint = { "AspectRatio", "AspectType", "DominantAxis" },
	UISizeConstraint = { "MinSize", "MaxSize" }, UITextSizeConstraint = { "MinTextSize", "MaxTextSize" }, UIFlexItem = { "FlexMode", "GrowRatio", "ShrinkRatio", "ItemLineAlignment" },
	ScreenGui = { "DisplayOrder", "IgnoreGuiInset", "ScreenInsets", "ZIndexBehavior" }, BillboardGui = { "Size", "SizeOffset", "StudsOffset", "StudsOffsetWorldSpace", "ExtentsOffset", "AlwaysOnTop", "LightInfluence", "MaxDistance", "ZIndexBehavior", "ClipsDescendants" },
	Part = { "Size", "CFrame", "Color", "Material", "Transparency", "Shape" }, WedgePart = { "Size", "CFrame", "Color", "Material", "Transparency" }, Model = {}, WorldModel = {}, Folder = {}, Camera = { "CFrame", "FieldOfView" }, SpecialMesh = { "MeshType", "Scale", "Offset" },
}
local function pack(v)
	local t = typeof(v)
	if t == "number" then return if v == math.huge then { "inf" } else math.round(v * 1e4) / 1e4
	elseif t == "string" or t == "boolean" then return v
	elseif t == "EnumItem" then return { "enum", tostring(v.EnumType), v.Name }
	elseif t == "UDim2" then return { "udim2", v.X.Scale, v.X.Offset, v.Y.Scale, v.Y.Offset }
	elseif t == "UDim" then return { "udim", v.Scale, v.Offset }
	elseif t == "Vector2" then return { "v2", if v.X == math.huge then 1e9 else v.X, if v.Y == math.huge then 1e9 else v.Y }
	elseif t == "Vector3" then return { "v3", v.X, v.Y, v.Z }
	elseif t == "Color3" then return { "color", v:ToHex() }
	elseif t == "CFrame" then return { "cf", v:GetComponents() }
	elseif t == "Rect" then return { "rect", v.Min.X, v.Min.Y, v.Max.X, v.Max.Y }
	elseif t == "Font" then return { "font", v.Family, v.Weight.Name, v.Style.Name }
	elseif t == "ColorSequence" then local o = { "colors" } for _, k in v.Keypoints do table.insert(o, { k.Time, k.Value:ToHex() }) end return o
	elseif t == "NumberSequence" then local o = { "numbers" } for _, k in v.Keypoints do table.insert(o, { k.Time, k.Value }) end return o end
	return nil
end
local function unpackValue(v)
	if type(v) ~= "table" then return v end
	local t = v[1]
	if t == "inf" then return math.huge
	elseif t == "enum" then return (Enum :: any)[(v[2]:gsub("^Enum%.", ""))][v[3]]
	elseif t == "udim2" then return UDim2.new(v[2], v[3], v[4], v[5])
	elseif t == "udim" then return UDim.new(v[2], v[3])
	elseif t == "v2" then return Vector2.new(v[2], v[3])
	elseif t == "v3" then return Vector3.new(v[2], v[3], v[4])
	elseif t == "color" then return Color3.fromHex(v[2])
	elseif t == "cf" then return CFrame.new(table.unpack(v, 2))
	elseif t == "rect" then return Rect.new(v[2], v[3], v[4], v[5])
	elseif t == "font" then return Font.new(v[2], (Enum.FontWeight :: any)[v[3]], (Enum.FontStyle :: any)[v[4]])
	elseif t == "colors" then local o = {} for i = 2, #v do table.insert(o, ColorSequenceKeypoint.new(v[i][1], Color3.fromHex(v[i][2]))) end return ColorSequence.new(o)
	elseif t == "numbers" then local o = {} for i = 2, #v do table.insert(o, NumberSequenceKeypoint.new(v[i][1], v[i][2])) end return NumberSequence.new(o) end
	return nil
end
local blank, unknown = {}, {}
local function copyOf(d)
	local own = OWN[d.ClassName]
	if not own then if not d:IsA("LuaSourceContainer") then unknown[d.ClassName] = true end return nil end
	if d:IsA("GuiObject") and not d.Visible then return nil end
	blank[d.ClassName] = blank[d.ClassName] or Instance.new(d.ClassName)
	local out = { c = d.ClassName, p = {}, k = {} }
	for _, list in { own, if d:IsA("GuiObject") then COMMON else {} } do
		for _, name in list do
			local ok, v = pcall(function() return (d :: any)[name] end)
			if ok and v ~= nil and v ~= (blank[d.ClassName] :: any)[name] then out.p[name] = pack(v) end
		end
	end
	if d:IsA("ViewportFrame") and d.CurrentCamera then out.camera = { pack(d.CurrentCamera.CFrame), d.CurrentCamera.FieldOfView } end
	for _, child in d:GetChildren() do local k = copyOf(child) if k then table.insert(out.k, k) end end
	return out
end
local function make(row, parent)
	local d = Instance.new(row.c)
	for name, v in row.p do local ok, problem = pcall(function() (d :: any)[name] = unpackValue(v) end) if not ok then warn("screen", row.c, name, problem) end end
	for _, k in row.k do make(k, d) end
	if row.camera then
		local camera = Instance.new("Camera")
		camera.CFrame, camera.FieldOfView = unpackValue(row.camera[1]), row.camera[2]
		camera.Parent = d
		d.CurrentCamera = camera
	end
	d.Parent = parent
	return d
end
local player = game:GetService("Players").LocalPlayer
local gui = player:WaitForChild("PlayerGui")
local function take(name)
	local out = { guis = {}, unknown = {} }
	local function add(g)
		if g.Name == "TouchGui" or not g.Enabled then return end
		local row = copyOf(g)
		if not row then return end
		local on = g:IsA("BillboardGui") and (g.Adornee or g.Parent)
		if on then
			local character = on:FindFirstAncestorOfClass("Model") or on
			row.on = if character:IsA("Model") and character:FindFirstChildOfClass("Humanoid") then { "body", on.Name, character.Name == player.Name } else { "at", pack(if on:IsA("Attachment") then on.WorldPosition elseif on:IsA("BasePart") then on.Position else on:GetPivot().Position) }
		end
		table.insert(out.guis, row)
	end
	for _, g in gui:GetChildren() do if g:IsA("ScreenGui") or g:IsA("BillboardGui") then add(g) end end
	for _, g in workspace:GetDescendants() do if g:IsA("BillboardGui") then add(g) end end
	for class in unknown do table.insert(out.unknown, class) end
	local held = gui:FindFirstChild("QualityScreen " .. name) or Instance.new("StringValue")
	held.Name = "QualityScreen " .. name
	held.Value = HttpService:JSONEncode(out)
	held.Parent = gui
	return #held.Value
end
local function draw(text)
	for _, g in gui:GetChildren() do if g:IsA("LayerCollector") then if g:GetAttribute("QualityDrawn") then g:Destroy() else g.Enabled = false end end end
	for _, g in workspace:GetDescendants() do if g:IsA("BillboardGui") then g.Enabled = false end end
	for _, row in HttpService:JSONDecode(text).guis do
		local d = make(row, nil)
		d:SetAttribute("QualityDrawn", true)
		if d:IsA("ScreenGui") then d.ResetOnSpawn = false end
		if row.on then
			if row.on[1] == "at" then
				local p = Instance.new("Attachment")
				p.WorldPosition = unpackValue(row.on[2])
				p.Parent = workspace.Terrain
				d.Adornee = p
			else
				d.Adornee = player.Character:FindFirstChild(row.on[2]) or player.Character.HumanoidRootPart
			end
		end
		d.Parent = gui
	end
	return true
end
