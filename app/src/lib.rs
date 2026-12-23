//! Gyr: a small, fast native client for a remote Gyr server.
//!
//! A sidebar of chats (most recent first) and the chat itself, talking to Gyr over its `/api/ws` socket.

#[cfg(target_os = "android")]
mod android;
mod cache;
mod config;
mod demo;
mod files;
mod goals;
pub mod hermes;
mod mascot;
pub mod net;
mod update;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rune::{AppSpec, Cx, El, InlineAlign, InlineBox, KeyEvent, PointerPress, ScrollSpec, TextEdit, Tx, col, el, memo, row, text};
use rune_kit::shell::{PaneState, RowStatus, Sidebar, SidebarRow, SplitView, Toolbar};
use rune_kit::{Select, SelectOption, SelectState};
use rune_kit::{Button, ButtonVariant, ControlSize, PaletteSeed, IconButton, IconButtonVariant, InlineBoxItem, InlineDecorations, Kit, Markdown, MenuItem, SegmentedControl, Switch, TextArea, TextInput, context_menu};

use config::Config;
use hermes::{Chat, Conn, Hermes, HermesUpdate, Item, channel_label};
use net::Net;
use update::Update;

/// The running app, for work a press starts on another thread (an update's download).
static APP: std::sync::OnceLock<rune::AppHandle<State>> = std::sync::OnceLock::new();

/// Sidebar rows are virtualised, so every row (and channel header) shares one height: taller on
/// a phone, for a finger and the larger type.
const ROW: f32 = if cfg!(target_os = "android") { 60.0 } else { 34.0 };
/// The sidebar's single-line rows (New chat, Automations, the connection footer).
const SHORT_ROW: f32 = if cfg!(target_os = "android") { 44.0 } else { 32.0 };

/// A chat's last message time for the sidebar: "Today 14:32", "Yesterday 09:05", "Dec 3 18:20",
/// or with the year when it isn't this one.
fn when(t: f64) -> String {
    use chrono::{Datelike, Local, TimeZone};
    if t <= 0.0 {
        return String::new();
    }
    let Some(at) = Local.timestamp_opt(t as i64, 0).single() else { return String::new() };
    let today = Local::now().date_naive();
    let day = at.date_naive();
    let time = at.format("%H:%M");
    if day == today {
        format!("Today {time}")
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday {time}")
    } else if day.year() == today.year() {
        format!("{} {time}", at.format("%b %-d"))
    } else {
        format!("{} {time}", at.format("%b %-d, %Y"))
    }
}

/// What a tapped notification opens.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) enum PendingOpen {
    /// A chat, by stored or runtime session id.
    Chat(String),
    /// The latest run of a scheduled task, by name.
    Cron(String),
}

pub(crate) struct State {
    h: Hermes,
    cfg: Config,
    sidebar: PaneState,
    composer: TextEdit,
    filter: TextEdit,
    /// Whether the sidebar's Archive folder is expanded.
    archive_open: bool,
    collapsed_projects: HashSet<String>,
    managing_project: Option<String>,
    goal_form: goals::Form,
    /// How many runs each scheduled task's card lists.
    runs_shown: HashMap<String, usize>,
    cron_history_job: Option<String>,
    cron_history_date: CronHistoryDate,
    page: Page,
    form: Form,
    /// The chat a right-click menu is open for, and where.
    menu: Option<(String, PointerPress)>,
    /// The composer's model picker is open.
    pub(crate) choosing_model: bool,
    effort_picker: SelectState,
    picker_filter: TextEdit,
    /// The searchable "Manage models" panel is open.
    pub(crate) managing_models: bool,
    /// Active tab inside the "Manage models" panel (Models vs Providers).
    pub(crate) models_tab: ModelsTab,
    /// Search filter inside the "Manage models" panel.
    pub(crate) model_filter: TextEdit,
    /// Optional provider slug filter inside the "Manage models" panel (`None` = All).
    pub(crate) model_provider_filter: Option<String>,
    /// Search filter inside the Providers tab.
    pub(crate) provider_filter: TextEdit,
    /// Provider currently being added or edited in the Providers tab.
    pub(crate) editing_provider: Option<String>,
    pub(crate) provider_key: TextEdit,
    provider_redirect: TextEdit,
    pub(crate) provider_url: TextEdit,
    pub(crate) provider_models: TextEdit,
    /// Provider whose Remove button asks for a second confirmation press.
    pub(crate) confirm_remove_provider: Option<String>,
    /// Last `h.models.provider_seq` observed when syncing the inline provider form.
    provider_form_seq: u64,
    /// The chat being renamed in the sidebar.
    renaming: Option<String>,
    rename: TextEdit,
    cron_form: CronForm,
    /// The Skills page's search field.
    skill_filter: TextEdit,
    skill_group: SkillGroup,
    skill_status: SkillStatus,
    /// Skill groups folded shut, by title.
    skill_collapsed: HashSet<String>,
    /// Files picked (or dropped) to go with the next message.
    attachments: Vec<hermes::Attachment>,
    /// The task list above the composer shows every step (else the current one).
    todos_open: bool,
    /// The worker whose Steer field is open (chat, subagent id), and its text.
    steer: Option<(String, String)>,
    steer_edit: TextEdit,
    /// A tapped notification: open it once a newer listing (past this `list_seq`) arrives.
    pending_open: Option<(PendingOpen, u64)>,
    /// Whether the app's window has native focus (kept by `on_focus`). `None` until the first
    /// event: ask the platform.
    window_focused: Option<bool>,
    /// The scheduled task whose Delete asks to be pressed again.
    confirm_delete: Option<String>,
    /// Narrow windows (phones) show the chat list or a page full screen, not side by side:
    /// whether the list is the one showing.
    pub(crate) list_open: bool,
    /// Whether the last frame was laid out narrow, for `on_key` (which has no window size).
    narrow: std::cell::Cell<bool>,
    /// The message a right-click (long-press on a phone) menu is open for: chat, item, where.
    msg_menu: Option<(String, usize, PointerPress)>,
    /// The message under the pointer, whose actions show: chat, item.
    hover_msg: Option<(String, usize)>,
    /// Runs of tool calls and collapsed system messages shown expanded (collapsed to one line otherwise).
    open_tools: HashSet<String>,
    /// The user message being edited in place: chat, item.
    editing: Option<(String, usize)>,
    /// A chat just opened, whose transcript should land on the start of the message to read
    /// (the latest reply if it was unread, else the newest message) once that row mounts.
    land: Option<(String, bool)>,
    /// The chat whose transcript that landing let go of the bottom: a send follows it again.
    landed: Option<String>,
    edit: TextEdit,
    /// The popup over the chat (see [`Popup`]), and how many have been shown: a timer closes
    /// the one it was started for, not a newer one.
    popup: Option<Popup>,
    popups: u64,
    /// A popup just appeared: its number, for `run` to start its timer.
    popup_timer: Option<u64>,
    /// A sidebar toast awaiting auto-dismiss in headless/test runs: `(toast_id, duration_secs)`.
    pub(crate) toast_timer: Option<(u64, u64)>,
    /// The highlighted slash completion.
    slash_sel: usize,
    /// Composer text whose completions Escape closed.
    slash_closed: Option<String>,
    /// A newer release, and how far installing it got (the sidebar's update card).
    update: Update,
    /// The version whose card was closed with ×: it stays away until a newer one.
    update_hidden: Option<String>,
    /// The Gyr server update key whose card was closed with ×: it stays away until a newer one.
    hermes_update_hidden: Option<String>,
    /// The local cache of chats (`cache.rs`); `None` keeps none (headless scenes and tests).
    cache_file: Option<std::path::PathBuf>,
    /// Per-remote-path download status for inline `MEDIA:<path>` file chips.
    downloads: HashMap<String, FileDownload>,
    /// Bumped whenever `downloads` changes so inline file chips re-render.
    downloads_rev: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileDownload {
    /// Download in progress (`0..=100`%; `0` when total size is unknown).
    Active(u8),
    /// Saved to Downloads under this filename.
    Saved(String),
}

/// A short-lived note floating over the chat, where it shows on a phone too (the sidebar's
/// banner is off screen there): a fork's outcome or another short confirmation.
struct Popup {
    id: u64,
    title: String,
    detail: String,
    icon: &'static rune::Icon,
}

/// How long a popup stays.
const POPUP_SECS: u64 = 3;

/// Below this window width the sidebar and the page take turns on screen.
const NARROW: f32 = 720.0;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ModelsTab {
    #[default]
    Models,
    Providers,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Page {
    Chat,
    Settings,
    Cron,
    Projects,
    Skills,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TriggerKind {
    #[default]
    Schedule,
    Webhook,
    HttpWatch,
    FileWatch,
    CommandWatch,
    Event,
    Email,
}

impl TriggerKind {
    const ALL: &[TriggerKind] = &[
        TriggerKind::Schedule,
        TriggerKind::Webhook,
        TriggerKind::HttpWatch,
        TriggerKind::FileWatch,
        TriggerKind::CommandWatch,
        TriggerKind::Event,
        TriggerKind::Email,
    ];

    fn as_str(self) -> &'static str {
        match self {
            TriggerKind::Schedule => "schedule",
            TriggerKind::Webhook => "webhook",
            TriggerKind::HttpWatch => "http_watch",
            TriggerKind::FileWatch => "file_watch",
            TriggerKind::CommandWatch => "command_watch",
            TriggerKind::Event => "event",
            TriggerKind::Email => "email",
        }
    }

    fn label(self) -> &'static str {
        trigger_label(self.as_str())
    }
}

fn trigger_label(kind: &str) -> &'static str {
    match kind {
        "schedule" => "Schedule",
        "webhook" => "Webhook",
        "http_watch" => "URL watch",
        "file_watch" => "File watch",
        "command_watch" => "Command",
        "event" => "Event",
        "email" => "Email",
        _ => "Schedule",
    }
}

const HTTP_MODES: &[&str] = &["auto", "rss", "hash"];
const CMD_MATCHES: &[&str] = &["non_empty", "non_zero", "changed"];
const EVENT_KINDS: &[&str] = &["server.started", "job.failed", "job.succeeded", "session.completed"];

struct CronForm {
    open: bool,
    trigger: TriggerKind,
    name: TextEdit,
    prompt: TextEdit,
    cooldown: TextEdit,
    notify_phone: bool,
    // Schedule
    schedule: TextEdit,
    check_cmd: TextEdit,
    // Webhook
    webhook_slug: TextEdit,
    webhook_filter: TextEdit,
    // URL watch
    http_url: TextEdit,
    http_interval: TextEdit,
    http_mode: usize,
    // File watch
    file_path: TextEdit,
    file_extensions: TextEdit,
    // Command watch
    cmd_command: TextEdit,
    cmd_interval: TextEdit,
    cmd_match: usize,
    // Event
    event_kind: usize,
    // Email
    email_host: TextEdit,
    email_port: TextEdit,
    email_username: TextEdit,
    email_password: TextEdit,
    email_mailbox: TextEdit,
    email_from: TextEdit,
    email_subject: TextEdit,
    email_interval: TextEdit,
    /// `Cron::added` when the form was last cleared.
    seen: u64,
}

impl Default for CronForm {
    fn default() -> Self {
        CronForm {
            open: false,
            trigger: TriggerKind::Schedule,
            name: TextEdit::new(""),
            prompt: TextEdit::new(""),
            cooldown: TextEdit::new(""),
            notify_phone: true,
            schedule: TextEdit::new(""),
            check_cmd: TextEdit::new(""),
            webhook_slug: TextEdit::new(""),
            webhook_filter: TextEdit::new(""),
            http_url: TextEdit::new(""),
            http_interval: TextEdit::new("900"),
            http_mode: 0,
            file_path: TextEdit::new(""),
            file_extensions: TextEdit::new(""),
            cmd_command: TextEdit::new(""),
            cmd_interval: TextEdit::new("300"),
            cmd_match: 0,
            event_kind: 0,
            email_host: TextEdit::new(""),
            email_port: TextEdit::new("993"),
            email_username: TextEdit::new(""),
            email_password: TextEdit::new(""),
            email_mailbox: TextEdit::new("INBOX"),
            email_from: TextEdit::new(""),
            email_subject: TextEdit::new(""),
            email_interval: TextEdit::new("300"),
            seen: 0,
        }
    }
}

impl CronForm {
    fn parse_u64(s: &str, fallback: u64) -> u64 {
        s.trim().parse::<u64>().ok().filter(|&v| v > 0).unwrap_or(fallback)
    }

    fn is_ready(&self) -> bool {
        if self.prompt.text.trim().is_empty() {
            return false;
        }
        match self.trigger {
            TriggerKind::Schedule => !self.schedule.text.trim().is_empty(),
            TriggerKind::Webhook => true,
            TriggerKind::HttpWatch => !self.http_url.text.trim().is_empty(),
            TriggerKind::FileWatch => !self.file_path.text.trim().is_empty(),
            TriggerKind::CommandWatch => !self.cmd_command.text.trim().is_empty(),
            TriggerKind::Event => true,
            TriggerKind::Email => {
                !self.email_host.text.trim().is_empty()
                    && !self.email_username.text.trim().is_empty()
                    && !self.email_password.text.is_empty()
            }
        }
    }

    fn to_request(&self) -> hermes::CreateAutomation {
        use serde_json::json;
        let trigger_config = match self.trigger {
            TriggerKind::Schedule => json!({}),
            TriggerKind::Webhook => json!({
                "slug": self.webhook_slug.text.trim(),
                "filter": self.webhook_filter.text.trim(),
            }),
            TriggerKind::HttpWatch => json!({
                "url": self.http_url.text.trim(),
                "interval_seconds": Self::parse_u64(&self.http_interval.text, 900),
                "mode": HTTP_MODES.get(self.http_mode).copied().unwrap_or("auto"),
            }),
            TriggerKind::FileWatch => {
                let extensions: Vec<String> = self
                    .file_extensions
                    .text
                    .split(',')
                    .map(|ext| ext.trim())
                    .filter(|ext| !ext.is_empty())
                    .map(|ext| if ext.starts_with('.') { ext.to_owned() } else { format!(".{ext}") })
                    .collect();
                json!({
                    "path": self.file_path.text.trim(),
                    "extensions": extensions,
                    "recursive": false,
                })
            }
            TriggerKind::CommandWatch => json!({
                "command": self.cmd_command.text.trim(),
                "interval_seconds": Self::parse_u64(&self.cmd_interval.text, 300),
                "match": CMD_MATCHES.get(self.cmd_match).copied().unwrap_or("non_empty"),
            }),
            TriggerKind::Event => json!({
                "event": EVENT_KINDS.get(self.event_kind).copied().unwrap_or("server.started"),
            }),
            TriggerKind::Email => {
                let mailbox = self.email_mailbox.text.trim();
                json!({
                    "host": self.email_host.text.trim(),
                    "port": Self::parse_u64(&self.email_port.text, 993),
                    "tls": true,
                    "username": self.email_username.text.trim(),
                    "password": self.email_password.text.clone(),
                    "mailbox": if mailbox.is_empty() { "INBOX" } else { mailbox },
                    "from_filter": self.email_from.text.trim(),
                    "subject_filter": self.email_subject.text.trim(),
                    "interval_seconds": Self::parse_u64(&self.email_interval.text, 300),
                })
            }
        };
        let cooldown_seconds = self.cooldown.text.trim().parse::<u64>().unwrap_or(0);
        let (schedule, check_cmd) = if self.trigger == TriggerKind::Schedule {
            (self.schedule.text.clone(), self.check_cmd.text.clone())
        } else {
            (String::new(), String::new())
        };
        hermes::CreateAutomation {
            name: self.name.text.clone(),
            trigger_type: self.trigger.as_str().into(),
            trigger_config,
            schedule,
            prompt: self.prompt.text.clone(),
            check_cmd,
            script_only: false,
            cooldown_seconds,
            deliver_push: self.notify_phone,
        }
    }
}

struct Form {
    url: TextEdit,
    token: TextEdit,
    username: TextEdit,
    password: TextEdit,
    password_mode: bool,
    /// The Cloudflare Access fields show.
    access: bool,
    access_id: TextEdit,
    access_secret: TextEdit,
}

impl Form {
    fn from(cfg: &Config) -> Form {
        Form {
            url: TextEdit::new(cfg.url.clone()),
            token: TextEdit::new(cfg.token.clone()),
            username: TextEdit::new(cfg.username.clone()),
            password: TextEdit::new(cfg.password.clone()),
            password_mode: cfg.mode == "password",
            access: !cfg.access_id.trim().is_empty(),
            access_id: TextEdit::new(cfg.access_id.clone()),
            access_secret: TextEdit::new(cfg.access_secret.clone()),
        }
    }
}

impl State {
    fn connect(&mut self) {
        match self.cfg.target() {
            Some(t) => {
                self.h.conn = Conn::Connecting { attempt: 0, last_error: None };
                self.h.net().connect(t);
            }
            None => {
                self.h.net().stop();
                self.h.conn = Conn::Idle;
                self.page = Page::Settings;
                self.list_open = false;
            }
        }
    }

    /// Cold-start cache restoration: desktop (`reopen = true`) reopens the last selected chat,
    /// while Android (`reopen = false`) loads the cached list and stays on the conversations panel
    /// (`list_open = true`, nothing selected) unless a tapped notification opens a chat.
    pub(crate) fn init_from_cache(&mut self, cache_file: Option<std::path::PathBuf>, reopen: bool) {
        self.cache_file = cache_file;
        self.load_cache(reopen);
    }

    /// Shows the cached chat list (and, with `reopen`, reopens the last chat on its cached
    /// transcript) while the backend isn't there yet. A missing or foreign cache shows nothing.
    fn load_cache(&mut self, reopen: bool) {
        let (Some(path), Some(key)) = (self.cache_file.as_deref(), cache::key(&self.cfg)) else { return };
        let Some(c) = cache::load(path, &key) else { return };
        let selected = cache::apply(&mut self.h, c);
        if reopen && let Some(id) = selected {
            self.open(Some(id));
        }
        self.h.cache_dirty = false;
    }

    /// Writes the cache if the chat list, a transcript or the selection changed.
    fn save_cache(&mut self) {
        if !std::mem::take(&mut self.h.cache_dirty) {
            return;
        }
        // Nothing listed and nothing cached: no news to write over the file with.
        if self.h.sessions.is_empty() && !self.h.listed_once {
            return;
        }
        if let (Some(path), Some(key)) = (self.cache_file.as_deref(), cache::key(&self.cfg)) {
            cache::save(path, &cache::snapshot(&self.h, &key));
        }
    }

    fn save_form(&mut self) {
        let old_key = cache::key(&self.cfg);
        let f = &self.form;
        self.cfg.url = config::normalize_url(&f.url.text);
        self.cfg.mode = if f.password_mode { "password" } else { "token" }.into();
        self.cfg.token = f.token.text.trim().to_owned();
        self.cfg.username = f.username.text.trim().to_owned();
        self.cfg.password = f.password.text.clone();
        // Switched off, the token is forgotten (as the fields are hidden, nothing would show it's set).
        self.cfg.access_id = if f.access { f.access_id.text.trim().to_owned() } else { String::new() };
        self.cfg.access_secret = if f.access { f.access_secret.text.trim().to_owned() } else { String::new() };
        config::save(&self.cfg);
        // Another backend or account: its chats aren't this one's.
        if cache::key(&self.cfg) != old_key
            && let Some(path) = &self.cache_file
        {
            cache::clear(path);
        }
        self.h.sessions.clear();
        self.h.clear_archived();
        self.h.chats.clear();
        self.h.selected = None;
        self.h.listed_once = false;
        self.h.cron = Default::default();
        self.h.projects = Default::default();
        self.collapsed_projects.clear();
        self.managing_project = None;
        self.h.hermes_update = HermesUpdate::None;
        self.hermes_update_hidden = None;
        self.page = Page::Chat;
        self.list_open = true;
        self.h.cache_dirty = false;
        self.load_cache(false);
        self.connect();
    }

    fn send(&mut self, tx: &mut Tx) {
        self.land = None;
        if let Some(key) = self.landed.take().filter(|k| self.h.selected.as_ref() == Some(k)) {
            tx.scroll_to_bottom(format!("transcript/{key}"));
        }
        let text = std::mem::take(&mut self.composer.text);
        self.composer = TextEdit::new("");
        self.composer.focused = true;
        let files = std::mem::take(&mut self.attachments);
        if self.h.current().is_some_and(|c| c.running) {
            self.h.steer_with(text, files);
        } else {
            self.h.send_with(text, files);
        }
        self.composer_changed();
    }

    fn send_queue(&mut self, tx: &mut Tx) {
        self.land = None;
        if let Some(key) = self.landed.take().filter(|k| self.h.selected.as_ref() == Some(k)) {
            tx.scroll_to_bottom(format!("transcript/{key}"));
        }
        let text = std::mem::take(&mut self.composer.text);
        self.composer = TextEdit::new("");
        self.composer.focused = true;
        let files = std::mem::take(&mut self.attachments);
        self.h.queue_with(text, files);
        self.composer_changed();
    }

    /// Adds a picked or dropped file to the next message, unless it is too big or unreadable.
    fn attach(&mut self, name: String, bytes: Result<Vec<u8>, String>) {
        let problem = match bytes {
            Ok(b) if b.len() > hermes::ATTACH_MAX_BYTES => Some(too_big(&name)),
            Ok(b) if b.is_empty() => Some(format!("{name} is empty")),
            Ok(b) => {
                self.attachments.push(hermes::Attachment::new(name, b));
                None
            }
            Err(e) => Some(e),
        };
        if let Some(p) = problem {
            // A popup, not the sidebar's banner: it shows over the chat on a phone too.
            self.popups += 1;
            self.popup = Some(Popup { id: self.popups, title: "Couldn't attach".into(), detail: p, icon: &rune_kit::glyphs::WARNING });
            self.popup_timer = Some(self.popups);
        }
    }

    /// Opens the system's file picker (the document picker on Android) for attachments.
    fn pick_attachments(&mut self, tx: &mut Tx) {
        let options = rune::FileDialogOptions { title: "Attach files".into(), ..Default::default() };
        tx.pick_files(options, |s: &mut State, result, _| match result {
            Ok(Some(handles)) => {
                for h in handles {
                    let name = h.name().to_owned();
                    let bytes = match h.size() {
                        Some(n) if n as usize > hermes::ATTACH_MAX_BYTES => Err(too_big(&name)),
                        _ => h.read_bytes().map_err(|e| format!("Couldn't read {name}: {e}")),
                    };
                    s.attach(name, bytes);
                }
            }
            Ok(None) => {}
            Err(e) => s.attach(String::new(), Err(format!("The file picker didn't open: {e}"))),
        });
    }

    fn set_composer(&mut self, t: String) {
        let end = t.len();
        self.composer = TextEdit::new(t);
        self.composer.focused = true;
        self.composer.set_caret(end);
        self.composer_changed();
    }

    fn composer_changed(&mut self) {
        self.slash_sel = 0;
        if self.slash_closed.as_ref().is_some_and(|t| *t != self.composer.text) {
            self.slash_closed = None;
        }
        self.h.complete_slash(&self.composer.text);
    }

    /// The slash completions to show for the composer's text, if any. While the backend's answer
    /// for the latest keystroke is on its way, the last list stays up (narrowed locally when the
    /// text only grew), so typing doesn't blank and redraw it.
    fn slash_items(&self) -> Vec<&hermes::SlashItem> {
        let t = &self.composer.text;
        let sl = &self.h.slash;
        if sl.query.is_empty() || !t.starts_with('/') || t.starts_with("//") || t.contains('\n') || self.slash_closed.as_ref() == Some(t) {
            return Vec::new();
        }
        if sl.query == *t || !t.starts_with(sl.query.as_str()) {
            return sl.items.iter().collect();
        }
        let token: String = t.chars().skip(sl.replace_from).collect::<String>().to_lowercase();
        let narrowed: Vec<_> = sl.items.iter().filter(|i| i.text.to_lowercase().contains(&token)).collect();
        if narrowed.is_empty() { sl.items.iter().collect() } else { narrowed }
    }

    /// The composer's text with completion `i` put in, or `None` when it changes nothing.
    fn slash_applied(&self, i: usize) -> Option<String> {
        let item = *self.slash_items().get(i)?;
        let t = &self.composer.text;
        let at = t.char_indices().nth(self.h.slash.replace_from).map_or(t.len(), |(b, _)| b);
        let mut next = format!("{}{}", &t[..at], item.text);
        // A whole command name: a space, ready for its arguments.
        if !next.contains(' ') {
            next.push(' ');
        }
        (next.trim_end() != t.trim_end()).then_some(next)
    }

    fn apply_slash(&mut self, i: usize) -> bool {
        match self.slash_applied(i) {
            Some(next) => {
                self.set_composer(next);
                true
            }
            None => false,
        }
    }

    /// The update checker found `r`.
    fn found_update(&mut self, r: update::Release) {
        if !self.update.busy() && self.update.release().is_none_or(|old| old.version != r.version || matches!(self.update, Update::Available(_))) {
            self.update = Update::Available(r);
        }
    }

