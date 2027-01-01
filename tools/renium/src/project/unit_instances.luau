-- The instances of a test without Studio: those of the project's files and
-- those a test makes, with their events, tags, attributes and casts. `kit` has
-- the tools of unit_tests.luau, `host` is Renium's side.
local kit = ...
local host, needsStudio, enumOf, makers, library = kit.host, kit.needsStudio, kit.enumOf, kit.makers, kit.library
local typeof, type, rawType = kit.typeof, kit.type, kit.rawType

-- What an instance holds stands in its table under this key.
local HELD = {}
local instanceMeta = { __type = "Instance" }
-- By class: the functions, what reads and sets values that follow from others,
-- and what runs after a value changed.
local methods, getters, setters, after = {}, {}, {}, {}
local function of(kinds, class)
	kinds[class] = kinds[class] or {}
	return kinds[class]
end
local Object, Base = of(methods, "Object"), of(methods, "Instance")

local nodes = {}
local made = setmetatable({}, { __mode = "v" })
local lastMade = 0
-- Which events anybody ever asked for, so that nothing gathers what nobody hears.
local heard = {}

local function half(number)
	return vector.create(number, 0, 0).x
end

-- Classes --------------------------------------------------------------------

local classes = {}
local function classOf(name)
	local class = classes[name]
	if class == nil then
		local bases = host.bases(name)
		class = { name = name, bases = bases, isA = {}, members = {}, defaults = {} }
		for _, base in bases do
			class.isA[base] = true
		end
		classes[name] = class
	end
	return class
end
local function memberOf(class, key)
	local member = class.members[key]
	if member ~= nil then
		return member
	end
	member = false
	if key == "Attributes" or key == "Tags" then
		class.members[key] = member
		return member
	end
	local kind, name, type, enum, access, twin = host.member(class.name, key)
	if kind == "property" and name ~= key then
		member = table.clone(memberOf(class, name))
	else
		for _, base in class.bases do
			if methods[base] and methods[base][key] then
				member = { method = methods[base][key] }
				break
			end
		end
		if member == false and kind then
			-- A method that nothing here does has no function.
			member = { [if kind == "method" then "unmade" else kind] = true, name = key, type = type, enum = enum, access = access, twin = twin }
			if kind == "closed" then
				function member.closed()
					error(`The current thread cannot call '{key}' (lacking capability {access})`, 2)
				end
			end
		end
		for index = #class.bases, 1, -1 do
			local base = class.bases[index]
			local get, set, changed = getters[base] and getters[base][key], setters[base] and setters[base][key], after[base] and after[base][key]
			if get or set or changed then
				member = member or { property = true, name = key, access = if set then "rw" else "r" }
				member.get, member.set, member.after = get or member.get, set or member.set, changed or member.after
			end
		end
	end
	class.members[key] = member
	return member
end

local function stateOf(id)
	local name, class, parent = host.describe(id)
	return { id = id, row = id, name = name, class = classOf(class), above = parent, values = {} }
end
local function nodeOf(id)
	if id == nil then
		return nil
	end
	local node = nodes[id] or made[id]
	if node == nil then
		node = setmetatable({ [HELD] = stateOf(id) }, instanceMeta)
		nodes[id] = node
	end
	return node
end
kit.nodeOf = nodeOf
makers.Instance = nodeOf
local function parentOf(state)
	local above = state.above
	if rawType(above) == "number" then
		above = nodeOf(above)
		state.above = above
	end
	return above
end
local function childrenOf(state)
	local children = state.children
	if children == nil then
		children = {}
		state.children = children
		if state.row and not state.isMade then
			for index, id in host.children(state.row) do
				children[index] = nodeOf(id)
			end
		end
	end
	return children
end
local function childNamed(node, name)
	local state = node[HELD]
	if state.children == nil and state.row and not state.isMade then
		return nodeOf(host.child(state.row, name))
	end
	for _, child in childrenOf(state) do
		if child[HELD].name == name then
			return child
		end
	end
	return nil
end
local function pathOf(node)
	local state = node[HELD]
	local parent = parentOf(state)
	return if parent == nil or parent == game then state.name else `{pathOf(parent)}.{state.name}`
end
local function isIn(node, above)
	local at = node
	while at do
		if at == above then
			return true
		end
		at = parentOf(at[HELD])
	end
	return false
end
local function isA(node, class)
	return node[HELD].class.isA[class] == true
end
local function gather(node, found)
	for _, child in childrenOf(node[HELD]) do
		table.insert(found, child)
		gather(child, found)
	end
	return found
end

-- Events ---------------------------------------------------------------------

local connectionMeta = { __type = "RBXScriptConnection" }
connectionMeta.__index = {
	Disconnect = function(connection)
		connection.Connected = false
		connection.isDropped = true
		local list = connection.of.list
		local at = table.find(list, connection)
		if at then
			table.remove(list, at)
			if connection.of.onLeft then
				connection.of.onLeft()
			end
		end
	end,
}
connectionMeta.__index.disconnect = connectionMeta.__index.Disconnect
function connectionMeta.__tostring()
	return "Connection"
end

local signalMethods = {}
local signalMeta = { __type = "RBXScriptSignal", __index = signalMethods }
function signalMeta.__tostring(signal)
	return `Signal {signal.name}`
end
local function newSignal(name)
	return setmetatable({ name = name, list = {} }, signalMeta)
end
kit.newSignal = newSignal
local function connect(signal, run, isOnce)
	local connection = setmetatable({ Connected = true, of = signal, run = run, isOnce = isOnce }, connectionMeta)
	table.insert(signal.list, connection)
	if signal.onJoined then
		signal.onJoined()
	end
	return connection
end
function signalMethods.Connect(signal, run)
	if rawType(run) ~= "function" then
		warn("Attempt to connect failed: Passed value is not a function")
		run = function() end
	end
	return connect(signal, run)
end
signalMethods.connect = signalMethods.Connect
signalMethods.ConnectParallel = signalMethods.Connect
function signalMethods.Once(signal, run)
	return connect(signal, run, true)
end
function signalMethods.Wait(signal)
	connect(signal, coroutine.running(), true)
	return coroutine.yield()
end
signalMethods.wait = signalMethods.Wait

local isDeferred
local function hear(connection, ...)
	if connection.isDropped then
		return
	end
	if connection.isOnce then
		connection.isDropped = true
	end
	task.spawn(connection.run, ...)
end
local carry
-- The last one connected hears of it first, as in Studio.
local function deliver(signal, copies, ...)
	local list = signal.list
	if #list == 0 then
		return
	elseif isDeferred == nil then
		local behavior = kit.get(workspace, "SignalBehavior").Name
		isDeferred = behavior ~= "Immediate" and behavior ~= "Default"
	end
	local heardBy = table.clone(list)
	for index = #heardBy, 1, -1 do
		local connection = heardBy[index]
		if connection.isOnce then
			local at = table.find(list, connection)
			if at then
				table.remove(list, at)
				connection.Connected = false
				if signal.onLeft then
					signal.onLeft()
				end
			end
		end
		if copies and isDeferred then
			kit.deferEvent(signal.name, hear, connection, carry(copies == "remote", ...))
		elseif copies then
			hear(connection, carry(copies == "remote", ...))
		elseif isDeferred and not signal.isDirect then
			kit.deferEvent(signal.name, hear, connection, ...)
		else
			hear(connection, ...)
		end
	end
end
local function fire(signal, ...)
	deliver(signal, nil, ...)
end
kit.fire = fire

local function signalOf(state, name)
	local signals = state.signals
	if signals == nil then
		signals = {}
		state.signals = signals
	end
	if signals[name] == nil then
		signals[name] = newSignal(string.match(name, "^[^ ]+"))
		heard[name] = true
	end
	return signals[name]
end
local function tell(state, name, ...)
	local signal = state.signals and state.signals[name]
	if signal then
		fire(signal, ...)
	end
end
local function tellChanged(state, ...)
	if state.signals == nil then
		return
	end
	local isValue = state.class.isA.ValueBase
	for index = 1, select("#", ...) do
		local name = select(index, ...)
		if not isValue then
			tell(state, "Changed", name)
		elseif name == "Value" then
			tell(state, "Changed", state.values.Value)
		end
		tell(state, `of {name}`)
	end
end
-- What a table is on the other side of a BindableEvent or a remote: a copy
-- that is a list or has names, not both.
local function carried(value, isRemote, held)
	if rawType(value) == "function" and isRemote then
		return nil
	elseif rawType(value) ~= "table" or typeof(value) ~= "table" then
		return value
	end
	held = held or {}
	if held[value] then
		error("tables cannot be cyclic", 0)
	end
	held[value] = true
	local copy = {}
	if value[1] ~= nil then
		for index, item in ipairs(value) do
			copy[index] = carried(item, isRemote, held)
		end
	else
		for key, item in value do
			copy[if rawType(key) == "string" then key else tostring(key)] = carried(item, isRemote, held)
		end
	end
	held[value] = nil
	return copy
end
function carry(isRemote, ...)
	local given = table.pack(...)
	for index = 1, given.n do
		given[index] = carried(given[index], isRemote)
	end
	return table.unpack(given, 1, given.n)
end
-- Fires an event whose hearers each get tables of their own.
local function fireCopies(signal, isRemote, ...)
	carry(isRemote, ...)
	deliver(signal, if isRemote then "remote" else "script", ...)
end

-- Values ---------------------------------------------------------------------

