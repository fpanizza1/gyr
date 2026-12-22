//! The Gyr client state: sessions, transcripts, and the JSON-RPC 2.0 conversation with
//! Gyr's `/api/ws` server (v1 protocol).
//!
//! Requests carry numeric ids and are tracked in `pending` until their reply arrives.
//! Server notifications arrive as `{"method": "event", "params": {"type", "session_id", "payload"}}`
//! and route directly by Gyr's single permanent `session_id`.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use rune::TextEdit;
use serde_json::{Value, json};

use crate::net::{Inbound, Net};

/// The key of the not-yet-created chat that "New chat" opens.
pub const DRAFT: &str = "";

/// The cron delivery target that reaches this app via encrypted Talaria push notifications.
pub const DELIVER_HERE: &str = "talaria";

#[derive(Clone, Debug)]
pub struct SessionRow {
    /// The permanent Gyr session id.
    pub id: String,
    pub title: String,
    pub preview: String,
    /// Origin label (`"gyr"` for native Gyr sessions).
    pub source: String,
    /// When the session started (Unix seconds).
    pub started_at: f64,
    pub message_count: u64,
}

impl SessionRow {
    pub fn display_title(&self) -> &str {
        if !self.title.trim().is_empty() {
            self.title.trim()
        } else if !self.preview.trim().is_empty() {
            self.preview.trim()
        } else {
            "Untitled"
        }
    }
}

/// A provider the backend has credentials for, and its models.
#[derive(Clone, Debug)]
pub struct Provider {
    pub slug: String,
    pub name: String,
    pub models: Vec<String>,
}

/// One supported LLM provider in the server's provider catalog (`model.list` / `provider.list`).
#[derive(Clone, Debug, Default)]
pub struct ProviderCatalogEntry {
    pub id: String,
    pub name: String,
    pub configured: bool,
    pub source: String,
    pub model_count: usize,
    /// `"api_key"` or `"local"`.
    pub kind: String,
    pub base_url: String,
    pub external_available: bool,
}

/// The model picker's inventory (`model.list`).
#[derive(Default)]
pub struct Models {
    pub providers: Vec<Provider>,
    pub catalog: Vec<ProviderCatalogEntry>,
    pub loaded: bool,
    pub loading: bool,
    pub saving_provider: Option<String>,
    pub provider_error: Option<String>,
    /// Incremented after every successful `provider.set` or `provider.remove`.
    pub provider_seq: u64,
    pub error: Option<String>,
    /// The server's default `(provider, model)`: what a new chat starts on.
    pub default: Option<(String, String)>,
}

/// A channel's display name.
pub fn channel_label(source: &str) -> String {
    match source.trim().to_ascii_lowercase().as_str() {
        "" | "unknown" => "Other".into(),
        "gyr" => "Gyr".into(),
        "cli" => "CLI".into(),
        "tui" => "Terminal".into(),
        "gui" | "desktop" => "Desktop".into(),
        "webui" | "web" | "dashboard" => "Web".into(),
        "api" | "api_server" => "API".into(),
        "acp" => "Editor (ACP)".into(),
        "sms" => "SMS".into(),
        "whatsapp" => "WhatsApp".into(),
        "imessage" => "iMessage".into(),
        other => {
            let mut s = other.replace(['_', '-'], " ");
            if let Some(first) = s.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            s
        }
    }
}

pub enum Item {
    /// What the user sent, paired with a synthetic local `row_id` that maps to Gyr's real
    /// `entry_id: String` via `Chat::entry_ids`. `steer` marks guidance injected into the
    /// running turn rather than a new exchange.
    User { text: String, row_id: Option<i64>, files: Vec<String>, steer: bool },
    Assistant { text: String, streaming: bool },
    Tool { id: String, name: String, context: String, summary: String, done: bool },
    /// A client-side slash command (e.g. `/stop`) and its output.
    Command { text: String, output: String, error: bool, done: bool, turn: bool },
    Notice(String),
    Error(String),
    Approval(Approval),
    Clarify(Clarify),
}

pub struct Approval {
    pub request: Value,
    /// Gyr's prompt id, answered via `prompt.respond`.
    pub prompt_id: Option<String>,
    pub command: String,
    pub description: String,
    pub choices: Vec<String>,
    /// The choice sent, or why the request went away.
    pub outcome: Option<String>,
}

pub struct Clarify {
    pub request: Value,
    /// Gyr's prompt id, answered via `prompt.respond`.
    pub prompt_id: Option<String>,
    pub questions: Vec<Question>,
    pub outcome: Option<String>,
}

pub struct Question {
    pub qid: String,
    pub text: String,
    pub choices: Vec<String>,
    pub answer: TextEdit,
}

/// The most a single attachment may be (Gyr's 25 MB upload limit).
pub const ATTACH_MAX_BYTES: usize = 25 * 1024 * 1024;

/// A file picked to go with the next message.
#[derive(Clone)]
pub struct Attachment {
    pub name: String,
    pub data: std::sync::Arc<Vec<u8>>,
    /// An image the model can view directly (PNG, JPEG, GIF, WebP, or BMP).
    pub image: bool,
}

impl Attachment {
    pub fn new(name: impl Into<String>, data: Vec<u8>) -> Attachment {
        let image = is_image(&data);
        Attachment { name: name.into(), data: std::sync::Arc::new(data), image }
    }
}

/// The image types the backend accepts, by their magic bytes.
fn is_image(d: &[u8]) -> bool {
    d.starts_with(b"\x89PNG\r\n\x1a\n")
        || d.starts_with(b"\xff\xd8\xff")
        || d.starts_with(b"GIF87a")
        || d.starts_with(b"GIF89a")
        || d.starts_with(b"BM")
        || (d.len() >= 12 && d.starts_with(b"RIFF") && &d[8..12] == b"WEBP")
}

/// A message whose attachments are uploading via `POST /api/uploads`; submitted once all finish.
struct Outgoing {
    text: String,
    typed: String,
    /// Uploads still in flight.
    left: usize,
    /// Returned Gyr upload `id`s collected so far.
    upload_ids: Vec<String>,
    error: Option<String>,
}

/// A message waiting its turn to go out (draft creation, session load, or upload).
struct Queued {
    text: String,
    files: Vec<Attachment>,
    command: bool,
    from: Option<String>,
}

/// A follow-up the user queued while a turn is running; it is sent as the next turn.
pub struct FollowUp {
    pub id: u64,
    pub text: String,
    pub files: Vec<Attachment>,
}

/// A message the connection dropped under, before the backend confirmed it.
struct Lost {
    text: String,
    typed: String,
    before: usize,
    returned: bool,
}

/// One step of the agent's task list.
#[derive(Clone, Debug)]
pub struct Todo {
    pub id: String,
    pub content: String,
    /// `pending`, `in_progress`, `completed`, or `cancelled`.
    pub status: String,
    pub parent: Option<String>,
}

/// A delegated worker (subagent) of a chat's turn.
#[derive(Clone, Debug)]
pub struct Subagent {
    pub id: String,
    pub goal: String,
    /// `running` until it ends: then `completed`, `failed`, `aborted`, …
    pub status: String,
    pub last: String,
    pub tools: u64,
    pub started: f64,
    pub took: Option<f64>,
}

impl Subagent {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
}

/// A `/btw` side question and its streamed answer, kept out of the main transcript.
#[derive(Clone, Debug)]
pub struct BtwThread {
    pub id: String,
    pub question: String,
    pub answer: String,
    /// `running` until done: then `completed`, `aborted`, or `failed`.
    pub status: String,
    pub error: String,
}

impl BtwThread {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
}

#[derive(Default)]
pub struct Chat {
    /// Kept for UI compatibility; in Gyr this always equals the permanent `session_id` once loaded.
    pub runtime_id: Option<String>,
    pub items: Vec<Item>,
    pub loading: bool,
    pub running: bool,
    /// "Thinking…", a status line from the agent, or none.
    pub activity: Option<String>,
    pub unread: bool,
    queued: Vec<Queued>,
    /// Follow-ups queued while this chat's turn is running.
    pub follow_ups: Vec<FollowUp>,
    /// `/btw` side questions for this chat, separate from `items`.
    pub btw: Vec<BtwThread>,
    lost: Vec<Lost>,
    /// The model this chat runs on, `(provider, model)`.
    pub model: Option<(String, String)>,
    /// A `session.rewind` is on the wire.
    pub rewinding: bool,
    /// A message waiting for its HTTP uploads to complete.
    outgoing: Option<Outgoing>,
    /// The agent's task list, newest snapshot (`todo.updated`).
    pub todos: Vec<Todo>,
    /// This turn's delegated workers, in the order they started.
    pub subagents: Vec<Subagent>,
    /// How full the context window is: `(used, window, percent)`.
    pub context: Option<(u64, u64, u64)>,
    /// Active turn id and monotonic fence token from Gyr (`turn.submit` / `turn.start`).
    turn_id: Option<String>,
    fence_token: Option<i64>,
    /// Synthetic `i64` row id -> real Gyr `entry_id: String`.
    entry_ids: HashMap<i64, String>,
    /// Transcript item index -> real Gyr `entry_id: String` (covers user, assistant, tool, notice).
    item_entry_ids: HashMap<usize, String>,
    /// Next synthetic row id (`1, 2, 3, ...`).
    next_row_id: i64,
    /// Its items came from the local cache (`cache.rs`), not from the backend.
    pub cached: bool,
}

impl Item {
    /// Whether it starts a user turn.
    pub fn is_turn(&self) -> bool {
        matches!(self, Item::User { .. } | Item::Command { turn: true, .. })
    }
}

impl Chat {
    pub fn needs_attention(&self) -> bool {
        self.items.iter().any(|i| match i {
            Item::Approval(a) => a.outcome.is_none(),
            Item::Clarify(c) => c.outcome.is_none(),
            _ => false,
        })
    }

    pub fn turns(&self) -> usize {
        self.items.iter().filter(|i| i.is_turn()).count()
    }

    pub fn turns_through(&self, index: usize) -> usize {
        self.items.iter().take(index + 1).filter(|i| i.is_turn()).count()
    }

    fn turn_index(&self, turn: usize) -> Option<usize> {
        self.items.iter().enumerate().filter(|(_, i)| i.is_turn()).nth(turn).map(|(i, _)| i)
    }

    fn alloc_entry_id(&mut self, entry_id: &str) -> i64 {
        self.next_row_id += 1;
        let rid = self.next_row_id;
        self.entry_ids.insert(rid, entry_id.to_owned());
        rid
    }

    fn reset_entry_ids(&mut self) {
        self.entry_ids.clear();
        self.item_entry_ids.clear();
        self.next_row_id = 0;
    }

    fn entry_id_for_item(&self, index: usize) -> Option<&str> {
        if let Some(eid) = self.item_entry_ids.get(&index) {
            return Some(eid.as_str());
        }
        if let Some(Item::User { row_id: Some(rid), .. }) = self.items.get(index) {
            return self.entry_ids.get(rid).map(String::as_str);
        }
        None
    }

    fn bind_latest_user_entry(&mut self, entry_id: &str) {
        if entry_id.is_empty() {
            return;
        }
        let pos = self.items.iter().rposition(|i| matches!(i, Item::User { row_id: None, .. }));
        if let Some(idx) = pos {
            let rid = self.alloc_entry_id(entry_id);
            if let Some(Item::User { row_id, .. }) = self.items.get_mut(idx) {
                *row_id = Some(rid);
            }
            self.item_entry_ids.insert(idx, entry_id.to_owned());
        }
    }

    fn bind_latest_assistant_entry(&mut self, entry_id: &str) {
        if entry_id.is_empty() {
            return;
        }
        if let Some(idx) = self.items.iter().rposition(|i| matches!(i, Item::Assistant { .. })) {
            self.item_entry_ids.insert(idx, entry_id.to_owned());
        }
    }

    fn cut_at_turn(&mut self, turn: usize) {
        if let Some(i) = self.turn_index(turn) {
            self.items.truncate(i);
            self.item_entry_ids.retain(|&idx, _| idx < i);
        }
    }

    fn set_todos(&mut self, list: &[Value]) {
        self.todos = list
            .iter()
            .map(|t| Todo {
                id: str_of(t, "id"),
                content: str_of(t, "content"),
                status: non_empty(str_of(t, "status")).unwrap_or_else(|| "pending".into()),
                parent: non_empty(str_of(t, "parent")),
            })
            .collect();
    }

    fn set_context(&mut self, ctx: &Value) {
        let used = ctx.get("used").and_then(Value::as_u64);
        let window = ctx.get("window").and_then(Value::as_u64);
        if let (Some(used), Some(window)) = (used, window) {
            if window > 0 {
                let percent = ctx
                    .get("percent")
                    .and_then(Value::as_f64)
                    .map(|p| p.round().clamp(0.0, 100.0) as u64)
                    .unwrap_or_else(|| (used.saturating_mul(100)) / window);
                self.context = Some((used, window, percent));
            }
        }
    }

    fn upsert_btw(&mut self, raw: &Value) {
        let id = str_of(raw, "id");
        if id.is_empty() {
            return;
        }
        let question = str_of(raw, "question");
        let answer = str_of(raw, "answer");
        let status = non_empty(str_of(raw, "status")).unwrap_or_else(|| "completed".into());
        let error = str_of(raw, "error");
        if let Some(existing) = self.btw.iter_mut().find(|t| t.id == id) {
            if !question.is_empty() {
                existing.question = question;
            }
            if !answer.is_empty() {
                existing.answer = answer;
            }
            existing.status = status;
            existing.error = error;
        } else {
            self.btw.push(BtwThread { id, question, answer, status, error });
        }
    }

    fn upsert_subagent(&mut self, sa: &Value) {
        let id = non_empty(str_of(sa, "id"))
            .or_else(|| non_empty(str_of(sa, "conversation_id")))
            .unwrap_or_default();
        if id.is_empty() {
            return;
        }
        let goal = first_line(&str_of(sa, "goal"));
        let status = non_empty(str_of(sa, "status")).unwrap_or_else(|| "running".into());
        let last = first_line(&str_of(sa, "last"));
        let started_ms = sa.get("started_at").and_then(Value::as_f64);
        let finished_ms = sa.get("finished_at").and_then(Value::as_f64);
        let started = started_ms.map(|ms| ms / 1000.0).unwrap_or_else(now);
        let took = match (started_ms, finished_ms) {
            (Some(s), Some(f)) => Some(((f - s) / 1000.0).max(0.0)),
            (_, Some(_)) => Some((now() - started).max(0.0)),
            _ => None,
        };
        if let Some(existing) = self.subagents.iter_mut().find(|s| s.id == id) {
            if !goal.is_empty() {
                existing.goal = goal;
            }
            existing.status = status;
            if !last.is_empty() {
                existing.last = last;
            }
            if started_ms.is_some() {
                existing.started = started;
            }
            if took.is_some() {
                existing.took = took;
            }
        } else {
            self.subagents.push(Subagent {
                id,
                goal,
                status,
                last,
                tools: 0,
                started,
                took,
            });
        }
    }

    fn show_queued(&mut self) {
        for q in &self.queued {
            self.items.push(match (&q.from, q.command) {
                (Some(from), _) => Item::Command { text: from.clone(), output: String::new(), error: false, done: true, turn: true },
                (None, true) => Item::Command { text: q.text.clone(), output: String::new(), error: false, done: false, turn: false },
                (None, false) => Item::User { text: q.text.clone(), row_id: None, files: q.files.iter().map(|f| f.name.clone()).collect(), steer: false },
            });
        }
    }

    fn lose(&mut self, messages: Vec<(String, String)>) {
        for (i, (text, typed)) in messages.iter().enumerate() {
            let shown = self.items.iter().filter(|x| matches!(x, Item::User { text: t, .. } if t == text || t == typed)).count();
            let later = messages[i..].iter().filter(|m| m.1 == *typed).count()
                + self.queued.iter().filter(|q| q.text == *typed).count();
            self.lost.push(Lost {
                text: text.clone(),
                typed: typed.clone(),
                before: shown.saturating_sub(later),
                returned: false,
            });
        }
    }

