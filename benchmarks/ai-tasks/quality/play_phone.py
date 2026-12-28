"""Shop on phones."""
import re
import time

from checks import GAME_READY, buttons, find_button
from core import PC
from play_coins import share, small
from play_island import PARK, money, same_rules, seed, shop_works

SCREENS = ("iPhone 14", "iPhone 7", "Samsung Galaxy A06", "iPad 9th Generation")

# The open shop, measured: what lies where, in the pixels a finger or an eye meets.
SHOP = r"""
local shop
for _, d in gui:GetDescendants() do
	if d:IsA("GuiButton") and shown(d) and textOf(d):find("%f[%d]25%f[%D]") then shop = d:FindFirstAncestorWhichIsA("LayerCollector") end
end
if not shop then return false end
local probe = Instance.new("ScreenGui")
probe.ScreenInsets = Enum.ScreenInsets.DeviceSafeInsets
probe.Parent = gui
task.wait(0.1)
local sx, sy = probe.AbsolutePosition.X + inset.X, probe.AbsolutePosition.Y + inset.Y
local safe = { sx, sy, sx + probe.AbsoluteSize.X, sy + probe.AbsoluteSize.Y }
probe:Destroy()
local function scroller(d) return d:FindFirstAncestorWhichIsA("ScrollingFrame") end
local function scaleOf(d)
	local s, up = 1, d
	while up and up ~= gui do for _, k in up:GetChildren() do if k:IsA("UIScale") then s *= k.Scale end end up = up.Parent end
	return s
end
local out = { safe = safe, outside = {}, over = {}, sticks = {}, texts = {}, cut = {}, buttons = {}, buys = {}, screen = { screen.X, screen.Y } }
local solid = {}
for _, d in shop:GetDescendants() do
	if not (d:IsA("GuiObject") and shown(d)) then continue end
	local a, b, c, e = rect(d)
	local s = scroller(d)
	local full = c - a >= screen.X - 2 and e - b >= screen.Y - 2
	local t = textOf(d)
	local drawn = d.BackgroundTransparency < 1 or t:find("%S") or d:IsA("ImageLabel") or d:IsA("ImageButton")
	if not full and not s and drawn and (a < safe[1] - 1 or b < safe[2] - 1 or c > safe[3] + 1 or e > safe[4] + 1) then table.insert(out.outside, d.Name) end
	if t:find("%S") then
		local px = if d.TextScaled then d.TextBounds.Y / math.max(1, select(2, d.ContentText:gsub("\n", "")) + 1) else d.TextSize * scaleOf(d)
		table.insert(out.texts, { t, math.round(px * 10) / 10 })
		if not d.TextFits then table.insert(out.cut, t) end
	end
	if d:IsA("GuiButton") and not full then
		local row = { text = t, name = d.Name, x = (a + c) / 2, y = (b + e) / 2, w = c - a, h = e - b, scroll = s ~= nil }
		table.insert(out.buttons, row)
		if t:find("%d") then
			-- How far its list has to move to show it, and whether the list can.
			row.reach = if s then s.ScrollingEnabled and (d.AbsolutePosition.Y + d.AbsoluteSize.Y - s.AbsolutePosition.Y + s.CanvasPosition.Y) <= s.AbsoluteCanvasSize.Y + 2
				and (d.AbsolutePosition.X + d.AbsoluteSize.X - s.AbsolutePosition.X + s.CanvasPosition.X) <= math.max(s.AbsoluteCanvasSize.X, s.AbsoluteWindowSize.X) + 2
				and d.AbsoluteSize.Y <= s.AbsoluteWindowSize.Y else a >= safe[1] and b >= safe[2] and c <= safe[3] and e <= safe[4]
			table.insert(out.buys, row)
		end
	end
	if d:IsA("GuiButton") or t:find("%S") then
		local tw, th = d.TextBounds and d.TextBounds.X, d.TextBounds and d.TextBounds.Y
		if not d:IsA("GuiButton") then
			local left = if d.TextXAlignment == Enum.TextXAlignment.Left then a elseif d.TextXAlignment == Enum.TextXAlignment.Right then c - tw else (a + c - tw) / 2
			local top = if d.TextYAlignment == Enum.TextYAlignment.Top then b elseif d.TextYAlignment == Enum.TextYAlignment.Bottom then e - th else (b + e - th) / 2
			table.insert(solid, { left, top, left + tw, top + th, d, s })
		else
			table.insert(solid, { a, b, c, e, d, s })
		end
	end
	local p = d.Parent
	if p:IsA("GuiObject") and not p:IsA("ScrollingFrame") and p.BackgroundTransparency < 1 and drawn and not full then
		local pa, pb, pc, pe = rect(p)
		if (a < pa - 2 or b < pb - 2 or c > pc + 2 or e > pe + 2) and not (d:IsA("GuiButton") and #t <= 2) then table.insert(out.sticks, d.Name .. " out of " .. p.Name) end
	end
end
for i = 1, #solid do for j = i + 1, #solid do
	local p, q = solid[i], solid[j]
	if p[6] == q[6] and not p[5]:IsDescendantOf(q[5]) and not q[5]:IsDescendantOf(p[5]) and p[1] < q[3] - 2 and q[1] < p[3] - 2 and p[2] < q[4] - 2 and q[2] < p[4] - 2 then
		table.insert(out.over, p[5].Name .. " + " .. q[5].Name)
	end
end end
return out
"""
OPENER = r"""
local touch = gui:FindFirstChild("TouchGui")
local bar = game:GetService("GuiService").TopbarInset
local taken = { { 0, 0, bar.Min.X, bar.Max.Y, "menu" }, { bar.Max.X, 0, screen.X, bar.Max.Y, "menu" } }
for _, d in (if touch then touch:GetDescendants() else {}) do
	if d.Name == "JumpButton" and shown(d) then local a, b, c, e = rect(d) table.insert(taken, { a, b, c, e, "jump" }) end
end
local out = {}
for _, d in gui:GetDescendants() do
	if d:IsA("GuiButton") and shown(d) and (words(d):find("^%s*WORD") or d.Name:lower():find("^WORD")) then
		local a, b, c, e = rect(d)
		local on = {}
		for _, t in taken do if a < t[3] and t[1] < c and b < t[4] and t[2] < e then table.insert(on, t[5]) end end
		return { x = (a + c) / 2, y = (b + e) / 2, w = c - a, h = e - b, on = on, whole = a >= 0 and b >= 0 and c <= screen.X and e <= screen.Y }
	end
end
return false
"""


