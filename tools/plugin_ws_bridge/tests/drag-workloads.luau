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

print("Drags: agents wait until the mouse is let go")
