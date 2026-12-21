//! "Use my ChatGPT plan": the Codex CLI installed and signed in with ChatGPT
//! (`codex login status`), ported from the macOS app's `ChatGPTPlan.swift`.
//! Pure parsing here; the status runs once and is cached for the run.

use std::process::Command;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignIn {
    #[default]
    Unchecked,
    Missing,
    SignedOut,
    ApiKey,
    ChatGpt,
    Unknown,
}

impl SignIn {
    /// Signed in with a ChatGPT plan: the provider can use it with no key.
    pub fn usable(self) -> bool {
        self == SignIn::ChatGpt
    }
    pub fn summary(self) -> &'static str {
        match self {
            SignIn::Unchecked => "Checking whether Codex is signed in…",
            SignIn::Missing => "Codex CLI not found. Install it, then run codex login in a terminal.",
            SignIn::SignedOut => "Codex is installed but not signed in. Run codex login, then check again.",
            SignIn::ApiKey => {
                "Codex is signed in with an API key, not a ChatGPT plan. Run codex login and pick ChatGPT."
            }
            SignIn::ChatGpt => "Signed in with your ChatGPT plan.",
            SignIn::Unknown => "Codex's sign-in status could not be read.",
        }
    }
    pub fn can_sign_in(self) -> bool {
        matches!(self, SignIn::SignedOut | SignIn::ApiKey | SignIn::Unknown)
    }
}

/// `codex login status` output -> a category (the text itself is never kept).
/// A non-zero exit or "not logged in" means signed out; "chatgpt" before
/// "api key" means the plan; an API key otherwise.
pub fn classify(exit_code: i32, output: &str) -> SignIn {
    let t = output.to_lowercase();
    if exit_code != 0 || t.contains("not logged in") {
        return SignIn::SignedOut;
    }
    if t.contains("chatgpt") {
        return SignIn::ChatGpt;
    }
    if t.contains("api key") {
        return SignIn::ApiKey;
    }
    SignIn::Unknown
}

/// The `codex` binary: `FREEFALL_CODEX_BIN` when absolute, else `codex` in
/// PATH (never a relative path or the current folder).
pub fn find_codex() -> Option<std::path::PathBuf> {
    if let Some(explicit) = std::env::var_os("FREEFALL_CODEX_BIN") {
        let p = std::path::PathBuf::from(explicit);
        if p.is_absolute() && p.is_file() {
            return Some(p);
        }
    }
    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

/// Check the sign-in state: runs `codex login status` with no keys in its
/// environment. Cached for the run.
pub fn check() -> Option<bool> {
    static CACHE: OnceLock<SignIn> = OnceLock::new();
    let state = *CACHE.get_or_init(|| {
        let Some(codex) = find_codex() else {
            return SignIn::Missing;
        };
        let out = Command::new(codex)
            .args(["login", "status"])
            .env_remove("OPENAI_API_KEY")
            .output();
        match out {
            Ok(o) => classify(o.status.code().unwrap_or(-1), &String::from_utf8_lossy(&o.stdout)),
            Err(_) => SignIn::Missing,
        }
    });
    Some(state.usable())
}

pub fn state() -> SignIn {
    static LAST: OnceLock<SignIn> = OnceLock::new();
    *LAST.get_or_init(|| {
        let Some(codex) = find_codex() else {
            return SignIn::Missing;
        };
        match Command::new(codex)
            .args(["login", "status"])
            .env_remove("OPENAI_API_KEY")
            .output()
        {
            Ok(o) => classify(o.status.code().unwrap_or(-1), &String::from_utf8_lossy(&o.stdout)),
            Err(_) => SignIn::Missing,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_status_output_is_classified_without_keeping_it() {
        assert_eq!(classify(0, "Logged in with ChatGPT"), SignIn::ChatGpt);
        assert_eq!(classify(0, "logged in using an API key"), SignIn::ApiKey);
        assert_eq!(classify(1, "Not logged in"), SignIn::SignedOut);
        assert_eq!(
            classify(0, "Logged in with ChatGPT (api key fallback)"),
            SignIn::ChatGpt
        );
        assert_eq!(classify(0, "weird output"), SignIn::Unknown);
        assert!(SignIn::ChatGpt.usable());
        assert!(!SignIn::ApiKey.usable());
        assert!(SignIn::ApiKey.can_sign_in());
        assert!(SignIn::Missing.summary().contains("codex login"));
    }
}
