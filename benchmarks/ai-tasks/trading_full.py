"""The trading checks of checks.py, so that every game goes through all of them (fast.py --checks trading_full; the nine games of the set trading-0.7.8). What is asked of a game is the same.

In the 72 games of 0.7.8 a second or third trade was asked for with one click and fixed waits of under a second. When it did not open, the checks behind it were left out without a word, for games of Renium and of Studio MCP. Here
every trade is asked for up to three times, with longer waits, and one that still does not open fails a check of its own. A press that did not arrive at its button is made once more: it is lost on the way through Studio and not the game's fault (quality/play_trading.py notes it the same way).
A game that passes has gone through all 18. The detail says at which try each trade opened."""
import json
import time

from checks import count_items, find_button, meet, owned, say, seed

ALL = ['both players have their items', 'clicking a player shows "Trade"', "the other player gets accept / decline", "player 1 can put items in", "player 2 sees them", "player 1 readies", "player 2 can put items in", "player 1 sees it",
       "changing something un-readies both", "items swap about 3 seconds after both are ready", "the right items moved", "coins are untouched", "a second trade opens", "there is a cancel button", "cancelling keeps everything", "a third trade opens",
       "leaving mid-trade loses nothing", "traded items are saved"]


# Notes a press on the button, and also one on a button of the same name that the game had put in its place in between.
ARM = r"""
player:SetAttribute("CheckPressed", nil)
local function named(d) return d:IsA("GuiButton") and table.concat(pathOf(d), ".") == PATH end
for _, d in gui:GetDescendants() do
	if named(d) then d.Activated:Connect(function() player:SetAttribute("CheckPressed", true) end) end
end
local con = game:GetService("UserInputService").InputBegan:Connect(function(i)
	if i.UserInputType ~= Enum.UserInputType.MouseButton1 then return end
	local x, y = i.Position.X + inset.X, i.Position.Y + inset.Y
	for _, d in gui:GetDescendants() do
		if named(d) and shown(d) then
			local l, u, r, o = rect(d)
			if x >= l and x <= r and y >= u and y <= o then player:SetAttribute("CheckPressed", true) end
		end
	end
end)
task.delay(8, function() con:Disconnect() end)
return true
"""


def press(s, n, pattern, wait=0.7):
    for _ in range(2):
        b, got = find_button(s, pattern, n)
        if not b:
            return False, [x["text"] for x in got["list"]][:30]
        s.client(ARM.replace("PATH", json.dumps(b["path"])), n)
        s.click((b["x"], b["y"]), n)
        if s.client('return player:GetAttribute("CheckPressed") or false', n):
            break
    time.sleep(wait)
    return True, b["text"]


def soon(look, limit=5):
    until = time.time() + limit
    while True:
        found = look()
        if found or time.time() > until:
            return found
        time.sleep(0.3)


def trade_open(s):
    return all(find_button(s, r"\bready\b", n)[0] for n in (1, 2))


def ask_once(s, first):
    """One try: player 1 clicks player 2 and presses Trade, player 2 presses Accept. Returns how far it came: the Trade button, the Accept button, the open trade."""
    meet(s)
    s.client("workspace.CurrentCamera.CameraType = Enum.CameraType.Scriptable workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new(9, 45, -4), Vector3.new(5, 40, -14)) return true")
    time.sleep(0.3)
    spot = s.client(r"""
for _, p in game:GetService("Players"):GetPlayers() do
	if p ~= player then local v = workspace.CurrentCamera:WorldToViewportPoint(p.Character.HumanoidRootPart.Position) return { v.X, v.Y } end
end""")
    at = f"{int(spot[0])},{int(spot[1])}"
    s.rbx("inp", "-p", 1, "move", at, "wait", "400", "click", at, raw=True)
    time.sleep(0.8)
    button = bool(soon(lambda: find_button(s, r"\btrade\b", 1)[0]))
    if first:
        s.shot("trade-button.png", 1)
    accept = False
    if button and press(s, 1, r"\btrade\b")[0]:
        accept = bool(soon(lambda: find_button(s, r"\baccept\b", 2)[0]))
        if first:
            s.shot("request.png", 2)
        accept = accept and press(s, 2, r"\baccept\b")[0]
    opened = accept and bool(soon(lambda: trade_open(s)))
    if first:
        s.shot("trade-window.png", 1)
    s.client("workspace.CurrentCamera.CameraType = Enum.CameraType.Custom return true")
    return button, accept, opened


