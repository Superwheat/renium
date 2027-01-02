local fs = require("@lune/fs")
local luau = require("@lune/luau")

-- A push review of a model whose children share one name (a rig's welds)
-- lists that model's children once for the whole review. It used to list them
-- twice per row, which kept Studio busy for half a minute on 850 welds.
local scans = 0
local function node(name, className)
	local children = {}
	return {
		Name = name,
		ClassName = className,
		children = children,
		GetChildren = function()
			scans += 1
			return children
		end,
	}
end
local workspace = node("Workspace", "Workspace")
local rig = node("Rig", "Model")
workspace.children[1] = rig
local WELDS = 900
for index = 1, WELDS do
	local weld = node("ManualWeld", "ManualWeld")
	weld.index = index
	rig.children[index] = weld
end

local ReviewModel = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeReviewModel.module.luau"), {
	environment = {
		game = {
			GetService = function(_, name)
				return if name == "Workspace" then workspace else {}
			end,
		},
		typeof = function(value)
			return if type(value) == "table" and value.GetChildren then "Instance"
				elseif type(value) == "table" and value.EnumType then "EnumItem"
				else typeof(value)
		end,
	},
})()

local function groups(entry)
	local rows = {}
	for index = 1, WELDS do
		rows[index] = {
			service = "Workspace",
			pathSegments = { "Workspace", "Rig", "ManualWeld" },
			pathOrdinals = { 1, 1, index },
			className = "ManualWeld",
			entries = { { kind = "instanceAdd" }, entry },
		}
	end
	return rows
end

local pauses = 0
local indexSeen = nil
local helpers = {
	resolveInstance = function(_, childIndex)
		indexSeen = childIndex
		return nil
	end,
	decodeValue = function(raw, _, _, _, instance)
		if type(raw) == "table" then
			return instance ~= nil, raw.name
		end
		return true, raw
	end,
	readProperty = function(instance, name, ofDefault)
		return true, if name == "Finish" then "Smooth" elseif ofDefault then 1 else instance.index
	end,
	valuesEqual = function(left, right)
		return left == right
	end,
	yieldForBudget = function()
		pauses += 1
	end,
}

-- Every weld is in Studio with the value the files hold: nothing to review.
local started = os.clock()
local same = ReviewModel.buildTree({}, groups(nil), helpers)
local elapsed = os.clock() - started
assert(same.effectiveCount == 0, `expected no effective change, got {same.effectiveCount}`)
assert(scans <= 2, `the rig's children were listed {scans} times`)
assert(pauses == WELDS, `expected a pause check per row, got {pauses}`)
assert(type(indexSeen) == "table" and indexSeen[rig] ~= nil, "the resolver did not get the review's child index")
assert(elapsed < 2, `building the review took {elapsed} s`)

local finish = { kind = "property", name = "Finish", value = { _type = "EnumItem", name = "Smooth" } }
assert(ReviewModel.buildTree({}, groups(finish), helpers).effectiveCount == 0, "a value of an enum was not compared")
local reset = ReviewModel.buildTree({}, groups({ kind = "property", name = "Order", reset = true }), helpers)
assert(reset.effectiveCount == WELDS - 1, "a value that is the default already was listed as reset")

