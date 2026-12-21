//! Drives the real client network code against a live Gyr v1 server, without a window.
//!
//! `cargo run --example probe -- <url> <token | pw:user:pass> [--access ID:SECRET] [--write]`
//!
//! `--access` passes a Cloudflare Access service token, for a backend behind Access.
//!
//! Read-only by default: connects over `/api/ws` and verifies `model.list`, `session.list`,
//! `cron.list`, and `skill.list`.
//! `--write` also creates a temporary test session, renames it, archives/unarchives it, deletes it,
//! and verifies cleanup.

use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use gyr::hermes;
use gyr::net::{Access, Auth, Inbound, Net, Target};
use serde_json::{Value, json};

struct RpcClient {
    net: Net,
    next_id: u64,
}

impl RpcClient {
    fn new(net: Net) -> Self {
        Self { net, next_id: 1 }
    }

    fn call(
        &mut self,
        rx: &Receiver<Inbound>,
        method: &str,
        params: Value,
        secs: u64,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.net.send(&frame);
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Inbound::Frame(v)) => {
                    if v.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(err) = v.get("error") {
                            let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown error");
                            return Err(format!("RPC error {code}: {msg}"));
                        }
                        return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
                Ok(Inbound::Disconnected { reason, retry_in }) => {
                    if retry_in.is_none() {
                        return Err(format!("disconnected: {reason}"));
                    }
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("network channel closed".into());
                }
            }
        }
        Err(format!("timed out waiting for {method}"))
    }
}