local function valueOf(kind, ...)
	if kind == nil or kind == "value" then
		return ...
	end
	return makers[kind](...)
end
-- What a new instance has where no file holds the property.
local STARTS = {
	Instance = "Sandboxed=false",
	Animator = "EvaluationThrottled=false RootMotion=0,0,0 RootMotionWeight=0",
	BasePart = "AssemblyAngularVelocity=0,0,0 AssemblyLinearVelocity=0,0,0 LocalTransparencyModifier=0 ReceiveAge=0",
	Beam = "LocalTransparencyModifier=0",
	Bone = "Transform=0,0,0",
	ContentProvider = "BaseUrl=https://www.roblox.com/ RequestQueueSize=0",
	DataModel = "CreatorType=User Genre=All MatchmakingType=Default ServerRegion=",
	DataStoreGetOptions = "UseCache=true",
	DataStoreOptions = "AllScopes=false",
	Decal = "LocalTransparencyModifier=0",
	Explosion = "LocalTransparencyModifier=0",
	Fire = "LocalTransparencyModifier=0",
	GuiBase2d = "AutoLocalize=true SelectionBehaviorDown=Escape SelectionBehaviorLeft=Escape SelectionBehaviorRight=Escape SelectionBehaviorUp=Escape SelectionGroup=false",
	GuiObject = "GuiState=Idle",
	Humanoid = "CameraOffset=0,0,0 FloorMaterial=Air Jump=false MoveDirection=0,0,0 PlatformStand=false Sit=false TargetPoint=0,0,0 UsesAvatarCollider=false WalkToPoint=0,0,0",
	HumanoidDescription = "BackAccessory= FaceAccessory= FrontAccessory= HairAccessory= HatAccessory= Head=0 HeadColor=0,0,0 LeftArm=0 LeftArmColor=0,0,0 LeftLeg=0 LeftLegColor=0,0,0 NeckAccessory= RightArm=0 RightArmColor=0,0,0 RightLeg=0 RightLegColor=0,0,0 ShouldersAccessory= Torso=0 TorsoColor=0,0,0 WaistAccessory=",
	LayerCollector = "Enabled=true ResetOnSpawn=true ZIndexBehavior=Global",
	LocalizationService = "RobloxLocaleId=en-us SystemLocaleId=en-us",
	Motor6D = "Transform=0,0,0",
	ParticleEmitter = "DetailEnabled=false LocalTransparencyModifier=0 WarpEnabled=false",
	Player = "CanLoadCharacterAppearance=true FollowUserId=0 GameplayPaused=false HasRobloxSubscription=false HasVerifiedBadge=false LocaleId=en-us MembershipType=None Neutral=true PartyId= TeamColor=White",
	PlayerGui = "CurrentScreenOrientation=LandscapeLeft ScreenOrientation=LandscapeSensor",
	Players = "BubbleChat=false ClassicChat=true",
	ProximityPrompt = "CollisionGroup=Default",
	Smoke = "LocalTransparencyModifier=0",
	Sparkles = "LocalTransparencyModifier=0",
	Stats = "MemoryTrackingEnabled=true DataReceiveKbps=0 DataSendKbps=0 HeartbeatTime=0 HeartbeatTimeMs=0 PhysicsReceiveKbps=0 PhysicsSendKbps=0 PhysicsStepTime=0 PhysicsStepTimeMs=0",
	TeleportOptions = "ForcePublicServer=false",
	TextBox = "CursorPosition=1 SelectionStart=-1",
	TextChatMessageProperties = "PrefixText= Text= Translation=",
	Trail = "LocalTransparencyModifier=0",
	Sound = "PlaybackLoudness=0",
	UserInputService = "AccelerometerEnabled=false GamepadEnabled=false GyroscopeEnabled=false KeyboardEnabled=true MouseBehavior=Default MouseDeltaSensitivity=1 MouseEnabled=true MouseIcon= MouseIconContent= MouseIconEnabled=true OnScreenKeyboardPosition=0,0 OnScreenKeyboardSize=0,0 OnScreenKeyboardVisible=false PreferredInput=KeyboardAndMouse TouchEnabled=false VREnabled=false",
	UserGameSettings = "ComputerCameraMovementMode=Default ComputerMovementMode=Default ControlMode=Classic GamepadCameraSensitivity=1 MouseSensitivity=1 RotationType=MovementRelative SavedQualityLevel=Automatic TouchCameraMovementMode=Default TouchMovementMode=Default VRSmoothRotationEnabled=false VignetteEnabled=true",
	VRService = "GuiInputUserCFrame=Head ThirdPersonFollowCamEnabled=true VREnabled=false",
	Workspace = "InsertPoint=0,0,0",
	GuiService = "AutoSelectGuiEnabled=true TouchControlsEnabled=true CoreGuiNavigationEnabled=true GuiNavigationEnabled=true MenuIsOpen=false PreferredTextSize=Medium PreferredTransparency=1 ReducedMotionEnabled=false",
	TriangleMeshPart = "CollisionFidelity=Box",
	UICorner = "CornerRadius=0,8",
	WeldConstraint = "Enabled=true",
}
local STARTED = {
	Bool = function(text)
		return text == "true"
	end,
	String = function(text)
		return text
	end,
	BrickColor = function(text)
		return BrickColor.new(text)
	end,
	Content = function(text)
		return Content.fromUri(text)
	end,
	Vector2 = function(_, x, y)
		return Vector2.new(x, y)
	end,
	Vector3 = function(_, x, y, z)
		return Vector3.new(x, y, z)
	end,
	CFrame = function(_, x, y, z)
		return CFrame.new(x, y, z)
	end,
	Color3 = function(_, r, g, b)
		return Color3.new(r, g, b)
	end,
	UDim = function(_, scale, offset)
		return UDim.new(scale, offset)
	end,
	Enum = function(text, _, _, _, member)
		return enumOf(member.enum)[text]
	end,
}
local function started(class, member)
	for _, base in class.bases do
		local text = STARTS[base] and string.match(` {STARTS[base]} `, ` {member.name}=(%S*) `)
		if text then
			local x, y, z = string.match(text, "^([^,]*),?([^,]*),?(.*)$")
			local make = STARTED[member.type]
			return if make then make(text, tonumber(x), tonumber(y), tonumber(z), member) else tonumber(text)
		end
	end
	return nil
end
-- Some properties are one value by two names, such as Texture and
-- TextureContent, or Font and FontFace.
local function asKept(member, value)
	local given = typeof(value)
	if given == "Content" and member.type ~= "Content" then
		local uri = value.Uri or ""
		return if member.type == "ContentId" or member.type == "String" then uri else tonumber(string.match(uri, "%d+")) or 0
	elseif member.type == "Content" and given ~= "Content" then
		return Content.fromUri(if given == "number" and value ~= 0 then `rbxassetid://{value}` elseif given == "string" then value else "")
	elseif given == "Font" and member.type == "Enum" then
		return kit.fontItem(value)
	elseif given == "EnumItem" and member.type == "Font" then
		return Font.fromEnum(value)
	end
	return value
end
-- The value the files or the class have for a property.
local function savedValue(state, member, isQuiet)
	local name = member.name
	local defaults = state.class.defaults
	if state.row == nil and defaults[name] ~= nil then
		return defaults[name].value
	end
	local held = table.pack(host.property(state.row, state.class.name, name))
	local value
	if held[1] == "unread" then
		value = started(state.class, member)
		if value == nil and isQuiet then
			return nil
		elseif value == nil then
			needsStudio(`{state.class.name}.{name} (a {held[2]})`, 4, name)
		end
	elseif held[1] then
		value = valueOf(table.unpack(held, 2, held.n))
	end
	if member.twin then
		value = asKept(member, value)
	end
	if state.row == nil then
		defaults[name] = { value = value }
	end
	return value
end
local function read(state, member, isQuiet)
	local value = state.values[member.name]
	if value == nil and not (state.empty and state.empty[member.name]) then
		value = savedValue(state, member, isQuiet)
		state.values[member.name] = value
	end
	return value
end
local function get(node, name)
	local state = node[HELD]
	return read(state, memberOf(state.class, name))
end
kit.get = get

function instanceMeta.__index(node, key)
	local state = rawget(node, HELD)
	local value = state.values[key]
	if value ~= nil then
		return value
	elseif key == "Name" then
		return state.name
	elseif key == "Parent" then
		return parentOf(state)
	elseif key == "ClassName" then
		return state.class.name
	end
	local member = memberOf(state.class, key)
	if member then
		if member.method then
			return member.method
		elseif member.get then
			return member.get(node, state)
		elseif member.property then
			if member.access == "none" then
				return childNamed(node, key) or error(`The current thread cannot read '{key}' (lacking capability NotAccessible)`, 2)
			end
			return read(state, member)
		elseif member.event then
			return signalOf(state, key)
		elseif member.callback then
			error(`{key} is a callback member of {state.class.name}; you can only set the callback value, get is not available`, 2)
		end
		if member.closed then
			return childNamed(node, key) or member.closed
		end
		return function()
			needsStudio(`{state.class.name}:{key}`, 2, key)
		end
	end
	local child = childNamed(node, key)
	if child == nil and node == game and host.service(key) then
		return game:GetService(key)
	elseif child == nil then
		error(`{key} is not a valid member of {state.class.name} "{pathOf(node)}"`, 2)
	end
	return child
end

