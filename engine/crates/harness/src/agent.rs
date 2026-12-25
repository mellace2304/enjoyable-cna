//! `McpAgent`: an [`Agent`] whose decisions come from an external player over MCP.
//!
//! The game loop calls [`Agent::choose`] on the game thread. Inside a *decision window* (a phase
//! occurrence in which this side may act and has at least one legal action) `choose` blocks on a
//! channel of [`ToolRequest`]s sent by the MCP server thread, answering queries from the side's
//! observation and returning submitted commands one at a time. The MCP server never touches the
//! `GameState` — every answer is computed here, from fog-of-war-safe views (see [`crate::observe`]).

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use cna_engine::agent::Agent;
use cna_engine::reference::units::Side;
use cna_engine::rules::movement::MoveMode;
use cna_engine::state::command::{Command, CommandError, CommandOutcome};
use cna_engine::state::game::GameState;
use cna_engine::state::map::HexCoord;
use cna_engine::state::unit::UnitId;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::launcher::{Launcher, Session};
use crate::memory::Memory;
use crate::observe::{self, LegalFilter, ObserveFilter};
use crate::briefing;

/// A request from the MCP server to the game thread; `reply` carries the JSON tool result.
pub struct ToolRequest {
    pub kind: RequestKind,
    pub reply: oneshot::Sender<Value>,
}

pub enum RequestKind {
    Status,
    Observe(ObserveFilter),
    Legal(LegalFilter),
    SubmitPlan { items: Vec<Value>, rationale: String },
    /// "What if": run each case's plan items on a private copy of the game and report the result.
    Forecast(Vec<Value>),
    EndPhase { rationale: Option<String> },
    WaitForTurn,
    Overview,
    WriteNotes(String),
    WriteDoctrine(String),
    ReadNotes,
    GetJournal(Option<usize>),
    GetBriefing,
}

/// One entry of a submitted plan.
#[derive(Debug, Clone)]
enum PlanItem {
    /// An action id from the most recent `list_legal_actions` listing.
    Id(usize),
    /// A free-form command (validated by the engine on apply).
    Command(Command),
    /// Macro: step `unit` toward `hex` along legal `MoveStep`s until it arrives or can't progress.
    /// `pace` (optional): how many CP beyond its allowance the unit may spend. Setting it also makes
    /// the march go around full hexes and settle beside a full destination.
    MoveTo { unit: UnitId, hex: HexCoord, mode: Option<MoveMode>, steps: u32, pace: Option<i32> },
    /// Macro: `move_to` for every own independent counter in hex `from`.
    MoveStack { from: HexCoord, to: HexCoord, mode: Option<MoveMode> },
    /// Macro: RefuelUnit + RearmUnit for every own counter in `hex` that is below capacity.
    ResupplyHex(HexCoord),
    /// Macro: CloseAssault on `target` by `units`, or by every own combat counter adjacent to it.
    Assault { target: HexCoord, units: Option<Vec<UnitId>> },
    /// Macro: step free truck convoy `convoy` toward `hex` along legal `MoveTruckConvoy`s until it
    /// arrives or can't progress (out of CP/fuel/water, ZOC, prohibited terrain).
    MoveConvoyTo { convoy: usize, hex: HexCoord, steps: u32 },
}

fn parse_hex(v: Option<&Value>, what: &str) -> Result<HexCoord, String> {
    let a = v.and_then(|x| x.as_array()).ok_or(format!("{what} must be [col, row]"))?;
    match (a.first().and_then(|x| x.as_i64()), a.get(1).and_then(|x| x.as_i64())) {
        (Some(c), Some(r)) => Ok(HexCoord::new(c as i16, r as i16)),
        _ => Err(format!("{what} must be [col, row]")),
    }
}

fn parse_mode(v: Option<&Value>) -> Result<Option<MoveMode>, String> {
    match v.and_then(|x| x.as_str()) {
        Some("Motorized") => Ok(Some(MoveMode::Motorized)),
        Some("NonMotorized") => Ok(Some(MoveMode::NonMotorized)),
        None => Ok(None),
        Some(other) => Err(format!("unknown mode `{other}` (Motorized | NonMotorized)")),
    }
}

