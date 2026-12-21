//! API key management on the desktop UI, ported from the macOS app's
//! `KeychainStore` / `KeyCheck` shape: the UI keeps a small key store per
//! vendor (Windows Credential Manager / Linux Secret Service when available,
//! else an owner-only file in `~/.freefall/keys.json`), validates a pasted
//! key with one free request before saving it, and hands only the needed
//! keys to the brain this UI starts (as environment variables, only that
//! child's, never arguments, files of the brain, logs or the network).
//!
//! The macOS app keeps keys in the login Keychain. On Linux and Windows the
//! UI keeps them in `~/.freefall/keys.json` (mode 0600, folder 0700) so they
//! survive restarts: a key is never written into `ui-settings.json`, logs
//! or arguments.

use std::path::PathBuf;

/// The vendors with a key and where to get one (Settings > Models).
pub struct Vendor {
    pub name: &'static str,
    pub vendor: &'static str,
    pub env: &'static str,
    pub default_model: &'static str,
    pub key_hint: &'static str,
}

pub const VENDORS: [Vendor; 5] = [
    Vendor {
        name: "OpenRouter",
        vendor: "openrouter",
        env: "OPENROUTER_API_KEY",
        default_model: "anthropic/claude-haiku-5.5",
        key_hint: "openrouter.ai/keys",
    },
    Vendor {
        name: "OpenAI",
        vendor: "openai",
        env: "OPENAI_API_KEY",
        default_model: "gpt-6-luna",
        key_hint: "platform.openai.com/api-keys",
    },
    Vendor {
        name: "Anthropic",
        vendor: "anthropic",
        env: "ANTHROPIC_API_KEY",
        default_model: "claude-haiku-5-5",
        key_hint: "console.anthropic.com/settings/keys",
    },
    Vendor {
        name: "Gemini",
        vendor: "gemini",
        env: "GEMINI_API_KEY",
        default_model: "gemini-3.1-flash-lite",
        key_hint: "aistudio.google.com/apikey",
    },
    Vendor {
        name: "DeepSeek",
        vendor: "deepseek",
        env: "DEEPSEEK_API_KEY",
        default_model: "deepseek-flash",
        key_hint: "platform.deepseek.com/api_keys",
    },
];

/// The providers the Settings picker offers (name, vendor prefix, default
/// model, needs a key, hint), in the macOS app's order. `ChatGPT plan` and
/// `Local` need no key; the Demo model is scripted.
pub struct Provider {
    pub name: &'static str,
    pub vendor: &'static str,
    pub env: Option<&'static str>,
    pub default_model: &'static str,
    pub hint: &'static str,
}

pub const PROVIDERS: [Provider; 8] = [
    Provider {
        name: "OpenRouter",
        vendor: "openrouter",
        env: Some("OPENROUTER_API_KEY"),
        default_model: "anthropic/claude-haiku-5.5",
        hint: "One key for many models: openrouter.ai/keys",
    },
    Provider {
        name: "OpenAI",
        vendor: "openai",
        env: Some("OPENAI_API_KEY"),
        default_model: "gpt-6-luna",
        hint: "platform.openai.com/api-keys",
    },
    Provider {
        name: "Anthropic",
        vendor: "anthropic",
        env: Some("ANTHROPIC_API_KEY"),
        default_model: "claude-haiku-5-5",
        hint: "console.anthropic.com/settings/keys",
    },
    Provider {
        name: "Gemini",
        vendor: "gemini",
        env: Some("GEMINI_API_KEY"),
        default_model: "gemini-3.1-flash-lite",
        hint: "aistudio.google.com/apikey",
    },
    Provider {
        name: "DeepSeek",
        vendor: "deepseek",
        env: Some("DEEPSEEK_API_KEY"),
        default_model: "deepseek-flash",
        hint: "platform.deepseek.com/api_keys",
    },
    Provider {
        name: "Local",
        vendor: "ollama",
        env: None,
        default_model: "qwen3-vl:4b-instruct",
        hint: "Runs on this computer with Ollama, no key needed",
    },
    Provider {
        name: "ChatGPT plan",
        vendor: "chatgpt",
        env: None,
        default_model: "default",
        hint: "Uses your own Codex CLI (codex login), no API key",
    },
    Provider {
        name: "Demo",
        vendor: "fake",
        env: None,
        default_model: "demo",
        hint: "A scripted model for a first look: no key, no network",
    },
];

pub fn provider_by_name(name: &str) -> &'static Provider {
    PROVIDERS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
        .or_else(|| PROVIDERS.iter().find(|p| p.vendor == name.trim().to_ascii_lowercase()))
        .unwrap_or(&PROVIDERS[7])
}

