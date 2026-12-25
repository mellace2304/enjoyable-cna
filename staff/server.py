"""Local web server: the page, a JSON API and a live event stream. Binds to this machine only."""
import json
import queue
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from . import wits
from .command import PAUSES, Campaign
from .llm import LLM, RANKS, load_config, load_secrets, save_config

ROOT = Path(__file__).resolve().parent.parent
SCENARIOS = {"scenario1": "The Italian Offensive, September 1940", "campaign": "The whole campaign (large)", "skirmish": "Skirmish (small test)"}


class Desk:
    """The one running game and everyone watching it."""

    def __init__(self):
        self.game, self.watchers, self.lock = None, set(), threading.Lock()

    def publish(self, kind, data):
        msg = json.dumps({"kind": kind, "data": data})
        for q in list(self.watchers):
            q.put(msg)

    def new(self, o):
        opts = {"scenario": o.get("scenario", "scenario1"), "side": o.get("side", "axis"), "enemy": o.get("enemy", "greedy"),
                "turns": max(1, min(111, int(o.get("turns", 6)))), "seed": int(o.get("seed", 42)), "pause_after": o.get("pause_after", "turn"),
                "wits": wits.by_rank(o.get("wits", "capable")), "air": o.get("air", True) in (True, "on")}
        if opts["scenario"] not in SCENARIOS or opts["side"] not in ("axis", "commonwealth") or opts["enemy"] not in ("greedy", "random") \
                or opts["pause_after"] not in PAUSES:
            raise ValueError("Unknown game option.")
        with self.lock:
            if self.game:
                self.game.stop()
            out = ROOT / "runs" / time.strftime("%Y%m%d-%H%M%S")
            out.mkdir(parents=True, exist_ok=True)
            self.game = Campaign(opts, out, self.publish)
        threading.Thread(target=self.game.run, daemon=True).start()
        self.publish("new", None)


desk = Desk()


def public_config():
    cfg, secrets = load_config(), load_secrets()
    import os
    for n, p in cfg["providers"].items():
        p["has_key"] = bool(secrets.get(n) or os.environ.get(p.get("api_key_env") or "-"))
    return cfg


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    allowed = ()  # extra addresses the owner serves this page under, e.g. through Tailscale

    def log_message(self, *a):
        pass

    def local(self):
        """Refuse other sites' pages (cross-origin posts, DNS rebinding): this API can spend API credits."""
        port = self.server.server_address[1]
        ok = {f"127.0.0.1:{port}", f"localhost:{port}", *self.allowed}
        origin = self.headers.get("Origin")
        return self.headers.get("Host") in ok and (origin is None or origin.split("://")[-1] in ok)

    def send(self, code, body, ctype="application/json"):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if not self.local():
            return self.send(403, {"error": "local use only"})
        if self.path == "/":
            return self.send(200, (ROOT / "web/index.html").read_bytes(), "text/html; charset=utf-8")
        if self.path in ("/app.js", "/clock.js", "/talk.js", "/map.js", "/style.css"):
            return self.send(200, (ROOT / "web" / self.path[1:]).read_bytes(), "text/css" if self.path.endswith("css") else "text/javascript")
        if self.path == "/api/state":
            return self.send(200, desk.game.snapshot(True) if desk.game else {"scenarios": SCENARIOS})
        if self.path == "/api/config":
            return self.send(200, public_config())
        if self.path == "/api/events":
            return self.events()
        self.send(404, {"error": "not found"})

    def events(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.end_headers()
        q = queue.Queue()
        desk.watchers.add(q)
        try:
            while True:
                try:
                    self.wfile.write(f"data: {q.get(timeout=15)}\n\n".encode())
                except queue.Empty:
                    self.wfile.write(b": still here\n\n")
                self.wfile.flush()
        except OSError:
            pass
        finally:
            desk.watchers.discard(q)
            self.close_connection = True

    def do_POST(self):
        size = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(min(size, 1_000_000))
        if not self.local() or self.headers.get_content_type() != "application/json":
            return self.send(403, {"error": "local use only"})
        try:
            self.send(200, self.act(json.loads(raw or b"{}")) or {"ok": True})
        except Exception as e:
            self.send(400, {"error": str(e)})

    def act(self, b):
        if self.path == "/api/new":
            return desk.new(b)
        if self.path == "/api/config":
            save_config({"providers": b["providers"], "roles": {r: b["roles"][r] for r in RANKS}}, b.get("keys"))
            if desk.game:
                desk.game.llm.reload()
            return public_config()
        if self.path == "/api/models":
            return {"models": LLM().models(b["provider"])}
        game = desk.game
        if not game:
            raise ValueError("No game is running.")
        if self.path == "/api/say":
            text = str(b.get("text", "")).strip()[:4000]
            if text:
                game.leader_says(text, b.get("to", "commander"), b.get("order"), b.get("about"))
            if b.get("go") and game.paused:
                game.resume()
            return
        if self.path == "/api/retake":
            return game.retake(b.get("n"), bool(b.get("order")))
        if self.path == "/api/pause":
            return game.pause()
        if self.path == "/api/resume":
            return game.resume()
        if self.path == "/api/wits":
            return game.set_wits(b.get("value"), b.get("who", "all"))
        if self.path == "/api/pause_after":
            if b.get("value") not in PAUSES:
                raise ValueError("Unknown pause setting.")
            game.pause_after = b["value"]
            return
        raise ValueError("Unknown request.")


def serve(port, allowed=()):
    Handler.allowed = tuple(allowed)
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.daemon_threads = True
    print(f"Enjoyable CNA is ready: http://127.0.0.1:{port}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        if desk.game:
            desk.game.stop()
