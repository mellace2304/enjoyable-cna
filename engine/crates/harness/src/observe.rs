//! Per-side, fog-of-war-safe JSON views served to external (LLM) players.
//!
//! Everything here is built from the engine's observation layer (`observe_*`), never from raw
//! enemy state: enemy TOE is reported only when the engine says the viewer knows it (own unit, or
//! revealed by reconnaissance), enemy supply dumps show only that a marker exists, hidden raiders
//! are absent, and dummy flags appear only for the viewer's own minefields.

use cna_engine::reference::units::Side;
use cna_engine::state::command::{Command, CommandError};
use cna_engine::state::game::{date_of, GameState};
use cna_engine::state::map::{section_char_of_col, HexCoord};
use cna_engine::state::unit::{UnitId, UnitLocation};
use serde_json::{json, Value};

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The rulebook hex label (e.g. `A2109`) for an internal coordinate.
pub fn hex_label(h: HexCoord) -> String {
    let section = section_char_of_col(h.col);
    let cc = h.col as i32 - (section as u8 - b'A') as i32 * 33;
    format!("{section}{:02}{:02}", h.row, cc)
}

/// A hex as both the rulebook label and the `[col, row]` coordinate used in command JSON.
pub fn hex_json(h: HexCoord) -> Value {
    json!({ "label": hex_label(h), "coord": [h.col, h.row] })
}

fn location_json(loc: &UnitLocation) -> Value {
    match loc {
        UnitLocation::OnMap(h) => hex_json(*h),
        UnitLocation::OffMap { node, .. } => json!({ "off_map": node }),
    }
}

/// The game date, e.g. "Week 3 of Sep 1940".
pub fn date_label(game: &GameState) -> String {
    let d = date_of(game.game_turn);
    format!("Week {} of {} {}", d.week, MONTHS[(d.month.clamp(1, 12) - 1) as usize], d.year)
}

/// Where the game is and whose turn it is.
/// §20.8 Mandatory Withdrawals the side faces within `horizon` Game-Turns (deadline first): the unit
/// must be in Cairo or Alexandria at ≥75% of its maximum TOE by the end of its deadline Operations
/// Stage, or it is eliminated (and never returns). The player knows this schedule from the OB.
pub fn upcoming_withdrawals(game: &GameState, side: Side, horizon: u32) -> Vec<Value> {
    let depots: Vec<HexCoord> = cna_engine::state::game::CAIRO_HEXES
        .iter()
        .chain(cna_engine::state::game::ALEXANDRIA_HEXES.iter())
        .filter_map(|h| cna_engine::state::map::HexId::parse(h).map(|x| x.to_hex_coord()))
        .collect();
    let mut v: Vec<_> = game
        .units
        .values()
        .filter(|u| u.nationality.side() == side && !u.status.withdrawn && game.effective_hex(u.id).is_some())
        .filter_map(|u| {
            let (gt, st) = u.mandatory_withdrawal?;
            (gt <= game.game_turn + horizon).then_some((gt, st, u))
        })
        .collect();
    v.sort_by_key(|(gt, st, u)| (*gt, *st, u.id.0));
    v.into_iter()
        .map(|(gt, st, u)| {
            let hex = game.effective_hex(u.id);
            let max: u32 = game.unit_max_toe(u.id).unwrap_or(0);
            json!({
                "id": u.id.0,
                "name": u.name,
                "deadline": format!("GT{gt} stage {st}"),
                "hex": hex.map(hex_json),
                "distance_to_nearest_depot": hex.and_then(|h| depots.iter().map(|d| d.distance(h)).min()),
                "at_depot": hex.is_some_and(|h| depots.contains(&h)),
                "toe": u.total_toe(),
                "toe_needed": (3 * max).div_ceil(4),
            })
        })
        .collect()
}

pub fn status(game: &GameState, side: Side, in_window: bool) -> Value {
    json!({
        "you_are": format!("{side:?}"),
        "game_turn": game.game_turn,
        "date": date_label(game),
        "operations_stage": game.operations_stage,
        "phase": format!("{:?}", game.phase),
        "acting_side": format!("{:?}", game.active_player),
        "your_window_is_open": in_window,
        "weather": format!("{:?}", game.weather),
        "window": game.decision_window_key(),
    })
}

/// Observation filter (all optional).
#[derive(Debug, Clone, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct ObserveFilter {
    /// Only include things within `radius` hexes of this `[col, row]` coordinate.
    pub near: Option<[i16; 2]>,
    /// Radius for `near` (default 6).
    pub radius: Option<u32>,
    /// Sections to include: any of `own_units`, `enemy_units`, `supply_dumps`, `minefields`,
    /// `raiders`. Default: all.
    pub include: Option<Vec<String>>,
    /// Only these own unit ids (implies full detail for them).
    pub units: Option<Vec<u32>>,
    /// Full per-unit detail (default false = compact one-line-per-unit form).
    pub detail: Option<bool>,
}

impl ObserveFilter {
    fn wants(&self, section: &str) -> bool {
        self.include.as_ref().map_or(true, |v| v.iter().any(|s| s == section))
    }
    fn in_range(&self, h: Option<HexCoord>) -> bool {
        match (self.near, h) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some([c, r]), Some(h)) => HexCoord::new(c, r).distance(h) <= self.radius.unwrap_or(6),
        }
    }
}

/// The side's observation of the board.
pub fn observation(game: &GameState, side: Side, f: &ObserveFilter) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("status".into(), status(game, side, true));
    let views = game.observe_units(side);
    if f.wants("own_units") {
        // Legal actions per own unit right now (only meaningful inside this side's window).
        let legal = if game.active_player == side { game.legal_commands(side) } else { Vec::new() };
        let own: Vec<Value> = views
            .iter()
            .filter(|v| v.friendly)
            .filter(|v| f.in_range(game.effective_hex(v.id)))
            .filter(|v| f.units.as_ref().map_or(true, |ids| ids.contains(&v.id.0)))
            .filter_map(|v| {
                let n = legal.iter().filter(|c| command_mentions_unit(c, v.id.0)).count();
                let legal_now = (game.active_player == side).then_some(n);
                if f.detail.unwrap_or(false) || f.units.is_some() {
                    own_unit_json(game, v.id, legal_now)
                } else {
                    own_unit_compact(game, v.id, legal_now)
                }
            })
            .collect();
        out.insert("own_units".into(), Value::Array(own));
    }
    if f.wants("enemy_units") {
        let enemy: Vec<Value> = views
            .iter()
            .filter(|v| !v.friendly && v.hex.is_some())
            .filter(|v| f.in_range(v.hex))
            .map(|v| {
                json!({
                    "id": v.id.0,
                    "name": v.name,
                    "nationality": format!("{:?}", v.nationality),
                    "size": format!("{:?}", v.org_size),
                    "is_hq": v.is_hq,
                    "hex": v.hex.map(hex_json),
                    // Only present when known to the viewer (§42.27 recon) — otherwise hidden.
                    "toe_strength": v.strength,
                })
            })
            .collect();
        out.insert("enemy_units".into(), Value::Array(enemy));
    }
    if f.wants("supply_dumps") {
        let dumps: Vec<Value> = game
            .observe_supply_dumps(side)
            .into_iter()
            .filter(|d| f.in_range(d.location.hex()))
            .map(|d| {
                json!({
                    "friendly": d.friendly,
                    "location": location_json(&d.location),
                    // §57: a base's nominal contents are meaningless — it supplies any amount.
                    "contents": if d.unlimited == Some(true) {
                        Some(json!("unlimited (Cairo/Alexandria base, §57): any amount of fuel, ammo, stores and water"))
                    } else {
                        d.contents.map(|c| json!({"fuel": c.fuel, "ammo": c.ammo, "stores": c.stores, "water": c.water}))
                    },
                    "dummy": d.dummy,
                })
            })
            .collect();
        out.insert("supply_dumps".into(), Value::Array(dumps));
    }
    if f.wants("minefields") {
        let mf: Vec<Value> = game
            .observe_minefields(side)
            .into_iter()
            .filter(|m| f.in_range(Some(m.hex)))
            .map(|m| json!({"hex": hex_json(m.hex), "friendly": m.friendly, "dummy": m.dummy}))
            .collect();
        out.insert("minefields".into(), Value::Array(mf));
    }
    if f.wants("raiders") {
        let r: Vec<Value> = game
            .observe_raiders(side)
            .into_iter()
            .filter(|r| r.hex.is_some() && f.in_range(r.hex))
            .map(|r| json!({"kind": format!("{:?}", r.kind), "friendly": r.friendly, "hex": r.hex.map(hex_json)}))
            .collect();
        out.insert("raiders".into(), Value::Array(r));
    }
    Value::Object(out)
}

