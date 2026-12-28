-- Screens people called wrong, and ordinary good ones that must stay quiet.
-- A box is { name, x, y, w, h, fields, children... } with x and y in its parent.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

local Faults = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeUiFaults.module.luau"), { debugName = "BridgeUiFaults" })()

local PC = { x = 0, y = 0, w = 1920, h = 1080 }
local MENU = { x = 0, y = 0, w = 164, h = 58, name = "Roblox's top bar buttons" }
local PHONE = { x = 0, y = 0, w = 874, h = 402, touch = true, taken = { MENU } }
local WITH_JUMP = table.clone(PHONE)
WITH_JUMP.taken = { MENU, { x = 779, y = 312, w = 70, h = 70, name = "Roblox's jump button", order = 0 } }
local LAYER = { order = 0, index = 1 }

local function elementsOf(boxes)
	local elements = {}
	local function add(box, parent)
		local fields = box[6] or {}
		local element = table.clone(fields)
		element.name, element.w, element.h = box[1], box[4], box[5]
		element.x, element.y = box[2] + (if parent then parent.x else 0), box[3] + (if parent then parent.y else 0)
		element.parent, element.index, element.layer = parent, #elements, fields.layer or LAYER
		element.z, element.back, element.art = fields.z or 1, fields.back or 0, fields.art or 0
		if fields.text then
			element.size = fields.size or math.min(box[5], 24)
			element.th = fields.th or element.size
			element.tw = fields.tw or 0.5 * element.size * #fields.text
			element.ax, element.ay, element.fits = fields.ax or 0.5, fields.ay or 0.5, fields.fits ~= false
		end
		table.insert(elements, element)
		for index = 7, #box do
			add(box[index], element)
		end
	end
	for _, box in boxes do
		add(box)
	end
	return elements
end

local function pathOf(element)
	return if element.parent then `{pathOf(element.parent)}.{element.name}` else element.name
end

local function look(screen, boxes)
	local faults, inks = Faults.find(elementsOf(boxes), screen)
	local lines = {}
	for _, line in Faults.lines(faults, pathOf, 6) do
		table.insert(lines, line.t)
	end
	return lines, inks
end

local BUTTON = { press = true, back = 1 }
local PANEL = { back = 1 }
local function button(fields)
	local all = table.clone(BUTTON)
	for key, value in fields do
		all[key] = value
	end
	return all
end

local function row(count, make)
	local boxes = {}
	for index = 1, count do
		table.insert(boxes, make(index))
	end
	return table.unpack(boxes)
end

