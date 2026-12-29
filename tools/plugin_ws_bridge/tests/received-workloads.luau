-- What a player got is told second by second, whatever its frame rate was, and
-- old seconds go first.
local BridgeReceived = require("../BridgeReceived.module")

local now, frame = 100, nil
local stats = { DataReceiveKbps = 0, PhysicsReceiveKbps = 0, InstanceCount = 10 }
local player = {
	GetNetworkPing = function()
		return 0.2
	end,
}
local players = {}
local rows = BridgeReceived.watch(stats, players, {
	Connect = function(_, run)
		frame = run
	end,
}, function()
	return now
end)
local function run(seconds, delta)
	for _ = 1, math.round(seconds / delta) do
		now += delta
		frame(delta)
	end
end

run(1, 1 / 64)
stats.DataReceiveKbps, stats.PhysicsReceiveKbps, players.LocalPlayer = 100, 20, player
run(1, 1 / 64)
run(2, 0.5)
assert(#rows() == 4, "a row for each second")
assert(table.concat(rows()[1], " ") == "0 0 0 10 64 16", table.concat(rows()[1], " "))
local second = rows()[2]
assert(math.abs(second[2] - 120) < 15 and second[3] == 200, "what arrived in that second, and the ping")
assert(rows()[3][5] == 2 and rows()[3][6] == 500 and math.abs(rows()[3][2] - 120) < 15, "a second of long frames")

-- A second in which no frame came is not made up.
run(3, 3)
assert(rows()[5][1] == 4 and rows()[5][6] == 3000, "a frame of three seconds")
assert(select(2, rows()) == 7, "how long ago the first second began")
run(1000, 0.5)
assert(#rows() == 900, "old seconds go")
