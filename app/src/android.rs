//! Android: notifications are pushes from Gyr, posted by the Kotlin side
//! (`app.gyr.GyrPushService`); `rune-notify` has no Android backend, and nothing of the app
//! runs in the background. A tapped notification reaches the UI here: `GyrNotify.nativeOpenChat`
//! and `nativeOpenCron` hand it to the function [`on_open`] registered. `GyrPush.nativeSetPush`
//! hands over this install's push registration (install id, FCM token, key) for [`on_push`]'s
//! function to send to the Gyr server. An update the app downloaded goes the other way: [`install`] hands its
//! APK to `GyrUpdate`'s installer thread, which waits in `nativeNextInstall`.

use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Condvar, LazyLock, Mutex};

use jni_sys::{JNIEnv, jboolean, jclass, jlong, jstring};

/// What a tapped notification opens.
pub enum Open {
    /// A chat (session id): its reply finished, or it waits for an approval or an answer.
    Chat(String),
    /// The latest run of a scheduled task (its name).
    Cron(String),
}

type OpenFn = Box<dyn Fn(Open) + Send>;
/// Opens it in the UI, once the app has registered how; until then a tapped notification waits.
static OPEN: Mutex<(Option<OpenFn>, Option<Open>)> = Mutex::new((None, None));

/// Routes tapped notifications to `open`, including one tapped before the app started.
pub fn on_open(open: impl Fn(Open) + Send + 'static) {
    let mut slot = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(what) = slot.1.take() {
        open(what);
    }
    slot.0 = Some(Box::new(open));
}

fn open(what: Open) {
    let mut slot = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    match &slot.0 {
        Some(open) => open(what),
        None => slot.1 = Some(what),
    }
}

/// This install's push registration, as `/api/plugins/gyr/register` takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Push {
    pub device: String,
    pub token: String,
    pub key: String,
    pub name: String,
}

type PushFn = Box<dyn Fn(Push) + Send>;
/// Hands it to the app, once the app has registered how; until then the newest one waits.
static PUSH: Mutex<(Option<PushFn>, Option<Push>)> = Mutex::new((None, None));

/// Routes push registrations to `set`, including one made before the app started.
pub fn on_push(set: impl Fn(Push) + Send + 'static) {
    let mut slot = PUSH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(push) = slot.1.take() {
        set(push);
    }
    slot.0 = Some(Box::new(set));
}

/// `GyrPush.nativeSetPush(device, token, key, name)`: this install's push registration.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrPush_nativeSetPush(
    env: *mut JNIEnv,
    _class: jclass,
    device: jstring,
    token: jstring,
    key: jstring,
    name: jstring,
) {
    // SAFETY: called by ART with a valid env and live (or null) string references.
    let (device, token, key, name) = unsafe { (rust_string(env, device), rust_string(env, token), rust_string(env, key), rust_string(env, name)) };
    let (Some(device), Some(token), Some(key)) = (device, token, key) else { return };
    let push = Push { device, token, key, name: name.unwrap_or_default() };
    let mut slot = PUSH.lock().unwrap_or_else(|e| e.into_inner());
    match &slot.0 {
        Some(set) => set(push),
        None => slot.1 = Some(push),
    }
}

/// `GyrNotify.nativeOpenChat(chat)`: a notification for `chat` was tapped.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrNotify_nativeOpenChat(env: *mut JNIEnv, _class: jclass, chat: jstring) {
    // SAFETY: called by ART with a valid env and a live (or null) string reference.
    if let Some(chat) = unsafe { rust_string(env, chat) } {
        open(Open::Chat(chat));
    }
}

/// `GyrNotify.nativeOpenCron(job)`: a notification for scheduled task `job` was tapped.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrNotify_nativeOpenCron(env: *mut JNIEnv, _class: jclass, job: jstring) {
    // SAFETY: called by ART with a valid env and a live (or null) string reference.
    if let Some(job) = unsafe { rust_string(env, job) } {
        open(Open::Cron(job));
    }
}

/// The APK to install next, for `GyrUpdate`'s installer thread.
static INSTALL: Mutex<Option<String>> = Mutex::new(None);
static INSTALL_READY: Condvar = Condvar::new();

/// Hands the downloaded APK at `path` to the system installer (through `GyrUpdate`).
pub fn install(path: &str) {
    *INSTALL.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_owned());
    INSTALL_READY.notify_all();
}

type FailedFn = Box<dyn Fn(String) + Send>;
static INSTALL_FAILED: Mutex<Option<FailedFn>> = Mutex::new(None);

/// Routes an install that failed or was cancelled (its message) to `failed`.
pub fn on_install_failed(failed: impl Fn(String) + Send + 'static) {
    *INSTALL_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(failed));
}

/// `GyrUpdate.nativeNextInstall()`: blocks the installer thread until there is an APK to
/// install, and returns its path.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrUpdate_nativeNextInstall(env: *mut JNIEnv, _class: jclass) -> jstring {
    let mut slot = INSTALL.lock().unwrap_or_else(|e| e.into_inner());
    let path = loop {
        if let Some(p) = slot.take() {
            break p;
        }
        slot = INSTALL_READY.wait(slot).unwrap_or_else(|e| e.into_inner());
    };
    drop(slot);
    let Ok(c) = CString::new(path) else { return ptr::null_mut() };
    // SAFETY: called by ART with a valid env; `c` is NUL-terminated (an ASCII path, so valid modified UTF-8).
    unsafe { ((**env).NewStringUTF.unwrap())(env, c.as_ptr()) }
}

