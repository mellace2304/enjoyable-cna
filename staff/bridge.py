"""Client for the Rust engine's `cna-bridge` process (JSON lines over stdin/stdout)."""
import itertools
import json
import queue
import subprocess
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BINARY = ROOT / "engine/target/release/cna-bridge"


class GameOver(Exception):
    pass


class Bridge:
    def __init__(self, scenario, side, turns, seed, enemy, out, on_event, air=False):
        if not BINARY.exists():
            raise FileNotFoundError("The game engine isn't built yet. Run ./setup.sh first.")
        self.on_event, self.ids, self.waiting = on_event, itertools.count(1), {}
        self.lock, self.closed, self.result, self.ready = threading.Lock(), False, None, queue.Queue()
        self.err = open(Path(out) / "engine.log", "w")
        self.proc = subprocess.Popen(
            [str(BINARY), "--scenario", scenario, "--side", side, "--turns", str(turns), "--seed", str(seed),
             "--enemy", enemy, "--air", "on" if air else "off", "--out", str(out)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.err, text=True)
        threading.Thread(target=self._read, daemon=True).start()
        self.info = self.ready.get(timeout=60)
        if self.info is None:
            raise RuntimeError(f"The game engine stopped on startup; see {out}/engine.log")

    def _read(self):
        for line in self.proc.stdout:
            m = json.loads(line)
            if m.get("event") == "ready":
                self.ready.put(m)
            elif m.get("event") == "game_over":
                self.result = m["result"]
            elif "event" in m:
                self.on_event(m)
            elif q := self.waiting.pop(m["id"], None):
                q.put(m)
        with self.lock:
            self.closed = True
            left, self.waiting = list(self.waiting.values()), {}
        self.ready.put(None)
        for q in left:
            q.put({"error": "game over"})

    def call(self, op, **kw):
        q, i = queue.Queue(), next(self.ids)
        with self.lock:
            if self.closed:
                raise GameOver
            self.waiting[i] = q
            try:
                self.proc.stdin.write(json.dumps({"id": i, "op": op, **kw}) + "\n")
                self.proc.stdin.flush()
            except OSError:
                raise GameOver
        m = q.get()
        if m.get("error") == "game over":
            raise GameOver
        if "error" in m:
            raise RuntimeError(m["error"])
        return m["result"]

    def close(self):
        self.proc.kill()
        self.proc.wait()
        self.err.close()
