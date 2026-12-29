-- What a player got of its server in each second since its game began. It is
-- kept from the start, as a join is over before somebody asks for it.
local BridgeReceived = {}

local MOST_SECONDS = 900
local LOOKS = 10

-- A row: the second, KB received, ping in ms, instances, frames, and the longest
-- of these in ms.
function BridgeReceived.watch(stats, players, heartbeat, clock)
	local rows = {}
	local began, second = clock(), 0
	local kilobytes, frames, longest, lookedAt = 0, 0, 0, clock()

	heartbeat:Connect(function(delta: number)
		frames += 1
		longest = math.max(longest, delta)
		local now = clock()
		if now - lookedAt >= 1 / LOOKS then
			-- Both are what arrives in a second, by the last moments.
			kilobytes += (stats.DataReceiveKbps + stats.PhysicsReceiveKbps) * (now - lookedAt)
			lookedAt = now
		end
		if now - began < second + 1 then
			return
		end
		local player = players.LocalPlayer
		table.insert(rows, {
			second, math.round(kilobytes * 10) / 10, if player then math.round(player:GetNetworkPing() * 1000) else 0,
			stats.InstanceCount, frames, math.round(longest * 1000),
		})
		if #rows > MOST_SECONDS then
			table.remove(rows, 1)
		end
		second = math.floor(now - began)
		kilobytes, frames, longest = 0, 0, 0
	end)

	return function()
		return rows, clock() - began
	end
end

return BridgeReceived
