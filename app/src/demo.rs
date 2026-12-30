//! Headless scenes (`--scene demo`, `--scene archive`, `--scene settings`, `--scene list` with
//! `--size 390x844` for the phone layout) for checking the UI
//! without a backend: `cargo run -- --snap target/demo.png --scene demo`.
//!
//! They drive the real Gyr v1 protocol code by feeding it the frames a backend would send.

use serde_json::{Value, json};

use crate::State;
use crate::net::Inbound;

pub const SCENES: &[(&str, fn(&mut State))] = &[
    ("demo", demo),
    ("projects", projects),
    ("automation-list", |s| { cron(s); s.workspace.planning = false; }),
    ("project-detail", |s| {
        projects(s);
        s.workspace.project = Some("home".into());
        s.h.projects.list[0].board = json!({"daily":500000,"used":23700,"parallel":1,"goals":[
            {"id":"done","status":"completed","objective":"Document the backup procedure","priority":5,"used":12700,"budget":150000},
            {"id":"live","status":"paused","objective":"Improve backup alerts","used":11000,"budget":150000,
             "note":"Next · Who should receive alerts?",
             "map":{"destination":"Notification policy for nightly backups","tickets":[
                 {"title":"Which channels are available?","kind":"research","requires":[],"resolution":"Email and push notifications"},
                 {"title":"Who should receive alerts?","kind":"grilling","requires":["Which channels are available?"]}
             ]}}
        ]});
    }),
    ("welcome", connected),
    ("archive", archive),
    ("settings", settings),
    ("search", search),
    ("rename", rename),
    ("cron", cron),
    ("cron-history", |s| {
        script_only_history(s);
        s.cron_history_job = Some("7f8bc0c613f2".into());
    }),
    ("skills", skills),
    ("progress", progress),
    ("attach", attach),
    ("models", models),
    ("idle", idle),
    ("list", list),
    ("draft", draft),
    ("edit", edit),
    ("rewind", rewind),
    ("menu", menu),
    ("fork", fork),
    ("ask", ask),
    ("table", table),
    ("slash", slash),
    ("system", system_messages),
    ("update", update),
    ("updating", updating),
    ("hermes-update", hermes_update),
    ("hermes-updating", hermes_updating),
];

fn feed(s: &mut State, v: Value) {
    s.h.on_inbound(Inbound::Frame(v));
}

