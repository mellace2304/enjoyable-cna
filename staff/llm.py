"""Talks to any OpenAI-compatible chat endpoint and returns validated JSON.

Roles (commander / captain / officer) map to a provider + model, so each rank can run on
different compute. Every reply is checked against a JSON schema; a bad one is retried once with
the error, then handed to the role's fallback.
"""
import copy
import json
import os
import re
import threading
import time
import urllib.error
import urllib.request
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONFIG, SECRETS = ROOT / "config.json", ROOT / "secrets.json"
RANKS = ("commander", "captain", "officer")

NO_THINK = {"chat_template_kwargs": {"enable_thinking": False}}
DEFAULT = {
    "providers": {
        "local": {"base_url": "http://127.0.0.1:8080/v1", "api_key_env": "", "concurrency": 1,
                  "structured": "json_schema", "extra": NO_THINK},
        "nvidia": {"base_url": "https://integrate.api.nvidia.com/v1", "api_key_env": "NVIDIA_API_KEY",
                   "concurrency": 4, "structured": "json_schema", "extra": {}},
    },
    "roles": {r: {"provider": "local", "model": "qwen3.5-4b", "temperature": t, "max_tokens": m,
                  "fallback": None}
              for r, t, m in (("commander", 0.6, 900), ("captain", 0.4, 1400), ("officer", 0.3, 300))},
}


class LLMError(Exception):
    pass


def load_config():
    cfg = copy.deepcopy(DEFAULT)
    if CONFIG.exists():
        saved = json.loads(CONFIG.read_text())
        cfg["providers"] = saved.get("providers", cfg["providers"])
        for r in RANKS:
            cfg["roles"][r].update(saved.get("roles", {}).get(r, {}))
    return cfg


def load_secrets():
    return json.loads(SECRETS.read_text()) if SECRETS.exists() else {}


