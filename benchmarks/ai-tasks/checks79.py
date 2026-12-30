"""checks79.py   for fast.py --checks, from 29 December: trading_full.py's trading check, and the obby check of checks.py with one correction for all tools alike.
A pad built of slabs that lie on one another counts as one pad: a slab under a pad of at least its size is no pad of its own. checks.py counted both slabs, found 20 pads in a game with 10 and failed everything that goes by the number of a pad. Found by the quality score, which did not know the tool; the rule is the one of quality/play_obby.py"""
import checks
from trading_full import trading  # noqa: F401

SORTED = "\ttable.sort(out, function(a, b)\n\t\tlocal x, y = number(a), number(b)\n"
assert checks.OBBY.count(SORTED) == 1
checks.OBBY = checks.OBBY.replace(SORTED, r"""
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
obby = checks.obby
