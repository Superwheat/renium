"""Obby."""
import time

from checks import HOPS, OBBY
from play_coins import READY, far, share

# A pad built of slabs that lie on one another is one pad: a slab under a pad of at least its size is no pad of its own.
SORTED = "\ttable.sort(out, function(a, b)\n\t\tlocal x, y = number(a), number(b)\n"
assert OBBY.count(SORTED) == 1
OBBY = OBBY.replace(SORTED, r"""
	for i = #out, 1, -1 do
		local p = out[i]
		local at, size = p.Position, p.ExtentsSize
		for _, q in out do
			local over, wide = q.Position, q.ExtentsSize
			local gap = (over.Y - wide.Y / 2) - (at.Y + size.Y / 2)
			if over.Y > at.Y and gap < 0.5 and wide.X >= size.X and wide.Z >= size.Z and math.abs(over.X - at.X) < wide.X / 2 and math.abs(over.Z - at.Z) < wide.Z / 2 then
				table.remove(out, i)
				break
			end
		end
	end
""" + SORTED)

STAGE = 'local v = stat(me(), "stage") '
WIN = r"""
local bar = game:GetService("GuiService").TopbarInset
for _, d in gui:GetDescendants() do
	if d:IsA("GuiObject") and shown(d) and textOf(d):lower():find("you win") then
		local a, b, c, e = rect(d)
		local mid, high = (a + c) / 2, (b + e) / 2
		local w, h = d.TextBounds.X / 2, d.TextBounds.Y / 2
		return { text = textOf(d), whole = d.TextFits and mid - w >= 0 and mid + w <= screen.X and high - h >= 0 and high + h <= screen.Y, px = d.TextBounds.Y }
	end
end
return false
"""
FINISH = r"""
local target
for _, p in parts() do
	local n = label(p):lower()
	if (n:find("finish") or n:find("win") or n:find("goal")) and p.CanTouch and not n:find("window") then
		if not target or (p.Name:lower():find("pad") or p.Name:lower():find("finish")) then target = p end
	end
end
"""
# Dies on the pad of the stage it stands on and says how far from that pad it comes back.
DIE = r"""
local v, list = stat(me(), "stage"), pads()
local out = {}
for i = FROM, TO do
	local p = list[i]
	if not p then break end
	stand(p)
	local t0 = os.clock()
	repeat task.wait() until tostring(v.Value) == tostring(i) or os.clock() - t0 > 1.2
	local raised = tostring(v.Value) == tostring(i)
	me().Character:FindFirstChildOfClass("Humanoid").Health = 0
	died(3)
	local r = root(me())
	local d = r and (Vector3.new(r.Position.X, 0, r.Position.Z) - Vector3.new(p.Position.X, 0, p.Position.Z)).Magnitude
	table.insert(out, { stage = i, raised = raised, away = d, size = math.max(p.Size.X, p.Size.Z) / 2, now = tostring(v.Value) })
end
return out
"""
RED = r"""
local list, reds = pads(), {}
for _, p in parts() do if red(p) and p.Transparency < 1 then table.insert(reds, p) end end
table.sort(reds, function(a, b)
	local function near(p) local best, d = 0, 1e9 for i, c in list do local m = (c.Position - p.Position).Magnitude if m < d then best, d = i, m end end return best * 1e4 + d end
	return near(a) < near(b)
end)
local out, many = {}, math.min(10, #reds)
for k = 1, many do
	local p = reds[if many == 1 then 1 else math.floor(1 + (k - 1) * (#reds - 1) / (many - 1) + 0.5)]
	if os.clock() - T0 > 48 then break end
	me().Character:PivotTo(CFrame.new(p.Position + Vector3.new(0, p.ExtentsSize.Y / 2 + 2.5, 0)))
	table.insert(out, { label(p), died(2.5) })
end
return { all = #reds, tried = out }
"""


