local BridgeIdentity = require(script.Parent.BridgeIdentity)
local ScriptEditorService = game:GetService("ScriptEditorService")

local BridgeScriptDocuments = {}

local function findScriptDocument(instance: Instance): any?
	local ok, document = pcall((ScriptEditorService :: any).FindScriptDocument, ScriptEditorService, instance)
	if ok and document ~= nil then
		return document
	end
	return nil
end

local function closeScriptDocument(document: any): (boolean, any)
	if table.find(ScriptEditorService:GetScriptDocuments(), document) == nil then
		return true, nil
	end
	local ok, closed, closeError = pcall(document.CloseAsync, document)
	if not ok then
		return false, closed
	end
	if closed == false then
		return false, closeError or closed
	end
	return true, nil
end

function BridgeScriptDocuments.isOpen(instance: Instance): boolean
	return findScriptDocument(instance) ~= nil
end

function BridgeScriptDocuments.close(instance: Instance)
	local document = findScriptDocument(instance)
	if document then
		closeScriptDocument(document)
	end
end

function BridgeScriptDocuments.readSource(instance: Instance): (boolean, any)
	local okEditor, editorSource = pcall((ScriptEditorService :: any).GetEditorSource, ScriptEditorService, instance)
	if okEditor then
		return true, editorSource
	end
	return pcall(function()
		return (instance :: any).Source
	end)
end

-- The Source property itself, bypassing an open editor document; a tab Studio
-- restores on reopen can show text older than the property for a moment.
function BridgeScriptDocuments.readPropertySource(instance: Instance): (boolean, any)
	return pcall(function()
		return (instance :: any).Source
	end)
end

function BridgeScriptDocuments.normalizedSource(source: string): string
	if string.find(source, "\r", 1, true) == nil then
		return source
	end
	return (string.gsub(string.gsub(source, "\r\n", "\n"), "\r", "\n"))
end

-- Whether the script holds this text now. Its open tab can show another one:
-- Studio does not always bring a source a script was given into an open tab.
local function readsAs(instance: Instance, source: string): boolean
	local ok, current = BridgeScriptDocuments.readSource(instance)
	return ok and BridgeScriptDocuments.normalizedSource(current) == BridgeScriptDocuments.normalizedSource(source)
end

local function documentLineEndCharacter(document: any, line: number): number
	local okLine, lineText = pcall(document.GetLine, document, line)
	if okLine and type(lineText) == "string" then
		return #lineText + 1
	end
	return 1
end

local function clampDocumentPosition(document: any, line: any, character: any): (number, number)
	local okCount, lineCount = pcall(document.GetLineCount, document)
	if not okCount or type(lineCount) ~= "number" or lineCount < 1 then
		return 1, 1
	end
	local clampedLine = math.clamp(math.floor(tonumber(line) or 1), 1, lineCount)
	local lineEnd = documentLineEndCharacter(document, clampedLine)
	local clampedCharacter = math.clamp(math.floor(tonumber(character) or 1), 1, lineEnd)
	return clampedLine, clampedCharacter
end

local function getDocumentSelection(document: any): { number }?
	local okSelection, cursorLine, cursorCharacter, anchorLine, anchorCharacter = pcall(document.GetSelection, document)
	if not okSelection or type(cursorLine) ~= "number" or type(cursorCharacter) ~= "number" then
		return nil
	end
	local resolvedAnchorLine = if type(anchorLine) == "number" then anchorLine else cursorLine
	local resolvedAnchorCharacter = if type(anchorCharacter) == "number" then anchorCharacter else cursorCharacter
	return { cursorLine, cursorCharacter, resolvedAnchorLine, resolvedAnchorCharacter }
end

local function restoreDocumentSelection(document: any, selection: { number }?)
	if selection == nil then
		return
	end
	local cursorLine, cursorCharacter = clampDocumentPosition(document, selection[1], selection[2])
	local anchorLine, anchorCharacter = clampDocumentPosition(document, selection[3], selection[4])
	local okRequest, success =
		pcall(document.RequestSetSelectionAsync, document, cursorLine, cursorCharacter, anchorLine, anchorCharacter)
	if okRequest and success ~= false then
		return
	end
	pcall(document.ForceSetSelectionAsync, document, cursorLine, cursorCharacter, anchorLine, anchorCharacter)
end

