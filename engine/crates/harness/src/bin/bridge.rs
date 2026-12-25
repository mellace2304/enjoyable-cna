//! `cna-bridge` — one side of a live game over JSON lines on stdin/stdout.
//!
//! Request:  `{"id": 1, "op": "overview", ...}`   Reply: `{"id": 1, "result": {...}}`
//! Unprompted: `{"event": "ready"|"command"|"turn"|"game_over", ...}`
//!
//! The game runs on its own thread through the unmodified recorder loop, with [`McpAgent`] answering
//! for the staffed side, so every reply is fog-of-war safe and the command log replays exactly.

use std::io::{BufRead, Write};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cna_engine::agent::{Agent, GreedyAgent, RandomAgent};
use cna_engine::reference::units::Side;
use cna_harness::agent::{McpAgent, RequestKind, ToolRequest};
use cna_harness::{briefing, log, observe, result};
use serde_json::{json, Value};
use tokio::sync::oneshot;

type Out = Arc<Mutex<std::io::Stdout>>;

fn emit(out: &Out, v: Value) {
    let mut o = out.lock().unwrap();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn request(op: &str, v: &Value) -> Result<RequestKind, String> {
    let filter = |v: &Value| v.get("filter").cloned().unwrap_or_else(|| json!({}));
    Ok(match op {
        "wait" => RequestKind::WaitForTurn,
        "status" => RequestKind::Status,
        "overview" => RequestKind::Overview,
        "observe" => RequestKind::Observe(serde_json::from_value(filter(v)).map_err(|e| e.to_string())?),
        "legal" => RequestKind::Legal(serde_json::from_value(filter(v)).map_err(|e| e.to_string())?),
        "plan" => RequestKind::SubmitPlan {
            items: v["items"].as_array().cloned().ok_or("plan needs `items`")?,
            rationale: v["rationale"].as_str().unwrap_or("").to_string(),
        },
        "forecast" => RequestKind::Forecast(v["cases"].as_array().cloned().ok_or("forecast needs `cases`")?),
        "end_phase" => RequestKind::EndPhase { rationale: None },
        _ => return Err(format!("unknown op `{op}`")),
    })
}

fn main() -> anyhow::Result<()> {
    let (mut scenario, mut side, mut enemy, mut dir) =
        ("scenario1".to_string(), Side::Axis, "greedy".to_string(), "runs/game".to_string());
    let (mut seed, mut turns, mut air) = (42u64, 6u32, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let v = args.next().ok_or_else(|| anyhow::anyhow!("{a} needs a value"))?;
        match a.as_str() {
            "--scenario" => scenario = v,
            "--side" => side = if v == "commonwealth" { Side::Commonwealth } else { Side::Axis },
            "--enemy" => enemy = v,
            "--air" => air = v == "on",
            "--seed" => seed = v.parse()?,
            "--turns" => turns = v.parse()?,
            "--out" => dir = v,
            _ => anyhow::bail!("unknown argument {a}"),
        }
    }
    std::fs::create_dir_all(&dir)?;
    let dir = std::path::PathBuf::from(dir);
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    let (tx, rx) = channel::<ToolRequest>();
    let tx: Arc<Mutex<Option<Sender<ToolRequest>>>> = Arc::new(Mutex::new(Some(tx)));
    let (gout, gtx) = (out.clone(), tx.clone());
    std::thread::spawn(move || {
        // GameState holds `Rc`s, so it is built and kept on this thread.
        let built = if air && scenario == "scenario1" { "scenario1-air".to_string() } else { scenario.clone() };
        let (game, label) = cna_replay::scenarios::build(&built, seed);
        emit(&gout, json!({"event": "ready", "scenario": scenario, "label": label, "side": format!("{side:?}"), "turns": turns,
            "objectives": briefing::objectives(&scenario, side), "map": cna_replay::map_view(&game)}));
        let run = || -> anyhow::Result<Value> {
            let mut me = McpAgent::new(side, rx, None, Duration::from_secs(30 * 24 * 3600)).with_context(&scenario, None);
            let mut foe: Box<dyn Agent> = match enemy.as_str() {
                "random" => Box::new(RandomAgent::new(seed)),
                _ => Box::new(GreedyAgent::new(seed)),
            };
            let header = log::LogHeader { scenario: built.clone(), seed, turns, commonwealth: String::new(), axis: String::new() };
            let mut cmdlog = log::CommandLog::create(&dir.join("game.commands.jsonl"), &header)?;
            let mut rec = std::io::BufWriter::new(std::fs::File::create(dir.join("game.jsonl"))?);
            let (cw, ax): (&mut dyn Agent, &mut dyn Agent) =
                if side == Side::Commonwealth { (&mut me, foe.as_mut()) } else { (foe.as_mut(), &mut me) };
            let turn_out = gout.clone();
            let mut clock = Value::Null;
            let (_, end) = cna_replay::record_game_streaming_ext(
                game, label, seed, "commonwealth", cw, "axis", ax, turns, &mut rec,
                &mut |t, _| emit(&turn_out, json!({"event": "turn", "turn": t})),
                &mut |g, s, cmd, res| {
                    cmdlog.record(g, s, cmd, res.is_ok());
                    // Whose turn it is and at what step is open knowledge.
                    let now = json!({"event": "clock", "turn": g.game_turn, "stage": g.operations_stage, "phase": format!("{:?}", g.phase),
                        "side": format!("{:?}", g.active_player), "first": format!("{:?}", g.player_a)});
                    if now != clock {
                        emit(&gout, now.clone());
                        clock = now;
                    }
                    // The enemy's quiet moves and staff work stay hidden; his attacks are felt.
                    let kind = observe::command_kind(cmd);
                    let felt = ["CloseAssault", "Barrage", "AntiArmor"].contains(&kind.as_str()) || kind.starts_with("FlyBombing");
                    if let (Ok(o), true) = (res, s == side || felt) {
                        emit(&gout, json!({"event": "command", "own": s == side, "kind": kind,
                            "text": cna_replay::describe_command(g, cmd, o)}));
                    }
                },
            )?;
            rec.flush()?;
            cmdlog.finish(&end)?;
            Ok(result::game_result(&end, &scenario))
        };
        let ended = run().unwrap_or_else(|e| json!({"error": e.to_string()}));
        gtx.lock().unwrap().take();
        emit(&gout, json!({"event": "game_over", "result": ended}));
    });

    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let id = v["id"].clone();
        let kind = match request(v["op"].as_str().unwrap_or(""), &v) {
            Ok(k) => k,
            Err(e) => {
                emit(&out, json!({"id": id, "error": e}));
                continue;
            }
        };
        let (reply, answer) = oneshot::channel();
        let sent = tx.lock().unwrap().as_ref().is_some_and(|t| t.send(ToolRequest { kind, reply }).is_ok());
        let out = out.clone();
        // A request parks until this side's window opens, so don't block the reader on it.
        std::thread::spawn(move || match (sent, answer.blocking_recv()) {
            (true, Ok(r)) => emit(&out, json!({"id": id, "result": r})),
            _ => emit(&out, json!({"id": id, "error": "game over"})),
        });
    }
    Ok(())
}
