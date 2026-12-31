-- The plain values of Roblox beyond those of unit_tests.luau, made when a test
-- first asks for one: `kit` has the tools of that file.
local kit = ...
local host, valueType, library, needsStudio = kit.host, kit.valueType, kit.library, kit.needsStudio
local typeof, type = kit.typeof, kit.type
local values = {}

-- What Studio 0.75 has for each: the numbers of the colors of the palette, the
-- physical properties of the materials, and the fonts of Enum.Font.
local PALETTE = "141 301 107 26 1012 303 1011 304 28 1018 302 305 306 307 308 1021 309 310 1019 135 102 23 1010 312 313 37 1022 1020 1027 311 315 1023 1031 316 151 317 318 319 1024 314 1013 1006 321 322 104 1008 119 323 324 325 320 11 1026 1016 1032 1015 327 1005 1009 29 328 1028 208 45 329 330 331 1004 21 332 333 24 334 226 1029 335 336 342 343 338 1007 339 133 106 340 341 1001 1 9 1025 337 344 345 1014 105 346 347 348 349 1030 125 101 350 192 351 352 353 354 1002 5 18 217 355 356 153 357 358 359 360 38 361 362 199 194 363 364 365 1003"
local MATERIALS = " Plastic=0.7/0.3/0.5/1/1/0.3 SmoothPlastic=0.7/0.2/0.5/1/1/0.2 Neon=0.7/0.3/0.2/1/1/0.3 Wood=0.35/0.48/0.2/1/1/0.25 WoodPlanks=0.35/0.48/0.2/1/1/0.25 Marble=2.563/0.2/0.17/1/1/0.01 Basalt=2.691/0.7/0.15/0.3/1/0.2 Slate=2.691/0.4/0.2/1/1/0.03 CrackedLava=2.691/0.65/0.15/1/1/0.35 Concrete=2.403/0.7/0.2/0.3/1/0.05 Limestone=2.691/0.5/0.15/1/1/0.15 Granite=2.691/0.4/0.2/1/1/0.2 Pavement=2.691/0.5/0.17/0.3/1/0.6 Brick=1.922/0.8/0.15/0.3/1/0.35 Pebble=2.403/0.4/0.17/1/1.5/0.4 Cobblestone=2.691/0.5/0.17/1/1/0.45 Rock=2.691/0.5/0.17/1/1/0.15 Sandstone=2.691/0.5/0.15/5/1/0.2 CorrodedMetal=7.85/0.7/0.2/1/1/0.15 DiamondPlate=7.85/0.35/0.25/1/1/0.05 Foil=2.7/0.4/0.25/1/1/0.1 Metal=7.85/0.4/0.25/1/1/0.1 Grass=0.9/0.4/0.1/1/1.5/0.7 LeafyGrass=0.9/0.4/0.1/2/2/0.75 Sand=1.602/0.5/0.05/5/2.5/0.55 Fabric=0.7/0.35/0.05/1/1/0.65 Snow=0.9/0.3/0.03/3/4/0.8 Mud=0.9/0.3/0.07/3/4/0.65 Ground=0.9/0.45/0.1/1/1/0.6 Asphalt=2.36/0.8/0.2/0.3/1/0.4 Salt=2.165/0.5/0.05/1/1/0.15 Ice=0.919/0.02/0.15/3/1/0.2 Glacier=0.919/0.05/0.15/2/1/0.7 Glass=2.403/0.25/0.2/1/1/0.1 ForceField=2.403/0.25/0.2/1/1/0 Air=0.01/0.01/0.01/1/1/0.01 Water=1/0.005/0.01/1/1/0.01 Cardboard=0.7/0.5/0.05/1/2/0.55 Carpet=1.1/0.4/0.25/1/2/0.65 CeramicTiles=2.4/0.51/0.2/1/1/0.04 ClayRoofTiles=2/0.51/0.2/1/1/0.3 RoofShingles=2.36/0.8/0.2/0.3/1/0.3 Leather=0.86/0.35/0.25/1/1/0.65 Plaster=0.75/0.6/0.2/0.3/1/0.3 Rubber=1.3/1.5/0.95/3/2/0.5"
local FONTS = " Legacy=LegacyArial/400/0 Arial=Arial/400/0 ArialBold=Arial/700/0 SourceSans=SourceSansPro/400/0 SourceSansBold=SourceSansPro/700/0 SourceSansLight=SourceSansPro/300/0 SourceSansItalic=SourceSansPro/400/1 Bodoni=AccanthisADFStd/400/0 Garamond=Guru/400/0 Cartoon=ComicNeueAngular/400/0 Code=Inconsolata/400/0 Highway=HighwayGothic/400/0 SciFi=Zekton/400/0 Arcade=PressStart2P/400/0 Fantasy=Balthazar/400/0 Antique=RomanAntique/400/0 SourceSansSemibold=SourceSansPro/600/0 Gotham=GothamSSm/400/0 GothamMedium=GothamSSm/500/0 GothamBold=GothamSSm/700/0 GothamBlack=GothamSSm/900/0 AmaticSC=AmaticSC/400/0 Bangers=Bangers/400/0 Creepster=Creepster/400/0 DenkOne=DenkOne/400/0 Fondamento=Fondamento/400/0 FredokaOne=FredokaOne/400/0 GrenzeGotisch=GrenzeGotisch/400/0 IndieFlower=IndieFlower/400/0 JosefinSans=JosefinSans/400/0 Jura=Jura/400/0 Kalam=Kalam/400/0 LuckiestGuy=LuckiestGuy/400/0 Merriweather=Merriweather/400/0 Michroma=Michroma/400/0 Nunito=Nunito/400/0 Oswald=Oswald/400/0 PatrickHand=PatrickHand/400/0 PermanentMarker=PermanentMarker/400/0 Roboto=Roboto/400/0 RobotoCondensed=RobotoCondensed/400/0 RobotoMono=RobotoMono/400/0 Sarpanch=Sarpanch/400/0 SpecialElite=SpecialElite/400/0 TitilliumWeb=TitilliumWeb/400/0 Ubuntu=Ubuntu/400/0 BuilderSans=BuilderSans/400/0 BuilderSansMedium=BuilderSans/500/0 BuilderSansBold=BuilderSans/700/0 BuilderSansExtraBold=BuilderSans/800/0 Arimo=Arimo/400/0 ArimoBold=Arimo/700/0"

