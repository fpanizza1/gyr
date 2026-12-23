//! The saved connection and view preferences: `%APPDATA%\gyr\config.json` on Windows,
//! `$XDG_CONFIG_HOME/gyr/config.json` (or `~/.config/...`) on Linux/macOS, and the app's private files
//! directory on Android.
//!
//! Like other Gyr clients, the credential is stored in plain text and
//! protected by the file living in the user's own profile directory.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::hermes::Provider;
use crate::net::{Access, Auth, Target};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatDefaults {
    pub model: (String, String),
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub chat_defaults: Option<ChatDefaults>,
    pub url: String,
    /// `"token"` or `"password"`.
    pub mode: String,
    pub token: String,
    pub username: String,
    pub password: String,
    /// A Cloudflare Access service token's client ID and secret, when the backend sits behind
    /// Access (both empty otherwise).
    pub access_id: String,
    pub access_secret: String,
    /// `"light"`, `"dark"`, or empty to follow the system.
    pub theme: String,
    pub accent: String,
    /// Android launcher icon color: `"mint"` (default), `"amber"`, `"ice"`, `"crimson"`, or `"titanium"`.
    pub app_icon: String,
    /// Provider slugs toggled off by default (e.g. `"openrouter"`). All models under a hidden
    /// provider are hidden unless individually re-enabled in [`Self::shown_models`].
    pub hidden_providers: Vec<String>,
    /// Models individually hidden under an enabled provider, keyed as `"<provider_slug>::<model_id>"`.
    /// Using `"::"` as separator avoids ambiguity with `'/'` inside aggregator model IDs
    /// (such as `"openrouter::anthropic/claude-3.5-sonnet"`).
    pub hidden_models: Vec<String>,
    /// Models individually re-enabled under a hidden provider, keyed as `"<provider_slug>::<model_id>"`.
    pub shown_models: Vec<String>,
}

impl Config {
    /// Unambiguous persistence key for a model under `provider`: `"<provider>::<model>"`.
    pub fn model_key(provider: &str, model: &str) -> String {
        format!("{provider}::{model}")
    }

    /// Whether `provider` (by slug) has any models enabled in the chat model selector.
    pub fn is_provider_visible(&self, provider: &str) -> bool {
        if !self.hidden_providers.iter().any(|p| p == provider) {
            return true;
        }
        let prefix = format!("{provider}::");
        self.shown_models.iter().any(|k| k.starts_with(&prefix))
    }

    /// Whether `model` under `provider` is currently hidden from the chat model selector.
    #[allow(dead_code)]
    pub fn is_model_hidden(&self, provider: &str, model: &str) -> bool {
        !self.is_model_visible(provider, model)
    }

    /// Whether `model` under `provider` appears in the chat model selector.
    pub fn is_model_visible(&self, provider: &str, model: &str) -> bool {
        let key = Self::model_key(provider, model);
        if self.hidden_providers.iter().any(|p| p == provider) {
            self.shown_models.iter().any(|k| k == &key)
        } else {
            !self.hidden_models.iter().any(|k| k == &key)
        }
    }

    /// Shows or hides every model under `provider` in the chat model selector.
    /// Turning a provider off hides all of its models (clearing any individual overrides);
    /// individual models can then be turned back on one by one via [`Self::set_model_visible`].
    pub fn set_provider_visible(&mut self, provider: &str, visible: bool) {
        let prefix = format!("{provider}::");
        self.hidden_models.retain(|k| !k.starts_with(&prefix));
        self.shown_models.retain(|k| !k.starts_with(&prefix));
        if visible {
            self.hidden_providers.retain(|p| p != provider);
        } else if !self.hidden_providers.iter().any(|p| p == provider) {
            self.hidden_providers.push(provider.to_owned());
        }
    }

