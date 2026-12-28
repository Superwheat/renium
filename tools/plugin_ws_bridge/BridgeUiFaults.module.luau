-- What a person would call wrong on a screen, from the boxes of what is drawn.
-- An element is a table in screen pixels: x, y, w, h, `parent`, `z` and `index`
-- (paint order), `layer`, and what it draws: `back` and `art` (opacity of the
-- background and the picture), `text` with its size `tw`, `th`. BridgeLooks
-- reads them from the running game; the tests write them by hand.
local BridgeUiFaults = {}

local WINDOW_SHARE = 0.12
-- The most pixels on a side of a crosshair, a dot or another small mark.
local MARK = 40
-- What a finger hits without aiming, as Apple asks for it and as Roblox's own
-- buttons are, and the smallest letters one reads on a phone held in the hand.
local FINGER = 44
local PHONE_TEXT = 11
-- On a PC the screen is farther away: letters lower than this share of a screen
-- at least so high are small. A single one is a mark, such as the X that closes.
local PC_TEXT = 0.0125
local FULL_SCREEN = 1000
-- What the mouse makes of the color of a button with AutoButtonColor.
local UNDER_MOUSE = 0.7
-- Letters closer in brightness to their ground than this are guessed, not read.
local LEAST_CONTRAST = 1.45
-- Signs that are the same on all sides, so that one pixel beside the middle
-- shows, as letters and as the names of icons.
local EVEN_SIGNS = {}
for _, sign in { "x", "X", "×", "✕", "✖", "⨯", "+", "＋", "x-large", "plus", "plus-large" } do
	EVEN_SIGNS[sign] = true
end
local NO_PADDING = { l = 0, t = 0, r = 0, b = 0 }
local EVERYWHERE = { x = -1e6, y = -1e6, w = 2e6, h = 2e6 }

local ACROSS = { at = "x", len = "w", align = "ax", before = "left", after = "right", less = "left", more = "right", line = "column" }
local DOWN = { at = "y", len = "h", align = "ay", before = "top", after = "bottom", less = "higher", more = "lower", line = "row" }
local AXES = { ACROSS, DOWN }

local function far(box, axis)
	return box[axis.at] + box[axis.len]
end

local function middle(box, axis)
	return box[axis.at] + box[axis.len] / 2
end

local function shared(a, b, axis)
	return math.min(far(a, axis), far(b, axis)) - math.max(a[axis.at], b[axis.at])
end

local function area(box)
	return math.max(box.w, 0) * math.max(box.h, 0)
end

local function sharedArea(a, b)
	return math.max(shared(a, b, ACROSS), 0) * math.max(shared(a, b, DOWN), 0)
end

local function contains(box, x, y)
	return x >= box.x and y >= box.y and x <= box.x + box.w and y <= box.y + box.h
end

local function fills(inner, outer, share)
	return sharedArea(inner, outer) >= area(outer) * share
end

local function overlap(a, b)
	local x, y = math.max(a.x, b.x), math.max(a.y, b.y)
	return { x = x, y = y, w = math.min(far(a, ACROSS), far(b, ACROSS)) - x, h = math.min(far(a, DOWN), far(b, DOWN)) - y }
end

-- What reaches across the screen catches clicks, dims or frames it.
local function spans(element, screen)
	return element.w >= 0.98 * screen.w or element.h >= 0.98 * screen.h
end

local function apart(a, b)
	return shared(a, b, ACROSS) < 0 or shared(a, b, DOWN) < 0
end

local function union(boxes)
	local left, top, right, bottom = math.huge, math.huge, -math.huge, -math.huge
	for _, box in boxes do
		left, top = math.min(left, box.x), math.min(top, box.y)
		right, bottom = math.max(right, box.x + box.w), math.max(bottom, box.y + box.h)
	end
	return { x = left, y = top, w = right - left, h = bottom - top }
end

local function within(element, ancestor)
	while element do
		if element == ancestor then
			return true
		end
		element = element.parent
	end
	return false
end

local function related(a, b)
	return within(a, b) or within(b, a)
end

local function px(value)
	return `{math.max(math.round(value), 1)} px`
end

-- The box of the letters, not of the label.
local function letters(element)
	local pad = element.pad or NO_PADDING
	return {
		x = element.x + pad.l + element.ax * (element.w - pad.l - pad.r - element.tw),
		y = element.y + pad.t + element.ay * (element.h - pad.t - pad.b - element.th),
		w = element.tw,
		h = element.th,
	}
end

local function lineHeight(element)
	return math.min(element.size or element.th, element.th)
end