fn wait_connected(rx: &Receiver<Inbound>, secs: u64) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Inbound::Connected) => return Ok(()),
            Ok(Inbound::Disconnected { reason, retry_in: None }) => {
                return Err(format!("connection failed: {reason}"));
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("network channel closed".into());
            }
        }
    }
    Err("timed out connecting".into())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let base = args
        .first()
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:9130".into());
    let cred = args.get(1).cloned().unwrap_or_default();
    let write = args.iter().any(|a| a == "--write");
    let access = args
        .iter()
        .position(|a| a == "--access")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.split_once(':'))
        .map(|(id, secret)| Access {
            id: id.into(),
            secret: secret.into(),
        });

    let (tx, rx) = mpsc::channel();
    let net = Net::start(move |ev| {
        let _ = tx.send(ev);
    });
    let auth = match cred.strip_prefix("pw:").and_then(|r| r.split_once(':')) {
        Some((u, p)) => Auth::Password {
            username: u.into(),
            password: p.into(),
        },
        None => Auth::Token(cred),
    };
    net.connect(Target { base: base.clone(), auth, access });

    if let Err(e) = wait_connected(&rx, 20) {
        eprintln!("FAILED to connect to {base}: {e}");
        std::process::exit(1);
    }
    println!("connected to {base} over /api/ws");

    let mut rpc = RpcClient::new(net.clone());

    // 1. model.list
    match rpc.call(&rx, "model.list", json!({}), 20) {
        Ok(res) => {
            let providers = res
                .get("providers")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            let default = res.get("default").cloned().unwrap_or(Value::Null);
            println!("model.list: OK ({providers} providers, default={default})");
        }
        Err(e) => {
            eprintln!("model.list: FAIL ({e})");
            std::process::exit(1);
        }
    }

    // 2. session.list
    match rpc.call(&rx, "session.list", json!({ "archived": false, "limit": 50 }), 20) {
        Ok(res) => {
            let sessions = res
                .get("sessions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            println!("session.list: OK ({} sessions)", sessions.len());
            for row in sessions.iter().take(5) {
                let id = row.get("id").and_then(Value::as_str).unwrap_or("");
                let title = row
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| row.get("preview").and_then(Value::as_str))
                    .unwrap_or("Untitled");
                let src = row.get("source").and_then(Value::as_str).unwrap_or("");
                println!("  [{}] {id}: {title}", hermes::channel_label(src));
            }
        }
        Err(e) => {
            eprintln!("session.list: FAIL ({e})");
            std::process::exit(1);
        }
    }

    // 3. cron.list
    match rpc.call(&rx, "cron.list", json!({}), 20) {
        Ok(res) => {
            let jobs = res
                .get("jobs")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            println!("cron.list: OK ({jobs} jobs)");
        }
        Err(e) => {
            eprintln!("cron.list: FAIL ({e})");
            std::process::exit(1);
        }
    }

    // 4. skill.list
    match rpc.call(&rx, "skill.list", json!({}), 20) {
        Ok(res) => {
            let skills = res
                .get("skills")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            println!("skill.list: OK ({skills} skills)");
        }
        Err(e) => {
            eprintln!("skill.list: FAIL ({e})");
            std::process::exit(1);
        }
    }

    if !write {
        net.stop();
        return;
    }

    // 5. Write smoke test: create -> rename -> archive -> unarchive -> delete -> verify cleanup.
    let created = match rpc.call(&rx, "session.create", json!({ "title": "Gyr probe test" }), 20) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("session.create: FAIL ({e})");
            std::process::exit(1);
        }
    };
    let sid = created
        .pointer("/session/id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if sid.is_empty() {
        eprintln!("session.create: FAIL (missing session.id in {created})");
        std::process::exit(1);
    }
    println!("session.create: OK (id={sid})");

    let renamed = rpc
        .call(
            &rx,
            "session.update",
            json!({ "session_id": sid, "title": "Gyr probe test (renamed)" }),
            20,
        )
        .and_then(|v| {
            let got = v.pointer("/session/title").and_then(Value::as_str).unwrap_or("");
            if got == "Gyr probe test (renamed)" {
                Ok(())
            } else {
                Err(format!("expected renamed title, got {got:?}"))
            }
        });
    if let Err(e) = renamed {
        eprintln!("session.update (rename): FAIL ({e})");
        let _ = rpc.call(&rx, "session.delete", json!({ "session_id": sid }), 10);
        std::process::exit(1);
    }
    println!("session.update (rename): OK");

    let archived = rpc
        .call(
            &rx,
            "session.update",
            json!({ "session_id": sid, "archived": true }),
            20,
        )
        .and_then(|_| rpc.call(&rx, "session.list", json!({ "archived": true, "limit": 100 }), 20))
        .and_then(|v| {
            let found = v
                .get("sessions")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|r| r.get("id").and_then(Value::as_str) == Some(sid.as_str())));
            if found {
                Ok(())
            } else {
                Err("archived session not found in archived session.list".into())
            }
        });
    if let Err(e) = archived {
        eprintln!("session.update (archive): FAIL ({e})");
        let _ = rpc.call(&rx, "session.delete", json!({ "session_id": sid }), 10);
        std::process::exit(1);
    }
    println!("session.update (archive): OK");

    let unarchived = rpc
        .call(
            &rx,
            "session.update",
            json!({ "session_id": sid, "archived": false }),
            20,
        )
        .and_then(|_| rpc.call(&rx, "session.list", json!({ "archived": false, "limit": 100 }), 20))
        .and_then(|v| {
            let found = v
                .get("sessions")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|r| r.get("id").and_then(Value::as_str) == Some(sid.as_str())));
            if found {
                Ok(())
            } else {
                Err("unarchived session not found in active session.list".into())
            }
        });
    if let Err(e) = unarchived {
        eprintln!("session.update (unarchive): FAIL ({e})");
        let _ = rpc.call(&rx, "session.delete", json!({ "session_id": sid }), 10);
        std::process::exit(1);
    }
    println!("session.update (unarchive): OK");

    if let Err(e) = rpc.call(&rx, "session.delete", json!({ "session_id": sid }), 20) {
        eprintln!("session.delete: FAIL ({e})");
        std::process::exit(1);
    }
    println!("session.delete: OK");

    let cleaned = rpc
        .call(&rx, "session.list", json!({ "archived": false, "limit": 100 }), 20)
        .and_then(|v| {
            let still_active = v
                .get("sessions")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|r| r.get("id").and_then(Value::as_str) == Some(sid.as_str())));
            if still_active {
                Err("deleted session still present in active session.list".into())
            } else {
                Ok(())
            }
        })
        .and_then(|_| rpc.call(&rx, "session.list", json!({ "archived": true, "limit": 100 }), 20))
        .and_then(|v| {
            let still_archived = v
                .get("sessions")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|r| r.get("id").and_then(Value::as_str) == Some(sid.as_str())));
            if still_archived {
                Err("deleted session still present in archived session.list".into())
            } else {
                Ok(())
            }
        });
    if let Err(e) = cleaned {
        eprintln!("cleanup verify: FAIL ({e})");
        std::process::exit(1);
    }
    println!("cleanup verified: session {sid} removed");

    net.stop();
}
