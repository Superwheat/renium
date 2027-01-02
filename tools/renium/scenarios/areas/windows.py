"""Windows, focus and pointer on Windows (matrix/windows.md).

Somebody works in a window of their own while Studio opens, tests run and an agent uses them: that
window stays in front, and the pointer stays where it is. The system's own pointer is moved only
where RENIUM_SCENARIO_POINTER says that nobody sits at this computer: 1, or the port of a program
that moves it where this user may not.
"""

from __future__ import annotations

import ctypes
import json
import os
import socket
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from ctypes import wintypes

from areas.films import _ended, _middle, _red
from areas.lifecycle import _scratch_home
from areas.play import _own_test_windows, _play, _poll, _stop
from run import HEADLESS, RBX, Context, Scenario, ScenarioSkip

POINTER = int(os.environ.get("RENIUM_SCENARIO_POINTER") or 0)
ABOVE, BELOW, OWNER = 3, 2, 4  # GW_HWNDPREV, GW_HWNDNEXT, GW_OWNER
# A chunk that names the signal and times it gets every frame from Renium.
DRAWN = "local R, name = game:GetService('RunService'), 'RenderStepped' for _ = 1, 10 do R[name]:Wait() end local began, n = os.clock(), 0 while os.clock() - began < 1.5 do R[name]:Wait() n += 1 end return n / 1.5"
OWN_WORK = """
import ctypes as c, sys
from ctypes import wintypes as w
u = c.WinDLL("user32")
u.CreateWindowExW.restype = w.HWND
u.CreateWindowExW.argtypes = [w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD, *[c.c_int] * 4, w.HWND, w.HMENU, w.HINSTANCE, w.LPVOID]
window = u.CreateWindowExW(0, "STATIC", "own work", 0x10CF0000, 40, 40, 400, 220, None, None, None, None)
u.SetForegroundWindow(w.HWND(window))
print(window, flush=True)
message = w.MSG()
while u.GetMessageW(c.byref(message), None, 0, 0) > 0:
    u.DispatchMessageW(c.byref(message))
"""


def _user32():
    user = ctypes.WinDLL("user32", use_last_error=True)
    for name in ("GetForegroundWindow", "GetWindow", "GetTopWindow", "FindWindowExW"):
        getattr(user, name).restype = wintypes.HWND
    user.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
    for name in ("IsIconic", "IsZoomed", "IsWindowVisible"):
        getattr(user, name).argtypes = [wintypes.HWND]
    user.FindWindowExW.argtypes = [wintypes.HWND, wintypes.HWND, wintypes.LPCWSTR, wintypes.LPCWSTR]
    user.ShowWindowAsync.argtypes = [wintypes.HWND, ctypes.c_int]
    user.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    return user


