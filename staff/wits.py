"""How bright the staff are, and what shouting at them does.

Calibre changes three things: the character an agent plays, whether he can read his staff's forecasts,
and how often he plain misunderstands. He still only chooses from legal options, so even the worst
officer loses battles rather than breaking the game.
"""
import random

LEVELS = ("hopeless", "muddled", "capable", "brilliant")  # worst first; shouting moves a man one to the right
RANKS = ("commander", "captain", "officer")
MODES = (*LEVELS, "mixed")

CHARACTER = {
    "hopeless": "Play this character to the hilt: you are a gloriously incompetent officer who owes his post to a cousin at court. Pompous, easily "
                "panicked, preoccupied with lunch, your moustache and your lost luggage, and never once at fault. You misread maps and are proud of it. "
                "Your text fields are bluster and absurd excuses in one or two sentences. ",
    "muddled": "Play this character: you are a well-meaning but muddle-headed officer. You mix up place names, lose papers, are cheerfully optimistic for "
               "no reason, and answer slightly the wrong question. Your text fields ramble amiably in one or two sentences. ",
    "capable": "",
    "brilliant": "You are the finest mind in the theatre: dry, exact and a little insufferable about it. Think two stages ahead and exploit every weakness. ",
}
SLIP = {"hopeless": 0.3, "muddled": 0.12, "capable": 0, "brilliant": 0}  # chance that he does something other than he decided
HEAT = {"hopeless": 0.6, "muddled": 0.3, "capable": 0, "brilliant": 0}  # added to the rank's temperature


def by_rank(value):
    """One calibre for everybody, or {"commander": ..., "captain": ..., "officer": ...}."""
    modes = value if isinstance(value, dict) else dict.fromkeys(RANKS, value)
    if set(modes) != set(RANKS) or not all(m in MODES for m in modes.values()):
        raise ValueError("Unknown staff calibre.")
    return dict(modes)


def calibre(mode, seed, agent_id):
    return random.Random(f"{seed}/{agent_id}").choice(LEVELS) if mode == "mixed" else mode


def sharper(level):
    return LEVELS[min(LEVELS.index(level) + 1, len(LEVELS) - 1)]


def reads_forecasts(level):
    return level in ("capable", "brilliant")


def shouting(text):
    letters = [c for c in text if c.isalpha()]
    return "!" in text or len(letters) >= 4 and sum(c.isupper() for c in letters) > 0.6 * len(letters)