def obby(g, r):
    g.start(ready=READY, wait=2)
    # A death takes Roblox's five seconds; here half a second, after the first one.
    first = g.server(OBBY + FINISH + r"""
local v, list = stat(me(), "stage"), pads()
local at = {}
for _, p in list do table.insert(at, { p.Position.X, p.Position.Y, p.Position.Z }) end
return { name = v and v.Name, stage = v and tostring(v.Value), pads = at, finish = target and { target.Position.X, target.Position.Y, target.Position.Z } }""")
    r.mark("o6a", first.get("name", "").lower() == "stage" and first["stage"] == "1", first.get("stage"))
    pads = first["pads"]
    g.shot("1-start")
    lo, hi = ([f(p[i] for p in [*pads, first.get("finish") or pads[-1]]) for i in range(3)] for f in (min, max))
    mid, wide = [(a + b) / 2 for a, b in zip(lo, hi)], max(hi[0] - lo[0], hi[2] - lo[2], 60)
    along_x = hi[0] - lo[0] > hi[2] - lo[2]
    eye = (mid[0] + (0 if along_x else wide * 0.46), hi[1] + wide * 0.18, mid[2] + (wide * 0.46 if along_x else 0))
    g.shot("2-course", "--look-at", ",".join(f"{x:.0f}" for x in mid), "--from", ",".join(f"{x:.0f}" for x in eye), "--fov", 70, "--no-ui")
    # the tenth stage ends at the finish, which some games count as a checkpoint and some do not
    last = "local list = pads()\n" + FINISH + "if #list == 10 and target and not table.find(list, target) then table.insert(list, target) end\n"
    hops = (g.server(OBBY + HOPS.replace("local list = pads()\n", last), timeout=45) or [])[:10]
    if len(hops) < 10 and len(pads) == 10:
        raise RuntimeError("the finish was not found, so stage 10 could not be measured")
    r.mark("o1a", sum(h >= 3 for h in hops) / 10, hops)
    r.mark("o1b", sum(h != -1 for h in hops) / 10, hops)
    r.mark("o7b", g.client(WIN) is False)
    g.server('game:GetService("Players").RespawnTime = 0.5 return true')
    deaths = []
    for a, b in ((1, 4), (5, 7), (8, 10)):
        deaths += g.server(OBBY + DIE.replace("FROM", str(a)).replace("TO", str(b)), timeout=55)
        if a == 1:
            g.shot("3-stage-4")
        if a == 5:
            g.shot("4-stage-7")
    r.mark("o2a", sum(d["raised"] for d in deaths) / 10, deaths)
    r.mark("o4a", sum(d["raised"] and far(d.get("away")) <= d["size"] + 6 for d in deaths) / 10, deaths)
    r.mark("o6b", share(d["now"] == str(d["stage"]) for d in deaths), [d["now"] for d in deaths])
    old = g.server(OBBY + r"""
local v, list, out = stat(me(), "stage"), pads(), {}
stand(list[10] or list[#list]) task.wait(0.4)
for i = 1, 9 do stand(list[i]) task.wait(0.35) table.insert(out, tostring(v.Value)) end
me().Character:FindFirstChildOfClass("Humanoid").Health = 0
died(3)
local last = list[10] or list[#list]
return { after = out, away = (root(me()).Position - last.Position).Magnitude, size = math.max(last.Size.X, last.Size.Z) / 2, now = tostring(v.Value) }""", timeout=40)
    r.mark("o5a", share(x == "10" for x in old["after"]), old)
    r.mark("o5b", old["away"] <= old["size"] + 8, old)
    red = g.server("local T0 = os.clock()\n" + OBBY + RED, timeout=60)
    r.mark("o3a", share(x[1] for x in red["tried"]) if red["all"] else 0, red)
    # off the side of a platform between two pads, near the start, in the middle and at the end
    falls = g.server(OBBY + r"""
local list, out = pads(), {}
for _, i in { 1, 5, 9 } do
	local a, b = list[i], list[i + 1]
	if not b then table.insert(out, false) continue end
	local flat = (b.Position - a.Position) * Vector3.new(1, 0, 1)
	local side = Vector3.new(-flat.Z, 0, flat.X).Unit
	local done = false
	for _, s in { side, -side } do
		me().Character:PivotTo(CFrame.new((a.Position + b.Position) / 2 + s * 30 + Vector3.new(0, 4, 0)))
		if died(9) then done = true break end
	end
	table.insert(out, done)
end
return out""", timeout=60)
    r.mark("o3b", share(falls), falls)
    # the moment of dying, and the finish
    g.server(OBBY + 'local v, list = stat(me(), "stage"), pads() stand(list[10] or list[#list]) return true')
    time.sleep(0.4)
    done = g.server(OBBY + STAGE + FINISH + "if target then stand(target) end task.wait(0.4) return { target and label(target), tostring(v.Value) }")
    time.sleep(0.3)
    win = g.client(WIN)
    g.shot("5-finish")
    time.sleep(0.6)
    still = g.client(WIN)
    r.mark("o7a", bool(win) and bool(still), {"pad": done, "text": win, "a second later": still})
    r.mark("o1c", done[1] == "10", done)
    g.stop()

    g.start(ready=READY, device="iPhone 14", wait=2)
    again = g.server(OBBY + STAGE + "return tostring(v.Value)")
    r.mark("o8a", again == "1", again)
    g.shot("6-phone")
    g.server(OBBY + 'for _, p in pads() do stand(p) task.wait(0.4) end return true', timeout=30)
    g.server(OBBY + FINISH + "if target then stand(target) end task.wait(0.4) return true")
    time.sleep(0.4)
    small = g.client(WIN)
    r.mark("o7c", share([win and win["whole"], small and small["whole"]]), {"PC": win, "phone": small})
    g.stop()