fn reply(s: &mut State, id: u64, result: Value) {
    feed(s, json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn event(s: &mut State, kind: &str, sid: &str, payload: Value) {
    feed(s, json!({"jsonrpc": "2.0", "method": "event", "params": {"type": kind, "session_id": sid, "payload": payload}}));
}

fn session_rows() -> Vec<Value> {
    let base_ms: i64 = 1_765_000_000_000;
    let rows = [
        ("s1", "Refactor the backup script", "can you clean up backup.sh"),
        ("s2", "Grocery list for the week", "what should I cook this week"),
        ("s3", "", "summarise today's #general"),
        ("s4", "Fix flaky CI on main", "ci keeps failing on windows"),
        ("s5", "Flight options to Lisbon", "find me flights"),
        ("s6", "Nightly digest", "daily digest"),
        ("s7", "Home Assistant automations", "lights off at midnight"),
        ("c1", "Morning briefing · Dec 06 08:00", "[scheduled]"),
        ("t1", "Train times to Porto", "next train"),
        ("c2", "Backup check · Dec 06 06:00", "[scheduled]"),
        ("t2", "Pasta recipe", "carbonara"),
        ("t3", "Gift ideas for mum", "birthday"),
        ("c3", "Morning briefing · Dec 05 08:00", "[scheduled]"),
        ("t4", "Rent reminder", "pay rent"),
        ("t5", "Gym schedule", "workouts"),
        ("c4", "Morning briefing · Dec 04 08:00", "[scheduled]"),
        ("t6", "Book club notes", "chapter 4"),
        ("c5", "Old cleanup task · Nov 30 03:00", "[scheduled]"),
    ];
    rows.iter()
        .enumerate()
        .map(|(i, (id, t, p))| {
            let ts = base_ms - (i as i64) * 3_600_000;
            json!({
                "id": id,
                "title": t,
                "preview": p,
                "archived": false,
                "running": false,
                "created_at": ts,
                "updated_at": ts,
                "message_count": 4,
            })
        })
        .collect()
}

fn connected(s: &mut State) {
    s.cfg.url = "http://homelab.lan:9130".into();
    // Sends model.list (1), session.list archived=false (2), cron.list (3), project.list (4).
    s.h.on_inbound(Inbound::Connected);
    reply(
        s,
        1,
        json!({
            "providers": [
                {"slug": "anthropic", "name": "Anthropic", "models": ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]},
                {"slug": "deepseek", "name": "DeepSeek", "models": ["deepseek-flash", "deepseek-reasoner"],
                 "effort_levels": {"deepseek-reasoner": ["low", "high", "xhigh"]}},
                {"slug": "openrouter", "name": "OpenRouter", "models": []},
            ],
            "default": {"provider": "anthropic", "modelId": "claude-sonnet-5-5"},
        }),
    );
    reply(s, 2, json!({"sessions": session_rows()}));
    let archived_id = s.h.last_id(); // session.list archived=true (triggered by first list reply)
    reply(s, archived_id, json!({"sessions": []}));
    reply(s, 3, json!({"jobs": []}));
    reply(s, 4, json!({"projects": []}));
}

fn projects(s: &mut State) {
    exchanges(s);
    s.open_projects();
    let id = s.h.last_id();
    reply(s, id, json!({"projects":[
        {"id":"home","name":"Home lab","description":"Backups, scheduled jobs and home automation.","session_ids":["s1","s7"]},
        {"id":"trips","name":"Travel","session_ids":["s5","t1"]},
        {"id":"food","name":"Weekly menu","session_ids":["s2","t2"]},
        {"id":"dev","name":"Development","session_ids":["s4"]}
    ]}));
}

fn exchange_items() -> Value {
    json!([
        {"entry_id": "e11", "kind": "user", "text": "can you clean up backup.sh? it's gotten messy"},
        {"entry_id": "e12", "kind": "tool", "tool_call_id": "tc-1", "tool_name": "read_file", "tool_context": "~/scripts/backup.sh", "tool_summary": "read 42 lines", "done": true},
        {"entry_id": "e13", "kind": "assistant", "text": "Done: the paths are variables now, and it starts with `set -euo pipefail`."},
        {"entry_id": "e14", "kind": "user", "text": "also make it log to /var/log/backup.log"},
        {"entry_id": "e15", "kind": "assistant", "text": "Added `exec >>/var/log/backup.log 2>&1` after the shebang."},
    ])
}

/// A finished two-exchange chat: what edit, rewind and fork act on.
fn exchanges(s: &mut State) {
    connected(s);
    s.open(Some("s1".into()));
    let id = s.h.last_id(); // session.get
    reply(
        s,
        id,
        json!({
            "session": {
                "id": "s1",
                "title": "Refactor the backup script",
                "provider": "deepseek",
                "model": "deepseek-flash",
                "created_at": 1_765_000_000_000i64,
                "updated_at": 1_765_000_060_000i64,
            },
            "items": exchange_items(),
            "todos": [],
            "subagents": [],
            "pending_prompts": [],
            "running": false,
        }),
    );
}

/// Editing the first message in place (`--size 390x844` for a phone).
fn edit(s: &mut State) {
    exchanges(s);
    s.start_edit("s1", 0);
    s.edit = rune::TextEdit::new("can you clean up backup.sh and add logging?");
}

/// The first message's actions under the pointer, then a rewind to the first reply: one atomic
/// `session.rewind` drops the second exchange and reloads the session.
fn rewind(s: &mut State) {
    exchanges(s);
    s.rewind_to("s1", 2);
    let rw = s.h.last_id();
    assert!(s.h.chats["s1"].rewinding);
    reply(s, rw, json!({"ok": true, "restored_text": "also make it log to /var/log/backup.log"}));
    let get_id = s.h.last_id(); // session.get reload (after refresh_list)
    let list_id = get_id - 1;
    reply(s, list_id, json!({"sessions": session_rows()}));
    let first_exchange: Vec<Value> = exchange_items().as_array().unwrap()[..3].to_vec();
    reply(
        s,
        get_id,
        json!({
            "session": {"id": "s1", "title": "Refactor the backup script", "provider": "deepseek", "model": "deepseek-flash"},
            "items": first_exchange,
            "running": false,
        }),
    );
    assert!(!s.h.chats["s1"].rewinding);
    assert_eq!(s.h.chats["s1"].turns(), 1);
    s.hover_msg = Some(("s1".into(), 0));
}

/// The right-click / long-press menu on the first reply.
fn menu(s: &mut State) {
    exchanges(s);
    s.msg_menu = Some(("s1".into(), 2, rune::PointerPress { x: 300.0, y: 200.0 }));
}

/// A fork from the first reply: one atomic `session.fork` creates the branch through `e13`.
fn fork(s: &mut State) {
    exchanges(s);
    s.fork_at("s1", 2);
    let fork_id = s.h.last_id();
    s.on_inbound(Inbound::Frame(json!({
        "jsonrpc": "2.0",
        "id": fork_id,
        "result": {
            "session": {
                "id": "s1b",
                "title": "Refactor the backup script #2",
                "provider": "deepseek",
                "model": "deepseek-flash",
                "updated_at": 1_765_000_120_000i64,
                "message_count": 2,
            }
        }
    })));
    let get_id = s.h.last_id(); // session.get for s1b (after refresh_list)
    reply(
        s,
        get_id,
        json!({
            "session": {"id": "s1b", "title": "Refactor the backup script #2", "provider": "deepseek", "model": "deepseek-flash"},
            "items": [
                {"entry_id": "f1", "kind": "user", "text": "can you clean up backup.sh? it's gotten messy"},
                {"entry_id": "f2", "kind": "tool", "tool_call_id": "tc-1", "tool_name": "read_file", "tool_context": "~/scripts/backup.sh", "done": true},
                {"entry_id": "f3", "kind": "assistant", "text": "Done: the paths are variables now, and it starts with `set -euo pipefail`."},
            ],
            "running": false,
        }),
    );
    assert_eq!(s.h.selected.as_deref(), Some("s1b"));
    assert!(!s.h.forking);
    assert_eq!(s.h.chats["s1b"].turns(), 1);
}

fn demo(s: &mut State) {
    connected(s);
    s.open(Some("s1".into()));
    let id = s.h.last_id(); // session.get
    reply(
        s,
        id,
        json!({
            "session": {"id": "s1", "title": "Refactor the backup script", "provider": "deepseek", "model": "deepseek-flash"},
            "items": [
                {"entry_id": "e1", "kind": "user", "text": "can you clean up backup.sh? it's gotten messy"},
                {"entry_id": "e2", "kind": "assistant", "text": "Sure. I'll read it first and then propose a tidier version.\n\n- keep the **rsync** flags as they are\n- move the paths into variables\n- add `set -euo pipefail`"},
                {"entry_id": "e3", "kind": "tool", "tool_call_id": "tc-0", "tool_name": "read_file", "tool_context": "~/scripts/backup.sh", "done": true},
            ],
            "running": false,
        }),
    );
    event(s, "turn.start", "s1", json!({"turn_id": "t-demo", "fence_token": 1, "entry_id": "e1"}));
    event(s, "tool.start", "s1", json!({"turn_id": "t-demo", "tool_call_id": "t1", "name": "terminal", "context": "bash -n ~/scripts/backup.sh"}));
    event(s, "tool.done", "s1", json!({"turn_id": "t-demo", "tool_call_id": "t1", "summary": "syntax OK"}));
    event(
        s,
        "turn.delta",
        "s1",
        json!({"turn_id": "t-demo", "delta": "Here's the cleaned-up script:\n\n```bash\n#!/usr/bin/env bash\nset -euo pipefail\nSRC=\"$HOME/data\"\nDST=\"/mnt/backup\"\nrsync -a --delete \"$SRC/\" \"$DST/\"\n```\n"}),
    );
    event(
        s,
        "prompt.requested",
        "s1",
        json!({
            "prompt_id": "p-1",
            "kind": "approval",
            "data": {
                "command": "cp ~/scripts/backup.sh ~/scripts/backup.sh.bak && mv /tmp/backup.sh ~/scripts/backup.sh",
                "reason": "Overwrite ~/scripts/backup.sh",
                "choices": ["once", "session", "deny"],
            }
        }),
    );
    // A turn finishing in another chat marks it unread; a running one shows busy.
    s.h.chats.entry("s2".into()).or_default().unread = true;
    s.h.chats.entry("s4".into()).or_default().running = true;
}

/// A run of tool calls folded to one line and a question whose choices are whole sentences
/// (`--size 390x844` for a phone).
fn ask(s: &mut State) {
    connected(s);
    s.list_open = false;
    s.open(Some("s5".into()));
    let id = s.h.last_id();
    reply(
        s,
        id,
        json!({
            "session": {"id": "s5", "title": "Flight options to Lisbon", "provider": "deepseek", "model": "deepseek-flash"},
            "items": [
                {"entry_id": "e1", "kind": "user", "text": "find me flights to Lisbon next month"},
            ],
            "running": false,
        }),
    );
    event(s, "turn.start", "s5", json!({"turn_id": "t-ask", "fence_token": 1, "entry_id": "e1"}));
    for (n, (name, ctx)) in [
        ("web_search", "flights to Lisbon in January from Montevideo"),
        ("browser_navigate", "https://www.example-airline.com/booking/search?from=MVD&to=LIS"),
        ("browser_snapshot", ""),
    ]
    .iter()
    .enumerate()
    {
        let tid = format!("t{n}");
        event(s, "tool.start", "s5", json!({"turn_id": "t-ask", "tool_call_id": tid, "name": name, "context": ctx}));
        event(s, "tool.done", "s5", json!({"turn_id": "t-ask", "tool_call_id": tid, "summary": ""}));
    }
    event(
        s,
        "prompt.requested",
        "s5",
        json!({
            "prompt_id": "p-ask",
            "kind": "clarify",
            "data": {
                "questions": [{
                    "qid": "q1",
                    "question": "Which of these itineraries should I look at more closely?",
                    "choices": [
                        "The cheapest one, with a 9 hour layover in São Paulo and a late-night arrival",
                        "The fastest one, direct with TAP on the 14th, about 40% more expensive",
                        "Something in between: one short layover in Madrid, arriving in the afternoon",
                    ]
                }]
            }
        }),
    );
}

/// A reply with a table wider than a phone, which scrolls sideways (`--size 390x844`).
fn table(s: &mut State) {
    connected(s);
    s.list_open = false;
    s.open(Some("s5".into()));
    let id = s.h.last_id();
    reply(
        s,
        id,
        json!({
            "session": {"id": "s5", "title": "Flight options to Lisbon", "provider": "deepseek", "model": "deepseek-flash"},
            "items": [
                {"entry_id": "e1", "kind": "user", "text": "compare the flights"},
                {"entry_id": "e2", "kind": "assistant", "text": "Here are the options:

| Airline | Departure | Arrival | Layovers | Duration | Price (USD) | Baggage |
|---|---|---|---|---|---|---|
| TAP Air Portugal | 2027-01-14 22:05 | 2027-01-15 13:40 | none | 11h 35m | $1,480 | 1 × 23 kg |
| LATAM | 2027-01-14 06:10 | 2027-01-15 07:55 | São Paulo (GRU), 9h 20m | 21h 45m | $890 | carry-on only |
| Iberia | 2027-01-14 13:30 | 2027-01-15 12:15 | Madrid (MAD), 2h 05m | 18h 45m | $1,120 | 1 × 23 kg |

The Iberia one is the best balance."},
            ],
            "running": false,
        }),
    );
}

/// A scheduled job run with a collapsed cron prompt, tool run, and background-process notice.
fn system_messages(s: &mut State) {
    connected(s);
    if let Some(row) = s.h.sessions.iter_mut().find(|r| r.id == "c1") {
        row.source = "cron".into();
    }
    s.list_open = false;
    s.open(Some("c1".into()));
    let id = s.h.last_id();
    reply(
        s,
        id,
        json!({
            "session": {"id": "c1", "title": "Morning briefing · Dec 06 08:00", "provider": "deepseek", "model": "deepseek-flash"},
            "items": [
                {"entry_id": "e1", "kind": "user", "text": "[IMPORTANT: You are running as a scheduled cron job. There is no user present to answer questions.\n\nCheck disk space, run the nightly release build in /home/admin/Projects/gyr, and report the summary.]"},
                {"entry_id": "e2", "kind": "tool", "tool_call_id": "tc-1", "tool_name": "terminal", "tool_context": "bash release.sh build", "done": true},
                {"entry_id": "e3", "kind": "tool", "tool_call_id": "tc-2", "tool_name": "terminal", "tool_context": "gh release view desktop-v0.4.20", "done": true},
                {"entry_id": "e4", "kind": "assistant", "text": "The build session is running in /home/admin/Projects/gyr. I will report the release URLs when it finishes."},
                {"entry_id": "e5", "kind": "user", "text": "[IMPORTANT: Background process proc_f0d9ea4279f2 completed normally (exit code 0).\nCommand: cd /home/admin/Projects/gyr && agy --dangerously-skip-permissions --effort high -p=\"Pull the latest changes from GitHub into this checkout (git pull --ff-only on main). Then build and publish the latest release, following release.sh in this repo.\"]"},
                {"entry_id": "e6", "kind": "assistant", "text": "The background build finished cleanly and the release artifacts are ready."},
            ],
            "running": false,
        }),
    );
}

fn archive(s: &mut State) {
    demo(s);
    s.h.archived_loaded = true;
    s.h.archived_sessions = vec![
        crate::hermes::SessionRow { id: "a1".into(), title: "Old server migration".into(), preview: "moved nginx".into(), source: "gyr".into(), started_at: 1_760_000_000.0, message_count: 8 },
        crate::hermes::SessionRow { id: "a2".into(), title: "Tax receipts 2025".into(), preview: "pdf summary".into(), source: "gyr".into(), started_at: 1_759_000_000.0, message_count: 4 },
    ];
    s.archive_open = true;
}

fn settings(s: &mut State) {
    connected(s);
    s.cfg.set_model_visible("anthropic", "claude-haiku-5-5", false);
    s.open_settings();
}

/// The chat list as a phone shows it, full screen (`--size 390x844`); wide windows show the demo.
fn list(s: &mut State) {
    demo(s);
    s.list_open = true;
}

/// A long draft in the composer, with a word wider than the box: it wraps and grows (`--size 390x844` for a phone).
fn draft(s: &mut State) {
    demo(s);
    let text = "Can you check this token: hhhkjjjjjkzkdkfkkddnjdkdkdjdjskdkdndhhhkjjjjjkzkdkfkkddnjdkdkdjdjskdkdnd and tell me what it is?";
    s.composer = rune::TextEdit::new(text);
    s.composer.focused = true;
}

fn search(s: &mut State) {
    demo(s);
    s.filter = rune::TextEdit::new("lisbon");
    s.h.search("lisbon");
    let id = s.h.last_id(); // session.search
    reply(
        s,
        id,
        json!({
            "matches": [
                {"session_id": "s5", "title": "Flight options to Lisbon", "snippet": "…cheapest >>>Lisbon<<< flight is…"},
                {"session_id": "s9", "title": "Weekend plans", "snippet": "maybe a trip to >>>Lisbon<<< in March"},
            ]
        }),
    );
    s.h.set_archived("s3", true); // shows the Undo banner
}

fn rename(s: &mut State) {
    demo(s);
    s.start_rename("s2");
}

fn cron(s: &mut State) {
    connected(s);
    s.open_cron();
    let id = s.h.last_id(); // cron.list
    reply(
        s,
        id,
        json!({
            "jobs": [
                {
                    "id": "a1",
                    "name": "Morning briefing",
                    "schedule": "0 8 * * *",
                    "prompt": "Summarise my calendar, the weather and unread email for today.",
                    "deliver_push": true,
                    "enabled": true,
                    "next_run_at": "2026-12-07T08:00:00+00:00",
                    "last_run_at": "2026-12-06T08:00:01+00:00",
                    "last_status": "ok",
                },
                {
                    "id": "b2",
                    "name": "Backup check",
                    "schedule": "every 6h",
                    "prompt": "Check the last restic snapshot is under 6 hours old.",
                    "deliver_push": false,
                    "enabled": true,
                    "next_run_at": "2026-12-06T12:00:00+00:00",
                    "last_status": "error",
                    "last_error": "restic: repository locked",
                },
                {
                    "id": "c3",
                    "name": "Weekly digest",
                    "schedule": "0 18 * * 5",
                    "prompt": "Digest of this week's GitHub notifications.",
                    "deliver_push": true,
                    "enabled": false,
                },
            ]
        }),
    );
    // Runs of a deleted task: one that never got a message (hidden), and one with no title whose
    // preview is Gyr's cron preamble (named by its time instead).
    let row = |id: &str, preview: &str, count| crate::hermes::SessionRow {
        id: id.into(),
        title: String::new(),
        preview: preview.into(),
        source: "cron".into(),
        started_at: 1_765_000_000.0,
        message_count: count,
    };
    s.h.sessions.push(row("c6", "", 0));
    s.h.sessions.push(row("c7", "[IMPORTANT: You are running as a scheduled cron job. There is no user present", 4));
    s.workspace.planning = true;
    s.workspace.idea = rune::TextEdit::new("Remind me to water the plants on Tuesdays and Fridays at 7 pm");
}

/// The f95 watchdog as the server reports it: a script-only task whose only run chats are the
/// two archived ones from before the task stopped waking an agent (real payloads, 2026-12-30).
fn script_only_history(s: &mut State) {
    // The f95 watchdog as the server reports it: a script-only task whose only run chats are the
    // two archived ones from before the task stopped waking an agent (real payloads, 2026-12-30).
    s.cfg.url = "http://homelab.lan:9130".into();
    s.h.on_inbound(Inbound::Connected);
    reply(s, 1, json!({"providers": [], "default": {"provider": "anthropic", "modelId": "claude-sonnet-5-5"}}));
    reply(s, 2, json!({"sessions": []}));
    let archived_id = s.h.last_id(); // session.list archived=true (sent after the first list reply)
    reply(s, archived_id, json!({"sessions": [
        {"id": "5671", "title": "Cron: f95 games watch", "preview": "Watchdog fixed and verified. It runs daily at 09:00 Uruguay time without an LLM.", "archived": true, "created_at": 1_798_027_200_120i64, "updated_at": 1_798_139_521_982i64},
        {"id": "2219", "title": "Cron: f95 games watch", "preview": "[SILENT]", "archived": true, "created_at": 1_797_940_800_037i64, "updated_at": 1_797_940_855_234i64}
    ]}));
    reply(s, 4, json!({"projects": []}));
    reply(s, 3, json!({"jobs": []}));
    s.open_cron();
    let jobs_id = s.h.last_id();
    reply(s, jobs_id, json!({"jobs": [{
        "id": "7f8bc0c613f2",
        "name": "f95 games watch",
        "schedule": "0 9 * * *",
        "trigger_type": "schedule",
        "trigger_summary": "Daily at 09:00",
        "prompt": "Script-only watchdog. The script is the job.",
        "deliver_push": true,
        "enabled": true,
        "script_only": true,
        "last_run_at": "2026-12-30T12:00:00Z",
        "last_status": "ok (script_only)",
        "run_count": 1
    }]}));
    s.workspace.planning = false;
    // Opening the history asks for the run log: one run today (the hit the state file already held),
    // next to the two archived run chats from before the task became script-only.
    s.cron_history_job = Some("7f8bc0c613f2".into());
    s.h.cron_runs("7f8bc0c613f2");
    let runs_id = s.h.last_id();
    reply(s, runs_id, json!({"runs": [{
        "id": 1,
        "job_id": "7f8bc0c613f2",
        "started_at": 1_798_643_493_044i64,
        "status": "ok (script_only)",
        "detail": "f95 top 20 (ntr/swinging) has 1 new game(s):\n\n#20 Nothing Is Forever [v0.8.3] [MrSilverLust] — 4.5 stars, 198 reviews, tags: ntr, swinging\nhttps://f95zone.to/threads/nothing-is-forever-v0-8-3-mrsilverlust.87506/",
        "source": "manual"
    }]}));
}

fn skills(s: &mut State) {
    connected(s);
    s.open_skills();
    let id = s.h.last_id(); // skill.list
    let skill = |name: &str, desc: &str, cat: &str, on: bool| {
        json!({"name": name, "description": desc, "category": cat, "enabled": on})
    };
    reply(
        s,
        id,
        json!({
            "repo": "fpanizza1/gyr-skills",
            "skills": [
                skill("claude-code", "Delegate coding to Claude Code CLI (features, PRs).", "autonomous-ai-agents", true),
                skill("codex", "Delegate coding to OpenAI Codex CLI (features, PRs).", "autonomous-ai-agents", false),
                skill("homelab-health-watchdog", "Check disks, containers and backups on the homelab and report anything off.", "devops", true),
                skill("tailscale-funnel-public-service", "Expose a local service publicly through Tailscale Funnel.", "devops", true),
                skill("email-inbox-triage", "Sort unread mail into act / read / archive and draft replies.", "email", true),
                skill("himalaya", "Read and send email from the terminal with himalaya.", "email", true),
                skill("obsidian", "Read and write notes in an Obsidian vault.", "note-taking", false),
                skill("docx", "Create and edit Word documents.", "productivity", true),
                skill("notion", "Search and update Notion pages and databases.", "productivity", false),
                skill("pdf", "Read, merge, split and fill PDFs.", "productivity", true),
                skill("arxiv", "Search arXiv and summarise papers.", "research", true),
                skill("sheerid-verification-triage", "", "", true),
            ],
        }),
    );
}

/// A turn in progress: the agent's task list (open), two workers (one done), context at 72%.
fn progress(s: &mut State) {
    connected(s);
    s.open(Some("s1".into()));
    let id = s.h.last_id(); // session.get
    reply(
        s,
        id,
        json!({
            "session": {"id": "s1", "title": "Refactor the backup script", "provider": "deepseek", "model": "deepseek-flash"},
            "items": exchange_items(),
            "context": {"used": 92000, "window": 128000, "percent": 72.0},
            "running": false,
        }),
    );
    s.h.send("tidy the whole scripts folder".into());
    event(s, "turn.start", "s1", json!({"turn_id": "t-prog", "fence_token": 1, "entry_id": "e16"}));
    event(
        s,
        "todo.updated",
        "s1",
        json!({
            "todos": [
                {"id": "1", "content": "List the scripts and what each does", "status": "completed"},
                {"id": "2", "content": "Make every script start with set -euo pipefail", "status": "in_progress"},
                {"id": "2a", "content": "backup.sh", "status": "completed", "parent": "2"},
                {"id": "2b", "content": "rotate-logs.sh", "status": "in_progress", "parent": "2"},
                {"id": "3", "content": "Run shellcheck on all of them", "status": "pending"},
            ]
        }),
    );
    event(
        s,
        "subagent.updated",
        "s1",
        json!({"subagent": {"id": "sa-1", "goal": "Check rotate-logs.sh with shellcheck", "status": "running", "last": "shellcheck rotate-logs.sh", "started_at": 1_765_000_000_000i64}}),
    );
    event(
        s,
        "subagent.updated",
        "s1",
        json!({"subagent": {"id": "sa-2", "goal": "Summarise what deploy.sh does", "status": "completed", "last": "It rsyncs build/ to the web host", "started_at": 1_765_000_000_000i64, "finished_at": 1_765_000_014_200i64}}),
    );
    s.todos_open = true;
}

/// Two files picked for the next message.
fn attach(s: &mut State) {
    exchanges(s);
    s.attachments = vec![
        crate::hermes::Attachment::new("rack-photo.jpg", b"\xff\xd8\xff\xe0 fake jpeg".to_vec()),
        crate::hermes::Attachment::new("disk-report.txt", vec![b'x'; 34_000]),
    ];
    s.composer = rune::TextEdit::new("which of these disks should I replace first?");
}

fn models(s: &mut State) {
    demo(s);
    s.choosing_model = true;
}

/// A finished chat with a draft in the composer: the arrow is live.
fn idle(s: &mut State) {
    demo(s);
    event(s, "prompt.resolved", "s1", json!({"prompt_id": "p-1", "outcome": "allow"}));
    event(
        s,
        "turn.delta",
        "s1",
        json!({"turn_id": "t-demo", "delta": "Done. Link: https://www.example.com/calendar/event?eid=MmFjOTRnZWttOXEwaDcwOGduNXBmb2cwaTAgNzI5NDgxZjVkYzBhNzQ3N2NlMjc3YTcyOWEyODkxZjZmE4NjkyNGQ\n"}),
    );
    event(s, "turn.done", "s1", json!({"turn_id": "t-demo", "entry_id": "e10"}));
    s.composer = rune::TextEdit::new("looks good, ship it");
}

/// A newer release is out: the sidebar's update card.
fn update(s: &mut State) {
    demo(s);
    s.update = crate::Update::Available(release());
}

/// An update downloading.
fn updating(s: &mut State) {
    demo(s);
    s.update = crate::Update::Downloading(release(), 42);
}

fn release() -> crate::update::Release {
    crate::update::Release { version: "0.5.0".into(), page: "https://github.com/fpanizza1/gyr/releases".into(), asset: None }
}

/// A newer Gyr server release is out on the connected backend: the sidebar's update card.
fn hermes_update(s: &mut State) {
    demo(s);
    s.h.hermes_update = crate::hermes::HermesUpdate::Available(hermes_release());
}

/// Gyr server is installing its update on the backend.
fn hermes_updating(s: &mut State) {
    demo(s);
    s.h.hermes_update = crate::hermes::HermesUpdate::Updating {
        release: hermes_release(),
        action_id: Some("demo-act".into()),
        detail: "Installing update…".into(),
    };
}

fn hermes_release() -> crate::hermes::HermesRelease {
    crate::hermes::HermesRelease {
        key: "1.0.3".into(),
        current: "1.0.2".into(),
        target: Some("1.0.3".into()),
        behind: Some(4),
        channel: Some("stable".into()),
        branch: None,
        message: None,
    }
}

/// Client-side slash commands on Gyr v1: `/stop` works locally, others report unsupported.
fn slash(s: &mut State) {
    exchanges(s);
    s.h.send("/stop".into());
    s.h.send("/usage".into());
    s.composer = rune::TextEdit::new("/st");
    s.composer.focused = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime, TouchPhase};

    /// A phone: its size and density, system bars, and a scene.
    fn phone_on(scene: fn(&mut State)) -> Runtime<State> {
        let net = crate::net::Net::start(|_| {});
        let mut rt = Runtime::new(crate::new_state(net, crate::config::Config::default()), crate::view, (393.0, 873.0), Env::new(true, 2.75));
        rt.set_touch_controls(true);
        rt.set_safe_area([28.0, 0.0, 24.0, 0.0]);
        scene(&mut rt.state);
        settle(&mut rt);
        rt
    }

    /// A phone: its size and density, system bars, and a finished chat.
    fn phone() -> Runtime<State> {
        phone_on(exchanges)
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..5 {
            rt.frame(0.016);
        }
    }

    fn hold(rt: &mut Runtime<State>, (x, y): (f32, f32)) {
        rt.touch(1, TouchPhase::Started, x, y, 0.0);
        for _ in 0..50 {
            rt.frame(0.016);
        }
        rt.touch(1, TouchPhase::Ended, x, y, 0.81);
        settle(rt);
    }

    fn tap(rt: &mut Runtime<State>, (x, y): (f32, f32)) {
        rt.touch(2, TouchPhase::Started, x, y, 1.0);
        rt.frame(0.016);
        rt.touch(2, TouchPhase::Ended, x, y, 1.05);
        settle(rt);
    }

    fn escape(rt: &mut Runtime<State>) {
        rt.key(rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() });
        settle(rt);
    }

    fn at(rt: &Runtime<State>, key: &str) -> (f32, f32) {
        rt.find(key).unwrap_or_else(|| panic!("no {key} on screen"))
    }

    /// A scene on a desktop-sized window.
    fn desktop(scene: fn(&mut State)) -> Runtime<State> {
        let net = crate::net::Net::start(|_| {});
        let mut rt = Runtime::new(crate::new_state(net, crate::config::Config::default()), crate::view, (1200.0, 800.0), Env::new(false, 1.0));
        scene(&mut rt.state);
        settle(&mut rt);
        rt
    }

    /// The WS RPC calls sent since `from`, as (id, method, params).
    fn calls(rt: &Runtime<State>, from: usize) -> Vec<(u64, String, Value)> {
        rt.state.h.sent[from..]
            .iter()
            .map(|f| (f["id"].as_u64().unwrap(), f["method"].as_str().unwrap().to_owned(), f["params"].clone()))
            .collect()
    }

    fn methods(rt: &Runtime<State>, from: usize) -> Vec<String> {
        calls(rt, from).into_iter().map(|c| c.1).collect()
    }

    fn answer(rt: &mut Runtime<State>, id: u64, result: Value) {
        rt.update(|s, _| {
            s.on_inbound(Inbound::Frame(json!({"jsonrpc": "2.0", "id": id, "result": result})));
        });
        settle(rt);
    }

    fn refuse(rt: &mut Runtime<State>, id: u64, error: Value) {
        rt.update(|s, _| {
            s.on_inbound(Inbound::Frame(json!({"jsonrpc": "2.0", "id": id, "error": error})));
        });
        settle(rt);
    }

    fn http(rt: &mut Runtime<State>, id: u64, v: Value) {
        rt.update(|s, _| {
            s.on_inbound(Inbound::Http { id, result: Some(Ok(v)) });
        });
        settle(rt);
    }

    fn last_command(rt: &Runtime<State>) -> (String, bool, bool) {
        rt.state.h.chats["s1"]
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                crate::hermes::Item::Command { output, error, done, .. } => Some((output.clone(), *error, *done)),
                _ => None,
            })
            .expect("a command line")
    }

    #[test]
    fn long_press_menu_closes_on_tap_outside_and_back() {
        for msg in ["msg/s1/0", "msg/s1/2", "msg/s1/4"] {
            let mut rt = phone();
            let p = at(&rt, msg);
            hold(&mut rt, p);
            assert!(rt.state.msg_menu.is_some(), "a long press on {msg} opens its menu");
            tap(&mut rt, (20.0, 820.0));
            assert!(rt.state.msg_menu.is_none(), "a tap outside closes {msg}'s menu");

            hold(&mut rt, p);
            assert!(rt.state.msg_menu.is_some());
            escape(&mut rt);
            assert!(rt.state.msg_menu.is_none(), "Back closes {msg}'s menu");
        }
    }

    #[test]
    fn long_press_menu_item_runs() {
        let mut rt = phone();
        let p = at(&rt, "msg/s1/0");
        hold(&mut rt, p);
        // Copy, then Edit.
        let edit = at(&rt, "chat-menu-item1");
        tap(&mut rt, edit);
        assert!(rt.state.msg_menu.is_none(), "picking an item closes the menu");
        assert_eq!(rt.state.editing, Some(("s1".to_owned(), 0)), "Edit opens the message for editing");
    }

    #[test]
    fn stop_command_and_unsupported_slash_command_on_gyr() {
        let mut rt = desktop(exchanges);
        // Idle /stop does not send any RPC.
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.send("/stop".into()));
        assert!(rt.state.h.sent[from..].is_empty(), "idle /stop sends no RPC");
        assert_eq!(last_command(&rt), ("Nothing was running".into(), false, true));

        // Unsupported slash commands stay local on Gyr v1.
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.send("/usage".into()));
        assert!(rt.state.h.sent[from..].is_empty(), "unsupported slash command sends no RPC");
        let (out, err, done) = last_command(&rt);
        assert!(done && err && out.contains("aren't supported on Gyr"), "got {out:?}");

        // While a turn is running, /stop sends turn.stop.
        rt.update(|s, _| s.h.send("hello".into()));
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.send("/stop".into()));
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "turn.stop");
        assert_eq!(sent[0].2, json!({"session_id": "s1"}));
        assert_eq!(last_command(&rt), ("Stopped the reply".into(), false, true));
    }

    /// A tap on a link in a reply asks the system to open it, a bare `www.` one too.
    #[test]
    fn tapping_a_link_opens_it() {
        for (reply, want) in [("[Docs](https://example.com/docs)", "https://example.com/docs"), ("www.example.org", "http://www.example.org")] {
            let mut rt = phone();
            let items = &mut rt.state.h.chats.get_mut("s1").unwrap().items;
            items.push(crate::hermes::Item::User { text: "link?".into(), row_id: None, files: Vec::new(), steer: false });
            items.push(crate::hermes::Item::Assistant { text: reply.into(), streaming: false });
            rt.invalidate();
            settle(&mut rt);
            let ([x, y, _, h], _) = rt.presented("item/s1/6").expect("the reply is on screen");
            tap(&mut rt, (x + 12.0, y + h / 2.0));
            assert_eq!(rt.take_url_requests(), vec![want.to_owned()], "tapping {reply:?}");
        }
    }

    /// `MEDIA:<path>` in an assistant reply renders as an inline clickable file chip (icon + name)
    /// that starts a download on press; inline code stays literal.
    #[test]
    fn inline_media_chips_render_and_start_downloads() {
        let mut rt = desktop(demo);
        let items = &mut rt.state.h.chats.get_mut("s1").unwrap().items;
        items.push(crate::hermes::Item::User { text: "send the report".into(), row_id: None, files: Vec::new(), steer: false });
        items.push(crate::hermes::Item::Assistant {
            text: r#"Here is MEDIA:/home/user/quarterly-report.pdf and MEDIA:"/tmp/rack photo.png" (not `MEDIA:/tmp/code.txt`)."#.into(),
            streaming: false,
        });
        rt.invalidate();
        settle(&mut rt);

        let chips: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("media/")))
            .collect();
        assert_eq!(chips.len(), 2, "two inline MEDIA chips, skipping inline code");
        assert_eq!(chips[0].role, "button");
        assert_eq!(chips[0].label.as_deref(), Some("Download quarterly-report.pdf"));
        assert_eq!(chips[1].label.as_deref(), Some("Download rack photo.png"));

        let r = chips[0].rect;
        tap(&mut rt, (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5));
        assert_eq!(
            rt.state.downloads.get("/home/user/quarterly-report.pdf"),
            Some(&crate::FileDownload::Active(0)),
            "clicking the inline chip starts downloading its remote path"
        );
    }

    /// Enter in the composer sends, Shift+Enter breaks the line, and offline the draft stays.
    #[test]
    fn enter_sends_and_shift_enter_breaks_the_line() {
        let enter = |rt: &mut Runtime<State>, shift: bool| {
            let mut ev = rune::KeyEvent::from(rune::Key::Enter);
            ev.mods.shift = shift;
            rt.key(ev);
            settle(rt);
        };
        let mut rt = desktop(attach);
        rt.state.attachments.clear();
        rt.update(|s, _| s.set_composer("Hola".into()));
        rt.state.composer.focused = true;
        rt.invalidate();
        settle(&mut rt);
        let from = rt.state.h.sent.len();

        enter(&mut rt, true);
        assert_eq!(rt.state.composer.text, "Hola\n");
        assert_eq!(rt.state.h.sent.len(), from, "Shift+Enter doesn't send");

        let conn = std::mem::replace(&mut rt.state.h.conn, crate::hermes::Conn::Idle);
        enter(&mut rt, false);
        assert_eq!(rt.state.composer.text, "Hola\n", "offline, the draft stays");
        rt.state.h.conn = conn;

        enter(&mut rt, false);
        assert_eq!(rt.state.composer.text, "");
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "turn.submit");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "text": "Hola"}));
    }

    #[test]
    fn attachments_upload_over_http_before_turn_submit() {
        let mut rt = desktop(attach);
        for key in ["attachments", "att/0", "att/1", "attach"] {
            assert!(rt.find(key).is_some(), "{key} on screen");
        }
        assert!(rt.state.attachments[0].image && !rt.state.attachments[1].image, "a JPEG is an image, a text file isn't");
        let from = rt.state.h.sent.len();
        let before_id = rt.state.h.last_id();
        rt.update(|s, tx| s.send(tx));
        settle(&mut rt);
        assert!(rt.state.attachments.is_empty(), "sent with the message");
        assert_eq!(rt.state.h.sent.len(), from, "waits for HTTP uploads before sending turn.submit");
        let pending = rt.state.h.pending_ids();
        assert!(pending.contains(&(before_id + 1)) && pending.contains(&(before_id + 2)), "two HTTP uploads pending");
        let user = rt.state.h.chats["s1"].items.iter().rev().find_map(|i| match i {
            crate::hermes::Item::User { files, .. } => Some(files.clone()),
            _ => None,
        });
        assert_eq!(user.unwrap(), ["rack-photo.jpg", "disk-report.txt"], "the bubble lists them");

        http(&mut rt, before_id + 2, json!({"id": "up-2", "name": "disk-report.txt", "kind": "file"}));
        assert_eq!(rt.state.h.sent.len(), from, "waits for the image upload too");
        http(&mut rt, before_id + 1, json!({"id": "up-1", "name": "rack-photo.jpg", "kind": "image"}));
        let submit = calls(&rt, from);
        assert_eq!(submit.len(), 1);
        assert_eq!(submit[0].1, "turn.submit");
        assert_eq!(
            submit[0].2,
            json!({
                "session_id": "s1",
                "text": "which of these disks should I replace first?",
                "attachments": ["up-2", "up-1"],
            })
        );
    }

    #[test]
    fn a_failed_upload_fails_the_turn_without_sending() {
        let mut rt = desktop(attach);
        let from = rt.state.h.sent.len();
        let before_id = rt.state.h.last_id();
        rt.update(|s, tx| s.send(tx));
        settle(&mut rt);
        http(&mut rt, before_id + 1, json!({"id": "up-1", "name": "rack-photo.jpg", "kind": "image"}));
        rt.update(|s, _| {
            s.on_inbound(Inbound::Http { id: before_id + 2, result: Some(Err("disk full".into())) });
        });
        settle(&mut rt);
        assert_eq!(rt.state.h.sent.len(), from, "no turn.submit");
        let chat = &rt.state.h.chats["s1"];
        assert!(!chat.running);
        assert!(matches!(chat.items.last(), Some(crate::hermes::Item::Error(e)) if e.contains("disk full")));
    }

    #[test]
    fn a_new_chat_uploads_once_it_exists() {
        let mut rt = desktop(connected);
        rt.update(|s, tx| {
            s.open(None);
            s.attachments = vec![crate::hermes::Attachment::new("a.png", b"\x89PNG\r\n\x1a\n....".to_vec())];
            s.send(tx);
        });
        settle(&mut rt);
        let create = rt.state.h.sent.iter().rev().find(|f| f["method"] == "session.create").expect("a session is created")["id"].as_u64().unwrap();
        let from = rt.state.h.sent.len();
        let before_upload = rt.state.h.last_id();
        answer(&mut rt, create, json!({"session": {"id": "s9", "title": "New chat"}}));
        let upload_id = before_upload + 1;
        assert!(rt.state.h.pending_ids().contains(&upload_id), "HTTP upload started after session.create");
        assert_eq!(rt.state.h.sent.len(), from, "turn.submit waits for upload");
        http(&mut rt, upload_id, json!({"id": "up-png", "name": "a.png", "kind": "image"}));
        let submit = calls(&rt, from);
        assert_eq!(submit.len(), 1);
        assert_eq!(submit[0].1, "turn.submit");
        assert_eq!(submit[0].2, json!({"session_id": "s9", "text": "", "attachments": ["up-png"]}));
    }

    #[test]
    fn a_new_chat_creates_session_with_draft_model_when_set() {
        let mut rt = desktop(connected);
        rt.update(|s, tx| {
            s.open(None);
            s.composer = rune::TextEdit::new("Hola");
            s.send(tx);
        });
        settle(&mut rt);
        let create = rt.state.h.sent.iter().rev().find(|f| f["method"] == "session.create").expect("a session is created");
        assert_eq!(create["params"], json!({}));

        let mut rt2 = desktop(connected);
        rt2.update(|s, tx| {
            s.open(None);
            s.h.pick_model("deepseek", "deepseek-reasoner");
            s.h.pick_effort("high");
            s.composer = rune::TextEdit::new("Hola");
            s.send(tx);
        });
        settle(&mut rt2);
        let create2 = rt2.state.h.sent.iter().rev().find(|f| f["method"] == "session.create").expect("a session is created");
        assert_eq!(create2["params"], json!({"provider": "deepseek", "model": "deepseek-reasoner", "effort": "high"}));
    }

    #[test]
    fn a_turn_done_event_queues_a_notice() {
        let mut rt = desktop(connected);
        rt.update(|s, tx| {
            s.open(None);
            s.composer = rune::TextEdit::new("Hola");
            s.send(tx);
        });
        settle(&mut rt);
        let create = rt.state.h.sent.iter().rev().find(|f| f["method"] == "session.create").unwrap()["id"].as_u64().unwrap();
        answer(&mut rt, create, json!({"session": {"id": "s9", "title": "New chat"}}));
        rt.update(|s, _| {
            event(s, "turn.done", "s9", json!({"turn_id": "t1", "entry_id": "e1", "text": "Listo."}));
        });
        assert_eq!(rt.state.h.notices, vec![("s9".into(), String::new(), "Listo.".into())]);
    }

    #[test]
    fn a_turn_in_a_listed_chat_queues_a_notice_even_before_it_is_opened() {
        let mut rt = desktop(connected);
        rt.update(|s, _| {
            event(s, "turn.done", "s2", json!({"text": "Dinner is planned."}));
        });
        assert_eq!(rt.state.h.notices, vec![("s2".into(), String::new(), "Dinner is planned.".into())]);
    }

    #[test]
    fn a_scheduled_run_still_queues_a_notice() {
        let mut rt = desktop(connected);
        rt.update(|s, _| {
            event(s, "turn.done", "c1", json!({"text": "Your briefing."}));
        });
        assert_eq!(rt.state.h.notices, vec![("c1".into(), String::new(), "Your briefing.".into())]);
    }

    #[test]
    fn an_approval_prompt_event_queues_a_notice_and_responds() {
        let mut rt = desktop(exchanges);
        rt.update(|s, _| {
            event(
                s,
                "prompt.requested",
                "s1",
                json!({
                    "prompt_id": "p-1",
                    "kind": "approval",
                    "data": {"command": "rm -rf build", "reason": "Delete build", "choices": ["once", "deny"]},
                }),
            );
        });
        assert_eq!(rt.state.h.notices, vec![("s1".into(), "Approval needed".into(), "Delete build".into())]);
        let last = rt.state.h.chats["s1"].items.len() - 1;
        assert!(matches!(&rt.state.h.chats["s1"].items[last], crate::hermes::Item::Approval(a) if a.prompt_id.as_deref() == Some("p-1")));
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.answer_approval("s1", last, "once"));
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "prompt.respond");
        assert_eq!(sent[0].2, json!({"prompt_id": "p-1", "decision": "allow"}));
        // The resolved event does not overwrite a card already answered locally.
        rt.update(|s, _| {
            event(s, "prompt.resolved", "s1", json!({"prompt_id": "p-1", "outcome": "allow"}));
        });
        assert!(matches!(&rt.state.h.chats["s1"].items[last], crate::hermes::Item::Approval(a) if a.outcome.as_deref() == Some("once")));
    }

    #[test]
    fn a_clarify_prompt_event_queues_a_notice_and_responds() {
        let mut rt = desktop(exchanges);
        rt.update(|s, _| {
            event(
                s,
                "prompt.requested",
                "s1",
                json!({
                    "prompt_id": "q-1",
                    "kind": "clarify",
                    "data": {
                        "questions": [{
                            "qid": "env",
                            "question": "Which environment?",
                            "choices": ["staging", "production"],
                        }]
                    }
                }),
            );
        });
        assert_eq!(rt.state.h.notices, vec![("s1".into(), "Gyr has a question".into(), "Which environment?".into())]);
        let last = rt.state.h.chats["s1"].items.len() - 1;
        rt.update(|s, _| {
            if let crate::hermes::Item::Clarify(c) = &mut s.h.chats.get_mut("s1").unwrap().items[last] {
                c.questions[0].answer = rune::TextEdit::new("staging");
            }
        });
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.answer_clarify("s1", last, false));
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "prompt.respond");
        assert_eq!(sent[0].2, json!({"prompt_id": "q-1", "decision": {"env": "staging"}}));
    }

    #[test]
    fn a_focused_window_drops_its_notices() {
        let mut rt = desktop(connected);
        rt.state.h.notices.push(("s1".into(), "Done".into(), "All clear.".into()));
        rt.state.post_notices_when_focused(true);
        assert!(rt.state.take_notices(false).is_empty(), "what was read in the app never posts on leaving it");
        rt.state.h.notices.push(("s1".into(), "Done".into(), "All clear.".into()));
        let posted = rt.state.take_notices(false);
        assert_eq!(posted, vec![("s1".into(), "Done".into(), "All clear.".into())]);
        assert!(rt.state.h.notices.is_empty());
    }

    #[test]
    fn stop_sends_turn_stop_for_selected_session() {
        let mut rt = desktop(connected);
        rt.update(|s, tx| {
            s.open(None);
            s.composer = rune::TextEdit::new("Hola");
            s.send(tx);
        });
        settle(&mut rt);
        let create = rt.state.h.sent.iter().rev().find(|f| f["method"] == "session.create").unwrap()["id"].as_u64().unwrap();
        answer(&mut rt, create, json!({"session": {"id": "s9", "title": "New chat"}}));
        rt.update(|s, _| {
            event(s, "turn.start", "s9", json!({"turn_id": "t1", "fence_token": 1, "entry_id": "e1"}));
        });
        settle(&mut rt);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.stop());
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "turn.stop");
        assert_eq!(sent[0].2, json!({"session_id": "s9"}));
    }

    #[test]
    fn steer_and_queue_while_running_are_distinct_and_queue_flushes_after_turn_done() {
        let mut rt = desktop(demo);
        let before = rt.state.h.chats["s1"].items.len();
        assert!(rt.state.h.chats["s1"].running);

        // Primary action while running is Steer.
        let from = rt.state.h.sent.len();
        rt.update(|s, tx| {
            s.set_composer("use pnpm please".into());
            s.send(tx);
        });
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "turn.steer");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "text": "use pnpm please"}));
        assert_eq!(rt.state.h.chats["s1"].items.len(), before + 1);
        assert!(matches!(
            rt.state.h.chats["s1"].items.last(),
            Some(crate::hermes::Item::User { text, steer: true, .. }) if text == "use pnpm please"
        ));
        // The server's echo does not duplicate the optimistic steered message.
        rt.update(|s, _| event(s, "turn.steered", "s1", json!({"turn_id": "t-demo", "text": "use pnpm please"})));
        assert_eq!(
            rt.state.h.chats["s1"].items.iter().filter(|it| matches!(it, crate::hermes::Item::User { text, steer: true, .. } if text == "use pnpm please")).count(),
            1
        );

        // Queue holds the follow-up in its own panel instead of sending it now.
        rt.update(|s, _| s.set_composer("then run the tests".into()));
        let from = rt.state.h.sent.len();
        rt.update(|s, tx| s.send_queue(tx));
        assert_eq!(rt.state.h.sent[from..].len(), 0, "queue waits for the running turn to finish");
        assert_eq!(rt.state.h.chats["s1"].follow_ups.len(), 1);
        settle(&mut rt);
        assert!(rt.presented("queued-panel").is_some(), "queued follow-up panel visible");
        assert!(text_shown(&rt, "then run the tests"));
        assert!(text_shown(&rt, "Sends after this reply"));

        // When the turn finishes, the queued follow-up becomes the next turn.
        let before_flush = rt.state.h.sent.len();
        rt.update(|s, _| event(s, "turn.done", "s1", json!({"turn_id": "t-demo", "text": "Done."})));
        let flushed = calls(&rt, before_flush);
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].1, "turn.submit");
        assert_eq!(flushed[0].2, json!({"session_id": "s1", "text": "then run the tests"}));
        assert!(rt.state.h.chats["s1"].follow_ups.is_empty());
        assert!(matches!(
            rt.state.h.chats["s1"].items.last(),
            Some(crate::hermes::Item::User { text, steer: false, .. }) if text == "then run the tests"
        ));
    }

    #[test]
    fn btw_runs_in_a_side_panel_outside_the_transcript_and_can_be_stopped() {
        let mut rt = desktop(demo);
        let before = rt.state.h.chats["s1"].items.len();
        let from = rt.state.h.sent.len();
        rt.update(|s, tx| {
            s.set_composer("/btw what changed?".into());
            s.send(tx);
        });
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "btw.ask");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "text": "what changed?"}));
        assert_eq!(rt.state.h.chats["s1"].items.len(), before, "/btw stays out of the main transcript");

        rt.update(|s, _| {
            event(s, "btw.start", "s1", json!({"side_id": "btw-1", "question": "what changed?"}));
            event(s, "btw.delta", "s1", json!({"side_id": "btw-1", "delta": "It is "}));
            event(s, "btw.delta", "s1", json!({"side_id": "btw-1", "delta": "faster now."}));
        });
        settle(&mut rt);
        let thread = &rt.state.h.chats["s1"].btw[0];
        assert_eq!(thread.answer, "It is faster now.");
        assert!(thread.running());
        assert!(rt.presented("btw-panel").is_some(), "side panel visible");
        assert!(rt.presented("btw-stop/btw-1").is_some(), "scoped Stop button visible");
        assert!(text_shown(&rt, "what changed?"));
        assert!(text_shown(&rt, "It is faster now."));

        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.stop_btw("s1", "btw-1"));
        let stopped = calls(&rt, from);
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].1, "btw.stop");
        assert_eq!(stopped[0].2, json!({"session_id": "s1", "side_id": "btw-1"}));
        rt.update(|s, _| event(s, "btw.done", "s1", json!({"side_id": "btw-1", "text": "It is ", "status": "aborted"})));
        settle(&mut rt);
        assert_eq!(rt.state.h.chats["s1"].btw[0].status, "aborted");
        assert!(rt.find("btw-stop/btw-1").is_none());
        assert_eq!(rt.state.h.chats["s1"].items.len(), before, "main transcript still untouched");

        // Local slash completion offers /btw.
        rt.update(|s, _| s.set_composer("/b".into()));
        assert!(rt.state.h.slash.items.iter().any(|i| i.display == "/btw"));
    }

    #[test]
    fn fork_at_sends_atomic_session_fork_with_entry_id() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.fork_at("s1", 2));
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.fork");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "entry_id": "e13"}));
        assert!(rt.state.h.forking);

        let from = rt.state.h.sent.len();
        answer(&mut rt, sent[0].0, json!({"session": {"id": "s1b", "title": "Forked chat", "updated_at": 1_765_000_120_000i64}}));
        assert!(!rt.state.h.forking);
        assert_eq!(rt.state.h.selected.as_deref(), Some("s1b"));
        let after = calls(&rt, from);
        assert!(after.iter().any(|(_, m, p)| m == "session.get" && p["session_id"] == "s1b"), "the forked chat loads: {after:?}");
    }

    #[test]
    fn rewind_to_sends_atomic_session_rewind_and_reloads() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.rewind_to("s1", 2)); // keep first exchange, rewind from second user turn (e14)
        assert!(rt.state.h.chats["s1"].rewinding);
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.rewind");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "entry_id": "e14"}));

        let from = rt.state.h.sent.len();
        answer(&mut rt, sent[0].0, json!({"ok": true, "restored_text": "also make it log to /var/log/backup.log"}));
        assert!(!rt.state.h.chats["s1"].rewinding);
        assert_eq!(rt.state.h.chats["s1"].turns(), 1);
        let after = calls(&rt, from);
        assert!(after.iter().any(|(_, m, p)| m == "session.get" && p["session_id"] == "s1"), "reloads session: {after:?}");
    }

    #[test]
    fn edit_sends_atomic_turn_submit_with_edit_entry_id() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.edit("s1", 3, "also log to syslog"));
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "turn.submit");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "text": "also log to syslog", "edit_entry_id": "e14"}));
    }

    /// A message sent while a rewind is on the wire waits for `session.rewind` to finish.
    #[test]
    fn a_message_waits_for_the_rewind() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| {
            s.h.rewind("s1", 0);
            s.h.send("instead".into());
        });
        assert_eq!(methods(&rt, from), ["session.rewind"]);
        let rw_id = calls(&rt, from)[0].0;
        answer(&mut rt, rw_id, json!({"ok": true}));
        let get_id = calls(&rt, from + 1).into_iter().find(|(_, m, _)| m == "session.get").expect("reload after rewind").0;
        answer(&mut rt, get_id, json!({"session": {"id": "s1"}, "items": [], "running": false}));
        let after = calls(&rt, from + 1);
        assert!(after.iter().any(|(_, m, p)| m == "turn.submit" && p["text"] == "instead"), "sent after rewind: {after:?}");
    }

    /// Reconnecting reloads the chat: a message the backend never got goes back in the composer
    /// and is named in the chat; one it did get isn't.
    #[test]
    fn a_message_the_connection_dropped_under_is_kept() {
        for arrived in [false, true] {
            let mut rt = desktop(exchanges);
            rt.update(|s, _| {
                s.h.send("precious".into());
                s.on_inbound(Inbound::Disconnected { reason: "gone".into(), retry_in: Some(std::time::Duration::ZERO) });
                s.on_inbound(Inbound::Connected);
            });
            let get_id = rt.state.h.sent.iter().rev().find(|f| f["method"] == "session.get").unwrap()["id"].as_u64().unwrap();
            let mut items = exchange_items().as_array().unwrap().clone();
            if arrived {
                items.push(json!({"entry_id": "e99", "kind": "user", "text": "precious"}));
            }
            answer(&mut rt, get_id, json!({"session": {"id": "s1"}, "items": items, "running": false}));
            assert_eq!(rt.state.composer.text, if arrived { "" } else { "precious" });
            let named = rt.state.h.chats["s1"].items.iter().any(|i| matches!(i, crate::hermes::Item::Error(e) if e.ends_with("precious")));
            assert_eq!(named, !arrived);
        }
    }

    #[test]
    fn a_refused_edit_gives_the_text_back_and_resyncs() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.edit("s1", 0, "one, again"));
        let id = calls(&rt, from)[0].0;
        let before_err = rt.state.h.sent.len();
        refuse(&mut rt, id, json!({"code": -32000, "message": "entry not found"}));
        assert_eq!(rt.state.composer.text, "one, again");
        assert_eq!(rt.state.h.toast.as_ref().unwrap().text, "Couldn't edit the message: entry not found");
        assert!(calls(&rt, before_err).iter().any(|(_, m, p)| m == "session.get" && p["session_id"] == "s1"), "resyncs after refused edit");
    }

    #[test]
    fn a_long_model_name_leaves_the_send_button_on_screen() {
        let mut rt = phone();
        rt.update(|s, _| s.h.chats.get_mut("s1").unwrap().model = Some(("openrouter".into(), "deepseek/deepseek-v4.1-flash-1017-preview-extended-context".into())));
        settle(&mut rt);
        let ([bx, _, bw, _], _) = rt.presented("composer-action").expect("the send button is drawn");
        let ([cx, _, cw, _], _) = rt.presented("composer").unwrap();
        assert!(bx + bw <= cx + cw + 14.0, "send button ends at {}, past the message box ({})", bx + bw, cx + cw + 14.0);
        assert!(bw >= 24.0, "send button keeps its size ({bw})");
    }

    #[test]
    fn effort_picker_uses_supported_levels_and_reverts_on_error() {
        let mut rt = phone();
        assert!(rt.find("effort-trigger").is_none());
        rt.update(|s, _| s.h.pick_model("deepseek", "deepseek-reasoner"));
        let id = rt.state.h.last_id();
        answer(&mut rt, id, json!({"session": {"id":"s1", "provider":"deepseek", "model":"deepseek-reasoner", "effort":"low"}}));
        settle(&mut rt);
        rt.click("effort-trigger");
        settle(&mut rt);
        assert!(rt.find("effort-option-off").is_none());
        assert!(rt.find("effort-option-default").is_some());
        rt.click("effort-option-xhigh");
        settle(&mut rt);
        let sent = rt.state.h.sent.last().unwrap();
        assert_eq!(sent["method"], "session.update");
        assert_eq!(sent["params"], json!({"session_id":"s1", "effort":"xhigh"}));
        let id = sent["id"].as_u64().unwrap();
        refuse(&mut rt, id, json!({"code": -32000, "message": "unavailable"}));
        assert_eq!(rt.state.h.current().unwrap().effort.as_deref(), Some("low"));
    }

    #[test]
    fn picking_a_model_sends_session_update_and_reverts_on_error() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.pick_model("anthropic", "claude-opus-5-5"));
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "session.update");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "provider": "anthropic", "model": "claude-opus-5-5"}));
        assert_eq!(rt.state.h.current_model(), Some(("anthropic".into(), "claude-opus-5-5".into())));

        refuse(&mut rt, sent[0].0, json!({"code": -32000, "message": "model unavailable"}));
        assert_eq!(rt.state.h.current_model(), Some(("deepseek".into(), "deepseek-flash".into())), "reverts on error");
        assert!(rt.state.h.toast.as_ref().is_some_and(|t| t.error && t.text.contains("model unavailable")));

        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.pick_model("anthropic", "claude-sonnet-5-5"));
        let ok_id = calls(&rt, from)[0].0;
        answer(&mut rt, ok_id, json!({"session": {"id": "s1", "provider": "anthropic", "model": "claude-sonnet-5-5"}}));
        assert_eq!(rt.state.h.current_model(), Some(("anthropic".into(), "claude-sonnet-5-5".into())));
    }

    #[test]
    fn progress_shows_tasks_workers_and_context() {
        let mut rt = desktop(progress);
        let chat = &rt.state.h.chats["s1"];
        assert_eq!(chat.todos.len(), 5);
        assert_eq!(chat.subagents.len(), 2);
        assert!(chat.subagents[0].running() && !chat.subagents[1].running());
        assert_eq!(chat.context, Some((92000, 128000, 72)));
        for key in ["progress", "todos-head", "todos", "todo/2b", "workers-head", "worker/sa-1", "worker/sa-2", "context"] {
            assert!(rt.find(key).is_some(), "{key} on screen");
        }
        // Folding the list shows the current step in its header.
        rt.click("todos-head");
        settle(&mut rt);
        assert!(!rt.state.todos_open);
        assert!(rt.find("todos").is_none());
        // Stop on the running worker sends turn.stop with subagent_id.
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.subagent_stop("s1", "sa-1"));
        let sent = calls(&rt, from);
        assert_eq!(sent[0].1, "turn.stop");
        assert_eq!(sent[0].2, json!({"session_id": "s1", "subagent_id": "sa-1"}));
        // The turn ends: the panel goes once no step is left.
        rt.update(|s, _| {
            event(s, "todo.updated", "s1", json!({"todos": [{"id": "1", "content": "x", "status": "completed"}]}));
            event(s, "subagent.updated", "s1", json!({"subagent": {"id": "sa-1", "status": "interrupted"}}));
            event(
                s,
                "turn.done",
                "s1",
                json!({"turn_id": "t-prog", "text": "Done.", "context": {"used": 64000, "window": 128000, "percent": 50.0}}),
            );
        });
        settle(&mut rt);
        assert!(rt.find("progress").is_none(), "nothing left to show");
        assert_eq!(rt.state.h.chats["s1"].context, Some((64000, 128000, 50)));
        assert_eq!(rt.state.h.chats["s1"].subagents[0].status, "interrupted");
    }

    #[test]
    fn the_phone_composer_fits_attach_progress_and_context() {
        for scene in [progress as fn(&mut State), attach] {
            let net = crate::net::Net::start(|_| {});
            let mut rt = Runtime::new(crate::new_state(net, crate::config::Config::default()), crate::view, (393.0, 873.0), Env::new(true, 2.75));
            rt.set_touch_controls(true);
            scene(&mut rt.state);
            rt.state.list_open = false;
            settle(&mut rt);
            for key in ["attach", "composer"] {
                let (x, _) = rt.find(key).unwrap_or_else(|| panic!("{key} on the phone"));
                assert!((0.0..393.0).contains(&x), "{key} inside the screen");
            }
        }
    }

    #[test]
    fn the_phone_composer_fits_steer_queue_and_stop_while_running() {
        let net = crate::net::Net::start(|_| {});
        let mut rt = Runtime::new(crate::new_state(net, crate::config::Config::default()), crate::view, (393.0, 873.0), Env::new(true, 2.75));
        rt.set_touch_controls(true);
        rt.set_safe_area([28.0, 0.0, 24.0, 0.0]);
        progress(&mut rt.state);
        rt.state.list_open = false;
        rt.state.composer = rune::TextEdit::new("use pnpm instead");
        rt.state.composer.focused = true;
        rt.state.composer_changed();
        settle(&mut rt);
        for key in ["attach", "composer", "composer-queue", "composer-action", "composer-stop"] {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} on the running phone composer"));
            assert!((0.0..393.0).contains(&x), "{key} inside the screen horizontally (x={x})");
            assert!((0.0..873.0).contains(&y), "{key} inside the screen vertically (y={y})");
        }
    }

    #[test]
    fn hermes_update_and_talaria_update_both_display() {
        let mut rt = desktop(update);
        rt.update(|s, _| s.h.hermes_update = crate::hermes::HermesUpdate::Available(hermes_release()));
        settle(&mut rt);
        assert!(rt.find("update").is_some(), "Talaria update card on screen");
        assert!(rt.find("hermes-update").is_some(), "Gyr update card on screen");
    }

    #[test]
    fn server_update_check_and_apply_wire_to_rpc_and_reconnect_clears_it() {
        let mut rt = desktop(connected);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.check_hermes_update());
        let sent = calls(&rt, from);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1, "server.update.check");
        answer(
            &mut rt,
            sent[0].0,
            json!({
                "current": "abc1234",
                "release": {
                    "key": "main@def5678",
                    "current": "abc1234",
                    "target": "def5678",
                    "behind": 2,
                    "channel": "git",
                    "branch": "main",
                    "can_apply": false,
                    "command": "gyr-update",
                    "message": "2 commits behind origin/main: new feature"
                }
            }),
        );
        let release = rt.state.h.hermes_update.release().cloned().expect("server update available");
        assert_eq!(release.target.as_deref(), Some("def5678"));
        assert_eq!(release.behind, Some(2));
        settle(&mut rt);
        assert!(rt.find("hermes-update").is_some());
        assert!(text_shown(&rt, "Gyr def5678"));
        assert!(text_shown(&rt, "Update"));
        assert!(!text_shown(&rt, "Copy command"));
        assert!(text_shown(&rt, "2 commits behind origin/main: new feature"));

        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.start_hermes_update());
        let apply = calls(&rt, from);
        assert_eq!(apply.len(), 1);
        assert_eq!(apply[0].1, "server.update.apply");
        assert!(matches!(rt.state.h.hermes_update, crate::hermes::HermesUpdate::Updating { .. }));
        answer(&mut rt, apply[0].0, json!({"ok": true, "message": "Server update started"}));
        assert!(matches!(
            &rt.state.h.hermes_update,
            crate::hermes::HermesUpdate::Updating { detail, .. } if detail.contains("restarting")
        ));

        // After the server restarts and the app reconnects, it clears the busy card and checks again.
        let from = rt.state.h.sent.len();
        rt.update(|s, _| {
            s.on_inbound(Inbound::Connected);
        });
        let after = calls(&rt, from);
        let check = after
            .iter()
            .find(|(_, method, _)| method == "server.update.check")
            .expect("reconnect checks for server updates");
        answer(&mut rt, check.0, json!({"current": "def5678", "release": null}));
        assert!(matches!(rt.state.h.hermes_update, crate::hermes::HermesUpdate::None));
    }

    #[test]
    fn archiving_and_renaming_use_session_update_and_surface_errors() {
        let mut rt = desktop(connected);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.h.set_archived("s2", true));
        let sent = calls(&rt, from);
        assert_eq!(sent[0].1, "session.update");
        assert_eq!(sent[0].2, json!({"session_id": "s2", "archived": true}));
        assert!(rt.state.h.is_archived("s2"));
        answer(&mut rt, sent[0].0, json!({"session": {"id": "s2", "archived": true}}));
        assert!(rt.state.h.toast.as_ref().is_some_and(|t| !t.error));

        let from2 = rt.state.h.sent.len();
        rt.update(|s, _| s.h.rename("s3", "Weekly standup"));
        let sent2 = calls(&rt, from2);
        assert_eq!(sent2[0].1, "session.update");
        assert_eq!(sent2[0].2, json!({"session_id": "s3", "title": "Weekly standup"}));
        assert_eq!(rt.state.h.row("s3").map(|r| r.title.as_str()), Some("Weekly standup"));

        refuse(&mut rt, sent2[0].0, json!({"code": -32000, "message": "permission_denied"}));
        let toast = rt.state.h.toast.as_ref().expect("error toast");
        assert!(toast.error && toast.text.contains("permission_denied"), "toast: {:?}", toast.text);
    }

    #[test]
    fn desktop_chat_pane_click_and_window_refocus_focus_the_composer() {
        let mut rt = desktop(demo);
        rt.update(|s, _| s.composer.focused = false);
        settle(&mut rt);
        assert!(!rt.state.composer.focused);

        // Clicking empty space in the chat pane focuses the composer.
        let ([x, y, w, h], _) = rt.presented("chat-pane").expect("chat-pane on screen");
        let (cx, cy) = (x + w - 16.0, y + h * 0.4);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        settle(&mut rt);
        assert!(rt.state.composer.focused, "clicking the chat pane focuses the composer");

        // Refocusing the window returns focus to the composer when no other field holds it.
        rt.update(|s, _| {
            s.composer.focused = false;
            s.on_window_focus(false);
            s.on_window_focus(true);
        });
        assert!(rt.state.composer.focused, "refocusing the window focuses the composer");

        // Refocusing the window does not steal focus from the sidebar search box.
        rt.update(|s, _| {
            s.composer.focused = false;
            s.filter.focused = true;
            s.on_window_focus(false);
            s.on_window_focus(true);
        });
        assert!(!rt.state.composer.focused, "sidebar search keeps focus on window refocus");
        assert!(rt.state.filter.focused);
    }

    #[test]
    fn system_message_classifier_recognizes_background_cron_and_notices() {
        use crate::{notice_collapse_summary, system_message_summary};

        let bg_ok = "[IMPORTANT: Background process proc_f0d9ea4279f2 completed normally (exit code 0).\nCommand: cd /home/admin/Projects/gyr && bash release.sh build]";
        assert_eq!(system_message_summary(bg_ok, false, false).as_deref(), Some("Background process · completed"));

        let bg_fail = "[IMPORTANT: Background process proc_1234 exited with exit code 1.\nCommand: bash release.sh publish NEW.md]";
        assert_eq!(system_message_summary(bg_fail, false, false).as_deref(), Some("Background process · exit code 1"));

        let bg_timeout = "[IMPORTANT: Background process proc_5678 timed out after 300s.\nCommand: cargo build]";
        assert_eq!(system_message_summary(bg_timeout, false, false).as_deref(), Some("Background process · timed out"));

        let bg_heartbeat = "[Background process proc_abc heartbeat #2 — still running after 2m (next in 60s when there is new output).\nCommand: cargo build\nOutput since last heartbeat:\nerror: retrying step (exit code 0)]";
        assert_eq!(system_message_summary(bg_heartbeat, false, false).as_deref(), Some("Background process · heartbeat"));

        let bg_watch = "[IMPORTANT: Background process proc_abc matched watch pattern \"READY\".\nCommand: npm run dev\nMatched output:\nServer READY]";
        assert_eq!(system_message_summary(bg_watch, false, false).as_deref(), Some("Background process · watch match"));

        let bg_lost = "[IMPORTANT: Background process proc_abc marked lost because the process backend disappeared (exit code ?).\nCommand: sleep 60]";
        assert_eq!(system_message_summary(bg_lost, false, false).as_deref(), Some("Background process · lost"));

        let bg_batch = "[IMPORTANT: 3 background processes completed. Treat these results as one batch and give one consolidated response.]";
        assert_eq!(system_message_summary(bg_batch, false, false).as_deref(), Some("Background process · completed"));

        let bg_folded = "[IMPORTANT: 2 background process results arrived while this session was busy.]";
        assert_eq!(system_message_summary(bg_folded, false, false).as_deref(), Some("Background process notice"));

        let bg_watch_disabled = "[IMPORTANT: Watch disabled for proc_abc after exceeding the rate limit.]";
        assert_eq!(system_message_summary(bg_watch_disabled, false, false).as_deref(), Some("Background process · watch notice"));

        let deleg_complete = "[ASYNC DELEGATION COMPLETE — deleg_34c1cb93]\nA background subagent you dispatched earlier has finished.\n\nDispatched: 2026-12-20 16:00:00 (2m ago)\nOriginal goal: Run nightly check\nRole: cron_run   Model: deepseek-v4-flash\nStatus: completed   API calls: 150   Duration: 120s\n--- RESULT ---\nAll green.";
        assert_eq!(system_message_summary(deleg_complete, false, false).as_deref(), Some("Subagent notice · completed"));

        let deleg_failed = "[ASYNC DELEGATION COMPLETE — deleg_deadbeef]\nA background subagent you dispatched earlier has finished.\n\nRole: leaf   Model: deepseek-v4-flash\nStatus: failed   Duration: 12s\n--- RESULT ---\nboom";
        assert_eq!(system_message_summary(deleg_failed, false, false).as_deref(), Some("Subagent notice · failed"));

        let deleg_batch = "[ASYNC DELEGATION BATCH COMPLETE — deleg_batch1]\nA background fan-out unit you dispatched earlier — 3 subagent(s) — has finished.";
        assert_eq!(system_message_summary(deleg_batch, false, false).as_deref(), Some("Subagent notice · batch complete"));

        let deleg_batch_err = "[ASYNC DELEGATION BATCH COMPLETE — deleg_batch2]\nA background fan-out unit you dispatched earlier has finished.\n--- ERROR ---\nThe batch did not complete successfully: boom";
        assert_eq!(system_message_summary(deleg_batch_err, false, false).as_deref(), Some("Subagent notice · failed"));

        let deleg_task_failed = "[ASYNC DELEGATION TASK FAILED — deleg_batch1, task 1/3]\nOne subagent in a background fan-out you dispatched has failed while its siblings are still running.\nStatus: failed   Duration: 8s";
        assert_eq!(system_message_summary(deleg_task_failed, false, false).as_deref(), Some("Subagent notice · failed"));

        let sys_note = "[System note: The previous turn was interrupted by restart; the gateway is now back online.]";
        assert_eq!(system_message_summary(sys_note, false, false).as_deref(), Some("System message"));

        let runtime_note = "[Runtime note: Toolsets narrowed for this turn.]";
        assert_eq!(system_message_summary(runtime_note, false, false).as_deref(), Some("System message"));

        let compaction = "[CONTEXT COMPACTION — earlier conversation summarized to free context window]";
        assert_eq!(system_message_summary(compaction, false, false).as_deref(), Some("System message"));

        let cron_runtime = "[CURRENT RUN TIME: Sunday, 2026-12-20 08:00 -03 (UTC-03:00)]\n\nSummarize overnight alerts.";
        assert_eq!(system_message_summary(cron_runtime, false, false).as_deref(), Some("Scheduled job prompt"));

        let cron_response = "Cronjob Response: Morning briefing\nAll services healthy.";
        assert_eq!(system_message_summary(cron_response, false, false).as_deref(), Some("Scheduled job notice"));

        let cron_preamble = "[IMPORTANT: You are running as a scheduled cron job. There is no user present to answer questions.\n\nSummarize overnight alerts.]";
        assert_eq!(system_message_summary(cron_preamble, true, true).as_deref(), Some("Scheduled job prompt"));
        assert_eq!(system_message_summary(cron_preamble, false, false).as_deref(), Some("Scheduled job prompt"));

        let cron_plain = "Check all production hosts, verify backup integrity across every mount point, and report any disk usage above 80%.";
        assert_eq!(system_message_summary(cron_plain, true, true).as_deref(), Some("Scheduled job prompt"));
        assert_eq!(system_message_summary(cron_plain, true, false), None, "follow-up messages in a cron chat stay normal bubbles");
        assert_eq!(system_message_summary(cron_plain, false, true), None, "normal user messages stay normal bubbles");

        let xml_sys = "<system-reminder>Context window is getting full; summarize before continuing.</system-reminder>";
        assert_eq!(system_message_summary(xml_sys, false, false).as_deref(), Some("System message"));

        // Short ordinary user messages never collapse.
        assert_eq!(system_message_summary("why did the backup fail?", true, false), None);
        assert_eq!(system_message_summary("[IMPORTANT: please check this]", false, false), None);

        // Short notices stay inline; long notices collapse.
        assert_eq!(notice_collapse_summary("Stopped"), None);
        let long_notice = "Background worker diagnostic report:\nLine 2 of details\nLine 3 of details\nLine 4 of details";
        assert_eq!(notice_collapse_summary(long_notice).as_deref(), Some("Background worker diagnostic report:"));
    }

    #[test]
    fn long_system_messages_collapse_by_default_and_expand_on_press() {
        let mut rt = desktop(system_messages);
        let long_notice = "Scheduled delivery summary:\nTarget: gyr\nDevices notified: 2\nFull audit log attached for inspection.";
        rt.update(|s, _| {
            let items = &mut s.h.chats.get_mut("c1").unwrap().items;
            items.push(crate::hermes::Item::Notice(long_notice.into()));
            items.push(crate::hermes::Item::User { text: "Thanks, looks good!".into(), row_id: None, files: Vec::new(), steer: false });
        });
        settle(&mut rt);

        assert!(rt.presented("sys/c1/0/toggle").is_some(), "scheduled job prompt has expand control");
        assert!(rt.presented("sys/c1/4/toggle").is_some(), "background process notice has expand control");
        assert!(rt.presented("sys/c1/6/toggle").is_some(), "long notice has expand control");
        assert!(rt.presented("sys/c1/0/card").is_none(), "scheduled job prompt collapsed by default");
        assert!(rt.presented("sys/c1/4/card").is_none(), "background process notice collapsed by default");
        assert!(rt.presented("sys/c1/6/card").is_none(), "long notice collapsed by default");
        assert!(rt.presented("sys/c1/7/toggle").is_none(), "normal user follow-up is not collapsed");
        assert!(rt.presented("c1/1/toggle").is_some(), "Worked tool group has expand control");
        assert!(rt.presented("c1/1/card").is_none(), "Worked tool group collapsed by default");

        let body_text_shown = |rt: &Runtime<State>, needle: &str| {
            rt.elements().into_iter().any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(needle)))
        };
        assert!(!body_text_shown(&rt, "proc_f0d9ea4279f2"), "full background process body hidden while collapsed");
        assert!(body_text_shown(&rt, "Background process · completed"), "concise summary visible while collapsed");
        assert!(body_text_shown(&rt, "Scheduled job prompt"), "scheduled prompt summary visible while collapsed");
        assert!(body_text_shown(&rt, "Thanks, looks good!"), "normal user message stays visible");

        let ([x, y, w, h], _) = rt.presented("sys/c1/4/toggle").expect("bg toggle rect");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(rt.presented("sys/c1/4/card").is_some(), "background process card expands on click");
        assert!(body_text_shown(&rt, "proc_f0d9ea4279f2"), "full background process text reachable when expanded");
        assert!(body_text_shown(&rt, "following release.sh in this repo"), "end of full text reachable when expanded");

        let ([x, y, w, h], _) = rt.presented("sys/c1/4/toggle").expect("bg toggle rect after expand");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(!rt.state.open_tools.contains("sys/c1/4"), "second click removes sys/c1/4 from open_tools");
        for _ in 0..15 {
            rt.frame(0.016);
        }
        assert!(rt.presented("sys/c1/4/card").is_none(), "background process card collapses again on second click");
        assert!(!body_text_shown(&rt, "proc_f0d9ea4279f2"), "full text hidden again after collapse");

        let ([x, y, w, h], _) = rt.presented("sys/c1/6/toggle").expect("long notice toggle rect");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(rt.presented("sys/c1/6/card").is_some(), "long notice card expands on click");
        assert!(body_text_shown(&rt, "Full audit log attached"), "full notice text reachable when expanded");
    }

    #[test]
    fn codex_provider_opens_chatgpt_in_the_browser_and_can_cancel() {
        let mut rt = phone();
        rt.update(|s, _| {
            s.open_settings();
            s.h.models.loaded = true;
            s.h.models.loading = false;
            s.h.models.catalog = vec![crate::hermes::ProviderCatalogEntry {
                id: "openai-codex".into(),
                name: "OpenAI Codex".into(),
                kind: "oauth".into(),
                chatgpt_login: true,
                ..Default::default()
            }];
            s.open_providers_page();
        });
        settle(&mut rt);
        let add = at(&rt, "provider-add-openai-codex");
        tap(&mut rt, add);
        assert!(rt.presented("provider-form-key").is_none());
        let login = at(&rt, "provider-chatgpt-openai-codex");
        tap(&mut rt, login);
        let frame = rt.state.h.sent.last().unwrap();
        assert_eq!(frame["method"], "provider.login");
        let id = frame["id"].as_u64().unwrap();
        let url = "https://auth.openai.com/oauth/authorize?state=demo";
        rt.update(|s, _| {
            s.on_inbound(Inbound::Frame(json!({
                "method": "provider.login.url", "params": {"provider":"openai-codex","url":url}
            })));
        });
        settle(&mut rt);
        let browser = at(&rt, "provider-login-browser");
        tap(&mut rt, browser);
        assert_eq!(rt.take_url_requests(), vec![url.to_owned()]);
        let cancel = at(&rt, "provider-login-cancel");
        tap(&mut rt, cancel);
        assert!(rt.state.h.models.login.as_ref().unwrap().cancelling);
        refuse(&mut rt, id, json!({"message":"ChatGPT sign-in cancelled."}));
        assert!(rt.state.h.models.login.is_none());
        assert!(rt.state.h.models.provider_error.is_none());
    }

    #[test]
    fn settings_model_visibility_controls_filter_picker_and_preserve_current_model() {
        let mut rt = desktop(demo);
        assert_eq!(rt.state.h.current_model(), Some(("deepseek".into(), "deepseek-flash".into())));

        // Opening Settings when models aren't loaded yet requests `model.list`.
        rt.update(|s, _| {
            s.h.models.loaded = false;
            s.h.models.loading = false;
            let before = s.h.sent.len();
            s.open_settings();
            assert!(
                s.h.sent[before..].iter().any(|f| f["method"] == "model.list"),
                "open_settings triggers load_models when connected and not yet loaded"
            );
            s.h.models.loading = false;
            s.h.models.loaded = true;
        });
        settle(&mut rt);

        // Settings shows a compact card with "Manage models…"; clicking it opens the searchable page.
        let ([x, y, w, h], _) = rt.presented("models-manage").expect("Manage models button");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(rt.state.managing_models, "Manage models page opens");

        assert!(rt.presented("models-search").is_some());
        assert!(rt.presented("models-filter-all").is_some());
        assert!(rt.presented("models-filter-anthropic").is_some());
        assert!(rt.presented("models-filter-deepseek").is_some());
        assert!(rt.presented("provider-toggle-anthropic").is_some());
        assert!(rt.presented("provider-toggle-deepseek").is_some());
        assert!(rt.presented("model-toggle-anthropic-claude-haiku-5-5").is_some());
        assert!(rt.presented("model-toggle-deepseek-deepseek-flash").is_some());

        let is_live = |rt: &Runtime<State>, key: &str| {
            rt.elements().into_iter().any(|e| !e.exiting && e.key.as_deref() == Some(key))
        };

        // Provider filter narrows the popup to just the selected provider.
        let ([x, y, w, h], _) = rt.presented("models-filter-anthropic").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert_eq!(rt.state.model_provider_filter.as_deref(), Some("anthropic"));
        assert!(is_live(&rt, "provider-toggle-anthropic"));
        assert!(!is_live(&rt, "provider-toggle-deepseek"));

        // Search narrows further within the provider.
        rt.update(|s, _| s.model_filter = rune::TextEdit::new("haiku"));
        settle(&mut rt);
        assert!(is_live(&rt, "model-toggle-anthropic-claude-haiku-5-5"));
        assert!(!is_live(&rt, "model-toggle-anthropic-claude-opus-5-5"));

        // Clear search and provider filter to show all providers again.
        rt.update(|s, _| {
            s.model_filter = rune::TextEdit::new("");
            s.model_provider_filter = None;
        });
        settle(&mut rt);

        let ([x, y, w, h], _) = rt.presented("provider-toggle-deepseek").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(!rt.state.cfg.is_provider_visible("deepseek"));
        assert!(!rt.state.cfg.is_model_visible("deepseek", "deepseek-flash"));

        let ([x, y, w, h], _) = rt.presented("model-toggle-deepseek-deepseek-flash").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(rt.state.cfg.is_model_visible("deepseek", "deepseek-flash"));
        let ([x, y, w, h], _) = rt.presented("provider-toggle-deepseek").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(!rt.state.cfg.is_provider_visible("deepseek"));
        assert!(!rt.state.cfg.is_model_visible("deepseek", "deepseek-flash"));

        let ([x, y, w, h], _) = rt.presented("model-toggle-anthropic-claude-haiku-5-5").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(rt.state.cfg.is_model_hidden("anthropic", "claude-haiku-5-5"));

        // Leave the page via Done button.
        let ([x, y, w, h], _) = rt.presented("models-dialog-done").expect("Done button");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(!rt.state.managing_models);

        rt.update(|s, _| {
            s.page = crate::Page::Chat;
            s.choosing_model = true;
        });
        settle(&mut rt);
        assert_eq!(rt.state.h.current_model(), Some(("deepseek".into(), "deepseek-flash".into())));
        let model_label = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("model-label"))
            .and_then(|e| e.text);
        assert_eq!(model_label.as_deref(), Some("deepseek-flash"), "composer button keeps current hidden model");
        assert!(rt.presented("model-anthropic-claude-opus-5-5").is_some());
        assert!(rt.presented("model-anthropic-claude-sonnet-5-5").is_some());
        assert!(rt.presented("model-anthropic-claude-haiku-5-5").is_none());
        assert!(rt.presented("model-deepseek-deepseek-flash").is_none());

        rt.update(|s, _| s.cfg.set_provider_visible("anthropic", false));
        settle(&mut rt);
        let has_all_hidden = rt
            .elements()
            .into_iter()
            .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains("All models are hidden")));
        assert!(has_all_hidden, "picker explains all models are hidden");

        rt.update(|s, _| {
            s.choosing_model = false;
            s.open_settings();
        });
        settle(&mut rt);
        let ([x, y, w, h], _) = rt.presented("models-show-all").expect("Show all button");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(!rt.state.cfg.has_hidden_models());

        // Providers tab: add OpenAI with an API key and remove DeepSeek with 2-click confirmation.
        rt.update(|s, _| {
            s.h.models.catalog = vec![
                crate::hermes::ProviderCatalogEntry {
                    id: "deepseek".into(),
                    name: "DeepSeek".into(),
                    chatgpt_login: false,
                    configured: true,
                    source: "Saved key".into(),
                    model_count: 2,
                    kind: "api_key".into(),
                    base_url: String::new(),
                    external_available: false,
                },
                crate::hermes::ProviderCatalogEntry {
                    id: "openai".into(),
                    name: "OpenAI".into(),
                    configured: false,
                    chatgpt_login: true,
                    source: String::new(),
                    model_count: 42,
                    kind: "api_key".into(),
                    base_url: String::new(),
                    external_available: false,
                },
            ];
            s.open_providers_page();
        });
        settle(&mut rt);
        assert!(rt.presented("provider-add-openai").is_some());
        assert!(rt.presented("provider-remove-deepseek").is_some());

        let ([x, y, w, h], _) = rt.presented("provider-add-openai").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert_eq!(rt.state.editing_provider.as_deref(), Some("openai"));
        assert!(rt.presented("provider-chatgpt-openai").is_some());
        rt.update(|s, _| s.provider_key = rune::TextEdit::new("sk-test-123"));
        settle(&mut rt);
        let sent_before = rt.state.h.sent.len();
        let ([x, y, w, h], _) = rt.presented("provider-form-save").expect("Save provider button");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(
            rt.state.h.sent[sent_before..]
                .iter()
                .any(|f| f["method"] == "provider.set" && f["params"]["provider"] == "openai" && f["params"]["api_key"] == "sk-test-123"),
            "Save sends provider.set RPC"
        );

        // Simulate save completion and test 2-click provider removal.
        rt.update(|s, _| s.h.models.saving_provider = None);
        settle(&mut rt);
        let ([x, y, w, h], _) = rt.presented("provider-remove-deepseek").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert_eq!(rt.state.confirm_remove_provider.as_deref(), Some("deepseek"));
        let sent_before = rt.state.h.sent.len();
        let ([x, y, w, h], _) = rt.presented("provider-remove-deepseek").unwrap();
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(
            rt.state.h.sent[sent_before..]
                .iter()
                .any(|f| f["method"] == "provider.remove" && f["params"]["provider"] == "deepseek"),
            "Second Remove click sends provider.remove RPC"
        );
    }

    #[test]
    fn push_open_known_chat_loads_immediately_and_lands_on_fresh_transcript() {
        let mut rt = desktop(exchanges);
        rt.update(|s, _| {
            let mut cached = crate::hermes::Chat::default();
            cached.cached = true;
            cached.items = vec![
                crate::hermes::Item::User { text: "old question".into(), row_id: None, files: Vec::new(), steer: false },
                crate::hermes::Item::Assistant { text: "old cached reply".into(), streaming: false },
            ];
            s.h.chats.insert("s2".into(), cached);
        });
        settle(&mut rt);

        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.open_pushed(crate::PendingOpen::Chat("s2".into())));
        settle(&mut rt);

        assert_eq!(rt.state.h.selected.as_deref(), Some("s2"));
        assert!(rt.state.pending_open.is_none());
        let sent = calls(&rt, from);
        let get_pos = sent
            .iter()
            .position(|(_, m, p)| m == "session.get" && p["session_id"] == "s2")
            .expect("session.get sent immediately for known chat");
        let list_pos = sent
            .iter()
            .position(|(_, m, _)| m == "session.list")
            .expect("refresh_list still requested");
        assert!(get_pos < list_pos, "session.get goes out before session.list: {sent:?}");
        assert!(rt.state.land.as_ref().is_some_and(|(id, _)| id == "s2"), "landing waits for fresh transcript");

        let get_id = sent[get_pos].0;
        let list_id = sent[list_pos].0;
        answer(
            &mut rt,
            get_id,
            json!({
                "session": {"id": "s2", "title": "Grocery list for the week"},
                "items": [
                    {"entry_id": "e1", "kind": "user", "text": "old question"},
                    {"entry_id": "e2", "kind": "assistant", "text": "old cached reply"},
                    {"entry_id": "e3", "kind": "user", "text": "finish the task"},
                    {"entry_id": "e4", "kind": "assistant", "text": "All done with the fresh reply!"},
                ],
                "running": false,
            }),
        );
        assert!(rt.state.land.is_none(), "landing fires once the fresh transcript arrives");
        assert_eq!(rt.state.landed.as_deref(), Some("s2"));
        let shows_fresh = rt
            .elements()
            .into_iter()
            .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains("All done with the fresh reply!")));
        assert!(shows_fresh, "fresh finished response is visible");

        rt.update(|s, _| s.open(Some("s3".into())));
        answer(
            &mut rt,
            list_id,
            json!({
                "sessions": [
                    {"id": "s2", "title": "Grocery list for the week", "updated_at": 10_000, "message_count": 4},
                    {"id": "s3", "title": "", "preview": "summarise today's #general", "updated_at": 5_000, "message_count": 2},
                ]
            }),
        );
        rt.update(|s, _| s.post_notices_when_focused(false));
        assert_eq!(rt.state.h.selected.as_deref(), Some("s3"), "later listing does not override user navigation");
    }

    #[test]
    fn push_open_unknown_chat_waits_for_listing_then_opens() {
        let mut rt = desktop(exchanges);
        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.open_pushed(crate::PendingOpen::Chat("brand-new".into())));
        settle(&mut rt);

        assert_eq!(rt.state.h.selected.as_deref(), Some("s1"), "unknown chat stays on current chat until listed");
        assert!(rt.state.pending_open.is_some());
        let sent = calls(&rt, from);
        assert!(sent.iter().all(|(_, m, _)| m != "session.get"), "no session.get before unknown chat is listed");
        let list_id = sent.iter().find(|(_, m, _)| m == "session.list").expect("refresh_list sent").0;

        let before_get = rt.state.h.sent.len();
        answer(
            &mut rt,
            list_id,
            json!({
                "sessions": [
                    {"id": "brand-new", "title": "Fresh chat", "updated_at": 500_000, "message_count": 2}
                ]
            }),
        );
        rt.update(|s, _| s.post_notices_when_focused(false));
        assert_eq!(rt.state.h.selected.as_deref(), Some("brand-new"));
        assert!(rt.state.pending_open.is_none());
        let after = calls(&rt, before_get);
        assert!(
            after.iter().any(|(_, m, p)| m == "session.get" && p["session_id"] == "brand-new"),
            "unknown chat loads once listing includes it: {after:?}"
        );
    }

    #[test]
    fn push_open_on_cold_start_loads_notified_chat_on_connect() {
        let net = crate::net::Net::start(|_| {});
        let mut rt = Runtime::new(
            crate::new_state(net, crate::config::Config::default()),
            crate::view,
            (393.0, 873.0),
            Env::new(true, 2.75),
        );
        rt.update(|s, _| {
            s.h.sessions = vec![
                crate::hermes::SessionRow { id: "s1".into(), title: "Previous".into(), preview: String::new(), source: "gyr".into(), started_at: 200.0, message_count: 2 },
                crate::hermes::SessionRow { id: "s2".into(), title: "Notified".into(), preview: String::new(), source: "gyr".into(), started_at: 300.0, message_count: 2 },
            ];
            s.open(Some("s1".into()));
            s.open_pushed(crate::PendingOpen::Chat("s2".into()));
        });
        assert_eq!(rt.state.h.selected.as_deref(), Some("s2"));
        assert!(rt.state.pending_open.is_none());
        assert!(rt.state.h.sent.is_empty(), "nothing sent while still disconnected");

        rt.update(|s, _| {
            s.on_inbound(Inbound::Connected);
        });
        let sent = calls(&rt, 0);
        assert!(
            sent.iter().any(|(_, m, p)| m == "session.get" && p["session_id"] == "s2"),
            "notified chat loaded on connect: {sent:?}"
        );
        assert!(
            sent.iter().any(|(_, m, _)| m == "session.list"),
            "session.list sent on connect: {sent:?}"
        );
        assert!(
            !sent.iter().any(|(_, m, p)| m == "session.get" && p["session_id"] == "s1"),
            "previous cached chat s1 is not loaded instead of s2"
        );
    }

    #[test]
    fn sidebar_toast_auto_dismisses_and_newer_toast_survives_stale_timer() {
        let mut rt = desktop(exchanges);
        let toast_live = |rt: &Runtime<State>| {
            rt.elements().into_iter().any(|e| !e.exiting && e.key.as_deref() == Some("toast"))
        };

        rt.update(|s, _| s.set_archived("s2", true));
        settle(&mut rt);
        let (archive_id, archive_secs) = rt.state.toast_timer.expect("archive toast schedules timer");
        assert_eq!(archive_secs, crate::hermes::UNDO_TOAST_SECS);
        assert!(rt.state.h.toast.as_ref().is_some_and(|t| t.id == archive_id && t.undo_archive.as_deref() == Some("s2")));
        assert!(toast_live(&rt), "archive toast is visible in sidebar");

        rt.update(|s, _| s.show_toast("Copied update command", false));
        settle(&mut rt);
        let (newer_id, newer_secs) = rt.state.toast_timer.expect("newer toast schedules timer");
        assert_eq!(newer_secs, crate::hermes::TOAST_SECS);
        assert!(newer_id > archive_id);
        rt.update(|s, _| s.expire_toast(archive_id));
        settle(&mut rt);
        assert_eq!(rt.state.h.toast.as_ref().map(|t| t.id), Some(newer_id), "older timer does not clear newer toast");
        assert!(toast_live(&rt));

        rt.update(|s, _| s.expire_toast(newer_id));
        settle(&mut rt);
        assert!(rt.state.h.toast.is_none());
        assert!(rt.state.toast_timer.is_none());
        assert!(!toast_live(&rt), "expired toast is no longer live");
        for _ in 0..25 {
            rt.frame(0.016);
        }
        assert!(rt.presented("toast").is_none(), "expired toast fades out completely");

        rt.update(|s, _| s.open_settings());
        settle(&mut rt);
        rt.update(|s, _| s.open(Some("s1".into())));
        rt.update(|s, _| s.expire_toast(newer_id));
        settle(&mut rt);
        assert!(rt.state.h.toast.is_none());
        assert!(!toast_live(&rt));
    }

    #[test]
    fn sidebar_toast_dismiss_undo_and_rename_clear_without_resurrection() {
        let mut rt = phone_on(exchanges);
        let toast_live = |rt: &Runtime<State>| {
            rt.elements().into_iter().any(|e| !e.exiting && e.key.as_deref() == Some("toast"))
        };

        rt.update(|s, _| {
            s.list_open = true;
            s.set_archived("s2", true);
        });
        settle(&mut rt);
        let (id1, _) = rt.state.toast_timer.expect("timer scheduled");
        let ([x, y, w, h], _) = rt.presented("toast-dismiss").expect("dismiss button visible");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(rt.state.h.toast.is_none(), "× clears toast immediately");
        assert!(rt.state.toast_timer.is_none(), "× invalidates pending timer");
        assert!(!toast_live(&rt));

        rt.update(|s, _| s.open(Some("s1".into())));
        settle(&mut rt);
        rt.update(|s, _| {
            s.list_open = true;
            s.expire_toast(id1);
        });
        settle(&mut rt);
        assert!(rt.state.h.toast.is_none());
        assert!(!toast_live(&rt));

        rt.update(|s, _| s.set_archived("s3", true));
        settle(&mut rt);
        assert!(rt.state.h.is_archived("s3"));
        let ([x, y, w, h], _) = rt.presented("toast-undo").expect("Undo button visible");
        tap(&mut rt, (x + w * 0.5, y + h * 0.5));
        assert!(!rt.state.h.is_archived("s3"), "Undo restores the archived chat");
        assert!(rt.state.h.toast.is_none(), "Undo clears the toast immediately");
        assert!(rt.state.toast_timer.is_none());
        assert!(!toast_live(&rt));

        rt.update(|s, _| s.set_archived("s4", true));
        settle(&mut rt);
        let (stale_id, _) = rt.state.toast_timer.expect("archive toast timer");
        assert!(toast_live(&rt));

        let from = rt.state.h.sent.len();
        rt.update(|s, _| s.rename("s3", "Renamed chat"));
        settle(&mut rt);
        assert!(rt.state.h.toast.is_none(), "rename clears stale archive toast");
        assert!(rt.state.toast_timer.is_none());
        assert!(!toast_live(&rt));

        let rename_id = calls(&rt, from).first().expect("rename RPC sent").0;
        answer(&mut rt, rename_id, json!({"session": {"id": "s3", "title": "Renamed chat"}}));
        rt.update(|s, _| s.expire_toast(stale_id));
        settle(&mut rt);
        assert!(rt.state.h.toast.is_none(), "completing rename does not resurrect archive toast");
        assert!(!toast_live(&rt));

        rt.update(|s, _| {
            s.open_settings();
            s.show_toast("Couldn't rename: forbidden", true);
        });
        let (err_id, err_secs) = rt.state.toast_timer.expect("error toast timer");
        assert_eq!(err_secs, crate::hermes::TOAST_SECS);
        rt.update(|s, _| {
            s.page = crate::Page::Chat;
            s.list_open = true;
            s.expire_toast(stale_id);
        });
        settle(&mut rt);
        assert_eq!(rt.state.h.toast.as_ref().map(|t| t.id), Some(err_id), "stale timer cannot clear newer error toast after navigation");
        assert!(toast_live(&rt));
    }

    fn text_shown(rt: &Runtime<State>, needle: &str) -> bool {
        rt.elements().into_iter().any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(needle)))
    }

    #[test]
    fn script_only_runs_and_older_run_chats_share_the_history_view() {
        let texts = |rt: &Runtime<State>| -> Vec<String> {
            rt.elements().into_iter().filter(|e| !e.exiting).filter_map(|e| e.text).collect()
        };
        let mut rt = phone_on(script_only_history);

        // The view merges the logged run with the run chats the log does not know: 3 rows, the
        // newest first, and the logged one carries the script output the push showed.
        let mut rows: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.key)
            .filter(|k| k.starts_with("cron-hist-run/"))
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            ["cron-hist-run/0", "cron-hist-run/2219", "cron-hist-run/5671"],
            "rows: {:?}",
            texts(&rt)
        );
        assert!(text_shown(&rt, "Nothing Is Forever"), "logged run detail: {:?}", texts(&rt));
        assert!(text_shown(&rt, "ok (script_only)"), "logged run status: {:?}", texts(&rt));
        assert!(text_shown(&rt, "Watchdog fixed and verified"), "older run chat preview: {:?}", texts(&rt));
        assert!(text_shown(&rt, "3 of 3 runs"), "footer: {:?}", texts(&rt));

        // Closing the view shows the card, which counts the run log (one run today), not the two
        // older run chats.
        rt.update(|s, _| s.cron_history_job = None);
        settle(&mut rt);
        let seen = texts(&rt);
        assert!(seen.iter().any(|t| t == "History (1)"), "card labels: {seen:?}");
        assert!(!seen.iter().any(|t| t == "History (3)"), "run chats do not inflate the count: {seen:?}");
    }

    #[test]
    fn project_creation_and_job_details_are_reachable_on_mobile() {
        let mut rt=phone_on(projects);
        let new=at(&rt,"project-new");
        tap(&mut rt,new);
        assert!(rt.presented("project-name").is_some());

        let mut rt=phone_on(cron);
        rt.update(|s,_|s.workspace.planning=false);
        settle(&mut rt);
        assert!(text_shown(&rt,"Daily at 08:00"));
        let details=at(&rt,"job-details/a1");
        tap(&mut rt,details);
        assert!(text_shown(&rt,"0 8 * * *"));
        assert!(text_shown(&rt,"Summarise my calendar"));
        let [x,y,w,h] = rt.elements().into_iter().find(|e| !e.exiting && e.text.as_deref()==Some("Failed")).unwrap().rect;
        tap(&mut rt,(x+w/2.,y+h/2.));
        assert_eq!(rt.state.workspace.filter,3);
        assert!(text_shown(&rt,"Backup check"));
        assert!(!text_shown(&rt,"Morning briefing"));
        assert!(!text_shown(&rt,"Weekly digest"));
    }

    #[test]
    fn workspace_text_fits_narrow_phones() {
        fn check(rt: &Runtime<State>, width: f32) {
            for e in rt.elements().into_iter().filter(|e| !e.exiting && e.text.is_some()) {
                let [x, _, w, _] = e.rect;
                assert!(x >= -0.5 && x+w <= width+0.5,
                    "{:?} exceeds {width}pt at {:?}",e.text,e.rect);
            }
        }
        for width in [320.,360.,393.] {
            let net = crate::net::Net::start(|_| {});
            let mut rt = Runtime::new(crate::new_state(net, Default::default()), crate::view, (width, 850.), Env::new(true, 2.75));
            rt.set_touch_controls(true);
            rt.set_safe_area([28.,0.,24.,0.]);
            cron(&mut rt.state);
            settle(&mut rt);
            check(&rt,width);
            rt.update(|s,_|{
                s.workspace.planning=false;
                let job=&mut s.h.cron.jobs[0];
                job.name="LongAutomationName".repeat(4);
                job.trigger_summary="https://example.org/".to_owned()+&"path".repeat(18);
                job.last_error="FileNotFound".repeat(6);
                job.prompt="Review the weekly report. ".repeat(9);
                s.workspace.job=Some(job.id.clone());
            });
            settle(&mut rt);
            check(&rt,width);
            assert!(rt.presented("job-title/a1").unwrap().0[3]>32.);
            assert!(text_shown(&rt,"Failed"));
            rt.update(|s,_|{
                projects(s);
                s.h.projects.list[0].name="LongProjectName".repeat(4);
                s.workspace.project=Some("home".into());
            });
            settle(&mut rt);
            check(&rt,width);
            assert!(rt.presented("project-title/home").unwrap().0[3]>32.);
        }
    }

    #[test]
    fn goals_open_on_phone_and_desktop() {
        fn scene(s: &mut State) {
            projects(s);
            s.h.projects.list[0].board = json!({"daily":500000,"used":3200,"parallel":1,"goals":[
                {"id":"test","status":"blocked","objective":"Check backups","budget":150000,"used":3200,"note":"Which drive?",
                 "map":{"destination":"Backup policy","question":"Which drive?","tickets":[
                     {"title":"Which drive?","kind":"grilling","requires":[]},
                     {"title":"How much space?","kind":"task","requires":["Which drive?"]}
                 ]}}
            ]});
        }
        for mut rt in [phone_on(scene), desktop(scene)] {
            let review = at(&rt, "review-inbox-test");
            tap(&mut rt, review);
            assert!(rt.presented("goal-answer").is_some());
            let close = at(&rt, "review-inbox-test");
            tap(&mut rt, close);
            let project = at(&rt, "open-project/home");
            tap(&mut rt, project);
            let new = at(&rt, "goals-new-home");
            tap(&mut rt, new);
            assert!(rt.presented("wayfinder-idea").is_some());
        }
    }

    #[test]
    fn project_management_expands_in_place_and_chat_opens_in_the_same_pane() {
        let mut rt = desktop(projects);
        let project = at(&rt, "open-project/home");
        tap(&mut rt, project);
        let manage = at(&rt, "manage-project/home");
        tap(&mut rt, manage);
        assert_eq!(rt.state.managing_project.as_deref(), Some("home"));
        assert!(rt.presented("projects-body").is_some());
        let ([x, y, _, h], _) = rt.presented("project-chat/home/s7").expect("linked chat");
        tap(&mut rt, (x + 32.0, y + h / 2.0));
        assert_eq!(rt.state.h.selected.as_deref(), Some("s7"));
        assert!(rt.presented("chat-pane").is_some());
    }

    #[test]
    fn harbor_groups_chats_once_and_search_includes_collapsed_projects() {
        let mut rt = desktop(exchanges);
        rt.update(|s, _| s.h.projects_refresh());
        let id = rt.state.h.last_id();
        answer(&mut rt, id, json!({"projects":[
            {"id":"a","name":"Home lab","session_ids":["s1","s4"]},
            {"id":"b","name":"Other","session_ids":["s1","s2"]},
            {"id":"c","name":"Old","archived":true,"session_ids":["s5"]}
        ]}));
        let keys = |s: &State| crate::entries(s).iter().map(|e| crate::entry_key(s, e)).collect::<Vec<_>>();
        assert_eq!(&keys(&rt.state)[..6], ["project:a", "s:s1", "s:s4", "project:b", "s:s2", "h:Recent"]);
        rt.update(|s, _| { s.collapsed_projects.insert("a".into()); });
        assert!(!keys(&rt.state).contains(&"s:s1".to_string()));
        rt.update(|s, _| s.filter = rune::TextEdit::new("backup script"));
        assert_eq!(keys(&rt.state), ["s:s1"]);
    }

    #[test]
    fn model_picker_search_matches_provider_and_model_names() {
        let mut rt = desktop(models);
        rt.update(|s, _| s.picker_filter = rune::TextEdit::new("OPUS"));
        settle(&mut rt);
        assert!(text_shown(&rt, "claude-opus-5-5"));
        assert!(!text_shown(&rt, "claude-sonnet-5-5"));
        rt.update(|s, _| s.picker_filter = rune::TextEdit::new("Anthropic"));
        settle(&mut rt);
        assert!(text_shown(&rt, "claude-sonnet-5-5"));
        assert!(!text_shown(&rt, "deepseek-reasoner"));
        rt.update(|s, _| s.picker_filter = rune::TextEdit::new("no such model"));
        settle(&mut rt);
        assert!(text_shown(&rt, "No matching models"));
    }

    #[test]
    fn harbor_detail_navigation_preserves_the_chat_and_draft() {
        let mut rt = desktop(exchanges);
        rt.update(|s, _| {
            s.composer = rune::TextEdit::new("Keep this draft");
            s.open_settings();
            s.open_providers_page();
        });
        settle(&mut rt);
        let hide = at(&rt, "collapse-sidebar");
        tap(&mut rt, hide);
        assert!(!rt.state.sidebar.is_open());
        let show = at(&rt, "expand-sidebar");
        tap(&mut rt, show);
        assert!(rt.state.sidebar.is_open());
        for _ in 0..30 { rt.frame(0.016); }
        assert!(rt.presented("models-page").is_some());
        assert!(rt.presented("scheduled").is_some());
        assert!(rt.presented("settings-body").is_none());
        let point = at(&rt, "scheduled");
        tap(&mut rt, point);
        assert!(rt.state.page == crate::Page::Cron);
        assert!(!rt.state.managing_models);
        let point = at(&rt, "back-to-chat");
        tap(&mut rt, point);
        assert_eq!(rt.state.h.selected.as_deref(), Some("s1"));
        assert_eq!(rt.state.composer.text, "Keep this draft");
        assert!(rt.presented("chat-pane").is_some());
    }

    #[test]
    fn automations_ui_strings_and_cards_show_badges_and_copy_hook_url() {
        let mut rt = desktop(connected);
        rt.update(|s, _| s.open_cron());
        let list_id = rt.state.h.last_id();
        answer(
            &mut rt,
            list_id,
            json!({
                "jobs": [
                    {
                        "id": "j-sched",
                        "name": "Morning briefing",
                        "schedule": "0 8 * * *",
                        "prompt": "Brief me",
                        "deliver_push": true,
                        "enabled": true
                    },
                    {
                        "id": "j-hook",
                        "name": "GitHub PR hook",
                        "trigger_type": "webhook",
                        "trigger_summary": "POST /api/hooks/github-pr",
                        "webhook_url": "/api/hooks/github-pr",
                        "webhook_secret": "tok123",
                        "cooldown_seconds": 30,
                        "prompt": "Review incoming PR",
                        "deliver_push": true,
                        "enabled": true
                    },
                    {
                        "id": "j-file",
                        "name": "Invoice watcher",
                        "trigger_type": "file_watch",
                        "trigger_summary": "Watch ~/Downloads (.pdf)",
                        "cooldown_seconds": 120,
                        "prompt": "Process new PDF",
                        "deliver_push": false,
                        "enabled": true
                    }
                ]
            }),
        );

        assert!(text_shown(&rt, "Automations"));
        assert!(text_shown(&rt, "Plan automation"));
        assert!(rt.presented("scheduled").is_some(), "sidebar row keeps 'scheduled' key");

        assert!(rt.presented("trigger-badge/j-sched").is_some());
        assert!(rt.presented("trigger-badge/j-hook").is_some());
        assert!(rt.presented("trigger-badge/j-file").is_some());
        assert!(text_shown(&rt, "Schedule"));
        assert!(text_shown(&rt, "Webhook"));
        assert!(text_shown(&rt, "File watch"));
        assert!(text_shown(&rt, "POST /api/hooks/github-pr"));
        assert!(text_shown(&rt, "cooldown 120s"));

        assert!(rt.presented("copy-hook/j-hook").is_some(), "webhook job has Copy hook URL button");
        assert!(rt.presented("copy-hook/j-sched").is_none(), "schedule job has no Copy hook URL button");
        assert!(rt.presented("copy-hook/j-file").is_none(), "file watch job has no Copy hook URL button");

        let p = at(&rt, "copy-hook/j-hook");
        tap(&mut rt, p);
        assert_eq!(rt.state.h.toast.as_ref().map(|t| t.text.as_str()), Some("Copied webhook URL"));
        assert_eq!(
            crate::full_webhook_url(&rt.state.cfg, &rt.state.h.cron.jobs[1]),
            "http://homelab.lan:9130/api/hooks/github-pr?secret=tok123"
        );
    }

    #[test]
    fn guided_automation_starts_a_fresh_chat_without_creating_a_job() {
        for mut rt in [phone_on(connected), desktop(connected)] {
            rt.update(|s, _| s.open_cron());
            let list = rt.state.h.last_id();
            answer(&mut rt, list, json!({"jobs": []}));
            let new = at(&rt, "cron-head-new");
            tap(&mut rt, new);
            assert!(rt.presented("automation-idea").is_some());
            assert!(rt.presented("cron-schedule").is_none());
            let from = rt.state.h.sent.len();
            rt.update(|s, _| {
                s.workspace.idea = rune::TextEdit::new("Notify me about backup failures");
                s.composer = rune::TextEdit::new("unrelated draft");
            });
            settle(&mut rt);
            let start = at(&rt, "automation-chat");
            tap(&mut rt, start);
            let sent = calls(&rt, from);
            assert_eq!(sent[0].1, "session.create");
            answer(&mut rt, sent[0].0, json!({"session":{"id":"setup","title":"New chat"}}));
            let sent = calls(&rt, from);
            assert!(!sent.iter().any(|c| c.1 == "cron.create"));
            let turn = sent.iter().find(|c| c.1 == "turn.submit").unwrap();
            assert_eq!(turn.2["session_id"], "setup");
            let message = turn.2["text"].as_str().unwrap();
            assert!(message.contains("Notify me about backup failures"));
            assert!(message.contains("wait for my confirmation"));
            assert!(!message.contains("unrelated draft"));
            assert!(!rt.state.workspace.planning);
        }
    }
}