    /// Shows or hides one model under `provider` in the chat model selector, even if its provider
    /// was previously turned off.
    pub fn set_model_visible(&mut self, provider: &str, model: &str, visible: bool) {
        let key = Self::model_key(provider, model);
        if self.hidden_providers.iter().any(|p| p == provider) {
            self.hidden_models.retain(|k| k != &key);
            if visible {
                if !self.shown_models.iter().any(|k| k == &key) {
                    self.shown_models.push(key);
                }
            } else {
                self.shown_models.retain(|k| k != &key);
            }
        } else {
            self.shown_models.retain(|k| k != &key);
            if visible {
                self.hidden_models.retain(|k| k != &key);
            } else if !self.hidden_models.iter().any(|k| k == &key) {
                self.hidden_models.push(key);
            }
        }
    }

    /// True when any provider or model has been hidden.
    pub fn has_hidden_models(&self) -> bool {
        !self.hidden_providers.is_empty() || !self.hidden_models.is_empty()
    }

    /// Clears all hidden provider and model choices so everything appears in the selector again.
    pub fn show_all_models(&mut self) {
        self.hidden_providers.clear();
        self.hidden_models.clear();
        self.shown_models.clear();
    }

    /// Filters `providers` for the chat model selector, omitting hidden models
    /// and any provider left with no visible models.
    pub fn visible_providers(&self, providers: &[Provider]) -> Vec<Provider> {
        providers
            .iter()
            .filter_map(|p| {
                let models: Vec<String> = p.models.iter().filter(|m| self.is_model_visible(&p.slug, m)).cloned().collect();
                (!models.is_empty()).then(|| Provider { slug: p.slug.clone(), name: p.name.clone(), models })
            })
            .collect()
    }

    /// The chosen colour scheme: the window chrome's, and (resolved against the system's) the kit's.
    pub fn color_scheme(&self) -> rune::ColorScheme {
        match self.theme.as_str() {
            "light" => rune::ColorScheme::Light,
            "dark" => rune::ColorScheme::Dark,
            _ => rune::ColorScheme::System,
        }
    }

    pub fn target(&self) -> Option<Target> {
        if self.url.trim().is_empty() {
            return None;
        }
        let auth = if self.mode == "password" {
            Auth::Password { username: self.username.clone(), password: self.password.clone() }
        } else {
            Auth::Token(self.token.trim().to_owned())
        };
        let access = (!self.access_id.trim().is_empty())
            .then(|| Access { id: self.access_id.trim().to_owned(), secret: self.access_secret.trim().to_owned() });
        Some(Target { base: normalize_url(&self.url), auth, access })
    }
}

/// `homelab:9130` → `http://homelab:9130`; trailing slashes dropped.
pub fn normalize_url(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/');
    if raw.contains("://") { raw.to_owned() } else { format!("http://{raw}") }
}

/// The Android package (`android/AndroidManifest.xml`): its private files directory holds the config.
#[cfg(target_os = "android")]
pub const ANDROID_PACKAGE: &str = "app.gyr";

#[cfg(target_os = "android")]
pub(crate) fn path() -> Option<PathBuf> {
    // No `HOME` or `XDG_*` in an app process; the app's own internal storage is private to it.
    Some(PathBuf::from(format!("/data/data/{ANDROID_PACKAGE}/files/config.json")))
}

#[cfg(not(target_os = "android"))]
pub(crate) fn path() -> Option<PathBuf> {
    let dir = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }?;
    Some(dir.join("gyr").join("config.json"))
}

pub fn load() -> Config {
    // `GYR_URL` / `GYR_KEY` (or `GYR_TOKEN`) override the file, handy for a first run or a script.
    let mut cfg: Config = path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if let Ok(url) = std::env::var("GYR_URL") {
        cfg.url = url;
    }
    if let Ok(key) = std::env::var("GYR_KEY").or_else(|_| std::env::var("GYR_TOKEN")) {
        cfg.mode = "token".into();
        cfg.token = key;
    }
    cfg
}