local wrong = {
	{
		"a scaled name too long for its box",
		PC,
		{ { "Name", 100, 100, 120, 30, { text = "Legendary Golden Dragon", tw = 118, th = 84, size = 28, fits = false, wraps = true, need = 84 } } },
		{ "Name: text cut off in its 120x30 box: 54 px too low" },
	},
	{
		"one word broken over two lines",
		PC,
		{ { "Card", 100, 100, 90, 60, PANEL, { "Title", 5, 5, 80, 50, { text = "Vehicles", tw = 60, th = 48, size = 24, wraps = true } } } },
		{ 'Card.Title: breaks in the middle of the word "Vehicles"' },
	},
	{
		"a label wider than its box",
		PC,
		{ { "Siren", 100, 100, 60, 24, button({ text = "SIREN PRIORITY", tw = 96, th = 20 }) } },
		{ "Siren: text is 36 px wider than its box" },
	},
	{
		"half a row of cards outside its panel",
		PC,
		{
			{
				"Shop", 600, 300, 700, 300, PANEL,
				{ "Row", 20, 40, 660, 200, nil, row(4, function(index)
					return { `Card{index}`, (index - 1) * 220, 0, 200, 200, { back = 1, press = true, placed = true } }
				end) },
			},
		},
		{ "Shop.Row: 1 of its 4 items stick up to 180 px out of Shop at the right" },
	},
	{
		"controls beside a phone screen",
		PHONE,
		{ { "Honk", -40, 200, 70, 60, button({}) }, { "Horn", 820, 340, 70, 60, button({}) } },
		{ "Honk: 40 px off the left of the screen", "Horn: 16 px off the right of the screen" },
	},
	{
		"a title under Roblox's own buttons",
		PHONE,
		{ { "Coins", 20, 14, 120, 30, { back = 1, text = "1,250", size = 24 } } },
		{ "Coins: under Roblox's top bar buttons" },
	},
	{
		"a window with its corner under Roblox's menu, and one under the jump button of its own layer",
		WITH_JUMP,
		{
			{ "Dim", 0, 0, 874, 402, { back = 0.5 }, { "Shop", 100, 20, 560, 360, PANEL, { "Close", 500, 60, 50, 50, button({}) } } },
			{ "Bag", 690, 250, 100, 70, button({}) },
			{ "Over", 800, 330, 60, 60, button({ layer = { order = 5, index = 2 } }) },
		},
		{ "Bag: under Roblox's jump button", "Dim.Shop: its corner is under Roblox's top bar buttons" },
	},
	{
		"a button cut by the panel around it",
		PC,
		{ { "Panel", 600, 300, 400, 300, { back = 1, clips = true }, { "Buy", 120, 265, 160, 50, button({}) } } },
		{ "Panel.Buy: 15 px cut off at the bottom by Panel" },
	},
	{
		"a list whose canvas ends before its last row",
		PC,
		{
			{
				"List", 600, 300, 400, 300, { back = 1, clips = true, reach = { x = 600, y = 300, w = 400, h = 500 } },
				{ "Last", 20, 470, 360, 60, button({ text = "Reset" }) },
			},
		},
		{ "List.Last: 30 px of it cannot be scrolled to, the canvas of List ends before it" },
	},
	{
		"an outline cut by the scrolling list",
		PC,
		{
			{
				"List", 600, 300, 400, 300, { back = 1, clips = true, reach = { x = 600, y = 300, w = 400, h = 900 } },
				{ "Card", 0, 10, 380, 100, { back = 1, stroke = 3 } },
			},
		},
		{ "List.Card: its outline is cut off at the left by List" },
	},
	{
		"cards under the scroll bar",
		PHONE,
		{
			{
				"List", 200, 100, 400, 200, { back = 1, clips = true, bar = 12, reach = { x = 200, y = 100, w = 400, h = 900 } },
				{ "Card1", 0, 0, 398, 80, button({}) },
				{ "Card2", 0, 90, 398, 80, button({}) },
			},
		},
		{ "List.Card1: the scroll bar of List lies over 10 px of it (and 1 more like it)" },
	},
	{
		"two buttons of the game's screen on top of each other",
		PC,
		{ { "Shop", 40, 500, 160, 60, button({}) }, { "Daily", 40, 545, 160, 60, button({}) } },
		{ "Shop: overlaps Daily by 160x15 px" },
	},
	{
		"a timer written into the label before it",
		PC,
		{
			{
				"Bar", 600, 20, 400, 40, PANEL,
				{ "Next", 10, 5, 220, 30, { text = "Next reward in", tw = 200, size = 24, ax = 0 } },
				{ "Time", 190, 5, 120, 30, { text = "12:40", tw = 70, size = 24, ax = 0 } },
			},
		},
		{ "Bar.Next: its text and the text of Bar.Time run into each other by 20 px" },
	},
	{
		"a name running under the price chip",
		PC,
		{
			{
				"Row", 600, 300, 400, 60, PANEL,
				{ "Name", 10, 15, 280, 30, { text = "Emerald Longsword", tw = 260, size = 24, ax = 0 } },
				{ "Price", 250, 10, 130, 40, { back = 1, text = "4,500", z = 2 } },
			},
		},
		{ "Row.Name: Row.Price covers 20 px of its text" },
	},
	{
		"buttons too small for a finger, told once for the window",
		PHONE,
		{
			{
				"Popup", 250, 120, 300, 160, PANEL,
				{ "Ok", 20, 120, 73, 17, button({}) },
				{ "Close", 270, 8, 22, 22, button({}) },
			},
		},
		{ "Popup.Ok: 73x17 px, too small to tap (and 1 more like it)" },
	},
	{
		"a close button a thumb misses, and small print, on a phone",
		PHONE,
		{
			{
				"Shop", 200, 70, 500, 300, PANEL,
				{ "Close", 450, 8, 40, 40, button({ text = "X", size = 18, tw = 12 }) },
				{ "Buy", 20, 200, 200, 48, button({ text = "Buy" }) },
				{ "Owned", 20, 100, 200, 20, { text = "Owned: 0", size = 9, tw = 40, color = "200,200,200" } },
			},
		},
		{ "Shop.Owned: its text is 9 px high, hard to read on a phone", "Shop.Close: 40x40 px, small for a finger: 44 is the least" },
	},
	{
		"small print on a PC's full screen",
		PC,
		{
			{
				"Pets", 600, 300, 500, 300, PANEL,
				{ "Close", 450, 8, 40, 40, button({ text = "×", size = 12, tw = 8 }) },
				{ "Bonus", 20, 100, 200, 20, { text = "2x coins", size = 12, tw = 50, color = "200,200,200" } },
			},
		},
		{ "Pets.Bonus: its text is 12 px high, small on a PC's full screen" },
	},
	{
		"a label that fills its tile",
		PC,
		{ { "Tile", 600, 300, 90, 90, PANEL, { "Title", 0, 60, 90, 20, { text = "Lantern x1", size = 18, tw = 88 } } } },
		{ "Tile.Title: its text touches both sides of Tile" },
	},
	{
		"a window that leaves half of a button of the game's screen",
		PHONE,
		{
			{ "Pets", 10, 170, 120, 50, button({ text = "Pets" }) },
			{ "Shop", 80, 70, 700, 320, { back = 1, z = 2 }, { "Close", 640, 8, 48, 48, button({ text = "X", size = 18, tw = 12 }) } },
		},
		{ "Pets: Shop covers 42% of it and the rest looks cut off; hide it while the window is open" },
	},
	{
		"a dark card that the mouse makes vanish",
		PC,
		{ { "Shop", 600, 300, 700, 400, { back = 1, ground = { 24, 28, 38 } }, { "Dragon", 20, 100, 200, 200, { back = 1, press = true, darkens = true, ground = { 38, 44, 58 } } } } },
		{ "Shop.Dragon: fades into Shop under the mouse: set AutoButtonColor to false" },
	},
	{
		"a list on a phone that seems to end after its second row",
		PHONE,
		{
			{
				"List", 200, 80, 500, 200, { back = 1, clips = true, bar = 6, reach = { x = 200, y = 80, w = 500, h = 400 } },
				row(4, function(index)
					return { `Row{index}`, 10, (index - 1) * 100 + 5, 470, 90, { back = 1, placed = true } }
				end),
			},
		},
		{ "List: goes on for 200 px past its bottom edge and nothing shows it: no item is cut by the edge, and a touch screen hides the scroll bar" },
	},
	{
		"a list on a PC that seems to end and has no bar",
		PC,
		{
			{
				"List", 600, 300, 500, 200, { back = 1, clips = true, reach = { x = 600, y = 300, w = 500, h = 400 } },
				row(4, function(index)
					return { `Row{index}`, 10, (index - 1) * 100 + 5, 470, 90, { back = 1, placed = true } }
				end),
			},
		},
		{ "List: goes on for 200 px past its bottom edge and nothing shows it: no item is cut by the edge" },
	},
	{
		"a picture pulled wide, and one that did not load",
		PC,
		{ { "Coin", 100, 100, 90, 60, { art = 1, stretch = true, ratio = 1 } }, { "Gem", 300, 100, 60, 60, { art = 1, failed = "Failure" } } },
		{ "Gem: picture did not load (Failure)", "Coin: picture stretched 50% too wide for its image" },
	},
	{
		"EXIT beside the middle that the timer and the pill share",
		PC,
		{
			{
				"Round", 460, 40, 1000, 300, PANEL,
				{ "Timer", 400, 20, 200, 60, PANEL },
				{ "Pill", 350, 100, 300, 50, PANEL },
				{ "Exit", 442, 220, 140, 50, button({}) },
			},
		},
		{ "Round.Exit: 12 px right of the middle line of its column" },
	},
	{
		"one tab lower than the others",
		PC,
		{ { "Tabs", 600, 100, 700, 80, PANEL, row(4, function(index)
			return { `Tab{index}`, 20 + (index - 1) * 160, if index == 3 then 14 else 10, 140, 60, button({}) }
		end) } },
		{ "Tabs.Tab3: 4 px lower than the rest of its row" },
	},
	{
		"one gap wider than the others",
		PC,
		{ { "Bar", 600, 900, 700, 80, PANEL, row(5, function(index)
			return { `Slot{index}`, 20 + (index - 1) * 90 + (if index > 3 then 6 else 0), 10, 80, 60, button({}) }
		end) } },
		{ "Bar.Slot4: 16 px from Bar.Slot3, the others of its row are 10 px apart" },
	},
	{
		"two buttons leaning left in their popup",
		PC,
		{
			{
				"Popup", 700, 400, 500, 200, PANEL,
				{ "Yes", 40, 120, 190, 50, button({}) },
				{ "No", 250, 120, 190, 50, button({}) },
			},
		},
		{ "Popup: its row of 2 buttons is 10 px left of the middle" },
	},
	{
		"letters beside the middle of a small badge",
		PC,
		{ { "Key", 100, 100, 24, 24, { back = 1, pill = true }, { "Letter", 5, 0, 24, 24, { text = "E", tw = 9, th = 18, size = 18 } } } },
		{ "Key: its text is 5 px right of the middle" },
	},
	{
		"white letters on a white card",
		PC,
		{ { "Card", 600, 300, 400, 200, { back = 1, ground = { 240, 240, 240 } }, { "Coins", 20, 20, 250, 30, { text = "You have 500 coins", color = { 240, 240, 240 } } } } },
		{ "Card.Coins: text and background are both 240,240,240, nobody can read it" },
	},
	{
		"grey letters on a grey that is hardly another",
		PC,
		{ { "Card", 600, 300, 400, 200, { back = 1, ground = { 52, 52, 56 } }, { "Note", 20, 20, 250, 30, { text = "Sold out", color = { 70, 70, 74 } } } } },
		{ "Card.Note: text 70,70,74 hardly stands out from its background 52,52,56" },
	},
	{
		"a message that ends on the crosshair",
		PC,
		{
			{ "Crosshair", 957, 537, 6, 6, { back = 1, pill = true } },
			{ "Message", 760, 520, 400, 40, { text = "Your bag is full", tw = 200, size = 24, layer = { order = 5, index = 2 } } },
		},
		{ "Message: its text lies on Crosshair" },
	},
	{
		"a line of specks",
		PC,
		{ { "Card", 600, 300, 400, 200, PANEL, { "Note", 20, 20, 250, 20, { text = "Offer ends at midnight", size = 5, color = { 20, 20, 20 } } } } },
		{ "Card.Note: its text is 5 px high, too small to read" },
	},
	{
		"a button under a bare box",
		PC,
		{ { "Win", 600, 300, 600, 300, PANEL, { "Claim", 320, 20, 160, 50, button({ text = "Claim" }) }, { "Cover", 310, 10, 180, 70, { back = 1, z = 5 } } } },
		{ "Win.Claim: is completely under Win.Cover, nobody can see it" },
	},
	{
		"a dim layer that leaves the top of the screen bright",
		PC,
		{ { "Dim", 0, 58, 1920, 1022, { back = 0.5 } } },
		{ "Dim: leaves 58 px at the top of the screen uncovered" },
	},
	{
		"a button that grew out of its corner",
		PC,
		{ { "Shop", 40, 500, 176, 66, button({ anchor = { 0, 0 }, rest = { x = 40, y = 500, w = 160, h = 60 } }) } },
		{ "Shop: grows from its corner, not its middle: AnchorPoint is 0,0, not 0.5,0.5" },
	},
}