local function half(number)
	return vector.create(number, 0, 0).x
end

-- BrickColor -----------------------------------------------------------------

local byNumber, numbered, byName, palette = {}, {}, {}, {}
for _, one in string.split(host.bricks(), "\n") do
	local number, r, g, b, name = string.match(one, "^(%d+) (%d+) (%d+) (%d+) (.+)$")
	if number then
		local color = { Number = tonumber(number), Name = name, at = vector.create(r, g, b) }
		byNumber[color.Number] = color
		table.insert(numbered, color)
		byName[name] = byName[name] or color
	end
end
for index, number in string.split(PALETTE, " ") do
	palette[index - 1] = byNumber[tonumber(number)]
end
-- Studio has a byte as a share of 255 in half the digits.
local SHARE = half(1 / 255)
local brickMeta = { __type = "BrickColor" }
local function brick(color)
	if color.value == nil then
		color.value = table.freeze(setmetatable({ of = color }, brickMeta))
	end
	return color.value
end
function brickMeta.__index(self, key)
	local color = rawget(self, "of")
	local proper = string.gsub(key, "^%l", string.upper)
	if proper == "Number" or proper == "Name" then
		return color[proper]
	elseif proper == "Color" then
		return Color3.new(color.at.x * SHARE, color.at.y * SHARE, color.at.z * SHARE)
	end
	local part = ({ R = "x", G = "y", B = "z" })[proper]
	if part then
		return half((if part == "x" then color.at.x elseif part == "y" then color.at.y else color.at.z) * SHARE)
	end
	error(`{key} is not a valid member of BrickColor`, 2)