class OwnWork:
    """A window of somebody who works beside Studio. It notes each window that comes to the front meanwhile, each
    console that shows, and each moment in which a game holds the pointer."""

    def __init__(self, ctx: Context):
        self.ctx, self.user = ctx, _user32()
        self.came, self.held, self.over = set(), 0, threading.Event()
        self.known = set(self.consoles())
        self.opened = set()

    def __enter__(self):
        self.process = subprocess.Popen([sys.executable, "-I", "-c", OWN_WORK], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
        self.window = int(self.process.stdout.readline())
        self.watch = threading.Thread(target=self._look)
        self.watch.start()
        return self

    def __exit__(self, *_):
        self.over.set()
        self.watch.join()
        self.process.kill()
        self.process.wait(timeout=30)
        self.process.stdout.close()

    def _look(self):
        before = self.user.GetForegroundWindow()
        area = wintypes.RECT()
        while not self.over.wait(0.005):
            window = self.user.GetForegroundWindow()
            if window and window != before:
                self.came.add((self.pid(window), self.title(window)))
            before = window
            self.user.GetClipCursor(ctypes.byref(area))
            self.opened |= {self.title(window) for window in self.consoles() if window not in self.known}
            self.held += area.right - area.left <= 2 and area.bottom - area.top <= 2

    def consoles(self):
        for name in ("ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS"):
            window = None
            while window := self.user.FindWindowExW(None, window, name, None):
                if self.user.IsWindowVisible(window):
                    yield window

    def pid(self, window) -> int:
        pid = wintypes.DWORD()
        self.user.GetWindowThreadProcessId(window, ctypes.byref(pid))
        return pid.value

    def title(self, window) -> str:
        text = ctypes.create_unicode_buffer(200)
        self.user.GetWindowTextW(wintypes.HWND(window), text, 200)
        return text.value

    def stack(self) -> list:
        """The windows that show, the one in front first."""
        windows, at = [], self.user.GetTopWindow(None)
        while at:
            if self.user.IsWindowVisible(at):
                windows.append(at)
            at = self.user.GetWindow(at, BELOW)
        return windows

    def studio(self, pid: int):
        """The main window of a Studio."""
        named = [w for w in self.stack() if self.pid(w) == pid and not self.user.GetWindow(w, OWNER) and self.title(w).endswith("Roblox Studio")]
        self.ctx.expect(len(named) == 1, f"main windows of Studio {pid}: {[self.title(w) for w in named]}")
        return named[0]

    def place(self, window) -> tuple:
        area = wintypes.RECT()
        self.user.GetWindowRect(wintypes.HWND(window), ctypes.byref(area))
        return area.left, area.top, area.right - area.left, area.bottom - area.top

    def drawn(self, pid: int, *player: str) -> float:
        """How many frames a second a Studio draws once its window had the focus and lost it, told by the messages
        that come with it. One that always stood behind draws them all."""
        for window in [w for w in self.stack() if self.pid(w) == pid and not self.user.GetWindow(w, OWNER)]:
            for message in (7, 8, 6, 28):  # WM_SETFOCUS, WM_KILLFOCUS, WM_ACTIVATE, WM_ACTIVATEAPP
                self.user.SendMessageTimeoutW(wintypes.HWND(window), message, 0, 0, 2, 5000, None)
        time.sleep(0.3)
        return self.ctx.rbx(*(("lc", DRAWN, *player) if player else ("l", "--edit", DRAWN)), timeout=60).get("results")[0]

    def undisturbed(self, pids, when: str):
        """None of these Studios came to the front, over this window, or took the pointer."""
        came = [(pid, title) for pid, title in self.came if pid in pids]
        self.ctx.expect(not came, f"{when}: Studio came to the front: {came}")
        stack = self.stack()
        over = [self.title(w) for w in stack[: stack.index(self.window)] if self.pid(w) in pids]
        self.ctx.expect(not over, f"{when}: over the own work: {over}")
        self.ctx.expect(self.held == 0, f"{when}: a game held the pointer")
        self.ctx.expect(not self.opened, f"{when}: a console window showed: {self.opened}")


def _edit(ctx: Context) -> int:
    """The process of this row's Studio."""
    return next(client["pid"] for client in ctx.rbx("status", timeout=60).get("clients") if client.get("role") == "edit")


def _studios(ctx: Context) -> set:
    """Those of its test as well."""
    return {_edit(ctx), *(client["pid"] for client in _own_test_windows(ctx, ctx.rbx("cs", timeout=60)))}


def _event(pid: int) -> str | None:
    """What a Studio with a test of Renium's knows of its game: whether somebody clicked into it."""
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenEventW.restype = wintypes.HANDLE
    event = kernel.OpenEventW(0x00100000, False, f"Local\\renium-test-{pid}")
    if not event:
        return None
    clicked = kernel.WaitForSingleObject(wintypes.HANDLE(event), 0) == 0
    kernel.CloseHandle(wintypes.HANDLE(event))
    return "clicked" if clicked else "untouched"


def studio_and_tests_stay_behind(ctx: Context):
    """WIN-001: Studio opens, a one-player and a two-player test start, run and end, and the window somebody works in
    stays in front and above all of them, with Studio as large as it was before and no console window."""
    ctx.open_studio()
    if HEADLESS:
        return
    with OwnWork(ctx) as work:
        before = work.user.IsZoomed(work.studio(_edit(ctx)))
        ctx.reopen_studio()
        edit = _edit(ctx)
        work.undisturbed({edit}, "Studio opened")
        ctx.expect(work.user.IsZoomed(work.studio(edit)) == before, "Studio opens as large as it was")
        try:
            ctx.write("src/StarterPlayer/StarterCharacterScripts/Look.client.luau", "game.Players.LocalPlayer.CameraMode = Enum.CameraMode.LockFirstPerson\n")
            ctx.rbx("ps", "--yes", timeout=120)
            for start in (("play", "-s"), ("play", "-s", "-p", "2")):
                ctx.rbx(*start, timeout=300)
                pids = _studios(ctx)
                time.sleep(1)
                work.undisturbed(pids, " ".join(start))
                ctx.rbx("play", "-x", timeout=120)
                work.undisturbed(pids, f"{' '.join(start)} ended")
        finally:
            ctx.rbx("play", "-x", ok=None, timeout=120)


def a_minimized_studio_answers(ctx: Context):
    """WIN-002: input and a picture of a test in a minimized Studio work, and its window comes back behind the one
    somebody works in."""
    ctx.open_studio()
    if HEADLESS:
        return
    with OwnWork(ctx) as work:
        try:
            ctx.rbx("play", "-s", timeout=300)
            pid = _edit(ctx)
            studio = work.studio(pid)
            picture = ctx.root.parent / f"{ctx.root.name}-minimized.png"
            ctx.rbx("lc", "game:GetService('UserInputService').InputBegan:Connect(function(input) if input.UserInputType == Enum.UserInputType.MouseButton1 then local at = input.Position + Vector3.new(0, game:GetService('GuiService'):GetGuiInset().Y) workspace:SetAttribute('Pressed', `{at.X // 1} {at.Y // 1}`) end end) return true", "1", timeout=60)
            for act in (("inp", "-p", "1", "click", "210,160"), ("sc", "-p", "1", "-o", str(picture))):
                work.user.ShowWindowAsync(studio, 7)  # SW_SHOWMINNOACTIVE
                deadline = time.monotonic() + 10
                while not work.user.IsIconic(studio) and time.monotonic() < deadline:
                    time.sleep(0.05)
                ctx.expect(work.user.IsIconic(studio), "the window is minimized")
                ctx.rbx(*act, timeout=60)
                work.undisturbed({pid}, f"{act[0]} in a minimized Studio")
            ctx.expect(picture.stat().st_size > 2000, "a picture of the game")
            picture.unlink()
            pressed = ctx.rbx("lc", "return workspace:GetAttribute('Pressed')", "1", timeout=60).get("results")
            ctx.expect(pressed == ["210 160"], f"the click came where it was sent: {pressed}")
        finally:
            ctx.rbx("play", "-x", ok=None, timeout=120)


def a_test_waits_for_a_click(ctx: Context):
    """WIN-003: in a test of Renium's the game gets the pointer only once somebody clicks into it, each test anew and
    from before its first script on, and nothing of that stays once it ends. Who only looked on then has the keys
    of the 3D view again."""
    ctx.open_studio()
    if HEADLESS:
        return
    ctx.write("src/StarterPlayer/StarterCharacterScripts/Look.client.luau", "game.Players.LocalPlayer.CameraMode = Enum.CameraMode.LockFirstPerson\n")
    ctx.write("src/ReplicatedFirst/Began.client.luau", "script:SetAttribute('At', DateTime.now().UnixTimestampMillis)\n")
    ctx.rbx("ps", "--yes", timeout=120)
    edit = _edit(ctx)
    ctx.expect(_event(edit) is None, "no test runs yet")
    withheld = []
    with OwnWork(ctx) as work:
        try:
            for _ in range(2):
                watch = threading.Thread(target=lambda: withheld.append(_poll(ctx, lambda: _event(edit) and time.time(), 60, 0.005)))
                watch.start()
                ctx.rbx("play", "-s", timeout=300)
                ctx.expect(_event(edit) == "untouched", f"a test that nobody clicked into: {_event(edit)}")
                watch.join()
                began = float(ctx.rbx("lc", "return game.ReplicatedFirst.Began:GetAttribute('At')", "1", timeout=60).get("results")[0]) / 1000
                ctx.expect(withheld[-1] < began, f"the game ran {withheld[-1] - began:.2f} s before the pointer was kept from it")
                ctx.rbx("inp", "-p", "1", "move", "300,200", "click", "300,200", timeout=60)
                ctx.expect(_event(edit) == "untouched", "an agent's click is not one of somebody at the computer")
                work.undisturbed({edit}, "an agent uses the test")
                if POINTER:
                    _visit(ctx, work, edit)
                ctx.rbx("play", "-x", timeout=120)
                ctx.expect(_poll(ctx, lambda: _event(edit) is None, 5, 0.1), "the test is over")
            if POINTER:
                _look_on(ctx, work, edit)
        finally:
            ctx.rbx("play", "-x", ok=None, timeout=120)


def a_studio_somebody_left_draws_on(ctx: Context):
    """WIN-004: a Studio that lost the focus draws one frame in four. fps unlock brings the others back, also under
    another window and when the focus goes once more, default takes that back, and --global does it for a test that
    begins later."""
    ctx.open_studio()
    if HEADLESS:
        return
    home = dict(_scratch_home(ctx), LOCALAPPDATA=str(ctx.root / "home/AppData/Local"))

    def everywhere(mode: str):
        done = subprocess.run([RBX, "fps", mode, "--global"], cwd=ctx.root, env=dict(os.environ, **home), stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=60)
        ctx.expect(done.returncode == 0, f"fps {mode} --global: {done.stdout[:500]} {done.stderr[:500]}")

    def player() -> int:
        _play(ctx, "-p", "1", "--mode", "play")
        return next(client["pid"] for client in _own_test_windows(ctx, ctx.rbx("cs", timeout=60)) if client.get("role") == "play-client")

    with OwnWork(ctx) as work:
        def unlocked(pid: int, *of: str):
            held = work.drawn(pid, *of)
            ctx.rbx("fps", "unlock", *(("-p", *of) if of else ()), timeout=60)
            try:
                free = work.drawn(pid, *of)
                studio = next(w for w in work.stack() if work.pid(w) == pid)
                work.user.SetWindowPos(wintypes.HWND(work.window), None, *work.place(studio), 0x14)  # SWP_NOZORDER | SWP_NOACTIVATE
                covered = work.drawn(pid, *of)
            finally:
                ctx.rbx("fps", "default", *(("-p", *of) if of else ()), timeout=60)
            after = work.drawn(pid, *of)
            ctx.expect(min(free, covered) > 2.5 * max(held, after), f"{of or 'Edit'}: {held} frames a second, unlocked {free}, covered {covered}, default {after}")
            work.undisturbed({pid}, "fps")

        unlocked(_edit(ctx))
        try:
            unlocked(player(), "1")
            _stop(ctx)
            everywhere("unlock")
            pid = player()
            rates = []
            ctx.expect(_poll(ctx, lambda: rates.append(work.drawn(pid, "1")) or rates[-1] > 30, 10, 0), f"a test after unlock --global: {rates}")
            everywhere("default")
            ctx.expect(work.drawn(pid, "1") < 20, "default --global")
        finally:
            everywhere("default")
            _stop(ctx)


def film_in_the_background(ctx: Context):
    """PLAY-107: a film of a Studio that lost the focus has the frames that were asked for, in Edit and in a test, and
    nearly each shows something new, though Studio draws 15 a second there by itself, before and after it. Filming
    leaves the focus and the window alone."""
    if HEADLESS:
        raise ScenarioSkip("this Studio has no window")
    pid = ctx.open_studio().get("pid")
    motion = (
        "local c, p = workspace.CurrentCamera, Instance.new('Part') p.Anchored, p.Size, p.Parent = true, Vector3.new(8, 8, 2), workspace c.CameraType = Enum.CameraType.Scriptable "
        "c.CFrame = CFrame.lookAt(Vector3.new(0, 908, 25), Vector3.new(0, 904, 0)) local began = os.clock() while os.clock() - began < 4 do local t = os.clock() - began "
        "p.CFrame = CFrame.new(math.sin(t * 3) * 6, 904, 0) * CFrame.Angles(t, t * 2, 0) p.Color = Color3.fromHSV(t * 0.17 % 1, 1, 1) task.wait() end p:Destroy() c.CameraType = Enum.CameraType.Custom return true"
    )
    with OwnWork(ctx) as work:
        studio = work.studio(pid)

        def filmed(name: str, *player: str):
            film, place = ctx.root / f"{name}.mp4", work.place(studio)
            own = work.drawn(pid, *player)
            ctx.expect(own < 20, f"{name}: Studio draws {own} frames a second without the focus, too many to show what a film of 30 needs")
            ctx.rbx("rs", *(("-p", *player) if player else ("--studio",)), "--fps", "30", "--max-seconds", "4", "-o", str(film), timeout=120)
            ctx.rbx(*(("lc", motion, *player) if player else ("l", "--edit", motion)), timeout=60)
            ended = _ended(ctx, "--no-review")
            ctx.expect(ended.get("achievedFps") > 27 and ended.get("durationMs") > 3500 and not any(ended.get(key) for key in ("throttled", "captureFallback", "resizedFrames")), f"{name}: {ended.json}")
            work.undisturbed({pid}, f"a film of {name}")
            ctx.expect(work.place(studio) == place, f"{name}: the window was at {place} and is at {work.place(studio)}")

            def picture(frame: int) -> bytes:
                shown = ctx.root / f"{name}{frame}.png"
                ctx.rbx("rf", str(film), "--frame", str(frame), "--crop", "0.25,0.25,0.5,0.5", "-o", str(shown), timeout=60)
                return shown.read_bytes()

            with ThreadPoolExecutor(4) as pool:
                pictures = len(set(pool.map(picture, range(40, 60))))
            ctx.expect(pictures >= 16, f"{name}: {pictures} different pictures in 20 frames")
            after = work.drawn(pid, *player)
            ctx.expect(after < 20, f"{name}: {after} frames a second after the film")

        filmed("edit")
        _play(ctx)
        try:
            filmed("test", "1")
        finally:
            _stop(ctx)


def film_of_a_window_that_grows(ctx: Context):
    """WIN-005: a film goes on in its own size while somebody makes Studio's window larger and smaller again, and shows
    what Studio shows then."""
    if HEADLESS:
        raise ScenarioSkip("this Studio has no window")
    pid = ctx.open_studio().get("pid")
    ctx.rbx("l", "--edit", (
        "local c, p = workspace.CurrentCamera, Instance.new('Part') p.Anchored, p.Size, p.Position, p.Material, p.Color, p.Parent = true, Vector3.new(400, 400, 2), Vector3.new(0, 904, 0), 'Neon', Color3.new(1, 0, 0), workspace "
        "c.CameraType = Enum.CameraType.Scriptable c.CFrame = CFrame.lookAt(Vector3.new(0, 904, 25), Vector3.new(0, 904, 0)) return true"
    ), timeout=60)
    view = lambda: tuple(ctx.rbx("l", "--edit", "local v = workspace.CurrentCamera.ViewportSize return {v.X, v.Y}", timeout=60).get("results")[0])
    with OwnWork(ctx) as work:
        studio = work.studio(pid)

        def sized(width: int, height: int, right) -> tuple:
            # SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS
            work.user.SetWindowPos(wintypes.HWND(studio), None, 0, 0, width, height, 0x4016)
            ctx.expect(_poll(ctx, lambda: right(view()), 15, 0.2), f"a window of {width}x{height} has a view of {view()}")
            return view()

        if work.user.IsZoomed(studio):
            work.user.ShowWindowAsync(studio, 4)  # SW_SHOWNOACTIVATE
            ctx.expect(_poll(ctx, lambda: not work.user.IsZoomed(studio), 10, 0.1), "the window can be sized")
        before, film = view(), ctx.root / "grows.mp4"
        small = sized(1100, 760, lambda now: now != before)
        ctx.rbx("rs", "--studio", "--fps", "30", "-o", str(film), timeout=120)
        time.sleep(1)
        large = sized(1700, 1100, lambda now: now[0] > small[0] and now[1] > small[1])
        time.sleep(1.5)
        sized(1100, 760, lambda now: now == small)
        time.sleep(1)
        ended = _ended(ctx, "--no-review")
        ctx.expect(abs(ended.get("width") - small[0]) < 4 and abs(ended.get("height") - small[1]) < 4, f"a film of {small}: {ended.json}")
        ctx.expect(ended.get("resizedFrames") > 20 and ended.get("durationMs") > 4000 and not any(ended.get(key) for key in ("captureFallback", "endedEarly")), f"through a view of {large}: {ended.json}")
        for at in range(300, int(ended.get("durationMs")) - 200, 400):
            ctx.expect(_red(_middle(ctx, film, "--at-ms", str(at))), f"the wall {at} ms after the begin of {ended.get('durationMs')}")


def _hand(user, what: int, *to):
    """Somebody's hand: presses (2) or lets go (4) of the left button, moves (0) the pointer, brings (-1) a window to
    the front, or presses (-3) keys one after the other, where 256 more lets one go."""
    if POINTER > 1:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as hand:
            hand.settimeout(10)
            hand.sendto(" ".join(map(str, (what, *to))).encode(), ("127.0.0.1", POINTER))
            hand.recv(99)
    elif what == -3:
        for key in to:
            user.keybd_event(key & 255, 0, 2 if key & 256 else 0, 0)
    elif what < 0:
        for up in (0, 2):  # Windows lets whoever typed last change the window in front
            user.keybd_event(0, 0, up, 0)
        user.SetForegroundWindow(wintypes.HWND(*to))
    elif what:
        user.mouse_event(what, 0, 0, 0, 0)
    else:
        user.SetCursorPos(*to)


def _visit(ctx: Context, work: OwnWork, pid: int):
    """Somebody comes to the test, clicks into its game, leaves and comes back."""
    user, studio = work.user, work.studio(pid)
    area = wintypes.RECT()
    user.GetWindowRect(wintypes.HWND(studio), ctypes.byref(area))
    game = (area.left + (area.right - area.left) * 2 // 5, (area.top + area.bottom) // 2)

    def come(window):
        _hand(user, -1, window)
        ctx.expect(_poll(ctx, lambda: user.GetForegroundWindow() == window, 5, 0.05), "a hand brings a window to the front")
        time.sleep(0.5)

    def holds() -> bool:
        """A game takes the pointer only once it moves over its view."""
        before = work.held
        for step in range(20):
            _hand(user, 0, game[0] + step % 2 * 10, game[1])
            time.sleep(0.05)
        return work.held > before

    come(studio)
    ctx.expect(not holds(), "the game took the pointer of somebody who came to Studio")
    for move in ((0, *game), (2,), (4,)):
        _hand(user, *move)
        time.sleep(0.05)
    ctx.expect(holds(), "a click into the game did not give it the pointer")
    ctx.expect(_event(pid) == "clicked", "the click is known")
    come(work.window)
    ctx.expect(not holds(), "the game kept the pointer of somebody who left")
    come(studio)
    ctx.expect(holds(), "the game did not get the pointer back")
    come(work.window)
    work.came.clear()
    work.held = 0


def _look_on(ctx: Context, work: OwnWork, pid: int):
    """Somebody is in the 3D view as a test begins, and clicks nowhere until it is over."""
    studio = work.studio(pid)
    left, top, width, height = work.place(studio)
    listens = "local keys = 0 game:GetService('UserInputService').InputBegan:Connect(function(input) if input.KeyCode == Enum.KeyCode.Q then keys += 1 end end) task.wait(4) return keys"

    def keys() -> int:
        """How many of one key the 3D view gets. What a chunk in Edit connects ends with it."""
        heard = []
        listener = threading.Thread(target=lambda: heard.append(ctx.rbx("l", "--edit", listens, timeout=60).get("results")[0]))
        listener.start()
        time.sleep(2)
        for key in (81, 81 | 256):
            _hand(work.user, -3, key)
            time.sleep(0.1)
        listener.join()
        return heard[0]

    _hand(work.user, -1, studio)
    ctx.expect(_poll(ctx, lambda: work.user.GetForegroundWindow() == studio, 5, 0.05), "Studio is in front")
    for move in ((0, left + width * 2 // 5, top + height // 2), (2,), (4,)):
        _hand(work.user, *move)
        time.sleep(0.05)
    before = keys()
    ctx.expect(before == 1, f"the 3D view gets {before} of one key")
    ctx.rbx("play", "-s", timeout=300)
    time.sleep(1)
    ctx.expect(_event(pid) == "untouched", "nobody clicked into the game")
    ctx.rbx("play", "-x", timeout=120)
    time.sleep(1)
    after = keys()
    ctx.expect(after == 1, f"after the test the 3D view gets {after} of one key")


def who_comes_to_a_game_is_in_it(ctx: Context):
    """WIN-008: a game that leaves the mouse alone has the keys of who comes to an agent's test at once, by the
    taskbar and with the click into it that brings Studio to the front, and of who was in the 3D view as it began."""
    ctx.open_studio()
    if HEADLESS:
        return
    if not POINTER:
        raise ScenarioSkip("uses the system's own pointer: RENIUM_SCENARIO_POINTER=1")

    def starts():
        ctx.rbx("play", "-s", timeout=300)
        ctx.rbx("lc", "game:GetService('UserInputService').InputBegan:Connect(function(input) if input.KeyCode == Enum.KeyCode.W then workspace:SetAttribute('Keys', (workspace:GetAttribute('Keys') or 0) + 1) end end) return true", "1", timeout=60)

    try:
        with OwnWork(ctx) as work:
            studio = work.studio(_edit(ctx))
            left, top, width, height = work.place(studio)
            game = (left + width * 2 // 5, top + height // 2)

            def comes_by_the_taskbar():
                _hand(work.user, -1, studio)

            def comes_with_a_click():
                for move in ((0, *game), (2,), (4,)):
                    _hand(work.user, *move)
                    time.sleep(0.05)

            def leaves():
                _hand(work.user, -1, work.window)
                ctx.expect(_poll(ctx, lambda: work.user.GetForegroundWindow() == work.window, 5, 0.05), "the own window is in front")

            def has_the_keys(how: str):
                ctx.expect(_poll(ctx, lambda: work.user.GetForegroundWindow() == studio, 5, 0.05), f"Studio is in front: {how}")
                ctx.rbx("lc", "workspace:SetAttribute('Keys', 0) return true", "1", timeout=60)
                time.sleep(0.5)
                _hand(work.user, -3, 87)
                time.sleep(0.1)
                _hand(work.user, -3, 87 | 256)
                keys = lambda: ctx.rbx("lc", "return workspace:GetAttribute('Keys')", "1", timeout=60).get("results")[0]
                ctx.expect(_poll(ctx, lambda: keys() > 0, 3, 0.2), f"{how}: the game gets no key")

            starts()
            for comes in (comes_by_the_taskbar, comes_with_a_click):
                leaves()
                comes()
                has_the_keys(comes.__name__)
            ctx.rbx("play", "-x", timeout=120)
            comes_with_a_click()
            starts()
            has_the_keys("was in the view as the test began")
            leaves()
            comes_by_the_taskbar()
            has_the_keys("comes back to it")
            leaves()
    finally:
        ctx.rbx("play", "-x", ok=None, timeout=120)


def a_window_out_of_sight_comes_back(ctx: Context):
    """WIN-009: a dialog that opened after an agent's press stays out of sight of whoever works in Studio, and comes
    with their next press once no agent used it for 10 s, also while agents go on elsewhere."""
    ctx.open_studio()
    if HEADLESS:
        return
    if not POINTER:
        raise ScenarioSkip("uses the system's own pointer: RENIUM_SCENARIO_POINTER=1")
    with OwnWork(ctx) as work:
        pid = _edit(ctx)
        studio = work.studio(pid)
        dialog = lambda: [work.title(w) for w in work.stack() if work.pid(w) == pid and "Beta Features" in work.title(w)]

        def presses():
            _hand(work.user, -3, 37)
            time.sleep(0.1)
            _hand(work.user, -3, 37 | 256)
            time.sleep(0.5)

        _hand(work.user, -1, work.window)
        ctx.expect(_poll(ctx, lambda: work.user.GetForegroundWindow() == work.window, 5, 0.05), "the own window is in front")
        _hand(work.user, -1, studio)
        ctx.expect(_poll(ctx, lambda: work.user.GetForegroundWindow() == studio, 5, 0.05), "Studio is in front")
        try:
            ctx.expect_in("Save [button]", json.dumps(ctx.rbx("sp", "Beta Features", timeout=60).json), "the dialog")
            until = time.monotonic() + 11
            presses()
            ctx.expect(not dialog(), f"the dialog of an agent shows: {dialog()}")
            while time.monotonic() < until:
                ctx.rbx("sp", "Explorer", "click", "Workspace", timeout=60)
                time.sleep(1)
            presses()
            ctx.expect(dialog(), "the dialog stays out of sight while an agent works elsewhere")
        finally:
            ctx.rbx("sp", "Cancel", ok=None, timeout=60)
            _hand(work.user, -1, work.window)


def _players_without_a_size(ctx: Context, work: OwnWork):
    """Players whose window was minimized before it ever had a size, so that the game has a screen of 1x1: each as its
    number and its process. Some windows get a size before they are minimized, and then a new test starts."""
    for _ in range(6):
        over, known = threading.Event(), set(work.stack())

        def minimize():
            while not over.wait(0.002):
                for window in work.stack():
                    if window not in known and work.title(window).endswith("Roblox Studio") and not work.user.GetWindow(window, OWNER) and not work.user.IsIconic(window):
                        work.user.ShowWindowAsync(window, 7)

        watch = threading.Thread(target=minimize)
        watch.start()
        try:
            _play(ctx, "-p", "2", "--mode", "play")
        finally:
            over.set()
            watch.join()
        for client in ctx.rbx("cs", timeout=60).get("clients"):
            if client.get("role") == "play-client":
                player = client["playerName"].removeprefix("Player")
                size = ctx.rbx("lc", "local size = workspace.CurrentCamera.ViewportSize return size.X, size.Y", player, timeout=60)
                if size.get("results") == [1, 1]:
                    yield player, client["pid"]
        _stop(ctx)
    ctx.expect(False, "every window had a size before it was minimized")


def a_player_without_a_size_answers(ctx: Context):
    """WIN-007: a player whose window was minimized before it ever had a size gets one as soon as an agent lists its UI,
    clicks or types there, and the window comes back behind the one somebody works in."""
    ctx.open_studio()
    if HEADLESS:
        return
    look = """
local gui, button, box, half = Instance.new('ScreenGui'), Instance.new('TextButton'), Instance.new('TextBox'), Instance.new('TextButton')
gui.Name, button.Name, button.Text, box.Name, box.Text = 'Row', 'Go', 'Go', 'Box', ''
button.Position, button.Size = UDim2.fromOffset(300, 200), UDim2.fromOffset(120, 40)
box.Position, box.Size = UDim2.fromOffset(300, 300), UDim2.fromOffset(120, 40)
button.Activated:Connect(function() workspace:SetAttribute('Pressed', true) end)
half.Name, half.Text, half.Size = 'Half', 'Half', UDim2.fromScale(0.5, 0.1)
button.Parent, box.Parent, half.Parent, gui.Parent = gui, gui, gui, game.Players.LocalPlayer.PlayerGui
return true"""
    # As the chat does, this leaves the button only a moment after the screen got its size.
    late = """
local cover, camera = Instance.new('TextButton'), workspace.CurrentCamera
cover.Name, cover.Size, cover.ZIndex, cover.Parent = 'Late', UDim2.fromScale(1, 1), 9, game.Players.LocalPlayer.PlayerGui.Row
camera:GetPropertyChangedSignal('ViewportSize'):Once(function() task.wait(0.5) cover:Destroy() end)
return camera.ViewportSize.X <= 1"""
    asked = [
        (("ui",), None),
        (("inp", "click", "Row.Go"), [True, ""]),
        (("pr", "Row.Go"), [True, ""]),
        (("inp", "move", "Row.Go", "click", "360,278"), [True, ""]),
        (("type", "a b", "--path", "Row.Box"), [False, "a b"]),
    ]
    with OwnWork(ctx) as work:
        try:
            for (words, came), (player, pid) in zip(asked, _players_without_a_size(ctx, work)):
                ctx.rbx("lc", look, player, timeout=60)
                if words[:2] != ("inp", "move"):
                    placed = ctx.rbx("lc", late, player, timeout=60)
                    ctx.expect(placed.get("results") == [True], f"{words}: the screen has no size yet: {placed.json}")
                done = ctx.rbx(*words, "-p", player, timeout=60)
                ctx.expect(came or any(item["p"] == "Row.Half" and item["w"] > 100 for item in done.get("items")), f"{words}: {done.json}")
                got = ctx.rbx("lc", "return workspace:GetAttribute('Pressed') == true, game.Players.LocalPlayer.PlayerGui.Row.Box.Text", player, timeout=60)
                ctx.expect(came is None or got.get("results") == came, f"{words}: {got.json}")
                ctx.expect(not work.user.IsIconic(work.studio(pid)), f"{words}: the window is still minimized")
                work.undisturbed({pid}, " ".join(words))
        finally:
            ctx.rbx("play", "-x", ok=None, timeout=120)


def input_goes_to_the_window(ctx: Context):
    """WIN-006: with RENIUM_INPUT_OS the keys, clicks and text of an agent go to the window of the player instead of
    into the game, arrive where they were sent, also where that window had no size yet, and the window somebody works
    in keeps the focus."""
    ctx.open_studio()
    if HEADLESS:
        return
    look = """
local input, gui = game:GetService('UserInputService'), Instance.new('ScreenGui')
gui.Name, gui.IgnoreGuiInset, gui.ResetOnSpawn = 'Row', true, false
local box = Instance.new('TextBox')
box.Name, box.Position, box.Size, box.Text = 'Box', UDim2.fromOffset(300, 200), UDim2.fromOffset(120, 40), ''
box.Parent, gui.Parent = gui, game.Players.LocalPlayer.PlayerGui
input.InputBegan:Connect(function(what)
    if what.UserInputType == Enum.UserInputType.MouseButton1 then
        local at = what.Position + Vector3.new(0, game:GetService('GuiService'):GetGuiInset().Y)
        workspace:SetAttribute('Pressed', `{workspace:GetAttribute('Pressed') or ''}{at.X} {at.Y};`)
    elseif what.UserInputType == Enum.UserInputType.Keyboard then
        workspace:SetAttribute('Keys', (workspace:GetAttribute('Keys') or '') .. what.KeyCode.Name)
    end
end)
return true"""
    seen = lambda: ctx.rbx("lc", "return workspace:GetAttribute('Pressed'), workspace:GetAttribute('Keys'), game.Players.LocalPlayer.PlayerGui.Row.Box.Text", player, timeout=60).get("results")
    os.environ["RENIUM_INPUT_OS"] = "1"
    try:
        ctx.rbx("dm", "stop", timeout=60)
        ctx.expect(_poll(ctx, lambda: ctx.rbx("l", "--edit", "return 1", ok=None, timeout=60).ok, 60, 1), "Studio is back at the new daemon")
        with OwnWork(ctx) as work:
            player, pid = next(_players_without_a_size(ctx, work))
            ctx.rbx("lc", look, player, timeout=60)
            sent = ctx.rbx("inp", "-p", player, "key", "E", "click", "210,160", timeout=60)
            ctx.expect(sent.get("inputMethod") == "os" and str(pid) in str(sent.get("window")), f"inp: {sent.json}")
            typed = ctx.rbx("type", "a-5 b", "--path", "Row.Box", "-p", player, timeout=60)
            ctx.expect(typed.get("inputMethod") == "os" and typed.get("chars") == 5, f"type: {typed.json}")
            came = _poll(ctx, lambda: (lambda now: now if now[2] else None)(seen()), 5, 0.2) or seen()
            ctx.expect(came[0] == "210 160;360 220;" and str(came[1]).startswith("E") and came[2] == "a-5 b", f"what the game got: {came}")
            work.undisturbed({pid}, "input to the window")
    finally:
        del os.environ["RENIUM_INPUT_OS"]
        ctx.rbx("play", "-x", ok=None, timeout=120)
        ctx.rbx("dm", "stop", ok=None, timeout=60)


WINDOWS = ("nt",)
# Who works at this computer is one person: rows with exclusive="hands" go one after the other.
SCENARIOS = [
    Scenario("WIN-001", "Studio and tests stay behind", "small", studio_and_tests_stay_behind, platforms=WINDOWS, exclusive="hands"),
    Scenario("WIN-002", "a minimized Studio answers", "small", a_minimized_studio_answers, platforms=WINDOWS, exclusive="hands"),
    Scenario("WIN-003", "a test waits for a click", "small", a_test_waits_for_a_click, platforms=WINDOWS, exclusive="hands"),
    Scenario("WIN-004", "a Studio somebody left draws on", "small", a_studio_somebody_left_draws_on, platforms=WINDOWS, exclusive=True),
    Scenario("WIN-005", "film of a window that grows", "small", film_of_a_window_that_grows, platforms=WINDOWS, exclusive=True),
    Scenario("WIN-006", "input goes to the window", "small", input_goes_to_the_window, platforms=WINDOWS, exclusive="hands"),
    Scenario("WIN-007", "a player without a size answers", "small", a_player_without_a_size_answers, platforms=WINDOWS, exclusive="hands"),
    Scenario("WIN-009", "a window out of sight comes back", "small", a_window_out_of_sight_comes_back, platforms=WINDOWS, exclusive="hands"),
    Scenario("WIN-008", "who comes to a game is in it", "small", who_comes_to_a_game_is_in_it, platforms=WINDOWS, exclusive="hands"),
    Scenario("PLAY-107", "film in the background", "small", film_in_the_background, platforms=WINDOWS, exclusive=True),
]