local WHITE = { 255, 255, 255 }
local good = {
	{ "white letters over a picture, with an outline or with a shade between", PC, {
		{
			"Card", 600, 300, 400, 200, { back = 1, ground = WHITE },
			{ "Art", 0, 0, 400, 60, { art = 1 } },
			{ "Name", 20, 10, 200, 30, { text = "Sword", color = WHITE } },
			{ "Price", 20, 70, 200, 30, { text = "500", color = WHITE, outlined = true } },
			{ "Shade", 0, 110, 400, 60, { back = 0.5, ground = { 0, 0, 0 } } },
			{ "Hint", 20, 120, 200, 30, { text = "Tap to buy", color = WHITE } },
		},
	} },
	{ "a caption under the face of its button, a locked button and a page over a page", PC, {
		{
			"Shop", 600, 300, 700, 400, PANEL,
			{ "Buy", 20, 20, 160, 50, button({ text = "Button" }) },
			{ "Face", 20, 20, 160, 50, PANEL, { "Text", 0, 10, 160, 30, { text = "BUY" } } },
			{ "Ride", 220, 20, 160, 50, button({ text = "Ride" }) },
			{ "Lock", 220, 20, 160, 50, { back = 1, art = 1 } },
			{ "Page", 20, 100, 660, 280, nil, { "Old", 20, 20, 160, 50, button({ text = "Old" }) } },
			{ "Loading", 20, 100, 660, 280, PANEL },
		},
	} },
	{ "capitals whose line leaves room below them", PC, {
		{ "Claim", 600, 300, 245, 55, button({ text = "CLAIM", size = 28, th = 28, pad = { l = 0, r = 0, t = 8, b = 0 } }) },
	} },
	{ "a window over the game's screen", PC, {
		{ "Shop", 140, 500, 160, 60, button({}) },
		{ "Coins", 900, 20, 120, 40, { back = 1, text = "1,250" } },
		{ "Window", 100, 10, 1500, 900, { back = 1, z = 5 }, { "Close", 1440, 10, 50, 50, button({}) } },
	} },
	{ "a close button and a ribbon that straddle the window's corner", PC, {
		{
			"Window", 600, 300, 700, 500, PANEL,
			{ "Ribbon", 150, -30, 400, 60, { back = 1, text = "SHOP" } },
			{ "Close", 675, -25, 50, 50, button({}) },
		},
	} },
	{ "a NEW badge on a button", PC, {
		{ "Shop", 40, 500, 160, 60, button({ text = "Shop", ax = 0.5 }), { "New", 130, -12, 46, 24, { back = 1, text = "NEW", size = 16 } } },
	} },
	{ "a menu parked beside the screen, and a drawer half open", PC, {
		{ "Drawer", -500, 200, 480, 600, PANEL, { "Play", 20, 20, 440, 60, button({ text = "Play" }) } },
		{ "Bag", 1700, 200, 480, 600, PANEL, { "Sort", 20, 20, 440, 60, button({ text = "Sort" }) } },
	} },
	{ "a row scrolled away under the title above its list", PC, {
		{ "Shop", 600, 200, 400, 400, PANEL,
			{ "Title", 200, 10, 100, 40, { text = "Close", tw = 60, size = 24 } },
			{ "List", 0, 60, 400, 300, { clips = true, reach = { x = 600, y = 160, w = 400, h = 900 } }, { "Row1", 0, -40, 250, 44, button({}) } },
		},
	} },
	{ "a list cut at its edges", PC, {
		{
			"List", 600, 300, 400, 300, { back = 1, clips = true, reach = { x = 600, y = 120, w = 400, h = 900 } },
			row(9, function(index)
				return { `Row{index}`, 10, (index - 1) * 95 - 174, 380, 85, button({ text = "Item", placed = true, stroke = 2 }) }
			end),
		},
	} },
	{ "a button of the game's screen under the shade of a window", PHONE, {
		{ "Pets", 10, 170, 120, 50, button({ text = "Pets" }) },
		{ "Dim", 0, 0, 874, 402, { back = 0.5, z = 2 }, { "Shop", 80, 70, 700, 320, PANEL } },
	} },
	{ "a green button on a dark panel, a little darker under the mouse", PC, {
		{ "Shop", 600, 300, 700, 400, { back = 1, ground = { 24, 28, 38 } }, { "Buy", 20, 100, 200, 60, { back = 1, press = true, darkens = true, ground = { 46, 184, 92 } } } },
	} },
	{ "a list on a phone whose edge cuts a row", PHONE, {
		{
			"List", 200, 80, 500, 200, { back = 1, clips = true, reach = { x = 200, y = 80, w = 500, h = 530 } },
			row(4, function(index)
				return { `Row{index}`, 10, (index - 1) * 130 + 5, 470, 120, { back = 1, placed = true } }
			end),
		},
	} },
	{ "a list on a PC with a scroll bar beside whole rows", PC, {
		{
			"List", 600, 300, 500, 200, { back = 1, clips = true, bar = 8, reach = { x = 600, y = 300, w = 500, h = 400 } },
			row(4, function(index)
				return { `Row{index}`, 10, (index - 1) * 100 + 5, 470, 90, { back = 1, placed = true } }
			end),
		},
	} },
	{ "a small button on a PC, and small print in a small Studio window", { x = 0, y = 0, w = 1464, h = 824 }, {
		{ "Shop", 600, 300, 500, 300, PANEL, { "Close", 460, 8, 30, 30, button({ text = "X", size = 18, tw = 12 }) }, { "Note", 20, 100, 200, 20, { text = "Owned: 0", size = 9, tw = 40, color = "200,200,200" } } },
	} },
	{ "a carousel that shows a piece of the next card", PC, {
		{
			"Cards", 600, 300, 500, 200, { clips = true, reach = { x = 600, y = 300, w = 1100, h = 200 } },
			row(5, function(index)
				return { `Card{index}`, (index - 1) * 220, 5, 200, 190, button({ text = "Card", placed = true }) }
			end),
		},
	} },
	{ "a selected tab that stands taller", PC, {
		{ "Tabs", 600, 100, 700, 90, PANEL, row(4, function(index)
			return { `Tab{index}`, 20 + (index - 1) * 160, if index == 2 then 0 else 20, 140, if index == 2 then 90 else 70, button({ text = "Tab", look = if index == 2 then "red" else "grey" }) }
		end) },
	} },
	{ "a button with a darker lip and shadowed text", PC, {
		{
			"Buy", 600, 300, 200, 60, button({}),
			{ "Face", 0, 0, 200, 54, PANEL, { "Shadow", 2, 14, 200, 30, { text = "BUY", size = 26 } }, { "Text", 0, 12, 200, 30, { text = "BUY", size = 26 } } },
		},
	} },
	{ "a health bar with its number on it", PC, {
		{
			"Health", 800, 1000, 320, 30, { back = 1, pill = true, stroke = 2 },
			{ "Fill", 0, 0, 180, 30, PANEL },
			{ "Text", 0, 0, 320, 30, { text = "60 / 100", size = 20, z = 2 } },
		},
	} },
	{ "a long name shortened with dots", PC, {
		{ "Name", 100, 100, 120, 30, { text = "Legendary Golden Dragon", tw = 118, size = 24, fits = false, trims = true } },
	} },
	{ "an open dropdown and a tooltip", PC, {
		{
			"Window", 600, 300, 600, 400, PANEL,
			{ "Sort", 20, 20, 160, 40, button({ text = "Sort" }) },
			{ "Apply", 20, 70, 160, 40, button({ text = "Apply" }) },
			{ "Menu", 20, 62, 160, 200, { back = 1, z = 9 }, { "ByName", 0, 0, 160, 40, button({ text = "Name" }) } },
		},
	} },
	{ "a header with its title left and X right, over left-aligned rows", PC, {
		{
			"Window", 600, 300, 600, 400, PANEL,
			{ "Head", 0, 0, 600, 60, PANEL, { "Title", 20, 15, 300, 30, { text = "SETTINGS", ax = 0, size = 28 } }, { "Close", 548, 10, 40, 40, button({ text = "X" }) } },
			{ "Music", 20, 80, 560, 50, PANEL, { "Label", 15, 10, 300, 30, { text = "Music", ax = 0 } }, { "Switch", 470, 10, 70, 30, button({}) } },
			{ "Sound", 20, 140, 560, 50, PANEL, { "Label", 15, 10, 300, 30, { text = "Sound", ax = 0 } }, { "Switch", 470, 10, 70, 30, button({}) } },
		},
	} },
	{ "an icon with its number in a pill", PC, {
		{ "Coins", 40, 30, 140, 44, { back = 1, pill = true }, { "Icon", 8, 6, 32, 32, { art = 1 } }, { "Amount", 48, 7, 80, 30, { text = "12.5K", ax = 0 } } },
	} },
	{ "an unseen button over a whole card", PC, {
		{
			"Card", 600, 300, 200, 260, PANEL,
			{ "Icon", 40, 20, 120, 120, { art = 1 } },
			{ "Name", 0, 150, 200, 30, { text = "Sword" } },
			{ "Buy", 20, 200, 160, 44, button({ text = "250" }) },
			{ "Hit", 0, 0, 200, 260, { press = true, z = 9 } },
		},
	} },
	{ "a full background, a picture that may stretch, and big buttons on a phone", PHONE, {
		{ "Back", 0, 0, 874, 402, { art = 1, back = 1, stretch = true, ratio = 1 } },
		{ "Jump", 740, 280, 90, 90, button({ art = 1 }) },
		{ "Shop", 180, 10, 90, 40, button({ text = "Shop" }) },
	} },
	{ "a panel and a button on pictures made to be stretched", PC, {
		{
			"Shop", 600, 300, 700, 300, nil,
			{ "Paper", 0, 0, 700, 300, { art = 1, stretch = true, ratio = 1 } },
			{ "Title", 150, 20, 400, 40, { text = "SEASON SHOP", tw = 390, size = 36 } },
			{ "Buy", 250, 220, 200, 60, { art = 1, press = true, stretch = true, ratio = 2 }, { "Text", 0, 0, 200, 60, { text = "BUY NOW", tw = 120 } } },
		},
	} },
	{ "rows scrolled out of a list, over the text below it", PC, {
		{
			"Shop", 600, 300, 500, 400, PANEL,
			{ "List", 0, 0, 500, 300, { clips = true, reach = { x = 600, y = 300, w = 500, h = 600 } }, { "Late", 0, 330, 130, 40, button({ z = 9 }) }, { "Later", 60, 350, 130, 40, button({ z = 9 }) } },
			{ "Note", 0, 335, 500, 30, { text = "Restocks every hour", tw = 220, ax = 0 } },
		},
	} },
	{ "clear buttons that catch every click, and boards along the edges of the screen", PHONE, {
		{ "Catch", 0, 0, 874, 402, { press = true } },
		{ "Left", 0, 0, 120, 402, PANEL },
		{ "Top", 0, 0, 874, 60, PANEL },
	} },
	{ "a count on its own slot, grey letters that can be read, and a message beside the crosshair", PC, {
		{ "Slot", 900, 980, 70, 70, PANEL, { "Dot", 30, 30, 10, 10, { back = 1 } }, { "Count", 0, 20, 70, 30, { text = "12", z = 3 } } },
		{ "Card", 600, 300, 400, 200, { back = 1, ground = { 35, 35, 40 } }, { "Note", 20, 20, 250, 30, { text = "Sold out", color = { 85, 85, 90 } } } },
		{ "Crosshair", 957, 537, 6, 6, { back = 1 } },
		{ "Message", 760, 560, 400, 40, { text = "Your bag is full", tw = 200, size = 24 } },
	} },
	{ "a button that grows from its middle", PC, {
		{ "Shop", 32, 497, 176, 66, button({ anchor = { 0.5, 0.5 }, rest = { x = 40, y = 500, w = 160, h = 60 } }) },
	} },
	{ "buttons in the corners of the screen", PC, {
		{ "Menu", 20, 480, 60, 60, button({}) },
		{ "Shop", 20, 550, 60, 60, button({}) },
		{ "Map", 1700, 20, 200, 200, { back = 1, pill = true } },
		{ "Play", 860, 960, 200, 80, button({ text = "PLAY", size = 40 }) },
	} },
}

for _, case in wrong do
	local lines = look(case[2], case[3])
	local told, meant = table.concat(lines, "\n"), table.concat(case[4], "\n")
	assert(told == meant, `{case[1]}:\n  told  {told}\n  meant {meant}`)
end
for _, case in good do
	local lines = look(case[2], case[3])
	assert(#lines == 0, `{case[1]} is good, but: {table.concat(lines, "\n")}`)
end

local lines = look(PHONE, { row(9, function(index)
	return { `B{index}`, 20 + index * 60, 200, 50, 40, button({ text = "Too long for this", tw = 100 + index, size = 20 }) }
end) })
assert(#lines == 6, `At most six lines: {#lines}`)

local _, inks = look(PC, { { "Plus", 100, 100, 40, 40, button({ text = "+", tw = 14, th = 24, color = "255,255,255" }) } })
assert(#inks == 1 and inks[1].text == "+" and inks[1].w and inks[1].h, "Letters in a button are measured in the picture")

print("ui looks workloads passed")