def tap(g, b):
    g.s.rbx("inp", "-p", 1, "touch", 1, f"{int(b['x'])},{int(b['y'])}", "wait", "60", "touch-up", 1, raw=True)


def finger(g, view):
    """Buys the 25-coin hat, puts it on and closes the shop, all by touch."""
    first = next((b for b in view["buys"] if re.search(r"\b25\b", b["text"])), None)
    if not first:
        return {"buys": False}
    before = money(g)
    tap(g, first)
    time.sleep(0.9)
    done = {"buys": money(g) == before - 25}
    wear, _ = find_button(g.s, r"^equip$|^equip\b")
    if wear:
        tap(g, wear)
        time.sleep(0.8)
    done["equips"] = g.server('return me().Character:FindFirstChild("EquippedItem") ~= nil')
    shut = [x for x in buttons(g.s)["list"] if x["text"].strip() in ("x", "×", "✕", "close") or "close" in x["path"].split(".")[-1].lower()]
    if shut:
        tap(g, shut[0])
        time.sleep(0.6)
    done["closes"] = not find_button(g.s, r"buy for 25\b|\b25\b")[0]
    return done


def phone(g, r):
    who = g.edit('return game:GetService("StudioService"):GetUserId()')
    rows = {}
    for k, device in enumerate(SCREENS):
        seed(g, {who: {"coins": 1000, "items": {}}})
        g.start(ready=GAME_READY, device=device)
        g.server(PARK + "return 1")
        row = rows[device] = {"button": g.client(OPENER.replace("WORD", "shop"))}
        if k < 2:
            g.shot(f"{k + 1}-closed")
        if row["button"]:
            tap(g, row["button"])
            time.sleep(0.8)
            row["view"] = g.client(SHOP)
            g.shot(f"{k + 1}-open")
            if row["view"]:
                row["finger"] = finger(g, row["view"])
        g.stop()
    views = [x.get("view") or None for x in rows.values()]
    r.mark("f1a", share(v and not v["outside"] for v in views), {d: x["view"]["outside"] if x.get("view") else "did not open" for d, x in rows.items()})
    r.mark("f1b", share(v and not v["over"] and not v["sticks"] for v in views), {d: [x["view"]["over"], x["view"]["sticks"]] if x.get("view") else None for d, x in rows.items()})
    r.mark("f2a", sum(small(min(t[1] for t in v["texts"]), 11, 9) if v and not v["cut"] else 0 for v in views) / len(views),
           {d: {"smallest": min(x["view"]["texts"], key=lambda t: t[1]), "cut off": x["view"]["cut"]} if x.get("view") else None for d, x in rows.items()})
    r.mark("f3a", sum(small(min(min(b["w"], b["h"]) for b in v["buttons"]), 44, 24) if v else 0 for v in views) / len(views),
           {d: min(([round(min(b["w"], b["h"])), b["name"]] for b in x["view"]["buttons"])) if x.get("view") else None for d, x in rows.items()})
    r.mark("f3b", share(v and len(v["buys"]) == 6 and all(b["reach"] for b in v["buys"]) for v in views), {d: [bool(b["reach"]) for b in x["view"]["buys"]] if x.get("view") else None for d, x in rows.items()})
    r.mark("f3c", share(x["button"] and x["button"]["whole"] and not x["button"]["on"] for x in rows.values()), {d: x["button"] for d, x in rows.items()})
    r.mark("f3d", share(x.get("finger") and all(x["finger"].values()) for x in rows.values()), {d: x.get("finger") for d, x in rows.items()})

    seed(g, {who: {"coins": 1000, "items": {}}})
    g.start(ready=GAME_READY, device=PC)
    same, seen = same_rules(g)
    r.mark("f4b", same, seen)
    g.server(PARK + "return 1")
    b, _ = find_button(g.s, r"^shop")
    view = None
    if b:
        g.s.click((b["x"], b["y"]))
        time.sleep(0.8)
        view = g.client(SHOP)
        g.shot("5-pc")
        shut = [x for x in buttons(g.s)["list"] if x["text"].strip() in ("x", "×", "✕", "close") or "close" in x["path"].split(".")[-1].lower()]
        if shut:
            g.s.click((shut[0]["x"], shut[0]["y"]))
            time.sleep(0.6)
    works = shop_works(g)
    r.mark("f4a", bool(view) and not view["outside"] and all(works.values()), {**works, "outside": view and view["outside"]})
    g.stop()
