local BridgePropertySchema = {}

local COMPACT_TYPE_KEY_BY_RBX_DOM_VALUE_TYPE = {
	Bool = "Bool",
	Int32 = "Number",
	Int64 = "Number",
	Float32 = "Number",
	Float64 = "Number",
	String = "String",
	BinaryString = "BinaryString",
	ContentId = "ContentId",
	Ref = "Ref",
	Vector2 = "Vector2",
	Vector3 = "Vector3",
	UDim = "UDim",
	UDim2 = "UDim2",
	Color3 = "Color3",
	Color3uint8 = "Color3",
	ColorSequence = "ColorSequence",
	NumberRange = "NumberRange",
	NumberSequence = "NumberSequence",
	PhysicalProperties = "PhysicalProperties",
	CFrame = "CFrame",
	OptionalCFrame = "CFrame",
	Rect = "Rect",
	Font = "Font",
	BrickColor = "BrickColor",
	Axes = "Axes",
	Faces = "Faces",
	Ray = "Ray",
}

local VALUE_INSTANCE_VALUE_TYPES = {
	BinaryStringValue = "BinaryString",
	BoolValue = "Bool",
	BrickColorValue = "BrickColor",
	CFrameValue = "CFrame",
	Color3Value = "Color3",
	DoubleConstrainedValue = "Float64",
	IntConstrainedValue = "Int64",
	IntValue = "Int64",
	NumberValue = "Float64",
	ObjectValue = "Ref",
	StringValue = "String",
	Vector3Value = "Vector3",
}

local TRIANGLE_MESH_PART_CLASS = "TriangleMeshPart"
local MESH_SIZE_TRANSPORT_PROPERTY = "MeshSize"

local rbxDomValueTypeInfo
local rbxDomPropertyTypeInfo
local schemaPropertyNameForClass

local function isSerializingAliasCanonicalProperty(propertyData)
	local kind = propertyData and propertyData.Kind
	local canonical = type(kind) == "table" and kind.Canonical or nil
	local serialization = type(canonical) == "table" and canonical.Serialization or nil
	return type(serialization) == "table"
		and type(serialization.SerializesAs) == "string"
		and serialization.SerializesAs ~= ""
end

local function hasBlockedStudioPropertyTag(propertyData)
	local tags = propertyData and propertyData.Tags
	if type(tags) ~= "table" then
		return false
	end
	for _, tag in ipairs(tags) do
		if tag == "Hidden" or tag == "Deprecated" or tag == "NotBrowsable" or tag == "WriteOnly" then
			return true
		end
		if tag == "ReadOnly" and not isSerializingAliasCanonicalProperty(propertyData) then
			return true
		end
	end
	return false
end

local function isRbxDomPropertySerializable(propertyData)
	local kind = propertyData and propertyData.Kind
	if type(kind) ~= "table" then
		return false
	end

	if type(kind.Alias) == "table" then
		return false
	end

	local canonical = kind.Canonical
	if type(canonical) ~= "table" then
		return false
	end

	local serialization = canonical.Serialization
	if serialization == nil then
		return true
	end
	if type(serialization) == "string" then
		return serialization ~= "DoesNotSerialize"
	end
	return true
end

-- A LocalizationTable gives and takes its hidden Contents through methods.
local function isStudioEditableProperty(propertyData)
	local throughMethods = propertyData.Name == "Contents" and propertyData.Scriptability == "Custom"
	return (throughMethods or not hasBlockedStudioPropertyTag(propertyData)) and isRbxDomPropertySerializable(propertyData)
end

-- The name Studio saves a content id under. Some are hidden or read-only (a
-- Sound's AudioContent, a MeshPart's MeshContent).
local function savedContentName(propertyData)
	local serialization = propertyData.Kind.Canonical.Serialization
	local migration = type(serialization) == "table" and serialization.Migrate
	return if migration and migration.Migration == "ContentIdToContent" then migration.To else nil
end

local function rbxDomPropertyValueType(propertyData)
	local dataType = propertyData and propertyData.DataType
	if type(dataType) ~= "table" then
		return nil
	end
	return dataType.Value
end

local function classHasTag(classes, className, tagName)
	local classData = classes[className]
	local tags = type(classData) == "table" and classData.Tags
	if type(tags) ~= "table" then
		return false
	end
	for _, tag in ipairs(tags) do
		if tag == tagName then
			return true
		end
	end
	return false
