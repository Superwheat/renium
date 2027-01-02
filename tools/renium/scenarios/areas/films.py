"""Films of a Studio or a client: how long they are, what they show when, what they tell of it, and the
sounds in them (matrix/files.md, FILM rows)."""

from __future__ import annotations

import ctypes
import os
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from run import HEADLESS, Context, Scenario, ScenarioSkip

from areas.looks import WALK, _blue, _pixels, _played, _red, _size, _stop
from areas.play import needs_sound_output

# A wall in front of the camera that fills the picture, and the camera on it.
WALL = (
    "local w = Instance.new('Part') w.Name = 'Wall' w.Anchored = true w.Size = Vector3.new(300, 200, 1) w.Position = Vector3.new(0, 900, 0) "
    "w.Material = Enum.Material.Neon w.Color = Color3.new(1, 0, 0) w.Parent = workspace "
)
HELD_CAMERA = (
    "local c = workspace.CurrentCamera c.CameraType = Enum.CameraType.Scriptable c.CFrame = CFrame.lookAt(Vector3.new(0, 900, 60), Vector3.new(0, 900, 0)) return true"
)


def _client(ctx: Context, code: str, player: str = "1"):
    return ctx.rbx("lc", code, player, timeout=60).get("results")[0]


def _ended(ctx: Context, *args: str):
    return ctx.rbx("re", *args, timeout=180)


def _most(rows) -> tuple[int, int, int]:
    """The color that most of a sheet has, without the gray around its pictures and its letters."""
    colors = Counter(pixel for row in rows for pixel in row if max(pixel) - min(pixel) > 30)
    return colors.most_common(1)[0][0] if colors else (0, 0, 0)


def _middle(ctx: Context, film: Path, *at: str):
    """What the middle of one moment of a film shows."""
    picture = ctx.root / "moment.png"
    ctx.rbx("rf", str(film), *at, "--crop", "0.45,0.45,0.1,0.1", "-o", str(picture), timeout=60)
    return _most(_pixels(picture))


def moments_by_the_game_clock(ctx: Context):
    """FILM-101: a film is as long as what it shows, tells by gameTime when it ran, and shows at --at-game and
    --at-ms what was there at that time; re takes the same choices, and one without a film behind it is told."""
    _played(ctx)
    try:
        ctx.rbx("l", "--server", WALL + "return true", timeout=60)
        _client(ctx, HELD_CAMERA)
        film = ctx.root / "clock.mp4"
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(film), timeout=120)
        began = time.monotonic()
        time.sleep(2)
        changed = _client(ctx, "workspace.Wall.Color = Color3.new(0, 0, 1) return workspace:GetServerTimeNow()")
        time.sleep(2)
        ended = _ended(ctx, "--at-ms", "0,500", "-o", str(ctx.root / "sheet.png"))
        took = 1000 * (time.monotonic() - began)
        ctx.expect(3900 < ended.get("durationMs") < took + 600, f"{took:.0f} ms passed: {ended.json}")
        ctx.expect(len(ended.pointer("/review/frames")) == 2 and _size(ctx.root / "sheet.png")[0] > 300, f"re --at-ms: {ended.get('review')}")
        first, last = ended.get("gameTime")
        ctx.expect(first < changed < last and abs(1000 * (last - first) - ended.get("durationMs")) < 120, f"gameTime {first} to {last}, changed at {changed}")
        for off, right in ((-0.3, _red), (0.3, _blue)):
            pixel = _middle(ctx, film, "--at-game", str(changed + off))
            ctx.expect(right(pixel), f"{off} s beside the change: {pixel}")
        told = str(ctx.rbx("rf", str(film), timeout=60).json)
        ctx.expect("gameTime" in told and ended.get("level") is not None and "level" in told, f"rf tells the same: {told[:600]}")
        ctx.expect(ctx.rbx("rf", str(film), "--at-game", str(last + 100), ok=False, timeout=60).error, "a time after the film")
        listed = ctx.rbx("rf", str(film), "--frames", ",".join(str(n) for n in range(1, 31)), timeout=60)
        ctx.expect(len(listed.get("frames") or []) == 30, f"thirty frames: {str(listed.json)[:400]}")
        four = ctx.rbx("rf", *[str(film)] * 4, "--at-ms", "100,3000", timeout=60)
        ctx.expect(Path(str(four.get("path"))).is_file(), f"four films side by side: {str(four.json)[:400]}")
        ctx.expect(ctx.rbx("rf", *[str(film)] * 5, ok=False, timeout=60).error, "five films")
    finally:
        _stop(ctx)


