local BridgeStudioChanges = {}
local BridgeScriptDocuments = require(script.Parent.BridgeScriptDocuments)
local BridgeValueCodec = require(script.Parent.BridgeValueCodec)
local BridgeValueEquality = require(script.Parent.BridgeValueEquality)
local BridgeContent = require(script.Parent.BridgeContent)
local BridgeFollowers = require(script.Parent.BridgeFollowers)
local BridgeIdentity = require(script.Parent.BridgeIdentity)
local BridgePace = require(script.Parent.BridgePace)
local BridgeParallel = require(script.Parent.BridgeParallel)
local RbxDomModule = require(script.Parent.RbxDom)
local CHANGE_TRACKER_VERSION = 4
local CollectionService = game:GetService("CollectionService")
local Workspace = game:GetService("Workspace")
local MAX_CHANGE_LOGS_PER_SERVICE = 1024
-- The key of the one entry a service has left past that limit, after its name.
local PAST_LOG_LIMIT = "\0fullSync\0retention-limit\0"
local MAX_DIRECT_PROPERTY_CHANGES = 2048
local MAX_DIRECT_PROPERTY_BYTES = 8 * 1024 * 1024
local TRACKING_GUARD_TTL_SECONDS = 300
-- Past this many touched instances a service's answer is the whole service.
local PROOF_TOUCHED_LIMIT = 2048
-- Past this many names one instance's entry names none.
local PROOF_FIELD_LIMIT = 16
-- The same for the instances that came to a service or left it.
local PROOF_MEMBER_LIMIT = 16384
-- What a part can change without moving or resizing anything.
local PART_LOOK_FIELDS = {
	Transparency = true,
	Reflectance = true,
	Color = true,
	BrickColor = true,
	Material = true,
	MaterialVariant = true,
	CastShadow = true,
	["@attributes"] = true,
	["@tags"] = true,
}
local FLOAT32_FINGERPRINT_BUFFER = buffer.create(4)
local CAMERA_FOV_PROPERTIES = { fieldofview = true, diagonalfieldofview = true, maxaxisfieldofview = true }
-- A Decal's ColorMapContent mirrors TextureContent, so Studio signals both for one write.
local DECAL_COLOR_MAP_PROPERTIES = { colormap = true, colormapcontent = true }
-- Other views of the turn or place that is saved.
local AXIS_VIEWS = {
	axis = true, secondaryaxis = true, worldaxis = true, worldsecondaryaxis = true, primaryaxis = true, lookatposition = true,
}
local function axisViewOf(instance: Instance, loweredName: string): string?
	if not AXIS_VIEWS[loweredName] then
		return nil
	end
	return if instance.ClassName == "DragDetector" then "Orientation"
		elseif instance.ClassName == "AlignOrientation" or instance:IsA("Attachment") then "CFrame"
		else nil
end
local DESCRIPTION_PARTS = { BodyPartDescription = true, AccessoryDescription = true }
local NIL_PROPERTY_BASELINE = {}

type AllowedServices = { [string]: boolean }
type DirtySeqMap = { [string]: number }
type PropertyNameSetByClass = { [string]: { [string]: string } }
type ConnectionMap = { [Instance]: { RBXScriptConnection } }
type PropertyFingerprintMap = { [Instance]: { [string]: string } }
type AttributeConnection = RBXScriptConnection | { Disconnect: (any) -> () }
-- Slot 1 holds the shared class index; the remaining slots are captured values.
type PropertyBaselines = { any }
type PropertyPrimingPlan = { [number]: { any }, slots: { [string]: number } }
type AttributeObservation = {
	active: boolean,
	generation: number,
	connections: { [Instance]: string },
	instance: Instance?,
	attribute: string?,
}
type DirectPropertyChange = {
	service: string,
	className: string,
	pathSegments: { string },
	pathOrdinals: { number },
	scope: string,
	property: string,
	value: any,
	seq: number,
	estimatedBytes: number,
}
type StudioChangeDetails = {
	action: string?,
	reason: string?,
	className: string?,
	path: string?,
	pathSegments: { string }?,
	pathOrdinals: { number }?,
	property: string?,
	attribute: string?,
	direct: boolean?,
	fullSync: boolean?,
	valueCaptured: boolean?,
	value: any,
	instance: Instance?,
	journalValueCaptured: boolean?,
	journalValue: any,
}
type ExpectedValue = {
	value: any,
}
type ExpectedValueQueue = { ExpectedValue }
type ExpectedInstanceEvent = {
	active: boolean,
	writing: boolean?,
	fingerprint: string?,
	cameraFovProperty: string?,
	cameraFovValue: number?,
	tolerantProperty: string?,
	tolerantValue: any,
	matchParent: boolean?,
	parent: Instance?,
	parentUnchanged: boolean?,
	moved: boolean?,
}
type ExpectedInstanceEventQueue = { ExpectedInstanceEvent }
type ExpectedInstanceEvents = { [Instance]: { [string]: ExpectedInstanceEventQueue } }
type StudioChangeLog = {
	instance: Instance?,
	firstSeq: number?,
	service: string,
	action: string,
	reason: string?,
	className: string?,
	path: string?,
	pathSegments: { string }?,
	pathOrdinals: { number }?,
	property: string?,
	attribute: string?,
	direct: boolean?,
	fullSync: boolean?,
	seq: number,
}

local ROOT_PROPERTY_IGNORES: { [string]: { [string]: boolean } } = {
	Workspace = {
		currentcamera = true,
		distributedgametime = true,
	},
}

local ALWAYS_RELEVANT_PROPERTIES: { [string]: boolean } = {
	name = true,
	parent = true,
	source = true,
	collisiongroupdata = true,
	attributes = true,
	attributereplicate = true,
	attributesreplicate = true,
	attributesserialize = true,
}

local ALWAYS_IGNORED_PROPERTIES: { [string]: boolean } = {
	absoluteposition = true,
	absoluterotation = true,
	absolutesize = true,
	absolutecanvassize = true,
	absolutewindowsize = true,
	contenttext = true,
	currentangle = true,
	textbounds = true,
	textfits = true,
	assemblycenterofmass = true,
	assemblylinearvelocity = true,
	assemblyangularvelocity = true,
	assemblymass = true,
	assemblyrootpart = true,
	currentphysicalproperties = true,
	extentscframe = true,
	extentssize = true,
	receiveage = true,
	playbackloudness = true,
	timelength = true,
	isloaded = true,
	isplaying = true,
}

local FULL_SYNC_PROPERTIES: { [string]: boolean } = {
	name = true,
	parent = true,
	attributes = true,
	attributereplicate = true,
	attributesreplicate = true,
	attributesserialize = true,
}

local ATTRIBUTE_EVENT_PROPERTIES: { [string]: boolean } = {
	attributes = true,
	attributereplicate = true,
	attributesreplicate = true,
	attributesserialize = true,
}

type State = {
	started: boolean,
	persistentTracking: boolean,
	trackingGuards: { [string]: number },
	pendingEpoch: string?,
	pendingRuntimeId: string?,
	restoredPendingEpoch: string?,
	restoredPendingRuntimeId: string?,
	seq: number,
	dirtySeqByService: DirtySeqMap,
	restoredPendingServices: { [string]: boolean },
	mutationSeqByService: DirtySeqMap,
	editSeqByService: DirtySeqMap,
	checkpointSeqByService: DirtySeqMap,
	fullSyncSeqByService: DirtySeqMap,
	propertyChangesByKey: { [string]: DirectPropertyChange },
	changeLogByKey: { [string]: StudioChangeLog },
	propertyFingerprintByInstance: PropertyFingerprintMap,
	parentBaselineByInstance: { [Instance]: any },
	propertyBaselineByInstance: { [Instance]: PropertyBaselines },
	ordinalCacheByParent: { [Instance]: any },
	ordinalFrame: number,
	ordinalUnobserved: number,
	ordinalPending: Instance?,
	ordinalFrameConnection: RBXScriptConnection?,
	lastParentByInstance: { [Instance]: Instance? },
	watchedServices: { [string]: boolean },
	lazyObservedServices: { [string]: boolean },
	serviceRoots: { [string]: Instance },
	serviceNameByRoot: { [Instance]: string },
	rootConnections: { [string]: { RBXScriptConnection } },
    instanceConnections: { [Instance]: AttributeConnection },
	fallbackPropertyConnections: ConnectionMap,
	connectionServiceByInstance: { [Instance]: string },
	tagFingerprintByInstance: { [Instance]: string },
	attributeObservations: { [string]: AttributeObservation },
	itemChangedAvailable: boolean,
	tagSignalsAvailable: boolean,
	tagConnections: { [string]: { RBXScriptConnection } },
	taggedInstancesByTag: { [string]: { [Instance]: boolean } },
	arrived: Instance?,
	arrivedTags: { string },
	changeEvent: BindableEvent,
	changeSignalPending: boolean,
	waitGeneration: number,
	suppressUntil: number,
	suppressDepth: number,
	propertyNamesByClass: PropertyNameSetByClass?,
	connectedInstanceCount: number,
	conflictResolution: string,
	syncbackProperties: boolean,
	onlyCodeMode: boolean,
	changeLogCountByService: { [string]: number },
	directPropertyBytes: number,
	directPropertyCount: number,
	expectedProperties: { [string]: ExpectedValueQueue },
	expectedAttributes: { [string]: ExpectedValueQueue },
	expectedStructuralByInstance: ExpectedInstanceEvents,
	expectedInstanceProperties: ExpectedInstanceEvents,
	expectedInstanceAttributes: ExpectedInstanceEvents,
	expectedTags: ExpectedInstanceEvents,
	expectedFreshInstances: { [Instance]: boolean },
	expectedDescriptions: { [Instance]: boolean },
	written: { [Instance]: { [string]: boolean } },
	goneUnseen: { [Instance]: boolean },
	expectedGeneration: number,
	luaSourceDescendantCounts: { [Instance]: number },
	archivableByInstance: { [Instance]: boolean },
	nonArchivableCountByService: { [string]: number },
	exportInstancesByService: { [string]: { Instance } },
	changeJournal: any?,
}

local function serviceAbove(instance: Instance): Instance?
	local current: Instance? = instance
	while current ~= nil and current.Parent ~= game do
		current = current.Parent
	end
	return current
end

local function taggedInstances(): { [Instance]: boolean }
	local tagged = {}
	for _, tag in ipairs(CollectionService:GetAllTags()) do
		for _, instance in ipairs(CollectionService:GetTagged(tag)) do
			tagged[instance] = true
		end
	end
	return tagged
end

local function trim(value: string): string
	return string.gsub(value, "^%s*(.-)%s*$", "%1")
end

