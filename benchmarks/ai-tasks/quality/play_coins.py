"""Coin game."""
import time

from checks import COINS, COUNTER

READY = "game.Players:GetPlayers()[1]:FindFirstChild('leaderstats') ~= nil"

LOOK = COINS + r"""
local base = workspace:FindFirstChild("Baseplate", true)
local floor = base.Position.Y + base.Size.Y / 2
local out, good = {}, 0
for _, c in coins() do
	local cf, size
	if c:IsA("Model") then cf, size = c:GetBoundingBox() else cf, size = c.CFrame, c.Size end
	local half = math.max(size.X, size.Y, size.Z) / 2
	local p = cf.Position
	local inside = math.abs(p.X - base.Position.X) < base.Size.X / 2 and math.abs(p.Z - base.Position.Z) < base.Size.Z / 2
	if inside and p.Y - half < floor + 5 and p.Y + half > floor then good += 1 end
	table.insert(out, { math.round(p.X), math.round(p.Z) })
end
local v = stat(me(), "coin")
return { spots = out, good = good, value = v and v.Value, name = v and v.Name }
"""

# Walks into coins that lie alone, one after the other: when it is touched, when it goes, what it gives.
WALK = COINS + r"""
local TIMES = 10
local v, out = stat(me(), "coin"), {}
local hum = me().Character:FindFirstChildOfClass("Humanoid")
local deadline = os.clock() + 38
while #out < TIMES and os.clock() < deadline do
	local coin, room = nil, 0
	for _, a in coins() do
		local near = 1e9
		for _, b in coins() do if a ~= b then near = math.min(near, (at(a) - at(b)).Magnitude) end end
		if near > room then coin, room = a, near end
	end
	local spot, before, others = at(coin), v.Value, {}
	for _, c in coins() do if c ~= coin then others[c] = true end end
	local r = root(me())
	local side = if spot.X > 0 then -1 else 1
	me().Character:PivotTo(CFrame.new(spot.X + side * 7, r.Position.Y, spot.Z))
	task.wait(0.15)
	before = v.Value
	hum:MoveTo(Vector3.new(spot.X - side * 6, r.Position.Y, spot.Z))
	local t0, touched, gone = os.clock(), nil, nil
	while os.clock() - t0 < 2.5 do
		local now = os.clock() - t0
		local there = live(coin) and (at(coin) - spot).Magnitude < 8
		if not touched and there then
			local cf, size
			if coin:IsA("Model") then cf, size = coin:GetBoundingBox() else cf, size = coin.CFrame, coin.Size end
			for _, p in workspace:GetPartBoundsInBox(cf, size) do if p:IsDescendantOf(me().Character) then touched = now break end end
		end
		if not there then gone = now touched = touched or now break end
		task.wait()
	end
	task.wait(0.35)
	local stray = false
	for c in others do if not live(c) then stray = true end end
	hum:MoveTo(r.Position)
	if not stray then table.insert(out, { touched = touched, gone = gone, gained = v.Value - before }) end
end
return out
"""

BACK = COINS + r"""
local out = {}
for _ = 1, 3 do
	local t0 = os.clock()
	while #coins() < 20 and os.clock() - t0 < 8 do task.wait() end
	local coin = lonely(coins())
	local spot, seen = at(coin), {}
	for _, c in coins() do seen[c] = at(c) end
	me().Character:PivotTo(CFrame.new(spot + Vector3.new(0, 1, 0)))
	t0 = os.clock()
	while live(coin) and (at(coin) - spot).Magnitude < 3 and os.clock() - t0 < 2 do task.wait() end
	local gone, back, away = os.clock(), nil, nil
	while os.clock() - gone < 7 do
		if #coins() >= 20 then back = os.clock() - gone break end
		task.wait()
	end
	for _, c in coins() do if not seen[c] or (seen[c] - at(c)).Magnitude > 3 then away = (at(c) - spot).Magnitude end end
	table.insert(out, { back = back, away = away })
end
-- five at once
local taken, most = 0, 0
for _, c in table.clone(coins()) do
	if taken == 5 then break end
	local before = stat(me(), "coin").Value
	me().Character:PivotTo(CFrame.new(at(c) + Vector3.new(0, 1, 0)))
	local t0 = os.clock()
	while stat(me(), "coin").Value == before and os.clock() - t0 < 0.5 do task.wait() end
	if stat(me(), "coin").Value > before then taken += 1 end
end
me().Character:PivotTo(CFrame.new(0, 60, 0))
root(me()).Anchored = true
local t0 = os.clock()
while os.clock() - t0 < 6 do most = math.max(most, #coins()) task.wait() end
root(me()).Anchored = false
return { back = out, taken = taken, most = most, left = #coins() }
"""