    /// Schedules an auto-dismiss timer for any newly shown sidebar toast when running live,
    /// or stores `(toast_id, duration_secs)` in `self.toast_timer` for headless tests.
    pub(crate) fn sync_toast_timer(&mut self) {
        if let Some((id, secs)) = self.h.toast_timer.take() {
            if let Some(app) = APP.get().cloned() {
                self.toast_timer = None;
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(secs));
                    app.update(move |s: &mut State, _| s.expire_toast(id));
                });
            } else {
                self.toast_timer = Some((id, secs));
            }
        } else if self.h.toast.is_none() {
            self.toast_timer = None;
        }
    }

    /// Shows a sidebar toast and schedules its auto-dismiss timer.
    pub(crate) fn show_toast(&mut self, text: impl Into<String>, error: bool) {
        self.h.toast(text, error);
        self.sync_toast_timer();
    }

    /// Clears the sidebar toast immediately and invalidates any pending timer.
    pub(crate) fn dismiss_toast(&mut self) {
        self.h.dismiss_toast();
        self.toast_timer = None;
    }

    /// Expires the sidebar toast with `id` if it is still active; stale ids are ignored.
    pub(crate) fn expire_toast(&mut self, id: u64) {
        self.h.expire_toast(id);
        if self.toast_timer.is_some_and(|(tid, _)| tid == id) {
            self.toast_timer = None;
        }
    }

    pub(crate) fn set_archived(&mut self, id: &str, archived: bool) {
        self.h.set_archived(id, archived);
        self.sync_toast_timer();
    }

    pub(crate) fn rename(&mut self, id: &str, title: &str) {
        self.h.rename(id, title);
        self.sync_toast_timer();
    }

    /// Shows a short-lived toast over the chat and schedules its dismissal when running live.
    fn show_popup(&mut self, title: String, detail: String, icon: &'static rune::Icon) {
        self.popups += 1;
        let id = self.popups;
        self.popup = Some(Popup { id, title, detail, icon });
        if let Some(app) = APP.get().cloned() {
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(POPUP_SECS));
                app.update(move |s: &mut State, _| {
                    if s.popup.as_ref().is_some_and(|p| p.id == id) {
                        s.popup = None;
                    }
                });
            });
        } else {
            self.popup_timer = Some(id);
        }
    }

    /// Inline `MEDIA:<path>` chip pressed: stream the file from Gyr straight into Downloads.
    fn download_file(&mut self, path: String) {
        if matches!(self.downloads.get(&path), Some(FileDownload::Active(_))) {
            return;
        }
        self.downloads.insert(path.clone(), FileDownload::Active(0));
        self.downloads_rev += 1;
        let Some(app) = APP.get().cloned() else { return };
        let net = self.h.net().clone();
        let _ = std::thread::Builder::new().name("gyr-download".into()).spawn(move || {
            let progress = {
                let (app, path) = (app.clone(), path.clone());
                move |pct| {
                    let path = path.clone();
                    app.update(move |s: &mut State, _| {
                        if matches!(s.downloads.get(&path), Some(FileDownload::Active(_))) {
                            s.downloads.insert(path, FileDownload::Active(pct));
                            s.downloads_rev += 1;
                        }
                    });
                }
            };
            match files::download_to_downloads(&net, &path, progress) {
                Ok(saved) => {
                    let detail = format!("{} ({})", saved.filename, files::format_size(saved.bytes));
                    let name = saved.filename;
                    app.update(move |s: &mut State, _| {
                        s.downloads.insert(path, FileDownload::Saved(name));
                        s.downloads_rev += 1;
                        s.show_popup("Saved to Downloads".into(), detail, &rune_kit::glyphs::CIRCLE_CHECK);
                    });
                }
                Err(e) => {
                    app.update(move |s: &mut State, _| {
                        s.downloads.remove(&path);
                        s.downloads_rev += 1;
                        s.show_popup("Download failed".into(), e, &rune_kit::glyphs::WARNING);
                    });
                }
            }
        });
    }

    /// Update pressed: download the release and install it, or, with nothing this build installs
    /// from, open its page.
    fn start_update(&mut self, tx: &mut Tx) {
        let Some(r) = self.update.release().cloned() else { return };
        let (Some(asset), Some(app)) = (r.asset.clone(), APP.get().cloned()) else {
            let _ = tx.open_url(&r.page);
            return;
        };
        self.update = Update::Downloading(r.clone(), 0);
        std::thread::spawn(move || {
            let progress = {
                let app = app.clone();
                move |pct| {
                    app.update(move |s: &mut State, _| {
                        if let Update::Downloading(_, p) = &mut s.update {
                            *p = pct;
                        }
                    })
                }
            };
            let done = update::download(&asset, progress).and_then(|path| {
                let r = r.clone();
                app.update(move |s: &mut State, _| s.update = Update::Installing(r));
                update::install(&path)
            });
            if let Err(e) = done {
                app.update(move |s: &mut State, _| s.update = Update::Failed(r, e));
            }
        });
    }

    fn close_detail(&mut self) {
        self.choosing_model = false;
        self.effort_picker = SelectState::default();
        self.managing_models = false;
        self.model_filter.focused = false;
        self.provider_filter.focused = false;
        self.editing_provider = None;
        self.confirm_remove_provider = None;
        self.cron_history_job = None;
    }

    fn open(&mut self, id: Option<String>) {
        self.close_detail();
        self.pending_open = None;
        self.editing = None;
        self.hover_msg = None;
        // On a phone, opening a chat is for reading it: the keyboard stays down until the
        // composer is tapped. A new chat is for typing.
        let read_first = cfg!(target_os = "android") && id.is_some();
        // Choosing the chat already on screen leaves its rows mounted and its scroll where it is.
        let showing = self.page == Page::Chat && !(self.narrow.get() && self.list_open) && self.h.selected == id;
        if !showing {
            self.land = id.clone().map(|id| {
                let unread = self.h.chats.get(&id).is_some_and(|c| c.unread);
                (id, unread)
            });
            self.landed = None;
        }
        self.h.select(id);
        self.page = Page::Chat;
        self.list_open = false;
        self.composer.focused = !read_first;
        self.save_cache();
    }

    /// Whether a text field on the chat screen other than the composer has focus.
    fn other_chat_field_focused(&self) -> bool {
        self.filter.focused
            || self.renaming.is_some()
            || self.rename.focused
            || self.edit.focused
            || self.steer_edit.focused
            || self.h.current().is_some_and(|c| {
                c.items.iter().any(|item| match item {
                    Item::Clarify(q) => q.outcome.is_none() && q.questions.iter().any(|qu| qu.answer.focused),
                    _ => false,
                })
            })
    }

    /// Focuses the chat composer on desktop when the chat view is showing and no inline editor or
    /// menu owns the pane.
    fn focus_composer(&mut self) {
        if cfg!(target_os = "android")
            || self.page != Page::Chat
            || (self.narrow.get() && self.list_open)
            || self.editing.is_some()
            || self.steer.is_some()
            || self.menu.is_some()
            || self.msg_menu.is_some()
            || self.choosing_model
            || self.managing_models
        {
            return;
        }
        self.composer.focused = true;
    }

    pub(crate) fn open_models_page(&mut self, provider: Option<String>) {
        self.choosing_model = false;
        self.managing_models = true;
        self.models_tab = ModelsTab::Models;
        self.model_provider_filter = provider;
        self.model_filter.focused = true;
        self.confirm_remove_provider = None;
        if !self.h.models.loaded || self.h.models.error.is_some() {
            self.h.load_models();
        }
    }

    pub(crate) fn open_providers_page(&mut self) {
        self.choosing_model = false;
        self.managing_models = true;
        self.models_tab = ModelsTab::Providers;
        self.provider_filter.focused = true;
        self.confirm_remove_provider = None;
        if !self.h.models.loaded || self.h.models.error.is_some() {
            self.h.load_models();
        }
    }

    pub(crate) fn start_edit_provider(&mut self, id: &str, existing_url: &str) {
        self.editing_provider = Some(id.to_owned());
        self.confirm_remove_provider = None;
        self.h.models.provider_error = None;
        self.provider_key = TextEdit::new("");
        self.provider_url = TextEdit::new(if existing_url.is_empty() {
            "http://127.0.0.1:11434/v1"
        } else {
            existing_url
        });
        self.provider_models = TextEdit::new("");
        if id == "local" {
            self.provider_url.focused = true;
        } else if !self.h.models.catalog.iter().any(|p| p.id == id && p.chatgpt_login) {
            self.provider_key.focused = true;
        }
    }

    /// Tracks native window focus and, on desktop, returns focus to the composer when the window
    /// comes back to the front without another text field holding it.
    pub(crate) fn on_window_focus(&mut self, focused: bool) {
        self.window_focused = Some(focused);
        if focused && !self.other_chat_field_focused() {
            self.focus_composer();
        }
    }

    pub(crate) fn on_inbound(&mut self, ev: net::Inbound) -> bool {
        let connected = matches!(ev, net::Inbound::Connected);
        let changed = self.h.on_inbound(ev);
        if self.h.models.login.is_none() && !self.provider_redirect.text.is_empty() {
            self.provider_redirect = TextEdit::new("");
        }
        if connected {
            if self.h.hermes_update.busy() {
                self.h.hermes_update = HermesUpdate::None;
            }
            self.h.check_hermes_update();
        }
        if self.h.models.provider_seq != self.provider_form_seq {
            self.provider_form_seq = self.h.models.provider_seq;
            self.editing_provider = None;
            self.confirm_remove_provider = None;
            self.provider_key = TextEdit::new("");
            self.provider_models = TextEdit::new("");
        }
        self.sync_toast_timer();
        if let Some((title, detail, error)) = self.h.flash.take() {
            self.popups += 1;
            let icon = match (error, std::mem::take(&mut self.h.flash_check)) {
                (true, _) => &rune_kit::glyphs::WARNING,
                (false, true) => &rune_kit::glyphs::CIRCLE_CHECK,
                (false, false) => &FORK,
            };
            self.popup = Some(Popup { id: self.popups, title, detail, icon });
            self.popup_timer = Some(self.popups);
        }
        if let Some(t) = self.h.prefill.take() {
            // A command handed text back for the composer (to edit, then send).
            self.set_composer(t);
        }
        if let Some(t) = self.h.unsent.take().filter(|_| self.composer.text.trim().is_empty()) {
            self.set_composer(t);
        }
        if let Some(id) = self.h.open_request.take() {
            // A fork exists: show it.
            self.open(Some(id));
        }
        self.post_notices();
        if self.h.cron.added != self.cron_form.seen {
            // A task was created: close and clear the form.
            self.cron_form = CronForm { seen: self.h.cron.added, ..Default::default() };
        }
        self.save_cache();
        changed
    }

    /// System notifications for what needs the user, or finished, while they're elsewhere:
    /// only when the window isn't focused. A click opens that chat.
    fn post_notices(&mut self) {
        let focused = !cfg!(target_os = "android")
            && self.window_focused.unwrap_or_else(rune_notify::app_focused);
        self.post_notices_when_focused(focused);
    }

    fn post_notices_when_focused(&mut self, focused: bool) {
        if let Some((what, seq)) = self.pending_open.take() {
            if self.h.list_seq > seq {
                match what {
                    PendingOpen::Chat(id) => self.show_chat(&id),
                    PendingOpen::Cron(job) => self.show_cron_run(&job),
                }
            } else {
                self.pending_open = Some((what, seq));
            }
        }
        // On Android the Kotlin side knows whether the app is on screen, and drops them there:
        // `post_notices` passes `focused: false` there and `post_notice` is a no-op.
        for (chat, title, body) in self.take_notices(focused) {
            let title = if title.is_empty() { self.h.row(&chat).map(|r| r.display_title().to_owned()).unwrap_or_else(|| "Gyr".into()) } else { title };
            post_notice(chat, title, body);
        }
    }

    /// What to post now. With the window focused the notices are dropped, not kept: they would
    /// all post on leaving it, for replies already read.
    fn take_notices(&mut self, focused: bool) -> Vec<(String, String, String)> {
        let notices = std::mem::take(&mut self.h.notices);
        if focused { Vec::new() } else { notices }
    }

    /// A notification was tapped: if the chat is already known locally (from the cache or a
    /// previous listing), open it right away so `session.resume` starts immediately (or runs
    /// first on `Connected` during a cold start) instead of waiting for a `session.list`
    /// roundtrip. Still refresh the listing so the sidebar stays up to date; unknown chats and
    /// cron runs wait for the newer listing as before.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn open_pushed(&mut self, what: PendingOpen) {
        match what {
            PendingOpen::Chat(id) => {
                if let Some(stored) = self.h.known_chat(&id) {
                    self.pending_open = None;
                    self.open(Some(stored));
                    self.h.refresh_list();
                    return;
                }
                self.pending_open = Some((PendingOpen::Chat(id), self.h.list_seq));
            }
            PendingOpen::Cron(job) => {
                self.pending_open = Some((PendingOpen::Cron(job), self.h.list_seq));
            }
        }
        self.h.refresh_list();
    }

    /// Opens chat `id` (a stored or a runtime session id) if the list has it.
    fn show_chat(&mut self, id: &str) {
        if let Some(stored) = self.h.known_chat(id) {
            self.open(Some(stored));
        }
    }

    /// Opens the newest run of `job` (a `cron` chat titled after it), else the scheduled tasks.
    fn show_cron_run(&mut self, job: &str) {
        let run = self.h.sessions.iter().find(|r| r.source == "cron" && r.display_title().starts_with(job)).map(|r| r.id.clone());
        match run {
            Some(id) => self.open(Some(id)),
            None => self.open_cron(),
        }
    }

    fn start_rename(&mut self, id: &str) {
        let title = self.h.row(id).map(|r| r.display_title().to_owned()).unwrap_or_default();
        self.rename = TextEdit::new(title);
        self.rename.anchor = 0; // select it all
        self.rename.focused = true;
        self.renaming = Some(id.to_owned());
        self.menu = None;
    }

    /// Opens user message `i` for editing in place.
    fn start_edit(&mut self, chat: &str, i: usize) {
        let Some(Item::User { text, .. }) = self.h.chats.get(chat).and_then(|c| c.items.get(i)) else { return };
        self.edit = TextEdit::new(text.clone());
        self.edit.focused = true;
        self.editing = Some((chat.to_owned(), i));
        self.msg_menu = None;
    }

    /// Sends the edited message: the backend drops the original and everything after it.
    fn save_edit(&mut self) {
        let Some((chat, i)) = self.editing.take() else { return };
        let text = std::mem::take(&mut self.edit.text);
        self.edit = TextEdit::new("");
        self.h.edit(&chat, i, &text);
        self.composer.focused = true;
    }

    /// Rewinds to message `i`: to before it for a user message (whose text goes back in the
    /// composer, unless a draft is there), to after it for a reply.
    fn rewind_to(&mut self, chat: &str, i: usize) {
        self.msg_menu = None;
        let Some(c) = self.h.chats.get(chat) else { return };
        let (keep_turns, refill) = match c.items.get(i) {
            Some(Item::User { text, .. }) => (c.turns_through(i) - 1, Some(text.clone())),
            Some(_) => (c.turns_through(i), None),
            None => return,
        };
        if c.turns() <= keep_turns {
            return;
        }
        if !self.h.can_rewrite(chat) {
            return self.show_toast("Wait for the reply to finish, then rewind", true);
        }
        self.editing = None;
        self.h.rewind(chat, keep_turns);
        if let Some(t) = refill.filter(|_| self.composer.text.trim().is_empty()) {
            self.composer = TextEdit::new(t);
        }
        self.composer.focused = true;
    }

    /// Forks the chat into a new one that ends with message `i`'s exchange.
    fn fork_at(&mut self, chat: &str, i: usize) {
        self.msg_menu = None;
        let Some(keep) = self.h.chats.get(chat).map(|c| c.turns_through(i)) else { return };
        if self.h.can_fork(chat) {
            self.h.fork(chat, keep);
        }
    }

    fn open_cron(&mut self) {
        self.close_detail();
        self.page = Page::Cron;
        self.list_open = false;
        self.h.cron_refresh();
    }

    pub(crate) fn open_projects(&mut self) {
        self.close_detail();
        self.page = Page::Projects;
        self.list_open = false;
        self.h.projects_refresh();
    }

    pub(crate) fn open_skills(&mut self) {
        self.close_detail();
        self.page = Page::Skills;
        self.list_open = false;
        self.h.skills_refresh();
    }

    pub(crate) fn open_settings(&mut self) {
        self.close_detail();
        self.form = Form::from(&self.cfg);
        self.page = Page::Settings;
        self.list_open = false;
        self.h.retry_push();
        if self.h.conn == Conn::Connected && (!self.h.models.loaded || self.h.models.error.is_some()) {
            self.h.load_models();
        }
    }

    /// Writes `self.cfg` when running as the real app (headless scenes and tests leave `cache_file` unset).
    fn save_config(&self) {
        if self.cache_file.is_some() {
            config::save(&self.cfg);
        }
    }
}

// ------------------------------------------------------------------------------------ sidebar

/// One line of the (virtualised) chat list.
#[derive(Clone)]
enum Entry {
    ArchiveFolder { count: usize, open: bool },
    ArchivedChat(usize),
    Project(usize),
    ProjectChat(usize),
    Chat(usize),
    /// A muted section heading ("Chats", "In Archive", "In messages", "No archived chats").
    Heading(String),
    Hit(usize),
}

/// A chat with no title and no messages (an abandoned "new chat", or a channel's reset stub):
/// left out of the sidebar, unless it is open or has something in it here.
fn is_empty_chat(s: &State, r: &hermes::SessionRow) -> bool {
    r.message_count == 0
        && r.title.trim().is_empty()
        && r.preview.trim().is_empty()
        && s.h.selected.as_deref() != Some(r.id.as_str())
        && s.h.chats.get(&r.id).is_none_or(|c| c.items.is_empty())
}

/// Date filter for the Cron history popup.
#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum CronHistoryDate {
    #[default]
    All,
    Today,
    Last7Days,
    Last30Days,
}

/// Chats started by a scheduled task: they live on the Scheduled tasks page, not in the sidebar.
fn is_cron(r: &hermes::SessionRow) -> bool {
    r.source.eq_ignore_ascii_case("cron") || r.title.trim_start().starts_with("Cron: ")
}

fn entries(s: &State) -> Vec<Entry> {
    let needle = s.filter.text.trim().to_lowercase();
    let visible: Vec<usize> = (0..s.h.sessions.len())
        .filter(|&i| {
            let r = &s.h.sessions[i];
            !is_cron(r) && !is_empty_chat(s, r) && (needle.is_empty() || r.title.to_lowercase().contains(&needle) || r.preview.to_lowercase().contains(&needle))
        })
        .collect();
    let visible_archived: Vec<usize> = (0..s.h.archived_sessions.len())
        .filter(|&i| {
            let r = &s.h.archived_sessions[i];
            !is_cron(r) && !is_empty_chat(s, r) && (needle.is_empty() || r.title.to_lowercase().contains(&needle) || r.preview.to_lowercase().contains(&needle))
        })
        .collect();

    let mut out = Vec::new();
    if needle.is_empty() {
        // A chat can belong to several projects. Give it one stable row in the first
        // matching active project, preserving the session list's recency order.
        let mut owner = HashMap::new();
        for (i, project) in s.h.projects.list.iter().enumerate().filter(|(_, p)| !p.archived) {
            for id in &project.session_ids {
                owner.entry(id.as_str()).or_insert(i);
            }
        }
        let mut groups = vec![Vec::new(); s.h.projects.list.len()];
        let mut recent = Vec::new();
        for i in visible {
            if let Some(&group) = owner.get(s.h.sessions[i].id.as_str()) {
                groups[group].push(i);
            } else {
                recent.push(i);
            }
        }
        for (i, group) in groups.into_iter().enumerate().filter(|(_, group)| !group.is_empty()) {
            out.push(Entry::Project(i));
            if !s.collapsed_projects.contains(&s.h.projects.list[i].id) {
                out.extend(group.into_iter().map(Entry::ProjectChat));
            }
        }
        if !recent.is_empty() {
            out.push(Entry::Heading("Recent".into()));
            out.extend(recent.into_iter().map(Entry::Chat));
        }
        out.push(Entry::ArchiveFolder { count: visible_archived.len(), open: s.archive_open });
        if s.archive_open {
            if visible_archived.is_empty() {
                let msg = if s.h.archived_loading && !s.h.archived_loaded { "Loading archived chats…" } else { "No archived chats" };
                out.push(Entry::Heading(msg.into()));
            } else {
                out.extend(visible_archived.into_iter().map(Entry::ArchivedChat));
            }
        }
    } else {
        out.extend(visible.iter().copied().map(Entry::Chat));
        if !visible_archived.is_empty() {
            out.push(Entry::Heading("In Archive".into()));
            out.extend(visible_archived.iter().copied().map(Entry::ArchivedChat));
        }
        // While filtering, the backend's full-text search adds chats whose messages match.
        let shown: HashSet<&str> = visible
            .iter()
            .map(|&i| s.h.sessions[i].id.as_str())
            .chain(visible_archived.iter().map(|&i| s.h.archived_sessions[i].id.as_str()))
            .collect();
        let hits: Vec<usize> = (0..s.h.search_hits.len()).filter(|&i| !shown.contains(s.h.search_hits[i].id.as_str())).collect();
        if !hits.is_empty() {
            out.push(Entry::Heading("In messages".into()));
            out.extend(hits.into_iter().map(Entry::Hit));
        } else if s.h.searching {
            out.push(Entry::Heading("Searching messages…".into()));
        }
    }
    out
}

fn entry_key(s: &State, e: &Entry) -> String {
    match e {
        Entry::ArchiveFolder { .. } => "folder:archive".into(),
        Entry::ArchivedChat(i) => format!("a:{}", s.h.archived_sessions[*i].id),
        Entry::Project(i) => format!("project:{}", s.h.projects.list[*i].id),
        Entry::ProjectChat(i) | Entry::Chat(i) => format!("s:{}", s.h.sessions[*i].id),
        Entry::Heading(t) => format!("h:{t}"),
        Entry::Hit(i) => format!("hit:{}", s.h.search_hits[*i].id),
    }
}

fn chat_sidebar_row(s: &State, r: &hermes::SessionRow, indented: bool, k: &Kit, dark: bool) -> El {
    let subtitle = if cfg!(target_os = "android") { when(s.h.last_activity(r)) } else { String::new() };
    let selected = s.h.selected.as_deref() == Some(r.id.as_str()) && s.page == Page::Chat;
    // 0: none, 1: needs attention, 2: busy, 3: unread.
    let status = s.h.chats.get(&r.id).map_or(0u8, |c| {
        if c.needs_attention() {
            1
        } else if c.running {
            2
        } else if c.unread {
            3
        } else {
            0
        }
    });
    let renaming = s.renaming.as_deref() == Some(r.id.as_str());
    let build = || {
        let (id, rename_id, menu_id) = (r.id.clone(), r.id.clone(), r.id.clone());
        let mut row = SidebarRow::new(r.display_title().to_owned())
            .height(ROW)
            .selected(selected)
            .on_select(move |s: &mut State, _| s.open(Some(id.clone())))
            .on_double_click(move |s: &mut State, _| s.start_rename(&rename_id));
        if cfg!(target_os = "android") {
            row = row.subtitle(subtitle.clone());
        }
        if renaming {
            row = row.renaming(
                &s.rename,
                |s: &mut State| &mut s.rename,
                |s: &mut State, _| {
                    if let Some(id) = s.renaming.take() {
                        let title = s.rename.text.clone();
                        s.rename(&id, &title);
                    }
                },
                |s: &mut State, _| s.renaming = None,
            );
        }
        match status {
            1 => row = row.status(RowStatus::Attention),
            2 => row = row.status(RowStatus::Busy),
            3 => row = row.status(RowStatus::Unread),
            _ => {}
        }
        let el_row = row.build(k).on_secondary_press(move |s: &mut State, p, _| {
            s.msg_menu = None;
            s.menu = Some((menu_id.clone(), p));
        });
        if indented {
            rune::row().w_full().pl(15.0).gap(7.0)
                .child(el().w(1.0).h(ROW).fill(if selected { k.c.icon_accent } else { k.c.border_base }))
                .child(el().grow(1.0).min_w(0.0).child(el_row))
        } else {
            el_row
        }
    };
    if renaming {
        build()
    } else {
        memo(format!("row/{}/{indented}", r.id), (r.display_title(), &subtitle, selected, status, dark, &s.cfg.accent), build)
    }
}

fn entry_row(s: &State, e: &Entry, k: &Kit, dark: bool) -> El {
    let c = &k.c;
    match e {
        Entry::ProjectChat(i) => chat_sidebar_row(s, &s.h.sessions[*i], true, k, dark),
        Entry::Project(i) => {
            let project = &s.h.projects.list[*i];
            let id = project.id.clone();
            let closed = s.collapsed_projects.contains(&id);
            SidebarRow::new(project.name.clone())
                .height(ROW)
                .icon(&FOLDER)
                .trailing(rune::icon(if closed { &rune_kit::glyphs::CHEVRON_RIGHT } else { &CHEVRON_DOWN }, 12.0).color(c.icon_accent))
                .on_select(move |s: &mut State, _| {
                    if !s.collapsed_projects.remove(&id) {
                        s.collapsed_projects.insert(id.clone());
                    }
                })
                .build(k)
        }
        Entry::ArchiveFolder { count, open } => {
            let arrow = rune::icon(&rune_kit::glyphs::CHEVRON_RIGHT, 11.0)
                .key("archive-folder-arrow")
                .color(c.text_faint)
                .rotate(if *open { std::f32::consts::FRAC_PI_2 } else { 0.0 })
                .rotate_motion(rune::Curve::tween(0.18, rune::Easing::EASE_OUT));
            let mut line = row()
                .w_full()
                .h(ROW)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .hover_fill(c.hover)
                .cursor(rune::Cursor::Pointer)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    tx.animated();
                    s.archive_open = !s.archive_open;
                    if s.archive_open && !s.h.archived_loaded {
                        s.h.refresh_archived();
                    }
                })
                .child(rune::icon(&FOLDER, 14.0).color(c.text_muted))
                .child(text("Archive").font(k.ty.ui_medium).color(c.text_muted).grow(1.0));
            if *count > 0 {
                line = line.child(text(count.to_string()).font(k.ty.small).color(c.text_faint));
            }
            line.child(arrow)
        }
        Entry::Heading(t) => {
            col().w_full().h(ROW).justify_end().pb(6.0).px(8.0).child(text(t.clone()).font(k.ty.small_medium).color(c.text_faint))
        }
        Entry::Hit(i) => {
            let hit = &s.h.search_hits[*i];
            let title = if hit.title.trim().is_empty() { channel_label(&hit.source) } else { hit.title.clone() };
            let id = hit.id.clone();
            let menu_id = hit.id.clone();
            SidebarRow::new(title)
                .height(ROW)
                .subtitle(hit.snippet.clone())
                .selected(s.h.selected.as_deref() == Some(hit.id.as_str()) && s.page == Page::Chat)
                .on_select(move |s: &mut State, _| s.open(Some(id.clone())))
                .build(k)
                .on_secondary_press(move |s: &mut State, p, _| {
                    s.msg_menu = None;
                    s.menu = Some((menu_id.clone(), p));
                })
        }
        Entry::ArchivedChat(i) => chat_sidebar_row(s, &s.h.archived_sessions[*i], true, k, dark),
        Entry::Chat(i) => chat_sidebar_row(s, &s.h.sessions[*i], false, k, dark),
    }
}

fn sidebar_toggle(k: &Kit, open: bool) -> El {
    static PANEL: rune::Icon = rune::Icon {
        name: "gyr-panel",
        view: 16.0,
        body: r#"<path d="M3 2.5h10q1.5 0 1.5 1.5v8q0 1.5-1.5 1.5H3q-1.5 0-1.5-1.5V4q0-1.5 1.5-1.5ZM6 2.5v11" stroke="currentColor" stroke-width="1.2" fill="none"/>"#,
    };
    let label = if open { "Hide sidebar" } else { "Show sidebar" };
    IconButton::new(&PANEL)
        .variant(IconButtonVariant::Ghost)
        .label(label)
        .help(label)
        .on_press(|s: &mut State, tx: &mut Tx| {
            tx.animated();
            s.sidebar.toggle();
        })
        .build(k)
        .key(if open { "collapse-sidebar" } else { "expand-sidebar" })
}

fn sidebar(s: &State, k: &Kit, dark: bool) -> El {
    let c = &k.c;
    let new_chat = SidebarRow::new("New chat")
        .icon(&rune_kit::glyphs::PLUS)
        // (No keyboard shortcut to show on a phone.)
        .detail(if cfg!(target_os = "android") { "" } else { "Ctrl+N" })
        .height(SHORT_ROW)
        .selected(s.h.selected.is_none() && s.page == Page::Chat)
        .on_select(|s: &mut State, _| s.open(None))
        .build(k)
        .key("new-chat");
    let scheduled = SidebarRow::new("Automations")
        .icon(&CLOCK)
        .height(SHORT_ROW)
        .selected(s.page == Page::Cron)
        .on_select(|s: &mut State, _| s.open_cron())
        .build(k)
        .key("scheduled");
    let projects = SidebarRow::new("Projects")
        .icon(&FOLDER)
        .height(SHORT_ROW)
        .selected(s.page == Page::Projects)
        .on_select(|s: &mut State, _| s.open_projects())
        .build(k)
        .key("projects");
    let skills = SidebarRow::new("Skills")
        .icon(&SPARK)
        .height(SHORT_ROW)
        .selected(s.page == Page::Skills)
        .on_select(|s: &mut State, _| s.open_skills())
        .build(k)
        .key("skills");
    let filter = TextInput::new(&s.filter)
        .placeholder(if s.narrow.get() { "Search chats" } else { "Search chats   Ctrl+K" })
        .width(None)
        .leading_icon(&rune_kit::glyphs::SEARCH)
        .clear_button()
        .on_edit(|s: &mut State| &mut s.filter)
        .on_change(|s: &mut State, _| {
            let q = s.filter.text.clone();
            s.h.search(&q);
        })
        .build(k)
        .key("filter");

    let (status, color) = match &s.h.conn {
        Conn::Connected => ("Connected", c.icon_accent),
        Conn::Connecting { .. } => ("Connecting", c.warning.icon),
        Conn::Failed(_) => ("Connection failed", c.danger.icon),
        Conn::Idle => ("Offline", c.text_faint),
    };
    let footer = SidebarRow::new("Settings")
        .icon(&GEAR)
        .height(46.0)
        .subtitle(status)
        .trailing(el().size(8.0, 8.0).radius(4.0).fill(color))
        .selected(s.page == Page::Settings)
        .on_select(|s: &mut State, _| s.open_settings())
        .build(k)
        .key("settings");

    let mut wordmark = k.ty.body_medium;
    wordmark.size = 19.0;
    let brand = row().w_full().h(38.0).px(8.0).gap(8.0).center_y()
        .child(rune::icon(&GYR_MARK, 24.0).color(c.icon_accent))
        .child(text("Gyr").font(wordmark).color(c.text_base).grow(1.0))
        .children((!s.narrow.get()).then(|| sidebar_toggle(k, true)))
        .key("gyr-brand");
    let list = Rc::new(entries(s));
    let mut sb = Sidebar::new()
        .label("Chats")
        .header_gap(3.0)
        .header(brand)
        .header(col().w_full().pb(6.0).child(new_chat.fill(c.layer_01).border(1.0, c.border_base).radius(9.0)))
        .header(projects)
        .header(scheduled)
        .header(skills)
        .header(col().w_full().pt(9.0).child(filter))
        .row_height(ROW);
    if let Some(t) = &s.h.toast {
        sb = sb.footer(toast(t, k));
    }
    if let Some(u) = update_card(s, k) {
        sb = sb.footer(u);
    }
    if let Some(u) = hermes_update_card(s, k) {
        sb = sb.footer(u);
    }
    sb = sb.footer(footer);
    if list.is_empty() {
        let note = match (&s.h.conn, s.h.listed_once) {
            (Conn::Connected, true) if s.h.searching => "Searching…",
            (Conn::Connected, true) if !s.filter.text.trim().is_empty() => "No matching chats",
            (Conn::Connected, true) => "No chats yet",
            _ => "",
        };
        sb = sb.child(text(note).font(k.ty.small).color(c.text_faint).px(8.0).py(8.0).key("empty"));
        return sb.build(k);
    }
    let (keys, rows) = (list.clone(), list);
    let kit = k.clone();
    sb.virtual_rows(
        keys.len(),
        move |s: &State, i| Cow::Owned(keys.get(i).map(|e| entry_key(s, e)).unwrap_or_default()),
        move |s: &State, i| rows.get(i).map(|e| entry_row(s, e, &kit, dark)).unwrap_or_else(el),
    )
    .build(k)
}

static GYR_MARK: rune::Icon = rune::Icon {
    name: "gyr-mark",
    view: 32.0,
    body: r#"<path fill="currentColor" d="M13 1 1 12l11 12 1.7-5L6.5 12 13 6ZM19 1l12 11-11 12-1.7-5 7.2-7L19 6ZM16 8l2 2-1 5 2.2 9.2L16 31l-3.2-6.8L15 15l-1-5Z"/>"#,
};

static CLOCK: rune::Icon = rune::Icon {
    name: "gyr-clock",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M8 5V8L10 9.5" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" fill="none"/>"#,
};

static FOLDER: rune::Icon = rune::Icon {
    name: "gyr-folder",
    view: 16.0,
    body: r#"<path d="M2.2 4.5C2.2 3.8 2.8 3.2 3.5 3.2H6.3L7.6 4.6H12.5C13.2 4.6 13.8 5.2 13.8 5.9V11.5C13.8 12.2 13.2 12.8 12.5 12.8H3.5C2.8 12.8 2.2 12.2 2.2 11.5Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/>"#,
};

static ARCHIVE_ICON: rune::Icon = rune::Icon {
    name: "gyr-archive",
    view: 16.0,
    body: r#"<rect x="2.2" y="3" width="11.6" height="2.8" rx="0.8" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M3.2 5.8V12.2C3.2 12.7 3.6 13.1 4.1 13.1H11.9C12.4 13.1 12.8 12.7 12.8 12.2V5.8" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/><path d="M6.4 8.8H9.6" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" fill="none"/>"#,
};

