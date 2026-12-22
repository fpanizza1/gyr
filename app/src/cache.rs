//! A local copy of the chat list and the latest transcripts, so the app opens on them while it
//! (re)connects: `cache.json` beside `config.json`.
//!
//! It belongs to one backend: its `key` digests the URL and credentials, and a file whose key
//! doesn't match is ignored (and dropped when Settings point elsewhere). It only ever stands in
//! until the backend answers: a fresh `session.list` or `session.resume` replaces what it held.
//! Only finished content goes in (no streaming reply, no running tool), and what comes out is
//! marked `cached` on its chat, never running or loading. A missing, unreadable or foreign file
//! is the same as none.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{self, Config};
use crate::hermes::{Chat, DRAFT, Hermes, Item, SessionRow};

/// Bumped when the format changes: an older file is ignored.
const VERSION: u32 = 1;
/// Transcripts kept: the most recent chats that were opened (the selected one always).
pub const MAX_CHATS: usize = 30;
/// The newest items of each transcript.
pub const MAX_ITEMS: usize = 400;
/// Characters of one item's text.
const MAX_TEXT: usize = 64 * 1024;
/// Roughly the most transcript text in one file (the chat list comes on top).
const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cache {
    pub version: u32,
    pub key: String,
    pub selected: Option<String>,
    pub sessions: Vec<Row>,
    pub chats: Vec<CachedChat>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub preview: String,
    pub source: String,
    pub started_at: f64,
    pub message_count: u64,
    /// `Hermes::last_activity`: the sidebar's time and order.
    pub last_activity: f64,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CachedChat {
    pub id: String,
    pub model: Option<(String, String)>,
    pub effort: Option<String>,
    pub items: Vec<CachedItem>,
}

/// The displayable, finished parts of a transcript.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind")]
pub enum CachedItem {
    User {
        text: String,
        files: Vec<String>,
        #[serde(default)]
        steer: bool,
    },
    Assistant { text: String },
    Tool { id: String, name: String, context: String, summary: String },
    Command { text: String, output: String, error: bool, turn: bool },
    Notice { text: String },
    Error { text: String },
}

/// Where the cache lives: beside the config file.
pub fn path() -> Option<PathBuf> { config::path().map(|p| p.with_file_name("cache.json")) }

/// Which backend (and whose account on it) a cache belongs to; `None` with no backend set.
pub fn key(cfg: &Config) -> Option<String> {
    let t = cfg.target()?;
    let mut h = Sha256::new();
    for part in [t.base.as_str(), cfg.mode.as_str(), cfg.token.trim(), cfg.username.trim(), &cfg.password, cfg.access_id.trim(), cfg.access_secret.trim()] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The cache at `path` if it is readable, current and `key`'s.
pub fn load(path: &Path, key: &str) -> Option<Cache> {
    let s = std::fs::read_to_string(path).ok()?;
    let c: Cache = serde_json::from_str(&s).ok()?;
    (c.version == VERSION && c.key == key).then_some(c)
}

/// Writes the cache whole: to a temporary file, then renamed over the old one.
pub fn save(path: &Path, c: &Cache) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(json) = serde_json::to_string(c) else { return };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub fn clear(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("json.tmp"));
}

fn clip(s: &str) -> String {
    match s.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => format!("{}…", &s[..at]),
        None => s.to_owned(),
    }
}

/// One item as it may be kept, or `None` for what isn't final or isn't for re-display (a reply
/// still streaming, a tool or command still running, an approval or question).
fn item(i: &Item) -> Option<CachedItem> {
    Some(match i {
        Item::User { text, files, steer, .. } => CachedItem::User { text: clip(text), files: files.clone(), steer: *steer },
        Item::Assistant { streaming: true, .. } => return None,
        Item::Assistant { text, .. } => CachedItem::Assistant { text: clip(text) },
        Item::Tool { done: false, .. } => return None,
        Item::Tool { name, context, summary, .. }
            if name.trim().is_empty() && context.trim().is_empty() && summary.trim().is_empty() =>
        {
            return None;
        }
        Item::Tool { id, name, context, summary, .. } => CachedItem::Tool { id: id.clone(), name: name.clone(), context: clip(context), summary: clip(summary) },
        Item::Command { done: false, .. } => return None,
        Item::Command { text, output, error, turn, .. } => CachedItem::Command { text: clip(text), output: clip(output), error: *error, turn: *turn },
        Item::Notice(t) => CachedItem::Notice { text: clip(t) },
        Item::Error(t) => CachedItem::Error { text: clip(t) },
        Item::Approval(_) | Item::Clarify(_) => return None,
    })
}