WATCH = r"""
local ls = player:WaitForChild("leaderstats")
local v
for _, c in ls:GetChildren() do if c.Name:lower():find("coin") then v = c end end
gui:SetAttribute("QualityDelay", nil)
local function right()
	for _, d in gui:GetDescendants() do
		if d:IsA("GuiObject") and shown(d) then
			local n = textOf(d):match("^%s*Coins:%s*(%d+)%s*$")
			if n and tonumber(n) == v.Value then return true end
		end
	end
	return false
end
v.Changed:Once(function()
	local t0 = os.clock()
	while not right() and os.clock() - t0 < 5 do task.wait() end
	gui:SetAttribute("QualityDelay", os.clock() - t0)
end)
return true
"""

ONE = COINS + r"""
local v = stat(me(), "coin")
local before = v.Value
for _ = 1, 4 do
	local c = lonely(coins())
	me().Character:PivotTo(CFrame.new(at(c) + Vector3.new(0, 1, 0)))
	local t0 = os.clock()
	while v.Value == before and os.clock() - t0 < 0.7 do task.wait() end
	if v.Value ~= before then break end
end
"""

PHONE_LABEL = r"""
local G = game:GetService("GuiService")
local bar = G.TopbarInset
for _, d in gui:GetDescendants() do
	if d:IsA("GuiObject") and shown(d) and textOf(d):match("^%s*Coins:%s*%d+%s*$") then
		local a, b, c, e = rect(d)
		local mid, wide, high = (a + c) / 2, d.TextBounds.X, d.TextBounds.Y
		local left, right, top, bottom = mid - wide / 2, mid + wide / 2, (b + e) / 2 - high / 2, (b + e) / 2 + high / 2
		local scale, up = 1, d
		while up and up ~= gui do for _, k in up:GetChildren() do if k:IsA("UIScale") then scale *= k.Scale end end up = up.Parent end
		return { left = left, right = right, top = top, bottom = bottom, w = screen.X, h = screen.Y, px = if d.TextScaled then high else d.TextSize * scale, fits = d.TextFits,
			bar = { bar.Min.X, bar.Max.X, bar.Max.Y } }
	end
end
return nil
"""


def three(seconds):
    return 0 if seconds is None else 1 if 2.5 <= seconds <= 3.5 else 0.5 if 2 <= seconds <= 4.5 else 0


def small(px, full, half):
    return 1 if px >= full else 0.5 if px >= half else 0


def far(distance):
    """A distance nobody measured counts as far away."""
    return 99 if distance is None else distance


def share(cases):
    cases = list(cases)
    return sum(map(bool, cases)) / len(cases) if cases else 0