end

local function classIsA(classes, className, ancestorClassName)
	local current = className
	local seen = {}
	while type(current) == "string" and current ~= "" and not seen[current] do
		if current == ancestorClassName then
			return true
		end
		seen[current] = true
		local classData = classes[current]
		current = type(classData) == "table" and classData.Superclass or nil
	end
	return false
end

local function propertyDataForClass(classes, className, propertyName)
	local current = className
	local seen = {}
	while type(current) == "string" and current ~= "" and not seen[current] do
		seen[current] = true
		local classData = classes[current]
		local properties = type(classData) == "table" and classData.Properties
		if type(properties) == "table" and properties[propertyName] ~= nil then
			return properties[propertyName]
		end
		current = type(classData) == "table" and classData.Superclass or nil
	end
	return nil
end

-- Native export includes hidden and protected saved fields. Only discard an
-- engine readback when reflection explicitly proves it cannot be authored or
-- serialized; an unknown field must continue invalidating the snapshot.
function BridgePropertySchema.makeExportPropertyFilter(database, transportCandidates)
	local byClass = {}
	return function(className: string, propertyName: string): boolean
		local cached = byClass[className]
		if cached == nil then
			cached = {}
			byClass[className] = cached
		end
		if cached[propertyName] ~= nil then return cached[propertyName] end
		local property = propertyDataForClass(database.Classes, className, propertyName)
		local canonical = property and property.Kind and property.Kind.Canonical
		local transient = canonical ~= nil and canonical.Serialization == "DoesNotSerialize"
			and table.find(property.Tags or {}, "ReadOnly") ~= nil
			-- Supplemental fields such as MeshSize carry saved native data
			-- through a differently named, read-only engine property.
			and table.find(transportCandidates[className] or {}, propertyName) == nil
		cached[propertyName] = not transient
		return not transient
	end
end

