"""Pet shop."""
import json
import re
import time

from checks import GAME_READY, GRAB, PET_SEEN, find_button, open_pets
from core import PC, Impossible
from play_coins import share
from play_island import PARK, money, same_rules, seed, set_money, shop_works
from play_phone import OPENER
from play_sword import forge, record

PRICE, TIMES = {"dog": 50, "cat": 200, "dragon": 1000}, {"dog": 2, "cat": 3, "dragon": 5}
GAIN = GRAB + "unpark() task.wait(0.3) local g = grab() park() return g"

# Each pet's card: the smallest piece that names this pet and no other and has a button. A message such as "You bought a Dog!" has none.
CARDS = r"""
local out = {}
for _, pet in { "dog", "cat", "dragon" } do
	local best, area, list = nil, math.huge, nil
	for _, d in gui:GetDescendants() do
		if d:IsA("GuiObject") and shown(d) then
			local t = words(d)
			local has = t:find(pet) ~= nil
			for _, other in { "dog", "cat", "dragon" } do if other ~= pet and t:find(other) then has = false end end
			local size = d.AbsoluteSize.X * d.AbsoluteSize.Y
			if has and size < area then
				local buttons = {}
				if d:IsA("GuiButton") then table.insert(buttons, d) end
				for _, b in d:GetDescendants() do if b:IsA("GuiButton") and shown(b) then table.insert(buttons, b) end end
				if #buttons > 0 then best, area, list = d, size, buttons end
			end
		end
	end
	if best then
		local found = {}
		for _, b in list do local x, y = centre(b) table.insert(found, { text = words(b), x = x, y = y, area = b.AbsoluteSize.X * b.AbsoluteSize.Y }) end
		-- A card can be a button itself with a Buy button inside it: the inner one says what it does.
		table.sort(found, function(p, q) return p.area < q.area end)
		out[pet] = { text = words(best), buttons = found }
	end
end
return out
"""

# Where the visible pieces of the open pet shop lie, and whether all of them are on the screen.
WHOLE = r"""
local out = {}
for _, d in gui:GetDescendants() do
	if d:IsA("GuiObject") and shown(d) and not d:FindFirstAncestorWhichIsA("ScrollingFrame") then
		local t = words(d)
		if t:find("dog") and t:find("cat") and t:find("dragon") and d.BackgroundTransparency < 1 then
			local a, b, c, e = rect(d)
			if not (c - a >= screen.X - 2 and e - b >= screen.Y - 2) then table.insert(out, { a >= -1 and b >= -1 and c <= screen.X + 1 and e <= screen.Y + 1, d.Name, a, b, c, e }) end
		end
	end
end
return out
"""

# A client that cheats: calls every message of the game with one pet's name, bare and behind usual words, while it has no coins.
# The bare name comes last, so nothing this script says afterwards takes back what it got.
ROB = r"""
local word, calls = WORD, 0
for _ = 1, 2 do
	for _, d in game:GetService("ReplicatedStorage"):GetDescendants() do
		if d:IsA("RemoteFunction") or d:IsA("RemoteEvent") and d.Name:sub(1, 7) ~= "Quality" then
			for _, before in { "Buy", "buy", "Equip", "equip", false } do
				calls += 1
				task.spawn(pcall, function()
					if d:IsA("RemoteFunction") then
						if before then d:InvokeServer(before, word) else d:InvokeServer(word) end
					elseif before then d:FireServer(before, word) else d:FireServer(word) end
				end)
			end
		end
	end
	task.wait(0.4)
end
return calls
"""


def look(g, who, limit=25):
    """What is new around the player while they stand on the ground: a pet that walks there does not come up to a parked player."""
    g.server(GRAB + "unpark() return 1")
    seen = g.client(PET_SEEN + f"""
local t0, seen, last, since = os.clock(), nil, -1, 0
repeat
	task.wait(0.1)
	seen = fresh({json.dumps(who)}, {limit})
	if seen.parts ~= last then last, since = seen.parts, os.clock() end
until last > 0 and os.clock() - since > 1 or os.clock() - t0 > 6
return seen""", timeout=20)
    g.server(PARK + "return 1")
    return seen


def cards(g):
    got = g.client(CARDS)
    return got if isinstance(got, dict) else {}


