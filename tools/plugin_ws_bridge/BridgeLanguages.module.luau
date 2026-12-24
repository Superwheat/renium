-- Shows the copy of a screen in another language, with the translations
-- Roblox's own AutoLocalize would take from the place's LocalizationTables.
local BridgeLanguages = {}

local SETTLED_FRAMES, MOST_SECONDS = 3, 1
local NAMED = 5

local function base(language: string): string
	return string.match(language, "^%w+") or language
end

-- `pt-br` takes an entry's pt-br, its pt, or another pt.
local function valueFor(values, language: string): string?
	local near
	for known, text in values do
		known = string.lower(known)
		if text == "" then
			continue
		elseif known == language then
			return text
		elseif base(known) == base(language) and (near == nil or known == base(language)) then
			near = text
		end
	end
	return near
end

-- A Source with {names} in it as the pattern of the texts it stands for.
local function pattern(source: string): (string, { string })
	local parts, names, from = {}, {}, 1
	for start, name, finish in string.gmatch(source, "(){([%w_]+)[:%w]*}()") do
		table.insert(parts, (string.gsub(string.sub(source, from, start - 1), "%p", "%%%0")))
		table.insert(parts, "(.-)")
		table.insert(names, name)
		from = finish
	end
	table.insert(parts, (string.gsub(string.sub(source, from), "%p", "%%%0")))
	return `^{table.concat(parts)}$`, names
end

-- How many names at the end of an entry's Context are those of the instance.
local function nearness(context: string, path: { string }): number
	local names, same = string.split(context, "."), 0
	while same < #names and names[#names - same] == path[#path - same] do
		same += 1
	end
	return same
end

-- What gives a text in `language`, or nil where no entry has it.
function BridgeLanguages.translator(entries, language: string)
	language = string.lower(language)
	local exact, patterns = {}, {}
	for _, entry in entries do
		local said = valueFor(entry.Values, language)
		if said and entry.Source ~= "" then
			local form, names = pattern(entry.Source)
			if #names > 0 then
				table.insert(patterns, { form = form, names = names, said = said, length = #entry.Source })
			end
			exact[entry.Source] = exact[entry.Source] or {}
			table.insert(exact[entry.Source], { said = said, context = entry.Context or "" })
		end
	end
	table.sort(patterns, function(a, b)
		return a.length > b.length
	end)
	return function(text: string, path: { string }): string?
		local best, most = nil, -1
		for _, entry in exact[text] or {} do
			local near = nearness(entry.context, path)
			if near > most then
				best, most = entry.said, near
			end
		end
		if best then
			return best
		end
		for _, entry in patterns do
			local found = { string.match(text, entry.form) }
			if #found > 0 then
				local values = {}
				for index, name in entry.names do
					values[name] = found[index]
				end
				return (
					string.gsub(entry.said, "{([%w_]+)([:%w]*)}", function(name, kind)
						local value = values[name]
						local other = if value and kind == ":translate" then exact[value] else nil
						return if other then other[1].said else value
					end)
				)
			end
		end
		return nil
	end
end

-- `long` is no language: every text half as long again, a short one twice,
-- in words that can go on another line.
local function lengthened(text: string): string
	local letters = utf8.len(text) or #text
	local more = if letters < 10 then letters else math.ceil(letters / 2)
	local words = string.sub(string.rep(" mmmmmm", more), 1, math.max(more, 2))
	return text .. string.gsub(words, " $", "m")
end

local function entriesFor(screen)
	local tables = {}
	for _, item in game:GetService("LocalizationService"):GetDescendants() do
		if item:IsA("LocalizationTable") then
			tables[item] = true
		end
	end
	if screen.RootLocalizationTable then
		tables[screen.RootLocalizationTable] = true
	end
	local entries = {}
	for item in tables do
		for _, entry in item:GetEntries() do
			table.insert(entries, entry)
		end
	end
	return entries
end

local function settle(texts)
	local still, last, started = 0, nil, os.clock()
	while still < SETTLED_FRAMES and os.clock() - started < MOST_SECONDS do
		game:GetService("RunService").Heartbeat:Wait()
		local size = 0
		for _, text in texts do
			size += text.gui.TextBounds.X + text.gui.TextBounds.Y
		end
		still = if size == last then still + 1 else 0
		last = size
	end
end

local shown = setmetatable({}, { __mode = "k" })

function BridgeLanguages.show(screen, language: string)
	local texts = shown[screen]
	if texts == nil then
		texts = {}
		local function visit(item, path)
			if item:IsA("GuiBase2d") and not item.AutoLocalize then
				return
			end
			local property = if item:IsA("TextBox")
				then "PlaceholderText"
				elseif item:IsA("TextLabel") or item:IsA("TextButton") then "Text"
				else nil
			if property and string.find(item[property], "%a%a") then
				table.insert(texts, { gui = item, property = property, source = item[property], path = path })
			end
			for _, child in item:GetChildren() do
				local below = table.clone(path)
				table.insert(below, child.Name)
				visit(child, below)
			end
		end
		visit(screen, { screen.Name })
		shown[screen] = texts
	end
	local translate = if language == "long" then lengthened else BridgeLanguages.translator(entriesFor(screen), language)
	local missing, named, count = {}, {}, 0
	for _, text in texts do
		local said = translate(text.source, text.path)
		if said == nil and not missing[text.source] then
			missing[text.source] = true
			count += 1
			if count <= NAMED then
				table.insert(named, text.source)
			end
		end
		text.gui[text.property] = said or text.source
	end
	settle(texts)
	return { ok = true, texts = #texts, untranslated = count, named = named }
end

return BridgeLanguages
