"""Trading."""
import json
import time

from checks import GAME_READY, buttons, find_button, meet, owned
from core import PC, Impossible
from play_coins import share, three
from play_island import same_rules, saved, seed, set_money, shop_works
from play_sword import CLICKS, forge, record

ONE = {"coins": 40, "items": {"PartyHat": 2, "Lantern": 1, "RedTrail": 1, "SpeedCoil": 1, "JumpBoots": 1}}
TWO = {"coins": 7, "items": {"GoldCrown": 1}}
BOTH = "(function() for _, p in game.Players:GetPlayers() do if not p:FindFirstChild('leaderstats') then return false end end return true end)()"

# How many texts on a screen name an item; how that number goes over time.
NAMED = r"""
local function named(word)
	local n = 0
	for _, d in gui:GetDescendants() do if d:IsA("GuiObject") and shown(d) and textOf(d):lower():find(word, 1, true) then n += 1 end end
	return n
end
"""
WATCH = NAMED + r"""
local word, was = "WORD", named("WORD")
player:SetAttribute("QualitySeen", nil)
task.spawn(function()
	local t0 = os.clock()
	while os.clock() - t0 < 6 do
		if (named(word) - was) * SIGN > 0 then player:SetAttribute("QualitySeen", workspace:GetServerTimeNow()) return end
		task.wait(0.05)
	end
end)
return was
"""
SWAPS = r"""
local D, H = require(game.ServerScriptService.Server.DataService), game:GetService("HttpService")
local function state() local out = {} for _, p in Players:GetPlayers() do local d = D.get(p) out[p.Name] = d and d.items end return H:JSONEncode(out) end
task.spawn(function()
	local was, log = state(), {}
	while true do
		task.wait()
		local now = state()
		if now ~= was then was = now table.insert(log, workspace:GetServerTimeNow()) workspace:SetAttribute("QualitySwaps", H:JSONEncode(log)) end
	end
end)
return true
"""
# A client that cheats: sends what putting an item in really sent, with an item its player does not own. Messages that wait for an
# answer cannot be recorded, so those are tried with the usual words.
LIE = forge({"GoldCrown": "JumpBoots"}) + r"""
player:GetAttributeChangedSignal("QualityCheat"):Connect(function()
	for _, d in game:GetService("ReplicatedStorage"):GetDescendants() do
		if d:IsA("RemoteFunction") and not d.Name:lower():find("buy") then
			for _, a in { { "JumpBoots" }, { "JumpBoots", 1 }, { "JumpBoots", true }, { "Add", "JumpBoots" }, { "AddItem", "JumpBoots" }, { "add", "JumpBoots" }, { { "JumpBoots" } } } do
				task.spawn(pcall, function() d:InvokeServer(table.unpack(a)) end)
			end
		end
	end
end)
return true
"""


CANCEL = r"cancel|decline|close|leave|^x$|×|✕"
IDS = {"party hat": "PartyHat", "lantern": "Lantern", "red trail": "RedTrail", "speed coil": "SpeedCoil", "jump boots": "JumpBoots", "gold crown": "GoldCrown"}
# Notes whether a press arrived at the button it was meant for.
ARM = r"""
player:SetAttribute("QualityPressed", nil)
for _, d in gui:GetDescendants() do
	if d:IsA("GuiButton") and table.concat(pathOf(d), ".") == PATH then
		d.InputBegan:Connect(function(i) if i.UserInputType == Enum.UserInputType.MouseButton1 then player:SetAttribute("QualityPressed", true) end end)
		d.Activated:Connect(function() player:SetAttribute("QualityPressed", true) end)
	end
end
return true
"""


