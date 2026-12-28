-- As a module of its own it would take Studio several times as long to load.
-- It is read once something asks for a class: a test's windows mostly never do.
local database = setmetatable({}, {
	__index = function(self, key)
		setmetatable(self, nil)
		for name, value in game:GetService("HttpService"):JSONDecode(script.database.Value) do
			self[name] = value
		end
		return self[key]
	end,
})
local Error = require(script.Error)
local PropertyDescriptor = require(script.PropertyDescriptor)

local referencePropertiesByClass = {}
local objectContentPropertiesByClass = {}
local writablePropertiesByClass = {}
local contentPropertyAliasesByClass = {}
-- Pairs of names the database does not know.
local UNKNOWN_CONTENT_ALIASES = {
	Pants = { pantstemplate = "PantsTemplateContent" },
	Shirt = { shirttemplate = "ShirtTemplateContent" },
	ShirtGraphic = { graphic = "TextureContent" },
}

local function getContentPropertyAliases(className)
	local cached = contentPropertyAliasesByClass[className]
	if cached ~= nil then
		return cached
	end
	local aliases, seen = table.clone(UNKNOWN_CONTENT_ALIASES[className] or {}), {}
	local currentClassName = className
	repeat
		local currentClass = database.Classes[currentClassName]
		if currentClass == nil then
			break
		end
		for name, data in pairs(currentClass.Properties) do
			if not seen[name] then
				seen[name] = true
				local serialization = data.Kind.Canonical and data.Kind.Canonical.Serialization
				local migration = if type(serialization) == "table" then serialization.Migrate else nil
				if migration and migration.Migration == "ContentIdToContent" then
					aliases[string.lower(name)] = migration.To
				end
			end
		end
		currentClassName = currentClass.Superclass
	until currentClassName == nil
	contentPropertyAliasesByClass[className] = aliases
	return aliases
end

local function getPropertyNames(className, cache, dataType, skipParent)
	local cached = cache[className]
	if cached ~= nil then
		return cached
	end
	local names = {}
	local seen = {}
	local currentClassName = className
	repeat
		local currentClass = database.Classes[currentClassName]
		if currentClass == nil then
			break
		end
		for propertyName, propertyData in pairs(currentClass.Properties) do
			if seen[propertyName] == nil then
				seen[propertyName] = true
				local scriptability = propertyData.Scriptability
				if
					propertyData.Kind.Canonical ~= nil
					and propertyData.DataType.Value == dataType
					and (scriptability == "ReadWrite" or scriptability == "Custom")
					and (not skipParent or propertyName ~= "Parent")
				then
					names[#names + 1] = propertyName
				end
			end
		end
		currentClassName = currentClass.Superclass
	until currentClassName == nil
	table.sort(names)
	cache[className] = names
	return names
end

local function getReferencePropertyNames(className)
	return getPropertyNames(className, referencePropertiesByClass, "Ref", true)
end

local function getObjectContentPropertyNames(className)
	return getPropertyNames(className, objectContentPropertiesByClass, "Content", false)
end

local function getWritablePropertyNames(className)
	local cached = writablePropertiesByClass[className]
	if cached ~= nil then
		return cached
	end
	local names = {}
	local seen = {}
	local currentClassName = className
	repeat
		local currentClass = database.Classes[currentClassName]
		if currentClass == nil then
			break
		end
		for propertyName, propertyData in pairs(currentClass.Properties) do
			if seen[propertyName] == nil then
				seen[propertyName] = true
				local scriptability = propertyData.Scriptability
				if
					propertyData.Kind.Canonical ~= nil
					and propertyName ~= "Parent"
					and (scriptability == "ReadWrite" or scriptability == "Custom")
				then
					names[#names + 1] = propertyName
				end
			end
		end
		currentClassName = currentClass.Superclass
	until currentClassName == nil
	table.sort(names)
	writablePropertiesByClass[className] = names
	return names
end

local function describeProperty(className, propertyName)
	local currentClassName = className

	repeat
		local currentClass = database.Classes[currentClassName]

		if currentClass == nil then
			return currentClass
		end

		local propertyData = currentClass.Properties[propertyName]
		if propertyData ~= nil then
			local canonicalData = propertyData.Kind.Canonical
			if canonicalData ~= nil then
				return PropertyDescriptor.fromRaw(propertyData, currentClassName, propertyName)
			end

			local aliasData = propertyData.Kind.Alias
			if aliasData ~= nil then
				return PropertyDescriptor.fromRaw(
					currentClass.Properties[aliasData.AliasFor],
					currentClassName,
					aliasData.AliasFor
				)
			end

			return nil
		end

		currentClassName = currentClass.Superclass
	until currentClassName == nil

	return nil
end

local descriptorsByClass = {}

-- Kept once found: a push asks for the same ones many thousands of times.
local function findCanonicalPropertyDescriptor(className, propertyName)
	local descriptors = descriptorsByClass[className]
	if descriptors == nil then
		descriptors = {}
		descriptorsByClass[className] = descriptors
	end
	local descriptor = descriptors[propertyName]
	if descriptor == nil then
		descriptor = describeProperty(className, propertyName) or false
		descriptors[propertyName] = descriptor
	end
	return descriptor or nil
end

local function readProperty(instance, propertyName)
	local descriptor = findCanonicalPropertyDescriptor(instance.ClassName, propertyName)

	if descriptor == nil then
		local fullName = ("%s.%s"):format(instance.ClassName, propertyName)

		return false, Error.new(Error.Kind.UnknownProperty, fullName)
	end

	return descriptor:read(instance)
end

local function writeProperty(instance, propertyName, value)
	local descriptor = findCanonicalPropertyDescriptor(instance.ClassName, propertyName)

	if descriptor == nil then
		local fullName = ("%s.%s"):format(instance.ClassName, propertyName)

		return false, Error.new(Error.Kind.UnknownProperty, fullName)
	end

	return descriptor:write(instance, value)
end

return {
	readProperty = readProperty,
	writeProperty = writeProperty,
	findCanonicalPropertyDescriptor = findCanonicalPropertyDescriptor,
	getReferencePropertyNames = getReferencePropertyNames,
	getObjectContentPropertyNames = getObjectContentPropertyNames,
	getContentPropertyAliases = getContentPropertyAliases,
	getWritablePropertyNames = getWritablePropertyNames,
	database = database,
	Error = Error,
	EncodedValue = require(script.EncodedValue),
}