static UNARCHIVE_ICON: rune::Icon = rune::Icon {
    name: "gyr-unarchive",
    view: 16.0,
    body: r#"<rect x="2.2" y="3" width="11.6" height="2.8" rx="0.8" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M3.2 5.8V12.2C3.2 12.7 3.6 13.1 4.1 13.1H11.9C12.4 13.1 12.8 12.7 12.8 12.2V5.8" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/><path d="M8 11V7.6M6.3 9.2L8 7.5L9.7 9.2" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

static GEAR: rune::Icon = rune::Icon {
    name: "gyr-gear",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M6.9 2.5H9.1L9.5 4.1L10.8 4.8L12.4 4.3L13.5 6.2L12.3 7.3V8.7L13.5 9.8L12.4 11.7L10.8 11.2L9.5 11.9L9.1 13.5H6.9L6.5 11.9L5.2 11.2L3.6 11.7L2.5 9.8L3.7 8.7V7.3L2.5 6.2L3.6 4.3L5.2 4.8L6.5 4.1Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/>"#,
};

static CLIP: rune::Icon = rune::Icon {
    name: "gyr-clip",
    view: 16.0,
    body: r#"<path d="M10.5 5.5L6.3 9.7A1.2 1.2 0 0 0 8 11.4L12.4 7A2.6 2.6 0 0 0 8.7 3.3L4.3 7.7A4 4 0 0 0 10 13.4L13.5 9.9" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

static SPARK: rune::Icon = rune::Icon {
    name: "gyr-spark",
    view: 16.0,
    body: r#"<path d="M8 2.5L9.3 6.7L13.5 8L9.3 9.3L8 13.5L6.7 9.3L2.5 8L6.7 6.7Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/>"#,
};

fn toast(t: &hermes::Toast, k: &Kit) -> El {
    let c = &k.c;
    let mut r = row()
        .key("toast")
        .w_full()
        .gap(8.0)
        .center_y()
        .px(10.0)
        .py(6.0)
        .radius(8.0)
        .fill(if t.error { c.danger.bg } else { c.layer_02 })
        .child(text(t.text.clone()).font(k.ty.small).color(if t.error { c.danger.fg } else { c.text_muted }).wrap().shrink().grow(1.0));
    if let Some(id) = t.undo_archive.clone() {
        r = r.child(
            Button::new("Undo")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| s.set_archived(&id, false))
                .build(k)
                .key("toast-undo"),
        );
    }
    r.child(
        Button::new("×")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .help("Dismiss")
            .on_press(|s: &mut State| s.dismiss_toast())
            .build(k)
            .key("toast-dismiss"),
    )
}

/// Above the connection footer while a newer release is out: what it is, and Update.
fn update_card(s: &State, k: &Kit) -> Option<El> {
    let c = &k.c;
    let r = s.update.release()?;
    if matches!(s.update, Update::Available(_)) && s.update_hidden.as_deref() == Some(r.version.as_str()) {
        return None;
    }
    let (title, detail, error) = match &s.update {
        Update::Downloading(_, p) => (format!("Downloading {}…", r.version), format!("{p}%"), false),
        Update::Installing(_) if cfg!(target_os = "android") => ("Installing…".to_owned(), "Confirm in the installer".to_owned(), false),
        Update::Installing(_) if update::asks_password() => ("Installing…".to_owned(), "Confirm with your password".to_owned(), false),
        Update::Installing(_) => ("Installing…".to_owned(), "Gyr restarts by itself".to_owned(), false),
        Update::Failed(_, e) => ("Update failed".to_owned(), e.clone(), true),
        _ => ("Update available".to_owned(), format!("Gyr {} · you have {}", r.version, update::CURRENT), false),
    };
    let mut head = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(el().size(8.0, 8.0).radius(4.0).fill(if error { c.danger.icon } else { c.info.icon }))
        .child(text(title).font(k.ty.small_medium).color(c.text_base).shrink().grow(1.0));
    if !s.update.busy() {
        let version = r.version.clone();
        head = head.child(
            Button::new("×")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help("Not now")
                .on_press(move |s: &mut State| {
                    s.update_hidden = Some(version.clone());
                    if matches!(s.update, Update::Failed(..)) {
                        s.update = Update::Available(s.update.release().cloned().unwrap());
                    }
                })
                .build(k),
        );
    }
    let mut card = col()
        .key("update")
        .w_full()
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(if error { c.danger.bg } else { c.layer_02 })
        .child(head)
        .child(text(detail).font(k.ty.small).color(if error { c.danger.fg } else { c.text_muted }).wrap().w_full());
    if let Update::Downloading(_, p) = s.update {
        let p = f32::from(p.max(1));
        card = card.child(
            row().w_full().h(3.0).radius(2.0).fill(c.border_base).child(el().h(3.0).radius(2.0).grow(p).fill(c.info.icon)).child(el().h(3.0).grow(100.0 - p)),
        );
    }
    if !s.update.busy() {
        let label = match (&s.update, &r.asset) {
            (_, None) => "Download",
            (Update::Failed(..), _) => "Try again",
            _ => "Update",
        };
        let page = r.page.clone();
        card = card.child(
            row()
                .gap(6.0)
                .child(Button::new(label).variant(ButtonVariant::Submit).control_size(ControlSize::Small).on_press(|s: &mut State, tx: &mut Tx| s.start_update(tx)).build(k))
                .child(
                    Button::new("What's new")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |_: &mut State, tx: &mut Tx| {
                            let _ = tx.open_url(&page);
                        })
                        .build(k),
                ),
        );
    }
    Some(card)
}

/// Above the connection footer while the connected Gyr server has a newer release out.
fn hermes_update_card(s: &State, k: &Kit) -> Option<El> {
    let c = &k.c;
    let r = s.h.hermes_update.release()?;
    if matches!(s.h.hermes_update, HermesUpdate::Available(_)) && s.hermes_update_hidden.as_deref() == Some(r.key.as_str()) {
        return None;
    }
    let (title, detail, error) = match &s.h.hermes_update {
        HermesUpdate::Updating { detail, .. } => ("Updating Gyr…".to_owned(), detail.clone(), false),
        HermesUpdate::Failed(_, e) => ("Gyr update failed".to_owned(), e.clone(), true),
        HermesUpdate::Available(r) => {
            let detail = match r.message.as_deref().filter(|m| !m.trim().is_empty()) {
                Some(m) => format!("{}\n{}", r.detail(), m),
                None => r.detail(),
            };
            ("Gyr update".to_owned(), detail, false)
        }
        HermesUpdate::None => return None,
    };
    let mut head = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(el().size(8.0, 8.0).radius(4.0).fill(if error { c.danger.icon } else { c.info.icon }).key("hermes-update-dot"))
        .child(text(title).font(k.ty.small_medium).color(c.text_base).shrink().grow(1.0).key("hermes-update-title"));
    if !s.h.hermes_update.busy() {
        let key = r.key.clone();
        head = head.child(
            Button::new("×")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .help("Not now")
                .on_press(move |s: &mut State| {
                    s.hermes_update_hidden = Some(key.clone());
                    if matches!(s.h.hermes_update, HermesUpdate::Failed(..)) {
                        s.h.hermes_update = HermesUpdate::Available(s.h.hermes_update.release().cloned().unwrap());
                    }
                })
                .build(k)
                .key("hermes-update-dismiss"),
        );
    }
    let mut card = col()
        .key("hermes-update")
        .w_full()
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(if error { c.danger.bg } else { c.layer_02 })
        .child(head.key("hermes-update-head"))
        .child(text(detail).font(k.ty.small).color(if error { c.danger.fg } else { c.text_muted }).wrap().w_full().key("hermes-update-detail"));
    if !s.h.hermes_update.busy() {
        let page = r.page();
        let mut actions = row().gap(6.0);
        if r.can_apply {
            let label = if matches!(s.h.hermes_update, HermesUpdate::Failed(..)) { "Try again" } else { "Update" };
            actions = actions.child(
                Button::new(label)
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut State| s.h.start_hermes_update())
                    .build(k),
            );
        } else if !r.command.is_empty() {
            let cmd = r.command.clone();
            actions = actions.child(
                Button::new("Copy command")
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.copy(cmd.clone());
                        s.show_toast("Copied update command", false);
                    })
                    .build(k),
            );
        }
        actions = actions.child(
            Button::new("What's new")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |_: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&page);
                })
                .build(k),
        );
        card = card.child(actions.key("hermes-update-actions"));
    }
    Some(card)
}

fn host_of(url: &str) -> String {
    url.split("://").nth(1).unwrap_or(url).trim_end_matches('/').to_owned()
}

// ------------------------------------------------------------------------------------ chat

/// A link pressed in a reply: the system opens it (the browser, the mail app). Only `http:`,
/// `https:` and `mailto:` go out; anything else is refused and nothing opens.
fn open_link(_: &mut State, url: &str, tx: &mut Tx) {
    if let Err(e) = tx.open_url(url.trim()) {
        eprintln!("gyr: not opening {url}: {e:?}");
    }
}

/// Builds an assistant reply's `Markdown` view, turning inline `MEDIA:<path>` references into
/// clickable file chips (file icon + filename) that download directly to Downloads.
fn assistant_markdown(
    t: &str,
    streaming: bool,
    downloads: &HashMap<String, FileDownload>,
    dl_rev: u64,
    k: &Kit,
    dark: bool,
    select: bool,
) -> El {
    let mut md = Markdown::new(t.to_owned())
        .streaming(streaming)
        .selectable(select && !streaming)
        .on_link_tx(open_link)
        .wrap_anywhere(true)
        .scroll_wide(true)
        .wrap_code(true)
        .windowed(true);

    if t.contains("MEDIA:") {
        let small = k.ty.small;
        let fill = k.c.layer_02;
        let hover = k.c.hover;
        let border = k.c.border_base;
        let fg = k.c.text_base;
        let muted = k.c.text_muted;
        let accent = k.c.info.icon;
        let states: Rc<HashMap<String, FileDownload>> = Rc::new(downloads.clone());
        md = md.on_inline_text_key((dark, dl_rev)).on_inline_text(move |ctx, content| {
            let mut out = InlineDecorations::new();
            for run in ctx.plain_runs() {
                let slice = &content[run.clone()];
                if !slice.contains("MEDIA:") {
                    continue;
                }
                for m in files::find_media_tokens(slice, ctx.streaming()) {
                    let range = run.start + m.range.start..run.start + m.range.end;
                    let dl = states.get(&m.path);
                    let label = match dl {
                        Some(FileDownload::Active(pct)) if *pct > 0 => format!("{} ({pct}%)", m.name),
                        Some(FileDownload::Active(_)) => format!("{}…", m.name),
                        _ => m.name.clone(),
                    };
                    let icon = files::file_icon(&m.name);
                    let icon_color = match dl {
                        Some(FileDownload::Active(_)) => accent,
                        _ => muted,
                    };
                    let saved = matches!(dl, Some(FileDownload::Saved(_)));
                    let text_w = rune::text::measure(&label, &[], small, None).0;
                    let text_w = if text_w.is_finite() { text_w.max(0.0) } else { 0.0 };
                    // 6px left pad + 13px icon + 5px gap + label + optional 12px check + 5px gap + 7px right pad + 2px slack
                    let extra = if saved { 17.0 } else { 0.0 };
                    let width = (6.0 + 13.0 + 5.0 + text_w + extra + 7.0 + 2.0).clamp(48.0, 260.0);
                    let height = 22.0;
                    let path_click = m.path.clone();
                    let help = match dl {
                        Some(FileDownload::Active(pct)) if *pct > 0 => format!("Downloading ({pct}%)…\n{}", m.path),
                        Some(FileDownload::Active(_)) => format!("Downloading…\n{}", m.path),
                        Some(FileDownload::Saved(name)) => format!("Saved to Downloads as {name} (click to download again)\n{}", m.path),
                        None => format!("Download to Downloads\n{}", m.path),
                    };
                    let mut chip = row()
                        .key(format!("media/{}/{}", range.start, m.name))
                        .size(width, height)
                        .center_y()
                        .gap(5.0)
                        .px(6.0)
                        .radius(6.0)
                        .fill(fill)
                        .hover_fill(hover)
                        .border(1.0, border)
                        .cursor(rune::Cursor::Pointer)
                        .role("button")
                        .focusable(true)
                        .label(format!("Download {}", m.name))
                        .help(help)
                        .on_press(move |s: &mut State| s.download_file(path_click.clone()))
                        .child(rune::icon(icon, 13.0).color(icon_color))
                        .child(text(label).font(small).color(fg).truncate().shrink());
                    if saved {
                        chip = chip.child(rune::icon(&rune_kit::glyphs::CHECK_SMALL, 12.0).color(accent));
                    }
                    let slot = InlineBox::new(width, height).align(InlineAlign::TextCenter);
                    out.push_inline_box(InlineBoxItem::replace(range, slot, chip).a11y_exclude_replaced(true));
                }
            }
            out
        });
    }

    md.build(k)
}

/// Separates trailing or standalone `@file:/path/to/name` lines from user message text so they
/// render as attachment chips instead of raw file paths.
fn split_user_file_refs(raw: &str) -> (String, Vec<String>) {
    let mut text_lines = Vec::new();
    let mut files = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(path) = trimmed.strip_prefix("@file:") {
            let path = path.trim();
            if !path.is_empty() {
                let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
                let display = match base.split_once('-') {
                    Some((prefix, rest))
                        if prefix.len() == 16 && prefix.bytes().all(|b| b.is_ascii_hexdigit()) && !rest.is_empty() =>
                    {
                        rest
                    }
                    _ => base,
                };
                files.push(display.to_owned());
                continue;
            }
        }
        text_lines.push(line);
    }
    (text_lines.join("\n").trim().to_owned(), files)
}

/// `select`: whether its text can be selected. Not on a phone, where a long press on selectable
/// text starts Android's own text selection instead of opening the message's menu (whose Copy
/// stands in for it).
fn item_view(
    chat_key: &str,
    i: usize,
    item: &Item,
    downloads: &HashMap<String, FileDownload>,
    downloads_rev: u64,
    k: &Kit,
    dark: bool,
    select: bool,
) -> El {
    let c = &k.c;
    match item {
        // (The bubble alone: `message` lays it out at the right, with its actions.)
        Item::User { text: t, files, steer, .. } => memo(format!("u/{chat_key}/{i}"), (t.len(), files.len(), *steer, dark, select), || {
            let (body, inline_files) = split_user_file_refs(t);
            let mut bubble = col().max_w(560.0).shrink().gap(8.0).px(14.0).py(10.0).radius(14.0).fill(c.layer_02);
            if *steer {
                bubble = bubble.child(text("Steered into the run").font(k.ty.small).color(c.info.fg));
            }
            if !files.is_empty() || !inline_files.is_empty() {
                let mut r = row().gap(6.0).flex_wrap();
                for f in files.iter().chain(inline_files.iter()) {
                    let image = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp"].iter().any(|e| f.to_lowercase().ends_with(e));
                    r = r.child(file_chip(f, image, None, k));
                }
                bubble = bubble.child(r);
            }
            if !body.is_empty() {
                bubble = bubble.child(text(body).font(k.ty.body).color(c.text_base).wrap().wrap_anywhere().selectable(select));
            }
            bubble
        }),
        // Tables keep their columns and scroll sideways when wider than the pane (a phone's
        // above all); code still wraps. Windowed: a long reply (over 32 blocks, or a table over
        // 32 rows) builds and lays out only what is near the transcript's view, copy still
        // taking the whole of it, and a streaming one appends its new blocks without re-measuring.
        Item::Assistant { text: t, streaming: false } => {
            let dl_rev = if t.contains("MEDIA:") { downloads_rev } else { 0 };
            memo(format!("a/{chat_key}/{i}"), (t.len(), dark, select, dl_rev), || {
                col().w_full().child(assistant_markdown(t, false, downloads, dl_rev, k, dark, select))
            })
        }
        Item::Assistant { text: t, streaming: true } => {
            let dl_rev = if t.contains("MEDIA:") { downloads_rev } else { 0 };
            col().w_full().child(assistant_markdown(t, true, downloads, dl_rev, k, dark, select))
        }
        Item::Tool { name, context, summary, done, .. } => {
            let mark = if *done { el().size(6.0, 6.0).radius(3.0).fill(c.text_faint) } else { rune_kit::Spinner::new().build(k) };
            let mut line = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(row().size(14.0, 14.0).center().child(mark));
            if !name.trim().is_empty() {
                line = line.child(text(name.clone()).font(k.ty.mono).color(c.text_muted).truncate());
            }
            let detail = if !context.is_empty() { context } else { summary };
            if !detail.is_empty() {
                // The detail gives way first, so the name stays readable.
                line = line.child(text(detail.clone()).font(k.ty.small).color(c.text_faint).truncate().shrink_by(1000.0));
            }
            line
        }
        // A slash command: on the user's side, as a tool line rather than a bubble, with what
        // it printed under it.
        Item::Command { text: cmd, output, error, done, .. } => {
            let mark = if *done { el().size(6.0, 6.0).radius(3.0).fill(if *error { c.danger.fg } else { c.text_faint }) } else { rune_kit::Spinner::new().build(k) };
            let mut block = col().w_full().items_end().gap(6.0).child(
                row()
                    .max_w(560.0)
                    .gap(8.0)
                    .center_y()
                    .child(row().size(14.0, 14.0).center().child(mark))
                    .child(text(cmd.clone()).font(k.ty.mono).color(c.text_muted).truncate().selectable(select)),
            );
            if !output.trim().is_empty() {
                let (fill, border, fg) = if *error { (c.danger.bg, c.danger.border, c.danger.fg) } else { (c.layer_01, c.border_base, c.text_muted) };
                block = block.child(
                    col()
                        .max_w(560.0)
                        .shrink()
                        .px(12.0)
                        .py(8.0)
                        .radius(10.0)
                        .fill(fill)
                        .border(1.0, border)
                        .child(text(output.trim_end().to_owned()).font(k.ty.mono).color(fg).wrap().wrap_anywhere().selectable(select)),
                );
            }
            block
        }
        Item::Notice(t) => row().w_full().center().child(text(t.clone()).font(k.ty.small).color(c.text_faint).wrap().wrap_anywhere()),
        Item::Error(t) => col()
            .w_full()
            .px(12.0)
            .py(8.0)
            .radius(8.0)
            .fill(c.danger.bg)
            .border(1.0, c.danger.border)
            .child(text(t.clone()).font(k.ty.ui).color(c.danger.fg).wrap().wrap_anywhere().selectable(true)),
        Item::Approval(a) => {
            let mut card = card(k).child(text("Approval needed").font(k.ty.ui_medium).color(c.text_base));
            if !a.description.is_empty() {
                card = card.child(text(a.description.clone()).font(k.ty.ui).color(c.text_muted).wrap().wrap_anywhere());
            }
            if !a.command.is_empty() {
                card = card.child(
                    col().w_full().px(10.0).py(8.0).radius(6.0).fill(c.layer_02).child(
                        text(a.command.clone()).font(k.ty.mono).color(c.text_base).wrap().wrap_anywhere().selectable(true),
                    ),
                );
            }
            match &a.outcome {
                Some(o) => card.child(text(format!("Answered: {}", choice_label(o))).font(k.ty.small).color(c.text_faint)),
                None => {
                    let key = chat_key.to_owned();
                    let buttons = a.choices.iter().fold(row().gap(8.0).flex_wrap(), |r, choice| {
                        let (key, choice2) = (key.clone(), choice.clone());
                        r.child(
                            Button::new(choice_label(choice))
                                .variant(if choice == "deny" { ButtonVariant::Outline } else if choice == "once" { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                                .on_press(move |s: &mut State| s.h.answer_approval(&key, i, &choice2))
                                .build(k),
                        )
                    });
                    card.child(buttons)
                }
            }
        }
        Item::Clarify(q) => {
            let mut card = card(k).child(text("Gyr has a question").font(k.ty.ui_medium).color(c.text_base));
            for (qi, question) in q.questions.iter().enumerate() {
                card = card.child(text(question.text.clone()).font(k.ty.ui).color(c.text_base).wrap().wrap_anywhere());
                if q.outcome.is_some() {
                    if !question.answer.text.is_empty() {
                        card = card.child(text(question.answer.text.clone()).font(k.ty.ui).color(c.text_muted).wrap().wrap_anywhere());
                    }
                    continue;
                }
                // The choices one per line, the whole width, their text wrapping: they can be
                // whole sentences, which a row of buttons pushes off a phone's screen.
                if !question.choices.is_empty() {
                    let key = chat_key.to_owned();
                    card = card.child(question.choices.iter().fold(col().w_full().gap(6.0), |list, choice| {
                        let (key, choice2) = (key.clone(), choice.clone());
                        list.child(choice_row(choice, question.answer.text == *choice, k).on_press(move |s: &mut State| {
                            if let Some(qn) = clarify_question(s, &key, i, qi) {
                                *qn = TextEdit::new(choice2.clone());
                            }
                        }))
                    }));
                }
                let key = chat_key.to_owned();
                card = card.child(
                    TextArea::new(&question.answer)
                        .placeholder(if question.choices.is_empty() { "Your answer" } else { "Or your own answer" })
                        .auto_grow(1, 6)
                        .wrap_anywhere()
                        .width(None)
                        .on_edit(move |s: &mut State| {
                            // The item can't disappear while its field is on screen.
                            clarify_question(s, &key, i, qi).expect("clarify field")
                        })
                        .build(k)
                        .key(format!("clarify/{chat_key}/{i}/{qi}")),
                );
            }
            match &q.outcome {
                Some(o) => card.child(text(o.clone()).font(k.ty.small).color(c.text_faint)),
                None => {
                    let (k1, k2) = (chat_key.to_owned(), chat_key.to_owned());
                    card.child(
                        row()
                            .gap(8.0)
                            .flex_wrap()
                            .child(Button::new("Send answers").variant(ButtonVariant::Contrast).on_press(move |s: &mut State| s.h.answer_clarify(&k1, i, false)).build(k))
                            .child(Button::new("Skip").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| s.h.answer_clarify(&k2, i, true)).build(k)),
                    )
                }
            }
        }
    }
    .key(format!("item/{chat_key}/{i}"))
}

/// Where a chat's messages can be acted on: the replies that end an exchange (the last reply
/// before the next message of the user's), and the last of them.
struct Ends {
    ends: HashSet<usize>,
    last: Option<usize>,
}

fn exchange_ends(chat: &Chat) -> Ends {
    let mut ends = HashSet::new();
    let mut pending = None;
    for (i, item) in chat.items.iter().enumerate() {
        match item {
            i if i.is_turn() => ends.extend(pending.take()),
            Item::Assistant { streaming: false, .. } => pending = Some(i),
            _ => {}
        }
    }
    // The running exchange's reply isn't finished yet.
    let last = if chat.running { None } else { pending };
    ends.extend(last);
    Ends { ends, last }
}

/// One message with what can be done to it: user messages (edit, rewind) show their actions to
/// the left of the bubble, replies that end an exchange (copy, fork, rewind) below them. On a
/// desktop they show under the pointer (the last reply's always); on a phone, the last reply's
/// only, and a long press opens the same actions as a menu (as a right-click does).
fn message(s: &State, key: &str, chat: &Chat, i: usize, ends: &Ends, k: &Kit, dark: bool, touch: bool) -> El {
    let item = &chat.items[i];
    let hovered = !touch && s.hover_msg.as_ref().is_some_and(|(c, j)| c == key && *j == i);
    let rewrite = s.h.can_rewrite(key);
    let is_cron_chat = s.h.row(key).is_some_and(is_cron);
    let is_first_user = chat.items[..i].iter().all(|it| !matches!(it, Item::User { .. }));
    let wrapper = match item {
        Item::User { .. } if s.editing.as_ref().is_some_and(|(c, j)| c == key && *j == i) => return edit_card(s, k).key(format!("msg/{key}/{i}")),
        Item::User { text: t, files, .. } if files.is_empty() && system_message_summary(t, is_cron_chat, is_first_user).is_some() => {
            let label = system_message_summary(t, is_cron_chat, is_first_user).unwrap();
            system_message_view(s, key, i, label, t, k, !touch)
        }
        Item::User { .. } => {
            let mut line = row().w_full().justify_end().gap(6.0);
            if hovered && rewrite {
                let (k1, k2) = (key.to_owned(), key.to_owned());
                line = line.child(
                    row()
                        .gap(2.0)
                        .pt(6.0)
                        .child(action(&PENCIL, "Edit", "Edit this message").on_press(move |s: &mut State| s.start_edit(&k1, i)).build(k))
                        .child(action(&REWIND, "Rewind", "Rewind to before this message").on_press(move |s: &mut State| s.rewind_to(&k2, i)).build(k)),
                );
            }
            line.child(item_view(key, i, item, &s.downloads, s.downloads_rev, k, dark, !touch))
        }
        Item::Notice(t) if notice_collapse_summary(t).is_some() => {
            let label = notice_collapse_summary(t).unwrap();
            system_message_view(s, key, i, label, t, k, !touch)
        }
        Item::Assistant { streaming: false, text: t } if ends.ends.contains(&i) => {
            let show = hovered || ends.last == Some(i);
            let mut bar = row().h(26.0).gap(2.0).center_y();
            if show {
                let t = t.clone();
                bar = bar.child(action(&rune_kit::glyphs::COPY, "Copy", "Copy this reply").on_press(move |_: &mut State, tx: &mut Tx| tx.copy(t.clone())).build(k));
                if s.h.can_fork(key) {
                    let k1 = key.to_owned();
                    bar = bar.child(action(&FORK, "Fork", "Fork: a new chat with everything up to here").on_press(move |s: &mut State| s.fork_at(&k1, i)).build(k));
                }
                if rewrite && chat.turns_through(i) < chat.turns() {
                    let k2 = key.to_owned();
                    bar = bar.child(action(&REWIND, "Rewind", "Rewind to here: remove everything after this reply").on_press(move |s: &mut State| s.rewind_to(&k2, i)).build(k));
                }
            }
            // On a phone only the last reply keeps the room (the others' actions are a long press away).
            let room = !touch || ends.last == Some(i);
            let reply = col().w_full().gap(2.0).child(item_view(key, i, item, &s.downloads, s.downloads_rev, k, dark, !touch));
            if room { reply.child(bar) } else { reply }
        }
        Item::Assistant { streaming: false, .. } => col().w_full().child(item_view(key, i, item, &s.downloads, s.downloads_rev, k, dark, !touch)),
        _ => return item_view(key, i, item, &s.downloads, s.downloads_rev, k, dark, !touch),
    };
    let wrapper = if matches!(item, Item::Assistant { .. })
        && (i == 0 || matches!(chat.items[i - 1], Item::User { .. })) {
        col().w_full().gap(8.0)
            .child(row().center_y().gap(7.0)
                .child(rune::icon(&GYR_MARK, 20.0).color(k.c.icon_accent))
                .child(text("Gyr").font(k.ty.ui_medium).color(k.c.text_base)))
            .child(wrapper)
    } else {
        wrapper
    };
    let (k1, k2) = (key.to_owned(), key.to_owned());
    let mut wrapper = wrapper.key(format!("msg/{key}/{i}")).on_secondary_press(move |s: &mut State, p, _| {
        s.menu = None;
        s.msg_menu = Some((k1.clone(), i, p));
    });
    if !touch {
        wrapper = wrapper.on_hover_change(move |s: &mut State, inside, _| {
            if inside {
                s.hover_msg = Some((k2.clone(), i));
            } else if s.hover_msg.as_ref().is_some_and(|(c, j)| *c == k2 && *j == i) {
                s.hover_msg = None;
            }
        });
    }
    wrapper
}

fn action(icon: &'static rune::Icon, label: &str, help: &str) -> IconButton {
    IconButton::new(icon).variant(IconButtonVariant::Ghost).control_size(ControlSize::Small).label(label).help(help)
}

/// A user message being edited: in place of its bubble, a box with Cancel and Send.
fn edit_card(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let key = s.h.selected.clone().unwrap_or_default();
    let ready = !s.edit.text.trim().is_empty() && s.h.can_rewrite(&key);
    let area = TextArea::new(&s.edit)
        .placeholder("Message")
        .plain()
        .auto_grow(1, 12)
        .wrap_anywhere()
        .width(None)
        .on_edit(|s: &mut State| &mut s.edit)
        .on_submit(|s: &mut State, _| s.save_edit())
        .on_key(|s: &mut State, ev, _| {
            if ev.key == rune::Key::Escape && ev.mods == rune::Mods::default() {
                s.editing = None;
                return true;
            }
            false
        })
        .build(k)
        .key("edit-area");
    let send = Button::new("Send").variant(ButtonVariant::Contrast).control_size(ControlSize::Small);
    let send = if ready { send.on_press(|s: &mut State| s.save_edit()) } else { send };
    let card = col()
        .w_full()
        .max_w(560.0)
        .gap(8.0)
        .px(12.0)
        .py(10.0)
        .radius(14.0)
        .fill(c.layer_01)
        .border(1.0, c.text_faint)
        .child(area)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .justify_end()
                .child(Button::new("Cancel").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.editing = None).build(k))
                .child(send.build(k)),
        );
    col().w_full().items_end().child(card)
}

fn clarify_question<'a>(s: &'a mut State, chat: &str, item: usize, q: usize) -> Option<&'a mut TextEdit> {
    match s.h.chats.get_mut(chat)?.items.get_mut(item)? {
        Item::Clarify(c) => c.questions.get_mut(q).map(|q| &mut q.answer),
        _ => None,
    }
}