local function addSupplementalReadableTransportProperties(classes, className, names, seen, compactTypeIds)
	if not classIsA(classes, className, TRIANGLE_MESH_PART_CLASS) then
		return
	end

	local propertyData = propertyDataForClass(classes, className, MESH_SIZE_TRANSPORT_PROPERTY)
	if rbxDomPropertyValueType(propertyData) ~= "Vector3" then
		return
	end

	local typeId, enumType = rbxDomPropertyTypeInfo(propertyData, compactTypeIds)
	if typeId == nil then
		return
	end

	local schemaName = schemaPropertyNameForClass(className, MESH_SIZE_TRANSPORT_PROPERTY)
	local schemaKey = string.lower(schemaName)
	if not seen[schemaKey] then
		seen[schemaKey] = true
		names[#names + 1] = { schemaName, typeId, enumType or false }
	end
end

local function isEngineManagedStudioProperty(classes, className, propertyData)
	local valueType = rbxDomPropertyValueType(propertyData)
	if valueType == "UniqueId" or valueType == "SecurityCapabilities" then
		return true
	end

	return valueType == "Ref" and classHasTag(classes, className, "Service")
end

local function isRbxDomPropertyTypeSupported(propertyData)
	local dataType = propertyData and propertyData.DataType
	if type(dataType) ~= "table" then
		return false
	end
	if type(dataType.Enum) == "string" and dataType.Enum ~= "" then
		return true
	end
	local valueType = dataType.Value
	return type(valueType) == "string" and COMPACT_TYPE_KEY_BY_RBX_DOM_VALUE_TYPE[valueType] ~= nil
end

rbxDomPropertyTypeInfo = function(propertyData, compactTypeIds)
	local dataType = propertyData and propertyData.DataType
	if type(dataType) ~= "table" then
		return nil, nil
	end

	local enumType = dataType.Enum
	if type(enumType) == "string" and enumType ~= "" then
		return compactTypeIds.EnumItem, "Enum." .. enumType
	end

	return rbxDomValueTypeInfo(dataType.Value, compactTypeIds)
end

rbxDomValueTypeInfo = function(valueType, compactTypeIds)
	local compactTypeKey = COMPACT_TYPE_KEY_BY_RBX_DOM_VALUE_TYPE[valueType]
	return if compactTypeKey then compactTypeIds[compactTypeKey] else nil, nil
end

local function generatedSchemaTypeInfo(typeName, compactTypeIds)
	if type(typeName) ~= "string" or typeName == "" then
		return nil, nil
	end
	local enumPrefix = "Enum."
	if string.sub(typeName, 1, #enumPrefix) == enumPrefix then
		return compactTypeIds.EnumItem, typeName
	end
	return rbxDomValueTypeInfo(typeName, compactTypeIds)
end

schemaPropertyNameForClass = function(className, propertyName)
	if (className == "Model" or className == "WorldModel") and propertyName == "WorldPivotData" then
		return "WorldPivot"
	end
	return propertyName
end

-- A table that reads each class once it is asked for. All 900 at once took
-- half of the plugin's start, in every window of a test.
local function perClass(read)
	return setmetatable({}, {
		__index = function(self, className)
			local value = read(className)
			self[className] = value
			return value
		end,
	})
end

local function byName(a, b)
	return a[1] < b[1]
end

function BridgePropertySchema.buildSchemasFromRbxDom(database, compactTypeIds, generatedStudioApiSchema)
	local collected
	collected = perClass(function(className)
		local classes = database.Classes
		local classData = classes[className]
		local names, seen = {}, {}
		if classData == nil then
			return names
		end
		for _, inherited in if classData.Superclass then collected[classData.Superclass] else {} do
			local name = schemaPropertyNameForClass(className, inherited[1])
			local key = string.lower(name)
			if not seen[key] then
				seen[key] = true
				names[#names + 1] = { name, inherited[2], inherited[3] }
			end
		end
		for propertyName, propertyData in classData.Properties do
			local lowered = string.lower(propertyName)
			if
				lowered ~= "source"
				and lowered ~= "robloxlocked"
				and not isEngineManagedStudioProperty(classes, className, propertyData)
				and isStudioEditableProperty(propertyData)
				and isRbxDomPropertyTypeSupported(propertyData)
				and not seen[lowered]
			then
				local typeId, enumType = rbxDomPropertyTypeInfo(propertyData, compactTypeIds)
				if typeId ~= nil then
					for _, name in { propertyName, savedContentName(propertyData) } do
						local schemaName = schemaPropertyNameForClass(className, name)
						local schemaKey = string.lower(schemaName)
						if not seen[schemaKey] then
							seen[schemaKey] = true
							names[#names + 1] = { schemaName, typeId, enumType or false }
						end
					end
				end
			end
		end
		addSupplementalReadableTransportProperties(classes, className, names, seen, compactTypeIds)
		return names
	end)

	return perClass(function(className)
		local names, seen = table.clone(collected[className]), {}
		for _, entry in names do
			seen[string.lower(entry[1])] = true
		end
		local function add(name, typeName)
			local typeId, enumType = generatedSchemaTypeInfo(typeName, compactTypeIds)
			if typeId ~= nil and not seen[string.lower(name)] then
				seen[string.lower(name)] = true
				names[#names + 1] = { name, typeId, enumType or false }
			end
		end
		for _, entry in generatedStudioApiSchema[className] or {} do
			add(entry[1], entry[2])
		end
		if VALUE_INSTANCE_VALUE_TYPES[className] then
			add("Value", VALUE_INSTANCE_VALUE_TYPES[className])
		end
		table.sort(names, byName)
		return if #names > 0 then names else nil
	end)
end

function BridgePropertySchema.buildCandidatesFromSchemas(schemas)
	return perClass(function(className)
		local schema = schemas[className]
		if schema == nil then
			return nil
		end
		local names = table.create(#schema)
		for index, entry in schema do
			names[index] = entry[1]
		end
		return names
	end)
end

function BridgePropertySchema.mergeSchemas(baseSchemas, overrideSchemas)
	return perClass(function(className)
		local merged, indexByName = {}, {}
		for _, schemas in { baseSchemas, overrideSchemas } do
			for _, entry in schemas[className] or {} do
				local key = string.lower(entry[1])
				indexByName[key] = indexByName[key] or #merged + 1
				merged[indexByName[key]] = entry
			end
		end
		table.sort(merged, byName)
		return if #merged > 0 then merged else nil
	end)
end

return BridgePropertySchema