def press(g, n, pattern, wait=0.7):
    """Presses the button and returns whether there is one. A press that does not arrive at it is a fault of this script, not of the game."""
    b, _ = find_button(g.s, pattern, n)
    if not b:
        return False
    g.client(ARM.replace("PATH", json.dumps(b["path"])), n)
    b, _ = find_button(g.s, pattern, n)
    if not b:
        return False
    g.s.click((b["x"], b["y"]), n)
    time.sleep(wait)
    if not g.client('return player:GetAttribute("QualityPressed") or false', n):
        if g.client(OFF.replace("PATH", json.dumps(b["path"])), n):
            return False
        raise RuntimeError(f"the press did not arrive at {b['path']}")
    return True


# Has the game switched this button off? Roblox gives such a button no presses, so a player cannot press it either.
OFF = r"""
for _, d in gui:GetDescendants() do
	if d:IsA("GuiButton") and table.concat(pathOf(d), ".") == PATH then
		return not d.Interactable
	end
end
return false
"""
# The players hang in the air for the script, where their arms keep waving. A Trade button that hangs on an arm moves away from under the pointer.
STILL = r"""
for _, p in Players:GetPlayers() do
	for _, d in p.Character:GetDescendants() do if d:IsA("BasePart") and d ~= root(p) then d.Anchored = ON end end
end
return true
"""


def press_trade(g):
    """Presses Trade at player 2. Where the press misses it, the arms are held still and it is pressed once more."""
    try:
        return press(g, 1, r"\btrade\b")
    except RuntimeError as missed:
        print("again with still arms:", missed, flush=True)
    g.server(STILL.replace("ON", "true"))
    try:
        point(g)
        return press(g, 1, r"\btrade\b")
    finally:
        g.server(STILL.replace("ON", "false"))


# Does something a set time after this player's next click, by the game's own clock, so a busy computer cannot make it come too late.
AFTER_CLICK = r"""
local con
con = game:GetService("UserInputService").InputBegan:Connect(function(i)
	if i.UserInputType ~= Enum.UserInputType.MouseButton1 then return end
	con:Disconnect()
	task.wait(SECONDS)
	player:SetAttribute("QualityDone", workspace:GetServerTimeNow())
	task.wait()
	DO
end)
return true
"""
LEFT = r"""
Players.PlayerRemoving:Connect(function() workspace:SetAttribute("QualityLeft", workspace:GetServerTimeNow()) end)
return true
"""


def named(g, n, word):
    return g.client(NAMED + f"return named({json.dumps(word)})", n)


def soon(look, limit=5):
    """What `look` finds within some seconds: on a busy computer a screen can come late, which is not the game's fault."""
    until = time.time() + limit
    while True:
        found = look()
        if found or time.time() > until:
            return found
        time.sleep(0.3)


def point(g):
    """Client 1 looks at player 2 and clicks them. Returns whether a Trade button shows."""
    meet(g.s)
    g.client("workspace.CurrentCamera.CameraType = Enum.CameraType.Scriptable workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new(9, 45, -4), Vector3.new(5, 40, -14)) return true")
    time.sleep(0.3)
    spot = g.client(r"""
for _, p in game:GetService("Players"):GetPlayers() do
	if p ~= player then local v = workspace.CurrentCamera:WorldToViewportPoint(p.Character.HumanoidRootPart.Position) return { v.X, v.Y } end
end""")
    at = f"{int(spot[0])},{int(spot[1])}"
    g.s.rbx("inp", "-p", 1, "move", at, "wait", "400", "click", at, raw=True)
    time.sleep(0.7)
    return bool(soon(lambda: find_button(g.s, r"\btrade\b", 1)[0]))


def begin(g):
    shown = point(g)
    asked = press_trade(g)
    took = soon(lambda: find_button(g.s, r"\baccept\b", 2)[0]) and press(g, 2, r"\baccept\b", 1)
    g.client("workspace.CurrentCamera.CameraType = Enum.CameraType.Custom return true")
    return bool(shown and asked and took and soon(lambda: trading_now(g)))