local function structuredPathKey(pathSegments: { string }?, pathOrdinals: { number }?): string
	if pathSegments == nil then
		return ""
	end
	local parts = table.create(#pathSegments)
	for index, segment in ipairs(pathSegments) do
		local ordinal = if pathOrdinals ~= nil then pathOrdinals[index] or 1 else 1
		parts[index] = string.format("%d:%s:%d", #segment, segment, ordinal)
	end
	return table.concat(parts, "|")
end

local function normalizeServices(rawServices: any, allowedServices: AllowedServices): { string }
	local requested = {}
	local seen = {}

	if type(rawServices) == "table" then
		local itemCount = 0
		for key, value in pairs(rawServices) do
			if type(key) ~= "number" or key % 1 ~= 0 or key < 1 or type(value) ~= "string" then
				error("Studio change services must be an array of service names")
			end
			itemCount += 1
			if not allowedServices[value] then
				error("Unsupported Studio change service: " .. value)
			end
			if not seen[value] then
				seen[value] = true
				requested[#requested + 1] = value
			end
		end
		if itemCount ~= #rawServices then
			error("Studio change services must be a dense array")
		end
	elseif type(rawServices) == "string" then
		for token in string.gmatch(rawServices, "[^,]+") do
			local serviceName = trim(token)
			if not allowedServices[serviceName] then
				error("Unsupported Studio change service: " .. serviceName)
			end
			if not seen[serviceName] then
				seen[serviceName] = true
				requested[#requested + 1] = serviceName
			end
		end
	elseif rawServices ~= nil then
		error("Studio change services must be an array or comma-separated string")
	end

	if #requested == 0 then
		if rawServices ~= nil and not (type(rawServices) == "string" and trim(rawServices) == "") then
			error("Studio change services cannot be empty")
		end
		for serviceName in pairs(allowedServices) do
			requested[#requested + 1] = serviceName
		end
	end
	table.sort(requested)
	return requested
end

function BridgeStudioChanges.create(config: { [string]: any }, allowedServices: AllowedServices)
	local snapshotSeq = 0
	local state: State = {
		started = false,
		persistentTracking = false,
		trackingGuards = {},
		pendingEpoch = nil,
		pendingRuntimeId = nil,
		restoredPendingEpoch = nil,
		restoredPendingRuntimeId = nil,
		seq = 0,
		dirtySeqByService = {},
		restoredPendingServices = {},
		mutationSeqByService = {},
		editSeqByService = {},
		checkpointSeqByService = {},
		fullSyncSeqByService = {},
		propertyChangesByKey = {},
		changeLogByKey = {},
		propertyFingerprintByInstance = setmetatable({}, { __mode = "k" }) :: any,
		parentBaselineByInstance = setmetatable({}, { __mode = "k" }) :: any,
		propertyBaselineByInstance = setmetatable({}, { __mode = "k" }) :: any,
		ordinalCacheByParent = setmetatable({}, { __mode = "k" }) :: any,
		ordinalFrame = 0,
		ordinalUnobserved = 0,
		ordinalPending = nil,
		ordinalFrameConnection = nil,
		lastParentByInstance = setmetatable({}, { __mode = "k" }) :: any,
		watchedServices = {},
		lazyObservedServices = {},
		serviceRoots = {},
		serviceNameByRoot = {},
		rootConnections = {},
		instanceConnections = {},
		fallbackPropertyConnections = {},
		connectionServiceByInstance = setmetatable({}, { __mode = "k" }) :: any,
		tagFingerprintByInstance = setmetatable({}, { __mode = "k" }) :: any,
		attributeObservations = {},
		itemChangedAvailable = false,
		tagSignalsAvailable = false,
		tagConnections = {},
		taggedInstancesByTag = {},
		-- An instance comes and goes with its tags: Studio tells of each right
		-- after the instance itself. What the last one came with is no edit.
		arrived = nil,
		arrivedTags = {},
		changeEvent = Instance.new("BindableEvent"),
		changeSignalPending = false,
		waitGeneration = 0,
		suppressUntil = 0,
		suppressDepth = 0,
		propertyNamesByClass = nil,
		connectedInstanceCount = 0,
		conflictResolution = "",
		syncbackProperties = true,
		onlyCodeMode = false,
		changeLogCountByService = {},
		directPropertyBytes = 0,
		directPropertyCount = 0,
		expectedProperties = {},
		expectedAttributes = {},
		-- These own pending operations, unlike the weak observation caches above.
		-- A native-parented child can lose its Lua wrapper during bulk insertion;
		-- retain the key until consumption/cancellation and the settle cleanup.
		expectedStructuralByInstance = {},
		expectedInstanceProperties = {},
		expectedInstanceAttributes = {},
		expectedTags = {},
		expectedFreshInstances = {},
		expectedDescriptions = {},
		written = {},
		-- Came and left again before its arrival was reported.
		goneUnseen = setmetatable({}, { __mode = "k" }) :: any,
		expectedGeneration = 0,
		luaSourceDescendantCounts = setmetatable({}, { __mode = "k" }) :: any,
		archivableByInstance = setmetatable({}, { __mode = "k" }) :: any,
		nonArchivableCountByService = {},
		exportInstancesByService = {},
		changeJournal = nil,
	}

	local api = {}
	local retiringJournals = {}
	local nativeAttributeRelay = nil
	local nativeTerrainRelay = nil
	local rawTagGeneration = 0
	local recentBulkTagExpectations: {
		[string]: {
			instances: { [Instance]: boolean },
			expiresAt: number,
		},
	} = {}
	local tagDiscoveryConnections = {}
	function api.tagGeneration(): number
		return rawTagGeneration
	end
	local function releaseTagConnections()
		for _, connection in ipairs(tagDiscoveryConnections) do
			connection:Disconnect()
		end
		table.clear(tagDiscoveryConnections)
		for _, connections in pairs(state.tagConnections) do
			for _, connection in ipairs(connections) do
				connection:Disconnect()
			end
		end
		table.clear(state.tagConnections)
		table.clear(state.taggedInstancesByTag)
		state.tagSignalsAvailable = false
	end
	local function releaseProofConnections(relay)
		for _, connection in ipairs(relay.proofConnections or {}) do
			connection:Disconnect()
		end
		relay.proofConnections = nil
	end
	function api.nativeAttributeProof(): any
		local relay = nativeAttributeRelay
		if relay == nil or not relay.nativeArmed then return nil end
		return { id = relay.notify.Name, generation = relay.attributeGeneration }
	end
	local verifiedPushProof = nil
	local bulkExpectedProperties: { [string]: { [Instance]: any } }? = nil
	-- The native proof a daemon last kept. A later proof of the same relay (a
	-- Renium edit's commit takes one) replaces the current one; this one
	-- still answers where Studio moved since it.
	local keptPushProof = nil
	-- The proof the current lease verified as it began, which the proof it
	-- retains may continue.
	local continuedPushProof = nil
	local localPushObservation = nil
	local localPushProofRequested = false
	local nextPushProof = 0
	-- What the proof observers lay to the synced service it happened in:
	-- native attribute and tag changes counted by service, and `unplaced` for
	-- what no service answers for (an instance entering a service from outside
	-- every synced one, a tag created or retired). A proof copies the counts,
	-- so a later one tells which services moved between the two.
	-- `created` is the highest creation number a proof's probe took, and `events`
	-- counts every attribute event of a service.
	local proofLedger = { attributes = {}, tags = {}, unplaced = 0, created = -1, events = {} }
	-- Own writes count too, and what comes while nothing is tracked: a copy of
	-- the service taken before is out of date.
	function api.attributeGeneration(serviceName: string): number
		return proofLedger.events[serviceName] or 0
	end
	-- `pulled` is the proof of the last pull, which answers the next one through
	-- the proofs of the pushes between them.
	local proofNotes: { [string]: any } = { pulled = nil }
	-- The last proof held before `proof`: what is noted of one is of all before.
	function proofNotes.earlier(proof): any
		local found = nil
		if keptPushProof ~= nil and keptPushProof.id < proof.id then
			found = keptPushProof
		end
		local pulled = proofNotes.pulled
		if pulled ~= nil and pulled.id < proof.id and (found == nil or found.id < pulled.id) then
			found = pulled
		end
		return found
	end
	-- The engine numbers instances as it creates them: an undo brings one back
	-- with its number, a clone takes a new one.
	function proofNotes.creationNumber(instance: any): (string?, number?)
		local ok, id = pcall(instance.GetDebugId, instance, 32)
		if not ok or type(id) ~= "string" then return nil, nil end
		local scope, number = string.match(id, "^(%d+)_(%d+)$")
		return scope, tonumber(number)
	end
	local function proofServiceOf(instance: Instance): string?
		local current = instance
		while current.Parent ~= nil and current.Parent ~= game do
			current = current.Parent
		end
		return if current.Parent == game and allowedServices[current.ClassName] then current.ClassName else nil
	end
	-- What was touched in a service since `proof`, unless that is the whole
	-- of it: `came` and `left` hold the ids of what stands there now or stood
	-- there at the proof alone, `arrivals` counts the instances that took a new
	-- place as they did, `unplaced` says that nothing told an old place, and
	-- `parted` holds the parts of the joints that left.
	function proofNotes.touched(proof, serviceName: string): any
		local touched = proof.touched[serviceName]
		if touched == nil then
			touched = { count = 0, kinds = {}, children = {}, fields = {}, came = {}, left = {}, members = 0,
				arrivals = {}, arrived = 0, unplaced = false, parted = {} }
			proof.touched[serviceName] = touched
		end
		return if touched == true then nil else touched
	end
	-- Whether nothing is left to note where instances come to a service or
	-- leave it: since `proof` and each one before it that is its whole answer.
	function proofNotes.whole(proof, serviceName: string): boolean
		while proof ~= nil do
			if proof.touched[serviceName] ~= true or not proof.pathsMoved[serviceName] then return false end
			proof = proofNotes.earlier(proof)
		end
		return true
	end
	-- Records an instance the observers saw change since `proof` was taken:
	-- `values` (it alone), `subtree` (it and everything below) or `children`
	-- (the set of its children). No instance, or more than the limit, leaves
	-- the whole service. One event costs a few table reads and one write.
	-- `field` says what of a `values` instance changed: a property's name,
	-- "@attributes" or "@tags"; without one its entry names nothing.
	local function noteTouched(proof, serviceName: string?, instance: Instance?, kind: string, field: string?)
		if proof == nil or serviceName == nil then return end
		local earlier = proofNotes.earlier(proof)
		if earlier ~= nil then
			noteTouched(earlier, serviceName, instance, kind, field)
		end
		if
			kind ~= "values"
			or instance == nil
			or field == "Name"
			or field == "Parent"
			or field == "Archivable"
			or (field == "@attributes" and instance.Name == "__Renium_SessionLock")
		then
			proof.pathsMoved[serviceName] = true
		end
		if field ~= "@terrain" and proof.changedPropsOverflow ~= nil and proof.changedPropsOverflow[serviceName] ~= true then
			local isAttrField = field == "@attributes"
				and instance ~= nil
				and instance.Name ~= "__Renium_SessionLock"
				and instance ~= Workspace.CurrentCamera
			local isTagField = type(field) == "string" and string.sub(field, 1, 5) == "@tag:" and #field > 5
			local isPlainPropField = type(field) == "string"
				and field ~= ""
				and string.sub(field, 1, 1) ~= "@"
				and field ~= "Name"
				and field ~= "Parent"
				and field ~= "Archivable"
			if kind == "values" and instance ~= nil and (isPlainPropField or isAttrField or isTagField) then
				local className = instance.ClassName
				local trackField = field :: string
				local props = proof.changedProps[serviceName]
				if props == nil then
					proof.changedProps[serviceName] = {
						count = 1,
						names = { [trackField] = true },
						pairCount = 1,
						byClass = { [className] = { [trackField] = true } },
					}
				else
					local overflow = false
					if not props.names[trackField] then
						if props.count >= 32 then
							overflow = true
						else
							props.count += 1
							props.names[trackField] = true
						end
					end
					if not overflow then
						local byClass = props.byClass[className]
						if byClass == nil then
							if props.pairCount >= 256 then
								overflow = true
							else
								props.pairCount += 1
								props.byClass[className] = { [trackField] = true }
							end
						elseif not byClass[trackField] then
							if props.pairCount >= 256 then
								overflow = true
							else
								props.pairCount += 1
								byClass[trackField] = true
							end
						end
					end
					if overflow then
						proof.changedPropsOverflow[serviceName] = true
						proof.changedProps[serviceName] = nil
					end
				end
			else
				proof.changedPropsOverflow[serviceName] = true
				proof.changedProps[serviceName] = nil
			end
		end
		if instance == nil then
			proof.touched[serviceName] = true
			return
		end
		local touched = proofNotes.touched(proof, serviceName)
		if touched == nil then return end
		if kind == "values" then
			local touchedField = if field == "@terrain"
				then "SmoothGrid"
				elseif type(field) == "string" and string.sub(field, 1, 5) == "@tag:" then "@tags"
				else field
			local fields = touched.fields[instance]
			if touchedField == nil or fields == false or fields ~= nil and fields.count >= PROOF_FIELD_LIMIT and not fields.names[touchedField] then
				touched.fields[instance] = false
			elseif fields == nil then
				touched.fields[instance] = { count = 1, names = { [touchedField] = true } }
			elseif not fields.names[touchedField] then
				fields.count += 1
				fields.names[touchedField] = true
			end
		end
		local kinds = if kind == "children" then touched.children else touched.kinds
		local previous = kinds[instance]
		if previous == kind or previous == "subtree" then return end
		if previous == nil then
			touched.count += 1
			if touched.count > PROOF_TOUCHED_LIMIT then
				proof.touched[serviceName] = true
				return
			end
		end
		kinds[instance] = kind
	end
	-- Records that an instance came to a service or left it.
	function proofNotes.member(proof, serviceName: string, instance: Instance, came: boolean)
		local earlier = proofNotes.earlier(proof)
		if earlier ~= nil then
			proofNotes.member(earlier, serviceName, instance, came)
		end
		local touched = proofNotes.touched(proof, serviceName)
		if touched == nil then return end
		local scope, number = proofNotes.creationNumber(instance)
		if number == nil or touched.members >= PROOF_MEMBER_LIMIT then
			proof.touched[serviceName] = true
			return
		end
		local id = `{scope}_{number}`
		local before, now = if came then touched.left else touched.came, if came then touched.came else touched.left
		if before[id] then
			before[id] = nil
			touched.members -= 1
		elseif not now[id] then
			now[id] = true
			touched.members += 1
		end
		if not came and (instance:IsA("WeldConstraint") or instance:IsA("JointInstance")) then
			for _, part in { (instance :: any).Part0, (instance :: any).Part1 } do
				touched.parted[part] = true
			end
		end
	end
	function proofNotes.unplaced(proof, serviceName: string)
		local earlier = proofNotes.earlier(proof)
		if earlier ~= nil then
			proofNotes.unplaced(earlier, serviceName)
		end
		local touched = proofNotes.touched(proof, serviceName)
		if touched ~= nil then
			touched.unplaced = true
		end
		proof.pathsMoved[serviceName] = true
	end
	-- Records that an instance took a new place, or another name where it
	-- stood, unless one above it did.
	function proofNotes.standing(proof, serviceName: string, instance: Instance, arrived: boolean): boolean
		local earlier = proofNotes.earlier(proof)
		if earlier ~= nil then
			proofNotes.standing(earlier, serviceName, instance, arrived)
		end
		proof.pathsMoved[serviceName] = true
		local touched = proofNotes.touched(proof, serviceName)
		if touched == nil then return true end
		if arrived then
			touched.arrived += 1
			touched.arrivals[instance] = touched.arrived
		end
		local above = instance.Parent
		while above ~= nil and above ~= game do
			if touched.kinds[above] == "subtree" then return false end
			above = above.Parent
		end
		noteTouched(proof, serviceName, instance, "subtree")
		return true
	end
	local function proofById(id: any)
		if verifiedPushProof ~= nil and verifiedPushProof.id == id then return verifiedPushProof end
		if keptPushProof ~= nil and keptPushProof.id == id then return keptPushProof end
		return if proofNotes.pulled ~= nil and proofNotes.pulled.id == id then proofNotes.pulled else nil
	end
	local function releaseLocalPushObservation()
		if localPushObservation == nil then return end
		state.trackingGuards[localPushObservation.guardId] = nil
		releaseProofConnections(localPushObservation)
		localPushObservation = nil
		verifiedPushProof, proofNotes.pulled = nil, nil
	end
	local function proofDocuments(services: { string }): any
		-- A document may close while Studio is retiring its script editor.
		local ok, documents = pcall(BridgeScriptDocuments.unsaved)
		if not ok then return nil end
		for instance in pairs(documents) do
			local service = proofServiceOf(instance)
			if service == nil or table.find(services, service) == nil then
				documents[instance] = nil
			end
		end
		return documents
	end
	local function matchesPushState(proof): (boolean, string?)
		if proof.localObservation ~= nil then
			if proof.localObservation ~= localPushObservation or not state.started or state.onlyCodeMode
				or not state.itemChangedAvailable then
				return false, "local observation ended"
			end
			if proof.camera ~= Workspace.CurrentCamera or proof.cameraGeneration ~= localPushObservation.cameraGeneration then
				return false, "viewport attributes changed"
			end
			for service, entry in pairs(proof.attributes) do
				local observation = api.attributeObservation(service)
				if observation ~= entry.observation or observation.generation ~= entry.generation then
					return false, "attributes changed"
				end
			end
		else
			local attributes = api.nativeAttributeProof()
			if attributes == nil then return false, "native observation ended" end
			if attributes.id ~= proof.attributes.id or attributes.generation ~= proof.attributes.generation then
				return false, "attributes changed"
			end
		end
		if proof.tags ~= rawTagGeneration then return false, "tags changed" end
		for service, generation in pairs(proof.generations) do
			local current, lastChange = config.exportProofGeneration(service)
			if current ~= generation then
				return false, `{service} {lastChange or "properties or hierarchy"} changed`
			end
		end
		local documents = proofDocuments(proof.services)
		if documents == nil then return false, "script editor documents unavailable" end
		for instance, source in pairs(documents) do
			if proof.documents[instance] ~= source then return false, "script editor buffer changed" end
		end
		for instance, source in pairs(proof.documents) do
			if documents[instance] ~= source then return false, "script editor buffer changed" end
		end
		return true, nil
	end
	local function proofTerrain(required: boolean): string?
		if not required then return "" end
		if config.captureTerrainProof == nil then return nil end
		-- Terrain voxel writes have no ordinary property event. Native
		-- serialization can fail or yield while the DataModel is closing.
		local ok, digest = pcall(config.captureTerrainProof)
		return if ok then digest else nil
	end
	function api.capturePushProof(deferTerrainProof: boolean?): (number?, string?)
		if config.exportProofGeneration == nil or CollectionService.TagAdded == nil or CollectionService.TagRemoved == nil then
			return nil, "proof observers unavailable"
		end
		local relay = nativeAttributeRelay
		local localObservation = nil
		if api.nativeAttributeProof() == nil then
			-- Without a native relay the local attribute subscriptions count.
			-- Keep their exact observation epochs, not the filtered Live Sync
			-- dirty counts.
			if not localPushProofRequested or not state.started or state.onlyCodeMode or not state.itemChangedAvailable then
				local nativeReason = if nativeAttributeRelay == nil then "native relay missing"
					elseif not nativeAttributeRelay.nativeArmed then "native relay disarmed"
					else "native proof unavailable"
				return nil, `full local observation unavailable ({nativeReason}, started={state.started}, tracking={next(state.trackingGuards) ~= nil})`
			end
			if localPushObservation == nil then
				localPushObservation = { services = table.clone(state.watchedServices), cameraGeneration = 0,
					guardId = "push-proof-" .. tostring(nextPushProof + 1) }
			end
			relay = localPushObservation
			localObservation = relay
			relay.services = table.clone(state.watchedServices)
			if relay.camera ~= Workspace.CurrentCamera then
				releaseProofConnections(relay)
				relay.camera = Workspace.CurrentCamera
			end
		end
		-- Studio reports the last writes of a push while its Terrain is
		-- serialized, so everything else is read after that.
		local terrainRequired = relay.services.Workspace == true
		local terrainPending = deferTerrainProof == true and terrainRequired
		api.quiet.look()
		local terrain = if terrainPending then nil else proofTerrain(terrainRequired)
		if terrain == nil and not terrainPending then return nil, "Terrain proof unavailable" end
		local attributes = if localObservation == nil then api.nativeAttributeProof() else {}
		if attributes == nil then return nil, "native proof unavailable" end
		if localObservation ~= nil then
			for service in pairs(relay.services) do
				local observation = api.attributeObservation(service)
				if observation == nil then return nil, `{service} attribute observation unavailable` end
				attributes[service] = { observation = observation, generation = observation.generation }
			end
		end
		if relay.proofConnections == nil then
			relay.proofConnections = {}
			-- The active camera is deliberately excluded from ordinary sync
			-- listeners, but its authored attributes are part of the export.
			if localObservation ~= nil and Workspace.CurrentCamera ~= nil then
				table.insert(relay.proofConnections, Workspace.CurrentCamera.AttributeChanged:Connect(function()
					relay.cameraGeneration += 1
					local observation = state.attributeObservations.Workspace
					if observation and observation.active then
						observation.generation += 1
						observation.instance = relay.camera
					end
					noteTouched(verifiedPushProof or proofNotes.pulled, "Workspace", relay.camera, "values", "@attributes")
					config.invalidateRuntimeExportCache("Workspace")
				end))
			end
		end
		local services, generations = {}, {}
		for service in pairs(relay.services) do
			services[#services + 1] = service
			generations[service] = config.exportProofGeneration(service)
		end
		local documents = proofDocuments(services)
		if documents == nil then return nil, "script editor documents unavailable" end
		local proof = { attributes = attributes, services = services, generations = generations, documents = documents,
			tags = rawTagGeneration, terrainRequired = terrainRequired,
			terrain = terrain, terrainPending = if terrainPending then true else nil,
			terrainColors = config.terrainProof.colors(),
			localObservation = localObservation, camera = Workspace.CurrentCamera, cameraGeneration = relay.cameraGeneration,
			attributeServices = table.clone(proofLedger.attributes), tagServices = table.clone(proofLedger.tags),
			unplaced = proofLedger.unplaced }
		local matches, reason = matchesPushState(proof)
		if not matches then return nil, reason end
		-- The attributes a push wrote, which the relay reports after this.
		proof.written = if localObservation == nil and bulkExpectedProperties ~= nil
			then bulkExpectedProperties["@attributes"] else nil
		nextPushProof += 1
		proof.id = nextPushProof
		-- The instances touched since this proof, and those that left a synced
		-- service since it: one entering a service again is a move, not an
		-- arrival from outside.
		proof.touched = {}
		proof.pathsMoved = {}
		proof.changedProps = {}
		proof.changedPropsOverflow = {}
		proof.departed = setmetatable({}, { __mode = "k" })
		-- An instance created after this proof numbers above a probe made now.
		-- The numbers must rise from proof to proof, or no arrival is new.
		local made, probe = pcall(Instance.new, "Folder")
		local scope, number = nil, nil
		if made then
			scope, number = proofNotes.creationNumber(probe)
		end
		if number ~= nil and number > proofLedger.created then
			proof.createdScope, proof.createdAfter = scope, number
		end
		proofLedger.created = math.max(proofLedger.created, number or proofLedger.created)
		verifiedPushProof = proof
		return proof.id, nil
	end
	-- A proof continues another when one observation ran under both and what
	-- no event tracks (Terrain voxels, open script buffers, the viewport
	-- camera's attributes) is as the other saw it.
	local function continuesPushProof(previous, proof): boolean
		if previous.terrainPending == true or proof.terrainPending == true then return false end
		if previous.terrain ~= proof.terrain or previous.localObservation ~= proof.localObservation then return false end
		for instance, source in pairs(previous.documents) do
			if proof.documents[instance] ~= source then return false end
		end
		for instance, source in pairs(proof.documents) do
			if previous.documents[instance] ~= source then return false end
		end
		if proof.localObservation == nil then return previous.attributes.id == proof.attributes.id end
		if previous.camera ~= proof.camera or previous.cameraGeneration ~= proof.cameraGeneration then return false end
		for service, entry in pairs(previous.attributes) do
			local current = proof.attributes[service]
			if current == nil or current.observation ~= entry.observation then return false end
		end
		return true
	end
	function api.finishPushProofTerrain(id: any): boolean
		local proof = verifiedPushProof
		if proof == nil or proof.id ~= id or proof.terrainPending ~= true then
			return false
		end
		local terrain = proofTerrain(proof.terrainRequired)
		if terrain == nil then return false end
		local matches = matchesPushState(proof)
		if not matches then return false end
		proof.terrain = terrain
		proof.terrainPending = false
		return true
	end
	function api.verifyPushProof(id: any, deferTerrainProof: boolean?): (boolean, string?)
		local proof = verifiedPushProof
		if proof == nil or proof.id ~= id then
			return false, if proofById(id) ~= nil then "a later proof followed it" else "proof retired"
		end
		api.quiet.look()
		local matches, reason = matchesPushState(proof)
		if not matches then return false, reason end
		if deferTerrainProof == true and proof.terrainPending == true then
			return true, nil
		end
		local terrain = proofTerrain(proof.terrainRequired)
		if terrain == nil then return false, "Terrain unavailable" end
		if proof.terrainPending == true then
			local stillMatches, stillReason = matchesPushState(proof)
			if not stillMatches then return false, stillReason end
			proof.terrain = terrain
			proof.terrainPending = nil
			return true, nil
		end
		if terrain ~= proof.terrain then return false, "Terrain changed" end
		return matchesPushState(proof)
	end
	-- What a later proof of `proof`'s observation would hold, read now. Only
	-- observers that outlive tracking feed it once tracking stops: export
	-- generations, the native relay, its tag and buffer listeners, Terrain.
	local function proofStateNow(proof, skipTerrainIfWorkspaceOverflow: boolean?)
		local observation = proof.localObservation
		local current = { attributes = api.nativeAttributeProof(), generations = {}, unplaced = proofLedger.unplaced,
			attributeServices = proofLedger.attributes, tagServices = proofLedger.tags,
			documents = proofDocuments(proof.services), camera = Workspace.CurrentCamera }
		if observation ~= nil then
			local observing = observation == localPushObservation and state.started and not state.onlyCodeMode
				and state.itemChangedAvailable
			current.localObservation = if observing then observation else false
			current.cameraGeneration = observation.cameraGeneration
			current.attributes = {}
			for service in pairs(proof.attributes) do
				local now = api.attributeObservation(service)
				current.attributes[service] = if now then { observation = now, generation = now.generation } else nil
			end
		end
		for _, service in ipairs(proof.services) do
			current.generations[service] = config.exportProofGeneration(service)
		end
		local skipTerrain = skipTerrainIfWorkspaceOverflow == true
			and proof.touched ~= nil
			and proof.touched.Workspace == true
			and current.generations.Workspace ~= proof.generations.Workspace
		current.terrainSkipped = skipTerrain
		current.terrain = if skipTerrain then nil else proofTerrain(proof.terrainRequired)
		return current
	end
	-- The services `current`, a later state of the same observation, differs
	-- from `proof` in, with the instances whose open buffers or voxels differ.
	-- Nil and why where a part no service answers for changed or the
	-- observation ended.
	local function proofDifference(proof, current): (any, any, any, boolean?)
		if proof.terrainPending == true then return nil, "Terrain proof pending" end
		if proof.unplaced == nil then return nil, "the proof predates service answers" end
		if current.localObservation ~= proof.localObservation then return nil, "local observation ended" end
		if current.unplaced ~= proof.unplaced then
			return nil, "an instance entered a service from outside the synced ones, or a tag was created or retired"
		end
		if current.documents == nil then return nil, "script editor documents unavailable" end
		if current.terrain == nil and current.terrainSkipped ~= true then return nil, "Terrain unavailable" end
		local differs, laid, nonProp = {}, {}, {}
		if proof.localObservation == nil then
			if current.attributes == nil or current.attributes.id ~= proof.attributes.id then return nil, "native observation ended" end
			for service, count in pairs(current.attributeServices) do
				if proof.attributeServices[service] ~= count then
					differs[service] = true
				end
			end
		else
			for service, entry in pairs(proof.attributes) do
				local now = current.attributes[service]
				if now == nil or now.observation ~= entry.observation then return nil, `{service} attribute observation ended` end
				if now.generation ~= entry.generation then
					differs[service] = true
				end
			end
			if current.camera ~= proof.camera or current.cameraGeneration ~= proof.cameraGeneration then
				differs.Workspace = true
				nonProp.Workspace = true
			end
		end
		for service, count in pairs(current.tagServices) do
			if proof.tagServices[service] ~= count then
				differs[service] = true
			end
		end
		for service, generation in pairs(proof.generations) do
			if current.generations[service] ~= generation then
				differs[service] = true
			end
		end
		-- A buffer belongs to the service its script stands in; one that left
		-- every service changed that service's structure as it left.
		for _, sides in ipairs({ { proof.documents, current.documents }, { current.documents, proof.documents } }) do
			for instance, source in pairs(sides[1]) do
				local service = if sides[2][instance] ~= source then proofServiceOf(instance) else nil
				if service ~= nil then
					differs[service] = true
					nonProp[service] = true
					laid[instance] = service
				end
			end
		end
		local terrainDiffers = current.terrainSkipped == true or current.terrain ~= proof.terrain
		if current.terrainSkipped ~= true and current.terrain ~= proof.terrain then
			differs.Workspace = true
			if Workspace.Terrain ~= nil then
				laid[Workspace.Terrain] = "Workspace"
			end
		end
		if terrainDiffers and config.terrainProof.colors() ~= proof.terrainColors then
			noteTouched(proof, "Workspace", Workspace.Terrain, "values", "MaterialColors")
		end
		return differs, laid, nonProp, terrainDiffers
	end
	-- The answer for the services `proof` differs in: each with the instances
	-- touched since the proof, by where they stand now, or "whole".
	local function proofScopeAnswer(proof, differs, laid, nonProp, terrainDiffers): { [string]: any }
		local changedProperties = {}
		local changedClassProps = {}
		local terrainOnlyWorkspace = false
		for service in pairs(differs) do
			if
				proof.pathsMoved[service] ~= true
				and (proof.changedPropsOverflow == nil or proof.changedPropsOverflow[service] ~= true)
				and (nonProp == nil or nonProp[service] ~= true)
			then
				local hasClass = false
				if proof.changedProps ~= nil and proof.changedProps[service] ~= nil then
					local names = {}
					for name in pairs(proof.changedProps[service].names) do
						names[#names + 1] = name
					end
					table.sort(names)
					if #names > 0 then
						changedProperties[service] = names
					end
					local classMap = {}
					for className, fieldMap in pairs(proof.changedProps[service].byClass) do
						local fields = {}
						for fieldName in pairs(fieldMap) do
							fields[#fields + 1] = fieldName
						end
						table.sort(fields)
						if #fields > 0 then
							classMap[className] = fields
							hasClass = true
						end
					end
					if hasClass then
						changedClassProps[service] = classMap
					end
				end
				if service == "Workspace" and terrainDiffers == true and not hasClass then
					terrainOnlyWorkspace = true
				end
			end
		end
		for instance, service in pairs(laid) do
			noteTouched(proof, service, instance, "values", if instance == Workspace.Terrain then "@terrain" else nil)
		end
		-- Studio moves a package's link with no event on it: an entry of anything
		-- in a package names nothing.
		local packaged = {}
		local function inPackage(instance: any): boolean
			local above = instance
			while above.Parent ~= nil and above.Parent ~= game do
				if packaged[above] == nil then
					packaged[above] = above:FindFirstChildOfClass("PackageLink") ~= nil
				end
				if packaged[above] then
					return true
				end
				above = above.Parent
			end
			return false
		end
		-- Scaling a model resizes its parts and changes the model's stored
		-- scale with no event on the model: an entry naming Size under a model
		-- names nothing.
		local function scaled(instance: any, fields: any): boolean
			if fields.names.Size ~= true then
				return false
			end
			local above = instance.Parent
			while above ~= nil and above.Parent ~= nil and above.Parent ~= game do
				if above:IsA("Model") then
					return true
				end
				above = above.Parent
			end
			return false
		end
		-- An instance that left the service since stands nowhere in it.
		local function placed(service: string, instance: Instance, kind: string, paths: any): any
			local segments, ordinals = nil, nil
			if proofServiceOf(instance) == service then
				segments, ordinals = BridgeIdentity.getRefPathParts(instance, paths)
			end
			return if segments == nil then nil else { pathSegments = segments, pathOrdinals = ordinals, kind = kind }
		end
		local services, touched, valuesOnly = {}, {}, {}
		for service in pairs(differs) do
			services[#services + 1] = service
			local entries = proof.touched[service]
			local list = {}
			local kinds = if type(entries) == "table" then table.clone(entries.kinds) else {}
			-- What changed of an instance, by name. The look of a part changes
			-- nothing else; what follows anything else, or a joint that is gone,
			-- is named beside it.
			local named, followed = {}, { parts = 0, named = {} }
			for instance, kind in pairs(kinds) do
				local fields = if kind == "values" then entries.fields[instance] else nil
				local sure = fields and select(2, pcall(scaled, instance, fields)) == false
				if sure then
					for name in pairs(fields.names) do
						if PART_LOOK_FIELDS[name] == nil then
							local ok, all = pcall(BridgeFollowers.name, followed, instance, fields.names, PROOF_TOUCHED_LIMIT)
							sure = ok and all
							break
						end
					end
				end
				named[instance] = if sure then table.clone(fields.names) else nil
			end
			for part in pairs(if type(entries) == "table" then entries.parted else {}) do
				if proofServiceOf(part) == service and not BridgeFollowers.name(followed, part, {}, PROOF_TOUCHED_LIMIT) then
					-- One that names nothing already stands for the whole service.
					kinds[part] = kinds[part] or "values"
					named[part] = nil
					break
				end
			end
			for instance, names in pairs(followed.named) do
				if kinds[instance] == nil then
					kinds[instance] = "values"
					named[instance] = table.clone(names)
				elseif named[instance] ~= nil then
					for name in pairs(names) do
						named[instance][name] = true
					end
				end
			end
			-- One alone counts the siblings ahead of it faster than all of them.
			local paths = if next(kinds, next(kinds)) ~= nil then BridgeIdentity.newPathSnapshot() else nil
			for instance, kind in pairs(kinds) do
				local entry = placed(service, instance, kind, paths)
				if entry ~= nil then
					-- With the instance's identity a pull may then capture it alone.
					local names = named[instance]
					local ok, debugId = pcall(instance.GetDebugId, instance, 32)
					if names and ok and type(debugId) == "string" and select(2, pcall(inPackage, instance)) == false then
						local properties = {}
						for name in pairs(names) do
							if string.sub(name, 1, 1) ~= "@" then
								properties[#properties + 1] = name
							end
						end
						table.sort(properties)
						entry.debugId = debugId
						entry.properties = properties
						entry.attributes = names["@attributes"] == true
						entry.tags = names["@tags"] == true
					elseif kind == "subtree" and ok then
						entry.debugId = debugId
						entry.parentDebugId = instance.Parent:GetDebugId(32)
						entry.arrived = entries.arrivals[instance]
					end
					list[#list + 1] = entry
				end
			end
			if type(entries) == "table" then
				for instance in pairs(entries.children) do
					list[#list + 1] = placed(service, instance, "children", paths)
				end
				local function members(kind: string, ids: { [string]: boolean })
					local entry = { pathSegments = { service }, pathOrdinals = { 1 }, kind = kind, debugIds = {} }
					for id in pairs(ids) do
						entry.debugIds[#entry.debugIds + 1] = id
					end
					list[#list + 1] = entry
				end
				if next(entries.came) ~= nil then
					members("came", entries.came)
				end
				if entries.unplaced or next(entries.left) ~= nil then
					members(if entries.unplaced then "left" else "gone", entries.left)
				end
			end
			touched[service] = if #list == 0 then "whole" else list
			if entries ~= nil and proof.pathsMoved[service] ~= true then
				valuesOnly[service] = true
			end
		end
		table.sort(services)
		return {
			services = services,
			touched = touched,
			valuesOnly = valuesOnly,
			changedProperties = changedProperties,
			changedClassProps = changedClassProps,
			terrainDiffers = terrainDiffers == true,
			terrainOnlyWorkspace = terrainOnlyWorkspace,
			expectedTerrainDigest = if proof.terrainRequired
					and type(proof.terrain) == "string"
					and proof.terrain ~= ""
				then proof.terrain
				else nil,
		}
	end
	-- An instance entering a service from outside every synced one may be one
	-- another service's reference named while it was away, which that
	-- service's store then holds as no value; no service answers for it. One
	-- created since the proof cannot be: nothing referred to it before it
	-- existed, and a reference set since moved its holder's service.
	local function noteStructure(serviceName: string, instance: Instance, included: boolean?, added: boolean)
		if included == false then return end
		local proof = verifiedPushProof or proofNotes.pulled
		if not added then
			if proof == nil then return end
			if proofNotes.whole(proof, serviceName) then
				proof.departed[instance] = serviceName
				return
			end
			-- Where Studio defers its signals an instance stands in its new
			-- place by now, or in none.
			local parent = instance.Parent
			if parent == nil or proofServiceOf(parent) ~= serviceName then
				proofNotes.unplaced(proof, serviceName)
			elseif not proof.departed[parent] then
				noteTouched(proof, serviceName, parent, "children")
			end
			proof.departed[instance] = serviceName
			proofNotes.member(proof, serviceName, instance, false)
			return
		end
		local moved = proof ~= nil and proof.departed[instance] ~= nil
		local new = false
		if not moved and proof ~= nil and proof.createdAfter ~= nil then
			local scope, number = proofNotes.creationNumber(instance)
			new = scope == proof.createdScope and number ~= nil and number > proof.createdAfter
		end
		if not moved and not new then
			proofLedger.unplaced += 1
		end
		if proof == nil then return end
		if proofNotes.whole(proof, serviceName) then
			proof.departed[instance] = nil
			return
		end
		if proof.departed[instance] == serviceName then
			proofNotes.unplaced(proof, serviceName)
		end
		proof.departed[instance] = nil
		proofNotes.member(proof, serviceName, instance, true)
		if proofNotes.standing(proof, serviceName, instance, true) and (moved or new) then
			noteTouched(proof, serviceName, instance.Parent, "children")
		end
	end
	-- The export observers report each export-relevant property change. A
	-- rename moves the paths below its instance, and Archivable decides
	-- whether it is exported: both change its parent's children. A Parent
	-- change within a service has no old parent to name.
	function api.noteExportChange(serviceName: string, instance: Instance, propertyName: any)
		local proof = verifiedPushProof or proofNotes.pulled
		if proof == nil then return end
		local property = string.lower(tostring(propertyName))
		if property == "parent" then
			if proofServiceOf(instance) ~= serviceName then return end
			local touched = proofNotes.touched(proof, serviceName)
			if touched == nil then return end
			local scope, number = proofNotes.creationNumber(instance)
			if not touched.came[`{scope}_{number}`] then
				proofNotes.unplaced(proof, serviceName)
			end
			proofNotes.standing(proof, serviceName, instance, true)
		elseif (property == "name" or property == "archivable") and instance.Parent ~= game then
			noteTouched(proof, serviceName, instance.Parent, "children")
			if property == "name" and proofServiceOf(instance) == serviceName then
				proofNotes.standing(proof, serviceName, instance, false)
			elseif property == "archivable" then
				noteTouched(proof, serviceName, instance, "values", "Archivable")
			end
		else
			noteTouched(proof, serviceName, instance, "values", tostring(propertyName))
		end
	end
	-- The services Studio differs from proof `id` in now, read without
	-- tracking, or why it cannot say.
	function api.pushProofScope(id: any, skipTerrainIfWorkspaceOverflow: boolean?): { [string]: any }
		local proof = proofById(id)
		if proof == nil then return { unknown = "proof retired" } end
		local differs, laid, nonProp, terrainDiffers =
			proofDifference(proof, proofStateNow(proof, skipTerrainIfWorkspaceOverflow))
		if differs == nil then return { unknown = laid } end
		return proofScopeAnswer(proof, differs, laid, nonProp, terrainDiffers)
	end
	local nativeAttributeConnection = { Disconnect = function(_self: any) end }
	-- Native receipts already retain initial parent identities. Materialize a
	-- separate baseline only when that object actually receives a Parent event.
	local nativeParentReceipts = {}
	local incomingNotes: { [Instance]: { [string]: string } } = {}
	local function nativeInitialParent(instance: Instance): Instance?
		local serviceName = state.connectionServiceByInstance[instance]
		for index = #nativeParentReceipts, 1, -1 do
			local instances = nativeParentReceipts[index][serviceName]
			if instances and instances[instance] then return instances[instance] end
		end
		return nil
	end
	local function nativeIncomingTree(instance: Instance): boolean
		if #nativeParentReceipts == 0 then return false end
		local current: Instance? = instance
		local depth = 0
		while current ~= nil and current ~= game and depth < 256 do
			for index = #nativeParentReceipts, 1, -1 do
				for _, instances in pairs(nativeParentReceipts[index]) do
					if instances[current] then return true end
				end
			end
			current = current.Parent
			depth += 1
		end
		return false
	end
	local promoteAttributeConnection: (Instance) -> ()
	local ensureTracking: ({ string }, boolean?) -> ()
	local materializeLazyService: (string, { [Instance]: boolean }?) -> ()
	local materializeAllLazyServices: () -> ()
	local serviceSignals: { [string]: { connections: { RBXScriptConnection }, added: ((Instance, boolean?) -> ())?, removing: ((Instance) -> ())? } } = {}
	local propertySignal: RBXScriptConnection? = nil
	local exportStructureObserver: ((string, Instance) -> boolean?)? = nil
	local exportPropertyObserver: ((Instance, any) -> ())? = nil
	local exportPropertyRelevant: ((string, string) -> boolean)? = nil
	local activeBulkWrite: { any }? = nil
	local bulkSideEffectObserved = false
	local canonicalBulkPropByClass: { [string]: { [string]: string } } = {}
	local rawPropIgnoredByClass: { [string]: { [string]: boolean } } = {}
	local propertyReadNamesByClass: { [string]: { [string]: string } } = {}
	local propertyCacheKeysByClass: { [string]: { [string]: string } } = {}
	local propertyPrimingPlansByClass: { [string]: PropertyPrimingPlan } = {}
	local valuePropertySignalNamesByClass: { [string]: { string } } = {}
	local propertyEventRelevanceByClass: { [string]: { [string]: boolean } } = {}
	local leasedWaits: { [BindableEvent]: { leaseId: string, cancel: () -> () } } = {}
	local luaSourceClasses = config.LUA_SOURCE_CLASS
	local rebuildExportInstances
	local prepareParentObservers
	local releaseJournalObservers
	local stopTracking
	local changeIdentityByInstance = setmetatable({}, { __mode = "k" })
	local nextChangeIdentity = 0
	local pendingView = nil
	local reportedSeq = 0
	local persistPendingServices

	local function changeIdentity(instance: Instance): string
		local identity = changeIdentityByInstance[instance]
		if identity == nil then
			nextChangeIdentity += 1
			identity = tostring(nextChangeIdentity)
			changeIdentityByInstance[instance] = identity
		end
		return identity
	end

	local function pendingChanges()
		if pendingView ~= nil then
			return pendingView
		end
		local changes = {}
		local counts = {}
		local discard = {}
		for key, entry in pairs(state.changeLogByKey) do
			local instance = entry.instance
			local prefix = entry.service .. "\0"
			local identity = if instance ~= nil then changeIdentity(instance) .. "\0" else nil
			local added = if identity ~= nil then state.changeLogByKey[prefix .. "added\0" .. identity] else nil
			local removed = if identity ~= nil then state.changeLogByKey[prefix .. "removed\0" .. identity] else nil
			-- Retain the records internally until acknowledgment: an earlier snapshot
			-- may still commit the addition, in which case its deletion becomes pending.
			local cancelled = added ~= nil and removed ~= nil
				and (added.firstSeq or added.seq) > 0
				and (added.firstSeq or added.seq) < (removed.firstSeq or removed.seq)
				and added.seq < removed.seq
			if not cancelled then
				changes[#changes + 1] = entry
				counts[entry.service] = (counts[entry.service] or 0) + 1
			elseif (added.firstSeq or added.seq) > reportedSeq then
				-- No command could have captured this addition. Forget the cancelled
				-- records now instead of accumulating them during rapid insert/delete.
				discard[#discard + 1] = key
			end
		end
		local cleared = false
		for _, key in ipairs(discard) do
			local serviceName = state.changeLogByKey[key].service
			state.changeLogByKey[key] = nil
			state.changeLogCountByService[serviceName] -= 1
			if state.changeLogCountByService[serviceName] == 0 then
				state.dirtySeqByService[serviceName] = nil
				state.fullSyncSeqByService[serviceName] = nil
				cleared = true
			end
		end
		if cleared then
			persistPendingServices()
		end
		for serviceName in pairs(state.dirtySeqByService) do
			if (state.changeLogCountByService[serviceName] or 0) == 0 then
				counts[serviceName] = 1
			end
		end
		pendingView = { changes = changes, counts = counts }
		return pendingView
	end

	local function advanceService(serviceName: string, byEngine: boolean?)
		state.seq += 1
		state.mutationSeqByService[serviceName] = state.seq
		state.checkpointSeqByService[serviceName] = state.seq
		if not byEngine then
			state.editSeqByService[serviceName] = state.seq
		end
	end

	persistPendingServices = function()
		local services = {}
		for serviceName in pairs(state.dirtySeqByService) do
			services[#services + 1] = serviceName
		end
		table.sort(services)
		state.pendingEpoch = config.savePendingStudioChanges(services, state.pendingEpoch)
		state.pendingRuntimeId = if state.pendingEpoch ~= nil then config.bridgeRuntimeId else nil
	end

	local function clearRestoredPendingService(serviceName: string)
		state.restoredPendingServices[serviceName] = nil
		if next(state.restoredPendingServices) == nil then
			state.restoredPendingEpoch = nil
			state.restoredPendingRuntimeId = nil
		end
	end

	local pending = config.loadPendingStudioChanges()
	if type(pending) == "table" and type(pending.services) == "table" then
		state.pendingEpoch = pending.epoch
		state.pendingRuntimeId = pending.runtimeId
		state.restoredPendingEpoch = pending.epoch
		state.restoredPendingRuntimeId = pending.runtimeId
		for _, serviceName in pending.services do
			if type(serviceName) == "string" and allowedServices[serviceName] then
				advanceService(serviceName)
				state.dirtySeqByService[serviceName] = state.seq
				state.restoredPendingServices[serviceName] = true
				state.fullSyncSeqByService[serviceName] = state.seq
				state.changeLogByKey[serviceName .. "\0restored"] = {
					service = serviceName, action = "fullSync", path = serviceName,
					reason = "pending changes restored after reconnect", fullSync = true, seq = state.seq,
				}
				state.changeLogCountByService[serviceName] = 1
			end
		end
	end

	local function isSuppressed(): boolean
		return state.suppressDepth > 0 or os.clock() < state.suppressUntil
	end

	local function expectedPathKey(
		serviceName: string,
		pathSegments: { string }?,
		pathOrdinals: { number }?,
		name: string?
	): string
		return serviceName .. "\0" .. structuredPathKey(pathSegments, pathOrdinals) .. "\0" .. tostring(name or "")
	end

	local function expectedValuesEqual(left: any, right: any): boolean
		if type(left) == "number" or type(right) == "number" then
			return BridgeValueCodec.numbersEqual(left, right)
		end
		if type(left) ~= type(right) then
			return false
		end
		if type(left) ~= "table" then
			return left == right
		end
		for key, value in pairs(left) do
			if not expectedValuesEqual(value, right[key]) then
				return false
			end
		end
		for key in pairs(right) do
			if left[key] == nil then
				return false
			end
		end
		return true
	end

	local function isExpectedChange(serviceName: string, details: StudioChangeDetails?): boolean
		if not isSuppressed() or type(details) ~= "table" then
			return false
		end
		local action = tostring(details.action or "")
		local keyName = if action == "attribute" then details.attribute else details.property
		local key = expectedPathKey(serviceName, details.pathSegments, details.pathOrdinals, keyName)
		if details.valueCaptured ~= true then
			return false
		end
		local expectedValues = if action == "attribute"
			then state.expectedAttributes
			else if action == "property" then state.expectedProperties else nil
		if expectedValues == nil then
			return false
		end
		local queue = expectedValues[key]
		if queue == nil then
			return false
		end
		for index, expected in ipairs(queue) do
			if expectedValuesEqual(expected.value, details.value) then
				table.remove(queue, index)
				if #queue == 0 then
					expectedValues[key] = nil
				end
				return true
			end
		end
		return false
	end

	local stableValueString: (any, number?) -> string
	local expectedPropertyFingerprint: (Instance, string, any) -> string?
	local primeExpectedProperty: (Instance, string) -> ()

	local function consumeExpectedInstanceEvent(
		target: ExpectedInstanceEvents,
		instance: Instance,
		action: string,
		fingerprint: string?,
		parent: Instance?
	): (boolean, ExpectedInstanceEvent?)
		if not isSuppressed() then
			return false
		end
		local expected = target[instance]
		local queue = if expected ~= nil then expected[action] else nil
		if queue == nil then
			return false
		end
		local index = 1
		while index <= #queue do
			local event = queue[index]
			if not event.active then
				table.remove(queue, index)
			elseif
				(if event.cameraFovProperty
					then BridgeValueEquality.valuesEqual((instance :: any)[event.cameraFovProperty], event.cameraFovValue)
					elseif event.tolerantProperty
					then BridgeValueEquality.valuesEqual((instance :: any)[event.tolerantProperty], event.tolerantValue)
					else event.writing or event.fingerprint == nil or event.fingerprint == fingerprint)
				and (not event.matchParent or event.parent == parent)
			then
				event.active = false
				table.remove(queue, index)
				if #queue == 0 then
					expected[action] = nil
					if not next(expected) then
						target[instance] = nil
					end
				end
				return true, event
			else
				index += 1
			end
		end
		if #queue == 0 then
			expected[action] = nil
			if not next(expected) then
				target[instance] = nil
			end
		end
		return false
	end

	local function expectInstanceEvent(
		target: ExpectedInstanceEvents,
		instance: Instance,
		action: string,
		fingerprint: string?,
		matchParent: boolean?,
		parent: Instance?
	): ExpectedInstanceEvent
		local expected = target[instance]
		if expected == nil then
			expected = {}
			target[instance] = expected
		end
		local queue = expected[action]
		if queue == nil then
			queue = {}
			expected[action] = queue
		end
		local event = {
			active = true,
			fingerprint = fingerprint,
			matchParent = matchParent,
			parent = parent,
		}
		queue[#queue + 1] = event
		return event
	end

	local function expectDescription(instance: Instance?)
		if instance ~= nil and instance.ClassName == "HumanoidDescription" then
			state.expectedDescriptions[instance] = true
		end
	end

	function api.expectParentChange(instance: Instance, nextParent: Instance?, serializedInsertion: boolean?)
		BridgeParallel.allowLongRun()
		expectDescription(nextParent or instance.Parent)
		local tokens = {}
		local wasInDataModel = instance:IsDescendantOf(game)
		local willBeInDataModel = nextParent ~= nil and (nextParent == game or nextParent:IsDescendantOf(game))
		-- Within one service only the Parent property changes: nothing leaves or
		-- enters the service, however much stands below.
		local staysInService = wasInDataModel and willBeInDataModel
			and serviceAbove(instance) == serviceAbove(nextParent :: Instance)
		if not wasInDataModel and willBeInDataModel and state.changeJournal ~= nil then
			state.changeJournal.inserted[instance] = true
		end
		local instances = {}
		-- Detached payload wrappers never emit service structural signals.
		-- Keep the root Parent expectation below for still-connected deferred observers.
		if not staysInService and (wasInDataModel or willBeInDataModel) then
			instances[1] = instance
			for _, descendant in ipairs(instance:GetDescendants()) do
				instances[#instances + 1] = descendant
			end
		end
		for _, target in ipairs(instances) do
			if not wasInDataModel and willBeInDataModel then
				state.expectedFreshInstances[target] = true
			end
			if wasInDataModel then
				tokens[#tokens + 1] =
					expectInstanceEvent(state.expectedStructuralByInstance, target, "removed", nil, false, nil)
			end
			if willBeInDataModel then
				local expectedParent = if target == instance then nextParent else target.Parent
				local token = expectInstanceEvent(state.expectedStructuralByInstance, target, "added", nil, true, expectedParent)
				-- Attaching a root does not change its descendants' sibling order.
				-- Preserve that cache across the resulting DescendantAdded fan-out.
				token.parentUnchanged = target ~= instance
				token.moved = wasInDataModel
				tokens[#tokens + 1] = token
			end
		end
		-- DescendantAdded connects a newly parented instance before Roblox may emit its
		-- deferred Parent change. Register this expectation even while the instance is
		-- detached so Renium cannot mistake its own create for a Studio edit.
		tokens[#tokens + 1] = expectInstanceEvent(state.expectedInstanceProperties, instance, "parent",
			expectedPropertyFingerprint(instance, "Parent", nextParent), false, nil)
		local token = { tokens = tokens }
		if not wasInDataModel and willBeInDataModel and not state.onlyCodeMode then
			prepareParentObservers(instances, nextParent, token, serializedInsertion)
		elseif wasInDataModel and not willBeInDataModel and state.changeJournal ~= nil then
			prepareParentObservers(instances, nil, token)
		end
		return token
	end

	-- Studio keeps how a HumanoidDescription looks in children: where a value
	-- is written it adds, changes and removes them, and the values follow them.
	local function followsDescription(instance: Instance): boolean
		local description = instance.Parent or state.lastParentByInstance[instance]
		return description ~= nil and state.expectedDescriptions[description] == true and isSuppressed()
	end

	function api.expectPropertyEvent(instance: Instance, propertyName: string, value: any)
		api.noteWriting(instance)
		expectDescription(if DESCRIPTION_PARTS[instance.ClassName] then instance.Parent else instance)
		propertyName = RbxDomModule.getContentPropertyAliases(instance.ClassName)[string.lower(propertyName)] or propertyName
		if string.lower(propertyName) == "enabled" and instance:IsA("BaseScript") and type(value) == "boolean" then
			return api.expectPropertyEvent(instance, "Disabled", not value)
		end
		if string.lower(propertyName) == "ignoreguiinset" and instance:IsA("ScreenGui") and type(value) == "boolean" then
			local current = (instance :: ScreenGui).ScreenInsets
			local insets = if not value then Enum.ScreenInsets.CoreUISafeInsets
				elseif current == Enum.ScreenInsets.CoreUISafeInsets then Enum.ScreenInsets.DeviceSafeInsets else current
			return api.expectPropertyEvent(instance, "ScreenInsets", insets)
		end
		if string.lower(propertyName) == "brickcolor" and instance:IsA("BasePart") and typeof(value) == "BrickColor" then
			return api.expectPropertyEvent(instance, "Color", value.Color)
		end
		if instance.ClassName == "Camera" and CAMERA_FOV_PROPERTIES[string.lower(propertyName)] and type(value) == "number" then
			-- FOV setters round through the engine's projection. Match the requested
			-- field using the same equality as write verification, not exact hashes.
			primeExpectedProperty(instance, "FieldOfView")
			local token = expectInstanceEvent(state.expectedInstanceProperties, instance, "fieldofview", nil, false, nil)
			token.cameraFovProperty = propertyName
			token.cameraFovValue = value
			return token
		end
		local linkedTime = if instance.ClassName ~= "Lighting" then nil
			elseif string.lower(propertyName) == "timeofday" then "ClockTime"
			elseif string.lower(propertyName) == "clocktime" then "TimeOfDay"
			else nil
		if linkedTime then
			-- Lighting keeps the time of day as one value under two names: a
			-- write to either changes the other, with the value Studio derives.
			primeExpectedProperty(instance, propertyName)
			primeExpectedProperty(instance, linkedTime)
			return { tokens = {
				expectInstanceEvent(
					state.expectedInstanceProperties,
					instance,
					string.lower(propertyName),
					expectedPropertyFingerprint(instance, propertyName, value),
					false,
					nil
				),
				expectInstanceEvent(state.expectedInstanceProperties, instance, string.lower(linkedTime), nil, false, nil),
			} }
		end
		if instance.ClassName == "UICorner" and propertyName == "CornerRadius" then
			local tokens = {}
			for _, name in { "TopLeftRadius", "TopRightRadius", "BottomLeftRadius", "BottomRightRadius" } do
				tokens[#tokens + 1] = api.expectPropertyEvent(instance, name, value)
			end
			return { tokens = tokens }
		end
		if typeof(value) == "CFrame" then
			-- The engine re-derives a written CFrame, so its change event carries
			-- a value that differs from the request by f32 noise. Match the live
			-- value with the same equality as write verification.
			primeExpectedProperty(instance, propertyName)
			local token = expectInstanceEvent(state.expectedInstanceProperties, instance, string.lower(propertyName), nil, false, nil)
			token.tolerantProperty = propertyName
			token.tolerantValue = value
			return token
		end
		primeExpectedProperty(instance, propertyName)
		return expectInstanceEvent(
			state.expectedInstanceProperties,
			instance,
			string.lower(propertyName),
			expectedPropertyFingerprint(instance, propertyName, value),
			false,
			nil
		)
	end

	do
		local NONE_BESIDE = {}
		local writings = 0
		-- Once this thread is through and no setter ran since the last look, so that
		-- all signals of the last one came, also in a place that defers them.
		local function forgetWritten(count: number)
			task.defer(function()
				if count == writings then
					writings, state.written = 0, {}
				else
					forgetWritten(writings)
				end
			end)
		end

		-- Called ahead of a setter: what else it changes of `instance` is no edit:
		-- the value `beside`, a view of what it writes, or one that raises an event
		-- and is not known to have changed.
		function api.noteWriting(instance: Instance, beside: string?)
			local names = state.written[instance] or NONE_BESIDE
			if beside ~= nil and not names[beside] then
				names = table.clone(names)
				names[beside] = true
			end
			state.written[instance] = names
			api.quiet.wrote(instance)
			writings += 1
			if writings == 1 then
				forgetWritten(0) -- the setter is yet to run, and its signals come after the first look
			end
		end
	end

	function api.expectAttributeEvent(instance: Instance, attributeName: string, value: any)
		-- Own post-apply writes need the ordinary per-attribute expectations.
		promoteAttributeConnection(instance)
		return expectInstanceEvent(
			state.expectedInstanceAttributes,
			instance,
			attributeName,
			stableValueString(value),
			false,
			nil
		)
	end

	function api.expectTagChange(instance: Instance, tag: string, added: boolean)
		local action = (if added then "added:" else "removed:") .. tag
		return {
			tokens = {
				expectInstanceEvent(state.expectedTags, instance, action, nil, false, nil),
				expectInstanceEvent(state.expectedTags, instance, "property", nil, false, nil),
			},
		}
	end

	function api.cancelExpectedEvent(token: any)
		if type(token) ~= "table" then
			return
		end
		if token.complete then
			token.complete(true)
		end
		if type(token.tokens) == "table" then
			for _, child in ipairs(token.tokens) do
				api.cancelExpectedEvent(child)
			end
			return
		end
		token.active = false
	end

	function api.serviceGeneration(serviceName: string): number
		return state.mutationSeqByService[serviceName] or 0
	end

	-- The generation of the last change that Studio did not make by itself.
	function api.editGeneration(serviceName: string): number
		return state.editSeqByService[serviceName] or 0
	end

	function api.describeJournalChange(serviceName: string): string
		local journal = state.changeJournal
		for _, record in ipairs(if journal then journal.records else {}) do
			if record.services[serviceName] then
				local fields = {}
				for name, entry in pairs(record.properties) do
					fields[#fields + 1] = if entry.captured and entry.value == nil then name .. "=nil" else name
				end
				for name in pairs(record.attributes) do
					fields[#fields + 1] = "attribute " .. name
				end
				if record.structural then
					fields[#fields + 1] = "hierarchy"
				end
				if record.tagsChanged then
					fields[#fields + 1] = "tags"
				end
				if record.attributesSnapshot then
					fields[#fields + 1] = "attributes"
				end
				local path = table.concat(record.pathSegments or { record.instance.Name }, ".")
				local origin = if journal.detachedInstances[record.instance] then "detached original"
					else if nativeInitialParent(record.instance) then "native incoming" else "live"
				local notes = incomingNotes[record.instance]
				if notes ~= nil then
					for name in pairs(record.properties) do
						if notes[name] ~= nil then
							fields[#fields + 1] = `{name}[{notes[name]}]`
						end
					end
				end
				return `{path} ({table.concat(fields, ", ")}; {origin})`
			end
		end
		local latest
		for _, change in pairs(state.changeLogByKey) do
			if change.service == serviceName and (latest == nil or change.seq > latest.seq) then
				latest = change
			end
		end
		return if latest then `{latest.path or serviceName}: {latest.reason or latest.action}` else "no retained event"
	end

	function api.checkpointGeneration(serviceName: string): number
		return state.checkpointSeqByService[serviceName] or 0
	end

	function api.isTracking(serviceName: string): boolean
		return state.started and state.watchedServices[serviceName] == true
	end

	function api.trackedServiceRoot(instance: Instance): Instance?
		local serviceName = state.connectionServiceByInstance[instance]
		local root = if serviceName then state.serviceRoots[serviceName] else nil
		-- Parent changes can precede deferred connection updates. Never return
		-- the former service after a move or while an object is detached.
		return if root ~= nil and instance:IsDescendantOf(root) then root else nil
	end

	function api.attributeObservation(serviceName: string): AttributeObservation?
		if not api.isTracking(serviceName) or state.onlyCodeMode then
			return nil
		end
		if not (nativeAttributeRelay ~= nil and nativeAttributeRelay.ready and nativeAttributeRelay.services[serviceName] == true) then
			materializeLazyService(serviceName)
		end
		local observation = state.attributeObservations[serviceName]
		if observation == nil or not observation.active then
			observation = { active = true, generation = 0, connections = state.connectionServiceByInstance }
			state.attributeObservations[serviceName] = observation
		end
		return observation
	end

	function api.hasNonArchivable(serviceName: string): boolean?
		-- Native commit can invalidate before deferred structural signals run.
		-- Refresh both views together instead of consulting an older count.
		if state.onlyCodeMode or api.exportInstances(serviceName) == nil then
			return nil
		end
		return (state.nonArchivableCountByService[serviceName] or 0) > 0
	end

	function api.exportInstances(serviceName: string): { Instance }?
		if not api.isTracking(serviceName) then
			return nil
		end
		local instances = state.exportInstancesByService[serviceName]
		if instances == nil then
			instances = rebuildExportInstances(state.serviceRoots[serviceName], serviceName)
		end
		return instances
	end

	function api.beginChangeJournal(transactionId: string, services: { string })
		if state.changeJournal ~= nil then
			error("Another Studio change journal is already active")
		end
		local included = {}
		for _, serviceName in ipairs(services) do
			included[serviceName] = true
		end
		state.changeJournal = {
			id = transactionId,
			services = included,
			records = {},
			recordsByInstance = {},
			detachedInstances = {},
			inserted = {},
		}
	end

	function api.drainChangeJournal(transactionId: string): { any }
		local journal = state.changeJournal
		if journal == nil then
			return {}
		end
		if journal.id ~= transactionId then
			error("Studio change journal does not match the active transaction")
		end
		if journal.nativeAdditions ~= nil then
			error("Native import creation receipt is still pending")
		end
		local records = journal.records
		journal.records = {}
		journal.recordsByInstance = {}
		return records
	end

	function api.finishChangeJournal(transactionId: string): { any }
		local retired = retiringJournals[transactionId]
		if retired == nil then
			-- Detach active ownership before fallible observer cleanup. A retry
			-- owns the old records/observers without touching a newer journal.
			api.finishNativeImportObservations(transactionId, nil)
			retired = { records = api.drainChangeJournal(transactionId), journal = state.changeJournal }
			retiringJournals[transactionId] = retired
			state.changeJournal = nil
		end
		if retired.journal ~= nil then
			releaseJournalObservers(retired.journal)
			retired.journal = nil
		end
		if state.changeJournal == nil and not state.persistentTracking and next(state.trackingGuards) == nil then
			stopTracking()
		end
		retiringJournals[transactionId] = nil
		return retired.records
	end

	function api.retireChangeJournal(transactionId: string): { any }
		-- Ownership changed. Hand off local records/observers without replay,
		-- native receipt processing or touching a newer active journal.
		local journal = state.changeJournal
		if journal ~= nil and journal.id == transactionId then
			retiringJournals[transactionId] = { records = journal.records, journal = journal }
			state.changeJournal = nil
		end
		local retired = retiringJournals[transactionId]
		return if retired then retired.records else {}
	end

	function api.expireChangeJournal(transactionId: string)
		-- Retention expiry relinquishes only this journal's local ownership.
		-- A newer journal may already own some of its detached observers.
		local retired = retiringJournals[transactionId]
		local journal = if retired then retired.journal else nil
		if state.changeJournal ~= nil and state.changeJournal.id == transactionId then
			journal = state.changeJournal
			state.changeJournal = nil
		end
		retiringJournals[transactionId] = nil
		if journal ~= nil then
			releaseJournalObservers(journal)
		end
	end

	local function clearPropertyChangesForService(serviceName: string)
		for key, change in pairs(state.propertyChangesByKey) do
			if change.service == serviceName then
				state.directPropertyBytes = math.max(0, state.directPropertyBytes - (change.estimatedBytes or 0))
				state.directPropertyCount = math.max(0, state.directPropertyCount - 1)
				state.propertyChangesByKey[key] = nil
			end
		end
	end

	local function clearChangeLogsForService(serviceName: string)
		pendingView = nil
		for key, change in pairs(state.changeLogByKey) do
			if change.service == serviceName then
				state.changeLogByKey[key] = nil
			end
		end
		state.changeLogCountByService[serviceName] = 0
	end

	local function signalChange()
		state.changeEvent:Fire(state.seq)
	end

	local function heldOnlyByRetainedProofs(): boolean
		if not state.started or state.persistentTracking or state.changeJournal ~= nil
			or next(state.trackingGuards) == nil then
			return false
		end
		local relay, observation = nativeAttributeRelay, localPushObservation
		for guardId in pairs(state.trackingGuards) do
			if not (relay ~= nil and relay.cached and relay.retainedGuardId == guardId)
				and not (observation ~= nil and observation.cached and observation.guardId == guardId) then
				return false
			end
		end
		return true
	end

	-- Tracking that only retained proofs hold ends at the first outside change
	-- that breaks the proof, as their guards' expiry would end it, so Studio's
	-- further edits run untracked. The proof's own observers keep reading.
	local function releaseRetainedHold()
		if not heldOnlyByRetainedProofs() then return end
		if verifiedPushProof ~= nil and matchesPushState(verifiedPushProof) then return end
		table.clear(state.trackingGuards)
		releaseLocalPushObservation()
		stopTracking()
	end

	local function signalTrackedChange()
		if state.changeSignalPending then
			return
		end
		state.changeSignalPending = true
		task.defer(function()
			state.changeSignalPending = false
			releaseRetainedHold()
			if state.started then
				signalChange()
			end
		end)
	end

	local function hasPendingChanges(services: { string }): boolean
		local counts = pendingChanges().counts
		for _, serviceName in ipairs(services) do
			if state.dirtySeqByService[serviceName] ~= nil and counts[serviceName] ~= nil then
				return true
			end
		end
		return type(config.hasNewsForEditor) == "function" and config.hasNewsForEditor()
			or type(config.hasLiveSyncLockNews) == "function" and config.hasLiveSyncLockNews()
	end

	local function setWaiting(waits: boolean)
		if config.watchdog ~= nil then
			config.watchdog.setWaiting(waits)
		end
	end

	local function waitForDirtyServices(services: { string }, waitSeconds: number?, leaseId: string?): (boolean, boolean)
		local duration = tonumber(waitSeconds) or 0
		if duration <= 0 then
			return hasPendingChanges(services), false
		end
		if hasPendingChanges(services) then
			return true, false
		end
		duration = math.min(duration, 25)
		local waitGeneration = state.waitGeneration

		local wakeEvent = Instance.new("BindableEvent")
		local done = false
		local timedOut = false
		local cancelled = false
		if leaseId then
			leasedWaits[wakeEvent] = { leaseId = leaseId, cancel = function()
				cancelled = true
				wakeEvent:Fire("cancel")
			end }
		end
		local deadline = os.clock() + duration
		local connection = state.changeEvent.Event:Connect(function()
			if not done then
				wakeEvent:Fire("change")
				task.defer(function()
					if not done then
						wakeEvent:Fire("change")
					end
				end)
			end
		end)
		task.spawn(function()
			while not done and os.clock() < deadline do
				task.wait(math.min(1, deadline - os.clock()))
				api.noteCollisionGroups()
				api.quiet.glance()
			end
			if not done then
				timedOut = true
				wakeEvent:Fire("timeout")
			end
		end)

		setWaiting(true)
		while
			state.started
			and state.waitGeneration == waitGeneration
			and not cancelled
			and not timedOut
			and os.clock() < deadline
			and not hasPendingChanges(services)
		do
			wakeEvent.Event:Wait()
		end
		setWaiting(false)

		done = true
		leasedWaits[wakeEvent] = nil
		connection:Disconnect()
		wakeEvent:Destroy()
		return hasPendingChanges(services), cancelled or state.waitGeneration ~= waitGeneration
	end

	local function pathToString(pathSegments: { string }?): string?
		if pathSegments == nil or #pathSegments == 0 then
			return nil
		end
		return table.concat(pathSegments, ".")
	end

	local function recordChange(serviceName: string, requiresFullSync: boolean, details: StudioChangeDetails?)
		pendingView = nil
		local entry: StudioChangeLog = {
			service = serviceName,
			action = if requiresFullSync then "fullSync" else "property",
			seq = state.seq,
			fullSync = requiresFullSync,
		}
		if details ~= nil then
			entry.instance = details.instance
			entry.action = details.action or entry.action
			entry.reason = details.reason
			entry.className = details.className
			entry.path = details.path
			entry.pathSegments = details.pathSegments
			entry.pathOrdinals = details.pathOrdinals
			entry.property = details.property
			entry.attribute = details.attribute
			entry.direct = details.direct
			entry.fullSync = if details.fullSync ~= nil then details.fullSync else entry.fullSync
		end
		if entry.path == nil then
			entry.path = pathToString(entry.pathSegments) or serviceName
		end
		local structuredKey = structuredPathKey(entry.pathSegments, entry.pathOrdinals)
		local pathKey = if entry.instance ~= nil then changeIdentity(entry.instance)
			else if structuredKey == "" then entry.path or serviceName else structuredKey
		local key = serviceName
			.. "\0"
			.. entry.action
			.. "\0"
			.. tostring(pathKey)
			.. "\0"
			.. tostring(entry.property or entry.attribute or "")
		local previous = state.changeLogByKey[key]
		entry.firstSeq = if previous ~= nil then previous.firstSeq or previous.seq else entry.seq
		if state.changeLogByKey[key] == nil then
			local retainedCount = state.changeLogCountByService[serviceName] or 0
			if retainedCount >= MAX_CHANGE_LOGS_PER_SERVICE then
				pendingChanges()
				pendingView = nil
				retainedCount = state.changeLogCountByService[serviceName] or 0
				if state.dirtySeqByService[serviceName] == nil then
					state.dirtySeqByService[serviceName] = state.seq
					if requiresFullSync then
						state.fullSyncSeqByService[serviceName] = state.seq
					end
					persistPendingServices()
				end
			end
			if retainedCount >= MAX_CHANGE_LOGS_PER_SERVICE then
				clearChangeLogsForService(serviceName)
				clearPropertyChangesForService(serviceName)
				state.fullSyncSeqByService[serviceName] = state.seq
				entry = {
					service = serviceName,
					action = "fullSync",
					reason = "change log retention limit reached",
					path = serviceName,
					fullSync = true,
					seq = state.seq,
				}
				key = serviceName .. PAST_LOG_LIMIT
			end
			state.changeLogCountByService[serviceName] = (state.changeLogCountByService[serviceName] or 0) + 1
		end
		state.changeLogByKey[key] = entry
	end

	local function isIncoming(place: Instance?): boolean
		local incoming = place
		while incoming ~= nil and not state.changeJournal.inserted[incoming] do
			incoming = incoming.Parent
		end
		return incoming ~= nil or place ~= nil and nativeIncomingTree(place)
	end

	-- Studio finishes a character it was just given by itself, some frames
	-- after the insertion: it joins, moves and paints the limbs, replaces the
	-- welds of the accessories, adds an Animator and updates the description.
	-- What changes in there meanwhile is pulled later and ends no transaction,
	-- whose rollback would remove the character with the change. So is a joint
	-- to an accessory that arrives in a character that already stands.
	function api.isInIncomingCharacter(instance: Instance?): boolean
		if state.changeJournal == nil or instance == nil then
			return false
		end
		local current = instance.Parent or state.lastParentByInstance[instance] or nativeInitialParent(instance)
		if not isIncoming(current)
			and not (instance:IsA("JointInstance") and (isIncoming(instance.Part0) or isIncoming(instance.Part1))) then
			return false
		end
		while current ~= nil and current:FindFirstChildOfClass("Humanoid") == nil do
			current = current.Parent
		end
		return current ~= nil
	end

	local function recordJournalChange(serviceName: string, details: StudioChangeDetails?): boolean
		local journal = state.changeJournal
		local instance = if details ~= nil then details.instance else nil
		if journal == nil or not journal.services[serviceName] or instance == nil or typeof(instance) ~= "Instance" then
			return false
		end
		local record = journal.recordsByInstance[instance]
		if record == nil then
			record = {
				instance = instance,
				service = serviceName,
				services = { [serviceName] = true },
				properties = {},
				attributes = {},
			}
			journal.recordsByInstance[instance] = record
			journal.records[#journal.records + 1] = record
		else
			record.services = record.services or { [record.service] = true }
			record.services[serviceName] = true
		end
		if details.pathSegments ~= nil and #details.pathSegments > 0 then
			record.pathSegments = table.clone(details.pathSegments)
			record.pathOrdinals = table.clone(details.pathOrdinals or {})
		end
		local action = tostring(details.action or "")
		if action == "property" and details.property ~= nil then
			record.properties[details.property] = {
				captured = details.journalValueCaptured == true,
				value = details.journalValue,
			}
		elseif action == "attribute" and details.attribute ~= nil then
			record.attributes[details.attribute] = {
				captured = details.journalValueCaptured == true,
				value = details.journalValue,
			}
		elseif action == "attributes" then
			-- Native Attributes reports the object, not the individual key. Capture
			-- the event-time map, including deletions, without priming every object.
			record.attributesSnapshot = details.journalValue
			table.clear(record.attributes)
		elseif action == "tag" then
			record.tagsChanged = true
		elseif action == "added" or action == "removed" then
			record.structural = true
		end
		return true
	end

	local function markDirty(serviceName: string?, details: StudioChangeDetails?)
		if not state.started or serviceName == nil or not allowedServices[serviceName] then
			return
		end
		if isExpectedChange(serviceName, details) then
			return
		end
		local byEngine = details ~= nil and api.isInIncomingCharacter(details.instance)
		if not byEngine then
			recordJournalChange(serviceName, details)
		end
		local wasDirty = state.dirtySeqByService[serviceName] ~= nil
		advanceService(serviceName, byEngine)
		state.dirtySeqByService[serviceName] = state.seq
		clearRestoredPendingService(serviceName)
		state.fullSyncSeqByService[serviceName] = state.seq
		clearPropertyChangesForService(serviceName)
		recordChange(serviceName, true, details)
		if not wasDirty then
			persistPendingServices()
		end
		-- One Studio operation can fire structural, property, and attribute callbacks
		-- back-to-back. Wake the daemon after that callback turn so it exports the
		-- complete operation atomically.
		signalTrackedChange()
	end

	function api.beginNativeImportObservations(transactionId: string, untaggedClasses: { [string]: boolean }?, wholeReplacedServices: { [string]: boolean }?)
		local journal = state.changeJournal
		if journal == nil or journal.id ~= transactionId or journal.nativeAdditions ~= nil then
			error("Native import observation requires its exclusive editor transaction")
		end
		local additions = {}
		local fastInclusion = {}
		local includedClasses = {}
		local directServices = {}
		local directConnect = nativeAttributeRelay ~= nil and nativeAttributeRelay.ready and state.itemChangedAvailable
		for serviceName in pairs(journal.services) do
			local isDirect = directConnect
				and nativeAttributeRelay ~= nil
				and nativeAttributeRelay.services[serviceName] == true
			local isWholeReplace = wholeReplacedServices ~= nil and wholeReplacedServices[serviceName] == true
			if not isDirect or isWholeReplace then
				materializeLazyService(serviceName)
			end
			additions[serviceName] = {}
			includedClasses[serviceName] = {}
			directServices[serviceName] = isDirect
			local service = state.serviceRoots[serviceName]
			if type(config.exportInclusionUnder) == "function" and service ~= nil then
				local included = config.exportInclusionUnder(serviceName, service)
				if included ~= nil then
					fastInclusion[serviceName] = included
				end
			end
		end
		journal.nativeAdditions = additions
		journal.nativeUntaggedClasses = untaggedClasses
		journal.nativeFastInclusion = fastInclusion
		journal.nativeIncludedClasses = includedClasses
		journal.nativeDirectService = directServices
		journal.nativeCurrentCamera = Workspace.CurrentCamera
		journal.nativeDirtyExportServices = {}
		journal.nativeDirectConnect = directConnect
		nativeParentReceipts[#nativeParentReceipts + 1] = additions
	end

	local function directPropertyKey(
		serviceName: string,
		pathSegments: { string },
		pathOrdinals: { number },
		scope: string,
		propertyName: string
	): string
		return serviceName
			.. "\0"
			.. structuredPathKey(pathSegments, pathOrdinals)
			.. "\0"
			.. scope
			.. "\0"
			.. propertyName
	end

	local function directChangeLogKey(
		serviceName: string,
		instance: Instance,
		action: string,
		name: string
	): string
		return serviceName .. "\0" .. action .. "\0" .. changeIdentity(instance) .. "\0" .. name
	end

	local function removeQueuedDirectChange(
		instance: Instance,
		serviceName: string,
		pathSegments: { string },
		pathOrdinals: { number },
		scope: string,
		name: string
	)
		local key = directPropertyKey(serviceName, pathSegments, pathOrdinals, scope, name)
		local previous = state.propertyChangesByKey[key]
		if previous ~= nil then
			state.directPropertyBytes = math.max(0, state.directPropertyBytes - (previous.estimatedBytes or 0))
			state.directPropertyCount = math.max(0, state.directPropertyCount - 1)
			state.propertyChangesByKey[key] = nil
		end
		local logKey = directChangeLogKey(serviceName, instance, scope, name)
		if state.changeLogByKey[logKey] ~= nil then
			pendingView = nil
			state.changeLogByKey[logKey] = nil
			state.changeLogCountByService[serviceName] =
				math.max(0, (state.changeLogCountByService[serviceName] or 0) - 1)
		end
		if state.fullSyncSeqByService[serviceName] ~= nil then
			return
		end
		for _, change in pairs(state.propertyChangesByKey) do
			if change.service == serviceName then
				return
			end
		end
		for _, change in pairs(state.changeLogByKey) do
			if change.service == serviceName then
				return
			end
		end
		if state.dirtySeqByService[serviceName] ~= nil then
			state.dirtySeqByService[serviceName] = nil
			clearRestoredPendingService(serviceName)
			persistPendingServices()
		end
	end

	local function canTrackDirectProperty(propertyName: string): boolean
		return not FULL_SYNC_PROPERTIES[string.lower(propertyName)]
	end

	local function encodeDirectValue(value: any): (boolean, any)
		local valueType = type(value)
		if value == nil then
			return true, nil
		elseif valueType == "boolean" or valueType == "string" then
			return true, value
		elseif valueType == "number" then
			return true, BridgeValueCodec.encodeNumber(value)
		end
		local robloxType = typeof(value)
		if robloxType == "Vector2" then
			local components = BridgeValueCodec.encodeComponents(value.X, value.Y)
			return true, { _type = "Vector2", x = components[1], y = components[2] }
		elseif robloxType == "Vector3" then
			local components = BridgeValueCodec.encodeComponents(value.X, value.Y, value.Z)
			return true, { _type = "Vector3", x = components[1], y = components[2], z = components[3] }
		elseif robloxType == "UDim" then
			local components = BridgeValueCodec.encodeComponents(value.Scale, value.Offset)
			return true, { _type = "UDim", scale = components[1], offset = components[2] }
		elseif robloxType == "UDim2" then
			local components =
				BridgeValueCodec.encodeComponents(value.X.Scale, value.X.Offset, value.Y.Scale, value.Y.Offset)
			return true,
				{
					_type = "UDim2",
					xScale = components[1],
					xOffset = components[2],
					yScale = components[3],
					yOffset = components[4],
				}
		elseif robloxType == "Color3" then
			local components = BridgeValueCodec.encodeComponents(value.R, value.G, value.B)
			return true, { _type = "Color3", r = components[1], g = components[2], b = components[3] }
		elseif robloxType == "BrickColor" then
			return true, { _type = "BrickColor", number = value.Number }
		elseif robloxType == "CFrame" then
			return true, { _type = "CFrame", components = BridgeValueCodec.encodeComponents(value:GetComponents()) }
		elseif robloxType == "EnumItem" then
			return true, { _type = "EnumItem", enumType = tostring(value.EnumType), name = value.Name }
		end
		return false, nil
	end

	local function encodeDirectPropertyValue(instance: Instance, propertyName: string): (boolean, any)
		local ok, value = pcall(function()
			return (instance :: any)[propertyName]
		end)
		if not ok then
			return false, nil
		end
		return encodeDirectValue(value)
	end

	local function estimatedValueBytes(value: any, depth: number?): number
		local currentDepth = depth or 0
		if currentDepth > 8 then
			return 16
		end
		local valueType = type(value)
		if valueType == "string" then
			return #value
		end
		if valueType == "number" or valueType == "boolean" or value == nil then
			return 16
		end
		if valueType == "table" then
			local total = 2
			for key, child in pairs(value) do
				total += estimatedValueBytes(key, currentDepth + 1) + estimatedValueBytes(child, currentDepth + 1) + 2
			end
			return total
		end
		return 64
	end

	-- A removal burst under one parent (a 6000-part folder destroyed) used to
	-- rebuild the parent's ordinals per removed child, walking every sibling
	-- each time, which held Studio's main thread for seconds. Within the frame
	-- of such a burst the ordinals captured before it stay: they are the
	-- ordinals the daemon's last capture knows the removed instances by, and a
	-- child inserted meanwhile, appended last among its name, takes the next
	-- one. A move or rename still rebuilds at once, and any later frame
	-- rebuilds on demand.
	local function invalidateSiblingOrdinals(parent: Instance?, kind: string?)
		if parent == nil then
			return
		end
		local entry = state.ordinalCacheByParent[parent]
		if entry == nil then
			return
		end
		entry.dirtyFrame = state.ordinalFrame
		if kind ~= "removal" or entry.dirtyKind == "change" then
			entry.dirtyKind = "change"
		else
			entry.dirtyKind = "removal"
		end
	end

	-- An instance nothing listens to (one the tracker ignores, or one without
	-- scripts in code-only mode) that moves or is renamed inside its service
	-- reaches no structural handler, and the ordinals cached for its old and
	-- new siblings are stale. Only ItemChanged reports it: every entry notes
	-- the count of such changes it was built at. An instance that enters a
	-- service is reported the same way before its DescendantAdded, so one
	-- report waits until that addition takes it back or anything else is asked.
	local function noteUnobservedSiblingChange(instance: Instance?)
		if state.ordinalPending ~= nil then
			state.ordinalUnobserved += 1
		end
		state.ordinalPending = instance
	end

	-- A child given a parent is appended last among its siblings: they keep
	-- their ordinals and it takes the next one of its name. Rebuilding the
	-- parent's ordinals for every child of an addition burst (thousands of
	-- parts made by one script) walked every sibling each time.
	local function appendSiblingOrdinal(instance: Instance, parent: Instance?)
		-- Its own children changed unobserved while it was outside the service.
		state.ordinalCacheByParent[instance] = nil
		if state.ordinalPending == instance then
			state.ordinalPending = nil
		else
			noteUnobservedSiblingChange(nil)
		end
		local entry = if parent ~= nil then state.ordinalCacheByParent[parent] else nil
		if entry == nil then
			return
		end
		if
			not state.itemChangedAvailable
			or entry.dirtyFrame ~= nil
			or entry.unobserved ~= state.ordinalUnobserved
			or instance.Parent ~= parent
		then
			invalidateSiblingOrdinals(parent)
		elseif entry.ordinals[instance] == nil then
			local ordinal = (entry.counts[instance.Name] or 0) + 1
			entry.counts[instance.Name] = ordinal
			entry.ordinals[instance] = ordinal
		end
	end

	local function rebuildSiblingOrdinals(parent: Instance)
		local ordinals = setmetatable({}, { __mode = "k" }) :: any
		local counts = {}
		for _, child in ipairs(parent:GetChildren()) do
			local ordinal = (counts[child.Name] or 0) + 1
			counts[child.Name] = ordinal
			ordinals[child] = ordinal
		end
		local entry = {
			ordinals = ordinals,
			counts = counts,
			dirtyFrame = nil,
			dirtyKind = nil,
			unobserved = state.ordinalUnobserved,
		}
		state.ordinalCacheByParent[parent] = entry
		return entry
	end

	local function siblingOrdinal(instance: Instance, parent: Instance): number
		if state.ordinalFrameConnection == nil then
			state.ordinalFrameConnection = game:GetService("RunService").Heartbeat:Connect(function()
				state.ordinalFrame += 1
			end)
		end
		noteUnobservedSiblingChange(nil)
		local entry = state.ordinalCacheByParent[parent]
		if entry == nil or entry.unobserved ~= state.ordinalUnobserved then
			entry = rebuildSiblingOrdinals(parent)
		elseif entry.dirtyFrame ~= nil then
			local laterFrame = entry.dirtyFrame ~= state.ordinalFrame
			local stillAChild = instance.Parent == parent
			if laterFrame or (entry.dirtyKind == "change" and stillAChild) then
				entry = rebuildSiblingOrdinals(parent)
			elseif entry.ordinals[instance] == nil and stillAChild then
				local ordinal = (entry.counts[instance.Name] or 0) + 1
				entry.counts[instance.Name] = ordinal
				entry.ordinals[instance] = ordinal
			end
		end
		return entry.ordinals[instance] or 1
	end

	local function pathSegmentsAndOrdinalsForInstance(instance: Instance): ({ string }?, { number }?)
		if not instance:IsDescendantOf(game) then
			return nil, nil
		end
		local segments = {}
		local ordinals = {}
		local current: Instance? = instance
		while current ~= nil and current ~= game do
			local ordinal = 1
			local parent = current.Parent
			if parent ~= nil and parent ~= game then
				ordinal = siblingOrdinal(current, parent)
			end
			segments[#segments + 1] = if parent == game then BridgeIdentity.rootSegment(current) else current.Name
			ordinals[#ordinals + 1] = ordinal
			current = parent
		end
		for left = 1, math.floor(#segments / 2) do
			local right = #segments - left + 1
			segments[left], segments[right] = segments[right], segments[left]
			ordinals[left], ordinals[right] = ordinals[right], ordinals[left]
		end
		return segments, ordinals
	end

	local function changeDetailsForInstance(
		instance: Instance,
		action: string,
		propertyName: string?,
		attributeName: string?,
		reason: string?
	): StudioChangeDetails
		local pathSegments, pathOrdinals = pathSegmentsAndOrdinalsForInstance(instance)
		return {
			instance = instance,
			action = action,
			reason = reason,
			className = instance.ClassName,
			pathSegments = pathSegments,
			pathOrdinals = pathOrdinals,
			path = pathToString(pathSegments),
			property = propertyName,
			attribute = attributeName,
		}
	end

	local function releaseNativeTerrainRelay()
		local relay = nativeTerrainRelay
		if relay == nil then return end
		nativeTerrainRelay = nil
		if relay.attached then
			config.terrainProof.observe(nil)
		end
		relay.connection:Disconnect()
		relay.ancestryConnection:Disconnect()
		relay.notify:Destroy()
	end

	local suppressingTerrainRelay = false
	function api.beginOwnTerrainClear()
		suppressingTerrainRelay = true
	end
	function api.endOwnTerrainClear()
		suppressingTerrainRelay = false
	end

	local function prepareNativeTerrainRelay(): ({ string }, boolean)
		local coreGui = game:GetService("CoreGui")
		if nativeTerrainRelay then
			if nativeTerrainRelay.notify.Parent == coreGui then return nativeTerrainRelay.path, false end
			releaseNativeTerrainRelay()
		end
		local notify = Instance.new("BoolValue")
		notify.Name = "ReniumTerrainChanges_" .. game:GetService("HttpService"):GenerateGUID(false)
		notify.Archivable = false
		local relay = { notify = notify, path = { "CoreGui", notify.Name } }
		nativeTerrainRelay = relay
		relay.connection = notify:GetPropertyChangedSignal("Value"):Connect(function()
			if nativeTerrainRelay ~= relay or not notify.Value then return end
			config.terrainProof.forget()
			if suppressingTerrainRelay then
				notify.Value = false
				return
			end
			config.invalidateTerrainExport()
			if state.watchedServices.Workspace and state.syncbackProperties and not state.onlyCodeMode then
				markDirty("Workspace", changeDetailsForInstance(Workspace.Terrain, "property", "SmoothGrid", nil, "terrain changed"))
			end
			task.defer(function()
				if nativeTerrainRelay == relay then
					config.terrainProof.forget()
					notify.Value = false
				end
			end)
		end)
		notify.Parent = coreGui
		relay.ancestryConnection = notify.AncestryChanged:Connect(function()
			if nativeTerrainRelay ~= relay or notify.Parent == coreGui then return end
			releaseNativeTerrainRelay()
			state.waitGeneration += 1
			signalChange()
		end)
		return relay.path, true
	end

	local function isEngineMutationById(instance: Instance, idMap: { [string]: any }?, expected: any?): boolean
		if idMap == nil then
			return false
		end
		local okId, dbgId = pcall(instance.GetDebugId, instance, 32)
		if not okId or type(dbgId) ~= "string" then
			return false
		end
		return idMap[dbgId] == (if expected ~= nil then expected else true)
	end

	function api.finishNativeImportObservations(
		transactionId: string,
		createdById: { [string]: string }?,
		engineRemovedById: { [string]: boolean }?,
		engineCreatedById: { [string]: boolean }?
	): { [string]: { [Instance]: Instance } }
		local journal = state.changeJournal
		if journal == nil then
			return {}
		end
		if journal.id ~= transactionId then
			error("Native import observation belongs to another transaction")
		end
		local additions = journal.nativeAdditions
		if additions == nil then
			return {}
		end
		local dirtyExportServices = journal.nativeDirtyExportServices
		local obsStarted = os.clock()
		journal.nativeAdditions = nil
		journal.nativeUntaggedClasses = nil
		journal.nativeFastInclusion = nil
		journal.nativeIncludedClasses = nil
		journal.nativeDirectService = nil
		journal.nativeCurrentCamera = nil
		journal.nativeDirtyExportServices = nil
		journal.nativeDirectConnect = nil
		journal.nativeEngineRemovedById = engineRemovedById
		journal.nativeEngineCreatedById = engineCreatedById
		local pendingRemovals = journal.pendingNativeRemovals
		journal.pendingNativeRemovals = nil
		journal.pendingNativeRemovalSet = nil
		if pendingRemovals ~= nil then
			for _, entry in ipairs(pendingRemovals) do
				if not isEngineMutationById(entry.instance, engineRemovedById) then
					local details = changeDetailsForInstance(entry.instance, "removed", nil, nil, "descendant removing")
					details.reason = `unowned removal during native import: {entry.instance.Name} ({entry.instance.ClassName})`
					markDirty(entry.serviceName, details)
				end
			end
		end
		local pendingDetached = journal.pendingNativeDetachedAdditions
		journal.pendingNativeDetachedAdditions = nil
		if pendingDetached ~= nil then
			for inst, serviceName in pairs(pendingDetached) do
				if
					not isEngineMutationById(inst, createdById, inst.ClassName)
					and not isEngineMutationById(inst, engineCreatedById)
					and not isEngineMutationById(inst, engineRemovedById)
				then
					local details = changeDetailsForInstance(inst, "added", nil, nil, "descendant added")
					details.reason = `unowned detached insertion during native import: {inst.Name} ({inst.ClassName})`
					markDirty(serviceName, details)
				end
			end
		end
		if dirtyExportServices ~= nil then
			local anyDirty = false
			for serviceName, sampleInstance in pairs(dirtyExportServices) do
				anyDirty = true
				state.exportInstancesByService[serviceName] = nil
				if exportStructureObserver then
					exportStructureObserver(serviceName, sampleInstance)
				end
				noteTouched(verifiedPushProof or proofNotes.pulled, serviceName, nil, "")
			end
			if anyDirty then
				state.ordinalUnobserved += 1
			end
		end
		for serviceName, instances in pairs(additions) do
			if createdById ~= nil then
				for instance, parent in pairs(instances) do
					local debugId = instance:GetDebugId(32)
					local class = if type(debugId) == "string" and #debugId > 0 then createdById[debugId] else nil
					if class ~= instance.ClassName then
						if not isEngineMutationById(instance, engineCreatedById) then
							proofLedger.unplaced += 1
							local details = changeDetailsForInstance(instance, "added", nil, nil, "descendant added")
							details.reason = `unowned native insertion: {instance.Name} ({instance.ClassName}), parent {tostring(parent)}`
							markDirty(serviceName, details)
						end
						instances[instance] = nil
					end
				end
			else
				for instance, parent in pairs(instances) do
					proofLedger.unplaced += 1
					local details = changeDetailsForInstance(instance, "added", nil, nil, "descendant added")
					details.reason = `unowned native insertion: {instance.Name} ({instance.ClassName}), parent {tostring(parent)}`
					markDirty(serviceName, details)
					instances[instance] = nil
				end
			end
		end
		if type(config.profileStep) == "function" then
			config.profileStep("native observations: signals", obsStarted)
		end
		return additions
	end

	local function markDirectValue(
		instance: Instance,
		serviceName: string,
		scope: string,
		name: string,
		capturedOk: boolean?,
		capturedValue: any,
		journalValueCaptured: boolean?,
		journalValue: any
	): boolean
		if not state.started then
			return true
		end
		local pathSegments, pathOrdinals = pathSegmentsAndOrdinalsForInstance(instance)
		if pathSegments == nil or pathOrdinals == nil or #pathSegments == 0 or pathSegments[1] ~= serviceName then
			-- Structural events own removals and cross-service moves. Late property
			-- or attribute callbacks must not enqueue a second edit at a missing path.
			-- Transaction-owned detached objects still need their outside edits for
			-- rollback; retain identity/value without publishing a nonexistent path.
			recordJournalChange(serviceName, {
				instance = instance, action = scope,
				property = if scope == "property" then name else nil,
				attribute = if scope == "attribute" then name else nil,
				journalValueCaptured = journalValueCaptured, journalValue = journalValue,
			})
			return true
		end
		local okValue, value
		if capturedOk ~= nil then
			okValue = capturedOk
			value = capturedValue
		else
			if scope == "attribute" then
				okValue, value = encodeDirectValue(instance:GetAttribute(name))
			else
				okValue, value = encodeDirectPropertyValue(instance, name)
			end
		end
		if
			isExpectedChange(serviceName, {
				action = scope,
				property = if scope == "property" then name else nil,
				attribute = if scope == "attribute" then name else nil,
				pathSegments = pathSegments,
				pathOrdinals = pathOrdinals,
				valueCaptured = okValue,
				value = value,
			})
		then
			removeQueuedDirectChange(instance, serviceName, pathSegments, pathOrdinals, scope, name)
			return true
		end
		local journalDetails = {
			instance = instance,
			action = scope,
			property = if scope == "property" then name else nil,
			attribute = if scope == "attribute" then name else nil,
			pathSegments = pathSegments,
			pathOrdinals = pathOrdinals,
			journalValueCaptured = journalValueCaptured,
			journalValue = journalValue,
			value = nil,
		}
		local byEngine = api.isInIncomingCharacter(instance)
		if not byEngine then
			recordJournalChange(serviceName, journalDetails)
		end
		if state.fullSyncSeqByService[serviceName] ~= nil then
			local details = changeDetailsForInstance(
				instance,
				scope,
				if scope == "property" then name else nil,
				if scope == "attribute" then name else nil,
				scope .. " changed while a Studio pull was pending"
			)
			details.journalValueCaptured = journalValueCaptured
			details.journalValue = journalValue
			markDirty(serviceName, details)
			return true
		end
		if scope == "property" and not canTrackDirectProperty(name) then
			return false
		end
		if not okValue then
			return false
		end
		local key = directPropertyKey(serviceName, pathSegments, pathOrdinals, scope, name)
		local previous = state.propertyChangesByKey[key]
		local previousBytes = if previous ~= nil then previous.estimatedBytes else 0
		local estimatedBytes = #key + estimatedValueBytes(value) + 128
		local nextCount = state.directPropertyCount + (if previous == nil then 1 else 0)
		local nextBytes = state.directPropertyBytes - previousBytes + estimatedBytes
		if nextCount > MAX_DIRECT_PROPERTY_CHANGES or nextBytes > MAX_DIRECT_PROPERTY_BYTES then
			markDirty(serviceName, {
				action = "fullSync",
				reason = "direct property retention limit reached",
				path = serviceName,
				fullSync = true,
			})
			return true
		end

		local wasDirty = state.dirtySeqByService[serviceName] ~= nil
		advanceService(serviceName, byEngine)
		state.dirtySeqByService[serviceName] = state.seq
		clearRestoredPendingService(serviceName)
		recordChange(serviceName, false, {
			instance = instance,
			action = scope,
			reason = scope .. " changed",
			className = instance.ClassName,
			pathSegments = pathSegments,
			pathOrdinals = pathOrdinals,
			path = pathToString(pathSegments),
			property = if scope == "property" then name else nil,
			attribute = if scope == "attribute" then name else nil,
			direct = true,
			fullSync = false,
		})
		state.propertyChangesByKey[key] = {
			service = serviceName,
			className = instance.ClassName,
			pathSegments = pathSegments,
			pathOrdinals = pathOrdinals,
			scope = scope,
			property = name,
			value = value,
			seq = state.seq,
			estimatedBytes = estimatedBytes,
		}
		state.directPropertyCount = nextCount
		state.directPropertyBytes = nextBytes
		if not wasDirty then
			persistPendingServices()
		end
		signalTrackedChange()
		return true
	end

	local function markDirectProperty(
		instance: Instance,
		serviceName: string,
		propertyName: string,
		capturedOk: boolean?,
		capturedValue: any,
		journalValueCaptured: boolean?,
		journalValue: any
	): boolean
		return markDirectValue(
			instance,
			serviceName,
			"property",
			propertyName,
			capturedOk,
			capturedValue,
			journalValueCaptured,
			journalValue
		)
	end

	local includeExportInstance: (string, Instance) -> boolean

	local function shouldIgnoreInstance(instance: Instance, serviceName: string?, exportIncluded: boolean?): boolean
		if config.shouldIgnoreInstance(instance) then
			return true
		end
		if serviceName ~= nil and (exportIncluded == false or exportIncluded == nil and not includeExportInstance(serviceName, instance)) then
			return true
		end
		return instance == Workspace.CurrentCamera
	end

	includeExportInstance = function(serviceName: string, instance: Instance): boolean
		local callback = config.includeExportInstance
		if type(callback) == "function" then
			return callback(serviceName, instance)
		end
		return not config.shouldIgnoreInstance(instance)
	end

	local function updateTrackedArchivable(instance: Instance, serviceName: string, exportIncluded: boolean?)
		if exportIncluded == false or exportIncluded == nil and not includeExportInstance(serviceName, instance) then
			return
		end
		local current = instance.Archivable
		local previous = state.archivableByInstance[instance]
		-- True is the default. Store only non-Archivable exceptions; full native
		-- insertion otherwise grows this weak hash table once per new object.
		if (previous ~= false) == current then
			return
		end
		local count = state.nonArchivableCountByService[serviceName] or 0
		if previous == false then
			count -= 1
		end
		if current == false then
			count += 1
		end
		state.archivableByInstance[instance] = if current then nil else false
		state.nonArchivableCountByService[serviceName] = count
	end

	local function removeTrackedArchivable(instance: Instance, serviceName: string)
		if state.archivableByInstance[instance] == false then
			state.nonArchivableCountByService[serviceName] =
				math.max(0, (state.nonArchivableCountByService[serviceName] or 0) - 1)
		end
		state.archivableByInstance[instance] = nil
	end

	rebuildExportInstances = function(
		service: Instance,
		serviceName: string,
		descendants: { Instance }?
	): { Instance }
		local instances = { service }
		local count = 0
		for _, instance in ipairs(descendants or service:GetDescendants()) do
			if includeExportInstance(serviceName, instance) then
				instances[#instances + 1] = instance
				local archivable = instance.Archivable
				state.archivableByInstance[instance] = if archivable then nil else false
				if not archivable then
					count += 1
				end
			end
		end
		state.nonArchivableCountByService[serviceName] = count
		state.exportInstancesByService[serviceName] = instances
		return instances
	end

	function api.invalidateExportCache(serviceName: string)
		if not allowedServices[serviceName] then
			return
		end
		state.exportInstancesByService[serviceName] = nil
	end

	local function isLuaSourceInstance(instance: Instance): boolean
		return luaSourceClasses[instance.ClassName]
	end

	local function hasLuaSourceDescendant(instance: Instance): boolean
		local count = state.luaSourceDescendantCounts[instance]
		if count then
			return count > 0
		end
		count = if isLuaSourceInstance(instance) then 1 else 0
		for _, child in ipairs(instance:GetChildren()) do
			if hasLuaSourceDescendant(child) then
				count += state.luaSourceDescendantCounts[child] or 0
			end
		end
		state.luaSourceDescendantCounts[instance] = count
		return count > 0
	end

	local function adjustLuaSourceAncestors(instance: Instance, delta: number)
		local current = instance
		while current ~= nil do
			state.luaSourceDescendantCounts[current] =
				math.max(0, (state.luaSourceDescendantCounts[current] or 0) + delta)
			current = current.Parent
		end
	end

	local function rebuildLuaSourceCounts(root: Instance, descendants: { Instance })
		state.luaSourceDescendantCounts[root] = if isLuaSourceInstance(root) then 1 else 0
		for _, instance in ipairs(descendants) do
			state.luaSourceDescendantCounts[instance] = if isLuaSourceInstance(instance) then 1 else 0
		end
		for index = #descendants, 1, -1 do
			local instance = descendants[index]
			local count = state.luaSourceDescendantCounts[instance]
			if count > 0 then
				local parent = instance.Parent
				if parent ~= nil then
					state.luaSourceDescendantCounts[parent] = (state.luaSourceDescendantCounts[parent] or 0) + count
				end
			end
		end
	end

	local function exportPropertyNameForEvent(instance: Instance, loweredPropertyName: string): string
		if loweredPropertyName == "enabled" and instance:IsA("BaseScript") then
			return "disabled"
		end
		if loweredPropertyName == "ignoreguiinset" and instance:IsA("ScreenGui") then
			return "screeninsets"
		end
		if DECAL_COLOR_MAP_PROPERTIES[loweredPropertyName] and instance:IsA("Decal") then
			return "texturecontent"
		end
		local contentName = RbxDomModule.getContentPropertyAliases(instance.ClassName)[loweredPropertyName]
		if contentName then
			return string.lower(contentName)
		end
		if instance.ClassName == "Camera" and CAMERA_FOV_PROPERTIES[loweredPropertyName] then
			return "fieldofview"
		end
		local viewed = axisViewOf(instance, loweredPropertyName)
		if viewed then
			return string.lower(viewed)
		end
		if loweredPropertyName == "brickcolor" or loweredPropertyName == "color3uint8" then
			if instance:IsA("BasePart") then
				return "color"
			end
		elseif loweredPropertyName == "position" or loweredPropertyName == "orientation" or loweredPropertyName == "rotation" then
			if instance:IsA("BasePart") then
				return "cframe"
			end
		elseif loweredPropertyName == "worldpivotdata" then
			if instance:IsA("Model") or instance:IsA("WorldModel") then
				return "worldpivot"
			end
		end
		return loweredPropertyName
	end

	local function isRelevantInstanceProperty(instance: Instance, rawPropertyName: any): boolean
		if rawPropertyName == nil then
			return true
		end

		local propertyName = tostring(rawPropertyName)
		if propertyName == "" then
			return true
		end

		local lowered = string.lower(propertyName)
		if lowered == "source" then
			return isLuaSourceInstance(instance)
		end
		if not state.syncbackProperties and lowered ~= "name" and lowered ~= "parent" then
			return false
		end
		if state.onlyCodeMode and not hasLuaSourceDescendant(instance) then
			return false
		end
		if ALWAYS_RELEVANT_PROPERTIES[lowered] then
			return true
		end
		if ALWAYS_IGNORED_PROPERTIES[lowered] then
			return false
		end

		local propertyNamesByClass = state.propertyNamesByClass
		if propertyNamesByClass == nil then
			return true
		end

		local classProperties = propertyNamesByClass[instance.ClassName]
		if classProperties == nil then
			return true
		end

		local events = propertyEventRelevanceByClass[instance.ClassName]
		if events == nil then
			events = {}
			propertyEventRelevanceByClass[instance.ClassName] = events
		end
		local cached = events[lowered]
		if cached ~= nil then return cached end
		local exportPropertyName = exportPropertyNameForEvent(instance, lowered)
		local relevant = classProperties[exportPropertyName] ~= nil
		events[lowered] = relevant
		return relevant
	end

	local function serviceNameForTrackedInstance(instance: Instance): string?
		if shouldIgnoreInstance(instance) then
			return nil
		end
		local current: Instance? = instance
		while current ~= nil and current ~= game do
			local serviceName = state.serviceNameByRoot[current]
			if serviceName ~= nil then
				return if shouldIgnoreInstance(instance, serviceName) then nil else serviceName
			end
			current = current.Parent
		end
		return nil
	end

	local function tagChangeRelevant(instance: Instance): boolean
		return not state.onlyCodeMode or hasLuaSourceDescendant(instance)
	end

	local function tagFingerprint(instance: Instance): string
		local tags = CollectionService:GetTags(instance)
		if #tags == 0 then return "" end
		table.sort(tags)
		return table.concat(tags, "\0")
	end

	local function isExpectedBulkTagEvent(instance: Instance?, tag: string, added: boolean): boolean
		if bulkExpectedProperties ~= nil then
			local bulkTags = bulkExpectedProperties["@tags"]
			if type(bulkTags) == "table" then
				local expectedForTag = bulkTags[tag]
				if type(expectedForTag) == "table" then
					if instance == nil then
						return true
					end
					if expectedForTag[instance] == added then
						return true
					end
				end
			end
		end
		local recent = recentBulkTagExpectations[tag]
		if recent ~= nil then
			if os.clock() > recent.expiresAt then
				recentBulkTagExpectations[tag] = nil
				return false
			end
			if instance == nil then
				return true
			end
			if recent.instances[instance] == added then
				recent.instances[instance] = nil
				return true
			end
		end
		return false
	end

	local function markTagChange(instance: Instance, tag: string, added: boolean)
		if isExpectedBulkTagEvent(instance, tag, added) then
			local fp = tagFingerprint(instance)
			state.tagFingerprintByInstance[instance] = if fp == "" then nil else fp
			return
		end
		rawTagGeneration += 1
		local proofService = proofServiceOf(instance)
		if proofService ~= nil then
			proofLedger.tags[proofService] = (proofLedger.tags[proofService] or 0) + 1
			noteTouched(verifiedPushProof or proofNotes.pulled, proofService, instance, "values", "@tag:" .. tag)
		end
		if nativeAttributeRelay and nativeAttributeRelay.cached and (not state.started or heldOnlyByRetainedProofs()) then
			return
		end
		local fingerprint = tagFingerprint(instance)
		local previous = state.tagFingerprintByInstance[instance]
		-- While a transaction holds a natively inserted tree, CollectionService
		-- announces that tree's memberships before or after the tree's receipts
		-- connect each object, and on later frames. Those announcements are the
		-- initial tags of objects this tracker has never seen, not edits; a
		-- user insertion in that window still reaches the structural journal.
		local journal = state.changeJournal
		if journal ~= nil and (nativeIncomingTree(instance)
			or journal.nativeAdditions ~= nil and previous == nil
			and state.connectionServiceByInstance[instance] == nil
			and state.serviceNameByRoot[instance] == nil
			and journal.nativeAdditions[serviceNameForTrackedInstance(instance) or ""] ~= nil) then
			state.tagFingerprintByInstance[instance] = if fingerprint == "" then nil else fingerprint
			return
		end
		if
			previous == nil
			and (
				state.connectionServiceByInstance[instance] ~= nil
				or state.serviceNameByRoot[instance] ~= nil
				or (
					next(state.lazyObservedServices) ~= nil
					and (function()
						local svc = serviceNameForTrackedInstance(instance)
						return svc ~= nil and state.lazyObservedServices[svc] == true
					end)()
				)
			)
		then
			previous = ""
		end
		state.tagFingerprintByInstance[instance] = if fingerprint == "" then nil else fingerprint
		if isSuppressed() then
			if tag == "Tags" then
				if consumeExpectedInstanceEvent(state.expectedTags, instance, "property", nil, nil) then
					return
				end
			else
				local action = (if added then "added:" else "removed:") .. tag
				if consumeExpectedInstanceEvent(state.expectedTags, instance, action, nil, nil) then
					return
				end
			end
		end
		-- CollectionService reports existing memberships when a tree enters the
		-- DataModel and when a newly discovered tag gets its first listener.
		-- Those are not edits to the tags captured when tracking began.
		if previous == fingerprint then
			return
		end
		local serviceName = serviceNameForTrackedInstance(instance)
		if serviceName == nil or not tagChangeRelevant(instance) then
			return
		end
		markDirty(
			serviceName,
			changeDetailsForInstance(instance, "tag", "Tags", nil, if added then "tag added" else "tag removed")
		)
	end

	local tagSeenInSyncedService: { [string]: boolean } = {}

	local function connectTag(tag: string, markExisting: boolean): (number, boolean)
		if state.tagConnections[tag] ~= nil then
			return 0, true
		end
		local tracked = setmetatable({}, { __mode = "k" }) :: any
		state.taggedInstancesByTag[tag] = tracked
		local memberCount = 0
		local allPlaced = true
		for _, instance in ipairs(CollectionService:GetTagged(tag)) do
			memberCount += 1
			tracked[instance] = true
			if markExisting or not tagSeenInSyncedService[tag] then
				if proofServiceOf(instance) ~= nil then
					tagSeenInSyncedService[tag] = true
				else
					allPlaced = false
				end
			end
			if markExisting then
				markTagChange(instance, tag, true)
			end
		end
		local connections = {
			CollectionService:GetInstanceAddedSignal(tag):Connect(function(instance: Instance)
				local at = if instance == state.arrived then table.find(state.arrivedTags, tag) else nil
				if at ~= nil then
					table.remove(state.arrivedTags, at)
					tracked[instance] = true
					tagSeenInSyncedService[tag] = true
				elseif not tracked[instance] then
					tracked[instance] = true
					if proofServiceOf(instance) ~= nil then
						tagSeenInSyncedService[tag] = true
					end
					markTagChange(instance, tag, true)
				end
			end),
			CollectionService:GetInstanceRemovedSignal(tag):Connect(function(instance: Instance)
				if tracked[instance] then
					tracked[instance] = nil
					if CollectionService:HasTag(instance, tag) then return end
					state.arrived = nil
					if proofServiceOf(instance) ~= nil then
						tagSeenInSyncedService[tag] = true
					end
					markTagChange(instance, tag, false)
				end
			end),
		}
		state.tagConnections[tag] = connections
		state.tagSignalsAvailable = true
		return memberCount, allPlaced
	end

	local function discoverTags(markExisting: boolean)
		local tags = CollectionService:GetAllTags()
		local seen = {}
		for _, tag in ipairs(tags) do
			if type(tag) == "string" and tag ~= "" then
				seen[tag] = true
				connectTag(tag, markExisting)
			end
		end
		for tag, connections in pairs(state.tagConnections) do
			if not seen[tag] then
				for _, connection in ipairs(connections) do
					connection:Disconnect()
				end
				state.tagConnections[tag] = nil
				state.taggedInstancesByTag[tag] = nil
				tagSeenInSyncedService[tag] = nil
			end
		end
	end

	local function observeTagDiscovery()
		if #tagDiscoveryConnections > 0 then return end
		tagDiscoveryConnections = {
			CollectionService.TagAdded:Connect(function(tag: string)
				local bulkExpected = isExpectedBulkTagEvent(nil, tag, true)
				if not bulkExpected then
					rawTagGeneration += 1
				end
				local alreadyWatched = state.tagConnections[tag] ~= nil
				local memberCount, allPlaced = connectTag(tag, true)
				if not bulkExpected and not alreadyWatched and (memberCount == 0 or not allPlaced) then
					proofLedger.unplaced += 1
				end
			end),
			CollectionService.TagRemoved:Connect(function(tag: string)
				local bulkExpected = isExpectedBulkTagEvent(nil, tag, false)
				if not bulkExpected then
					rawTagGeneration += 1
				end
				local sawSynced = tagSeenInSyncedService[tag] == true
				-- The last membership and the global tag removal may be delivered
				-- in either order. Record the live fingerprint before retiring the
				-- membership listeners; duplicate notifications remain no-ops.
				for instance in pairs(state.taggedInstancesByTag[tag] or {}) do
					if proofServiceOf(instance) ~= nil then
						sawSynced = true
					end
					markTagChange(instance, tag, false)
				end
				if not sawSynced and not bulkExpected then
					proofLedger.unplaced += 1
				end
				for _, connection in ipairs(state.tagConnections[tag] or {}) do
					connection:Disconnect()
				end
				state.tagConnections[tag] = nil
				state.taggedInstancesByTag[tag] = nil
				tagSeenInSyncedService[tag] = nil
			end),
		}
	end

	local function shouldIgnoreRootProperty(service: Instance, serviceName: string, propertyName: string): boolean
		local lowered = string.lower(propertyName)
		local ignoredProperties = ROOT_PROPERTY_IGNORES[serviceName]
		if ignoredProperties ~= nil and ignoredProperties[lowered] then
			return true
		end
		return not isRelevantInstanceProperty(service, propertyName)
	end

	local function stringFingerprint(value: string): string
		local first = 5381
		local second = 2166136261
		for index = 1, #value do
			local byte = string.byte(value, index)
			first = (first * 33 + byte) % 4294967296
			second = (second * 65599 + byte) % 4294967296
		end
		return string.format("%d:%08x%08x", #value, first, second)
	end

	stableValueString = function(value: any, depth: number?): string
		local currentDepth = depth or 0
		if currentDepth > 8 then
			return "<max-depth>"
		end

		local valueType = type(value)
		if value == nil then
			return "nil"
		elseif valueType == "string" then
			return "string:" .. stringFingerprint(value)
		elseif valueType == "boolean" or valueType == "number" then
			return valueType .. ":" .. tostring(value)
		elseif valueType == "table" then
			local parts = {}
			for key, child in pairs(value) do
				parts[#parts + 1] = stableValueString(key, currentDepth + 1)
					.. "="
					.. stableValueString(child, currentDepth + 1)
			end
			table.sort(parts)
			return "table:{" .. table.concat(parts, ",") .. "}"
		end

		local robloxType = typeof(value)
		if robloxType == "Vector2" then
			return ("Vector2:%s,%s"):format(tostring(value.X), tostring(value.Y))
		elseif robloxType == "Vector3" then
			return ("Vector3:%s,%s,%s"):format(tostring(value.X), tostring(value.Y), tostring(value.Z))
		elseif robloxType == "UDim" then
			return ("UDim:%s,%s"):format(tostring(value.Scale), tostring(value.Offset))
		elseif robloxType == "UDim2" then
			return ("UDim2:%s,%s,%s,%s"):format(
				tostring(value.X.Scale),
				tostring(value.X.Offset),
				tostring(value.Y.Scale),
				tostring(value.Y.Offset)
			)
		elseif robloxType == "Color3" then
			return ("Color3:%s,%s,%s"):format(tostring(value.R), tostring(value.G), tostring(value.B))
		elseif robloxType == "BrickColor" then
			return "BrickColor:" .. tostring(value.Number)
		elseif robloxType == "CFrame" then
			local components = { value:GetComponents() }
			for index, component in ipairs(components) do
				components[index] = tostring(component)
			end
			return "CFrame:" .. table.concat(components, ",")
		elseif robloxType == "EnumItem" then
			return "EnumItem:" .. tostring(value.EnumType) .. "." .. value.Name
		elseif robloxType == "Instance" then
			local pathSegments, pathOrdinals = pathSegmentsAndOrdinalsForInstance(value)
			local pathKey = structuredPathKey(pathSegments, pathOrdinals)
			return "Instance:" .. (if pathKey ~= "" then pathKey else tostring(value))
		end

		return robloxType .. ":" .. tostring(value)
	end

	local function propertyCacheKey(instance: Instance, propertyName: string): string
		local className = instance.ClassName
		local keys = propertyCacheKeysByClass[className]
		if keys == nil then
			keys = {}
			propertyCacheKeysByClass[className] = keys
		end
		local cached = keys[propertyName]
		if cached ~= nil then
			return cached
		end
		local lowered = string.lower(propertyName)
		local key = if ATTRIBUTE_EVENT_PROPERTIES[lowered] then "attributes"
			else "property:" .. exportPropertyNameForEvent(instance, lowered)
		keys[propertyName] = key
		return key
	end

	local function uncachedPropertyReadName(instance: Instance, propertyName: string): string
		local lowered = string.lower(propertyName)
		if lowered == "enabled" and instance:IsA("BaseScript") then
			return "Disabled"
		end
		if lowered == "ignoreguiinset" and instance:IsA("ScreenGui") then
			return "ScreenInsets"
		end
		if DECAL_COLOR_MAP_PROPERTIES[lowered] and instance:IsA("Decal") then
			return "TextureContent"
		end
		local contentName = RbxDomModule.getContentPropertyAliases(instance.ClassName)[lowered]
		if contentName then
			return contentName
		end
		if instance.ClassName == "Camera" and CAMERA_FOV_PROPERTIES[lowered] then
			return "FieldOfView"
		end
		if instance:IsA("BasePart") then
			if lowered == "brickcolor" or lowered == "color3uint8" then
				return "Color"
			end
			if lowered == "position" or lowered == "orientation" or lowered == "rotation" then
				return "CFrame"
			end
		elseif instance:IsA("Model") or instance:IsA("WorldModel") then
			if lowered == "worldpivotdata" then
				return "WorldPivot"
			end
		end

		local propertyNamesByClass = state.propertyNamesByClass
		if propertyNamesByClass ~= nil then
			local classProperties = propertyNamesByClass[instance.ClassName]
			if classProperties ~= nil then
				local configuredName = classProperties[exportPropertyNameForEvent(instance, lowered)]
				if type(configuredName) == "string" and configuredName ~= "" then
					return configuredName
				end
			end
		end

		return propertyName
	end

	local function propertyReadNameForEvent(instance: Instance, propertyName: string): string
		local className = instance.ClassName
		local names = propertyReadNamesByClass[className]
		if names == nil then
			names = {}
			propertyReadNamesByClass[className] = names
		end
		local cached = names[propertyName]
		if cached ~= nil then
			return cached
		end
		local name = uncachedPropertyReadName(instance, propertyName)
		names[propertyName] = name
		return name
	end

	local function propertyValueFingerprint(instance: Instance, propertyName: string, value: any): string
		if string.lower(propertyName) == "source" and type(value) == "string" then
			-- ScriptEditorService normalizes Windows line endings while applying Source.
			value = string.gsub(string.gsub(value, "\r\n", "\n"), "\r", "\n")
		end
		if string.lower(propertyName) == "parent" then
			-- Parent is an object identity, not its mutable name or hierarchy path.
			return if value == nil then "parent:nil" else "parent:" .. changeIdentity(value)
		end
		if typeof(value) == "Instance" then
			-- Names/moves invalidate exported paths separately; a Ref changes only
			-- when it points to a different object, even at the same path.
			return "Instance:" .. changeIdentity(value)
		end
		if typeof(value) == "Content" then
			if value.SourceType == Enum.ContentSourceType.Object then
				return "Content.Object:" .. stableValueString(value.Object)
			end
			value = BridgeContent.serialize(value)
		end
		local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, propertyName)
		if descriptor ~= nil and descriptor.dataType == "Float32" and type(value) == "number" then
			buffer.writef32(FLOAT32_FINGERPRINT_BUFFER, 0, value)
			value = buffer.readf32(FLOAT32_FINGERPRINT_BUFFER, 0)
		end
		return stableValueString(value)
	end

	expectedPropertyFingerprint = function(instance: Instance, propertyName: string, value: any): string?
		local readName = propertyReadNameForEvent(instance, propertyName)
		if string.lower(readName) ~= string.lower(propertyName) then
			return nil
		end
		return propertyValueFingerprint(instance, readName, value)
	end

	local function readInstanceProperty(instance: Instance, propertyName: string): any
		if propertyName == "Scale" and (instance:IsA("Model") or instance:IsA("WorldModel")) then
			return (instance :: any):GetScale()
		end
		return (instance :: any)[propertyName]
	end

	local function readPropertyValue(instance: Instance, propertyName: string, preparedReadName: string?): (boolean, any, string)
		local readName = preparedReadName or propertyReadNameForEvent(instance, propertyName)
		local ok, value = pcall(readInstanceProperty, instance, readName)
		if not ok and readName ~= propertyName then
			ok, value = pcall(readInstanceProperty, instance, propertyName)
			readName = propertyName
		end
		return ok, value, readName
	end

	local function readPropertyFingerprint(
		instance: Instance,
		propertyName: string
	): (string?, boolean, any, boolean, any, string?)
		local lowered = string.lower(propertyName)
		if ATTRIBUTE_EVENT_PROPERTIES[lowered] then
			local attributes = instance:GetAttributes()
			return stableValueString(attributes), false, nil, true, attributes
		end
		if lowered == "parent" then
			return propertyValueFingerprint(instance, "Parent", instance.Parent),
				false,
				nil,
				true,
				instance.Parent
		end
		if lowered == "source" then
			local okSource, source = BridgeScriptDocuments.readSource(instance)
			if not okSource then
				return nil, false, nil, false, nil
			end
			local directOk, directValue = encodeDirectValue(source)
			return propertyValueFingerprint(instance, "Source", source), directOk, directValue, true, source
		end

		if propertyName == "CollisionGroupData" then
			local groups = config.collisionGroups.read()
			return propertyValueFingerprint(instance, propertyName, groups), true, config.collisionGroups.encode(groups), true, groups
		end
		local okValue, value, fingerprintName = readPropertyValue(instance, propertyName)
		if not okValue then
			return nil, false, nil, false, nil
		end
		local directOk, directValue = encodeDirectValue(value)
		return propertyValueFingerprint(instance, fingerprintName, value), directOk, directValue, true, value, fingerprintName
	end

	primeExpectedProperty = function(instance: Instance, propertyName: string)
		-- What is held while nothing is tracked is out of date once something is.
		if not state.started then
			return
		end
		if string.lower(propertyName) == "parent" then
			if state.parentBaselineByInstance[instance] == nil then
				state.parentBaselineByInstance[instance] = instance.Parent or NIL_PROPERTY_BASELINE
			end
			return
		end
		local key = propertyCacheKey(instance, propertyName)
		local cache = state.propertyFingerprintByInstance[instance]
		local baselines = state.propertyBaselineByInstance[instance]
		local slot = if baselines then baselines[1][key] else nil
		if cache ~= nil and cache[key] ~= nil or slot ~= nil and baselines[slot] ~= nil then
			return
		end
		local fingerprint = readPropertyFingerprint(instance, propertyName)
		if fingerprint ~= nil then
			if cache == nil then
				cache = {}
				state.propertyFingerprintByInstance[instance] = cache
			end
			cache[key] = fingerprint
		end
	end

	local function shouldRecordPropertyDirty(
		instance: Instance,
		propertyName: string
	): (boolean, boolean, any, string?, boolean, any, string?, boolean?)
		if string.lower(propertyName) == "parent" then
			local parent = instance.Parent
			local baseline = parent or NIL_PROPERTY_BASELINE
			local previous = state.parentBaselineByInstance[instance] or nativeInitialParent(instance)
			state.parentBaselineByInstance[instance] = baseline
			return previous ~= baseline, false, nil,
				propertyValueFingerprint(instance, "Parent", parent), true, parent
		end
		local fingerprint, directOk, directValue, valueCaptured, value, readName = readPropertyFingerprint(instance, propertyName)
		if fingerprint == nil then
			return true, false, nil, nil, valueCaptured, value, nil, true
		end

		local cache = state.propertyFingerprintByInstance[instance]
		if cache == nil then
			cache = {}
			state.propertyFingerprintByInstance[instance] = cache
		end
		local key = propertyCacheKey(instance, propertyName)
		local previous = cache[key]
		cache[key] = fingerprint
		local baselines = state.propertyBaselineByInstance[instance]
		local slot = if baselines then baselines[1][key] else nil
		if slot ~= nil and baselines[slot] ~= nil then
			local baseline = baselines[slot]
			baselines[slot] = nil
			previous = propertyValueFingerprint(instance, readName or propertyName,
				if baseline == NIL_PROPERTY_BASELINE then nil else baseline)
		end
		-- A natively inserted tree settles its own references after insertion:
		-- the engine relinks a constraint's attachments to the objects that end
		-- up in the tree and reports each relink as a change. A reference that
		-- now points inside the tree, and was empty or a reference before, is
		-- that initialization, not an edit.
		if previous ~= fingerprint and #nativeParentReceipts > 0 and nativeIncomingTree(instance) then
			local valueInTree = typeof(value) == "Instance" and nativeIncomingTree(value)
			local previousReference = previous == nil
				or previous == propertyValueFingerprint(instance, readName or propertyName, nil)
				or string.sub(previous, 1, 9) == "Instance:"
			local notes = incomingNotes[instance]
			if notes == nil then
				notes = {}
				incomingNotes[instance] = notes
			end
			notes[propertyName] = `previous={tostring(previous)} now={fingerprint} type={typeof(value)} inTree={tostring(valueInTree)}`
			if valueInTree and previousReference then
				return false, directOk, directValue, fingerprint, valueCaptured, value, readName
			end
		end
		return previous == nil or previous ~= fingerprint, directOk, directValue, fingerprint, valueCaptured, value, readName,
			previous == nil
	end

	local function primeCurrentProperties(instance: Instance)
		local className = instance.ClassName
		local plan = propertyPrimingPlansByClass[className]
		if plan == nil then
			plan = { slots = {} }
			local entriesByKey = {}
			for _, name in pairs((state.propertyNamesByClass or {})[className] or {}) do
				local lowered = string.lower(name)
				if ALWAYS_IGNORED_PROPERTIES[lowered] then
					continue
				end
				local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(className, name)
				-- PVInstance's inspector-only Origin/Pivot Offset fields have no Luau
				-- getter or saved value. Keep real PivotOffset/WorldPivotData baselines.
				if descriptor ~= nil and descriptor.className == "PVInstance"
					and descriptor.scriptability == "None" and descriptor.serialization == "DoesNotSerialize" then
					continue
				end
				local key = propertyCacheKey(instance, name)
				local entry = entriesByKey[key]
				if entry then
					-- Canonical aliases share a baseline, but retain their raw getter
					-- fallbacks if the canonical property is unavailable in this Studio.
					if not entry[4] then
						entry[5] = entry[5] or {}
						entry[5][#entry[5] + 1] = name
					end
				else
					entry = { name, propertyReadNameForEvent(instance, name), key,
						lowered == "parent" or lowered == "source" or ATTRIBUTE_EVENT_PROPERTIES[lowered] }
					entriesByKey[key] = entry
					plan[#plan + 1] = entry
					plan.slots[key] = #plan + 1
				end
			end
			propertyPrimingPlansByClass[className] = plan
		end
		local baselines = state.propertyBaselineByInstance[instance]
		local fingerprints = state.propertyFingerprintByInstance[instance]
		for slot, entry in ipairs(plan) do
			if entry[4] then
				shouldRecordPropertyDirty(instance, entry[1])
				fingerprints = state.propertyFingerprintByInstance[instance]
				continue
			end
			local ok, value, readName = readPropertyValue(instance, entry[1], entry[2])
			if not ok and entry[5] then
				for _, name in ipairs(entry[5]) do
					if name ~= entry[2] then
						ok, value = pcall(readInstanceProperty, instance, name)
						readName = name
						if ok then break end
					end
				end
			end
			if not ok then
				continue
			end
			-- Immutable values can wait for their first event. Capture reference
			-- identities and mutable table contents now.
			if typeof(value) == "Instance" or type(value) == "table" then
				if fingerprints == nil then
					fingerprints = {}
					state.propertyFingerprintByInstance[instance] = fingerprints
				end
				fingerprints[entry[3]] = propertyValueFingerprint(instance, readName, value)
			else
				if baselines == nil then
					baselines = table.create(#plan + 1)
					-- Keep this exact slot map if the configured schema later changes.
					baselines[1] = plan.slots
					state.propertyBaselineByInstance[instance] = baselines
				end
				baselines[slot + 1] = if value == nil then NIL_PROPERTY_BASELINE else value
			end
		end
	end

	local function shouldRecordAttributeDirty(
		instance: Instance,
		attributeName: string
	): (boolean, boolean, any, string, boolean, any)
		local value = instance:GetAttribute(attributeName)
		local cache = state.propertyFingerprintByInstance[instance]
		if cache == nil then
			cache = {}
			state.propertyFingerprintByInstance[instance] = cache
		end
		local key = "attribute:" .. attributeName
		local fingerprint = stableValueString(value)
		local previous = cache[key]
		cache[key] = fingerprint
		local directOk, directValue = encodeDirectValue(value)
		return previous == nil or previous ~= fingerprint, directOk, directValue, fingerprint, true, value
	end

	local function trackedOrLazyService(instance: Instance): string?
		local tracked = state.connectionServiceByInstance[instance]
		if tracked ~= nil then
			return tracked
		end
		if next(state.lazyObservedServices) ~= nil then
			local candidate = serviceNameForTrackedInstance(instance)
			if
				candidate ~= nil
				and state.lazyObservedServices[candidate]
				and not shouldIgnoreInstance(instance, candidate)
			then
				return candidate
			end
		end
		return nil
	end

	local function attrMapsMatchExact(cur: { [string]: any }, expected: { [string]: any }): boolean
		for k, v in pairs(cur) do
			if string.sub(k, 1, 4) ~= "RBX_" then
				local ev = expected[k]
				if ev == nil or not BridgeValueEquality.exactValuesEqual(v, ev) then
					return false
				end
			end
		end
		for k in pairs(expected) do
			if string.sub(k, 1, 4) ~= "RBX_" and cur[k] == nil then
				return false
			end
		end
		return true
	end

	local function connectAttributeChanged(instance: Instance, serviceName: string): RBXScriptConnection
		return instance.AttributeChanged:Connect(function(attributeName: string)
			proofLedger.events[serviceName] = api.attributeGeneration(serviceName) + 1
			if bulkExpectedProperties ~= nil then
				if
					activeBulkWrite ~= nil
					and activeBulkWrite[1] == instance
					and activeBulkWrite[2] == "@attribute"
					and activeBulkWrite[3] == attributeName
				then
					local expectedAttrs = bulkExpectedProperties["@attributes"]
					local perInst = if type(expectedAttrs) == "table" then expectedAttrs[instance] else nil
					if type(perInst) == "table" and type(perInst.keys) == "table" then
						perInst.keys[attributeName] = nil
					end
					local cache = state.propertyFingerprintByInstance[instance]
					if cache ~= nil then
						cache["attribute:" .. tostring(attributeName)] = stableValueString(instance:GetAttribute(attributeName))
					end
					return
				end
				local expectedAttrs = bulkExpectedProperties["@attributes"]
				local perInst = if type(expectedAttrs) == "table" then expectedAttrs[instance] else nil
				if type(perInst) == "table" and type(perInst.keys) == "table" then
					local rawExpected = perInst.keys[attributeName]
					if rawExpected ~= nil then
						local expectedVal = if rawExpected == perInst.nilSentinel then nil else rawExpected
						local currentVal = instance:GetAttribute(attributeName)
						if BridgeValueEquality.exactValuesEqual(currentVal, expectedVal) then
							perInst.keys[attributeName] = nil
							local cache = state.propertyFingerprintByInstance[instance]
							if cache ~= nil then
								cache["attribute:" .. tostring(attributeName)] = stableValueString(currentVal)
							end
							return
						end
					end
				end
			end
			-- Export guards need raw events, including expected writes and events
			-- excluded from Live Sync. Never reuse the filtered dirty generation.
			local observation = state.attributeObservations[serviceName]
			if observation and observation.active then
				observation.generation += 1
				observation.instance = instance
				observation.attribute = attributeName
				noteTouched(verifiedPushProof or proofNotes.pulled, serviceName, instance, "values", "@attributes")
			end
			if not state.syncbackProperties then
				return
			end
			if state.onlyCodeMode and not hasLuaSourceDescendant(instance) then
				return
			end
			local attribute = tostring(attributeName)
			local shouldRecord, directOk, directValue, fingerprint, valueCaptured, value =
				shouldRecordAttributeDirty(instance, attribute)
			if shouldRecord then
				if
					consumeExpectedInstanceEvent(
						state.expectedInstanceAttributes,
						instance,
						attribute,
						fingerprint,
						nil
					)
				then
					return
				end
				if
					not markDirectValue(
						instance,
						serviceName,
						"attribute",
						attribute,
						directOk,
						directValue,
						valueCaptured,
						value
					)
				then
					local details = changeDetailsForInstance(instance, "attribute", nil, attribute, "attribute changed")
					details.valueCaptured = directOk
					details.value = directValue
					details.journalValueCaptured = valueCaptured
					details.journalValue = value
					markDirty(serviceName, details)
				end
			end
		end)
	end

	promoteAttributeConnection = function(instance: Instance)
		local existing = state.instanceConnections[instance]
		local serviceName: string? = nil
		local addedNew = false
		if existing == nativeAttributeConnection then
			serviceName = state.connectionServiceByInstance[instance]
		elseif existing == nil and next(state.lazyObservedServices) ~= nil then
			local candidate = serviceNameForTrackedInstance(instance)
			if candidate ~= nil and state.lazyObservedServices[candidate] then
				serviceName = candidate
				state.connectionServiceByInstance[instance] = candidate
				addedNew = true
			end
		else
			return
		end
		if serviceName == nil then return end
		state.instanceConnections[instance] = connectAttributeChanged(instance, serviceName)
		if addedNew then
			state.connectedInstanceCount += 1
		end
	end

	local function promoteNativeAttributeConnections()
		if nativeAttributeRelay then
			nativeAttributeRelay.ready = false
		end
		materializeAllLazyServices()
		for instance, connection in pairs(state.instanceConnections) do
			local parent = nativeInitialParent(instance)
			if parent then
				state.parentBaselineByInstance[instance] = state.parentBaselineByInstance[instance] or parent
				state.lastParentByInstance[instance] = state.lastParentByInstance[instance] or instance.Parent
			end
			if connection == nativeAttributeConnection then
				promoteAttributeConnection(instance)
			end
		end
		table.clear(nativeParentReceipts)
		table.clear(incomingNotes)
	end

	local function armNativeAttributeRelay(relay)
		if nativeAttributeRelay ~= relay or relay.nativeArmed then
			return
		end
		relay.nativeArmed = true
		-- Studio waits for this for 2 s, so tracking starts with the next request.
		relay.ready = not state.persistentTracking
			and (state.started or state.trackingGuards[relay.pendingGuardId] ~= nil)
	end
	local function prepareNativeAttributeRelay(services: { string })
		if nativeAttributeRelay then return nativeAttributeRelay.path end
		if state.persistentTracking then return nil end
		local notify = Instance.new("ObjectValue")
		notify.Name = "ReniumAttributeJournal_" .. game:GetService("HttpService"):GenerateGUID(false)
		notify.Archivable = false
		local relay = { notify = notify, ready = false, nativeArmed = false, attributeGeneration = 0, path = { "CoreGui", notify.Name } }
		relay.services = {}
		for _, serviceName in ipairs(services) do
			relay.services[serviceName] = true
		end
		nativeAttributeRelay = relay
		relay.connection = notify.Changed:Connect(function(instance)
			if nativeAttributeRelay ~= relay then return end
			if instance == notify then
				armNativeAttributeRelay(relay)
				return
			elseif instance == nil then
				relay.nativeArmed = false
				if relay.cached then
					local retainedGuardId = relay.retainedGuardId
					verifiedPushProof, keptPushProof, proofNotes.pulled = nil, nil, nil
					releaseProofConnections(relay)
					releaseTagConnections()
					relay.connection:Disconnect()
					relay.frameConnection:Disconnect()
					relay.notify:Destroy()
					nativeAttributeRelay = nil
					if retainedGuardId ~= nil and state.trackingGuards[retainedGuardId] ~= nil then
						state.trackingGuards[retainedGuardId] = nil
						if not state.persistentTracking and next(state.trackingGuards) == nil then
							stopTracking()
							return
						end
					end
					if state.started then
						promoteNativeAttributeConnections()
					end
					return
				end
				promoteNativeAttributeConnections()
				return
			end
			relay.attributeGeneration += 1
			local proofService = proofServiceOf(instance)
			local proof = verifiedPushProof or proofNotes.pulled
			local written = if proof ~= nil and proof.written ~= nil then proof.written[instance] else nil
			local held = written ~= nil and attrMapsMatchExact(instance:GetAttributes(), written.relaySnapshot)
			if held then
				proof.attributes.generation += 1
			end
			if proofService ~= nil then
				proofLedger.events[proofService] = api.attributeGeneration(proofService) + 1
				proofLedger.attributes[proofService] = (proofLedger.attributes[proofService] or 0) + 1
				if held then
					proof.attributeServices[proofService] = (proof.attributeServices[proofService] or 0) + 1
					proof = proofNotes.earlier(proof)
				end
				noteTouched(proof, proofService, instance, "values", "@attributes")
			end
			if relay.cached and not state.persistentTracking then return end
			if bulkExpectedProperties ~= nil then
				if
					activeBulkWrite ~= nil
					and activeBulkWrite[1] == instance
					and activeBulkWrite[2] == "@attribute"
				then
					local attrName = activeBulkWrite[3]
					local expectedVal = activeBulkWrite[4]
					if type(attrName) == "string" and BridgeValueEquality.exactValuesEqual(instance:GetAttribute(attrName), expectedVal) then
						activeBulkWrite[5] = true
						return
					end
				end
				local expectedAttrs = bulkExpectedProperties["@attributes"]
				local perInst = if type(expectedAttrs) == "table" then expectedAttrs[instance] else nil
				if
					type(perInst) == "table"
					and (perInst.relayPending or 0) > 0
					and type(perInst.relaySnapshot) == "table"
				then
					if attrMapsMatchExact(instance:GetAttributes(), perInst.relaySnapshot) then
						perInst.relayPending -= 1
						return
					end
					perInst.relayPending = 0
				end
			end
			local connection = state.instanceConnections[instance]
			if connection ~= nil and connection ~= nativeAttributeConnection then return end
			local journal = state.changeJournal
			local candidateService = if connection == nil and next(state.lazyObservedServices) ~= nil
				then serviceNameForTrackedInstance(instance)
				else nil
			if
				connection == nil
				and (
					candidateService == nil
					or not state.lazyObservedServices[candidateService]
				)
				and (journal == nil or journal.nativeAdditions == nil)
			then
				return
			end
			local serviceName = state.connectionServiceByInstance[instance] or candidateService or serviceNameForTrackedInstance(instance)
			if serviceName == nil or shouldIgnoreInstance(instance, serviceName) then return end
			local observation = state.attributeObservations[serviceName]
			if observation and observation.active then
				observation.generation += 1
				observation.instance = instance
				observation.attribute = "*"
			end
			if not state.syncbackProperties then return end
			-- Initial binary attributes were loaded before parenting. An Attributes
			-- event on a new, attached object is an outside edit. This also catches
			-- another plugin's callback preceding our DescendantAdded callback.
			markDirty(serviceName, {
				instance = instance, action = "attributes", reason = "attributes changed",
				journalValueCaptured = true, journalValue = instance:GetAttributes(),
			})
		end)
		local frame = 0
		relay.frameConnection = game:GetService("RunService").Heartbeat:Connect(function()
			if relay.nativeArmed then
				frame += 1
				notify:SetAttribute("Frame", frame)
			end
		end)
		notify.Parent = game:GetService("CoreGui")
		return relay.path
	end

	local function disconnectInstance(instance: Instance, expectedServiceName: string?)
		if
			expectedServiceName ~= nil
			and state.connectionServiceByInstance[instance] ~= expectedServiceName
		then
			return
		end
		local attributeConnection = state.instanceConnections[instance]
		local observation = state.attributeObservations[state.connectionServiceByInstance[instance]]
		if observation and attributeConnection then
			observation.active = false
		end
		state.instanceConnections[instance] = nil
		state.connectionServiceByInstance[instance] = nil
		state.tagFingerprintByInstance[instance] = nil
		state.propertyFingerprintByInstance[instance] = nil
		state.parentBaselineByInstance[instance] = nil
		state.propertyBaselineByInstance[instance] = nil
		state.lastParentByInstance[instance] = nil
		if attributeConnection then
			state.connectedInstanceCount = math.max(0, state.connectedInstanceCount - 1)
			attributeConnection:Disconnect()
		end
		for _, connection in ipairs(state.fallbackPropertyConnections[instance] or {}) do
			connection:Disconnect()
		end
		state.fallbackPropertyConnections[instance] = nil
	end

	local function disconnectInstanceTree(instance: Instance, expectedServiceName: string?)
		for _, descendant in ipairs(instance:GetDescendants()) do
			disconnectInstance(descendant, expectedServiceName)
		end
		disconnectInstance(instance, expectedServiceName)
	end

	local function invalidateParentOrdinals(instance: Instance)
		local parent = instance.Parent
		local previous = state.lastParentByInstance[instance] or nativeInitialParent(instance)
		if previous == nil and next(state.lazyObservedServices) ~= nil then
			for cachedParent in pairs(state.ordinalCacheByParent) do
				invalidateSiblingOrdinals(cachedParent)
			end
		else
			invalidateSiblingOrdinals(previous)
		end
		invalidateSiblingOrdinals(parent)
		state.lastParentByInstance[instance] = parent
	end

	local nativeRootWindowServices: { [string]: boolean } = {}
	local nativeRootSettleServices: { [string]: boolean } = {}
	local nativeRootSettleUntil = 0
	function api.beginNativeRootWindow(services: { [string]: boolean })
		nativeRootWindowServices = services
	end
	function api.endNativeRootWindow()
		-- Roblox delivers the rebuilt geometry's property signals on later frames.
		nativeRootSettleServices = nativeRootWindowServices
		nativeRootSettleUntil = os.clock() + 0.5
		nativeRootWindowServices = {}
	end
	local function insideNativeRootWindow(serviceName: string): boolean
		return nativeRootWindowServices[serviceName] == true
			or nativeRootSettleServices[serviceName] == true and os.clock() < nativeRootSettleUntil
	end
	local NATIVE_ROOT_SIDE_EFFECTS = { cframe = true, size = true, position = true, orientation = true, rotation = true }
	local function recordInstancePropertyChange(instance: Instance, serviceName: string, property: string, sampleOnly: boolean?)
		property = RbxDomModule.getContentPropertyAliases(instance.ClassName)[string.lower(property)] or property
		-- A native geometry write rebuilds a MeshPart and moves its welded
		-- neighbours. Inside that window the transaction owns those physical
		-- side effects; the files are reapplied and verified afterwards.
		if NATIVE_ROOT_SIDE_EFFECTS[string.lower(property)] and insideNativeRootWindow(serviceName)
			and instance:IsA("BasePart") then
			shouldRecordPropertyDirty(instance, property)
			return
		end
		if string.lower(property) == "enabled" and instance:IsA("BaseScript") then
			property = "Disabled"
		end
		if string.lower(property) == "ignoreguiinset" and instance:IsA("ScreenGui") then
			property = "ScreenInsets"
		end
		local lowered = string.lower(property)
		if lowered == "name" then
			invalidateSiblingOrdinals(instance.Parent)
		end
		local shouldRecord, directOk, directValue, fingerprint, valueCaptured, value, readName, isUnknown =
			shouldRecordPropertyDirty(instance, property)
		-- A failed read is not an observed edit. Real engine events still record
		-- unreadable properties, but our post-setter sample must not invent one.
		if sampleOnly and not valueCaptured then
			return
		end
		if consumeExpectedInstanceEvent(state.expectedInstanceProperties, instance, lowered, fingerprint, nil) then
			return
		end
		if readName ~= nil and readName ~= property then
			property = readName
			-- An alias can signal before its canonical field. Match the canonical
			-- expectation and journal the name belonging to the captured value.
			if string.lower(property) ~= lowered
				and consumeExpectedInstanceEvent(state.expectedInstanceProperties, instance, string.lower(property), fingerprint, nil) then
				return
			end
		end
		if not shouldRecord or followsDescription(instance) or state.expectedDescriptions[instance] and isSuppressed() then
			return
		end
		local besides = state.written[instance]
		if besides ~= nil
			and (isUnknown or besides[property] or BridgeFollowers.isView(instance.ClassName, property)) then
			return
		end
		if not markDirectProperty(instance, serviceName, property, directOk, directValue, valueCaptured, value) then
			local details = changeDetailsForInstance(instance, "property", property, nil, "property changed")
			details.journalValueCaptured = valueCaptured
			details.journalValue = value
			markDirty(serviceName, details)
		end
	end

	function api.samplePropertyChange(instance: Instance, propertyName: string)
		local serviceName = trackedOrLazyService(instance)
		if serviceName ~= nil and isRelevantInstanceProperty(instance, propertyName) then
			recordInstancePropertyChange(instance, serviceName, propertyName, true)
		end
	end

	local function canonicalDerivedPropertyAlias(
		instance: Instance,
		className: string,
		propertyName: string
	): string?
		local lowered = string.lower(propertyName)
		if lowered == "enabled" and instance:IsA("BaseScript") then
			return "Disabled"
		end
		if className == "Camera" and CAMERA_FOV_PROPERTIES[lowered] then
			return "FieldOfView"
		end
		if (propertyName == "BrickColor" or propertyName == "Color3uint8") and instance:IsA("BasePart") then
			return "Color"
		end
		if
			(propertyName == "Position" or propertyName == "Orientation" or propertyName == "Rotation")
			and (instance:IsA("BasePart") or instance:IsA("Attachment"))
		then
			return "CFrame"
		end
		return axisViewOf(instance, lowered)
	end

	local function observePropertyChange(instance: Instance, serviceName: string, propertyName: string)
		local activeJournal = state.changeJournal
		if activeJournal ~= nil then
			if
				activeJournal.pendingNativeRemovalSet ~= nil
				and activeJournal.pendingNativeRemovalSet[instance]
			then
				return
			end
			if
				activeJournal.nativeEngineRemovedById ~= nil
				and isEngineMutationById(instance, activeJournal.nativeEngineRemovedById)
			then
				return
			end
		end
		if string.lower(propertyName) == "archivable" then
			updateTrackedArchivable(instance, serviceName)
		end
		if propertyName == "Parent" then
			invalidateParentOrdinals(instance)
		end
		-- CornerRadius aliases TopLeftRadius; record one canonical value.
		local className = instance.ClassName
		local property = if className == "UICorner" and propertyName == "CornerRadius"
			then "TopLeftRadius"
			else canonicalDerivedPropertyAlias(instance, className, propertyName) or propertyName
		if not isRelevantInstanceProperty(instance, property) then
			return
		end
		recordInstancePropertyChange(instance, serviceName, property)
		if instance.ClassName == "MeshPart" and property == "CollisionFidelity" then
			-- Box only signals before its value changes. Keep the immediate conflict
			-- sample, then read after the setter without polling other properties.
			task.defer(function()
				if trackedOrLazyService(instance) == serviceName then
					recordInstancePropertyChange(instance, serviceName, property)
				end
			end)
		end
	end

	local function connectPropertyChanges(instance: Instance, serviceName: string, refresh: boolean?)
		local connections = state.fallbackPropertyConnections[instance]
		if connections ~= nil then
			if not refresh then return end
			for _, connection in ipairs(connections) do
				connection:Disconnect()
			end
			table.clear(connections)
		else
			connections = {}
			state.fallbackPropertyConnections[instance] = connections
		end
		local isValueBase = instance:IsA("ValueBase")
		-- Destroying a script-containing ValueBase can also fire its Changed
		-- signal without changing Value. Subscribe to the property itself.
		local signal = if isValueBase then instance:GetPropertyChangedSignal("Value") else instance.Changed
		connections[#connections + 1] = signal:Connect(function(propertyName: any)
			observePropertyChange(instance, serviceName, if isValueBase then "Value" else tostring(propertyName))
		end)
		if isValueBase then
			-- ValueBase.Changed only fires for Value. Detached objects also need
			-- ordinary property observations: ItemChanged cannot see them there.
			local className = instance.ClassName
			local names = valuePropertySignalNamesByClass[className]
			if names == nil then
				names = { "Name", "Parent", "Archivable" }
				local seen = { name = true, parent = true, archivable = true, value = true }
				for key, name in pairs((state.propertyNamesByClass or {})[className] or {}) do
					local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(className, name)
					if not seen[key] and descriptor ~= nil
						and (descriptor.scriptability == "ReadWrite" or descriptor.scriptability == "Read") then
						-- Reflection can describe a property absent from this Studio.
						local ok = pcall(instance.GetPropertyChangedSignal, instance, name)
						if ok then
							names[#names + 1] = name
						end
					end
				end
				valuePropertySignalNamesByClass[className] = names
			end
			for _, name in ipairs(names) do
				connections[#connections + 1] = instance:GetPropertyChangedSignal(name):Connect(function()
					observePropertyChange(instance, serviceName, name)
				end)
			end
		end
	end

	local function refreshValuePropertySignals(previousCandidates: PropertyNameSetByClass?)
		local changedClasses = {}
		for className in pairs(valuePropertySignalNamesByClass) do
			local previous = if previousCandidates then previousCandidates[className] else nil
			local current = if state.propertyNamesByClass then state.propertyNamesByClass[className] else nil
			if not expectedValuesEqual(previous, current) then
				changedClasses[className] = true
				valuePropertySignalNamesByClass[className] = nil
			end
		end
		if next(changedClasses) == nil then return end
		-- A schema can change while a transaction retains detached observers.
		-- Refresh only affected ValueBase classes, without resetting their journal.
		for instance in pairs(state.fallbackPropertyConnections) do
			if changedClasses[instance.ClassName] then
				connectPropertyChanges(instance, state.connectionServiceByInstance[instance], true)
			end
		end
	end

	local function releaseDetachedObserver(instance: Instance, serviceName: string)
		local journal = state.changeJournal
		if journal ~= nil then
			journal.detachedInstances[instance] = nil
		end
		if state.itemChangedAvailable and state.connectionServiceByInstance[instance] == serviceName then
			for _, connection in ipairs(state.fallbackPropertyConnections[instance] or {}) do
				connection:Disconnect()
			end
			state.fallbackPropertyConnections[instance] = nil
		end
	end

	local function retainDetachedObserver(instance: Instance, serviceName: string)
		local journal = state.changeJournal
		if journal == nil or not journal.services[serviceName]
			or journal.detachedInstances[instance] == serviceName then return end
		if state.connectionServiceByInstance[instance] ~= serviceName then
			if not state.lazyObservedServices[serviceName] or shouldIgnoreInstance(instance, serviceName) then
				return
			end
			state.connectionServiceByInstance[instance] = serviceName
			state.instanceConnections[instance] = nativeAttributeConnection
			state.connectedInstanceCount += 1
		end
		journal.detachedInstances[instance] = serviceName
		promoteAttributeConnection(instance)
		-- DataModel.ItemChanged stops observing an object outside the DataModel.
		-- Keep the local signal only for the detached transaction interval.
		connectPropertyChanges(instance, serviceName)
	end

	releaseJournalObservers = function(journal)
		for instance, serviceName in pairs(journal.detachedInstances) do
			local current = state.changeJournal
			if current ~= nil and current ~= journal and current.detachedInstances[instance] ~= nil then
				-- A newer journal took ownership while the old cleanup was retained.
				journal.detachedInstances[instance] = nil
				continue
			end
			if state.connectionServiceByInstance[instance] == serviceName then
				local service = state.serviceRoots[serviceName]
				if service ~= nil and instance:IsDescendantOf(service) then
					releaseDetachedObserver(instance, serviceName)
				else
					disconnectInstance(instance, serviceName)
				end
			end
			journal.detachedInstances[instance] = nil
		end
	end

	local constraintByClass: { [string]: boolean } = {}
	local refPropsByClass: { [string]: { string } | false } = {}
	local simpleNativeClassCache: { [string]: boolean } = {}

	-- `bulk` holds what is the same for every instance of one service: which
	-- of them a capture leaves out, which bear tags, which classes are constraints.
	local function connectInstance(instance: Instance, serviceName: string, primeCurrentValues: boolean?, nativeInsertion: boolean?, serializedInsertion: boolean?, bulk: any?)
		local connectedServiceName = state.connectionServiceByInstance[instance]
		if state.instanceConnections[instance] ~= nil then
			if connectedServiceName == serviceName then
				return
			end
			disconnectInstance(instance, connectedServiceName)
		end
		local className = instance.ClassName
		local constraint
		if bulk ~= nil then
			if instance == bulk.camera or not bulk.included(instance, className) then
				return
			end
			constraint = bulk.constraints[className]
			if constraint == nil then
				constraint = instance:IsA("Constraint")
				bulk.constraints[className] = constraint
			end
		else
			if not nativeInsertion and shouldIgnoreInstance(instance, serviceName) then
				return
			end
			constraint = constraintByClass[className]
			if constraint == nil then
				constraint = instance:IsA("Constraint")
				constraintByClass[className] = constraint
			end
		end
		local nativeAttributes = nativeAttributeRelay ~= nil and nativeAttributeRelay.ready
			and nativeAttributeRelay.services[serviceName] == true
		state.connectionServiceByInstance[instance] = serviceName
		local journal = state.changeJournal
		-- Existing constraints can notify as well when package contents are
		-- staged. Their first unchanged notification needs a baseline too.
		if constraint then
			primeCurrentProperties(instance)
		end
		if nativeInsertion or serializedInsertion then
			-- Constraint references can notify again when the loaded hierarchy
			-- becomes live. Compare against their loaded identities so those
			-- notifications stay no-ops while real reference edits are journaled.
			local refProps = refPropsByClass[className]
			if refProps == nil then
				local names = RbxDomModule.getReferencePropertyNames(className)
				refProps = if #names > 0 then names else false
				refPropsByClass[className] = refProps
			end
			if refProps ~= false then
				for _, propertyName in ipairs(refProps) do
					primeExpectedProperty(instance, propertyName)
				end
			end
		end
		if nativeInsertion and nativeAttributes and state.itemChangedAvailable then
			-- Shared property/attribute signals are already armed. No tag scan or
			-- duplicate parent maps are needed for a proved untagged native class.
			if not (journal and journal.nativeUntaggedClasses and journal.nativeUntaggedClasses[className]) then
				local tags = tagFingerprint(instance)
				state.tagFingerprintByInstance[instance] = if tags == "" then nil else tags
			end
			state.instanceConnections[instance] = nativeAttributeConnection
			state.connectedInstanceCount += 1
			return
		end
		local tags = if bulk ~= nil and bulk.tagged[instance] == nil then "" else tagFingerprint(instance)
		state.tagFingerprintByInstance[instance] = if tags == "" then nil else tags

		if primeCurrentValues or state.expectedFreshInstances[instance] then
			-- The native loader sets ordinary values before exposing its objects.
			-- Keep Parent for delayed insertion events. A property or attribute
			-- event without a baseline remains a change, never a no-op.
			if nativeInsertion or serializedInsertion then
				-- Parent already is an identity; do not allocate a property table
				-- and stringify it for every object in a full replacement.
				state.parentBaselineByInstance[instance] = instance.Parent or NIL_PROPERTY_BASELINE
			else
				shouldRecordPropertyDirty(instance, "Parent")
				primeCurrentProperties(instance)
			end
			local fingerprints = state.propertyFingerprintByInstance[instance]
			if not nativeAttributes and not serializedInsertion then
				-- A deserialized payload finished its attribute writes before these
				-- listeners existed. Capture later edits at event time; copying every
				-- initial attribute map adds no protection against outside writes.
				for attributeName, value in pairs(instance:GetAttributes()) do
					if fingerprints == nil then
						fingerprints = {}
						state.propertyFingerprintByInstance[instance] = fingerprints
					end
					fingerprints["attribute:" .. attributeName] = stableValueString(value)
				end
			end
		end

		state.lastParentByInstance[instance] = instance.Parent
		if not state.itemChangedAvailable then
			connectPropertyChanges(instance, serviceName)
		end

		state.instanceConnections[instance] = if nativeAttributes then nativeAttributeConnection
			else connectAttributeChanged(instance, serviceName)
		state.connectedInstanceCount += 1
	end

	prepareParentObservers = function(instances: { Instance }, nextParent: Instance?, token: any, serializedInsertion: boolean?)
		local serviceName = serviceNameForTrackedInstance(nextParent or instances[1])
		if serviceName == nil then
			return
		end
		local acquired = {}
		token.complete = function(cancelled: boolean?)
			if cancelled then
				for instance, connection in pairs(acquired) do
					if (state.instanceConnections[instance] or false) == connection
						and not instance:IsDescendantOf(game) then
						if state.changeJournal ~= nil then
							state.changeJournal.detachedInstances[instance] = nil
						end
						disconnectInstance(instance, serviceName)
					end
				end
			end
			table.clear(acquired)
			token.complete = nil
		end
		-- The parent setter can run other plugins' callbacks before DescendantAdded
		-- reaches ours. Observe the detached values before exposing the subtree.
		local ok, result = pcall(function()
			for _, instance in ipairs(instances) do
				if nextParent ~= nil and state.instanceConnections[instance] == nil then
					acquired[instance] = false
					-- A detached native payload has finished setting its properties.
					-- Keep all observers and Parent/attribute baselines; ordinary
					-- property events without a baseline remain outside edits.
					connectInstance(instance, serviceName, true, nil, serializedInsertion)
					acquired[instance] = state.instanceConnections[instance] or false
				end
				-- Serialized children are exposed by the immediately following root
				-- Parent setter. ItemChanged observes them before DescendantAdded;
				-- any actual removal arms the detached fallback before they leave.
				-- Keep the root fallback and all ordinary/deferred preparation paths.
				if not serializedInsertion or not state.itemChangedAvailable or nextParent == nil or instance == instances[1] then
					retainDetachedObserver(instance, serviceName)
				end
			end
		end)
		if not ok then
			api.cancelExpectedEvent(token)
			error(result, 0)
		end
	end

	local function connectExistingDescendants(
		descendants: { Instance },
		serviceName: string,
		sharedTagged: { [Instance]: boolean }?
	)
		local started = os.clock()
		local bulk = nil
		local service = state.serviceRoots[serviceName]
		local included = if type(config.exportInclusionUnder) == "function" and service ~= nil
			then config.exportInclusionUnder(serviceName, service)
			else nil
		if included ~= nil then
			bulk = { included = included, camera = Workspace.CurrentCamera, tagged = sharedTagged or taggedInstances(), constraints = {} }
		end
		local nativeAttributes = nativeAttributeRelay ~= nil and nativeAttributeRelay.ready
			and nativeAttributeRelay.services[serviceName] == true
		if bulk ~= nil and nativeAttributes and state.itemChangedAvailable and not state.onlyCodeMode then
			local includedFn = bulk.included
			local neverSerialized = if type(config.neverSerializedClasses) == "table"
				then config.neverSerializedClasses
				else nil
			local taggedMap = bulk.tagged
			local constraintsMap = bulk.constraints
			local camera = bulk.camera
			local connMap = state.instanceConnections
			local serviceMap = state.connectionServiceByInstance
			local tagMap = state.tagFingerprintByInstance
			local lastParentMap = state.lastParentByInstance
			local expectedFresh = state.expectedFreshInstances
			local hasFresh = next(expectedFresh) ~= nil
			local hasTagged = next(taggedMap) ~= nil
			local added = 0
			local yielded = false
			local sliceDeadline = os.clock() + 0.15
			local canYield = type(coroutine.isyieldable) == "function" and coroutine.isyieldable()
			for idx, descendant in ipairs(descendants) do
				if canYield and idx % 1024 == 0 and os.clock() >= sliceDeadline then
					task.wait()
					yielded = true
					sliceDeadline = os.clock() + 0.15
					if not state.watchedServices[serviceName] then
						return
					end
				end
				if yielded and service ~= nil and (descendant.Parent == nil or not descendant:IsDescendantOf(service)) then
					continue
				end
				if connMap[descendant] ~= nil then
					if serviceMap[descendant] ~= serviceName then
						connectInstance(descendant, serviceName, nil, nil, nil, bulk)
					end
					continue
				end
				if descendant == camera then
					continue
				end
				local className = descendant.ClassName
				if neverSerialized ~= nil then
					if neverSerialized[className] == true then
						continue
					end
				elseif not includedFn(descendant, className) then
					continue
				end
				local constraint = constraintsMap[className]
				if constraint == nil then
					constraint = descendant:IsA("Constraint")
					constraintsMap[className] = constraint
				end
				if constraint or (hasFresh and expectedFresh[descendant]) or (hasTagged and taggedMap[descendant]) then
					connectInstance(descendant, serviceName, nil, nil, nil, bulk)
				else
					serviceMap[descendant] = serviceName
					tagMap[descendant] = nil
					lastParentMap[descendant] = descendant.Parent
					connMap[descendant] = nativeAttributeConnection
					added += 1
				end
			end
			state.connectedInstanceCount += added
		else
			local yielded = false
			local sliceDeadline = os.clock() + 0.15
			local canYield = type(coroutine.isyieldable) == "function" and coroutine.isyieldable()
			for idx, descendant in ipairs(descendants) do
				if canYield and idx % 1024 == 0 and os.clock() >= sliceDeadline then
					task.wait()
					yielded = true
					sliceDeadline = os.clock() + 0.15
					if not state.watchedServices[serviceName] then
						return
					end
				end
				if yielded and service ~= nil and (descendant.Parent == nil or not descendant:IsDescendantOf(service)) then
					continue
				end
				if not state.onlyCodeMode or hasLuaSourceDescendant(descendant) then
					connectInstance(descendant, serviceName, nil, nil, nil, bulk)
				end
			end
		end
		if type(config.profileStep) == "function" then
			config.profileStep(`tracking: {serviceName} observers`, started, { instances = #descendants })
		end
	end

	-- A native insertion can run without change tracking (a filtered push
	-- outside Live Sync). Its creation receipts still need the parent of each
	-- new object, so record additions from the shared export signal.
	local function recordUntrackedNativeAddition(service: Instance, serviceName: string, instance: Instance, exportIncluded: boolean?)
		local journal = state.changeJournal
		local additions = if journal and journal.nativeAdditions then journal.nativeAdditions[serviceName] else nil
		if additions == nil or additions[instance] ~= nil then
			return
		end
		if shouldIgnoreInstance(instance, serviceName, exportIncluded) then
			return
		end
		local parent = instance.Parent
		if parent ~= nil and instance:IsDescendantOf(service) then
			additions[instance] = parent
			invalidateSiblingOrdinals(parent)
		end
	end

	local function connectDescendantAdded(service: Instance, serviceName: string, signals: any): RBXScriptConnection
		return service.DescendantAdded:Connect(function(instance)
			state.arrived, state.arrivedTags = instance, CollectionService:GetTags(instance)
			api.quiet.came(instance)
			local journal = state.changeJournal
			local nativeAdditions = if journal then journal.nativeAdditions else nil
			-- The end of an import tells a proof of the whole service at once.
			if nativeAdditions ~= nil and not state.onlyCodeMode
				and (verifiedPushProof == nil or proofNotes.whole(verifiedPushProof, serviceName)) then
				local additions = nativeAdditions[serviceName]
				if additions ~= nil and additions[instance] == nil
					and state.connectionServiceByInstance[instance] == nil
					and state.expectedStructuralByInstance[instance] == nil
				then
					local fastInclude = journal.nativeFastInclusion and journal.nativeFastInclusion[serviceName]
					local className = instance.ClassName
					local currentCamera = journal.nativeCurrentCamera
					local included
					if fastInclude ~= nil then
						if instance == currentCamera then
							included = false
						else
							local cache = journal.nativeIncludedClasses[serviceName]
							local cached = cache[className]
							if cached == nil then
								cached = fastInclude(instance, className)
								cache[className] = cached
							end
							included = cached
						end
					else
						included = not shouldIgnoreInstance(instance, serviceName, nil)
					end
					if included then
						local parent = instance.Parent
						if parent ~= nil and (parent == service or additions[parent] ~= nil or instance:IsDescendantOf(service)) then
							additions[instance] = parent
							journal.nativeDirtyExportServices[serviceName] = instance
							if signals.added ~= nil then
								if not instance.Archivable then
									updateTrackedArchivable(instance, serviceName, true)
								end
								local simple = simpleNativeClassCache[className]
								if simple == nil then
									local isConstraint = constraintByClass[className]
									if isConstraint == nil then
										isConstraint = instance:IsA("Constraint")
										constraintByClass[className] = isConstraint
									end
									local refProps = refPropsByClass[className]
									if refProps == nil then
										local names = RbxDomModule.getReferencePropertyNames(className)
										refProps = if #names > 0 then names else false
										refPropsByClass[className] = refProps
									end
									simple = (not isConstraint) and (refProps == false)
									simpleNativeClassCache[className] = simple
								end
								if simple and journal.nativeDirectService[serviceName]
									and journal.nativeUntaggedClasses ~= nil
									and journal.nativeUntaggedClasses[className] == true
								then
									state.connectionServiceByInstance[instance] = serviceName
									state.instanceConnections[instance] = nativeAttributeConnection
									state.connectedInstanceCount += 1
									return
								end
								connectInstance(instance, serviceName, true, true)
							end
							return
						end
					elseif instance ~= currentCamera then
						return
					end
				end
			end
			local included = if exportStructureObserver then exportStructureObserver(serviceName, instance) else nil
			noteStructure(serviceName, instance, included, true)
			if included then
				releaseRetainedHold()
			end
			if signals.added then
				signals.added(instance, included)
			else
				recordUntrackedNativeAddition(service, serviceName, instance, included)
			end
		end)
	end

	local function ensureServiceSignals(serviceName: string)
		local signals = serviceSignals[serviceName]
		if signals ~= nil then return signals end
		signals = { connections = {} }
		serviceSignals[serviceName] = signals
		local service = game:GetService(serviceName)
		signals.connections[1] = connectDescendantAdded(service, serviceName, signals)
		signals.connections[2] = service.DescendantRemoving:Connect(function(instance)
			local included = if exportStructureObserver then exportStructureObserver(serviceName, instance) else nil
			noteStructure(serviceName, instance, included, false)
			if included then
				releaseRetainedHold()
			end
			if signals.removing then
				signals.removing(instance, included)
			end
		end)
		return signals
	end

	local function releaseServiceSignals(serviceName: string)
		local signals = serviceSignals[serviceName]
		if signals == nil then return end
		signals.added = nil
		signals.removing = nil
		if exportStructureObserver == nil then
			for _, connection in pairs(signals.connections) do
				connection:Disconnect()
			end
			serviceSignals[serviceName] = nil
		end
	end

	function api.setBulkExpectedProperties(expected: { [string]: { [Instance]: any } }?, activeWrite: { any }?)
		if expected ~= bulkExpectedProperties then
			bulkSideEffectObserved = false
		end
		if expected == nil and bulkExpectedProperties ~= nil then
			local bulkTags = bulkExpectedProperties["@tags"]
			if type(bulkTags) == "table" then
				local expiresAt = os.clock() + 0.5
				for tag, instMap in pairs(bulkTags) do
					if type(tag) == "string" and type(instMap) == "table" then
						recentBulkTagExpectations[tag] = {
							instances = instMap,
							expiresAt = expiresAt,
						}
					end
				end
			end
		elseif expected ~= nil then
			table.clear(recentBulkTagExpectations)
		end
		activeBulkWrite = activeWrite
		if expected ~= nil then
			bulkExpectedProperties = expected
			return
		end
		-- The deferred signals of the last writes come once this thread is through.
		local ended = bulkExpectedProperties
		task.defer(function()
			if bulkExpectedProperties == ended then
				bulkExpectedProperties = nil
			end
		end)
	end

	function api.hasBulkSideEffectObserved(): boolean
		return bulkSideEffectObserved
	end

	-- When what a save writes last changed, in Unix milliseconds, 0 for never.
	-- Live Sync's own observers run only during a session, these always do.
	local changedAt: number? = nil
	local lastStep: string? = nil
	local function noteChange()
		changedAt = BridgePace.unixMillis()
	end
	-- The last step to undo that holds more than Studio's own changes.
	function api.undoStep(): string?
		local canUndo, name = game:GetService("ChangeHistoryService"):GetCanUndo()
		return if canUndo and name ~= "rbx (read)" then (string.gsub(name, " %(read%)$", "")) else nil
	end

	-- Whether a signal of the whole game tells of something a save writes: the
	-- plugins' own windows signal there too.
	function api.isSavedChange(instance: any, property: string?): boolean
		if typeof(instance) ~= "Instance" or proofServiceOf(instance) == nil or shouldIgnoreInstance(instance) then
			return false
		end
		-- Studio adds the services a place file lacks after it has opened.
		if property == nil and instance.Parent == game then
			return false
		end
		local descriptor = property and RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, property)
		return not descriptor or descriptor.serialization ~= "DoesNotSerialize"
	end

	-- After a change they look away for a moment, so a push of thousands of
	-- instances costs what one costs.
	local function watchItems()
		local connections = {}
		local function note()
			if #connections == 0 then
				return
			end
			noteChange()
			for _, connection in connections do
				connection:Disconnect()
			end
			table.clear(connections)
			task.delay(0.1, watchItems)
		end
		local function noteItem(instance: any, property: string?)
			if api.isSavedChange(instance, property) then
				note()
			end
		end
		table.insert(connections, (game :: any).ItemChanged:Connect(noteItem))
		table.insert(connections, game.DescendantAdded:Connect(noteItem))
		for serviceName in allowedServices do
			local service = game:FindService(serviceName)
			if service then
				table.insert(connections, service.DescendantRemoving:Connect(function(instance)
					if not shouldIgnoreInstance(instance) then
						note()
					end
				end))
			end
		end
	end

	-- Studio signals no change of the collision groups, so whoever asks for
	-- what changed has them compared first.
	function api.noteCollisionGroups()
		if not config.collisionGroups.haveChanged() then
			return
		end
		if changedAt then
			noteChange()
		end
		if exportPropertyObserver then
			exportPropertyObserver(Workspace, "CollisionGroupData")
		end
		if state.watchedServices.Workspace then
			observePropertyChange(Workspace, "Workspace", "CollisionGroupData")
		end
	end

	api.quiet = config.quietValues.create(function(): { Instance }
		local services = {}
		for serviceName in allowedServices do
			table.insert(services, game:FindService(serviceName))
		end
		return services
	end, function(instance: Instance): boolean
		return proofServiceOf(instance) ~= nil
	end, function(instance: Instance, propertyName: string)
		if changedAt then
			noteChange()
		end
		if exportPropertyObserver then
			exportPropertyObserver(instance, propertyName)
		end
		local serviceName = proofServiceOf(instance)
		if serviceName ~= nil and state.watchedServices[serviceName] and state.syncbackProperties
			and not state.onlyCodeMode and not shouldIgnoreInstance(instance, serviceName) then
			recordInstancePropertyChange(instance, serviceName, propertyName)
		end
	end)

	function api.watchChanges()
		api.noteCollisionGroups()
		lastStep = api.undoStep()
		changedAt = 0
		if lastStep then
			noteChange()
		end
		local history = game:GetService("ChangeHistoryService")
		for _, signal in { history.OnUndo, history.OnRedo, history.OnRecordingFinished } do
			signal:Connect(noteChange)
		end
		watchItems()
	end

	-- Attributes, tags and Terrain fire nothing above, but leave a step to undo.
	function api.changedAt(): number?
		if changedAt then
			local step = api.undoStep()
			if step ~= lastStep then
				lastStep = step
				if step then
					noteChange()
				end
			end
		end
		return changedAt
	end

	function api.isItemChangedActive(): boolean
		return state.itemChangedAvailable and propertySignal ~= nil
	end

	local function isPureDerivedBulkAlias(
		instance: Instance,
		className: string,
		propStr: string,
		activeProp: any
	): boolean
		if type(activeProp) ~= "string" then
			return false
		end
		if activeProp == "@attribute" and (propStr == "Attributes" or propStr == "AttributesSerialize") then
			return true
		end
		return canonicalDerivedPropertyAlias(instance, className, propStr) == activeProp
	end

	local ensurePropertySignal: () -> boolean

	local function canonicalBulkPropName(instance: Instance, className: string, propertyName: string): string
		local byProp = canonicalBulkPropByClass[className]
		if byProp == nil then
			byProp = {}
			canonicalBulkPropByClass[className] = byProp
		end
		local cached = byProp[propertyName]
		if cached ~= nil then
			return cached
		end
		local result = propertyName
		local alias = RbxDomModule.getContentPropertyAliases(className)[string.lower(propertyName)]
		if alias ~= nil then
			result = alias
		else
			local derived = canonicalDerivedPropertyAlias(instance, className, propertyName)
			if derived ~= nil then
				result = derived
			elseif string.lower(propertyName) == "ignoreguiinset" and instance:IsA("ScreenGui") then
				result = "ScreenInsets"
			elseif className == "UICorner" and propertyName == "CornerRadius" then
				result = "TopLeftRadius"
			end
		end
		byProp[propertyName] = result
		return result
	end

	local function isRawPropertyIgnoredFast(instance: Instance, className: string, propStr: string): boolean
		if
			state.onlyCodeMode
			or not state.syncbackProperties
			or state.propertyNamesByClass == nil
			or (exportPropertyObserver ~= nil and exportPropertyRelevant == nil)
			or propStr == "Tags"
			or propStr == "Archivable"
			or propStr == "Parent"
			or propStr == "Name"
		then
			return false
		end
		local byProp = rawPropIgnoredByClass[className]
		if byProp == nil then
			byProp = {}
			rawPropIgnoredByClass[className] = byProp
		end
		local cached = byProp[propStr]
		if cached ~= nil then
			return cached
		end
		local ignored = not isRelevantInstanceProperty(instance, propStr)
			and (exportPropertyObserver == nil or not (exportPropertyRelevant :: (string, string) -> boolean)(className, propStr))
		byProp[propStr] = ignored
		return ignored
	end

	-- A bulk write of one property, of "Attributes" or of "Tags": to
	-- `instances`, or to more than it lists.
	function api.noteBulkExportChange(serviceName: string, written: string, instances: { Instance }?)
		local proof = verifiedPushProof or proofNotes.pulled
		if instances == nil then
			noteTouched(proof, serviceName, nil, "")
			return
		end
		local field = if written == "Attributes" then "@attributes" elseif written == "Tags" then "@tags" else written
		for _, instance in ipairs(instances) do
			noteTouched(proof, serviceName, instance, "values", field)
		end
	end

	local function updateExpectedPropertyCache(instance: Instance, propKey: any, value: any)
		local cache = state.propertyFingerprintByInstance[instance]
		if cache ~= nil then
			cache[propertyCacheKey(instance, propKey)] = nil
		end
		local baselines = state.propertyBaselineByInstance[instance]
		if baselines ~= nil then
			local slot = baselines[1][propertyCacheKey(instance, propKey)]
			if slot ~= nil then
				baselines[slot] = if value == nil then NIL_PROPERTY_BASELINE else value
			end
		end
	end

	ensurePropertySignal = function(): boolean
		if propertySignal ~= nil then return true end
		local itemChanged = (game :: any).ItemChanged
		if itemChanged == nil then return false end
		local function noteItem(instance: Instance, propertyName: any)
			local isInst = typeof(instance) == "Instance"
			local propStr = if type(propertyName) == "string" then propertyName else tostring(propertyName)
			local className: string? = if isInst then instance.ClassName else nil
			if isInst and isRawPropertyIgnoredFast(instance, className :: string, propStr) then
				return
			end
			if bulkExpectedProperties ~= nil and isInst then
				local instClass = className :: string
				local activeSideEffectCandidate = false
				if activeBulkWrite ~= nil and activeBulkWrite[1] ~= nil then
					if activeBulkWrite[1] == instance then
						local activeProp = activeBulkWrite[2]
						if
							propStr == activeProp
							or isPureDerivedBulkAlias(instance, instClass, propStr, activeProp)
							or not isRelevantInstanceProperty(instance, propStr)
						then
							updateExpectedPropertyCache(instance, activeProp, activeBulkWrite[3])
							return
						end
						if
							type(activeProp) == "string"
							and canonicalBulkPropName(instance, instClass, propStr)
								== canonicalBulkPropName(instance, instClass, activeProp)
						then
							bulkSideEffectObserved = true
							updateExpectedPropertyCache(instance, activeProp, activeBulkWrite[3])
							return
						end
						-- The push names a value it knows to change along.
						local besides = state.written[instance]
						activeSideEffectCandidate = besides == nil or not besides[propStr]
					elseif isRelevantInstanceProperty(instance, propStr) then
						activeSideEffectCandidate = true
					end
				end
				local lookupName = propStr
				local byInstance = bulkExpectedProperties[lookupName]
				if byInstance == nil then
					local canonical = canonicalBulkPropName(instance, instClass, propStr)
					if canonical ~= propStr then
						lookupName = canonical
						byInstance = bulkExpectedProperties[lookupName]
					end
				end
				if byInstance ~= nil then
					local expected = byInstance[instance]
					if expected ~= nil then
						local matched = false
						local current: any = nil
						local expectedType = type(expected)
						if expectedType == "number" or expectedType == "boolean" then
							current = (instance :: any)[lookupName]
							matched = current == expected
								or (expectedType == "number" and type(current) == "number" and BridgeValueEquality.valuesEqual(current, expected))
						else
							local okRead, readVal = pcall(readInstanceProperty, instance, lookupName)
							current = readVal
							matched = okRead and (current == expected or BridgeValueEquality.valuesEqual(current, expected))
						end
						if matched then
							if lookupName ~= propStr and not isPureDerivedBulkAlias(instance, instClass, propStr, lookupName) then
								bulkSideEffectObserved = true
							end
							if lookupName == propertyName and lookupName ~= "Color" and lookupName ~= "CFrame"
								and state.serviceNameByRoot[instance] == nil then
								byInstance[instance] = nil
							end
							updateExpectedPropertyCache(instance, lookupName, current)
							return
						end
					end
				end
				if activeSideEffectCandidate then
					bulkSideEffectObserved = true
				end
			end
			if exportPropertyObserver then
				exportPropertyObserver(instance, propertyName)
			end
			if state.itemChangedAvailable and typeof(instance) == "Instance" then
				local property = string.lower(tostring(propertyName or ""))
				local trackedService = state.connectionServiceByInstance[instance]
				-- A service has a watcher of its own.
				if trackedService == nil and state.serviceNameByRoot[instance] == nil then
					if next(state.lazyObservedServices) ~= nil then
						local candidate = serviceNameForTrackedInstance(instance)
						if
							candidate ~= nil
							and state.lazyObservedServices[candidate]
							and not shouldIgnoreInstance(instance, candidate)
						then
							trackedService = candidate
						end
					end
				end
				if trackedService ~= nil then
					if property == "fluidfidelity" then
						-- ItemChanged comes before the engine takes this value, and
						-- once it has, only Changed says so.
						local taken
						taken = instance.Changed:Connect(function(name: string)
							if name ~= "FluidFidelity" then return end
							taken:Disconnect()
							if trackedOrLazyService(instance) == trackedService then
								observePropertyChange(instance, trackedService, name)
							end
						end)
					else
						observePropertyChange(instance, trackedService, tostring(propertyName))
					end
				elseif property == "parent" or property == "name" then
					local above = instance.Parent
					while above ~= nil and above ~= game and state.serviceNameByRoot[above] == nil do
						above = above.Parent
					end
					if above ~= nil and above ~= game then
						noteUnobservedSiblingChange(instance)
					end
				elseif property == "archivable" then
					local serviceName = serviceNameForTrackedInstance(instance)
					if serviceName ~= nil then
						updateTrackedArchivable(instance, serviceName)
					end
				end
				if property == "tags" then
					markTagChange(instance, "Tags", true)
				end
			end
		end
		propertySignal, api.noteItem = itemChanged:Connect(noteItem), noteItem
		return true
	end

	-- Export invalidation remains active when Live Sync/transaction tracking stops.
	-- Sharing the engine subscriptions avoids dispatching each event into Lua twice.
	-- Whether both are told of all changes.
	function api.observeExports(
		structure: (string, Instance) -> boolean?,
		property: (Instance, any) -> (),
		propertyRelevant: ((string, string) -> boolean)?
	): boolean
		exportStructureObserver = structure
		exportPropertyObserver = property
		exportPropertyRelevant = propertyRelevant
		table.clear(rawPropIgnoredByClass)
		for serviceName in pairs(allowedServices) do
			ensureServiceSignals(serviceName)
		end
		return ensurePropertySignal()
	end

	local function reconcileServiceConnections(descendants: { Instance }, serviceName: string)
		local desired = {}
		for _, descendant in ipairs(descendants) do
			if
				not shouldIgnoreInstance(descendant, serviceName)
				and (not state.onlyCodeMode or hasLuaSourceDescendant(descendant))
			then
				desired[descendant] = true
				connectInstance(descendant, serviceName)
			end
		end
		local disconnect = {}
		for instance in pairs(state.instanceConnections) do
			if state.connectionServiceByInstance[instance] == serviceName and not desired[instance] then
				table.insert(disconnect, instance)
			end
		end
		for _, instance in ipairs(disconnect) do
			disconnectInstance(instance, serviceName)
		end
	end

	local function reconcileAncestorConnections(instance: Instance, service: Instance, serviceName: string)
		local current = instance.Parent
		while current ~= nil and current ~= service and current:IsDescendantOf(service) do
			-- Full-mode connections already cover the connected ancestor's chain.
			-- Code-only mode must still reconsider every ancestor's source count.
			if not state.onlyCodeMode and state.connectionServiceByInstance[current] == serviceName then
				break
			end
			if not state.onlyCodeMode or hasLuaSourceDescendant(current) then
				connectInstance(current, serviceName)
			else
				disconnectInstance(current, serviceName)
			end
			current = current.Parent
		end
	end

	materializeLazyService = function(serviceName: string, sharedTagged: { [Instance]: boolean }?)
		if not state.lazyObservedServices[serviceName] then
			return
		end
		state.lazyObservedServices[serviceName] = nil
		local service = state.serviceRoots[serviceName]
		if service == nil then
			return
		end
		connectExistingDescendants(service:GetDescendants(), serviceName, sharedTagged)
	end

	materializeAllLazyServices = function()
		if next(state.lazyObservedServices) == nil then
			return
		end
		local tagged = taggedInstances()
		for serviceName in pairs(table.clone(state.lazyObservedServices)) do
			materializeLazyService(serviceName, tagged)
		end
	end

	local function ensureService(serviceName: string, sharedTagged: { [Instance]: boolean }?, lazy: boolean?)
		if state.watchedServices[serviceName] then
			if not lazy then
				materializeLazyService(serviceName)
			end
			return
		end
		local service = game:GetService(serviceName)
		state.watchedServices[serviceName] = true
		state.serviceRoots[serviceName] = service
		state.serviceNameByRoot[service] = serviceName
		local tags = tagFingerprint(service)
		state.tagFingerprintByInstance[service] = if tags == "" then nil else tags
		local nativeAttributes = nativeAttributeRelay ~= nil
			and nativeAttributeRelay.ready
			and nativeAttributeRelay.services[serviceName] == true
		local useLazy = lazy == true
			and nativeAttributes
			and state.itemChangedAvailable
			and not state.onlyCodeMode
		local descendants = if useLazy then nil else service:GetDescendants()
		if state.onlyCodeMode and descendants ~= nil then
			rebuildLuaSourceCounts(service, descendants)
		end

		local connections: { RBXScriptConnection } = {
			service.Changed:Connect(function(propertyName: string)
				local property = tostring(propertyName)
				local besides = state.written[service]
				local isBeside = besides ~= nil and besides[property] == true
				if bulkExpectedProperties ~= nil then
					if activeBulkWrite ~= nil and activeBulkWrite[1] == service then
						if activeBulkWrite[2] == property then
							updateExpectedPropertyCache(service, property, activeBulkWrite[3])
							return
						elseif not isBeside and not shouldIgnoreRootProperty(service, serviceName, property) then
							bulkSideEffectObserved = true
						end
					end
					local byInstance = bulkExpectedProperties[property]
					if byInstance ~= nil and byInstance[service] ~= nil then
						local expected = byInstance[service]
						local okRead, current = pcall(readInstanceProperty, service, property)
						if okRead and (current == expected or BridgeValueEquality.valuesEqual(current, expected)) then
							byInstance[service] = nil
							updateExpectedPropertyCache(service, property, current)
							return
						end
					end
				end
				if not shouldIgnoreRootProperty(service, serviceName, property) then
					local shouldRecord, directOk, directValue, fingerprint, valueCaptured, value =
						shouldRecordPropertyDirty(service, property)
					if not shouldRecord then
						return
					end
					if
						consumeExpectedInstanceEvent(
							state.expectedInstanceProperties,
							service,
							string.lower(property),
							fingerprint,
							nil
						)
					then
						return
					end
					if isBeside then
						return
					end
					if
						not markDirectProperty(
							service,
							serviceName,
							property,
							directOk,
							directValue,
							valueCaptured,
							value
						)
					then
						local details =
							changeDetailsForInstance(service, "property", property, nil, "service property changed")
						details.journalValueCaptured = valueCaptured
						details.journalValue = value
						markDirty(serviceName, details)
					end
				end
			end),
		}
		local signals = ensureServiceSignals(serviceName)
		signals.added = function(instance: Instance, exportIncluded: boolean?)
			local journal = state.changeJournal
			state.exportInstancesByService[serviceName] = nil
			updateTrackedArchivable(instance, serviceName, exportIncluded)
			local additions = if journal and journal.nativeAdditions then journal.nativeAdditions[serviceName] else nil
			local fastInclude = if additions ~= nil and journal and journal.nativeFastInclusion
				then journal.nativeFastInclusion[serviceName]
				else nil
			local included = if fastInclude ~= nil
				then instance ~= Workspace.CurrentCamera and fastInclude(instance, instance.ClassName)
				else not shouldIgnoreInstance(instance, serviceName, exportIncluded)
			if additions ~= nil and included and not state.onlyCodeMode
				and additions[instance] == nil and state.connectionServiceByInstance[instance] == nil
				and state.expectedStructuralByInstance[instance] == nil then
				local parent = instance.Parent
				if parent ~= nil and (parent == service or additions[parent] ~= nil or instance:IsDescendantOf(service)) then
					additions[instance] = parent
					invalidateSiblingOrdinals(parent)
					connectInstance(instance, serviceName, true, true)
					return
				end
			end
			local expected, expectation = consumeExpectedInstanceEvent(
				state.expectedStructuralByInstance,
				instance,
				"added",
				nil,
				instance.Parent
			)
			if included and not expected and additions ~= nil and additions[instance] == nil then
				if instance.Parent ~= nil then
					additions[instance] = instance.Parent
					expected = true
				else
					if journal.pendingNativeDetachedAdditions == nil then
						journal.pendingNativeDetachedAdditions = {}
					end
					journal.pendingNativeDetachedAdditions[instance] = serviceName
					expected = true
				end
			end
			expected = expected or followsDescription(instance)
			local untold = not expected and state.changeJournal == nil
				and state.changeLogByKey[serviceName .. PAST_LOG_LIMIT] ~= nil
			if state.onlyCodeMode then
				if isLuaSourceInstance(instance) then
					adjustLuaSourceAncestors(instance, 1)
				elseif state.luaSourceDescendantCounts[instance] == nil then
					state.luaSourceDescendantCounts[instance] = 0
				end
			end
			if expectation == nil or not expectation.parentUnchanged then
				appendSiblingOrdinal(instance, instance.Parent)
			end
			if
				included
				and (not state.onlyCodeMode or hasLuaSourceDescendant(instance))
			then
				if instance:IsDescendantOf(service) then
					-- What moved here and one of too many to log are observed as
					-- what stood here before: without values to compare with.
					connectInstance(instance, serviceName, not untold and not (expectation ~= nil and expectation.moved),
						additions ~= nil and additions[instance] ~= nil)
					releaseDetachedObserver(instance, serviceName)
					reconcileAncestorConnections(instance, service, serviceName)
				end
				if not expected and not instance:IsDescendantOf(service) then
					state.goneUnseen[instance] = true
				elseif not expected then
					local activeJournal = state.changeJournal
					if
						not (
							activeJournal ~= nil
							and activeJournal.nativeEngineCreatedById ~= nil
							and isEngineMutationById(instance, activeJournal.nativeEngineCreatedById)
						)
					then
						markDirty(serviceName, if untold then nil
							else changeDetailsForInstance(instance, "added", nil, nil, "descendant added"))
					end
				end
			end
		end
		-- What left since the running script began, and the parents it left.
		local gone: { [Instance]: boolean }? = nil
		local leftParents: { [Instance]: boolean } = {}
		signals.removing = function(instance: Instance, exportIncluded: boolean?)
			state.exportInstancesByService[serviceName] = nil
			local removingParent = instance.Parent
			local ignored = shouldIgnoreInstance(instance, serviceName, exportIncluded)
			local wasCodeRelevant = not state.onlyCodeMode or hasLuaSourceDescendant(instance)
			local activeJournal = state.changeJournal
			local engineRemoved = state.goneUnseen[instance] == true
			state.goneUnseen[instance] = nil
			if not engineRemoved and not ignored and wasCodeRelevant and activeJournal ~= nil
				and activeJournal.services[serviceName] then
				if activeJournal.nativeAdditions ~= nil then
					local svcAdditions = activeJournal.nativeAdditions[serviceName]
					local maybeEngineRemoval = (svcAdditions ~= nil and svcAdditions[instance] ~= nil)
						or state.connectionServiceByInstance[instance] == nil
					if maybeEngineRemoval and state.expectedStructuralByInstance[instance] == nil then
						if activeJournal.pendingNativeRemovals == nil then
							activeJournal.pendingNativeRemovals = {}
							activeJournal.pendingNativeRemovalSet = {}
						end
						if not activeJournal.pendingNativeRemovalSet[instance] then
							activeJournal.pendingNativeRemovalSet[instance] = true
							activeJournal.pendingNativeRemovals[#activeJournal.pendingNativeRemovals + 1] = {
								instance = instance,
								serviceName = serviceName,
							}
						end
						engineRemoved = true
					end
				elseif activeJournal.nativeEngineRemovedById ~= nil then
					engineRemoved = isEngineMutationById(instance, activeJournal.nativeEngineRemovedById)
				end
			end
			if not engineRemoved then
				retainDetachedObserver(instance, serviceName)
			end
			removeTrackedArchivable(instance, serviceName)
			local expected = engineRemoved
				or followsDescription(instance)
				or consumeExpectedInstanceEvent(
					state.expectedStructuralByInstance,
					instance,
					"removed",
					nil,
					instance.Parent
				)
			if state.onlyCodeMode and isLuaSourceInstance(instance) then
				adjustLuaSourceAncestors(instance, -1)
			end
			local ancestors = {}
			if state.onlyCodeMode then
				local current = instance.Parent
				while current ~= nil and current ~= service do
					table.insert(ancestors, current)
					current = current.Parent
				end
			end
			invalidateSiblingOrdinals(instance.Parent, "removal")
			if not expected and not ignored and wasCodeRelevant then
				local untold = state.changeJournal == nil
					and state.changeLogByKey[serviceName .. PAST_LOG_LIMIT] ~= nil
				markDirty(serviceName, if untold then nil
					else changeDetailsForInstance(instance, "removed", nil, nil, "descendant removing"))
			end
			-- The journal releases its detached observers together at completion.
			-- Their local Parent signal still invalidates the old parent's ordinals.
			if gone == nil and not (state.changeJournal and state.changeJournal.detachedInstances[instance]) then
				gone, leftParents = {}, {}
				task.defer(function()
					local left = gone or {}
					gone = nil
					for parent in pairs(leftParents) do
						invalidateSiblingOrdinals(parent, "removal")
					end
					for child in pairs(left) do
						if
							state.connectionServiceByInstance[child] == serviceName
							and not child:IsDescendantOf(service)
							and not (state.changeJournal and state.changeJournal.detachedInstances[child])
						then
							disconnectInstanceTree(child, serviceName)
						end
					end
				end)
			end
			if gone ~= nil then
				gone[instance] = true
				if removingParent ~= nil then
					leftParents[removingParent] = true
				end
			end
			if state.onlyCodeMode and #ancestors > 0 then
				task.defer(function()
					for _, ancestor in ipairs(ancestors) do
						if ancestor:IsDescendantOf(service) and not hasLuaSourceDescendant(ancestor) then
							disconnectInstance(ancestor, serviceName)
						end
					end
				end)
			end
		end

		table.insert(connections, connectAttributeChanged(service, serviceName))
		state.rootConnections[serviceName] = connections
		if useLazy then
			state.lazyObservedServices[serviceName] = true
		else
			connectExistingDescendants(descendants :: { Instance }, serviceName, sharedTagged)
		end
	end

	local function endObservationEpoch(serviceName: string)
		local observation = state.attributeObservations[serviceName]
		if observation then
			observation.active = false
			state.attributeObservations[serviceName] = nil
		end
		-- Changes can happen while this service has no listeners. Advance the
		-- generation so snapshots proven in the old epoch cannot be reused later.
		advanceService(serviceName)
		config.invalidateRuntimeExportCache(serviceName)
	end

	local function unwatchService(serviceName: string, preservePending: boolean?)
		if state.changeJournal and state.changeJournal.services[serviceName] then
			return
		end
		local service = state.serviceRoots[serviceName]
		if service == nil then
			return
		end
		endObservationEpoch(serviceName)
		releaseServiceSignals(serviceName)
		for _, connection in ipairs(state.rootConnections[serviceName] or {}) do
			connection:Disconnect()
		end
		state.rootConnections[serviceName] = nil
		local disconnect = {}
		for instance in pairs(state.instanceConnections) do
			if state.connectionServiceByInstance[instance] == serviceName then
				table.insert(disconnect, instance)
			end
		end
		for _, instance in ipairs(disconnect) do
			disconnectInstance(instance, serviceName)
		end
		for _, instance in ipairs(service:GetDescendants()) do
			state.archivableByInstance[instance] = nil
		end
		state.nonArchivableCountByService[serviceName] = nil
		state.exportInstancesByService[serviceName] = nil
		state.watchedServices[serviceName] = nil
		state.lazyObservedServices[serviceName] = nil
		state.serviceRoots[serviceName] = nil
		state.serviceNameByRoot[service] = nil
		if not preservePending then
			state.dirtySeqByService[serviceName] = nil
			clearRestoredPendingService(serviceName)
			state.fullSyncSeqByService[serviceName] = nil
			clearPropertyChangesForService(serviceName)
			clearChangeLogsForService(serviceName)
			persistPendingServices()
		end
	end

	stopTracking = function(force: boolean?)
		-- A transaction owns observation independently of temporary export guards.
		-- Releasing the last export must not invalidate its generation fence or
		-- disconnect the listeners needed to preserve concurrent edits on rollback.
		if state.changeJournal ~= nil and not force then
			return
		end
		if force or nativeTerrainRelay == nil or not nativeTerrainRelay.attached then
			releaseNativeTerrainRelay()
		end
		releaseLocalPushObservation()
		localPushProofRequested = false
		state.started = false
		table.clear(nativeParentReceipts)
		table.clear(incomingNotes)
		if nativeAttributeRelay and nativeAttributeRelay.cached then
			nativeAttributeRelay.ready = false
		elseif nativeAttributeRelay then
			releaseProofConnections(nativeAttributeRelay)
			nativeAttributeRelay.connection:Disconnect()
			nativeAttributeRelay.frameConnection:Disconnect()
			nativeAttributeRelay.notify:Destroy()
			nativeAttributeRelay = nil
		end
		for serviceName in pairs(state.watchedServices) do
			endObservationEpoch(serviceName)
			releaseServiceSignals(serviceName)
		end
		for _, connections in pairs(state.rootConnections) do
			for _, connection in ipairs(connections) do
				connection:Disconnect()
			end
		end
		for _, connection in pairs(state.instanceConnections) do
			if connection ~= nativeAttributeConnection then
				connection:Disconnect()
			end
		end
		for _, connections in pairs(state.fallbackPropertyConnections) do
			for _, connection in ipairs(connections) do
				connection:Disconnect()
			end
		end
		table.clear(state.rootConnections)
		table.clear(state.instanceConnections)
		table.clear(state.fallbackPropertyConnections)
		table.clear(state.connectionServiceByInstance)
		table.clear(state.tagFingerprintByInstance)
		table.clear(state.propertyFingerprintByInstance)
		table.clear(state.parentBaselineByInstance)
		table.clear(state.propertyBaselineByInstance)
		table.clear(state.ordinalCacheByParent)
		if state.ordinalFrameConnection ~= nil then
			state.ordinalFrameConnection:Disconnect()
			state.ordinalFrameConnection = nil
		end
		table.clear(state.lastParentByInstance)
		table.clear(state.expectedFreshInstances)
		table.clear(state.watchedServices)
		table.clear(state.lazyObservedServices)
		table.clear(state.serviceRoots)
		table.clear(state.serviceNameByRoot)
		table.clear(state.luaSourceDescendantCounts)
		table.clear(state.archivableByInstance)
		table.clear(state.nonArchivableCountByService)
		table.clear(state.exportInstancesByService)
		state.connectedInstanceCount = 0
		if exportPropertyObserver == nil and propertySignal ~= nil then
			propertySignal:Disconnect()
			propertySignal = nil
		end
		if not (nativeAttributeRelay and nativeAttributeRelay.cached) then
			releaseTagConnections()
		end
		state.itemChangedAvailable = false
		signalChange()
	end

	local function releaseTrackingGuard(rawGuardId: any)
		if type(rawGuardId) ~= "string" or rawGuardId == "" then
			return
		end
		state.trackingGuards[rawGuardId] = nil
		if not state.persistentTracking and next(state.trackingGuards) == nil then
			stopTracking()
		end
	end

	local function acquireTrackingGuard(guardId: string, duration: number?)
		local lifetime = duration or TRACKING_GUARD_TTL_SECONDS
		local expiresAt = os.clock() + lifetime
		state.trackingGuards[guardId] = expiresAt
		task.delay(lifetime, function()
			if state.trackingGuards[guardId] ~= expiresAt then
				return
			end
			state.trackingGuards[guardId] = nil
			if localPushObservation ~= nil and localPushObservation.guardId == guardId then
				releaseLocalPushObservation()
			end
			if not state.persistentTracking and next(state.trackingGuards) == nil then
				stopTracking()
			end
		end)
	end

	ensureTracking = function(services: { string }, lazy: boolean?)
		if config.bridgeRole ~= "edit" then
			return
		end
		if not state.started then
			state.itemChangedAvailable = ensurePropertySignal()
		end
		local sharedTagged: { [Instance]: boolean }? = nil
		local lazyTagFingerprints: { [Instance]: string }? = nil
		local newlyUnwatched: { [string]: boolean }? = nil
		if type(config.exportInclusionUnder) == "function" or lazy == true then
			local anyUnwatched = false
			for _, serviceName in ipairs(services) do
				if not state.watchedServices[serviceName] then
					anyUnwatched = true
					if lazy == true then
						if newlyUnwatched == nil then
							newlyUnwatched = {}
						end
						newlyUnwatched[serviceName] = true
					end
				end
			end
			if anyUnwatched then
				local allTags = CollectionService:GetAllTags()
				if lazy == true then
					table.sort(allTags)
				end
				local tagged: { [Instance]: boolean } = {}
				local fingerprints: { [Instance]: string }? = if lazy == true then {} else nil
				for _, tag in ipairs(allTags) do
					for _, instance in ipairs(CollectionService:GetTagged(tag)) do
						tagged[instance] = true
						if fingerprints ~= nil then
							local existing = fingerprints[instance]
							fingerprints[instance] = if existing == nil then tag else existing .. "\0" .. tag
						end
					end
				end
				sharedTagged = tagged
				lazyTagFingerprints = fingerprints
			end
		end
		for _, serviceName in ipairs(services) do
			ensureService(serviceName, sharedTagged, lazy)
		end
		if lazyTagFingerprints ~= nil and newlyUnwatched ~= nil then
			local anyNewlyLazy = false
			for serviceName in pairs(newlyUnwatched) do
				if state.lazyObservedServices[serviceName] then
					anyNewlyLazy = true
					break
				end
			end
			if anyNewlyLazy then
				local byRoot = state.serviceNameByRoot
				local roots = state.serviceRoots
				local lazyServices = state.lazyObservedServices
				local targetMap = state.tagFingerprintByInstance
				for taggedInst, fp in pairs(lazyTagFingerprints) do
					local current = taggedInst.Parent
					while current ~= nil and current ~= game do
						local svc = byRoot[current]
						if svc ~= nil then
							if newlyUnwatched[svc] and lazyServices[svc] and taggedInst ~= roots[svc] then
								targetMap[taggedInst] = fp
							end
							break
						end
						current = current.Parent
					end
				end
			end
		end
		if not state.started then
			observeTagDiscovery()
			discoverTags(false)
			state.started = true
		end
	end

	function api.configurePropertyCandidates(candidatesByClass: { [string]: { string } })
		local previousCandidates = state.propertyNamesByClass
		table.clear(propertyEventRelevanceByClass)
		table.clear(rawPropIgnoredByClass)
		table.clear(propertyReadNamesByClass)
		table.clear(propertyCacheKeysByClass)
		table.clear(propertyPrimingPlansByClass)
		state.propertyNamesByClass = setmetatable({}, {
			__index = function(self: any, className: string): { [string]: string }?
				local names = candidatesByClass[className]
				if names == nil then
					return nil
				end
				local set = {}
				for _, name in names do
					set[string.lower(name)] = name
				end
				self[className] = set
				return set
			end,
		}) :: any
		refreshValuePropertySignals(previousCandidates)
	end

	function api.setConflictResolution(value: string): string
		if value ~= "prompt" and value ~= "filesystem" and value ~= "studio" then
			error("Conflict resolution must be prompt, filesystem, or studio")
		end
		state.conflictResolution = value
		return value
	end

	function api.setOptions(rawOptions: any)
		if type(rawOptions) ~= "table" then
			return
		end
		-- No edit that a switch held back was told, so all may hold one.
		local toldAll = (rawOptions.syncbackProperties ~= true or state.syncbackProperties)
			and (rawOptions.onlyCodeMode ~= false or not state.onlyCodeMode)
		if type(rawOptions.syncbackProperties) == "boolean" then
			state.syncbackProperties = rawOptions.syncbackProperties
			table.clear(rawPropIgnoredByClass)
		end
		if type(rawOptions.onlyCodeMode) == "boolean" and state.onlyCodeMode ~= rawOptions.onlyCodeMode then
			table.clear(rawPropIgnoredByClass)
			materializeAllLazyServices()
			state.onlyCodeMode = rawOptions.onlyCodeMode
			table.clear(state.luaSourceDescendantCounts)
			for serviceName, service in pairs(state.serviceRoots) do
				local descendants = service:GetDescendants()
				if state.onlyCodeMode then
					rebuildLuaSourceCounts(service, descendants)
				end
				reconcileServiceConnections(descendants, serviceName)
				if not state.onlyCodeMode then
					rebuildExportInstances(service, serviceName, descendants)
				end
			end
		end
		if not toldAll then
			for serviceName in pairs(state.serviceRoots) do
				markDirty(serviceName)
			end
		end
	end

	function api.suppress(seconds: number?)
		local duration = tonumber(seconds) or 0.2
		if duration <= 0 then
			return
		end
		state.suppressUntil = math.max(state.suppressUntil, os.clock() + duration)
	end

	local function addExpectedMutation(raw: any)
		if type(raw) ~= "table" then
			return
		end
		local affectedServices = {}
		for _, serviceName in ipairs(raw.services or {}) do
			serviceName = tostring(serviceName)
			if allowedServices[serviceName] then
				affectedServices[serviceName] = true
			end
		end
		local function addExpected(target: { [string]: ExpectedValueQueue }, key: string, value: any)
			local queue = target[key]
			if queue == nil then
				queue = {}
				target[key] = queue
			end
			queue[#queue + 1] = { value = value }
		end
		for _, change in ipairs(raw.sourceChanges or {}) do
			local serviceName = tostring(change.service or "")
			if allowedServices[serviceName] then
				affectedServices[serviceName] = true
				addExpected(
					state.expectedProperties,
					expectedPathKey(serviceName, change.pathSegments, change.pathOrdinals, "Source"),
					change.source
				)
			end
		end
		for _, change in ipairs(raw.propertyChanges or {}) do
			local serviceName = tostring(change.service or "")
			if allowedServices[serviceName] then
				affectedServices[serviceName] = true
				local instanceKey = expectedPathKey(serviceName, change.pathSegments, change.pathOrdinals, "")
				for propertyName, value in pairs(change.properties or {}) do
					addExpected(state.expectedProperties, instanceKey .. tostring(propertyName), value)
				end
				for attributeName, value in pairs(change.attributes or {}) do
					addExpected(state.expectedAttributes, instanceKey .. tostring(attributeName), value)
				end
				for _, attributeName in ipairs(change.deletedAttributes or {}) do
					addExpected(state.expectedAttributes, instanceKey .. tostring(attributeName), nil)
				end
			end
		end
		for serviceName in pairs(affectedServices) do
			state.seq += 1
			state.checkpointSeqByService[serviceName] = state.seq
			config.invalidateRuntimeExportCache(serviceName)
		end
	end

	local function clearExpectedEvents()
		table.clear(state.expectedProperties)
		table.clear(state.expectedAttributes)
		table.clear(state.expectedStructuralByInstance)
		table.clear(state.expectedInstanceProperties)
		table.clear(state.expectedInstanceAttributes)
		table.clear(state.expectedTags)
		table.clear(state.expectedFreshInstances)
		table.clear(state.expectedDescriptions)
	end

	function api.beginSuppress(seconds: number?, expectation: any)
		if changedAt then
			noteChange()
		end
		if state.suppressDepth == 0 then
			state.expectedGeneration += 1
			-- Deferred Roblox signals from the previous mutation can arrive after its
			-- bridge request has returned. Keep those exact expectations while the
			-- previous settle window is active so a back-to-back transaction cannot
			-- mistake Renium's own event for an external Studio edit.
			if os.clock() >= state.suppressUntil then
				clearExpectedEvents()
			end
		end
		state.suppressDepth += 1
		addExpectedMutation(expectation)
		local duration = tonumber(seconds)
		if duration and duration > 0 then
			api.suppress(duration)
		end
	end

	function api.endSuppress(settleSeconds: number?)
		state.suppressDepth = math.max(0, state.suppressDepth - 1)
		if state.suppressDepth == 0 then
			local duration = tonumber(settleSeconds) or 0.2
			if duration > 0 then
				api.suppress(duration)
			end
			local generation = state.expectedGeneration
			local function clearWhenSettled()
				if state.suppressDepth == 0 and state.expectedGeneration == generation then
					clearExpectedEvents()
				end
			end
			if duration > 0 then
				task.delay(duration, clearWhenSettled)
			else
				task.spawn(clearWhenSettled)
			end
		end
	end

	local function applyStateParams(params: { [string]: any }, services: { string })
		pendingView = nil
		local suppressSeconds = tonumber(params.suppressSeconds)
		if suppressSeconds and suppressSeconds > 0 then
			api.suppress(suppressSeconds)
		end

		local ackSeq = tonumber(params.ackSeq)
		if ackSeq then
			if type(params.runtimeId) ~= "string" or params.runtimeId ~= config.bridgeRuntimeId then
				error("Studio change acknowledgment runtime does not match the active plugin runtime")
			end
			local requested = {}
			for _, serviceName in ipairs(services) do
				requested[serviceName] = true
				local dirtySeq = state.dirtySeqByService[serviceName]
				if dirtySeq ~= nil and dirtySeq <= ackSeq then
					state.dirtySeqByService[serviceName] = nil
					clearRestoredPendingService(serviceName)
				end
				local fullSyncSeq = state.fullSyncSeqByService[serviceName]
				if fullSyncSeq ~= nil and fullSyncSeq <= ackSeq then
					state.fullSyncSeqByService[serviceName] = nil
				end
			end
			for key, change in pairs(state.propertyChangesByKey) do
				if requested[change.service] and change.seq <= ackSeq then
					state.directPropertyBytes = math.max(0, state.directPropertyBytes - change.estimatedBytes)
					state.directPropertyCount = math.max(0, state.directPropertyCount - 1)
					state.propertyChangesByKey[key] = nil
				end
			end
			for key, change in pairs(state.changeLogByKey) do
				if requested[change.service] and change.seq <= ackSeq then
					state.changeLogByKey[key] = nil
					state.changeLogCountByService[change.service] =
						math.max(0, (state.changeLogCountByService[change.service] or 0) - 1)
				elseif requested[change.service] and change.action == "added" and (change.firstSeq or change.seq) <= ackSeq then
					-- The original addition was published even if this object was moved
					-- again later. It is no longer a never-synced temporary object.
					change.firstSeq = 0
				end
			end
			persistPendingServices()
			signalTrackedChange()
		end
		if params.clearPending == true or params.reset == true then
			for _, serviceName in ipairs(services) do
				state.dirtySeqByService[serviceName] = nil
				clearRestoredPendingService(serviceName)
				state.fullSyncSeqByService[serviceName] = nil
				clearPropertyChangesForService(serviceName)
				clearChangeLogsForService(serviceName)
			end
			persistPendingServices()
		end
		local clearRestoredPendingEpoch = params.clearRestoredPendingEpoch
		if type(clearRestoredPendingEpoch) == "string"
			and clearRestoredPendingEpoch ~= ""
			and clearRestoredPendingEpoch == state.restoredPendingEpoch
		then
			local changed = false
			for _, serviceName in ipairs(services) do
				if state.restoredPendingServices[serviceName] then
					clearRestoredPendingService(serviceName)
					state.dirtySeqByService[serviceName] = nil
					state.fullSyncSeqByService[serviceName] = nil
					clearPropertyChangesForService(serviceName)
					clearChangeLogsForService(serviceName)
					changed = true
				end
			end
			if changed then
				persistPendingServices()
			end
		end
	end

	local function buildStateResponse(services: { string }, compact: boolean): { [string]: any }
		local visible = pendingChanges()
		local requested = {}
		for _, serviceName in ipairs(services) do
			requested[serviceName] = true
		end
		local dirtyServices = {}
		local restoredPendingServices = {}
		local fullSyncServices = {}
		for _, serviceName in ipairs(services) do
			if state.dirtySeqByService[serviceName] ~= nil and visible.counts[serviceName] ~= nil then
				dirtyServices[#dirtyServices + 1] = serviceName
			end
			if state.restoredPendingServices[serviceName] then
				restoredPendingServices[#restoredPendingServices + 1] = serviceName
			end
			if state.fullSyncSeqByService[serviceName] ~= nil and visible.counts[serviceName] ~= nil then
				fullSyncServices[#fullSyncServices + 1] = serviceName
			end
		end
		local propertyChanges = {}
		local propertyChangeCount = 0
		for _, change in pairs(state.propertyChangesByKey) do
			if
				requested[change.service]
				and state.dirtySeqByService[change.service] ~= nil
				and state.fullSyncSeqByService[change.service] == nil
			then
				propertyChangeCount += 1
				if not compact then
					propertyChanges[#propertyChanges + 1] = change
				end
			end
		end
		if not compact then
			table.sort(propertyChanges, function(a, b)
				return a.seq < b.seq
			end)
		end
		local changes = {}
		local changeCount = 0
		local referencePathsMayChange = #fullSyncServices > 0
		for _, change in ipairs(visible.changes) do
			if requested[change.service] and state.dirtySeqByService[change.service] ~= nil then
				changeCount += 1
				local action = string.lower(tostring(change.action or ""))
				local property = string.lower(tostring(change.property or ""))
				if action == "added" or action == "removed" or action == "fullsync" or property == "name" then
					referencePathsMayChange = true
				end
				if not compact then
					local publicChange = table.clone(change)
					publicChange.instance = nil
					publicChange.firstSeq = nil
					changes[#changes + 1] = publicChange
				end
			end
		end
		if not compact then
			table.sort(changes, function(a, b)
				return a.seq < b.seq
			end)
		end
		if changeCount == 0 and #dirtyServices > 0 then
			changeCount = #dirtyServices
			referencePathsMayChange = true
			for _, serviceName in ipairs(dirtyServices) do
				if not compact then
					changes[#changes + 1] = {
						service = serviceName,
						action = "fullSync",
						reason = "dirty service had no retained change log",
						path = serviceName,
						fullSync = true,
						seq = state.dirtySeqByService[serviceName] or state.seq,
					}
				end
			end
		end
		-- Listeners a stop left to a retained proof track nothing for anyone.
		local tracking = state.started and not (localPushObservation ~= nil and localPushObservation.stopped)
		local trackedServiceCount = 0
		if tracking then
			for _ in pairs(state.watchedServices) do
				trackedServiceCount += 1
			end
		end
		-- Acknowledgments change pending state without changing the mutation seq.
		-- Order snapshots separately so late status replies cannot resurrect edits.
		snapshotSeq += 1
		return {
			ok = true,
			tracking = tracking,
			persistentTracking = state.persistentTracking,
			pendingEpoch = state.pendingEpoch,
			pendingRuntimeId = state.pendingRuntimeId,
			restoredPendingEpoch = state.restoredPendingEpoch,
			restoredPendingRuntimeId = state.restoredPendingRuntimeId,
			role = config.bridgeRole,
			changeTrackerVersion = CHANGE_TRACKER_VERSION,
			runtimeId = config.bridgeRuntimeId,
			seq = state.seq,
			snapshotSeq = snapshotSeq,
			dirtyServices = dirtyServices,
			restoredPendingServices = restoredPendingServices,
			fullSyncServices = fullSyncServices,
			propertyChanges = propertyChanges,
			changes = changes,
			propertyChangeCount = propertyChangeCount,
			changeCount = changeCount,
			referencePathsMayChange = referencePathsMayChange,
			itemChangedAvailable = state.itemChangedAvailable,
			tagSignalsAvailable = state.tagSignalsAvailable,
			connectedInstances = if tracking then state.connectedInstanceCount else 0,
			trackedServices = trackedServiceCount,
			conflictResolution = state.conflictResolution,
			syncbackProperties = state.syncbackProperties,
			onlyCodeMode = state.onlyCodeMode,
		}
	end

	function api.getState(params: { [string]: any }, leaseId: string?): { [string]: any }
		if params.terrainRelayAttached ~= nil then
			local relay = nativeTerrainRelay
			if relay ~= nil and relay.notify.Name == params.terrainRelayAttached and not relay.attached then
				relay.attached = true
				config.terrainProof.observe(function(): boolean
					return nativeTerrainRelay ~= relay or relay.notify.Value
				end)
			end
			return { ok = true }
		end
		-- Verifying inside the request that starts tracking leaves no gap in
		-- which an edit could slip between the proof check and the new lease.
		local pushProofMatches, pushProofMismatch, pushProofScope = nil, nil, nil
		if params.pulledPushProof ~= nil then
			proofNotes.pulled = proofById(params.pulledPushProof)
		end
		if params.verifyPushProof ~= nil then
			pushProofMatches, pushProofMismatch = api.verifyPushProof(
				params.verifyPushProof,
				params.deferTerrainProof == true
			)
			if not pushProofMatches and params.scopePushProof == true then
				pushProofScope = api.pushProofScope(
					params.verifyPushProof,
					params.skipTerrainIfWorkspaceOverflow == true
				)
			end
			-- Where it does not hold, or a new one is to be kept, the answer goes on
			-- to tell what changed.
			if params.start ~= true and params.retainPushProof == nil
				and (params.capturePushProof ~= true or pushProofMatches and params.keepForSettlement ~= true) then
				-- Each answer keeps the listeners of a retained proof as long again.
				local retainSeconds = tonumber(params.retainSeconds)
				if pushProofMatches and retainSeconds ~= nil then
					local observation = if verifiedPushProof.localObservation ~= nil then localPushObservation
						else nativeAttributeRelay
					local guardId = observation.retainedGuardId or observation.guardId
					if observation.cached and guardId ~= nil then
						acquireTrackingGuard(guardId, retainSeconds)
					end
				end
				return { ok = true, pushProofMatches = pushProofMatches, pushProofMismatch = pushProofMismatch,
					pushProofScope = pushProofScope, syncbackProperties = state.syncbackProperties,
					onlyCodeMode = state.onlyCodeMode }
			end
			-- A native proof's observers outlive tracking; a local proof ends with it.
			if params.requirePushProof == true and not (pushProofMatches
				and (state.started or (nativeAttributeRelay ~= nil and nativeAttributeRelay.cached))) then
				return { ok = true, pushProofMatches = false, pushProofMismatch = pushProofMismatch or "tracking stopped",
					pushProofScope = pushProofScope, syncbackProperties = state.syncbackProperties,
					onlyCodeMode = state.onlyCodeMode }
			end
			-- One that a new proof follows at once is no proof a lease began with.
			if params.capturePushProof ~= true then
				continuedPushProof = if pushProofMatches then verifiedPushProof else nil
			end
		end
		local starting = params.start ~= false and params.stop ~= true and params.releaseTrackingGuardId == nil
		if starting or params.captureLocalPushProof == true then
			localPushProofRequested = params.captureLocalPushProof == true
		end
		local retainedProof, retainedProofLocal, proofContinues = nil, false, false
		-- `true` keeps the proof of the place as it is now.
		local retain, retainMatches = params.retainPushProof, false
		if retain == true then
			retain, pushProofMismatch = api.capturePushProof()
			retainMatches = retain ~= nil
		elseif retain ~= nil then
			if retain == params.verifyPushProof then
				retainMatches = pushProofMatches == true
			else
				retainMatches, pushProofMismatch = api.verifyPushProof(retain)
			end
		end
		if retainMatches then
			local retainSeconds = tonumber(params.retainSeconds) or 60
			proofContinues = continuedPushProof ~= nil and continuedPushProof.id == params.continuesPushProof
				and continuesPushProof(continuedPushProof, verifiedPushProof)
			if verifiedPushProof.localObservation ~= nil then
				acquireTrackingGuard(localPushObservation.guardId, retainSeconds)
				localPushObservation.cached = true
				retainedProofLocal = true
				keptPushProof = nil
			else
				keptPushProof = verifiedPushProof
				nativeAttributeRelay.cached = true
				nativeAttributeRelay.notify:SetAttribute("CachedPushProof", true)
				-- Keep listeners armed while the proof lives so the next push
				-- continues this lease instead of reconnecting every instance.
				local guardId = "push-proof-" .. tostring(retain)
				local previousGuardId = nativeAttributeRelay.retainedGuardId
				if previousGuardId ~= nil and previousGuardId ~= guardId then
					state.trackingGuards[previousGuardId] = nil
				end
				nativeAttributeRelay.retainedGuardId = guardId
				acquireTrackingGuard(guardId, retainSeconds)
			end
			retainedProof = retain
		end
		if params.retainPushProof ~= nil then
			continuedPushProof = nil
		end
		local wasTracking = state.started
		local services = normalizeServices(params.services, allowedServices)
		if starting and localPushObservation ~= nil then
			localPushObservation.stopped = false
			if localPushObservation.cached and params.verifyPushProof ~= nil then
				if pushProofMatches and wasTracking and verifiedPushProof ~= nil
					and verifiedPushProof.localObservation == localPushObservation then
					-- The lease continues the retained proof's listeners, as a native
					-- relay is continued below.
					localPushObservation.cached = false
				else
					releaseLocalPushObservation()
				end
			end
		end
		local continuedNativeRelay = false
		local canContinueRelay = nativeAttributeRelay ~= nil
			and nativeAttributeRelay.cached
			and (pushProofMatches
				or (params.continueNativeRelay == true
					and nativeAttributeRelay.nativeArmed == true
					and proofById(params.verifyPushProof) ~= nil))
		if starting and canContinueRelay then
			-- The daemon that retained this proof continues the same lease: the
			-- relay, its native worker and every listener stay armed. Its
			-- observers outlive tracking, so a proof that still holds covers the
			-- time Studio ran untracked, and tracking restarts on the relay
			-- before anything can yield.
			if not pushProofMatches then
				local oldRetained = nativeAttributeRelay.retainedGuardId
				if oldRetained ~= nil and state.trackingGuards[oldRetained] ~= nil then
					state.trackingGuards[oldRetained] = nil
				end
				nativeAttributeRelay.retainedGuardId = nil
				verifiedPushProof, keptPushProof = nil, nil
			end
			nativeAttributeRelay.cached = false
			if not wasTracking then
				nativeAttributeRelay.ready = not state.persistentTracking
			end
			continuedNativeRelay = true
		elseif starting and nativeAttributeRelay and nativeAttributeRelay.cached and params.nativeAttributeRelay ~= true then
			if params.lazyTracking == true and nativeAttributeRelay.nativeArmed == true
				and (state.itemChangedAvailable or ensurePropertySignal())
			then
				state.itemChangedAvailable = true
				nativeAttributeRelay.cached = false
				nativeAttributeRelay.ready = true
			elseif heldOnlyByRetainedProofs() then
				stopTracking()
			elseif nativeAttributeRelay.ready then
				promoteNativeAttributeConnections()
			end
			wasTracking = state.started
		elseif starting and nativeAttributeRelay and nativeAttributeRelay.cached then
			-- A new tracking lease can follow a daemon restart before the old
			-- native worker retires. Give it a distinct relay; late old callbacks
			-- must never disarm or bypass the new observer. The listeners retained
			-- for the retired proof end with it so the new lease starts cleanly.
			local retainedGuardId = nativeAttributeRelay.retainedGuardId
			verifiedPushProof, keptPushProof, proofNotes.pulled = nil, nil, nil
			releaseProofConnections(nativeAttributeRelay)
			releaseTagConnections()
			nativeAttributeRelay.connection:Disconnect()
			nativeAttributeRelay.frameConnection:Disconnect()
			nativeAttributeRelay.notify:Destroy()
			nativeAttributeRelay = nil
			if retainedGuardId ~= nil and state.trackingGuards[retainedGuardId] ~= nil then
				state.trackingGuards[retainedGuardId] = nil
				if not state.persistentTracking and next(state.trackingGuards) == nil then
					stopTracking()
				end
			end
			if state.started then
				promoteNativeAttributeConnections()
			end
			wasTracking = state.started
		end
		local guarded = type(params.trackingGuardId) == "string" and params.trackingGuardId ~= ""
		if starting and params.deferNativeTracking == true
			and (if guarded then params.nativeAttributeRelay == true else nativeAttributeRelay == nil)
			and not wasTracking and not state.persistentTracking and not continuedNativeRelay
		then
			local path = prepareNativeAttributeRelay(services)
			if path ~= nil then
				if guarded then
					acquireTrackingGuard(params.trackingGuardId)
					nativeAttributeRelay.pendingGuardId = params.trackingGuardId
				end
				return {
					ok = true,
					nativeTrackingDeferred = true,
					nativeAttributeRelay = path,
					trackingStarted = true,
					pushProofMatches = pushProofMatches,
					pushProofMismatch = pushProofMismatch,
					pushProofScope = pushProofScope,
					syncbackProperties = state.syncbackProperties,
					onlyCodeMode = state.onlyCodeMode,
				}
			end
		end
		if params.stop == true then
			local keepCached = params.keepCachedProof == true
				and nativeAttributeRelay ~= nil
				and nativeAttributeRelay.nativeArmed == true
				and (nativeAttributeRelay.cached == true or verifiedPushProof ~= nil or keptPushProof ~= nil)
			if nativeAttributeRelay then
				if keepCached then
					nativeAttributeRelay.cached = true
					nativeAttributeRelay.retainedGuardId = nil
				else
					nativeAttributeRelay.cached = false
				end
			end
			state.persistentTracking = false
			table.clear(state.trackingGuards)
			local proof = if params.keepCachedProof == true then verifiedPushProof else nil
			if proof ~= nil and matchesPushState(proof) then
				retainedProof, retainedProofLocal = proof.id, proof.localObservation ~= nil
				keptPushProof = if retainedProofLocal then nil else proof
			end
			if retainedProofLocal then
				-- The next lease continues the proof's listeners, as after a pull.
				if nativeTerrainRelay ~= nil and not nativeTerrainRelay.attached then
					releaseNativeTerrainRelay()
				end
				localPushObservation.cached, localPushObservation.stopped = true, true
				acquireTrackingGuard(localPushObservation.guardId, tonumber(params.retainSeconds) or 60)
				api.cancelWait()
			else
				stopTracking()
			end
		elseif params.releaseTrackingGuardId ~= nil then
			releaseTrackingGuard(params.releaseTrackingGuardId)
		elseif params.start ~= false then
			local trackingGuardId = params.trackingGuardId
			local persistentNativeLazy = false
			if type(trackingGuardId) == "string" and trackingGuardId ~= "" then
				acquireTrackingGuard(trackingGuardId)
			elseif (params.lazyTracking == true or (state.persistentTracking and nativeAttributeRelay ~= nil and nativeAttributeRelay.ready))
				and nativeAttributeRelay ~= nil
				and nativeAttributeRelay.nativeArmed == true
				and (state.itemChangedAvailable or ensurePropertySignal())
			then
				state.itemChangedAvailable = true
				nativeAttributeRelay.cached = false
				nativeAttributeRelay.ready = true
				state.persistentTracking = true
				persistentNativeLazy = true
			else
				local started = os.clock()
				promoteNativeAttributeConnections()
				state.persistentTracking = true
				if type(config.profileStep) == "function" then
					config.profileStep("tracking: attribute observers", started)
				end
			end
			if params.replaceServices == true or params.reset == true then
				local requested = {}
				for _, serviceName in ipairs(services) do
					requested[serviceName] = true
				end
				local removed = {}
				for serviceName in pairs(state.watchedServices) do
					if not requested[serviceName] then
						table.insert(removed, serviceName)
					end
				end
				for _, serviceName in ipairs(removed) do
					unwatchService(serviceName)
				end
			end
			ensureTracking(services, persistentNativeLazy
				or (state.persistentTracking or params.lazyTracking == true)
					and nativeAttributeRelay ~= nil and nativeAttributeRelay.ready)
		end
		applyStateParams(params, services)

		local terrainRelayCreated = false
		if params.nativeTerrainRelay == true and state.started then
			local _, created = prepareNativeTerrainRelay()
			terrainRelayCreated = created
		end
		local waitSeconds = tonumber(params.waitSeconds)
		local waitedForChange = false
		local waitCancelled = false
		if
			waitSeconds
			and waitSeconds > 0
			and params.clearPending ~= true
			and params.reset ~= true
			and params.ackSeq == nil
			and not terrainRelayCreated
		then
			waitedForChange = true
			_, waitCancelled = waitForDirtyServices(services, waitSeconds, leaseId)
		end

		local responseServices = if params.includeAllState == true
			then normalizeServices(nil, allowedServices)
			else services
		local response = buildStateResponse(responseServices, params.compact == true)
		response.retainedPushProof = retainedProof
		response.retainedPushProofLocal = retainedProofLocal
		response.pushProofContinues = proofContinues
		response.pushProofMatches = pushProofMatches
		response.pushProofMismatch = pushProofMismatch
		if pushProofScope ~= nil then
			response.pushProofScope = pushProofScope
		end
		response.nativeRelayContinued = continuedNativeRelay
		if params.capturePushProof == true then
			-- Taken under one observation with the proof it follows, the new
			-- proof tells which services moved since the held one.
			local held = proofById(params.scopeFrom)
			if params.keepForSettlement == true and nativeAttributeRelay ~= nil and not nativeAttributeRelay.nativeArmed
				and nativeAttributeRelay.notify.Value == nativeAttributeRelay.notify then
				armNativeAttributeRelay(nativeAttributeRelay)
			end
			response.verifiedPushProof = api.capturePushProof()
			if params.keepForSettlement == true and verifiedPushProof ~= nil then
				keptPushProof = verifiedPushProof
			end
			if params.keepForPull == true and response.verifiedPushProof ~= nil then
				proofNotes.pulled = verifiedPushProof
				response.keptForPull = true
			end
			if params.scopeFrom ~= nil then
				local differs, laid, nonProp, terrainDiffers = nil, "proof retired", nil, false
				if held == nil then
					laid = "proof retired"
				elseif response.verifiedPushProof == nil then
					laid = "Studio gave no new proof"
				else
					differs, laid, nonProp, terrainDiffers = proofDifference(held, verifiedPushProof)
				end
				response.pushProofScope = if differs == nil
					then { unknown = laid }
					else proofScopeAnswer(held, differs, laid, nonProp, terrainDiffers)
			end
		end
		if params.nativeTerrainRelay == true and state.started then
			response.nativeTerrainRelay = prepareNativeTerrainRelay()
		elseif params.attachTerrainRelay == true and config.terrainProof.wantsObserver() then
			response.terrainRelay = prepareNativeTerrainRelay()
		end
		response.trackingStarted = not wasTracking and state.started
		if params.nativeAttributeRelay == true and type(params.trackingGuardId) == "string" then
			response.nativeAttributeRelay = prepareNativeAttributeRelay(services)
		end
		if params.includeGenerations == true then
			response.edited = api.undoStep() ~= nil or game:GetService("ChangeHistoryService"):GetCanRedo()
			local generations = {}
			local checkpointGenerations = {}
			for _, serviceName in ipairs(responseServices) do
				generations[serviceName] = api.serviceGeneration(serviceName)
				checkpointGenerations[serviceName] = api.checkpointGeneration(serviceName)
			end
			response.serviceGenerations = generations
			response.checkpointGenerations = checkpointGenerations
		end
		if waitedForChange then
			response.waitSeconds = math.min(waitSeconds or 0, 25)
			response.waitCancelled = waitCancelled
		end
		reportedSeq = state.seq
		return response
	end

	function api.cancelWait(leaseId: string?)
		if leaseId then
			for _, waiter in pairs(leasedWaits) do
				if waiter.leaseId == leaseId then
					waiter.cancel()
				end
			end
			return
		end
		state.waitGeneration += 1
		signalChange()
	end

	function api.pendingChangeCount(): number
		local count = 0
		for serviceName, retainedCount in pairs(pendingChanges().counts) do
			if state.dirtySeqByService[serviceName] ~= nil then
				count += retainedCount
			end
		end
		return count
	end

	function api.onChanged(callback): RBXScriptConnection
		return state.changeEvent.Event:Connect(callback)
	end

	function api.signalChange()
		signalChange()
	end

	function api.stop()
		verifiedPushProof, keptPushProof, proofNotes.pulled = nil, nil, nil
		bulkExpectedProperties = nil
		activeBulkWrite = nil
		bulkSideEffectObserved = false
		if nativeAttributeRelay then
			nativeAttributeRelay.cached = false
		end
		exportStructureObserver = nil
		exportPropertyObserver = nil
		stopTracking(true)
		for serviceName in pairs(serviceSignals) do
			releaseServiceSignals(serviceName)
		end
		clearExpectedEvents()
		state.changeJournal = nil
		state.changeEvent:Destroy()
	end

	return api
end

return BridgeStudioChanges
