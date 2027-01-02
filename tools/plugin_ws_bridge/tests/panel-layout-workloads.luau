local fs = require("@lune/fs")
local luau = require("@lune/luau")

local source = fs.readFile("tools/plugin_ws_bridge/BridgeUi.module.luau")
local function taken(name, environment)
	local first = assert(string.find(source, `\tlocal function {name}()`, 1, true))
	local last = assert(string.find(source, "\n\tend\n", first, true))
	return luau.load(`{string.sub(source, first, last + 4)}\nreturn {name}`, { environment = environment })()
end
local function constants(environment)
	for name, value in string.gmatch(source, "\nlocal ([%u_]+) = (%d+)") do
		environment[name] = tonumber(value)
	end
	environment.Vector2 = { new = function(x, y) return { X = x, Y = y } end }
	environment.UDim2 = {
		new = function(xs, x, ys, y) return { xs = xs, X = x, ys = ys, Y = y } end,
		fromOffset = function(x, y) return { xs = 0, X = x, ys = 0, Y = y } end,
		fromScale = function(x, y) return { xs = x, X = 0, ys = y, Y = 0 } end,
	}
	return environment
end

-- The panel: everything there is room for, and a single row with its buttons
-- where there is little.
local function panel(width, height, state)
	state = state or {}
	local function text(value) return { Text = value, AbsoluteSize = { X = 0, Y = 14 } } end
	local ui = constants({
		content = { AbsoluteSize = { X = width, Y = height } },
		statusTitle = {},
		statusSubtitle = text(state.subtitle or "Live Sync on"),
		syncLine = text(state.sync or "3 changes"),
		header = {},
		versionLabel = {},
		dot = {},
		actions = {},
		card = {},
		notificationCard = { Visible = state.notice == true, AbsoluteSize = { X = 0, Y = 60 } },
		blank = function(value) return string.match(value, "^%s*$") ~= nil end,
	})
	taken("layout", ui)()
	return ui
end
local function shown(ui)
	local names = {}
	for _, name in { "header", "dot", "statusTitle", "statusSubtitle", "syncLine" } do
		if ui[name].Visible then table.insert(names, name) end
	end
	return table.concat(names, " ")
end
for _, case in {
	{ 320, 300, "header dot statusTitle statusSubtitle syncLine" },
	{ 320, 145, "dot statusTitle statusSubtitle syncLine" },
	{ 320, 90, "dot statusTitle syncLine" },
	{ 320, 50, "dot statusTitle" },
	{ 200, 300, "dot statusTitle syncLine" },
	{ 130, 50, "dot" },
	{ 100, 50, "" },
} do
	local ui = panel(case[1], case[2])
	assert(shown(ui) == case[3], `{case[1]} x {case[2]} shows: {shown(ui)}`)
	local card, title = ui.card, ui.statusTitle
	assert(card.Position.X >= 0 and card.Position.X + card.Size.X <= case[1], "the card fits the window")
	if title.Visible then
		local buttons = card.Size.X + ui.actions.Position.X - (ui.CONTROL_HEIGHT * 2 + 8)
		assert(ui.actions.AnchorPoint.X == 1 and title.Position.X + title.Size.X < buttons, "the title stays off the buttons")
	elseif not ui.dot.Visible then
		assert(ui.actions.AnchorPoint.X == 0.5 and ui.actions.Position.xs == 0.5, "buttons by themselves stand in the middle")
	end
	local scrolls = ui.content.CanvasSize.Y > case[2] + 1
	assert((ui.content.ScrollBarThickness > 0) == scrolls, "a scroll bar where the panel does not fit")
end
assert(shown(panel(320, 300, { subtitle = " ", sync = "" })) == "header dot statusTitle")
local quiet, notified = panel(320, 300), panel(320, 300, { notice = true })
local card = notified.card
assert(notified.notificationCard.Position.Y > card.Position.Y + card.Size.Y, "a notice stands below the status")
assert(notified.content.CanvasSize.Y > quiet.content.CanvasSize.Y + 60)
assert(panel(1, 1).card.Size == nil, "a closed panel is not laid out")

-- A row of the settings: its control goes below its text where the window is
-- narrow, and stays there until there is clearly room again.
local row = { AbsoluteSize = { X = 600 } }
local settings = constants({ row = row, left = {}, inner = {}, controlHost = {}, controlWidth = 120, stacked = nil })
local arrange = taken("applyArrangement", settings)
local limit = settings.STACKED_ROW_WIDTH
for _, step in {
	{ 600, false },
	{ limit, false },
	{ limit - 1, true },
	{ limit + 1, true },
	{ limit + settings.STACKED_ROW_HYSTERESIS, false },
} do
	row.AbsoluteSize.X = step[1]
	arrange()
	assert((settings.controlHost.Parent == settings.left) == step[2], `a settings row {step[1]} wide`)
	assert((settings.left.Size.xs == 1 and settings.left.Size.X == 0) == step[2])
end
-- A new layout changes the row's own size, which tells of a change again.
local frame, arranged = {}, 0
local resized = taken("arrange", {
	arrangeScheduled = false,
	applyArrangement = function() arranged += 1 end,
	task = { defer = function(run) table.insert(frame, run) end },
})
for _ = 1, 2 do
	arranged = 0
	for _ = 1, 3 do resized() end
	assert(arranged == 0 and #frame == 1, "a change of size waits for the end of the frame")
	table.remove(frame)()
	assert(arranged == 1, "and lays the row out once")
end
-- A row that is made in a narrow window has its control below its text from the
-- first frame on.
do
	local function thing() return { GetPropertyChangedSignal = function() return { Connect = function() end } end, AbsoluteSize = { X = limit - 1 } } end
	local first = assert(string.find(source, "local function makeRow(", 1, true))
	local last = assert(string.find(source, "\nend\n", first, true))
	local makeRow = luau.load(`{string.sub(source, first, last + 4)}\nreturn makeRow`, { environment = constants({
		Instance = { new = thing }, makeText = thing, addPadding = function() end, addVerticalList = function() end, table = table,
		Enum = { AutomaticSize = {} }, task = { defer = function() error("nothing has changed yet") end },
	}) })()
	local host = makeRow(thing(), "Port", "Where Renium listens", 1, { text = {}, dimmed = {}, dividers = {} }, true, 120)
	assert(host.Parent.Name == "Left" and host.Position.xs == 0 and host.Parent.Size.X == 0, "below its text")
end
