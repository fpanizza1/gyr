use super::*;
use hermes::Project;
use serde_json::{Value, json};

// Translate server labels at display time, preserving the stored history.
fn goal_display_text(value: &str) -> String {
    for prefix in ["Wayfinder · ", "Wayfinder must ", "blocked · Wayfinder must ",
        "Invalid Wayfinder ", "Expected a Wayfinder ", "blocked · Invalid Wayfinder ",
        "blocked · Expected a Wayfinder "] {
        if value.starts_with(prefix) {
            return value.replacen("Wayfinder", "Goals", 1);
        }
    }
    value.to_owned()
}

pub(super) struct Form {
    project: String,
    tab: String,
    selected: String,
    idea: TextEdit,
    budget: TextEdit,
    memory: TextEdit,
    daily: TextEdit,
    parallel: TextEdit,
    answer: TextEdit,
}
impl Default for Form {
    fn default() -> Self {
        Self {
            project: String::new(),
            tab: String::new(),
            selected: String::new(),
            idea: TextEdit::new(""),
            budget: TextEdit::new("150000"),
            memory: TextEdit::new(""),
            daily: TextEdit::new("500000"),
            parallel: TextEdit::new("1"),
            answer: TextEdit::new(""),
        }
    }
}
fn val<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn btn(k: &Kit, label: &str, active: bool, click: impl Fn(&mut State) + 'static) -> El {
    Button::new(label.to_owned())
        .control_size(ControlSize::Small)
        .variant(if active {
            ButtonVariant::Contrast
        } else {
            ButtonVariant::Ghost
        })
        .on_press(click)
        .build(k)
}
fn caption(k: &Kit, t: impl Into<String>) -> El {
    text(t.into())
        .font(k.ty.small)
        .color(k.c.text_muted)
        .wrap_anywhere()
}
fn buttons() -> El {
    row().w_full().items_center().flex_wrap().gap(4.0)
}
fn open(s: &mut State, id: &str, tab: &str, gid: &str) {
    let Some(p) = s.h.projects.list.iter().find(|p| p.id == id) else {
        return;
    };
    let b = &p.board;
    let mut f = Form {
        project: id.into(),
        tab: tab.into(),
        selected: gid.into(),
        memory: TextEdit::new(val(b, "memory")),
        daily: TextEdit::new(&b["daily"].to_string()),
        parallel: TextEdit::new(&b["parallel"].to_string()),
        ..Default::default()
    };
    if let Some(g) = list(b, "goals").iter().find(|g| g["id"] == gid) {
        f.budget = TextEdit::new(&g["budget"].to_string())
    }
    s.goal_form = f;
}
fn send(s: &mut State, action: &str) {
    let f = &s.goal_form;
    let mut params = json!({"project_id":f.project,"goal_id":f.selected,"action":action});
    let fields: &[(&str, &TextEdit)] = match action {
        "settings" => &[("daily", &f.daily), ("parallel", &f.parallel)],
        "resume" => &[("budget", &f.budget)],
        _ => &[],
    };
    for (name, field) in fields {
        let Ok(n) = field.text.trim().parse::<u64>() else {
            s.h.toast("Enter a whole number", true);
            return;
        };
        params[*name] = json!(n);
    }
    match action {
        "wayfinder" => {
            if f.idea.text.trim().is_empty() {
                s.h.toast("Describe your idea first", true);
                return;
            }
            params["idea"] = json!(f.idea.text);
        }
        "settings" => params["memory"] = json!(f.memory.text),
        "resume" => params["answer"] = json!(f.answer.text),
        _ => {}
    }
    if action == "resume"
        && f.answer.text.trim().is_empty()
        && s.h
            .projects
            .list
            .iter()
            .find(|p| p.id == f.project)
            .and_then(|p| {
                list(&p.board, "goals")
                    .iter()
                    .find(|g| g["id"] == f.selected)
            })
            .is_some_and(|g| !val(&g["map"], "question").is_empty())
    {
        s.h.toast("Enter your answer first", true);
        return;
    }
    s.h.goal_command(params);
    if action == "wayfinder" || action == "resume" || action == "settings" {
        s.goal_form.tab.clear();
    }
}
macro_rules! field {
    ($k:expr,$f:expr,$name:ident,$hint:expr) => {
        TextInput::new(&$f.$name)
            .placeholder($hint)
            .width(None)
            .on_edit(|s: &mut State| &mut s.goal_form.$name)
            .build($k)
            .key(concat!("goal-", stringify!($name)))
    };
}
pub(super) fn inbox(s: &State, k: &Kit) -> Option<El> {
    let mut pending = vec![];
    for p in &s.h.projects.list {
        for g in list(&p.board, "goals") {
            if matches!(val(g, "status"), "blocked" | "proposed") {
                pending.push((p, g))
            }
        }
    }
    if pending.is_empty() {
        return None;
    }
    let mut body = col().w_full().gap(8.0).child(
        text(format!("Needs attention · {}", pending.len()))
            .font(k.ty.ui_medium)
            .color(k.c.text_base),
    );
    for (p, g) in pending {
        body = body.child(item(s, k, p, g, true));
    }
    Some(body)
}
fn item(s: &State, k: &Kit, p: &Project, g: &Value, inbox: bool) -> El {
    let id = p.id.clone();
    let gid = val(g, "id").to_owned();
    let f = &s.goal_form;
    let tab = if inbox { "inbox" } else { "detail" };
    let expanded = f.tab == tab && f.selected == gid;
    let status = val(g, "status");
    let map = &g["map"];
    let planning = map.is_object();
    let label = match status {
        "paused" if planning => "Ready",
        "completed" if planning => "Plan ready",
        "blocked" if planning && !val(map, "question").is_empty() => "Your turn",
        "running" => "Running",
        "blocked" => "Blocked",
        "completed" => "Completed",
        "queued" => "Queued",
        "cancelled" => "Cancelled",
        "proposed" => "Proposed",
        "waiting" => "Waiting",
        "paused" => "Paused",
        other => other,
    };
    let mut box_ = col()
        .w_full()
        .gap(7.)
        .padding(12.)
        .radius(9.)
        .fill(if inbox { k.c.layer_01 } else { k.c.layer_02 })
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .child(workspace::status(k, label))
                .child(el().grow(1.))
                .child(
                    btn(
                        k,
                        if expanded { "Close" } else { "Review" },
                        false,
                        move |s| open(s, &id, if expanded { "" } else { tab }, &gid),
                    )
                    .key(format!("review-{tab}-{}", val(g, "id"))),
                ),
        );
    if inbox {
        box_ = box_.child(caption(k, p.name.clone()));
    }
    box_ = box_.child(
        text(val(g, "objective").to_owned())
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .wrap_anywhere(),
    );
    if planning {
        let tickets = list(map, "tickets");
        let done = tickets
            .iter()
            .filter(|t| t["resolution"].is_string())
            .count();
        box_ = box_.child(caption(
            k,
            format!(
                "Goals · {done}/{} decisions · {} tokens",
                tickets.len(),
                g["used"]
            ),
        ));
        if !val(map, "destination").is_empty() {
            box_ = box_.child(caption(k, val(map, "destination")).selectable(true));
        }
    } else if !inbox {
        box_ = box_.child(caption(
            k,
            format!(
                "Priority {}  ·  {} / {} tokens",
                g["priority"], g["used"], g["budget"]
            ),
        ));
    }
    if !val(g, "note").is_empty() && (expanded || inbox || planning) {
        box_ = box_.child(caption(k, goal_display_text(val(g, "note"))).selectable(true));
    }
    if expanded {
        if planning {
            if !val(map, "notes").is_empty() {
                box_ = box_.child(caption(k, val(map, "notes")).selectable(true));
            }
            let tickets = list(map, "tickets");
            for t in tickets {
                let pending = list(t, "requires")
                    .iter()
                    .filter(|name| {
                        !tickets
                            .iter()
                            .any(|x| x["title"] == **name && x["resolution"].is_string())
                    })
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                let state = if t["resolution"].is_string() {
                    "Decided".to_string()
                } else if pending.is_empty() {
                    "Ready".to_string()
                } else {
                    format!("Waiting for {}", pending.join(", "))
                };
                box_ = box_.child(
                    caption(
                        k,
                        format!("{} · {} · {}", state, val(t, "kind"), val(t, "title")),
                    )
                    .selectable(true),
                );
                if let Some(answer) = t["resolution"].as_str() {
                    box_ = box_.child(caption(k, answer).selectable(true));
                }
            }
            for (key, label) in [("fog", "Not yet specified"), ("excluded", "Out of scope")] {
                for line in list(map, key).iter().filter_map(Value::as_str) {
                    box_ = box_.child(caption(k, format!("{label} · {line}")).selectable(true));
                }
            }
            for turn in list(map, "dialogue") {
                box_ = box_.child(caption(
                    k,
                    format!("{}\n{}", val(turn, "question"), val(turn, "answer")),
                ));
            }
        } else {
            box_ = box_.child(caption(
                k,
                format!(
                    "{} · {} · {} verified runs · {}",
                    val(g, "mode"),
                    val(g, "phase"),
                    g["runs"],
                    val(g, "model")
                ),
            ));
            for (key, title) in [
                ("trigger", "Repeat"),
                ("criteria", "Success"),
                ("checkpoint", "Progress"),
                ("decision", "Answer"),
                ("evidence", "Evidence"),
            ] {
                if !val(g, key).is_empty() && g[key] != g["note"] {
                    box_ = box_
                        .child(caption(k, format!("{title} · {}", val(g, key))).selectable(true))
                }
            }
            for dep in list(&p.board, "goals")
                .iter()
                .filter(|d| list(g, "dependencies").contains(&d["id"]))
            {
                box_ = box_.child(caption(
                    k,
                    format!(
                        "Requires · {} ({})",
                        val(dep, "objective"),
                        val(dep, "status")
                    ),
                ));
            }
        }
        let mut actions = buttons();
        if matches!(status, "blocked" | "paused") {
            let asking = !val(map, "question").is_empty();
            if asking || !planning {
                box_ = box_.child(field!(k, f, answer, "Your answer"));
            }
            if !planning || g["used"].as_u64() >= g["budget"].as_u64() {
                box_ = box_
                    .child(caption(k, "Lifetime token budget"))
                    .child(field!(k, f, budget, "Token budget"));
            }
            let label = if asking {
                "Send answer"
            } else if planning {
                "Continue goal"
            } else {
                "Resume"
            };
            actions = actions.child(btn(k, label, true, |s| send(s, "resume")));
        } else if status == "proposed" {
            actions = actions.child(btn(k, "Approve & start", true, |s| send(s, "approve")));
        } else if matches!(status, "queued" | "running" | "waiting") {
            actions = actions.child(btn(k, "Pause", false, |s| send(s, "pause")));
        }
        if !matches!(status, "completed" | "cancelled") {
            actions = actions.child(btn(
                k,
                if planning {
                    "Cancel map"
                } else {
                    "Cancel goal"
                },
                false,
                |s| send(s, "cancel"),
            ))
        }
        let sid = val(g, "session").to_owned();
        if !sid.is_empty() {
            actions = actions.child(btn(k, "Last session", false, move |s| {
                s.open(Some(sid.clone()))
            }))
        }
        box_ = box_.child(actions);
    }
    box_.key(format!("{tab}-{}", val(g, "id")))
}
pub(super) fn panel(s: &State, k: &Kit, p: &Project) -> El {
    let b = &p.board;
    let goals = list(b, "goals");
    let f = &s.goal_form;
    let tab = if f.project == p.id {
        f.tab.as_str()
    } else {
        ""
    };
    let mut nav = buttons();
    for (key, label) in [
        ("new", "Goals"),
        ("settings", "Memory & limits"),
        ("activity", "Activity"),
    ] {
        let id = p.id.clone();
        let selected = tab == key;
        nav = nav.child(
            btn(k, label, selected, move |s| {
                open(s, &id, if selected { "" } else { key }, "")
            })
            .key(format!("goals-{key}-{}", p.id)),
        );
    }
    let mut body = col()
        .w_full()
        .gap(10.)
        .child(caption(
            k,
            format!("Today  ·  {} / {} tokens", b["used"], b["daily"]),
        ))
        .child(nav);
    if tab == "new" {
        body = body
            .child(caption(k, "What are you trying to figure out? Goals will ask questions and map out the decisions before implementation."))
            .child(
                TextArea::new(&f.idea)
                    .auto_grow(2, 6)
                    .return_inserts_newline(true)
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.goal_form.idea)
                    .build(k)
                    .key("wayfinder-idea"),
            )
            .child(btn(k, "Start goal", true, |s| send(s, "wayfinder")));
    } else if tab == "settings" {
        body = body
            .child(caption(
                k,
                "Shared project memory · available to chats and goals",
            ))
            .child(
                TextArea::new(&f.memory)
                    .auto_grow(3, 10)
                    .return_inserts_newline(true)
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.goal_form.memory)
                    .build(k)
                    .key("goal-memory"),
            )
            .child(caption(k, "Daily token budget · resets at midnight UTC"))
            .child(field!(k, f, daily, "Daily budget"))
            .child(caption(
                k,
                "Concurrent goals · 1 to 4, sharing one workspace",
            ))
            .child(field!(k, f, parallel, "Concurrency"))
            .child(btn(k, "Save settings", true, |s| send(s, "settings")));
    } else if tab == "activity" {
        let history = list(b, "history");
        if history.is_empty() {
            body = body.child(caption(k, "No activity yet"))
        }
        for h in history {
            let name = goals
                .iter()
                .find(|g| g["id"] == h["goal"])
                .map(|g| val(g, "objective"))
                .unwrap_or("");
            body = body.child(
                caption(
                    k,
                    format!(
                        "{} · {} tokens · {}\n{}",
                        when(h["at"].as_f64().unwrap_or_default() / 1000.),
                        h["tokens"],
                        name,
                        goal_display_text(val(h, "text"))
                    ),
                )
                .selectable(true),
            );
        }
    }
    if matches!(tab, "new" | "activity" | "settings") {
        return body;
    }
    for g in goals.iter().rev() {
        body = body.child(item(s, k, p, g, false))
    }
    body
}