/// One of a question's choices: a radio mark and its text, wrapping, across the card.
fn choice_row(choice: &str, picked: bool, k: &Kit) -> El {
    let c = &k.c;
    let mark = el().size(14.0, 14.0).radius(7.0).border(1.0, if picked { c.text_base } else { c.text_faint });
    let mark = if picked { mark.center().child(el().size(6.0, 6.0).radius(3.0).fill(c.text_base)) } else { mark };
    row()
        .w_full()
        .gap(10.0)
        .items_start()
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(if picked { c.layer_02 } else { c.layer_01 })
        .border(1.0, if picked { c.text_faint } else { c.border_base })
        .hover_fill(c.layer_02)
        .cursor(rune::Cursor::Pointer)
        .child(row().h(20.0).center_y().child(mark))
        .child(col().grow(1.0).min_w(0.0).child(text(choice.to_owned()).font(k.ty.ui).color(c.text_base).wrap().wrap_anywhere()))
}

/// Smooth reveal curve for expanding and collapsing technical details cards.
fn details_card_transition() -> rune::Transition {
    rune::Transition::reveal(rune::Edge::Bottom)
        .combined(rune::Transition::offset(0.0, -6.0))
        .combined(rune::Transition::opacity())
}

/// Inline clickable status label + smoothly rotating disclosure chevron (no separate button box).
fn disclosure_label(
    toggle_id: String,
    label: String,
    open: bool,
    expandable: bool,
    k: &Kit,
) -> El {
    let c = &k.c;
    let mut r = row()
        .min_w(0.0)
        .shrink()
        .gap(5.0)
        .center_y()
        .px(4.0)
        .py(2.0)
        .radius(6.0)
        .child(text(label.clone()).font(k.ty.small_medium).color(c.text_muted).truncate().shrink());
    if expandable {
        let arrow = rune::icon(&rune_kit::glyphs::CHEVRON_RIGHT, 11.0)
            .key(format!("{toggle_id}/arrow"))
            .color(c.text_faint)
            .rotate(if open { std::f32::consts::FRAC_PI_2 } else { 0.0 })
            .rotate_motion(rune::Curve::tween(0.18, rune::Easing::EASE_OUT));
        r = r
            .key(format!("{toggle_id}/toggle"))
            .role("button")
            .label(label)
            .hover_fill(c.hover)
            .cursor(rune::Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.animated();
                if !s.open_tools.remove(&toggle_id) {
                    s.open_tools.insert(toggle_id.clone());
                }
            })
            .child(arrow);
    }
    r
}

/// Extracts an integer exit code from phrases like `"exit code 0"` or `"exit status 1"`.
fn extract_exit_code(low: &str) -> Option<i32> {
    for needle in ["exit code ", "exit status ", "exit_code=", "exit_code: "] {
        if let Some(pos) = low.find(needle) {
            let rest = low[pos + needle.len()..].trim_start();
            let mut end = 0;
            for (idx, ch) in rest.char_indices() {
                if ch.is_ascii_digit() || (idx == 0 && ch == '-') {
                    end = idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            if end > 0 {
                if let Ok(code) = rest[..end].parse::<i32>() {
                    return Some(code);
                }
            }
        }
    }
    None
}

fn background_process_label(low: &str) -> String {
    let head = low.lines().next().unwrap_or(low);
    if head.contains("heartbeat") {
        return "Background process · heartbeat".into();
    }
    if head.contains("matched watch pattern") || head.contains("watch pattern") {
        return "Background process · watch match".into();
    }
    if head.contains("marked lost") {
        return "Background process · lost".into();
    }
    if head.contains("results arrived") {
        return "Background process notice".into();
    }
    for scope in [head, low] {
        if scope.contains("completed normally") || extract_exit_code(scope) == Some(0) {
            return "Background process · completed".into();
        }
        if scope.contains("timed out") || scope.contains("timeout") {
            return "Background process · timed out".into();
        }
        if scope.contains("killed") || scope.contains("terminated") || scope.contains("stopped") {
            return "Background process · stopped".into();
        }
        if let Some(code) = extract_exit_code(scope) {
            return format!("Background process · exit code {code}");
        }
        if scope.contains("failed") || scope.contains("error") {
            return "Background process · failed".into();
        }
        if scope.contains("completed") || scope.contains("finished") {
            return "Background process · completed".into();
        }
    }
    "Background process notice".into()
}

fn async_delegation_label(low: &str) -> String {
    let head = low.lines().next().unwrap_or(low);
    if head.contains("task failed") {
        return "Subagent notice · failed".into();
    }
    if head.contains("batch complete") {
        if low.contains("--- error ---") {
            return "Subagent notice · failed".into();
        }
        return "Subagent notice · batch complete".into();
    }
    if let Some(status_line) = low.lines().map(str::trim).find(|l| l.starts_with("status:")) {
        let status = status_line["status:".len()..].trim().split_whitespace().next().unwrap_or("");
        match status {
            "completed" | "success" => return "Subagent notice · completed".into(),
            "failed" | "error" | "rejected" => return "Subagent notice · failed".into(),
            "timeout" | "stalled" => return "Subagent notice · timed out".into(),
            "interrupted" | "cancelled" => return "Subagent notice · stopped".into(),
            _ => {}
        }
    }
    "Subagent notice".into()
}

/// Returns a concise summary label when a `role: "user"` message is actually an injected system
/// notice (such as a Hermes background-process notification, async delegation notice, or
/// scheduled cron job prompt) that should render collapsed by default with an expand toggle.
pub(crate) fn system_message_summary(text: &str, is_cron_chat: bool, is_first_user: bool) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars = trimmed.chars().count();
    let lines = trimmed.lines().count();
    let multi_or_long = chars >= 120 || lines >= 2;
    let low = trimmed.to_ascii_lowercase();

    if low.starts_with("[async delegation") {
        return Some(async_delegation_label(&low));
    }

    if low.starts_with("[important:") {
        if low.contains("background process") {
            return Some(background_process_label(&low));
        }
        if low.contains("scheduled cron job") || low.contains("scheduled job") || low.contains("cron job") {
            return Some("Scheduled job prompt".into());
        }
        if low.contains("background task") {
            return Some("Background task notice".into());
        }
        if low.contains("subagent") || low.contains("delegation") {
            return Some("Subagent notice".into());
        }
        if low.contains("watch pattern") || low.contains("watch overflow") || low.contains("watch disabled") {
            return Some("Background process · watch notice".into());
        }
        if multi_or_long || is_cron_chat {
            return Some("System notice".into());
        }
        return None;
    }

    if low.starts_with("[background process") {
        return Some(background_process_label(&low));
    }
    if low.starts_with("[background task") {
        return Some("Background task notice".into());
    }
    if low.starts_with("[scheduled cron")
        || low.starts_with("[scheduled job")
        || low.starts_with("[scheduled task")
        || low.starts_with("[cron job")
        || low.starts_with("[cron:")
        || low.starts_with("[cron]")
        || low.starts_with("[current run time:")
    {
        return Some("Scheduled job prompt".into());
    }
    if low.starts_with("cronjob response:") && (chars >= 80 || lines >= 2 || is_cron_chat) {
        return Some("Scheduled job notice".into());
    }
    if low.starts_with("[subagent") || low.starts_with("[delegation") {
        return Some("Subagent notice".into());
    }
    if low.starts_with("[system:")
        || low.starts_with("[system]")
        || low.starts_with("[system message")
        || low.starts_with("[system notice")
        || low.starts_with("[system notification")
        || low.starts_with("[system note:")
        || low.starts_with("[system note]")
        || low.starts_with("[runtime note:")
        || low.starts_with("[runtime note]")
    {
        if low.contains("background process") {
            return Some(background_process_label(&low));
        }
        if low.contains("scheduled") || low.contains("cron job") {
            return Some("Scheduled job prompt".into());
        }
        return Some("System message".into());
    }
    if low.starts_with("[context compaction")
        || low.starts_with("[context summary]")
        || low.starts_with("[prior context")
        || low.starts_with("[planning state preserved")
        || low.starts_with("[your active task list")
        || low.starts_with("[worktree isolation]")
    {
        return Some("System message".into());
    }
    if (low.starts_with("[notification:")
        || low.starts_with("[notification]")
        || low.starts_with("[notice:")
        || low.starts_with("[notice]"))
        && (chars >= 80 || lines >= 2 || is_cron_chat)
    {
        return Some("System notice".into());
    }

    if low.starts_with("<background-process") || low.starts_with("<background_process") {
        return Some(background_process_label(&low));
    }
    if low.starts_with("<background-task")
        || low.starts_with("<background_task")
        || low.starts_with("<task-notification")
        || low.starts_with("<task_notification")
    {
        return Some("Background task notice".into());
    }
    if low.starts_with("<cron-job")
        || low.starts_with("<cron_job")
        || low.starts_with("<scheduled-job")
        || low.starts_with("<scheduled_job")
    {
        return Some("Scheduled job prompt".into());
    }
    if low.starts_with("<system-reminder")
        || low.starts_with("<system_reminder")
        || low.starts_with("<system-message")
        || low.starts_with("<system_message")
        || low.starts_with("<system-notification")
        || low.starts_with("<system_notification")
        || low.starts_with("<system>")
    {
        return Some("System message".into());
    }

    if is_cron_chat && is_first_user && (chars >= 80 || lines >= 2) {
        return Some("Scheduled job prompt".into());
    }

    None
}

/// Returns a summary label when an `Item::Notice` is long enough to collapse by default.
pub(crate) fn notice_collapse_summary(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() < 120 && trimmed.lines().count() < 3 {
        return None;
    }
    if let Some(label) = system_message_summary(trimmed, false, false) {
        return Some(label);
    }
    let first = trimmed.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("System notice");
    if first.chars().count() > 52 {
        Some(format!("{}…", first.chars().take(51).collect::<String>().trim_end()))
    } else {
        Some(first.to_owned())
    }
}

/// A collapsed-by-default system message (background-process notification, scheduled job prompt,
/// or long system notice) with an inline chevron that reveals the full text in a rounded card.
fn system_message_view(
    s: &State,
    key: &str,
    i: usize,
    label: String,
    body_text: &str,
    k: &Kit,
    select: bool,
) -> El {
    let c = &k.c;
    let id = format!("sys/{key}/{i}");
    let open = s.open_tools.contains(&id);
    let mark = row()
        .size(14.0, 14.0)
        .center()
        .child(el().size(6.0, 6.0).radius(3.0).fill(c.text_faint));
    let header = row()
        .key(format!("{id}/head"))
        .w_full()
        .gap(6.0)
        .center_y()
        .child(mark)
        .child(disclosure_label(id.clone(), label, open, true, k));
    let mut block = col()
        .key(format!("item/{key}/{i}"))
        .w_full()
        .gap(6.0)
        .child(header);
    if open {
        let content = text(body_text.trim().to_owned())
            .font(k.ty.small)
            .color(c.text_muted)
            .wrap()
            .wrap_anywhere()
            .selectable(select);
        let card = col()
            .key(format!("{id}/card"))
            .w_full()
            .px(12.0)
            .py(10.0)
            .radius(10.0)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .transition(details_card_transition())
            .transition_motion(
                rune::Curve::tween(0.22, rune::Easing::EASE_OUT),
                rune::Curve::tween(0.16, rune::Easing::EASE_IN),
            )
            .child(content);
        block = block.child(card);
    }
    block
}

/// Wraps `details` in the rounded card that smoothly unfurls downward on open and tucks back up on close.
fn details_card(id: &str, details: El, k: &Kit) -> El {
    let c = &k.c;
    col()
        .key(format!("{id}/card"))
        .w_full()
        .gap(8.0)
        .pt(14.0)
        .px(12.0)
        .pb(10.0)
        .radius(10.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .transition(details_card_transition())
        .transition_motion(
            rune::Curve::tween(0.22, rune::Easing::EASE_OUT),
            rune::Curve::tween(0.16, rune::Easing::EASE_IN),
        )
        .child(details)
}

/// True when a finished tool item carries neither a name nor any detail text to display.
fn is_blank_tool(item: &Item) -> bool {
    matches!(
        item,
        Item::Tool { name, context, summary, done: true, .. }
            if name.trim().is_empty() && context.trim().is_empty() && summary.trim().is_empty()
    )
}

/// A run of one or more tool calls rendered as a friendly summary word with an inline chevron;
/// clicking the word smoothly expands the technical details card with the Sitting girl perched on top.
fn tool_group(s: &State, key: &str, chat: &Chat, start: usize, end: usize, k: &Kit, dark: bool, touch: bool) -> El {
    let c = &k.c;
    let id = format!("{key}/{start}");
    let visible_indices: Vec<usize> = (start..end).filter(|&j| !is_blank_tool(&chat.items[j])).collect();
    if visible_indices.is_empty() {
        return el().key(format!("tools/{id}"));
    }
    let open = s.open_tools.contains(&id);
    let visible_tools: Vec<&Item> = visible_indices.iter().map(|&j| &chat.items[j]).collect();
    let running = visible_tools.iter().any(|t| matches!(t, Item::Tool { done: false, .. }));
    let (pose, friendly) = mascot::tool_run_summary(&visible_tools);

    let header = if open {
        // Leave room for the expanded activity glyph.
        row()
            .key(format!("{id}/head"))
            .w_full()
            .h(38.0)
            .pl(54.0)
            .pb(4.0)
            .items_end()
            .child(disclosure_label(id.clone(), friendly, true, true, k))
    } else {
        let mark = if running {
            mascot::sprite(pose, dark, 40.0)
        } else {
            row().gap(2.0).center_y().children([6.0, 14.0, 10.0, 5.0].into_iter().map(|h| {
                el().size(2.5, h).radius(1.25).fill(c.icon_accent)
            }))
        };
        row()
            .key(format!("{id}/head"))
            .w_full()
            .gap(6.0)
            .center_y()
            .child(mark)
            .child(disclosure_label(id.clone(), friendly, false, true, k))
    };

    let mut group = col().w_full().key(format!("tools/{id}")).child(header);
    if open {
        let list = visible_indices.into_iter().fold(col().w_full().gap(8.0), |list, j| {
            list.child(item_view(key, j, &chat.items[j], &s.downloads, s.downloads_rev, k, dark, !touch))
        });
        group = group
            .child(details_card(&id, list, k))
            .child(
                mascot::sprite(mascot::Pose::Sitting, dark, 48.0)
                    .key(format!("{id}/sitter"))
                    .pin(Some(4.0), Some(0.0), None, None)
                    .paint_order(1)
                    .transition(
                        rune::Transition::offset(0.0, -8.0).combined(rune::Transition::opacity()),
                    )
                    .transition_motion(
                        rune::Curve::tween(0.22, rune::Easing::EASE_OUT),
                        rune::Curve::tween(0.14, rune::Easing::EASE_IN),
                    ),
            );
    }
    group
}

/// The active turn indicator: full-body animated pixel girl paired with a friendly status word.
/// When technical details exist, the status word itself carries a rotating arrow and smoothly
/// reveals the technical details card with the girl perched on top of it.
fn activity_row(
    s: &State,
    key: &str,
    chat: &Chat,
    trailing_start: usize,
    k: &Kit,
    dark: bool,
    touch: bool,
) -> El {
    let c = &k.c;
    let (pose, label, tech_status) = mascot::active_status(chat);
    let trailing_visible: Vec<usize> = (trailing_start..chat.items.len())
        .filter(|&j| !is_blank_tool(&chat.items[j]))
        .collect();
    let has_details = tech_status.is_some() || !trailing_visible.is_empty();
    let id = format!("{key}/activity");
    let open = has_details && s.open_tools.contains(&id);

    // Keep one stable container & sprite slot so expanding/collapsing glides smoothly without hard swaps.
    let header = if open {
        row()
            .key("activity-head")
            .w_full()
            .h(38.0)
            .pl(54.0)
            .pb(4.0)
            .items_end()
            .child(disclosure_label(id.clone(), label, true, true, k))
    } else {
        row()
            .key("activity-head")
            .w_full()
            .h(48.0)
            .pl(54.0)
            .center_y()
            .child(disclosure_label(id.clone(), label, false, has_details, k))
    };

    let mut block = col().w_full().key("activity").child(header);
    if open {
        let mut details = col().w_full().gap(8.0);
        if let Some(status_text) = tech_status {
            details = details.child(
                text(status_text)
                    .font(k.ty.small)
                    .color(c.text_faint)
                    .wrap()
                    .wrap_anywhere(),
            );
        }
        for j in trailing_visible {
            details = details.child(item_view(key, j, &chat.items[j], &s.downloads, s.downloads_rev, k, dark, !touch));
        }
        block = block.child(details_card(&id, details, k));
    }

    // Single persistent mascot sprite: transitions smoothly from active pose to sitting on the card edge.
    let sprite = mascot::sprite(if open { mascot::Pose::Sitting } else { pose }, dark, 48.0)
        .key("activity-mascot")
        .pin(Some(0.0), Some(0.0), None, None)
        .offset(if open { 4.0 } else { 0.0 }, 0.0)
        .offset_motion(rune::Curve::tween(0.20, rune::Easing::EASE_OUT))
        .paint_order(1);

    block.child(sprite)
}

fn choice_label(choice: &str) -> String {
    match choice {
        "once" => "Allow once".into(),
        "session" => "Allow for this chat".into(),
        "always" => "Always allow".into(),
        "deny" => "Deny".into(),
        other => other.to_owned(),
    }
}

fn card(k: &Kit) -> El {
    col().w_full().gap(10.0).padding(14.0).radius(10.0).fill(k.c.layer_01).border(1.0, k.c.border_base)
}

/// A zero-height mount trigger that scrolls an opened chat's transcript so `target`'s top shows
/// at the top of the view, where the body's padding would put a first message. Emitted only once
/// the fresh (non-cached, non-loading) transcript is present so cached items don't consume the
/// landing before `session.resume` delivers the latest reply.
fn land_trigger(chat: &str, target: String) -> El {
    let chat = chat.to_owned();
    let key = format!("land/{chat}/{target}");
    el().key(key).h(0.0).on_mount(move |s: &mut State, tx: &mut Tx| {
        if s.land.as_ref().is_none_or(|(id, _)| *id != chat) {
            return;
        }
        s.land = None;
        s.landed = Some(chat.clone());
        tx.release_stick_bottom(format!("transcript/{chat}"));
        tx.scroll_key_to(target.clone(), 20.0);
    })
}

fn chat_pane(s: &State, k: &Kit, dark: bool, touch: bool, layer: &mut Vec<El>) -> El {
    let c = &k.c;
    let key = s.h.selected.clone().unwrap_or_default();
    let chat = s.h.current();

    // Side margin: narrower on a phone, where every point of width counts.
    let side = if s.narrow.get() { 12.0 } else { 24.0 };
    let mut body = col().w_full().max_w(780.0).gap(18.0).px(side).py(20.0);
    match chat {
        Some(chat) if chat.loading && chat.items.is_empty() => {
            body = body.child(row().w_full().center().py(40.0).child(rune_kit::Spinner::new().build(k)));
        }
        Some(chat) if !chat.items.is_empty() || chat.rewinding => {
            let ends = exchange_ends(chat);
            // Where a just-opened chat lands once its fresh transcript is ready: an unread chat
            // on the start of its latest reply (the first row after the last user message), any
            // other on its newest message.
            let land = (!chat.cached && !chat.loading)
                .then(|| {
                    s.land.as_ref().filter(|(id, _)| *id == key).map(|&(_, unread)| {
                        let last = chat.items.len() - 1;
                        let reply = chat.items.iter().rposition(|i| matches!(i, Item::User { .. })).map_or(0, |u| (u + 1).min(last));
                        if unread { reply } else { chat.items.iter().rposition(|i| matches!(i, Item::Assistant { .. })).unwrap_or(last) }
                    })
                })
                .flatten();
            // While a turn is running, fold any trailing tool run right into the animated mascot
            // activity block so the chat shows one clean friendly status + expandable details.
            let trailing_start = if chat.running {
                let mut t = chat.items.len();
                while t > 0 && matches!(chat.items[t - 1], Item::Tool { .. }) {
                    t -= 1;
                }
                t
            } else {
                chat.items.len()
            };
            // Any run of one or more tool calls folds behind a friendly word + expandable details.
            let mut land_target: Option<String> = None;
            let mut i = 0;
            while i < trailing_start {
                let end = (i..trailing_start)
                    .find(|&j| !matches!(chat.items[j], Item::Tool { .. }))
                    .unwrap_or(trailing_start);
                if end > i {
                    let group = tool_group(s, &key, chat, i, end, k, dark, touch);
                    if land.is_some_and(|t| (i..end).contains(&t)) {
                        land_target = Some(format!("tools/{key}/{i}"));
                    }
                    body = body.child(group);
                    i = end;
                } else {
                    if land == Some(i) {
                        land_target = Some(format!("item/{key}/{i}"));
                    }
                    body = body.child(message(s, &key, chat, i, &ends, k, dark, touch));
                    i += 1;
                }
            }
            if let Some(target) = land_target {
                body = body.child(land_trigger(&key, target));
            }
            if chat.rewinding {
                body = body.child(
                    row()
                        .key("rewinding")
                        .gap(8.0)
                        .center_y()
                        .child(rune_kit::Spinner::new().build(k))
                        .child(text("Rewinding…").font(k.ty.small).color(c.text_faint)),
                );
            }
            if chat.running {
                body = body.child(activity_row(s, &key, chat, trailing_start, k, dark, touch));
            }
        }
        _ => {
            let hint = if s.h.selected.is_none() { "What can I help with?" } else { "This chat is empty" };
            body = body.child(col().w_full().items_center().pt(120.0).gap(6.0).child(
                text(hint).font(k.ty.body).color(c.text_muted),
            ));
        }
    }
    // Keep the composer mounted as a draft becomes the first turn of a conversation.
    let welcome = !s.narrow.get() && s.h.selected.is_none() && s.h.conn == Conn::Connected
        && chat.is_none_or(|c| c.items.is_empty() && !c.running && !c.loading);
    let transcript = col()
        .key(format!("transcript/{key}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec { stick_bottom: true })
        .child(body);

    let running = chat.is_some_and(|c| c.running);
    let connected = s.h.conn == Conn::Connected;
    let has_files = !s.attachments.is_empty();
    let empty = s.composer.text.trim().is_empty() && !has_files;
    let command = !has_files && hermes::is_command(s.composer.text.trim());
    // While a turn runs, Send becomes Steer / Queue (plus a separate Stop), so the user can
    // reach the working agent without accidentally interrupting it.
    let mut actions: Vec<El> = Vec::new();
    if !connected {
        actions.push(
            IconButton::new(&ARROW_UP)
                .variant(IconButtonVariant::Neutral)
                .label("Send")
                .build(k)
                .key("composer-action"),
        );
    } else if running {
        if empty {
            actions.push(
                IconButton::new(&STOP)
                    .variant(IconButtonVariant::Contrast)
                    .label("Stop")
                    .help("Stop the reply")
                    .on_press(|s: &mut State| s.h.stop())
                    .build(k)
                    .key("composer-action"),
            );
        } else {
            if command {
                actions.push(
                    IconButton::new(&ARROW_UP)
                        .variant(IconButtonVariant::Contrast)
                        .label("Send")
                        .help("Run command (Enter)")
                        .on_press(|s: &mut State, tx: &mut Tx| s.send(tx))
                        .build(k)
                        .key("composer-action"),
                );
            } else if has_files {
                actions.push(
                    Button::new("Queue")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut State, tx: &mut Tx| s.send_queue(tx))
                        .build(k)
                        .key("composer-action"),
                );
            } else {
                actions.push(
                    Button::new("Queue")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .help("Send after this reply finishes")
                        .on_press(|s: &mut State, tx: &mut Tx| s.send_queue(tx))
                        .build(k)
                        .key("composer-queue"),
                );
                actions.push(
                    Button::new("Steer")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .help("Guide the running turn now (Enter)")
                        .on_press(|s: &mut State, tx: &mut Tx| s.send(tx))
                        .build(k)
                        .key("composer-action"),
                );
            }
            actions.push(
                IconButton::new(&STOP)
                    .variant(IconButtonVariant::Ghost)
                    .label("Stop")
                    .help("Stop the reply")
                    .on_press(|s: &mut State| s.h.stop())
                    .build(k)
                    .key("composer-stop"),
            );
        }
    } else if empty {
        actions.push(
            IconButton::new(&ARROW_UP)
                .variant(IconButtonVariant::Neutral)
                .label("Send")
                .build(k)
                .key("composer-action"),
        );
    } else {
        actions.push(
            IconButton::new(&ARROW_UP)
                .variant(IconButtonVariant::Contrast)
                .label("Send")
                .help("Send (Enter)")
                .on_press(|s: &mut State, tx: &mut Tx| s.send(tx))
                .build(k)
                .key("composer-action"),
        );
    }
    let editor = TextArea::new(&s.composer)
        .placeholder(if connected { "Message Gyr" } else { "Waiting for the connection…" })
        .plain()
        .auto_grow(1, 12)
        // A word wider than the box (a URL, a token, a long run typed on a phone keyboard)
        // breaks mid-word instead of running off the edge, as the messages do.
        .wrap_anywhere()
        .width(None)
        .on_edit(|s: &mut State| &mut s.composer)
        .on_change(|s: &mut State, _| s.composer_changed())
        // Enter sends and Shift+Enter breaks the line; a phone keyboard has no Shift+Enter, so
        // there Enter breaks the line and the button sends.
        .return_inserts_newline(cfg!(target_os = "android"))
        .on_submit(|s: &mut State, tx| {
            // As with the button: offline, the draft stays.
            if s.h.conn == Conn::Connected {
                s.send(tx);
            }
        })
        // While slash completions show: arrows pick, Tab or Enter put one in (Enter sends once
        // the text is a whole command), Escape closes them.
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _| {
            let n = s.slash_items().len();
            if n == 0 || ev.mods != rune::Mods::default() {
                return false;
            }
            match ev.key {
                rune::Key::Up => s.slash_sel = (s.slash_sel + n - 1) % n,
                rune::Key::Down => s.slash_sel = (s.slash_sel + 1) % n,
                rune::Key::Tab => {
                    s.apply_slash(s.slash_sel.min(n - 1));
                }
                rune::Key::Enter => return s.apply_slash(s.slash_sel.min(n - 1)),
                rune::Key::Escape => s.slash_closed = Some(s.composer.text.clone()),
                _ => return false,
            }
            true
        })
        .build(k)
        .key("composer");
    let clip = IconButton::new(&CLIP)
        .variant(IconButtonVariant::Ghost)
        .label("Attach")
        .help("Attach photos or files")
        .on_press(|s: &mut State, tx: &mut Tx| s.pick_attachments(tx))
        .build(k)
        .key("attach");
    let mut bar = row().w_full().center_y().gap(6.0).child(clip).child(model_picker(s, k))
        .children(effort_picker(s, k, layer)).child(el().grow(1.0));
    if let Some(m) = chat.and_then(|c| context_meter(c, k)) {
        bar = bar.child(m);
    }
    let bar = bar.children(actions);
    let composer = col()
        .w_full()
        .gap(6.0)
        .px(12.0)
        .pt(10.0)
        .pb(8.0)
        .radius(17.0)
        .fill(c.layer_01)
        .border(1.0, if s.composer.focused { c.border_focus } else { c.border_base })
        .children(attachment_chips(s, k))
        // Inset so the text lines up with the model button's label below it.
        .child(col().w_full().pl(2.0).child(editor))
        .child(bar);

    col()
        .key("chat-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .cursor(rune::Cursor::Default)
        // Clicking the chat pane on desktop returns focus to the composer (skipping touch taps
        // and multi-clicks that select a word or line; drag-selections suppress the press).
        .on_background_press(|s: &mut State, tx: &mut Tx| {
            if !tx.touch_tap() && tx.press_clicks() <= 1 {
                s.focus_composer();
            }
        })
        .child(if welcome {
            let mut heading = k.ty.body_medium;
            heading.size = 24.0;
            heading.line_height = 32.0;
            col().w_full().grow(1.0).min_h(0.0).justify_end().items_center().gap(14.0).pb(22.0)
                .child(rune::icon(&GYR_MARK, 40.0).color(c.icon_accent))
                .child(text("What can I help with?").font(heading).color(c.text_base))
                .key("welcome")
        } else { transcript })
        .child(
            row().w_full().justify_center().px(side).pb(16.0).pt(4.0).child(
                col()
                    .w_full()
                    .max_w(if welcome { 640.0 } else { 780.0 - side * 2.0 })
                    .gap(6.0)
                    .children(chat.and_then(|c| progress(s, &key, c, k)))
                    .children(chat.and_then(|c| btw_panel(s, &key, c, k)))
                    .children(chat.and_then(|c| queued_panel(s, &key, c, k)))
                    .children(slash_list(s, k))
                    .child(composer),
            ),
        )
        .children(welcome.then(|| el().grow(1.15)))
        // Files dropped on the chat (desktop) go with the next message.
        .on_drop_files(|s: &mut State, paths: &[std::path::PathBuf], _| {
            for p in paths {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let bytes = match std::fs::metadata(p) {
                    Ok(m) if m.is_dir() => Err(format!("{name} is a folder")),
                    Ok(m) if m.len() as usize > hermes::ATTACH_MAX_BYTES => Err(too_big(&name)),
                    _ => std::fs::read(p).map_err(|e| format!("Couldn't read {name}: {e}")),
                };
                s.attach(name, bytes);
            }
        })
}

fn too_big(name: &str) -> String { format!("{name} is too big to attach (the limit is {} MB)", hermes::ATTACH_MAX_BYTES / (1024 * 1024)) }

/// `1.2 MB`, `340 KB`.
fn file_size(n: usize) -> String {
    if n >= 1024 * 1024 { format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)) } else { format!("{} KB", n.div_ceil(1024)) }
}

/// A file's name with its icon, as an attachment shows in the composer and in a sent message.
fn file_chip(name: &str, image: bool, detail: Option<String>, k: &Kit) -> El {
    let c = &k.c;
    let mut r = row()
        .gap(6.0)
        .center_y()
        .max_w(260.0)
        .px(8.0)
        .py(4.0)
        .radius(8.0)
        .fill(c.layer_02)
        .border(1.0, c.border_base)
        .child(rune::icon(if image { &rune_kit::glyphs::FILE_IMAGE } else { &rune_kit::glyphs::FILE }, 14.0).color(c.text_muted))
        .child(text(name.to_owned()).font(k.ty.small).color(c.text_base).truncate().shrink());
    if let Some(d) = detail {
        r = r.child(text(d).font(k.ty.small).color(c.text_faint));
    }
    r
}

/// The files picked for the next message, each with a way to take it off.
fn attachment_chips(s: &State, k: &Kit) -> Option<El> {
    if s.attachments.is_empty() {
        return None;
    }
    let mut r = row().w_full().gap(6.0).flex_wrap().key("attachments");
    for (i, a) in s.attachments.iter().enumerate() {
        let remove = IconButton::new(&rune_kit::glyphs::CLOSE)
            .variant(IconButtonVariant::Ghost)
            .label(format!("Remove {}", a.name))
            .on_press(move |s: &mut State| {
                if i < s.attachments.len() {
                    s.attachments.remove(i);
                }
            })
            .build(k);
        r = r.child(file_chip(&a.name, a.image, Some(file_size(a.data.len())), k).child(remove).key(format!("att/{i}")));
    }
    Some(r)
}

/// How full the chat's context window is, beside the send button.
fn context_meter(chat: &Chat, k: &Kit) -> Option<El> {
    let c = &k.c;
    let (used, max, pct) = chat.context?;
    let color = if pct >= 85 { c.danger.fg } else if pct >= 65 { c.warning.fg } else { c.text_faint };
    let tokens = |n: u64| if n >= 1000 { format!("{}k", n / 1000) } else { n.to_string() };
    Some(
        text(format!("{pct}%"))
            .font(k.ty.small)
            .color(color)
            .help(format!("Context: {} of {} tokens used", tokens(used), tokens(max)))
            .key("context"),
    )
}

/// `/btw` side questions for this chat: a separate panel so they never mix with the main
/// transcript and can be stopped on their own.
fn btw_panel(_s: &State, chat_key: &str, chat: &Chat, k: &Kit) -> Option<El> {
    if chat.btw.is_empty() {
        return None;
    }
    let c = &k.c;
    let running = chat.btw.iter().filter(|t| t.running()).count();
    let title = if running > 0 {
        format!("Side questions · {running} running")
    } else {
        "Side questions".to_owned()
    };
    let mut panel = col()
        .w_full()
        .gap(6.0)
        .px(12.0)
        .py(8.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .key("btw-panel")
        .child(text(title).font(k.ty.ui_medium).color(c.text_base).key("btw-head"));
    for t in chat.btw.iter().rev().take(5) {
        let mark = if t.running() {
            rune_kit::Spinner::new().build(k)
        } else if t.status == "completed" {
            rune::icon(&rune_kit::glyphs::CHECK_SMALL, 14.0).color(c.text_faint)
        } else if t.status == "failed" {
            rune::icon(&rune_kit::glyphs::CIRCLE_X, 14.0).color(c.danger.fg)
        } else {
            rune::icon(&rune_kit::glyphs::DASH, 14.0).color(c.text_faint)
        };
        let mut head = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(text(format!("btw · {}", t.question)).font(k.ty.small_medium).color(c.text_base).wrap().shrink().grow(1.0));
        if t.running() {
            let ck = chat_key.to_owned();
            let tid = t.id.clone();
            head = head.child(
                Button::new("Stop")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| s.h.stop_btw(&ck, &tid))
                    .build(k)
                    .key(format!("btw-stop/{}", t.id)),
            );
        }
        let answer = if t.running() && t.answer.is_empty() {
            "Thinking…".to_owned()
        } else if t.status == "failed" {
            if t.error.is_empty() { "Side question failed".to_owned() } else { t.error.clone() }
        } else if t.status == "aborted" {
            if t.answer.is_empty() { "Stopped".to_owned() } else { format!("{}\n\nStopped", t.answer) }
        } else {
            t.answer.clone()
        };
        let color = if t.status == "failed" { c.danger.fg } else { c.text_muted };
        let row = row()
            .w_full()
            .gap(8.0)
            .items_start()
            .child(row().size(16.0, 16.0).center().child(mark))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .gap(3.0)
                    .child(head)
                    .child(text(answer).font(k.ty.small).color(color).wrap().wrap_anywhere().selectable(true)),
            )
            .key(format!("btw/{}", t.id));
        panel = panel.child(row);
    }
    Some(panel)
}