local CALLED = { CFrame = "CoordinateFrame" }
local WHOLE = { Int32 = true, Int64 = true }
-- The value as the property takes it, or an error in Studio's words.
local function taken(member, value, level)
	local kind, given = member.type, typeof(value)
	local function refuse(expected)
		error(`Unable to assign property {member.name}. {expected} expected, got {given}`, level + 2)
	end
	if kind == "Bool" then
		return value ~= nil and value ~= false
	elseif kind == "Float32" then
		return half(tonumber(value) or 0)
	elseif kind == "Float64" then
		return tonumber(value) or 0
	elseif WHOLE[kind] then
		return math.round(tonumber(value) or 0)
	elseif kind == "String" or kind == "ContentId" or kind == "BinaryString" then
		if given ~= "string" and given ~= "number" then
			refuse("string")
		end
		return tostring(value)
	elseif kind == "Enum" then
		local item = value
		if given == "string" or given == "number" then
			local enum = enumOf(member.enum)
			item = if given == "string" then enum:FromName(value) else enum:FromValue(value)
			if item == nil then
				error(`Unable to assign property {member.name}. Invalid value {if given == "string" then `"{value}"` else value} for enum {member.enum}`, level + 1)
			end
		elseif given ~= "EnumItem" then
			refuse("EnumItem, number, or string")
		elseif tostring(value.EnumType) ~= member.enum then
			error(`Unable to assign property {member.name}. EnumItem of type {member.enum} expected, got an EnumItem of type {value.EnumType}`, level + 1)
		end
		return item
	elseif kind == "Ref" then
		if value ~= nil and given ~= "Instance" then
			refuse("Instance")
		end
		return value
	elseif kind == "Color3uint8" then
		if given ~= "Color3" then
			refuse("Color3")
		end
		local function byte(part)
			local whole = half(part * 255)
			return (if whole < 0 then math.ceil(whole) else math.floor(whole)) % 256 / 255
		end
		return Color3.new(byte(value.R), byte(value.G), byte(value.B))
	elseif kind == "OptionalCFrame" then
		if given ~= "CFrame" then
			refuse("CoordinateFrame")
		end
		return value
	elseif kind == "PhysicalProperties" and value == nil then
		return nil
	elseif kind and given ~= kind then
		refuse(CALLED[kind] or kind)
	end
	return value
end
-- What else changes with a property, as Studio tells it.
local TOLD = {
	CFrame = { "CFrame", "Position", "AssemblyCenterOfMass", "Orientation", "Rotation" },
	Size = { "Size", "AssemblyMass", "Mass" },
	Color = { "BrickColor", "Color" },
}
local isSolid = { CFrame = true, Size = true, Shape = true, CanCollide = true, CanQuery = true, CollisionGroup = true }
local stale, staleCount = {}, 0
local function touchSolid(state)
	if not state.isStale then
		state.isStale = true
		staleCount += 1
		stale[staleCount] = state
	end
end
local function store(state, member, value)
	local name = member.name
	if read(state, member, true) == value then
		return
	end
	state.values[name] = value
	if value == nil then
		state.empty = state.empty or {}
		state.empty[name] = true
	end
	state.isChanged = true
	if member.twin then
		local twin = memberOf(state.class, member.twin)
		state.values[twin.name] = asKept(twin, value)
		tellChanged(state, twin.name)
	end
	local isPart = state.class.isA.BasePart
	if isPart and isSolid[name] then
		touchSolid(state)
	end
	if state.signals then
		if isPart and TOLD[name] then
			tellChanged(state, table.unpack(TOLD[name]))
		else
			tellChanged(state, name)
		end
	end
	if member.after then
		member.after(state, value)
	end
end
local function put(node, name, value)
	local state = node[HELD]
	store(state, memberOf(state.class, name), value)
end
kit.put = put

local REFS = { Attachment0 = "Attachment", Attachment1 = "Attachment", Part0 = "BasePart", Part1 = "BasePart", PrimaryPart = "BasePart" }
local setParent, rename
function instanceMeta.__newindex(node, key, value)
	local state = rawget(node, HELD)
	if key == "Parent" then
		return setParent(node, value, 3)
	elseif key == "Name" then
		if type(value) ~= "string" and type(value) ~= "number" then
			error(`Unable to assign property Name. string expected, got {typeof(value)}`, 2)
		end
		return rename(node, tostring(value))
	end
	local member = memberOf(state.class, key)
	if member and member.callback then
		state.callbacks = state.callbacks or {}
		state.callbacks[key] = value
		if state.onCallback then
			state.onCallback(key)
		end
		return
	elseif not (member and member.property) then
		error(`{key} is not a valid member of {state.class.name} "{pathOf(node)}"`, 2)
	elseif member.access == "r" and not member.set then
		error(`Unable to assign property {key}. Property is read only`, 2)
	elseif member.access == "none" or member.access == "locked" then
		error(`The current thread cannot write '{key}' (lacking capability NotAccessible)`, 2)
	end
	value = taken(member, value, 2)
	if value and REFS[key] and member.type == "Ref" and not isA(value, REFS[key]) then
		error(`Expected {REFS[key]} got {value.ClassName} for {state.class.name}.{key}.`, 2)
	end
	if member.set then
		return member.set(node, value, state, member)
	end
	store(state, member, value)
end
function instanceMeta.__tostring(node)
	return node[HELD].name
end
function instanceMeta.__iter()
	error("attempt to iterate over a Instance value", 2)
end
function instanceMeta.__len()
	error("attempt to get length of a Instance value", 2)
end

-- The tree -------------------------------------------------------------------

local tagSignals = {}
local tagsOf
local function tellTags(node, which)
	for _, tag in tagsOf(node) do
		local signals = tagSignals[tag]
		if signals and signals[which] then
			fire(signals[which], node)
		end
	end
end
local function eachAbove(node, name, ...)
	local at = node
	while at do
		tell(at[HELD], name, ...)
		at = parentOf(at[HELD])
	end
end
local function resumeWaiting(state, name, child)
	local waiting = state.waiting and state.waiting[name]
	if waiting then
		state.waiting[name] = nil
		for _, one in waiting do
			one.found = child
			task.defer(one.thread)
		end
	end
end
function rename(node, name)
	local state = node[HELD]
	if state.name == name then
		return
	end
	local parent = parentOf(state)
	if parent then
		childrenOf(parent[HELD])
	end
	state.name = name
	tellChanged(state, "Name")
	if parent then
		resumeWaiting(parent[HELD], name, node)
	end
end
function setParent(node, parent, level)
	local state = node[HELD]
	if parent ~= nil and typeof(parent) ~= "Instance" then
		error(`invalid argument #3 (Instance expected, got {typeof(parent)})`, level)
	end
	local old = parentOf(state)
	if state.isLocked then
		if parent == nil then
			return
		end
		error(
			`The Parent property of {state.name} is locked, current parent: {if old then old[HELD].name else "NULL"}, new parent {parent[HELD].name}`,
			level
		)
	elseif parent == old then
		return
	elseif parent == node then
		error(`Attempt to set {state.name} as its own parent`, level)
	elseif parent and isIn(parent, node) then
		error(`Attempt to set parent of {pathOf(node)} to {pathOf(parent)} would result in circular reference`, level)
	elseif state.isService then
		error(`Cannot change Parent of type {state.class.name}`, level)
	end
	local isHeard = heard.DescendantAdded or heard.DescendantRemoving or heard.AncestryChanged or next(tagSignals) ~= nil
	local below
	if isHeard then
		below = gather(node, { node })
	end
	local wasIn, willBeIn = false, false
	if isHeard then
		wasIn, willBeIn = isIn(node, game), parent ~= nil and isIn(parent, game)
	end
	if old then
		if isHeard then
			for _, one in below do
				eachAbove(old, "DescendantRemoving", one)
				if wasIn and not willBeIn and next(tagSignals) then
					tellTags(one, "removed")
				end
			end
			if parentOf(state) ~= old then
				return
			end
		end
		local children = childrenOf(old[HELD])
		table.remove(children, table.find(children, node))
	end
	state.above = parent
	state.isMoved = true
	if parent then
		table.insert(childrenOf(parent[HELD]), node)
	end
	host.moved(state.id, if parent then parent[HELD].id else 0)
	if old then
		tell(old[HELD], "ChildRemoved", node)
		if state.onLeft then
			state.onLeft(node, old)
		end
	end
	if parent then
		if isHeard then
			for _, one in below do
				eachAbove(parent, "DescendantAdded", one)
				if willBeIn and not wasIn and next(tagSignals) then
					tellTags(one, "added")
				end
			end
		end
		tell(parent[HELD], "ChildAdded", node)
		resumeWaiting(parent[HELD], state.name, node)
	end
	if heard.AncestryChanged then
		for _, one in below or { node } do
			tell(one[HELD], "AncestryChanged", node, parent)
		end
	end
	tellChanged(state, "Parent")
end

local function newNode(class, row)
	lastMade -= 1
	local info = classOf(class)
	local state = { id = lastMade, row = row, isMade = true, name = host.name(class), class = info, values = {}, children = {}, isChanged = true }
	local node = setmetatable({ [HELD] = state }, instanceMeta)
	made[lastMade] = node
	state.node = node
	if info.isA.BasePart then
		touchSolid(state)
	elseif info.isA.WorldModel then
		host.apart(lastMade)
	end
	return node