    fn show_lost(&mut self) -> Vec<String> {
        let items = &mut self.items;
        self.lost.retain(|l| {
            items
                .iter()
                .filter(|x| matches!(x, Item::User { text: t, .. } if *t == l.text || *t == l.typed))
                .count()
                <= l.before
        });
        let mut back = Vec::new();
        for l in self.lost.iter_mut() {
            let typed = if l.typed.is_empty() { "(attachments)" } else { &l.typed };
            items.push(Item::Error(format!("The connection dropped before Gyr got this message: {typed}")));
            if !std::mem::replace(&mut l.returned, true) && !l.typed.is_empty() {
                back.push(l.typed.clone());
            }
        }
        back
    }

    fn seal_assistant(&mut self) {
        if let Some(Item::Assistant { streaming, .. }) = self.items.last_mut() {
            *streaming = false;
        }
    }

    fn streamed_this_turn(&self) -> bool {
        for item in self.items.iter().rev() {
            match item {
                i if i.is_turn() => return false,
                Item::Assistant { text, .. } if !text.is_empty() => return true,
                _ => {}
            }
        }
        false
    }

    /// Returns true if an event carrying `turn_id` is stale relative to the active turn.
    fn is_stale_turn(&self, payload: &Value) -> bool {
        let ev_turn = payload.get("turn_id").and_then(Value::as_str).unwrap_or("");
        match (self.turn_id.as_deref(), ev_turn) {
            (Some(cur), ev) if !cur.is_empty() && !ev.is_empty() => cur != ev,
            _ => false,
        }
    }
}

/// One slash completion entry (kept for UI compatibility).
#[derive(Clone, Debug)]
pub struct SlashItem {
    pub text: String,
    pub display: String,
    pub meta: String,
    pub kind: String,
}

#[derive(Default)]
pub struct Slash {
    pub query: String,
    pub items: Vec<SlashItem>,
    pub replace_from: usize,
    want: String,
}

/// Whether composer text is a slash command rather than a message (`//` escapes one).
pub fn is_command(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with('/') && !t.starts_with("//") && t.len() > 1 && !t[1..].starts_with(char::is_whitespace)
}

/// If `text` is a `/btw <question>` command, returns the question text (possibly empty).
fn btw_question(text: &str) -> Option<&str> {
    let t = text.trim();
    let rest = t.strip_prefix('/')?;
    let (cmd, args) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    cmd.eq_ignore_ascii_case("btw").then_some(args)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Conn {
    Idle,
    Connecting { attempt: u32, last_error: Option<String> },
    Connected,
    Failed(String),
}

enum Pending {
    List { archived: bool },
    SessionGet(String),
    Create,
    Submit { chat: String, text: String, typed: String },
    Steer { chat: String, text: String },
    Stop { chat: String },
    BtwAsk,
    BtwStop,
    ServerUpdateCheck,
    ServerUpdateApply { release: HermesRelease },
    Title { id: String },
    Archive { id: String, archived: bool },
    Search(String),
    ModelList,
    ModelSet { chat: String, before: Option<(String, String)> },
    ProviderSet { id: String },
    ProviderRemove { id: String },
    Edit { chat: String, text: String },
    Rewind { chat: String },
    Fork { parent: String },
    CronList,
    CronAct(String),
    CronAdd,
    CronRun(String),
    SkillList,
    ProjectList,
    ProjectCreate,
    ProjectUpdate,
    ProjectDelete,
    ProjectSessionCreate,
    ProjectSessionChange,
    SkillToggle { name: String },
    SkillCatalog,
    SkillSearch(String),
    SkillInstall { ident: String, name: String },
    SkillUninstall { ident: String, name: String },
    Upload(String),
    SubagentAct { what: &'static str },
    PushRegister,
    Ignore,
}

/// Default auto-dismiss delay for sidebar toasts (seconds).
pub const TOAST_SECS: u64 = 4;
/// Longer auto-dismiss delay for the "Archived … [Undo]" toast so Undo stays usable.
pub const UNDO_TOAST_SECS: u64 = 6;

/// A banner at the foot of the sidebar: what just happened, or what went wrong.
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub error: bool,
    pub undo_archive: Option<String>,
}

/// A full-text search hit from `session.search`.
pub struct SearchHit {
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub source: String,
}

pub struct CronJob {
    pub id: String,
    pub name: String,
    pub schedule: String,
    pub prompt: String,
    pub deliver: String,
    pub enabled: bool,
    pub next_run: String,
    pub last_run: String,
    pub last_status: String,
    pub last_error: String,
    pub trigger_type: String,
    pub trigger_summary: String,
    pub cooldown_seconds: u64,
    pub webhook_url: String,
    pub webhook_secret: String,
    pub script_only: bool,
}

#[derive(Clone, Debug)]
pub struct CreateAutomation {
    pub name: String,
    pub trigger_type: String,
    pub trigger_config: Value,
    pub schedule: String,
    pub prompt: String,
    pub check_cmd: String,
    pub script_only: bool,
    pub cooldown_seconds: u64,
    pub deliver_push: bool,
}

#[derive(Default)]
pub struct Cron {
    pub jobs: Vec<CronJob>,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub busy: Vec<String>,
    pub added: u64,
    pub adding: bool,
    pub add_error: Option<String>,
}

/// A skill installed on the Gyr backend (`skill.list`).
pub struct Skill {
    pub name: String,
    pub description: String,
    pub category: String,
    pub enabled: bool,
    pub provenance: String,
    pub usage: u64,
}

#[derive(Default)]
pub struct Skills {
    pub list: Vec<Skill>,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub busy: Vec<String>,
}

/// A project tracked by the Gyr backend (`project.list`).
#[derive(Clone)]
pub struct Project {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub status: String,
    pub folder: String,
    pub archived: bool,
    pub session_ids: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Default)]
pub struct Projects {
    pub list: Vec<Project>,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub show_archived: bool,
    pub busy: Vec<String>,
}

#[derive(Clone)]
pub struct HubSkill {
    pub name: String,
    pub description: String,
    pub source: String,
    pub identifier: String,
    pub trust: String,
    pub category: String,
    pub installed: bool,
}

pub struct MarketJob {
    pub ident: String,
    pub name: String,
    pub install: bool,
}

#[derive(Default)]
pub struct Market {
    pub official: Vec<HubSkill>,
    pub featured: Vec<HubSkill>,
    pub installed: HashMap<String, String>,
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub query: String,
    pub results: Vec<HubSkill>,
    pub searching: bool,
    want: String,
    pub search_error: Option<String>,
    pub timed_out: Vec<String>,
    pub jobs: Vec<MarketJob>,
}

impl Market {
    pub fn is_installed(&self, x: &HubSkill) -> bool {
        x.installed || self.installed_name(x).is_some()
    }

    pub fn installed_name(&self, x: &HubSkill) -> Option<&str> {
        self.installed.get(&x.identifier).map(String::as_str)
    }

    pub fn job(&self, ident: &str) -> Option<&MarketJob> {
        self.jobs.iter().find(|j| j.ident == ident)
    }
}

pub struct Hermes {
    net: Net,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    pub conn: Conn,
    /// Active sessions, most recent activity first.
    pub sessions: Vec<SessionRow>,
    /// Archived sessions, most recent activity first.
    pub archived_sessions: Vec<SessionRow>,
    pub archived_loaded: bool,
    pub archived_loading: bool,
    archived_dirty: bool,
    /// Optimistic archive/restore overrides kept across in-flight archive listings.
    archived_keep: HashMap<String, (bool, Option<u64>)>,
    archived_mutation_seq: u64,
    archived_inflight_seq: u64,
    /// Each chat's last real activity (Unix seconds).
    activity: HashMap<String, f64>,
    pub listed_once: bool,
    pub chats: HashMap<String, Chat>,
    pub selected: Option<String>,
    list_inflight: bool,
    list_dirty: bool,
    /// Chats created, forked, or selected while a `session.list` was in flight.
    list_keep: HashSet<String>,
    pub toast: Option<Toast>,
    toast_seq: u64,
    pub toast_timer: Option<(u64, u64)>,
    pub search_query: String,
    pub search_hits: Vec<SearchHit>,
    pub searching: bool,
    search_want: String,
    pub cron: Cron,
    pub skills: Skills,
    pub projects: Projects,
    pub market: Market,
    pub models: Models,
    pub draft_model: Option<(String, String)>,
    pub notices: Vec<(String, String, String)>,
    pub list_seq: u64,
    pub open_request: Option<String>,
    pub forking: bool,
    pub flash: Option<(String, String, bool)>,
    pub flash_check: bool,
    push: Option<PushRegistration>,
    pub push_state: PushState,
    pub hermes_update: HermesUpdate,
    pub slash: Slash,
    pub prefill: Option<String>,
    pub unsent: Option<String>,
    follow_up_seq: u64,
    pub cache_dirty: bool,
    #[cfg(test)]
    pub sent: Vec<Value>,
}

/// Push notifications on the connected Gyr backend.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum PushState {
    #[default]
    Unknown,
    On,
    NoPlugin,
    Failed(String),
}

pub const PUSH_SETUP_PROMPT: &str = "Push notifications are built into Gyr. Make sure your Android device is registered via Settings → Notifications.";

#[derive(Clone, Debug, PartialEq)]
pub struct PushRegistration {
    pub device: String,
    pub token: String,
    pub key: String,
    pub name: String,
}

#[allow(dead_code)]
pub const HERMES_RELEASES_URL: &str = "https://github.com/fpanizza1/gyr/releases";

#[derive(Clone, Debug, PartialEq)]
pub struct HermesRelease {
    pub key: String,
    pub current: String,
    pub target: Option<String>,
    pub behind: Option<i64>,
    pub channel: Option<String>,
    pub branch: Option<String>,
    pub can_apply: bool,
    pub command: String,
    pub message: Option<String>,
}

impl HermesRelease {
    pub fn page(&self) -> String {
        HERMES_RELEASES_URL.to_owned()
    }