/// Follow-ups queued while the current turn is running, shown distinctly above the composer.
fn queued_panel(_s: &State, chat_key: &str, chat: &Chat, k: &Kit) -> Option<El> {
    if chat.follow_ups.is_empty() {
        return None;
    }
    let c = &k.c;
    let hint = if chat.running { "Sends after this reply" } else { "Sending next…" };
    let mut panel = col()
        .w_full()
        .gap(6.0)
        .px(12.0)
        .py(8.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .key("queued-panel")
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(text("Queued").font(k.ty.ui_medium).color(c.text_base))
                .child(text(hint.to_owned()).font(k.ty.small).color(c.text_faint)),
        );
    for q in &chat.follow_ups {
        let label = if q.text.is_empty() { "(attachment)".to_owned() } else { q.text.clone() };
        let mut line = row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(label).font(k.ty.small).color(c.text_muted).truncate().shrink().grow(1.0));
        if !q.files.is_empty() {
            line = line.child(
                text(format!("{} attachment{}", q.files.len(), if q.files.len() == 1 { "" } else { "s" }))
                    .font(k.ty.small)
                    .color(c.text_faint),
            );
        }
        let ck = chat_key.to_owned();
        let id = q.id;
        line = line.child(
            IconButton::new(&rune_kit::glyphs::CLOSE)
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label("Remove queued message")
                .on_press(move |s: &mut State| s.h.cancel_follow_up(&ck, id))
                .build(k)
                .key(format!("queued-cancel/{}", q.id)),
        );
        panel = panel.child(line.key(format!("queued/{}", q.id)));
    }
    Some(panel)
}

/// What the agent is working through, over the composer: its task list and its delegated
/// workers (with Steer and Stop while they run).
fn progress(s: &State, key: &str, chat: &Chat, k: &Kit) -> Option<El> {
    let c = &k.c;
    let active = |t: &&hermes::Todo| t.status == "pending" || t.status == "in_progress";
    let show_todos = !chat.todos.is_empty() && (chat.running || chat.todos.iter().any(|t| active(&t)));
    let show_workers = chat.subagents.iter().any(hermes::Subagent::running) || (chat.running && !chat.subagents.is_empty());
    if !show_todos && !show_workers {
        return None;
    }
    let mut panel = col().w_full().gap(6.0).px(12.0).py(8.0).radius(12.0).fill(c.layer_01).border(1.0, c.border_base).key("progress");
    if show_todos {
        let done = chat.todos.iter().filter(|t| t.status == "completed").count();
        let open = s.todos_open;
        let current = chat.todos.iter().find(|t| t.status == "in_progress").or_else(|| chat.todos.iter().find(|t| t.status == "pending"));
        let chevron = if open { &rune_kit::glyphs::CHEVRON_DOWN } else { &rune_kit::glyphs::CHEVRON_RIGHT };
        let mut head = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(rune::icon(chevron, 12.0).color(c.text_faint))
            .child(text("Tasks").font(k.ty.ui_medium).color(c.text_base))
            .child(text(format!("{done} of {}", chat.todos.len())).font(k.ty.small).color(c.text_faint));
        if !open {
            if let Some(t) = current {
                head = head.child(text(t.content.clone()).font(k.ty.small).color(c.text_muted).truncate().shrink().grow(1.0));
            }
        }
        panel = panel.child(head.on_press(|s: &mut State| s.todos_open = !s.todos_open).key("todos-head"));
        if open {
            let mut list = col().w_full().gap(4.0).pl(18.0);
            for t in &chat.todos {
                let (mark, color) = match t.status.as_str() {
                    "completed" => (rune::icon(&rune_kit::glyphs::CHECK_SMALL, 14.0).color(c.text_faint), c.text_faint),
                    "in_progress" => (rune_kit::Spinner::new().build(k), c.text_base),
                    "cancelled" => (rune::icon(&rune_kit::glyphs::DASH, 14.0).color(c.text_faint), c.text_faint),
                    _ => (el().size(10.0, 10.0).radius(5.0).border(1.2, c.text_faint), c.text_muted),
                };
                let indent = if t.parent.is_some() { 16.0 } else { 0.0 };
                list = list.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .pl(indent)
                        .child(row().size(16.0, 16.0).center().child(mark))
                        .child(text(t.content.clone()).font(k.ty.small).color(color).wrap().shrink().grow(1.0))
                        .key(format!("todo/{}", t.id)),
                );
            }
            panel = panel.child(col().w_full().max_h(220.0).scroll(ScrollSpec { stick_bottom: false }).child(list).key("todos"));
        }
    }
    if show_workers {
        let running = chat.subagents.iter().filter(|w| w.running()).count();
        let title = if running > 0 { format!("Workers · {running} running") } else { "Workers".to_owned() };
        panel = panel.child(text(title).font(k.ty.ui_medium).color(c.text_base).key("workers-head"));
        for w in &chat.subagents {
            panel = panel.child(worker_row(s, key, w, k));
        }
    }
    Some(panel)
}

/// One delegated worker: what it is doing, and Steer / Stop while it runs.
fn worker_row(s: &State, chat: &str, w: &hermes::Subagent, k: &Kit) -> El {
    let c = &k.c;
    let mark = if w.running() {
        rune_kit::Spinner::new().build(k)
    } else if w.status == "completed" {
        rune::icon(&rune_kit::glyphs::CHECK_SMALL, 14.0).color(c.text_faint)
    } else {
        rune::icon(&rune_kit::glyphs::CIRCLE_X, 14.0).color(c.danger.fg)
    };
    let goal = if w.goal.is_empty() { "Worker".to_owned() } else { w.goal.clone() };
    let mut detail = w.last.clone();
    if !w.running() {
        let took = w.took.map(|t| format!("{}s", t.round() as u64)).unwrap_or_default();
        let status = if w.status == "completed" { "Done".to_owned() } else { skill_category(&w.status) };
        detail = [status, took, detail].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
    }
    let mut line = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(row().size(16.0, 16.0).center().child(mark))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(1.0)
                .child(text(goal).font(k.ty.small).color(c.text_base).truncate())
                .child(text(if detail.is_empty() { "Starting…".to_owned() } else { detail }).font(k.ty.small).color(c.text_faint).truncate()),
        );
    let steering = s.steer.as_ref().is_some_and(|(ch, id)| ch == chat && *id == w.id);
    if w.running() {
        let (c1, id1, c2, id2) = (chat.to_owned(), w.id.clone(), chat.to_owned(), w.id.clone());
        line = line
            .child(Button::new("Steer").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(move |s: &mut State| {
                s.steer = if s.steer.as_ref() == Some(&(c1.clone(), id1.clone())) { None } else { Some((c1.clone(), id1.clone())) };
                s.steer_edit = TextEdit::new("");
                s.steer_edit.focused = true;
            }).build(k))
            .child(Button::new("Stop").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(move |s: &mut State| s.h.subagent_stop(&c2, &id2)).build(k));
    }
    let mut out = col().w_full().gap(4.0).child(line);
    if steering && w.running() {
        out = out.child(
            TextInput::new(&s.steer_edit)
                .placeholder("Guidance for this worker, then Enter")
                .width(None)
                .on_edit(|s: &mut State| &mut s.steer_edit)
                .on_submit(|s: &mut State, _| {
                    let text = s.steer_edit.text.trim().to_owned();
                    if let (Some((chat, id)), false) = (s.steer.take(), text.is_empty()) {
                        s.h.subagent_steer(&chat, &id, &text);
                    }
                })
                .build(k)
                .key("steer"),
        );
    }
    out.key(format!("worker/{}", w.id))
}

/// The slash completions over the composer: each command and what it does.
fn slash_list(s: &State, k: &Kit) -> Option<El> {
    let c = &k.c;
    let items = s.slash_items();
    if items.is_empty() {
        return None;
    }
    let sel = s.slash_sel.min(items.len() - 1);
    let rows = items.iter().enumerate().fold(col().w_full().gap(1.0), |list, (i, item)| {
        let name = if item.display.is_empty() { &item.text } else { &item.display };
        let mut line = row()
            .key(format!("slash/{i}"))
            .w_full()
            .gap(10.0)
            .center_y()
            .px(10.0)
            .py(6.0)
            .radius(8.0)
            .hover_fill(c.hover)
            .cursor(rune::Cursor::Pointer)
            .on_press(move |s: &mut State| {
                s.slash_sel = i;
                s.apply_slash(i);
            })
            .child(text(name.clone()).font(k.ty.mono).color(c.text_base).truncate());
        if item.kind == "skill" {
            line = line.child(text("skill").font(k.ty.small).color(c.text_faint));
        }
        if !item.meta.is_empty() {
            line = line.child(text(item.meta.clone()).font(k.ty.small).color(c.text_faint).truncate().shrink_by(1000.0));
        }
        list.child(if i == sel { line.fill(c.layer_02) } else { line })
    });
    // Hung from a zero-height anchor over the composer, out of flow: it floats over the
    // transcript, so its size changing as you type moves nothing else.
    let list = col()
        .key("slash-list")
        .pin(Some(0.0), None, Some(0.0), Some(6.0))
        .max_h(280.0)
        .padding(4.0)
        .radius(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .scroll(ScrollSpec::default())
        .child(rows);
    Some(el().key("slash-anchor").w_full().h(0.0).child(list))
}

/// The composer's model button and its menu: every model of every provider the backend has
/// credentials for, grouped by provider, the chat's current one checked.
fn model_picker(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let current = s.h.current_model();
    let label = match &current {
        Some((_, m)) => m.clone(),
        None if s.h.models.loading => "Loading models…".into(),
        None => "Model".into(),
    };
    // A long model id gives way (ellipsis) so the send button stays on the bar.
    let shown = label.clone();
    Button::new(label)
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .label_with(move |font, ink| text(shown).key("model-label").font(font).color(ink).truncate().shrink())
        .trailing(rune::icon(&CHEVRON_DOWN, 12.0).color(c.text_faint))
        .expanded(s.choosing_model)
        .help("Model for this chat")
        .on_press(|s: &mut State| {
            s.choosing_model = true;
            s.picker_filter = TextEdit::new("");
            s.picker_filter.focused = !s.narrow.get();
            if !s.h.models.loaded || s.h.models.error.is_some() {
                s.h.load_models();
            }
        })
        .build(k)
        .shrink()
}

fn effort_picker(s: &State, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let levels = s.h.models.effort_levels.get(&s.h.current_model()?)?;
    if levels.len() < 2 {
        return None;
    }
    // Pi's unset level is "off". For models that require reasoning, offer a reset
    // to provider defaults without suggesting that reasoning can be disabled.
    let can_disable = levels.iter().any(|level| level == "off");
    let current = s.h.current().and_then(|c| c.effort.as_deref())
        .filter(|level| levels.iter().any(|v| v == level))
        .unwrap_or(if can_disable { "off" } else { "default" });
    let options = (!can_disable).then_some(SelectOption::new("default", "Default")).into_iter()
        .chain(levels.iter().map(|level| {
            let label = match level.as_str() {
                "off" => "Off",
                "minimal" => "Minimal",
                "low" => "Low",
                "medium" => "Medium",
                "high" => "High",
                "xhigh" => "Extra high",
                "max" => "Max",
                other => other,
            };
            SelectOption::new(level.clone(), label)
        }));
    Some(Select::options("effort", options)
        .label("Reasoning effort")
        .help("Reasoning effort for this chat")
        .leading(text("Effort").font(k.ty.small).color(k.c.text_muted))
        .control_size(ControlSize::Small)
        .boundary("chat-pane")
        .current(Some(current))
        .open_state(&s.effort_picker, |s: &mut State| &mut s.effort_picker)
        .on_choose(|s: &mut State, level, _| {
            s.h.pick_effort(level);
            s.sync_toast_timer();
        })
        .build(k, layer))
}

fn model_selection_page(s: &State, k: &Kit) -> El {
    let current = s.h.current_model();
    let m = &s.h.models;
    let visible = s.cfg.visible_providers(&m.providers);
    let mut list = col().w_full().gap(4.0);
    if let Some(e) = &m.error {
        list = list.child(text(e.clone()).font(k.ty.ui).color(k.c.danger.fg).wrap())
            .child(Button::new("Try again").on_press(|s: &mut State| s.h.load_models()).build(k));
    } else if m.loading || !m.loaded {
        list = list.child(text("Loading models…").font(k.ty.ui).color(k.c.text_muted));
    } else if visible.is_empty() {
        let message = if m.providers.is_empty() { "No providers set up" } else { "All models are hidden" };
        list = list.child(text(message).font(k.ty.ui).color(k.c.text_muted));
    }
    let query = s.picker_filter.text.trim().to_lowercase();
    let mut found = false;
    for p in &visible {
        let name = if p.name.is_empty() { &p.slug } else { &p.name };
        let provider_match = query.is_empty() || name.to_lowercase().contains(&query) || p.slug.to_lowercase().contains(&query);
        let mut matches = p.models.iter().filter(|m| provider_match || m.to_lowercase().contains(&query)).peekable();
        if matches.peek().is_none() {
            continue;
        }
        found = true;
        list = list.child(text(name.clone()).font(k.ty.small_medium).color(k.c.text_muted).pt(12.0));
        for model in matches {
            let on = current.as_ref().is_some_and(|(cp, cm)| cm == model && (cp.is_empty() || *cp == p.slug));
            let (slug, model) = (p.slug.clone(), model.clone());
            let key = format!("model-{slug}-{model}");
            list = list.child(SidebarRow::new(model.clone()).height(SHORT_ROW).selected(on)
                .on_select(move |s: &mut State, _| {
                    s.choosing_model = false;
                    s.h.pick_model(&slug, &model);
                    s.sync_toast_timer();
                    s.focus_composer();
                }).build(k).key(key));
        }
    }
    if !found && !visible.is_empty() && m.loaded && !m.loading && m.error.is_none() {
        list = list.child(text("No matching models").font(k.ty.ui).color(k.c.text_muted).py(12.0));
    }
    let filter = TextInput::new(&s.picker_filter)
        .placeholder("Search models or providers")
        .width(None)
        .leading_icon(&rune_kit::glyphs::SEARCH)
        .clear_button()
        .on_edit(|s: &mut State| &mut s.picker_filter)
        .build(k)
        .key("picker-search");
    let content = col().w_full().grow(1.0).min_h(0.0).gap(10.0)
        .child(filter)
        .children(current.map(|(_, model)| row().w_full().center_y().gap(8.0)
            .child(text("Current model").font(k.ty.small).color(k.c.text_muted))
            .child(text(model).key("model-label").font(k.ty.ui_medium).color(k.c.text_base).truncate().shrink())))
        .child(col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(list));
    let footer = row().w_full().gap(8.0)
        .child(Button::new(if m.providers.is_empty() { "Add provider" } else { "Manage models" })
            .on_press(|s: &mut State| {
                if s.h.models.providers.is_empty() { s.open_providers_page() } else { s.open_models_page(None) }
            }).build(k).key("model-menu-manage"))
        .child(el().grow(1.0))
        .child(Button::new("Back to chat").on_press(|s: &mut State| s.close_detail()).build(k));
    detail_panel("model-selection", content, footer)
}

static ARROW_UP: rune::Icon = rune::Icon {
    name: "gyr-arrow-up",
    view: 16.0,
    body: r#"<path d="M8 13V3.5M3.75 7.5L8 3.25L12.25 7.5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

static STOP: rune::Icon = rune::Icon {
    name: "gyr-stop",
    view: 16.0,
    body: r#"<rect x="4.5" y="4.5" width="7" height="7" rx="1.5" fill="currentColor"/>"#,
};

static PENCIL: rune::Icon = rune::Icon {
    name: "gyr-pencil",
    view: 16.0,
    body: r#"<path d="M10.5 3.5L12.5 5.5M3.5 12.5L4 10L10.75 3.25A1.06 1.06 0 0 1 12.25 3.25L12.75 3.75A1.06 1.06 0 0 1 12.75 5.25L6 12L3.5 12.5Z" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// A counter-clockwise arrow: back to an earlier point.
static REWIND: rune::Icon = rune::Icon {
    name: "gyr-rewind",
    view: 16.0,
    body: r#"<path d="M3.5 4V7H6.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M3.75 7A4.5 4.5 0 1 1 4.6 10.75" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" fill="none"/>"#,
};

/// A branch splitting off a line.
static FORK: rune::Icon = rune::Icon {
    name: "gyr-fork",
    view: 16.0,
    body: r#"<circle cx="5" cy="3.75" r="1.5" stroke="currentColor" stroke-width="1.2" fill="none"/><circle cx="5" cy="12.25" r="1.5" stroke="currentColor" stroke-width="1.2" fill="none"/><circle cx="11" cy="5.5" r="1.5" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M5 5.25V10.75M11 7C11 9 9.5 9.75 5.6 10.6" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" fill="none"/>"#,
};

static CHEVRON_DOWN: rune::Icon = rune::Icon {
    name: "gyr-chevron-down",
    view: 16.0,
    body: r#"<path d="M4.5 6.5L8 10L11.5 6.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

// ------------------------------------------------------------------------------------ scheduled tasks

/// `2026-12-06T09:00:00+00:00` → `2026-12-06 09:00`.
fn short_time(iso: &str) -> String {
    let t = iso.replace('T', " ");
    t.get(..16).map(str::to_owned).unwrap_or(t)
}

fn full_webhook_url(cfg: &Config, job: &hermes::CronJob) -> String {
    let base = cfg.target().map(|t| t.base).unwrap_or_default();
    let path = if job.webhook_url.starts_with('/') {
        job.webhook_url.clone()
    } else {
        format!("/{}", job.webhook_url)
    };
    let url = format!("{base}{path}");
    if job.webhook_secret.is_empty() {
        url
    } else {
        format!("{url}?secret={}", job.webhook_secret)
    }
}

fn cron_page(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let cron = &s.h.cron;
    let mut body = col().w_full().max_w(780.0).gap(12.0).px(24.0).py(20.0);

    let mut head = row().w_full().center_y().gap(8.0).child(
        text("Automations Gyr runs on a schedule, webhook, file change, URL/RSS update, command, email, or event.")
            .font(k.ty.small)
            .color(c.text_muted)
            .grow(1.0)
            .shrink()
            .wrap()
            .key("cron-head-desc"),
    );
    head = head.child(
        Button::new("Refresh")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(|s: &mut State| s.h.cron_refresh())
            .build(k)
            .key("cron-head-refresh"),
    );
    if !s.cron_form.open {
        head = head.child(
            Button::new("New automation")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| {
                    s.cron_form.open = true;
                    s.cron_form.name.focused = true;
                })
                .build(k)
                .key("cron-head-new"),
        );
    }
    body = body.child(head.key("cron-head"));
    if s.cron_form.open {
        body = body.child(cron_form(s, k).key("cron-form"));
    }
    if let Some(e) = &cron.error {
        body = body.child(text(e.clone()).font(k.ty.small).color(c.danger.fg).wrap().selectable(true).key("cron-error"));
    }
    if !cron.loaded {
        body = body.child(row().w_full().center().py(40.0).child(rune_kit::Spinner::new().build(k)).key("cron-loading"));
    } else if cron.jobs.is_empty() && cron.error.is_none() {
        body = body.child(col().w_full().items_center().pt(80.0).child(text("No automations yet").font(k.ty.body).color(c.text_muted)).key("cron-empty"));
    }
    // Each task's runs (Hermes titles them "<task name> · <when>"), newest first.
    // Runs that never got a message (a task whose script found nothing to do) are left out.
    let runs: Vec<&hermes::SessionRow> = s
        .h
        .sessions
        .iter()
        .chain(s.h.archived_sessions.iter())
        .filter(|r| is_cron(r) && !is_empty_chat(s, r))
        .collect();
    let mut claimed = HashSet::new();
    for job in &cron.jobs {
        let mine: Vec<&hermes::SessionRow> = runs.iter().copied().filter(|r| run_of(r, job)).collect();
        claimed.extend(mine.iter().map(|r| r.id.clone()));
        body = body.child(cron_card(s, job, &mine, k).key(format!("job/{}", job.id)));
    }
    let other: Vec<&hermes::SessionRow> = runs.into_iter().filter(|r| !claimed.contains(&r.id)).collect();
    if !other.is_empty() && cron.loaded {
        let mut c2 = card(k).gap(6.0).child(text("Other runs").font(k.ty.ui_medium).color(c.text_base));
        c2 = c2.child(run_list(s, "other", &other, false, k));
        body = body.child(c2.key("other-runs"));
    }
    col().w_full().h_full().min_h(0.0).items_center().scroll(ScrollSpec { stick_bottom: false }).child(body)
}

/// Whether a scheduled task started this chat: its title is the task's name (then " · <when>").
fn run_of(r: &hermes::SessionRow, job: &hermes::CronJob) -> bool {
    let t = r.title.trim();
    let t = t.strip_prefix("Cron: ").unwrap_or(t).trim();
    [job.name.trim(), job.id.trim()].into_iter().filter(|n| !n.is_empty()).any(|n| t == n || t.starts_with(&format!("{n} ·")) || t.starts_with(&format!("{n} -")))
}

/// Runs as small buttons that open them, newest first; the first few, then "Show more".
fn run_list(s: &State, key: &str, runs: &[&hermes::SessionRow], strip_name: bool, k: &Kit) -> El {
    const FIRST: usize = 4;
    let limit = s.runs_shown.get(key).copied().unwrap_or(FIRST);
    let mut list = row().w_full().gap(4.0).flex_wrap();
    for r in runs.iter().take(limit) {
        // A run without a title is named by when it ran: its first message is the task's whole
        // prompt (behind Hermes' cron preamble), far too long for a button.
        let t = r.title.trim();
        let label = if t.is_empty() {
            Some(when(r.started_at)).filter(|w| !w.is_empty()).unwrap_or_else(|| "Run".into())
        } else if strip_name {
            t.split_once(" · ").map(|(_, when)| when).unwrap_or(t).to_owned()
        } else {
            t.to_owned()
        };
        let label = if label.chars().count() > 40 { format!("{}…", label.chars().take(39).collect::<String>().trim_end()) } else { label };
        let id = r.id.clone();
        let mut b = Button::new(label).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).help("Open this run");
        if s.h.chats.get(&r.id).is_some_and(|c| c.unread) {
            b = b.trailing(el().size(6.0, 6.0).radius(3.0).fill(k.c.info.icon));
        }
        list = list.child(b.on_press(move |s: &mut State| s.open(Some(id.clone()))).build(k).key(format!("run/{}", r.id)));
    }
    if runs.len() > limit {
        let key = key.to_owned();
        list = list.child(
            Button::new(format!("Show {} more", (runs.len() - limit).min(12)))
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| *s.runs_shown.entry(key.clone()).or_insert(FIRST) += 12)
                .build(k),
        );
    }
    list
}

fn cron_card(s: &State, job: &hermes::CronJob, runs: &[&hermes::SessionRow], k: &Kit) -> El {
    let c = &k.c;
    let busy = s.h.cron.busy.contains(&job.id);
    let (badge, badge_fg) = if !job.enabled {
        ("Paused", c.text_faint)
    } else if !job.last_error.is_empty() || matches!(job.last_status.as_str(), "error" | "failed") {
        ("Failing", c.danger.fg)
    } else {
        ("Active", c.success.fg)
    };
    let trig = trigger_label(&job.trigger_type);
    let trig_pill = el()
        .px(6.0)
        .py(2.0)
        .radius(4.0)
        .fill(c.info.bg)
        .border(1.0, c.info.border)
        .child(text(trig).font(k.ty.small_medium).color(c.info.fg))
        .key(format!("trigger-badge/{}", job.id));
    let title = if job.name.trim().is_empty() { job.id.clone() } else { job.name.clone() };
    let mut card = card(k).gap(6.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .flex_wrap()
            .child(text(title).font(k.ty.ui_medium).color(c.text_base).truncate().shrink())
            .child(text(badge).font(k.ty.small_medium).color(badge_fg))
            .child(trig_pill),
    );
    let mut when = Vec::new();
    let summary = if !job.trigger_summary.trim().is_empty() {
        job.trigger_summary.clone()
    } else {
        job.schedule.clone()
    };
    if !summary.is_empty() {
        when.push(summary);
    }
    if job.cooldown_seconds > 0 {
        when.push(format!("cooldown {}s", job.cooldown_seconds));
    }
    if job.enabled && !job.next_run.is_empty() {
        when.push(format!("next {}", short_time(&job.next_run)));
    } else if !job.last_run.is_empty() {
        when.push(format!("last {}", short_time(&job.last_run)));
    }
    if !when.is_empty() {
        card = card.child(text(when.join("  ·  ")).font(k.ty.small).color(c.text_muted).wrap());
    }
    if !job.prompt.is_empty() {
        card = card.child(text(job.prompt.clone()).font(k.ty.ui).color(c.text_base).wrap().max_lines(3));
    }
    if !job.last_error.is_empty() {
        card = card.child(text(job.last_error.clone()).font(k.ty.small).color(c.danger.fg).wrap().max_lines(3).selectable(true));
    }
    let (id1, id2, id3, id4, id_hist, id_hist2) = (job.id.clone(), job.id.clone(), job.id.clone(), job.id.clone(), job.id.clone(), job.id.clone());
    let enabled = job.enabled;
    let delivers_here = job.deliver.split(',').any(|d| d.trim().eq_ignore_ascii_case(hermes::DELIVER_HERE));
    let confirming = s.confirm_delete.as_deref() == Some(job.id.as_str());
    let hist_label = if runs.is_empty() { "History".to_owned() } else { format!("History ({})", runs.len()) };
    let mut actions = row().gap(6.0).pt(4.0).center_y().flex_wrap().child(
        Button::new(hist_label)
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .help("Open run history")
            .on_press(move |s: &mut State| {
                s.cron_history_job = Some(id_hist.clone());
                s.cron_history_date = CronHistoryDate::All;
            })
            .build(k)
            .key(format!("cron-history/{}", job.id)),
    ).child(
        Button::new("Run now")
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .help("Run it once now, delivering as configured")
            .on_press(move |s: &mut State| s.h.cron_run(&id1))
            .build(k),
    );
    if job.trigger_type == "webhook" && !job.webhook_url.is_empty() {
        let hook_url = full_webhook_url(&s.cfg, job);
        actions = actions.child(
            Button::new("Copy hook URL")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .help("Copy the webhook endpoint URL with secret")
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(hook_url.clone());
                    s.show_toast("Copied webhook URL", false);
                })
                .build(k)
                .key(format!("copy-hook/{}", job.id)),
        );
    }
    actions = actions
        .child(
            Button::new(if enabled { "Pause" } else { "Resume" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| s.h.cron_act(if enabled { "pause" } else { "resume" }, &id2))
                .build(k),
        );
    if !delivers_here {
        actions = actions.child(
            Button::new("Deliver here")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .help("Send its results to Gyr as a notification, instead")
                .on_press(move |s: &mut State| s.h.cron_deliver_here(&id4))
                .build(k),
        );
    }
    actions = actions
        .child(
            Button::new(if confirming { "Delete for good?" } else { "Delete" })
                .variant(if confirming { ButtonVariant::Danger } else { ButtonVariant::GhostMuted })
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| {
                    if s.confirm_delete.as_deref() == Some(id3.as_str()) {
                        s.confirm_delete = None;
                        s.h.cron_act("remove", &id3);
                    } else {
                        s.confirm_delete = Some(id3.clone());
                    }
                })
                .build(k),
        );
    if busy {
        actions = actions.child(rune_kit::Spinner::new().build(k));
    }
    let _ = id_hist2;
    card.child(actions)
}