fn is_vehicle_unit(game: &GameState, id: UnitId) -> bool {
    game.units.get(&id).is_some_and(|u| {
        matches!(u.composition, cna_engine::state::unit::Composition::Weapons { .. })
            || u.trucks.light + u.trucks.medium + u.trucks.heavy > 0
    })
}

/// Why an own unit may be unable to act, citing the rule — the facts a player needs to explain an
/// empty or short legal-action list. `legal_now` = its legal-action count (when in its window).
pub fn unit_blockers(game: &GameState, id: UnitId, legal_now: Option<usize>) -> Vec<String> {
    let Some(u) = game.units.get(&id) else { return Vec::new() };
    let mut b = Vec::new();
    if u.status.pinned {
        b.push("Pinned by barrage — may not move, fire anti-armor or close-assault this Combat Segment (§12.44).".to_string());
    }
    if u.status.air_pinned {
        b.push("Pinned by air bombing until the end of this Operations Stage (§41.9) — in your own portion: half CPA, may not \
                enter or leave an enemy ZOC, no barrage/assault; in the enemy's portion: no voluntary move or combat."
            .to_string());
    }
    if u.cohesion <= -26 {
        b.push("Disorganized (cohesion ≤ −26) — may not move or attack (§6.26).".into());
    }
    if u.stages_without_water > 0 {
        if is_vehicle_unit(game, id) {
            b.push("OUT OF WATER — vehicles (tanks, trucks, motorized units) may not move or close-assault (§52.51).".into());
        } else {
            b.push("OUT OF WATER — may not exceed CPA or close-assault; loses 1 TOE each further stage without water (§52.5).".into());
        }
    }
    if game.unit_is_motorized(id) && u.fuel == 0 && game.unit_fuel_capacity(id) > 0 {
        b.push("Out of fuel — no motorized movement or offensive close assault (§49).".into());
    }
    if matches!(u.composition, cna_engine::state::unit::Composition::Weapons { .. }) && u.ammo == 0 {
        b.push("Out of ammunition — cannot fire (§50).".into());
    }
    if let Some(cpa) = game.effective_cpa(id) {
        if u.cp_expended.0 >= cpa * 10 {
            b.push("CPA fully spent this stage — further action costs cohesion.".into());
        }
    }
    if matches!(u.reserve, cna_engine::state::unit::ReserveStatus::ReserveII) {
        b.push("In Reserve II — may not move (§18.22).".into());
    }
    if game.half_rations.contains(&id) {
        b.push("On half rations — may not exceed CPA or enter an enemy ZOC (§51.23).".into());
    }
    if game.no_pasta.contains(&id) {
        b.push("Missed its Pasta Point — may not exceed CPA (§52.6).".into());
    }
    if legal_now == Some(0) && b.is_empty() {
        b.push("No legal action right now (terrain, ZOC, stacking, or no target in range).".into());
    }
    b
}

/// A player-facing explanation of an engine rejection — what blocked it, the rule, and the way
/// out — for the commands where the error name alone isn't actionable.
pub fn explain_rejection(game: &GameState, cmd: &Command, err: &CommandError) -> Option<String> {
    if let (Command::NavalTransferTroops { unit, to_port }, CommandError::PortTransferUnavailable) = (cmd, err) {
        return Some(explain_port_transfer(game, *unit, to_port));
    }
    // A counter that carries attached units (a formation HQ, a brigade) moves as one: name the
    // members that are actually short, and the way out (detach them, or supply them).
    if let (Command::MoveStep { unit, .. } | Command::FormationMove { formation: unit, .. }, CommandError::InsufficientFuel | CommandError::NoWater) = (cmd, err) {
        if let Some(why) = explain_formation_block(game, *unit, err) {
            return Some(why);
        }
    }
    // A Pin refusal on a multi-unit attack: name the attackers that are pinned (and how), since the
    // target hex having just been barraged is not what the error is about.
    if let (Command::CloseAssault { attackers, .. } | Command::Barrage { attackers, .. }, CommandError::Pinned) = (cmd, err) {
        let pinned: Vec<String> = attackers
            .iter()
            .filter(|a| game.is_pinned(**a))
            .filter_map(|a| game.units.get(a).map(|u| format!("{} ({})", u.name, if u.status.air_pinned { "air-bombing Pin, §41.92" } else { "barrage Pin, §12.44" })))
            .collect();
        if !pinned.is_empty() {
            return Some(format!(
                "Your own attacker(s) are Pinned and may not take part: {}. Resubmit without them (a Pin on the *target* never \
                 blocks your attack). An air-bombing Pin lasts until the end of this Operations Stage.",
                pinned.join(", ")
            ));
        }
    }
    if let (Command::Barrage { attackers, .. } | Command::BarrageFacility { barragers: attackers, .. }, CommandError::NoBarrageRating) = (cmd, err) {
        let none: Vec<String> = attackers
            .iter()
            .filter_map(|a| game.units.get(a))
            .filter(|u| u.raw_strength(&game.reference, cna_engine::state::unit::RatingKind::Barrage) <= 0)
            .map(|u| format!("{} (id {})", u.name, u.id.0))
            .collect();
        if !none.is_empty() {
            return Some(format!(
                "These attackers have no Barrage Rating (or no TOE left to fire) and may not barrage (§12.0): {}. Resubmit with \
                 only the artillery — anti-tank, tank and infantry units can't barrage; use them for Anti-Armor or Close Assault.",
                none.join(", ")
            ));
        }
    }
    if let Command::MoveTruckConvoy { convoy, .. } | Command::RefuelConvoy { convoy } | Command::ConvoyDrawWater { convoy } = cmd {
        if let Some(why) = explain_convoy_move(game, *convoy, err) {
            return Some(why);
        }
    }
    if let Command::PlanConvoy { lane, arrival_gt, .. } = cmd {
        if let Some(why) = explain_convoy(game, *lane, *arrival_gt, err) {
            return Some(why);
        }
    }
    // A one-hex step aimed at a non-adjacent hex: list the actual neighbours (column parity makes
    // hand-plotted offset steps easy to get wrong) and point at the routing plan item.
    if let (Command::MoveStep { unit, to, .. } | Command::FormationMove { formation: unit, to, .. }, CommandError::NotAdjacent) = (cmd, err) {
        if let Some(from) = game.effective_hex(*unit) {
            let ns: Vec<String> = game.map.neighbors(from).map(|n| format!("[{},{}]", n.col, n.row)).collect();
            return Some(format!(
                "[{},{}] is not adjacent to the unit's hex [{},{}]; its neighbours are {}. A MoveStep/FormationMove takes one \
                 adjacent hex, and a plan stops at the first failing step — for a longer move use the move_to {{unit, hex}} plan item \
                 (for an HQ carrying attached units it moves the whole formation), which routes hex by hex.",
                to.col, to.row, from.col, from.row, ns.join(", ")
            ));
        }
    }
    let (unit, dest) = match cmd {
        Command::MoveStep { unit, to, .. } => (Some(*unit), Some(*to)),
        Command::FormationMove { formation, to, .. } => (Some(*formation), Some(*to)),
        Command::NavalTransferTroops { unit, to_port } => (Some(*unit), game.port_hex(to_port)),
        _ => (None, None),
    };
    explain_error(game, unit, dest, err)
}

