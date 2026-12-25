//! Route-finding for the `move_to` / `move_convoy_to` plan shortcuts: a shortest path over the
//! map's static step costs (terrain, hexsides, roads and tracks — `rules::movement::step_cost`),
//! so a mover goes around a salt marsh or an escarpment along the road instead of stalling at it.
//! Dynamic limits (ZOC, stacking, fuel, water, CP left) are left to the engine: each first step is
//! still validated before it is taken, and a refused one falls back to the next-best route.
//! Routing reads only the map, never enemy positions (fog of war).

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use cna_engine::reference::terrain::MoveCost;
use cna_engine::reference::units::Side;
use cna_engine::rules::movement::{step_cost, MoveMode};
use cna_engine::state::game::GameState;
use cna_engine::state::map::HexCoord;
use cna_engine::state::unit::UnitId;

/// Search budget (settled hexes) — far more than a stage's movement needs.
const MAX_SETTLED: usize = 60_000;

fn cost(game: &GameState, from: HexCoord, to: HexCoord, mode: MoveMode) -> Option<i32> {
    match step_cost(&game.reference, &game.map, from, to, mode)? {
        MoveCost::Cost(f) => Some(f.0.max(0)),
        _ => None,
    }
}

/// The neighbours of `from` that start a route to `to` in `mode`, best first, each with the total
/// route cost in tenths of a CP. Empty if `to` is unreachable (or `from == to`). Only steps that
/// leave strictly less route to go are returned, so following any of them — the best, or a
/// fallback when the best is refused — always makes progress and can never shuttle back and forth.
pub fn first_steps(game: &GameState, from: HexCoord, to: HexCoord, mode: MoveMode) -> Vec<(HexCoord, i32)> {
    first_steps_avoiding(game, from, to, mode, &HashSet::new())
}

/// Hexes a mover can't pass through right now: enemy counters, and (for a unit) friendly stacks
/// with no room left for it. Counters are visible to both sides, so this breaks no fog of war.
pub fn obstacles(game: &GameState, side: Side, unit: Option<UnitId>) -> HashSet<HexCoord> {
    let mut out = HashSet::new();
    for u in game.units.values() {
        let Some(h) = u.hex() else { continue };
        if u.nationality.side() != side {
            if u.total_toe() > 0 {
                out.insert(h);
            }
        } else if unit.is_some_and(|me| me != u.id && !out.contains(&h) && !game.stacking_room_for(me, h)) {
            out.insert(h);
        }
    }
    out
}

/// As [`first_steps`], going around `blocked` hexes (the target itself is always allowed).
pub fn first_steps_avoiding(game: &GameState, from: HexCoord, to: HexCoord, mode: MoveMode, blocked: &HashSet<HexCoord>) -> Vec<(HexCoord, i32)> {
    if from == to || game.map.hex(to).is_none() {
        return Vec::new();
    }
    let mut key: Vec<(i16, i16)> = blocked.iter().map(|h| (h.col, h.row)).collect();
    key.sort_unstable();
    let key = (to.col, to.row, mode == MoveMode::Motorized, key);
    FIELDS.with_borrow_mut(|fields| {
        // A field searched out from farther away holds everything a later step along it needs.
        if !fields.get(&key).is_some_and(|f| f.contains_key(&from)) {
            fields.insert(key.clone(), distance_field(game, from, to, mode, blocked));
        }
        steps_down(game, from, to, mode, blocked, &fields[&key])
    })
}

thread_local! {
    /// Distance fields already worked out for the current request; see [`forget_routes`].
    static FIELDS: RefCell<HashMap<(i16, i16, bool, Vec<(i16, i16)>), HashMap<HexCoord, i32>>> = RefCell::default();
}

/// Drop cached routes. Call whenever the map itself may have changed since they were worked out.
pub fn forget_routes() {
    FIELDS.with_borrow_mut(|f| f.clear());
}