/// `GyrUpdate.nativeInstallFailed(message)`: the install failed or the user cancelled it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrUpdate_nativeInstallFailed(env: *mut JNIEnv, _class: jclass, message: jstring) {
    // SAFETY: called by ART with a valid env and a live (or null) string reference.
    let message = unsafe { rust_string(env, message) }.unwrap_or_default();
    if let Some(f) = &*INSTALL_FAILED.lock().unwrap_or_else(|e| e.into_inner()) {
        f(message);
    }
}

/// A Rust string from a Java one (UTF-16).
unsafe fn rust_string(env: *mut JNIEnv, s: jstring) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: `env` is valid for this thread and `s` a live string reference.
    unsafe {
        let f = &**env;
        let len = (f.GetStringLength.unwrap())(env, s);
        let chars = (f.GetStringChars.unwrap())(env, s, ptr::null_mut());
        if chars.is_null() {
            return None;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(chars, len.max(0) as usize));
        (f.ReleaseStringChars.unwrap())(env, s, chars);
        Some(out)
    }
}

/// A Java string from a Rust UTF-8 string (UTF-16, handling arbitrary Unicode filenames cleanly).
unsafe fn java_string(env: *mut JNIEnv, s: &str) -> jstring {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    // SAFETY: `env` is valid for this thread; `utf16` lives across `NewString`.
    unsafe { ((**env).NewString.unwrap())(env, utf16.as_ptr(), utf16.len() as i32) }
}

// -- Saving downloaded files into MediaStore.Downloads (`GyrFiles.kt`) ----

static NEXT_SAVE_ID: AtomicU64 = AtomicU64::new(1);
static SAVE_QUEUE: LazyLock<(Mutex<VecDeque<String>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(VecDeque::new()), Condvar::new()));
static SAVE_WAITERS: LazyLock<Mutex<HashMap<u64, SyncSender<Result<String, String>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Hands the staged file at `src_path` to `GyrFiles` to save into `MediaStore.Downloads`,
/// blocking the worker thread until Android finishes and returning the saved display name.
pub fn save_download(src_path: &Path, filename: &str, mime: &str) -> Result<String, String> {
    let id = NEXT_SAVE_ID.fetch_add(1, Ordering::Relaxed);
    let clean = |s: &str| s.replace(['\n', '\r'], " ");
    let payload = format!("{id}\n{}\n{}\n{}", clean(filename), clean(mime), clean(&src_path.to_string_lossy()));
    let (tx, rx) = mpsc::sync_channel(1);
    SAVE_WAITERS.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
    {
        let (lock, cv) = &*SAVE_QUEUE;
        lock.lock().unwrap_or_else(|e| e.into_inner()).push_back(payload);
        cv.notify_one();
    }
    match rx.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(res) => res,
        Err(_) => {
            SAVE_WAITERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            Err("Timed out saving file to Downloads".into())
        }
    }
}

/// `GyrFiles.nativeNextSave()`: blocks the downloads worker thread until there is a file to save.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrFiles_nativeNextSave(env: *mut JNIEnv, _class: jclass) -> jstring {
    let (lock, cv) = &*SAVE_QUEUE;
    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
    let payload = loop {
        if let Some(p) = q.pop_front() {
            break p;
        }
        q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
    };
    drop(q);
    // SAFETY: called by ART with a valid JNIEnv.
    unsafe { java_string(env, &payload) }
}

/// `GyrFiles.nativeSaveResult(id, ok, detail)`: delivers the save outcome back to the waiting thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrFiles_nativeSaveResult(
    env: *mut JNIEnv,
    _class: jclass,
    id: jlong,
    ok: jboolean,
    detail: jstring,
) {
    // SAFETY: called by ART with a valid env and live (or null) string reference.
    let detail = unsafe { rust_string(env, detail) }.unwrap_or_default();
    if let Some(tx) = SAVE_WAITERS.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id as u64)) {
        let _ = tx.send(if ok != 0 { Ok(detail) } else { Err(detail) });
    }
}

// -- Switching the launcher icon (`GyrIcon.kt`) ----

static ICON: Mutex<Option<String>> = Mutex::new(None);
static ICON_READY: Condvar = Condvar::new();

/// Requests `GyrIcon` to switch the launcher icon to `color` (`"mint"`, `"amber"`, `"ice"`,
/// `"crimson"`, or `"titanium"`).
pub fn set_icon(color: &str) {
    *ICON.lock().unwrap_or_else(|e| e.into_inner()) = Some(color.to_owned());
    ICON_READY.notify_all();
}

/// `GyrIcon.nativeNextIcon()`: blocks the icon worker thread until a new icon color is requested.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_gyr_GyrIcon_nativeNextIcon(env: *mut JNIEnv, _class: jclass) -> jstring {
    let mut slot = ICON.lock().unwrap_or_else(|e| e.into_inner());
    let color = loop {
        if let Some(c) = slot.take() {
            break c;
        }
        slot = ICON_READY.wait(slot).unwrap_or_else(|e| e.into_inner());
    };
    drop(slot);
    // SAFETY: called by ART with a valid JNIEnv.
    unsafe { java_string(env, &color) }
}