/// §30.52/§30.54/§55.11: which port limit stopped a sea transfer.
fn explain_port_transfer(game: &GameState, unit: UnitId, to_port: &str) -> String {
    let origin = game.effective_hex(unit).and_then(|h| game.ports.keys().find(|n| game.port_hex(n) == Some(h)).cloned());
    let used: Vec<&str> = [origin.as_deref(), Some(to_port)]
        .into_iter()
        .flatten()
        .filter(|p| game.ports_transferred_this_stage.contains(*p))
        .collect();
    let route = origin.clone().map(|o| (o, to_port.to_string()));
    let loaded = route.as_ref().and_then(|r| game.port_transfer_load.get(r)).copied();
    if !used.is_empty() && loaded.is_none() {
        return format!(
            "{} already made its one troop transfer this Operations Stage, on another route (§30.52: one transfer per port per \
             stage, at either end). More units may join that same transfer (same origin and destination) up to the port \
             capacity; otherwise try another pair of ports, or wait for the next stage.",
            used.join(" and ")
        );
    }
    let sp = game.effective_stacking_points(unit);
    if let Some(l) = loaded {
        let dest_in = game.ports.get(to_port).and_then(|p| p.stacking_in).unwrap_or(0);
        let out = origin.as_ref().and_then(|o| game.ports.get(o)).and_then(|p| p.stacking_out).unwrap_or(0);
        return format!(
            "This stage's transfer to {to_port} already carries {l} Stacking Points; this unit's {sp} more would exceed the Port \
             Personnel Capacity (§30.54: {to_port} takes in {dest_in}, the origin sends out {out}). Ship it next stage."
        );
    }
    let dest_in = game.ports.get(to_port).and_then(|p| p.stacking_in).unwrap_or(0);
    if dest_in == 0 {
        return format!("{to_port} is a minor port and cannot land troops (§55.11). Pick a major port.");
    }
    let out = origin.as_ref().and_then(|o| game.ports.get(o)).and_then(|p| p.stacking_out).unwrap_or(0);
    format!(
        "Port Personnel Capacity (§30.54): the unit is {sp} Stacking Points; {to_port} can take in {dest_in} and {} can send out {out} \
         per stage. Ship a smaller unit (e.g. detach battalions) instead.",
        origin.as_deref().unwrap_or("the origin port")
    )
}

/// For a counter with attached units refused for fuel or water: which members are short, and how
/// to get the rest moving (§19.43 detach, §49.16 / §52 supply in the hex). `None` for a lone unit.
fn explain_formation_block(game: &GameState, root: UnitId, err: &CommandError) -> Option<String> {
    let members = game.formation_members(root);
    if members.len() <= 1 {
        return None;
    }
    let name = |id: UnitId| game.units.get(&id).map(|u| u.name.clone()).unwrap_or_default();
    let short: Vec<String> = members
        .iter()
        .copied()
        .filter(|&id| {
            let Some(u) = game.units.get(&id) else { return false };
            match err {
                CommandError::NoWater => u.stages_without_water > 0 && is_vehicle_unit(game, id),
                _ => game.unit_fuel_capacity(id) > 0 && u.fuel == 0,
            }
        })
        .map(name)
        .collect();
    let what = if matches!(err, CommandError::NoWater) { "without water (vehicles may not move, §52.51)" } else { "out of fuel (§49.13)" };
    let list = if short.is_empty() {
        "the formation's combined fuel in tanks and in this hex's dumps doesn't cover the move".to_string()
    } else {
        let n = short.len();
        let shown: Vec<String> = short.into_iter().take(6).collect();
        format!("{n} member(s) {what}: {}{}", shown.join(", "), if n > 6 { ", …" } else { "" })
    };
    Some(format!(
        "{} moves as one counter with its {} attached unit(s), so every member must be able to move. {list}. \
         Options: DetachUnit those members in the Organization phase (§19.43) and move the rest — detached leg infantry can \
         walk (NonMotorized) without fuel; or supply them in this hex first (RefuelUnit from a dump, water from a well/dump, \
         or truck fuel/water in with a convoy).",
        name(root),
        members.len() - 1
    ))
}

/// Why a free truck convoy can't make a step (§8.98, §10.29, §49.18, §52.42).
fn explain_convoy_move(game: &GameState, convoy: usize, err: &CommandError) -> Option<String> {
    use CommandError as E;
    let c = game.truck_convoys.get(convoy)?;
    let tp = c.trucks.light + c.trucks.medium + c.trucks.heavy;
    let at = hex_label(c.hex);
    Some(match err {
        E::TruckConvoyCannotMove => "A convoy moves one adjacent hex per command; chain several MoveTruckConvoy steps.".into(),
        E::TruckConvoyEnemyZoc => "Convoys may not enter an enemy Zone of Control unless a friendly unit already holds the hex (§10.29).".into(),
        E::TruckConvoyTerrainProhibited => "That hex/hexside is closed to motor vehicles (§8.37; salt marsh only along a track, §8.44). Go around, or along a road/track.".into(),
        E::TruckConvoyCpaExhausted => format!(
            "The convoy has used {} of its {} CP this Truck Convoy Phase (§8.98); it moves again next stage.",
            c.cpa_used / 10, game.truck_convoy_cpa(c) / 10
        ),
        E::InsufficientFuel => format!(
            "Its {tp} Truck Points burn {tp} Fuel per 5 CP moved (§49.13), paid from its own tanks ({} of {}), then a fuel source in \
             its hex (dumps at {at} hold {}), then its Fuel cargo ({}) (§49.16/§49.18). RefuelConvoy fills the tanks where fuel is; \
             keep enough in the tanks for the return trip.",
            c.tank_fuel, game.convoy_tank_capacity(c),
            game.available_commodity_at(c.hex, c.side, cna_engine::state::game::Commodity::Fuel), c.cargo.fuel
        ),
        E::ConvoyTankFull => format!("The convoy's tanks are already full ({} Fuel, §49.14).", c.tank_fuel),
        E::NoCargoRoom => "The convoy's trucks have no room left for Water (§54.2: one commodity per Truck Point) — unload something first.".into(),
        E::NoWater => format!(
            "Its {tp} Truck Points need {tp} Water (double when hot) for a stage they move (§52.42) and vehicles without water may not move \
             (§52.51). It carries {} Water; {at} has no well and its dumps hold {}. Load water at a dump or start from a well.",
            c.cargo.water, game.available_commodity_at(c.hex, c.side, cna_engine::state::game::Commodity::Water)
        ),
        _ => return None,
    })
}

/// The §56 reason behind a convoy-planning rejection.
fn explain_convoy(game: &GameState, lane: u8, arrival_gt: u32, err: &CommandError) -> Option<String> {
    use CommandError as E;
    let dest = game.reference.shipping_lanes.as_ref().and_then(|c| c.lane(lane)).map(|l| l.destination.clone());
    Some(match err {
        E::ConvoyWrongDestination => format!(
            "Lane {lane} runs only to {} (§56.11/§56.12 — the lane fixes the destination). Only the ports in get_overview \
             axis_shipping.lanes take naval convoys; smaller ports (e.g. Bardia, Derna, Sollum) are reached by truck or coastal shipping.",
            dest.unwrap_or_else(|| "its own port".into())
        ),
        E::ConvoyBadArrival => format!(
            "Convoys are planned for the next Game-Turn (GT{}), or the one after (§56.21); GT{arrival_gt} is not plannable now.",
            game.game_turn + 1
        ),
        E::ConvoyLaneClosed => format!("Lane {lane} is not open on GT{arrival_gt} (§56.14: the Greece lanes 4/5 open from May II 1941)."),
        E::ConvoyOverTonnage => format!(
            "GT{arrival_gt}'s rolled allowance is {} tons and {} are already booked (convoys + replacement lift, §56.21/§20.62). Ship less.",
            game.axis_shipping_rolled.get(&arrival_gt).copied().unwrap_or(0),
            game.axis_shipping_committed(arrival_gt)
        ),
        E::ConvoyLaneTaken => format!("Lane {lane} already carries a convoy on GT{arrival_gt} (§56.12: one convoy per lane per turn). Add the cargo to another lane."),
        E::ConvoyPortHostile => format!("{} is held by the Commonwealth (§56.15) — no convoy can be planned there.", dest.unwrap_or_else(|| "The port".into())),
        _ => return None,
    })
}

