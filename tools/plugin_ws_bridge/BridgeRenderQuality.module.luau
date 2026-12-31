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
	local coming = nil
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
		result.play = if lent then lent.level else coming or result.play
		return result
	end

	-- Draws a test at `level`. Studio copies a level that it finds a moment later
	-- to the one its games save and goes on with that, so this one is there only
	-- while a frame is drawn, and Studio's own between two. Where that is
	-- automatic, 0, one that Studio's bar brings back is not it.
	local function lend(service, level)
		if lent then
			lent.level = level
		else
			local loan = { level = level, own = service.QualityLevel }
			loan.before = frames.before:Connect(function()
				local present = service.QualityLevel
				if loan.own.Value ~= 0 and present.Value ~= loan.level then
					loan.own = present
				end
				service.QualityLevel = levelsByValue[loan.level]
			end)
			loan.after = frames.after:Connect(function()
				service.QualityLevel = loan.own
			end)
			lent = loan
		end
		local own = lent.own
		if own.Value == 0 then
			mark.write(true)
		end
		if level == own.Value then
			service.QualityLevel = own
			if level ~= 0 then
				lent.before:Disconnect()
				lent.after:Disconnect()
				lent = nil
			end
		end
	end

	local function ownOf(service)
		return if lent then lent.own else service.QualityLevel
	end

	local function stepOf(level)
		return if level < 3 then 1 elseif level < 6 then 2 else level // 2
	end

	local function isSaved(level)
		return getGameSettings().SavedQualityLevel.Value == stepOf(level)
	end

	-- Studio saves the level as one of ten steps, mostly twice a second. Where a
	-- new one is on the step it saved last, it mostly puts the level before back,
	-- so another step comes first. Edit does not draw at this level.
	local function comeBy(service, other, level)
		coming = level
		service.QualityLevel = levelsByValue[other]
		task.spawn(function()
			local function waits()
				return coming == level and service.QualityLevel.Value == other
			end
			while waits() and not isSaved(other) do
				task.wait()
			end
			if waits() then
				service.QualityLevel = levelsByValue[level]
			end
			if coming == level then
				coming = nil
			end
		end)
	end

	-- A plugin that is `leaving` sees no other step saved.
	local function write(service, name, value, leaving)
		if name == "QualityLevel" then
			if frames then
				lend(service, value)
				return
			end
			coming = nil
			if not leaving and value ~= 0 and value ~= service.QualityLevel.Value and isSaved(value) then
				comeBy(service, if value > 10 then 5 else 15, value)
				return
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
		return not api.isLeft() and (service.EditQualityLevel.Value ~= 0 or ownOf(service).Value ~= 0)
	end

	-- Gives what puts the present levels back after Studio changed them itself.
	function api.noted()
		local service = getSettings()
		local levels = {}
		for _, property in properties do
			local name = property[2]
			levels[name] = if name ~= "QualityLevel" then service[name]
				elseif lent then lent.own
				elseif api.isLeft() then levelsByValue[0]
				else levelsByValue[coming] or service[name]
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

	-- The level of one picture or film of a test.
	function api.whileDrawn(undo, level)
		local service = getSettings()
		local before, own = read(service).play, ownOf(service).Value
		lend(service, level)
		table.insert(undo, function()
			lend(service, before)
		end)
		return { changed = { "play" }, settings = { play = level }, before = { play = own } }
	end

	-- A test that starts draws at the level set right before it.
	function api.arrive()
		local giveUpAt = os.clock() + 3
		while coming and os.clock() < giveUpAt do
			task.wait()
		end
	end
	api.maximum = maximum
	return api
end

return RenderQuality