end
function brickMeta.__tostring(self)
	return rawget(self, "of").Name
end
local function nearest(r, g, b)
	local at, best, least = vector.create(r * 255, g * 255, b * 255), nil, math.huge
	for _, color in numbered do
		local gap = vector.dot(vector.abs(color.at - at), vector.one)
		if gap < least then
			best, least = color, gap
		end
	end
	return brick(best)
end
local GRAY = byNumber[194]
values.BrickColor = library("BrickColor", {
	new = function(first, g, b)
		if typeof(first) == "Color3" then
			return nearest(first.R, first.G, first.B)
		elseif g then
			return nearest(first, g, b)
		end
		return brick((if type(first) == "number" then byNumber[first] else byName[first]) or GRAY)
	end,
	palette = function(index)
		return brick(palette[index] or error("palette index out of bounds (0-127)", 2))
	end,
	random = function()
		return brick(palette[math.random(0, 127)])
	end,
})
for name, called in
	{
		White = "White",
		Gray = "Medium stone grey",
		DarkGray = "Dark stone grey",
		Black = "Black",
		Red = "Bright red",
		Yellow = "Bright yellow",
		Green = "Dark green",
		Blue = "Bright blue",
	}
do
	values.BrickColor[name] = function()
		return brick(byName[called])
	end
end
values.BrickColor.Random = values.BrickColor.random
kit.makers.BrickColor = values.BrickColor.new

-- Physics and places ---------------------------------------------------------

local makePhysical = valueType("PhysicalProperties", { "Density", "Friction", "Elasticity", "FrictionWeight", "ElasticityWeight", "AcousticAbsorption" })
kit.makers.PhysicalProperties = makePhysical
values.PhysicalProperties = library("PhysicalProperties", {
	new = function(density, friction, elasticity, frictionWeight, elasticityWeight, absorption)
		if typeof(density) == "EnumItem" then
			local numbers = string.split(string.match(MATERIALS, ` {density.Name}=(%S+)`) or needsStudio(`PhysicalProperties.new({density})`), "/")
			return makePhysical(table.unpack(numbers :: any))
		end
		return makePhysical(
			math.clamp(density, 0.0001, 100),
			math.clamp(friction, 0, 2),
			math.clamp(elasticity, 0, 1),
			math.clamp(frictionWeight or 1, 0, 100),
			math.clamp(elasticityWeight or 1, 0, 100),
			math.clamp(absorption or 1, 0, 1)
		)
	end,
})

local makeRegion
makeRegion = valueType("Region3", { "CFrame", "Size" }, {
	show = function(self)
		return `{self.CFrame}; {self.Size}`
	end,
	methods = {
		ExpandToGrid = function(self, grid)
			local low, high = self.CFrame.Position - self.Size / 2, self.CFrame.Position + self.Size / 2
			return values.Region3.new(vector.floor(low / grid) * grid, vector.ceil(high / grid) * grid)
		end,
	},
})
values.Region3 = library("Region3", {
	new = function(low, high)
		return makeRegion(CFrame.new((low + high) / 2), high - low)
	end,
})

local function short(number)
	number = if number < 0 then math.ceil(number) else math.floor(number)
	return (number + 32768) % 65536 - 32768
