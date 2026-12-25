local BridgeContent = {}

-- An LZ4 block, the form in which Studio packs the parts of a model.
local function unpacked(block: string): string
	local out, at = {}, 1
	local function length(short: number): number
		local total = short
		local more = if short == 15 then 255 else 0
		while more == 255 do
			more = string.byte(block, at)
			at += 1
			total += more
		end
		return total
	end
	while true do
		local token = string.byte(block, at)
		at += 1
		local last = at + length(token // 16) - 1
		for index = at, last do
			out[#out + 1] = string.sub(block, index, index)
		end
		at = last + 1
		if at > #block then
			return table.concat(out)
		end
		local back = string.unpack("<I2", block, at)
		at += 2
		for _ = 1, length(token % 16) + 4 do
			out[#out + 1] = out[#out + 1 - back]
		end
	end
end

-- The address of the first Content in a `model`, in the parts of its values.
local function sessionAddress(model: string): string
	local at = 33
	while at < #model do
		local packed, size, _, first = string.unpack("<I4I4I4", model, at + 4)
		local last = first + (if packed == 0 then size else packed) - 1
		if string.sub(model, at, at + 3) == "PROP" then
			local part = string.sub(model, first, last)
			local address = string.match(if packed == 0 then part else unpacked(part), "rbxruntime://%w+")
			if address ~= nil then
				return address
			end
		end
		at = last + 1
	end
	error("Studio gave no address for Content that only this session holds")
end

-- What only this session holds, such as the result of
-- AssetService:CreateDataModelContentAsync, has an address that Studio tells
-- and takes in models alone.
function BridgeContent.isOfSession(address: string): boolean
	return string.match(address, "^rbxruntime://") ~= nil
end

function BridgeContent.ofSession(address: string): Content
	local function part(name: string, body: string): string
		return name .. string.pack("<I4I4I4", 0, #body, 0) .. body
	end
	local model = "<roblox!\137\255\r\n\26\n"
		.. string.pack("<I2i4i4I4I4", 0, 1, 1, 0, 0)
		.. part("INST", string.pack("<I4s4BI4>I4", 0, "Decal", 0, 1, 0))
		.. part("PROP", string.pack("<I4s4B>I4<I4s4I4I4", 0, "TextureContent", 0x22, 6, 1, address, 0, 0))
		.. part("PRNT", string.pack("<BI4>I4>I4", 0, 1, 0, 1))
		.. part("END\0", "</roblox>")
	local decal = game:GetService("SerializationService"):DeserializeInstancesAsync(buffer.fromstring(model))[1]
	return (decal :: Decal).TextureContent
end

function BridgeContent.serialize(value: Content): string
	local kind = value.SourceType.Name
	if kind == "Uri" then
		return value.Uri or ""
	elseif kind == "None" then
		return ""
	elseif kind == "Opaque" then
		local decal = Instance.new("Decal")
		decal.TextureContent = value
		return sessionAddress(buffer.tostring(game:GetService("SerializationService"):SerializeInstancesAsync({ decal })))
	end
	error(`Renium cannot serialize Content.{kind} values without losing data`)
end

return BridgeContent
