"""python -m staff            open the web interface
python -m staff play ...   run a game in the terminal"""
import argparse
import json
import time
from pathlib import Path

from .command import PAUSES, Campaign
from .server import serve
from .wits import MODES, RANKS


def play(a):
    out = Path(a.out or f"runs/{time.strftime('%Y%m%d-%H%M%S')}")
    out.mkdir(parents=True, exist_ok=True)
    start = time.time()

    def show(kind, d):
        if kind == "dispatch":
            head = f"[{time.time() - start:6.1f}s] T{d['turn']}.{d['stage']} {d['kind']:8} {d['title'] or ''}"
            print(f"{head}: {d['text']}", flush=True)
            for k in ("action", "reply"):
                if d.get(k):
                    print(f"{'':12}{k}: {d[k]}")
            for t, o in (d.get("orders") or d.get("tasks") or {}).items():
                print(f"{'':12}- {t}: {o}")

    opts = {"scenario": a.scenario, "side": a.side, "enemy": a.enemy, "turns": a.turns, "seed": a.seed, "pause_after": "never", "headless": True, "air": not a.no_air, "wits": dict(zip(RANKS, a.wits * 3)) if len(a.wits) == 1 else dict(zip(RANKS, a.wits))}
    game = Campaign(opts, out, show)
    game.leader_says(a.directive)
    game.resume()
    try:
        game.run()
    except KeyboardInterrupt:
        game.stop()
    print(json.dumps({"seconds": round(time.time() - start), "calls": game.calls, "result": game.over}, indent=2)[:3000])


p = argparse.ArgumentParser(prog="staff", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
p.add_argument("--port", type=int, default=8787)
p.add_argument("--allow-host", action="append", default=[], metavar="NAME:PORT",
               help="also answer under this address, for a private proxy such as tailscale serve; there is no login, so never a public one")
sub = p.add_subparsers(dest="cmd")
q = sub.add_parser("play")
q.add_argument("--directive", required=True)
q.add_argument("--scenario", default="scenario1", choices=["scenario1", "campaign", "skirmish"])
q.add_argument("--side", default="axis", choices=["axis", "commonwealth"])
q.add_argument("--enemy", default="greedy", choices=["greedy", "random"])
q.add_argument("--turns", type=int, default=1)
q.add_argument("--seed", type=int, default=42)
q.add_argument("--wits", nargs="+", default=["capable"], choices=MODES, help="how bright your staff are: one calibre, or three for commander-in-chief, commanders, officers")
q.add_argument("--no-air", action="store_true", help="leave the air forces out of the 1940 scenario")
q.add_argument("--out")
args = p.parse_args()
if args.cmd == "play" and len(args.wits) not in (1, 3):
    p.error("--wits takes one calibre or three")
play(args) if args.cmd == "play" else serve(args.port, args.allow_host)