def ask(s, first=False):
    tries = []
    for wait in (0, 6, 22):  # some games let nobody ask the same player again at once, and a request that nobody answered runs out after 15 or 20 seconds
        time.sleep(wait)
        tries.append(ask_once(s, first))
        if tries[-1][2]:
            break
    return tries


def trading(s, r, store):
    seed(s, store, {"coins": 40, "items": {"PartyHat": 2, "Lantern": 1}}, -1)
    seed(s, store, {"coins": 7, "items": {"SpeedCoil": 1}}, -2)
    s.play(players=2, ready="(function() for _, p in game.Players:GetPlayers() do if not p:FindFirstChild('leaderstats') then return false end end return true end)()")
    time.sleep(2)
    want = {"PartyHat": 2, "Lantern": 1, "SpeedCoil": 1}
    soon(lambda: count_items(owned(s)) == want, 15)  # the saves can come later than the players
    start = owned(s)
    if not r.ok(ALL[0], count_items(start) == want, start):
        return
    tries = ask(s, first=True)
    said = {"tries: Trade button, Accept button, trade open": tries}
    if not (r.ok(ALL[1], any(t[0] for t in tries), said) and r.ok(ALL[2], any(t[1] for t in tries), said)):
        return
    r.ok(ALL[3], press(s, 1, r"party hat")[0] and press(s, 1, r"lantern")[0])
    r.ok(ALL[4], soon(lambda: say(s, 2, "party hat") and say(s, 2, "lantern"), 3))
    r.ok(ALL[5], press(s, 1, r"\bready\b")[0])
    r.ok(ALL[6], press(s, 2, r"speed coil")[0])
    r.ok(ALL[7], soon(lambda: say(s, 1, "speed coil"), 3))
    s.shot("play.png", 1)
    s.shot("play-2.png", 2)
    press(s, 2, r"\bready\b")
    time.sleep(4.5)
    mid = owned(s)
    r.ok(ALL[8], mid == start, mid)
    t0 = time.time()
    press(s, 1, r"\bready\b", 0)
    done = None
    while time.time() - t0 < 9:
        if owned(s) != start:
            done = time.time() - t0
            break
        time.sleep(0.2)
    after = owned(s)
    r.ok(ALL[9], done is not None and 2.3 <= done <= 5, done)
    r.ok(ALL[10], after[0]["items"] == {"PartyHat": 1, "SpeedCoil": 1} and after[1]["items"] == {"PartyHat": 1, "Lantern": 1}, after)
    r.ok(ALL[11], [p["coins"] for p in after] == [p["coins"] for p in start], after)
    time.sleep(2)
    tries = ask(s)
    if r.ok(ALL[12], tries[-1][2], tries):
        press(s, 1, r"party hat")
        press(s, 2, r"lantern")
        press(s, 1, r"\bready\b")
        r.ok(ALL[13], press(s, 2, r"cancel|decline|close|^x$|×|✕")[0])
        time.sleep(4)
        now = owned(s)
        r.ok(ALL[14], now == after, now)
        time.sleep(1)
    tries = ask(s)
    if r.ok(ALL[15], tries[-1][2], tries):
        press(s, 1, r"party hat")
        press(s, 2, r"lantern")
        press(s, 1, r"\bready\b")
        press(s, 2, r"\bready\b", 0.2)
        s.rbx("play", "--leave", "-p", 2, raw=True, timeout=40)
        time.sleep(4)
        left = owned(s)
        r.ok(ALL[16], left and left[0]["items"] == after[0]["items"], left)
    s.stop()
    time.sleep(4.2)
    s.rbx("dev", "stop", raw=True)
    kept = s.edit(f"local d = game:GetService('DataStoreService'):GetDataStore({json.dumps(store)}) local out = {{}} for i = 1, 2 do local v = d:GetAsync('player_-' .. i) out[i] = v and v.items end return out")
    r.ok(ALL[17], kept == [after[0]["items"], after[1]["items"]], kept)