end
kit.newNode = newNode
Instance = library("Instance", {
	new = function(class, parent)
		if class == nil then
			error("missing argument #1 to 'new' (string expected)", 2)
		elseif class == "Player" then
			error("The current thread cannot create 'Player' (lacking capability WritePlayer)", 2)
		elseif not host.creatable(tostring(class)) then
			error(`Unable to create an Instance of type "{class}"`, 2)
		end
		local node = newNode(class)
		if parent ~= nil then
			setParent(node, parent, 3)
		end
		return node
	end,
	fromExisting = function(node)
		local state = node[HELD]
		local copy = newNode(state.class.name, state.row)
		local into = copy[HELD]
		into.name = state.name
		into.values = table.clone(state.values)
		into.empty = state.empty and table.clone(state.empty)
		into.attributes = table.clone(kit.attributesOf(state))
		for _, tag in tagsOf(node) do
			copy:AddTag(tag)
		end
		return copy
	end,
})

function Object.IsA(node, class)
	return isA(node, class)
end
Object.isA = Object.IsA
function Object.GetPropertyChangedSignal(node, name)
	local state = node[HELD]
	local member = memberOf(state.class, name)
	if name ~= "Name" and name ~= "Parent" and name ~= "ClassName" and not (member and member.property) then
		error(`{name} is not a valid property name.`, 2)
	end
	return signalOf(state, `of {if member and member.name then member.name else name}`)
end
function Base.GetChildren(node)
	return table.clone(childrenOf(node[HELD]))
end
Base.children, Base.getChildren = Base.GetChildren, Base.GetChildren
function Base.GetDescendants(node)
	return gather(node, {})
end
function Base.FindFirstChild(node, name, everywhere)
	if rawType(node) ~= "table" or rawget(node, HELD) == nil then
		error("Expected ':' not '.' calling member function FindFirstChild", 2)
	elseif name == nil then
		error("Argument 1 missing or nil", 2)
	end
	name = tostring(name)
	local child = childNamed(node, name)
	if child == nil and everywhere then
		for _, one in gather(node, {}) do
			if one[HELD].name == name then
				return one
			end
		end
	end
	return child
end
Base.findFirstChild = Base.FindFirstChild
function Base.FindFirstDescendant(node, name)
	return Base.FindFirstChild(node, name, true)
end
-- How long a test waits for a child without a limit of its own, in its time.
local LONGEST_WAIT = 60
function Base.WaitForChild(node, name, patience)
	local child = childNamed(node, name)
	if child then
		return child
	end
	local state = node[HELD]
	state.waiting = state.waiting or {}
	state.waiting[name] = state.waiting[name] or {}
	local waiting = { thread = coroutine.running() }
	table.insert(state.waiting[name], waiting)
	local limit = task.delay(patience or LONGEST_WAIT, waiting.thread)
	coroutine.yield()
	if waiting.found == nil then
		local list = state.waiting[name]
		table.remove(list, table.find(list, waiting))
		if patience == nil then
			error(`{pathOf(node)} has no {name} in the project, and nothing made it`, 2)
		end
	end
	task.cancel(limit)
	return waiting.found
end
local function firstChild(matches)
	return function(node, what)
		for _, child in childrenOf(node[HELD]) do
			if matches(child, what) then
				return child
			end
		end
		return nil
	end
end
local function firstAncestor(matches)
	return function(node, what)
		local above = parentOf(node[HELD])
		while above and not matches(above, what) do
			above = parentOf(above[HELD])
		end
		return above
	end
end
local function isOfClass(node, class)
	return node[HELD].class.name == class
end
Base.FindFirstChildOfClass = firstChild(isOfClass)
Base.FindFirstChildWhichIsA = firstChild(isA)
Base.FindFirstAncestorOfClass = firstAncestor(isOfClass)
Base.FindFirstAncestorWhichIsA = firstAncestor(isA)
Base.FindFirstAncestor = firstAncestor(function(node, name)
	return node[HELD].name == name
end)
function Base.IsDescendantOf(node, above)
	return above == nil or node ~= above and isIn(node, above)
end
Base.isDescendantOf = Base.IsDescendantOf
function Base.IsAncestorOf(node, below)
	return below ~= node and isIn(below, node)
end
Base.GetFullName = pathOf
function Base.GetActor(node)
	return if isA(node, "Actor") then node else Base.FindFirstAncestorOfClass(node, "Actor")
end

local function destroy(node)
	local state = node[HELD]
	if state.isLocked then
		return
	end
	tell(state, "Destroying")
	setParent(node, nil, 3)
	state.isLocked = true
	for _, child in table.clone(childrenOf(state)) do
		destroy(child)
	end
	for _, signal in state.signals or {} do
		for _, connection in signal.list do
			connection.Connected = false
		end
		signal.list = {}
	end
end
Base.Destroy, Base.destroy = destroy, destroy
function Base.Remove(node)
	setParent(node, nil, 3)
	for _, child in table.clone(childrenOf(node[HELD])) do
		Base.Remove(child)
	end
end
Base.remove = Base.Remove
function Base.ClearAllChildren(node)
	for _, child in table.clone(childrenOf(node[HELD])) do
		destroy(child)
	end
end

local function cloneOf(node, copies)
	if get(node, "Archivable") == false then
		return nil
	end
	local copy = Instance.fromExisting(node)
	copies[node] = copy
	for _, child in childrenOf(node[HELD]) do
		local one = cloneOf(child, copies)
		if one then
			setParent(one, copy, 3)
		end
	end
	return copy
end
function Base.Clone(node)
	local copies = {}
	local copy = cloneOf(node, copies)
	for from, into in copies do
		local state = into[HELD]
		for _, name in host.refs(state.class.name) do
			local target = copies[get(from, name)]
			if target then
				state.values[name] = target
			end
		end
	end
	return copy
end
Base.clone = Base.Clone

-- Attributes and tags --------------------------------------------------------

function kit.attributesOf(state)
	if state.attributes == nil then
		local attributes = {}
		if state.row then
			for name, value in host.attributes(state.row) do
				attributes[name] = valueOf(table.unpack(value))
			end
		end
		state.attributes = attributes
	end
	return state.attributes
end
local attributesOf = kit.attributesOf
local KEPT = {}
for _, kind in
	{
		"string",
		"boolean",
		"number",
		"nil",
		"UDim",
		"UDim2",
		"BrickColor",
		"Color3",
		"Vector2",
		"Vector3",
		"CFrame",
		"NumberSequence",
		"ColorSequence",
		"NumberRange",
		"Rect",
		"Font",
		"EnumItem",
		"Instance",
	}
do
	KEPT[kind] = true
end
function Base.GetAttributes(node)
	return table.clone(attributesOf(node[HELD]))
end
function Base.GetAttribute(node, name)
	return attributesOf(node[HELD])[name]
end
function Base.SetAttribute(node, name, value)
	local state = node[HELD]
	local kind = typeof(value)
	if type(name) ~= "string" then
		error("Argument 1 missing or nil", 2)
	elseif name == "" then
		error('Attribute name cannot be empty ("")', 2)
	elseif #name > 100 then
		error(`Attribute name exceeds 100 character limit ("{name}")`, 2)
	elseif string.find(name, "[^%w_%-%./]") then
		error(`Attribute name contains illegal character '{string.match(name, "[^%w_%-%./]")}' ("{name}")`, 2)
	elseif string.sub(name, 1, 3) == "RBX" then
		error(`Attempt to assign attribute {name}. CoreScript permission required`, 2)
	elseif not KEPT[kind] then
		if kind == "table" then
			kind = if value[1] ~= nil or next(value) == nil then "Array" else "Dictionary"
		elseif kind == "function" then
			kind = "Function"
		end
		error(`{kind} is not a supported attribute type`, 2)
	end
	local attributes = attributesOf(state)
	if attributes[name] == value then
		return
	end
	attributes[name] = value
	tell(state, "AttributeChanged", name)
	tell(state, `at {name}`)
end
function Base.GetAttributeChangedSignal(node, name)
	local signal = signalOf(node[HELD], `at {name}`)
	signal.name = "AttributeChanged"
	return signal
end

-- The instances that have or had a tag, in the order they got it.
local tagged = {}
function tagsOf(node)
	local state = node[HELD]
	if state.tags == nil then
		state.tags = if state.row and not state.isMade then host.tags(state.row) else {}
	end
	return state.tags
end
local function everTagged(tag)
	if tagged[tag] == nil then
		local list = {}
		for index, id in host.tagged(tag) do
			list[index] = nodeOf(id)
		end
		tagged[tag] = list
	end
	return tagged[tag]
end
function Base.GetTags(node)
	return table.clone(tagsOf(node))
end
function Base.HasTag(node, tag)
	return table.find(tagsOf(node), tag) ~= nil
end
function Base.AddTag(node, tag)
	local tags = tagsOf(node)
	if table.find(tags, tag) then
		return
	end
	local ever = everTagged(tag)
	table.insert(tags, tag)
	table.insert(ever, node)
	if tagSignals[tag] and tagSignals[tag].added and isIn(node, game) then
		fire(tagSignals[tag].added, node)
	end
end
function Base.RemoveTag(node, tag)
	local tags = tagsOf(node)
	local at = table.find(tags, tag)
	if at == nil then
		return
	end
	everTagged(tag)
	table.remove(tags, at)
	table.remove(tagged[tag], table.find(tagged[tag], node))
	if tagSignals[tag] and tagSignals[tag].removed and isIn(node, game) then
		fire(tagSignals[tag].removed, node)
	end
end
local Tags = of(methods, "CollectionService")
function Tags.GetTagged(_, tag)
	local found = {}
	for _, node in everTagged(tag) do
		if Base.HasTag(node, tag) and isIn(node, game) then
			table.insert(found, node)
		end
	end
	return found