/// See [`explain_rejection`]; `unit`/`dest` are the mover and the hex it would end in.
pub fn explain_error(game: &GameState, unit: Option<UnitId>, dest: Option<HexCoord>, err: &CommandError) -> Option<String> {
    use CommandError as E;
    Some(match err {
        E::StackingLimitExceeded => {
            let (u, h) = (unit?, dest?);
            let name = game.units.get(&u).map(|x| x.name.as_str()).unwrap_or("this unit");
            let sp = game.effective_stacking_points(u);
            let here = game.hex_stacking_points(h);
            match game.hex_stacking_limit(h) {
                Some(limit) if here + sp > limit => format!(
                    "{} already holds {here} of its {limit} Stacking Points ({:?} terrain, §8.37) and {name} counts {sp} \
                     (§9.4 — a division with its brigades attached counts 5, §9.13). Units may not end movement over the \
                     limit (§9.31). Options: detach brigades/battalions in the Organization phase and move them separately, \
                     move units out of that hex first, or stop in a neighbouring hex.",
                    hex_label(h),
                    game.map.terrain(h).unwrap_or(cna_engine::reference::terrain::HexTerrain::Clear),
                ),
                _ => "At most five independent 0-Stacking-Point companies/batteries may share a hex outside a Major City \
                      (§9.25). Attach it to a parent or use another hex."
                    .into(),
            }
        }
        E::InsufficientFuel => "Not enough Fuel in the unit's tanks (or a dump in its hex) to pay for this move (§49.13). \
                                Refuel from a dump in its hex in the Organization phase, or move NonMotorized."
            .into(),
        E::NoWater => "Out of water: vehicles may not move (§52.51); infantry may not exceed their CPA (§52.52). Get water \
                       from a well, oasis, major city or water pipeline/railroad hex, or by truck."
            .into(),
        E::ZocToZoc => "May not move directly from one enemy Zone of Control hex into another (§10).".into(),
        E::RailMoveFailed => "Rail move refused (§8.72–8.75 / §54.3): the line must be finished and clear of enemy ZOC/units from start to \
                             destination; a unit must start on a rail hex having spent no CP this stage, ≤ 2 Stacking Points, with room \
                             at the destination; the Commonwealth may rail only ONE stack or shipment per direction per stage (§8.74/§54.32); \
                             supplies need a friendly dump at the start hex (water is never railed, §54.33).".into(),
        E::NotAdjacent => "MoveStep / FormationMove / Barrage-range orders take ONE adjacent hex per command (or the target must be adjacent). \
                           For a longer move use the move_to {unit, hex} plan item (it routes hex by hex), or move_stack. \
                           MergeConvoy needs both convoys in the SAME hex — a convoy already merged away is an empty husk; re-observe before merging again.".into(),
        E::SgsuCannotMove => "An SGSU moves one adjacent hex per MoveSgsu, in the Truck Convoy phase, never into an enemy-occupied hex (§35.12).".into(),
        E::SgsuCpaExhausted => "The SGSU lacks the Capability Points left this stage (CPA 25 for Commonwealth SGSUs; off-map legs cost the \
                                §36.53 distance as CP). Continue next stage."
            .into(),
        E::PlanesNeedRefit => "No plane is refitted-but-unready: RefitSquadron first (§38.3; flying uses up a refit, §37.15). An SGSU \
                               that is unsupplied (no fuel/water/stores at its base, §35.14) can't refit."
            .into(),
        E::NothingToRepair => "Nothing of that kind is broken down there — a field repair needs broken-down trucks/tanks/recce to fix (§22).".into(),
        E::RepairBlockedByWeather => "No field repairs in a Rainstorm or Sandstorm hex (§22.13d); try again next Repair Phase.".into(),
        E::SquadronAtReadyCapacity => "The squadron already keeps as many planes ready as it can (§35.23 ready capacity); the rest stay in reserve.".into(),
        E::NoWellHere => "There is no well in that hex (§52.11): water is drawn only at a major city, village, bir, oasis or water pipeline \
                          (Commonwealth: also any railroad hex). Move the trucks to one first.".into(),
        E::WellDepleted => "That well is depleted (§52.14) until a rainstorm replenishes it (§52.15). Try another well.".into(),
        E::WellPoisoned => "That well is poisoned (§52.16); a unit may try to sweeten it (SweetenWell, §52.17).".into(),
        E::AlreadyDrewWater => "These trucks already drew water this Operations Stage (one draw per stage).".into(),
        E::DumpConstructionIllegal => "ConstructSupplyDump (§24.9): the builder must be in that hex, a real dump needs a unit with at \
                                        least 1 TOE Strength Point, a hex holds one dump designation per side (no dummy where you \
                                        already have a dump or loose supplies), and an existing constructed dump needs no rebuilding \
                                        unless loose supplies lie there to fold in.".into(),
        E::NoConstructedDump => "Convoys load only from a constructed Supply Dump (§24.9); supplies merely dropped in a hex are loose and \
                                 cannot be loaded by trucks in convoy. Build a dump there (ConstructSupplyDump: a co-located unit, 3 CP and \
                                 20 Stores) or load at an existing dump/base.".into(),
        E::NoCargoRoom => "No room on the trucks for more Water (§54.2: one commodity per Truck Point) — unload something first.".into(),
        E::NotYourUnit => "That unit / squadron / convoy / raider / pool belongs to the other side — you may only command your own forces.".into(),
        E::SgsuAlreadyRebased => "A squadron changes base (enters, leaves or switches an off-map field) at most once per Operations Stage.".into(),
        E::SgsuNotAtEntryHex => "Off-map air facilities are entered and left through their §36.53 entry hex (E1833 Fayid/Deversoir/Kabrit, \
                                 E3433 Abu Seier/Ismailia, E4033 Port Said, E0127 Ethiopia): drive the SGSU there first (MoveSgsu)."
            .into(),
        E::MustStopInZoc => "The unit entered an enemy Zone of Control this stage and must stop (§8.14).".into(),
        E::Pinned => "Pinned. A barrage Pin (§12.44) stops movement and anti-armor/close assault until the end of that Combat \
                      Segment. An air-bombing Pin (§41.9) lasts until the end of the Operations Stage: in your own portion the \
                      unit (or formation) may use only half its CPA, may not enter or leave an enemy ZOC, and may not barrage or \
                      assault; in the enemy's portion it may not move or fight voluntarily."
            .into(),
        E::Disorganized => "Disorganized (cohesion ≤ −26) — may not move voluntarily (§6.26).".into(),
        E::NoBarrageRating => "Only units with a Barrage Rating may Barrage (§12.0) — artillery, and the few HQ/combat units \
                               that carry guns with one. Tanks, anti-tank guns and infantry have none: drop them from the \
                               attackers (the legal list offers the eligible group). A unit at 0 TOE cannot fire either.".into(),
        E::InReserve => "In Reserve — release it first (§18.2).".into(),
        E::HalfRation => "On half rations — may not exceed its CPA or enter an enemy ZOC (§51.23).".into(),
        E::NoPasta => "Missed its Pasta Point — may not exceed its CPA (§52.6).".into(),
        E::CpaCeilingExceeded => "Non-motorized units may never spend more than 150% of their CPA in a stage (§8.17).".into(),
        E::ProhibitedTerrain => "The hex or hexside is prohibited for this unit — enemy-occupied (§8.13), prohibited terrain \
                                 for its movement type (§8.37), or a salt marsh off a track for vehicles (§8.44)."
            .into(),
        _ => return None,
    })
}

/// One-line form of an own unit (the default): enough to plan with; ask for `detail` or `units`
/// for the full record.
fn own_unit_compact(game: &GameState, id: UnitId, legal_now: Option<usize>) -> Option<Value> {
    let u = game.units.get(&id)?;
    let hex = game.effective_hex(id)?;
    let flags: Vec<&str> = [
        (u.stages_without_water > 0, "NO_WATER"),
        (game.unit_is_motorized(id) && u.fuel == 0 && game.unit_fuel_capacity(id) > 0, "NO_FUEL"),
        (matches!(u.composition, cna_engine::state::unit::Composition::Weapons { .. }) && u.ammo == 0, "NO_AMMO"),
        (u.status.pinned, "PINNED"),
        (u.status.air_pinned, "AIR_PINNED"),
        (u.cohesion <= -26, "DISORGANIZED"),
        (u.status.in_contact, "IN_CONTACT"),
        (u.status.engaged, "ENGAGED"),
        (u.attached_parent.is_some(), "ATTACHED"),
    ]
    .into_iter()
    .filter_map(|(on, f)| on.then_some(f))
    .collect();
    Some(json!({
        "id": id.0,
        "name": u.name,
        "hex": [hex.col, hex.row],
        "toe": u.total_toe(),
        "coh": u.cohesion,
        "cp": format!("{}/{}", u.cp_expended.0 / 10, game.effective_cpa(id).unwrap_or(0)),
        "fuel": u.fuel,
        "ammo": u.ammo,
        "flags": flags,
        "legal": legal_now,
    }))
}

