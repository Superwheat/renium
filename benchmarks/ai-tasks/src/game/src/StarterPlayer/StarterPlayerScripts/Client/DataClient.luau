local ReplicatedStorage = game:GetService("ReplicatedStorage")

local Remotes = ReplicatedStorage.Remotes

local DataClient = {}

local current = nil
local listeners = {}

function DataClient.observe(callback)
	table.insert(listeners, callback)
	if current then
		callback(current)
	end
end

local function update(data)
	current = data
	for _, callback in listeners do
		task.spawn(callback, data)
	end
end

Remotes.DataChanged.OnClientEvent:Connect(update)
task.spawn(function()
	local data = Remotes.GetData:InvokeServer()
	if data and not current then
		update(data)
	end
end)

return DataClient
