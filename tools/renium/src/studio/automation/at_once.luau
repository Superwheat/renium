function(run, times, ...)
	local answers, left = {}, times
	for index = 1, times do
		task.spawn(function(...)
			answers[index] = table.pack(pcall(run, ...))
			left -= 1
		end, ...)
	end
	while left > 0 do
		task.wait()
	end
	local sizes, all, at = {}, {}, 0
	for index = 1, times do
		local answer = answers[index]
		if not answer[1] then
			local problem = answer[2]
			answer[2], answer.n = "\1error: " .. SHOWN, 2
		end
		sizes[index] = answer.n - 1
		table.move(answer, 2, answer.n, at + 1, all)
		at += answer.n - 1
	end
	return sizes, table.unpack(all, 1, at)
end