def what_changes_at_once(ctx: Context):
    """FILM-102: jumps names with its second and area what vanishes at once among things that move, the largest 8
    first and the rest with --jumps 2; what only moves is not named, and a client that stood still is told in
    gaps without making the film longer."""
    _played(ctx)
    try:
        ctx.rbx("l", "--server", WALL + "w.Color = Color3.new(0.1, 0.1, 0.1) return true", timeout=60)
        _client(ctx, HELD_CAMERA)
        quiet = ctx.root / "quiet.mp4"
        swarm = (
            "local f = Instance.new('Folder') f.Name = 'Swarm' f.Parent = workspace for i = 1, 12 do local p = Instance.new('Part') p.Name = 'S' .. i p.Anchored = true p.Size = Vector3.new(5, 5, 1) p.Material = Enum.Material.Neon p.Color = Color3.new(1, 1, 0) p.Parent = f end "
            "local began, turn = os.clock(), 0 while os.clock() - began < {seconds} do local t = os.clock() - began turn += 1 / 30 for i = 1, 12 do local p = f:FindFirstChild('S' .. i) if p then p.Position = Vector3.new(-44 + (i - 1) % 6 * 17 + math.sin(turn + i) * 2, if i > 6 then 912 else 890, 4) {vanish} end end task.wait() end f:Destroy() return true"
        )
        ctx.rbx("lc", "--detach", "quiet", swarm.replace("{seconds}", "6").replace("{vanish}", ""), "1", timeout=60)
        time.sleep(1)
        ctx.rbx("rs", "-p", "1", "--size", "640x360", "--fps", "30", "--level", "3", "--max-seconds", "3", "-o", str(quiet), timeout=120)
        time.sleep(3.2)
        calm = _ended(ctx)
        ctx.expect(not calm.get("jumps"), f"only moving: {calm.get('jumps')}")
        time.sleep(3)
        film = ctx.root / "jumps.mp4"
        vanish = "if _G.filmed and os.clock() - _G.filmed > i * 0.3 then p:Destroy() end"
        ctx.rbx("lc", "--detach", "swarm", swarm.replace("{seconds}", "12").replace("{vanish}", vanish), "1", timeout=60)
        ctx.rbx("rs", "-p", "1", "--size", "640x360", "--fps", "30", "--level", "3", "--max-seconds", "6", "-o", str(film), timeout=120)
        _client(ctx, "_G.filmed = os.clock() return true")
        time.sleep(6.2)
        ended = _ended(ctx)
        jumps = ended.get("jumps") or []
        ctx.expect(len(jumps) == 9 and "--jumps 2" in jumps[-1] and Path(str(ended.get("jumpsPicture"))).is_file(), f"what vanishes: {jumps}")
        rest = ctx.rbx("rf", str(film), "--jumps", "2", timeout=60).get("jumps") or []
        ctx.expect(len(rest) >= 2 and not set(rest) & set(jumps), f"the next ones: {rest}")
        stood = ctx.root / "stood.mp4"
        ctx.rbx("lc", "--detach", "stand", "task.wait(1.5) local t = os.clock() while os.clock() - t < 1.2 do end return true", "1", timeout=60)
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(stood), timeout=120)
        began = time.monotonic()
        time.sleep(4)
        told = _ended(ctx, "--no-review")
        took = 1000 * (time.monotonic() - began)
        ctx.expect("without a new picture" in str(told.get("gaps")), f"gaps: {told.json}")
        ctx.expect(told.get("durationMs") < took + 300, f"{took:.0f} ms passed: {told.json}")
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(ctx.root / "late.mp4"), timeout=120)
        ctx.rbx("lc", "--detach", "halt", "task.wait(0.5) local t = os.clock() while os.clock() - t < 4 do end return true", "1", timeout=60)
        time.sleep(1.5)
        late = _ended(ctx, "--no-review")
        ctx.expect(late.seconds < 10 and late.get("durationMs") < 4000, f"ended in {late.seconds:.1f} s while the client drew nothing: {late.json}")
    finally:
        _stop(ctx)