    pub fn detail(&self) -> String {
        let current = self.current.trim().trim_start_matches('v');
        if let Some(target) = self.target.as_deref().map(|s| s.trim().trim_start_matches('v')).filter(|s| !s.is_empty()) {
            if !current.is_empty() && current != target {
                return format!("Gyr {target} · running {current}");
            }
            return format!("Gyr {target}");
        }
        if !current.is_empty() {
            format!("Update available · running {current}")
        } else {
            "Update available".into()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum HermesUpdate {
    #[default]
    None,
    Available(HermesRelease),
    Updating {
        release: HermesRelease,
        action_id: Option<String>,
        detail: String,
    },
    Failed(HermesRelease, String),
}

impl HermesUpdate {
    pub fn release(&self) -> Option<&HermesRelease> {
        match self {
            HermesUpdate::None => None,
            HermesUpdate::Available(r) | HermesUpdate::Updating { release: r, .. } | HermesUpdate::Failed(r, _) => Some(r),
        }
    }

    pub fn busy(&self) -> bool {
        matches!(self, HermesUpdate::Updating { .. })
    }
}

impl Hermes {
    pub fn new(net: Net) -> Hermes {
        Hermes {
            net,
            next_id: 1,
            pending: HashMap::new(),
            conn: Conn::Idle,
            sessions: Vec::new(),
            archived_sessions: Vec::new(),
            archived_loaded: false,
            archived_loading: false,
            archived_dirty: false,
            archived_keep: HashMap::new(),
            archived_mutation_seq: 0,
            archived_inflight_seq: 0,
            activity: HashMap::new(),
            listed_once: false,
            chats: HashMap::new(),
            selected: None,
            list_inflight: false,
            list_dirty: false,
            list_keep: HashSet::new(),
            toast: None,
            toast_seq: 0,
            toast_timer: None,
            search_query: String::new(),
            search_hits: Vec::new(),
            searching: false,
            search_want: String::new(),
            cron: Cron::default(),
            skills: Skills::default(),
            projects: Projects::default(),
            market: Market::default(),
            models: Models::default(),
            draft_model: None,
            notices: Vec::new(),
            list_seq: 0,
            open_request: None,
            forking: false,
            flash: None,
            flash_check: false,
            push: None,
            push_state: PushState::Unknown,
            hermes_update: HermesUpdate::None,
            slash: Slash::default(),
            prefill: None,
            unsent: None,
            follow_up_seq: 0,
            cache_dirty: false,
            #[cfg(test)]
            sent: Vec::new(),
        }
    }

    pub fn net(&self) -> &Net {
        &self.net
    }

    #[allow(dead_code)]
    pub fn last_id(&self) -> u64 {
        self.next_id - 1
    }

    #[allow(dead_code)]
    pub fn pending_ids(&self) -> Vec<u64> {
        self.pending.keys().copied().collect()
    }

    fn call(&mut self, method: &str, params: Value, why: Pending) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, why);
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.net.send(&frame);
        #[cfg(test)]
        self.sent.push(frame);
        id
    }

    fn http(&mut self, method: &'static str, path: String, body: Option<Value>, why: Pending, debounce: Option<std::time::Duration>) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, why);
        self.net.http(id, method, path, body, debounce);
    }

    pub fn current(&self) -> Option<&Chat> {
        self.chats.get(self.selected.as_deref().unwrap_or(DRAFT))
    }

    pub fn row(&self, id: &str) -> Option<&SessionRow> {
        self.sessions
            .iter()
            .find(|r| r.id == id)
            .or_else(|| self.archived_sessions.iter().find(|r| r.id == id))
    }

    pub fn is_archived(&self, id: &str) -> bool {
        self.archived_sessions.iter().any(|r| r.id == id)
    }

    pub fn clear_archived(&mut self) {
        self.archived_sessions.clear();
        self.archived_loaded = false;
        self.archived_loading = false;
        self.archived_dirty = false;
        self.archived_keep.clear();
    }

    // ---------------------------------------------------------------- sessions

    pub fn refresh_list(&mut self) {
        if self.conn != Conn::Connected {
            return;
        }
        if self.list_inflight {
            self.list_dirty = true;
            return;
        }
        self.list_inflight = true;
        self.call("session.list", json!({"archived": false, "limit": 200}), Pending::List { archived: false });
    }

    pub fn refresh_archived(&mut self) {
        if self.conn != Conn::Connected {
            return;
        }
        if self.archived_loading {
            self.archived_dirty = true;
            return;
        }
        self.archived_loading = true;
        self.archived_inflight_seq = self.archived_mutation_seq;
        self.call("session.list", json!({"archived": true, "limit": 200}), Pending::List { archived: true });
    }

    pub fn select(&mut self, id: Option<String>) {
        if self.selected != id {
            self.cache_dirty = true;
        }
        self.selected = id.clone();
        let Some(id) = id else {
            self.chats.entry(DRAFT.into()).or_default();
            return;
        };
        let chat = self.chats.entry(id.clone()).or_default();
        chat.unread = false;
        if chat.runtime_id.is_none() && !chat.loading {
            self.load_session(&id);
        }
    }

    fn load_session(&mut self, id: &str) {
        if self.conn != Conn::Connected {
            return;
        }
        if let Some(chat) = self.chats.get_mut(id) {
            chat.loading = true;
        }
        if self.list_inflight {
            self.list_dirty = true;
            self.list_keep.insert(id.to_owned());
        }
        self.call("session.get", json!({"session_id": id}), Pending::SessionGet(id.to_owned()));
    }

    // ---------------------------------------------------------------- turns & attachments

    pub fn send(&mut self, text: String) {
        self.send_with(text, Vec::new());
    }

    /// Sends a normal message when idle, or queues it as a follow-up when a turn is running.
    pub fn send_with(&mut self, text: String, files: Vec<Attachment>) {
        let text = text.trim().to_owned();
        if text.is_empty() && files.is_empty() {
            return;
        }
        let key = self.selected.clone().unwrap_or_default();
        if files.is_empty() {
            if let Some(question) = btw_question(&text) {
                self.ask_btw(&key, question);
                return;
            }
        }
        let command = files.is_empty() && is_command(&text);
        if !command && self.chats.get(&key).is_some_and(|c| c.runtime_id.is_some() && c.running) {
            self.queue_follow_up(&key, text, files);
            return;
        }
        let chat = self.chats.entry(key.clone()).or_default();
        if command {
            chat.items.push(Item::Command { text: text.clone(), output: String::new(), error: false, done: false, turn: false });
        } else {
            chat.items.push(Item::User {
                text: text.clone(),
                row_id: None,
                files: files.iter().map(|f| f.name.clone()).collect(),
                steer: false,
            });
            chat.running = true;
            chat.activity = Some(if files.is_empty() { "Sending…".into() } else { "Uploading…".into() });
            chat.subagents.retain(Subagent::running);
        }

        if chat.runtime_id.is_some() {
            if command && text.trim_start_matches('/').eq_ignore_ascii_case("stop") {
                return self.run_stop_command(&key, &text);
            }
            let first = chat.queued.is_empty();
            chat.queued.push(Queued { text, files, command, from: None });
            if first {
                self.flush_queued(&key);
            }
            return;
        }

        chat.queued.push(Queued { text, files, command, from: None });
        if key == DRAFT {
            if !self.pending.values().any(|p| matches!(p, Pending::Create)) && self.conn == Conn::Connected {
                if self.list_inflight {
                    self.list_dirty = true;
                }
                self.create_session_for_draft();
            }
        } else if !chat.loading {
            self.load_session(&key);
        }
    }

    /// Steers the running turn with guidance; commands still run immediately, and if nothing is
    /// running (or the message has attachments) it falls back to a normal/queued send.
    pub fn steer_with(&mut self, text: String, files: Vec<Attachment>) {
        let text = text.trim().to_owned();
        if text.is_empty() && files.is_empty() {
            return;
        }
        let key = self.selected.clone().unwrap_or_default();
        if files.is_empty() && (btw_question(&text).is_some() || is_command(&text)) {
            self.send_with(text, files);
            return;
        }
        let can_steer = files.is_empty()
            && self.chats.get(&key).is_some_and(|c| c.runtime_id.is_some() && c.running);
        if !can_steer {
            self.queue_with(text, files);
            return;
        }
        if let Some(chat) = self.chats.get_mut(&key) {
            chat.items.push(Item::User { text: text.clone(), row_id: None, files: Vec::new(), steer: true });
        }
        self.call(
            "turn.steer",
            json!({"session_id": key, "text": text.clone()}),
            Pending::Steer { chat: key.clone(), text },
        );
        self.bump(&key);
    }

    /// Queues a follow-up for the next turn, or sends immediately when nothing is running.
    pub fn queue_with(&mut self, text: String, files: Vec<Attachment>) {
        let text = text.trim().to_owned();
        if text.is_empty() && files.is_empty() {
            return;
        }
        let key = self.selected.clone().unwrap_or_default();
        if files.is_empty() && (btw_question(&text).is_some() || is_command(&text)) {
            self.send_with(text, files);
            return;
        }
        let busy = self
            .chats
            .get(&key)
            .is_some_and(|c| c.runtime_id.is_some() && (c.running || c.outgoing.is_some()));
        if busy {
            self.queue_follow_up(&key, text, files);
        } else {
            self.send_with(text, files);
        }
    }

    fn queue_follow_up(&mut self, key: &str, text: String, files: Vec<Attachment>) {
        self.follow_up_seq += 1;
        let id = self.follow_up_seq;
        self.chats
            .entry(key.to_owned())
            .or_default()
            .follow_ups
            .push(FollowUp { id, text, files });
    }

    pub fn cancel_follow_up(&mut self, chat: &str, id: u64) {
        if let Some(c) = self.chats.get_mut(chat) {
            c.follow_ups.retain(|q| q.id != id);
        }
    }

    fn flush_follow_ups(&mut self, key: &str) {
        if self.held(key) {
            return;
        }
        let next = {
            let Some(chat) = self.chats.get_mut(key) else { return };
            if chat.runtime_id.is_none()
                || chat.running
                || chat.outgoing.is_some()
                || chat.follow_ups.is_empty()
            {
                return;
            }
            chat.follow_ups.remove(0)
        };
        if let Some(chat) = self.chats.get_mut(key) {
            chat.items.push(Item::User {
                text: next.text.clone(),
                row_id: None,
                files: next.files.iter().map(|f| f.name.clone()).collect(),
                steer: false,
            });
            chat.running = true;
            chat.activity = Some(if next.files.is_empty() { "Sending…".into() } else { "Uploading…".into() });
            chat.subagents.retain(Subagent::running);
        }
        self.submit(key, next.text, next.files);
        self.bump(key);
    }

    /// Starts a /btw side question without touching the main transcript.
    pub fn ask_btw(&mut self, chat: &str, question: &str) {
        let question = question.trim();
        if question.is_empty() {
            self.toast("Use /btw followed by a question", true);
            return;
        }
        if self.conn != Conn::Connected {
            return;
        }
        let has_chat = self.chats.get(chat).is_some_and(|c| c.runtime_id.is_some());
        if !has_chat {
            if chat == DRAFT || chat.is_empty() {
                self.toast("/btw needs an open chat — send a message first", true);
            }
            return;
        }
        self.call(
            "btw.ask",
            json!({"session_id": chat, "text": question}),
            Pending::BtwAsk,
        );
    }

    pub fn stop_btw(&mut self, chat: &str, side_id: &str) {
        self.call(
            "btw.stop",
            json!({"session_id": chat, "side_id": side_id}),
            Pending::BtwStop,
        );
    }

    fn create_session_for_draft(&mut self) {
        let mut params = json!({});
        if let Some((provider, model)) = &self.draft_model {
            if !provider.is_empty() && !model.is_empty() {
                params["provider"] = json!(provider);
                params["model"] = json!(model);
            }
        }
        self.call("session.create", params, Pending::Create);
    }

    fn submit(&mut self, key: &str, text: String, files: Vec<Attachment>) {
        if files.is_empty() {
            self.submit_text(key, text.clone(), text, Vec::new());
            return;
        }
        let b64 = base64::engine::general_purpose::STANDARD;
        if let Some(chat) = self.chats.get_mut(key) {
            chat.outgoing = Some(Outgoing {
                typed: text.clone(),
                text,
                left: files.len(),
                upload_ids: Vec::with_capacity(files.len()),
                error: None,
            });
        }
        for f in files {
            let content_base64 = b64.encode(f.data.as_slice());
            let body = json!({
                "filename": f.name,
                "content_base64": content_base64,
            });
            self.http("POST", "/api/uploads".into(), Some(body), Pending::Upload(key.to_owned()), None);
        }
    }

    fn submit_text(&mut self, key: &str, text: String, typed: String, attachments: Vec<String>) {
        let mut params = json!({"session_id": key, "text": text});
        if !attachments.is_empty() {
            params["attachments"] = json!(attachments);
        }
        self.call("turn.submit", params, Pending::Submit { chat: key.to_owned(), text, typed });
    }

    fn held(&self, key: &str) -> bool {
        self.chats.get(key).is_some_and(|c| c.outgoing.is_some())
            || self.pending.values().any(|p| matches!(p, Pending::Rewind { chat } if chat == key))
    }

    fn uploaded(&mut self, key: &str, upload_id: Option<String>, error: Option<String>) {
        let done = {
            let Some(chat) = self.chats.get_mut(key) else { return };
            let Some(out) = chat.outgoing.as_mut() else { return };
            out.left = out.left.saturating_sub(1);
            if let Some(id) = upload_id.filter(|s| !s.is_empty()) {
                out.upload_ids.push(id);
            }
            if out.error.is_none() {
                out.error = error;
            }
            if out.left > 0 {
                return;
            }
            chat.outgoing.take()
        };
        let Some(out) = done else { return };
        if let Some(e) = out.error {
            if let Some(chat) = self.chats.get_mut(key) {
                chat.items.push(Item::Error(format!("Couldn't attach a file: {e}")));
                chat.running = false;
                chat.activity = None;
            }
            self.flush_queued(key);
            return;
        }
        if let Some(chat) = self.chats.get_mut(key) {
            chat.activity = Some("Sending…".into());
        }
        self.submit_text(key, out.text, out.typed, out.upload_ids);
        self.flush_queued(key);
    }

    fn run_stop_command(&mut self, chat: &str, command: &str) {
        let running = self.chats.get(chat).is_some_and(|c| c.running);
        if running {
            self.interrupt(chat);
            self.command_done(chat, command, "Stopped the reply".into(), false);
        } else {
            self.command_done(chat, command, "Nothing was running".into(), false);
        }
    }

    fn command_done(&mut self, chat: &str, command: &str, out: String, failed: bool) {
        let Some(c) = self.chats.get_mut(chat) else { return };
        let found = c.items.iter_mut().rev().find_map(|i| match i {
            Item::Command { text, output, error, done, .. } if !*done && text == command => Some((output, error, done)),
            _ => None,
        });
        match found {
            Some((output, error, done)) => {
                *output = out;
                *error = failed;
                *done = true;
            }
            None => c.items.push(Item::Command { text: command.to_owned(), output: out, error: failed, done: true, turn: false }),
        }
    }

    /// Stops a delegated worker of a chat's turn.
    pub fn subagent_stop(&mut self, chat: &str, id: &str) {
        self.call(
            "turn.stop",
            json!({"session_id": chat, "subagent_id": id}),
            Pending::SubagentAct { what: "stop" },
        );
    }

    /// Sends guidance to a delegated worker; it reads it at its next step.
    pub fn subagent_steer(&mut self, chat: &str, id: &str, text: &str) {
        self.call(
            "turn.steer",
            json!({"session_id": chat, "text": text.trim(), "subagent_id": id}),
            Pending::SubagentAct { what: "steer" },
        );
    }

    /// Local slash completion for Gyr v1's client-side commands.
    pub fn complete_slash(&mut self, text: &str) {
        self.slash.items.clear();
        self.slash.query.clear();
        self.slash.want.clear();
        self.slash.replace_from = 0;
        if !text.starts_with('/') || text.starts_with("//") || text.contains('\n') || text[1..].contains(char::is_whitespace) {
            return;
        }
        let token = text.trim_start_matches('/').to_lowercase();
        let all = [
            SlashItem {
                text: "/btw ".into(),
                display: "/btw".into(),
                meta: "Ask a side question without interrupting".into(),
                kind: "command".into(),
            },
            SlashItem {
                text: "/stop".into(),
                display: "/stop".into(),
                meta: "Stop the current reply".into(),
                kind: "command".into(),
            },
        ];
        let items: Vec<SlashItem> = all
            .into_iter()
            .filter(|i| i.display.trim_start_matches('/').starts_with(&token))
            .collect();
        if items.is_empty() {
            return;
        }
        self.slash.query = text.to_owned();
        self.slash.items = items;
    }

    /// Stops the reply in the open chat.
    pub fn stop(&mut self) {
        let chat = self.selected.clone().unwrap_or_default();
        self.interrupt(&chat);
    }

    fn interrupt(&mut self, chat: &str) {
        if chat == DRAFT {
            return;
        }
        self.call("turn.stop", json!({"session_id": chat}), Pending::Stop { chat: chat.to_owned() });
    }

    pub fn answer_approval(&mut self, chat: &str, index: usize, choice: &str) {
        let prompt_id = {
            let Some(Item::Approval(a)) = self.chats.get_mut(chat).and_then(|c| c.items.get_mut(index)) else {
                return;
            };
            if a.outcome.is_some() {
                return;
            }
            a.outcome = Some(choice.to_owned());
            a.prompt_id.clone()
        };
        let Some(prompt_id) = prompt_id else { return };
        let lower = choice.trim().to_ascii_lowercase();
        let decision = match lower.as_str() {
            "allow" | "approve" | "yes" | "once" | "session" | "always" => "allow",
            "deny" | "reject" | "no" => "deny",
            other => other,
        };
        self.call(
            "prompt.respond",
            json!({"prompt_id": prompt_id, "decision": decision}),
            Pending::Ignore,
        );
    }

    pub fn answer_clarify(&mut self, chat: &str, index: usize, skip: bool) {
        let payload = {
            let Some(Item::Clarify(c)) = self.chats.get_mut(chat).and_then(|c| c.items.get_mut(index)) else {
                return;
            };
            if c.outcome.is_some() {
                return;
            }
            let Some(prompt_id) = c.prompt_id.clone() else { return };
            if skip {
                c.outcome = Some("skipped".into());
                (prompt_id, json!({}))
            } else {
                c.outcome = Some("answered".into());
                let answers: serde_json::Map<String, Value> = c
                    .questions
                    .iter()
                    .map(|q| (q.qid.clone(), Value::String(q.answer.text.trim().to_owned())))
                    .collect();
                (prompt_id, Value::Object(answers))
            }
        };
        self.call(
            "prompt.respond",
            json!({"prompt_id": payload.0, "decision": payload.1}),
            Pending::Ignore,
        );
    }

    // ------------------------------------------------------------ edit, rewind, fork

    pub fn can_rewrite(&self, chat: &str) -> bool {
        self.conn == Conn::Connected
            && self.chats.get(chat).is_some_and(|c| {
                c.runtime_id.is_some()
                    && !c.running
                    && !c.rewinding
                    && !c.loading
                    && c.queued.is_empty()
                    && c.follow_ups.is_empty()
            })
    }

    pub fn can_fork(&self, chat: &str) -> bool {
        self.conn == Conn::Connected
            && !self.forking
            && self.chats.get(chat).is_some_and(|c| c.runtime_id.is_some() && !c.rewinding && !c.loading && !c.running)
    }

    /// Replaces user message `index` with `text` atomically via `turn.submit` with `edit_entry_id`.
    pub fn edit(&mut self, chat_id: &str, index: usize, text: &str) {
        let text = text.trim().to_owned();
        if text.is_empty() || !self.can_rewrite(chat_id) {
            return;
        }
        let edit_entry_id = {
            let Some(chat) = self.chats.get(chat_id) else { return };
            if !matches!(chat.items.get(index), Some(Item::User { .. })) {
                return;
            }
            chat.entry_id_for_item(index).map(str::to_owned)
        };
        let Some(edit_entry_id) = edit_entry_id else {
            self.toast("That message isn't saved yet; try again in a moment", true);
            return;
        };
        if let Some(chat) = self.chats.get_mut(chat_id) {
            let turn = chat.turns_through(index).saturating_sub(1);
            chat.cut_at_turn(turn);
            chat.items.push(Item::User { text: text.clone(), row_id: None, files: Vec::new(), steer: false });
            chat.running = true;
            chat.activity = Some("Sending…".into());
        }
        self.call(
            "turn.submit",
            json!({"session_id": chat_id, "text": text, "edit_entry_id": edit_entry_id}),
            Pending::Edit { chat: chat_id.to_owned(), text },
        );
        self.bump(chat_id);
    }

    /// Rewinds a chat to keep only its first `keep_turns` user turns via atomic `session.rewind`.
    pub fn rewind(&mut self, chat_id: &str, keep_turns: usize) {
        if !self.can_rewrite(chat_id) {
            return;
        }
        let entry_id = {
            let Some(chat) = self.chats.get(chat_id) else { return };
            if chat.turns() <= keep_turns {
                return;
            }
            let Some(target_idx) = chat.turn_index(keep_turns) else { return };
            chat.entry_id_for_item(target_idx).map(str::to_owned)
        };
        let Some(entry_id) = entry_id else {
            self.toast("That message isn't saved yet; try again in a moment", true);
            return;
        };
        if let Some(chat) = self.chats.get_mut(chat_id) {
            chat.cut_at_turn(keep_turns);
            chat.rewinding = true;
        }
        self.call(
            "session.rewind",
            json!({"session_id": chat_id, "entry_id": entry_id}),
            Pending::Rewind { chat: chat_id.to_owned() },
        );
    }

    /// Forks a chat up to and including its first `keep_turns` exchanges via atomic `session.fork`.
    pub fn fork(&mut self, chat_id: &str, keep_turns: usize) {
        if !self.can_fork(chat_id) {
            return;
        }
        let entry_id = {
            let Some(chat) = self.chats.get(chat_id) else { return };
            let upper = chat.turn_index(keep_turns).unwrap_or(chat.items.len());
            (0..upper).rev().find_map(|i| chat.entry_id_for_item(i).map(str::to_owned))
        };
        let Some(entry_id) = entry_id else {
            self.flash = Some(("Couldn't fork the chat".into(), "No saved message to fork from yet".into(), true));
            return;
        };
        self.forking = true;
        self.call(
            "session.fork",
            json!({"session_id": chat_id, "entry_id": entry_id}),
            Pending::Fork { parent: chat_id.to_owned() },
        );
    }

    fn resync(&mut self, chat_id: &str) {
        if let Some(chat) = self.chats.get_mut(chat_id) {
            chat.rewinding = false;
            chat.running = false;
            chat.activity = None;
        }
        self.load_session(chat_id);
    }

    // ------------------------------------------------------------ rename, archive, search

    fn show_toast(&mut self, text: impl Into<String>, error: bool, undo_archive: Option<String>) {
        self.toast_seq += 1;
        let id = self.toast_seq;
        let secs = if undo_archive.is_some() { UNDO_TOAST_SECS } else { TOAST_SECS };
        self.toast = Some(Toast { id, text: text.into(), error, undo_archive });
        self.toast_timer = Some((id, secs));
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.show_toast(text, error, None);
    }

    pub fn dismiss_toast(&mut self) {
        self.toast_seq += 1;
        self.toast = None;
        self.toast_timer = None;
    }

    pub fn expire_toast(&mut self, id: u64) {
        if self.toast.as_ref().is_some_and(|t| t.id == id) {
            self.toast = None;
            if self.toast_timer.is_some_and(|(tid, _)| tid == id) {
                self.toast_timer = None;
            }
        }
    }

    pub fn rename(&mut self, id: &str, title: &str) {
        let title = title.trim().to_owned();
        if title.is_empty() || self.row(id).is_some_and(|r| r.title == title) {
            return;
        }
        self.dismiss_toast();
        if let Some(row) = self
            .sessions
            .iter_mut()
            .find(|r| r.id == id)
            .or_else(|| self.archived_sessions.iter_mut().find(|r| r.id == id))
        {
            row.title = title.clone();
        }
        self.call(
            "session.update",
            json!({"session_id": id, "title": title}),
            Pending::Title { id: id.to_owned() },
        );
    }

    pub fn set_archived(&mut self, id: &str, archived: bool) {
        self.call(
            "session.update",
            json!({"session_id": id, "archived": archived}),
            Pending::Archive { id: id.to_owned(), archived },
        );
        self.archived_keep.insert(id.to_owned(), (archived, None));
        if self.archived_loading {
            self.archived_dirty = true;
        }
        if archived {
            self.list_keep.remove(id);
            let moved = self.sessions.iter().position(|r| r.id == id).map(|i| self.sessions.remove(i));
            let title = moved
                .as_ref()
                .or_else(|| self.row(id))
                .map(|r| r.display_title().to_owned())
                .unwrap_or_default();
            if let Some(row) = moved {
                if !self.archived_sessions.iter().any(|r| r.id == row.id) {
                    self.archived_sessions.push(row);
                    self.sort_archived();
                }
            }
            self.search_hits.retain(|h| h.id != id);
            if self.selected.as_deref() == Some(id) {
                self.select(None);
            }
            self.show_toast(format!("Archived \u{201c}{title}\u{201d}"), false, Some(id.to_owned()));
        } else {
            let moved = self.archived_sessions.iter().position(|r| r.id == id).map(|i| self.archived_sessions.remove(i));
            if let Some(row) = moved {
                if !self.sessions.iter().any(|r| r.id == row.id) {
                    self.sessions.push(row);
                    self.sort_sessions();
                }
            }
            if self.list_inflight {
                self.list_dirty = true;
                self.list_keep.insert(id.to_owned());
            }
            self.dismiss_toast();
        }
    }

    /// Full-text search over transcripts via WS RPC `session.search`.
    pub fn search(&mut self, query: &str) {
        let q = query.trim().to_owned();
        if q.chars().count() < 2 || self.conn != Conn::Connected {
            self.search_hits.clear();
            self.search_query.clear();
            self.search_want.clear();
            self.searching = false;
            return;
        }
        self.searching = true;
        self.search_want = q.clone();
        self.call("session.search", json!({"query": q, "limit": 40}), Pending::Search(q));
    }

    // ------------------------------------------------------------ push & updates

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn set_push(&mut self, push: PushRegistration) {
        if self.push.as_ref() == Some(&push) {
            return;
        }
        self.push = Some(push);
        self.register_push();
    }

    pub fn register_push(&mut self) {
        let Some(p) = self.push.clone() else { return };
        if self.conn != Conn::Connected || self.pending.values().any(|w| matches!(w, Pending::PushRegister)) {
            return;
        }
        let body = json!({"device": p.device, "token": p.token, "key": p.key, "name": p.name});
        self.http("POST", "/api/push/register".into(), Some(body), Pending::PushRegister, None);
    }

    pub fn retry_push(&mut self) {
        if matches!(self.push_state, PushState::NoPlugin | PushState::Failed(_)) {
            self.register_push();
        }
    }

    pub fn can_push(&self) -> bool {
        self.push.is_some()
    }

    /// Asks the connected Gyr server whether its git checkout is behind upstream.
    pub fn check_hermes_update(&mut self) {
        if self.conn != Conn::Connected
            || self.hermes_update.busy()
            || self.pending.values().any(|p| matches!(p, Pending::ServerUpdateCheck))
        {
            return;
        }
        self.call("server.update.check", json!({}), Pending::ServerUpdateCheck);
    }

    /// Starts the server-side incremental update; the server rebuilds and restarts itself.
    pub fn start_hermes_update(&mut self) {
        if self.conn != Conn::Connected || self.hermes_update.busy() {
            return;
        }
        let Some(release) = self.hermes_update.release().cloned().filter(|r| r.can_apply) else { return };
        let id = self.call(
            "server.update.apply",
            json!({}),
            Pending::ServerUpdateApply { release: release.clone() },
        );
        self.hermes_update = HermesUpdate::Updating {
            release,
            action_id: Some(id.to_string()),
            detail: "Starting server update…".into(),
        };
    }

    // ------------------------------------------------------------ scheduled jobs (cron)

    pub fn cron_refresh(&mut self) {
        if self.conn != Conn::Connected || self.cron.loading {
            return;
        }
        self.cron.loading = true;
        self.call("cron.list", json!({}), Pending::CronList);
    }

    /// `pause`, `resume`, or `remove` (`delete`).
    pub fn cron_act(&mut self, action: &str, job: &str) {
        self.cron.busy.push(job.to_owned());
        match action {
            "pause" => {
                self.call("cron.update", json!({"id": job, "enabled": false}), Pending::CronAct(job.to_owned()));
            }
            "resume" => {
                self.call("cron.update", json!({"id": job, "enabled": true}), Pending::CronAct(job.to_owned()));
            }
            "remove" | "delete" => {
                self.call("cron.delete", json!({"id": job}), Pending::CronAct(job.to_owned()));
            }
            _ => {
                self.cron.busy.retain(|j| j != job);
            }
        }
    }

    pub fn cron_add_automation(&mut self, req: CreateAutomation) {
        self.cron.adding = true;
        self.cron.add_error = None;
        let trigger_type = non_empty(req.trigger_type).unwrap_or_else(|| "schedule".into());
        let trigger_config = if req.trigger_config.is_object() {
            req.trigger_config
        } else {
            json!({})
        };
        self.call(
            "cron.create",
            json!({
                "name": req.name.trim(),
                "trigger_type": trigger_type,
                "trigger_config": trigger_config,
                "schedule": req.schedule.trim(),
                "prompt": req.prompt.trim(),
                "check_cmd": req.check_cmd.trim(),
                "script_only": req.script_only,
                "cooldown_seconds": req.cooldown_seconds,
                "deliver_push": req.deliver_push,
            }),
            Pending::CronAdd,
        );
    }

    pub fn cron_add(&mut self, name: &str, schedule: &str, prompt: &str, deliver: &str) {
        let deliver_push = deliver.trim().is_empty()
            || deliver
                .split(',')
                .any(|d| d.trim().eq_ignore_ascii_case(DELIVER_HERE));
        self.cron_add_automation(CreateAutomation {
            name: name.to_owned(),
            trigger_type: "schedule".into(),
            trigger_config: json!({}),
            schedule: schedule.to_owned(),
            prompt: prompt.to_owned(),
            check_cmd: String::new(),
            script_only: false,
            cooldown_seconds: 0,
            deliver_push,
        });
    }

    pub fn cron_deliver_here(&mut self, job: &str) {
        self.cron.busy.push(job.to_owned());
        self.call(
            "cron.update",
            json!({"id": job, "deliver_push": true}),
            Pending::CronAct(job.to_owned()),
        );
    }

    pub fn cron_run(&mut self, job: &str) {
        self.cron.busy.push(job.to_owned());
        self.call("cron.run", json!({"id": job}), Pending::CronRun(job.to_owned()));
    }

    // ------------------------------------------------------------ skills & marketplace

    pub fn skills_refresh(&mut self) {
        if self.conn != Conn::Connected || self.skills.loading {
            return;
        }
        self.skills.loading = true;
        self.call("skill.list", json!({}), Pending::SkillList);
    }

    pub fn projects_refresh(&mut self) {
        if self.conn != Conn::Connected || self.projects.loading {
            return;
        }
        self.projects.loading = true;
        self.call(
            "project.list",
            json!({"include_archived": self.projects.show_archived}),
            Pending::ProjectList,
        );
    }

    pub fn project_create(&mut self, name: &str, description: &str, session_id: Option<&str>) {
        if self.conn != Conn::Connected {
            return;
        }
        let mut params = json!({});
        if !name.trim().is_empty() {
            params["name"] = json!(name.trim());
        }
        if !description.trim().is_empty() {
            params["description"] = json!(description.trim());
        }
        if let Some(sid) = session_id {
            params["session_id"] = json!(sid);
        }
        self.call("project.create", params, Pending::ProjectCreate);
    }

    pub fn project_update(
        &mut self,
        project_id: &str,
        name: Option<&str>,
        description: Option<&str>,
        status: Option<&str>,
        archived: Option<bool>,
    ) {
        if self.conn != Conn::Connected {
            return;
        }
        let mut params = json!({"project_id": project_id});
        if let Some(v) = name {
            params["name"] = json!(v);
        }
        if let Some(v) = description {
            params["description"] = json!(v);
        }
        if let Some(v) = status {
            params["status"] = json!(v);
        }
        if let Some(v) = archived {
            params["archived"] = json!(v);
        }
        self.call("project.update", params, Pending::ProjectUpdate);
    }

    pub fn project_delete(&mut self, project_id: &str) {
        if self.conn != Conn::Connected {
            return;
        }
        self.call(
            "project.delete",
            json!({"project_id": project_id}),
            Pending::ProjectDelete,
        );
    }

    pub fn project_create_session(&mut self, project_id: &str, title: Option<&str>) {
        if self.conn != Conn::Connected {
            return;
        }
        let mut params = json!({"project_id": project_id});
        if let Some(t) = title {
            if !t.trim().is_empty() {
                params["title"] = json!(t.trim());
            }
        }
        self.call("project.session.create", params, Pending::ProjectSessionCreate);
    }

    pub fn project_add_session(&mut self, project_id: &str, session_id: &str) {
        if self.conn != Conn::Connected {
            return;
        }
        self.call(
            "project.session.add",
            json!({"project_id": project_id, "session_id": session_id}),
            Pending::ProjectSessionChange,
        );
    }

    pub fn project_remove_session(&mut self, project_id: &str, session_id: &str) {
        if self.conn != Conn::Connected {
            return;
        }
        self.call(
            "project.session.remove",
            json!({"project_id": project_id, "session_id": session_id}),
            Pending::ProjectSessionChange,
        );
    }

    pub fn skill_toggle(&mut self, name: &str, enabled: bool) {
        if self.conn != Conn::Connected {
            return;
        }
        if let Some(s) = self.skills.list.iter_mut().find(|s| s.name == name) {
            s.enabled = enabled;
        }
        self.call(
            "skill.toggle",
            json!({"name": name, "enabled": enabled}),
            Pending::SkillToggle { name: name.to_owned() },
        );
    }

    /// Loads skills from the user-controlled Gyr skill repository (`GYR_SKILLS_REPO`).
    pub fn market_refresh(&mut self) {
        if self.conn != Conn::Connected || self.market.loading {
            return;
        }
        self.market.loading = true;
        self.market.error = None;
        self.call("skill.catalog", json!({"force": true}), Pending::SkillCatalog);
    }

    pub fn market_search(&mut self, query: &str) {
        let q = query.trim().to_owned();
        self.market.query = q.clone();
        self.market.want = q.clone();
        self.market.search_error = None;
        self.market.timed_out.clear();
        if q.is_empty() {
            self.market.results.clear();
            self.market.searching = false;
            return;
        }
        if self.conn != Conn::Connected {
            return;
        }
        self.market.searching = true;
        self.call("skill.catalog", json!({"query": q}), Pending::SkillSearch(q));
    }

    pub fn market_install(&mut self, x: &HubSkill) {
        if self.conn != Conn::Connected || self.market.job(&x.identifier).is_some() {
            return;
        }
        self.market.jobs.push(MarketJob {
            ident: x.identifier.clone(),
            name: x.name.clone(),
            install: true,
        });
        self.call(
            "skill.install",
            json!({"identifier": x.identifier}),
            Pending::SkillInstall { ident: x.identifier.clone(), name: x.name.clone() },
        );
    }

    pub fn market_uninstall(&mut self, x: &HubSkill) {
        if self.conn != Conn::Connected || self.market.job(&x.identifier).is_some() {
            return;
        }
        self.market.jobs.push(MarketJob {
            ident: x.identifier.clone(),
            name: x.name.clone(),
            install: false,
        });
        self.call(
            "skill.uninstall",
            json!({"name": x.name}),
            Pending::SkillUninstall { ident: x.identifier.clone(), name: x.name.clone() },
        );
    }

    // ------------------------------------------------------------ ordering & models

    fn bump(&mut self, id: &str) {
        self.activity.insert(id.to_owned(), now());
        self.sort_sessions();
    }

    pub fn last_activity(&self, r: &SessionRow) -> f64 {
        self.activity.get(&r.id).copied().unwrap_or(r.started_at)
    }

    pub fn set_activity(&mut self, id: &str, t: f64) {
        if t > 0.0 {
            self.activity.insert(id.to_owned(), t);
        }
    }

    fn sort_sessions(&mut self) {
        let key = |r: &SessionRow| self.activity.get(&r.id).copied().unwrap_or(r.started_at);
        let mut rows = std::mem::take(&mut self.sessions);
        rows.sort_by(|a, b| key(b).total_cmp(&key(a)));
        self.sessions = rows;
    }

    fn sort_archived(&mut self) {
        let key = |r: &SessionRow| self.activity.get(&r.id).copied().unwrap_or(r.started_at);
        let mut rows = std::mem::take(&mut self.archived_sessions);
        rows.sort_by(|a, b| key(b).total_cmp(&key(a)));
        self.archived_sessions = rows;
    }

    pub fn load_models(&mut self) {
        if self.conn != Conn::Connected || self.models.loading {
            return;
        }
        self.models.loading = true;
        self.call("model.list", json!({}), Pending::ModelList);
    }

    pub fn provider_set(&mut self, provider: &str, api_key: &str, base_url: &str, models: &str, adopt_external: bool) {
        if self.conn != Conn::Connected || self.models.saving_provider.is_some() {
            return;
        }
        self.models.saving_provider = Some(provider.to_owned());
        self.models.provider_error = None;
        let mut params = json!({ "provider": provider });
        if adopt_external {
            params["adopt_external"] = json!(true);
        }
        if !api_key.trim().is_empty() {
            params["api_key"] = json!(api_key.trim());
        }
        if !base_url.trim().is_empty() {
            params["base_url"] = json!(base_url.trim());
        }
        if !models.trim().is_empty() {
            params["models"] = json!(models.trim());
        }
        self.call("provider.set", params, Pending::ProviderSet { id: provider.to_owned() });
    }

    pub fn provider_remove(&mut self, provider: &str) {
        if self.conn != Conn::Connected || self.models.saving_provider.is_some() {
            return;
        }
        self.models.saving_provider = Some(provider.to_owned());
        self.models.provider_error = None;
        self.call(
            "provider.remove",
            json!({ "provider": provider }),
            Pending::ProviderRemove { id: provider.to_owned() },
        );
    }

    fn apply_model_list(&mut self, r: &Value) {
        self.models.loading = false;
        self.models.loaded = true;
        self.models.error = None;
        self.models.providers = r
            .get("providers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        let models: Vec<String> = p
                            .get("models")?
                            .as_array()?
                            .iter()
                            .filter_map(|m| m.as_str().map(str::to_owned))
                            .collect();
                        (!models.is_empty()).then(|| Provider {
                            slug: str_of(p, "slug"),
                            name: str_of(p, "name"),
                            models,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(cat) = r.get("catalog").and_then(Value::as_array) {
            self.models.catalog = cat
                .iter()
                .filter_map(|p| {
                    let id = non_empty(str_of(p, "id"))?;
                    Some(ProviderCatalogEntry {
                        id,
                        name: str_of(p, "name"),
                        configured: p.get("configured").and_then(Value::as_bool).unwrap_or(false),
                        source: str_of(p, "source"),
                        model_count: p.get("model_count").and_then(Value::as_u64).unwrap_or(0) as usize,
                        kind: non_empty(str_of(p, "kind")).unwrap_or_else(|| "api_key".into()),
                        base_url: str_of(p, "base_url"),
                        external_available: p.get("external_available").and_then(Value::as_bool).unwrap_or(false),
                    })
                })
                .collect();
        }
        self.models.default = r.get("default").and_then(|d| {
            let prov = str_of(d, "provider");
            let model = non_empty(str_of(d, "modelId")).or_else(|| non_empty(str_of(d, "model")))?;
            Some((prov, model))
        });
    }

    pub fn current_model(&self) -> Option<(String, String)> {
        match self.selected.as_deref() {
            None | Some(DRAFT) => self.draft_model.clone().or_else(|| self.models.default.clone()),
            Some(id) => self.chats.get(id).and_then(|c| c.model.clone()).or_else(|| self.models.default.clone()),
        }
    }

    pub fn pick_model(&mut self, provider: &str, model: &str) {
        let pick = (provider.to_owned(), model.to_owned());
        match self.selected.clone() {
            None => self.draft_model = Some(pick),
            Some(id) if id == DRAFT => self.draft_model = Some(pick),
            Some(id) => {
                if self.chats.get(&id).and_then(|c| c.runtime_id.as_ref()).is_none() {
                    return self.toast("This chat is still opening; pick again in a moment", true);
                }
                let before = self.chats.get_mut(&id).and_then(|c| c.model.replace(pick.clone()));
                self.call(
                    "session.update",
                    json!({"session_id": id, "provider": pick.0, "model": pick.1}),
                    Pending::ModelSet { chat: id, before },
                );
            }
        }
    }

    fn hand_over_pick(&mut self, chat: &str, before: &Option<(String, String)>) {
        let newer = self
            .pending
            .iter_mut()
            .filter(|(_, p)| matches!(p, Pending::ModelSet { chat: c, .. } if c == chat))
            .min_by_key(|(id, _)| **id);
        if let Some((_, Pending::ModelSet { before: next_before, .. })) = newer {
            *next_before = before.clone();
        } else if let Some(c) = self.chats.get_mut(chat) {
            c.model = before.clone();
        }
    }

    // ---------------------------------------------------------------- inbound handling

    pub fn on_inbound(&mut self, ev: Inbound) -> bool {
        match ev {
            Inbound::Connecting { attempt } => {
                let last_error = match &self.conn {
                    Conn::Connecting { last_error, .. } => last_error.clone(),
                    _ => None,
                };
                self.conn = Conn::Connecting { attempt, last_error };
            }
            Inbound::Connected => {
                self.conn = Conn::Connected;
                let creating = self.keep_unconfirmed();
                self.list_inflight = false;
                self.list_dirty = false;
                self.list_keep.clear();
                self.cron.loading = false;
                self.cron.busy.clear();
                self.skills.loading = false;
                self.skills.busy.clear();
                self.market.loading = false;
                self.market.searching = false;
                self.market.jobs.clear();
                self.searching = false;
                self.forking = false;
                for chat in self.chats.values_mut() {
                    chat.runtime_id = None;
                    chat.loading = false;
                    chat.rewinding = false;
                    chat.turn_id = None;
                }
                self.register_push();
                if creating {
                    let has_queued = self.chats.get(DRAFT).is_some_and(|c| !c.queued.is_empty());
                    if has_queued {
                        if let Some(chat) = self.chats.get_mut(DRAFT) {
                            chat.items.clear();
                            chat.show_queued();
                            chat.running = chat.queued.iter().any(|q| !q.command);
                            chat.activity = chat.running.then(|| "Sending…".into());
                        }
                        self.create_session_for_draft();
                    }
                }
                self.models.loading = false;
                let mut reload: Vec<String> = self
                    .chats
                    .iter()
                    .filter(|(id, c)| *id != DRAFT && !c.queued.is_empty())
                    .map(|(id, _)| id.clone())
                    .collect();
                if let Some(sel) = self.selected.clone().filter(|id| id != DRAFT && !reload.contains(id)) {
                    reload.push(sel);
                }
                for id in reload {
                    self.load_session(&id);
                }
                self.load_models();
                self.refresh_list();
                self.cron_refresh();
                self.archived_loading = false;
                self.archived_dirty = false;
                self.archived_keep.clear();
                if self.skills.loaded {
                    self.skills_refresh();
                }
            }
            Inbound::Disconnected { reason, retry_in } => {
                self.conn = match retry_in {
                    Some(_) => Conn::Connecting { attempt: 0, last_error: Some(reason) },
                    None => Conn::Failed(reason),
                };
                if std::mem::take(&mut self.cron.adding) {
                    self.cron.add_error = Some("The connection dropped before Gyr answered: check the list before creating it again".into());
                }
                for chat in self.chats.values_mut() {
                    chat.running = false;
                    chat.activity = None;
                    chat.turn_id = None;
                    chat.seal_assistant();
                    if let Some(out) = chat.outgoing.take() {
                        chat.lose(vec![(out.text, out.typed)]);
                        chat.items.push(Item::Error("The connection dropped before the attachments were sent".into()));
                    }
                    for s in chat.subagents.iter_mut().filter(|s| s.running()) {
                        s.status = "disconnected".into();
                    }
                    for item in chat.items.iter_mut() {
                        if let Item::Command { output, error, done: done @ false, .. } = item {
                            *output = "The connection dropped before it finished".into();
                            *error = true;
                            *done = true;
                        }
                    }
                }
            }
            Inbound::Frame(v) => self.on_frame(v),
            Inbound::Http { id, result } => {
                let Some(why) = self.pending.remove(&id) else { return false };
                match result {
                    None => return false,
                    Some(Ok(v)) => self.on_result(why, v),
                    Some(Err(e)) => self.on_error(why, e),
                }
            }
        }
        true
    }

    fn keep_unconfirmed(&mut self) -> bool {
        let mut old: Vec<(u64, Pending)> = self.pending.drain().collect();
        old.sort_by_key(|(id, _)| *id);
        let mut creating = false;
        let mut lost: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (_, p) in old {
            let (chat, text, typed) = match p {
                Pending::Create => {
                    creating = true;
                    continue;
                }
                Pending::Submit { chat, text, typed } => (chat, text, typed),
                Pending::Edit { chat, text } => (chat, text.clone(), text),
                _ => continue,
            };
            lost.entry(chat).or_default().push((text, typed));
        }
        for (chat, messages) in lost {
            if let Some(c) = self.chats.get_mut(&chat) {
                c.lose(messages);
            }
        }
        creating
    }

    fn on_frame(&mut self, v: Value) {
        let method = v.get("method").and_then(Value::as_str);
        match (method, v.get("id")) {
            (Some("event"), _) => {
                if let Some(p) = v.get("params") {
                    self.on_event(p);
                }
            }
            (Some(_), Some(id)) => {
                self.net.send(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": "not supported by client"},
                }));
            }
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else { return };
                let Some(why) = self.pending.remove(&id) else { return };
                match v.get("error") {
                    Some(err) => self.on_error(why, error_text(err)),
                    None => self.on_result(why, v.get("result").cloned().unwrap_or(Value::Null)),
                }
            }
            _ => {}
        }
    }

    fn on_result(&mut self, why: Pending, r: Value) {
        match why {
            Pending::List { archived: false } => {
                self.list_inflight = false;
                self.listed_once = true;
                self.list_seq += 1;
                let rows = r.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
                let prev = std::mem::take(&mut self.sessions);
                let keep = std::mem::take(&mut self.list_keep);
                let mut seen = HashSet::new();
                let mut sessions = Vec::with_capacity(rows.len());
                for row in &rows {
                    let Some(sr) = self.parse_session_summary(row) else { continue };
                    seen.insert(sr.id.clone());
                    sessions.push(sr);
                }
                if !keep.is_empty() {
                    for row in prev {
                        if keep.contains(&row.id) && !seen.contains(&row.id) && !self.is_archived(&row.id) {
                            seen.insert(row.id.clone());
                            sessions.push(row);
                        }
                    }
                }
                self.sessions = sessions;
                self.sort_sessions();
                self.cache_dirty = true;
                if !self.archived_loaded {
                    self.refresh_archived();
                }
                if self.list_dirty {
                    self.list_dirty = false;
                    self.refresh_list();
                }
            }
            Pending::List { archived: true } => {
                let started_seq = self.archived_inflight_seq;
                let page = r.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default();
                let mut seen = HashSet::new();
                let mut rows = Vec::with_capacity(page.len());
                for row in &page {
                    let Some(sr) = self.parse_session_summary(row) else { continue };
                    if seen.insert(sr.id.clone()) {
                        rows.push(sr);
                    }
                }
                self.archived_keep.retain(|_, (_, settled)| !settled.is_some_and(|seq| seq <= started_seq));
                if !self.archived_keep.is_empty() {
                    let prev = std::mem::take(&mut self.archived_sessions);
                    for (id, (want_archived, _)) in &self.archived_keep {
                        if *want_archived {
                            if !seen.contains(id) {
                                if let Some(row) = prev.iter().find(|r| &r.id == id) {
                                    seen.insert(id.clone());
                                    rows.push(row.clone());
                                }
                            }
                        } else {
                            rows.retain(|r| &r.id != id);
                        }
                    }
                }
                self.archived_sessions = rows;
                self.sort_archived();
                self.archived_loading = false;
                self.archived_loaded = true;
                if self.archived_dirty {
                    self.archived_dirty = false;
                    self.refresh_archived();
                }
            }
            Pending::SessionGet(id) => {
                self.cache_dirty = true;
                if let Some(session) = r.get("session") {
                    self.apply_session_summary(session);
                }
                let missing = {
                    let chat = self.chats.entry(id.clone()).or_default();
                    chat.loading = false;
                    chat.cached = false;
                    chat.runtime_id = Some(id.clone());
                    chat.reset_entry_ids();
                    chat.items.clear();
                    if let Some(items) = r.get("items").and_then(Value::as_array) {
                        hydrate_transcript(chat, items);
                    }
                    if let Some(prompts) = r.get("pending_prompts").and_then(Value::as_array) {
                        for p in prompts {
                            let prompt_id = str_of(p, "prompt_id");
                            let kind = str_of(p, "kind");
                            let data = p.get("data").cloned().unwrap_or(Value::Null);
                            match kind.as_str() {
                                "approval" => chat.items.push(Item::Approval(parse_approval(&prompt_id, &data))),
                                "clarify" => chat.items.push(Item::Clarify(parse_clarify(&prompt_id, &data))),
                                _ => {}
                            }
                        }
                    }
                    if let Some(todos) = r.get("todos").and_then(Value::as_array) {
                        chat.set_todos(todos);
                    }
                    if let Some(subagents) = r.get("subagents").and_then(Value::as_array) {
                        chat.subagents.clear();
                        for sa in subagents {
                            chat.upsert_subagent(sa);
                        }
                    }
                    if let Some(btw) = r.get("btw").and_then(Value::as_array) {
                        chat.btw.clear();
                        for thread in btw {
                            chat.upsert_btw(thread);
                        }
                    }
                    if let Some(ctx) = r.get("context") {
                        chat.set_context(ctx);
                    }
                    if let Some(model) = r.get("session").and_then(model_from_session) {
                        chat.model = Some(model);
                    }
                    chat.running = r.get("running").and_then(Value::as_bool).unwrap_or(false);
                    if chat.needs_attention() {
                        chat.activity = Some("Waiting for your input".into());
                    } else if chat.running {
                        chat.activity.get_or_insert_with(|| "Thinking…".into());
                    } else {
                        chat.activity = None;
                        chat.turn_id = None;
                    }
                    let lost = chat.show_lost().join("\n\n");
                    chat.show_queued();
                    lost
                };
                if !missing.is_empty() && self.selected.as_deref() == Some(id.as_str()) {
                    self.unsent = Some(missing);
                }
                self.flush_queued(&id);
                self.flush_follow_ups(&id);
            }
            Pending::Create => {
                let session = r.get("session").cloned().unwrap_or(Value::Null);
                let id = str_of(&session, "id");
                if id.is_empty() {
                    let chat = self.chats.entry(DRAFT.into()).or_default();
                    chat.running = false;
                    chat.activity = None;
                    chat.items.push(Item::Error("Gyr did not return a session id".into()));
                    return;
                }
                let mut chat = self.chats.remove(DRAFT).unwrap_or_default();
                chat.runtime_id = Some(id.clone());
                chat.model = model_from_session(&session).or_else(|| self.draft_model.clone());
                self.draft_model = None;
                let first = chat.queued.first().map(|q| q.text.clone()).unwrap_or_default();
                self.chats.insert(id.clone(), chat);
                let mut row = self.parse_session_summary(&session).unwrap_or_else(|| SessionRow {
                    id: id.clone(),
                    title: "New chat".into(),
                    preview: first,
                    source: "gyr".into(),
                    started_at: now(),
                    message_count: 0,
                });
                if row.preview.is_empty() {
                    row.preview = self.chats[&id].queued.first().map(|q| q.text.clone()).unwrap_or_default();
                }
                self.sessions.retain(|s| s.id != id);
                self.sessions.insert(0, row);
                self.activity.entry(id.clone()).or_insert_with(now);
                self.sort_sessions();
                if self.list_inflight {
                    self.list_dirty = true;
                    self.list_keep.insert(id.clone());
                }
                self.cache_dirty = true;
                if self.selected.is_none() {
                    self.selected = Some(id.clone());
                }
                self.flush_queued(&id);
                self.flush_follow_ups(&id);
            }
            Pending::Submit { chat, .. } => {
                if let Some(c) = self.chats.get_mut(&chat) {
                    if let Some(tid) = non_empty(str_of(&r, "turn_id")) {
                        c.turn_id = Some(tid);
                    }
                    if let Some(ft) = r.get("fence_token").and_then(Value::as_i64) {
                        c.fence_token = Some(ft);
                    }
                }
            }
            Pending::Title { id } => {
                if let Some(session) = r.get("session") {
                    self.apply_session_summary(session);
                } else {
                    let title = str_of(&r, "title");
                    if !title.is_empty() {
                        if let Some(row) = self
                            .sessions
                            .iter_mut()
                            .find(|row| row.id == id)
                            .or_else(|| self.archived_sessions.iter_mut().find(|row| row.id == id))
                        {
                            row.title = title;
                        }
                    }
                }
            }
            Pending::Archive { id, archived } => {
                if let Some(session) = r.get("session") {
                    self.apply_session_summary(session);
                }
                if !self.pending.values().any(|p| matches!(p, Pending::Archive { id: pid, .. } if pid == &id)) {
                    if let Some(entry) = self.archived_keep.get_mut(&id) {
                        if entry.0 == archived {
                            self.archived_mutation_seq += 1;
                            entry.1 = Some(self.archived_mutation_seq);
                        }
                    }
                }
                self.refresh_list();
                self.refresh_archived();
            }
            Pending::ModelList => {
                self.apply_model_list(&r);
            }
            Pending::ProviderSet { id } => {
                self.models.saving_provider = None;
                self.models.provider_error = None;
                self.models.provider_seq += 1;
                self.apply_model_list(&r);
                self.toast(format!("Saved provider {id}"), false);
            }
            Pending::ProviderRemove { id } => {
                self.models.saving_provider = None;
                self.models.provider_error = None;
                self.models.provider_seq += 1;
                self.apply_model_list(&r);
                self.toast(format!("Removed provider {id}"), false);
            }
            Pending::ModelSet { chat, .. } => {
                if let Some(session) = r.get("session") {
                    if let Some(m) = model_from_session(session) {
                        if let Some(c) = self.chats.get_mut(&chat) {
                            c.model = Some(m);
                        }
                    }
                    self.apply_session_summary(session);
                }
            }
            Pending::Search(q) if q != self.search_want => {}
            Pending::Search(q) => {
                self.searching = false;
                self.search_query = q;
                self.search_hits = r
                    .get("matches")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|h| {
                                let id = non_empty(str_of(h, "session_id"))
                                    .or_else(|| non_empty(str_of(h, "id")))?;
                                Some(SearchHit {
                                    id,
                                    title: str_of(h, "title"),
                                    snippet: clean_snippet(&str_of(h, "snippet")),
                                    source: "gyr".into(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
            Pending::CronList => {
                self.cron.loading = false;
                self.cron.loaded = true;
                self.cron.error = None;
                self.cron.jobs = r
                    .get("jobs")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(cron_job).collect())
                    .unwrap_or_default();
            }
            Pending::CronAct(job) => {
                self.cron.busy.retain(|j| *j != job);
                self.cron_refresh();
            }
            Pending::CronRun(job) => {
                self.cron.busy.retain(|j| *j != job);
                if r.get("skipped").and_then(Value::as_bool) == Some(true) {
                    self.toast("Check command skipped the run", false);
                } else {
                    self.toast("Automation ran", false);
                }
                self.cron_refresh();
                self.refresh_list();
            }
            Pending::CronAdd => {
                self.cron.adding = false;
                self.cron.added += 1;
                self.cron_refresh();
            }
            Pending::SkillList => {
                self.skills.loading = false;
                self.skills.loaded = true;
                self.skills.error = None;
                let mut list: Vec<Skill> = r
                    .get("skills")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(skill_from_gyr).collect())
                    .unwrap_or_default();
                list.sort_by(|a, b| (a.category.is_empty(), &a.category, &a.name).cmp(&(b.category.is_empty(), &b.category, &b.name)));
                self.skills.list = list;
            }
            Pending::ProjectList => {
                self.projects.loading = false;
                self.projects.loaded = true;
                self.projects.error = None;
                let list: Vec<Project> = r
                    .get("projects")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(project_from_gyr).collect())
                    .unwrap_or_default();
                self.projects.list = list;
            }
            Pending::ProjectCreate => {
                if let Some(p) = r.get("project").and_then(project_from_gyr) {
                    self.toast(format!("Project created: {}", p.name), false);
                }
                self.projects_refresh();
            }
            Pending::ProjectUpdate | Pending::ProjectSessionChange => {
                self.projects_refresh();
            }
            Pending::ProjectDelete => {
                self.toast("Project deleted", false);
                self.projects_refresh();
            }
            Pending::ProjectSessionCreate => {
                if let Some(sid) = r.get("session").and_then(|s| s.get("id")).and_then(Value::as_str) {
                    let sid = sid.to_owned();
                    self.select(Some(sid));
                }
                self.sort_sessions();
                self.projects_refresh();
            }
            Pending::SkillToggle { .. } => {
                if let Some(a) = r.get("skills").and_then(Value::as_array) {
                    let mut list: Vec<Skill> = a.iter().filter_map(skill_from_gyr).collect();
                    list.sort_by(|a, b| (a.category.is_empty(), &a.category, &a.name).cmp(&(b.category.is_empty(), &b.category, &b.name)));
                    self.skills.list = list;
                }
            }
            Pending::SkillCatalog => {
                self.market.loading = false;
                self.market.loaded = true;
                self.market.error = None;
                let repo = non_empty(str_of(&r, "repo")).unwrap_or_else(|| "gyr-skills".into());
                let raw = r.get("skills").and_then(Value::as_array).cloned().unwrap_or_default();
                let mut official = Vec::new();
                let mut featured = Vec::new();
                let mut installed = HashMap::new();
                for item in &raw {
                    let Some(s) = hub_skill_from_gyr(item, &repo) else { continue };
                    if s.installed {
                        installed.insert(s.identifier.clone(), s.name.clone());
                    }
                    if item.get("featured").and_then(Value::as_bool).unwrap_or(false) {
                        featured.push(s.clone());
                    }
                    official.push(s);
                }
                self.market.official = official;
                self.market.featured = featured;
                self.market.installed = installed;
            }
            Pending::SkillSearch(q) => {
                if self.market.want != q {
                    return;
                }
                self.market.searching = false;
                self.market.search_error = None;
                let repo = non_empty(str_of(&r, "repo")).unwrap_or_else(|| "gyr-skills".into());
                self.market.results = r
                    .get("skills")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| hub_skill_from_gyr(v, &repo)).collect())
                    .unwrap_or_default();
            }
            Pending::SkillInstall { ident, name } => {
                self.market.jobs.retain(|j| j.ident != ident);
                self.market.installed.insert(ident.clone(), name.clone());
                for list in [&mut self.market.official, &mut self.market.featured, &mut self.market.results] {
                    for s in list.iter_mut() {
                        if s.identifier == ident || s.name == name {
                            s.installed = true;
                        }
                    }
                }
                if let Some(a) = r.get("skills").and_then(Value::as_array) {
                    let mut list: Vec<Skill> = a.iter().filter_map(skill_from_gyr).collect();
                    list.sort_by(|a, b| (a.category.is_empty(), &a.category, &a.name).cmp(&(b.category.is_empty(), &b.category, &b.name)));
                    self.skills.list = list;
                }
                self.toast(format!("Installed {name}"), false);
            }
            Pending::SkillUninstall { ident, name } => {
                self.market.jobs.retain(|j| j.ident != ident);
                self.market.installed.remove(&ident);
                self.market.installed.retain(|_, v| v != &name);
                for list in [&mut self.market.official, &mut self.market.featured, &mut self.market.results] {
                    for s in list.iter_mut() {
                        if s.identifier == ident || s.name == name {
                            s.installed = false;
                        }
                    }
                }
                if let Some(a) = r.get("skills").and_then(Value::as_array) {
                    let mut list: Vec<Skill> = a.iter().filter_map(skill_from_gyr).collect();
                    list.sort_by(|a, b| (a.category.is_empty(), &a.category, &a.name).cmp(&(b.category.is_empty(), &b.category, &b.name)));
                    self.skills.list = list;
                }
                self.toast(format!("Uninstalled {name}"), false);
            }
            Pending::Upload(chat) => {
                let id = non_empty(str_of(&r, "id"));
                match id {
                    Some(uid) => self.uploaded(&chat, Some(uid), None),
                    None => self.uploaded(&chat, None, Some("upload response missing id".into())),
                }
            }
            Pending::Edit { chat, .. } => {
                if let Some(c) = self.chats.get_mut(&chat) {
                    if let Some(tid) = non_empty(str_of(&r, "turn_id")) {
                        c.turn_id = Some(tid);
                    }
                    if let Some(ft) = r.get("fence_token").and_then(Value::as_i64) {
                        c.fence_token = Some(ft);
                    }
                }
            }
            Pending::Rewind { chat } => {
                if let Some(c) = self.chats.get_mut(&chat) {
                    c.rewinding = false;
                }
                self.refresh_list();
                self.load_session(&chat);
            }
            Pending::Fork { parent } => {
                let session = r.get("session").cloned().unwrap_or(Value::Null);
                let child_id = str_of(&session, "id");
                if child_id.is_empty() {
                    self.forking = false;
                    self.flash = Some(("Couldn't fork the chat".into(), "Gyr did not return the forked session".into(), true));
                    return;
                }
                self.forking = false;
                let row = self.parse_session_summary(&session).unwrap_or_else(|| SessionRow {
                    id: child_id.clone(),
                    title: str_of(&session, "title"),
                    preview: self.row(&parent).map(|p| p.preview.clone()).unwrap_or_default(),
                    source: "gyr".into(),
                    started_at: now(),
                    message_count: 1,
                });
                let title = row.display_title().to_owned();
                self.sessions.retain(|s| s.id != child_id);
                self.sessions.insert(0, row);
                self.activity.insert(child_id.clone(), now());
                if self.list_inflight {
                    self.list_dirty = true;
                    self.list_keep.insert(child_id.clone());
                }
                self.open_request = Some(child_id);
                self.flash = Some(("Chat forked".into(), title, false));
                self.refresh_list();
            }
            Pending::ServerUpdateCheck => {
                let release = r.get("release").and_then(parse_hermes_release);
                if let Some(rel) = release {
                    self.hermes_update = HermesUpdate::Available(rel);
                } else if !self.hermes_update.busy() {
                    self.hermes_update = HermesUpdate::None;
                }
            }
            Pending::ServerUpdateApply { release } => {
                if r.get("ok").and_then(Value::as_bool) == Some(true) {
                    self.hermes_update = HermesUpdate::Updating {
                        release,
                        action_id: None,
                        detail: "Server is updating and restarting…".into(),
                    };
                } else {
                    self.hermes_update = HermesUpdate::Failed(release, "The server did not start the update".into());
                }
            }
            Pending::PushRegister => self.push_state = PushState::On,
            Pending::Stop { chat } => {
                if let Some(c) = self.chats.get_mut(&chat) {
                    c.seal_assistant();
                    c.running = false;
                    c.activity = None;
                    c.turn_id = None;
                }
                self.flush_follow_ups(&chat);
            }
            Pending::Steer { .. } | Pending::BtwAsk | Pending::BtwStop => {}
            Pending::SubagentAct { .. } | Pending::Ignore => {}
        }
    }

    fn on_error(&mut self, why: Pending, msg: String) {
        let push = |s: &mut Self, key: &str, msg: String| {
            let chat = s.chats.entry(key.to_owned()).or_default();
            chat.loading = false;
            chat.running = false;
            chat.activity = None;
            chat.items.push(Item::Error(msg));
        };
        match why {
            Pending::List { archived: false } => {
                self.list_inflight = false;
                self.toast(format!("Couldn't list chats: {msg}"), true);
            }
            Pending::List { archived: true } => {
                self.archived_loading = false;
                self.archived_loaded = true;
                self.archived_dirty = false;
            }
            Pending::SessionGet(id) => push(self, &id, format!("Couldn't open this chat: {msg}")),
            Pending::Create => push(self, DRAFT, format!("Couldn't start a chat: {msg}")),
            Pending::Submit { chat, .. } => push(self, &chat, msg),
            Pending::Steer { chat, text } => {
                if let Some(c) = self.chats.get_mut(&chat) {
                    if let Some(pos) = c.items.iter().rposition(|it| {
                        matches!(it, Item::User { text: t, steer: true, row_id: None, .. } if t == &text)
                    }) {
                        c.items.remove(pos);
                    }
                }
                self.toast(format!("Couldn't steer the running turn; queued instead: {msg}"), true);
                self.queue_follow_up(&chat, text, Vec::new());
                self.flush_follow_ups(&chat);
            }
            Pending::BtwAsk => self.toast(format!("Couldn't start /btw: {msg}"), true),
            Pending::BtwStop => self.toast(format!("Couldn't stop the side question: {msg}"), true),
            Pending::Stop { chat } => {
                if let Some(c) = self.chats.get_mut(&chat) {
                    c.running = false;
                    c.activity = None;
                    c.turn_id = None;
                }
                self.toast(format!("Couldn't stop the reply: {msg}"), true);
            }
            Pending::Edit { chat, text } => {
                self.unsent = Some(text);
                self.toast(format!("Couldn't edit the message: {msg}"), true);
                self.resync(&chat);
            }
            Pending::Rewind { chat } => {
                self.toast(format!("Couldn't rewind: {msg}"), true);
                self.resync(&chat);
            }
            Pending::Fork { .. } => {
                self.forking = false;
                self.flash = Some(("Couldn't fork the chat".into(), msg, true));
            }
            Pending::Title { .. } => {
                self.toast(format!("Couldn't rename: {msg}"), true);
                self.refresh_list();
            }
            Pending::Archive { id, archived } => {
                if !self.pending.values().any(|p| matches!(p, Pending::Archive { id: pid, .. } if pid == &id)) {
                    self.archived_keep.remove(&id);
                }
                self.toast(format!("Couldn't {} the chat: {msg}", if archived { "archive" } else { "restore" }), true);
                self.refresh_list();
                self.refresh_archived();
            }
            Pending::ModelList => {
                self.models.loading = false;
                self.models.loaded = true;
                self.models.error = Some(msg);
            }
            Pending::ModelSet { chat, before } => {
                self.hand_over_pick(&chat, &before);
                self.toast(format!("Couldn't switch the model: {msg}"), true);
            }
            Pending::ProviderSet { .. } | Pending::ProviderRemove { .. } => {
                self.models.saving_provider = None;
                self.models.provider_error = Some(msg);
            }
            Pending::Search(q) if q != self.search_want => {}
            Pending::Search(_) => {
                self.searching = false;
                self.search_hits.clear();
                self.toast(format!("Search failed: {msg}"), true);
            }
            Pending::CronList => {
                self.cron.loading = false;
                self.cron.loaded = true;
                self.cron.error = Some(msg);
            }
            Pending::CronAct(job) | Pending::CronRun(job) => {
                self.cron.busy.retain(|j| *j != job);
                self.toast(msg, true);
                self.cron_refresh();
            }
            Pending::CronAdd => {
                self.cron.adding = false;
                self.cron.add_error = Some(msg);
            }
            Pending::SkillList => {
                self.skills.loading = false;
                self.skills.loaded = true;
                self.skills.error = Some(msg);
            }
            Pending::ProjectList => {
                self.projects.loading = false;
                self.projects.loaded = true;
                self.projects.error = Some(msg);
            }
            Pending::ProjectCreate
            | Pending::ProjectUpdate
            | Pending::ProjectDelete
            | Pending::ProjectSessionCreate
            | Pending::ProjectSessionChange => {
                self.toast(format!("Project error: {msg}"), true);
            }
            Pending::SkillToggle { name } => {
                self.toast(format!("Couldn't toggle {name}: {msg}"), true);
                self.skills_refresh();
            }
            Pending::SkillCatalog => {
                self.market.loading = false;
                self.market.loaded = true;
                self.market.error = Some(msg);
            }
            Pending::SkillSearch(q) => {
                if self.market.want == q {
                    self.market.searching = false;
                    self.market.search_error = Some(msg);
                }
            }
            Pending::SkillInstall { ident, name } => {
                self.market.jobs.retain(|j| j.ident != ident);
                self.toast(format!("Couldn't install {name}: {msg}"), true);
            }
            Pending::SkillUninstall { ident, name } => {
                self.market.jobs.retain(|j| j.ident != ident);
                self.toast(format!("Couldn't uninstall {name}: {msg}"), true);
            }
            Pending::ServerUpdateCheck => {}
            Pending::ServerUpdateApply { release } => {
                self.hermes_update = HermesUpdate::Failed(release, msg);
            }
            Pending::Upload(chat) => self.uploaded(&chat, None, Some(msg)),
            Pending::SubagentAct { what } => self.toast(format!("Couldn't {what} that worker: {msg}"), true),
            Pending::PushRegister => {
                self.push_state = if msg.starts_with("HTTP 404") { PushState::NoPlugin } else { PushState::Failed(msg) };
            }
            Pending::Ignore => {}
        }
    }

    fn flush_queued(&mut self, key: &str) {
        let mut sent = false;
        while !self.held(key) {
            let next = {
                let Some(chat) = self.chats.get_mut(key) else { return };
                if chat.runtime_id.is_none() || chat.queued.is_empty() {
                    break;
                }
                let q = chat.queued.remove(0);
                if !q.command {
                    chat.running = true;
                    chat.activity.get_or_insert_with(|| if q.files.is_empty() { "Sending…".into() } else { "Uploading…".into() });
                }
                q
            };
            if next.command {
                if next.text.trim_start_matches('/').eq_ignore_ascii_case("stop") {
                    self.run_stop_command(key, &next.text);
                } else {
                    self.command_done(
                        key,
                        &next.text,
                        "Slash commands aren't supported on Gyr (use /stop to interrupt)".into(),
                        true,
                    );
                }
                continue;
            }
            sent = true;
            match next.from {
                Some(command) => self.submit_text(key, next.text, command, Vec::new()),
                None => self.submit(key, next.text, next.files),
            }
        }
        if sent {
            self.bump(key);
        }
    }

    pub fn known_chat(&self, id: &str) -> Option<String> {
        (self.sessions.iter().any(|r| r.id == id) || self.archived_sessions.iter().any(|r| r.id == id))
            .then(|| id.to_owned())
    }

    fn parse_session_summary(&mut self, row: &Value) -> Option<SessionRow> {
        let id = non_empty(str_of(row, "id"))?;
        let updated = ms_to_secs(row.get("updated_at"));
        if updated > 0.0 {
            let e = self.activity.entry(id.clone()).or_insert(updated);
            *e = e.max(updated);
        }
        let created = ms_to_secs(row.get("created_at"));
        let title = str_of(row, "title");
        let preview = str_of(row, "preview");
        let message_count = row
            .get("message_count")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| u64::from(!preview.trim().is_empty()));
        if let Some(m) = model_from_session(row) {
            if let Some(c) = self.chats.get_mut(&id) {
                if c.model.is_none() {
                    c.model = Some(m);
                }
            }
        }
        Some(SessionRow {
            id,
            title,
            preview,
            source: "gyr".into(),
            started_at: if created > 0.0 { created } else { updated },
            message_count,
        })
    }