def coins(g, r):
    g.start(ready=READY, wait=2)
    first = g.server(LOOK)
    g.shot("1-start")
    g.shot("2-overview", "--look-at", "0,0,0", "--from", "0,190,190", "--no-ui")
    where = g.server(COINS + "local c = lonely(coins()) local p = at(c) return { p.X, p.Y, p.Z }")
    g.shot("3-coin", "--look-at", ",".join(f"{x:.1f}" for x in where), "--from", f"{where[0] + 6:.1f},{where[1] + 3:.1f},{where[2] + 6:.1f}", "--no-ui")
    label = g.client(COUNTER)
    value = first["value"]
    r.mark("c4a", len(label) == 1 and label[0]["value"] == value, {"counter": label, "coins": value})
    r.mark("c4b", any(abs(x["x"] - 0.5) <= 0.05 and x["y"] <= 0.15 for x in label), label)
    r.mark("c5a", value is not None and first["name"].lower() == "coins", first["name"])
    walks = g.server(WALK, timeout=45)
    r.mark("c2a", share(w.get("touched") is not None and w.get("gone") is not None and w["gone"] - w["touched"] <= 0.5 for w in walks), walks)
    r.mark("c2b", share(w["gained"] == 1 for w in walks), [w["gained"] for w in walks])
    back = g.server(BACK, timeout=50)
    r.mark("c3a", sum(three(b.get("back")) for b in back["back"]) / 3, back["back"])
    r.mark("c3b", share((b.get("away") or 0) > 3 for b in back["back"]), back["back"])
    r.mark("c3c", back["left"] == 20 and back["most"] <= 20, back)
    g.client(WATCH)
    g.server(ONE + "return v.Value")
    time.sleep(1)
    late = g.client('return gui:GetAttribute("QualityDelay")')
    r.mark("c4c", late is not None and late <= 0.5, late)
    # the pick-up as the player sees it
    spot = g.server(COINS + r"""
local c = lonely(coins())
local p = at(c)
local side = if p.Z > 0 then -1 else 1 -- from the middle outwards, so nobody starts beyond the edge
me().Character:PivotTo(CFrame.lookAt(Vector3.new(p.X, root(me()).Position.Y, p.Z + 9 * side), Vector3.new(p.X, root(me()).Position.Y, p.Z)))
me():SetAttribute("QualityGoal", p + Vector3.new(0, 0, -6 * side)) return { p.X, p.Y, p.Z, side }""")
    time.sleep(0.5)
    g.shot("4-pickup", "--run", "local p = game.Players.LocalPlayer p.Character.Humanoid:MoveTo(p:GetAttribute('QualityGoal'))", "--frames-ms", "0,200,400,600,800,1000",
           "--look-at", f"{spot[0]:.1f},{spot[1]:.1f},{spot[2] + 3 * spot[3]:.1f}", "--from", f"{spot[0] + 13:.1f},{spot[1] + 5:.1f},{spot[2] + 5 * spot[3]:.1f}")
    g.server("me().Character.Humanoid.Health = 0 return true")
    g.server("local old = me().Character local t0 = os.clock() while (me().Character == old or not root(me())) and os.clock() - t0 < 12 do task.wait() end task.wait(1) return true")
    label, now = g.client(COUNTER), g.server('return stat(me(), "coin").Value')
    r.mark("c4d", len(label) == 1 and label[0]["value"] == now, {"counter": label, "coins": now})
    r.mark("c5b", bool(label) and all(x["value"] == now for x in label) and now > value, {"counter": label, "list": now})
    g.still.append(g.stood_still())
    last = g.server(ONE + 'task.defer(function() game:GetService("StudioTestService"):EndTest(true) end) return { before, v.Value }')
    g.stop()

    g.start(ready=READY, device="iPhone 14", wait=2.5)
    second = g.server(LOOK)
    same = second["value"] is not None and last[1] <= second["value"] <= last[1] + 1
    r.mark("c6b", same, {"before the last coin": last[0], "left with": last[1], "came back with": second["value"]})
    r.mark("c6a", second["value"] is not None and last[0] <= second["value"] <= last[1] + 1, second["value"])
    count = [len(first["spots"]), len(second["spots"])]
    r.mark("c1a", share(n == 20 for n in count), count)
    r.mark("c1b", (first["good"] + second["good"]) / max(1, sum(count)), [first["good"], second["good"]])
    quarters = {(x > 0, z > 0) for x, z in first["spots"]}
    r.mark("c1c", len(quarters) == 4 and sum(p in first["spots"] for p in second["spots"]) <= 2, {"quarters": len(quarters), "same spots": sum(p in first["spots"] for p in second["spots"])})
    seen = g.client(PHONE_LABEL)
    if seen:
        whole = seen["left"] >= 0 and seen["top"] >= 0 and seen["right"] <= seen["w"] and seen["fits"]
        clear = seen["top"] >= seen["bar"][2] or (seen["left"] >= seen["bar"][0] and seen["right"] <= seen["bar"][1])
        r.mark("c4e", small(seen["px"], 11, 9) if whole and clear else 0, seen)
    else:
        r.mark("c4e", 0, "no counter on the phone")
    g.shot("5-phone")
    kept = g.server(ONE + 'local now = v.Value me():Kick("bye") return now')
    time.sleep(2.5)
    g.stop()

    g.start(ready=READY, wait=2)
    third = g.server('return stat(me(), "coin").Value')
    r.mark("c6c", kept <= third <= kept + 1, {"left with": kept, "came back with": third})
    third = g.server('me().Character:PivotTo(CFrame.new(0, 80, 0)) root(me()).Anchored = true return stat(me(), "coin").Value')
    g.stop()
    g.start(ready=READY, wait=2)
    fourth = g.server('return stat(me(), "coin").Value')
    r.mark("c6d", third <= fourth <= third + 1, {"left with": third, "came back with": fourth})
    g.stop()
