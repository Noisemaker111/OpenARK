//! Unix-socket JSON-RPC 2.0 daemon (`<state_dir>/sim.sock`) driven on the UE4 game thread.
//!
//! A lightweight background listener thread accepts connections and forwards newline-delimited
//! JSON-RPC requests onto an `mpsc` queue. `SimRpcHost::drain_tick` runs on every `livemods_tick_v2`
//! call (game thread) to execute requests immediately and resolve non-blocking `step_ticks` waits.
use crate::rcon::CachedClass;
use crate::sim_rpc_ops::{RpcErr, TickMeta, dispatch};
use ark_server_abi::world::{game_world, world_time_seconds};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const SIM_SOCK: &str = "sim.sock";
const MAX_JOBS_PER_TICK: usize = 64;

pub struct RpcRequest {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

struct RpcJob {
    req: RpcRequest,
    reply_tx: SyncSender<String>,
}

struct PendingWait {
    id: Value,
    target_tick: Option<u64>,
    target_world_time_s: Option<f64>,
    start_tick: u64,
    start_world_time_s: f64,
    started_at: Instant,
    reply_tx: SyncSender<String>,
}

pub fn parse_rpc_line(line: &str) -> Result<RpcRequest, String> {
    let v: Value = serde_json::from_str(line).map_err(|e| format!("parse_json: {e}"))?;
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let method = v
        .get("method")
        .and_then(Value::as_str)
        .filter(|m| !m.trim().is_empty())
        .ok_or_else(|| "parse_request: missing non-empty 'method'".to_string())?
        .to_string();
    let params = v.get("params").cloned().unwrap_or_else(|| json!({}));
    Ok(RpcRequest { id, method, params })
}

pub fn format_ok_response(id: &Value, result: Value, ms: f64) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
        "ms": (ms * 100.0).round() / 100.0,
    })
    .to_string()
}

pub fn format_err_response(id: &Value, method: &str, err: &RpcErr, ms: f64) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": err.code,
            "message": format!("{}: {}: {}", method, err.step, err.message),
            "data": { "method": method, "step": err.step },
        },
        "ms": (ms * 100.0).round() / 100.0,
    })
    .to_string()
}