local function setOpenDocumentSource(document: any, source: string, ctx: { [string]: any }?, beforeWrite: (() -> ())?): (boolean, any)
	local okText, currentText = pcall(document.GetText, document)
	if okText and currentText == source then
		return true, nil
	end

	local okLineCount, lineCount = pcall(document.GetLineCount, document)
	if not okLineCount or type(lineCount) ~= "number" or lineCount < 1 then
		return false, "open script document did not report a valid line count"
	end

	local selection = getDocumentSelection(document)
	local endCharacter = documentLineEndCharacter(document, lineCount)
	if ctx and ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	if beforeWrite then
		beforeWrite()
	end
	local okEdit, success, editErr = pcall(document.EditTextAsync, document, source, 1, 1, lineCount, endCharacter)
	if not okEdit then
		return false, success
	end
	if success == false then
		return false, editErr or "EditTextAsync failed"
	end
	if ctx and ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	restoreDocumentSelection(document, selection)
	return true, nil
end

function BridgeScriptDocuments.setSource(
	instance: Instance,
	source: string,
	ctx: { [string]: any }?,
	beforeWrite: (() -> ())?
): (boolean, any)
	if ctx and ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	local document = findScriptDocument(instance)
	local token = if instance:IsDescendantOf(game) and ctx ~= nil
		then ctx.expectPropertyEvent(instance, "Source", source)
		else nil
	-- An open tab is edited as a whole. UpdateSourceAsync replaces only as much
	-- of its text as the script has, so the end of a longer one would stay. An
	-- edit that gives the tab the text it shows does not reach the script.
	if document ~= nil then
		local documentOk = setOpenDocumentSource(document, source, ctx, beforeWrite)
		if documentOk and readsAs(instance, source) then
			return true, nil
		end
	elseif
		pcall(function()
			local scriptEditorService = ScriptEditorService :: any
			scriptEditorService:UpdateSourceAsync(instance, function()
				if ctx and ctx.assertSessionOwnership then
					ctx.assertSessionOwnership()
				end
				if beforeWrite then
					beforeWrite()
				end
				return source
			end)
		end)
	then
		return true, nil
	end
	local ok, err = pcall(function()
		if ctx and ctx.assertSessionOwnership then
			ctx.assertSessionOwnership()
		end
		if beforeWrite then
			beforeWrite()
		end
		local writableInstance = instance :: any
		writableInstance.Source = source
	end)
	if ok then
		return true, nil
	end
	if token ~= nil and ctx ~= nil then
		ctx.cancelExpectedEvent(token)
	end
	return false, err
end

local function readInstanceDebugId(instance: Instance): string?
	local ok, debugId = pcall(instance.GetDebugId, instance, 32)
	return if ok and type(debugId) == "string" and debugId ~= "" then debugId else nil
end

function BridgeScriptDocuments.capture(serviceNames: { string }, includedKeys: { [string]: boolean }?): { any }
	local includedServices = {}
	for _, serviceName in ipairs(serviceNames) do
		includedServices[serviceName] = true
	end
	local entries = {}
	for _, document in ipairs(ScriptEditorService:GetScriptDocuments()) do
		if not document:IsCommandBar() then
			local scriptInstance = document:GetScript()
			local pathSegments, pathOrdinals = BridgeIdentity.getRefPathParts(scriptInstance)
			local key = if pathSegments ~= nil then BridgeIdentity.pathCacheKey(pathSegments, pathOrdinals) else nil
			if
				pathSegments ~= nil
				and includedServices[pathSegments[1]]
				and (includedKeys == nil or includedKeys[key])
			then
				local source = document:GetText()
				local okStored, storedSource = pcall(function()
					return (scriptInstance :: any).Source
				end)
				entries[#entries + 1] = {
					document = document,
					instance = scriptInstance,
					pathSegments = pathSegments,
					pathOrdinals = pathOrdinals,
					key = key,
					debugId = readInstanceDebugId(scriptInstance),
					source = source,
					dirty = not okStored or storedSource ~= source,
					selection = getDocumentSelection(document),
				}
			end
		end
	end
	return entries
end

-- The open buffers that hold other text than their script.
function BridgeScriptDocuments.unsaved(): { [Instance]: string }
	local unsaved = {}
	for _, document in ipairs(ScriptEditorService:GetScriptDocuments()) do
		if not document:IsCommandBar() then
			local instance, source = document:GetScript(), document:GetText()
			local readable, stored = BridgeScriptDocuments.readPropertySource(instance)
			if not readable or stored ~= source then
				unsaved[instance] = source
			end
		end
	end
	return unsaved