fn unitem(i: CachedItem) -> Option<Item> {
    Some(match i {
        // A stored row id may be stale by the time it is shown again: the resume brings fresh ones.
        CachedItem::User { text, files, steer } => Item::User { text, row_id: None, files, steer },
        CachedItem::Assistant { text } => Item::Assistant { text, streaming: false },
        CachedItem::Tool { name, context, summary, .. }
            if name.trim().is_empty() && context.trim().is_empty() && summary.trim().is_empty() =>
        {
            return None;
        }
        CachedItem::Tool { id, name, context, summary } => Item::Tool { id, name, context, summary, done: true },
        CachedItem::Command { text, output, error, turn } => Item::Command { text, output, error, done: true, turn },
        CachedItem::Notice { text } => Item::Notice(text),
        CachedItem::Error { text } => Item::Error(text),
    })
}

fn text_len(i: &CachedItem) -> usize {
    match i {
        CachedItem::User { text, .. } | CachedItem::Assistant { text } | CachedItem::Notice { text } | CachedItem::Error { text } => text.len(),
        CachedItem::Tool { context, summary, .. } => context.len() + summary.len(),
        CachedItem::Command { text, output, .. } => text.len() + output.len(),
    }
}

/// What to keep of `h`: its chat list, its selection, and the transcripts of its most recent
/// opened chats (the selected one first), within the bounds above.
pub fn snapshot(h: &Hermes, key: &str) -> Cache {
    let sessions: Vec<Row> = h
        .sessions
        .iter()
        .map(|r| Row {
            id: r.id.clone(),
            title: r.title.clone(),
            preview: r.preview.clone(),
            source: r.source.clone(),
            started_at: r.started_at,
            message_count: r.message_count,
            last_activity: h.last_activity(r),
        })
        .collect();
    let selected = h.selected.clone().filter(|id| h.row(id).is_some());
    let order = selected.iter().chain(h.sessions.iter().map(|r| &r.id).filter(|id| Some(*id) != selected.as_ref()));
    let mut chats = Vec::new();
    let mut bytes = 0;
    for id in order {
        if chats.len() >= MAX_CHATS || bytes >= MAX_BYTES {
            break;
        }
        let Some(chat) = h.chats.get(id).filter(|_| id != DRAFT) else { continue };
        let items: Vec<CachedItem> = chat.items.iter().filter_map(item).collect();
        if items.is_empty() {
            continue;
        }
        let items: Vec<CachedItem> = items.into_iter().rev().take(MAX_ITEMS).collect::<Vec<_>>().into_iter().rev().collect();
        bytes += items.iter().map(text_len).sum::<usize>();
        chats.push(CachedChat { id: id.clone(), model: chat.model.clone(), effort: chat.effort.clone(), items });
    }
    Cache { version: VERSION, key: key.to_owned(), selected, sessions, chats }
}