def save_config(cfg, keys=None):
    """`keys` holds newly typed API keys; they go in a private file, never in config.json."""
    for name, p in cfg["providers"].items():
        if not re.match(r"https?://", p.get("base_url", "")):
            raise ValueError(f"{name}: base URL must start with http:// or https://")
        if p.get("structured", "json_schema") not in ("json_schema", "json_object", "none"):
            raise ValueError(f"{name}: unknown structured-output mode")
        p["concurrency"] = max(1, min(64, int(p.get("concurrency") or 1)))
    for r in RANKS:
        role = cfg["roles"][r]
        for ref in filter(None, (role, role.get("fallback"))):
            if ref["provider"] not in cfg["providers"]:
                raise ValueError(f"{r}: no provider called {ref['provider']}")
    secrets = load_secrets()
    old = load_config()["providers"]
    for name in list(secrets):
        # Never send a stored key to a different address than the one it was entered for.
        if name not in cfg["providers"] or old.get(name, {}).get("base_url") != cfg["providers"][name]["base_url"]:
            del secrets[name]
    secrets.update({n: k for n, k in (keys or {}).items() if k and n in cfg["providers"]})
    fd = os.open(SECRETS, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(secrets, f)
    CONFIG.write_text(json.dumps(cfg, indent=2))


def check(value, schema, path="reply"):
    """The subset of JSON Schema the prompts use. Returns an error string or None."""
    kind = schema.get("type")
    if kind == "object":
        if not isinstance(value, dict):
            return f"{path} must be an object"
        for k in schema.get("required", []):
            if k not in value:
                return f"{path}.{k} is missing"
        for k, v in value.items():
            sub = schema.get("properties", {}).get(k)
            if sub and (err := check(v, sub, f"{path}.{k}")):
                return err
    elif kind == "array":
        if not isinstance(value, list):
            return f"{path} must be a list"
        if len(value) > schema.get("maxItems", 99):
            return f"{path} has too many items"
        for i, v in enumerate(value):
            if err := check(v, schema["items"], f"{path}[{i}]"):
                return err
    elif kind == "string" and not isinstance(value, str):
        return f"{path} must be text"
    elif kind == "integer" and (not isinstance(value, int) or isinstance(value, bool)):
        return f"{path} must be a whole number"
    if "enum" in schema and value not in schema["enum"]:
        return f"{path} must be one of {json.dumps(schema['enum'])}"
    return None


def extract_json(text):
    text = re.sub(r"<think>.*?</think>", "", text or "", flags=re.S)
    start = text.find("{")
    if start < 0:
        raise ValueError("no JSON object in the reply")
    return json.JSONDecoder().raw_decode(text[start:])[0]


class Gate:
    """Lets `size` requests through at once; when there is a queue, whoever is talking to the player goes first."""

    def __init__(self, size):
        self.free, self.queue, self.cv, self.ticket = size, [], threading.Condition(), 0

    @contextmanager
    def turn(self, first=False):
        with self.cv:
            self.ticket += 1
            me = (not first, self.ticket)
            self.queue.append(me)
            self.cv.wait_for(lambda: self.free and min(self.queue) == me)
            self.queue.remove(me)
            self.free -= 1
            self.cv.notify_all()
        try:
            yield
        finally:
            with self.cv:
                self.free += 1
                self.cv.notify_all()


class LLM:
    def __init__(self, on_call=None):
        self.on_call = on_call or (lambda rec: None)
        self.lock = threading.Lock()
        self.reload()

    def reload(self):
        with self.lock:
            self.cfg = load_config()
            self.secrets = load_secrets()
            self.gates = {n: Gate(max(1, p["concurrency"])) for n, p in self.cfg["providers"].items()}
            self.modes = {n: p.get("structured", "json_schema") for n, p in self.cfg["providers"].items()}

    def _key(self, name):
        env = self.cfg["providers"][name].get("api_key_env")
        return self.secrets.get(name) or (os.environ.get(env, "") if env else "")

    def _http(self, name, path, body=None, timeout=180):
        p = self.cfg["providers"][name]
        headers = {"Content-Type": "application/json", "User-Agent": "enjoyable-cna"}
        if key := self._key(name):
            headers["Authorization"] = f"Bearer {key}"
        req = urllib.request.Request(p["base_url"].rstrip("/") + path, headers=headers,
                                     data=json.dumps(body).encode() if body else None)
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return json.load(r)

    def models(self, name):
        return sorted(m["id"] for m in self._http(name, "/models", timeout=15)["data"])

    def _complete(self, ref, role, messages, schema, first=False):
        name = ref["provider"]
        if name not in self.gates:
            raise LLMError(f"no provider called {name}")
        for attempt in range(5):
            mode = self.modes[name]
            body = {"model": ref["model"], "messages": messages, "temperature": role["temperature"],
                    "max_tokens": role["max_tokens"], **self.cfg["providers"][name].get("extra", {})}
            if mode == "json_schema":
                body["response_format"] = {"type": "json_schema", "json_schema": {
                    "name": "orders", "strict": True, "schema": schema}}
            elif mode == "json_object":
                body["response_format"] = {"type": "json_object"}
            try:
                with self.gates[name].turn(first):
                    out = self._http(name, "/chat/completions", body)
                return out["choices"][0]["message"].get("content") or "", out.get("usage") or {}
            except urllib.error.HTTPError as e:
                detail = e.read().decode(errors="replace")[:300]
                if e.code in (400, 422) and mode != "none":
                    # This server doesn't take that response_format: step down and remember.
                    self.modes[name] = "json_object" if mode == "json_schema" else "none"
                    continue
                if e.code in (429, 500, 502, 503) and attempt < 4:
                    after = e.headers.get("Retry-After", "")
                    time.sleep(min(30, float(after) if after.replace(".", "", 1).isdigit() else 2 ** (attempt + 1)))
                    continue
                raise LLMError(f"{name} answered {e.code}: {detail}")
            except (OSError, ValueError, KeyError, IndexError, TypeError) as e:
                raise LLMError(f"{name}: {e}")
        raise LLMError(f"{name} kept refusing the request")

    def ask(self, rank, agent, system, user, schema, heat=0, first=False):
        """One decision. Raises LLMError if the role's model and its fallback both fail."""
        role = self.cfg["roles"][rank]
        role = role | {"temperature": min(1.5, role["temperature"] + heat)}
        system += "\n\nReply with one JSON object matching this schema and nothing else:\n" + json.dumps(schema)
        last = None
        for ref in filter(None, (role, role.get("fallback"))):
            messages = [{"role": "system", "content": system}, {"role": "user", "content": user}]
            for _ in range(2):
                t = time.time()
                rec = {"agent": agent, "rank": rank, "provider": ref["provider"], "model": ref["model"],
                       "system": system, "user": messages[-1]["content"]}
                try:
                    text, usage = self._complete(ref, role, messages, schema, first)
                except LLMError as e:
                    last = str(e)
                    self.on_call({**rec, "seconds": time.time() - t, "error": last})
                    break
                try:
                    value = extract_json(text)
                    err = check(value, schema)
                except ValueError as e:
                    value, err = None, str(e)
                self.on_call({**rec, "seconds": time.time() - t, "reply": text, "error": err,
                              "tokens_in": usage.get("prompt_tokens", 0), "tokens_out": usage.get("completion_tokens", 0)})
                if not err:
                    return value
                last = err
                messages += [{"role": "assistant", "content": text},
                             {"role": "user", "content": f"That reply was rejected: {err}. Send the corrected JSON only."}]
        raise LLMError(last)
