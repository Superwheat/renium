-- What is too long for one message comes in pieces: the rows of a review and
-- the changes of a transaction. Runs the shipped handlers on a clock of its own.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local now, delayed = 0, {}
local clock = { clock = function() return now end }
local task = { delay = function(seconds, callback) table.insert(delayed, { at = now + seconds, callback = callback }) end }
local function pass(seconds)
	local to = now + seconds
	while true do
		local first = nil
		for index, entry in delayed do
			if entry.at <= to and (first == nil or entry.at < delayed[first].at) then first = index end
		end
		if first == nil then break end
		local entry = table.remove(delayed, first)
		now = entry.at
		entry.callback()
	end
	now = to
end
local function fails(expected, callback, ...)
	local ok, problem = pcall(callback, ...)
	assert(not ok and string.find(tostring(problem), expected, 1, true), `expected "{expected}", got {ok} {problem}`)
end

do
	local config = { bridgeMethodHandlers = {}, getBridgeSettings = function() return "settings" end }
	local asked = nil
	luau.load(slice("\tConfig.editorReviewUploads = {}", "\tfunction Config.getPlayerIdentity(")
		.. slice("\tConfig.bridgeMethodHandlers.beginEditorPushReview = ", "\tConfig.bridgeMethodHandlers.getEditorPushReviewDecision = "), { environment = {
		Config = config, os = clock, task = task, editorSync = { decodeReviewValue = "decode" }, ValueEqualityModule = {},
		ParallelModule = { newWorkBudget = function() end },
		ui = { requestEditorPushReview = function(params, settings)
			assert(settings == "settings")
			asked = params
			return { required = true }
		end, requestProtectedWriteReview = function(params, helpers)
			asked = params
			return { required = helpers.decodeValue == "decode" }
		end },
	} })()
	local handlers = config.bridgeMethodHandlers
	assert(handlers.requestProtectedWriteReview({ rows = { "a" } }).required and asked.rows[1] == "a", "what needs Studio to restart")
	local begin, append, finish, cancel = handlers.beginEditorPushReview, handlers.appendEditorPushReview,
		handlers.finishEditorPushReview, handlers.cancelEditorPushReview
	local function open(id, changed)
		local params = { uploadId = id, totalChunks = 2, changeCount = 7, changesThreshold = 3, rowCount = 3, report = true, unlisted = { count = 4 } }
		for name, value in changed or {} do params[name] = value end
		return begin(params)
	end
	open("a")
	-- The pieces come in any order, and again where an answer was lost.
	append({ uploadId = "a", index = 2, rows = { "third" } })
	append({ uploadId = "a", index = 2, rows = { "third" } })
	fails("incomplete", finish, { uploadId = "a" })
	open("a")
	append({ uploadId = "a", index = 2, rows = { "third" } })
	append({ uploadId = "a", index = 1, rows = { "first", "second" } })
	assert(finish({ uploadId = "a" }).required and table.concat(asked.rows, " ") == "first second third", "the rows in their order")
	assert(asked.changeCount == 7 and asked.changesThreshold == 3 and asked.report == true and asked.unlisted.count == 4, "with what belongs to them")
	fails("incomplete", finish, { uploadId = "a" })

	for field, values in { uploadId = { "" }, totalChunks = { 0, 1.5, 4097 }, rowCount = { 0, 1.5 }, changeCount = { -1, 1.5 }, changesThreshold = { -1, 1.5 } } do
		for _, value in values do fails("Invalid editor review", open, "b", { [field] = value }) end
	end
	open("b")
	for _, piece in { { index = 0, rows = {} }, { index = 3, rows = {} }, { index = 1.5, rows = {} }, { index = 1 } } do
		piece.uploadId = "b"
		fails("Invalid editor review upload chunk", append, piece)
	end
	fails("exceeds its declared row count", append, { uploadId = "b", index = 1, rows = { 1, 2, 3, 4 } })
	fails("was not found", append, { uploadId = "c", index = 1, rows = {} })
	assert(cancel({ uploadId = "b" }).found and not cancel({ uploadId = "b" }).found)
	fails("was not found", append, { uploadId = "b", index = 1, rows = {} })

	-- Uploads that nobody goes on with make room after two minutes.
	for _, id in { "1", "2", "3", "4" } do open(id) end
	fails("Too many", open, "5")
	pass(100)
	append({ uploadId = "1", index = 1, rows = { "first" } })
	pass(25)
	local left = 0
	for id in config.editorReviewUploads do
		assert(id == "1", `{id} is left`)
		left += 1
	end
	assert(left == 1, "the one that went on is left")
	open("5")
	pass(200)
	assert(next(config.editorReviewUploads) == nil and #delayed == 0, "and ends as well")
	-- One watch for each upload, however many pieces it has, and its own: that
	-- of an upload which ended does not end a later one of its name.
	open("6")
	for index = 1, 2 do append({ uploadId = "6", index = index, rows = if index == 1 then { 1, 2 } else { 3 } }) end
	assert(#delayed == 1, "one watch for an upload")
	finish({ uploadId = "6" })
	pass(1)
	open("6")
	local first, second = delayed[1], delayed[2]
	now += 200
	first.callback()
	assert(config.editorReviewUploads["6"], "the watch of an earlier upload ended this one")
	second.callback()
	assert(config.editorReviewUploads["6"] == nil, "nobody went on with it")
	table.clear(delayed)
end

do
	local config, begun, expected = { bridgeMethodHandlers = {} }, nil, nil
	luau.load(slice("\tConfig.editorTransactionUploads = ", "\tConfig.bridgeMethodHandlers.beginEditorTransaction = "), { environment = {
		Config = config, ValueEqualityModule = { exactValuesEqual = function(a, b) return a == b end },
		TransactionUploadModule = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeTransactionUpload.module.luau"), { environment = { os = clock, task = task } })(),
		editorSync = { beginTransaction = function(params)
			begun = params
			return { ok = true }
		end },
		beginEditorTransactionExpectation = function(id) expected = id end,
	} })()
	local handlers, uploads = config.bridgeMethodHandlers, {}
	for name, handler in { begin = handlers.beginEditorTransactionUpload, append = handlers.appendEditorTransactionUpload,
		finish = handlers.finishEditorTransactionUpload, cancel = handlers.cancelEditorTransactionUpload } do
		uploads[name] = function(params, lease) return handler(params, nil, lease) end
	end
	local function open(id) return uploads.begin({ transactionId = id, totalChunks = 2, rowCount = 2 }, "lease") end
	local rows = { { kind = "source", change = {} } }
	open("whole")
	for index = 1, 2 do uploads.append({ transactionId = "whole", index = index, rows = { { kind = "source", change = { source = index } } } }, "lease") end
	fails("", uploads.finish, { transactionId = "whole" }, "another lease")
	assert(uploads.finish({ transactionId = "whole" }, "lease").ok and expected == "whole")
	assert(#begun.sourceChanges == 2 and begun.sourceChanges[2].source == 2, "the transaction begins with all of them")
	for _, id in { "1", "2", "3", "4" } do open(id) end
	fails("Too many", open, "5")
	pass(100)
	uploads.append({ transactionId = "1", index = 1, rows = rows }, "lease")
	pass(25)
	assert(not uploads.cancel({ transactionId = "2" }, "lease").found, "a transaction nobody goes on with is gone")
	assert(uploads.append({ transactionId = "1", index = 2, rows = rows }, "lease").ok)
	pass(200)
	assert(#delayed == 0 and config.editorTransactionUploads.cancelLease("lease") == 0, "and the other one too once nothing comes")
	open("half")
	config.editorTransactionUploads.cleanup()
	assert(not uploads.cancel({ transactionId = "half" }, "lease").found, "nothing of it outlasts the connection")
end
print("Uploads: put together in their order, refused where broken and gone once nobody goes on")