/// Root of a unit's organizational chain (its top HQ), for formation grouping.
fn formation_root(game: &GameState, id: UnitId) -> UnitId {
    let mut cur = id;
    for _ in 0..16 {
        match game.units.get(&cur).and_then(|u| u.assigned_parent.or(u.attached_parent)) {
            Some(p) => cur = p,
            None => break,
        }
    }
    cur
}

/// Theatre-level summary for large scenarios: own stacks, formations, supply problems, enemy
/// contacts by hex, and own dumps — a few KB instead of the full unit list.
/// §56.21/§55.3 (Axis): the rolled Shipping Tonnage allowance for the plannable Game-Turns against
/// what is already booked, and each port's landing capacity — so convoy plans use the allowance.
fn axis_shipping(game: &GameState, side: Side) -> Value {
    if side != Side::Axis {
        return Value::Null;
    }
    let turns: Vec<Value> = [game.game_turn + 1, game.game_turn + 2]
        .iter()
        .map(|&gt| {
            json!({"arrival_gt": gt,
                   "allowance_tons": game.axis_shipping_rolled.get(&gt).copied().map_or(json!("not yet rolled"), |t| json!(t)),
                   "booked_tons": game.axis_shipping_committed(gt)})
        })
        .collect();
    let mut ports: Vec<(String, Value)> = game
        .ports
        .iter()
        .map(|(name, p)| (name.clone(), json!({"port": name, "efficiency": p.efficiency, "max_efficiency": p.max_efficiency,
                                               "can_land_tons_this_turn": p.available_tonnage()})))
        .collect();
    ports.sort_by(|a, b| a.0.cmp(&b.0));
    // §56.11/§56.18: each lane fixes its destination port — only these ports take naval convoys.
    let lanes: Vec<Value> = game
        .reference
        .shipping_lanes
        .as_ref()
        .map(|c| c.lanes.iter().map(|l| json!({"lane": l.nr, "to": l.destination})).collect())
        .unwrap_or_default();
    json!({"turns": turns, "lanes": lanes, "ports": ports.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
           "note": "Each Game-Turn the Axis may ship up to its rolled allowance (§56.21) — usually thousands of tons. The PlanConvoy \
                    entries in list_legal_actions are only small templates: submit your own PlanConvoy command with the tonnages you \
                    want (fuel_tons/ammo_tons/stores_tons), within the allowance and what each port can land in a Game-Turn \
                    (can_land_tons_this_turn)."})
}

/// §10.31–§10.36: in this side's Movement & Combat phase, the combat units that will be forced to
/// fall back three hexes (or surrender, if they can't) when the phase ends, unless the listed enemy
/// hex is Close-Assaulted or Holding-Off Barraged first (or they leave the ZOC).
fn zoc_obligations(game: &GameState, side: Side) -> Value {
    use cna_engine::state::game::Phase;
    if game.phase != Phase::MovementAndCombat || game.active_player != side {
        return json!({"note": "Checked in your Movement & Combat phase (§10.31): units ending it in an enemy ZOC must assault or barrage that hex."});
    }
    let list: Vec<Value> = game
        .holding_off_obligations(side)
        .into_iter()
        .take(25)
        .map(|(u, h)| {
            json!({"unit": u.0, "name": game.units.get(&u).map(|x| x.name.clone()),
                   "at": game.effective_hex(u).map(hex_json), "unattacked_enemy_hex": hex_json(h)})
        })
        .collect();
    json!({"count": list.len(), "units": list,
           "note": "If this phase ends with these units still in that enemy ZOC and the hex neither Close-Assaulted nor Barraged \
                    this stage (by any unit), each must fall back three hexes with +3 Disorganization — and SURRENDERS if no \
                    ZOC-free path exists (§10.31–10.36). Assault, barrage (Holding Off, §10.34), or move them out first."})
}

/// The side's free truck convoys (§53): trucks, tanks vs cargo fuel (§49.14 — tank fuel moves the
/// convoy; cargo fuel is for delivery but may also be burned, §49.18), cargo and CP used, flagging any
/// that cannot move from where they are.
fn convoy_overview(game: &GameState, side: Side) -> Value {
    use cna_engine::state::game::Commodity;
    let list: Vec<Value> = game
        .truck_convoys
        .iter()
        .enumerate()
        .filter(|(_, c)| c.side == side && c.trucks.light + c.trucks.medium + c.trucks.heavy + c.trucks_broken.light + c.trucks_broken.medium + c.trucks_broken.heavy > 0)
        .map(|(i, c)| {
            let tp = c.trucks.light + c.trucks.medium + c.trucks.heavy;
            let here = game.available_commodity_at(c.hex, side, Commodity::Fuel);
            let stranded = tp > 0 && c.tank_fuel == 0 && c.cargo.fuel == 0 && here == 0;
            // §52.42/§52.51: trucks need 1 Water per Truck Point (2 when hot) in a stage they move,
            // from a well in the hex, their cargo or a dump there — with none, they cannot move.
            let hot = game.weather_at(c.hex) == cna_engine::state::game::Weather::Hot;
            let water_need = tp * if hot { 2 } else { 1 };
            let well = game.hex_water_source_for(c.hex, side).is_some();
            let water_here = game.available_commodity_at(c.hex, side, Commodity::Water);
            let dry = tp > 0 && !well && c.cargo.water < water_need && water_here.saturating_add(c.cargo.water) < water_need;
            let mut v = json!({
                "convoy": i, "at": hex_json(c.hex),
                "trucks": {"light": c.trucks.light, "medium": c.trucks.medium, "heavy": c.trucks.heavy,
                           "broken_down": c.trucks_broken.light + c.trucks_broken.medium + c.trucks_broken.heavy},
                "tank_fuel": c.tank_fuel, "tank_capacity": game.convoy_tank_capacity(c),
                "cargo": {"fuel": c.cargo.fuel, "ammo": c.cargo.ammo, "stores": c.cargo.stores, "water": c.cargo.water},
                "cp_used": c.cpa_used / 10, "cpa": game.truck_convoy_cpa(c) / 10,
            });
            v["water_per_stage_moving"] = json!(water_need);
            if stranded {
                v["stranded"] = json!("no fuel in its tanks, its cargo or its hex — fuel must be brought to it");
            } else if dry {
                v["stranded"] = json!("not enough water for its own trucks here (no well) — it cannot move until water is brought to it");
            }
            v
        })
        .collect();
    json!({"count": list.len(), "convoys": list,
           "note": "A convoy moves on its own tanks (one stage of full-CPA driving), then fuel at a source in its hex, then its fuel cargo. \
                    RefuelConvoy (Organization / Truck Convoy phase) fills the tanks from a dump or its cargo; unloading cargo never empties the tanks. \
                    Trucks need Water each stage they move: ConvoyDrawWater / TrucksDrawWater fill them at a well (major city, oasis, pipeline, \
                    CW railroad: as much as they carry; village/bir: a die roll). Always keep enough water ON the convoy for its own \
                    trucks (water_per_stage_moving, every stage it moves) to get back to a well — a convoy that unloads all its water \
                    away from a well is stuck. A convoy too big to move on what it has can SplitConvoy {convoy, light, medium, heavy} \
                    (the new convoy's tanks are filled FIRST from the convoy's tank fuel — §49.17 siphoning, 3 CP — and it takes a pro-rata share of cargo) and send the part it can fuel/water for help; \
                    MergeConvoy {from, into} rejoins convoys in the same hex."})
}