def film_ends_with_its_play(ctx: Context):
    """FILM-103: a client's film that nobody ended ends with its Play; the next rs begins without re and names
    where the last one is, and re still gives one after the stop."""
    _played(ctx)
    try:
        kept = ctx.root / "kept.mp4"
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(kept), timeout=120)
        time.sleep(1.5)
        _stop(ctx)
        ended = _ended(ctx)
        ctx.expect(kept.is_file() and 1000 < ended.get("durationMs") < 20000, f"re after the stop: {ended.json}")
        _played(ctx)
        lost = ctx.root / "lost.mp4"
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(lost), timeout=120)
        time.sleep(1)
        _stop(ctx)
        _played(ctx)
        started = ctx.rbx("rs", "-p", "1", "--size", "320x180", "--max-seconds", "1", "-o", str(ctx.root / "next.mp4"), timeout=120)
        ctx.expect("nobody ended" in str(started.get("note")) and "lost.mp4" in str(started.get("note")) and lost.is_file(), f"the film before: {started.json}")
        time.sleep(2)
        third = ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(ctx.root / "third.mp4"), timeout=120)
        ctx.expect("next.mp4" in str(third.get("note")), f"a film at its end does not hold the next one up: {third.json}")
        _ended(ctx, "--no-review")
    finally:
        ctx.rbx("re", "--no-review", ok=None, timeout=60)
        _stop(ctx)


def films_of_two_clients(ctx: Context):
    """FILM-104: two clients are filmed at once; re without an id names both, one with an id ends that one
    alone, and each film, and pictures taken at once meanwhile, show their own client."""
    _played(ctx, "-p", "2")
    try:
        films = []
        for player, color in (("1", "1, 0, 0"), ("2", "0, 0, 1")):
            _client(ctx, WALL + f"w.Color = Color3.new({color}) " + HELD_CAMERA, player)
            film = ctx.root / f"p{player}.mp4"
            films.append((film, ctx.rbx("rs", "-p", player, "--size", "320x180", "-o", str(film), timeout=120).get("recordingId")))
        with ThreadPoolExecutor(2) as pool:
            shots = [pool.submit(ctx.rbx, "sc", "-p", player, "--size", "64x36", "-o", str(ctx.root / f"s{player}.png"), timeout=60) for player in ("1", "2")]
            for shot in shots:
                shot.result()
        ctx.expect(_red(_pixels(ctx.root / "s1.png")[18][32]) and _blue(_pixels(ctx.root / "s2.png")[18][32]), "a picture of each at the same moment")
        time.sleep(1)
        both = ctx.rbx("re", ok=False, timeout=60).error
        ctx.expect(all(name in both for _, name in films), f"re without an id: {both}")
        ctx.rbx("re", films[0][1], "--no-review", timeout=60)
        left = _ended(ctx, "--no-review")
        ctx.expect(str(left.get("path")).endswith("p2.mp4"), f"the one that is left: {left.json}")
        for (film, _), right in zip(films, (_red, _blue)):
            pixel = _middle(ctx, film, "--at-ms", "1000")
            ctx.expect(right(pixel), f"{film.name} shows {pixel}")
    finally:
        _stop(ctx)


def film_through_a_play(ctx: Context):
    """FILM-105: a film of Studio goes on through the start and the stop of a Play, at one size, and stays on
    the 3D view; the picture of Studio has the same view."""
    ctx.open_studio()
    film = ctx.root / "through.mp4"
    ctx.luau(WALL + "local c = workspace.CurrentCamera c.CFrame, c.Focus = CFrame.lookAt(Vector3.new(0, 900, 60), Vector3.new(0, 900, 0)), CFrame.new(0, 900, 0) return true")
    ctx.rbx("rs", "--studio", "-o", str(film), "--max-seconds", "90", timeout=120)
    began = time.monotonic()
    time.sleep(1)
    _played(ctx)
    time.sleep(1)
    _stop(ctx)
    time.sleep(1)
    took = 1000 * (time.monotonic() - began)
    ended = _ended(ctx)
    most = 1000 * (time.monotonic() - began)
    ctx.expect(took - 2000 < ended.get("durationMs") < most + 600 and ended.get("frames") > 30, f"{took:.0f} ms passed: {ended.json}")
    for at in (200, ended.get("durationMs") - 300):
        pixel = _middle(ctx, film, "--at-ms", str(at))
        ctx.expect(_red(pixel), f"at {at} ms: {pixel}")
    shot = ctx.root / "studio.png"
    ctx.rbx("sc", "--studio", "--size", "64x36", "-o", str(shot), timeout=60)
    rows = _pixels(shot)
    ctx.expect(all(_red(rows[y][x]) for y in (1, 34) for x in (1, 62)), f"the 3D view alone: {[rows[y][x] for y in (1, 34) for x in (1, 62)]}")


