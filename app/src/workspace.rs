//! Shared layout and navigation for Projects and Automations.
use super::*;

pub(super) struct View {
    pub project: Option<String>,
    pub job: Option<String>,
    pub filter: usize,
    pub creating: bool,
    pub planning: bool,
    pub idea: TextEdit,
    name: TextEdit,
}

impl Default for View {
    fn default() -> Self {
        Self {
            project: None,
            job: None,
            filter: 0,
            creating: false,
            planning: false,
            idea: TextEdit::new(""),
            name: TextEdit::new(""),
        }
    }
}

/// Keep labels intact and wrap the group on small screens.
pub(super) fn choices(
    k: &Kit,
    labels: &[&str],
    selected: usize,
    pick: fn(&mut State, usize),
) -> El {
    let mut bar = row().w_full().flex_wrap().center_y().gap(5.);
    for (idx, label) in labels.iter().enumerate() {
        bar = bar.child(
            Button::new((*label).to_owned())
                .control_size(ControlSize::Small)
                .variant(if idx == selected {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Ghost
                })
                .on_press(move |s: &mut State| pick(s, idx))
                .build(k),
        );
    }
    bar
}

static REFRESH: rune::Icon = rune::Icon {
    name: "workspace-refresh",
    view: 16.0,
    body: r#"<path d="M13.5 6A5.7 5.7 0 1 0 13 11M13.5 2.5V6H10" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static NEXT: rune::Icon = rune::Icon {
    name: "workspace-next",
    view: 16.0,
    body: r#"<path d="M6 3L11 8L6 13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
pub(super) fn body(s: &State) -> El {
    let narrow = s.narrow.get();
    col()
        .w_full()
        .max_w(850.)
        .px(if narrow { 12. } else { 32. })
        .py(if narrow { 14. } else { 26. })
        .gap(12.)
}
pub(super) fn scroll(body: El) -> El {
    col()
        .w_full()
        .h_full()
        .min_h(0.)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(body)
}
pub(super) fn surface(s: &State, k: &Kit) -> El {
    col()
        .w_full()
        .gap(11.)
        .padding(if s.narrow.get() { 13. } else { 18. })
        .radius(13.)
        .fill(k.c.layer_01)
        .border(1., k.c.border_muted)
}
pub(super) fn divider(k: &Kit) -> El {
    el().w_full().h(1.).fill(k.c.border_muted)
}
fn tile(k: &Kit, icon: &'static rune::Icon) -> El {
    el().size(36., 36.)
        .center()
        .radius(10.)
        .fill(k.c.info.bg)
        .child(rune::icon(icon, 20.).color(k.c.info.fg))
}
pub(super) fn empty(k: &Kit, icon: &'static rune::Icon, title: &str, note: &str) -> El {
    col()
        .w_full()
        .items_center()
        .gap(10.)
        .py(50.)
        .child(tile(k, icon))
        .child(
            text(title.to_owned())
                .font(k.ty.body_medium)
                .color(k.c.text_base)
                .wrap_anywhere(),
        )
        .child(
            text(note.to_owned())
                .font(k.ty.ui)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        )
}
pub(super) fn status(k: &Kit, state: &str) -> El {
    let c = &k.c;
    let (ink, bg) = match state {
        "Active" | "Completed" | "Running" => (c.success.fg, c.success.bg),
        "Failed" | "Blocked" => (c.danger.fg, c.danger.bg),
        "Queued" | "Proposed" => (c.info.fg, c.info.bg),
        _ => (c.text_muted, c.layer_02),
    };
    row()
        .gap(5.)
        .center_y()
        .px(8.)
        .py(3.)
        .radius(12.)
        .fill(bg)
        .child(el().size(6., 6.).radius(3.).fill(ink))
        .child(text(state.to_owned()).font(k.ty.small_medium).color(ink))
}
fn toolbar(k: &Kit, summary: String, projects: bool) -> El {
    row()
        .w_full()
        .center_y()
        .gap(7.)
        .child(
            text(summary)
                .font(k.ty.ui_medium)
                .color(k.c.text_muted)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .wrap_anywhere(),
        )
        .child(
            action(&REFRESH, "Refresh", "Refresh list")
                .on_press(move |s: &mut State| {
                    if projects {
                        s.h.projects_refresh()
                    } else {
                        s.h.cron_refresh()
                    }
                })
                .build(k)
                .key(if projects {
                    "project-refresh"
                } else {
                    "cron-head-refresh"
                }),
        )
        .child(
            Button::new(if projects {
                "New project"
            } else {
                "Plan automation"
            })
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press(move |s: &mut State| {
                if projects {
                    s.workspace.creating = true;
                    let mut name = TextEdit::new("");
                    name.focused = true;
                    s.workspace.name = name;
                } else {
                    s.workspace.planning = true;
                    s.workspace.idea.focused = true;
                }
            })
            .build(k)
            .key(if projects {
                "project-new"
            } else {
                "cron-head-new"
            }),
        )
}
fn count(n: usize, unit: &str) -> String {
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}
pub(super) fn project_head(s: &State, k: &Kit) -> El {
    let p = &s.h.projects;
    let mut head = col().w_full().gap(10.);
    if !s.workspace.creating {
        head = head.child(toolbar(k, count(p.list.len(), "project"), true))
    }
    if !p.list.is_empty() || p.show_archived {
        head = head.child(choices(
            k,
            &["Current", "Include archived"],
            p.show_archived as usize,
            |s, i| {
                s.h.projects.show_archived = i == 1;
                s.h.projects_refresh()
            },
        ));
    }
    head
}
pub(super) fn project_editor(s: &State, k: &Kit) -> El {
    let mut create = Button::new("Create project")
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Small);
    let name = &s.workspace.name;
    if !name.text.trim().is_empty() && s.h.conn == Conn::Connected {
        create = create.on_press(|s: &mut State| {
            s.h.project_create(s.workspace.name.text.trim(), "", None);
            s.workspace.creating = false;
        });
    }
    surface(s, k)
        .child(
            text("Project name")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            TextInput::new(name)
                .placeholder("Website redesign")
                .width(None)
                .on_edit(|s: &mut State| &mut s.workspace.name)
                .build(k)
                .key("project-name"),
        )
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gap(6.)
                .child(create.build(k).key("project-create"))
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut State| {
                            s.workspace.creating = false;
                            s.workspace.name = TextEdit::new("")
                        })
                        .build(k),
                ),
        )
}
pub(super) fn project_title(p: &hermes::Project, expanded: bool, k: &Kit) -> El {
    let id = p.id.clone();
    let goals = p.board["goals"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let done = goals.iter().filter(|g| g["status"] == "completed").count();
    let running = goals.iter().filter(|g| g["status"] == "running").count();
    let mut meta = vec![count(p.session_ids.len(), "chat")];
    if !goals.is_empty() {
        meta.push(format!("{done}/{} goals done", goals.len()));
    }
    if running > 0 {
        meta.push(format!("{running}\u{a0}running"))
    }
    let state = if p.archived {
        "Archived"
    } else {
        match p.status.as_str() {
            "paused" => "Paused",
            "completed" => "Completed",
            _ => "Active",
        }
    };
    let mut title = col()
        .grow(1.)
        .shrink()
        .min_w(0.)
        .gap(5.)
        .child(
            text(p.name.clone())
                .font(k.ty.body_medium)
                .color(k.c.text_base)
                .wrap_anywhere()
                .key(format!("project-title/{}", p.id)),
        )
        .child(
            text(meta.join("  ·  "))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere(),
        );
    if !goals.is_empty() {
        let mut track = row().w_full().h(4.).clip_rounded(2.).fill(k.c.layer_02);
        if done > 0 {
            track = track.child(el().h(4.).w(0.).grow(done as f32).fill(k.c.success.fg))
        }
        if done < goals.len() {
            track = track.child(el().w(0.).grow((goals.len() - done) as f32))
        }
        title = title.child(track)
    }
    row()
        .w_full()
        .center_y()
        .gap(10.)
        .radius(8.)
        .hover(k.c.layer_02)
        .child(tile(k, &FOLDER))
        .child(title)
        .child(status(k, state))
        .child(rune::icon(if expanded { &CHEVRON_DOWN } else { &NEXT }, 16.).color(k.c.text_muted))
        .on_press(move |s: &mut State| {
            s.managing_project = None;
            s.workspace.project = (!expanded).then(|| id.clone());
        })
        .key(format!("open-project/{}", p.id))
}
pub(super) fn project_actions(p: &hermes::Project, managing: bool, k: &Kit) -> El {
    let id = p.id.clone();
    row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(
            text(if managing {
                "Project settings"
            } else if p.board.is_object() {
                "Goals"
            } else {
                "Project"
            })
            .font(k.ty.ui_medium)
            .color(k.c.text_base)
            .grow(1.)
            .shrink()
            .wrap_anywhere(),
        )
        .child(
            Button::new(if managing { "Done" } else { "Manage" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| s.managing_project = (!managing).then(|| id.clone()))
                .build(k)
                .key(format!("manage-project/{}", p.id)),
        )
}
pub(super) fn schedule_label(raw: &str) -> Option<String> {
    let parts: Vec<_> = raw.split_whitespace().collect();
    let [minute, hour, "*", "*", day] = parts.as_slice() else {
        return None;
    };
    let minute = minute.parse::<u8>().ok()?;
    let hour = hour.parse::<u8>().ok()?;
    if minute > 59 || hour > 23 {
        return None;
    }
    let days = match *day {
        "*" => "Daily",
        "1-5" => "Weekdays",
        "0" | "7" => "Sundays",
        "1" => "Mondays",
        "2" => "Tuesdays",
        "3" => "Wednesdays",
        "4" => "Thursdays",
        "5" => "Fridays",
        "6" => "Saturdays",
        _ => return None,
    };
    Some(format!("{days} at {hour:02}:{minute:02}"))
}

fn job_status(job: &hermes::CronJob) -> usize {
    if !job.enabled {
        2
    } else if !job.last_error.is_empty() || matches!(job.last_status.as_str(), "failed" | "error") {
        3
    } else {
        1
    }
}
pub(super) fn matches_job(job: &hermes::CronJob, filter: usize) -> bool {
    filter == 0 || job_status(job) == filter
}
pub(super) fn automation_head(s: &State, k: &Kit) -> El {
    if s.workspace.planning {
        return row().w_full().child(
            Button::new("Back to automations")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut State| {
                    s.workspace.planning = false;
                    s.workspace.idea.focused = false;
                })
                .build(k),
        );
    }
    let jobs = &s.h.cron.jobs;
    let mut head =
        col()
            .w_full()
            .gap(12.)
            .child(toolbar(k, count(jobs.len(), "automation"), false));
    if !jobs.is_empty() {
        head = head.child(
            choices(
                k,
                &["All", "Active", "Paused", "Failed"],
                s.workspace.filter,
                |s, i| {
                    s.workspace.filter = i;
                    s.confirm_delete = None;
                },
            )
            .key("job-filter"),
        );
    }
    head
}
pub(super) fn job_title(job: &hermes::CronJob, k: &Kit) -> El {
    let title = if job.name.trim().is_empty() {
        &job.id
    } else {
        &job.name
    };
    let trigger = trigger_label(&job.trigger_type);
    row()
        .w_full()
        .gap(10.)
        .center_y()
        .child(tile(
            k,
            if job.trigger_type == "file_watch" {
                &FOLDER
            } else if job.trigger_type == "schedule" || job.trigger_type.is_empty() {
                &CLOCK
            } else {
                &SPARK
            },
        ))
        .child(
            col()
                .grow(1.)
                .shrink()
                .min_w(0.)
                .gap(4.)
                .child(
                    text(title.clone())
                        .font(k.ty.body_medium)
                        .color(k.c.text_base)
                        .wrap_anywhere()
                        .key(format!("job-title/{}", job.id)),
                )
                .child(
                    text(trigger)
                        .font(k.ty.small_medium)
                        .color(k.c.text_muted)
                        .wrap_anywhere()
                        .key(format!("trigger-badge/{}", job.id)),
                ),
        )
        .child(status(
            k,
            ["", "Active", "Paused", "Failed"][job_status(job)],
        ))
}

pub(super) fn automation_setup(s: &State, k: &Kit) -> El {
    let idea = &s.workspace.idea;
    let mut body = col().w_full().gap(12.)
        .child(text("What would you like to automate?").font(k.ty.body_medium).color(k.c.text_base).wrap_anywhere())
        .child(text("Describe the task in your own words. In a new chat, Gyr will ask about missing details and show you the plan for review.").font(k.ty.small).color(k.c.text_muted).wrap_anywhere())
        .child(TextArea::new(idea).auto_grow(3, 8).return_inserts_newline(true).width(None)
            .on_edit(|s: &mut State| &mut s.workspace.idea).build(k).key("automation-idea"));
    if idea.text.is_empty() {
        for example in [
            "Summarize my calendar on weekdays",
            "Notify me when a backup fails",
        ] {
            body = body.child(
                Button::new(example)
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| {
                        s.workspace.idea = TextEdit::new(example);
                        s.workspace.idea.focused = true;
                    })
                    .build(k),
            );
        }
    }
    let mut start = Button::new("Continue in chat").variant(ButtonVariant::Contrast);
    if s.h.conn != Conn::Connected {
        body = body.child(
            text("Reconnect to start a chat.")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    } else if s
        .h
        .chats
        .get(hermes::DRAFT)
        .is_some_and(|c| !c.items.is_empty())
    {
        body = body.child(
            text("Finish sending your pending chat first.")
                .font(k.ty.small)
                .color(k.c.text_muted),
        );
    } else if !idea.text.trim().is_empty() {
        start = start.on_press(|s: &mut State| {
            let message = format!("Help me plan an automation.\n\n{}\n\nAsk one question at a time about missing details. Show me the trigger, task and delivery, and wait for my confirmation before creating it.", s.workspace.idea.text.trim());
            s.workspace.idea = TextEdit::new("");
            s.workspace.planning = false;
            s.workspace.filter = 0;
            s.open(None);
            s.h.send(message);
        });
    }
    body.child(start.build(k).key("automation-chat"))
}
