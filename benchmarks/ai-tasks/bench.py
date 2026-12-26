"""Runs one prompt with one tool: fresh place, fresh agent, then the checks.

    python bench.py run coins renium 1        one run
    python bench.py check RUN_DIR             checks a finished run's saved place again
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from pathlib import Path

import psutil

ROOT = Path(__file__).resolve().parent
# The agents work outside of this repository, whose own instructions they would read otherwise.
RUNS, WORK = ROOT / os.environ.get("BENCH_RUNS", "runs"), Path(os.environ.get("BENCH_WORK", Path(tempfile.gettempdir()) / "renium-ai-tasks"))
BIN = Path(os.environ.get("BENCH_BIN", ROOT / "renium-bin"))
os.environ["BENCH_RBX"] = str(BIN / "rbx.exe")
import ctypes  # noqa: E402

import build_places as built  # noqa: E402
import checks  # noqa: E402
from studio import NO_WINDOW, Studio  # noqa: E402

TASKS = json.loads((ROOT / "tasks.json").read_text(encoding="utf-8"))
CLAUDE = shutil.which("claude")
MODEL, EFFORT, CAP = "claude-opus-5-6", "high", 45 * 60
NOT_FOR_AGENTS = "PushNotification,SendMessage,ListAgents,RemoteTrigger,CronCreate,ScheduleWakeup,mcp__Roblox_Studio__submit_feedback"
SETTINGS = {
    "renium": {"mcpServers": {"renium": {"command": str(BIN / "rbx.exe"), "args": ["mcp"]}}},
    "studio-mcp": {"mcpServers": {"Roblox_Studio": {"command": "cmd.exe", "args": ["/c", os.path.expandvars(r"%LOCALAPPDATA%\Roblox\mcp.bat")]}}},
}


class Memory(ctypes.Structure):
    _fields_ = [("size", ctypes.c_ulong), ("load", ctypes.c_ulong)] + [(n, ctypes.c_ulonglong) for n in ("total", "free", "pt", "pf", "vt", "vf", "ve")]


def own_players(place):
    """The Studios of a test with several players that the agent of this place started: its server and clients are children of the place's own Studio."""
    studios = [p for p in psutil.process_iter(["pid", "ppid", "name", "cmdline"]) if p.info["name"] == "RobloxStudioBeta.exe"]
    family = {p.info["pid"] for p in studios if place.name in " ".join(p.info["cmdline"] or [])}
    while more := {p.info["pid"] for p in studios if p.info["ppid"] in family} - family:
        family |= more
    return {p.info["pid"] for p in studios if p.info["pid"] in family and "-task" in (p.info["cmdline"] or [])}


def free_gb():
    m = Memory()
    m.size = ctypes.sizeof(m)
    ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(m))
    return m.free / 2 ** 30


def log(run, *parts):
    print(time.strftime("%H:%M:%S"), f"[{run}]", *parts, flush=True)


