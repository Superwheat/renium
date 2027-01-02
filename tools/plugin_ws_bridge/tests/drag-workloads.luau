-- What an agent changes waits while somebody drags with the mouse in Studio.
local now, held, heldUntil = 0, false, math.huge
local waits = 0
local function wait()
	waits += 1
	now += 1 / 60
	held = held and now < heldUntil
end
local BridgeRun = require("./bridge-run")(nil, {
	game = {
		GetService = function()
			return { IsMouseButtonPressed = function(_, button) return held and button == 1 end }
		end,
	},
	Enum = { UserInputType = { MouseButton1 = 1 } },
	os = { clock = function() return now end },
	task = { wait = wait },
})

BridgeRun.awaitDrag()
assert(waits == 0, "without a drag nothing waits")

held, heldUntil = true, now + 2
BridgeRun.awaitDrag()
assert(not held and now > 2 and now < 2.1, `a drag of 2 s: went on at {now}`)
assert(waits == 121 or waits == 122, `and a frame more, in which its step ends: {waits}`)

-- Studio did not hear that the button was let go: one wait, not one each time.
held, heldUntil, now, waits = true, math.huge, 0, 0
BridgeRun.awaitDrag()
assert(now > 7 and now < 9, `{now}`)
waits = 0
BridgeRun.awaitDrag()
assert(waits == 0, "a button that stays is no drag")
held = false
BridgeRun.awaitDrag()
held, heldUntil = true, now + 1
BridgeRun.awaitDrag()
assert(waits > 50 and not held, "the next drag is one again")

-- What Renium changes for a moment and takes back: a helper as the native one,
-- which finds the byte that stays 1 beside one that counts.
local place = { changed = 0, count = 0 }
local before, known, kept = nil, false, 0
local told = {}
local history = {
	FinishRecording = function(_, token)
		table.insert(told, token)
		if token == "__ReniumMark:take" then
			before = table.clone(place)
		elseif token == "__ReniumMark:find" then
			assert(before.changed == 0 and place.changed == 1 and place.count == before.count + 2, "nothing fits")
			place.changed = 0
		elseif token == "__ReniumMark:prove" then
			assert(place.changed == 1)
			place.changed, known = 0, true
		elseif token == "__ReniumMark:keep" then
			assert(known, "unknown")
			kept = place.changed
		elseif token == "__ReniumMark:back" then
			place.changed = kept
		end
	end,
}
local function change()
	place.changed, place.count = 1, place.count + 1
end
local services = { ChangeHistoryService = history }
local Quiet = require("./bridge-run")(nil, {
	game = { GetService = function(_, name) return services[name] end },
	Enum = { FinishRecordingOperation = { Cancel = 0, Commit = 1 } },
	Instance = {
		new = function()
			return setmetatable({}, { __newindex = change })
		end,
	},
})
change()
Quiet.withoutTrace(change)
assert(place.changed == 1 and not known, "a changed place tells nothing and stays changed")
place.changed = 0
assert(Quiet.withoutTrace(function()
	change()
	return "given"
end) == "given")
assert(known and place.changed == 0, "a saved place stays saved")
told = {}
assert(not pcall(Quiet.withoutTrace, function()
	change()
	error("broken", 0)
end))
assert(place.changed == 0, "also where the change breaks off")
assert(table.concat(told, " ") == "__ReniumMark:keep __ReniumPause __ReniumResume __ReniumMark:back", table.concat(told, " "))
change()
Quiet.withoutTrace(change)
assert(place.changed == 1, "what somebody changed stays to be saved")
Quiet.withoutUndo(change)
history.FinishRecording = function()
	error("No recording in progress", 0)
end
place.changed = 0
Quiet.withoutTrace(change)
assert(place.changed == 1, "without the helper the change is made all the same")

print("Drags: agents wait until the mouse is let go")
