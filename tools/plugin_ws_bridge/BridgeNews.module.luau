local BridgeNews = {}

local MOST = 200
local MESSAGE_BYTES = 4096
local KEY_BYTES = 1000
local ENGINE_SCRIPT = "[Roblox]["

-- What happens in a Play that no command asked for: errors, and what befalls
-- the player. The bridge gets it on its own, each kind of thing once with how
-- often it came: at once while that is new, and before any answer the rest.
function BridgeNews.create()
	local groups = {}
	local distinct = 0
	local changed = {}
	local waits = false
	local senders = {}
	local looks = {}
	local api = { flush = function() end }

	-- Who sent the chunk whose runner is number `sequence`.
	function api.sent(sequence, by)
		senders[tostring(sequence)] = by
	end

	-- `look` runs before each answer and may add something.
	function api.beforeAnswers(look)
		table.insert(looks, look)
	end

	-- `entry` has a `message` and may get its `where` later.
	function api.add(kind, entry, by)
		local message = entry.message
		local key = if string.sub(message, 1, #ENGINE_SCRIPT) == ENGINE_SCRIPT
			then ENGINE_SCRIPT
			else string.gsub(string.sub(message, 1, KEY_BYTES), "%d%d%d%d%d%d+", "0")
		key = `{kind} {entry.key or key}`
		local group = groups[key]
		if group == nil and distinct >= MOST then
			key = `{kind} more`
			group = groups[key]
			entry = { message = `(over {MOST} different ones)` }
		end
		if group == nil then
			distinct += 1
			group = { id = distinct, kind = kind, entry = entry, count = 0, by = by }
			groups[key] = group
		elseif entry.key then
			group.entry = entry
		end
		group.count += 1
		changed[group] = true
		if not waits and (group.count < 10 or math.log10(group.count) % 1 == 0) then
			waits = true
			-- The stack of an error is logged after it.
			task.delay(0, function()
				waits = false
				api.flush()
			end)
		end
	end

	function api.hand(send: (any) -> boolean)
		for _, look in looks do
			look()
		end
		local news = {}
		for group in changed do
			local entry = group.entry
			local place = `{entry.message}\n{entry.where or ""}`
			table.insert(news, {
				id = group.id,
				kind = group.kind,
				message = string.sub(entry.message, 1, MESSAGE_BYTES),
				where = entry.where,
				count = group.count,
				by = group.by or senders[string.match(place, "__Renium%a+Runner_(%d+)") or ""],
			})
		end
		if #news > 0 and send(news) then
			table.clear(changed)
		end
	end

	return api
end

return BridgeNews