fn cron_history_matches_date(started_at: f64, filter: CronHistoryDate) -> bool {
    use chrono::{Local, TimeZone};
    if filter == CronHistoryDate::All {
        return true;
    }
    if started_at <= 0.0 {
        return false;
    }
    let Some(at) = Local.timestamp_opt(started_at as i64, 0).single() else { return false };
    let now = Local::now();
    match filter {
        CronHistoryDate::All => true,
        CronHistoryDate::Today => at.date_naive() == now.date_naive(),
        CronHistoryDate::Last7Days => (now.date_naive() - at.date_naive()).num_days() <= 7,
        CronHistoryDate::Last30Days => (now.date_naive() - at.date_naive()).num_days() <= 30,
    }
}

fn cron_history_page(s: &State, k: &Kit) -> Option<El> {
    let job_id = s.cron_history_job.as_deref()?;
    let job = s.h.cron.jobs.iter().find(|j| j.id == job_id)?;
    let c = &k.c;
    let title = if job.name.trim().is_empty() { job.id.clone() } else { job.name.clone() };

    let all_runs: Vec<&hermes::SessionRow> = s
        .h
        .sessions
        .iter()
        .chain(s.h.archived_sessions.iter())
        .filter(|r| is_cron(r) && !is_empty_chat(s, r) && run_of(r, job))
        .collect();
    let total = all_runs.len();
    let filtered: Vec<&hermes::SessionRow> = all_runs
        .into_iter()
        .filter(|r| cron_history_matches_date(r.started_at, s.cron_history_date))
        .collect();
    let shown = filtered.len();

    let date_idx = match s.cron_history_date {
        CronHistoryDate::All => 0,
        CronHistoryDate::Today => 1,
        CronHistoryDate::Last7Days => 2,
        CronHistoryDate::Last30Days => 3,
    };
    let date_bar = SegmentedControl::new(&["All", "Today", "7 days", "30 days"], Some(date_idx))
        .label("Date")
        .width(None)
        .on_pick(|s: &mut State, i, _| {
            s.cron_history_date = match i {
                1 => CronHistoryDate::Today,
                2 => CronHistoryDate::Last7Days,
                3 => CronHistoryDate::Last30Days,
                _ => CronHistoryDate::All,
            };
        })
        .build(k)
        .key("cron-history-date");

    let mut list = col().w_full().gap(6.0);
    if filtered.is_empty() {
        list = list.child(
            col()
                .w_full()
                .items_center()
                .py(40.0)
                .child(text("No runs in this date range").font(k.ty.body).color(c.text_muted)),
        );
    } else {
        for r in &filtered {
            let when_label = Some(when(r.started_at))
                .filter(|w| !w.is_empty())
                .unwrap_or_else(|| "Run".into());
            let preview = r.preview.trim();
            let id = r.id.clone();
            let unread = s.h.chats.get(&r.id).is_some_and(|ch| ch.unread);
            let mut head = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(text(when_label).font(k.ty.ui_medium).color(c.text_base));
            if unread {
                head = head.child(el().size(6.0, 6.0).radius(3.0).fill(c.info.icon));
            }
            let mut item = col().w_full().gap(2.0).child(head);
            if !preview.is_empty() {
                item = item.child(text(preview.to_owned()).font(k.ty.small).color(c.text_muted).wrap().max_lines(2));
            }
            list = list.child(
                el()
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .radius(8.0)
                    .fill(c.layer_01)
                    .hover(c.layer_02)
                    .on_press(move |s: &mut State| {
                        s.cron_history_job = None;
                        s.open(Some(id.clone()));
                    })
                    .child(item)
                    .key(format!("cron-hist-run/{}", r.id)),
            );
        }
    }

    let body = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(10.0)
        .child(text(title).font(k.ty.body_medium).color(c.text_base).truncate())
        .child(date_bar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        );

    let footer = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(format!("{shown} of {total} runs")).font(k.ty.small).color(c.text_faint).grow(1.0))
        .child(
            Button::new("Close")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| s.cron_history_job = None)
                .build(k)
                .key("cron-history-close"),
        );

    Some(detail_panel("cron-history", body, footer))
}

/// Keep secondary views inside the split pane so the navigation stays usable.
fn detail_panel(key: &'static str, body: El, footer: El) -> El {
    col().key(key).w_full().h_full().min_h(0.0).items_center().padding(16.0)
        .child(col().w_full().max_w(800.0).h_full().min_h(0.0).gap(16.0)
            .child(body)
            .child(footer))
}

// ------------------------------------------------------------------------------------ projects

fn projects_page(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let pr = &s.h.projects;
    let count = pr.list.len();
    let mut body = col().w_full().gap(14.0).max_w(780.0)
        .px(if s.narrow.get() { 12.0 } else { 24.0 }).py(20.0);

    let head = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(text(if count == 1 { "1 project".into() } else { format!("{count} projects") }).font(k.ty.small_medium).color(c.text_muted).grow(1.0).shrink().truncate())
        .child(
            Button::new(if pr.show_archived { "Hide archived" } else { "Show archived" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| {
                    s.h.projects.show_archived = !s.h.projects.show_archived;
                    s.h.projects_refresh();
                })
                .build(k),
        )
        .child(
            Button::new("Refresh")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| s.h.projects_refresh())
                .build(k),
        );
    body = body.child(head.key("projects-head"));
    if let Some(inbox) = goals::inbox(s,k) { body = body.child(inbox.key("goal-inbox")); }

    if let Some(ref e) = pr.error {
        body = body.child(text(e.clone()).font(k.ty.small).color(c.danger.fg).wrap().selectable(true).key("projects-error"));
    }

    if pr.loading && pr.list.is_empty() {
        body = body.child(row().w_full().center().py(40.0).child(rune_kit::Spinner::new().build(k)).key("projects-loading"));
    } else if pr.list.is_empty() {
        body = body.child(
            col()
                .w_full()
                .items_center()
                .pt(80.0)
                .gap(8.0)
                .child(text("No projects yet").font(k.ty.body).color(c.text_muted))
                .child(
                    text("Start a project from any conversation or create one from the server.")
                        .font(k.ty.small)
                        .color(c.text_faint),
                )
                .key("projects-empty"),
        );
    } else {
        for p in &pr.list {
            let is_arch = p.archived;
            let pid_chat = p.id.clone();
            let managing = s.managing_project.as_ref() == Some(&p.id);
            let pid = p.id.clone();
            let status_label = if p.archived {
                "archived".to_owned()
            } else {
                p.status.clone()
            };

            let mut card = col()
                .w_full()
                .gap(8.0)
                .px(14.0)
                .py(14.0)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .clip_rounded(10.0);

            let top = row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(rune::icon(&FOLDER, 17.0).color(c.icon_accent))
                .child(text(p.name.clone()).font(k.ty.body_medium).color(c.text_base).grow(1.0).shrink().wrap())
                .child(text(status_label).font(k.ty.small).color(c.text_muted))
                .child(
                    Button::new(if managing { "Done" } else { "Manage" })
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |s: &mut State| {
                            s.managing_project = (!managing).then(|| pid.clone());
                        })
                        .build(k)
                        .key(format!("manage-project/{}", p.id)),
                );
            card = card.child(top);
            if !p.description.is_empty() {
                card = card.child(text(p.description.clone()).font(k.ty.ui).color(c.text_muted).wrap().selectable(true));
            }
            if managing && !p.folder.is_empty() {
                card = card.child(text(p.folder.clone()).font(k.ty.small).color(c.text_faint).wrap().selectable(true));
            }
            if p.board.is_object() {
                card = card.child(goals::panel(s,k,p));
            }
            let mut convs = col().w_full().gap(2.0).pt(4.0);
            convs = convs.child(row().w_full().center_y()
                .child(text(format!("Conversations ({})", p.session_ids.len())).font(k.ty.small_medium).color(c.text_muted).grow(1.0))
                .child(
                    Button::new("+ New chat")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |s: &mut State| {
                            s.h.project_create_session(&pid_chat, None);
                            s.page = Page::Chat;
                        })
                        .build(k),
                )
            );
            if managing {
                let mut actions = row().w_full().items_center().flex_wrap().gap(6.0);
                for (label, status) in [("Active", "active"), ("Paused", "paused"), ("Completed", "completed")] {
                    let id = p.id.clone();
                    let selected = !is_arch && p.status == status;
                    actions = actions.child(
                        Button::new(label)
                            .variant(if selected { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut State| {
                                let unarchive = (status == "active").then_some(false);
                                s.h.project_update(&id, None, None, Some(status), unarchive);
                            })
                            .build(k),
                    );
                }
                let id = p.id.clone();
                let archive = Button::new(if is_arch { "Unarchive" } else { "Archive" })
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut State| s.h.project_update(&id, None, None, None, Some(!is_arch)))
                    .build(k);
                card = card.child(actions.child(archive));
            }

            for sid in &p.session_ids {
                let sid_open = sid.clone();
                let sid_rm = sid.clone();
                let pid_rm = p.id.clone();
                let title = s.h.row(sid).map(|r| r.display_title().to_owned()).unwrap_or_else(|| sid.clone());
                let open = SidebarRow::new(title)
                    .height(SHORT_ROW)
                    .on_select(move |s: &mut State, _| s.open(Some(sid_open.clone())))
                    .build(k);
                let mut line = row().w_full().center_y().gap(6.0)
                    .child(col().grow(1.0).min_w(0.0).child(open));
                if managing {
                    line = line.child(
                        Button::new("Remove")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut State| s.h.project_remove_session(&pid_rm, &sid_rm))
                            .build(k),
                    );
                }
                convs = convs.child(line.key(format!("project-chat/{}/{sid}", p.id)));
            }
            card = card.child(convs);
            body = body.child(card.key(format!("project-{}", p.id)));
        }
    }

    col().key("projects-body").w_full().h_full().min_h(0.0).items_center()
        .scroll(ScrollSpec { stick_bottom: false }).child(body)
}

// ------------------------------------------------------------------------------------ skills

/// How the Skills page groups its cards.
#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum SkillGroup {
    #[default]
    Category,
    Source,
    None,
}

/// Which skills the Skills page shows.
#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum SkillStatus {
    #[default]
    All,
    On,
    Off,
}

/// Where a skill came from, as a group title.
fn skill_source(x: &hermes::Skill) -> &'static str {
    match x.provenance.as_str() {
        "hub" => "From the Skills Hub",
        "external" => "External",
        "agent" => "Made by Gyr",
        _ => "Bundled with Gyr",
    }
}

/// `software-development` → `Software development`.
fn skill_category(cat: &str) -> String {
    if cat.trim().is_empty() {
        return "Other".into();
    }
    let mut t = cat.replace(['-', '_'], " ");
    if let Some(first) = t.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    t
}

/// How well a skill matches the search (`None`: not at all). Every word must match somewhere;
/// a word in the name counts most, then the category, then the description.
fn skill_score(x: &hermes::Skill, words: &[String]) -> Option<u32> {
    let (name, cat, desc) = (x.name.to_lowercase(), x.category.to_lowercase(), x.description.to_lowercase());
    let mut score = 0;
    for w in words {
        score += if name.starts_with(w.as_str()) {
            8
        } else if name.contains(w.as_str()) {
            6
        } else if cat.contains(w.as_str()) {
            3
        } else if desc.contains(w.as_str()) {
            1
        } else {
            return None;
        };
    }
    Some(score)
}

fn skills_page(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let sk = &s.h.skills;
    let side = if s.narrow.get() { 12.0 } else { 24.0 };
    let mut body = col().w_full().max_w(980.0).gap(12.0).px(side).py(20.0);

    let on = sk.list.iter().filter(|x| x.enabled).count();
    let blurb = if sk.list.is_empty() {
        "Instructions Gyr loads when a task calls for them. Changes apply to new chats.".to_owned()
    } else {
        format!("{on} of {} enabled. Gyr loads a skill when a task calls for it; changes apply to new chats.", sk.list.len())
    };
    let head = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(text(blurb).font(k.ty.small).color(c.text_muted).grow(1.0).shrink().wrap())
        .child(Button::new("Refresh").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.h.skills_refresh()).build(k));
    body = body.child(head.key("skills-head"));
    body = body.child(
        TextInput::new(&s.skill_filter)
            .placeholder("Search skills by name, category or what they do")
            .width(None)
            .leading_icon(&rune_kit::glyphs::SEARCH)
            .clear_button()
            .on_edit(|s: &mut State| &mut s.skill_filter)
            .build(k)
            .key("skills-filter"),
    );
    let off = sk.list.len() - on;
    let status = SegmentedControl::new(&[format!("All {}", sk.list.len()), format!("On {on}"), format!("Off {off}")], Some(s.skill_status as usize))
        .label("Show")
        .on_pick(|s: &mut State, i, _| s.skill_status = [SkillStatus::All, SkillStatus::On, SkillStatus::Off][i.min(2)])
        .build(k);
    let group = SegmentedControl::new(&["Category", "Source", "None"], Some(s.skill_group as usize))
        .label("Group by")
        .on_pick(|s: &mut State, i, _| s.skill_group = [SkillGroup::Category, SkillGroup::Source, SkillGroup::None][i.min(2)])
        .build(k);
    body = body.child(
        row()
            .w_full()
            .gap(12.0)
            .flex_wrap()
            .center_y()
            .child(row().gap(6.0).center_y().child(text("Show").font(k.ty.small).color(c.text_faint)).child(status))
            .child(row().gap(6.0).center_y().child(text("Group by").font(k.ty.small).color(c.text_faint)).child(group))
            .key("skills-controls"),
    );
    if let Some(e) = &sk.error {
        body = body.child(text(e.clone()).font(k.ty.small).color(c.danger.fg).wrap().selectable(true).key("skills-error"));
    }
    if !sk.loaded {
        body = body.child(row().w_full().center().py(40.0).child(rune_kit::Spinner::new().build(k)).key("skills-loading"));
    } else if sk.list.is_empty() && sk.error.is_none() {
        body = body.child(col().w_full().items_center().pt(80.0).child(text("No skills installed").font(k.ty.body).color(c.text_muted)).key("skills-empty"));
    }

    // The matches, best first while searching (alphabetical otherwise, as the backend's list is).
    let words: Vec<String> = s.skill_filter.text.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let mut shown: Vec<(u32, &hermes::Skill)> = sk
        .list
        .iter()
        .filter(|x| match s.skill_status {
            SkillStatus::All => true,
            SkillStatus::On => x.enabled,
            SkillStatus::Off => !x.enabled,
        })
        .filter_map(|x| skill_score(x, &words).map(|sc| (sc, x)))
        .collect();
    shown.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    if sk.loaded && !sk.list.is_empty() && shown.is_empty() {
        body = body.child(text("No matching skills").font(k.ty.small).color(c.text_faint).px(4.0).py(8.0).key("skills-none"));
    }

    // Groups in order of their best match while searching, else alphabetically ("Other" last).
    let title_of = |x: &hermes::Skill| match s.skill_group {
        SkillGroup::Category => skill_category(&x.category),
        SkillGroup::Source => skill_source(x).to_owned(),
        SkillGroup::None => String::new(),
    };
    let mut groups: Vec<(String, Vec<&hermes::Skill>)> = Vec::new();
    for (_, x) in &shown {
        let t = title_of(x);
        match groups.iter_mut().find(|(g, _)| *g == t) {
            Some((_, v)) => v.push(x),
            None => groups.push((t, vec![x])),
        }
    }
    if words.is_empty() {
        groups.sort_by(|a, b| (a.0 == "Other", &a.0).cmp(&(b.0 == "Other", &b.0)));
    }
    let searching = !words.is_empty();
    for (title, skills) in groups {
        let grid_key = format!("grid/{title}");
        if !title.is_empty() {
            // Collapsible; a search shows every group open.
            let collapsed = !searching && s.skill_collapsed.contains(&title);
            let on = skills.iter().filter(|x| x.enabled).count();
            let t = title.clone();
            let chevron = if collapsed { &rune_kit::glyphs::CHEVRON_RIGHT } else { &rune_kit::glyphs::CHEVRON_DOWN };
            body = body.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .pt(8.0)
                    .child(IconButton::new(chevron).label(if collapsed { "Expand" } else { "Collapse" }).variant(IconButtonVariant::Ghost).on_press(move |s: &mut State| {
                        if !s.skill_collapsed.remove(&t) {
                            s.skill_collapsed.insert(t.clone());
                        }
                    }).build(k))
                    .child(text(title.clone()).font(k.ty.ui_medium).color(c.text_base).shrink().truncate())
                    .child(text(format!("{on} of {} on", skills.len())).font(k.ty.small).color(c.text_faint))
                    .key(format!("group/{title}")),
            );
            if collapsed {
                continue;
            }
        }
        let mut grid = col().w_full().auto_fill_columns(260.0).gap(10.0);
        for x in skills {
            grid = grid.child(skill_card(s, x, k).key(format!("skill/{}", x.name)));
        }
        body = body.child(grid.key(grid_key));
    }
    col().w_full().h_full().min_h(0.0).items_center().scroll(ScrollSpec { stick_bottom: false }).child(body)
}

fn skill_card(s: &State, x: &hermes::Skill, k: &Kit) -> El {
    let c = &k.c;
    let busy = s.h.skills.busy.contains(&x.name);
    let (n, on) = (x.name.clone(), x.enabled);
    let mut toggle = row().gap(6.0).center_y();
    if busy {
        toggle = toggle.child(rune_kit::Spinner::new().build(k));
    }
    toggle = toggle.child(Switch::new(on).label(format!("Enable {}", x.name)).hide_label().on_toggle(move |s: &mut State| s.h.skill_toggle(&n, !on)).build(k));
    let top = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(x.name.clone()).font(k.ty.ui_medium).color(if on { c.text_base } else { c.text_muted }).truncate().shrink().grow(1.0))
        .child(toggle);
    let mut card = col().w_full().h_full().gap(6.0).padding(12.0).radius(10.0).fill(if on { c.layer_01 } else { c.bg_deep }).border(1.0, c.border_base).child(top);
    card = card.child(
        text(if x.description.is_empty() { "No description".to_owned() } else { x.description.clone() })
            .font(k.ty.small)
            .color(if on { c.text_muted } else { c.text_faint })
            .wrap()
            .max_lines(3)
            .grow(1.0),
    );
    // What it is, at a glance: its category (when grouped otherwise), where it came from, use.
    let mut meta = Vec::new();
    if s.skill_group != SkillGroup::Category && !x.category.is_empty() {
        meta.push(skill_category(&x.category));
    }
    if s.skill_group != SkillGroup::Source && x.provenance != "bundled" && !x.provenance.is_empty() {
        meta.push(skill_source(x).to_owned());
    }
    if x.usage > 0 {
        meta.push(if x.usage == 1 { "Used once".to_owned() } else { format!("Used {} times", x.usage) });
    }
    if !meta.is_empty() {
        card = card.child(text(meta.join("  ·  ")).font(k.ty.small).color(c.text_faint).truncate());
    }
    card
}

fn cron_form(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let f = &s.cron_form;
    let label = |t: &str| text(t.to_owned()).font(k.ty.small_medium).color(c.text_muted);
    let ready = f.is_ready() && s.h.conn == Conn::Connected && !s.h.cron.adding;

    let mut triggers = row().w_full().gap(6.0).flex_wrap().key("cron-triggers");
    for &kind in TriggerKind::ALL {
        let active = f.trigger == kind;
        triggers = triggers.child(
            Button::new(kind.label())
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Neutral })
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| s.cron_form.trigger = kind)
                .build(k)
                .key(format!("trigger-{}", kind.as_str())),
        );
    }

    let mut form = card(k)
        .gap(6.0)
        .child(text("New automation").font(k.ty.ui_medium).color(c.text_base))
        .child(label("Trigger"))
        .child(triggers)
        .child(label("Name").pt(4.0))
        .child(TextInput::new(&f.name).placeholder("Morning briefing").width(None).on_edit(|s: &mut State| &mut s.cron_form.name).build(k).key("cron-name"));

    let trigger_fields = match f.trigger {
        TriggerKind::Schedule => col().w_full().gap(6.0)
                .child(label("Schedule").pt(4.0))
                .child(
                    TextInput::new(&f.schedule)
                        .placeholder("0 9 * * *  ·  2027-01-25T09:00:00-03:00")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.schedule)
                        .build(k)
                        .key("cron-schedule"),
                )
                .child(label("Pre-check command (optional)").pt(4.0))
                .child(
                    TextInput::new(&f.check_cmd)
                        .placeholder("Only wake Gyr when this command prints output")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.check_cmd)
                        .build(k)
                        .key("cron-check-cmd"),
                ),
        TriggerKind::Webhook => col().w_full().gap(6.0)
                .child(label("Hook path name (optional)").pt(4.0))
                .child(
                    TextInput::new(&f.webhook_slug)
                        .placeholder("github-pr")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.webhook_slug)
                        .build(k)
                        .key("webhook-slug"),
                )
                .child(label("Payload filter (optional)").pt(4.0))
                .child(
                    TextInput::new(&f.webhook_filter)
                        .placeholder("action=opened")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.webhook_filter)
                        .build(k)
                        .key("webhook-filter"),
                ),
        TriggerKind::HttpWatch => {
            let mode = SegmentedControl::new(&["Auto", "RSS / Atom", "Page hash"], Some(f.http_mode))
                .label("Mode")
                .on_pick(|s: &mut State, i, _| s.cron_form.http_mode = i.min(2))
                .build(k)
                .key("http-mode");
            col().w_full().gap(6.0)
                .child(label("URL").pt(4.0))
                .child(
                    TextInput::new(&f.http_url)
                        .placeholder("https://example.com/feed.xml")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.http_url)
                        .build(k)
                        .key("http-url"),
                )
                .child(label("Check every (seconds)").pt(4.0))
                .child(
                    TextInput::new(&f.http_interval)
                        .placeholder("900")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.http_interval)
                        .build(k)
                        .key("http-interval"),
                )
                .child(label("Mode").pt(4.0))
                .child(mode)
        }
        TriggerKind::FileWatch => col().w_full().gap(6.0)
                .child(label("Folder or file path").pt(4.0))
                .child(
                    TextInput::new(&f.file_path)
                        .placeholder("/home/admin/Downloads")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.file_path)
                        .build(k)
                        .key("file-path"),
                )
                .child(label("File extensions (optional)").pt(4.0))
                .child(
                    TextInput::new(&f.file_extensions)
                        .placeholder(".pdf, .csv")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.file_extensions)
                        .build(k)
                        .key("file-extensions"),
                ),
        TriggerKind::CommandWatch => {
            let match_mode = SegmentedControl::new(&["Has output", "Non-zero exit", "Changed"], Some(f.cmd_match))
                .label("Wake when")
                .on_pick(|s: &mut State, i, _| s.cron_form.cmd_match = i.min(2))
                .build(k)
                .key("cmd-match");
            col().w_full().gap(6.0)
                .child(label("Command").pt(4.0))
                .child(
                    TextInput::new(&f.cmd_command)
                        .placeholder("df -h /")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.cmd_command)
                        .build(k)
                        .key("cmd-command"),
                )
                .child(label("Check every (seconds)").pt(4.0))
                .child(
                    TextInput::new(&f.cmd_interval)
                        .placeholder("300")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.cmd_interval)
                        .build(k)
                        .key("cmd-interval"),
                )
                .child(label("Wake when").pt(4.0))
                .child(match_mode)
        }
        TriggerKind::Event => {
            let event_pick = SegmentedControl::new(&["Server started", "Job failed", "Job succeeded", "Chat finished"], Some(f.event_kind))
                .label("Event")
                .on_pick(|s: &mut State, i, _| s.cron_form.event_kind = i.min(3))
                .build(k)
                .key("event-kind");
            col().w_full().gap(6.0).child(label("Event").pt(4.0)).child(event_pick)
        }
        TriggerKind::Email => col().w_full().gap(6.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            col()
                                .grow(1.0)
                                .gap(4.0)
                                .child(label("IMAP host"))
                                .child(
                                    TextInput::new(&f.email_host)
                                        .placeholder("imap.gmail.com")
                                        .width(None)
                                        .on_edit(|s: &mut State| &mut s.cron_form.email_host)
                                        .build(k)
                                        .key("email-host"),
                                ),
                        )
                        .child(
                            col()
                                .w(96.0)
                                .gap(4.0)
                                .child(label("Port"))
                                .child(
                                    TextInput::new(&f.email_port)
                                        .placeholder("993")
                                        .width(None)
                                        .on_edit(|s: &mut State| &mut s.cron_form.email_port)
                                        .build(k)
                                        .key("email-port"),
                                ),
                        ),
                )
                .child(label("Email / username").pt(4.0))
                .child(
                    TextInput::new(&f.email_username)
                        .placeholder("you@example.com")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.email_username)
                        .build(k)
                        .key("email-username"),
                )
                .child(label("App password").pt(4.0))
                .child(
                    TextInput::new(&f.email_password)
                        .placeholder("App password")
                        .secure()
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.email_password)
                        .build(k)
                        .key("email-password"),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            col()
                                .grow(1.0)
                                .gap(4.0)
                                .child(label("Mailbox"))
                                .child(
                                    TextInput::new(&f.email_mailbox)
                                        .placeholder("INBOX")
                                        .width(None)
                                        .on_edit(|s: &mut State| &mut s.cron_form.email_mailbox)
                                        .build(k)
                                        .key("email-mailbox"),
                                ),
                        )
                        .child(
                            col()
                                .w(160.0)
                                .gap(4.0)
                                .child(label("Check every (seconds)"))
                                .child(
                                    TextInput::new(&f.email_interval)
                                        .placeholder("300")
                                        .width(None)
                                        .on_edit(|s: &mut State| &mut s.cron_form.email_interval)
                                        .build(k)
                                        .key("email-interval"),
                                ),
                        ),
                )
                .child(label("From filter (optional)").pt(4.0))
                .child(
                    TextInput::new(&f.email_from)
                        .placeholder("alerts@example.com")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.email_from)
                        .build(k)
                        .key("email-from"),
                )
                .child(label("Subject filter (optional)").pt(4.0))
                .child(
                    TextInput::new(&f.email_subject)
                        .placeholder("Invoice")
                        .width(None)
                        .on_edit(|s: &mut State| &mut s.cron_form.email_subject)
                        .build(k)
                        .key("email-subject"),
                ),
    };

    form = form
        .child(trigger_fields.key(format!("cron-fields-{}", f.trigger.as_str())))
        .child(label("Prompt").pt(4.0))
        .child(
            TextArea::new(&f.prompt)
                .placeholder("What Gyr should do each time")
                .auto_grow(3, 10)
                .return_inserts_newline(true)
                .width(None)
                .on_edit(|s: &mut State| &mut s.cron_form.prompt)
                .build(k)
                .key("cron-prompt"),
        )
        .child(label("Cooldown (seconds, optional)").pt(4.0))
        .child(
            TextInput::new(&f.cooldown)
                .placeholder("60 — prevents repeated runs")
                .width(None)
                .on_edit(|s: &mut State| &mut s.cron_form.cooldown)
                .build(k)
                .key("cron-cooldown"),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .pt(6.0)
                .gap(8.0)
                .child(label("Notify on phone").grow(1.0))
                .child(
                    Switch::new(f.notify_phone)
                        .label("Notify on phone")
                        .hide_label()
                        .on_toggle(|s: &mut State| s.cron_form.notify_phone = !s.cron_form.notify_phone)
                        .build(k)
                        .key("cron-deliver-push"),
                ),
        );

    if let Some(e) = &s.h.cron.add_error {
        form = form.child(text(e.clone()).font(k.ty.small).color(c.danger.fg).wrap().selectable(true).key("cron-form-error"));
    }
    let create = Button::new(if s.h.cron.adding { "Creating…" } else { "Create" }).variant(ButtonVariant::Contrast).control_size(ControlSize::Small);
    let create = if ready {
        create.on_press(|s: &mut State| {
            let req = s.cron_form.to_request();
            s.h.cron_add_automation(req);
        })
    } else {
        create
    };
    form.child(
        row()
            .gap(8.0)
            .pt(6.0)
            .child(create.build(k).key("cron-create"))
            .child(Button::new("Cancel").variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(|s: &mut State| s.cron_form = CronForm { seen: s.cron_form.seen, ..Default::default() }).build(k).key("cron-cancel"))
            .key("cron-actions"),
    )
}