/// Cheapest cost from each hex to `to`, searched outward until `from` and its surroundings are known.
fn distance_field(game: &GameState, from: HexCoord, to: HexCoord, mode: MoveMode, blocked: &HashSet<HexCoord>) -> HashMap<HexCoord, i32> {
    // Backward Dijkstra from the target: dist[x] = cheapest cost from x to `to` (edges x → y).
    let mut dist: HashMap<HexCoord, i32> = HashMap::new();
    let mut heap = BinaryHeap::new();
    dist.insert(to, 0);
    heap.push(Reverse((0, to.col, to.row)));
    let mut settled = 0usize;
    let mut bound = i32::MAX;
    while let Some(Reverse((d, c, r))) = heap.pop() {
        let y = HexCoord::new(c, r);
        if dist.get(&y).is_some_and(|&b| b < d) {
            continue;
        }
        if d > bound {
            break;
        }
        settled += 1;
        if settled > MAX_SETTLED {
            break;
        }
        if y == from {
            // Keep going a little so every neighbour of `from` on a near-best route is settled.
            bound = d + 200;
        }
        if y != to && blocked.contains(&y) {
            continue; // nothing may be routed through it
        }
        for x in game.map.neighbors(y) {
            if let Some(step) = cost(game, x, y, mode) {
                let nd = d + step;
                if dist.get(&x).is_none_or(|&b| nd < b) {
                    dist.insert(x, nd);
                    heap.push(Reverse((nd, x.col, x.row)));
                }
            }
        }
    }
    dist
}

fn steps_down(game: &GameState, from: HexCoord, to: HexCoord, mode: MoveMode, blocked: &HashSet<HexCoord>, dist: &HashMap<HexCoord, i32>) -> Vec<(HexCoord, i32)> {
    let Some(&remaining) = dist.get(&from) else { return Vec::new() };
    let mut out: Vec<(HexCoord, i32)> = game
        .map
        .neighbors(from)
        .filter(|n| *n == to || !blocked.contains(n))
        .filter_map(|n| {
            let left = *dist.get(&n)?;
            (left < remaining).then_some((n, cost(game, from, n, mode)? + left))
        })
        .collect();
    out.sort_by_key(|&(n, c)| (c, n.distance(to), n.col, n.row));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cna_engine::state::map::HexId;

    fn hx(s: &str) -> HexCoord {
        HexId::parse(s).unwrap().to_hex_coord()
    }

    #[test]
    fn routes_around_what_the_direct_line_cannot_cross() {
        let (g, _) = cna_replay::scenarios::build("campaign", 1);
        // The smoke run's "convoy 4 blocked by Alexandria marsh": a motorized route from
        // Alexandria west to Mersa Matruh exists even where a straight step can't be made.
        let (from, to) = (hx("E3613"), hx("D3714"));
        let t = std::time::Instant::now();
        let steps = first_steps(&g, from, to, MoveMode::Motorized);
        assert!(t.elapsed().as_millis() < 500, "fast enough per step: {:?}", t.elapsed());
        assert!(!steps.is_empty(), "a motorized route exists");
        let (first, total) = steps[0];
        assert!(cost(&g, from, first, MoveMode::Motorized).is_some(), "the first step itself is passable");
        assert!(total > 0);
        // Following the best first step repeatedly reaches the target.
        let mut at = from;
        for _ in 0..200 {
            if at == to {
                break;
            }
            at = first_steps(&g, at, to, MoveMode::Motorized)[0].0;
        }
        assert_eq!(at, to, "the route arrives");
        // Every offered step — fallbacks included — leaves less route to go, so a mover whose best
        // step is refused can't shuttle between two hexes (the GT7 7th Armoured 36-step ping-pong).
        let mut at = from;
        for _ in 0..200 {
            if at == to {
                break;
            }
            let steps = first_steps(&g, at, to, MoveMode::Motorized);
            let back = steps.iter().any(|&(n, _)| first_steps(&g, n, to, MoveMode::Motorized).iter().any(|&(m, _)| m == at));
            assert!(!back, "no offered step can lead straight back to {at:?}");
            at = steps.last().unwrap().0; // always take the worst fallback
        }
        assert_eq!(at, to, "even the worst fallback steps arrive");
        // A direct-line greedy step from Alexandria would hit prohibited terrain somewhere.
        let greedy_stalls = {
            let mut at = from;
            let mut stalled = false;
            for _ in 0..200 {
                if at == to {
                    break;
                }
                let here = at.distance(to);
                match g.map.neighbors(at).filter(|n| n.distance(to) < here).find(|&n| cost(&g, at, n, MoveMode::Motorized).is_some()) {
                    Some(n) => at = n,
                    None => {
                        stalled = true;
                        break;
                    }
                }
            }
            stalled
        };
        assert!(greedy_stalls, "the old closer-neighbour stepping would stall on this leg");
    }
}