local function prepare(elements, screen)
	local roots, byLayer = {}, {}
	for _, element in elements do
		element.kids = {}
	end
	for _, element in elements do
		element.drawn = element.back > 0.15 or element.art > 0.15 or (element.stroke or 0) > 0
		element.solid = math.max(element.back, element.art) >= 0.6
		element.ink = if element.text then letters(element) else nil
		local parent = element.parent
		-- What the frames around it let through.
		element.view = if parent == nil then EVERYWHERE elseif parent.clips then overlap(parent.view, parent) else parent.view
		element.unseen = apart(element, element.view) or apart(element, screen)
		element.whole = fills(element.view, element, 0.99)
		if parent then
			table.insert(parent.kids, element)
		else
			if byLayer[element.layer] == nil then
				byLayer[element.layer] = {}
				table.insert(roots, element.layer)
			end
			table.insert(byLayer[element.layer], element)
		end
	end
	table.sort(roots, function(a, b)
		if a.order ~= b.order then
			return a.order < b.order
		end
		return a.index < b.index
	end)
	local painted = 0
	local function paint(element, front)
		painted += 1
		element.order = painted
		element.front = front or if fills(element, screen, 0.9) then nil else element
		table.sort(element.kids, function(a, b)
			if a.z ~= b.z then
				return a.z < b.z
			end
			return a.index < b.index
		end)
		for _, kid in element.kids do
			paint(kid, element.front)
		end
		element.front = element.front or element
	end
	for _, layer in roots do
		table.sort(byLayer[layer], function(a, b)
			if a.z ~= b.z then
				return a.z < b.z
			end
			return a.index < b.index
		end)
		local first = painted
		for _, element in byLayer[layer] do
			paint(element)
		end
		if layer.global then
			for _, element in elements do
				if element.layer == layer then
					element.order = first + element.z + element.order / 1e6
				end
			end
		end
	end
	local solids, seen = {}, {}
	for _, element in elements do
		if element.unseen then
			continue
		end
		table.insert(seen, element)
		if element.ink and element.parent then
			for _, other in element.parent.kids do
				if other.order > element.order and other.text == element.text and math.abs(other.x - element.x) + math.abs(other.y - element.y) <= 12 then
					element.hidden = true
				end
			end
		end
		if element.solid or element.back >= 0.2 and fills(element, screen, 0.7) then
			table.insert(solids, element)
		end
	end
	for _, element in seen do
		local x, y = middle(element, ACROSS), middle(element, DOWN)
		for _, solid in solids do
			if
				solid.order > element.order
				and contains(solid, x, y)
				and (solid.front ~= element.front or fills(solid, element, 0.98))
				and not related(solid, element)
			then
				element.hidden = true
				break
			end
		end
	end
	return seen, solids
end

-- A menu over the game's own screen hides what it hides on purpose.
local function layered(a, b, screen)
	return a.front ~= b.front and math.max(area(a.front), area(b.front)) >= area(screen) * WINDOW_SHARE
end