def film_that_follows(ctx: Context):
    """FILM-106: rs --look-at keeps a thing that moves in the picture, at the size asked for, without moving the
    player's camera, --no-ui leaves the interface out of a film, and --quality sets how much
    of the picture the file keeps."""
    _played(ctx)
    try:
        mover = (
            "local p = Instance.new('Part') p.Name = 'Runner' p.Anchored = true p.Size = Vector3.new(12, 12, 12) p.Material = Enum.Material.Neon p.Color = Color3.new(1, 0, 0) p.Position = Vector3.new(0, 700, 0) p.Parent = workspace "
            "local began = os.clock() while os.clock() - began < 30 do p.Position = Vector3.new((os.clock() - began) * 40, 700, 0) task.wait() end"
        )
        ctx.rbx("lc", "--detach", "mover", mover, "1", timeout=60)
        camera = "game:GetService('RunService').Heartbeat:Wait() local c = workspace.CurrentCamera.CFrame.Position return { c.X, c.Y, c.Z }"
        before, film = None, ctx.root / "runner.mp4"
        for _ in range(20):
            last, before = before, _client(ctx, camera)
            if last and all(abs(a - b) < 0.05 for a, b in zip(last, before)):
                break
            time.sleep(0.3)
        ctx.rbx("rs", "-p", "1", "--look-at", "Workspace.Runner", "--no-ui", "--size", "1080x1920", "-o", str(film), timeout=120)
        during = _client(ctx, camera)
        time.sleep(2.5)
        ended = _ended(ctx, "--no-review")
        ctx.expect(all(abs(a - b) < 1 for a, b in zip(before, during)), f"the player's camera: {before} {during}")
        ctx.expect([ended.get("width"), ended.get("height")] == [1080, 1920], f"the size: {ended.json}")
        for at in (200, 1200, 2200):
            pixel = _middle(ctx, film, "--at-ms", str(at))
            ctx.expect(_red(pixel), f"the runner at {at} ms: {pixel}")
        detail = (
            "local colors = Random.new(1) for x = -20, 20 do for z = -20, 20 do local p = Instance.new('Part') p.Anchored = true p.Size = Vector3.new(1, colors:NextNumber(0.5, 2), 1) p.Position = Vector3.new(x, 1, z) "
            "p.Color = Color3.new(colors:NextNumber(), colors:NextNumber(), colors:NextNumber()) p.Parent = workspace end end return true"
        )
        _client(ctx, detail)
        sizes = []
        for quality in ("1", "50", "95"):
            clip = ctx.root / f"q{quality}.mp4"
            ctx.rbx("rs", "-p", "1", "--from", "0,40,60", "--look-at", "0,0,0", "--quality", quality, "--size", "1280x720", "--max-seconds", "1", "--no-audio", "-o", str(clip), timeout=120)
            time.sleep(1.2)
            _ended(ctx, "--no-review")
            sizes.append(clip.stat().st_size)
        ctx.expect(sizes == sorted(sizes) and sizes[-1] > 1.5 * sizes[0], f"bytes at --quality 1, 50 and 95: {sizes}")
    finally:
        _stop(ctx)


