"""The chain of command.

    Supreme leader (you) -> Commander-in-Chief -> four commanders -> officers -> engine

The top five are the team the board game asks each side to field: a Commander-in-Chief and a Front-line,
a Rear Area, a Logistics and an Air Commander. Orders go down the chain at the start of an Operations
Stage; when it ends, reports come back up it, each rank hearing only what the one below chose to say.

Models choose; code foresees. Every option put to a commander or officer carries a forecast that the engine
made by playing it out on a private copy of the game (fresh dice, enemy assumed at full strength).

The Commander-in-Chief re-plans once per Operations Stage and whenever you interject. The Front-line and Rear
Area Commanders give each officer a task and an objective; the Logistics Commander does the same for truck
convoys; the Air Commander sends out the squadrons himself. Officers pick from a menu of moves the engine can actually carry out. Routine upkeep is done by an adjutant (plain code).
"""
import json
import math
import random
import re
import threading
import time
from collections import deque
from concurrent.futures import ThreadPoolExecutor

from . import wits
from .bridge import Bridge, GameOver
from .geo import Gazetteer, distance
from .llm import LLM, LLMError

UNLIMITED = 500_000  # Cairo and Alexandria: the engine counts these bases as bottomless
CARGO = ("Fuel", "Ammo", "Stores", "Water")
TEAM = {"front": "Front-line Commander", "rear": "Rear Area Commander", "logistics": "Logistics Commander", "air": "Air Commander"}
SORTIES = {  # what the Air Commander can order: name -> (what it does, the engine's mission)
    "bomb the troops": ("pins them, so they fight worse", ("FlyBombingMissionAt", "Personnel")),
    "bomb the trucks": ("destroys transport", ("FlyBombingMissionAt", "TruckConvoy")),
    "bomb the supplies": ("burns part of a dump", ("FlyBombingMissionAt", "SupplyDump")),
    "strafe the infantry": ("kills some, at the risk of flak", ("Strafe", "Infantry")),
    "scout": ("shows the enemy's real strength", ("ReconHex", None)),
}
TASKS = {"attack": "close with the enemy and assault", "advance": "move to the objective, avoid a fight if possible",
         "hold": "stay and defend", "withdraw": "pull back to the objective"}
POSTURES = ("attack", "advance", "hold", "withdraw", "reserve")
FORCED = 10  # capability points beyond its allowance a unit spends on a forced march, one disorganization each
DICE = 40  # simulated battles behind each combat forecast
COMBAT = ("CloseAssault", "Barrage", "AntiArmor")
UPKEEP = {
    "Organization": ("WithdrawSquadron", "TrucksDrawWater", "ConvoyDrawWater", "LoadTrucks", "DeploySgsu", "AssignSquadronPlanes", "AssignPilot"),
    "Repair": ("Repair", "RepairConvoyTrucks", "RepairCapturedEquipment", "RepairShip"),
    "NavalConvoyArrival": ("DeliverConvoy",),
    "AircraftMaintenance": ("RefitSquadron", "ReadySquadron", "ArmSquadron"),
    "LandSupportAir": ("RefitSquadron", "ReadySquadron", "ArmSquadron"),
}
PAUSES = ("plan", "stage", "turn", "never")
TEXT = {"type": "string"}


def obj(**props):
    return {"type": "object", "properties": props, "required": list(props), "additionalProperties": False}


def plain(name):
    """Headquarters counters stand for their formation: "7th Armored Div HQE" -> "7th Armored Div"."""
    return re.sub(r" HQE?$", "", name)


def enum(values):
    return {"type": "string", "enum": list(values)}


class Stopped(Exception):
    pass


class Agent:
    def __init__(self, id_, rank, title, boss=None, units=(), convoy=None):
        self.id, self.rank, self.title, self.boss = id_, rank, title, boss
        self.units, self.convoy = set(units), convoy
        self.orders, self.task, self.objective = "", "", ""
        self.report, self.status = "", "idle"
        self.log, self.direct = deque(maxlen=4), []
        self.deeds = []  # what he did this stage, for his report
        self.talk = deque(maxlen=8)  # what he and the leader last said to each other
        self.places = []  # hexes he answers for besides his units': airfields
        self.stung = None  # the stage in which the leader last shouted at him

    def view(self):
        return {k: getattr(self, k) for k in ("id", "rank", "title", "boss", "orders", "task", "objective", "report", "status")} \
            | {"units": sorted(self.units), "convoy": self.convoy, "places": self.places}