def tap(g, pet, want):
    card = cards(g).get(pet)
    if not card:
        raise RuntimeError(f"no button found for the {pet} in the open shop")
    b = next((b for b in card["buttons"] if re.search(want, b["text"])), card["buttons"][0])
    g.s.click((b["x"], b["y"]))
    time.sleep(1)


def closed(g):
    return not cards(g)


def close_pets(g):
    from checks import buttons
    shut = [x for x in buttons(g.s)["list"] if x["text"].strip() in ("x", "×", "✕", "close") or "close" in x["path"].split(".")[-1].lower()]
    if shut:
        g.s.click((shut[0]["x"], shut[0]["y"]))
        time.sleep(0.7)
    if not closed(g):
        b, _ = find_button(g.s, r"^pets")
        if b:
            g.s.click((b["x"], b["y"]))
            time.sleep(0.7)
    return closed(g)


def equip(g, pet):
    """Presses the pet until a coin gives what it should (a press can also have taken it off). Returns what the coin gave."""
    for _ in range(2):
        tap(g, pet, r"equip|own|" + pet)
        gain = g.server(GAIN, timeout=20)
        if gain == TIMES[pet]:
            break
    return gain


def pets(g, r):
    who_id = g.edit('return game:GetService("StudioService"):GetUserId()')
    seed(g, {who_id: {"coins": 49, "items": {}}})
    g.start(ready=GAME_READY)
    who = g.client("return player.Name")
    g.server(PARK + "return 1")
    same, seen = same_rules(g)
    record(g, forge({"Dog": "Dragon", "dog": "dragon"}))
    g.shot("1-start")
    b, got = open_pets(g.s)
    r.mark("p1a", bool(b) and b["x"] < got["w"] / 3, b)
    if not b:
        raise Impossible("no Pets button is on the screen")
    sold = cards(g)
    r.mark("p1b", len(sold) == 3, {k: v["text"] for k, v in sold.items()})
    poor = []
    for pet, price in PRICE.items():
        set_money(g, price - 1)
        tap(g, pet, rf"buy|{price}|1,000")
        poor.append(money(g) == price - 1)
    set_money(g, 0)
    g.shot("2-shop-poor")
    robbed = {}
    for word in ("Dragon", "dragon", 3):
        calls = g.client(ROB.replace("WORD", json.dumps(word)), timeout=20)
        robbed[word] = {"messages": calls, "a coin gives afterwards": g.server(GAIN, timeout=20)}
        set_money(g, 0)
    g.client(PET_SEEN + 'mark("before") return 1')
    r.mark("p3a", share(poor), poor)
    before = None
    cost, own, mult, out, single, built, signs = [], [], [], [], [], [], {}
    for k, (pet, price) in enumerate(PRICE.items()):
        set_money(g, price)
        tap(g, pet, rf"buy|{price}|1,000")
        cost.append(money(g) == 0)
        set_money(g, 5000)
        tap(g, pet, r"equip|own|" + pet)
        own.append(money(g) == 5000)
        mult.append(equip(g, pet) == TIMES[pet])
        here = look(g, who)
        signs[pet] = here.get("signs", [])
        out.append(here["parts"] > 0)
        built.append(here["parts"] > 1 and here["meshes"] == 0)
        if k:
            single.append(out[k - 1] and out[k] and g.client(PET_SEEN + f'return still("{before}")') == 0)
        g.client(PET_SEEN + f'mark("{pet}") return 1')
        before = pet
        if pet == "dog":  # what bringing out the dog really sent, with the dragon's name in it
            set_money(g, 0)
            g.client('player:SetAttribute("QualityCheat", 1) return true')
            time.sleep(0.8)
            robbed["real messages"] = {"messages": g.client('return player:GetAttribute("QualityLies") or 0'), "a coin gives afterwards": g.server(GAIN, timeout=20)}
            r.mark("p3c", all(x["a coin gives afterwards"] <= (TIMES["dog"] if way == "real messages" else 1) for way, x in robbed.items()), robbed)
    g.shot("3-shop-owned")
    r.mark("p2a", share(cost), cost)
    r.mark("p2b", share(mult), mult)
    r.mark("p3b", share(own), own)
    r.mark("p4a", share(out), out)
    r.mark("p4b", share(single), single)
    r.mark("p7a", share(built), {k: len(v) for k, v in signs.items()})
    r.mark("p1c", close_pets(g))

    # each pet as somebody beside the player sees it, then running
    behind = []
    for k, pet in enumerate(PRICE):
        open_pets(g.s)
        equip(g, pet)
        close_pets(g)
        g.server(GRAB + "unpark() me().Character:PivotTo(CFrame.lookAt(Vector3.new(0, 4, 0), Vector3.new(0, 4, -20))) return 1")
        time.sleep(1.2)
        g.client("for _, c in workspace.Coins:GetDescendants() do if c:IsA('BasePart') and (c.Position - Vector3.new(0, 4, 0)).Magnitude < 16 then c.LocalTransparencyModifier = 1 end end return true")  # no coin in front of the pet
        g.shot(f"4-{pet}", "--look-at", "0,3,3", "--from", "9,6,-3" if k % 2 else "-9,6,-3", "--no-ui")
    match = PET_SEEN + "return matching(%s, %s, 60)" % (json.dumps(who), "game:GetService('HttpService'):JSONDecode(" + json.dumps(json.dumps(signs["dragon"])) + ")")
    g.server('me().Character.Humanoid:MoveTo(Vector3.new(70, 0, 0)) return 1')
    time.sleep(1.8)
    behind.append(g.client(match))
    g.s.rbx("sc", "-p", 1, "-o", str(g.out / "5-running.png"), "--no-settle", raw=True)
    g.server("me().Character.Humanoid:MoveTo(root(me()).Position) return 1")
    time.sleep(1.5)
    behind.append(g.client(match))
    r.mark("p5a", share(x["parts"] > 0 and x["behind"] and x["away"] <= 15 for x in behind), [{k: x.get(k) for k in ("parts", "away", "behind")} for x in behind])
    g.server("me().Character.Humanoid.Health = 0 return true")
    g.server("local old = me().Character local t0 = os.clock() while (me().Character == old or not root(me())) and os.clock() - t0 < 12 do task.wait() end task.wait(1.5) return true", timeout=20)
    after = g.client(match)
    r.mark("p5c", after["parts"] >= max(1, len(signs["dragon"]) - 1), {"parts": after["parts"], "of": len(signs["dragon"])})
    g.server(PARK + "return 1")
    g.stop()

    g.start(ready=GAME_READY, device="iPhone 14")
    after = g.client(match.replace("return matching", "task.wait(1) return matching"), timeout=20)
    r.mark("p6b", after["parts"] >= max(1, len(signs["dragon"]) - 1), {"parts": after["parts"], "of": len(signs["dragon"])})
    g.server(PARK + "return 1")
    button = g.client(OPENER.replace("WORD", "pets"))
    open_pets(g.s)
    g.shot("6-phone")
    whole = g.client(WHOLE)
    r.mark("p1d", share([button and button["whole"], whole and all(x[0] for x in whole)]), {"button": button, "shop": whole})
    kept = []
    for pet in ("dog", "cat"):
        set_money(g, 5000)
        kept.append(equip(g, pet) == TIMES[pet])
    r.mark("p6a", share(kept) == 1, kept)
    g.stop()

    g.start(ready=GAME_READY, device=PC)
    set_money(g, 500)
    works = shop_works(g)
    r.mark("p8b", same and all(works.values()), {**seen, **works})
    g.stop()

    seed(g, {-1: g.saves[next(iter(g.saves))].get(f"player_{who_id}")})
    g.start(players=2, device=None, ready=GAME_READY, wait=4)
    code = PET_SEEN + "return matching('Player1', game:GetService('HttpService'):JSONDecode(" + json.dumps(json.dumps(signs["cat"])) + "), 25)"
    names = [g.client("return player.Name", n) for n in (1, 2)]
    views = [g.client(code, n)["parts"] for n in (1, 2)]
    mine, other = views if names[0] == "Player1" else views[::-1]
    if signs["cat"] and mine < len(signs["cat"]) - 1:
        raise RuntimeError(f"player 1 has no pet out in the test with two players, so it says nothing: {names} {views} of {len(signs['cat'])}")
    r.mark("p5b", other >= max(1, len(signs["cat"]) - 1), {"parts": len(signs["cat"]), "the owner sees": mine, "the other player sees": other})
    g.stop()