def input_and_what_it_shows(ctx: Context):
    """FILM-107: inp --frames-ms shows a client after an input, cut by --crop, --profile tells frame times around
    it, --failure-shot shows why one failed, a point names what it hit, and wait gives a value and a picture."""
    ctx.open_studio()
    ctx.luau(
        "local s = Instance.new('ScreenGui') s.Name = 'Shop' s.ResetOnSpawn = false s.IgnoreGuiInset = true local b = Instance.new('TextButton') b.Name = 'Buy' b.Text = 'Buy' b.Size = UDim2.fromOffset(200, 100) b.Position = UDim2.fromOffset(200, 150) b.BackgroundColor3 = Color3.new(1, 0, 0) b.AutoButtonColor = false b.TextTransparency = 1 b.BorderSizePixel = 0 b.Parent = s "
        "local c = Instance.new('LocalScript') c.Source = [[script.Parent.Buy.Activated:Connect(function() script.Parent.Buy.BackgroundColor3 = Color3.new(0, 0, 1) end)]] c.Parent = s s.Parent = game.StarterGui return true"
    )
    _played(ctx)
    try:
        ctx.rbx("wait", "-p", "1", "Shop.Buy", timeout=60)
        pressed = ctx.rbx("inp", "-p", "1", "click", "Shop.Buy", "--frames-ms", "0,600", "--crop", "210,160,40,40", timeout=120)
        sheet = Path(str(pressed.pointer("/framesReview/path")))
        rows = _pixels(sheet)
        first, second = (_most([row[start : start + len(row) // 2] for row in rows]) for start in (0, len(rows[0]) // 2))
        ctx.expect(_red(first) and _blue(second), f"red before it was pressed, blue after: {first} {second}, {pressed.json}")
        timed = ctx.rbx("inp", "-p", "1", "click", "300,200", "--profile", "1", timeout=120)
        ctx.expect("Buy" in str(timed.get("hits")) and timed.get("profile"), f"--profile and what was hit: {timed.json}")
        failed = ctx.root / "failed.png"
        ctx.rbx("inp", "-p", "1", "click", "Shop.Nope", "--failure-shot", str(failed), ok=False, timeout=120)
        ctx.expect(failed.is_file() and _size(failed)[0] > 200, "--failure-shot")
        ctx.rbx("l", "--server", "--detach", "later", "task.wait(2) workspace:SetAttribute('Ready', 7)", timeout=60)
        shot = ctx.root / "ready.png"
        met = ctx.rbx("wait", "workspace:GetAttribute('Ready')", "--result", "return workspace:GetAttribute('Ready') + 1", "--shot", str(shot), timeout=60)
        ctx.expect("8" in str(met.get("result")) and shot.is_file(), f"wait --result --shot: {met.json}")
    finally:
        _stop(ctx)


def sounds_of_a_film(ctx: Context):
    """FILM-108: re lists the sounds that played with when and how loud, names two that play the same at once,
    and --no-audio leaves the sound out; a sound file is told without Studio."""
    needs_sound_output()
    _played(ctx)
    try:
        ctx.rbx("l", "--server", (
            "local at = workspace:GetServerTimeNow() for _, name in { 'Ping', 'Twin', 'Twin2' } do local s = Instance.new('Sound') s.Name = name s.SoundId = if name == 'Ping' then 'rbxasset://sounds/electronicpingshort.wav' else 'rbxasset://sounds/bass.wav' s.Volume = 1 s.Parent = workspace end return true"
        ), timeout=60)
        time.sleep(2)
        film = ctx.root / "sound.mp4"
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "-o", str(film), timeout=120)
        time.sleep(1)
        _client(ctx, "workspace.Ping:Play() task.wait(1) workspace.Twin:Play() workspace.Twin2:Play() return true")
        time.sleep(1.5)
        ended = _ended(ctx)
        ctx.expect("Ping" in str(ended.get("sounds")) and "Twin" in str(ended.get("sounds")), f"what played: {str(ended.json)[:1100]}")
        hits = ended.pointer("/heard/hits") or []
        ctx.expect(ended.get("audio") is True and len(hits) == 2 and 0.85 < hits[1] - hits[0] < 1.15, f"both are in the film, a second apart: {ended.get('heard')}")
        ctx.expect("Twin" in str(ended.get("soundsWrong")), f"two at once: {ended.get('soundsWrong')}")
        ctx.rbx("rs", "-p", "1", "--size", "320x180", "--no-audio", "--max-seconds", "1", "-o", str(ctx.root / "mute.mp4"), timeout=120)
        time.sleep(1.5)
        mute = _ended(ctx, "--no-review")
        ctx.expect(mute.get("audio") is False, f"--no-audio: {mute.json}")
    finally:
        _stop(ctx)


def film_of_an_animation(ctx: Context):
    """FILM-109: rs --look-at R15 --play films an animation that was never uploaded as it runs, from its begin, re
    tells how it moves, and nothing of the rig stays."""
    ctx.open_studio()
    count = "return #workspace:GetChildren()"
    ctx.luau(WALK.replace("{end}", "30"))
    before, film = ctx.luau(count), ctx.root / "walk.mp4"
    ctx.rbx("rs", "--studio", "--look-at", "R15", "--play", "ServerStorage.Walk", "--size", "640x360", "-o", str(film), timeout=180)
    time.sleep(2.2)
    ended = _ended(ctx)
    ctx.expect(ended.get("motion"), f"how it moves: {str(ended.json)[:900]}")
    poses = []
    for at in ("100", "600"):
        picture = ctx.root / f"pose{at}.png"
        ctx.rbx("rf", str(film), "--at-ms", at, "-o", str(picture), timeout=60)
        poses.append([pixel for row in _pixels(picture) for pixel in row])
    other = sum(max(abs(a - b) for a, b in zip(*pair)) > 40 for pair in zip(*poses)) / len(poses[0])
    ctx.expect(other > 0.002, f"share of the picture that differs half a second later: {other:.4f}")
    ctx.expect(ctx.luau(count) == before, "nothing of it stays in Workspace")


def film_put_where_re_says(ctx: Context):
    """FILM-110: re -o FILE.mp4 puts the film there, in a folder that is made for it, and rf reads it with the time
    of its game; an ending that is no film and no picture is refused and the recording goes on."""
    _played(ctx)
    try:
        for more in ((), ("--no-review",)):
            film = ctx.root / "clips" / f"film{len(more)}.mp4"
            ctx.rbx("rs", "-p", "1", "--size", "320x180", timeout=120)
            time.sleep(1)
            ctx.expect_in("goes on", ctx.rbx("re", "-o", str(film.with_suffix(".mov")), ok=False, timeout=60).error, "another ending")
            ended = _ended(ctx, "-o", str(film), *more)
            ctx.expect(film.is_file() and Path(ended.get("path")) == film and not ended.get("reviewError"), f"re -o: {ended.json}")
            read = ctx.rbx("rf", str(film), timeout=60)
            ctx.expect(read.get("gameTime") and read.get("gameTime") == ended.get("gameTime"), f"the film there: {read.json}")
    finally:
        ctx.rbx("re", "--no-review", ok=None, timeout=60)
        _stop(ctx)


def moves_as_in_the_game(ctx: Context):
    """FILM-111: what moves evenly in the game does so in a film: its pictures are equally far apart in the
    game's time, however many the game could draw, and re says nothing of uneven ones. With 30 a second also
    a computer without a graphics card keeps up."""
    _played(ctx)
    try:
        # The bar crosses the picture once a second, so where it stands tells the time within a second.
        bar = (
            "local g = Instance.new('ScreenGui') g.IgnoreGuiInset = true g.DisplayOrder = 1000 g.Parent = game.Players.LocalPlayer.PlayerGui "
            "local back = Instance.new('Frame') back.Size = UDim2.fromScale(1, 1) back.BackgroundColor3 = Color3.new() back.BorderSizePixel = 0 back.Parent = g "
            "local b = Instance.new('Frame') b.Size = UDim2.new(0, 40, 1, 0) b.BackgroundColor3 = Color3.new(1, 1, 1) b.BorderSizePixel = 0 b.Parent = back "
            "game:GetService('RunService').PreRender:Connect(function() b.Position = UDim2.fromScale(os.clock() % 1, 0) end) return true"
        )
        _client(ctx, bar)

        def filmed(film: Path) -> tuple[bool, str]:
            ctx.rbx("rs", "-p", "1", "--size", "1280x360", "--fps", "30", "--level", "1", "--max-seconds", "4", "-o", str(film), timeout=120)
            time.sleep(4.2)
            ended = _ended(ctx, "--no-review")

            def at(frame: int) -> float:
                picture = film.with_name(f"{film.stem}-{frame}.png")
                ctx.rbx("rf", str(film), "--frame", str(frame), "--crop", "0,0.5,1,0.05", "-o", str(picture), timeout=60)
                row = [sum(pixel) > 380 for pixel in _pixels(picture)[2]]
                return next(x for x in range(len(row)) if row[x] and not row[x - 1]) / len(row)

            with ThreadPoolExecutor(4) as pool:
                places = list(pool.map(at, range(50, 90)))
            apart = [round(1000 * ((after - before) % 1), 1) for before, after in zip(places, places[1:])]
            uneven = [one for one in apart if abs(one - 1000 / 30) > 5]
            return len(uneven) <= 4 and ended.get("uneven") is None, f"ms of the game between two pictures: {apart}, {ended.json}"

        # A computer that is busy with something else may hold one of them up.
        told = []
        while len(told) < 3:
            is_even, said = filmed(ctx.root / f"bar{len(told)}.mp4")
            told.append(said)
            if is_even:
                return
        ctx.expect(False, f"{told}")
    finally:
        _stop(ctx)


def _window(pid: int) -> tuple[bool, tuple]:
    """Whether a process has the focus, and where the largest of its windows stands."""
    if os.name != "nt":
        return False, ()
    user, number, places = ctypes.WinDLL("user32"), ctypes.c_ulong(), []
    user.GetForegroundWindow.restype = ctypes.c_void_p

    def owner(window) -> int:
        user.GetWindowThreadProcessId(ctypes.c_void_p(window), ctypes.byref(number))
        return number.value

    @ctypes.WINFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)
    def visit(window, _):
        if user.IsWindowVisible(ctypes.c_void_p(window)) and owner(window) == pid:
            place = (ctypes.c_long * 4)()
            user.GetWindowRect(ctypes.c_void_p(window), place)
            places.append(tuple(place))
        return 1

    user.EnumWindows(visit, None)
    return owner(user.GetForegroundWindow()) == pid, max(places, key=lambda at: (at[2] - at[0]) * (at[3] - at[1]))


def film_in_the_background(ctx: Context):
    """PLAY-107: a film of a Studio in the background has the frames that were asked for, in Edit and in a test, and
    nearly each shows something new, though Studio draws one frame in four there by itself. Filming leaves the focus
    and the window alone."""
    if HEADLESS:
        raise ScenarioSkip("this Studio has no window")
    pid = ctx.open_studio().get("pid")
    motion = (
        "local c, p = workspace.CurrentCamera, Instance.new('Part') p.Anchored, p.Size, p.Parent = true, Vector3.new(8, 8, 2), workspace c.CameraType = Enum.CameraType.Scriptable "
        "c.CFrame = CFrame.lookAt(Vector3.new(0, 908, 25), Vector3.new(0, 904, 0)) local began = os.clock() while os.clock() - began < 4 do local t = os.clock() - began "
        "p.CFrame = CFrame.new(math.sin(t * 3) * 6, 904, 0) * CFrame.Angles(t, t * 2, 0) p.Color = Color3.fromHSV(t * 0.17 % 1, 1, 1) task.wait() end p:Destroy() c.CameraType = Enum.CameraType.Custom return true"
    )

    def filmed(name: str, *of: str):
        film, before = ctx.root / f"{name}.mp4", _window(pid)
        ctx.expect(not before[0], "Studio is in the background")
        ctx.rbx("rs", *of, "--fps", "30", "--max-seconds", "4", "-o", str(film), timeout=120)
        with ThreadPoolExecutor(1) as pool:
            moving = pool.submit(ctx.rbx, *(["lc", motion, "1"] if name == "test" else ["l", "--edit", motion]), timeout=60)
            while not moving.done():
                ctx.expect(_window(pid) == before, f"{name}: the window was {before} and is {_window(pid)}")
                time.sleep(0.05)
            moving.result()
        ended = _ended(ctx, "--no-review")
        ctx.expect(ended.get("achievedFps") > 27 and ended.get("durationMs") > 3500 and not any(ended.get(key) for key in ("throttled", "captureFallback", "resizedFrames")), f"{name}: {ended.json}")

        def picture(frame: int) -> bytes:
            shown = ctx.root / f"{name}{frame}.png"
            ctx.rbx("rf", str(film), "--frame", str(frame), "--crop", "0.25,0.25,0.5,0.5", "-o", str(shown), timeout=60)
            return shown.read_bytes()

        with ThreadPoolExecutor(4) as pool:
            pictures = len(set(pool.map(picture, range(40, 60))))
        ctx.expect(pictures >= 16, f"{name}: {pictures} different pictures in 20 frames")

    filmed("edit", "--studio")
    _played(ctx)
    try:
        filmed("test", "-p", "1")
    finally:
        _stop(ctx)


def motion_that_jerks(ctx: Context) -> None:
    """FILM-112: jumps names where things jerk back while they move, with the area, and says nothing of the same
    things while they go on."""
    _played(ctx)
    try:
        # Every 51st frame, so that a film of every second one has some of the jerks wherever it begins.
        things = (
            "local g = Instance.new('ScreenGui') g.IgnoreGuiInset = true g.DisplayOrder = 1000 g.Parent = game.Players.LocalPlayer.PlayerGui "
            "local back = Instance.new('Frame') back.Size = UDim2.fromScale(1, 1) back.BackgroundColor3 = Color3.fromRGB(30, 30, 40) back.BorderSizePixel = 0 back.Parent = g "
            "local function thing(x, y, light) local f = Instance.new('Frame') f.Size = UDim2.fromScale(0.008, 0.014) f.Position = UDim2.fromScale(x, y) "
            "f.BackgroundColor3 = Color3.fromRGB(light, light, light) f.BorderSizePixel = 0 f.Parent = back return f end "
            "for i = 0, 119 do thing(0.03 + i % 15 * 0.065 + i // 15 % 2 * 0.02, 0.05 + i // 15 * 0.12, 130) end "
            "local go = {} for i = 0, 27 do go[i] = thing(0, 0.11 + i % 7 * 0.12, 250) end "
            "local n, late = 0, { [25] = 2, [26] = 4, [27] = 3 } "
            "game:GetService('RunService').PreRender:Connect(function() n += 1 local at = n - (_G.jerks and late[n % 51] or 0) "
            "for i, f in go do f.Position = UDim2.fromScale((i // 7 * 0.25 + i % 7 * 0.03 + at * 0.0025) % 1, f.Position.Y.Scale) end end) return true"
        )
        _client(ctx, things)
        told = {}
        for jerks in ("false", "true"):
            _client(ctx, f"_G.jerks = {jerks} return true")
            ctx.rbx("rs", "-p", "1", "--size", "1280x720", "--fps", "30", "--level", "1", "--max-seconds", "5", "-o", str(ctx.root / f"{jerks}.mp4"), timeout=120)
            time.sleep(5.2)
            lines = _ended(ctx, "--no-review").get("jumps") or []
            told[jerks] = [line for line in lines if any(word in line for word in ("jerks", "turns", "start"))]
        ctx.expect(told["false"] == [], f"things that go on: {told['false']}")
        ctx.expect(any("jerks back" in line for line in told["true"]), f"things that jerk back: {told['true']}")
    finally:
        _stop(ctx)


SCENARIOS = [
    Scenario("FILM-101", "moments by the game's clock", "small", moments_by_the_game_clock),
    Scenario("FILM-102", "what changes at once", "small", what_changes_at_once),
    Scenario("FILM-103", "film ends with its Play", "small", film_ends_with_its_play),
    Scenario("FILM-104", "films of two clients", "small", films_of_two_clients),
    Scenario("FILM-105", "film through a Play", "small", film_through_a_play),
    Scenario("FILM-106", "film that follows", "small", film_that_follows),
    Scenario("FILM-107", "input and what it shows", "small", input_and_what_it_shows, exclusive=True),
    Scenario("FILM-108", "sounds of a film", "small", sounds_of_a_film),
    Scenario("FILM-109", "film of an animation", "small", film_of_an_animation),
    Scenario("FILM-110", "film put where re says", "small", film_put_where_re_says),
    Scenario("FILM-111", "a film moves as the game does", "small", moves_as_in_the_game),
    Scenario("FILM-112", "motion that jerks", "small", motion_that_jerks),
    Scenario("PLAY-107", "film in the background", "small", film_in_the_background, exclusive=True),
]
