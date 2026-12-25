"""Hex geometry and plain-language locations (small models handle place names far better than hex ids)."""
import math


def _cube(c):
    x = c[0] - (c[1] + (c[1] & 1)) // 2
    return x, -x - c[1], c[1]


def distance(a, b):
    return max(abs(p - q) for p, q in zip(_cube(a), _cube(b)))


def bearing(a, b):
    """Compass direction from a to b (rows count northward, columns eastward)."""
    dx = (b[0] - (b[1] & 1) / 2) - (a[0] - (a[1] & 1) / 2)
    dy = (b[1] - a[1]) * 0.866
    return ["E", "NE", "N", "NW", "W", "SW", "S", "SE"][round(math.atan2(dy, dx) / (math.pi / 4)) % 8]


# Places people talk about that the engine's map data leaves unnamed.
EXTRA = {"Halfaya Pass": (88, 39)}


class Gazetteer:
    def __init__(self, map_):
        self.places, self.terrain, self.wells = {}, {}, set()
        for h in map_["hexes"]:
            c = (h["col"], h["row"])
            self.terrain[c] = h["terrain"]
            if h["terrain"] == "MajorCity" or {"Oasis", "Village", "Bir"} & set(h.get("features", ())):
                self.wells.add(c)
            if h.get("label"):
                self.places.setdefault(h["label"], c)
        # The Commonwealth's railway brings water with it.
        self.railway = {tuple(e[k]) if isinstance(e[k], list) else (e[k]["col"], e[k]["row"]) for e in map_["hexsides"] if e["kind"] == "Railroad" for k in "ab"}
        self.places.update({n: c for n, c in EXTRA.items() if c in self.terrain})

    def mentioned(self, text):
        """Places named in free text; "Halfaya" is enough for "Halfaya Pass"."""
        low = text.lower()
        return [n for n in self.places if n.lower() in low or n in EXTRA and n.split()[0].lower() in low]

    def where(self, c):
        name, at = min(self.places.items(), key=lambda p: distance(p[1], c), default=(None, None))
        if name is None:
            return f"hex {c[0]},{c[1]}"
        d = distance(at, c)
        return name if d == 0 else f"{d} hex{'es' if d > 1 else ''} {bearing(at, c)} of {name}"