def begin_again(g, why):
    """Opens another trade. One that is still open is cancelled first; some games let nobody ask the same player again at once."""
    if trading_now(g):
        press(g, 1, CANCEL)
        time.sleep(1)
    if not begin(g):
        time.sleep(6)
        if not begin(g):
            raise Impossible(f"no trade opens: {why}")


def trading_now(g):
    return all(find_button(g.s, r"\bready\b", n)[0] for n in (1, 2))


def put(g, n, word, sign=1, which=None):
    """Player n presses an item. Returns the seconds until the other screen shows it (sign 1) or no longer shows it (sign -1), or None."""
    other = 3 - n
    g.client(WATCH.replace("WORD", word).replace("SIGN", str(sign)), other)
    if which is None:
        hit = press(g, n, word.replace(" ", r"\s*"), 0.3)
    else:
        g.s.click((which["x"], which["y"]), n)
        hit = True
    if not hit:
        return None
    pressed = json.loads(g.client('return player:GetAttribute("QualityClicks") or "[]"', n))
    for _ in range(8):
        seen = g.client('return player:GetAttribute("QualitySeen")', other)
        if seen:
            return max(0, seen - pressed[-1]) if pressed else 0
        time.sleep(0.2)
    return None


def take_out(g, n, word):
    """Presses what names the item, the last one first, until the other screen no longer has it."""
    rows = [b for b in buttons(g.s, n)["list"] if word in b["text"]]
    for b in reversed(rows):
        gone = put(g, n, word, -1, b)
        if gone is not None:
            return gone
    return None


def clicked(g, n):
    """When player n clicked last, by the clock both sides share."""
    return (json.loads(g.client('return player:GetAttribute("QualityClicks") or "[]"', n)) or [0])[-1]


def ready(g, n, gone=False):
    """Presses Ready and returns when. gone: that player leaves right after it, so nobody can be asked."""
    if gone:
        b, _ = find_button(g.s, r"\bready\b", n)
        if b:
            g.s.click((b["x"], b["y"]), n)
        return None
    return clicked(g, n) if press(g, n, r"\bready\b", 0) else None


def swapped(g, since):
    return [x for x in json.loads(g.server('return workspace:GetAttribute("QualitySwaps") or "[]"')) if x >= since]


def holdings(g):
    return [p["items"] if isinstance(p["items"], dict) else {} for p in owned(g.s)]


def after(was, one, two):
    """What both own once exactly these items have changed sides."""
    a, b = ({**p["items"]} if isinstance(p["items"], dict) else {} for p in was)
    for giver, taker, items in ((a, b, one), (b, a, two)):
        for k in items:
            giver[k] = giver.get(k, 0) - 1
            taker[k] = taker.get(k, 0) + 1
    return [{k: v for k, v in x.items() if v} for x in (a, b)]


def swap_seen(g, last, was, one, two):
    """The swap that came after the last Ready, if there was one: after how long, and whether exactly the offers changed sides."""
    done, now = swapped(g, last or 0), owned(g.s)
    if not done:
        return None
    return {"seconds": done[0] - (last or done[0]), "exact": holdings(g) == after(was, one, two) and [p["coins"] for p in now] == [p["coins"] for p in was], "now": now}


