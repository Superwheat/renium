-- Records every frame with Roblox's MicroProfiler into one of its four memory
-- slots. The messages are those of the control protocol of Roblox's LibMP.
local BridgeMicroProfiler = {}

local MAGIC = 0x46423041
local HEADER = 32
local START_SECONDS = 1
local FINISH_SECONDS = 5
-- A frame is in the recording so many frames later. Those that would be cut off
-- are waited for when they took this long together.
local BEHIND = 8
local LONG_MS = 300
-- By default every thread logs into a small buffer of its own, in which a busy
-- one overwrites its frames before they are recorded. Buffers of a size that was
-- asked for go to the threads that need them.
local BUFFERS_MB = 256

function BridgeMicroProfiler.create(getService, clock, wait)
	local serial = 0
	local slot = nil

	local function answered(response, size, command)
		return size > HEADER and buffer.readu32(response, 0) == 0 and buffer.readu32(response, 4) == MAGIC
			and buffer.readu16(response, 8) == command and buffer.readu32(response, 12) == serial
	end

	local function send(command, width, value)
		local service = getService()
		local response = buffer.create(4096)
		serial = (serial + 1) % 4294967296
		local request = buffer.create(HEADER + width)
		buffer.writeu32(request, 4, MAGIC)
		buffer.writeu16(request, 8, command)
		buffer.writeu16(request, 10, 1)
		buffer.writeu32(request, 12, serial)
		buffer.writeu16(request, 16, 0x0401)
		buffer.writeu32(request, 20, 1)
		buffer.writeu32(request, 24, width)
		buffer.writeu32(request, 28, width)
		if width == 4 then
			buffer.writeu32(request, HEADER, value)
		else
			buffer.writeu8(request, HEADER, value)
		end
		local size = service:ProcessCommand(request, 0, buffer.len(request), response, 0, 4096)
		assert(answered(response, size, command), `Studio's MicroProfiler did not understand command {command}; update Renium`)
		return response, size
	end

	local function control(command, width, value)
		local response, size = send(command, width, value)
		assert(size == HEADER + 1 and buffer.readu8(response, HEADER) == 1, `Studio's MicroProfiler refused command {command}`)
	end

	-- How many frames the recording that runs has, and the number of the frame
	-- that runs, or nil.
	local function recording()
		local status = send(10004, 1, 0)
		if buffer.readu32(status, HEADER) == 0 then
			return nil, nil
		end
		return buffer.readu32(status, HEADER + 4), buffer.readu32(status, HEADER + 8)
	end

	local function collect(on)
		pcall(control, 70, 4, if on == 1 then BUFFERS_MB else 0)
		control(10, 1, on)
		control(20, 1, on)
	end

	local function size(candidate)
		local ok, bytes = pcall(function()
			return getService():GetDataSize(candidate)
		end)
		return if ok then bytes else 0
	end

	local api = {}

	function api.frame()
		local _, frame = recording()
		return frame
	end

	function api.release()
		if slot then
			if recording() then
				control(10002, 1, 0)
			end
			pcall(control, 60, 4, slot)
			slot = nil
		end
	end

	function api.start()
		api.release()
		assert(not recording(), "another MicroProfiler recording runs in this Studio process; the server and the clients of a solo Play share one process, and one recording covers them all")
		local free = nil
		for candidate = 1, 4 do
			free = if size(candidate) <= 0 then candidate else free
		end
		assert(free, "all four MicroProfiler slots of this Studio are in use")
		collect(1)
		-- The frame that makes the buffers is longer and is not measured. A profiler
		-- that never ran cannot record before it.
		wait()
		local deadline = clock() + START_SECONDS
		local ok, problem = pcall(control, 10006, 4, free)
		while not ok and clock() < deadline do
			wait()
			ok, problem = pcall(control, 10006, 4, free)
		end
		if not ok then
			collect(0)
			error(problem, 0)
		end
		slot = free
	end

	-- Ends the recording of frames that took `intervals` and says how many bytes
	-- its slot holds.
	function api.stop(intervals)
		local last, cut = recording(), 0
		for index = math.max(#intervals - BEHIND + 1, 1), #intervals do
			cut += intervals[index]
		end
		local deadline = clock() + FINISH_SECONDS
		while last and cut > LONG_MS and (recording() or math.huge) < last + BEHIND and clock() < deadline do
			wait()
		end
		if recording() then
			control(10002, 1, 0)
		end
		deadline = clock() + FINISH_SECONDS
		while size(slot) <= 0 and clock() < deadline do
			wait()
		end
		collect(0)
		local bytes = size(slot)
		assert(bytes > 0, "Studio's MicroProfiler finished without a recording")
		return bytes
	end

	function api.read(offset, length)
		local part = buffer.create(length)
		assert(getService():GetDataInRange(slot, offset, length, part, 0) == length, "Studio's MicroProfiler lost the recording")
		return part
	end

	return api
end

return BridgeMicroProfiler
