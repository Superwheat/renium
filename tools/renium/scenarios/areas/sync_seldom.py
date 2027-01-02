"""Edits that meet what somebody changed in Studio meanwhile
(matrix/sync.md, SYNC-611 on)."""

from __future__ import annotations

import json

from run import Context, Scenario


def _in_props(ctx: Context) -> str:
    return ctx.luau("local t = {} for _, c in workspace.Props:GetChildren() do t[#t + 1] = c.Name end table.sort(t) return table.concat(t, ',')")


def edits_of_what_studio_changed(ctx: Context):
    """SYNC-611: a value goes to the instance that somebody renamed in Studio since the last sync, under its new name
    and beside what it got there, a batch of edits too; a removal of an instance with a new value in Studio is refused
    and leaves it there, and goes through once Studio's change is pulled."""
    ctx.open_studio()
    ctx.rbx("pl", "--yes", timeout=180)
    ctx.luau("local sign = workspace.Props.Sign sign.Name = 'Board' sign:SetAttribute('Mine', 7) return true")
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", "one", "--push", timeout=120)
    there = "local sign = workspace.Props:FindFirstChild('Board') return sign and `{sign.Value} {sign:GetAttribute('Mine')}`"
    ctx.expect(ctx.luau(there) == "one 7", f"the value at the renamed one: {ctx.luau(there)}, {_in_props(ctx)}")

    ctx.rbx("pl", "--yes", timeout=180)
    ctx.luau("local board = workspace.Props.Board board.Name = 'Poster' return true")
    board = "Workspace.Props.Board"
    steps = [
        {"op": "set", "path": board, "attrs": {"Price": 5}},
        {"op": "set", "path": board, "props": {"Value": "two"}},
        {"op": "add", "parent": board, "name": "Nail", "class": "Folder"},
    ]
    ctx.rbx("ba", "--batch", "-", "--push", stdin=json.dumps(steps), timeout=120)
    there = "local sign = workspace.Props:FindFirstChild('Poster') return sign and `{sign.Value} {sign:GetAttribute('Price')} {#sign:GetChildren()}`"
    ctx.expect(ctx.luau(there) == "two 5 1", f"the batch at the renamed one: {ctx.luau(there)}, {_in_props(ctx)}")

    ctx.rbx("pl", "--yes", timeout=180)
    ctx.luau("workspace.Props.Poster.Value = 'of Studio' return true")
    refused = ctx.rbx("br", "Workspace", "Props.Poster", "--push", ok=None, timeout=120)
    ctx.expect(refused.get("ok") is not True, f"the removal is refused: {refused.json}")
    ctx.expect(ctx.luau("return workspace.Props.Poster.Value") == "of Studio", "Studio keeps what it changed")


SCENARIOS = [
    Scenario("SYNC-611", "edits of what Studio changed meanwhile", "small", edits_of_what_studio_changed),
]