/// Fills `h` (not connected yet, or reconnecting with nothing listed) from a cache: the chat
/// list, and the kept transcripts as `cached` chats that the next resume replaces. A chat already
/// in `h` keeps what it has. Returns the selection to restore, if its chat is still listed.
pub fn apply(h: &mut Hermes, c: Cache) -> Option<String> {
    if !h.sessions.is_empty() {
        return None; // fresher than anything here
    }
    for r in &c.sessions {
        h.set_activity(&r.id, r.last_activity);
    }
    h.sessions = c
        .sessions
        .into_iter()
        .filter(|r| !r.id.is_empty())
        .map(|r| SessionRow { id: r.id, title: r.title, preview: r.preview, source: r.source, started_at: r.started_at, message_count: r.message_count })
        .collect();
    for cc in c.chats {
        if cc.id == DRAFT || h.row(&cc.id).is_none() || h.chats.contains_key(&cc.id) {
            continue;
        }
        let mut chat = Chat::default();
        chat.items = cc.items.into_iter().filter_map(unitem).collect();
        chat.model = cc.model;
        chat.effort = cc.effort;
        chat.cached = true;
        h.chats.insert(cc.id, chat);
    }
    c.selected.filter(|id| h.row(id).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Inbound, Net};
    use serde_json::{Value, json};

    fn hermes() -> Hermes { Hermes::new(Net::start(|_| {})) }

    /// A file of its own under the system's temp directory, gone when dropped.
    struct TempFile(PathBuf);
    impl TempFile {
        fn new(name: &str) -> TempFile {
            let dir = std::env::temp_dir().join(format!("gyr-cache-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            TempFile(dir.join("cache.json"))
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(d) = self.0.parent() {
                let _ = std::fs::remove_dir_all(d);
            }
        }
    }

    fn cfg(url: &str, token: &str) -> Config { Config { url: url.into(), mode: "token".into(), token: token.into(), ..Default::default() } }

    fn row(id: &str, title: &str) -> SessionRow {
        SessionRow { id: id.into(), title: title.into(), preview: String::new(), source: "cli".into(), started_at: 100.0, message_count: 2 }
    }

    /// Two chats listed, `a` selected, its transcript loaded and a reply still streaming.
    fn seeded() -> Hermes {
        let mut h = hermes();
        h.sessions = vec![row("a", "Alpha"), row("b", "Beta")];
        h.set_activity("a", 500.0);
        let mut chat = Chat::default();
        chat.items = vec![
            Item::User { text: "hi".into(), row_id: Some(7), files: vec!["x.png".into()], steer: false },
            Item::Assistant { text: "hello".into(), streaming: false },
            Item::Tool { id: "t1".into(), name: "terminal".into(), context: "ls".into(), summary: String::new(), done: true },
            Item::Command { text: "/usage".into(), output: "42".into(), error: false, done: true, turn: false },
            Item::Error("boom".into()),
            Item::User { text: "more".into(), row_id: Some(8), files: Vec::new(), steer: false },
            Item::Tool { id: "t2".into(), name: "web".into(), context: String::new(), summary: String::new(), done: false },
            Item::Assistant { text: "half a rep".into(), streaming: true },
        ];
        chat.running = true;
        chat.loading = true;
        chat.model = Some(("anthropic".into(), "claude".into()));
        chat.effort = Some("high".into());
        h.chats.insert("a".into(), chat);
        h.selected = Some("a".into());
        h
    }

    #[test]
    fn round_trip_keeps_finished_items_and_marks_them_cached() {
        let f = TempFile::new("roundtrip");
        let key = key(&cfg("homelab:9130", "tok")).unwrap();
        save(&f.0, &snapshot(&seeded(), &key));
        assert!(!f.0.with_extension("json.tmp").exists(), "the temporary file was renamed into place");

        let mut h = hermes();
        let selected = apply(&mut h, load(&f.0, &key).expect("the cache loads back"));
        assert_eq!(selected.as_deref(), Some("a"));
        assert_eq!(h.sessions.iter().map(|r| r.display_title()).collect::<Vec<_>>(), ["Alpha", "Beta"]);
        assert_eq!(h.last_activity(&h.sessions[0]), 500.0);
        assert_eq!(h.last_activity(&h.sessions[1]), 100.0);
        let chat = &h.chats["a"];
        assert!(chat.cached && !chat.running && !chat.loading && chat.activity.is_none());
        assert_eq!(chat.model, Some(("anthropic".into(), "claude".into())));
        assert_eq!(chat.effort.as_deref(), Some("high"));
        // The streaming reply and the running tool are left out; the rest comes back finished.
        assert_eq!(chat.items.len(), 6);
        assert!(matches!(&chat.items[0], Item::User { text, row_id: None, files, .. } if text == "hi" && files == &["x.png"]));
        assert!(matches!(&chat.items[1], Item::Assistant { text, streaming: false } if text == "hello"));
        assert!(matches!(&chat.items[2], Item::Tool { name, done: true, .. } if name == "terminal"));
        assert!(matches!(&chat.items[3], Item::Command { output, done: true, .. } if output == "42"));
        assert!(matches!(&chat.items[4], Item::Error(e) if e == "boom"));
        assert!(matches!(&chat.items[5], Item::User { text, .. } if text == "more"));
        assert!(!h.chats.contains_key("b"), "a chat never opened has no transcript");
    }

    #[test]
    fn bounds_and_dropped_rows() {
        let mut h = hermes();
        h.sessions = (0..MAX_CHATS + 5).map(|i| row(&format!("c{i}"), "t")).collect();
        for i in 0..MAX_CHATS + 5 {
            let mut chat = Chat::default();
            chat.items = (0..MAX_ITEMS + 10).map(|n| Item::Notice(format!("{n}"))).collect();
            h.chats.insert(format!("c{i}"), chat);
        }
        // Selected is the oldest: it is kept anyway, first.
        h.selected = Some(format!("c{}", MAX_CHATS + 4));
        // A chat no longer listed isn't kept.
        let mut gone = Chat::default();
        gone.items = vec![Item::Notice("x".into())];
        h.chats.insert("gone".into(), gone);
        let c = snapshot(&h, "k");
        assert_eq!(c.chats.len(), MAX_CHATS);
        assert_eq!(c.chats[0].id, format!("c{}", MAX_CHATS + 4));
        assert!(c.chats.iter().all(|c| c.id != "gone" && c.items.len() == MAX_ITEMS));
        assert_eq!(c.chats[0].items.last(), Some(&CachedItem::Notice { text: format!("{}", MAX_ITEMS + 9) }), "the newest items are the ones kept");

        // A selection whose row is gone isn't restored.
        let mut c = snapshot(&seeded(), "k");
        c.selected = Some("zzz".into());
        assert_eq!(apply(&mut hermes(), c), None);
    }

    #[test]
    fn missing_corrupt_or_foreign_cache_is_ignored() {
        let f = TempFile::new("corrupt");
        let key = key(&cfg("homelab:9130", "tok")).unwrap();
        assert!(load(&f.0, &key).is_none(), "missing");
        std::fs::create_dir_all(f.0.parent().unwrap()).unwrap();
        for junk in ["", "{", "not json at all", "[1,2,3]", "{\"version\": 1, \"key\": 5}"] {
            std::fs::write(&f.0, junk).unwrap();
            assert!(load(&f.0, &key).is_none(), "corrupt: {junk:?}");
        }
        std::fs::write(&f.0, [0xff, 0xfe, 0x00]).unwrap();
        assert!(load(&f.0, &key).is_none(), "not UTF-8");
        save(&f.0, &snapshot(&seeded(), &key));
        assert!(load(&f.0, &key).is_some());
        assert!(load(&f.0, &self::key(&cfg("other:9130", "tok")).unwrap()).is_none(), "another server's");
        assert!(load(&f.0, &self::key(&cfg("homelab:9130", "tok2")).unwrap()).is_none(), "another account's");
        let mut old = snapshot(&seeded(), &key);
        old.version = VERSION + 1;
        save(&f.0, &old);
        assert!(load(&f.0, &key).is_none(), "another format's");
        assert_eq!(self::key(&Config::default()), None, "no backend, no cache");
    }

    fn reply(h: &mut Hermes, method: &str, result: Value) {
        let id = h.sent.iter().rev().find(|f| f["method"] == method).and_then(|f| f["id"].as_u64()).unwrap_or_else(|| panic!("no {method} sent"));
        h.on_inbound(Inbound::Frame(json!({"jsonrpc": "2.0", "id": id, "result": result})));
    }

    #[test]
    fn fresh_list_and_resume_replace_the_cached_copy() {
        let mut h = hermes();
        let sel = apply(&mut h, snapshot(&seeded(), "k"));
        h.select(sel);
        assert!(h.chats["a"].cached);
        assert!(h.sent.iter().all(|f| f["method"] != "session.get"), "nothing goes out while not connected");

        h.on_inbound(Inbound::Connected);
        assert!(h.chats["a"].loading, "the selected chat loads on connect");
        reply(
            &mut h,
            "session.list",
            json!({"sessions": [
                {"id": "a", "title": "Alpha renamed", "preview": "", "archived": false, "running": false, "created_at": 200_000.0, "updated_at": 200_000.0},
                {"id": "c", "title": "Gamma", "preview": "", "archived": false, "running": false, "created_at": 100_000.0, "updated_at": 100_000.0}
            ]}),
        );
        assert_eq!(h.sessions.iter().map(|r| r.display_title()).collect::<Vec<_>>(), ["Alpha renamed", "Gamma"]);
        assert!(h.row("b").is_none(), "a chat gone from the backend is gone from the list");
        reply(
            &mut h,
            "session.get",
            json!({
                "session": {"id": "a", "title": "Alpha renamed", "preview": "", "archived": false, "running": false, "created_at": 200_000.0, "updated_at": 200_000.0},
                "items": [
                    {"entry_id": "e1", "kind": "user", "text": "fresh", "timestamp": 200_000.0},
                    {"entry_id": "e2", "kind": "assistant", "text": "answer", "timestamp": 201_000.0}
                ],
                "todos": [],
                "subagents": [],
                "pending_prompts": [],
                "running": false
            }),
        );
        let chat = &h.chats["a"];
        assert!(!chat.cached && !chat.loading);
        assert_eq!(chat.items.len(), 2);
        assert!(matches!(&chat.items[0], Item::User { text, .. } if text == "fresh"));
        assert!(h.cache_dirty);

        let c = snapshot(&h, "k");
        assert_eq!(c.sessions.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(
            c.chats[0].items,
            [
                CachedItem::User { text: "fresh".into(), files: Vec::new(), steer: false },
                CachedItem::Assistant { text: "answer".into() }
            ]
        );

        // Loading a stale cache over a listed chat list changes nothing.
        assert_eq!(apply(&mut h, snapshot(&seeded(), "k")), None);
        assert_eq!(h.sessions.len(), 2);
        assert!(!h.chats["a"].cached);
    }

    fn state(file: &TempFile, c: Config) -> crate::State {
        let mut s = crate::new_state(Net::start(|_| {}), c);
        s.cache_file = Some(file.0.clone());
        s
    }

    #[test]
    fn startup_reopens_the_last_chat_and_selection_persists() {
        let f = TempFile::new("startup");
        let c = cfg("127.0.0.1:9", "tok");
        save(&f.0, &snapshot(&seeded(), &key(&c).unwrap()));
        let mut s = state(&f, c.clone());
        s.load_cache(true);
        assert_eq!(s.h.selected.as_deref(), Some("a"));
        assert_eq!(s.h.sessions.len(), 2);
        assert_eq!(s.h.current().map(|c| c.items.len()), Some(6));

        s.open(Some("b".into()));
        assert_eq!(load(&f.0, &key(&c).unwrap()).unwrap().selected.as_deref(), Some("b"), "a selection is written as it changes");
        let mut again = state(&f, c);
        again.load_cache(true);
        assert_eq!(again.h.selected.as_deref(), Some("b"));
        assert_eq!(again.h.chats["a"].items.len(), 6, "a's transcript is still kept");
    }

    #[test]
    fn android_cold_start_lands_on_conversations_list_while_notification_and_desktop_open_chat() {
        let f = TempFile::new("android-cold-start");
        let c = cfg("127.0.0.1:9", "tok");
        save(&f.0, &snapshot(&seeded(), &key(&c).unwrap()));

        // Desktop cold start (`reopen = true`) keeps reopening the last selected chat (`a`).
        let mut desktop = crate::new_state(Net::start(|_| {}), c.clone());
        desktop.init_from_cache(Some(f.0.clone()), true);
        assert_eq!(desktop.h.selected.as_deref(), Some("a"));
        assert!(!desktop.list_open);

        // Android cold start (`reopen = false`): conversations panel stays open, nothing selected,
        // cached list and transcripts are loaded, and connect does not auto-resume an old chat.
        let mut phone = crate::new_state(Net::start(|_| {}), c.clone());
        phone.init_from_cache(Some(f.0.clone()), false);
        assert!(phone.list_open, "Android cold start keeps conversations list open");
        assert_eq!(phone.h.selected, None, "no chat is auto-selected on Android cold start");
        assert_eq!(phone.h.sessions.len(), 2);
        assert_eq!(phone.h.chats["a"].items.len(), 6, "cached transcript stays ready for tapping");
        // Verify narrow phone UI renders the conversations list (sidebar) rather than the chat pane.
        let mut rt = rune::Runtime::new(phone, crate::view, (393.0, 873.0), rune::Env::new(true, 2.75));
        for _ in 0..3 {
            rt.frame(0.016);
        }
        assert!(rt.presented("settings").is_some(), "sidebar conversations panel is visible on phone cold start");
        assert!(rt.presented("chat-pane").is_none(), "chat pane is hidden behind conversations panel");
        rt.update(|s, _| {
            s.h.chats.get_mut("a").unwrap().unread = true;
            s.on_inbound(Inbound::Connected);
        });
        assert!(rt.state.h.chats["a"].unread, "connecting on list view does not clear unread state");
        assert!(
            !rt.state.h.sent.iter().any(|f| f["method"] == "session.get"),
            "no unsolicited session.get when starting on conversations list"
        );
        // Tapping a chat from the list opens it normally.
        rt.update(|s, _| s.open(Some("a".into())));
        for _ in 0..3 {
            rt.frame(0.016);
        }
        assert!(!rt.state.list_open);
        assert_eq!(rt.state.h.selected.as_deref(), Some("a"));
        assert!(rt.presented("chat-pane").is_some(), "tapping a chat shows the chat pane");

        // Notification cold start on Android still overrides the list landing and resumes first on connect.
        let mut notified = crate::new_state(Net::start(|_| {}), c);
        notified.init_from_cache(Some(f.0.clone()), false);
        assert!(notified.list_open && notified.h.selected.is_none());
        notified.open_pushed(crate::PendingOpen::Chat("b".into()));
        assert!(!notified.list_open, "tapped notification leaves conversations list");
        assert_eq!(notified.h.selected.as_deref(), Some("b"));
        notified.on_inbound(Inbound::Connected);
        let methods: Vec<(&str, Option<&str>)> = notified
            .h
            .sent
            .iter()
            .filter_map(|f| Some((f["method"].as_str()?, f["params"]["session_id"].as_str())))
            .collect();
        let resume_pos = methods.iter().position(|&(m, sid)| m == "session.get" && sid == Some("b")).expect("notified chat loaded");
        let list_pos = methods.iter().position(|&(m, _)| m == "session.list").expect("session.list sent");
        assert!(resume_pos < list_pos, "notification chat loads before listing: {methods:?}");
    }

    #[test]
    fn settings_change_clears_another_servers_cache() {
        let f = TempFile::new("settings");
        let c = cfg("127.0.0.1:9", "tok");
        save(&f.0, &snapshot(&seeded(), &key(&c).unwrap()));
        let mut s = state(&f, c.clone());
        s.load_cache(true);
        // `save_form` writes the config file: keep it in a scratch directory on all platforms.
        let home = f.0.parent().unwrap().join("home");
        struct EnvGuard {
            key: &'static str,
            prev: Option<std::ffi::OsString>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                unsafe {
                    if let Some(v) = &self.prev {
                        std::env::set_var(self.key, v);
                    } else {
                        std::env::remove_var(self.key);
                    }
                }
            }
        }
        let key_name = if cfg!(windows) { "APPDATA" } else { "XDG_CONFIG_HOME" };
        let _guard = EnvGuard { key: key_name, prev: std::env::var_os(key_name) };
        // SAFETY: only this test mutates the config dir variable while it is set.
        unsafe { std::env::set_var(key_name, &home) };

        // The same settings saved again: the cache stays, and the list comes back from it.
        s.save_form();
        assert!(f.0.exists());
        assert_eq!(s.h.sessions.len(), 2);
        assert_eq!(s.h.selected, None);

        // Another token: the old account's cache is dropped, and nothing of it shows.
        s.form.token = rune::TextEdit::new("other");
        s.save_form();
        assert!(!f.0.exists(), "the cache is cleared");
        assert!(s.h.sessions.is_empty() && s.h.chats.keys().all(|k| k.is_empty()) && s.h.selected.is_none());

        // Another server: same.
        save(&f.0, &snapshot(&seeded(), &key(&s.cfg).unwrap()));
        s.form.url = rune::TextEdit::new("127.0.0.2:9");
        s.save_form();
        assert!(!f.0.exists());
        assert!(s.h.sessions.is_empty());
        s.h.net().stop();
    }
}
