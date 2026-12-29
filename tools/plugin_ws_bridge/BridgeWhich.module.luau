-- Things of the world by what they are: `@Kind=lab`, `tag:Door`, `is:Seat`,
-- `name:Lamp*` or `Transparency>0.5`, which all have to hold where there are
-- several, in all of Workspace or below a path written before them.
local RunService = game:GetService("RunService")

local BridgeWhich = {}

local MOST_TOLD = 8
local STORES = { "ReplicatedStorage", "ServerStorage", "ReplicatedFirst" }

local function wordsOf(text: string): { string }
	local words, word, quoted = {}, "", false
	for character in string.gmatch(`{text} `, utf8.charpattern) do
		if character == '"' then
			quoted = not quoted
		elseif character ~= " " or quoted then
			word ..= character
		elseif word ~= "" then
			table.insert(words, word)
			word = ""
		end
	end
	return words
end

local function traitOf(word: string)
	local kind, wanted = string.match(word, "^(%a+):(.+)$")
	if kind == "tag" or kind == "is" or kind == "name" then
		return { kind = kind, wanted = wanted, sign = "=", text = word }
	end
	local held = string.match(word, "^@([%w_%.%-/]+)$")
	if held then
		return { kind = "attribute", name = held, text = word }
	end
	local at, name, sign, value = string.match(word, "^(@?)([%w_%.%-/]+)([=<>!~]+)(.*)$")
	return if name then { kind = if at == "@" then "attribute" else "value", name = name, sign = sign, wanted = value, text = word } else nil
end

-- A property, or a value that hangs in the instance under that name.
local function propertyOf(instance, name: string)
	local value: any = instance
	for part in string.gmatch(name, "[^%.]+") do
		local ok, inner = pcall(function()
			return value[part]
		end)
		if not ok or typeof(inner) == "function" then
			return nil
		end
		value = if typeof(inner) == "Instance" and inner:IsA("ValueBase") then inner.Value else inner
	end
	return value
end

local function textOf(value): string
	return if typeof(value) == "EnumItem" or typeof(value) == "Instance" or typeof(value) == "BrickColor" then value.Name else tostring(value)
end

local function fits(value, sign: string, wanted: string): boolean
	local number, asked = tonumber(value), tonumber(wanted)
	if sign == "<" or sign == ">" or sign == "<=" or sign == ">=" then
		if number == nil or asked == nil then
			return false
		end
		return if sign == "<" then number < asked elseif sign == ">" then number > asked elseif sign == "<=" then number <= asked else number >= asked
	end
	local same
	if number and asked then
		same = math.abs(number - asked) < 1e-4
	else
		local pattern = string.gsub(string.gsub(string.lower(wanted), "[%^%$%(%)%%%.%[%]%+%-%?]", "%%%0"), "%*", ".*")
		same = string.find(string.lower(textOf(value)), `^{pattern}$`) ~= nil
	end
	return same == (sign == "=" or sign == "==")
end

local function has(instance, trait): boolean
	if trait.kind == "tag" then
		for _, tag in instance:GetTags() do
			if fits(tag, "=", trait.wanted) then
				return true
			end
		end
		return false
	elseif trait.kind == "is" then
		return instance:IsA(trait.wanted)
	elseif trait.kind == "name" then
		return fits(instance.Name, "=", trait.wanted)
	end
	local value = instance:GetAttribute(trait.name)
	if value == nil and trait.kind == "value" then
		value = propertyOf(instance, trait.name)
	end
	return value ~= nil and (trait.sign == nil or fits(value, trait.sign, trait.wanted))
end

local function listOf(counts: { [string]: number }): string?
	local names = {}
	for name in counts do
		table.insert(names, name)
	end
	table.sort(names, function(a, b)
		return if counts[a] == counts[b] then a < b else counts[a] > counts[b]
	end)
	for index, name in names do
		names[index] = `{name} ({counts[name]})`
	end
	if #names > MOST_TOLD then
		names[MOST_TOLD] = `{#names - MOST_TOLD + 1} more`
	end
	return if #names > 0 then table.concat(names, ", ", 1, math.min(#names, MOST_TOLD)) else nil