// ------------------------------------------------------------------------------------ settings

fn settings_page(s: &State, k: &Kit) -> El {
    let narrow = s.narrow.get();
    let show_push = s.h.can_push() && s.h.conn == Conn::Connected;
    let connection = settings_section(k, "Connection", connection_section(s, k));
    let appearance = settings_section(k, "Appearance", appearance_section(s, k));
    let models = settings_section(k, "Models and providers", models_section(s, k));
    let mut content = col().w_full().max_w(680.0).gap(20.0);
    // Put setup first until connected. Once online, everyday preferences come first.
    content = if s.h.conn == Conn::Connected {
        content.child(appearance).child(models).child(connection)
    } else {
        content.child(connection).child(appearance).child(models)
    };
    if show_push {
        content = content.child(settings_section(k, "Notifications", notifications_section(s, k)));
    }

    let (px, py) = if narrow { (14.0, 16.0) } else { (24.0, 20.0) };
    // Scrolls: on a phone the form outgrows the screen, more so above the soft keyboard.
    col()
        .key("settings-body")
        .w_full()
        .h_full()
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(col().w_full().items_center().px(px).py(py).child(content))
}

/// A settings category: its heading over a card holding `body`.
fn settings_section(k: &Kit, title: &str, body: El) -> El {
    let c = &k.c;
    col()
        .w_full()
        .gap(8.0)
        .child(text(title.to_owned()).font(k.ty.ui_medium).color(c.text_base).px(2.0))
        .child(col().w_full().gap(8.0).padding(16.0).radius(10.0).fill(c.layer_01).border(1.0, c.border_base).child(body))
}

/// Compact Settings summary card for chat model visibility; opens the searchable panel.
fn models_section(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let m = &s.h.models;
    let total_models: usize = m.providers.iter().map(|p| p.models.len()).sum();
    let visible_models: usize = s.cfg.visible_providers(&m.providers).iter().map(|p| p.models.len()).sum();

    let summary = col()
        .w_full()
        .gap(2.0)
        .child(
            text("Choose which providers and models appear in the chat model picker.")
                .font(k.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .children((m.loaded && total_models > 0).then(|| {
            let count = if visible_models == total_models {
                format!("{total_models} models shown across {} providers", m.providers.len())
            } else {
                format!("{visible_models} of {total_models} models shown across {} providers", m.providers.len())
            };
            text(count).font(k.ty.small).color(c.text_faint)
        }));

    let mut body = col().w_full().gap(12.0).child(summary);

    if s.h.conn != Conn::Connected && !m.loaded {
        return body.child(
            text("Connect to Gyr to choose which providers and models are shown.")
                .font(k.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
    }
    if let Some(e) = &m.error {
        return body
            .child(text(format!("Couldn't load the models: {e}")).font(k.ty.small).color(c.danger.fg).wrap().selectable(true))
            .child(
                row().gap(8.0).child(
                    Button::new("Try again")
                        .variant(ButtonVariant::Neutral)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut State| s.h.load_models())
                        .build(k)
                        .key("models-retry"),
                ),
            );
    }
    if m.loading || !m.loaded {
        return body.child(
            row()
                .gap(8.0)
                .center_y()
                .py(6.0)
                .child(rune_kit::Spinner::new().build(k))
                .child(text("Loading models…").font(k.ty.small).color(c.text_faint)),
        );
    }
    if m.providers.is_empty() {
        return body
            .child(
                text("No providers are set up on this Gyr server yet.")
                    .font(k.ty.small)
                    .color(c.text_faint)
                    .wrap(),
            )
            .child(
                row().gap(8.0).child(
                    Button::new("Add a provider…")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut State| s.open_providers_page())
                        .build(k)
                        .key("models-providers"),
                ),
            );
    }

    let mut pills = row().w_full().gap(6.0).flex_wrap();
    for p in &m.providers {
        let pname = if p.name.is_empty() { p.slug.clone() } else { p.name.clone() };
        let visible_in_prov = p.models.iter().filter(|model| s.cfg.is_model_visible(&p.slug, model)).count();
        let slug = p.slug.clone();
        pills = pills.child(
            Button::new(format!("{pname} {visible_in_prov}/{}", p.models.len()))
                .variant(if visible_in_prov > 0 { ButtonVariant::Neutral } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| s.open_models_page(Some(slug.clone())))
                .build(k)
                .key(format!("models-pill-{}", p.slug)),
        );
    }
    body = body.child(pills);

    let mut actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            Button::new("Manage models…")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| s.open_models_page(None))
                .build(k)
                .key("models-manage"),
        )
        .child(
            Button::new("Providers")
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| s.open_providers_page())
                .build(k)
                .key("models-providers"),
        );
    if s.cfg.has_hidden_models() {
        actions = actions.child(
            Button::new("Show all")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| {
                    s.cfg.show_all_models();
                    s.save_config();
                })
                .build(k)
                .key("models-show-all"),
        );
    }
    body.child(actions)
}

/// Searchable model and provider management in the main pane.
fn models_page(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let m = &s.h.models;
    let total_models: usize = m.providers.iter().map(|p| p.models.len()).sum();
    let visible_models: usize = s.cfg.visible_providers(&m.providers).iter().map(|p| p.models.len()).sum();
    let configured_providers = if m.catalog.is_empty() {
        m.providers.len()
    } else {
        m.catalog.iter().filter(|p| p.configured).count()
    };

    let tab_bar = SegmentedControl::new(
        &[format!("Models ({visible_models})"), format!("Providers ({configured_providers})")],
        Some(usize::from(s.models_tab == ModelsTab::Providers)),
    )
    .label("View")
    .width(None)
    .on_pick(|s: &mut State, i, _| {
        s.models_tab = if i == 1 { ModelsTab::Providers } else { ModelsTab::Models };
        s.confirm_remove_provider = None;
        if s.models_tab == ModelsTab::Providers {
            s.provider_filter.focused = true;
            s.model_filter.focused = false;
        } else {
            s.model_filter.focused = true;
            s.provider_filter.focused = false;
        }
    })
    .build(k)
    .key("models-dialog-tab");

    let tab_content = match s.models_tab {
        ModelsTab::Models => models_tab_content(s, k, total_models, visible_models),
        ModelsTab::Providers => providers_tab_content(s, k),
    };

    let panel_body = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(10.0)
        .child(tab_bar)
        .child(tab_content);

    let footer_text = match s.models_tab {
        ModelsTab::Models => {
            if total_models == 0 {
                String::new()
            } else {
                format!("{visible_models} of {total_models} models shown")
            }
        }
        ModelsTab::Providers => format!("{configured_providers} providers connected"),
    };

    let mut footer = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(text(footer_text).font(k.ty.small).color(c.text_faint).grow(1.0).shrink().truncate());
    if s.models_tab == ModelsTab::Models && s.cfg.has_hidden_models() {
        footer = footer.child(
            Button::new("Show all")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| {
                    s.cfg.show_all_models();
                    s.save_config();
                })
                .build(k)
                .key("models-dialog-show-all"),
        );
    }
    footer = footer.child(
        Button::new("Done")
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press(|s: &mut State| s.close_detail())
            .build(k)
            .key("models-dialog-done"),
    );

    detail_panel("models-page", panel_body, footer)
}

fn models_tab_content(s: &State, k: &Kit, total_models: usize, visible_models: usize) -> El {
    let c = &k.c;
    let m = &s.h.models;

    let search = TextInput::new(&s.model_filter)
        .placeholder("Search models or providers…")
        .width(None)
        .leading_icon(&rune_kit::glyphs::SEARCH)
        .clear_button()
        .on_edit(|s: &mut State| &mut s.model_filter)
        .build(k)
        .key("models-search");

    let mut chips = row().w_full().gap(6.0).flex_wrap().child(
        Button::new(format!("All ({visible_models}/{total_models})"))
            .variant(if s.model_provider_filter.is_none() { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
            .control_size(ControlSize::Small)
            .on_press(|s: &mut State| s.model_provider_filter = None)
            .build(k)
            .key("models-filter-all"),
    );
    for p in &m.providers {
        let pname = if p.name.is_empty() { p.slug.clone() } else { p.name.clone() };
        let visible_in_prov = p.models.iter().filter(|model| s.cfg.is_model_visible(&p.slug, model)).count();
        let active = s.model_provider_filter.as_deref() == Some(p.slug.as_str());
        let slug = p.slug.clone();
        chips = chips.child(
            Button::new(format!("{pname} ({visible_in_prov}/{})", p.models.len()))
                .variant(if active { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| {
                    if s.model_provider_filter.as_deref() == Some(slug.as_str()) {
                        s.model_provider_filter = None;
                    } else {
                        s.model_provider_filter = Some(slug.clone());
                    }
                })
                .build(k)
                .key(format!("models-filter-{}", p.slug)),
        );
    }

    let words: Vec<String> = s.model_filter.text.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let searching = !words.is_empty();

    let mut list = col().w_full().gap(10.0);
    let mut rendered_groups = 0usize;

    if let Some(e) = &m.error {
        list = list
            .child(text(format!("Couldn't load the models: {e}")).font(k.ty.small).color(c.danger.fg).wrap().selectable(true))
            .child(
                Button::new("Try again")
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut State| s.h.load_models())
                    .build(k)
                    .key("models-dialog-retry"),
            );
    } else if m.loading || !m.loaded {
        list = list.child(
            row()
                .gap(8.0)
                .center_y()
                .py(12.0)
                .child(rune_kit::Spinner::new().build(k))
                .child(text("Loading models…").font(k.ty.small).color(c.text_faint)),
        );
    } else if m.providers.is_empty() {
        list = list.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .py(12.0)
                .child(text("No providers connected yet.").font(k.ty.small).color(c.text_faint).grow(1.0))
                .child(
                    Button::new("Add a provider")
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut State| s.models_tab = ModelsTab::Providers)
                        .build(k)
                        .key("models-empty-add-provider"),
                ),
        );
    } else {
        for p in &m.providers {
            if let Some(filter_slug) = &s.model_provider_filter
                && *filter_slug != p.slug
            {
                continue;
            }
            let pname = if p.name.is_empty() { p.slug.clone() } else { p.name.clone() };
            let pname_l = pname.to_lowercase();
            let pslug_l = p.slug.to_lowercase();
            let matching_models: Vec<&String> = p
                .models
                .iter()
                .filter(|model| {
                    if !searching {
                        return true;
                    }
                    let ml = model.to_lowercase();
                    words.iter().all(|w| ml.contains(w) || pname_l.contains(w) || pslug_l.contains(w))
                })
                .collect();
            if searching && matching_models.is_empty() {
                continue;
            }

            let visible_in_prov = p.models.iter().filter(|model| s.cfg.is_model_visible(&p.slug, model)).count();
            let prov_on = if p.models.is_empty() {
                s.cfg.is_provider_visible(&p.slug)
            } else {
                visible_in_prov > 0
            };
            let slug_toggle = p.slug.clone();

            let mut heading = row()
                .grow(1.0)
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(
                    text(pname.clone())
                        .font(k.ty.ui_medium)
                        .color(if prov_on { c.text_base } else { c.text_faint })
                        .truncate()
                        .shrink(),
                );
            if !p.slug.is_empty() && p.slug != pname {
                heading = heading.child(text(p.slug.clone()).font(k.ty.mono).color(c.text_faint).truncate().shrink());
            }
            if !p.models.is_empty() {
                heading = heading.child(
                    text(format!("{visible_in_prov}/{}", p.models.len()))
                        .font(k.ty.small)
                        .color(c.text_faint),
                );
            }

            let prov_row = row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(heading)
                .child(
                    Switch::new(prov_on)
                        .label(format!("Show {pname}"))
                        .hide_label()
                        .on_toggle(move |s: &mut State| {
                            s.cfg.set_provider_visible(&slug_toggle, !prov_on);
                            s.save_config();
                        })
                        .build(k)
                        .key(format!("provider-toggle-{}", p.slug)),
                );

            let mut group = col().w_full().gap(6.0);
            if rendered_groups > 0 {
                group = group.child(el().w_full().h(1.0).fill(c.border_base)).pt(4.0);
            }
            group = group.child(prov_row);

            if !matching_models.is_empty() {
                let mut models_col = col().w_full().pl(16.0).gap(4.0);
                for model in matching_models {
                    let effective_on = s.cfg.is_model_visible(&p.slug, model);
                    let (slug2, model2) = (p.slug.clone(), model.clone());
                    let mrow = row()
                        .w_full()
                        .gap(12.0)
                        .center_y()
                        .py(2.0)
                        .child(
                            text(model.clone())
                                .font(k.ty.small)
                                .color(if effective_on { c.text_base } else { c.text_faint })
                                .truncate()
                                .shrink()
                                .grow(1.0),
                        )
                        .child(
                            Switch::new(effective_on)
                                .label(format!("Show {model}"))
                                .hide_label()
                                .on_toggle(move |s: &mut State| {
                                    s.cfg.set_model_visible(&slug2, &model2, !effective_on);
                                    s.save_config();
                                })
                                .build(k)
                                .key(format!("model-toggle-{}-{model}", p.slug)),
                        );
                    models_col = models_col.child(mrow);
                }
                group = group.child(models_col);
            }
            list = list.child(group.key(format!("settings-provider-{}", p.slug)));
            rendered_groups += 1;
        }

        if rendered_groups == 0 {
            list = list.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .py(12.0)
                    .child(text("No matching models").font(k.ty.small).color(c.text_faint).grow(1.0))
                    .child(
                        Button::new("Clear filters")
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut State| {
                                s.model_filter = TextEdit::new("");
                                s.model_provider_filter = None;
                            })
                            .build(k)
                            .key("models-clear-filters"),
                    ),
            );
        }
    }

    let scroll_list = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list);

    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(10.0)
        .child(search)
        .child(chips)
        .child(el().w_full().h(1.0).fill(c.border_base))
        .child(scroll_list)
}

fn provider_login_content(s: &State, k: &Kit, login: &hermes::ProviderLogin) -> El {
    let c = &k.c;
    let mut form = col().w_full().gap(12.0)
        .child(text("Sign in with ChatGPT").font(k.ty.ui_medium).color(c.text_base));
    if login.cancelling || login.submitted || login.url.is_none() {
        let status = if login.cancelling { "Cancelling…" } else if login.submitted { "Finishing sign-in…" } else { "Preparing sign-in…" };
        form = form.child(row().gap(8.0).center_y()
            .child(rune_kit::Spinner::new().build(k))
            .child(text(status).font(k.ty.small).color(c.text_muted)));
    } else if let Some(url) = login.url.clone() {
        let host = host_of(&s.cfg.url);
        form = form
            .child(text(format!("Approve access in your browser. Your ChatGPT plan will be connected to the Gyr server at {host}."))
                .font(k.ty.small).color(c.text_muted).wrap())
            .child(Button::new("Open browser")
                .variant(ButtonVariant::Contrast)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if tx.open_url(&url).is_err() {
                        s.h.toast("Couldn't open the sign-in page", true);
                    }
                }).build(k).key("provider-login-browser"))
            .child(text("If the browser can't reach localhost, copy the full address from the address bar and paste it here.")
                .font(k.ty.small).color(c.text_muted).wrap())
            .child(TextInput::new(&s.provider_redirect)
                .label("Redirect URL (only if needed)")
                .placeholder("http://localhost:1455/auth/callback…")
                .secure().width(None)
                .on_edit(|s: &mut State| &mut s.provider_redirect)
                .build(k).key("provider-login-redirect"));
        let mut submit = Button::new("Finish sign-in").variant(ButtonVariant::Neutral);
        if !s.provider_redirect.text.trim().is_empty() {
            submit = submit.on_press(|s: &mut State| {
                s.h.submit_provider_login(&s.provider_redirect.text);
                s.provider_redirect = TextEdit::new("");
            });
        }
        form = form.child(submit.build(k).key("provider-login-submit"));
    }
    if !login.cancelling {
        form = form.child(Button::new("Cancel").variant(ButtonVariant::Ghost)
            .on_press(|s: &mut State| s.h.cancel_provider_login())
            .build(k).key("provider-login-cancel"));
    }
    col().w_full().grow(1.0).shrink().min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(form)
}

fn providers_tab_content(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let m = &s.h.models;
    if let Some(login) = &m.login {
        return provider_login_content(s, k, login);
    }

    let search = TextInput::new(&s.provider_filter)
        .placeholder("Search providers (OpenAI, Anthropic, Google, Ollama…)")
        .width(None)
        .leading_icon(&rune_kit::glyphs::SEARCH)
        .clear_button()
        .on_edit(|s: &mut State| &mut s.provider_filter)
        .build(k)
        .key("providers-search");

    let words: Vec<String> = s.provider_filter.text.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let matches_query = |p: &hermes::ProviderCatalogEntry| {
        if words.is_empty() {
            return true;
        }
        let mut hay = format!("{} {} {}", p.name.to_lowercase(), p.id.to_lowercase(), p.kind.to_lowercase());
        if p.chatgpt_login {
            hay.push_str(" chatgpt subscription");
        }
        words.iter().all(|w| hay.contains(w))
    };

    let mut list = col().w_full().gap(10.0);
    if let Some(err) = &m.provider_error {
        list = list.child(
            text(err.clone())
                .font(k.ty.small)
                .color(c.danger.fg)
                .wrap()
                .selectable(true)
                .key("provider-error"),
        );
    }

    if m.loading || !m.loaded {
        list = list.child(
            row()
                .gap(8.0)
                .center_y()
                .py(12.0)
                .child(rune_kit::Spinner::new().build(k))
                .child(text("Loading providers…").font(k.ty.small).color(c.text_faint)),
        );
    } else if m.catalog.is_empty() {
        list = list.child(
            text("This server doesn't support managing providers from the app yet.")
                .font(k.ty.small)
                .color(c.text_faint)
                .wrap(),
        );
    } else {
        let connected: Vec<&hermes::ProviderCatalogEntry> = m.catalog.iter().filter(|p| p.configured && matches_query(p)).collect();
        let available: Vec<&hermes::ProviderCatalogEntry> = m.catalog.iter().filter(|p| !p.configured && matches_query(p)).collect();

        let render_row = |p: &hermes::ProviderCatalogEntry| -> El {
            let pname = if p.name.is_empty() { p.id.clone() } else { p.name.clone() };
            let editing = s.editing_provider.as_deref() == Some(p.id.as_str());
            let busy = m.saving_provider.as_deref() == Some(p.id.as_str());
            let confirming = s.confirm_remove_provider.as_deref() == Some(p.id.as_str());

            let meta = if p.configured {
                let models_lbl = if p.model_count == 1 {
                    "1 model".to_owned()
                } else {
                    format!("{} models", p.model_count)
                };
                if p.source.is_empty() {
                    models_lbl
                } else {
                    format!("{models_lbl} · {}", p.source)
                }
            } else if p.kind == "local" {
                "Ollama, vLLM, llama.cpp or any OpenAI-compatible server".to_owned()
            } else if p.chatgpt_login {
                if p.kind == "oauth" { "ChatGPT subscription".to_owned() } else { "ChatGPT subscription or API key".to_owned() }
            } else {
                format!("{} models available", p.model_count)
            };

            let mut actions = row().gap(6.0).center_y();
            if busy {
                actions = actions.child(rune_kit::Spinner::new().build(k));
            } else if p.configured {
                let (id_edit, url_edit) = (p.id.clone(), p.base_url.clone());
                let id_rm = p.id.clone();
                actions = actions
                    .child(
                        Button::new(if editing { "Cancel" } else { "Edit" })
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut State| {
                                if s.editing_provider.as_deref() == Some(id_edit.as_str()) {
                                    s.editing_provider = None;
                                } else {
                                    s.start_edit_provider(&id_edit, &url_edit);
                                }
                            })
                            .build(k)
                            .key(format!("provider-edit-{}", p.id)),
                    )
                    .child(
                        Button::new(if confirming { "Remove?" } else { "Remove" })
                            .variant(if confirming { ButtonVariant::Danger } else { ButtonVariant::GhostMuted })
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut State| {
                                if s.confirm_remove_provider.as_deref() == Some(id_rm.as_str()) {
                                    s.confirm_remove_provider = None;
                                    s.h.provider_remove(&id_rm);
                                } else {
                                    s.confirm_remove_provider = Some(id_rm.clone());
                                }
                            })
                            .build(k)
                            .key(format!("provider-remove-{}", p.id)),
                    );
            } else {
                if p.external_available {
                    let id_ext = p.id.clone();
                    actions = actions.child(
                        Button::new("Use Claude Pro")
                            .variant(ButtonVariant::Neutral)
                            .control_size(ControlSize::Small)
                            .on_press(move |s: &mut State| s.h.provider_set(&id_ext, "", "", "", true))
                            .build(k)
                            .key(format!("provider-adopt-{}", p.id)),
                    );
                }
                let (id_add, url_add) = (p.id.clone(), p.base_url.clone());
                actions = actions.child(
                    Button::new(if editing { "Cancel" } else { "Add" })
                        .variant(if editing { ButtonVariant::Ghost } else { ButtonVariant::Neutral })
                        .control_size(ControlSize::Small)
                        .on_press(move |s: &mut State| {
                            if s.editing_provider.as_deref() == Some(id_add.as_str()) {
                                s.editing_provider = None;
                            } else {
                                s.start_edit_provider(&id_add, &url_add);
                            }
                        })
                        .build(k)
                        .key(format!("provider-add-{}", p.id)),
                );
            }

            let top = row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            row()
                                .gap(8.0)
                                .center_y()
                                .child(text(pname.clone()).font(k.ty.ui_medium).color(c.text_base).truncate().shrink())
                                .children((p.id != pname).then(|| text(p.id.clone()).font(k.ty.mono).color(c.text_faint).truncate().shrink())),
                        )
                        .child(text(meta).font(k.ty.small).color(c.text_faint).truncate()),
                )
                .child(actions);

            let mut card = col()
                .w_full()
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(8.0)
                .fill(c.layer_02)
                .border(1.0, c.border_base)
                .child(top);

            if editing {
                let id_save = p.id.clone();
                let is_local = p.kind == "local";
                let mut form = col().w_full().gap(8.0).pt(4.0);
                if p.chatgpt_login {
                    let id = p.id.clone();
                    if p.configured && p.kind == "api_key" {
                        form = form.child(text("Changing sign-in method replaces the saved OpenAI credential for all chats on this server.")
                            .font(k.ty.small).color(c.text_muted).wrap());
                    }
                    form = form.child(Button::new("Sign in with ChatGPT")
                        .variant(ButtonVariant::Contrast)
                        .on_press(move |s: &mut State| {
                            s.provider_key = TextEdit::new("");
                            s.provider_redirect = TextEdit::new("");
                            s.h.provider_login(&id);
                        })
                        .build(k).key(format!("provider-chatgpt-{}", p.id)));
                    if p.kind == "oauth" {
                        return card.child(form).key(format!("provider-card-{}", p.id));
                    }
                }
                if is_local {
                    form = form
                        .child(
                            TextInput::new(&s.provider_url)
                                .label("Server URL")
                                .placeholder("http://127.0.0.1:11434/v1")
                                .width(None)
                                .on_edit(|s: &mut State| &mut s.provider_url)
                                .build(k)
                                .key("provider-form-url"),
                        )
                        .child(
                            TextInput::new(&s.provider_key)
                                .label("API key (optional)")
                                .placeholder("Leave blank if not required")
                                .secure()
                                .width(None)
                                .on_edit(|s: &mut State| &mut s.provider_key)
                                .build(k)
                                .key("provider-form-key"),
                        )
                        .child(
                            TextInput::new(&s.provider_models)
                                .label("Models (optional)")
                                .placeholder("Leave blank to auto-detect, or comma-separated IDs")
                                .width(None)
                                .on_edit(|s: &mut State| &mut s.provider_models)
                                .build(k)
                                .key("provider-form-models"),
                        );
                } else {
                    let id_sub = p.id.clone();
                    form = form.child(
                        TextInput::new(&s.provider_key)
                            .label(if p.chatgpt_login { "Or use an API key" } else { "API key" })
                            .placeholder(format!("Paste your {pname} API key"))
                            .secure()
                            .width(None)
                            .on_edit(|s: &mut State| &mut s.provider_key)
                            .on_submit(move |s: &mut State, _| {
                                let key = s.provider_key.text.clone();
                                if !key.trim().is_empty() {
                                    s.h.provider_set(&id_sub, &key, "", "", false);
                                }
                            })
                            .build(k)
                            .key("provider-form-key"),
                    );
                }
                let can_save = if is_local {
                    !s.provider_url.text.trim().is_empty()
                } else {
                    !s.provider_key.text.trim().is_empty()
                };
                let mut save_btn = Button::new(if busy { "Saving…" } else { "Save" })
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Small);
                if can_save && !busy {
                    save_btn = save_btn.on_press(move |s: &mut State| {
                        let key = s.provider_key.text.clone();
                        let url = if is_local { s.provider_url.text.clone() } else { String::new() };
                        let mods = if is_local { s.provider_models.text.clone() } else { String::new() };
                        s.h.provider_set(&id_save, &key, &url, &mods, false);
                    });
                }
                form = form.child(
                    row()
                        .gap(8.0)
                        .child(save_btn.build(k).key("provider-form-save"))
                        .child(
                            Button::new("Cancel")
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .on_press(|s: &mut State| {
                                    s.editing_provider = None;
                                    s.h.models.provider_error = None;
                                })
                                .build(k)
                                .key("provider-form-cancel"),
                        ),
                );
                card = card.child(form);
            }
            card.key(format!("provider-card-{}", p.id))
        };

        if !connected.is_empty() {
            list = list.child(text("Connected").font(k.ty.small_medium).color(c.text_muted).px(2.0));
            for p in connected {
                list = list.child(render_row(p));
            }
        }
        if !available.is_empty() {
            list = list.child(text("Available to add").font(k.ty.small_medium).color(c.text_muted).px(2.0).pt(4.0));
            for p in available {
                list = list.child(render_row(p));
            }
        }
        if m.catalog.iter().filter(|p| matches_query(p)).count() == 0 {
            list = list.child(text("No matching providers").font(k.ty.small).color(c.text_faint).py(12.0));
        }
    }

    let scroll_list = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list);

    col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(10.0)
        .child(search)
        .child(el().w_full().h(1.0).fill(c.border_base))
        .child(scroll_list)
}

/// The connection's state, as a dot, a line and (when it failed) the reason.
fn connection_status(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let host = host_of(&s.cfg.url);
    let (dot, title, detail) = match &s.h.conn {
        Conn::Connected => (c.success.icon, format!("Connected to {host}"), None),
        Conn::Connecting { last_error: Some(e), .. } => (c.warning.icon, format!("Reconnecting to {host}…"), Some(e.clone())),
        Conn::Connecting { .. } => (c.warning.icon, format!("Connecting to {host}…"), None),
        Conn::Failed(e) => (c.danger.icon, "Couldn't connect".to_owned(), Some(e.clone())),
        Conn::Idle => (c.text_faint, "Not connected".to_owned(), None),
    };
    let mut status = col().w_full().gap(4.0).pb(8.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(el().size(8.0, 8.0).radius(4.0).fill(dot))
            .child(text(title).font(k.ty.ui_medium).color(c.text_base).truncate().shrink().grow(1.0)),
    );
    if let Some(e) = detail {
        status = status.child(text(e).font(k.ty.small).color(c.danger.fg).wrap().selectable(true).pl(16.0));
    }
    status.key("conn-status")
}