fn parse_item(v: &Value) -> Result<PlanItem, String> {
    if let Some(id) = v.get("id").and_then(|x| x.as_u64()) {
        return Ok(PlanItem::Id(id as usize));
    }
    if let Some(c) = v.get("command") {
        // Models often write the bombing-mission name "Personnel" as a barrage/strafe target class;
        // the barrage class for troops is Infantry (§12.2).
        let mut c = c.clone();
        for kind in ["Barrage", "OffShoreBombard"] {
            if let Some(tc) = c.get_mut(kind).and_then(|b| b.get_mut("target_class")) {
                if tc.as_str() == Some("Personnel") {
                    *tc = Value::String("Infantry".into());
                }
            }
        }
        // …and write the bombing mission "SupplyDump" as plain "Supply".
        for kind in ["FlyBombingMission", "FlyBombingMissionAt", "FlyBombingMissionAtBox"] {
            if let Some(m) = c.get_mut(kind).and_then(|b| b.get_mut("mission")) {
                if m.as_str() == Some("Supply") {
                    *m = Value::String("SupplyDump".into());
                }
            }
        }
        return serde_json::from_value::<Command>(c.clone())
            .map(PlanItem::Command)
            .map_err(|e| {
                let kind = c.as_object().and_then(|o| o.keys().next().cloned()).unwrap_or_default();
                let mut msg = format!("malformed command JSON: {e}");
                if !kind.is_empty() {
                    msg.push_str(&format!(
                        " — resubmit with ALL fields, copying the shape of a legal `{kind}` entry from get_legal_actions"
                    ));
                }
                let template = match kind.as_str() {
                    "Barrage" => Some(r#"{"Barrage": {"attackers": [ids], "target": {"col": c, "row": r}, "target_class": "Infantry"|"Armor"|"Gun"|"Truck"}}"#),
                    "CloseAssault" => Some(r#"{"CloseAssault": {"attackers": [ids], "target": {"col": c, "row": r}}}"#),
                    "LoadConvoy" | "UnloadConvoy" => Some(r#"{"LoadConvoy"|"UnloadConvoy": {"convoy": i, "commodity": "Fuel"|"Ammo"|"Stores"|"Water", "amount": n}}"#),
                    "UnloadTrucks" => Some(r#"{"UnloadTrucks": {"unit": id, "commodity": "Fuel"|"Ammo"|"Stores"|"Water", "amount": n}}"#),
                    "MoveTruckConvoy" => Some(r#"{"MoveTruckConvoy": {"convoy": i, "to": {"col": c, "row": r}}}"#),
                    _ => None,
                };
                if let Some(t) = template {
                    msg.push_str(&format!(". Full shape: {t}"));
                }
                if e.to_string().contains("`Personnel`") {
                    msg.push_str(" (a barrage/strafe target_class is Infantry | Armor | Gun | Truck; Personnel is a bombing-mission type)");
                }
                msg
            });
    }
    if let Some(m) = v.get("move_to") {
        let unit = m.get("unit").and_then(|x| x.as_u64()).ok_or("move_to needs `unit` (id)")? as u32;
        let hex = m.get("hex").and_then(|x| x.as_array()).ok_or("move_to needs `hex` [col, row]")?;
        let (c, r) = (hex.first().and_then(|x| x.as_i64()), hex.get(1).and_then(|x| x.as_i64()));
        let (Some(c), Some(r)) = (c, r) else { return Err("move_to `hex` must be [col, row]".into()) };
        let mode = match m.get("mode").and_then(|x| x.as_str()) {
            Some("Motorized") => Some(MoveMode::Motorized),
            Some("NonMotorized") => Some(MoveMode::NonMotorized),
            None => None,
            Some(other) => return Err(format!("unknown mode `{other}` (Motorized | NonMotorized)")),
        };
        return Ok(PlanItem::MoveTo { unit: UnitId(unit), hex: HexCoord::new(c as i16, r as i16), mode, steps: 0,
            pace: m.get("pace").and_then(|x| x.as_i64()).map(|p| p as i32) });
    }
    if let Some(m) = v.get("move_stack") {
        return Ok(PlanItem::MoveStack {
            from: parse_hex(m.get("from"), "move_stack.from")?,
            to: parse_hex(m.get("to"), "move_stack.to")?,
            mode: parse_mode(m.get("mode"))?,
        });
    }
    if let Some(m) = v.get("move_convoy_to") {
        let convoy = m.get("convoy").and_then(|x| x.as_u64()).ok_or("move_convoy_to needs `convoy` (index)")? as usize;
        return Ok(PlanItem::MoveConvoyTo { convoy, hex: parse_hex(m.get("hex"), "move_convoy_to.hex")?, steps: 0 });
    }
    if let Some(h) = v.get("resupply_hex") {
        return Ok(PlanItem::ResupplyHex(parse_hex(Some(h), "resupply_hex")?));
    }
    if let Some(a) = v.get("assault") {
        let units = match a.get("units") {
            None => None,
            Some(u) => Some(
                u.as_array()
                    .ok_or("assault.units must be a list of unit ids")?
                    .iter()
                    .map(|x| x.as_u64().map(|n| UnitId(n as u32)).ok_or("assault.units must be ids"))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
        };
        return Ok(PlanItem::Assault { target: parse_hex(a.get("target"), "assault.target")?, units });
    }
    Err("each plan item must be one of {\"id\"}, {\"command\"}, {\"move_to\"}, {\"move_stack\"}, {\"resupply_hex\"}, {\"assault\"}".into())
}

fn enemy_in(game: &GameState, side: Side, hex: HexCoord) -> bool {
    game.units.values().any(|u| u.nationality.side() != side && u.total_toe() > 0 && u.hex() == Some(hex))
}

/// `unit` and everything attached under it, at any depth.
fn formation_body(game: &GameState, unit: UnitId) -> Vec<UnitId> {
    let mut out = vec![unit];
    let mut i = 0;
    while i < out.len() {
        let parent = out[i];
        out.extend(game.units.values().filter(|u| u.attached_parent == Some(parent)).map(|u| u.id));
        i += 1;
    }
    out
}

/// Rewrite what fog of war hides about the enemy on a private copy: every counter at its full
/// establishment, rested and with ammunition. Forecasts then rest on the published order of battle
/// and the visible counters only, and err on the side of a stronger enemy.
fn assume_full_strength(sim: &mut GameState, side: Side) {
    use cna_engine::state::unit::Composition;
    let ids: Vec<UnitId> = sim.units.values().filter(|u| u.nationality.side() != side).map(|u| u.id).collect();
    for id in ids {
        let max = sim.unit_max_toe(id);
        let Some(u) = sim.units.get_mut(&id) else { continue };
        match (&mut u.composition, max) {
            (Composition::Organic { current_toe }, Some(m)) => *current_toe = m,
            (Composition::Weapons { groups }, Some(m)) => {
                let now: u32 = groups.iter().map(|g| g.count).sum();
                if now > 0 {
                    groups.iter_mut().for_each(|g| g.count = (g.count * m).div_ceil(now));
                }
            }
            _ => {}
        }
        u.ammo = 999;
        u.cohesion = 0;
        u.basic_morale = u.basic_morale_reference;
        u.status.pinned = false;
        u.pending_retreat = 0;
    }
}

/// Run one "what if" case. `case`: `items` (as in a plan), `units` and/or `convoy` to report on, and
/// for combat a `target` hex with `samples` to average over fresh dice.
fn forecast(game: &GameState, side: Side, case: &Value, salt: u64) -> Value {
    let items: Vec<PlanItem> = match case["items"].as_array().map(|a| a.iter().map(parse_item).collect::<Result<_, _>>()) {
        Some(Ok(v)) => v,
        Some(Err(e)) => return json!({"error": e}),
        None => return json!({"error": "a case needs `items`"}),
    };
    let ids: Vec<UnitId> = case["units"].as_array().into_iter().flatten().filter_map(|v| Some(UnitId(v.as_u64()? as u32))).collect();
    let target = case.get("target").and_then(|t| parse_hex(Some(t), "target").ok());
    let samples = case["samples"].as_u64().unwrap_or(1).clamp(1, 200);
    let toe = |g: &GameState, v: &[UnitId]| -> u32 { v.iter().filter_map(|i| g.units.get(i)).map(|u| u.total_toe()).sum() };
    let coh = |g: &GameState| ids.iter().filter_map(|i| g.units.get(i)).map(|u| u.cohesion).sum::<i32>();
    let mut base = game.clone();
    if target.is_some() {
        assume_full_strength(&mut base, side);
    }
    let foes: Vec<UnitId> = target.map(|t| base.units_in_hex(t)).unwrap_or_default().into_iter()
        .filter(|i| base.units.get(i).is_some_and(|u| u.nationality.side() != side)).collect();
    let (mut own_lost, mut foe_lost, mut driven, mut slack) = (0u32, 0u32, 0u32, 0i32);
    let mut first = Value::Null;
    for n in 0..samples {
        let mut sim = base.clone();
        // Fresh dice: the forecast must not peek at the rolls the real game is about to make.
        sim.rng = cna_engine::rng::Rng::new(0x5EED ^ (salt << 32) ^ (n * 7919 + game.game_turn as u64));
        let (_, rx) = std::sync::mpsc::channel();
        let mut me = McpAgent::new(side, rx, None, Duration::ZERO);
        me.window = Some(Window::blank(items.iter().cloned().collect()));
        while let Some(cmd) = me.next_command(&sim) {
            let res = sim.apply(cmd.clone());
            me.on_result(&cmd, &res);
        }
        own_lost += toe(&base, &ids).saturating_sub(toe(&sim, &ids));
        foe_lost += toe(&base, &foes).saturating_sub(toe(&sim, &foes));
        slack += coh(&sim) - coh(&base);
        if let Some(t) = target {
            let holds = foes.iter().any(|i| sim.units.get(i).is_some_and(|u| u.total_toe() > 0 && u.pending_retreat == 0 && sim.effective_hex(*i) == Some(t)));
            driven += !holds as u32;
        }
        if n == 0 {
            let units: Vec<Value> = ids.iter().filter_map(|i| {
                let (u, h) = (sim.units.get(i)?, sim.effective_hex(*i)?);
                Some(json!({"id": i.0, "at": [h.col, h.row], "toe": u.total_toe(), "fuel": u.fuel, "ammo": u.ammo, "cohesion": u.cohesion}))
            }).collect();
            let convoy = case["convoy"].as_u64().and_then(|i| sim.truck_convoys.get(i as usize)).map(|c| {
                json!({"at": [c.hex.col, c.hex.row], "tank_fuel": c.tank_fuel,
                       "cargo": {"fuel": c.cargo.fuel, "ammo": c.cargo.ammo, "stores": c.cargo.stores, "water": c.cargo.water}})
            });
            first = json!({"results": me.window.take().map(|w| w.results), "units": units, "convoy": convoy});
        }
    }
    let avg = |x: f64| (x / samples as f64 * 100.0).round() / 100.0;
    first["own_toe"] = json!(toe(&base, &ids));
    first["foe_toe"] = json!(toe(&base, &foes));
    first["own_lost"] = json!(avg(own_lost as f64));
    first["foe_lost"] = json!(avg(foe_lost as f64));
    first["driven_off"] = json!(avg(driven as f64));
    first["cohesion_change"] = json!(avg(slack as f64 / ids.len().max(1) as f64));
    first
}

impl Window {
    /// A window with no session behind it, for running plan items on a copy of the game.
    fn blank(queue: VecDeque<PlanItem>) -> Self {
        Window {
            key: String::new(), opened: Instant::now(), session: None, queue, results: Vec::new(), pending_reply: None,
            listing: Vec::new(), current: None, explain: None, all_results: Vec::new(), rationales: Vec::new(), at: Value::Null,
            prompts: Default::default(), retries: 0, requests: 0, cost: 0.0, pregame: false, timeout: Duration::ZERO,
        }
    }
}

/// Per-window bookkeeping.
struct Window {
    key: String,
    opened: Instant,
    session: Option<Session>,
    queue: VecDeque<PlanItem>,
    results: Vec<Value>,
    pending_reply: Option<oneshot::Sender<Value>>,
    listing: Vec<Command>,
    /// The item currently being executed (for result reporting).
    current: Option<(PlanItem, String)>,
    /// A rejection to annotate with an explanation on the next `choose` (which, unlike
    /// `on_result`, sees the — unchanged — game state): (index into `results`, command, error).
    explain: Option<(usize, Command, CommandError)>,
    /// Every result reported this window (for the journal).
    all_results: Vec<Value>,
    /// The player's stated rationales this window (plans + closing summary), for `rationale.jsonl`.
    rationales: Vec<Value>,
    /// When the window opened (turn, stage, phase, date) — the game has moved on by close.
    at: Value,
    /// The prompts the session was launched with (for a retry).
    prompts: (String, String),
    /// Relaunches after an abnormal session end.
    retries: u32,
    /// Tool requests handled this window (0 = the session never engaged).
    requests: u32,
    /// Model spend already recorded for sessions retired mid-window (retries).
    cost: f64,
    /// The pre-game planning window (read-only: game actions refused).
    pregame: bool,
    /// This window's time limit.
    timeout: Duration,
}

/// The pre-game planning window's separate allowance.
#[derive(Debug, Clone)]
pub struct PregameConfig {
    pub timeout: Duration,
    /// Model override (`None` = the launcher's Movement model).
    pub model: Option<String>,
    /// Per-session spend cap override (USD, as passed to the client).
    pub budget_usd: Option<String>,
}

pub struct McpAgent {
    side: Side,
    rx: Receiver<ToolRequest>,
    /// Skip (auto-pass) windows whose enumerated legal-action list is empty — no model call.
    pub auto_pass: bool,
    launcher: Option<Launcher>,
    window_timeout: Duration,
    window: Option<Window>,
    /// Windows opened so far (also numbers transcripts).
    pub windows_opened: u32,
    /// Continuity across window sessions: notebook + journal.
    pub memory: Memory,
    scenario: String,
    /// Where notebook/journal snapshots are written for inspection.
    memory_dir: Option<std::path::PathBuf>,
    budget_warned: bool,
    /// Pre-game planning window settings (`None` = no pre-game window).
    pub pregame: Option<PregameConfig>,
    /// Append the harness's mechanics coaching to the system prompt.
    pub coaching: bool,
}

impl McpAgent {
    pub fn new(side: Side, rx: Receiver<ToolRequest>, launcher: Option<Launcher>, window_timeout: Duration) -> Self {
        McpAgent {
            side,
            rx,
            auto_pass: true,
            launcher,
            window_timeout,
            window: None,
            windows_opened: 0,
            memory: Memory::default(),
            scenario: String::new(),
            memory_dir: None,
            budget_warned: false,
            pregame: None,
            coaching: false,
        }
    }

    /// Resume from a checkpointed memory (notebook + journal + window count).
    pub fn with_memory(mut self, memory: Memory) -> Self {
        self.windows_opened = memory.windows;
        self.memory = memory;
        self
    }

    fn memory_path(&self) -> Option<std::path::PathBuf> {
        let side = format!("{:?}", self.side).to_lowercase();
        self.memory_dir.as_ref().map(|d| d.join(format!("memory-{side}.json")))
    }

    /// Set the scenario (for objectives) and a directory for notebook/journal snapshots.
    pub fn with_context(mut self, scenario: &str, memory_dir: Option<std::path::PathBuf>) -> Self {
        self.scenario = scenario.to_string();
        self.memory_dir = memory_dir;
        self
    }

    fn open_window(&mut self, game: &GameState) {
        self.open_window_ex(game, false);
    }

    /// Open a decision window, or (`pregame`) the read-only pre-game planning window.
    fn open_window_ex(&mut self, game: &GameState, pregame: bool) {
        self.windows_opened += 1;
        let key = if pregame { "pregame".to_string() } else { game.decision_window_key() };
        // With a launcher, anything still queued belongs to a previous (killed) session.
        if self.launcher.is_some() {
            while let Ok(req) = self.rx.try_recv() {
                let _ = req.reply.send(json!({"error": "stale request from a closed decision window"}));
            }
        }
        let sys = briefing::system_prompt(self.side, self.coaching);
        let (user, timeout, model, budget) = if pregame {
            let cfg = self.pregame.clone().expect("pregame config");
            let note = format!(
                "You have up to {} minutes{} for this planning window.",
                cfg.timeout.as_secs() / 60,
                cfg.budget_usd.as_ref().map(|b| format!(" and ${b}")).unwrap_or_default()
            );
            (briefing::pregame_prompt(&self.scenario, self.side, game, &note), cfg.timeout, cfg.model, cfg.budget_usd)
        } else {
            self.memory.begin_window(game, self.side);
            (briefing::window_prompt(&self.scenario, self.side, game, &self.memory), self.window_timeout, None, None)
        };
        let session = self.launcher.as_ref().map(|l| {
            l.start_with(self.side, game, self.windows_opened, &sys, &user, model.as_deref(), budget.as_deref(), pregame)
        });
        self.window = Some(Window {
            key,
            opened: Instant::now(),
            session,
            queue: VecDeque::new(),
            results: Vec::new(),
            pending_reply: None,
            listing: Vec::new(),
            current: None,
            explain: None,
            all_results: Vec::new(),
            rationales: Vec::new(),
            at: json!({"game_turn": game.game_turn, "stage": game.operations_stage, "phase": format!("{:?}", game.phase),
                "date": observe::date_label(game)}),
            prompts: (sys, user),
            retries: 0,
            requests: 0,
            cost: 0.0,
            pregame,
            timeout,
        });
    }

    /// Run the pre-game planning window to completion (blocking): the player studies the rules and
    /// the initial situation and writes its doctrine; game actions are refused.
    fn run_pregame(&mut self, game: &GameState) {
        self.open_window_ex(game, true);
        eprintln!("[harness] {:?} pre-game planning window open", self.side);
        loop {
            match self.wait(game) {
                Wake::Command(_) => continue, // unreachable: plans are refused in the pre-game window
                Wake::Close => break,
            }
        }
        self.close_window(game);
    }

    fn close_window(&mut self, game: &GameState) {
        let Some(mut w) = self.window.take() else { return };
        w.all_results.extend(w.results.iter().cloned());
        if let Some(reply) = w.pending_reply.take() {
            let _ = reply.send(json!({"results": w.results, "window_closed": true}));
        }
        let mut cost = w.cost;
        if let Some(s) = w.session.take() {
            cost += s.finish();
        }
        if let Some(l) = &self.launcher {
            let (side_total, game_total) = l.record_cost(self.side, cost);
            eprintln!(
                "[harness] {:?} {} closed: ${cost:.3} (side ${side_total:.2}, game ${game_total:.2})",
                self.side,
                if w.pregame { "pre-game window".to_string() } else { format!("window {}", self.windows_opened) }
            );
        }
        self.write_rationale(&w, cost);
        if w.pregame {
            self.memory.pregame_done = true;
            if let Some(dir) = &self.memory_dir {
                let side = format!("{:?}", self.side).to_lowercase();
                let _ = std::fs::write(dir.join(format!("doctrine-{side}.md")), &self.memory.doctrine);
                let _ = std::fs::write(dir.join(format!("notes-{side}.md")), &self.memory.notes);
            }
            if let Some(path) = self.memory_path() {
                let _ = self.memory.save(&path);
            }
            return;
        }
        for r in &w.all_results {
            let ok = r["ok"] == true;
            let item = r["item"].as_str().map(str::to_string).unwrap_or_else(|| r["item"].to_string());
            let detail = if ok {
                let o = r.get("outcome").map(|o| o.to_string()).or_else(|| r.get("steps").map(|s| format!("{s} steps"))).unwrap_or_default();
                if o.is_empty() { String::new() } else { format!(" → {}", truncate(&o, 140)) }
            } else {
                format!(" — {}", truncate(r["error"].as_str().or(r["reason"].as_str()).or(r["note"].as_str()).unwrap_or("rejected"), 140))
            };
            self.memory.record_action(ok, format!("{item}{detail}"));
        }
        self.memory.end_window(game, self.side);
        if let Some(dir) = &self.memory_dir {
            let side = format!("{:?}", self.side).to_lowercase();
            let _ = std::fs::write(dir.join(format!("notes-{side}.md")), &self.memory.notes);
            let _ = std::fs::write(dir.join(format!("journal-{side}.md")), self.memory.journal_full(None));
            let _ = std::fs::write(dir.join(format!("doctrine-{side}.md")), &self.memory.doctrine);
        }
        // Checkpoint: the memory needed to resume this side after a harness restart.
        if let Some(path) = self.memory_path() {
            let _ = self.memory.save(&path);
        }
    }

    /// Append this window's stated rationales — each plan's with the results of its items — to
    /// `<transcript>/rationale.jsonl`: one line per window, for later analysis and commentary
    /// (join with `commands.jsonl` on `key`).
    fn write_rationale(&self, w: &Window, cost: f64) {
        let Some(dir) = &self.memory_dir else { return };
        if w.rationales.is_empty() && w.all_results.is_empty() {
            return; // nothing said and nothing done
        }
        let plan_starts: Vec<usize> = w.rationales.iter().filter_map(|r| r["first_result"].as_u64().map(|n| n as usize)).collect();
        let entries: Vec<Value> = w
            .rationales
            .iter()
            .map(|r| {
                let mut e = json!({"kind": r["kind"], "text": r["text"]});
                if let Some(start) = r["first_result"].as_u64().map(|n| n as usize) {
                    let end = plan_starts.iter().copied().find(|&x| x > start).unwrap_or(w.all_results.len());
                    let results: Vec<Value> = w.all_results[start.min(w.all_results.len())..end.min(w.all_results.len())]
                        .iter()
                        .map(|x| json!({"item": x["item"], "ok": x["ok"], "error": x.get("error"), "why": x.get("why")}))
                        .collect();
                    e["results"] = json!(results);
                }
                e
            })
            .collect();
        let line = json!({
            "window": self.windows_opened, "key": w.key, "side": format!("{:?}", self.side), "pregame": w.pregame,
            "at": w.at, "cost_usd": (cost * 1000.0).round() / 1000.0,
            "actions_ok": w.all_results.iter().filter(|r| r["ok"] == true).count(),
            "actions_failed": w.all_results.iter().filter(|r| r["ok"] != true).count(),
            "rationales": entries,
        });
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("rationale.jsonl")) {
            let _ = writeln!(f, "{line}");
        }
    }

    /// Turn the next queued plan item into a command, recording results for items that resolve
    /// without one (bad id, arrived, blocked). `None` = queue exhausted.
    fn next_command(&mut self, game: &GameState) -> Option<Command> {
        let w = self.window.as_mut()?;
        while let Some(item) = w.queue.pop_front() {
            match item {
                PlanItem::Id(i) => match w.listing.get(i) {
                    Some(c) => {
                        w.current = Some((PlanItem::Id(i), cna_replay::describe_action(game, c)));
                        return Some(c.clone());
                    }
                    None => w.results.push(json!({"item": format!("id {i}"), "ok": false,
                        "error": "no such id in the latest list_legal_actions listing"})),
                },
                PlanItem::Command(c) => {
                    w.current = Some((PlanItem::Command(c.clone()), cna_replay::describe_action(game, &c)));
                    return Some(c);
                }
                PlanItem::MoveStack { from, to, mode } => {
                    let own = self.side;
                    let mut ids: Vec<UnitId> = game
                        .units
                        .values()
                        .filter(|u| u.hex() == Some(from) && u.nationality.side() == own)
                        .map(|u| u.id)
                        .collect();
                    ids.sort();
                    if ids.is_empty() {
                        w.results.push(json!({"item": format!("move_stack {}", observe::hex_label(from)), "ok": false,
                            "error": "no own counters in that hex"}));
                    }
                    for id in ids.into_iter().rev() {
                        w.queue.push_front(PlanItem::MoveTo { unit: id, hex: to, mode, steps: 0, pace: None });
                    }
                }
                PlanItem::ResupplyHex(hex) => {
                    let mut ids: Vec<UnitId> = game.units.values().filter(|u| game.effective_hex(u.id) == Some(hex)).map(|u| u.id).collect();
                    ids.sort();
                    // Only queue what can succeed: a commodity the hex's friendly dumps (or the unit's
                    // own truck cargo) actually hold. Report what was skipped and why.
                    use cna_engine::state::game::Commodity;
                    let side = game.active_player;
                    let here = |c: Commodity| game.available_commodity_at(hex, side, c);
                    let (dump_fuel, dump_ammo) = (here(Commodity::Fuel), here(Commodity::Ammo));
                    let mut cmds = Vec::new();
                    let (mut no_fuel, mut no_ammo) = (0, 0);
                    for id in ids {
                        let u = &game.units[&id];
                        if u.fuel < game.unit_fuel_capacity(id) {
                            if dump_fuel > 0 || u.truck_cargo.fuel > 0 {
                                cmds.push(PlanItem::Command(Command::RefuelUnit { unit: id }));
                            } else {
                                no_fuel += 1;
                            }
                        }
                        let cap = game.reference.ammo_rates.map_or(0, |r| r.barrage * u.total_toe());
                        if u.ammo < cap {
                            if dump_ammo > 0 || u.truck_cargo.ammo > 0 {
                                cmds.push(PlanItem::Command(Command::RearmUnit { unit: id }));
                            } else {
                                no_ammo += 1;
                            }
                        }
                    }
                    let label = format!("resupply_hex {}", observe::hex_label(hex));
                    if no_fuel + no_ammo > 0 {
                        let mut missing = Vec::new();
                        if no_fuel > 0 {
                            missing.push(format!("no Fuel for {no_fuel} unit(s) that need it"));
                        }
                        if no_ammo > 0 {
                            missing.push(format!("no Ammo for {no_ammo} unit(s) that need it"));
                        }
                        w.results.push(json!({"item": label, "ok": false, "skipped": {"refuel": no_fuel, "rearm": no_ammo},
                            "note": format!("{}: {} — supplies must be in the hex (a friendly dump, or the unit's own trucks; \
                                §49.16/§50). Truck some in first (LoadConvoy / move_convoy_to / UnloadConvoy).",
                                observe::hex_label(hex), missing.join(", "))}));
                    } else if cmds.is_empty() {
                        w.results.push(json!({"item": label, "ok": true, "note": "every unit there is already full"}));
                    }
                    for c in cmds.into_iter().rev() {
                        w.queue.push_front(c);
                    }
                }
                PlanItem::Assault { target, units } => {
                    let attackers: Vec<UnitId> = match units {
                        Some(u) => u,
                        None => {
                            let side = game.active_player;
                            let mut v: Vec<UnitId> = game
                                .units
                                .values()
                                .filter(|u| u.nationality.side() == side && u.hex().is_some_and(|h| h.is_adjacent(target)))
                                .filter(|u| game.is_combat_unit(u.id) && !game.is_pinned(u.id) && u.cohesion > -26)
                                .map(|u| u.id)
                                .collect();
                            v.sort();
                            v
                        }
                    };
                    if attackers.is_empty() {
                        w.results.push(json!({"item": format!("assault {}", observe::hex_label(target)), "ok": false,
                            "error": "no own combat units adjacent to the target"}));
                        continue;
                    }
                    let c = Command::CloseAssault { attackers, target };
                    w.current = Some((PlanItem::Command(c.clone()), cna_replay::describe_action(game, &c)));
                    return Some(c);
                }
                PlanItem::MoveConvoyTo { convoy, hex, steps } => {
                    let label = format!("move convoy {convoy} toward {}", observe::hex_label(hex));
                    let Some(c) = game.truck_convoys.get(convoy) else {
                        w.results.push(json!({"item": label, "ok": false, "error": "no such truck convoy"}));
                        continue;
                    };
                    if c.side != self.side {
                        w.results.push(json!({"item": label, "ok": false, "error": "not your convoy"}));
                        continue;
                    }
                    let at = c.hex;
                    if at == hex {
                        w.results.push(json!({"item": label, "ok": true, "steps": steps, "arrived": true}));
                        continue;
                    }
                    if steps >= 60 {
                        w.results.push(json!({"item": label, "ok": steps > 0, "steps": steps, "arrived": false,
                            "stopped_at": observe::hex_json(at), "reason": "step limit"}));
                        continue;
                    }
                    // Route along the cheapest motorized path; take the first step the engine accepts
                    // (dry run), else report every route's first-step reason.
                    let mut closer: Vec<HexCoord> = crate::route::first_steps_avoiding(
                        game, at, hex, MoveMode::Motorized, &crate::route::obstacles(game, self.side, None)).into_iter().map(|(n, _)| n).collect();
                    if closer.is_empty() {
                        let here = at.distance(hex);
                        closer = game.map.neighbors(at).filter(|n| n.distance(hex) < here).collect();
                    }
                    let mut blocked: Vec<Value> = Vec::new();
                    let mut next = None;
                    for n in closer {
                        let cmd = Command::MoveTruckConvoy { convoy, to: n };
                        match game.dry_run(&cmd) {
                            Ok(_) => {
                                next = Some(cmd);
                                break;
                            }
                            Err(e) => {
                                let mut b = json!({"hex": observe::hex_json(n), "error": format!("{e:?}")});
                                if let Some(why) = observe::explain_rejection(game, &cmd, &e) {
                                    b["why"] = json!(why);
                                }
                                blocked.push(b);
                            }
                        }
                    }
                    match next {
                        Some(cmd) => {
                            w.current = Some((PlanItem::MoveConvoyTo { convoy, hex, steps: steps + 1 }, label));
                            return Some(cmd);
                        }
                        None => {
                            let reason = match blocked.first() {
                                Some(b) => format!("no legal step along any route — {} {}: {}",
                                    b["hex"]["label"].as_str().unwrap_or("?"), b["error"].as_str().unwrap_or("?"), b["why"].as_str().unwrap_or("")),
                                None => "no route to that hex for a convoy (prohibited terrain all round)".into(),
                            };
                            w.results.push(json!({"item": label, "ok": steps > 0, "steps": steps, "arrived": false,
                                "stopped_at": observe::hex_json(at), "reason": reason, "blocked_steps": blocked}));
                        }
                    }
                }
                PlanItem::MoveTo { unit, mut hex, mode, steps, pace } => {
                    let name = game.units.get(&unit).map(|u| u.name.clone()).unwrap_or_else(|| format!("unit {}", unit.0));
                    let label = format!("move {name} toward {}", observe::hex_label(hex));
                    if game.units.get(&unit).is_some_and(|u| u.nationality.side() != self.side) {
                        w.results.push(json!({"item": label, "ok": false, "error": "not your unit — you may only move your own forces"}));
                        continue;
                    }
                    if game.phase != cna_engine::state::game::Phase::MovementAndCombat {
                        w.results.push(json!({"item": label, "ok": false, "error": format!(
                            "move_to works only in the Movement & Combat phase (now: {:?}). Free truck convoys move with \
                             MoveTruckConvoy in the Truck Convoy phase.", game.phase)}));
                        continue;
                    }
                    let Some(at) = game.units.get(&unit).and_then(|u| u.hex()) else {
                        let parent = game.units.get(&unit).and_then(|u| u.attached_parent).and_then(|p| game.units.get(&p));
                        let error = match parent {
                            Some(p) => format!(
                                "{name} rides on {}'s counter (attached). Move the formation (move_to / move_stack its HQ, or a \
                                 FormationMove), or DetachUnit it in the Organization phase to move it alone (§19.43).",
                                p.name
                            ),
                            None => "unit is not on the map (off-map box, withdrawn, or not yet arrived)".into(),
                        };
                        w.results.push(json!({"item": label, "ok": false, "error": error}));
                        continue;
                    };
                    let blocked_hexes = if pace.is_some() { crate::route::obstacles(game, self.side, Some(unit)) } else { Default::default() };
                    if steps == 0 && pace.is_some() && at != hex && blocked_hexes.contains(&hex) && !enemy_in(game, self.side, hex) {
                        // Friends fill the destination: settle in the nearest hex with room.
                        hex = game.map.coords()
                            .filter(|h| h.distance(hex) <= 2 && (*h == at || (!blocked_hexes.contains(h)
                                && !crate::route::first_steps(game, *h, hex, MoveMode::NonMotorized).is_empty())))
                            .min_by_key(|h| (h.distance(hex), h.distance(at), h.col, h.row))
                            .unwrap_or(hex);
                    }
                    if at == hex {
                        w.results.push(json!({"item": label, "ok": true, "steps": steps, "arrived": true}));
                        continue;
                    }
                    if steps >= 60 {
                        w.results.push(json!({"item": label, "ok": steps > 0, "steps": steps, "arrived": false,
                            "stopped_at": observe::hex_json(at), "reason": "step limit"}));
                        continue;
                    }
                    let modes: Vec<MoveMode> = match mode {
                        Some(m) => vec![m],
                        None if game.unit_is_motorized(unit) => vec![MoveMode::Motorized, MoveMode::NonMotorized],
                        None => vec![MoveMode::NonMotorized],
                    };
                    // Route along the cheapest path (roads/tracks around marsh and escarpments); take the
                    // first step the engine accepts, falling back to the next-best route.
                    let candidates: Vec<(HexCoord, MoveMode)> = modes
                        .iter()
                        .flat_map(|&m| crate::route::first_steps_avoiding(game, at, hex, m, &blocked_hexes).into_iter().map(move |(n, _)| (n, m)))
                        .collect();
                    // A counter carrying attached units moves as a formation (§6.15: CPA of the slowest
                    // member), so route it with FormationMove steps.
                    let formation = game.units.values().any(|u| u.attached_parent == Some(unit));
                    let step = |n: HexCoord, m: MoveMode| {
                        if formation {
                            Command::FormationMove { formation: unit, to: n, mode: m }
                        } else {
                            Command::MoveStep { unit, to: n, mode: m }
                        }
                    };
                    let mut tired = false;
                    let body = if pace.is_some() { formation_body(game, unit) } else { Vec::new() };
                    let best = candidates.iter().copied().find(|&(n, m)| {
                        if let Some(extra) = pace {
                            let mut probe = game.clone();
                            if probe.apply(step(n, m)).is_err() {
                                return false;
                            }
                            // A formation is only as quick as its slowest member, however deep it is attached.
                            let slowest = body.iter().filter_map(|&i| probe.effective_cpa(i)).min().unwrap_or(0);
                            let within = body.iter().filter_map(|i| probe.units.get(i)).all(|u| u.cp_expended.0 <= (slowest + extra) * 10);
                            tired |= !within;
                            return within;
                        }
                        if formation { game.dry_run(&step(n, m)).is_ok() } else { game.can_move_step(unit, n, m) }
                    });
                    match best {
                        Some((n, m)) => {
                            let next = PlanItem::MoveTo { unit, hex, mode, steps: steps + 1, pace };
                            w.current = Some((next, label));
                            return Some(step(n, m));
                        }
                        None if tired => {
                            w.results.push(json!({"item": label, "ok": steps > 0, "steps": steps, "arrived": false,
                                "stopped_at": observe::hex_json(at), "reason": "a full march for this stage; going on would disorganize it"}));
                        }
                        None => {
                            // Report the engine's actual reason for each route's first step.
                            let mut blocked: Vec<Value> = Vec::new();
                            let mut firsts: Vec<HexCoord> = candidates.iter().map(|&(n, _)| n).collect();
                            firsts.dedup();
                            if firsts.is_empty() {
                                let here = at.distance(hex);
                                firsts = at.neighbors().into_iter().filter(|n| n.distance(hex) < here && game.map.hex(*n).is_some()).collect();
                            }
                            for n in firsts {
                                let errs: Vec<_> = modes.iter().filter_map(|&m| game.move_step_error(unit, n, m)).collect();
                                if let Some(e) = errs.first() {
                                    let mut b = json!({"hex": observe::hex_json(n), "error": format!("{e:?}")});
                                    if let Some(why) = observe::explain_rejection(game, &Command::MoveStep { unit, to: n, mode: modes[0] }, e) {
                                        b["why"] = json!(why);
                                    }
                                    blocked.push(b);
                                }
                            }
                            let reason = match blocked.first() {
                                Some(b) => format!(
                                    "no legal step along any route — {} {}: {}",
                                    b["hex"]["label"].as_str().unwrap_or("?"),
                                    b["error"].as_str().unwrap_or("?"),
                                    b["why"].as_str().unwrap_or("")
                                ),
                                None => "no route to that hex for this unit (prohibited terrain all round)".to_string(),
                            };
                            w.results.push(json!({"item": label, "ok": steps > 0, "steps": steps,
                                "arrived": false, "stopped_at": observe::hex_json(at), "reason": reason, "blocked_steps": blocked}));
                        }
                    }
                }
            }
        }
        None
    }

    fn handle(&mut self, game: &GameState, req: ToolRequest) -> Option<Command> {
        let side = self.side;
        crate::route::forget_routes();
        if let Some(w) = self.window.as_mut() {
            w.requests += 1;
        }
        match req.kind {
            RequestKind::Status | RequestKind::WaitForTurn => {
                let mut st = observe::status(game, side, true);
                if self.window.as_ref().is_some_and(|w| w.pregame) {
                    st["window"] = json!("pregame");
                    st["pregame_planning"] = json!(true);
                    st["note"] = json!("Pre-game planning window: study the rules and situation, write_doctrine + write_notes, then end_phase. Game actions are refused.");
                }
                let _ = req.reply.send(st);
            }
            RequestKind::Observe(f) => {
                let _ = req.reply.send(observe::observation(game, side, &f));
            }
            RequestKind::Legal(f) => {
                let legal = game.legal_commands(side);
                let page = observe::legal_page(game, &legal, &f);
                if let Some(w) = self.window.as_mut() {
                    w.listing = legal;
                }
                let _ = req.reply.send(page);
            }
            RequestKind::Forecast(cases) => {
                let out: Vec<Value> = cases.iter().enumerate().map(|(i, c)| forecast(game, side, c, i as u64)).collect();
                let _ = req.reply.send(json!(out));
            }
            RequestKind::SubmitPlan { items, rationale } => {
                let w = self.window.as_mut().expect("window open");
                if w.pregame {
                    let _ = req.reply.send(json!({"error": "this is the pre-game planning window — game actions are not accepted; write your doctrine and notes, then end_phase",
                        "items_refused": items.len()}));
                    return None;
                }
                if w.pending_reply.is_some() {
                    let _ = req.reply.send(json!({"error": "a plan is already executing"}));
                    return None;
                }
                w.results.clear();
                w.rationales.push(json!({"kind": "plan", "text": rationale, "items": items.len(),
                    "first_result": w.all_results.len()}));
                self.memory.record_intent(&rationale);
                let w = self.window.as_mut().expect("window open");
                for (i, v) in items.iter().enumerate() {
                    match parse_item(v) {
                        Ok(item) => w.queue.push_back(item),
                        Err(e) => w.results.push(json!({"item": i, "ok": false, "error": e})),
                    }
                }
                w.pending_reply = Some(req.reply);
                return self.next_command(game);
            }
            RequestKind::EndPhase { rationale } => {
                if let (Some(t), Some(w)) = (rationale.as_ref(), self.window.as_mut()) {
                    w.rationales.push(json!({"kind": "end", "text": t}));
                    if !w.pregame {
                        self.memory.record_intent(t);
                    }
                }
                let _ = req.reply.send(json!({"ok": true, "message": "phase ended; your window is closed"}));
                self.close_window(game);
                return None;
            }
            RequestKind::Overview => {
                let _ = req.reply.send(observe::overview(game, side));
            }
            RequestKind::WriteDoctrine(text) => {
                let truncated = self.memory.write_doctrine(&text);
                let _ = req.reply.send(json!({"ok": true, "chars": self.memory.doctrine.chars().count(),
                    "truncated": truncated, "max_chars": crate::memory::DOCTRINE_MAX_CHARS}));
            }
            RequestKind::WriteNotes(text) => {
                let truncated = self.memory.write_notes(&text);
                let _ = req.reply.send(json!({"ok": true, "chars": self.memory.notes.chars().count(),
                    "truncated": truncated, "max_chars": crate::memory::NOTES_MAX_CHARS}));
            }
            RequestKind::ReadNotes => {
                let _ = req.reply.send(json!({"notes": self.memory.notes}));
            }
            RequestKind::GetJournal(last) => {
                let _ = req.reply.send(json!({"journal": self.memory.journal_full(last)}));
            }
            RequestKind::GetBriefing => {
                let pregame = self.window.as_ref().is_some_and(|w| w.pregame);
                let window_prompt = match (pregame, self.window.as_ref()) {
                    (true, Some(w)) => w.prompts.1.clone(),
                    _ => briefing::window_prompt(&self.scenario, side, game, &self.memory),
                };
                let _ = req.reply.send(json!({
                    "system_prompt": briefing::system_prompt(side, self.coaching),
                    "window_prompt": window_prompt,
                }));
            }
        }
        None
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// Outcome of waiting on the request channel inside a window.
enum Wake {
    Command(Command),
    Close,
}

impl McpAgent {
    fn wait(&mut self, game: &GameState) -> Wake {
        loop {
            // The plan may still have items (e.g. after a result) — drain those first.
            if let Some(c) = self.next_command(game) {
                return Wake::Command(c);
            }
            // Plan exhausted: answer the submit_plan call with the per-item results.
            if let Some(w) = self.window.as_mut() {
                if let Some(reply) = w.pending_reply.take() {
                    let results = std::mem::take(&mut w.results);
                    w.all_results.extend(results.iter().cloned());
                    let _ = reply.send(json!({
                        "results": results,
                        "status": observe::status(game, self.side, true),
                        "hint": "Observe again if needed; submit another plan or call end_phase.",
                    }));
                }
            }
            let Some(w) = self.window.as_mut() else { return Wake::Close };
            let elapsed = w.opened.elapsed();
            if elapsed >= w.timeout {
                eprintln!("[harness] {:?} window {} timed out", self.side, w.key);
                return Wake::Close;
            }
            if let Some(ok) = w.session.as_mut().and_then(|s| s.poll()) {
                // The player process ended without end_phase. Retry once if it crashed or never
                // engaged (an API/launch failure must not silently forfeit a phase); otherwise the
                // player simply stopped — close the window.
                if (!ok || w.requests == 0) && w.retries < 1 {
                    w.retries += 1;
                    if let Some(old) = w.session.take() {
                        w.cost += old.finish();
                    }
                    eprintln!("[harness] {:?} window {} session ended abnormally — retrying once", self.side, self.windows_opened);
                    let note = "\n\n(NOTE: a previous session for this window ended unexpectedly. Check get_status / get_observation —                                 some actions may already have been applied — then continue and call end_phase.)";
                    let (sys, user) = (w.prompts.0.clone(), format!("{}{note}", w.prompts.1));
                    let side = self.side;
                    let n = self.windows_opened;
                    let pregame = w.pregame;
                    let (m, b) = if pregame {
                        let c = self.pregame.clone().expect("pregame config");
                        (c.model, c.budget_usd)
                    } else {
                        (None, None)
                    };
                    let new = self.launcher.as_ref().map(|l| l.start_with(side, game, n, &sys, &user, m.as_deref(), b.as_deref(), pregame));
                    if let Some(w) = self.window.as_mut() {
                        w.session = new;
                        w.requests = 0;
                    }
                    continue;
                }
                return Wake::Close;
            }
            let slice = (w.timeout - elapsed).min(Duration::from_millis(250));
            match self.rx.recv_timeout(slice) {
                Ok(req) => {
                    if let Some(c) = self.handle(game, req) {
                        return Wake::Command(c);
                    }
                    if self.window.is_none() {
                        return Wake::Close; // end_phase
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Wake::Close,
            }
        }
    }
}

impl Agent for McpAgent {
    fn free_form(&self) -> bool {
        true
    }

    fn choose(&mut self, game: &GameState, side: Side) -> Option<Command> {
        if let Some(w) = self.window.as_mut() {
            if let Some((i, c, e)) = w.explain.take() {
                if let (Some(why), Some(r)) = (observe::explain_rejection(game, &c, &e), w.results.get_mut(i)) {
                    r["why"] = json!(why);
                }
            }
        }
        // The pre-game planning window runs once, before this side's first decision.
        if self.pregame.is_some() && !self.memory.pregame_done && self.window.is_none() {
            if self.launcher.as_ref().is_some_and(|l| l.budget_exhausted()) {
                self.memory.pregame_done = true;
            } else {
                self.run_pregame(game);
            }
        }
        let key = game.decision_window_key();
        if self.window.as_ref().map(|w| &w.key) != Some(&key) {
            self.close_window(game);
            // Whole-game spend cap reached: stop launching (the side passes from here on).
            if self.launcher.as_ref().is_some_and(|l| l.budget_exhausted()) {
                if !self.budget_warned {
                    self.budget_warned = true;
                    eprintln!("[harness] {:?}: game spend cap reached — remaining windows pass without a model call", self.side);
                }
                return None;
            }
            // Auto-pass windows with nothing enumerable to do — no model call (unless disabled).
            if self.auto_pass && game.legal_commands(side).is_empty() {
                return None;
            }
            self.open_window(game);
        }
        match self.wait(game) {
            Wake::Command(c) => Some(c),
            Wake::Close => {
                self.close_window(game);
                None
            }
        }
    }

    fn on_result(&mut self, cmd: &Command, result: &Result<CommandOutcome, CommandError>) {
        let Some(w) = self.window.as_mut() else { return };
        let Some((item, label)) = w.current.take() else { return };
        match item {
            // A move_to keeps going while its steps succeed; a failed step ends it.
            PlanItem::MoveTo { .. } | PlanItem::MoveConvoyTo { .. } if result.is_ok() => w.queue.push_front(item),
            PlanItem::MoveConvoyTo { convoy, hex, steps } => {
                w.results.push(json!({
                    "item": label, "ok": steps > 1, "steps": steps.saturating_sub(1), "arrived": false,
                    "error": format!("{:?}", result.as_ref().err()), "convoy": convoy, "target": observe::hex_json(hex),
                }));
                if let Err(e) = result {
                    w.explain = Some((w.results.len() - 1, cmd.clone(), e.clone()));
                }
            }
            PlanItem::MoveTo { unit, hex, steps, .. } => {
                let r = json!({
                    "item": label, "ok": steps > 1, "steps": steps.saturating_sub(1), "arrived": false,
                    "error": format!("{:?}", result.as_ref().err()), "unit": unit.0, "target": observe::hex_json(hex),
                });
                w.results.push(r);
                if let Err(e) = result {
                    w.explain = Some((w.results.len() - 1, cmd.clone(), e.clone()));
                }
            }
            _ => w.results.push(match result {
                Ok(o) => json!({"item": label, "ok": true, "kind": observe::command_kind(cmd), "outcome": o}),
                Err(e) => {
                    w.explain = Some((w.results.len(), cmd.clone(), e.clone()));
                    json!({"item": label, "ok": false, "kind": observe::command_kind(cmd), "error": format!("{e:?}")})
                }
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_items_parse() {
        assert!(matches!(parse_item(&json!({"id": 3})), Ok(PlanItem::Id(3))));
        let c = json!({"command": {"MoveStep": {"unit": 5, "to": {"col": 2, "row": 3}, "mode": "Motorized"}}});
        assert!(matches!(parse_item(&c), Ok(PlanItem::Command(Command::MoveStep { .. }))));
        let m = json!({"move_to": {"unit": 5, "hex": [9, 4], "mode": "NonMotorized"}});
        match parse_item(&m) {
            Ok(PlanItem::MoveTo { unit, hex, mode, steps, pace: None }) => {
                assert_eq!((unit, hex, mode, steps), (UnitId(5), HexCoord::new(9, 4), Some(MoveMode::NonMotorized), 0));
            }
            other => panic!("{other:?}"),
        }
        assert!(parse_item(&json!({"command": {"NoSuchCommand": {}}})).is_err());
        assert!(parse_item(&json!({"move_to": {"unit": 1}})).is_err());
        assert!(parse_item(&json!({"bogus": 1})).is_err());
        assert!(matches!(parse_item(&json!({"move_stack": {"from": [1, 2], "to": [5, 2]}})), Ok(PlanItem::MoveStack { .. })));
        assert!(matches!(parse_item(&json!({"resupply_hex": [1, 2]})), Ok(PlanItem::ResupplyHex(h)) if h == HexCoord::new(1, 2)));
        assert!(matches!(parse_item(&json!({"assault": {"target": [3, 3], "units": [1, 2]}})), Ok(PlanItem::Assault { units: Some(ref u), .. }) if u.len() == 2));
        assert!(matches!(parse_item(&json!({"assault": {"target": [3, 3]}})), Ok(PlanItem::Assault { units: None, .. })));
        assert!(matches!(parse_item(&json!({"move_convoy_to": {"convoy": 2, "hex": [5, 6]}})),
            Ok(PlanItem::MoveConvoyTo { convoy: 2, steps: 0, .. })));
        assert!(parse_item(&json!({"move_convoy_to": {"hex": [5, 6]}})).is_err());
        assert!(parse_item(&json!({"move_stack": {"from": [1]}})).is_err());
    }

    /// The Italian opening, at the Axis player's first Movement & Combat phase.
    fn opening() -> GameState {
        let (mut g, _) = cna_replay::scenarios::build("scenario1", 42);
        for _ in 0..200 {
            if g.phase == cna_engine::state::game::Phase::MovementAndCombat && g.active_player == Side::Axis {
                return g;
            }
            g.advance_phase();
        }
        panic!("no Axis movement phase");
    }

    #[test]
    fn a_paced_march_keeps_to_its_allowance_and_a_forecast_changes_nothing() {
        let g = opening();
        let far = HexCoord::new(97, 41);
        let before = serde_json::to_string(&g.units.get(&UnitId(1))).unwrap();
        let mut moved = 0;
        for u in g.units.values().filter(|u| u.nationality.side() == Side::Axis && u.attached_parent.is_none() && u.hex().is_some()) {
            for pace in [0, 10] {
                let r = forecast(&g, Side::Axis, &json!({"items": [{"move_to": {"unit": u.id.0, "hex": [far.col, far.row], "pace": pace}}], "units": [u.id.0]}), 1);
                let lost = u.cohesion as i64 - r["units"][0]["cohesion"].as_i64().unwrap();
                assert!(lost <= pace, "{} lost {lost} cohesion at pace {pace}", u.name);
                moved += (r["units"][0]["at"] != json!([u.hex().unwrap().col, u.hex().unwrap().row])) as u32;
            }
        }
        assert!(moved > 0, "somebody marched");
        assert_eq!(before, serde_json::to_string(&g.units.get(&UnitId(1))).unwrap(), "the real game is untouched");
    }

    #[test]
    fn a_full_destination_is_joined_from_beside_it() {
        // 2 Libyan can't enter Fort Capuzzo (C4020), which 1 Libyan already fills.
        let g = opening();
        let full = g.units[&UnitId(1)].hex().unwrap();
        assert!(!g.stacking_room_for(UnitId(2), full));
        let r = forecast(&g, Side::Axis, &json!({"items": [{"move_to": {"unit": 2, "hex": [full.col, full.row], "pace": 0}}], "units": [2]}), 1);
        assert_eq!(r["results"][0]["arrived"], json!(true), "{r}");
        let at = parse_hex(Some(&r["units"][0]["at"]), "at").unwrap();
        assert_eq!(at.distance(full), 1);
    }

    #[test]
    fn a_combat_forecast_does_not_leak_the_enemys_real_strength() {
        let mut g = opening();
        let foe = g.units.values().find(|u| u.nationality.side() == Side::Commonwealth && u.hex().is_some() && u.total_toe() > 1
            && matches!(u.composition, cna_engine::state::unit::Composition::Organic { .. })).unwrap().id;
        let at = g.units[&foe].hex().unwrap();
        let ask = json!({"items": [], "target": [at.col, at.row]});
        let fresh = forecast(&g, Side::Axis, &ask, 1)["foe_toe"].clone();
        if let cna_engine::state::unit::Composition::Organic { current_toe } = &mut g.units.get_mut(&foe).unwrap().composition {
            *current_toe = 1;
        }
        assert_eq!(fresh, forecast(&g, Side::Axis, &ask, 1)["foe_toe"], "a worn-out unit looks the same as a fresh one");
    }
}
