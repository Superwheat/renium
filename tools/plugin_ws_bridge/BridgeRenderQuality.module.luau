local RenderQuality = {}

local properties = {
	{ "edit", "EditQualityLevel" },
	{ "play", "QualityLevel" },
}

-- RenderSettings are Studio-wide and persist when the Edit window closes, so
-- every override is remembered for restore and undone when the plugin unloads.
-- `frames` has what fires before and after the player of a test draws one, and
-- `mark` keeps for Edit that a test had a level lent.
function RenderQuality.create(getSettings, getGameSettings, qualityLevels, frames, mark)
	local baseline = {}
	local written = {}
	local lent = nil
	local api = {}
	local levelsByValue = {}
	local maximum = 0
	for _, item in qualityLevels do
		levelsByValue[item.Value] = item
		maximum = math.max(maximum, item.Value)
	end

	local function read(service)
		local result = {}
		for _, property in properties do
			result[property[1]] = service[property[2]].Value
		end
		local gameOk, game = pcall(function()
			return getGameSettings().SavedQualityLevel.Value
		end)
		if gameOk and type(game) == "number" then
			result.game = game
		end
		if lent then
			result.play = lent.level
		end
		return result
	end

	-- Draws the game at `level` though Studio's own level is automatic, 0. Studio
	-- copies a level that it finds a moment later to the one its games save and
	-- goes on with that, so this one is there only while a frame is drawn, and
	-- every frame after it is drawn at 0.
	local function lend(service, level)
		mark.write(true)
		if lent then
			lent.level = level
		else
			local own = { level = level }
			own.before = frames.before:Connect(function()
				service.QualityLevel = levelsByValue[own.level]
			end)
			own.after = frames.after:Connect(function()
				service.QualityLevel = levelsByValue[0]
			end)
			lent = own
		end
		if level == 0 then
			service.QualityLevel = levelsByValue[0]
		end
	end

	local function stepOf(level)
		return if level < 3 then 1 elseif level < 6 then 2 else level // 2
	end

	local function isSaved(level)
		return getGameSettings().SavedQualityLevel.Value == stepOf(level)
	end

	local function setSaved(service, level)
		service.QualityLevel = levelsByValue[level]
		local giveUpAt = os.clock() + 2
		while not isSaved(level) and os.clock() < giveUpAt do
			task.wait()
		end
	end

	-- Studio saves the level as one of ten steps, twice a second. Where a new one
	-- is on the step it saved last, it mostly puts the level before back, so
	-- another step comes first, unless the plugin is `leaving`.
	local function write(service, name, value, leaving)
		if name == "QualityLevel" then
			local present = service.QualityLevel.Value
			if lent or frames and present == 0 then
				lend(service, value)
				return
			elseif not leaving and value ~= 0 and value ~= present and isSaved(value) then
				setSaved(service, if value > 10 then 5 else 15)
				setSaved(service, value)
			end
		end
		service[name] = levelsByValue[value]
		assert(service[name].Value == value, `Studio did not apply {name}`)
	end

	function api.restore(leaving)
		if next(baseline) == nil then
			return
		end
		local service = getSettings()
		for _, property in properties do
			local key, name = property[1], property[2]
			if baseline[key] ~= nil then
				if read(service)[key] == written[key] then
					write(service, name, baseline[key], leaving)
				end
				baseline[key], written[key] = nil, nil
			end
		end
	end

	function api.handle(params)
		local action = params.action or "show"
		assert(action == "show" or action == "set" or action == "restore", "Unknown render quality action")
		local requested = params.values or {}
		assert(type(requested) == "table", "Render quality values must be an object")
		local count = 0
		for key, value in requested do
			local known = false
			for _, property in properties do
				if property[1] == key then
					known = true
					break
				end
			end
			assert(known, `Unknown render quality setting {key}`)
			assert(
				type(value) == "number" and value % 1 == 0 and levelsByValue[value] ~= nil,
				`{key} must be a whole number between 0 (automatic) and {maximum}`
			)
			count += 1
		end
		assert(if action == "set" then count > 0 else count == 0, "Only set accepts values; set needs at least one value")
		local service = getSettings()
		local before = read(service)
		if action == "restore" then
			local guard = params.guard
			if guard then
				local restored, skipped = {}, {}
				for _, property in properties do
					local key, name = property[1], property[2]
					if table.find(guard.changed, key) then
						if (guard.elsewhere or written[key] == before[key]) and before[key] == guard.settings[key] then
							write(service, name, guard.before[key])
							written[key] = guard.before[key]
							if written[key] == baseline[key] then
								baseline[key], written[key] = nil, nil
							end
							table.insert(restored, key)
						else
							table.insert(skipped, key)
						end
					end
				end
				return { ok = true, settings = read(service), restored = restored, skipped = skipped }
			end
			api.restore()
			return { ok = true, settings = read(service), before = before, restored = true, maximum = maximum }
		end
		local changed = {}
		local ok, failure = pcall(function()
			for _, property in properties do
				local key, name = property[1], property[2]
				local value = requested[key]
				if value ~= nil and before[key] ~= value then
					changed[#changed + 1] = property
					write(service, name, value)
				end
			end
		end)
		if not ok then
			local restored, restoreError = pcall(function()
				for _, property in changed do
					write(service, property[2], before[property[1]])
				end
			end)
			error(if restored then tostring(failure) else `{failure}; rollback failed: {restoreError}`, 0)
		end
		local current = read(service)
		local changedNames = {}
		for _, property in changed do
			local key = property[1]
			if baseline[key] == nil then
				baseline[key] = before[key]
			end
			written[key] = current[key]
			changedNames[#changedNames + 1] = key
		end
		return { ok = true, settings = current, before = before, changed = changedNames, maximum = maximum }
	end

	-- Studio can bring back a level of its own as it opens its bar of devices,
	-- levels and network. Has that end with the bar where the level is automatic,
	-- and until then draws a test as before.
	function api.expect()
		local service = getSettings()
		local levels = read(service)
		if levels.play ~= 0 or (levels.game or 0) ~= 0 then
			return
		elseif frames then
			lend(service, 0)
		else
			mark.write(true)
		end
	end

	-- Whether Studio kept a level that a test only had lent or that its bar brought
	-- back. Its games save that one, and only the end of a simulated device makes
	-- it automatic again.
	function api.isLeft()
		if not mark.read() then
			return false
		end
		local levels = read(getSettings())
		if levels.play == 0 and (levels.game or 0) == 0 then
			mark.write(nil)
			return false
		end
		return true
	end

	function api.forgetLeft()
		mark.write(nil)
	end

	function api.isManual()
		local service = getSettings()
		return not api.isLeft()
			and (service.EditQualityLevel.Value ~= 0 or not lent and service.QualityLevel.Value ~= 0)
	end

	-- Gives what puts the present levels back after Studio changed them itself.
	function api.noted()
		local service = getSettings()
		local levels = {}
		for _, property in properties do
			local name = property[2]
			levels[name] = if name == "QualityLevel" and (lent or api.isLeft()) then levelsByValue[0] else service[name]
		end
		return function()
			for name, level in levels do
				if service[name] ~= level then
					service[name] = level
				end
			end
		end
	end

	-- Gives back what `guard` raised for a view in a size of its own, once before
	-- Studio's simulator ends, which keeps for good a level it finds raised, and
	-- once after, since that puts back what it noted itself.
	function api.putBack(guard)
		guard.elsewhere = true
		if guard.given then
			guard.settings = read(getSettings())
		end
		guard.given = #api.handle({ action = "restore", guard = guard }).restored > 0
	end

	-- The level of one picture or film where Studio's own is automatic.
	function api.whileDrawn(undo, level)
		local service = getSettings()
		lend(service, level)
		table.insert(undo, function()
			lend(service, 0)
		end)
		return { changed = { "play" }, settings = { play = level }, before = { play = 0 } }
	end
	api.maximum = maximum
	return api
end

return RenderQuality
