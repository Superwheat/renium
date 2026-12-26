"""Makes the start places from src/."""
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SAVE = "src/ServerScriptService/Server/DataService.luau"
CONFIG = "src/ReplicatedStorage/Shared/Config.luau"
COINS = "src/ServerScriptService/Server/CoinService.luau"
BUGS = {
    "game": [],
    "game-saves": [(SAVE, "	session.data.coins += amount\n	session.dirty = true\n", "	session.data.coins += amount\n")],
    "game-lag": [(COINS, "		spin:Disconnect()\n		coin:Destroy()\n", "		coin.Parent = nil\n"),
                 (COINS, "	local spin = RunService.Heartbeat:Connect(", "	RunService.Heartbeat:Connect(")],
}


def source(name, folder, store=None):
    """A fresh Renium project for one of the start places, with its bug and its own save slot."""
    shutil.copytree(ROOT / ("src/baseplate" if name == "baseplate" else "src/game"), folder)
    for file, old, new in BUGS.get(name, []):
        change(folder / file, old, new)
    if name != "baseplate" and store:
        change(folder / CONFIG, 'DataStoreName = "CoinIsland"', f'DataStoreName = "{store}"')
    return folder


def change(path, old, new):
    text = path.read_text(encoding="utf-8")
    assert text.count(old) == 1, (path, old)
    path.write_text(text.replace(old, new), encoding="utf-8", newline="\n")