pub fn overview(game: &GameState, side: Side) -> Value {
    use std::collections::BTreeMap;
    let views = game.observe_units(side);
    let own: Vec<UnitId> = views
        .iter()
        .filter(|v| v.friendly)
        .map(|v| v.id)
        .filter(|id| game.effective_hex(*id).is_some())
        .collect();
    // Supply / status problems.
    let mut problems: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for &id in &own {
        let u = &game.units[&id];
        let mut push = |k: &'static str| problems.entry(k).or_default().push(format!("{} ({})", u.name, id.0));
        if u.stages_without_water > 0 { push("out_of_water"); }
        if game.unit_is_motorized(id) && u.fuel == 0 && game.unit_fuel_capacity(id) > 0 { push("out_of_fuel"); }
        if matches!(u.composition, cna_engine::state::unit::Composition::Weapons { .. }) && u.ammo == 0 { push("out_of_ammo"); }
        if u.cohesion <= -26 { push("disorganized"); }
        if u.status.pinned { push("pinned"); }
        if u.status.air_pinned { push("air_pinned"); }
        if u.turns_without_stores > 0 { push("short_of_stores"); }
    }
    let problems: BTreeMap<&str, Value> = problems
        .into_iter()
        .map(|(k, v)| (k, json!({"count": v.len(), "units": v.iter().take(12).collect::<Vec<_>>()})))
        .collect();
    // Own stacks by hex.
    let mut stacks: BTreeMap<(i16, i16), Vec<UnitId>> = BTreeMap::new();
    for &id in &own {
        let h = game.effective_hex(id).unwrap();
        stacks.entry((h.col, h.row)).or_default().push(id);
    }
    let mut stack_list: Vec<Value> = stacks
        .iter()
        .map(|(&(c, r), ids)| {
            let toe: u32 = ids.iter().map(|i| game.units[i].total_toe()).sum();
            let contact = ids.iter().any(|i| game.units[i].status.in_contact || game.units[i].status.engaged);
            let names: Vec<&str> = ids.iter().take(4).map(|i| game.units[i].name.as_str()).collect();
            json!({"hex": hex_label(HexCoord::new(c, r)), "coord": [c, r], "units": ids.len(), "toe": toe,
                   "in_contact": contact, "names": names, "more": ids.len().saturating_sub(4)})
        })
        .collect();
    stack_list.sort_by_key(|v| (!v["in_contact"].as_bool().unwrap_or(false), std::cmp::Reverse(v["toe"].as_u64().unwrap_or(0))));
    let stacks_total = stack_list.len();
    stack_list.truncate(60);
    // Formations (top HQ → members).
    let mut forms: BTreeMap<u32, Vec<UnitId>> = BTreeMap::new();
    for &id in &own {
        forms.entry(formation_root(game, id).0).or_default().push(id);
    }
    let mut form_list: Vec<Value> = forms
        .iter()
        .filter(|(_, m)| m.len() > 1)
        .map(|(&root, m)| {
            let toe: u32 = m.iter().map(|i| game.units[i].total_toe()).sum();
            let mut hexes: Vec<String> = m.iter().filter_map(|i| game.effective_hex(*i)).map(hex_label).collect();
            hexes.sort();
            hexes.dedup();
            json!({"hq_id": root, "hq": game.units.get(&UnitId(root)).map(|u| u.name.clone()), "units": m.len(),
                   "toe": toe, "hexes": hexes.iter().take(6).collect::<Vec<_>>(), "hex_count": hexes.len()})
        })
        .collect();
    form_list.sort_by_key(|v| std::cmp::Reverse(v["toe"].as_u64().unwrap_or(0)));
    form_list.truncate(40);
    // Enemy contacts by hex.
    let mut enemy: BTreeMap<(i16, i16), Vec<&cna_engine::state::view::UnitView>> = BTreeMap::new();
    for v in views.iter().filter(|v| !v.friendly) {
        if let Some(h) = v.hex {
            enemy.entry((h.col, h.row)).or_default().push(v);
        }
    }
    let enemy_total: usize = enemy.values().map(|v| v.len()).sum();
    let mut enemy_list: Vec<Value> = enemy
        .iter()
        .map(|(&(c, r), vs)| {
            let names: Vec<&str> = vs.iter().take(3).map(|v| v.name.as_str()).collect();
            let sizes: Vec<String> = vs.iter().map(|v| format!("{:?}", v.org_size)).collect();
            json!({"hex": hex_label(HexCoord::new(c, r)), "coord": [c, r], "units": vs.len(), "names": names, "sizes": sizes})
        })
        .collect();
    enemy_list.sort_by_key(|v| std::cmp::Reverse(v["units"].as_u64().unwrap_or(0)));
    enemy_list.truncate(60);
    // Own real dumps.
    let mut dumps: Vec<Value> = game
        .observe_supply_dumps(side)
        .into_iter()
        .filter(|d| d.friendly && d.dummy != Some(true))
        .filter_map(|d| {
            let c = d.contents?;
            if d.unlimited == Some(true) {
                // §57: listed first — these bases supply any amount of everything.
                return Some(json!({"at": location_json(&d.location), "unlimited": true,
                    "fuel": "unlimited", "ammo": "unlimited", "stores": "unlimited", "water": "unlimited"}));
            }
            Some(json!({"at": location_json(&d.location), "fuel": c.fuel, "ammo": c.ammo, "stores": c.stores, "water": c.water}))
        })
        .collect();
    let total = |v: &Value| -> u64 {
        if v["unlimited"] == json!(true) {
            u64::MAX
        } else {
            ["fuel", "ammo", "stores", "water"].iter().map(|k| v[*k].as_u64().unwrap_or(0)).sum::<u64>()
        }
    };
    dumps.sort_by_key(|v| std::cmp::Reverse(total(v)));
    let dumps_total = dumps.len();
    dumps.truncate(30);
    let total_toe: u32 = own.iter().map(|i| game.units[i].total_toe()).sum();
    json!({
        "status": status(game, side, true),
        "own": {"units_on_map": own.len(), "total_toe": total_toe, "stacks": stacks_total, "formations": forms.len()},
        "problems": problems,
        "stacks": stack_list,
        "formations": form_list,
        "enemy_contacts": {"units_visible": enemy_total, "by_hex": enemy_list},
        "own_dumps": {"count": dumps_total, "largest": dumps},
        "truck_convoys": convoy_overview(game, side),
        "zoc_obligations": zoc_obligations(game, side),
        "axis_shipping": axis_shipping(game, side),
        "air": air_overview(game, side),
        "note": "Lists are capped (contact stacks and largest first). Drill down with get_observation (near / units / detail) and list_legal_actions (unit / kind).",
    })
}

/// The side's air force (§34–§41), compactly: squadrons on the board, the unassigned plane pool,
/// spare SGSU counters, and its air facilities with free capacity. Planes only fly from a deployed
/// SGSU, so this is what a player needs to get an air force into the air.
fn air_overview(game: &GameState, side: Side) -> Value {
    use std::collections::BTreeMap;
    let mut squadrons: Vec<Value> = game
        .sgsus
        .values()
        .filter(|s| s.nationality.side() == side)
        .map(|s| {
            json!({
                "squadron": s.id.0, "designation": s.designation, "class": format!("{:?}", s.class),
                "nationality": format!("{:?}", s.nationality),
                "at": s.location.map(hex_json).or_else(|| s.off_map_box.as_ref().map(|b| json!({"off_map": b}))),
                "planes": s.plane_count(), "ready": s.ready_planes(), "armed": s.armed_planes(), "refitted": s.refitted_planes(),
                "in_transit": s.in_transit(),
            })
        })
        .collect();
    squadrons.sort_by_key(|v| v["squadron"].as_u64().unwrap_or(0));
    // Unassigned planes by type, and spare SGSU counters, for this side's nationalities.
    let mut pool: BTreeMap<String, u32> = BTreeMap::new();
    let mut spare_sgsu = 0;
    for (nat, types) in &game.plane_pool {
        if nat.side() != side {
            continue;
        }
        for (ty, &n) in types {
            if n > 0 {
                *pool.entry(ty.clone()).or_default() += n;
            }
        }
    }
    for (nat, &n) in &game.available_sgsu {
        if nat.side() == side {
            spare_sgsu += n;
        }
    }
    // Air facilities are map/scenario features (no fog): list the usable ones. Whether a given one
    // can actually take a squadron is settled by DeploySgsu's own validation.
    let facilities: Vec<Value> = game
        .air_facilities
        .iter()
        .filter(|f| f.capacity_level > 0)
        .map(|f| {
            let based = game.sgsus.values().filter(|s| s.location == Some(f.hex)).count() as u32;
            json!({"hex": hex_json(f.hex), "kind": format!("{:?}", f.kind), "capacity": f.capacity_level,
                "squadrons_based": based, "free_capacity": f.capacity_level.saturating_sub(based)})
        })
        .collect();
    let pool_total: u32 = pool.values().sum();
    let mut v = json!({
        "squadrons": squadrons,
        "unassigned_planes": {"total": pool_total, "by_type": pool},
        "spare_sgsu_counters": spare_sgsu,
        "air_facilities": facilities,
        "your_recent_missions": game
            .air_results
            .iter()
            .filter(|r| r.side == side)
            .rev()
            .take(12)
            .map(|r| json!({"game_turn": r.game_turn, "stage": r.stage, "result": r.text}))
            .collect::<Vec<_>>(),
    });
    if pool_total > 0 && game.sgsus.values().filter(|s| s.nationality.side() == side).all(|s| s.plane_count() == 0) {
        v["note"] = json!(format!(
            "Your {pool_total} planes are unassigned and cannot fly. In the Organization phase: DeploySgsu (a squadron ground \
             unit) at an air facility, then AssignSquadronPlanes to put planes in it; then ready/arm it and fly missions in the \
             Land Support Air phase (§34.8/§35.1/§38)."
        ));
    }
    v
}

