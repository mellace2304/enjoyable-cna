"""How well did the staff do?   python3 -m staff.score runs/GAME [...]

Reads the finished game's own recording, so it can judge versions, models and calibres alike:
losses on both sides, how far the front moved, who stands on the named places, and what
state the army was left in. Needs no model.
"""
import json
import sys
from pathlib import Path

from .geo import distance

PLACES = {"Sollum": (87, 40), "Halfaya Pass": (88, 39), "Sidi Barrani": (97, 41)}


def frames(path):
    """All units at the start and at the end. Each line of the recording holds only what changed."""
    first, now = None, {}
    with open(path) as f:
        for line in f:
            d = json.loads(line)
            now.update((u["id"], u) for u in d.get("units", []))
            for i in d.get("removed", []):
                now.pop(i, None)
            first = first or dict(now)
    return tuple({i: u | {"hex": where(us, u)} for i, u in us.items()} for us in (first, now))


def where(us, u):
    """An attached unit has no hex of its own; it is where its headquarters is."""
    while u and not u["hex"]:
        u = us.get(u.get("attached_to"))
    return u and u["hex"]


def score(run, side):
    start, end = frames(Path(run) / "game.jsonl")
    toe = lambda us, own, among=None: sum(u["toe"] for i, u in us.items() if (u["side"].lower() == side) == own and (among is None or i in among))
    mine = [u for u in end.values() if u["side"].lower() == side and u["hex"] and u["toe"]]
    foes = [u for u in end.values() if u["side"].lower() != side and u["hex"] and u["toe"]]
    total = sum(u["toe"] for u in mine) or 1
    share = lambda test: round(sum(u["toe"] for u in mine if test(u)) / total, 2)
    # Only what was there at the start counts, so reinforcements don't hide losses.
    out = {"own_lost": toe(start, True) - toe(end, True, start), "enemy_lost": toe(start, False) - toe(end, False, start)}
    out["held"] = [n for n, c in PLACES.items() if any(tuple(u["hex"]) == c for u in mine)]
    out["within_2_of_enemy"] = share(lambda u: any(distance(u["hex"], f["hex"]) <= 2 for f in foes))
    out["disorganized"] = share(lambda u: u["cohesion"] <= -10)
    out["no_fuel"] = share(lambda u: u["motorized"] and not u["fuel"])
    out["no_ammo"] = share(lambda u: not u["ammo"])
    out["mean_cohesion"] = round(sum(u["cohesion"] * u["toe"] for u in mine) / total, 1)
    return out


if __name__ == "__main__":
    for run in sys.argv[1:]:
        side = json.loads((Path(run) / "side.json").read_text()) if (Path(run) / "side.json").exists() else "commonwealth" if "commonwealth" in run else "axis"
        print(run, json.dumps(score(run, side)))