end
function Tags.HasTag(_, node, tag)
	return Base.HasTag(node, tag)
end
function Tags.GetTags(_, node)
	return Base.GetTags(node)
end
function Tags.AddTag(_, node, tag)
	Base.AddTag(node, tag)
end
function Tags.RemoveTag(_, node, tag)
	Base.RemoveTag(node, tag)
end
local function tagSignal(which)
	return function(_, tag)
		tagSignals[tag] = tagSignals[tag] or {}
		local signals = tagSignals[tag]
		signals[which] = signals[which] or newSignal(if which == "added" then "InstanceAddedSignal" else "InstanceRemovedSignal")
		return signals[which]
	end
end
Tags.GetInstanceAddedSignal, Tags.GetInstanceRemovedSignal = tagSignal("added"), tagSignal("removed")

-- Queries --------------------------------------------------------------------

local queries = {}
-- One selector, such as `Model > Part.Hot[$Level = 5]:not(#Old)`, as a function
-- of an instance and the one that is searched.
local parsed
local function simple(text, at)
	local tests = {}
	local function add(test)
		table.insert(tests, test)
	end
	while at <= #text do
		local head = string.sub(text, at, at)
		if head == "." or head == "#" then
			local word = string.match(text, "^[%w_%-]+", at + 1) or error(`Expected a name after {head}`, 0)
			at += 1 + #word
			add(if head == "."
				then function(node)
					return Base.HasTag(node, word)
				end
				else function(node)
					return node[HELD].name == word
				end)
		elseif head == "[" then
			local close = string.find(text, "]", at, true) or error("Expected ]", 0)
			local inside = string.sub(text, at + 1, close - 1)
			local sign, name, given = string.match(inside, "^%s*(%$?)([%w_%-%./]+)%s*=?%s*(.-)%s*$")
			if name == nil then
				error("Expected a property or $attribute in []", 0)
			end
			local hasValue = string.find(inside, "=", 1, true) ~= nil
			given = string.match(given, '^"(.*)"$') or string.match(given, "^'(.*)'$") or given
			at = close + 1
			add(function(node)
				local value
				if sign == "$" then
					value = Base.GetAttribute(node, name)
				else
					local works, held = pcall(function()
						return (node :: any)[name]
					end)
					value = if works then held else nil
				end
				if not hasValue then
					return value ~= nil
				elseif type(value) == "number" then
					return value == tonumber(given) or math.abs(value - (tonumber(given) or math.huge)) < 1e-6
				elseif typeof(value) == "EnumItem" then
					return value.Name == given or tostring(value) == given
				end
				return value ~= nil and tostring(value) == given
			end)
		elseif head == ":" then
			local name, body = string.match(text, "^:(%a+)(%b())", at)
			if name ~= "not" and name ~= "has" then
				needsStudio(`QueryDescendants with "{string.sub(text, at)}"`)
			end
			at += 1 + #name + #body
			local inner = parsed(string.sub(body, 2, -2))
			add(if name == "not"
				then function(node, root)
					return not inner(node, root)
				end
				else function(node)
					for _, one in gather(node, {}) do
						if inner(one, node) then
							return true
						end
					end
					return false
				end)
		else
			local word = #tests == 0 and string.match(text, "^[%w_]+", at)
			if not word then
				break
			end
			at += #word
			add(function(node)
				return isA(node, word)
			end)
		end
	end
	if #tests == 0 then
		error("Expected at least one filter", 0)
	end
	return function(node, root)
		for _, test in tests do
			if not test(node, root) then
				return false
			end
		end
		return true
	end,
		at