    fn apply_session_summary(&mut self, session: &Value) {
        let Some(sr) = self.parse_session_summary(session) else { return };
        let id = sr.id.clone();
        if let Some(row) = self
            .sessions
            .iter_mut()
            .find(|r| r.id == id)
            .or_else(|| self.archived_sessions.iter_mut().find(|r| r.id == id))
        {
            if !sr.title.trim().is_empty() {
                row.title = sr.title;
            }
            if !sr.preview.trim().is_empty() {
                row.preview = sr.preview;
            }
            if sr.started_at > 0.0 {
                row.started_at = sr.started_at;
            }
            row.message_count = row.message_count.max(sr.message_count);
        }
    }

    // ---------------------------------------------------------------- server events

    fn on_event(&mut self, p: &Value) {
        let kind = p.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = p.get("payload").cloned().unwrap_or(Value::Null);
        match kind {
            "sessions.changed" => {
                self.refresh_list();
                self.refresh_archived();
                return;
            }
            "cron.changed" => {
                if self.cron.loaded {
                    self.cron_refresh();
                }
                return;
            }
            _ => {}
        }

        let sid = p.get("session_id").and_then(Value::as_str).unwrap_or("");
        if sid.is_empty() {
            return;
        }
        let known = self.chats.contains_key(sid)
            || self.sessions.iter().any(|r| r.id == sid)
            || self.archived_sessions.iter().any(|r| r.id == sid);
        if !known {
            return;
        }

        let key = sid.to_owned();
        let selected = self.selected.as_deref() == Some(key.as_str());
        let mut bumped = false;
        let mut completed = false;
        let mut flush_follow_ups = false;
        let mut notice: Option<(String, String, String)> = None;

        {
            let chat = self.chats.entry(key.clone()).or_default();
            match kind {
                "turn.start" => {
                    chat.running = true;
                    chat.activity = Some("Thinking…".into());
                    if let Some(tid) = non_empty(str_of(&payload, "turn_id")) {
                        chat.turn_id = Some(tid);
                    }
                    if let Some(ft) = payload.get("fence_token").and_then(Value::as_i64) {
                        chat.fence_token = Some(ft);
                    }
                    let entry_id = str_of(&payload, "entry_id");
                    if !entry_id.is_empty() {
                        chat.bind_latest_user_entry(&entry_id);
                    }
                    bumped = true;
                }
                "turn.delta" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    let delta = str_of(&payload, "delta");
                    if !delta.is_empty() {
                        chat.running = true;
                        chat.activity = None;
                        match chat.items.last_mut() {
                            Some(Item::Assistant { text, streaming: true }) => text.push_str(&delta),
                            _ => chat.items.push(Item::Assistant { text: delta, streaming: true }),
                        }
                    }
                }
                "turn.thinking" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    chat.running = true;
                    chat.activity = Some("Thinking…".into());
                }
                "tool.start" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    chat.seal_assistant();
                    chat.activity = None;
                    chat.items.push(Item::Tool {
                        id: str_of(&payload, "tool_call_id"),
                        name: str_of(&payload, "name"),
                        context: first_line(&str_of(&payload, "context")),
                        summary: String::new(),
                        done: false,
                    });
                }
                "tool.update" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    let id = str_of(&payload, "tool_call_id");
                    let summary = first_line(&str_of(&payload, "summary"));
                    if let Some(Item::Tool { summary: s, .. }) = chat.items.iter_mut().rev().find(|i| matches!(i, Item::Tool { id: tid, .. } if *tid == id)) {
                        if !summary.is_empty() {
                            *s = summary;
                        }
                    }
                }
                "tool.done" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    let id = str_of(&payload, "tool_call_id");
                    let summary = first_line(&str_of(&payload, "summary"));
                    let found = chat.items.iter_mut().rev().find_map(|i| match i {
                        Item::Tool { id: tid, done, summary: s, .. } if *tid == id => Some((done, s)),
                        _ => None,
                    });
                    match found {
                        Some((done, s)) => {
                            *done = true;
                            if !summary.is_empty() {
                                *s = summary;
                            }
                        }
                        None if !summary.is_empty() => {
                            chat.items.push(Item::Tool {
                                id,
                                name: String::new(),
                                context: String::new(),
                                summary,
                                done: true,
                            });
                        }
                        None => {}
                    }
                }
                "todo.updated" => {
                    if let Some(list) = payload.get("todos").and_then(Value::as_array) {
                        chat.set_todos(list);
                    }
                }
                "subagent.updated" => {
                    if let Some(sa) = payload.get("subagent") {
                        chat.upsert_subagent(sa);
                    }
                }
                "turn.steered" => {
                    let text = str_of(&payload, "text");
                    if !text.is_empty() {
                        let already = chat.items.iter().rev().any(|it| {
                            matches!(it, Item::User { text: t, steer: true, .. } if t == &text)
                        });
                        if !already {
                            chat.items.push(Item::User {
                                text,
                                row_id: None,
                                files: Vec::new(),
                                steer: true,
                            });
                        }
                        bumped = true;
                    }
                }
                "btw.start" => {
                    let id = str_of(&payload, "side_id");
                    if !id.is_empty() {
                        let question = str_of(&payload, "question");
                        if let Some(t) = chat.btw.iter_mut().find(|t| t.id == id) {
                            t.question = question;
                            t.answer.clear();
                            t.error.clear();
                            t.status = "running".into();
                        } else {
                            chat.btw.push(BtwThread {
                                id,
                                question,
                                answer: String::new(),
                                status: "running".into(),
                                error: String::new(),
                            });
                        }
                        bumped = true;
                    }
                }
                "btw.delta" => {
                    let id = str_of(&payload, "side_id");
                    let delta = str_of(&payload, "delta");
                    if let Some(t) = chat.btw.iter_mut().find(|t| t.id == id) {
                        t.answer.push_str(&delta);
                        t.status = "running".into();
                    }
                }
                "btw.done" => {
                    let id = str_of(&payload, "side_id");
                    if let Some(t) = chat.btw.iter_mut().find(|t| t.id == id) {
                        let text = str_of(&payload, "text");
                        if !text.is_empty() {
                            t.answer = text;
                        }
                        t.status = non_empty(str_of(&payload, "status")).unwrap_or_else(|| "completed".into());
                        bumped = true;
                    }
                }
                "btw.error" => {
                    let id = str_of(&payload, "side_id");
                    if let Some(t) = chat.btw.iter_mut().find(|t| t.id == id) {
                        t.status = "failed".into();
                        t.error = non_empty(str_of(&payload, "message")).unwrap_or_else(|| "Side question failed".into());
                        bumped = true;
                    }
                }
                "prompt.requested" => {
                    let prompt_id = str_of(&payload, "prompt_id");
                    let pkind = str_of(&payload, "kind");
                    let data = payload.get("data").cloned().unwrap_or(Value::Null);
                    match pkind.as_str() {
                        "approval" => {
                            let app = parse_approval(&prompt_id, &data);
                            let what = if !app.description.is_empty() { app.description.clone() } else { app.command.clone() };
                            chat.running = true;
                            chat.activity = Some("Waiting for your approval".into());
                            chat.items.push(Item::Approval(app));
                            notice = Some((key.clone(), "Approval needed".into(), first_line(&what)));
                        }
                        "clarify" => {
                            let cl = parse_clarify(&prompt_id, &data);
                            let q = cl.questions.first().map(|q| q.text.clone()).unwrap_or_default();
                            chat.running = true;
                            chat.activity = Some("Waiting for your answer".into());
                            chat.items.push(Item::Clarify(cl));
                            notice = Some((key.clone(), "Gyr has a question".into(), first_line(&q)));
                        }
                        _ => {}
                    }
                }
                "prompt.resolved" => {
                    let prompt_id = str_of(&payload, "prompt_id");
                    let outcome = non_empty(str_of(&payload, "outcome")).unwrap_or_else(|| "resolved".into());
                    for item in chat.items.iter_mut() {
                        match item {
                            Item::Approval(a) if a.outcome.is_none() && a.prompt_id.as_deref() == Some(prompt_id.as_str()) => {
                                a.outcome = Some(outcome.clone());
                            }
                            Item::Clarify(c) if c.outcome.is_none() && c.prompt_id.as_deref() == Some(prompt_id.as_str()) => {
                                c.outcome = Some(outcome.clone());
                            }
                            _ => {}
                        }
                    }
                }
                "turn.done" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    if let Some(ctx) = payload.get("context") {
                        chat.set_context(ctx);
                    }
                    chat.seal_assistant();
                    let text = str_of(&payload, "text");
                    if !chat.streamed_this_turn() && !text.trim().is_empty() {
                        chat.items.push(Item::Assistant { text, streaming: false });
                    }
                    let entry_id = str_of(&payload, "entry_id");
                    if !entry_id.is_empty() {
                        chat.bind_latest_assistant_entry(&entry_id);
                    }
                    for item in chat.items.iter_mut() {
                        if let Item::Tool { done, .. } = item {
                            *done = true;
                        }
                    }
                    chat.running = false;
                    chat.activity = None;
                    chat.turn_id = None;
                    if !selected {
                        chat.unread = true;
                    }
                    let reply = chat.items.iter().rev().find_map(|i| match i {
                        Item::Assistant { text, .. } => Some(first_line(text)),
                        Item::Error(e) => Some(first_line(e)),
                        _ => None,
                    });
                    notice = Some((key.clone(), String::new(), reply.unwrap_or_else(|| "Finished".into())));
                    bumped = true;
                    completed = true;
                    flush_follow_ups = true;
                }
                "turn.error" => {
                    if chat.is_stale_turn(&payload) {
                        return;
                    }
                    chat.seal_assistant();
                    for item in chat.items.iter_mut() {
                        if let Item::Tool { done, .. } = item {
                            *done = true;
                        }
                    }
                    let msg = non_empty(str_of(&payload, "message")).unwrap_or_else(|| "The turn failed.".into());
                    chat.items.push(Item::Error(msg));
                    chat.running = false;
                    chat.activity = None;
                    chat.turn_id = None;
                    flush_follow_ups = true;
                }
                _ => return,
            }
        }

        if let Some(n) = notice {
            self.notices.push(n);
        }
        if bumped {
            self.bump(&key);
        }
        if completed {
            self.cache_dirty = true;
            self.retry_push();
        }
        if flush_follow_ups {
            self.flush_follow_ups(&key);
        }
    }
}

