local RenderQuality = {}

local properties = {
	{ "edit", "EditQualityLevel" },
	{ "play", "QualityLevel" },
}

-- RenderSettings are Studio-wide and persist when the Edit window closes, so
-- every override is remembered for restore and undone when the plugin unloads.
-- `frames` has what fires before and after the player of a test draws one, and
-- `mark` keeps the own level of a test that has another lent, true for an
-- automatic one, where both the test and Edit see it.
function RenderQuality.create(getSettings, getGameSettings, qualityLevels, frames, mark)
	local baseline = {}
	local written = {}
	-- The levels from before those that Edit was given while a test ran.
	local beforeTest = {}
	local lent = nil
	local coming, unsaved = nil, nil
	-- Whether the end of a simulated device was to make the level automatic.
	local ended = false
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
		if lent and not lent.ended then
			result.play = lent.level or lent.own.Value
		elseif coming then
			result.play = coming
		elseif type(mark.read()) == "number" then
			result.play = mark.read()
		end
		return result
	end

	local function stepOf(level)
		return if level < 3 then 1 elseif level < 6 then 2 else level // 2
	end

	local function markOwn(value)
		mark.write(value == 0 or value)
	end

	-- Draws a test at `level`, or at Studio's own without one. Studio copies a
	-- level that it finds a moment later to the one its games save and goes on
	-- with that, so this one is there only while a frame is drawn, and Studio's
	-- own between two. What Studio puts in its place is on the step of either;
	-- over an automatic one, 0, its bar can bring back any.
	local function lend(service, level)
		if not lent then
			local loan = { own = service.QualityLevel }
			lent = loan
			frames.before:Connect(function()
				local kept = mark.read()
				-- Without the mark Edit has taken over.
				loan.ended = not kept and loan.own.Value ~= 0
				if loan.ended then
					return
				end
				local own = if type(kept) == "number" then kept else 0
				local found = service.QualityLevel.Value
				local step = stepOf(found)
				if own ~= 0 and step ~= stepOf(own) and step ~= stepOf(loan.level or own) then
					own = found
					markOwn(own)
				end
				loan.own = levelsByValue[own]
				service.QualityLevel = levelsByValue[loan.level] or loan.own
			end)
			frames.after:Connect(function()
				if not loan.ended then
					service.QualityLevel = loan.own
				end
			end)
			markOwn(loan.own.Value)
		elseif not mark.read() and (not lent.ended or level and level ~= lent.own.Value) then
			if lent.ended then
				lent.own = service.QualityLevel
			end
			markOwn(lent.own.Value)
		end
		lent.level = if level ~= lent.own.Value then level else nil
		if not lent.level then
			service.QualityLevel = lent.own
		end
	end

	local function ownOf(service)
		return if lent then lent.own else service.QualityLevel
	end

	local function isSaved(level)
		return getGameSettings().SavedQualityLevel.Value == stepOf(level)
	end

	-- Studio saves the level as one of ten steps, mostly twice a second. Where a
	-- new one is on the step it saved last, it mostly puts the level before back,
	-- so another step comes first. Edit does not draw at this level. The client of
	-- a test that has just ended can still write over it, and one that starts takes
	-- what Studio saved, so it has come only once that is saved too.
	local function comeBy(service, level)
		local other = if level > 10 then 5 else 15
		coming = level
		task.spawn(function()
			while coming == level and isSaved(level) do
				service.QualityLevel = levelsByValue[other]
				task.wait()
			end
			if coming ~= level then
				return
			end
			service.QualityLevel = levelsByValue[level]
			coming, unsaved = nil, level
			while unsaved == level and service.QualityLevel.Value == level and not isSaved(level) do
				task.wait()
			end
			if unsaved == level then
				unsaved = nil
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
			coming, ended = nil, false
			if mark.read() and mark.inTest() then
				markOwn(value)
			else
				-- From automatic Studio goes back to the one it saved.
				mark.write(if value == 0 and (read(service).game or 0) ~= 0 then true else nil)
				if not leaving and value ~= 0 and value ~= service.QualityLevel.Value then
					comeBy(service, value)
					return
				end
			end
		end
		service[name] = levelsByValue[value]
		assert(service[name].Value == value, `Studio did not apply {name}`)
	end

	function api.restore(leaving)
		local service = getSettings()
		if leaving and coming then
			write(service, "QualityLevel", coming, leaving)
		end
		for _, property in properties do
			local key, name = property[1], property[2]
			if baseline[key] ~= nil then
				-- From automatic Studio may have gone back by itself.
				local own = key == "play" and written[key] == 0 and api.isLeft()
				if own or read(service)[key] == written[key] then
					write(service, name, if lent and key == "play" then lent.own.Value else baseline[key], leaving)
				end
				baseline[key], written[key] = nil, nil
			end
		end
	end

	-- Whether Studio goes on with a level that it saved, where Edit is to have
	-- automatic graphics. Without its bar of devices nothing ends that one.
	local function isToEnd()
		if frames or mark.inTest() then
			return nil
		end
		ended = ended and read(getSettings()).play ~= 0
		return if ended or api.isLeft() then true else nil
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
		api.comeBack()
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
			return { ok = true, settings = read(service), before = before, restored = true, maximum = maximum, left = isToEnd() }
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
			if not frames and beforeTest[key] == nil and mark.inTest() then
				beforeTest[key] = before[key]
			end
			changedNames[#changedNames + 1] = key
		end
		return { ok = true, settings = current, before = before, changed = changedNames, maximum = maximum, left = action == "set" and isToEnd() or nil }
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
		if mark.read() ~= true then
			return false
		end
		local levels = read(getSettings())
		if levels.play == 0 and (levels.game or 0) == 0 then
			if not lent then
				mark.write(nil)
			end
			return false
		end
		return true
	end

	function api.forgetLeft()
		mark.write(nil)
		ended = true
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
				else levelsByValue[read(service).play]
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
		local before, own = lent and lent.level, ownOf(service).Value
		lend(service, level)
		table.insert(undo, function()
			lend(service, before)
		end)
		return { changed = { "play" }, settings = { play = level }, before = { play = own } }
	end

	-- A level that was set while a test ran ends with it, whoever set it. Studio
	-- may also have seen one that a player had lent as a frame was drawn, and
	-- would put it in the place of its own.
	function api.comeBack()
		if frames or mark.inTest() then
			return
		end
		local service, own = getSettings(), mark.read()
		local play, edit = beforeTest.play, beforeTest.edit
		table.clear(beforeTest)
		for key, level in { play = play, edit = edit } do
			if written[key] ~= nil then
				written[key] = level
				if baseline[key] == level then
					baseline[key], written[key] = nil, nil
				end
			end
		end
		if edit then
			service.EditQualityLevel = levelsByValue[edit]
		end
		if play == nil and type(own) == "number" then
			play = own
		end
		if play == 0 then
			mark.write(true)
			service.QualityLevel = levelsByValue[0]
		elseif play then
			mark.write(nil)
			comeBy(service, play)
		end
	end

	-- What Renium set for good and nobody has put back, for `rbx status`.
	function api.told(): string?
		local levels = read(getSettings())
		for _, key in { "play", "edit" } do
			local level, before = levels[key], baseline[key]
			if before ~= nil and written[key] == level and not mark.inTest() then
				return `{if key == "play" then "Play" else "Edit"} draws at level {level} of {maximum} since \`rbx gfx\` set it, {if before == 0
					then "automatic" else tostring(before)} before: \`rbx gfx restore\` puts it back`
			end
		end
		if levels.play ~= 0 and isToEnd() then
			return `Play draws at level {levels.play} of {maximum}, which Studio saved during a test, and not automatically as before: \`rbx gfx auto\` ends that in a Studio with a window`
		end
		return nil
	end

	-- A test that starts draws at the level set right before it.
	function api.arrive()
		api.comeBack()
		local giveUpAt = os.clock() + 3
		while (coming or unsaved) and os.clock() < giveUpAt do
			task.wait()
		end
	end
	api.maximum = maximum
	return api
end

return RenderQuality