fn handle_client(stream: UnixStream, tx: Sender<RpcJob>, shutdown: Arc<AtomicBool>) {
    let Ok(mut writer) = stream.try_clone() else { return };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while !shutdown.load(Ordering::Acquire) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let response = match parse_rpc_line(trimmed) {
                    Err(msg) => format_err_response(
                        &Value::Null,
                        "<parse>",
                        &RpcErr { code: -32700, step: "parse".into(), message: msg },
                        0.0,
                    ),
                    Ok(req) => {
                        let id_for_err = req.id.clone();
                        let method_for_err = req.method.clone();
                        let (reply_tx, reply_rx) = mpsc::sync_channel::<String>(1);
                        if tx.send(RpcJob { req, reply_tx }).is_err() {
                            format_err_response(
                                &id_for_err,
                                &method_for_err,
                                &RpcErr::runtime("queue", "sim.sock host shut down"),
                                0.0,
                            )
                        } else {
                            match reply_rx.recv_timeout(Duration::from_secs(120)) {
                                Ok(resp) => resp,
                                Err(_) => format_err_response(
                                    &id_for_err,
                                    &method_for_err,
                                    &RpcErr::runtime("timeout", "timed out waiting for game thread reply"),
                                    120_000.0,
                                ),
                            }
                        }
                    }
                };
                if writer.write_all(response.as_bytes()).is_err()
                    || writer.write_all(b"\n").is_err()
                    || writer.flush().is_err()
                {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

pub struct SimRpcHost {
    sock_path: PathBuf,
    rx: Receiver<RpcJob>,
    shutdown: Arc<AtomicBool>,
    listener_thread: Option<JoinHandle<()>>,
    tick_count: u64,
    pending_waits: Vec<PendingWait>,
}

impl SimRpcHost {
    pub fn start(state_dir: &Path) -> Result<Self, String> {
        let sock_path = state_dir.join(SIM_SOCK);
        if sock_path.exists() {
            let _ = std::fs::remove_file(&sock_path);
        }
        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
        let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o660));
        let (tx, rx) = mpsc::channel::<RpcJob>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let sh_clone = Arc::clone(&shutdown);
        let path_log = sock_path.clone();
        let handle = thread::Builder::new()
            .name("modharness-sim-rpc".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if sh_clone.load(Ordering::Acquire) {
                        break;
                    }
                    match incoming {
                        Ok(stream) => {
                            let tx_c = tx.clone();
                            let sh_c = Arc::clone(&sh_clone);
                            let _ = thread::Builder::new()
                                .name("modharness-sim-conn".into())
                                .spawn(move || handle_client(stream, tx_c, sh_c));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            if !sh_clone.load(Ordering::Acquire) {
                                eprintln!("modharness: sim.sock accept error ({}): {e}", path_log.display());
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn sim.sock listener: {e}"))?;
        eprintln!("modharness: sim.sock listening at {}", sock_path.display());
        Ok(Self {
            sock_path,
            rx,
            shutdown,
            listener_thread: Some(handle),
            tick_count: 0,
            pending_waits: Vec::new(),
        })
    }

    /// Advances tick state and drains pending `sim.sock` requests on the UE4 game thread.
    pub fn drain_tick(
        &mut self,
        game_mode: usize,
        cls_cache: &mut HashMap<usize, CachedClass>,
        chain_path: Option<&str>,
        chain_error: Option<&str>,
    ) {
        self.tick_count += 1;
        let world = game_world();
        let world_time_s = world_time_seconds(world);
        self.resolve_waits(world_time_s);

        let meta = TickMeta { game_mode, tick_count: self.tick_count, chain_path, chain_error };
        for _ in 0..MAX_JOBS_PER_TICK {
            let Ok(job) = self.rx.try_recv() else { break };
            if job.req.method == "step_ticks" {
                self.enqueue_step_wait(job, world_time_s);
                continue;
            }
            let t0 = Instant::now();
            let resp = match dispatch(&job.req.method, &job.req.params, &meta, cls_cache) {
                Ok(val) => format_ok_response(&job.req.id, val, t0.elapsed().as_secs_f64() * 1000.0),
                Err(err) => format_err_response(&job.req.id, &job.req.method, &err, t0.elapsed().as_secs_f64() * 1000.0),
            };
            let _ = job.reply_tx.send(resp);
        }
    }

    /// Drains requests using a caller-supplied handler (for offline unit tests without UE4).
    #[cfg(test)]
    pub fn drain_tick_with<F>(&mut self, world_time_s: f64, mut handler: F)
    where
        F: FnMut(&str, &Value, u64) -> Result<Value, RpcErr>,
    {
        self.tick_count += 1;
        self.resolve_waits(world_time_s);
        for _ in 0..MAX_JOBS_PER_TICK {
            let Ok(job) = self.rx.try_recv() else { break };
            if job.req.method == "step_ticks" {
                self.enqueue_step_wait(job, world_time_s);
                continue;
            }
            let t0 = Instant::now();
            let resp = match handler(&job.req.method, &job.req.params, self.tick_count) {
                Ok(val) => format_ok_response(&job.req.id, val, t0.elapsed().as_secs_f64() * 1000.0),
                Err(err) => format_err_response(&job.req.id, &job.req.method, &err, t0.elapsed().as_secs_f64() * 1000.0),
            };
            let _ = job.reply_tx.send(resp);
        }
    }

    fn enqueue_step_wait(&mut self, job: RpcJob, world_time_s: f64) {
        let ticks_opt = job.req.params.get("ticks").and_then(Value::as_u64);
        let secs_opt = job.req.params.get("seconds").and_then(Value::as_f64);
        if let Some(s) = secs_opt
            && (!s.is_finite() || s < 0.0 || s > 600.0)
        {
            let err = RpcErr::invalid_params("step_ticks.parse_params", "'seconds' must be in [0, 600]");
            let _ = job.reply_tx.send(format_err_response(&job.req.id, "step_ticks", &err, 0.0));
            return;
        }
        let target_tick = ticks_opt.map(|n| self.tick_count.saturating_add(n));
        let target_time = secs_opt.map(|s| world_time_s + s);
        let immediate = target_tick.is_none_or(|t| t <= self.tick_count)
            && target_time.is_none_or(|ts| ts <= world_time_s);
        if immediate && (ticks_opt.is_some() || secs_opt.is_some()) {
            let val = json!({
                "ticks_elapsed": 0,
                "start_tick": self.tick_count,
                "end_tick": self.tick_count,
                "start_world_time_s": world_time_s,
                "end_world_time_s": world_time_s,
                "elapsed_world_s": 0.0,
                "elapsed_wall_ms": 0.0,
            });
            let _ = job.reply_tx.send(format_ok_response(&job.req.id, val, 0.0));
            return;
        }
        let effective_tick = if target_tick.is_none() && target_time.is_none() {
            Some(self.tick_count.saturating_add(1))
        } else {
            target_tick
        };
        self.pending_waits.push(PendingWait {
            id: job.req.id,
            target_tick: effective_tick,
            target_world_time_s: target_time,
            start_tick: self.tick_count,
            start_world_time_s: world_time_s,
            started_at: Instant::now(),
            reply_tx: job.reply_tx,
        });
    }

    fn resolve_waits(&mut self, world_time_s: f64) {
        let cur_tick = self.tick_count;
        let mut i = 0;
        while i < self.pending_waits.len() {
            let w = &self.pending_waits[i];
            let tick_done = w.target_tick.is_none_or(|t| cur_tick >= t);
            let time_done = w.target_world_time_s.is_none_or(|ts| world_time_s >= ts);
            if tick_done && time_done {
                let done = self.pending_waits.swap_remove(i);
                let wall_ms = done.started_at.elapsed().as_secs_f64() * 1000.0;
                let val = json!({
                    "ticks_elapsed": cur_tick.saturating_sub(done.start_tick),
                    "start_tick": done.start_tick,
                    "end_tick": cur_tick,
                    "start_world_time_s": done.start_world_time_s,
                    "end_world_time_s": world_time_s,
                    "elapsed_world_s": world_time_s - done.start_world_time_s,
                    "elapsed_wall_ms": (wall_ms * 100.0).round() / 100.0,
                });
                let _ = done.reply_tx.send(format_ok_response(&done.id, val, wall_ms));
            } else {
                i += 1;
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        for w in self.pending_waits.drain(..) {
            let err = RpcErr::runtime("shutdown", "modharness deactivated while waiting on step_ticks");
            let _ = w.reply_tx.send(format_err_response(&w.id, "step_ticks", &err, 0.0));
        }
        // Wake blocking `accept()` on the listener thread.
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(h) = self.listener_thread.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

impl Drop for SimRpcHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_error_format_name_the_failing_step() {
        let req = parse_rpc_line(r#"{"jsonrpc":"2.0","id":7,"method":"get_prop","params":{"path":"X"}}"#).unwrap();
        assert_eq!(req.id, json!(7));
        assert_eq!(req.method, "get_prop");
        assert!(parse_rpc_line("{bad").is_err());

        let err_json: Value = serde_json::from_str(&format_err_response(
            &json!(7),
            "set_prop",
            &RpcErr::runtime("set_prop.write", "property 'Nope' not found"),
            1.25,
        ))
        .unwrap();
        assert_eq!(err_json["error"]["data"]["step"], "set_prop.write");
        assert!(err_json["error"]["message"].as_str().unwrap().contains("set_prop.write"));
    }

    #[test]
    fn unix_socket_round_trip_and_step_ticks_wait() {
        let dir = std::env::temp_dir().join(format!("modharness-simrpc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut host = SimRpcHost::start(&dir).unwrap();
        let sock_path = dir.join(SIM_SOCK);

        let client_handle = thread::spawn(move || {
            let mut stream = UnixStream::connect(&sock_path).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            writeln!(stream, r#"{{"jsonrpc":"2.0","id":1,"method":"echo","params":{{"x":42}}}}"#).unwrap();
            stream.flush().unwrap();
            let mut resp1 = String::new();
            reader.read_line(&mut resp1).unwrap();

            writeln!(stream, r#"{{"jsonrpc":"2.0","id":2,"method":"step_ticks","params":{{"ticks":3}}}}"#).unwrap();
            stream.flush().unwrap();
            let mut resp2 = String::new();
            reader.read_line(&mut resp2).unwrap();

            (resp1, resp2)
        });

        let mut t = 100.0;
        for _ in 0..40 {
            host.drain_tick_with(t, |m, p, tick| {
                if m == "echo" {
                    Ok(json!({ "tick": tick, "x": p["x"] }))
                } else {
                    Err(RpcErr::method_not_found(m))
                }
            });
            t += 0.033;
            thread::sleep(Duration::from_millis(5));
            if client_handle.is_finished() {
                break;
            }
        }
        let (r1, r2) = client_handle.join().unwrap();
        let v1: Value = serde_json::from_str(&r1).unwrap();
        let v2: Value = serde_json::from_str(&r2).unwrap();
        assert_eq!(v1["result"]["x"], 42);
        assert_eq!(v2["result"]["ticks_elapsed"], 3);

        host.shutdown();
        assert!(!dir.join(SIM_SOCK).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