/// The provider whose vendor prefix `spec` starts with, if any.
pub fn provider_of_spec(spec: &str) -> Option<&'static Provider> {
    let vendor = spec
        .split_once(':')
        .map_or(spec, |(v, _)| v)
        .trim()
        .to_ascii_lowercase();
    PROVIDERS.iter().find(|p| p.vendor == vendor)
}

pub fn provider_spec(provider: &str, model: &str) -> String {
    let p = provider_by_name(provider);
    let m = model.trim();
    if p.vendor == "fake" {
        "fake:demo".into()
    } else if m.is_empty() {
        format!("{}:{}", p.vendor, p.default_model)
    } else if m.starts_with(&format!("{}:", p.vendor)) {
        m.to_string()
    } else {
        format!("{}:{m}", p.vendor)
    }
}

/// A pasted key's verdict before it is saved (one free request that lists
/// models or describes the key; no screenshot, no prompt, nothing billed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyVerdict {
    Valid,
    Limited,
    Refused,
    Unreachable,
    NotVerified,
}

impl KeyVerdict {
    pub fn saves(self) -> bool {
        matches!(self, KeyVerdict::Valid | KeyVerdict::Limited | KeyVerdict::NotVerified)
    }
    pub fn message(self) -> &'static str {
        match self {
            KeyVerdict::Valid => "Key checked and saved.",
            KeyVerdict::Limited => {
                "Key accepted and saved, but the company says it is over its limit or out of credit."
            }
            KeyVerdict::Refused => "The company refused this key. Check it and paste it again.",
            KeyVerdict::Unreachable => "Could not check the key (no connection?).",
            KeyVerdict::NotVerified => "Saved, not verified: your custom base URL could not confirm the key.",
        }
    }
}

/// What a key check sends, and where (the brain's vendor and default base
/// URL, DEFAULT_BASE_URLS in src/freefall/config.py). The key travels only
/// in the request's auth header to that company (or the user's base URL).
#[derive(Debug, Clone, PartialEq)]
pub struct CheckPlan {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub custom: bool,
}

/// The default base URL of a vendor (`DEFAULT_BASE_URLS` in the brain).
pub fn default_base(vendor: &str) -> Option<&'static str> {
    Some(match vendor {
        "openai" => "https://api.openai.com/v1",
        "anthropic" => "https://api.anthropic.com/v1",
        "gemini" => "https://generativelanguage.googleapis.com/v1beta",
        "openrouter" => "https://openrouter.ai/api/v1",
        "deepseek" => "https://api.deepseek.com",
        _ => return None,
    })
}

/// The check's path under the base URL and the auth header.
fn route(vendor: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match vendor {
        "openai" => ("/models", "Bearer", "Authorization"),
        "anthropic" => ("/models", "x-api-key", "x-api-key"),
        "gemini" => ("/models", "x-goog-api-key", "x-goog-api-key"),
        "openrouter" => ("/key", "Bearer", "Authorization"),
        "deepseek" => ("/models", "Bearer", "Authorization"),
        _ => return None,
    })
}

/// Would the brain send keys to this base URL? Same rule as `check_base_url`
/// in the brain's config: http or https with a host, no credentials in the
/// URL, cleartext http only to this computer (or FREEFALL_ALLOW_CLEARTEXT_BASE_URL=1).
pub fn brain_allows(base: &str, allow_cleartext: bool) -> bool {
    let Some((scheme, rest)) = base.split_once("://") else {
        return false;
    };
    let scheme = scheme.to_ascii_lowercase();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('(') {
        return false;
    }
    let host = if authority.starts_with('[') {
        authority.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return false;
    }
    match scheme.as_str() {
        "https" => true,
        "http" => allow_cleartext || is_loopback(host),
        _ => false,
    }
}