end

-- What there is in place of a trait that nothing has.
local function insteadOf(trait, instances): string
	local values, others = {}, {}
	for _, instance in instances do
		if trait.kind == "tag" then
			for _, tag in instance:GetTags() do
				others[tag] = (others[tag] or 0) + 1
			end
		elseif trait.name then
			for name, value in instance:GetAttributes() do
				others[name] = (others[name] or 0) + 1
				if name == trait.name then
					values[textOf(value)] = (values[textOf(value)] or 0) + 1
				end
			end
		end
	end
	local known, rest = listOf(values), listOf(others)
	if known then
		return `; {trait.name} is {known}`
	elseif trait.kind == "tag" or trait.name then
		local what = if trait.kind == "tag" then "tags" else "attributes"
		return if rest then `; the {what} there: {rest}` else `; nothing there has {what}`
	end
	return ""
end

-- The place of a thing, for a folder that of the first thing in it.
function BridgeWhich.placeOf(instance): Vector3?
	local holder = if instance:IsA("PVInstance") then instance else instance:FindFirstChildWhichIsA("PVInstance", true)
	return if holder then holder:GetPivot().Position else nil
end

-- The things that `text` tells, none of them within another one, and what holds
-- those of its instances that have no place themselves. With none, why; and nil
-- alone where `text` tells no trait. `at(path)` gives all that is at a path.
function BridgeWhich.things(text: string, at): ({ any }?, string?)
	local traits, path = {}, {}
	for _, word in wordsOf(text) do
		local trait = traitOf(word)
		table.insert(if trait then traits else path, trait or word)
	end
	if #traits == 0 then
		return nil, nil
	end
	local scopes, where = { workspace }, "Workspace"
	if #path > 0 then
		local problem
		where = table.concat(path, " ")
		scopes, problem = at(where)
		if scopes == nil or #scopes == 0 then
			return nil, problem
		end
	end
	local instances = {}
	for _, scope in scopes do
		local inner = scope:GetDescendants()
		table.move(inner, 1, #inner, #instances + 1, instances)
	end
	local counts = table.create(#traits, 0)
	local function search(among, counting: boolean)
		local held, found = {}, {}
		for _, instance in among do
			local all = true
			for index, trait in traits do
				local holds = (all or counting) and has(instance, trait)
				counts[index] += if holds and counting then 1 else 0
				all = all and holds
			end
			if all then
				local thing = if instance:IsA("PVInstance") or instance:IsA("Folder") then instance else instance:FindFirstAncestorWhichIsA("PVInstance")
				if thing and thing ~= workspace and not held[thing] then
					held[thing] = true
					table.insert(found, thing)
				end
			end
		end
		local outer = {}
		for _, thing in found do
			local over = thing.Parent
			while over and not held[over] do
				over = over.Parent
			end
			if over == nil then
				table.insert(outer, thing)
			end
		end
		return outer
	end
	local found = search(instances, false)
	if #found > 0 then
		return found, nil
	end
	search(instances, true)
	local texts, alone, lacking = {}, {}, nil
	for index, trait in traits do
		texts[index], alone[index] = trait.text, `{trait.text} alone: {counts[index]}`
		lacking = lacking or counts[index] == 0 and trait
	end
	local here = if RunService:IsRunning() and RunService:IsClient() then " on this client" else ""
	local problem = if lacking
		then `nothing in {where}{here} has {lacking.text}{insteadOf(lacking, instances)}`
		else `nothing in {where}{here} has {table.concat(texts, " and ")} at once; {table.concat(alone, ", ")}`
	for _, name in if #path == 0 then STORES else {} do
		local stored = search(game:GetService(name):GetDescendants(), false)[1]
		if stored then
			problem ..= `. {stored:GetFullName()} has, which is not in the world`
			break
		end
	end
	return {}, problem
end

return BridgeWhich