-- The boxes a player sees inside `element`: bare letters by their own box, a
-- drawn child by its box, and through a child that draws nothing.
local function blocks(element)
	local found = {}
	local function add(child, box)
		table.insert(found, { x = box.x, y = box.y, w = box.w, h = box.h, element = child })
	end
	if element.ink then
		add(element, element.ink)
	end
	local function visit(child)
		if child.hidden then
			return
		elseif child.drawn and not (fills(child, element, 0.85) and #child.kids == 0) then
			add(child, child)
			return
		elseif child.ink then
			add(child, child.ink)
		end
		for _, kid in child.kids do
			visit(kid)
		end
	end
	for _, kid in element.kids do
		visit(kid)
	end
	return found
end

local function inOneLine(parts, axis)
	for index = 2, #parts do
		if shared(parts[1], parts[index], axis) < 0.5 * math.min(parts[1][axis.len], parts[index][axis.len]) then
			return false
		end
	end
	return true
end

local function alike(a, b)
	return math.abs(a.w - b.w) <= 1.5 and math.abs(a.h - b.h) <= 1.5 and a.look == b.look and not a.turned and not b.turned
end

-- The part of `box` that no scrolling and no screen brings into view, as
-- { pixels, side, clipper }; nil when all of it can be seen.
local function cutBy(element, box)
	local worst
	local clipper = element.parent
	while clipper do
		if clipper.clips then
			local reach = clipper.reach or clipper
			for _, axis in AXES do
				for side, pixels in
					{
						[axis.before] = reach[axis.at] - box[axis.at],
						[axis.after] = far(box, axis) - far(reach, axis),
					}
				do
					if pixels > 0 and (worst == nil or pixels / box[axis.len] > worst.share) then
						worst = {
							pixels = pixels,
							share = pixels / box[axis.len],
							side = side,
							clipper = clipper,
							axis = axis,
							scrolls = clipper.reach ~= nil and reach[axis.len] > clipper[axis.len] + 1,
						}
					end
				end
			end
		end
		clipper = clipper.parent
	end
	return worst
end

local function readable(element)
	return element.press or element.ink ~= nil
end

local rules = {}

function rules.cutText(element, say)
	if element.ink == nil or element.w < 4 or element.h < 4 then
		return
	end
	if not element.fits and not element.trims and element.wraps then
		local short = (element.need or 0) - element.h
		if short > 0.35 * lineHeight(element) then
			say(element, 90, `text cut off in its {math.round(element.w)}x{math.round(element.h)} box: {px(short)} too low`)
		end
		return
	end
	local letterCount = #element.text
	if letterCount >= 4 and element.wraps and string.match(element.text, "^[%w']+$") then
		local broken = if element.shrinks
			then element.tw < 0.2 * letterCount * element.th
			else element.th > 1.7 * (element.size or element.th)
		if broken then
			say(element, 80, `breaks in the middle of the word "{element.text}"`)
		end
	end
end

-- Below this height letters are specks; above it they may be small on purpose.
-- Next to nothing is a window that rests scaled down.
function rules.tinyText(element, say, screen)
	if element.ink and element.color then
		local tall = element.size or element.th
		if tall >= 2.5 and tall < 5.5 then
			say(element, 58, `its text is {px(tall)} high, too small to read`, { group = "tiny", at = element.front })
		elseif screen.touch and tall >= 5.5 and tall < PHONE_TEXT - 0.5 then
			say(element, 43, `its text is {px(tall)} high, hard to read on a phone`, { group = "small text", at = element.front })
		elseif not screen.touch and screen.h >= FULL_SCREEN and utf8.len(element.text) ~= 1 and tall >= 5.5 and tall < PC_TEXT * screen.h - 0.5 then
			say(element, 33, `its text is {px(tall)} high, small on a PC's full screen`, { group = "small text", at = element.front })
		end
	end
end

-- What Roblox draws lies on `box` by `least` pixels both ways.
local function underRoblox(element, box, least, say, screen)
	for _, taken in screen.taken or {} do
		local above = taken.order ~= nil and element.layer.order > taken.order
		if not above and shared(box, taken, ACROSS) >= least and shared(box, taken, DOWN) >= least then
			say(element, if least > 6 then 59 else 60, `{if least > 6 then "its corner is " else ""}under {taken.name}`, { group = taken.name, at = element.front })
			return
		end
	end
end

function rules.offScreen(element, say, screen)
	if not readable(element) or element.ink == nil and fills(element, screen, 0.5) then
		return
	end
	local box = if element.press then element else element.ink
	local front = element.front
	local seenArea = sharedArea(front, screen)
	if seenArea == 0 or front ~= element and seenArea < 0.6 * area(front) then
		return
	end
	local clipper = element.parent
	while clipper do
		if clipper.clips then
			local seen = if clipper.reach then clipper.reach else clipper
			if sharedArea(box, clipper) == 0 or clipper.reach and fills(seen, box, 0.98) then
				return
			end
		end
		clipper = clipper.parent
	end
	-- A layer that ends beside the cutouts of a phone draws nothing under them.
	local drawn = element.layer.clip or screen
	for _, axis in AXES do
		for side, pixels in
			{ [axis.before] = drawn[axis.at] - box[axis.at], [axis.after] = far(box, axis) - far(drawn, axis) }
		do
			if pixels >= math.max(4, 0.08 * box[axis.len]) then
				local where = if pixels >= box[axis.len] then `off the screen, past its {side} edge` else `{px(pixels)} off the {side} of the screen`
				say(element, if element.press then 100 else 95, where, { group = `screen {side}`, at = front })
				return
			end
		end
	end
	underRoblox(element, box, 6, say, screen)
end

-- A window that Roblox's own things lie on, though on no text or button of it.
function rules.windowUnderRoblox(element, say, screen)
	local holder = element.parent
	while holder and (not holder.drawn or fills(holder, screen, 0.9)) do
		holder = holder.parent
	end
	if holder == nil and element.solid and area(element) >= WINDOW_SHARE * area(screen) and not spans(element, screen) then
		underRoblox(element, element, 12, say, screen)
	end
end

function rules.clipped(element, say)
	local box = if element.press then element elseif element.ink then element.ink else nil
	local cut = if box then cutBy(element, box) else nil
	if cut and box then
		local slack = if element.press then math.max(2, 0.03 * box[cut.axis.len])
			elseif cut.axis == DOWN then 0.25 * lineHeight(element)
			else 2
		if cut.pixels >= slack and (cut.scrolls or cut.share <= 0.6) then
			local told = if cut.scrolls
				then `{px(cut.pixels)} of it cannot be scrolled to, the canvas of %s ends before it`
				else `{px(cut.pixels)} cut off at the {cut.side} by %s`
			say(element, 85, told, { other = cut.clipper, group = `clip {cut.side}`, at = cut.clipper })
			return
		end
	end
	if (element.stroke or 0) >= 1.5 and element.drawn then
		local thick = element.stroke
		local outline = { x = element.x - thick, y = element.y - thick, w = element.w + 2 * thick, h = element.h + 2 * thick }
		cut = cutBy(element, outline)
		if cut and cut.pixels >= 1.5 and cut.pixels <= thick + 0.5 then
			say(element, 30, `its outline is cut off at the {cut.side} by %s`, { other = cut.clipper, group = "outline", at = cut.clipper })
		end
	end
end

function rules.underScrollBar(element, say)
	local box = if element.press then element else element.ink
	local list = element.parent
	while list and not list.bar do
		list = list.parent
	end
	if box and list and shared(box, list, DOWN) > 0 then
		local over = far(box, ACROSS) - (far(list, ACROSS) - list.bar)
		if over >= 5 and over <= list.bar + 1 then
			say(element, 40, `the scroll bar of %s lies over {px(over)} of it`, { other = list, group = "bar", at = list })
		end
	end
end

function rules.spillingText(element, say)
	local ink = element.ink
	local holder = element
	while holder and not (holder.drawn and holder.w > 0) do
		holder = holder.parent
	end
	if ink == nil or holder == nil or holder.hidden or not contains(holder, middle(ink, ACROSS), middle(ink, DOWN)) then
		return
	elseif holder ~= element and not fills(holder, element, 0.96) then
		return
	end
	local wide = ink.w - holder.w
	local out = math.max(holder.x - ink.x, far(ink, ACROSS) - far(holder, ACROSS))
	if out >= 3 and wide > 0 then
		say(element, 80, if holder == element then `text is {px(wide)} wider than its box` else `text is {px(wide)} wider than %s`, { other = holder })
	elseif out >= 3 then
		say(element, 78, `text sticks {px(out)} out of %s`, { other = holder })
	elseif ink.h - holder.h > 0.3 * lineHeight(element) then
		say(element, 76, `text is {px(ink.h - holder.h)} taller than %s`, { other = holder })
	elseif wide > -5 and #element.text > 2 and holder.w >= 40 and not holder.turned and holder.back >= 0.3 then
		say(element, 32, if holder == element then "its text touches both sides of its box" else "its text touches both sides of %s", { other = holder, group = "tight", at = element.front })
	end
end

function rules.spillingItems(element, say)
	if #element.kids < 2 or not element.kids[1].placed then
		return
	end
	local panel = element
	while panel and not (panel.drawn and panel.w > 0) and not panel.clips do
		panel = panel.parent
	end
	if panel == nil or panel.clips then
		return
	end
	local out, count, worst, side = 0, 0, 0, nil
	for _, kid in element.kids do
		if kid.drawn or kid.press then
			count += 1
			local most = 0
			for _, axis in AXES do
				for where, pixels in
					{ [axis.before] = panel[axis.at] - kid[axis.at], [axis.after] = far(kid, axis) - far(panel, axis) }
				do
					if pixels >= math.max(4, 0.1 * kid[axis.len]) then
						most = math.max(most, pixels)
						if pixels > worst then
							worst, side = pixels, where
						end
					end
				end
			end
			out += if most > 0 then 1 else 0
		end
	end
	if out > 0 then
		local whose = if panel == element then "it" else "%s"
		say(element, 75, `{out} of its {count} items stick up to {px(worst)} out of {whose} at the {side}`, { other = panel })
	end
end

function rules.smallTarget(element, say, screen)
	if not screen.touch or not element.press then
		return
	end
	local short, long = math.min(element.w, element.h), math.max(element.w, element.h)
	local around = element.parent
	while around do
		if around.press then
			return
		end
		around = around.parent
	end
	if short >= 2 and (short < 18 or short * long < 28 * 28) then
		say(element, 50, `{math.round(element.w)}x{math.round(element.h)} px, too small to tap`, { group = "tap", at = element.front })
	-- A wide one is hit well enough when it is a little too low.
	elseif short >= 18 and short < (if long < 2 * FINGER then FINGER else 0.8 * FINGER) - 0.5 then
		say(element, 42, `{math.round(element.w)}x{math.round(element.h)} px, small for a finger: {FINGER} is the least`, { group = "finger", at = element.front })
	end
end

-- A list that goes on past its edge and looks as if it ended there: no item is
-- cut by the edge, and no bar shows. A touch screen shows the bar only while
-- one scrolls.
function rules.hiddenRest(element, say, screen)
	local reach = element.reach
	if reach == nil or element.bar and not screen.touch then
		return
	end
	for _, axis in AXES do
		local rest = far(reach, axis) - far(element, axis)
		-- Who has scrolled knows that it does.
		if rest < 0.1 * element[axis.len] or rest < 16 or reach[axis.at] < element[axis.at] - 1 then
			continue
		end
		local edge, beyond, last = far(element, axis), false, nil
		for _, block in blocks(element) do
			if shared(block, element, if axis == ACROSS then DOWN else ACROSS) <= 0 then
				continue
			elseif block[axis.at] >= edge - 5 then
				beyond = true
			elseif far(block, axis) > edge + 5 then
				return
			else
				last = last or block
			end
		end
		if beyond and last then
			say(element, 41, `goes on for {px(rest)} past its {axis.after} edge and nothing shows it: no item is cut by the edge{if screen.touch then ", and a touch screen hides the scroll bar" else ""}`)
			return
		end
	end
end

-- Whether other things lie on it, as on the picture of a panel or a button,
-- which is drawn to be stretched.
local function carries(element)
	local on = {}
	local function add(other)
		if (other.drawn or other.ink) and not other.hidden then
			local box = other.ink or other
			if fills(element, box, 0.9) then
				table.insert(on, box)
			end
		end
	end
	for _, kid in element.kids do
		add(kid)
	end
	for _, other in if element.parent then element.parent.kids else {} do
		if other.order > element.order then
			add(other)
		end
	end
	return #on > 0 and union(on).w >= 0.55 * element.w
end

function rules.picture(element, say, screen)
	if element.failed then
		say(element, 65, `picture did not load ({element.failed})`, { group = "load" })
	elseif element.stretch and element.ratio and element.art >= 0.35 and element.h > 0 and not fills(element, screen, 0.6) and not carries(element) then
		local off = element.w / element.h / element.ratio
		if off > 1.08 and off < 2.5 then
			say(element, 45, `picture stretched {math.round((off - 1) * 100)}% too wide for its image`, { group = "stretch" })
		elseif off < 0.925 and off > 0.4 then
			say(element, 45, `picture squeezed {math.round((1 - off) * 100)}% too narrow for its image`, { group = "stretch" })
		end
	end
end

function rules.cornerGrowth(element, say)
	local anchor = element.anchor
	if not element.press or anchor == nil or anchor[1] == 0.5 and anchor[2] == 0.5 then
		return
	end
	local rest = element.rest
	local grew = rest ~= nil
		and element.w > rest.w + 1
		and element.h > rest.h + 1
		and element.w < rest.w * 1.3
		and math.abs(element.w / rest.w - element.h / rest.h) < 0.03
		and math.abs(middle(element, ACROSS) - middle(rest, ACROSS)) + math.abs(middle(element, DOWN) - middle(rest, DOWN)) >= 1.5
	if grew or element.scaled and not element.placed then
		say(element, 45, `grows from its corner, not its middle: AnchorPoint is {anchor[1]},{anchor[2]}, not 0.5,0.5`, { group = "anchor" })
	end
end

function rules.shortDim(element, say, screen)
	if element.back < 0.15 or element.back > 0.9 or element.parent and element.parent.drawn then
		return
	end
	if element.w < 0.85 * screen.w or element.h < 0.75 * screen.h then
		return
	end
	for _, axis in AXES do
		local before, after = element[axis.at], screen[axis.len] - far(element, axis)
		local other = if axis == ACROSS then DOWN else ACROSS
		local flush = element[other.at] <= 0.5 and far(element, other) >= screen[other.len] - 0.5
		if flush and math.min(before, after) <= 0.5 and math.max(before, after) >= 2 then
			say(element, 55, `leaves {px(math.max(before, after))} at the {if after > before then axis.after else axis.before} of the screen uncovered`)
		end
	end
end

-- A label, an icon or both in a button, a pill or another small box: off the
-- middle by little enough that the middle was meant.
function rules.offCenter(element, say, screen, inks)
	local small = element.drawn and element.h <= 110 and element.w <= 0.5 * screen.w
	if not (element.press or element.pill or small) or element.turned or element.w < 14 or element.h < 12 then
		return
	end
	local parts = blocks(element)
	local plainRim = false
	for index = #parts, 1, -1 do
		local part = parts[index]
		local child = part.element
		local plain = child ~= element and child.ink == nil and child.art == 0 and not child.press and #child.kids == 0
		if child ~= element and fills(part, element, 0.7) and not plain then
			return
		elseif plain then
			plainRim = plainRim or part.w >= 0.7 * element.w
			table.remove(parts, index)
			if part.w < 0.7 * element.w then
				return
			end
		end
	end
	if #parts == 0 or #parts > 4 or not inOneLine(parts, DOWN) then
		return
	end
	local box = union(parts)
	local only = if #parts == 1 then parts[1].element else nil
	local bare = only ~= nil and only.ink ~= nil and (only == element or not only.drawn)
	-- Where a picture's own drawing sits only the capture shows.
	local art = only ~= nil and not bare and only.art > 0
	local measured = { p = element, box = element, ink = box }
	if bare and only then
		measured.color, measured.text = only.color, only.text
	end
	measured.even = only ~= nil and EVEN_SIGNS[only.text or only.icon] or nil
	for _, axis in AXES do
		local length = element[axis.len]
		local before, after = box[axis.at] - element[axis.at], far(element, axis) - far(box, axis)
		local off = (before - after) / 2
		local meant
		if only == nil then
			meant = axis == DOWN or math.min(before, after) >= 0.12 * length
		elseif bare then
			meant = only[axis.align] == 0.5 or axis == ACROSS and element.pill and box.w >= 0.6 * length
		else
			meant = only.press or art and only.w < 2 * only.h and only.h < 2 * only.w
		end
		meant = meant and math.min(before, after) >= 1 and not (axis == DOWN and plainRim)
		-- The box of a line has room above or below its letters, how much is up
		-- to the font: only the picture shows whether they are off.
		local room = if bare and axis == DOWN then 0.2 * lineHeight(only) else 0
		local least = if axis == ACROSS then math.max(2, 0.015 * length, 0.06 * (before + after)) else math.max(2, 0.05 * length) + room
		local most = math.clamp((if axis == DOWN then 0.2 elseif only then 0.12 else 0.08) * length, math.min(6, 0.25 * length), 16)
		if meant and not art and math.abs(off) >= least and math.abs(off) <= most then
			local what = if only == nil then "its content is" elseif bare then "its text is" else "what is in it sits"
			local side = if axis == ACROSS then (if off < 0 then "left of" else "right of") else (if off < 0 then "above" else "below")
			say(element, 40, `{what} {px(math.abs(off))} {side} the middle`, { group = "center" })
			return
		end
		measured[axis.len] = meant and math.abs(off) <= most
	end
	if measured.w or measured.h then
		table.insert(inks, measured)
	end
end

local function centered(element, axis)
	if element.ink and not element.drawn then
		return if element[axis.align] == 0.5 then middle(element.ink, axis) else nil
	end
	return if element.drawn or element.press then middle(element, axis) else nil
end

local function flush(a, b, axis)
	return math.abs(a[axis.at] - b[axis.at]) <= 1 or math.abs(far(a, axis) - far(b, axis)) <= 1
end

-- One child a few pixels off the line that its neighbors share.
function rules.offLine(parent, say)
	local kids = {}
	for _, kid in parent.kids do
		if not (kid.hidden or kid.turned or kid.placed or fills(kid, parent, 0.8)) and kid.w >= 4 and kid.h >= 4 then
			table.insert(kids, kid)
		end
	end
	if #kids < 2 or #kids > 40 then
		return
	end
	for _, axis in AXES do
		local along = if axis == ACROSS then DOWN else ACROSS
		for _, kid in kids do
			local own = centered(kid, axis)
			if own == nil then
				continue
			end
			local lines, near = {}, flush(kid, parent, axis)
			local function vote(line, text)
				if math.abs(line - own) < if text then math.max(3.5, 0.12 * kid[axis.len]) else 1.5 then
					near = true
				end
				for _, known in lines do
					if math.abs(known.at - line) <= 0.6 then
						known.votes += 1
						return
					end
				end
				table.insert(lines, { at = line, votes = 1 })
			end
			for _, other in kids do
				near = near or other ~= kid and flush(kid, other, axis)
				if other ~= kid and shared(kid, other, along) <= 1 and shared(kid, other, axis) >= 0.6 * math.min(kid[axis.len], other[axis.len]) then
					local line = centered(other, axis)
					if line then
						vote(line, axis == DOWN and (kid.ink == nil) ~= (other.ink == nil))
					end
				end
			end
			if #lines == 0 or near then
				continue
			end
			if parent.drawn or parent.whole then
				vote(middle(parent, axis))
			end
			local best = lines[1]
			for _, line in lines do
				best = if line.votes > best.votes then line else best
			end
			local off = own - best.at
			local least = math.max(2, 0.04 * kid[axis.len])
			local most = math.min(math.clamp(0.022 * parent[axis.len], 4, 14), 0.3 * kid[axis.len])
			if best.votes >= 2 and math.abs(off) >= least and math.abs(off) <= most then
				local direction = if off < 0 then axis.less else axis.more
				local line = if axis == DOWN then "than the rest of its row" else "of the middle line of its column"
				say(kid, 38, `{px(math.abs(off))} {direction} {line}`, { group = "line", at = parent })
			end
		end
	end
	for _, axis in AXES do
		local along = if axis == ACROSS then DOWN else ACROSS
		table.sort(kids, function(a, b)
			return a[along.at] < b[along.at]
		end)
		local start = 1
		for index = 1, #kids do
			local first, item, next = kids[start], kids[index], kids[index + 1]
			if next and (item.press or item.drawn) and alike(item, next) and math.abs(next[axis.at] - first[axis.at]) <= 1.5 then
				continue
			end
			if next and item.press and alike(item, next) and index == start then
				local before, after = kids[index - 1], kids[index + 2]
				local off = next[axis.at] - item[axis.at]
				local gap = next[along.at] - far(item, along)
				local only = not (before and alike(item, before)) and not (after and alike(item, after))
				if only and math.abs(off) >= 2 and math.abs(off) <= math.min(8, 0.15 * item[axis.len]) and gap >= 0 and gap <= math.max(60, item[along.len]) then
					local direction = if off < 0 then axis.less else axis.more
					local line = if axis == DOWN then `{direction} than %s beside it` else `further {direction} than %s above it`
					say(next, 36, `{px(math.abs(off))} {line}`, { other = item })
				end
			end
			if index - start >= 3 then
				local gaps = {}
				for at = start, index - 1 do
					table.insert(gaps, kids[at + 1][along.at] - far(kids[at], along))
				end
				local sorted = table.clone(gaps)
				table.sort(sorted)
				local usual, odd = sorted[(#sorted + 1) // 2], nil
				for at, gap in gaps do
					if math.abs(gap - usual) > 1.5 then
						odd = if odd == nil then at else 0
					end
				end
				local gap = if odd and odd > 0 and usual >= 0 then gaps[odd] else nil
				if gap and math.abs(gap - usual) >= math.max(3, 0.15 * usual) and gap < 1.8 * usual + 4 and gap > 0.3 * usual then
					local others = `the others of its {axis.line} are {px(usual)} apart`
					say(kids[start + odd], 34, `{px(gap)} from %s, {others}`, { other = kids[start + odd - 1] })
				end
			end
			start = index + 1
		end
	end
end

-- A row of two to five equal buttons that leaves a little more room on one side.
function rules.lopsidedRow(panel, say, screen)
	if not panel.drawn or panel.clips and panel.reach or panel.w < 160 or fills(panel, screen, 0.9) then
		return
	end
	local parts = blocks(panel)
	local row = {}
	for _, part in parts do
		if part.element.press then
			table.insert(row, part)
		end
	end
	if #row < 2 or #row > 5 then
		return
	end
	for _, part in parts do
		if part.element.press and not alike(part.element, row[1].element) then
			return
		elseif not part.element.press and shared(part, row[1], DOWN) > 0 and not fills(part.element, row[1], 0.98) then
			return
		end
	end
	if not inOneLine(row, DOWN) then
		return
	end
	local box = union(row)
	local before, after = box.x - panel.x, far(panel, ACROSS) - far(box, ACROSS)
	local off = (before - after) / 2
	-- A margin as wide as the gaps is a row that starts at the edge.
	local margin = math.abs(math.min(before, after) - (box.w - #row * row[1].w) / (#row - 1))
	if math.min(before, after) >= 0 and margin > 2 and math.abs(off) >= math.max(4, 0.015 * panel.w) and math.abs(off) <= 0.08 * panel.w then
		say(panel, 37, `its row of {#row} buttons is {px(math.abs(off))} {if off < 0 then "left" else "right"} of the middle`)
	end
end

local function overlaps(elements, solids, say, screen)
	local buttons, texts = {}, {}
	for _, element in elements do
		if element.hidden or element.turned or area(element) == 0 then
			continue
		end
		if element.press and (element.drawn or element.ink or #blocks(element) > 0) then
			table.insert(buttons, element)
		end
		if element.ink then
			table.insert(texts, element)
		end
	end
	local function meant(a, b)
		return related(a, b) or layered(a, b, screen)
	end
	local function whole(element, box)
		return fills(element.view, box, 0.98)
	end
	for index, a in buttons do
		for other = index + 1, #buttons do
			local b = buttons[other]
			local across, down = shared(a, b, ACROSS), shared(a, b, DOWN)
			if across < 6 or down < 6 or meant(a, b) or not (whole(a, a) and whole(b, b)) then
				continue
			end
			local small, large = a, b
			if area(small) > area(large) then
				small, large = large, small
			end
			local share = across * down / area(small)
			local x, y = middle(small, ACROSS), middle(small, DOWN)
			local corner = math.min(math.abs(x - large.x), math.abs(x - far(large, ACROSS))) <= 0.6 * small.w
				and math.min(math.abs(y - large.y), math.abs(y - far(large, DOWN))) <= 0.6 * small.h
			if share >= 0.08 and share <= 0.85 and not (corner and area(small) < 0.3 * area(large)) then
				say(small, 70, `overlaps %s by {math.round(across)}x{math.round(down)} px`, { other = large })
			end
		end
	end
	local marks = {}
	for _, solid in solids do
		if #solid.kids == 0 and solid.ink == nil and not solid.hidden and not solid.turned and math.max(solid.w, solid.h) <= MARK and math.min(solid.w, solid.h) >= 2 then
			table.insert(marks, solid)
		end
	end
	for index, a in texts do
		local ink = a.ink
		for _, mark in marks do
			if
				mark.order < a.order
				and mark.front ~= a.front
				and sharedArea(ink, mark) >= 0.5 * area(mark)
				and shared(ink, mark, DOWN) >= 2
				and not meant(mark, a)
				and whole(a, ink)
			then
				say(a, 71, "its text lies on %s", { other = mark })
			end
		end
		for other = index + 1, #texts do
			local b = texts[other]
			local across = shared(ink, b.ink, ACROSS)
			local down = shared(ink, b.ink, DOWN)
			local line = math.min(lineHeight(a), lineHeight(b))
			if
				across >= 4
				and down >= 0.45 * line
				and a.text ~= b.text
				and not layered(a, b, screen)
				and whole(a, ink)
				and whole(b, b.ink)
			then
				say(a, 72, `its text and the text of %s run into each other by {px(across)}`, { other = b })
			end
		end
		for _, solid in solids do
			if solid.order > a.order and not solid.hidden and #solid.kids <= 3 and solid.h <= 2.5 * ink.h and not meant(solid, a) then
				local seen = overlap(solid.view, solid)
				local across = shared(ink, seen, ACROSS)
				if across >= 3 and across < 0.9 * ink.w and shared(ink, seen, DOWN) >= 0.5 * lineHeight(a) then
					say(a, 74, `%s covers {px(across)} of its text`, { other = solid })
				end
			end
		end
	end
end

-- A window over the game's own screen that leaves pieces of a button or a text
-- there showing. What lies under a shade is meant to be behind.
local function cutAcross(elements, say, screen)
	local windows, shades = {}, {}
	for _, element in elements do
		if element.back >= 0.25 and fills(element, screen, 0.9) then
			table.insert(shades, element)
		elseif element.front == element and element.solid and not element.hidden and area(element) >= WINDOW_SHARE * area(screen) and not spans(element, screen) then
			table.insert(windows, element)
		end
	end
	for _, window in windows do
		for _, element in elements do
			local box = if element.drawn and (element.press or element.ink) then element else element.ink
			if box == nil or element.front == window or element.order > window.order or element.turned or not fills(element.view, box, 0.98) or fills(element, screen, 0.5) then
				continue
			end
			local share = sharedArea(box, window) / math.max(area(box), 1)
			local left = area(box) * (1 - share)
			if share < 0.12 or share > 0.93 or left < 60 then
				continue
			end
			local shaded = false
			for _, shade in shades do
				shaded = shaded or shade.order > element.order and shade.order < window.order
			end
			if not shaded then
				say(element, 37, `%s covers {math.round(share * 100)}% of it and the rest looks cut off; hide it while the window is open`, { other = window, group = "cut across", at = window })
			end
		end
	end
end

-- A button whose caption lies wholly under a bare box of its own window. A box
-- that covers all around it as well is a page over a page, and one that shows
-- something is a face or a lock of the button.
local function buried(element, solids, say, screen)
	if not (element.press and element.ink) or element.turned then
		return
	end
	for _, solid in solids do
		if
			solid.order > element.order
			and solid.back >= 0.95
			and solid.art == 0
			and solid.ink == nil
			and not solid.press
			and #solid.kids == 0
			and not solid.hidden
			and not related(solid, element)
			and not layered(solid, element, screen)
			and fills(solid, element, 0.99)
			and not (element.parent and fills(solid, element.parent, 0.98))
		then
			say(element, 92, "is completely under %s, nobody can see it", { other = solid })
			return
		end
	end
end

local function sameColor(a, b): boolean
	return a ~= nil and b ~= nil and math.max(math.abs(a[1] - b[1]), math.abs(a[2] - b[2]), math.abs(a[3] - b[3])) <= 8
end

local function brightness(color): number
	local function part(value: number): number
		return (value / 255) ^ 2.2
	end
	return 0.2126 * part(color[1]) + 0.7152 * part(color[2]) + 0.0722 * part(color[3])
end

-- How many times brighter the brighter of two colors is, as WCAG counts it.
local function contrast(a, b): number
	local one, other = brightness(a), brightness(b)
	return (math.max(one, other) + 0.05) / (math.min(one, other) + 0.05)
end

local function isFaint(color, ground): boolean
	return color ~= nil and ground ~= nil and contrast(color, ground) < LEAST_CONTRAST
end

-- A dark card on a dark panel that the mouse makes as dark as the panel.
function rules.gone(element, say, screen)
	local panel = element.parent
	while panel and panel.back < 0.95 do
		panel = panel.parent
	end
	if screen.touch or not element.darkens or element.back < 0.95 or area(element) < 3000 or panel == nil or element.ground == nil or panel.ground == nil then
		return
	end
	local under = { element.ground[1] * UNDER_MOUSE, element.ground[2] * UNDER_MOUSE, element.ground[3] * UNDER_MOUSE }
	if contrast(element.ground, panel.ground) >= 1.08 and contrast(under, panel.ground) < 1.05 then
		say(element, 31, "fades into %s under the mouse: set AutoButtonColor to false", { other = panel, group = "gone", at = element.front })
	end
end

-- Letters in the color, or nearly the brightness, of the one plain box that is
-- drawn behind them, with nothing between the two and nothing on top. What
-- stands behind letters with nothing drawn there only the capture shows.
local function lostText(element, seen, say, inks)
	local ink = element.ink
	if ink == nil or element.hidden or element.turned or element.color == nil or element.outlined or area(ink) == 0 then
		return
	end
	local behind = if element.back > 0.05 then element else nil
	local plain, bare = behind ~= nil and isFaint(element.color, element.ground), behind == nil
	for _, other in if plain or behind then {} else seen do
		plain = plain or other.order < element.order and other.back >= 0.95 and isFaint(element.color, other.ground)
		bare = bare and (other == element or not other.drawn or sharedArea(other, ink) == 0)
	end
	if bare then
		table.insert(inks, { p = element, ink = ink, color = element.color, bare = true })
	end
	if not plain then
		return
	end
	for _, other in seen do
		if other ~= element and other.drawn and sharedArea(other, ink) > 0 then
			if other.order > element.order then
				return
			elseif element.back <= 0.05 and (behind == nil or other.order > behind.order) then
				behind = other
			end
		end
	end
	if behind == nil or behind.back < 0.95 or behind.art > 0 or behind.turned or not isFaint(element.color, behind.ground) or not fills(behind, ink, 0.99) then
		return
	elseif sameColor(element.color, behind.ground) then
		say(element, 88, `text and background are both {table.concat(element.color, ",")}, nobody can read it`)
	else
		say(element, 57, `text {table.concat(element.color, ",")} hardly stands out from its background {table.concat(behind.ground, ",")}`, { group = "faint", at = element.front })
	end
end

-- The faults of these elements, worst first, as { element, weight, text,
-- other, group, at }, and the boxes whose letters or picture a capture can
-- measure.
function BridgeUiFaults.find(elements, screen)
	local faults, inks = {}, {}
	local seen, solids = prepare(elements, screen)
	local function say(element, weight, text, more)
		local fault = more or {}
		fault.element, fault.weight, fault.text, fault.rank = element, weight, text, #faults
		table.insert(faults, fault)
	end
	for _, element in elements do
		if element.unseen then
			rules.offScreen(element, say, screen)
			rules.clipped(element, say)
		elseif element.hidden then
			buried(element, solids, say, screen)
		else
			for _, rule in rules do
				rule(element, say, screen, inks)
			end
			lostText(element, seen, say, inks)
		end
	end
	local tops = {}
	for _, element in elements do
		if element.parent == nil then
			tops[element.layer] = tops[element.layer] or {}
			table.insert(tops[element.layer], element)
		end
	end
	for _, kids in tops do
		rules.offLine({ x = 0, y = 0, w = screen.w, h = screen.h, whole = true, kids = kids }, say)
	end
	overlaps(seen, solids, say, screen)
	cutAcross(seen, say, screen)
	table.sort(faults, function(a, b)
		if a.weight ~= b.weight then
			return a.weight > b.weight
		end
		return a.rank < b.rank
	end)
	return faults, inks
end

-- One fault per element and one line per kind of fault: the same fault in a
-- list of equal cards, or behind the same edge, is told once with its count.
function BridgeUiFaults.lines(faults, pathOf, most)
	local told, kinds, lines = {}, {}, {}
	for _, fault in faults do
		if told[fault.element] then
			continue
		end
		told[fault.element] = true
		local path = pathOf(fault.element)
		local kind = if fault.group and fault.at
			then `{fault.group} {pathOf(fault.at)}`
			else `{fault.group or string.gsub(fault.text, "%d+", "")} {string.match(path, "[^%.]+$")}`
		local line = kinds[kind]
		if line then
			line.more += 1
		elseif #lines < most then
			local text = fault.text
			if fault.other then
				text = string.gsub(text, "%%s", function()
					return pathOf(fault.other)
				end)
			end
			line = { p = path, weight = fault.weight, more = 0, text = text }
			kinds[kind] = line
			table.insert(lines, line)
		end
	end
	for index, line in lines do
		lines[index] = { t = `{line.p}: {line.text}{if line.more > 0 then ` (and {line.more} more like it)` else ""}`, w = line.weight }
	end
	return lines
end

return BridgeUiFaults
