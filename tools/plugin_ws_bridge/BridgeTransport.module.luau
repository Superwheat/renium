local HttpService = game:GetService("HttpService")

local BridgeTransport = {}
local MAX_RESPONSE_BYTES = 16 * 1024 * 1024
local MAX_RAW_CHUNK_BYTES = 8 * 1024 * 1024

local RAW_CHUNK_METHODS = {
	getEditorBinaryOverlayChunk = true,
	readEditorBinaryExport = true,
	readEditorBinaryExportBatch = true,
	getEditorTransactionState = true,
	getSourceRangeBatchCompactChunk = true,
	readPicture = true,
	packModel = true,
}

function BridgeTransport.sendEnvelope(client, envelope)
	local ok, encoded = pcall(HttpService.JSONEncode, HttpService, envelope)
	if not ok then
		return false, "Failed to encode bridge response"
	end
	if #encoded > MAX_RESPONSE_BYTES then
		return false, "Bridge response exceeds safe size limit"
	end
	local sent, sendErr = pcall(client.Send, client, encoded)
	return sent, sendErr
end

local function isRawChunkResult(method, result)
	return RAW_CHUNK_METHODS[method]
		and type(result) == "table"
		and type(result.chunk) == "string"
		and type(result.nextStart) == "number"
		and type(result.total) == "number"
end

local function sendRawChunkResponse(client, id, result, serverMs)
	if result.nativeProfile ~= nil then
		local metadata = table.clone(result)
		metadata.chunk = nil
		metadata.id = id
		metadata.pluginServerMs = serverMs
		local ok, header = pcall(HttpService.JSONEncode, HttpService, metadata)
		if not ok then return false, "Failed to encode bridge timing header" end
		if #result.chunk > MAX_RAW_CHUNK_BYTES or #header > 1024 * 1024 then
			return false, "Bridge profiled chunk exceeds safe size limit"
		end
		return pcall(client.Send, client, `RBS5 {header}\n{result.chunk}`)
	end
	local startValue = math.max(1, tonumber(result.start) or 1)
	local nextStartValue = math.max(startValue, tonumber(result.nextStart) or startValue)
	local totalValue = math.max(0, tonumber(result.total) or 0)
	local encodeMs = math.max(0, tonumber(result.pluginEncodeMs) or 0)
	local serializationComplete = if result.serializationComplete == true then 1 else 0
	local payloadHash = if type(result.payloadHash) == "string" then result.payloadHash else nil
	local compression = if type(result.compression) == "string" then result.compression else nil
	local header
	if compression ~= nil then
		header = ("RBS4 %s %d %d %d %.3f %.3f %d %d %s %s %d"):format(
			tostring(id),
			startValue,
			nextStartValue,
			totalValue,
			serverMs,
			encodeMs,
			serializationComplete,
			if result.payloadCacheHit == true then 1 else 0,
			payloadHash or "-",
			compression,
			math.max(0, tonumber(result.uncompressedBytes) or 0)
		)
	elseif payloadHash ~= nil then
		header = ("RBS3 %s %d %d %d %.3f %.3f %d %d %s"):format(
			tostring(id),
			startValue,
			nextStartValue,
			totalValue,
			serverMs,
			encodeMs,
			serializationComplete,
			if result.payloadCacheHit == true then 1 else 0,
			payloadHash
		)
	else
		header = ("RBS2 %s %d %d %d %.3f %.3f %d"):format(
			tostring(id),
			startValue,
			nextStartValue,
			totalValue,
			serverMs,
			encodeMs,
			serializationComplete
		)
	end
	local payload = type(result.chunk) == "string" and result.chunk or ""
	if #payload > MAX_RAW_CHUNK_BYTES then
		return false,
			("Bridge chunk exceeds safe size limit (%d bytes; maximum is %d)"):format(#payload, MAX_RAW_CHUNK_BYTES)
	end
	local sent, sendErr = pcall(client.Send, client, header .. "\n" .. payload)
	return sent, sendErr
end

function BridgeTransport.sendSuccessResponse(channelId, client, id, method, result, serverMs)
	if isRawChunkResult(method, result) then
		return sendRawChunkResponse(client, id, result, serverMs)
	end
	return BridgeTransport.sendEnvelope(client, {
		id = id,
		ok = true,
		result = result,
		channel = channelId,
		timings = {
			serverMs = serverMs,
		},
	})
end

return BridgeTransport