class Run:
    def __init__(self, task, tool, number):
        self.task, self.tool, self.number = task, tool, number
        self.id = f"{task}-{tool}-{number}"
        self.spec = TASKS[task]
        self.dir = RUNS / self.id
        self.folder = WORK / f"{self.spec['file']}{list(TASKS).index(task) + 1}{'A' if tool == 'renium' else 'B'}{number}"
        self.place = self.folder / f"{self.folder.name}.rbxl"
        # every attempt saves under a name of its own, so a repeated run starts from nothing too
        self.store = f"CoinIsland_{task}_{'a' if tool == 'renium' else 'b'}{number}_{int(time.time())}"
        self.daemon = f"bench-{task}-{'a' if tool == 'renium' else 'b'}"
        self.studio = Studio(self.dir / "checks", self.place, self.daemon)
        self.row = {"run": self.id, "task": task, "tool": tool, "number": number, "store": self.store}

    def prepare(self):
        if (self.dir / "result.json").exists():
            raise SystemExit(f"{self.id} already ran")
        aside = ROOT / "broken" / f"{self.id}-{int(time.time())}"
        if (self.dir / "start.rbxl").exists():
            shutil.move(self.dir, aside)
        if self.folder.exists():
            shutil.move(self.folder, aside / "folder")
        self.studio = Studio(self.dir / "checks", self.place, self.daemon)
        source = built.source(self.spec["place"], self.dir / "source", self.store)
        if self.tool == "renium":
            shutil.copytree(source, self.folder)
            side = Studio(self.folder, self.place, self.daemon)
            side.rbx("init", raw=True)
            side.rbx("bep", "-o", str(self.place))
        else:
            self.folder.mkdir(parents=True)
            Studio(source, self.place, self.daemon).rbx("bep", "-o", str(self.place))
        shutil.copy2(self.place, self.dir / "start.rbxl")
        opener = Studio(self.folder, self.place, self.daemon) if self.tool == "renium" else self.studio
        opener.open()
        # only what this run saves is removed after it
        self.before = quiet(lambda: opener.edit(WIPE.replace("KEEP", "[]").replace("LIST", "true"), 50)) if self.task == "coins" else None
        # For up to a minute after opening, Studio holds the graphics driver's whole shader cache in memory.
        for _ in range(45):
            if free_gb() > 4:
                break
            time.sleep(2)
        log(self.id, "Studio open")

    def agent(self):
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("CLAUDE", "RENIUM", "ANTHROPIC", "T3", "MCP_", "AI_AGENT", "BENCH"))}
        path = [p for p in env["PATH"].split(os.pathsep) if "renium" not in p.lower()]
        if self.tool == "renium":
            path.insert(0, str(BIN))
            env.update(RENIUM_DAEMON_NAME=self.daemon, RENIUM_PLACE=self.place.as_posix())
        env["PATH"] = os.pathsep.join(path)
        env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = "1"
        config = self.dir / "mcp.json"
        config.write_text(json.dumps(SETTINGS[self.tool]), encoding="utf-8")
        prompt = f"{self.spec['prompt']}\n\n(the place is open in Roblox Studio, it's {self.place.name})"
        (self.dir / "prompt.txt").write_text(prompt, encoding="utf-8")
        command = [CLAUDE, "-p", "--model", MODEL, "--effort", EFFORT, "--output-format", "stream-json", "--verbose", "--setting-sources", "project",
                   "--dangerously-skip-permissions", "--mcp-config", str(config), "--strict-mcp-config", "--disallowedTools", NOT_FOR_AGENTS]
        log(self.id, "agent started")
        t0, last, tools = time.time(), {}, 0
        proc = subprocess.Popen(command, cwd=self.folder, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=(self.dir / "stderr.txt").open("w"),
                                text=True, encoding="utf-8", errors="replace", creationflags=NO_WINDOW)
        killer = threading.Timer(CAP, lambda: subprocess.run(["taskkill", "/T", "/F", "/PID", str(proc.pid)], capture_output=True, creationflags=NO_WINDOW))
        killer.start()
        low, watching = [free_gb()], threading.Event()

        builds, load, own = [], [], set()

        def watch():
            while not watching.wait(3):
                low.append(free_gb())
                own.update(own_players(self.place) if low[-1] < 1 else ())
                load.append(psutil.cpu_percent())
                builds.append(any(p.info["name"] in ("rustc.exe", "cl.exe", "link.exe") for p in psutil.process_iter(["name"])))

        threading.Thread(target=watch, daemon=True).start()
        proc.stdin.write(prompt)
        proc.stdin.close()
        with (self.dir / "stream.jsonl").open("w", encoding="utf-8") as out:
            for line in proc.stdout:
                try:
                    event = json.loads(line)
                except ValueError:
                    continue
                event["at"] = round(time.time() - t0, 2)
                out.write(json.dumps(event) + "\n")
                if event.get("type") == "assistant":
                    tools += sum(1 for c in event["message"]["content"] if c.get("type") == "tool_use")
                if event.get("type") == "result":
                    last = event
        proc.wait()
        watching.set()
        self.row["lowest_free_gb"] = round(min(low), 1)
        self.row["low_memory_seconds"] = 3 * sum(free < 0.5 for free in low)
        self.row["own_test_studios"] = len(own)
        self.row["cpu_percent"] = round(sum(load) / max(len(load), 1))
        self.row["build_share"] = round(sum(builds) / max(len(builds), 1), 2)
        self.row["timed_out"] = not killer.is_alive()
        killer.cancel()
        self.row.update(seconds=round(time.time() - t0, 1), tool_calls=tools, turns=last.get("num_turns"), cost=last.get("total_cost_usd"),
                        usage=last.get("usage"), models=last.get("modelUsage"), error=last.get("is_error", True), says=last.get("result"), code=proc.returncode)
        (self.dir / "agent.json").write_text(json.dumps(self.row, indent=1), encoding="utf-8")
        log(self.id, f"agent done in {self.row['seconds']}s, {tools} calls, error={self.row['error']}")

    def finish(self):
        s = self.studio
        s.stop()
        s.close(save=True)
        shutil.copy2(self.place, self.dir / "final.rbxl")
        shutil.copytree(self.folder, self.dir / "folder", dirs_exist_ok=True)
        for _ in range(30):  # a program that is still ending can hold the folder for a moment
            shutil.rmtree(self.folder, ignore_errors=True)
            if not self.folder.exists():
                break
            time.sleep(1)

    def left_to_check(self):
        """Whether the agent of this run finished and only its place was never played: that needs no new agent."""
        kept = self.dir / "agent.json"
        if not kept.exists() or not (self.dir / "final.rbxl").exists() or (self.dir / "result.json").exists():
            return False
        self.row = json.loads(kept.read_text(encoding="utf-8"))
        self.store = self.row.get("store") or self.store
        self.before = None
        log(self.id, "the agent finished before, its place is checked now")
        return True

    def check(self, again=True):
        """Opens a copy of what the agent left and plays it. When that breaks before the first check, it is done once more."""
        folder = self.dir / f"played-{int(time.time())}"
        folder.mkdir(parents=True)
        place = folder / f"check-{self.id}.rbxl"
        shutil.copy2(self.dir / "final.rbxl", place)
        s = Studio(self.dir / "checks", place, self.daemon)
        results = checks.Results()
        try:
            s.open()
            test = getattr(checks, self.spec["check"])
            if self.spec["place"] == "baseplate":
                test(s, results)
            else:
                test(s, results, self.store)
        except Exception:  # noqa: BLE001
            results.ok("the check ran to the end", False, traceback.format_exc()[-1500:])
        self.row["game_errors"] = quiet(s.errors) or []
        quiet(s.stop)
        if self.task == "coins":
            self.row["cleared"] = quiet(lambda: s.edit(WIPE.replace("KEEP", json.dumps(self.before)).replace("LIST", "false"), 50)) if isinstance(self.before, (list, dict)) else "nothing: the keys from before the run are not known"
        quiet(lambda: s.close(save=False))
        if again and [r["check"] for r in results.rows] == ["the check ran to the end"]:
            log(self.id, "its place could not be played, once more")
            return self.check(again=False)
        self.row.update(passed=results.passed(), checks=results.rows)
        if (self.dir / "result.json").exists():  # a later look at the same place never replaces the first grade
            (self.dir / f"regrade-{int(time.time())}.json").write_text(json.dumps(self.row, indent=1), encoding="utf-8")
            return
        (self.dir / "result.json").write_text(json.dumps(self.row, indent=1), encoding="utf-8")
        bad = [r["check"] for r in results.rows if not r["passed"]]
        log(self.id, "PASSED" if results.passed() else f"FAILED {bad}", f"({len(results.rows)} checks)")