/// Full detail for one of the viewer's own units.
fn own_unit_json(game: &GameState, id: UnitId, legal_now: Option<usize>) -> Option<Value> {
    let u = game.units.get(&id)?;
    let hex = game.effective_hex(id);
    Some(json!({
        "id": id.0,
        "name": u.name,
        "abbr": u.abbr,
        "nationality": format!("{:?}", u.nationality),
        "size": format!("{:?}", u.org_size),
        "type": u.unit_type.as_ref().map(|t| format!("{t:?}")),
        "is_hq": u.is_hq,
        "hex": hex.map(hex_json),
        "attached_to": u.attached_parent.map(|p| p.0),
        "mandatory_withdrawal": u.mandatory_withdrawal.map(|(g, s)| format!(
            "GT{g} stage {s}: be in Cairo/Alexandria at >=75% max TOE by then, or it is eliminated (§20.8)")),
        "toe_strength": u.total_toe(),
        "cohesion": u.cohesion,
        "cpa": game.effective_cpa(id),
        "stacking": game.effective_stacking_points(id),
        "room_here": hex.and_then(|h| game.hex_stacking_limit(h)),
        "cp_spent": u.cp_expended.0 as f64 / 10.0,
        "fuel": u.fuel,
        "ammo": u.ammo,
        "water": u.water,
        "stores_on_hand": u.stores,
        "out_of_water": u.stages_without_water > 0,
        "stages_without_water": u.stages_without_water,
        "turns_without_stores": u.turns_without_stores,
        "motorized": game.unit_is_motorized(id),
        "reserve": format!("{:?}", u.reserve),
        "pinned": u.status.pinned,
        "air_pinned": u.status.air_pinned,
        "in_contact": u.status.in_contact,
        "engaged": u.status.engaged,
        "legal_actions_now": legal_now,
        "blockers": unit_blockers(game, id, legal_now),
    }))
}

/// The top-level variant name of a command (`MoveStep`, `CloseAssault`, …).
pub fn command_kind(cmd: &Command) -> String {
    match serde_json::to_value(cmd) {
        Ok(Value::Object(m)) => m.keys().next().cloned().unwrap_or_default(),
        Ok(Value::String(s)) => s,
        _ => String::new(),
    }
}

/// Whether a command's JSON references unit `id` in one of the usual unit-bearing fields.
pub fn command_mentions_unit(cmd: &Command, id: u32) -> bool {
    const KEYS: [&str; 12] = [
        "unit", "attackers", "barragers", "from_unit", "donor", "receiver", "builder", "parent", "hq",
        "formation", "units", "defenders",
    ];
    fn walk(v: &Value, id: u32, hit: &mut bool) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if KEYS.contains(&k.as_str()) {
                        let found = match x {
                            Value::Number(n) => n.as_u64() == Some(id as u64),
                            Value::Array(a) => a.iter().any(|e| e.as_u64() == Some(id as u64)),
                            _ => false,
                        };
                        if found {
                            *hit = true;
                        }
                    }
                    walk(x, id, hit);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, id, hit)),
            _ => {}
        }
    }
    let mut hit = false;
    if let Ok(v) = serde_json::to_value(cmd) {
        walk(&v, id, &mut hit);
    }
    hit
}

/// Legal-action listing filter / pagination.
#[derive(Debug, Clone, Default, serde::Deserialize, schemars::JsonSchema)]
pub struct LegalFilter {
    /// Only actions involving this unit id.
    pub unit: Option<u32>,
    /// Only actions of this command kind (e.g. `MoveStep`, `CloseAssault`, `RefuelUnit`).
    pub kind: Option<String>,
    /// Pagination offset (default 0).
    pub offset: Option<usize>,
    /// Page size (default 40, max 5000).
    pub limit: Option<usize>,
}