-- One changed value per weld: each row keeps its own live instance and shows
-- its ordinal, since the name is shared.
scans = 0
local changed = ReviewModel.buildTree({}, groups({ kind = "property", name = "Order", value = -1 }), helpers)
assert(changed.effectiveCount == WELDS, `expected {WELDS} changes, got {changed.effectiveCount}`)
assert(changed.instanceCount == WELDS, `expected {WELDS} instances, got {changed.instanceCount}`)
assert(scans <= 2, `the rig's children were listed {scans} times`)
local rigNode = changed.roots[1].children[1]
assert(rigNode.name == "Rig" and #rigNode.children == WELDS, "the rig lost rows")
for _, weld in ipairs(rigNode.children) do
	assert(weld.instance == rig.children[weld.ordinal], `row {weld.ordinal} shows another weld`)
	assert(weld.displayName == `ManualWeld[{weld.ordinal}]`, `row {weld.ordinal} is shown as {weld.displayName}`)
	assert(weld.props[1].oldText ~= nil, "the live value was not read")
end

-- A single child keeps its plain name, and a weld the place lacks is an addition.
local lone = ReviewModel.buildTree({}, {
	{
		service = "Workspace",
		pathSegments = { "Workspace", "Rig" },
		pathOrdinals = { 1, 1 },
		className = "Model",
		entries = { { kind = "property", name = "Order", value = -1 } },
	},
	{
		service = "Workspace",
		pathSegments = { "Workspace", "Rig", "ManualWeld" },
		pathOrdinals = { 1, 1, WELDS + 1 },
		className = "ManualWeld",
		entries = { { kind = "instanceAdd" } },
	},
}, helpers)
local loneRig = lone.roots[1].children[1]
assert(loneRig.displayName == "Rig", loneRig.displayName)
assert(loneRig.children[1].status == "added", "a weld Studio lacks was not shown as added")
assert(loneRig.children[1].displayName == `ManualWeld[{WELDS + 1}]`, loneRig.children[1].displayName)

-- The change list a held push answers with: what differs, and of a whole new or
-- removed instance how much is in it.
local lines, more = ReviewModel.lines(changed.roots, 2)
assert(table.concat(lines, "\n") == "Workspace.Rig.ManualWeld[1]: Order 1 -> -1\nWorkspace.Rig.ManualWeld[2]: Order 2 -> -1", table.concat(lines, "\n"))
assert(more == WELDS - 2, `{more} lines are left out`)
local function group(className, segments, entries)
	return { service = "Workspace", pathSegments = { "Workspace", table.unpack(segments) }, pathOrdinals = {}, className = className, entries = entries }
end
function rig.GetDescendants()
	return rig.children
end
local added = { { kind = "instanceAdd" } }
lines = ReviewModel.lines(ReviewModel.buildTree({}, {
	group("Model", { "Car" }, added),
	group("Part", { "Car", "Door" }, added),
	group("Part", { "Car", "Hood" }, { { kind = "instanceAdd" }, { kind = "property", name = "Anchored", value = true } }),
	group("Model", { "Rig" }, { { kind = "instanceRemove" } }),
	group("Workspace", {}, { { kind = "property", name = "Gravity", value = 50 }, { kind = "source" } }),
}, helpers).roots, 9)
assert(
	table.concat(lines, "\n") == `Workspace: Source; Gravity Not set -> 50\n+ Workspace.Car Model with 2 inside\n- Workspace.Rig Model with {WELDS} inside`,
	table.concat(lines, "\n")
)

-- Of the colors of the ground's materials it names those that differ, and of a service no parent.
local grass, sand = { EnumType = "Material", Name = "Grass" }, { EnumType = "Material", Name = "Sand" }
local colors = table.clone(helpers)
colors.resolveInstance = function()
	return workspace
end
colors.readProperty = function()
	return true, { [grass] = "green", [sand] = "yellow" }
end
colors.decodeValue = function()
	return true, { [grass] = "blue", [sand] = "yellow" }
end
lines = ReviewModel.lines(ReviewModel.buildTree({}, { group("Workspace", {}, { { kind = "property", name = "MaterialColors", value = {} } }) }, colors).roots, 9)
assert(lines[1] == "Workspace: MaterialColors Grass green -> Grass blue", lines[1])

-- Tags are read as a list, from the files and from Studio alike.
local tagged = table.clone(helpers)
tagged.resolveInstance = colors.resolveInstance
for _, row in {
	{ { "Door", "Lit" }, {}, " Door, Lit -> None" },
	{ {}, { "Door", "Lit" }, " None -> Door, Lit" },
	{ nil, { "Door" }, " = Door" },
} do
	tagged.readProperty = function()
		return row[1] ~= nil, row[1]
	end
	for _, decodes in { true, false } do
		tagged.decodeValue = function(value)
			return decodes, value
		end
		lines = ReviewModel.lines(ReviewModel.buildTree({}, { group("Workspace", {}, { { kind = "property", name = "Tags", value = row[2] } }) }, tagged).roots, 9)
		assert(lines[1] == `Workspace: Tags{row[3]}`, lines[1])
	end
end

-- One in its place under another class is changed.
lines = ReviewModel.lines(ReviewModel.buildTree({}, { group("Snap", { "Rig", "ManualWeld" }, added) }, helpers).roots, 9)
assert(table.concat(lines, "\n") == "Workspace.Rig.ManualWeld[1]: ClassName ManualWeld -> Snap", table.concat(lines, "\n"))

-- A renamed instance is found where it stands.
local uiSource = fs.readFile("tools/plugin_ws_bridge/BridgeUi.module.luau")
local first = assert(string.find(uiSource, "\tfunction ui.requestEditorPushReview(", 1, true))
local last = assert(string.find(uiSource, "\n\tfunction ui.requestProtectedWriteReview(", first, true))
local ui = {}
luau.load(string.sub(uiSource, first, last), {
	environment = { ui = ui, bridgeInfo = {}, MOST_REVIEW_LINES = 30, BridgeReviewModel = ReviewModel, buildReviewTree = ReviewModel.buildTree },
})()
local byOldPath = table.clone(helpers)
byOldPath.resolveInstance = function(change)
	return change.previousPathSegments and rig.children[change.previousPathOrdinals[3]]
end
local renamed = {}
for index = 1, 6 do
	renamed[index] = group("ManualWeld", { "Rig", "Joint" }, added)
	renamed[index].pathOrdinals = { 1, 1, index }
	renamed[index].previousPathSegments = { "Workspace", "Rig", "ManualWeld" }
	renamed[index].previousPathOrdinals = { 1, 1, index }
	rig.children[index].Parent = rig
end
local held = ui.requestEditorPushReview({ changeCount = 6, rows = renamed, report = true }, {}, byOldPath)
assert(held.lines[6] == "Workspace.Rig.Joint[6]: Name ManualWeld -> Joint", table.concat(held.lines, "\n"))

-- One that goes and another at its path are two, and what goes into the new one is none of the old one's.
local new, inNew = group("Model", { "Rig", "ManualWeld" }, added), group("Decal", { "Rig", "ManualWeld", "Mark" }, added)
new.recreate, inNew.recreate = true, true
local gone = group("ManualWeld", { "Rig", "ManualWeld" }, { { kind = "instanceRemove" } })
rig.children[1].GetDescendants = function()
	return {}
end
for _, order in { { gone, new, inNew }, { new, inNew, gone } } do
	held = ui.requestEditorPushReview({ changeCount = 3, changesThreshold = 1, rows = order, report = true }, {}, helpers)
	assert(
		table.concat(held.lines, "\n") == "- Workspace.Rig.ManualWeld[1] ManualWeld\n+ Workspace.Rig.ManualWeld[1] Model with 1 inside",
		table.concat(held.lines, "\n")
	)
end

-- What comes in a new one is told by its number, and only what waits for approval is counted.
local map, code = group("Folder", { "Map" }, added), group("Folder", { "Code" }, added)
map.inside, map.counted, code.inside, code.counted = 9, 7, 4, 0
for threshold, expected in { [0] = "15|15|+ Workspace.Code Folder with 4 inside\n+ Workspace.Map Folder with 9 inside", [6] = "7|7|+ Workspace.Map Folder with 9 inside" } do
	held = ui.requestEditorPushReview({ changeCount = 15, changesThreshold = threshold, rows = { map, code }, report = true }, {}, helpers)
	local told = `{held.effectiveCount}|{held.instanceCount}|{table.concat(held.lines, "\n")}`
	assert(told == expected, told)
end
assert(not ui.requestEditorPushReview({ changeCount = 15, changesThreshold = 7, rows = { map, code }, report = true }, {}, helpers).required)
local unlisted = { rows = 3, changes = 9, counted = 5, scriptRows = 2, scriptChanges = 4 }
for threshold, expected in { [0] = "28|28|5", [6] = "12|12|3" } do
	held = ui.requestEditorPushReview(
		{ changeCount = 28, changesThreshold = threshold, rows = { map, code }, unlisted = unlisted, report = true },
		{},
		helpers
	)
	local told = `{held.effectiveCount}|{held.instanceCount}|{held.moreLines}`
	assert(told == expected, told)
end

-- Names stand by their letters and then by the number they end with.
local names = { "Q", "P1x", "P10", "p2", "P1", "a" }
local mixed = {}
for index, name in names do
	mixed[index] = group("Part", { name }, added)
	mixed[index].recreate = true
end
held = ui.requestEditorPushReview({ changeCount = 6, changesThreshold = 0, rows = mixed, report = true }, {}, helpers)
assert(
	table.concat(held.lines, " ") == "+ Workspace.a Part + Workspace.P1 Part + Workspace.p2 Part + Workspace.P10 Part + Workspace.P1x Part + Workspace.Q Part",
	table.concat(held.lines, " ")
)

-- A value that comes in a patch and in the row of its instance is one change; an attribute of its name is another.
local gravity = { kind = "property", name = "Gravity", value = 100 }
local whole = group("Workspace", {}, { gravity, { kind = "attribute", name = "Gravity", value = 5 } })
local patch = group("Workspace", {}, { gravity, { kind = "property", name = "Tags", value = "+A" }, { kind = "property", name = "Tags", value = "-B" } })
held = ui.requestEditorPushReview({ changeCount = 5, changesThreshold = 0, rows = { whole, patch }, report = true }, {}, helpers)
assert(held.effectiveCount == 4, `{held.effectiveCount} {table.concat(held.lines, "\n")}`)
assert(select(2, string.gsub(table.concat(held.lines), "Gravity", "")) == 2, table.concat(held.lines, "\n"))

-- Where an instance goes and where it was are told by their paths, also a place that Studio does not have yet.
rig.Parent = workspace
local moved = table.clone(helpers)
moved.resolveInstance = function()
	return rig.children[3]
end
moved.readProperty = function()
	return true, rig.children[4]
end
local away = group("ManualWeld", { "Map", "ManualWeld" }, { { kind = "property", name = "Partner", value = "x" } })
away.pathOrdinals = { 1, 2, 1 }
for row, expected in {
	[away] = "Workspace.Map[2].ManualWeld: Parent Workspace.Rig -> Workspace.Map[2]; Partner Workspace.Rig.ManualWeld[4] -> x",
	[group("ManualWeld", { "ManualWeld" }, added)] = "Workspace.ManualWeld: Parent Workspace.Rig -> Workspace",
} do
	lines = ReviewModel.lines(ReviewModel.buildTree({}, { row }, moved).roots, 9)
	assert(lines[1] == expected, lines[1])
end

-- A value that cannot be read without its instance is told as it was sent.
local sent = {
	Font = { { family = "rbxasset://fonts/families/Oswald.json", weight = "Enum.FontWeight.Bold", style = "Enum.FontStyle.Italic" }, "Oswald, Bold, Italic" },
	Plain = { { Family = "" }, "Default, Regular, Normal" },
	Color = { { _type = "Color3", r = 1, g = 0.5, b = 0 }, "255, 128, 0" },
	Size = { { _type = "Vector3", x = 1, y = 2.5 }, "1, 2.5, 0" },
	Offset = { { _type = "Vector2", x = 3 }, "3, 0" },
	Shape = { { _type = "EnumItem", name = "Enum.PartType.Ball" }, "Ball" },
	Reach = { { _type = "Float", value = "inf" }, "inf" },
	Range = { { _type = "NumberRange" }, "NumberRange" },
	Tags = { { "Lava", "Kills" }, "Lava, Kills" },
	NoTags = { {}, "None" },
	Other = { { { 1 } }, "Structured value" },
	Locked = { true, "true" },
	Title = { "a\0b", "Binary data (3 bytes)" },
}
local unread, entries = table.clone(helpers), {}
unread.decodeValue = function()
	return false
end
for name, value in sent do
	table.insert(entries, { kind = "property", name = name, value = value[1] })
end
local props = ReviewModel.buildTree({}, { group("Part", { "New" }, entries) }, unread).roots[1].children[1].props
assert(#props == #entries)
for _, prop in props do
	assert(prop.newText == sent[prop.name][2], `{prop.name} is shown as {prop.newText}`)
	if prop.name == "Font" then
		assert(prop.components[1].newText == "Oswald" and prop.components[2].newText == "Bold" and prop.components[3].newText == "Italic")
	end
end

print("review tree workloads passed")

-- New and edited scripts and the folders around them need no approval; what else a row holds does.
local function row(className, ...)
	return { className = className, entries = { ... } }
end
local add, source = { kind = "instanceAdd", allowDeletes = false }, { kind = "source", deleted = false }
local property = { kind = "property", name = "Enabled", value = false }
for _, own in { row("ModuleScript", add, source, property), row("Script", source), row("Folder", add) } do
	assert(ReviewModel.isScriptWork(own), `{own.className} waits for approval`)
end
for _, other in
	{
		row("Script", property),
		row("Script", { kind = "source", deleted = true }),
		row("ModuleScript", { kind = "instanceRemove", allowDeletes = false }),
		row("Folder", add, property),
		row("Part", add),
	}
do
	assert(not ReviewModel.isScriptWork(other), `a {other.className} row went by without approval`)
end