WIPE = r"""
local DS = game:GetService("DataStoreService")
local keep, cleared = {}, {}
for _, name in game:GetService("HttpService"):JSONDecode([==[KEEP]==]) or {} do keep[name] = true end
local pages = DS:ListDataStoresAsync()
while true do
	for _, info in pages:GetCurrentPage() do
		if not info.DataStoreName:find("^CoinIsland_") then
			local store = DS:GetDataStore(info.DataStoreName)
			local keys = store:ListKeysAsync()
			while true do
				for _, k in keys:GetCurrentPage() do
					local name = info.DataStoreName .. "/" .. k.KeyName
					if not keep[name] then
						if not LIST then store:RemoveAsync(k.KeyName) end
						table.insert(cleared, name)
					end
				end
				if keys.IsFinished then break end
				keys:AdvanceToNextPageAsync()
			end
		end
	end
	if pages.IsFinished then break end
	pages:AdvanceToNextPageAsync()
end
return cleared
"""


def quiet(work):
    try:
        return work()
    except Exception as problem:  # noqa: BLE001
        print("   ", repr(problem)[:300], flush=True)
        return None


def whole(run):
    """Prepares the place, lets the agent work, then checks what it left."""
    try:
        if not run.left_to_check():
            run.prepare()
            run.agent()
            run.finish()
        run.check()
    except BaseException:  # noqa: BLE001
        quiet(run.studio.stop)
        quiet(lambda: run.studio.close(save=False))
        log(run.id, "BROKE", traceback.format_exc()[-1200:])


if __name__ == "__main__":
    mode, rest = sys.argv[1], sys.argv[2:]
    if mode == "run":
        whole(Run(rest[0], rest[1], int(rest[2])))
    elif mode == "check":
        task, tool, number = re.match(r"(\w+)-(renium|studio-mcp)-(\d+)$", rest[0]).groups()
        again = Run(task, tool, int(number))
        kept = next(f for f in (again.dir / "result.json", again.dir / "agent.json") if f.exists())
        again.row = json.loads(kept.read_text(encoding="utf-8"))
        again.store = again.row.get("store", again.store)
        again.check()
