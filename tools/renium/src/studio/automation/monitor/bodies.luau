-- What physics has to move here, by model.
local assemblies, models = {}, {}
local moving, resting, humanoids = 0, 0, {}
local function model(part)
	local found, at = part, part.Parent
	while at ~= workspace and at ~= nil do
		if at:IsA("Model") then
			found = at
		end
		at = at.Parent
	end
	return found:GetFullName()
end
for _, part in workspace:QueryDescendants("BasePart") do
	local root = if part.Anchored then nil else part.AssemblyRootPart
	if root and not root:IsGrounded() then
		local assembly = assemblies[root]
		if not assembly then
			assembly = { parts = 0, contacts = 0, name = model(root),
				moves = root.AssemblyLinearVelocity.Magnitude > 0.01 or root.AssemblyAngularVelocity.Magnitude > 0.01 }
			assemblies[root] = assembly
		end
		assembly.parts += 1
		if assembly.moves then
			assembly.contacts += #part:GetTouchingParts()
		end
	end
end
for _, assembly in assemblies do
	if not assembly.moves then
		resting += 1
		continue
	end
	moving += 1
	local entry = models[assembly.name]
	if not entry then
		entry = { name = assembly.name, assemblies = 0, parts = 0, contacts = 0 }
		models[assembly.name] = entry
		models[#models + 1] = entry
	end
	entry.assemblies += 1
	entry.parts += assembly.parts
	entry.contacts += assembly.contacts
end
table.sort(models, function(a, b)
	return a.parts + a.contacts > b.parts + b.contacts
end)
local lines = {}
for index = 1, math.min(#models, TOP) do
	local entry = models[index]
	lines[index] = `{entry.name}: {entry.assemblies} moving assemblies, {entry.parts} parts, {entry.contacts} contacts`
end
for _, humanoid in workspace:QueryDescendants("Humanoid") do
	local animator = humanoid:FindFirstChildOfClass("Animator")
	humanoids[#humanoids + 1] = `{humanoid.Parent:GetFullName()}: {humanoid:GetState().Name}, {if animator then #animator:GetPlayingAnimationTracks() else 0} animations, {#humanoid.Parent:QueryDescendants("BasePart")} parts`
end
return { awakeParts = workspace:GetNumAwakeParts(), movingAssemblies = moving, restingAssemblies = resting, models = lines,
	humanoids = #humanoids, characters = table.move(humanoids, 1, math.min(#humanoids, TOP), 1, {}) }