/// Where Gyr is and how to sign in to it.
fn connection_section(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let f = &s.form;
    let label = |t: &str| text(t.to_owned()).font(k.ty.small_medium).color(c.text_muted);
    let hint = |t: &str| text(t.to_owned()).font(k.ty.small).color(c.text_faint).wrap();
    let mut form = col()
        .w_full()
        .gap(8.0)
        .child(connection_status(s, k))
        .child(label("Server address"))
        .child(
            TextInput::new(&f.url)
                .label("Server address")
                .placeholder("http://homelab.lan:9130")
                .width(None)
                .on_edit(|s: &mut State| &mut s.form.url)
                .on_submit(|s: &mut State, _| s.save_form())
                .build(k)
                .key("url"),
        )
        .child(hint("Where your Gyr server is running (default port 9130)."))
        .child(label("Sign in with").pt(8.0))
        .child(
            SegmentedControl::new(&["Access key", "Username & password"], Some(usize::from(f.password_mode)))
                .label("Sign in with")
                .width(None)
                .on_pick(|s: &mut State, i, _| s.form.password_mode = i == 1)
                .build(k)
                .key("auth-mode"),
        );
    if f.password_mode {
        form = form
            .child(
                TextInput::new(&f.username)
                    .label("Username")
                    .placeholder("Username")
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.form.username)
                    .build(k)
                    .key("user"),
            )
            .child(
                TextInput::new(&f.password)
                    .label("Password")
                    .placeholder("Password")
                    .secure()
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.form.password)
                    .on_submit(|s: &mut State, _| s.save_form())
                    .build(k)
                    .key("pass"),
            )
            .child(hint("Sign in with your server username and password."));
    } else {
        form = form
            .child(
                TextInput::new(&f.token)
                    .label("Access key")
                    .placeholder("Paste your access key")
                    .secure()
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.form.token)
                    .on_submit(|s: &mut State, _| s.save_form())
                    .build(k)
                    .key("token"),
            )
            .child(hint("Your server's access key (GYR_KEY)."));
    }
    form = form.child(
        row()
            .w_full()
            .gap(12.0)
            .center_y()
            .pt(8.0)
            .child(
                col()
                    .gap(2.0)
                    .shrink()
                    .grow(1.0)
                    .child(text("Behind Cloudflare Access").font(k.ty.small_medium).color(c.text_muted))
                    .child(hint("Sign in to Access with a service token as well.")),
            )
            .child(
                Switch::new(f.access)
                    .label("Behind Cloudflare Access")
                    .hide_label()
                    .on_toggle(|s: &mut State| s.form.access = !s.form.access)
                    .build(k)
                    .key("access"),
            ),
    );
    if f.access {
        form = form
            .child(
                TextInput::new(&f.access_id)
                    .label("Access client ID")
                    .placeholder("Client ID")
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.form.access_id)
                    .build(k)
                    .key("access-id"),
            )
            .child(
                TextInput::new(&f.access_secret)
                    .label("Access client secret")
                    .placeholder("Client secret")
                    .secure()
                    .width(None)
                    .on_edit(|s: &mut State| &mut s.form.access_secret)
                    .on_submit(|s: &mut State, _| s.save_form())
                    .build(k)
                    .key("access-secret"),
            )
            .child(hint("A service token (Zero Trust › Access › Service auth) that the application's Service Auth policy allows."));
    }
    let connected = s.h.conn == Conn::Connected;
    form.child(
        row().gap(8.0).pt(8.0).child(
            Button::new(if connected { "Save and reconnect" } else { "Connect" })
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut State| s.save_form())
                .build(k)
                .key("connect"),
        ),
    )
}

/// Light, dark, or as the system is; applies (and saves) at once.
fn appearance_section(s: &State, k: &Kit) -> El {
    let picked = match s.cfg.color_scheme() {
        rune::ColorScheme::System => 0,
        rune::ColorScheme::Light => 1,
        rune::ColorScheme::Dark => 2,
    };
    let mut section = col()
        .w_full()
        .gap(10.0)
        .child(
            SegmentedControl::new(&["System", "Light", "Dark"], Some(picked))
                .label("Appearance")
                .width(None)
                .on_pick(|s: &mut State, i, tx| {
                    s.cfg.theme = ["", "light", "dark"][i.min(2)].to_owned();
                    config::save(&s.cfg);
                    tx.set_color_scheme(s.cfg.color_scheme());
                })
                .build(k)
                .key("theme"),
        );

    let picked = ACCENTS.iter().position(|(id, ..)| *id == s.cfg.accent).unwrap_or(0);
    section = section.child(text("Accent").font(k.ty.small_medium).color(k.c.text_muted))
        .child(row().w_full().gap(6.0).flex_wrap().children(ACCENTS.iter().enumerate().map(|(i, &(id, label, _, _))| {
            Button::new(label)
                .variant(if i == picked { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut State| {
                    s.cfg.accent = id.into();
                    s.save_config();
                })
                .build(k)
                .key(format!("accent-{id}"))
        })));

    #[cfg(target_os = "android")]
    {
        const ICONS: [(&str, &[u8]); 5] = [
            ("mint", include_bytes!("../assets/icon-previews/mint.rgba")),
            ("amber", include_bytes!("../assets/icon-previews/amber.rgba")),
            ("ice", include_bytes!("../assets/icon-previews/ice.rgba")),
            ("crimson", include_bytes!("../assets/icon-previews/crimson.rgba")),
            ("titanium", include_bytes!("../assets/icon-previews/titanium.rgba")),
        ];
        static PREVIEWS: std::sync::OnceLock<[rune::Pixels; 5]> = std::sync::OnceLock::new();
        let previews = PREVIEWS.get_or_init(|| {
            std::array::from_fn(|i| rune::Pixels::from_rgba(96, 96, ICONS[i].1.to_vec()))
        });
        let icon_picked = ICONS.iter().position(|(c, _)| *c == s.cfg.app_icon).unwrap_or(0);
        let c = &k.c;
        let mut picker = row().w_full().gap(8.0).items_center();
        for (i, (color, _)) in ICONS.iter().enumerate() {
            let selected = i == icon_picked;
            let color_name = *color;
            let border_color = if selected { c.text_base } else { c.border_base };
            let border_w = if selected { 2.0 } else { 1.0 };
            let item = el()
                .key(format!("app-icon-{color_name}"))
                .padding(4.0)
                .radius(14.0)
                .border(border_w, border_color)
                .cursor(rune::Cursor::Pointer)
                .on_press(move |s: &mut State| {
                    s.cfg.app_icon = color_name.to_owned();
                    config::save(&s.cfg);
                    android::set_icon(color_name);
                })
                .child(
                    el()
                        .size(44.0, 44.0)
                        .radius(10.0)
                        .pixels(&previews[i])
                        .image_filter(rune::ImageFilter::Linear),
                );
            picker = picker.child(item);
        }
        section = section.child(
            col()
                .w_full()
                .gap(6.0)
                .child(text("App icon").font(k.ty.small_medium).color(c.text_muted))
                .child(picker),
        );
    }

    section
}

/// Push notifications on the connected Gyr server.
fn notifications_section(s: &State, k: &Kit) -> El {
    let c = &k.c;
    let (status, color) = match &s.h.push_state {
        hermes::PushState::On => ("On".to_owned(), c.text_muted),
        hermes::PushState::Unknown => ("Checking…".to_owned(), c.text_faint),
        hermes::PushState::NoPlugin => ("Not connected".to_owned(), c.text_muted),
        hermes::PushState::Failed(e) => (format!("Error: {e}"), c.danger.fg),
    };
    let mut buttons = row().gap(8.0).pt(4.0);
    if s.h.push_state != hermes::PushState::On {
        buttons = buttons.child(
            Button::new("Check again")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut State| s.h.register_push())
                .build(k)
                .key("push-check"),
        );
    }
    col()
        .w_full()
        .gap(6.0)
        .child(text(status).font(k.ty.small).color(color).wrap().selectable(true))
        .child(buttons)
}

// ------------------------------------------------------------------------------------ app

/// Points between the window's edge and the panes.
const FRAME: f32 = 8.0;

/// rune-kit's type is sized for desktop (13 pt UI text), small on a phone held at arm's length,
/// where Android's own UI uses 14 to 16 dp: there it is 1.2 times larger.
///
/// (Not `Cx::zoom`, which would scale the controls too: Rune's Android host hands touches over
/// unzoomed, so taps would land off target by the zoom.)
const TEXT_SCALE: f32 = if cfg!(target_os = "android") { 1.2 } else { 1.0 };

const ACCENTS: [(&str, &str, &str, &str); 5] = [
    ("mint", "Mint", "#00775d", "#56deb3"),
    ("amber", "Amber", "#a8510b", "#f4b253"),
    ("ice", "Ice", "#225eca", "#83bcff"),
    ("crimson", "Crimson", "#b32951", "#fb8299"),
    ("titanium", "Titanium", "#526176", "#cbd5e1"),
];

fn kit(dark: bool, name: &str) -> Kit {
    use rune::color::hex;
    let (_, _, light, night) = ACCENTS.iter().find(|a| a.0 == name).copied().unwrap_or(ACCENTS[0]);
    let accent = hex(if dark { night } else { light }).unwrap();
    let bg = hex(if dark { "#131516" } else { "#fdfefd" }).unwrap();
    let fg = hex(if dark { "#f0f3f2" } else { "#1a2523" }).unwrap();
    let mut k = Kit::from_palette(PaletteSeed { bg, fg, accent });
    k.c.bg_deep = hex(if dark { "#0d1011" } else { "#f2f5f4" }).unwrap();
    k.c.icon_accent = accent;
    k.c.text_accent = accent;
    k.c.border_focus = accent;
    k.c.pressed = k.alpha(accent, if dark { 0.15 } else { 0.11 });
    k.c.bg_icon_button_contrast = accent;
    k.c.submit_icon = bg;
    k.c.submit_fg = bg;
    if TEXT_SCALE != 1.0 {
        let t = &mut k.ty;
        for s in [
            &mut t.ui,
            &mut t.ui_medium,
            &mut t.ui_compact,
            &mut t.small,
            &mut t.small_medium,
            &mut t.body,
            &mut t.body_medium,
            &mut t.text_small,
            &mut t.text_small_medium,
            &mut t.text_xsmall,
            &mut t.text_xsmall_medium,
            &mut t.mono,
        ] {
            s.size *= TEXT_SCALE;
            s.line_height *= TEXT_SCALE;
        }
    }
    if cfg!(target_os = "android") {
        // Menus sized for a finger: Android's own menu rows are 48 dp.
        k.metrics.popup_row = Some(rune_kit::PopupRowMetrics { height: 44.0, ..rune_kit::PopupRowMetrics::kit(&k) });
        k.metrics.menu = Some(rune_kit::MenuMetrics { padding: 6.0, standard_padding: 6.0, ..rune_kit::MenuMetrics::kit(&k) });
    }
    k
}

/// The narrowest a right-click (long-press) menu gets: wider on a phone, for a finger.
const MENU_MIN_WIDTH: f32 = if cfg!(target_os = "android") { 240.0 } else { 160.0 };

/// The system bars and cutouts (`[top, right, bottom, left]`) and the soft keyboard's overlap.
/// All zero on desktop.
fn insets(cx: &Cx<State>) -> ([f32; 4], f32) {
    (cx.safe_area(), cx.keyboard_inset())
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = match s.cfg.color_scheme() {
        rune::ColorScheme::Light => false,
        rune::ColorScheme::Dark => true,
        rune::ColorScheme::System => cx.system_dark(),
    };
    let k = kit(dark, &s.cfg.accent);
    let mut layer = Vec::new();
    let ([top, right, bottom, left], keyboard) = insets(cx);
    let (window_w, window_h) = cx.window_size();
    let narrow = window_w - left - right < NARROW;
    s.narrow.set(narrow);
    if narrow && s.list_open {
        // Phone layout, the chat list: the sidebar, full screen.
        let h = (window_h - top - bottom.max(keyboard) - 2.0 * FRAME).max(0.0);
        let list = col().w_full().h_full().fill(k.c.bg_deep).px(12.0).py(FRAME).child(sidebar(s, &k, dark).w_full().h(h));
        return finish(s, cx, &k, list, layer);
    }
    let history = if s.page == Page::Cron { cron_history_page(s, &k) } else { None };
    let detail = s.managing_models || s.choosing_model || history.is_some();
    let main = match (s.page, history) {
        _ if s.managing_models => models_page(s, &k),
        _ if s.choosing_model => model_selection_page(s, &k),
        (_, Some(panel)) => panel,
        (Page::Settings, None) => settings_page(s, &k),
        (Page::Cron, None) => cron_page(s, &k),
        (Page::Skills, None) => skills_page(s, &k),
        (Page::Projects, None) => projects_page(s, &k),
        (Page::Chat, None) => chat_pane(s, &k, dark, cx.hover_none(), &mut layer),
    };
    let title = match s.h.selected.as_deref() {
        _ if s.managing_models => "Models & providers".into(),
        _ if s.choosing_model => "Choose model".into(),
        _ if detail => "Run history".into(),
        _ if s.page == Page::Settings => "Settings".to_owned(),
        _ if s.page == Page::Cron => "Automations".to_owned(),
        _ if s.page == Page::Skills => "Skills".to_owned(),
        _ if s.page == Page::Projects => "Projects".to_owned(),
        None => "New chat".to_owned(),
        Some(id) => {
            let chat = s.h.row(id).map(|r| r.display_title().to_owned()).unwrap_or_else(|| "Chat".into());
            match s.h.projects.list.iter().find(|p| !p.archived && p.session_ids.iter().any(|sid| sid == id)) {
                Some(p) if !narrow => format!("{}   /   {chat}", p.name),
                _ => chat,
            }
        }
    };
    let mut toolbar = Toolbar::new().label(title.clone());
    if let Some(r) = s.h.selected.as_deref().and_then(|id| s.h.row(id)).filter(|_| s.page == Page::Chat && !detail) {
        let archived = s.h.is_archived(&r.id);
        let id = r.id.clone();
        let archive_btn = IconButton::new(if archived { &UNARCHIVE_ICON } else { &ARCHIVE_ICON })
            .variant(IconButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .label(if archived { "Unarchive" } else { "Archive" })
            .help(if archived { "Restore chat from Archive" } else { "Archive chat" })
            .on_press(move |s: &mut State| s.set_archived(&id, !archived))
            .build(&k)
            .key("archive-chat");
        toolbar = toolbar.trailing(
            row()
                .gap(8.0)
                .center_y()
                .child(text(channel_label(&r.source)).font(k.ty.small).color(k.c.text_faint).key("channel"))
                .child(archive_btn),
        );
    }
    if !narrow {
        let back = s.page != Page::Chat && !detail;
        if !s.sidebar.is_open() || back {
            let mut leading = row().center_y().gap(6.0);
            if !s.sidebar.is_open() {
                leading = leading.child(sidebar_toggle(&k, false));
            }
            if back {
                leading = leading.child(
                    Button::new("Back to chat")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut State| s.open(s.h.selected.clone()))
                        .build(&k)
                        .key("back-to-chat"),
                );
            }
            toolbar = toolbar.leading(leading);
        }
    }
    if narrow {
        // Phone layout, a page: full screen, with a way back to the chat list (as Back does).
        let back = IconButton::new(&rune_kit::glyphs::CHEVRON_LEFT)
            .label(if detail { "Back" } else { "Chats" })
            .help(if detail { "Back" } else { "Back to chats" })
            .on_press(move |s: &mut State| if detail { s.close_detail() } else { s.list_open = true })
            .build(&k)
            .key("to-list");
        let page = SplitView::new(main).toolbar(toolbar.title(title).leading(back)).frame_inset(FRAME).toolbar_in_panel().build(&k);
        return finish(s, cx, &k, page, layer);
    }
    toolbar = toolbar.leading(
        text(title).key("title").font(k.ty.body_medium).color(k.c.text_base).pl(8.0).truncate().shrink(),
    );
    let body = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut State| &mut s.sidebar, {
            // The split view keeps a title-bar strip (TOOLBAR_HEIGHT) atop the sidebar for its
            // toggle button, which this app doesn't show: slide the sidebar up over the strip
            // (hit tests follow the offset) and make it that much taller to keep its footer down.
            const STRIP: f32 = 48.0;
            let (_, window_h) = cx.window_size();
            // (The split view sizes the element it's given to its pane, so the height goes on a child.)
            col().child(sidebar(s, &k, dark).h((window_h - FRAME).max(0.0)).offset(0.0, -STRIP))
        })
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(FRAME)
        .toolbar_in_panel()
        .hide_sidebar_toggle()
        .sidebar_padding(12.0, 10.0)
        .reduced_motion(cx.is_reduced_motion())
        .build(&k);
    finish(s, cx, &k, body, layer)
}

/// The view's last layer: the chat menu, and Android's system bars and soft keyboard.
fn finish(s: &State, cx: &mut Cx<State>, k: &Kit, body: El, mut layer: Vec<El>) -> El {
    // The right-click (long-press) menu: on a chat in the sidebar, or on a message. One menu, so
    // the page keeps a single anchor (a second would stop it stretching to the window).
    let point = s.menu.as_ref().map(|(_, p)| *p).or_else(|| s.msg_menu.as_ref().map(|(_, _, p)| *p));
    let mut menu = context_menu("chat-menu", body, point).min_width(MENU_MIN_WIDTH);
    if let Some((id, _)) = &s.menu {
        let (rename_id, archive_id) = (id.clone(), id.clone());
        let archived = s.h.is_archived(id);
        if s.h.row(id).is_some() {
            menu = menu.item(MenuItem::new("Rename").on_select(move |s: &mut State| s.start_rename(&rename_id)));
        }
        menu = menu.item(
            MenuItem::new(if archived { "Unarchive" } else { "Archive" }).on_select(move |s: &mut State| {
                s.menu = None;
                s.set_archived(&archive_id, !archived);
            }),
        );
    } else {
        menu = message_menu(s, menu);
    }
    if let Some(t) = popup(s, cx, k) {
        layer.push(t);
    }
    let body = menu
        .on_close(|s: &mut State| {
            s.menu = None;
            s.msg_menu = None;
        })
        .build(k, &mut layer);
    // Android: keep clear of the status/navigation bars and cutouts, and lift the composer above
    // the soft keyboard (all zero on desktop).
    let ([top, right, bottom, left], keyboard) = insets(cx);
    let bottom = bottom.max(keyboard);
    let body = if top + right + bottom + left > 0.0 {
        // The page gets the height between the bars as a definite size: a percentage height
        // inside the padded frame doesn't reach through the menu's anchor to the page's scroll
        // areas, which then collapse to nothing.
        let (_, h) = cx.window_size();
        let inner = col().w_full().h((h - top - bottom).max(0.0)).child(body.grow(1.0).min_h(0.0));
        col().w_full().h_full().fill(k.c.page).pt(top).pr(right).pb(bottom).pl(left).child(inner)
    } else {
        body
    };
    rune_kit::root(body, layer)
}

/// The popup over the chat, above the composer: "Forking…" while a fork is on the wire, then
/// its outcome.
fn popup(s: &State, cx: &Cx<State>, k: &Kit) -> Option<El> {
    let toast = if s.h.forking {
        rune_kit::Toast::new("popup", "Forking…").lead(rune_kit::Spinner::new().build(k))
    } else {
        let p = s.popup.as_ref()?;
        let mut t = rune_kit::Toast::new(format!("popup-{}", p.id), p.title.clone()).icon(k, p.icon);
        if !p.detail.is_empty() {
            t = t.description(p.detail.clone());
        }
        t.on_close(|s: &mut State| s.popup = None)
    };
    let ([_, right, bottom, left], keyboard) = insets(cx);
    let (w, _) = cx.window_size();
    let narrow = s.narrow.get();
    // Over the composer, centred in the chat on a phone; at the chat's bottom right otherwise.
    let width = if narrow { (w - left - right - 32.0).min(420.0) } else { 340.0 };
    let side = if narrow { (w - width) / 2.0 } else { 32.0 };
    let lift = bottom.max(keyboard) + if narrow { 150.0 } else { 140.0 };
    Some(rune_kit::ToastRegion::new().pin(None, None, Some(side), Some(lift)).toast(toast.width(width).build(k)).build(k))
}

/// The right-click (long-press) menu's items for a message: copy it, and edit / rewind / fork there.
fn message_menu(s: &State, mut menu: rune_kit::Menu) -> rune_kit::Menu {
    let target = s.msg_menu.as_ref().and_then(|(c, i, _)| Some((c.clone(), *i, s.h.chats.get(c)?)));
    if let Some((key, i, chat)) = target {
        let rewrite = s.h.can_rewrite(&key);
        let copy = |t: &String| {
            let t = t.clone();
            MenuItem::new("Copy").on_select_tx(move |s: &mut State, tx| {
                s.msg_menu = None;
                tx.copy(t.clone());
            })
        };
        let (k1, k2) = (key.clone(), key.clone());
        match chat.items.get(i) {
            Some(Item::User { text, files, .. }) => {
                let is_cron_chat = s.h.row(&key).is_some_and(is_cron);
                let is_first_user = chat.items[..i].iter().all(|it| !matches!(it, Item::User { .. }));
                let is_system = files.is_empty() && system_message_summary(text, is_cron_chat, is_first_user).is_some();
                menu = menu.item(copy(text));
                if !is_system {
                    menu = menu.item(MenuItem::new("Edit").disabled(!rewrite).on_select(move |s: &mut State| s.start_edit(&k1, i)));
                }
                menu = menu.item(MenuItem::new("Rewind to here").disabled(!rewrite).on_select(move |s: &mut State| s.rewind_to(&k2, i)));
            }
            Some(Item::Notice(text)) => {
                menu = menu.item(copy(text));
            }
            Some(Item::Assistant { text, .. }) => {
                let later = chat.turns_through(i) < chat.turns();
                menu = menu
                    .item(copy(text))
                    .item(MenuItem::new("Fork from here").description("A new chat with everything up to here").disabled(!s.h.can_fork(&key)).on_select(move |s: &mut State| s.fork_at(&k1, i)))
                    .item(MenuItem::new("Rewind to here").disabled(!rewrite || !later).on_select(move |s: &mut State| s.rewind_to(&k2, i)));
            }
            _ => {}
        }
    }
    menu
}

fn on_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if ev.is_command('k') {
        if s.narrow.get() {
            s.list_open = true;
        } else {
            s.sidebar.set_open(true);
        }
        s.composer.focused = false;
        s.filter.focused = true;
        return true;
    }
    if ev.is_command('n') {
        s.open(None);
        return true;
    }
    // Escape (Android Back) dismisses a context menu before leaving the current panel.
    if ev.key == rune::Key::Escape && ev.mods == rune::Mods::default() {
        if s.menu.is_some() || s.msg_menu.is_some() {
            s.menu = None;
            s.msg_menu = None;
            return true;
        }
        if s.managing_models || s.cron_history_job.is_some() || s.choosing_model {
            s.close_detail();
            return true;
        }
        if s.page != Page::Chat && !s.narrow.get() {
            s.open(s.h.selected.clone());
            return true;
        }
        if s.editing.take().is_some() {
            return true;
        }
    }
    // Narrow layout: Escape (Android's Back) goes from a page back to the chat list; from the
    // list it falls through, and Back leaves the app.
    if s.narrow.get() && !s.list_open && ev.key == rune::Key::Escape && ev.mods == rune::Mods::default() {
        s.list_open = true;
        return true;
    }
    false
}

const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// The icon as a file, for Windows toasts (which take a path): written once to the temp folder.
fn icon_file() -> std::path::PathBuf {
    let p = std::env::temp_dir().join("gyr-icon.png");
    if std::fs::metadata(&p).map(|m| m.len() != ICON_PNG.len() as u64).unwrap_or(true) {
        let _ = std::fs::write(&p, ICON_PNG);
    }
    p
}

/// The app's state, before it connects.
fn new_state(net: Net, cfg: Config) -> State {
    let mut composer = TextEdit::new("");
    composer.focused = true;
    let mut s = State {
        h: Hermes::new(net),
        form: Form::from(&cfg),
        cfg,
        sidebar: PaneState::new(248.0).range(200.0, 520.0),
        composer,
        filter: TextEdit::new(""),
        archive_open: false,
        collapsed_projects: HashSet::new(),
        managing_project: None,
        goal_form: goals::Form::default(),
        runs_shown: HashMap::new(),
        cron_history_job: None,
        cron_history_date: CronHistoryDate::All,
        page: Page::Chat,
        menu: None,
        renaming: None,
        choosing_model: false,
        effort_picker: SelectState::default(),
        picker_filter: TextEdit::new(""),
        managing_models: false,
        models_tab: ModelsTab::Models,
        model_filter: TextEdit::new(""),
        model_provider_filter: None,
        provider_filter: TextEdit::new(""),
        editing_provider: None,
        provider_key: TextEdit::new(""),
        provider_redirect: TextEdit::new(""),
        provider_url: TextEdit::new("http://127.0.0.1:11434/v1"),
        provider_models: TextEdit::new(""),
        confirm_remove_provider: None,
        provider_form_seq: 0,
        rename: TextEdit::new(""),
        cron_form: CronForm::default(),
        skill_filter: TextEdit::new(""),
        skill_group: SkillGroup::default(),
        skill_status: SkillStatus::default(),
        skill_collapsed: HashSet::new(),
        attachments: Vec::new(),
        todos_open: false,
        steer: None,
        steer_edit: TextEdit::new(""),
        pending_open: None,
        window_focused: None,
        confirm_delete: None,
        list_open: true,
        narrow: std::cell::Cell::new(false),
        msg_menu: None,
        hover_msg: None,
        open_tools: HashSet::new(),
        editing: None,
        land: None,
        landed: None,
        edit: TextEdit::new(""),
        popup: None,
        slash_sel: 0,
        slash_closed: None,
        popups: 0,
        popup_timer: None,
        toast_timer: None,
        update: Update::None,
        update_hidden: None,
        hermes_update_hidden: None,
        cache_file: None,
        downloads: HashMap::new(),
        downloads_rev: 0,
    };
    s.h.select(None);
    s
}

/// Builds and runs the app: `main` on desktop, `JNI_OnLoad` (via `android_main!`) on Android.
/// Posts one system notification; a click opens `chat`.
#[cfg(not(target_os = "android"))]
fn post_notice(chat: String, title: String, body: String) {
    let n = rune_notify::Notification::new(format!("gyr-{chat}"), title).body(body).info("chat", chat);
    // Posting can wait on the system (D-Bus on Linux): keep it off the UI thread.
    std::thread::spawn(move || {
        rune_notify::post(&n);
    });
}

/// Android: Gyr pushes these natively, app running or not.
#[cfg(target_os = "android")]
fn post_notice(_chat: String, _title: String, _body: String) {}

pub fn run() {
    // One running process per user session: a later launch (taskbar/Start menu click) hands off to
    // this one, whose window Rune brings forward, and exits instead of opening another window.
    #[cfg(not(target_os = "android"))]
    if !rune::is_headless() && !rune::single_instance("app.gyr") {
        return;
    }
    // Linux: ties the window to linux/gyr.desktop, for its name and icon in the taskbar.
    #[cfg(target_os = "linux")]
    rune::set_app_id("gyr");
    let mut spec = AppSpec::new("Gyr", (1120.0, 740.0), || unreachable!(), view);
    spec.min_size = Some((560.0, 400.0));
    spec.on_key = Some(on_key);
    spec.scenes = demo::SCENES;
    let app = rune::App::new(spec);
    let handle = app.handle();
    let net = Net::start({
        let handle = handle.clone();
        move |ev| {
            let closer = handle.clone();
            handle.update_if(move |s: &mut State, _| {
                let changed = s.on_inbound(ev);
                if let Some(id) = s.popup_timer.take() {
                    // Closes this popup a few seconds on, unless a newer one replaced it.
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(POPUP_SECS));
                        closer.update(move |s: &mut State, _| {
                            if s.popup.as_ref().is_some_and(|p| p.id == id) {
                                s.popup = None;
                            }
                        });
                    });
                }
                changed
            })
        }
    });
    let _ = APP.set(handle.clone());
    // Looks for a newer release now (after the first frames) and every few hours.
    std::thread::spawn({
        let handle = handle.clone();
        move || {
            update::cleanup();
            std::thread::sleep(std::time::Duration::from_secs(3));
            loop {
                match update::check() {
                    Ok(Some(r)) => handle.update(move |s: &mut State, _| s.found_update(r)),
                    Ok(None) => {}
                    Err(e) => eprintln!("gyr: update check: {e}"),
                }
                handle.update(|s: &mut State, _| s.h.check_hermes_update());
                std::thread::sleep(update::EVERY);
            }
        }
    });
    #[cfg(target_os = "android")]
    android::on_install_failed({
        let handle = handle.clone();
        move |e| {
            handle.update(move |s: &mut State, _| {
                if let Some(r) = s.update.release().cloned() {
                    s.update = Update::Failed(r, e);
                }
            })
        }
    });
    let cfg = config::load();
    // The pixel-art icon: from the executable's resource on Windows (crisp at every size), else the PNG.
    #[cfg(windows)]
    rune::set_app_icon_resource(1);
    #[cfg(not(windows))]
    let _ = rune::set_app_icon(ICON_PNG);
    // Notifications post under this identity (on Windows, a per-user registration of the name).
    let _ = rune_notify::register(&rune_notify::Identity::new("gyr", "Gyr").icon(icon_file()));
    #[cfg(target_os = "android")]
    android::on_open({
        let handle = handle.clone();
        move |what| {
            handle.update(move |s: &mut State, _| match what {
                android::Open::Chat(chat) => s.open_pushed(PendingOpen::Chat(chat)),
                android::Open::Cron(job) => s.open_pushed(PendingOpen::Cron(job)),
            })
        }
    });
    #[cfg(target_os = "android")]
    android::on_push({
        let handle = handle.clone();
        move |p| {
            handle.update(move |s: &mut State, _| s.h.set_push(hermes::PushRegistration { device: p.device, token: p.token, key: p.key, name: p.name }))
        }
    });
    rune_notify::on_click({
        let handle = handle.clone();
        move |click| {
            if let Some(chat) = click.get("chat").map(str::to_owned) {
                handle.update(move |s: &mut State, _| {
                    s.open(Some(chat));
                    rune_notify::bring_to_front();
                });
            }
        }
    });
    app.color_scheme(cfg.color_scheme())
    .init(move || {
        let mut s = new_state(net, cfg);
        // The chats as they were last seen, until the backend answers. On Android, start on the
        // conversations list rather than reopening the last chat; a tapped notification still
        // opens its chat via `open_pushed`.
        s.init_from_cache(cache::path(), !cfg!(target_os = "android"));
        s
    })
    .on_ready(move |_| handle.update(|s, _| s.connect()))
    // Native focus is the honest answer to "is the person looking at the app".
    .on_focus(|s: &mut State, focused: bool, _| s.on_window_focus(focused))
    .run();
}


// Android: `RuneView` loads libgyr.so, whose `JNI_OnLoad` starts the app.
rune::android_main!(run);