/// One page of legal actions. `id`s index the full (unfiltered) `legal` snapshot and stay valid
/// until the next listing or the next applied command.
pub fn legal_page(game: &GameState, legal: &[Command], f: &LegalFilter) -> Value {
    let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();
    for c in legal {
        *kinds.entry(command_kind(c)).or_default() += 1;
    }
    let matching: Vec<(usize, &Command)> = legal
        .iter()
        .enumerate()
        .filter(|(_, c)| f.kind.as_ref().map_or(true, |k| &command_kind(c) == k))
        .filter(|(_, c)| f.unit.map_or(true, |u| command_mentions_unit(c, u)))
        .collect();
    let offset = f.offset.unwrap_or(0);
    let limit = f.limit.unwrap_or(40).min(5000);
    let page: Vec<Value> = matching
        .iter()
        .skip(offset)
        .take(limit)
        .map(|(i, c)| {
            json!({
                "id": i,
                "kind": command_kind(c),
                "text": cna_replay::describe_action(game, c),
                "command": serde_json::to_value(c).unwrap_or(Value::Null),
            })
        })
        .collect();
    json!({
        "total_legal": legal.len(),
        "counts_by_kind": kinds,
        "matching": matching.len(),
        "offset": offset,
        "actions": page,
        "note": "Submit actions with submit_plan using {\"id\": n} (from this listing) or {\"command\": <command JSON>}.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cna_engine::state::map::HexId;

    #[test]
    fn hex_label_round_trips_rulebook_ids() {
        for id in ["A2109", "C4807", "E1430", "B0101", "D3714"] {
            let h = HexId::parse(id).unwrap().to_hex_coord();
            assert_eq!(hex_label(h), id);
        }
    }

    #[test]
    fn blockers_explain_why_a_unit_cannot_act() {
        let (mut g, _) = cna_replay::scenarios::build("skirmish", 1);
        let tank = g.units.values().find(|u| u.name == "1st RTR").unwrap().id;
        let inf = g.units.values().find(|u| u.name == "1st Rifle Bde").unwrap().id;
        assert!(unit_blockers(&g, tank, None).is_empty(), "a supplied unit has no blockers");
        g.units.get_mut(&tank).unwrap().stages_without_water = 1;
        g.units.get_mut(&inf).unwrap().stages_without_water = 1;
        g.units.get_mut(&inf).unwrap().status.pinned = true;
        let t = unit_blockers(&g, tank, None).join(" ");
        assert!(t.contains("OUT OF WATER") && t.contains("vehicles") && t.contains("§52.51"), "{t}");
        let i = unit_blockers(&g, inf, None).join(" ");
        assert!(i.contains("Pinned") && i.contains("loses 1 TOE"), "{i}");
        // An unexplained empty legal list is still called out.
        g.units.get_mut(&tank).unwrap().stages_without_water = 0;
        assert!(unit_blockers(&g, tank, Some(0))[0].contains("No legal action"));
        let obs = observation(&g, cna_engine::reference::units::Side::Commonwealth, &ObserveFilter { detail: Some(true), ..Default::default() });
        let u0 = &obs["own_units"][0];
        assert!(u0.get("water").is_some() && u0.get("blockers").is_some() && u0.get("out_of_water").is_some());
    }

    #[test]
    fn rejections_are_explained_with_the_rule() {
        use cna_engine::reference::terrain::HexTerrain;
        use cna_engine::rules::movement::MoveMode;
        let (mut g, _) = cna_replay::scenarios::build("skirmish", 1);
        g.phase = cna_engine::state::game::Phase::MovementAndCombat;
        g.active_player = Side::Commonwealth;
        let tank = g.units.values().find(|u| u.name == "1st RTR").unwrap().id;
        let at = g.units[&tank].hex().unwrap();
        let n = at.neighbors().into_iter().find(|n| g.map.hex(*n).is_some() && g.units_in_hex(*n).is_empty()).unwrap();
        g.map.set_hex(n, HexTerrain::Mountain); // Stacking Limit 3
        // Fill it: one other own counter, counted as a full division (5 SP > 3).
        let filler = g
            .units
            .values()
            .find(|u| u.id != tank && u.nationality.side() == Side::Commonwealth && u.hex().is_some())
            .unwrap()
            .id;
        let fu = g.units.get_mut(&filler).unwrap();
        fu.location = Some(UnitLocation::OnMap(n));
        fu.org_size = cna_engine::state::unit::OrgSize::Division;
        let err = g.move_step_error(tank, n, MoveMode::Motorized).expect("full hex rejects the step");
        assert_eq!(err, CommandError::StackingLimitExceeded);
        let cmd = Command::MoveStep { unit: tank, to: n, mode: MoveMode::Motorized };
        let why = explain_rejection(&g, &cmd, &err).unwrap();
        assert!(why.contains("of its 3 Stacking Points") && why.contains("§9.31") && why.contains("detach"), "{why}");
        assert!(explain_rejection(&g, &cmd, &CommandError::InsufficientFuel).unwrap().contains("§49"));
    }

    #[test]
    fn port_and_convoy_rejections_are_explained() {
        use cna_engine::state::game::Phase;
        let (mut g, _) = cna_replay::scenarios::build("campaign", 1);
        g.phase = Phase::NavalConvoySchedule;
        g.active_player = Side::Axis;
        let bad = Command::PlanConvoy { lane: 2, destination: "Alexandria".into(), arrival_gt: g.game_turn + 1, fuel_tons: 100, ammo_tons: 0, stores_tons: 0, replacement_tons: 0 };
        let err = g.clone().apply(bad.clone()).unwrap_err();
        assert_eq!(err, CommandError::ConvoyWrongDestination);
        let why = explain_rejection(&g, &bad, &err).unwrap();
        assert!(why.contains("runs only to Tripoli") && why.contains("§56.11"), "{why}");
        // A port that already made its §30.52 transfer this stage is named in the explanation.
        g.ports_transferred_this_stage.insert("Alexandria".into());
        let nz = g.units.values().find(|u| u.name == "2nd New Zealand Div HQ").unwrap().id;
        let cmd = Command::NavalTransferTroops { unit: nz, to_port: "Tobruk".into() };
        let why = explain_rejection(&g, &cmd, &CommandError::PortTransferUnavailable).unwrap();
        assert!(why.contains("Alexandria already made its one troop transfer") && why.contains("§30.52"), "{why}");
    }

    #[test]
    fn bases_show_as_unlimited_and_zoc_obligations_are_listed() {
        use cna_engine::state::game::Phase;
        let (mut g, _) = cna_replay::scenarios::build("campaign", 1);
        let ov = overview(&g, Side::Commonwealth);
        let first = &ov["own_dumps"]["largest"][0];
        assert_eq!(first["unlimited"], json!(true), "Cairo/Alexandria listed first, as unlimited: {first}");
        assert_eq!(first["fuel"], json!("unlimited"));
        g.phase = Phase::MovementAndCombat;
        g.active_player = Side::Commonwealth;
        let ov = overview(&g, Side::Commonwealth);
        assert!(ov["zoc_obligations"]["count"].is_u64(), "{}", ov["zoc_obligations"]);
    }

    #[test]
    fn convoy_move_rejections_are_explained() {
        use cna_engine::state::game::Phase;
        let (mut g, _) = cna_replay::scenarios::build("campaign", 1);
        g.phase = Phase::TruckConvoy;
        g.active_player = Side::Commonwealth;
        // The Mersa Matruh convoy, emptied of cargo, moving off its dump after the dump is emptied.
        let i = g.truck_convoys.iter().position(|c| c.side == Side::Commonwealth && hex_label(c.hex) == "D3714").unwrap();
        g.truck_convoys[i].cargo = Default::default();
        g.truck_convoys[i].tank_fuel = 0;
        let at = g.truck_convoys[i].hex;
        for d in g.supply_dumps.iter_mut().filter(|d| d.location == UnitLocation::OnMap(at)) {
            d.supply.fuel = 0;
        }
        let to = g.map.neighbors(at).find(|n| g.map.terrain(*n).is_some()).unwrap();
        let cmd = Command::MoveTruckConvoy { convoy: i, to };
        let err = g.clone().apply(cmd.clone()).unwrap_err();
        assert_eq!(err, CommandError::InsufficientFuel);
        let why = explain_rejection(&g, &cmd, &err).unwrap();
        assert!(why.contains("burn") && why.contains("§49.18") && why.contains("RefuelConvoy"), "{why}");
        let why = explain_rejection(&g, &cmd, &CommandError::TruckConvoyCpaExhausted).unwrap();
        assert!(why.contains("§8.98"), "{why}");
    }

    #[test]
    fn formation_fuel_block_names_the_short_members() {
        use cna_engine::rules::movement::MoveMode;
        let (mut g, _) = cna_replay::scenarios::build("campaign", 1);
        let hq = g.units.values().find(|u| u.name == "64th Catanzaro Div HQ").unwrap().id;
        let members = g.formation_members(hq);
        assert!(members.len() > 1);
        // Empty one attached gun unit's tanks.
        let gun = members.iter().copied().find(|&m| m != hq && g.unit_fuel_capacity(m) > 0).expect("a fuel-burning member");
        g.units.get_mut(&gun).unwrap().fuel = 0;
        let to = g.map.neighbors(g.effective_hex(hq).unwrap()).next().unwrap();
        let cmd = Command::FormationMove { formation: hq, to, mode: MoveMode::Motorized };
        let why = explain_rejection(&g, &cmd, &CommandError::InsufficientFuel).unwrap();
        let gun_name = g.units[&gun].name.clone();
        assert!(why.contains(&gun_name) && why.contains("DetachUnit") && why.contains("§19.43"), "{why}");
    }

    #[test]
    fn no_fuel_flag_only_for_units_that_burn_fuel() {
        let (g, _) = cna_replay::scenarios::build("campaign", 1);
        // A Bersaglieri motorcycle company: motorized, but motorcycles burn no fuel (§4.6) — so it is
        // never "out of fuel".
        let hus = g.units.values().find(|u| u.name.contains("Bersaglieri Mitrg") && g.effective_hex(u.id).is_some()).unwrap().id;
        assert!(g.unit_is_motorized(hus) && g.unit_fuel_capacity(hus) == 0);
        let v = own_unit_compact(&g, hus, None).unwrap();
        assert!(!v["flags"].as_array().unwrap().iter().any(|f| f == "NO_FUEL"), "{v}");
        assert!(!unit_blockers(&g, hus, None).iter().any(|b| b.contains("Out of fuel")));
    }

    #[test]
    fn command_kind_and_unit_mentions() {
        let c = Command::MoveStep { unit: UnitId(7), to: HexCoord::new(3, 4), mode: cna_engine::rules::movement::MoveMode::Motorized };
        assert_eq!(command_kind(&c), "MoveStep");
        assert!(command_mentions_unit(&c, 7));
        assert!(!command_mentions_unit(&c, 8));
        let a = Command::CloseAssault { attackers: vec![UnitId(1), UnitId(2)], target: HexCoord::new(0, 0) };
        assert!(command_mentions_unit(&a, 2));
    }
}