end

local function resolveEntryTarget(entry, replacements, resolveStagedPath)
	local target = entry.instance
	local seen = {}
	while replacements ~= nil and replacements[target] ~= nil and not seen[target] do
		seen[target] = true
		target = replacements[target]
	end
	if BridgeIdentity.liveInstance(target) == nil then
		target = nil
	end
	if target == nil and resolveStagedPath ~= nil then
		target = resolveStagedPath(entry.pathSegments, entry.pathOrdinals)
	end
	if target == nil and entry.debugId ~= nil then
		local pathTarget = BridgeIdentity.resolvePathSegments(entry.pathSegments, nil, entry.pathOrdinals)
		if pathTarget ~= nil and readInstanceDebugId(pathTarget) == entry.debugId then
			target = pathTarget
		end
	end
	return target
end

local function sourceState(entry, target, changedSourceInstances, changedSourceKeys, allSourcesChanged)
	local changed = allSourcesChanged or (changedSourceKeys ~= nil and changedSourceKeys[entry.key])
	if changedSourceInstances ~= nil then
		changed = changed or changedSourceInstances[entry.instance] or changedSourceInstances[target]
	end
	if changed then
		return true, entry.source, entry.selection
	end
	local okCurrentSource, currentSource = pcall(entry.document.GetText, entry.document)
	if okCurrentSource then
		return false, currentSource, getDocumentSelection(entry.document)
	end
	return false, entry.source, entry.selection
end

local function openScriptDocument(target)
	local document = findScriptDocument(target)
	if document ~= nil then
		return document
	end
	local okOpen, opened, openError = pcall(ScriptEditorService.OpenScriptDocumentAsync, ScriptEditorService, target)
	if not okOpen or opened == false then
		error(`Could not open replacement script document {target:GetFullName()}: {openError or opened}`)
	end
	document = findScriptDocument(target)
	if document == nil then
		error("Replacement script document did not open for " .. target:GetFullName())
	end
	return document
end

local function closeDocument(document, errorLabel)
	local closed, closeError = closeScriptDocument(document)
	if not closed then
		error(`{errorLabel}: {closeError}`)
	end
end

function BridgeScriptDocuments.apply(
	entries: { any },
	changedSourceInstances: { [Instance]: boolean }?,
	changedSourceKeys: { [string]: boolean }?,
	replacements: { [Instance]: Instance }?,
	resolveStagedPath: (({ string }, { number }?) -> Instance?)?,
	allSourcesChanged: boolean?,
	ctx: { [string]: any }?
)
	for _, entry in ipairs(entries) do
		if ctx and ctx.assertSessionOwnership then
			ctx.assertSessionOwnership()
		end
		local target = resolveEntryTarget(entry, replacements, resolveStagedPath)
		local removed = BridgeIdentity.liveInstance(entry.instance) == nil
		if (target == nil or not target:IsA("LuaSourceContainer")) and (allSourcesChanged or removed) then
			-- The transaction removed the script this document showed; the
			-- document closes with it instead of failing the commit.
			closeDocument(entry.document, "Could not close removed script document")
			continue
		end
		if target == nil or not target:IsA("LuaSourceContainer") then
			error("Could not restore open script document " .. table.concat(entry.pathSegments, "."))
		end
		local sourceChanged, source, selection =
			sourceState(entry, target, changedSourceInstances, changedSourceKeys, allSourcesChanged)
		local targetDocument = openScriptDocument(target)
		if ctx and ctx.assertSessionOwnership then
			ctx.assertSessionOwnership()
		end
		if not sourceChanged and targetDocument ~= entry.document then
			local okWrite, writeError = setOpenDocumentSource(targetDocument, source, ctx)
			if not okWrite then
				error(`Could not restore open script document {target:GetFullName()}: {writeError}`)
			end
		end
		restoreDocumentSelection(targetDocument, selection)
		if ctx and ctx.assertSessionOwnership then
			ctx.assertSessionOwnership()
		end
		if entry.document ~= targetDocument then
			closeDocument(entry.document, "Could not close replaced script document")
		end
	end
end

return BridgeScriptDocuments