class Campaign:
    def __init__(self, opts, out, publish):
        self.opts, self.out, self.publish = opts, out, publish
        self.cv, self.paused, self.stopped = threading.Condition(), "Waiting for your first directive.", False
        self.pause_after = opts.get("pause_after", "turn")
        self.directive, self.inbox, self.history = "", [], deque(maxlen=8)
        self.agents, self.board, self.status, self.over = {}, {}, {}, None
        self.clock, self.opening, self.felt, self.fighting, self.key_before = {"first": {}}, {}, {}, None, ""
        self.air, self.heard = {}, []
        self.talking, self.patience = 0, 0  # words of the leader not yet understood, and how long to wait for that
        self.headlines, self.holders, self.before, self.striking = [], {}, None, None
        self.hits, self.started = {}, {}
        self.wits, self.own_wits, self.dice = wits.by_rank(opts.get("wits", "capable")), {}, random.Random(opts["seed"])
        self.calls = {"count": 0, "failed": 0, "tokens_in": 0, "tokens_out": 0, "seconds": 0.0}
        self.feed, self.feed_lock = [], threading.Lock()
        self.call_log = open(out / "calls.jsonl", "a")
        self.llm = LLM(self._on_call)
        self.bridge = Bridge(opts["scenario"], opts["side"], opts["turns"], opts["seed"], opts["enemy"], out, self._on_engine, opts.get("air", False))
        self.info = self.bridge.info
        self.geo = Gazetteer(self.info["map"])
        self.side = self.info["side"]

    # ---- calibre -----------------------------------------------------------------------------

    def nature(self, a):
        return wits.calibre(self.own_wits.get(a.id, self.wits[a.rank]), self.opts["seed"], a.id)

    def level(self, a):
        """What he decides like right now: his nature, or a notch above it after a shouting."""
        return wits.sharper(self.nature(a)) if a.stung == self.now() else self.nature(a)

    def now(self):
        return self.status.get("game_turn"), self.status.get("operations_stage")

    def view(self, a):
        return a.view() | {"wits": self.level(a), "nature": self.nature(a), "stung": a.stung == self.now()}

    def set_wits(self, mode, who="all"):
        """`who` is "all", a rank, or one member of staff. A wider setting replaces the narrower ones under it."""
        if mode not in wits.MODES or who != "all" and who not in wits.RANKS and who not in self.agents:
            raise ValueError("Unknown staff calibre.")
        if who == "all":
            self.wits, self.own_wits = wits.by_rank(mode), {}
        elif who in self.agents and who != "commander":
            self.own_wits[who] = mode
        else:
            self.wits[who] = mode
            self.own_wits = {i: m for i, m in self.own_wits.items() if self.agents[i].rank != who}
        self.publish("wits", {"wits": self.wits, "agents": [self.view(a) for a in self.agents.values()]})

    def slips(self, a):
        """He meant well, but did something else."""
        return self.dice.random() < wits.SLIP[self.level(a)]

    # ---- reporting -------------------------------------------------------------------------

    def say(self, kind, text, agent=None, **extra):
        a = self.agents.get(agent)
        with self.feed_lock:
            # Who is being spoken to, so that a conversation can be followed.
            to = agent if kind == "leader" else "leader" if kind == "retort" else a.boss or "leader" if a and kind in ("report", "debrief") else None
            item = {"n": len(self.feed), "kind": kind, "text": text, "agent": agent, "title": a.title if a else None,
                    "to": to, "to_title": self.agents[to].title if to in self.agents else None,
                    "rank": a.rank if a else None, "turn": self.status.get("game_turn"),
                    "stage": self.status.get("operations_stage"), "phase": self.status.get("phase"), **extra}
            self.feed.append(item)
        self.publish("dispatch", item)
        return item

    def headline(self, text, tone="plain", at=None, agent=None):
        """One line a busy leader would want to know. Tone is good, bad or plain."""
        item = {"n": len(self.headlines), "text": text, "tone": tone, "at": at, "agent": agent,
                "turn": self.status.get("game_turn"), "stage": self.status.get("operations_stage")}
        self.headlines.append(item)
        self.publish("headline", item)

    def _on_call(self, rec):
        with self.feed_lock:
            c = self.calls
            c["count"] += 1
            c["failed"] += bool(rec.get("error"))
            c["seconds"] += rec["seconds"]
            c["tokens_in"] += rec.get("tokens_in", 0)
            c["tokens_out"] += rec.get("tokens_out", 0)
            self.call_log.write(json.dumps(rec) + "\n")
            self.call_log.flush()
        self.publish("calls", self.calls)

    def _on_engine(self, e):
        if e["event"] == "command" and (not e["own"] or e["kind"] in COMBAT):
            if not e["own"]:
                for c in re.findall(r"\((\d+),\s*(\d+)\)", e["text"])[-1:]:
                    c = (int(c[0]), int(c[1]))
                    self.felt[c] = self.felt.get(c, 0) + 1
                    self.hits[c] = self.hits.get(c, 0) + 1
            self.say("battle" if e["own"] else "enemy", e["text"], self.fighting if e["own"] else None)
        elif e["event"] == "clock":
            self.tick(e["turn"], e["stage"], e["phase"], e["side"], e["first"])

    def tick(self, turn, stage, phase, side, first=None):
        """Where the game is in its sequence of play, the enemy's steps included."""
        old = self.clock
        order = dict(old["first"]) if old.get("turn") == turn else {}
        if first and stage:
            order[stage] = first
        new = {"turn": turn, "stage": stage, "phase": phase, "side": side, "first": order}
        if new != old:
            self.clock = new
            self.publish("clock", new)

    def set_status(self, agent, status):
        agent.status = status
        self.publish("agent", self.view(agent))

    def snapshot(self, with_map=False):
        s = {"opts": self.opts, "wits": self.wits, "side": self.side, "label": self.info["label"], "objectives": self.info["objectives"],
             "status": self.status, "paused": self.paused, "pause_after": self.pause_after, "directive": self.directive,
             "agents": [self.view(a) for a in list(self.agents.values())], "board": self.board, "calls": self.calls, "over": self.over, "clock": self.clock}
        if with_map:
            s |= {"map": self.info["map"], "feed": list(self.feed), "headlines": list(self.headlines)}
        return s

    # ---- the leader's controls ---------------------------------------------------------------

    def leader_says(self, text, to="commander", order=None, about=None):
        """`order`: True or False if the page knows; None lets whoever is spoken to judge whether it is an order or just talk."""
        a = self.agents.get(to)
        if a is None and to != "commander":  # he can be briefed before his staff is assembled
            raise ValueError("No such member of staff.")
        if a is None or to == "commander" and not (self.directive or self.inbox):
            order = True
        about = next((d for d in self.feed if d["n"] == about and d["agent"] == to), None) if about is not None else None
        item = self.say("leader", text, to, about=about and about["n"], taken=None if order is None else "order" if order else "remark")
        if order:
            self.obey(to, text, about)
        if not a or self.over:
            return
        if loud := wits.shouting(text):
            a.stung = self.now()
            self.publish("agent", self.view(a))
        with self.cv:
            self.talking += order is None
            self.patience = time.time() + 60
        threading.Thread(target=self.answer_back, args=(a, item, about, loud, order), daemon=True).start()

    def obey(self, to, text, about=None):
        if about and about.get("question"):
            text = f'{text} (answering your question: "{about["question"]}")'
        with self.cv:
            if to == "commander":
                self.inbox.append(text)
            else:
                self.agents[to].direct.append(text)

    def retake(self, n, order):
        """The player says how he meant something he said earlier."""
        d = next((d for d in self.feed if d["n"] == n and d["kind"] == "leader"), None)
        if not d or d.get("taken") == ("order" if order else "remark"):
            return
        with self.cv:
            queue = self.inbox if d["agent"] == "commander" else self.agents[d["agent"]].direct
            stale = [t for t in queue if t.startswith(d["text"])]
            if not order and not stale:
                raise ValueError("They have already acted on it. Tell them what to do instead.")
            if not order:
                queue.remove(stale[-1])
        if order:
            self.obey(d["agent"], d["text"])
        d["taken"] = "order" if order else "remark"
        self.publish("understood", {"n": n, "taken": d["taken"]})

    def truth(self, a):
        """What really happened to him and his people this stage, so that he can't invent a catastrophe when asked."""
        men = [o for o in ([a] if a.units else self.agents.values()) if o.id in self.opening and (a.rank == "commander" or a.id in (o.id, o.boss))]
        told = sorted(((o, *self.facts(o)) for o in men), key=lambda t: -t[2])
        lines = [f"- {o.title.removeprefix('Officer, ')}: {fact} {self.short_of(o)}." for o, fact, _ in told[:7]]
        if a.rank != "officer":
            dry = [o.title.removeprefix("Officer, ") for o in men if self.thirsty(o)]
            lines.append(f"- Commands short of water: {', '.join(dry) or 'none'}")
        return "\n".join(lines)

    def answer_back(self, a, item, about, loud, order):
        """An immediate word in reply. If it was an order, his next decision carries it out."""
        text, facts = item["text"], self.describe_group(a) if self.alive(a) else ""
        chat = "\n".join(a.talk)
        user = (f"{facts and 'YOUR COMMAND, TRULY: ' + facts}\nYOUR ORDERS: {a.orders or 'none yet'}\nWHAT YOU DID THIS STAGE: {'; '.join(a.deeds) or '; '.join(a.log) or 'nothing yet'}\n"
                f"WHAT TRULY HAPPENED THIS STAGE\n{self.truth(a) or 'nothing yet'}\nYOUR LAST REPORT: {a.report or 'none yet'}\n" + (f"KEY PLACES NOW\n{self.key_places()}\n" if a.rank != "officer" else "")
                + (f"\nYOUR CONVERSATION SO FAR\n{chat}\n" if chat else "")
                + (f"\nHe is speaking about this message of yours: \"{(about.get('question') or about['text'])[:500]}\"\n" if about else "")
                + f"\nThe supreme leader {'SHOUTS' if loud else 'says'} to you in person:\n\"{text}\"\n\n"
                "First judge what he means: \"order\" only if he tells you what your troops must do next. \"remark\" if he asks a question, demands an explanation, "
                "praises, scolds, chats, or speaks of what already happened or should have happened. An order can also be shouted, politely wished for, or come after praise or an insult. "
                "Then answer what he actually said, in character, in one to three sentences. If he asks why, give your real reason from the facts above. Claim no loss, thirst or shortage that is not listed there. "
                + ("If it is an order, say how you will carry it out. " if order is not False else "")
                + ("You are being dressed down in front of the whole headquarters: let it show." if loud else ""))
        out = None
        try:
            out = self.llm.ask(a.rank, a.id, self.persona(a, "You are in conversation with the supreme leader."), user,
                               obj(meaning=enum(("order", "remark")), answer=TEXT), wits.HEAT[self.nature(a)] + 0.3, first=True)
        except LLMError:
            pass
        finally:
            if order is None:  # if he can't be reached, better to take it as an order than to lose it
                item["taken"] = out["meaning"] if out else "order"
                if item["taken"] == "order":
                    self.obey(a.id, text, about)
                with self.cv:
                    self.talking -= 1
                    self.cv.notify_all()
                self.publish("understood", {"n": item["n"], "taken": item["taken"]})
        if self.stopped:
            return
        a.talk.append(f'He: "{text[:300]}"')
        if out:
            a.talk.append(f'You: "{out["answer"][:300]}"')
            self.say("retort", out["answer"], a.id, about=item["n"])
        else:
            self.say("fault", "Can't be reached just now. If that was an order, it will be passed on.", a.id)

    def memory(self, a):
        return "\n\nWHAT YOU AND THE SUPREME LEADER LAST SAID TO EACH OTHER\n" + "\n".join(list(a.talk)[-4:]) if a.talk else ""

    def resume(self):
        with self.cv:
            if not self.directive and not self.inbox:
                raise ValueError("Give your commander a directive first.")
            self.paused = None
            self.cv.notify_all()
        self.publish("paused", None)

    def pause(self, why="Paused by you."):
        with self.cv:
            self.paused = why
        self.publish("paused", why)

    def stop(self):
        with self.cv:
            self.stopped = True
            self.cv.notify_all()
        self.bridge.close()

    def checkpoint(self):
        """Safe point between actions: honour pause/stop. True if the leader has new words for the commander."""
        with self.cv:
            while not self.stopped and (self.paused or self.talking and time.time() < self.patience):
                self.cv.wait(1)
            if self.stopped:
                raise Stopped
            return bool(self.inbox)

    # ---- situation ---------------------------------------------------------------------------

    def refresh(self):
        obs = self.bridge.call("observe", filter={"detail": True})
        view = self.bridge.call("overview")
        self.status = view["status"]
        at = lambda h: (h["coord"][0], h["coord"][1]) if h and h.get("coord") else None
        self.units = {u["id"]: u | {"at": at(u["hex"])} for u in obs["own_units"] if at(u["hex"])}
        self.enemy = {}
        for u in obs.get("enemy_units", []):
            self.enemy.setdefault(at(u["hex"]), []).append(u)
        self.dumps = {}
        for d in view["own_dumps"]["largest"]:
            if c := at(d["at"]):
                have = self.dumps.setdefault(c, dict.fromkeys(CARGO, 0))
                for k in CARGO:
                    v = d[k.lower()]
                    have[k] += 10**6 if v == "unlimited" else v
        self.convoys = {c["convoy"]: c | {"at": at(c["at"])} for c in (view.get("truck_convoys") or {}).get("convoys", [])}
        # What the enemy's counters are worth on paper; his real strength is hidden from us.
        spots = list(self.enemy)
        self.foe_toe = dict(zip(spots, (r.get("foe_toe", 0) for r in self.forecast([{"items": [], "target": list(e)} for e in spots]))))
        self.zoc = view.get("zoc_obligations") or {}
        self.shipping = view.get("axis_shipping") or {}
        self.problems = view.get("problems") or {}
        self.air = view.get("air") or {}
        self.board = {
            "own": [{"id": u["id"], "name": u["name"], "at": u["at"], "toe": u["toe_strength"], "fuel": u["fuel"], "ammo": u["ammo"],
                     "cohesion": u["cohesion"], "hq": u["is_hq"], "type": u["type"], "size": u["size"], "contact": u["in_contact"] or u["engaged"],
                     "dry": u["out_of_water"]} for u in self.units.values()],
            "enemy": [{"at": c, "units": [{"name": u["name"], "toe": u["toe_strength"], "size": u["size"]} for u in us]}
                      for c, us in self.enemy.items()],
            "dumps": [{"at": c, **v} for c, v in self.dumps.items()],
            "convoys": [{"id": i, "at": c["at"], "cargo": c["cargo"]} for i, c in self.convoys.items() if c["at"]],
        }
        if not self.agents:
            self.raise_staff()
        self.muster()
        self.board["stats"] = self.stats()
        self.publish("board", {"board": self.board, "status": self.status})
        self.news()

    def stats(self):
        """The army at a glance."""
        us = [u for u in self.units.values() if u["toe_strength"]]
        total = sum(u["toe_strength"] for u in us)
        def supply(pool, short):
            all_, bad = sum(u["toe_strength"] for u in pool), [u for u in pool if short(u)]
            return {"share": round(100 - 100 * sum(u["toe_strength"] for u in bad) / all_) if all_ else None, "short": [u["id"] for u in bad]}
        places = []
        wanted = self.geo.mentioned(self.directive)
        for n in dict.fromkeys(wanted + self.geo.mentioned(self.info["objectives"])):
            c = self.geo.places[n]
            now = "ours" if any(u["at"] == c for u in us) else "enemy" if c in self.enemy else None
            if now:  # an empty place still belongs to whoever stood there last
                if n in self.holders and self.holders[n] != now and self.before:
                    self.headline(f"{n} is ours" if now == "ours" else f"The enemy holds {n}", "good" if now == "ours" else "bad", c)
                self.holders[n] = now
            elif n not in self.holders:
                self.holders[n] = None
            places.append({"name": n, "at": c, "holder": self.holders[n], "empty": not now, "wanted": n in wanted})
        sq = self.air.get("squadrons", [])
        return {"strength": total, "stage_start": sum(t for t, _ in self.opening.values()) or total, "game_start": self.started.setdefault("strength", total),
                "fuel": supply([u for u in us if u["motorized"]], lambda u: not u["fuel"]), "ammo": supply(us, lambda u: not u["ammo"]),
                "water": supply(us, lambda u: u["out_of_water"]), "places": places,
                "planes": sum(q["planes"] for q in sq) if sq else None, "ready": sum(q["armed"] for q in sq)}

    def news(self):
        """Headlines from what changed since we last looked: losses and their cause, thirst, whole commands gone."""
        now = {o.id: (sum(u["toe_strength"] for u in self.alive(o)), self.position(o), self.thirsty(o), any(u["motorized"] for u in self.alive(o)))
               for o in self.agents.values() if o.units}
        old, self.before = self.before, now
        hits, self.hits = self.hits, {}
        for i, (toe, at, dry, wheels) in now.items():
            was, where, was_dry, had_wheels = (old or {}).get(i, (toe, at, dry, wheels))
            who, spot = self.agents[i].title.removeprefix("Officer, "), self.geo.where(at or where) if at or where else "the field"
            lost, n = was - toe, hits.get(where, 0) or hits.get(at, 0)
            if was and not toe:
                self.headline(f"{who} has been destroyed near {spot}", "bad", where, i)
            elif n and i != self.striking:
                self.headline(f"The enemy attacked {who} at {spot}" + (f": {lost} strength lost" if lost > 0 else ", without effect"), "bad" if lost > 0 else "plain", at, i)
            elif lost > 0 and i != self.striking:
                self.headline(f"{who} lost {lost} strength " + ("to thirst" if was_dry or dry else "to breakdowns" if had_wheels else f"at {spot}"), "bad", at, i)
            if dry and not was_dry:
                self.headline(f"{who} has run out of water at {spot}", "bad", at, i)
            elif was_dry and not dry and toe:
                self.headline(f"{who} has water again", "good", at, i)

    def raise_staff(self):
        axis = self.side == "Axis"
        self.agents["commander"] = Agent("commander", "commander", "Commander-in-Chief")
        groups = {}
        for u in self.units.values():
            groups.setdefault(u["at"], []).append(u)
        order = sorted(groups, key=lambda c: min((distance(c, e) for e in self.enemy), default=0))
        for id_, title in TEAM.items():
            self.agents[id_] = Agent(id_, "captain", title, "commander")
        for i, c in enumerate(order):
            us = groups[c]
            lead = max(us, key=lambda u: (u["is_hq"], u["size"] == "Division", u["toe_strength"]))
            boss = "front" if i < len(order) / 2 or len(order) < 5 else "rear"  # the half nearest the enemy
            self.agents[f"unit{lead['id']}"] = Agent(f"unit{lead['id']}", "officer", f"Officer, {plain(lead['name'])}", boss, [u["id"] for u in us])
        for i in sorted(self.convoys):
            self.agents[f"convoy{i}"] = Agent(f"convoy{i}", "officer", f"Transport Officer {i + 1}", "logistics", convoy=i)
        self.find_airfields()
        self.publish("staff", [self.view(a) for a in self.agents.values()])

    def muster(self):
        """Attach newly arrived units to the nearest officer, drop the lost ones, and pass whoever meets the enemy to the front."""
        officers = [a for a in self.agents.values() if a.rank == "officer" and a.convoy is None]
        known = set().union(*(a.units for a in officers)) if officers else set()
        for uid in set(self.units) - known:
            near = [a for a in officers if a.units & self.units.keys()]
            if near:
                host = min(near, key=lambda a: distance(self.position(a), self.units[uid]["at"]))
                host.units.add(uid)
        for a in officers:
            if a.boss == "rear" and self.alive(a) and self.to_front(self.position(a)) <= 2 and self.enemy:
                a.boss = "front"
                self.say("adjutant", f"{a.title.removeprefix('Officer, ')} has met the enemy and now answers to the Front-line Commander.")
                self.publish("agent", self.view(a))
        self.find_airfields()
        for i in self.convoys:
            if f"convoy{i}" not in self.agents:
                self.agents[f"convoy{i}"] = Agent(f"convoy{i}", "officer", f"Transport Officer {i + 1}", "logistics", convoy=i)
                self.publish("agent", self.view(self.agents[f"convoy{i}"]))

    def find_airfields(self):
        a, at = self.agents["air"], lambda q: (q.get("at") or {}).get("coord")
        a.places = sorted({tuple(at(q)) for q in self.air.get("squadrons", []) if at(q)})

    def alive(self, a):
        return [self.units[i] for i in a.units if i in self.units]

    def position(self, a):
        """Where the officer's main body is."""
        toe = {}
        for u in self.alive(a):
            toe[u["at"]] = toe.get(u["at"], 0) + u["toe_strength"] + 0.1
        return max(toe, key=toe.get) if toe else None

    def officers(self, boss):
        if boss == "logistics":
            return [a for a in self.agents.values() if a.convoy in self.convoys and a.convoy is not None and self.convoys[a.convoy]["at"]]
        return [a for a in self.agents.values() if a.boss == boss and self.alive(a)]

    def field_captains(self):
        return [self.agents[i] for i in ("front", "rear") if self.officers(i)]

    def near_enemies(self, c, limit=4):
        return sorted(((distance(c, e), e) for e in self.enemy), key=lambda x: x[0])[:limit]

    def describe_group(self, a, brief=False):
        us, c = self.alive(a), self.position(a)
        toe = sum(u["toe_strength"] for u in us)
        near = self.near_enemies(c, 1)
        s = f"{a.title.removeprefix('Officer, ')}: strength {toe}, at {self.geo.where(c)}"
        # A shortage only counts by the strength it affects, or one empty staff car makes a division look helpless.
        fighters = [u for u in us if u["toe_strength"]]
        def short(test, among=fighters):
            pool = sum(u["toe_strength"] for u in among)
            share = sum(u["toe_strength"] for u in among if test(u)) / pool if pool else 0
            return "" if share < 0.25 else "partly " if share < 0.75 else "ALL "
        flags = [part + name for name, part in (
            ("out of fuel", short(lambda u: u["fuel"] == 0, [u for u in fighters if u["motorized"]])),
            ("out of ammunition", short(lambda u: u["ammo"] == 0)), ("out of water", short(lambda u: u["out_of_water"])),
            ("disorganized", short(lambda u: u["cohesion"] <= -10)), ("in contact", short(lambda u: u["in_contact"] or u["engaged"]))) if part]
        if self.dying(a):
            flags.append("LOSING MEN TO THIRST")
        if near:
            s += f", nearest enemy {near[0][0]} hexes away"
        if flags:
            s += " [" + ", ".join(flags) + "]"
        if not brief:
            depot = min(((distance(c, x), x) for x, v in self.dumps.items() if v["Fuel"] + v["Ammo"] > 0), default=None)
            if depot:
                s += f", nearest supply dump {depot[0]} hexes away at {self.geo.where(depot[1])}" if depot[0] else ", on a supply dump"
            s += f". {len(us)} units, fuel {sum(u['fuel'] for u in us)}, ammo {sum(u['ammo'] for u in us)}, water {sum(u['water'] for u in us)}, {'a well here' if self.watered(c) else 'NO well here'}"
        return s

    # ---- water: infantry without it for two stages running start to die ----------------------

    def watered(self, c):
        return c in self.geo.wells or self.side == "Commonwealth" and c in self.geo.railway or self.dumps.get(c, {}).get("Water", 0) > 0

    def foot(self, o):
        return [u for u in self.alive(o) if u["toe_strength"] and not u["motorized"]]

    def thirsty(self, o):
        foot = self.foot(o)
        return bool(foot) and sum(u["toe_strength"] for u in foot if u["out_of_water"]) >= 0.25 * sum(u["toe_strength"] for u in foot)

    def dying(self, o):
        return self.thirsty(o) and any(u["stages_without_water"] >= 2 for u in self.foot(o))

    def drinks(self, o):
        """(name, hex) of wells within a couple of marches for a thirsty command, nearest first."""
        c = self.position(o)
        if not self.thirsty(o) or self.watered(c):
            return []
        wells = self.geo.wells | (self.geo.railway if self.side == "Commonwealth" else set())
        near = sorted((distance(c, x), x) for x in wells if x != c and distance(c, x) <= 12 and all(distance(x, e) > 1 for e in self.enemy))
        return [(self.geo.where(x), x) for _, x in near[:3]]

    def foe(self, e):
        us = self.enemy[e]
        return f"{', '.join(plain(u['name']) for u in us[:3])}{' and others' if len(us) > 3 else ''}, strength up to {self.foe_toe.get(e, '?')}"

    def enemy_text(self, limit=10):
        front = [self.position(a) for a in self.agents.values() if a.convoy is None and a.rank == "officer" and self.alive(a)]
        ranked = sorted(self.enemy, key=lambda e: min((distance(e, f) for f in front), default=0))[:limit]
        return "\n".join(f"- {self.geo.where(e)}: {self.foe(e)}" for e in ranked) or "- none seen"

    def depots(self):
        """Dumps by name; the many hexes of one bottomless base count once."""
        out = {}
        for c, v in self.dumps.items():
            if v["Fuel"] >= UNLIMITED and any(self.dumps[x]["Fuel"] >= UNLIMITED and distance(x, c) <= 2 for x in out.values()):
                continue
            out[f"dump at {self.geo.where(c)}"] = c
        return out

    def dumps_text(self):
        return "\n".join(f"- {n.removeprefix('dump at ')}: " + ("unlimited base" if self.dumps[c]["Fuel"] >= UNLIMITED else
                         ", ".join(f"{k.lower()} {self.dumps[c][k]}" for k in CARGO)) for n, c in self.depots().items()) or "- none"

    def key_places(self):
        """Every place the scenario or the leader names, and who is there."""
        lines = []
        for n in self.geo.mentioned(self.info["objectives"] + " " + self.directive):
            c = self.geo.places[n]
            ours = [a for a in self.agents.values() if a.rank == "officer" and a.convoy is None and self.alive(a)]
            here = [a for a in ours if self.position(a) == c]
            near = min(ours, key=lambda a: distance(self.position(a), c), default=None)
            who = f"ENEMY ({self.foe(c)})" if c in self.enemy else "OURS, held by " + ", ".join(a.title.removeprefix("Officer, ") for a in here) if here else "empty"
            lines.append(f"- {n}: {who}" + (f"; our nearest is {near.title.removeprefix('Officer, ')}, {distance(self.position(near), c)} hexes away"
                                             if near and not here else ""))
        return "\n".join(lines) or "- none named"

    def header(self):
        s = self.status
        return f"{s['date']}, Game-Turn {s['game_turn']} of {self.opts['turns']}, Operations Stage {s['operations_stage']}, weather {s['weather']}."

    # ---- foresight ---------------------------------------------------------------------------

    def forecast(self, cases):
        return self.bridge.call("forecast", cases=cases) if cases else []

    def march(self, o, dest, pace=0):
        ids = [u["id"] for u in self.alive(o) if u["attached_to"] is None or u["attached_to"] not in self.units]
        return [{"move_to": {"unit": i, "hex": list(dest), "pace": pace}} for i in ids]

    def march_case(self, o, dest, pace=0):
        return {"items": self.march(o, dest, pace), "units": [u["id"] for u in self.alive(o)]}

    def outlook(self, o, dest, r):
        """A march forecast in words, with the hexes still to go (None: it gets no nearer)."""
        if not r.get("units"):
            return "no way there", None
        toe = {}
        for u in r["units"]:
            toe[tuple(u["at"])] = toe.get(tuple(u["at"]), 0) + u["toe"] + 0.1
        end, start = max(toe, key=toe.get), self.position(o)
        whole, left = distance(start, dest), distance(end, dest)
        if left >= whole:
            why = next((x.get("reason") or x.get("error") for x in r["results"] if not x.get("arrived")), "")
            return "blocked: out of fuel" if "Fuel" in str(why) else "blocked, gets no nearer", None
        text = "arrives this stage" if left == 0 or left == 1 and dest in self.enemy else "gets next to it this stage, no room inside" if left == 1 else \
            f"{whole - left} of {whole} hexes this stage"
        touch = [self.geo.where(e) for e in self.enemy if distance(end, e) == 1]
        if left > 1 and not touch:
            text += f", about {math.ceil(whole / (whole - left))} stages in all"
        if touch and dest not in self.enemy:
            text += f", ends next to the enemy at {touch[0]}"
        if self.foot(o) and end != start:
            if not self.watered(end):
                text += ", NO WATER there" + (" and the men are already going without" if self.thirsty(o) else "")
            elif self.thirsty(o):
                text += ", water there"
        drive = [u for u in r["units"] if u["toe"] and self.units[u["id"]]["motorized"] and self.units[u["id"]]["fuel"]]
        if drive and sum(u["toe"] for u in drive if not u["fuel"]) > sum(u["toe"] for u in drive) / 2:
            text += ", fuel tanks EMPTY on arrival"
        key = self.geo.mentioned(self.info["objectives"] + " " + self.directive)
        if gives := [n for n in key if self.geo.places[n] == start != end and self.to_front(start) <= 4]:
            text += f", GIVES UP {gives[0]}"
        if r["cohesion_change"] <= -3:
            text += f", loses {-r['cohesion_change']:.0f} cohesion"
        return text, left

    # ---- asking the staff --------------------------------------------------------------------

    def ask(self, agent, system, user, schema):
        """None if the agent couldn't be reached; the caller then keeps the last orders."""
        self.set_status(agent, "thinking")
        level = self.level(agent)
        if agent.direct:
            said, agent.direct = agent.direct, []
            user += "\n\nTHE SUPREME LEADER SPEAKS TO YOU PERSONALLY. This overrides your other orders:\n" + "\n".join(f'"{t}"' for t in said)
        try:
            out = self.llm.ask(agent.rank, agent.id, system, user, schema, wits.HEAT[level])
            if level == "brilliant" and agent.rank != "officer":  # he checks his own draft against the facts
                out = self.llm.ask(agent.rank, agent.id, system, user + "\n\nYOUR DRAFT\n" + json.dumps(out) + "\n\nCheck the draft against the facts above: does it do what "
                                   "was ordered, do the strengths and distances hold, is anyone idle or sent off without fuel or ammunition? Give the final version.", schema)
        except LLMError as e:
            self.set_status(agent, "failed")
            if not self.stopped:
                self.say("fault", f"No usable answer ({e}). Carrying on with previous orders.", agent.id)
            return None
        self.set_status(agent, "idle")
        return out

    def ask_all(self, jobs):
        """[(agent, system, user, schema)] in parallel; the provider's concurrency limit does the pacing."""
        with ThreadPoolExecutor(max_workers=16) as pool:
            return list(pool.map(lambda j: self.ask(*j), jobs))

    def persona(self, agent, job):
        return (wits.CHARACTER[self.nature(agent)] + f"You are the {agent.title} of the {self.side} forces in the North African desert war, 1940-43. {job} "
                # Small models repeat this rule as if it were news, so it stays out of reports and conversation.
                + ("" if "report to" in job or "in conversation" in job else "Supply decides everything here: units without fuel, water and ammunition cannot fight, and infantry left two stages without water start to die. ") +
                "Be concrete and brief; write plain military English, one or two sentences per text field.")

    def commander_plans(self):
        """No commander, no war: if he can't be reached, stop and tell the leader rather than idle through turns."""
        while not self.commander_plan_once():
            if self.opts.get("headless"):
                raise RuntimeError("the commander's model can't be reached; check the provider in config.json")
            self.pause("Your commander can't be reached. Check Models, then continue to try again.")
            self.checkpoint()

    def commander_plan_once(self):
        a = self.agents["commander"]
        with self.cv:
            words, self.inbox = self.inbox, []
        if words:
            fresh = not self.directive
            self.directive = "\n".join(filter(None, [self.directive, *words]))
        fields = [c.id for c in self.field_captains()]
        captains = [c for c in self.agents.values() if c.id in fields or c.id == "logistics" and self.convoys or c.id == "air" and self.has_air()]
        fronts = "\n".join(f"{c.id} ({c.title}) commands:\n" + "\n".join("  - " + self.describe_group(o, True) for o in self.officers(c.id))
                           for c in self.field_captains())
        user = f"{self.header()}\n\nSCENARIO OBJECTIVES\n{self.info['objectives']}\n\nSUPREME LEADER'S DIRECTIVES (oldest first, the latest wins)\n{self.directive}\n"
        if words and not fresh:
            user += "\nHE HAS JUST INTERJECTED:\n" + "\n".join(f'"{w}"' for w in words) + "\nChange the plan accordingly.\n"
        user += (f"\nKEY PLACES NOW\n{self.key_places()}\n\nYOUR FORCES\n{fronts}\n\nENEMY SEEN (strength on paper; ours above is real)\n{self.enemy_text()}"
                 f"\n\nSUPPLY DUMPS\n{self.dumps_text()}\n{len(self.convoys)} truck convoys available, run by the Logistics Commander.{self.air_text()}\n\nWHAT HAPPENED LATELY\n"
                 + ("\n".join(self.history) or "The campaign is just beginning.") + ("\n\nYOUR COMMANDERS REPORTED\n" + "\n".join(self.heard) if self.heard else "") + "\n\nIssue orders to every commander for this stage.")
        towns = list(dict.fromkeys(self.geo.mentioned(self.info["objectives"] + " " + self.directive) + [n for n, c in self.geo.places.items() if c in self.dumps]
                                   + [min(self.geo.places, key=lambda n: distance(self.geo.places[n], e)) for e in list(self.enemy)[:12] if self.geo.places]))
        order = obj(posture=enum(POSTURES), objective=enum(towns) if towns else TEXT, orders=TEXT)
        out = self.ask(a, self.persona(a, "You turn the supreme leader's wishes into a plan and give each of your commanders a posture, one objective and clear orders "
                                          "naming places and enemies. You never manage single units. First weigh the situation: where are we stronger, what does "
                                          "the leader want first, which troops must refill before they fight. Then give the commander nearest to the main objective "
                                          "the main effort and let the others support him. The Front-line Commander fights; the Rear Area Commander keeps the reserves, "
                                          "garrisons and bases and sends troops forward; the Logistics Commander moves supplies; the Air Commander bombs, scouts and "
                                          "covers. Never contradict the leader."),
                       user, obj(assessment=TEXT, plan=TEXT, orders=obj(**{c.id: order if c.id in fields else TEXT for c in captains}), reply_to_leader=TEXT))
        if out:
            a.orders, a.report = out["plan"], out["reply_to_leader"]
            for c in captains:
                o = out["orders"][c.id]
                c.orders, c.task, c.objective = (o, "", "") if isinstance(o, str) else (f"{o['posture'].capitalize()}: {o['objective']}. {o['orders']}", o["posture"], o["objective"])
                self.publish("agent", self.view(c))
            self.say("plan", out["plan"], a.id, reply=out["reply_to_leader"], orders={c.title: c.orders for c in captains})
        self.publish("agent", self.view(a))
        return bool(out)

    # ---- reports back up the chain -----------------------------------------------------------

    def open_stage(self):
        """Remember how everyone stands, to measure the stage against."""
        self.opening = {o.id: (sum(u["toe_strength"] for u in self.alive(o)), self.position(o)) for o in self.agents.values() if o.units}
        self.felt, self.key_before = {}, self.key_places()
        for a in self.agents.values():
            a.deeds = []

    def facts(self, o):
        """(what truly happened to him this stage, how much it matters)."""
        toe, start = self.opening.get(o.id, (0, None))
        now, end = sum(u["toe_strength"] for u in self.alive(o)), self.position(o)
        hit = sum(n for c, n in self.felt.items() if c in (start, end))
        s, weight = [], 0
        if start and end is None:
            return "The whole command was destroyed.", 100
        if end != start and start:
            s.append(f"Went from {self.geo.where(start)} to {self.geo.where(end)}")
            weight += end in [self.geo.places[n] for n in self.geo.mentioned(self.info["objectives"] + " " + self.directive)]
        elif end:
            s.append(f"Stayed at {self.geo.where(end)}")
        if hit:
            s.append(f"was attacked {'once' if hit == 1 else f'{hit} times'}")
            weight += 2
        if now < toe:
            s.append(f"lost {toe - now} of {toe} strength" + (", mostly men dying of thirst" if self.dying(o) and not hit else ""))
            weight += 1 + toe - now
        if self.thirsty(o):
            s.append("infantry out of water")
            weight += 2
        fights = [d for d in o.deeds if "assault" in d or "Barrage" in d or "fire on" in d]
        weight += 3 * len(fights)
        stuck = [d for d in o.deeds if "could not move" in d]
        return "; ".join(s) + "." + (" He did: " + "; ".join(d[:170] for d in (fights + stuck)[:3]) + "." if fights or stuck else ""), weight + len(stuck)

    def short_of(self, o):
        need = [k.replace("Ammo", "ammunition").lower() for k in self.lacks(o)] + ["water"] * self.thirsty(o)
        return "SHORT OF: " + (", ".join(need) or "nothing")

    def returns(self):
        """The bare count any chief would have on his desk."""
        men = [o for o in self.agents.values() if o.units and self.alive(o)]
        lost = sum(t for t, _ in self.opening.values()) - sum(u["toe_strength"] for o in men for u in self.alive(o))
        name = lambda pool: ", ".join(o.title.removeprefix("Officer, ") for o in pool) or "none"
        return (f"- Strength lost this stage: {max(0, lost)}\n- Short of fuel: {name([o for o in men if 'Fuel' in self.lacks(o)])}\n"
                f"- Short of ammunition: {name([o for o in men if 'Ammo' in self.lacks(o)])}\n- Short of water: {name([o for o in men if self.thirsty(o)])}")

    def debrief(self, turn, stage):
        """Officers with something to tell report to their commander, the four commanders to the chief, and he to you."""
        when = {"turn": turn, "stage": stage}
        jobs, truth = [], {}
        for cap in (self.agents["front"], self.agents["rear"]):
            men = [o for o in self.agents.values() if o.boss == cap.id and o.id in self.opening and (self.opening[o.id][0] or self.alive(o))]
            told = {o.id: self.facts(o) for o in men}
            truth[cap.id] = [(o, told[o.id][0]) for o in men]
            for o in sorted(men, key=lambda o: -told[o.id][1])[:3]:
                if told[o.id][1] >= 2:
                    jobs.append((o, self.persona(o, f"The stage is over and you report to your superior, the {cap.title}."),
                                 f"WHAT HAPPENED TO YOU THIS STAGE\n{told[o.id][0]}\nYou are {self.short_of(o)}.\n\nYOUR ORDERS WERE\n{o.task or 'hold'}, {o.objective or 'present position'}. {o.orders}\n\n"
                                 f"{self.memory(o)}\n\n"
                                 "In one or two sentences: how did it go and what did it cost? Claim no event, loss or shortage that is not listed above.", obj(report=TEXT)))
        said = {}
        for (o, *_), out in zip(jobs, self.ask_all(jobs)):
            if out:
                said[o.id] = o.report = out["report"]
                self.say("debrief", out["report"], o.id, **when)
        verdict = enum(("went well", "mixed", "went badly"))
        jobs = []
        for cap in (self.agents[i] for i in TEAM):
            if cap.id in truth:
                lines = [f"- {o.title.removeprefix('Officer, ')}: " + (f'he reports: "{said[o.id]}"' if o.id in said else fact) + f" {self.short_of(o).capitalize()}." for o, fact in truth[cap.id] if self.alive(o)]
            else:
                lines = [f"- {d}" for o in [cap, *self.officers(cap.id)] for d in o.deeds]
                if cap.id == "air":
                    lines += [f"- {self.air_words(m['result'])}" for m in self.air.get("your_recent_missions", []) if (m["game_turn"], m["stage"]) == (turn, stage)]
            if lines:
                jobs.append((cap, self.persona(cap, "The stage is over and you report to the Commander-in-Chief."),
                             f"YOUR ORDERS WERE\n{cap.orders or 'none'}\n\nWHAT YOUR COMMAND DID\n" + "\n".join(lines[:16])
                             + "\n\nReport in two or three sentences: did you do what was ordered, what were the main events and losses, and who is truly short of something? "
                             "Name the units. Claim nothing that is not listed above.",
                             obj(verdict=verdict, report=TEXT)))
        self.heard = []
        for (cap, *_), out in zip(jobs, self.ask_all(jobs)):
            if out:
                cap.report = out["report"]
                self.heard.append(f"- {cap.title} ({out['verdict']}): {out['report']}")
                self.say("debrief", out["report"], cap.id, verdict=out["verdict"], **when)
        if not self.heard:
            return
        a = self.agents["commander"]
        out = self.ask(a, self.persona(a, "The stage is over and you report to the supreme leader."),
                       f"HIS DIRECTIVES\n{self.directive}\n\nYOUR PLAN WAS\n{a.orders}\n\nYOUR COMMANDERS REPORT\n" + "\n".join(self.heard)
                       + f"\n\nTHE STRENGTH RETURNS\n{self.returns()}"
                       + f"{self.memory(a)}\n\nKEY PLACES BEFORE\n{self.key_before}\n\nKEY PLACES NOW\n{self.key_places()}\n\nTell him in two or three sentences how the stage went and what mattered "
                       "most, then what you propose to do next. Where your commanders contradict the key places or the returns, trust those. Blame no shortage the returns don't show. "
                       "Finish with one question on the decision you most need from him, and two or three short answers he could give, each a clear order of at most twelve words. "
                       "The answers must really differ, for instance in which place comes first or how much to risk.",
                       obj(verdict=verdict, report=TEXT, next=TEXT, question=TEXT, answers={"type": "array", "items": TEXT, "minItems": 2, "maxItems": 3}))
        if out:
            a.report = out["report"]
            self.say("debrief", out["report"], a.id, verdict=out["verdict"], next=out["next"], question=out["question"], answers=out["answers"], **when)
        for x in self.agents.values():
            self.publish("agent", self.view(x))

    def choices(self, cap, o):
        """What this officer could be told to do: label -> (task, hex)."""
        c, out = self.position(o), {"hold here": ("hold", None)}
        talk = " ".join([cap.objective, cap.orders, self.directive, self.info["objectives"]])
        named = sorted(self.geo.mentioned(talk), key=lambda n: (n != cap.objective, n not in cap.orders, n not in self.directive, distance(self.geo.places[n], c)))
        front = self.to_front
        for n in named[:5]:
            x = self.geo.places[n]
            back = front(x) > front(c)
            if x not in self.enemy and x != c and not (back and cap.task in ("attack", "advance")):
                out[f"withdraw to {n}" if back else f"advance to {n}"] = ("withdraw" if back else "advance", x)
        near = [e for _, e in self.near_enemies(c, 3)]
        for e in near + [self.geo.places[n] for n in named[:3] if self.geo.places[n] in self.enemy]:
            out[f"attack the enemy at {self.geo.where(e)}"] = ("attack", e)
        if at := self.refill(o):
            out[f"refill at the {at[0]}"] = ("withdraw", at[1])
        for n, x in self.drinks(o)[:2]:
            out[f"go to the water at {n}"] = ("withdraw", x)
        return out

    def to_front(self, c):
        return min((distance(c, e) for e in self.enemy), default=0)

    def lacks(self, o):
        """Fuel or ammunition that a quarter or more of his strength has run out of."""
        us = [u for u in self.alive(o) if u["toe_strength"]]
        share = lambda k, pool: sum(u["toe_strength"] for u in pool if not u[k.lower()]) / (sum(u["toe_strength"] for u in pool) or 1)
        return [k for k, pool in (("Fuel", [u for u in us if u["motorized"]]), ("Ammo", us)) if share(k, pool) >= 0.25]

    def refill(self, o):
        """(name, hex) of the nearest dump that has what he lacks; None if he lacks nothing or already stands on it."""
        c, need = self.position(o), self.lacks(o)
        has = lambda x: need and all(self.dumps[x][k] > 0 for k in need)
        near = sorted((distance(c, x), n, x) for n, x in self.depots().items() if has(x) and all(distance(x, e) > 1 for e in self.enemy))
        return near[0][1:] if near and near[0][0] else None

    def captain_tasks(self, cap):
        subs = self.officers(cap.id)
        if not subs:
            return
        menus = {o.id: self.choices(cap, o) for o in subs}
        asked = [(o, label, dest) for o in subs for label, (_, dest) in menus[o.id].items() if dest]
        notes = {o.id: ["hold here"] for o in subs}
        for (o, label, dest), r in zip(asked, self.forecast([self.march_case(o, dest) for o, _, dest in asked])):
            text, left = self.outlook(o, dest, r)
            if left is None and not o.direct:
                del menus[o.id][label]  # not on offer if he can't even start
            else:
                notes[o.id].append(f"{label} ({text})" if wits.reads_forecasts(self.level(cap)) else label)
        user = (f"{self.header()}\n\nTHE COMMANDER'S PLAN\n{self.agents['commander'].orders}\n\nYOUR ORDERS\n{cap.orders}\n\nKEY PLACES NOW\n{self.key_places()}"
                f"\n\nENEMY SEEN (strength on paper)\n{self.enemy_text(6)}\n\nYOUR OFFICERS AND WHAT EACH CAN DO\n"
                + "\n".join(f"{o.id}: {self.describe_group(o)}. Lately: {o.log[-1] if o.log else 'nothing yet'}\n   " + "\n   ".join(notes[o.id]) for o in subs)
                + "\n\nGive every officer one of his own options and one sentence of instruction.")
        out = self.ask(cap, self.persona(cap, "You turn the commander's orders into one task for each of your officers. Send several strong units at the same "
                                              "objective and leave quiet sectors thin. A hex holds about one division; the rest settle beside it. Attack only where "
                                              "your gathered strength clearly exceeds the enemy's. Units out of ammunition refill before they fight. "
                                              "Send thirsty infantry to water before they die. Holding everyone back when ordered to attack is disobedience."), user,
                       obj(assessment=TEXT, officers=obj(**{o.id: obj(task=enum(menus[o.id]), instruction=TEXT) for o in subs}), report=TEXT))
        if not out:
            return
        cap.report = out["report"]
        for o in subs:
            t = out["officers"][o.id]
            if self.slips(cap):
                t["task"] = self.dice.choice(list(menus[o.id]))
            task, goal = menus[o.id][t["task"]]
            o.task, o.goal, o.orders = task, goal, t["instruction"]
            o.objective = re.sub(r"^(advance to|withdraw to|attack the|refill at the|go to the water at) ", "", t["task"]) if goal else "present position"
            self.publish("agent", self.view(o))
        self.say("orders", out["report"], cap.id, tasks={o.title: f"{o.task} · {o.objective}. {o.orders}" for o in subs})
        self.publish("agent", self.view(cap))

    # ---- phases ------------------------------------------------------------------------------

    def run(self):
        stage = turn = None
        try:
            self.bridge.call("wait")
            self.refresh()
            while True:
                self.status = self.bridge.call("wait")
                self.tick(self.status["game_turn"], self.status["operations_stage"], self.status["phase"], self.status["acting_side"])
                now = (self.status["game_turn"], self.status["operations_stage"])
                if stage and now != stage and stage[1]:  # stage 0 is only the week's sea-convoy planning
                    self.refresh()
                    self.debrief(*stage)
                    if self.pause_after == "stage" or self.pause_after == "turn" and now[0] != turn:
                        self.pause(f"Game-Turn {stage[0]}, stage {stage[1]} is over. Your orders?")
                self.refresh()
                interjected = self.checkpoint()
                carry_on = stage and stage[1] == 0 and now[0] == turn  # the plan made for stage 0 also covers stage 1
                if (now != stage and not carry_on) or interjected:
                    self.commander_plans()
                    if self.pause_after == "plan":
                        self.pause("Your commander has a plan. Approve it, or say what to change.")
                        while self.checkpoint():
                            self.commander_plans()
                            self.pause("The plan is revised. Approve it, or say what to change.")
                if now != stage and now[1]:
                    self.open_stage()
                stage, turn = now, now[0]
                self.publish("phase", self.status)
                phase = self.status["phase"]
                if phase == "MovementAndCombat":
                    self.movement()
                elif phase == "TruckConvoy":
                    self.transport()
                elif phase == "NavalConvoySchedule":
                    self.shipping_plan()
                if phase != "LandSupportAir":
                    self.upkeep(phase)
                if phase == "LandSupportAir":
                    self.upkeep(phase)
                    self.refresh()
                    self.air_missions()
                elif phase in ("CommonwealthRail", "CommonwealthFleet"):
                    self.duty_desk(phase, "logistics" if phase == "CommonwealthRail" else "rear")
                self.bridge.call("end_phase")
        except GameOver:
            if not self.stopped:
                try:
                    if stage and stage[1]:
                        self.debrief(*stage)
                except (GameOver, Stopped):
                    pass
                for _ in range(100):
                    if self.bridge.result is not None:
                        break
                    time.sleep(0.05)
                self.over = self.bridge.result or {"error": "The game engine stopped unexpectedly. See engine.log in the run folder."}
                self.publish("over", self.over)
        except Stopped:
            pass
        except Exception as e:
            self.over = {"error": f"{type(e).__name__}: {e}"}
            self.publish("over", self.over)
            raise
        finally:
            self.bridge.close()
            self.call_log.close()

    def do(self, items, why=""):
        return self.bridge.call("plan", items=items, rationale=why)["results"] if items else []

    def upkeep(self, phase):
        done = 0
        if kinds := UPKEEP.get(phase):
            for _ in range(3):
                if phase == "LandSupportAir":  # thousands of missions are listed here, so ask only once a round
                    acts = self.bridge.call("legal", filter={"limit": 5000})["actions"]
                    items = [{"command": a["command"]} for k in kinds for a in acts if k in a["command"]]
                else:
                    items = [{"command": a["command"]} for k in kinds for a in self.bridge.call("legal", filter={"kind": k, "limit": 60})["actions"]]
                ok = sum(r.get("ok", False) for r in self.do(items, "routine upkeep"))
                done += ok
                if not ok:
                    break
        if phase == "Organization":
            spots = {u["at"] for u in self.units.values()} & set(self.dumps)
            done += sum(r.get("ok", False) and "outcome" in r for r in self.do([{"resupply_hex": list(c)} for c in spots], "routine resupply"))
        if done:
            self.say("adjutant", f"Routine work done: {done} supply, water and repair jobs.")

    def movement(self):
        todo = None
        while todo is None or todo:
            if todo is None or self.checkpoint():
                if todo is not None:  # the leader spoke mid-phase: re-plan for everyone who hasn't moved
                    self.commander_plans()
                with ThreadPoolExecutor() as pool:
                    list(pool.map(self.captain_tasks, self.field_captains()))
                officers = [o for c in self.field_captains() for o in self.officers(c.id)]
                todo = officers if todo is None else [o for o in todo if o in officers]
                # Order of march: whoever is nearest his goal clears the road for those behind.
                todo.sort(key=lambda o: distance(self.position(o), o.goal) if getattr(o, "goal", None) else -1)
            if todo:
                # One at a time, so each officer's forecast already counts the moves before his.
                o = todo.pop(0)
                if self.position(o):
                    self.carry_out(o, *self.march_decision(o))
        declined = set()
        for _ in range(4):
            self.refresh()
            if self.checkpoint():
                self.commander_plans()
            if not self.battle(declined):
                break

    def options(self, o, menu):
        """The menu as he sees it: the dim ones can't make sense of a forecast."""
        clear = wits.reads_forecasts(self.level(o))
        return (", with your staff's forecast\n" if clear else "\n") + "\n".join(f"{i}: {t if clear else t.split(': ')[0]}" for i, (t, *_) in enumerate(menu))

    def choice(self, o, pick, menu):
        """What he actually does. Returns the menu row and a remark if he bungled it."""
        i = pick["option"] if pick else 0
        if pick and len(menu) > 1 and self.slips(o):
            other = self.dice.choice([j for j in range(len(menu)) if j != i])
            return menu[other], f" (he meant to: {menu[i][0].split(':')[0].lower()})"
        return menu[i], ""

    def march_decision(self, o):
        """(label, plan items, report). The obvious cases don't cost a model call."""
        c, goal = self.position(o), getattr(o, "goal", None)
        want = []  # (label, dest, pace)
        if goal and goal != c:
            want += [(f"March to {o.objective}", goal, 0), (f"Forced march to {o.objective}", goal, FORCED)]
        for n in self.geo.mentioned(" ".join(o.direct)):  # the leader's personal word opens any place he names
            if self.geo.places[n] not in (goal, c):
                want += [(f"March to {n}", self.geo.places[n], 0)]
        if o.task in ("attack", "advance") or o.direct:
            want += [(f"Close with the enemy at {self.geo.where(e)} ({self.foe(e)})", e, 0) for d, e in self.near_enemies(c, 2) if e != goal and d > 1]
        want += [(f"Go to the water at {n}", x, 0) for n, x in self.drinks(o) if x != goal]
        if (at := self.refill(o)) and at[1] != goal and (o.task != "hold" or o.direct):
            want += [(f"Fall back to refill at the {at[0]}", at[1], 0)]
        elif o.task == "withdraw" or o.direct:
            want += [(f"Fall back on the {n}", x, 0) for _, n, x in sorted((distance(c, x), n, x) for n, x in self.depots().items() if x not in (c, goal))[:1]]
        menu, gets = [("Hold position here", [])], {}
        for (label, dest, pace), r in zip(want, self.forecast([self.march_case(o, d, p) for _, d, p in want])):
            text, left = self.outlook(o, dest, r)
            if left is None or pace and left >= gets.get(dest, 99):  # no use forcing the pace to get no farther
                continue
            gets.setdefault(dest, left)
            menu.append((f"{label}: {text}", self.march(o, dest, pace)))
        if len(menu) == 1 or o.task == "hold" and not goal and not o.direct and not self.thirsty(o):
            here = f"Holding at {self.geo.where(c)}" + (" as ordered." if o.task == "hold" else "; there is no way forward this stage." if goal and goal != c else ".")
            return "Hold position here", [], here
        user = (f"{self.header()}\n\nYOUR COMMAND\n{self.describe_group(o)}\n\nENEMY NEAR YOU\n"
                + "\n".join(f"- {self.geo.where(e)}, {d} hexes: {self.foe(e)}" for d, e in self.near_enemies(c, 3))
                + f"\n\nYOUR ORDERS\nTask: {o.task or 'hold'}, objective {o.objective or 'present position'}. {o.orders or 'No new orders.'}\n\n"
                "RECENTLY\n" + ("\n".join(o.log) or "nothing yet") + "\n\nOPTIONS" + self.options(o, menu))
        pick = self.ask(o, self.persona(o, "You carry out your commander's orders by choosing one option for this march. Attacks are decided separately once you are "
                                           "next to the enemy. Follow the orders unless the forecast shows they would ruin your unit: stopping next to a stronger "
                                           "enemy, running dry in the open, or leaving thirsty infantry without water. A forced march wears the unit out; use it only when a place must be reached now."),
                        user, obj(option={"type": "integer", "enum": list(range(len(menu)))}, report=TEXT))
        (label, items), oops = self.choice(o, pick, menu)
        return label.split(":")[0] + oops, items, pick["report"] if pick else ""

    def carry_out(self, o, text, items, report):
        o.report = report or o.report
        results = self.do(items, o.report)
        action, note = text, "holding"
        if results:
            before = self.position(o)
            self.refresh()
            now = self.position(o)
            note = f"now at {self.geo.where(now)}" if now and now != before else \
                "could not move: " + str(next((r.get("reason") or r.get("error") for r in results if not r.get("arrived")), "blocked"))[:160]
            self.history.append(f"{o.title.removeprefix('Officer, ')}: {action}, {note}")
        o.log.append(f"{action}: {note}")
        o.deeds.append(f"{action}: {note}")
        self.say("report", o.report or text, o.id, action=f"{action}: {note}")
        self.publish("agent", self.view(o))

    def attacks(self):
        """Every attack open to us, as officer id -> [(label, plan items, attackers, target)]."""
        owner = {u: a for a in self.agents.values() if a.convoy is None for u in a.units}
        by_hex = {}
        for k in COMBAT:
            for act in self.bridge.call("legal", filter={"kind": k, "limit": 60})["actions"]:
                body = act["command"][k]
                t = body.get("target") or body.get("target_hex")
                by_hex.setdefault((t["col"], t["row"]), {}).setdefault(k, []).append(body)
        out = {}
        for hexc, kinds in by_hex.items():
            place = self.geo.where(hexc)
            found = []
            for body in kinds.get("CloseAssault", []):
                found.append((f"Close assault on {place}", [{"command": {"CloseAssault": body}}], body["attackers"]))
            for body in kinds.get("AntiArmor", []):
                found.append((f"Anti-tank fire on {place}", [{"command": {"AntiArmor": body}}], body["attackers"]))
            for body in kinds.get("Barrage", []):
                fire = {"command": {"Barrage": body}}
                found.append((f"Barrage of the {body['target_class'].lower()} at {place}", [fire], body["attackers"]))
                # Guns fire, the rest storm: only possible if the two jobs go to different units.
                guns = [u for u in body["attackers"] if "Artillery" in str(self.units.get(u, {}).get("type"))]
                for storm in kinds.get("CloseAssault", []):
                    rest = [u for u in storm["attackers"] if u not in guns]
                    if guns and rest:
                        found.append((f"Barrage of the {body['target_class'].lower()} by the guns, then close assault by the rest on {place}",
                                      [{"command": {"Barrage": body | {"attackers": guns}}}, {"command": {"CloseAssault": storm | {"attackers": rest}}}], [*guns, *rest]))
            for label, items, men in found:
                mine = [owner[u].id for u in men if u in owner]
                if mine:
                    out.setdefault(max(sorted(set(mine)), key=mine.count), []).append((label, items, men, hexc))
        return out

    def battle(self, declined):
        """One round of combat decisions; False when nobody fought. `declined` officers aren't asked again this phase."""
        asks = {i: acts for i, acts in self.attacks().items() if i not in declined}
        if not asks:
            return False
        must = {u["unit"] for u in self.zoc.get("units", []) if isinstance(u, dict)}
        jobs, menus = [], {}
        for oid, acts in asks.items():
            o, menu = self.agents[oid], []
            for (label, items, men, hexc), r in zip(acts, self.forecast([{"items": i, "units": m, "target": list(h), "samples": DICE} for _, i, m, h in acts])):
                if "error" in r or not all(x.get("ok") for x in r["results"]):
                    continue
                own, foe, driven = r["own_lost"], r["foe_lost"], r["driven_off"]
                if foe < 0.2 and not driven and not must & set(men):
                    continue  # it would only waste ammunition
                worth = foe + driven * 2 - own
                verdict = "FAVOURABLE" if worth > 0.5 and foe + driven * 2 >= 1.5 * own else "COSTLY" if own > foe + driven * 2 else "even"
                menu.append((worth, f"{label}: {verdict}. We send {r['own_toe']} against up to {r['foe_toe']}; expect to lose {own:.1f}, he loses {foe:.1f}, "
                                    f"{driven:.0%} chance he gives up the hex", items))
            menu = [("Do not attack", [])] + [m[1:] for m in sorted(menu, key=lambda m: -m[0])[:6]]
            if len(menu) == 1:
                declined.add(oid)
                continue
            menus[oid] = menu
            warn = "\nWARNING: you are pinned against the enemy. If nobody attacks or barrages him you will be thrown back three hexes in disorder." if must & o.units else ""
            user = (f"{self.header()}\n\nYOUR COMMAND\n{self.describe_group(o)}{warn}\n\nYOUR ORDERS\nTask: {o.task or 'hold'}, objective {o.objective or 'present position'}. {o.orders}"
                    "\n\nTODAY\n" + ("\n".join(o.log) or "nothing yet") + "\n\nOPTIONS" + self.options(o, menu))
            jobs.append((o, self.persona(o, "You are next to the enemy and choose one attack, or none. Barrage and anti-tank fire soften him; close "
                                            "assault takes ground and costs men. Take favourable attacks when ordered to attack or advance. Accept a costly one only if "
                                            "your orders demand that very place at any price. When told to hold, fire only if it is favourable or you are pinned."), user,
                         obj(option={"type": "integer", "enum": list(range(len(menu)))}, report=TEXT)))
        fought = False
        for (o, *_), pick in zip(jobs, self.ask_all(jobs)):
            self.checkpoint()
            (text, items), oops = self.choice(o, pick, menus[o.id])
            if pick:
                o.report = pick["report"]
            self.fighting, target = o.id, next((h for t, i, _, h in asks[o.id] if i is items), None)
            strength = lambda: sum(u["toe_strength"] for u in self.alive(o))
            had = strength()
            res = self.do(items, o.report)
            self.fighting = None
            ok = bool(res) and all(r.get("ok") for r in res)
            came = ""
            if ok and target:
                self.striking = o.id  # his losses belong to this headline
                self.refresh()
                self.striking = None
                lost, shelled = had - strength(), "assault" not in text
                came = ("the enemy is gone from there" if target not in self.enemy else "the enemy holds on") + (f", {lost} strength lost" if lost > 0 else "")
                self.headline(f"{o.title.removeprefix('Officer, ')} {'shelled' if shelled else 'attacked'} {self.geo.where(target)}: {came}",
                              "good" if target not in self.enemy else "bad" if lost > 0 else "plain", target, o.id)
            fought |= ok
            if not ok:
                declined.add(o.id)
            act = text.split(":")[0] + oops
            note = "" if not items else f" ({came or 'carried out'})" if ok else " (refused: " + str(res[0].get("why") or res[0].get("error"))[:140] + ")"
            o.log.append(act + note)
            if items:
                o.deeds.append(act + note)
                self.history.append(f"{o.title.removeprefix('Officer, ')}: {act}{note}")
            self.say("report", o.report or text, o.id, action=text + oops + note)
            self.publish("agent", self.view(o))
        return fought

    def transport(self):
        qm, subs = self.agents["logistics"], self.officers("logistics")
        if not subs:
            return
        dests, troops = self.depots(), [o for c in self.field_captains() for o in self.officers(c.id)]
        for o in troops:
            dests.setdefault(o.title.removeprefix("Officer, "), self.position(o))
        cargo = lambda o: ", ".join(f"{k} {v}" for k, v in self.convoys[o.convoy]["cargo"].items() if v) or "empty"
        here = lambda o: self.convoys[o.convoy]["at"]
        # How far each convoy gets in a stage, from one long trial drive.
        far = {o.id: max(dests.values(), key=lambda x: distance(here(o), x)) for o in subs}
        pace = {}
        for o, r in zip(subs, self.forecast([{"items": self.trip(o, None, far[o.id]), "convoy": o.convoy} for o in subs])):
            pace[o.id] = distance(here(o), tuple(r["convoy"]["at"])) if r.get("convoy") else 0
        eta = lambda o, x: "here" if x == here(o) else "stuck" if not pace[o.id] else f"{math.ceil(distance(here(o), x) / pace[o.id])} st."
        needy = lambda o: "out of" in self.describe_group(o, True)
        # Only troops that lack something, and dumps, are worth a trip.
        dests = {n: x for n, x in dests.items() if n.startswith("dump at ") or any(needy(t) and t.title == f"Officer, {n}" for t in troops)}
        # Nobody is sent to where he already stands, unless he has something to unload there.
        # Dumps nearer the front only: supplies never travel backwards.
        loaded = lambda o: any(v for k, v in self.convoys[o.convoy]["cargo"].items() if k != "water")
        goals = lambda o: [n for n, x in dests.items() if (x != here(o) or loaded(o)) and (not n.startswith("dump at ") or x == here(o)
                           or self.to_front(x) < self.to_front(here(o)))] or list(dests)
        lines = [f"- {o.id}: at {self.geo.where(here(o))}, carrying {cargo(o)}; dump here: "
                 + (", ".join(k for k in CARGO if self.dumps.get(here(o), {}).get(k)) or "none") + "\n    Operations Stages to: "
                 + ", ".join(f"{n} {eta(o, dests[n])}" for n in goals(o)) for o in subs]
        needs = [self.describe_group(o) for o in troops if needy(o)] + ["everyone else has what he needs"]
        schema = obj(convoys=obj(**{o.id: obj(destination=enum(goals(o)), cargo=enum(CARGO), instruction=TEXT) for o in subs}), report=TEXT)
        out = self.ask(qm, self.persona(qm, "You decide what each truck convoy carries and where it goes. Send supplies to the units that are fighting, "
                                            "before they run dry. Match the cargo to the shortage: fuel for those out of fuel, ammunition for those out of ammunition. Load only what "
                                            "the dump here has. Spread the convoys over different needs, and prefer trips that end within one or two stages."),
                       f"{self.header()}\n\nYOUR ORDERS\n{qm.orders}\n\nCONVOYS\n" + "\n".join(lines) + f"\n\nDUMPS\n{self.dumps_text()}\n\nTROOPS\n"
                       + "\n".join(f"- {n}" for n in needs) + "\n\nGive every convoy a destination, a cargo and one sentence of instruction.", schema)
        if out:
            qm.report = out["report"]
            for o in subs:
                t = out["convoys"][o.id]
                o.task, o.objective, o.orders, o.goal = t["cargo"], t["destination"], t["instruction"], dests[t["destination"]]
            self.say("orders", out["report"], qm.id, tasks={o.title: f"{o.task} → {o.objective}. {o.orders}" for o in subs})
        jobs, trips = [], {}
        for o in subs:
            c, conv, goal = here(o), self.convoys[o.convoy], getattr(o, "goal", None)
            stock = self.dumps.get(c, {})
            menu = [("Wait here", None, None)]
            if goal:
                far = distance(c, goal)
                trip = f"drive {far} hexes to {o.objective} and unload" if far else "unload here"
                if any(v for k, v in conv["cargo"].items() if k != "water") or far == 0:
                    menu.append((f"Keep the present load ({cargo(o)}), {trip}", None, goal))
                if far:
                    menu += [(f"Load {k.lower()} here ({'unlimited' if stock[k] >= UNLIMITED else stock[k]} in the dump), {trip}", k, goal) for k in CARGO if stock.get(k)]
            source = sorted((distance(c, x), x) for x, v in self.dumps.items() if x != c and v.get(o.task if o.task in CARGO else "Fuel"))[:1]
            for d, x in source:
                menu.append((f"Drive {d} hexes to the dump at {self.geo.where(x)} to load there next stage", None, x))
            for i, r in zip(range(1, len(menu)), self.forecast([{"items": self.trip(o, k, x), "convoy": o.convoy} for _, k, x in menu[1:]])):
                text, load, dest = menu[i]
                end = tuple(r["convoy"]["at"]) if r.get("convoy") else c
                whole = distance(c, dest)
                gone = whole - distance(end, dest)
                menu[i] = (text + (": arrives this stage" if end == dest else f": {gone} of {whole} hexes this stage"), load, dest) if gone > 0 or not whole else None
            menu = [m for m in menu if m]
            trips[o.id] = menu
            jobs.append((o, self.persona(o, "You run one truck convoy and choose one trip."),
                         f"{self.header()}\n\nYOUR CONVOY\nAt {self.geo.where(c)}, carrying {cargo(o)}.\n\nYOUR ORDERS\nBring {o.task or 'supplies'} to "
                         f"{o.objective or 'the front'}. {o.orders}\n\nRECENTLY\n" + ("\n".join(o.log) or "nothing yet") + "\n\nOPTIONS" + self.options(o, menu),
                         obj(option={"type": "integer", "enum": list(range(len(menu)))}, report=TEXT)))
        for (o, *_), pick in zip(jobs, self.ask_all(jobs)):
            self.checkpoint()
            (text, load, dest), oops = self.choice(o, pick, trips[o.id])
            self.drive(o, text.split(":")[0] + oops, load, dest, pick["report"] if pick else o.report)

    def trip(self, o, load, dest):
        """Plan items: fill the tanks, swap the load, drive."""
        n, conv = o.convoy, self.convoys[o.convoy]
        keep = 3 * conv.get("water_per_stage_moving", 0)  # the drivers' own water
        cmd = lambda k, **kw: {"command": {k: {"convoy": n, **kw}}}
        items, cargo = [cmd("RefuelConvoy")], conv["cargo"]
        if load:
            spare = cargo["water"] - keep
            if load != "Water" and spare > 0:
                items.append(cmd("UnloadConvoy", commodity="Water", amount=spare))
            items.append(cmd("LoadConvoy", commodity=load, amount=99999))
        if dest and dest != conv["at"]:
            items.append({"move_convoy_to": {"convoy": n, "hex": list(dest)}})
        return items

    def drive(self, o, text, load, dest, report):
        n, conv = o.convoy, self.convoys[o.convoy]
        keep = 3 * conv.get("water_per_stage_moving", 0)
        cmd = lambda k, **kw: {"command": {k: {"convoy": n, **kw}}}
        items = self.trip(o, load, dest)
        res = self.do(items, report) if dest else []
        self.refresh()
        now, note = self.convoys.get(n), "waiting"
        if dest and now:
            note = f"now at {self.geo.where(now['at'])}"
            if now["at"] == dest and "unload" in text:
                drop = [cmd("UnloadConvoy", commodity=k, amount=v - (keep if k == "Water" else 0))
                        for k in CARGO if (v := now["cargo"][k.lower()]) > (keep if k == "Water" else 0)]
                if drop and self.do([cmd("RefuelConvoy"), *drop], report):  # his own tanks first, or the trucks are stranded
                    goods = " and ".join({"Ammo": "ammunition"}.get(k := d["command"]["UnloadConvoy"]["commodity"], k.lower()) for d in drop)
                    note = "arrived and unloaded " + goods
                    self.headline(f"Convoy {n + 1} delivered {goods} at {self.geo.where(dest)}", "good", dest, o.id)
                self.refresh()
            elif now["at"] == conv["at"] and dest != conv["at"]:
                why = next((r.get("reason") or r.get("error") for r in reversed(res) if not r.get("ok")), "no progress")
                note = f"could not move: {str(why)[:160]}"
        o.report = report
        o.log.append(f"{text}: {note}")
        o.deeds.append(f"{o.title}: {text}: {note}")
        self.say("report", report or text, o.id, action=f"{text}: {note}")
        self.publish("agent", self.view(o))

    def shipping_plan(self):
        """Axis sea convoys for next turn: the Logistics Commander picks a port and a mix."""
        ports = {p["port"]: p["can_land_tons_this_turn"] for p in self.shipping.get("ports", [])}
        lanes = {}
        for ln in self.shipping.get("lanes", []):
            if ports.get(ln["to"], 1) > 0:
                lanes.setdefault(ln["to"], ln["lane"])
        if not lanes:
            return
        qm = self.agents["logistics"]
        haul = lambda p: f"{self.to_front(self.geo.places[p])} hexes behind the front" if p in self.geo.places else "off the map, weeks of driving from the front"
        out = self.ask(qm, self.persona(qm, "You schedule the sea convoy that lands next week. Cargo is worth something only when it lands close enough "
                                            "to the front for your few trucks to fetch it: a small load at a near port beats a big one far away."),
                       f"{self.header()}\n\nYOUR ORDERS\n{qm.orders}\n\nPORTS (tons they can land)\n"
                       + "\n".join(f"- {p}: {ports.get(p, 'unknown')}, {haul(p)}" for p in sorted(lanes, key=lambda p: self.to_front(self.geo.places[p]) if p in self.geo.places else 999)) + f"\n\nDUMPS\n{self.dumps_text()}\n\nChoose the port and the share of each cargo in percent.",
                       obj(port=enum(lanes), fuel_percent={"type": "integer"}, ammo_percent={"type": "integer"}, stores_percent={"type": "integer"}, report=TEXT))
        if not out:
            return
        shares = [max(0, out[f"{k}_percent"]) for k in ("fuel", "ammo", "stores")]
        total = sum(shares) or 1
        # The allowance is rolled inside the engine, so offer a full load and come down until it is accepted.
        tons = min(ports.get(out["port"]) or 4000, 16000)
        while tons >= 100:
            f, a, s = (int(tons * x / total) for x in shares)
            res = self.do([{"command": {"PlanConvoy": {"lane": lanes[out["port"]], "destination": out["port"], "arrival_gt": self.status["game_turn"] + 1,
                                                       "fuel_tons": f, "ammo_tons": a, "stores_tons": s, "replacement_tons": 0}}}], out["report"])
            if res and res[0].get("ok"):
                self.say("report", out["report"], qm.id, action=f"Sea convoy to {out['port']}: {f} t fuel, {a} t ammunition, {s} t stores")
                return
            tons = tons * 3 // 4
        self.say("report", out["report"], qm.id, action=f"No sea convoy to {out['port']} was possible: {str(res[0].get('why') or res[0].get('error'))[:140]}")

    def has_air(self):
        return bool(self.air.get("squadrons") or self.air.get("unassigned_planes", {}).get("total"))

    def air_text(self):
        if not self.has_air():
            return ""
        sq = self.air.get("squadrons", [])
        return f"\nAir force: {sum(s['planes'] for s in sq)} planes in {len(sq)} squadrons, {sum(s['armed'] for s in sq)} armed and ready." if sq else \
            "\nAir force: its planes are still being assigned to airfields."

    def air_words(self, raw):
        """An engine mission result in plain words."""
        what, _, out = raw.partition(" → ")
        num = {k: int(v) for k, v in re.findall(r"(\w+): (\d+)", out)}
        what = re.sub(r"\((\d+), (\d+)\)", lambda m: self.geo.where((int(m[1]), int(m[2]))), what)
        if "BombingMission" in out:
            hit = "no effect" if not num["result"] else f"{num['result']}% of the dump burnt" if "SupplyDump" in what else f"{num['result']} trucks destroyed" if "TruckConvoy" in what else \
                "the troops there pinned" if "Personnel" in what else "damage done"
            return f"{what}: {num['flown']} flew, {num['destroyed']} shot down, {hit}"
        if "CapDesignated" in out:
            return f"{what}: {num['fighters']} fighters kept up the patrol, no losses reported"
        if "ReconRevealed" in out:
            return f"{what}: found {len(re.findall('UnitId', out))} enemy units and their strength"
        if "Strafed" in out:
            return f"{what}: " + ("hit the enemy" if num["result"] else "no effect")
        return f"{what}: not flown" if "not flown" in out else what

    def air_missions(self):
        """The Air Commander picks targets; which squadron flies which is worked out here."""
        cap = self.agents["air"]
        flights = {}  # (kind, mission, target hex) -> {squadron: command}, the biggest formation of each
        for a in self.bridge.call("legal", filter={"limit": 5000})["actions"]:
            (kind, b), = a["command"].items() if isinstance(a["command"], dict) else [(None, {})]
            hexc = b.get("target") or b.get("center")
            if kind not in ("FlyBombingMissionAt", "Strafe", "ReconHex", "DesignateCap") or not hexc or b.get("night") or b.get("abort_planes") or b.get("escort"):
                continue
            slot = flights.setdefault((kind, b.get("mission") or b.get("strafe_target"), (hexc["col"], hexc["row"])), {})
            if b["planes"] > slot.get(b["squadron"], (0,))[0]:
                slot[b["squadron"]] = (b["planes"], a["command"])
        if not flights:
            return
        troops = [self.position(o) for c in self.field_captains() for o in self.officers(c.id)]
        near = lambda x: min((distance(x, t) for t in troops), default=99)
        menu = []  # (text, flights that can do it)
        for e in sorted(self.enemy, key=near)[:6]:
            for name, (use, (kind, mission)) in SORTIES.items():
                if can := flights.get((kind, mission, e)):
                    menu.append((f"{name} at {self.geo.where(e)} ({self.foe(e)}; {near(e)} hexes from our troops)", use, can))
        ours = sorted((k[2] for k in flights if k[0] == "DesignateCap"), key=lambda x: min((distance(x, e) for e in self.enemy), default=0))
        for x in ours[:3]:
            menu.append((f"fighter patrol over {self.geo.where(x)}", "stops enemy bombers there", flights["DesignateCap", None, x]))
        if not menu:
            return
        ready = {s for _, _, can in menu for s in can}
        most = min(6, len(ready))
        texts = [f"{t}: {use}" for t, use, _ in menu]
        out = self.ask(cap, self.persona(cap, "You send out the squadrons. Each squadron flies once a stage. Support whatever the army is about to do: bomb the troops it will "
                                              "attack, scout where strength is unknown, keep a patrol over your own men. Naming a target twice sends two squadrons."),
                       f"{self.header()}\n\nTHE COMMANDER'S PLAN\n{self.agents['commander'].orders}\n\nYOUR ORDERS\n{cap.orders or 'Support the army.'}\n{self.air_text()}"
                       f"\nYou have {len(ready)} squadrons that can fly these.\n\nMISSIONS\n" + "\n".join(f"{i}: {t}" for i, t in enumerate(texts)) + f"\n\nChoose up to {most}.",
                       obj(missions={"type": "array", "items": {"type": "integer", "enum": list(range(len(menu)))}, "maxItems": most}, report=TEXT))
        if not out:
            return
        cap.report, used, flown = out["report"], set(), []
        for i in out["missions"][:most]:
            if self.slips(cap):
                i = self.dice.randrange(len(menu))
            free = {s: f for s, f in menu[i][2].items() if s not in used}
            if free:
                s = max(free, key=lambda s: free[s][0])
                used.add(s)
                flown.append((menu[i][0].split(" (")[0], free[s]))
        res = self.do([{"command": c} for _, (_, c) in flown], out["report"])
        done = [f"{planes} planes: {t}" for (t, (planes, _)), r in zip(flown, res) if r.get("ok")]
        cap.deeds += done
        if done:
            self.headline(f"The air force flew {len(done)} mission{'s' if len(done) > 1 else ''}: " + "; ".join(t.split(": ", 1)[1] for t in done), "plain", None, cap.id)
        self.say("orders", out["report"], cap.id, action=("Missions flown: " + "; ".join(done)) if done else "No missions flown")
        self.publish("agent", self.view(cap))

    def duty_desk(self, phase, who):
        """Rail and fleet: whoever answers for them picks from the legal list."""
        acts = self.bridge.call("legal", filter={"limit": 200})["actions"]
        if not acts:
            return
        by_text = {}
        front = lambda h: min((distance((h["col"], h["row"]), e) for e in self.enemy), default=0)
        for a in acts:
            rail = a["command"].get("RailMoveSupply") if isinstance(a["command"], dict) else None
            if rail:  # supplies go up the line, never back, and each load only to the farthest railhead
                gain = front(rail["from"]) - front(rail["to"])
                if gain < 5 or any(b["command"].get("RailMoveSupply", {}).get("cargo") == rail["cargo"] and front(b["command"]["RailMoveSupply"]["to"]) <= front(rail["to"])
                                   for b in by_text.values() if "RailMoveSupply" in b["command"]):
                    continue
            text = re.sub(r"\((\d+),\s*(\d+)\)", lambda m: self.geo.where((int(m[1]), int(m[2]))), a["text"])
            by_text.setdefault(text.replace("Moved", "Move", 1), a)
        if not by_text:
            return
        texts = list(by_text)[:: max(1, len(by_text) // 24)][:24]
        qm = self.agents[who]
        out = self.ask(qm, self.persona(qm, f"You also handle the {phase} phase and choose up to three useful actions, or none."),
                       f"{self.header()}\n\nYOUR ORDERS\n{qm.orders}\n\nOPTIONS\n" + "\n".join(f"{i}: {t}" for i, t in enumerate(texts)),
                       obj(options={"type": "array", "items": {"type": "integer", "enum": list(range(len(texts)))}, "maxItems": 3}, report=TEXT))
        if out and out["options"]:
            chosen = [texts[i] for i in dict.fromkeys(out["options"])]
            res = self.do([{"command": by_text[t]["command"]} for t in chosen], out["report"])
            qm.deeds += chosen
            self.say("report", out["report"], qm.id, action=f"{sum(r.get('ok', False) for r in res)} of {len(chosen)} done: " + " ".join(chosen))