end
local function chain(text)
	local at = string.find(text, "%S") or error("Expected at least one filter", 0)
	local steps = {}
	local link = string.match(text, "^>>?", at)
	if link then
		at = string.find(text, "%S", at + #link) or #text + 1
	end
	while true do
		local test
		test, at = simple(text, at)
		table.insert(steps, { test = test, link = link })
		at = string.find(text, "%S", at)
		if at == nil then
			break
		end
		-- Two filters side by side ask the same instance for both.
		link = string.match(text, "^>>?", at) or ""
		if link ~= "" then
			at = string.find(text, "%S", at + #link) or #text + 1
		end
	end
	local function matches(node, index, root)
		local one = steps[index]
		if not one.test(node, root) then
			return false
		elseif index == 1 then
			return one.link ~= ">" or parentOf(node[HELD]) == root
		elseif one.link == "" then
			return matches(node, index - 1, root)
		end
		local above = parentOf(node[HELD])
		while above and above ~= root do
			if matches(above, index - 1, root) then
				return true
			elseif one.link == ">" then
				return false
			end
			above = parentOf(above[HELD])
		end
		return false
	end
	return function(node, root)
		return matches(node, #steps, root)
	end
end
function parsed(text)
	if queries[text] == nil then
		local ways, depth, from = {}, 0, 1
		for at = 1, #text + 1 do
			local letter = string.sub(text, at, at)
			depth += if letter == "(" or letter == "[" then 1 elseif letter == ")" or letter == "]" then -1 else 0
			if at > #text or letter == "," and depth == 0 then
				table.insert(ways, chain(string.sub(text, from, at - 1)))
				from = at + 1
			end
		end
		queries[text] = function(node, root)
			for _, way in ways do
				if way(node, root) then
					return true
				end
			end
			return false
		end
	end
	return queries[text]
end
function Base.QueryDescendants(node, selector)
	local works, test = pcall(parsed, selector)
	if not works then
		error(test, 2)
	end
	local found = {}
	for _, one in gather(node, {}) do
		if test(one, node) then
			table.insert(found, one)
		end
	end
	return found
end

-- Parts ----------------------------------------------------------------------

local Part, PartGet, PartSet = of(methods, "BasePart"), of(getters, "BasePart"), of(setters, "BasePart")
function PartGet.Position(node)
	return get(node, "CFrame").Position
end
local function degrees(x, y, z)
	return vector.create(math.deg(x), math.deg(y), math.deg(z))
end
function PartGet.Orientation(node)
	return degrees(get(node, "CFrame"):ToOrientation())
end
function PartGet.Rotation(node)
	return degrees(get(node, "CFrame"):ToEulerAnglesXYZ())
end
local function vectorOnly(name, value)
	if typeof(value) ~= "Vector3" then
		error(`Unable to assign property {name}. Vector3 expected, got {typeof(value)}`, 4)
	end
	return value
end
local function radians(value)
	return math.rad(value.X), math.rad(value.Y), math.rad(value.Z)
end
function PartSet.Position(node, value)
	put(node, "CFrame", get(node, "CFrame").Rotation + vectorOnly("Position", value))
end
function PartSet.Orientation(node, value)
	put(node, "CFrame", CFrame.fromOrientation(radians(vectorOnly("Orientation", value))) + PartGet.Position(node))
end
function PartSet.Rotation(node, value)
	put(node, "CFrame", CFrame.Angles(radians(vectorOnly("Rotation", value))) + PartGet.Position(node))
end
local joined
-- The parts it is joined to go with a part, unless one of them is anchored.
function PartSet.CFrame(node, value, state, member)
	local before = read(state, member)
	store(state, member, value)
	if before ~= value and not get(node, "Anchored") and isIn(node, workspace) then
		local others = joined(node)
		for _, other in others do
			if get(other, "Anchored") then
				return
			end
		end
		local by = value * before:Inverse()
		for _, other in others do
			put(other, "CFrame", by * get(other, "CFrame"))
		end
	end
end
function PartSet.Size(_, value, state, member)
	store(state, member, vector.clamp(value, vector.one * 0.001, vector.one * 2048))
end
function PartGet.BrickColor(node)
	return BrickColor.new(get(node, "Color"))
end
function PartSet.BrickColor(node, value)
	if typeof(value) ~= "BrickColor" then
		error(`Unable to assign property BrickColor. BrickColor expected, got {typeof(value)}`, 3)
	end
	put(node, "Color", value.Color)
end
PartGet.brickColor, PartSet.brickColor = PartGet.BrickColor, PartSet.BrickColor
local function physicalOf(node)
	return get(node, "CustomPhysicalProperties") or PhysicalProperties.new(get(node, "Material"))
end
function PartGet.CurrentPhysicalProperties(node)
	return physicalOf(node)
end
local function solidOf(node, asked)
	local class = node[HELD].class
	if class.isA.TriangleMeshPart then
		needsStudio(`{asked} of a {class.name}`, 5, asked)
	end
	return get(node, "Size"), if class.isA.Part then get(node, "Shape").Name else class.name
end
local function massOf(node)
	local size, shape = solidOf(node, "Mass")
	local volume = size.X * size.Y * size.Z
	if shape == "Ball" then
		volume = 4 / 3 * math.pi * (math.min(size.X, size.Y, size.Z) / 2) ^ 3
	elseif shape == "Cylinder" then
		volume = math.pi * (math.min(size.Y, size.Z) / 2) ^ 2 * size.X
	elseif shape == "Wedge" or shape == "WedgePart" then
		volume /= 2
	elseif shape == "CornerWedge" or shape == "CornerWedgePart" then
		volume /= 3
	end
	return half(volume * physicalOf(node).Density)
end
PartGet.Mass = massOf
Part.GetMass, Part.getMass = massOf, massOf
function PartGet.AssemblyMass(node)
	local whole = if get(node, "Anchored") and isIn(node, workspace) then math.huge else massOf(node)
	for _, other in joined(node) do
		if get(other, "Anchored") then
			return math.huge
		end
		whole += if get(other, "Massless") then 0 else massOf(other)
	end
	return half(whole)
end
function PartGet.CenterOfMass(node)
	local size, shape = solidOf(node, "CenterOfMass")
	if shape == "Wedge" or shape == "WedgePart" then
		return size * Vector3.new(0, -1 / 6, 1 / 6)
	elseif shape == "CornerWedge" or shape == "CornerWedgePart" then
		return size * Vector3.new(1 / 8, -1 / 4, -1 / 8)
	end
	return Vector3.zero
end
function PartGet.AssemblyCenterOfMass(node)
	local function center(part)
		return get(part, "CFrame") * PartGet.CenterOfMass(part)
	end
	local others = if get(node, "Anchored") then {} else joined(node)
	if #others == 0 then
		return center(node)
	end
	local whole = massOf(node)
	local sum = center(node) * whole
	for _, other in others do
		local mass = if get(other, "Massless") then 0 else massOf(other)
		whole, sum = whole + mass, sum + center(other) * mass
	end
	return sum / whole
end
of(getters, "TriangleMeshPart").MeshSize = function(node, state)
	if state.row then
		return get(node, "InitialSize")
	end
	return if isA(node, "MeshPart") then Vector3.zero else Vector3.one
end
-- Which mesh a part shows, and what goes with it.
of(methods, "MeshPart").ApplyMesh = function(node, other)
	if typeof(other) ~= "Instance" or not isA(other, "MeshPart") then
		error("ApplyMesh requires an MeshPart object", 2)
	end
	for _, name in { "MeshContent", "TextureContent", "CollisionFidelity", "RenderFidelity", "FluidFidelity" } do
		put(node, name, get(other, name))
	end
	local own, from = node[HELD].values, other[HELD].values
	own.MeshSize, own.HasSkinnedMesh = other.MeshSize, from.HasSkinnedMesh
end
for class, whole in { Tool = "Grip", Accoutrement = "AttachmentPoint" } do
	local start = if class == "Tool" then "Grip" else "Attachment"
	for name, vectorOf in
		{
			Pos = function(frame)
				return frame.Position
			end,
			Right = function(frame)
				return frame.RightVector
			end,
			Up = function(frame)
				return frame.UpVector
			end,
			Forward = function(frame)
				return frame.LookVector
			end,
		}
	do
		of(getters, class)[start .. name] = function(node)
			return vectorOf(get(node, whole))
		end
	end
end
for _, part in { "Head", "Torso", "LeftArm", "RightArm", "LeftLeg", "RightLeg" } do
	of(getters, "BodyColors")[`{part}Color`] = function(node)
		return BrickColor.new(get(node, `{part}Color3`))
	end
	of(setters, "BodyColors")[`{part}Color`] = function(node, value)
		put(node, `{part}Color3`, value.Color)
	end
end
of(getters, "BaseScript").Enabled = function(node)
	return not get(node, "Disabled")
end
of(setters, "BaseScript").Enabled = function(node, value)
	put(node, "Disabled", not value)
end
of(getters, "ScreenGui").IgnoreGuiInset = function(node)
	return get(node, "ScreenInsets") ~= Enum.ScreenInsets.CoreUISafeInsets
end
of(setters, "ScreenGui").IgnoreGuiInset = function(node, value)
	put(node, "ScreenInsets", if value then Enum.ScreenInsets.DeviceSafeInsets else Enum.ScreenInsets.CoreUISafeInsets)
end
for _, class in { "TextLabel", "TextButton", "TextBox" } do
	of(getters, class).ContentText = function(node)
		if get(node, "RichText") then
			needsStudio(`{class}.ContentText with RichText`, 4, "ContentText")
		end
		return get(node, "Text")
	end
end
function PartGet.AssemblyRootPart(node)
	return if isIn(node, workspace) then node else nil
end
function PartGet.ExtentsCFrame(node)
	return get(node, "CFrame")
end
function PartGet.ExtentsSize(node)
	return get(node, "Size")
end
function Part.IsGrounded(node)
	return get(node, "Anchored")
end
function Part.GetRenderCFrame(node)
	return get(node, "CFrame")
end
function Part.GetVelocityAtPosition(node, at)
	return node.AssemblyLinearVelocity + node.AssemblyAngularVelocity:Cross(at - PartGet.Position(node))
end
function Part.GetClosestPointOnSurface(node, at)
	local class = node[HELD].class
	if not class.isA.Part or get(node, "Shape") ~= Enum.PartType.Block then
		needsStudio(`GetClosestPointOnSurface of a {class.name} that is no block`)
	end
	local frame, reach = get(node, "CFrame"), get(node, "Size") / 2
	return frame * vector.clamp(frame:PointToObjectSpace(at), -reach, reach)
end
function Part.CanCollideWith(node, other)
	return get(node, "CanCollide")
		and get(other, "CanCollide")
		and kit.groupsCollide(get(node, "CollisionGroup"), get(other, "CollisionGroup"))
end
function Part.SetNetworkOwner() end
Part.SetNetworkOwnershipAuto = Part.SetNetworkOwner
function Part.GetTouchingParts()
	needsStudio("BasePart:GetTouchingParts")
end

local AttachmentGet, AttachmentSet = of(getters, "Attachment"), of(setters, "Attachment")
local function frameAbove(node)
	local parent = parentOf(node[HELD])
	if parent and isA(parent, "Attachment") then
		return frameAbove(parent) * get(parent, "CFrame")
	end
	return if parent and isA(parent, "BasePart") then get(parent, "CFrame") else CFrame.identity
end
function AttachmentGet.Position(node)
	return get(node, "CFrame").Position
end
function AttachmentSet.Position(node, value)
	put(node, "CFrame", get(node, "CFrame").Rotation + vectorOnly("Position", value))
end
function AttachmentGet.Orientation(node)
	return degrees(get(node, "CFrame"):ToOrientation())
end
function AttachmentSet.Orientation(node, value)
	put(node, "CFrame", CFrame.fromOrientation(radians(vectorOnly("Orientation", value))) + AttachmentGet.Position(node))
end
AttachmentGet.Rotation, AttachmentSet.Rotation = AttachmentGet.Orientation, AttachmentSet.Orientation
function AttachmentGet.Axis(node)
	return get(node, "CFrame").XVector
end
function AttachmentGet.SecondaryAxis(node)
	return get(node, "CFrame").YVector
end
function AttachmentGet.WorldCFrame(node)
	return frameAbove(node) * get(node, "CFrame")
end
function AttachmentSet.WorldCFrame(node, value)
	put(node, "CFrame", frameAbove(node):ToObjectSpace(value))
end
local BoneGet = of(getters, "Bone")
function BoneGet.TransformedCFrame(node)
	return get(node, "CFrame") * get(node, "Transform")
end
function BoneGet.TransformedWorldCFrame(node)
	local parent = parentOf(node[HELD])
	local above = if parent and isA(parent, "Bone") then BoneGet.TransformedWorldCFrame(parent) else frameAbove(node)
	return above * BoneGet.TransformedCFrame(node)
end
function AttachmentGet.WorldPosition(node)
	return AttachmentGet.WorldCFrame(node).Position
end
function AttachmentSet.WorldPosition(node, value)
	AttachmentSet.Position(node, frameAbove(node):PointToObjectSpace(vectorOnly("WorldPosition", value)))
end
function AttachmentGet.WorldOrientation(node)
	return degrees(AttachmentGet.WorldCFrame(node):ToOrientation())
end
function AttachmentGet.WorldAxis(node)
	return AttachmentGet.WorldCFrame(node).XVector
end
function AttachmentGet.WorldSecondaryAxis(node)
	return AttachmentGet.WorldCFrame(node).YVector
end

-- Models ---------------------------------------------------------------------

local function partsOf(node)
	local parts = {}
	for _, one in gather(node, {}) do
		if isA(one, "BasePart") and not isA(one, "Terrain") then
			table.insert(parts, one)
		end
	end
	return parts
end
-- Half the size a part has along the axes of a frame.
local function reachIn(turn, part)
	local reach = get(part, "Size") / 2
	local own = turn:ToObjectSpace(get(part, "CFrame"))
	return own.Position, own.XVector:Abs() * reach.X + own.YVector:Abs() * reach.Y + own.ZVector:Abs() * reach.Z
end
-- The box around parts along the axes of a frame: its middle and its size.
local function boxAround(parts, turn)
	if #parts == 0 then
		return turn.Position, Vector3.zero
	end
	local low, high
	for _, part in parts do
		local at, reach = reachIn(turn, part)
		low = if low then vector.min(low, at - reach) else at - reach
		high = if high then vector.max(high, at + reach) else at + reach
	end
	return turn * ((low + high) / 2), high - low
end
-- Without a pivot of its own a model is turned like the part that covers most
-- ground, and its pivot is the middle of the box around it. It stays that part
-- however the parts move, until some come or go.
local function guessedPivot(node)
	local state, parts, most = node[HELD], partsOf(node), -1
	local widest = state.widest
	if state.widestOf ~= #parts or not table.find(parts, widest) then
		widest = nil
		for _, part in parts do
			local _, reach = reachIn(CFrame.identity, part)
			if reach.X * reach.Z > most * (1 + 1e-6) then
				most, widest = reach.X * reach.Z, part
			end
		end
		state.widest, state.widestOf = widest, #parts
	end
	if widest == nil then
		return CFrame.identity
	end
	local turn = get(widest, "CFrame").Rotation
	return turn + (boxAround(parts, turn))
end
local function pivotOf(node)
	if isA(node, "BasePart") then
		return get(node, "CFrame") * get(node, "PivotOffset")
	end
	local primary = get(node, "PrimaryPart")
	if primary then
		return get(primary, "CFrame") * get(primary, "PivotOffset")
	end
	return node[HELD].pivot or get(node, "WorldPivotData") or guessedPivot(node)
end
local Pivot = of(methods, "PVInstance")
Pivot.GetPivot = pivotOf
function Pivot.PivotTo(node, target)
	if typeof(target) ~= "CFrame" then
		error(`Unable to cast {typeof(target)} to CoordinateFrame`, 2)
	elseif isA(node, "BasePart") then
		node.CFrame = target * get(node, "PivotOffset"):Inverse()
		return
	end
	local by = target * pivotOf(node):Inverse()
	for _, one in gather(node, {}) do
		if isA(one, "BasePart") then
			put(one, "CFrame", by * get(one, "CFrame"))
		elseif isA(one, "Model") and (one[HELD].pivot or get(one, "WorldPivotData")) then
			one[HELD].pivot = by * pivotOf(one)
		end
	end
	node[HELD].pivot = target
	tellChanged(node[HELD], "WorldPivot")
end
local Model, ModelGet, ModelSet = of(methods, "Model"), of(getters, "Model"), of(setters, "Model")
ModelGet.WorldPivot = function(node)
	return node[HELD].pivot or get(node, "WorldPivotData") or pivotOf(node)
end
function ModelSet.WorldPivot(node, value)
	node[HELD].pivot = value
	tellChanged(node[HELD], "WorldPivot")
end
function ModelSet.PrimaryPart(node, value, state, member)
	store(state, member, value)
	if value then
		-- When it leaves the model, the pivot stays where it had it.
		value[HELD].onLeft = function(part)
			if state.values.PrimaryPart == part and not isIn(part, node) then
				state.pivot = get(part, "CFrame") * get(part, "PivotOffset")
				store(state, member, nil)
			end
		end
	end
end
function Model.GetBoundingBox(node)
	local turn = pivotOf(node).Rotation
	local at, size = boxAround(partsOf(node), turn)
	return turn + at, size
end
function Model.GetExtentsSize(node)
	return (select(2, boxAround(partsOf(node), guessedPivot(node).Rotation)))
end
function Model.GetPrimaryPartCFrame(node)
	local primary = get(node, "PrimaryPart") or error("Model:GetPrimaryPartCFrame() failed because no PrimaryPart has been set, or the PrimaryPart no longer exists.", 2)
	return get(primary, "CFrame")
end
function Model.SetPrimaryPartCFrame(node, target)
	local primary = get(node, "PrimaryPart") or error("Model:SetPrimaryPartCFrame() failed because no PrimaryPart has been set, or the PrimaryPart no longer exists.", 2)
	Pivot.PivotTo(node, target * get(primary, "PivotOffset"))
end
function Model.GetPersistentPlayers(node)
	return table.clone(node[HELD].persistent or {})
end
function Model.AddPersistentPlayer(node, player)
	local players = Model.GetPersistentPlayers(node)
	if not table.find(players, player) then
		table.insert(players, player)
	end
	node[HELD].persistent = players
end
function Model.RemovePersistentPlayer(node, player)
	local players = Model.GetPersistentPlayers(node)
	table.remove(players, table.find(players, player) or 0)
	node[HELD].persistent = players
end
function Model.TranslateBy(node, by)
	Pivot.PivotTo(node, pivotOf(node) + by)
end
function Model.MoveTo(node, at)
	Pivot.PivotTo(node, pivotOf(node).Rotation + at)
	if not isIn(node, workspace) then
		return
	end
	-- It goes up until it stands free.
	for _ = 1, 100 do
		local params = OverlapParams.new()
		params.FilterDescendantsInstances = { node }
		local middle, size = boxAround(partsOf(node), CFrame.identity)
		local top
		for _, part in workspace:GetPartBoundsInBox(CFrame.new(middle), size * 0.999, params) do
			local place, reach = reachIn(CFrame.identity, part)
			local _, _, turned = get(part, "CFrame"):ToOrientation()
			if math.abs(turned) > 1e-3 then
				needsStudio("Model:MoveTo to where a tilted part stands")
			end
			top = math.max(top or -math.huge, place.Y + reach.Y)
		end
		if top == nil then
			return
		end
		Pivot.PivotTo(node, pivotOf(node) + Vector3.yAxis * (top - middle.Y + size.Y / 2))
	end
end
function Model.GetScale(node)
	return node[HELD].scale or get(node, "ScaleFactor") or 1
end
local function sized(by)
	return function(value)
		if typeof(value) == "CFrame" then
			return value.Rotation + value.Position * by
		elseif typeof(value) == "NumberSequence" then
			local points = {}
			for index, point in value.Keypoints do
				points[index] = NumberSequenceKeypoint.new(point.Time, point.Value * by, point.Envelope * by)
			end
			return NumberSequence.new(points)
		elseif typeof(value) == "NumberRange" then
			return NumberRange.new(value.Min * by, value.Max * by)
		elseif typeof(value) == "UDim2" then
			return UDim2.new(value.X.Scale * by, value.X.Offset, value.Y.Scale * by, value.Y.Offset)
		end
		return value * by
	end
end
local SCALED = {
	Attachment = { "CFrame" },
	JointInstance = { "C0", "C1" },
	DataModelMesh = { "Offset" },
	Beam = { "Width0", "Width1", "CurveSize0", "CurveSize1" },
	ParticleEmitter = { "Size", "Speed", "Acceleration" },
	BillboardGui = { "Size", "StudsOffset" },
	RopeConstraint = { "Length" },
	Sound = { "RollOffMaxDistance", "RollOffMinDistance" },
	Fire = { "Size" },
	ClickDetector = { "MaxActivationDistance" },
}
local STEADY = { WeldConstraint = true, RopeConstraint = true, NoCollisionConstraint = true, RigidConstraint = true, HingeConstraint = true, BallSocketConstraint = true }
function Model.ScaleTo(node, scale)
	if type(scale) ~= "number" or not (scale > 0) then
		error("Only positive non-zero scale values are allowed.", 2)
	end
	local by = scale / Model.GetScale(node)
	local grow, pivot = sized(by), pivotOf(node)
	for _, one in gather(node, {}) do
		if isA(one, "Constraint") and not STEADY[one.ClassName] then
			needsStudio(`Model:ScaleTo with a {one.ClassName} in the model`)
		elseif isA(one, "BasePart") then
			local own = pivot:ToObjectSpace(get(one, "CFrame"))
			put(one, "Size", get(one, "Size") * by)
			put(one, "CFrame", pivot * grow(own))
			put(one, "PivotOffset", grow(get(one, "PivotOffset")))
		elseif isA(one, "Model") then
			one[HELD].scale = Model.GetScale(one) * by
			local held = one[HELD].pivot
			one[HELD].pivot = held and pivot * grow(pivot:ToObjectSpace(held))
		end
		for class, names in SCALED do
			if isA(one, class) then
				for _, name in names do
					put(one, name, grow(get(one, name)))
				end
			end
		end
	end
	node[HELD].scale = scale
end
-- What a clone keeps beside its values.
local copied = Instance.fromExisting
rawset(Instance, "fromExisting", function(node)
	local copy = copied(node)
	copy[HELD].pivot, copy[HELD].scale = node[HELD].pivot, node[HELD].scale
	return copy
end)

-- Joints ---------------------------------------------------------------------

local jointsOf
local function hold(part, joint, isHeld)
	if part then
		jointsOf[part] = jointsOf[part] or {}
		jointsOf[part][joint] = isHeld
	end
end
function joined(node)
	if jointsOf == nil then
		jointsOf = {}
		for _, id in host.joints() do
			local joint = nodeOf(id)
			hold(get(joint, "Part0"), joint, true)
			hold(get(joint, "Part1"), joint, true)
		end
	end
	local found, seen, left = {}, { [node] = true }, { node }
	while #left > 0 do
		local at = table.remove(left)
		for joint in jointsOf[at] or {} do
			if isIn(joint, workspace) and get(joint, "Enabled") then
				local one, other = get(joint, "Part0"), get(joint, "Part1")
				local next = if one == at then other else one
				if one and other and not seen[next] and isIn(next, workspace) then
					seen[next] = true
					table.insert(found, next)
					table.insert(left, next)
				end
			end
		end
	end
	return found
end
for _, class in { "WeldConstraint", "JointInstance" } do
	for _, name in { "Part0", "Part1" } do
		of(setters, class)[name] = function(node, value, state, member)
			joined(node)
			hold(read(state, member), node, nil)
			store(state, member, value)
			hold(get(node, "Part0"), node, true)
			hold(get(node, "Part1"), node, true)
		end
	end
end

-- Casts ----------------------------------------------------------------------

local groups
local function collisionGroups()
	if groups == nil then
		groups = { { name = "Default", mask = -1 } }
		local data = host.raw(workspace[HELD].id, "CollisionGroupData")
		if data and #data >= 2 then
			groups = {}
			local count, cursor = string.byte(data, 2), 3
			for _ = 1, count do
				local id, _, mask, name
				id, _, mask, name, cursor = string.unpack("<BBi4s1", data, cursor)
				groups[id + 1] = { name = name, mask = mask }
			end
		end
	end
	return groups
end
local function groupNamed(name)
	for index, group in collisionGroups() do
		if group.name == name then
			return index, group
		end
	end
	return nil
end
local groupsChanged = 0
local function groupsCollide(one, other)
	local at, group = groupNamed(one)
	local beside = groupNamed(other) or 1
	group = if at then group else collisionGroups()[1]
	return bit32.btest(group.mask, bit32.lshift(1, beside - 1))
end
kit.groupsCollide = groupsCollide
local Groups = of(methods, "PhysicsService")
function Groups.RegisterCollisionGroup(_, name)
	if groupNamed(name) then
		error(`Could not create collision group, one with that name already exists.`, 2)
	end
	local at = 1
	while collisionGroups()[at] do
		at += 1
	end
	groups[at] = { name = name, mask = -1 }
	groupsChanged += 1
end
Groups.CreateCollisionGroup = Groups.RegisterCollisionGroup
function Groups.UnregisterCollisionGroup(_, name)
	local at = groupNamed(name)
	if at and at > 1 then
		groups[at] = nil
		groupsChanged += 1
	end
end
function Groups.IsCollisionGroupRegistered(_, name)
	return groupNamed(name) ~= nil
end
function Groups.GetRegisteredCollisionGroups()
	local list = {}
	for _, group in collisionGroups() do
		table.insert(list, { name = group.name, mask = group.mask })
	end
	return list
end
function Groups.GetMaxCollisionGroups()
	return 32
end
function Groups.CollisionGroupSetCollidable(_, one, other, collide)
	local at, first = groupNamed(one)
	local beside, second = groupNamed(other)
	if at == nil or beside == nil then
		error("Both collision groups must be valid.", 2)
	end
	local set = if collide then bit32.bor else function(mask, bit)
		return bit32.band(mask, bit32.bnot(bit))
	end
	first.mask = set(first.mask, bit32.lshift(1, beside - 1))
	second.mask = set(second.mask, bit32.lshift(1, at - 1))
	groupsChanged += 1
end
function Groups.CollisionGroupsAreCollidable(_, one, other)
	return groupsCollide(one, other)
end

local SHAPES = { WedgePart = "Wedge", CornerWedgePart = "CornerWedge" }
local function shapeName(node)
	local class = node[HELD].class
	if class.isA.Part then
		return get(node, "Shape").Name
	elseif class.isA.TriangleMeshPart then
		return "Saved"
	end
	return SHAPES[class.name] or "Block"
end
local function numbersOf(frame, size)
	local numbers = { frame:GetComponents() }
	numbers[13], numbers[14], numbers[15] = size.X, size.Y, size.Z
	return numbers
end
local isReady = false
-- Tells Renium's side what came or changed since the last cast.
local function settle()
	if isReady and staleCount == 0 then
		return
	end
	local parts = {}
	for index = 1, staleCount do
		local state = stale[index]
		state.isStale = false
		local node = nodes[state.id] or made[state.id]
		if node and not state.isLocked and not state.class.isA.Terrain then
			table.insert(parts, {
				id = state.id,
				from = state.row or 0,
				kind = shapeName(node),
				numbers = numbersOf(get(node, "CFrame"), get(node, "Size")),
				collides = get(node, "CanCollide"),
				queried = get(node, "CanQuery"),
				group = get(node, "CollisionGroup"),
			})
		end
	end
	table.clear(stale)
	staleCount = 0
	host.solids(parts)
	if not isReady and host.has_terrain() then
		kit.note("This place has Terrain, which casts and overlaps pass through without Studio.")
	end
	isReady = true
end
local plain
local function filterOf(params, kind)
	if params == nil then
		plain = plain or RaycastParams.new()
		params = plain
	elseif typeof(params) ~= kind then
		local given = if type(params) == "table" then (if next(params) == nil or params[1] ~= nil then "Array" else "Dictionary") else typeof(params)
		error(`Unable to cast {given} to {kind}`, 3)
	end
	local held = kit.fieldsOf[params]
	if held.filter == nil or held.groups ~= groupsChanged then
		for _, name in { "Margin", "SizeGradient", "Tolerance" } do
			if (held[name] or 0) ~= 0 then
				needsStudio(`{kind}.{name}`, 5)
			end
		end
		local ids, blocked = {}, {}
		for index, one in held.FilterDescendantsInstances do
			ids[index] = one[HELD].id
		end
		for _, group in collisionGroups() do
			if not groupsCollide(held.CollisionGroup, group.name) then
				table.insert(blocked, group.name)
			end
		end
		held.filter = host.filter(ids, held.FilterType == Enum.RaycastFilterType.Include, held.RespectCanCollide, held.BruteForceAllSlow, blocked)
		held.groups = groupsChanged
	end
	return held.filter
end
local resultMeta = { __type = "RaycastResult" }
function resultMeta.__index(_, key)
	error(`{key} is not a valid member of RaycastResult`, 2)
end
function resultMeta.__tostring(result)
	return `RaycastResult\{{result.Instance} @ {result.Position}; normal = {result.Normal}; material = {result.Material.Name}}`
end
local guessed = {}
local function resultOf(id, distance, at, facing, isGuessed)
	if id == nil then
		return nil
	end
	local node = nodeOf(id)
	local class = node[HELD].class.name
	if isGuessed and not guessed[node] then
		guessed[node] = true
		kit.note(`{pathOf(node)} is a {class} whose collision shape no file holds: casts met the box around it.`)
	elseif class == "TrussPart" and not guessed[class] then
		guessed[class] = true
		kit.note("Casts met the box around a TrussPart, not its bars.")
	end
	return table.freeze(setmetatable({
		Instance = node,
		Distance = distance,
		Position = at,
		Normal = facing,
		Material = get(node, "Material"),
	}, resultMeta))
end
local function needVector(value, index)
	if value == nil then
		error(`Argument {index} missing or nil`, 3)
	elseif rawType(value) ~= "vector" then
		error(`Unable to cast {if type(value) == "number" then "double" else typeof(value)} to Vector3`, 3)
	end
end
local World = of(methods, "WorldRoot")
local LONGEST_RAY = 15000
function World.Raycast(node, from, way, params)
	needVector(from, 1)
	needVector(way, 2)
	local filter = filterOf(params, "RaycastParams")
	settle()
	local far = vector.magnitude(way)
	if far > LONGEST_RAY then
		way *= LONGEST_RAY / far
	end
	return resultOf(host.ray(node[HELD].id, filter, from, way))
end
local function sweep(node, kind, given, way, params)
	needVector(way, 3)
	local far = vector.magnitude(way)
	if far > 1024 then
		error(string.format("Attempt to shapecast with distance %f. The maximum distance is 1024.", far), 3)
	end
	local filter = filterOf(params, "RaycastParams")
	settle()
	return resultOf(host.sweep(node[HELD].id, filter, kind, given, way))
end
function World.Spherecast(node, from, radius, way, params)
	needVector(from, 1)
	if radius < 0 then
		error(string.format("Invalid Radius. Must be greater than or equal to 0, got %f.", radius), 2)
	elseif radius > 256 then
		error(string.format("Attempt to spherecast with radius %f. The maximum radius is 256.000000.", radius), 2)
	end
	return sweep(node, "Ball", numbersOf(CFrame.new(from), Vector3.one * radius * 2), way, params)
end
function World.Blockcast(node, frame, size, way, params)
	local most = math.max(size.X, size.Y, size.Z)
	if most > 512 then
		error(string.format("Attempt to shapecast with side length %f. The maximum side length is 512.000000.", most), 2)
	end
	return sweep(node, "Block", numbersOf(frame, size), way, params)
end
function World.Shapecast(node, part, way, params)
	touchSolid(part[HELD])
	return sweep(node, "", part[HELD].id, way, params)
end
local function within(node, kind, given, params)
	local filter = filterOf(params, "OverlapParams")
	settle()
	local found = {}
	local most = if params then params.MaxParts else 0
	for index, id in host.within(node[HELD].id, filter, kind, given) do
		if most > 0 and index > most then
			break
		end
		found[index] = nodeOf(id)
	end
	return found
end
function World.GetPartBoundsInBox(node, frame, size, params)
	return within(node, "Block", numbersOf(frame, size), params)
end
function World.GetPartBoundsInRadius(node, at, radius, params)
	return within(node, "Ball", numbersOf(CFrame.new(at), Vector3.one * radius * 2), params)
end
function World.GetPartsInPart(node, part, params)
	touchSolid(part[HELD])
	return within(node, "", part[HELD].id, params)
end
function World.BulkMoveTo(_, parts, frames, mode)
	if #parts ~= #frames then
		error("Part list and CFrame list must be the same length", 2)
	end
	local isQuiet = mode == Enum.BulkMoveMode.FireCFrameChanged
	for index, part in parts do
		if isQuiet and part[HELD].signals == nil then
			part[HELD].values.CFrame = frames[index]
			part[HELD].isChanged = true
			touchSolid(part[HELD])
		else
			put(part, "CFrame", frames[index])
		end
	end
end

kit.classOf, kit.memberOf = classOf, memberOf
kit.HELD, kit.of, kit.methods, kit.getters, kit.setters, kit.after = HELD, of, methods, getters, setters, after
kit.isA, kit.isIn, kit.pathOf, kit.childNamed, kit.childrenOf, kit.setParent = isA, isIn, pathOf, childNamed, childrenOf, setParent
kit.tell, kit.signalOf, kit.carry, kit.fireCopies, kit.partsOf = tell, signalOf, carry, fireCopies, partsOf