end
local function shorts(name, fields)
	local make
	local function each(operate)
		return function(one, other)
			local made = {}
			for index, field in fields do
				made[index] = short(operate(one[field], if type(other) == "number" then other else other[field]))
			end
			return make(table.unpack(made))
		end
	end
	make = valueType(name, fields, {
		operators = {
			__add = each(function(a, b)
				return a + b
			end),
			__sub = each(function(a, b)
				return a - b
			end),
			__mul = each(function(a, b)
				return a * b
			end),
			__div = each(function(a, b)
				return a / b
			end),
			__unm = function(one)
				return make(-one.X, -one.Y, if #fields == 3 then -one.Z else nil)
			end,
		},
	})
	values[name] = library(name, {
		new = function(...)
			local given = {}
			for index in fields do
				given[index] = short(select(index, ...) or 0)
			end
			return make(table.unpack(given))
		end,
	})
end
shorts("Vector3int16", { "X", "Y", "Z" })
shorts("Vector2int16", { "X", "Y" })
values.Region3int16 = library("Region3int16", {
	new = valueType("Region3int16", { "Min", "Max" }, {
		show = function(self)
			return `{self.Min}; {self.Max}`
		end,
	}),
})

local makeWaypoint = valueType("PathWaypoint", { "Position", "Action", "Label" }, {
	show = function(self)
		return `\{{self.Position}}, {self.Action.Name}, {self.Label}`
	end,
})
values.PathWaypoint = library("PathWaypoint", {
	new = function(at, action, label)
		return makeWaypoint(at or Vector3.zero, action or Enum.PathWaypointAction.Walk, label or "")
	end,
})

local function sidesOf(name, names, more)
	local make = valueType(name, names, {
		show = function(self)
			local held = {}
			for _, side in names do
				if self[side] and (name ~= "Axes" or #side == 1) then
					table.insert(held, side)
				end
			end
			return table.concat(held, ", ")
		end,
	})
	values[name] = library(name, {
		new = function(...)
			local held = {}
			for _, item in { ... } do
				for _, side in more(item) do
					held[side] = true
				end
			end
			local given = {}
			for index, side in names do
				given[index] = held[side] == true
			end
			return make(table.unpack(given, 1, #names))
		end,
	})
end
local FACES = { "Right", "Top", "Back", "Left", "Bottom", "Front" }
sidesOf("Faces", FACES, function(item)
	return { item.Name }
end)
local AXES = { X = { "X", "Right", "Left" }, Y = { "Y", "Top", "Bottom" }, Z = { "Z", "Back", "Front" } }
sidesOf("Axes", { "X", "Y", "Z", "Top", "Bottom", "Left", "Right", "Back", "Front" }, function(item)
	for _, held in AXES do
		if table.find(held, item.Name) then
			return held
		end
	end
	return {}
end)

local function fromBits(name, kind, items)
	kit.makers[name] = function(bits)
		local held = {}
		for index, item in items do
			if bit32.btest(bits, bit32.lshift(1, index - 1)) then
				table.insert(held, Enum[kind][item])
			end
		end
		return values[name].new(table.unpack(held))
	end
end
fromBits("Faces", "NormalId", FACES)
fromBits("Axes", "Axis", { "X", "Y", "Z" })

-- Fonts, content and dates ---------------------------------------------------

local makeFont = valueType("Font", { "Family", "Weight", "Style" }, {
	show = function(self)
		return `Font \{ Family = {self.Family}, Weight = {self.Weight.Name}, Style = {self.Style.Name} }`
	end,
	getters = {
		Bold = function(self)
			return self.Weight.Value >= Enum.FontWeight.SemiBold.Value
		end,
	},
})
local function font(family, weight, style)
	return makeFont(family, weight or Enum.FontWeight.Regular, style or Enum.FontStyle.Normal)
end
function kit.fontItem(face)
	local family = string.match(face.Family, "([^/]+)%.json$")
	local name = family and string.match(FONTS, ` (%w+)={family}/{face.Weight.Value}/{face.Style.Value}`)
	return if name then Enum.Font[name] else Enum.Font.Unknown
end
kit.makers.Font = function(family, weight, style)
	return font(family, Enum.FontWeight:FromValue(weight), Enum.FontStyle:FromValue(style))
end
values.Font = library("Font", {
	new = font,
	fromName = function(name, weight, style)
		return font(`rbxasset://fonts/families/{name}.json`, weight, style)
	end,
	fromId = function(id, weight, style)
		return font(`rbxassetid://{id}`, weight, style)
	end,
	fromEnum = function(item)
		local family, weight, style = string.match(FONTS, ` {item.Name}=(%w+)/(%d+)/(%d+)`)
		if family == nil then
			needsStudio(`Font.fromEnum({item})`)
		end
		return kit.makers.Font(`rbxasset://fonts/families/{family}.json`, tonumber(weight), tonumber(style))
	end,
})

local makeContent = valueType("Content", { "SourceType", "Uri", "Object", "Opaque" }, {
	show = function(self)
		local kind = self.SourceType.Name
		return if kind == "Uri"
			then `Content\{SourceType=Uri, Uri={self.Uri}}`
			elseif kind == "Object" then `Content\{SourceType=Object, Object={self.Object}}`
			else `Content\{SourceType={kind}}`
	end,
	getters = {
		Uri = function()
			return nil
		end,
		Object = function()
			return nil
		end,
		Opaque = function()
			return nil
		end,
	},
})
local function contentOf(uri)
	if uri == nil or uri == "" then
		return values.Content.none
	end
	return makeContent(Enum.ContentSourceType.Uri, tostring(uri))
end
function kit.makers.Content(uri, object)
	return if object then values.Content.fromObject(kit.nodeOf(object)) else contentOf(uri)
end
-- What nobody can change any more, and that says so.
function kit.opaque(object)
	return makeContent(Enum.ContentSourceType.Opaque, nil, nil, object)
end
values.Content = library("Content", {
	none = makeContent(Enum.ContentSourceType.None),
	fromUri = contentOf,
	fromAssetId = function(id)
		return contentOf(`rbxassetid://{id}`)
	end,
	fromObject = function(object)
		if object == nil then
			error("Expected Object, got nil.", 2)
		elseif typeof(object) ~= "Object" then
			error(`invalid argument #1 to 'fromObject' (Object expected, got {typeof(object)})`, 2)
		end
		return makeContent(Enum.ContentSourceType.Object, nil, object)
	end,
})

local MONTHS = { "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December" }
local DAYS = { "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday" }
-- The days from 1970 to a date, by Howard Hinnant's days_from_civil.
local function daysTo(year, month, day)
	year = if month <= 2 then year - 1 else year
	local era = year // 400
	local ofEra = year - era * 400
	local ofYear = (153 * (month + (if month > 2 then -3 else 9)) + 2) // 5 + day - 1
	return era * 146097 + ofEra * 365 + ofEra // 4 - ofEra // 100 + ofYear - 719468
end
local makeDate
local function universal(millis)
	local seconds = millis // 1000
	local date = kit.realOs.date("!*t", seconds)
	return {
		Year = date.year,
		Month = date.month,
		Day = date.day,
		Hour = date.hour,
		Minute = date.min,
		Second = date.sec,
		Millisecond = millis % 1000,
	},
		date.wday
end
local TOKENS = {
	{ "YYYY", function(date)
		return string.format("%04d", date.Year)
	end },
	{ "MMMM", function(date)
		return MONTHS[date.Month]
	end },
	{ "dddd", function(_, day)
		return DAYS[day]
	end },
	{ "MMM", function(date)
		return string.sub(MONTHS[date.Month], 1, 3)
	end },
	{ "ddd", function(_, day)
		return string.sub(DAYS[day], 1, 3)
	end },
	{ "SSS", function(date)
		return string.format("%03d", date.Millisecond)
	end },
	{ "YY", function(date)
		return string.format("%02d", date.Year % 100)
	end },
	{ "MM", function(date)
		return string.format("%02d", date.Month)
	end },
	{ "DD", function(date)
		return string.format("%02d", date.Day)
	end },
	{ "HH", function(date)
		return string.format("%02d", date.Hour)
	end },
	{ "hh", function(date)
		return string.format("%02d", (date.Hour - 1) % 12 + 1)
	end },
	{ "mm", function(date)
		return string.format("%02d", date.Minute)
	end },
	{ "ss", function(date)
		return string.format("%02d", date.Second)
	end },
	{ "M", function(date)
		return tostring(date.Month)
	end },
	{ "D", function(date)
		return tostring(date.Day)
	end },
	{ "H", function(date)
		return tostring(date.Hour)
	end },
	{ "h", function(date)
		return tostring((date.Hour - 1) % 12 + 1)
	end },
	{ "m", function(date)
		return tostring(date.Minute)
	end },
	{ "s", function(date)
		return tostring(date.Second)
	end },
	{ "A", function(date)
		return if date.Hour < 12 then "AM" else "PM"
	end },
	{ "a", function(date)
		return if date.Hour < 12 then "am" else "pm"
	end },
}
-- Its milliseconds are kept as text: a number would lose half its digits.
makeDate = valueType("DateTime", { "of" }, {
	show = function(self)
		return rawget(self, "of")
	end,
	getters = {
		UnixTimestamp = function(self)
			return self.UnixTimestampMillis // 1000
		end,
		UnixTimestampMillis = function(self)
			return tonumber(rawget(self, "of"))
		end,
	},
	methods = {
		ToUniversalTime = function(self)
			return (universal(self.UnixTimestampMillis))
		end,
		ToIsoDate = function(self)
			local date = universal(self.UnixTimestampMillis)
			local text = string.format("%04d-%02d-%02dT%02d:%02d:%02d", date.Year, date.Month, date.Day, date.Hour, date.Minute, date.Second)
			return text .. (if date.Millisecond > 0 then string.format(".%03dZ", date.Millisecond) else "Z")
		end,
		FormatUniversalTime = function(self, format, locale)
			if string.sub(string.lower(locale), 1, 2) ~= "en" then
				needsStudio(`DateTime:FormatUniversalTime in "{locale}"`)
			end
			local date, day = universal(self.UnixTimestampMillis)
			local text, at = {}, 1
			while at <= #format do
				local quoted = string.match(format, "^%[(.-)%]", at)
				if quoted then
					table.insert(text, quoted)
					at += #quoted + 2
					continue
				end
				local found
				for _, token in TOKENS do
					if string.sub(format, at, at + #token[1] - 1) == token[1] then
						found = token
						break
					end
				end
				if found then
					table.insert(text, found[2](date, day))
					at += #found[1]
				else
					local letter = string.sub(format, at, at)
					if string.find(letter, "%a") then
						needsStudio(`"{letter}" in DateTime:FormatUniversalTime`)
					end
					table.insert(text, letter)
					at += 1
				end
			end
			return table.concat(text)
		end,
		ToLocalTime = function()
			needsStudio("DateTime:ToLocalTime")
		end,
		FormatLocalTime = function()
			needsStudio("DateTime:FormatLocalTime")
		end,
	},
	operators = {},
})
local function dateAt(millis)
	return makeDate(string.format("%.0f", math.floor(millis)))
end
local function dateFrom(year, month, day, hour, minute, second, millis)
	local days = daysTo(year or 1970, month or 1, day or 1)
	return dateAt((((days * 24 + (hour or 0)) * 60 + (minute or 0)) * 60 + (second or 0)) * 1000 + (millis or 0))
end
values.DateTime = library("DateTime", {
	now = function()
		return dateAt(kit.epoch() * 1000)
	end,
	fromUnixTimestamp = function(seconds)
		return dateAt(math.floor(seconds) * 1000)
	end,
	fromUnixTimestampMillis = dateAt,
	fromUniversalTime = dateFrom,
	fromIsoDate = function(text)
		local year, month, day, rest = string.match(text, "^(%d%d%d%d)-(%d%d)-(%d%d)(.*)$")
		if year == nil then
			return nil
		end
		local hour, minute, second, share, zone = string.match(rest, "^[T ](%d%d):(%d%d):?(%d*)(%.?%d*)(.*)$")
		if hour == nil then
			return if rest == "" then dateFrom(tonumber(year), tonumber(month), tonumber(day)) else nil
		end
		local sign, hours, minutes = string.match(zone, "^([+-])(%d%d):?(%d%d)$")
		if sign == nil and zone ~= "Z" and zone ~= "z" and zone ~= "" then
			return nil
		end
		local off = if sign then (tonumber(hours) * 60 + tonumber(minutes)) * (if sign == "+" then 1 else -1) else 0
		return dateFrom(
			tonumber(year),
			tonumber(month),
			tonumber(day),
			tonumber(hour),
			tonumber(minute) - off,
			tonumber(second) or 0,
			math.floor((tonumber(`0{share}`) or 0) * 1000 + 0.5)
		)
	end,
	fromLocalTime = function()
		needsStudio("DateTime.fromLocalTime")
	end,
})

-- What casts take ------------------------------------------------------------

local function checked(kind)
	return function(value)
		if type(value) ~= kind then
			error(`Unable to cast {typeof(value)} to {kind}`, 4)
		end
		return value
	end
end
local function castParams(name, fields, shown)
	local meta = { __type = name }
	local methods = {}
	function methods.AddToFilter(self, more)
		local held = self.FilterDescendantsInstances
		for _, one in if typeof(more) == "Instance" then { more } else more do
			table.insert(held, one)
		end
		self.FilterDescendantsInstances = held
	end
	function meta.__index(self, key)
		local held = kit.fieldsOf[self]
		if key == "FilterDescendantsInstances" then
			return table.clone(held[key])
		elseif fields[key] ~= nil then
			return held[key]
		elseif name == "RaycastParams" and methods[key] or key == "AddToFilter" then
			return methods[key]
		end
		error(`{key} is not a valid member of {name}`, 2)
	end
	function meta.__newindex(self, key, value)
		local held = kit.fieldsOf[self]
		if fields[key] == nil then
			error(`{key} is not a valid member of {name}`, 2)
		elseif key == "FilterDescendantsInstances" then
			if type(value) ~= "table" then
				error("Invalid value type; expected a table", 2)
			end
			local list = {}
			for _, one in value do
				if typeof(one) ~= "Instance" then
					error("Unable to cast value to Object", 2)
				end
				table.insert(list, one)
			end
			value = list
		elseif key == "FilterType" then
			local item = if typeof(value) == "EnumItem" then value else nil
			if type(value) == "number" then
				item = Enum.RaycastFilterType:FromValue(value)
			elseif type(value) == "string" then
				item = Enum.RaycastFilterType:FromName(value)
			end
			value = item or error("Invalid value for enum 'RaycastFilterType'", 2)
		else
			value = checked(type(fields[key]))(value)
		end
		held[key] = value
		held.filter = nil
	end
	function meta.__tostring(self)
		local parts = {}
		for _, key in shown do
			local value = self[key]
			if type(value) == "table" then
				local names = {}
				for index, one in value do
					names[index] = one.Name
				end
				value = `\{{table.concat(names, ", ")}}`
			end
			table.insert(parts, `{key}={value}`)
		end
		return `{name}\{{table.concat(parts, ", ")}}`
	end
	values[name] = library(name, {
		new = function()
			local made = setmetatable({}, meta)
			local held = table.clone(fields)
			held.FilterDescendantsInstances = {}
			kit.fieldsOf[made] = held
			return made
		end,
	})
end
castParams("RaycastParams", {
	FilterDescendantsInstances = {},
	FilterType = Enum.RaycastFilterType.Exclude,
	IgnoreWater = false,
	Margin = 0,
	SizeGradient = 0,
	CollisionGroup = "Default",
	RespectCanCollide = false,
	BruteForceAllSlow = false,
}, { "IgnoreWater", "Margin", "SizeGradient", "BruteForceAllSlow", "RespectCanCollide", "CollisionGroup", "FilterDescendantsInstances" })
castParams("OverlapParams", {
	FilterDescendantsInstances = {},
	FilterType = Enum.RaycastFilterType.Exclude,
	MaxParts = 0,
	Tolerance = 0,
	CollisionGroup = "Default",
	RespectCanCollide = false,
	BruteForceAllSlow = false,
}, { "MaxParts", "Tolerance", "BruteForceAllSlow", "RespectCanCollide", "CollisionGroup", "FilterDescendantsInstances" })

-- Shared tables --------------------------------------------------------------

local sharedMeta = { __type = "SharedTable" }
-- What each holds, and whether it is frozen.
local heldBy, frozen = setmetatable({}, { __mode = "k" }), setmetatable({}, { __mode = "k" })
local function shared(from)
	local made = setmetatable({}, sharedMeta)
	heldBy[made] = {}
	for key, value in from or {} do
		made[key] = value
	end
	return made
end
function sharedMeta.__index(self, key)
	return heldBy[self][key]
end
local function change(self, level)
	if frozen[self] then
		error("SharedTable is frozen", level + 1)
	end
	return heldBy[self]
end
function sharedMeta.__newindex(self, key, value)
	change(self, 2)
	local kind = type(value)
	if type(key) ~= "string" and type(key) ~= "number" then
		error("SharedTable keys can only be strings or numbers.", 2)
	elseif type(key) == "number" and (key % 1 ~= 0 or key < 0 or key >= 2 ^ 32) then
		error("Numeric SharedTable keys must be nonnegative integers less than 2^32", 2)
	elseif kind == "function" or typeof(value) == "Instance" then
		error(`{if kind == "function" then "Functions" else "Instances"} can not be stored in a SharedTable`, 2)
	end
	heldBy[self][key] = if type(value) == "table" then shared(value) else value
end
function sharedMeta.__iter(self)
	local keys, at = {}, 0
	for key in heldBy[self] do
		table.insert(keys, key)
	end
	table.sort(keys, function(one, other)
		return if type(one) == type(other) then one < other else type(one) == "number"
	end)
	return function()
		at += 1
		return keys[at], heldBy[self][keys[at]]
	end
end
function sharedMeta.__len()
	error("attempt to get length of a SharedTable value", 2)
end
function sharedMeta.__tostring(self)
	return (string.gsub(tostring(heldBy[self]), "^table", "SharedTable"))
end
local function copied(from, isDeep, isFrozen)
	local made = shared()
	for key, value in heldBy[from] do
		heldBy[made][key] = if isDeep and typeof(value) == "SharedTable" then copied(value, true, isFrozen) else value
	end
	frozen[made] = isFrozen
	return made
end
values.SharedTable = library("SharedTable", {
	new = shared,
	clear = function(one)
		table.clear(change(one, 2))
	end,
	clone = copied,
	cloneAndFreeze = function(one, isDeep)
		return copied(one, isDeep, true)
	end,
	increment = function(one, key, by)
		local before = one[key]
		if before == nil then
			error(`Unable to increment the value for key "{key}" because it does not exist in the SharedTable.`, 2)
		end
		one[key] = before + by
		return before
	end,
	isFrozen = function(one)
		return frozen[one] == true
	end,
	size = function(one)
		local count = 0
		for _ in heldBy[one] do
			count += 1
		end
		return count
	end,
	update = function(one, key, change)
		one[key] = change(one[key])
	end,
})
local settings
function values.UserSettings()
	if settings == nil then
		settings = kit.newNode("UserSettings")
	end
	return settings
end

return values