// ---------------------------------------------------------------- parsing helpers

fn hydrate_transcript(chat: &mut Chat, items: &[Value]) {
    for raw in items {
        let entry_id = str_of(raw, "entry_id");
        let kind = str_of(raw, "kind");
        let idx = chat.items.len();
        match kind.as_str() {
            "user" => {
                let text = str_of(raw, "text");
                let files: Vec<String> = raw
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(file_basename)).collect())
                    .unwrap_or_default();
                let row_id = (!entry_id.is_empty()).then(|| chat.alloc_entry_id(&entry_id));
                let steer = raw.get("steered").and_then(Value::as_bool).unwrap_or(false);
                chat.items.push(Item::User { text, row_id, files, steer });
                if !entry_id.is_empty() {
                    chat.item_entry_ids.insert(idx, entry_id);
                }
            }
            "assistant" => {
                let text = str_of(raw, "text");
                if !text.trim().is_empty() {
                    chat.items.push(Item::Assistant { text, streaming: false });
                    if !entry_id.is_empty() {
                        chat.item_entry_ids.insert(idx, entry_id);
                    }
                }
            }
            "tool" => {
                let id = str_of(raw, "tool_call_id");
                let name = str_of(raw, "tool_name");
                let context = first_line(&str_of(raw, "tool_context"));
                let summary = first_line(&str_of(raw, "tool_summary"));
                let done = raw.get("done").and_then(Value::as_bool).unwrap_or(true);
                if !name.is_empty() || !context.is_empty() || !summary.is_empty() {
                    chat.items.push(Item::Tool { id, name, context, summary, done });
                    if !entry_id.is_empty() {
                        chat.item_entry_ids.insert(idx, entry_id);
                    }
                }
            }
            "compaction" => {
                let text = non_empty(str_of(raw, "text")).unwrap_or_else(|| "Context compacted".into());
                chat.items.push(Item::Notice(text));
                if !entry_id.is_empty() {
                    chat.item_entry_ids.insert(idx, entry_id);
                }
            }
            "notice" => {
                let text = str_of(raw, "text");
                if !text.trim().is_empty() {
                    chat.items.push(Item::Notice(text));
                    if !entry_id.is_empty() {
                        chat.item_entry_ids.insert(idx, entry_id);
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_hermes_release(v: &Value) -> Option<HermesRelease> {
    if v.is_null() || !v.is_object() {
        return None;
    }
    let key = non_empty(str_of(v, "key"))?;
    Some(HermesRelease {
        key,
        current: str_of(v, "current"),
        target: non_empty(str_of(v, "target")),
        behind: v.get("behind").and_then(Value::as_i64),
        channel: non_empty(str_of(v, "channel")),
        branch: non_empty(str_of(v, "branch")),
        can_apply: v.get("can_apply").and_then(Value::as_bool).unwrap_or(false),
        command: str_of(v, "command"),
        message: non_empty(str_of(v, "message")),
    })
}

fn parse_approval(prompt_id: &str, data: &Value) -> Approval {
    let mut choices: Vec<String> = data
        .get("choices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    if choices.is_empty() {
        choices = vec!["once".into(), "deny".into()];
    }
    let description = non_empty(str_of(data, "reason"))
        .or_else(|| non_empty(str_of(data, "description")))
        .unwrap_or_default();
    Approval {
        request: Value::Null,
        prompt_id: (!prompt_id.is_empty()).then(|| prompt_id.to_owned()),
        command: str_of(data, "command"),
        description,
        choices,
        outcome: None,
    }
}

fn parse_clarify(prompt_id: &str, data: &Value) -> Clarify {
    let questions = match data.get("questions").and_then(Value::as_array) {
        Some(qs) => qs
            .iter()
            .enumerate()
            .map(|(i, q)| match q {
                Value::String(s) => Question {
                    qid: if i == 0 { "answer".into() } else { format!("q{}", i + 1) },
                    text: s.clone(),
                    choices: Vec::new(),
                    answer: TextEdit::new(""),
                },
                _ => Question {
                    qid: non_empty(str_of(q, "qid")).unwrap_or_else(|| {
                        if i == 0 && !prompt_id.is_empty() {
                            prompt_id.to_owned()
                        } else {
                            format!("q{}", i + 1)
                        }
                    }),
                    text: str_of(q, "question"),
                    choices: q
                        .get("choices")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default(),
                    answer: TextEdit::new(""),
                },
            })
            .collect(),
        None => vec![Question {
            qid: "answer".into(),
            text: str_of(data, "question"),
            choices: data
                .get("choices")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect())
                .unwrap_or_default(),
            answer: TextEdit::new(""),
        }],
    };
    Clarify {
        request: Value::Null,
        prompt_id: (!prompt_id.is_empty()).then(|| prompt_id.to_owned()),
        questions,
        outcome: None,
    }
}

fn cron_job(j: &Value) -> CronJob {
    let deliver_push = j.get("deliver_push").and_then(Value::as_bool).unwrap_or(false);
    let trigger_type = non_empty(str_of(j, "trigger_type")).unwrap_or_else(|| "schedule".into());
    CronJob {
        id: non_empty(str_of(j, "id")).unwrap_or_else(|| str_of(j, "job_id")),
        name: str_of(j, "name"),
        schedule: str_of(j, "schedule"),
        prompt: str_of(j, "prompt"),
        deliver: if deliver_push { DELIVER_HERE.to_owned() } else { String::new() },
        enabled: j.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        next_run: format_timestamp(j.get("next_run_at")),
        last_run: format_timestamp(j.get("last_run_at")),
        last_status: str_of(j, "last_status"),
        last_error: str_of(j, "last_error"),
        trigger_type,
        trigger_summary: str_of(j, "trigger_summary"),
        cooldown_seconds: j.get("cooldown_seconds").and_then(Value::as_u64).unwrap_or(0),
        webhook_url: str_of(j, "webhook_url"),
        webhook_secret: str_of(j, "webhook_secret"),
        script_only: j.get("script_only").and_then(Value::as_bool).unwrap_or(false),
    }
}

fn format_timestamp(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            let Some(ms) = n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)) else {
                return String::new();
            };
            use chrono::{Local, TimeZone};
            Local
                .timestamp_opt(ms / 1000, 0)
                .single()
                .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn skill_from_gyr(j: &Value) -> Option<Skill> {
    let name = j.get("name")?.as_str()?.to_owned();
    let category = non_empty(str_of(j, "category")).unwrap_or_else(|| {
        j.get("tags")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    });
    Some(Skill {
        name,
        description: str_of(j, "description"),
        category,
        enabled: j.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        provenance: "gyr".into(),
        usage: 0,
    })
}

fn project_from_gyr(j: &Value) -> Option<Project> {
    let id = j.get("id")?.as_str()?.to_owned();
    let session_ids = j
        .get("session_ids")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    Some(Project {
        id,
        slug: str_of(j, "slug"),
        name: str_of(j, "name"),
        description: str_of(j, "description"),
        status: non_empty(str_of(j, "status")).unwrap_or_else(|| "active".into()),
        folder: str_of(j, "folder"),
        archived: j.get("archived").and_then(Value::as_bool).unwrap_or(false),
        session_ids,
        created_at: j.get("created_at").and_then(Value::as_i64).unwrap_or(0),
        updated_at: j.get("updated_at").and_then(Value::as_i64).unwrap_or(0),
    })
}

fn hub_skill_from_gyr(j: &Value, repo: &str) -> Option<HubSkill> {
    let name = j.get("name")?.as_str()?.to_owned();
    let identifier = non_empty(str_of(j, "identifier")).unwrap_or_else(|| name.clone());
    Some(HubSkill {
        name,
        description: str_of(j, "description"),
        source: repo.to_owned(),
        identifier,
        trust: "trusted".into(),
        category: non_empty(str_of(j, "category")).unwrap_or_else(|| "General".into()),
        installed: j.get("installed").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn error_text(err: &Value) -> String {
    err.get("message").and_then(Value::as_str).unwrap_or("request failed").to_owned()
}

fn str_of(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

fn ms_to_secs(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).map(|ms| ms / 1000.0).unwrap_or(0.0)
}

fn model_from_session(session: &Value) -> Option<(String, String)> {
    let model = str_of(session, "model");
    (!model.is_empty()).then(|| (str_of(session, "provider"), model))
}

fn file_basename(raw: &str) -> String {
    raw.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(raw)
        .to_owned()
}

fn clean_snippet(s: &str) -> String {
    let s = s
        .replace(">>>", "")
        .replace("<<<", "")
        .replace("<b>", "")
        .replace("</b>", "")
        .replace("<mark>", "")
        .replace("</mark>", "");
    first_line(&s.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn first_line(s: &str) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    if line.chars().count() > 160 {
        format!("{}…", line.chars().take(160).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn non_empty(s: String) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reply(h: &mut Hermes, id: u64, result: Value) {
        h.on_inbound(Inbound::Frame(json!({"jsonrpc": "2.0", "id": id, "result": result})));
    }

    fn event(h: &mut Hermes, kind: &str, sid: &str, payload: Value) {
        h.on_inbound(Inbound::Frame(json!({
            "jsonrpc": "2.0",
            "method": "event",
            "params": {"type": kind, "session_id": sid, "payload": payload}
        })));
    }

    #[test]
    fn connect_sends_gyr_v1_bootstrap_rpcs() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.select(Some("s1".into()));
        h.on_inbound(Inbound::Connected);
        let methods: Vec<&str> = h.sent.iter().filter_map(|f| f["method"].as_str()).collect();
        assert_eq!(methods, vec!["session.get", "model.list", "session.list", "cron.list"]);
        assert_eq!(h.sent[0]["params"], json!({"session_id": "s1"}));
        assert_eq!(h.sent[2]["params"], json!({"archived": false, "limit": 200}));
    }

    #[test]
    fn session_list_parses_epoch_ms_and_sets_gyr_source() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.archived_loaded = true;
        h.refresh_list();
        let id = h.last_id();
        reply(
            &mut h,
            id,
            json!({"sessions": [
                {"id": "s1", "title": "First", "preview": "hello", "archived": false, "running": false, "created_at": 1_700_000_000_000i64, "updated_at": 1_700_000_060_000i64},
                {"id": "s2", "title": "Second", "preview": "world", "archived": false, "running": false, "created_at": 1_700_000_120_000i64, "updated_at": 1_700_000_180_000i64}
            ]}),
        );
        assert_eq!(h.sessions.len(), 2);
        assert_eq!(h.sessions[0].id, "s2");
        assert_eq!(h.sessions[0].source, "gyr");
        assert_eq!(h.sessions[0].started_at, 1_700_000_120.0);
        assert_eq!(h.last_activity(&h.sessions[0]), 1_700_000_180.0);
    }

    #[test]
    fn session_get_hydrates_transcript_entry_ids_todos_subagents_and_prompts() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.select(Some("s1".into()));
        let get_id = h.last_id();
        reply(
            &mut h,
            get_id,
            json!({
                "session": {"id": "s1", "title": "Test", "provider": "anthropic", "model": "claude-sonnet-4", "created_at": 1000, "updated_at": 2000},
                "items": [
                    {"entry_id": "e1", "kind": "user", "text": "check files", "files": ["/tmp/note.txt"], "timestamp": 1000},
                    {"entry_id": "e2", "kind": "tool", "tool_call_id": "tc1", "tool_name": "read", "tool_context": "Cargo.toml", "tool_summary": "ok", "done": true, "timestamp": 1100},
                    {"entry_id": "e3", "kind": "assistant", "text": "Looks clean.", "timestamp": 1200},
                    {"entry_id": "e4", "kind": "compaction", "text": "Context compacted", "timestamp": 1300},
                    {"entry_id": "e5", "kind": "user", "text": "run rm", "timestamp": 1400}
                ],
                "todos": [{"id": "t1", "content": "Inspect", "status": "completed"}],
                "subagents": [{"id": "sa1", "conversation_id": "c9", "goal": "Audit", "status": "running", "last": "reading", "started_at": 1000}],
                "pending_prompts": [
                    {"prompt_id": "p1", "kind": "approval", "data": {"tool": "bash", "command": "rm -rf /tmp/x", "reason": "Dangerous"}, "created_at": 1500}
                ],
                "context": {"used": 25000, "window": 100000, "percent": 25.4},
                "running": true
            }),
        );
        let chat = &h.chats["s1"];
        assert_eq!(chat.model, Some(("anthropic".into(), "claude-sonnet-4".into())));
        assert_eq!(chat.context, Some((25000, 100000, 25)));
        assert!(chat.running);
        assert_eq!(chat.todos.len(), 1);
        assert_eq!(chat.subagents.len(), 1);
        assert_eq!(chat.entry_id_for_item(0), Some("e1"));
        assert_eq!(chat.entry_id_for_item(2), Some("e3"));
        assert_eq!(chat.entry_id_for_item(4), Some("e5"));
        assert!(matches!(&chat.items[0], Item::User { row_id: Some(1), files, .. } if files == &["note.txt"]));
        assert!(matches!(&chat.items[5], Item::Approval(a) if a.prompt_id.as_deref() == Some("p1") && a.description == "Dangerous"));

        // Answer approval maps "once" -> "allow".
        h.answer_approval("s1", 5, "once");
        let last = h.sent.last().unwrap();
        assert_eq!(last["method"], "prompt.respond");
        assert_eq!(last["params"], json!({"prompt_id": "p1", "decision": "allow"}));
    }

    #[test]
    fn atomic_edit_rewind_and_fork_send_real_entry_ids() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.select(Some("s1".into()));
        let get_id = h.last_id();
        reply(
            &mut h,
            get_id,
            json!({
                "session": {"id": "s1", "title": "Main"},
                "items": [
                    {"entry_id": "10", "kind": "user", "text": "first"},
                    {"entry_id": "11", "kind": "assistant", "text": "reply 1"},
                    {"entry_id": "12", "kind": "user", "text": "second"},
                    {"entry_id": "13", "kind": "assistant", "text": "reply 2"}
                ],
                "running": false
            }),
        );

        // Fork after first exchange (keep_turns = 1) -> entry_id "11".
        h.fork("s1", 1);
        let fork_req = h.sent.last().unwrap();
        assert_eq!(fork_req["method"], "session.fork");
        assert_eq!(fork_req["params"], json!({"session_id": "s1", "entry_id": "11"}));
        let fork_id = fork_req["id"].as_u64().unwrap();
        reply(&mut h, fork_id, json!({"session": {"id": "s2", "title": "Main (fork)", "updated_at": 5000}}));
        assert_eq!(h.open_request.as_deref(), Some("s2"));

        // Rewind to keep 1 turn -> drops starting at entry_id "12".
        h.rewind("s1", 1);
        let rw_req = h.sent.last().unwrap();
        assert_eq!(rw_req["method"], "session.rewind");
        assert_eq!(rw_req["params"], json!({"session_id": "s1", "entry_id": "12"}));
        let rw_id = rw_req["id"].as_u64().unwrap();
        reply(&mut h, rw_id, json!({"ok": true, "restored_text": "second"}));
        assert_eq!(h.sent.last().unwrap()["method"], "session.get");

        // Reload s1 and test in-place edit -> turn.submit with edit_entry_id "10".
        let reload_id = h.last_id();
        reply(
            &mut h,
            reload_id,
            json!({
                "session": {"id": "s1", "title": "Main"},
                "items": [
                    {"entry_id": "10", "kind": "user", "text": "first"},
                    {"entry_id": "11", "kind": "assistant", "text": "reply 1"}
                ],
                "running": false
            }),
        );
        h.edit("s1", 0, "edited first");
        let edit_req = h.sent.last().unwrap();
        assert_eq!(edit_req["method"], "turn.submit");
        assert_eq!(edit_req["params"], json!({"session_id": "s1", "text": "edited first", "edit_entry_id": "10"}));
    }

    #[test]
    fn turn_events_respect_fencing_and_bind_new_entry_ids() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.sessions.push(SessionRow {
            id: "s1".into(),
            title: "Chat".into(),
            preview: String::new(),
            source: "gyr".into(),
            started_at: 1.0,
            message_count: 0,
        });
        h.select(Some("s1".into()));
        let get_id = h.last_id();
        reply(&mut h, get_id, json!({"session": {"id": "s1"}, "items": [], "running": false}));

        h.send("hi".into());
        event(&mut h, "turn.start", "s1", json!({"turn_id": "t2", "fence_token": 2, "entry_id": "20"}));
        assert_eq!(h.chats["s1"].entry_id_for_item(0), Some("20"));

        // Stale turn delta is ignored.
        event(&mut h, "turn.delta", "s1", json!({"turn_id": "t1", "delta": "stale"}));
        assert_eq!(h.chats["s1"].items.len(), 1);

        // Live turn delta and completion append and bind entry_id.
        event(&mut h, "turn.delta", "s1", json!({"turn_id": "t2", "delta": "Hel"}));
        event(&mut h, "turn.delta", "s1", json!({"turn_id": "t2", "delta": "lo!"}));
        event(
            &mut h,
            "turn.done",
            "s1",
            json!({"turn_id": "t2", "entry_id": "21", "text": "Hello!", "context": {"used": 500, "window": 10000, "percent": 5.0}}),
        );
        let chat = &h.chats["s1"];
        assert!(!chat.running);
        assert_eq!(chat.context, Some((500, 10000, 5)));
        assert_eq!(chat.entry_id_for_item(1), Some("21"));
        assert!(matches!(&chat.items[1], Item::Assistant { text, streaming: false } if text == "Hello!"));
    }

    #[test]
    fn archiving_and_models_use_gyr_v1_rpcs() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.sessions = vec![SessionRow {
            id: "s1".into(),
            title: "Active".into(),
            preview: String::new(),
            source: "gyr".into(),
            started_at: 10.0,
            message_count: 1,
        }];
        h.set_archived("s1", true);
        assert!(h.is_archived("s1"));
        assert_eq!(h.sent.last().unwrap()["method"], "session.update");
        assert_eq!(h.sent.last().unwrap()["params"], json!({"session_id": "s1", "archived": true}));

        h.load_models();
        let mid = h.last_id();
        reply(
            &mut h,
            mid,
            json!({
                "providers": [{"slug": "openai", "name": "OpenAI", "models": ["gpt-5"]}],
                "default": {"provider": "openai", "modelId": "gpt-5"}
            }),
        );
        assert_eq!(h.models.default, Some(("openai".into(), "gpt-5".into())));
        assert_eq!(h.models.providers[0].models, vec!["gpt-5"]);
    }

    #[test]
    fn cron_list_parses_automation_fields_and_defaults_trigger_type() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.cron_refresh();
        let id = h.last_id();
        reply(
            &mut h,
            id,
            json!({
                "jobs": [
                    {
                        "id": "legacy-1",
                        "name": "Morning",
                        "schedule": "0 8 * * *",
                        "prompt": "Brief me",
                        "deliver_push": true,
                        "enabled": true,
                    },
                    {
                        "id": "wh-1",
                        "name": "PR hook",
                        "schedule": "",
                        "prompt": "Review PR",
                        "trigger_type": "webhook",
                        "trigger_summary": "POST /api/hooks/github-pr",
                        "cooldown_seconds": 120,
                        "webhook_url": "/api/hooks/github-pr",
                        "webhook_secret": "s3cr3t",
                        "script_only": true,
                        "deliver_push": false,
                        "enabled": true,
                    }
                ]
            }),
        );
        assert_eq!(h.cron.jobs.len(), 2);
        let legacy = &h.cron.jobs[0];
        assert_eq!(legacy.trigger_type, "schedule");
        assert_eq!(legacy.trigger_summary, "");
        assert_eq!(legacy.cooldown_seconds, 0);
        assert_eq!(legacy.webhook_url, "");
        assert_eq!(legacy.webhook_secret, "");
        assert!(!legacy.script_only);

        let wh = &h.cron.jobs[1];
        assert_eq!(wh.trigger_type, "webhook");
        assert_eq!(wh.trigger_summary, "POST /api/hooks/github-pr");
        assert_eq!(wh.cooldown_seconds, 120);
        assert_eq!(wh.webhook_url, "/api/hooks/github-pr");
        assert_eq!(wh.webhook_secret, "s3cr3t");
        assert!(wh.script_only);
    }

    #[test]
    fn cron_add_automation_and_wrapper_send_expected_payload() {
        let mut h = Hermes::new(Net::start(|_| {}));
        h.conn = Conn::Connected;
        h.cron_add("Daily", "0 9 * * *", "Check disks", "");
        let frame = h.sent.last().unwrap();
        assert_eq!(frame["method"], "cron.create");
        assert_eq!(
            frame["params"],
            json!({
                "name": "Daily",
                "trigger_type": "schedule",
                "trigger_config": {},
                "schedule": "0 9 * * *",
                "prompt": "Check disks",
                "check_cmd": "",
                "script_only": false,
                "cooldown_seconds": 0,
                "deliver_push": true,
            })
        );

        h.cron_add_automation(CreateAutomation {
            name: " RSS ".into(),
            trigger_type: "http_watch".into(),
            trigger_config: json!({"url": "https://example.com/feed.xml", "interval_seconds": 600, "mode": "rss"}),
            schedule: String::new(),
            prompt: " Summarize ".into(),
            check_cmd: String::new(),
            script_only: false,
            cooldown_seconds: 90,
            deliver_push: false,
        });
        let frame2 = h.sent.last().unwrap();
        assert_eq!(frame2["method"], "cron.create");
        assert_eq!(
            frame2["params"],
            json!({
                "name": "RSS",
                "trigger_type": "http_watch",
                "trigger_config": {"url": "https://example.com/feed.xml", "interval_seconds": 600, "mode": "rss"},
                "schedule": "",
                "prompt": "Summarize",
                "check_cmd": "",
                "script_only": false,
                "cooldown_seconds": 90,
                "deliver_push": false,
            })
        );
    }
}