fn is_loopback(host: &str) -> bool {
    let h = host.trim_end_matches('.');
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The check for a provider and a custom base URL (None/empty: the company's
/// own API). A custom URL the brain would refuse is not sent the key
/// (NotVerified on save).
pub fn check_plan(vendor: &str, key: &str, custom_base: Option<&str>, allow_cleartext: bool) -> Option<CheckPlan> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let (path, kind, header) = route(vendor)?;
    let header: &'static str = header;
    let default = default_base(vendor)?;
    let custom = custom_base.map(|b| b.trim().trim_end_matches('/')).unwrap_or("");
    let is_custom = !custom.is_empty() && custom != default;
    if is_custom && !brain_allows(custom, allow_cleartext) {
        return None;
    }
    let base = if is_custom { custom } else { default };
    let value = match kind {
        "Bearer" => format!("Bearer {key}"),
        _ => key.to_string(),
    };
    let mut headers = vec![(header.to_string(), value)];
    if vendor == "anthropic" {
        headers.push(("anthropic-version".to_string(), "2023-06-01".into()));
    }
    Some(CheckPlan {
        url: format!("{base}{path}"),
        headers,
        custom: is_custom,
    })
}

/// The HTTP status of the check -> a verdict. None = no response at all. A
/// custom base URL with no usable answer saves the key as not verified, but
/// a refusal is still a refusal.
pub fn verdict(status: Option<u16>, custom: bool) -> KeyVerdict {
    match status {
        Some(200..=299) => KeyVerdict::Valid,
        Some(401 | 403) => KeyVerdict::Refused,
        Some(429) => KeyVerdict::Limited,
        Some(_) | None if custom => KeyVerdict::NotVerified,
        Some(_) => KeyVerdict::Unreachable,
        None => KeyVerdict::Unreachable,
    }
}

/// Run a key check (one free request; the body is ignored).
pub fn run_check(plan: &CheckPlan) -> KeyVerdict {
    let res = crate::http::get(&plan.url, &plan.headers);
    verdict(res.status, plan.custom)
}

/// `~/.freefall/keys.json`: the keys saved in the UI (`vendor` -> key),
/// mode 0600 in a 0700 folder. Never in `ui-settings.json`, logs or args;
/// handed only to the brain this UI starts, as environment variables.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyStore {
    pub path: Option<PathBuf>,
    pub keys: std::collections::BTreeMap<String, String>,
}

impl KeyStore {
    pub fn default_store() -> KeyStore {
        let path = freefall_client_core::consent::default_path().map(|p| p.with_file_name("keys.json"));
        KeyStore::at(path)
    }

