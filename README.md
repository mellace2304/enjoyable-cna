# Enjoyable CNA

Lead a desert campaign by telling your commander what you want. Language models staff the headquarters and do the
rest: a commander-in-chief, four senior commanders, and an officer for every division and truck convoy.

The rules engine is adapted from [cna-sim](https://github.com/MasonWatts/cna-sim) by Mason Watts (MIT), an open-source
simulation of the 1979 board game *The Campaign for North Africa*. This is an unofficial fan project. See
[Licence and credits](#licence-and-credits).

## Start

```bash
./setup.sh --model
```
```bash
./run-local-model.sh
```
```bash
python3 -m staff
```

Then open http://127.0.0.1:8787. You need Python 3.11+, a C compiler and, for the bundled model, a Vulkan-capable GPU
with about 4 GB free. Leave out `--model` if you only use remote APIs.

To play from your other devices with `tailscale serve`, name the address you open there, port included:

```bash
python3 -m staff --allow-host my-computer.example.ts.net:3000
```

There is no login: anyone who can reach that address can play and spend your API credits. Keep it inside your tailnet (not Funnel).

## Who does what

The top five are the team the board game asks each side to field.

| Rank | Decides | How often |
|---|---|---|
| You | The goal and how to pursue it | Whenever you like |
| Commander-in-Chief | The plan, and orders to his four commanders | Each Operations Stage, and whenever you interject |
| Front-line Commander | A task and an objective for each officer near the enemy | Each movement phase |
| Rear Area Commander | The same for reserves and garrisons; the fleet | Each movement phase |
| Logistics Commander | Cargo and destination for each convoy, sea convoys, rail | Each stage |
| Air Commander | Which targets the squadrons bomb, strafe, scout or patrol | Each stage |
| Unit officers | Where to march, whether and how to attack | Each movement phase, plus up to 4 rounds of combat |
| Transport officers | Which trip to make | Each stage |
| Adjutant (plain code, no model) | Refuelling, water, repairs, readying aircraft | Automatically |

We found the five titles but not the rulebook's description of each job, so the split of duties is ours. An officer in the rear who meets the
enemy moves to the Front-line Commander.

**Reports come back up.** When a stage ends, officers with something to tell report to their commander, the four commanders report to the
Commander-in-Chief, and the chief reports to you, usually with a question and a few answers you can give with one tap. Each is told what truly
happened to their own command and hears the rest from those below, so a hopeless staff will still mislead you. The headlines don't lie; compare.

**Talking to them.** Reports arrive as messages in the conversation, and you can reply to any of them: ask why, praise, or scold. Whoever you talk to
judges whether you gave an order or were just talking, and the label under your message says which. Click it if they got it wrong.
They remember the last few things you said to each other.

**At a glance.** The top bar shows your strength, the share of it that has fuel, ammunition and water, aircraft ready, and who holds the places that
matter; click a supply figure to see who has none. **Headlines** lists each stage's gains, losses and their causes.
"Notify me" plays a soft chime when the war stops for you or your commander has a question, with a desktop notice if the page is in the background
(browsers allow those only on localhost or HTTPS).

**On the page.** The strip under the top bar shows where the game is in its turn: hover over or tap an icon for its name; blue steps are yours, red the
enemy's. Click a person to see their units and airfields ringed on the map and to talk to them. The small arrows fold away the people under someone.

Models never write raw engine commands. Each rank picks from places and actions the harness lists, so a small model
can't issue an order that makes no sense, and the engine still checks every move. Your side only sees what fog of war allows.

**Interjecting.** Write at any time. An order to the commander takes effect at the next safe point: the staff re-plans, and
everyone who hasn't moved yet gets new orders. You can also address one commander or officer directly; that overrides their orders
once, the next time they decide. "Stop for me" sets when the game waits for you.

**Foresight.** Before a commander or officer chooses, the engine plays each option out on a private copy of the game and the forecast is
printed beside it: how far a march gets, whether the tanks run dry, what an assault is likely to cost (averaged over 40 fights with fresh
dice). The enemy is always assumed to be at full strength, because his real strength is hidden from you. Marches stop at
what a unit can cover without falling into disorder, unless the officer chooses a forced march.

## How bright are they?

Set the calibre of each rank when you start a game. During play, click anyone in the chain of command to change that person or
everyone of their rank.

| Calibre | What it changes |
|---|---|
| Brilliant | Reads forecasts. The Commander-in-Chief and his four commanders check their own draft before it goes out (slower) |
| Capable | Reads forecasts. The default |
| Muddled | Can't make sense of forecasts, rambles, and about 1 decision in 8 comes out as something else |
| Hopeless | No forecasts, pompous excuses, and about 3 decisions in 10 come out as something else |
| A mixed bag | Each person is one of the four, fixed by the dice seed |

Speak to people directly and they answer back in character. Shout (capitals or an exclamation mark) and they decide one calibre sharper
until the stage ends; shouting again doesn't add to it. Even the hopeless can only choose legal actions, so they can lose you a
battle but can't break the game.

## Use your own compute

Open **Models**. Any OpenAI-compatible server works (Ollama, vLLM, LM Studio, NVIDIA, OpenRouter, Groq and so on), and each
rank can use its own provider and model, with an optional fallback. A sensible split is a strong remote model for the
commander and a small local one for the officers.

- NVIDIA is already listed. Get a key at build.nvidia.com, then paste it in or set `NVIDIA_API_KEY`.
- Keys are stored in `secrets.json`, readable only by you, and never shown again. Settings live in `config.json`.
- "Requests at once" is 1 for the bundled model on purpose: on Vulkan it handles two long prompts together about four times slower
  than one after the other. Raise it for remote APIs.
- "Structured output" steps down by itself if a server rejects JSON schemas.
- `extra` in `config.json` is merged into each request. The local provider uses it to switch off the model's thinking mode.

## In the terminal

```bash
python3 -m staff play --turns 1 --directive "Take Halfaya, but keep the infantry supplied."
```

Add `--wits hopeless`, or three calibres for Commander-in-Chief, commanders and officers: `--wits brilliant hopeless mixed`.
`--no-air` leaves out the aircraft, which makes a turn quicker. `python3 -m staff.score runs/GAME` sums up a finished game: losses, places held, and the state of the army.

Each game leaves a folder in `runs/`: `calls.jsonl` has every prompt and reply, `game.commands.jsonl` every engine command, and
`engine.log` engine errors.

## Layout

- `staff/command.py`: the chain of command. `wits.py`: calibres. `score.py`: judging a game. `llm.py`: providers. `server.py`: web server. `bridge.py`: engine client.
- `web/`: the page.
- `engine/`: the Rust engine. Ours are `crates/harness/src/bin/bridge.rs`, the forecasts and paced marches in
  `crates/harness/src/agent.rs`, routing around obstacles in `route.rs`,
  the 1940 air forces (`data/scenarios/air-1940.ron-part`), airfields belonging to whoever's troops are nearer, and `docs/primer.md`.

## Not there yet

- You can't resume a game after closing the server.
- The opponent is a scripted agent. Models don't lead both sides.
- Construction, production, reorganization and patrols aren't staffed. Rail and fleet get one simple menu. The Air
  Commander doesn't escort bombers, fly at night or plan strategic raids.
- Replaying a command log (`cna-harness --replay`) drifts slightly on the large map. The original engine does this too; the
  skirmish replays exactly.
- The full campaign scenario starts, but its order of battle is about four times larger and it hasn't been tuned.

## Licence and credits

Enjoyable CNA is under the MIT licence (`LICENSE`). The engine keeps its own notice in `engine/LICENSE`.

Engine: cna-sim, commit `5feac2c`, copyright 2026 Mason Watts, MIT licence (`engine/LICENSE`). We left out its
`docs/source-materials` folder, which holds excerpts of the published rulebook that the licence doesn't cover, along with its
viewer and tools. *The Campaign for North Africa* belongs to its rights holders. Nothing here is endorsed by them.
The map drawing, interface and prompts are original to this project.