pub fn save(cfg: &Config) {
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_providers() -> Vec<Provider> {
        vec![
            Provider {
                slug: "anthropic".into(),
                name: "Anthropic".into(),
                models: vec!["claude-opus-5-5".into(), "claude-sonnet-5-5".into(), "claude-haiku-5-5".into()],
            },
            Provider {
                slug: "openrouter".into(),
                name: "OpenRouter".into(),
                models: vec!["anthropic/claude-3.5-sonnet".into(), "deepseek/deepseek-r1".into()],
            },
        ]
    }

    #[test]
    fn old_config_json_without_visibility_fields_deserializes_cleanly() {
        let old_json = r#"{
            "url": "http://homelab.lan:9130",
            "mode": "token",
            "token": "secret",
            "theme": "dark"
        }"#;
        let cfg: Config = serde_json::from_str(old_json).expect("old config deserializes");
        assert_eq!(cfg.url, "http://homelab.lan:9130");
        assert_eq!(cfg.theme, "dark");
        assert!(cfg.hidden_providers.is_empty());
        assert!(cfg.hidden_models.is_empty());
        assert!(!cfg.has_hidden_models());
    }

    #[test]
    fn visibility_fields_round_trip_through_json() {
        let mut cfg = Config { url: "http://homelab.lan:9130".into(), ..Default::default() };
        cfg.set_provider_visible("deepseek", false);
        cfg.set_provider_visible("deepseek", false); // idempotent
        cfg.set_model_visible("openrouter", "anthropic/claude-3.5-sonnet", false);
        cfg.set_model_visible("openrouter", "anthropic/claude-3.5-sonnet", false); // idempotent

        let json = serde_json::to_string(&cfg).expect("serialize");
        let back: Config = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.hidden_providers, vec!["deepseek"]);
        assert_eq!(back.hidden_models, vec!["openrouter::anthropic/claude-3.5-sonnet"]);
        assert!(!back.is_provider_visible("deepseek"));
        assert!(back.is_provider_visible("openrouter"));
        assert!(!back.is_model_visible("openrouter", "anthropic/claude-3.5-sonnet"));
        assert!(back.is_model_visible("openrouter", "deepseek/deepseek-r1"));
        assert!(back.has_hidden_models());
    }

    #[test]
    fn visible_providers_filters_hidden_providers_models_and_all_hidden() {
        let providers = sample_providers();
        let mut cfg = Config::default();

        // Default: everything visible.
        let all = cfg.visible_providers(&providers);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].models.len(), 3);
        assert_eq!(all[1].models.len(), 2);

        // Hide one model (with a slash in its id) under openrouter: other model remains.
        cfg.set_model_visible("openrouter", "anthropic/claude-3.5-sonnet", false);
        let filtered = cfg.visible_providers(&providers);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[1].models, vec!["deepseek/deepseek-r1"]);

        // Hide an entire provider: every model under it turns off.
        cfg.set_provider_visible("anthropic", false);
        assert!(!cfg.is_model_visible("anthropic", "claude-opus-5-5"));
        assert!(!cfg.is_model_visible("anthropic", "claude-sonnet-5-5"));
        assert!(!cfg.is_model_visible("anthropic", "claude-haiku-5-5"));
        let filtered = cfg.visible_providers(&providers);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].slug, "openrouter");
        assert_eq!(filtered[0].models, vec!["deepseek/deepseek-r1"]);

        // Re-enable a single model under the disabled provider: only that model comes back.
        cfg.set_model_visible("anthropic", "claude-sonnet-5-5", true);
        assert!(cfg.is_provider_visible("anthropic"));
        assert!(cfg.is_model_visible("anthropic", "claude-sonnet-5-5"));
        assert!(!cfg.is_model_visible("anthropic", "claude-opus-5-5"));
        let filtered = cfg.visible_providers(&providers);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].slug, "anthropic");
        assert_eq!(filtered[0].models, vec!["claude-sonnet-5-5"]);

        // Turn the provider off again -> clears the individual re-enabled model too.
        cfg.set_provider_visible("anthropic", false);
        assert!(!cfg.is_model_visible("anthropic", "claude-sonnet-5-5"));

        // Hide the last remaining visible model: provider group disappears, result is empty.
        cfg.set_model_visible("openrouter", "deepseek/deepseek-r1", false);
        assert!(cfg.visible_providers(&providers).is_empty());

        // Show all restores everything.
        cfg.show_all_models();
        assert!(!cfg.has_hidden_models());
        let restored = cfg.visible_providers(&providers);
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].models.len(), 3);
        assert_eq!(restored[1].models.len(), 2);
    }
}