    pub fn at(path: Option<PathBuf>) -> KeyStore {
        let mut keys = std::collections::BTreeMap::new();
        if let Some(p) = &path
            && let Ok(text) = std::fs::read_to_string(p)
            && let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text)
        {
            for (vendor, value) in map {
                if let Some(key) = value.as_str().filter(|k| !k.is_empty()) {
                    keys.insert(vendor, key.to_string());
                }
            }
        }
        KeyStore { path, keys }
    }

    pub fn get(&self, vendor: &str) -> Option<&str> {
        self.keys.get(vendor).map(String::as_str)
    }

    pub fn has(&self, env: &str) -> bool {
        self.keys.values().any(|k| !k.is_empty())
            && VENDORS.iter().any(|v| v.env == env && self.keys.contains_key(v.vendor))
    }

    pub fn set(&mut self, vendor: &str, key: &str) -> Result<(), String> {
        let key = key.trim();
        if key.is_empty() {
            self.keys.remove(vendor);
        } else {
            self.keys.insert(vendor.to_string(), key.to_string());
        }
        self.save()
    }

    pub fn remove(&mut self, vendor: &str) -> Result<(), String> {
        self.keys.remove(vendor);
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Err("no home folder to save keys in".into());
        };
        if let Some(dir) = path.parent()
            && !dir.is_dir()
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
            }
            #[cfg(not(unix))]
            {
                let _ = std::fs::create_dir_all(dir);
            }
        }
        let body: std::collections::BTreeMap<&String, &String> = self.keys.iter().collect();
        let text = serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?;
        std::fs::write(path, &text).map_err(|e| format!("cannot save keys: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// The key env vars handed to the brain this UI starts: the selected model's
/// key, the Live model's key, and the OpenAI key (speech-to-text and the
/// safety checker when the user named them), like the macOS app's
/// `brainKeyAccounts`. Values come from the UI's key store or the app's own
/// environment (`FREEFALL_<VENDOR>_BASE_URL` honours a custom base URL too).
/// Never logged.
pub fn brain_keys(
    provider_spec: &str,
    live_provider: &str,
    store: &KeyStore,
    from_env: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let mut vendors: Vec<&'static str> = Vec::new();
    let mut add = |env: Option<&str>| {
        if let Some(v) = env.and_then(|e| VENDORS.iter().find(|x| x.env == e))
            && !vendors.contains(&v.vendor)
        {
            vendors.push(v.vendor);
        }
    };
    let prov_vendor = provider_spec.split_once(':').map(|(v, _)| v).unwrap_or(provider_spec);
    add(VENDORS
        .iter()
        .find(|v| v.vendor.eq_ignore_ascii_case(prov_vendor.trim()))
        .map(|v| v.env));
    let live_vendor = live_provider
        .split_once(':')
        .map(|(v, _)| v)
        .unwrap_or(live_provider)
        .trim()
        .to_ascii_lowercase();
    add(match live_vendor.as_str() {
        "gemini-live" | "gemini" | "gemini-duplex" => Some("GEMINI_API_KEY"),
        "openai-realtime" | "realtime" | "openai" => Some("OPENAI_API_KEY"),
        _ => None,
    });
    add(Some("OPENAI_API_KEY"));
    let mut out = Vec::new();
    for vendor in vendors {
        let Some(v) = VENDORS.iter().find(|x| x.vendor == vendor) else {
            continue;
        };
        if let Some(k) = store.get(vendor) {
            out.push((v.env.to_string(), k.to_string()));
        } else if let Some(k) = from_env(v.env).filter(|k| !k.is_empty()) {
            out.push((v.env.to_string(), k));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_map_to_specs_and_defaults() {
        assert_eq!(provider_spec("OpenRouter", ""), "openrouter:anthropic/claude-haiku-5.5");
        assert_eq!(provider_spec("OpenAI", "gpt-6-luna"), "openai:gpt-6-luna");
        assert_eq!(provider_spec("Demo", "x"), "fake:demo");
        assert_eq!(provider_of_spec("openai:gpt-6-luna").unwrap().name, "OpenAI");
        assert!(provider_of_spec("unknown:x").is_none());
        assert_eq!(provider_by_name("Demo").vendor, "fake");
        assert!(provider_by_name("Local").env.is_none());
    }

    #[test]
    fn key_check_plans_go_only_to_the_company_or_an_allowed_base_url() {
        let p = check_plan("openai", "sk-test", None, false).unwrap();
        assert_eq!(p.url, "https://api.openai.com/v1/models");
        assert_eq!(
            p.headers,
            vec![("Authorization".to_string(), "Bearer sk-test".to_string())]
        );
        assert!(!p.custom);
        let a = check_plan("anthropic", "sk-ant", None, false).unwrap();
        assert_eq!(a.headers[0], ("x-api-key".to_string(), "sk-ant".to_string()));
        assert_eq!(
            a.headers[1],
            ("anthropic-version".to_string(), "2023-06-01".to_string())
        );
        assert_eq!(check_plan("openai", "   ", None, false), None);
        assert_eq!(check_plan("ollama", "k", None, false), None);
        // A custom https base URL is used; an http one only on loopback or
        // with cleartext allowed; a URL with credentials is never sent the key.
        assert_eq!(
            check_plan("openai", "k", Some("https://gw.example/v1/"), false)
                .unwrap()
                .url,
            "https://gw.example/v1/models"
        );
        assert!(check_plan("openai", "k", Some("http://gw.example/v1"), false).is_none());
        assert!(check_plan("openai", "k", Some("http://127.0.0.1:8080/v1"), false).is_some());
        assert!(check_plan("openai", "k", Some("http://gw.example/v1"), true).is_some());
        assert!(check_plan("openai", "k", Some("https://u:p@gw.example/v1"), false).is_none());
        // Verdicts: 2xx valid, 401/403 refused, 429 limited, else custom not verified.
        assert_eq!(verdict(Some(200), false), KeyVerdict::Valid);
        assert_eq!(verdict(Some(401), false), KeyVerdict::Refused);
        assert_eq!(verdict(Some(429), false), KeyVerdict::Limited);
        assert_eq!(verdict(Some(500), false), KeyVerdict::Unreachable);
        assert_eq!(verdict(Some(500), true), KeyVerdict::NotVerified);
        assert_eq!(verdict(None, false), KeyVerdict::Unreachable);
        assert_eq!(verdict(None, true), KeyVerdict::NotVerified);
        assert!(KeyVerdict::Valid.saves() && KeyVerdict::Limited.saves() && KeyVerdict::NotVerified.saves());
        assert!(!KeyVerdict::Refused.saves() && !KeyVerdict::Unreachable.saves());
        assert!(brain_allows("https://x.example/v1", false));
        assert!(!brain_allows("ftp://x", false));
    }

    #[test]
    fn the_key_store_saves_privately_and_only_hands_the_needed_keys() {
        let dir = std::env::temp_dir().join(format!("freefall-keystore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("keys.json");
        let mut store = KeyStore::at(Some(path.clone()));
        store.set("openrouter", "sk-or-secret").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "keys.json stays private");
        }
        let again = KeyStore::at(Some(path.clone()));
        assert_eq!(again.get("openrouter"), Some("sk-or-secret"));
        // Only the selected provider, the Live provider and OpenAI reach the brain.
        let keys = brain_keys("openrouter:anthropic/claude-haiku-5.5", "", &again, &|_| None);
        assert_eq!(
            keys,
            vec![("OPENROUTER_API_KEY".to_string(), "sk-or-secret".to_string())]
        );
        let keys = brain_keys("openai:gpt-6-luna", "gemini-live:gemini-live-1", &again, &|_| None);
        assert!(keys.is_empty(), "other vendors' keys do not carry over: {keys:?}");
        let envk = |name: &str| (name == "OPENAI_API_KEY").then(|| "sk-env".to_string());
        let keys = brain_keys("fake:demo", "", &again, &envk);
        assert_eq!(keys, vec![("OPENAI_API_KEY".to_string(), "sk-env".to_string())]);
        store.remove("openrouter").unwrap();
        assert!(store.get("openrouter").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