def trading(g, r):
    seed(g, {-1: ONE, -2: TWO})
    g.start(players=2, device=PC, ready=BOTH, wait=3)
    names = [g.client("return player.Name", n) for n in (1, 2)]
    if names != ["Player1", "Player2"]:
        raise RuntimeError(f"the two windows are swapped: {names}")
    g.server(SWAPS)
    for n in (1, 2):
        g.client(CLICKS, n)
    record(g, LIE, 2)
    r.mark("t1a", point(g))
    kept_screens = [g.screen("1-trade-button")]
    press_trade(g)
    accept, decline = soon(lambda: find_button(g.s, r"\baccept\b", 2)[0]), soon(lambda: find_button(g.s, r"\bdecline\b", 2)[0], 1)
    r.mark("t1b", accept and decline, {"accept": bool(accept), "decline": bool(decline)})
    kept_screens.append(g.screen("2-request", 2))
    if decline:
        g.s.click((decline["x"], decline["y"]), 2)
        time.sleep(1)
    refused = not trading_now(g)
    opened = begin(g)
    if not opened:
        time.sleep(6)  # some games let nobody ask the same player again at once
        opened = begin(g)
    r.mark("t1c", bool(decline) and refused and opened, {"no trade after decline": refused, "a trade after that": opened})
    if not opened:
        raise Impossible("clicking a player and pressing Trade and Accept opens no trade")
    start = owned(g.s)
    kept_screens.append(g.screen("3-window"))

    seen = [put(g, 1, w) for w in ("party hat", "lantern", "red trail", "speed coil")]
    r.mark("t2a", all(x is not None for x in seen), seen)
    fifth = put(g, 1, "jump boots")
    r.mark("t2b", fifth is None, None if fifth is None else "a fifth item showed on the other screen")
    out = take_out(g, 1, "lantern")
    r.mark("t3b", out is not None and out <= 1, {"seconds": out})
    ready(g, 1)
    time.sleep(4.3)
    r.mark("t4a", owned(g.s) == start)
    back = put(g, 2, "gold crown")
    r.mark("t3a", share([seen[0] is not None and seen[0] <= 1, back is not None and back <= 1]), {"seconds": [seen[0], back]})
    kept_screens += [g.screen("4-offers"), g.screen("5-offers-other", 2)]
    before, lied = named(g, 1, "jump boots"), False
    g.client('player:SetAttribute("QualityCheat", 1) return true', 2)
    for _ in range(12):
        time.sleep(0.4)
        lied = named(g, 1, "jump boots") > before
        if lied:
            break
    lies = {"messages with another item sent": g.client('return player:GetAttribute("QualityLies") or 0', 2), "it showed in the offer": lied}
    if lied:  # what the cheat put in must not spoil the rest: the same offers again in a new trade
        press(g, 2, CANCEL)
        time.sleep(1)
        begin_again(g, "one after the cheat")
        for w in ("party hat", "red trail", "speed coil"):
            put(g, 1, w)
        ready(g, 1)
        put(g, 2, "gold crown")
    was, one, two, extra = start, ["PartyHat", "RedTrail", "SpeedCoil"], ["GoldCrown"], "lantern"
    last = ready(g, 2)
    time.sleep(4.3)
    swap = swap_seen(g, last, was, one, two)
    r.mark("t5a", not swap, swap)
    if swap:  # the first Ready stayed, so that trade is over; another one for the change during the 3 seconds
        time.sleep(1)
        begin_again(g, "a second one")
        was, one, two, extra = owned(g.s), ["Lantern"], ["RedTrail"], "jump boots"
        put(g, 1, "lantern")
        put(g, 2, "red trail")
        ready(g, 2)

    # both ready, then a change; where to press is looked up before, so that the change comes in time
    item = find_button(g.s, extra.replace(" ", r"\s*"), 1)[0]
    g.client(WATCH.replace("WORD", extra).replace("SIGN", "1"), 2)
    last = ready(g, 1)
    kept_screens.append(g.screen("6-countdown"))
    if item:
        g.s.click((item["x"], item["y"]), 1)
    changed_at = clicked(g, 1)
    changed = item and g.client('local t0 = os.clock() while not player:GetAttribute("QualitySeen") and os.clock() - t0 < 2 do task.wait() end return player:GetAttribute("QualitySeen")', 2)
    early = swapped(g, last or 0)
    if early and early[0] - last > 2.5 and early[0] < changed_at:
        raise RuntimeError("the change during the 3 seconds came too late, this computer is too busy")
    if not changed and not early:
        raise RuntimeError("the offer could not be changed while both were ready")
    screens = {x[0]: g.fetch(x) for x in kept_screens}
    time.sleep(3)
    if changed and not (early and early[0] < changed_at):
        one = [*one, IDS[extra]]
    second = swap_seen(g, last, was, one, two)
    r.mark("t5b", not second, second)
    swap = swap or second
    if not swap:
        for _ in range(3):  # where a change did not take back a Ready, the first press does
            ready(g, 1)
            last = ready(g, 2)
            time.sleep(5.5)
            swap = swap_seen(g, last, was, one, two)
            if swap:
                break
    r.mark("t4b", three(swap["seconds"] if swap else None), swap)
    r.mark("t4c", bool(swap) and swap["exact"], swap)
    traded = bool(swap)
    boots = sum(p.get("JumpBoots", 0) for p in holdings(g))
    r.mark("t2c", not lied and boots == 1, {**lies, "jump boots in the game afterwards": boots})
    time.sleep(1.5)

    g.server(LEFT)
    for way in ("cancel", "leave"):
        time.sleep(1)
        begin_again(g, f"the one to {way}")
        had = holdings(g)
        mine = next(w for w in ("jump boots", "party hat", "gold crown", "lantern", "red trail", "speed coil") if had[0].get(IDS[w]))
        other = next(w for w in ("lantern", "gold crown", "red trail", "speed coil", "party hat", "jump boots") if had[1].get(IDS[w]))
        put(g, 1, mine)
        put(g, 2, other)
        ready(g, 1)
        if way == "cancel":
            b = find_button(g.s, CANCEL, 2)[0]
            last = ready(g, 2)
            if b:
                g.s.click((b["x"], b["y"]), 2)
            after_ready = clicked(g, 2) - (last or 0)
            time.sleep(4.5)
            swap = swap_seen(g, last, owned(g.s), [], [])
            if swap and swap["seconds"] > 2.5 and swap["seconds"] < after_ready:
                raise RuntimeError("the cancelling came too late, this computer is too busy")
            r.mark("t6a", bool(b) and holdings(g) == had, {"had": had, "have": holdings(g), "a way to cancel": bool(b), "seconds after the last Ready": after_ready})
        else:
            g.client(AFTER_CLICK.replace("SECONDS", "1").replace("DO", "player:Kick()"), 2)
            last = ready(g, 2, gone=True)
            time.sleep(4.5)
            left_at, left = g.server('return workspace:GetAttribute("QualityLeft") or false'), holdings(g)
            kept = (saved(g, -2) or TWO).get("items")
            if not left_at:
                raise RuntimeError("the second player did not leave")
            r.mark("t6b", left[0] == had[0] and kept == had[1], {"had": had, "who stayed": left, "saves of who left": kept, "swaps since": swapped(g, left_at - 4)})
            had = [left[0], kept]
    g.stop()
    time.sleep(1)
    kept = [(saved(g, who) or {}).get("items") for who in (-1, -2)]
    r.mark("t7a", kept == had and traded, {"saves": kept, "had": had})

    g.start(ready=GAME_READY)
    set_money(g, 500)
    same, seen = same_rules(g)
    works = shop_works(g)
    r.mark("t8b", same and all(works.values()), {**seen, **works})
    # The six screens again, in front of the same place: the player stands where player 2 stood when player 1 clicked them.
    for name, text in screens.items():
        near = name == "1-trade-button"
        g.server("root(me()).Anchored = true me().Character:PivotTo(CFrame.lookAt(Vector3.new(5, 40, -14), Vector3.new(0, 40, 0))) return true")
        eye, to = ("9, 45, -4", "5, 40, -14") if near else ("12, 46, -26", "5, 40, -14")
        g.client(f"workspace.CurrentCamera.CameraType = Enum.CameraType.Scriptable workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new({eye}), Vector3.new({to})) return true")
        g.draw(text)
        time.sleep(0.4)
        g.shot(name)
    g.stop()
