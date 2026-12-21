//! Pure UI state for the desktop client: connection status, tasks and steps,
//! answers, history, mode switching and the mapping from wire lines to plain
//! words. No egui and no OS calls here, so it is unit-tested on any OS.

use freefall_client_core::lines::{self, Line};
use freefall_client_core::protocol::brain::ClockReport;
use freefall_client_core::protocol::{BrainEvent, Mode, SessionCreated, TaskUpdated};
use freefall_client_core::safety::ConfirmPolicy;

use crate::buddy::BuddyState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionStatus {
    #[default]
    Off,
    Connecting,
    Connected,
    Unreachable,
}

impl ConnectionStatus {
    pub fn text(self) -> (&'static str, StatusDot) {
        match self {
            ConnectionStatus::Off => ("Not connected", StatusDot::Muted),
            ConnectionStatus::Connecting => ("Connecting", StatusDot::Hold),
            ConnectionStatus::Unreachable => ("Not reachable", StatusDot::Error),
            ConnectionStatus::Connected => ("Ready", StatusDot::Ok),
        }
    }
}

/// One line of `freefall speech-model` output (install/status), ported from
/// the macOS app's `SpeechModelState`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SpeechModelState {
    #[default]
    Checking,
    Unavailable,
    Missing,
    Ready,
    Downloading(f64),
    Failed(String),
}

impl SpeechModelState {
    /// Parse one output line: "ready", "missing", "unavailable", "progress
    /// 0.42", "error <why>" (None: not a state line).
    pub fn parse(line: &str) -> Option<SpeechModelState> {
        let mut parts = line.trim().splitn(2, ' ');
        match parts.next()? {
            "unavailable" => Some(SpeechModelState::Unavailable),
            "missing" => Some(SpeechModelState::Missing),
            "ready" => Some(SpeechModelState::Ready),
            "progress" => {
                let p: f64 = parts.next()?.parse().ok()?;
                Some(SpeechModelState::Downloading(p.clamp(0.0, 1.0)))
            }
            "error" => Some(SpeechModelState::Failed(
                parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("The speech model could not be installed.")
                    .to_string(),
            )),
            _ => None,
        }
    }
}

/// The on-device speech models the brain can run, ported from the macOS
/// app's `LocalSpeechModel` (src/freefall/audio/local_speech.py).
pub struct SpeechModel {
    pub id: &'static str,
    pub name: &'static str,
    pub size: &'static str,
    pub note: &'static str,
}

pub const SPEECH_MODELS: [SpeechModel; 4] = [
    SpeechModel {
        id: "parakeet:v3",
        name: "Parakeet v3",
        size: "670 MB",
        note: "Recommended. Accurate and quick, 25 European languages.",
    },
    SpeechModel {
        id: "canary:180m-flash",
        name: "Canary 180M Flash",
        size: "580 MB",
        note: "Fastest, but misses more words. English, French, German or Spanish. Uses your system language by default.",
    },
    SpeechModel {
        id: "whisper:small",
        name: "Whisper Small",
        size: "250 MB",
        note: "Smallest, 99 languages. About 2 s a sentence on a slow CPU; weak on single words.",
    },
    SpeechModel {
        id: "whisper:turbo",
        name: "Whisper Turbo",
        size: "1.1 GB",
        note: "Accurate, 99 languages. Slow without a recent CPU: about 10 s a sentence. Uses up to 4 GB of memory.",
    },
];

pub fn speech_model_named(id: &str) -> Option<&'static SpeechModel> {
    SPEECH_MODELS.iter().find(|m| m.id == id.trim())
}

/// The update flow's visible phase, ported from the macOS app's
/// `UpdateController.Phase`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    Available(crate::update::Offer),
    Downloading(crate::update::Offer, u8),
    Ready(crate::update::Offer),
    Installing,
}

impl UpdatePhase {
    pub fn menu_title(&self) -> String {
        match self {
            UpdatePhase::Idle => "Check for Updates…".into(),
            UpdatePhase::Checking => "Checking for Updates…".into(),
            UpdatePhase::Available(o) => format!("Download Freefall {}…", o.version),
            UpdatePhase::Downloading(o, pct) => format!("Downloading Freefall {}… {pct}%", o.version),
            UpdatePhase::Ready(o) => format!("Restart to Install Freefall {}…", o.version),
            UpdatePhase::Installing => "Installing…".into(),
        }
    }
    pub fn enabled(&self) -> bool {
        !matches!(
            self,
            UpdatePhase::Checking | UpdatePhase::Downloading(..) | UpdatePhase::Installing
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusDot {
    Ok,
    Hold,
    Error,
    Muted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StepStatus {
    #[default]
    Todo,
    Active,
    Waiting,
    Done,
    Failed,
}

/// One executed command of a task, with its six clocks (milliseconds).
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub id: String,
    pub line: String,
    pub text: String,
    pub status: StepStatus,
    pub ok: bool,
    pub via: String,
    pub see: Option<f64>,
    pub send: Option<f64>,
    pub think: Option<f64>,
    pub act: Option<f64>,
    pub app: Option<f64>,
    pub check: Option<f64>,
}

impl Step {
    pub fn total_ms(&self) -> f64 {
        [self.see, self.send, self.think, self.act, self.app, self.check]
            .into_iter()
            .flatten()
            .sum()
    }

    /// Plain words for a command line ("click 712 116" -> "Clicked").
    pub fn words(line: &str) -> String {
        // The full draw lines (the `draw` capability) have their own words;
        // the v1 overlay lines still parse through the core grammar.
        if let Some(spec) = freefall_client_core::draw::parse_draw(line, None, None, None) {
            return freefall_client_core::draw::words(&spec);
        }
        let Ok(parsed) = lines::parse(line) else {
            return line.to_string();
        };
        match parsed {
            Line::Type { text } => format!("Typed \"{text}\""),
            Line::Click { .. } => "Clicked".into(),
            Line::Double { .. } => "Double-clicked".into(),
            Line::Press { keys } => format!("Pressed {}", keys.join("+")),
            Line::Scroll { .. } => "Scrolled".into(),
            Line::Drag { .. } => "Dragged".into(),
            Line::Move { .. } => "Moved".into(),
            Line::Wait { ms } => format!("Waited {ms} ms"),
            Line::NoInput { verb } if verb == "say" => {
                let text = quoted_arg(line, "say").unwrap_or_default();
                format!("Said \"{text}\"")
            }
            Line::NoInput { verb } if verb == "done" => {
                let text = quoted_arg(line, "done").unwrap_or_default();
                if text.is_empty() { "Done".into() } else { text }
            }
            Line::NoInput { verb } if verb == "inspect" => "Looked closer".into(),
            Line::TypeElement { text, .. } => format!("Typed \"{text}\""),
            Line::PressElement { .. } => "Pressed".into(),
            Line::FocusElement { .. } => "Focused".into(),
            Line::Open { target } => format!("Opened {target}"),
            Line::ShowPoint { label, .. } => match label {
                Some(l) if !l.is_empty() => format!("Pointed at \"{l}\""),
                _ => "Pointed".into(),
            },
            Line::ShowPointElement { label, .. } => match label {
                Some(l) if !l.is_empty() => format!("Pointed at \"{l}\""),
                _ => "Pointed".into(),
            },
            Line::ShowCircle { .. } => "Circled".into(),
            Line::ShowArrow { .. } => "Drew an arrow".into(),
            Line::ShowHighlight { .. } => "Highlighted".into(),
            Line::ShowClear => "Cleared the drawings".into(),
            _ => line.to_string(),
        }
    }
}

/// The text of the first quoted argument after `verb`.
fn quoted_arg(line: &str, verb: &str) -> Option<String> {
    let rest = line.trim().strip_prefix(verb)?.trim();
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim();
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let inner = &rest[1..];
    let mut out = String::new();
    let mut esc = false;
    for c in inner.chars() {
        if esc {
            match c {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == quote {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRecord {
    /// "<session>/<task id>": ids restart with each brain session.
    pub run: String,
    pub task_id: String,
    pub title: String,
    /// active | queued | done | stopped
    pub state: String,
    pub mode: String,
    pub started: f64,
    pub ended: Option<f64>,
    pub steps: Vec<Step>,
}

impl TaskRecord {
    pub fn duration(&self, now: f64) -> f64 {
        (self.ended.unwrap_or(now) - self.started).max(0.0)
    }
    pub fn landed(&self) -> bool {
        self.state == "done"
    }
    pub fn active(&self) -> bool {
        self.state == "active"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerKind {
    /// A `say` answer from the brain.
    Say,
    /// A client-side problem shown in full ("What happened").
    Problem,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub text: String,
    pub kind: AnswerKind,
}

/// One line of the Recent list, newest first.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentItem {
    pub title: String,
    pub landed: bool,
    pub duration: f64,
    pub started: f64,
    /// "<session>/<task id>" for task.activate; empty when the task belongs
    /// to an earlier session (activating it would be refused).
    pub run: String,
}

/// The user's settings, persisted in `~/.freefall/ui-settings.json` (except
/// the API key, which only lives in `ApiKey` for the run: never on disk,
/// never in logs, handed only to the brain this UI starts).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    pub drive_consent: bool,
    pub target_app: String,
    pub private_mode: bool,
    pub confirmations: bool,
    pub show_buddy: bool,
    pub brain_url: String,
    #[serde(skip)]
    pub text: String,
    /// Drawing on the screen (`draw` capability): the user can turn it off.
    pub drawings_paused: bool,
    /// The planner model (`vendor:model`, passed as `--app-provider`).
    pub provider: String,
    /// Speech-to-text spec (`off`, `whisper-local`, `parakeet:v3`, `openai:...`).
    pub stt: String,
    /// The speech-to-text language (`auto` or a code).
    pub stt_language: String,
    /// The safety checker (`local`, `openai:...`).
    pub decider: String,
    /// Where the popover was last placed (`[x, y]` monitor points) and its
    /// height, restored on the next start.
    pub popover_pos: Option<[f32; 2]>,
    pub popover_height: Option<f32>,
    /// The companion drifts toward the pointer when idle.
    pub follow_pointer: bool,
    /// Spoken replies: `say` lines and the Live agent's voice are played.
    pub spoken_replies: bool,
    /// Remember the user's recent tasks and stated preferences
    /// (`~/.freefall/memory.json`, sent to the planner via `memory.set`).
    pub memory_enabled: bool,
    /// The Live model spec (`provider` in `live.start`); empty = the brain's
    /// configured `live_provider`.
    pub live_provider: String,
    /// Let the model see the drawings in the frames it gets (`draw.visible`).
    pub drawings_visible: bool,
    /// Keep Freefall's own overlay windows out of the captured frames where
    /// the OS supports it (Windows: WDA_EXCLUDEFROMCAPTURE).
    pub hide_own_overlay: bool,
    /// How long a confirmation pill waits before answering no (1..=10 s);
    /// the brain's countdown is only the backstop.
    pub confirm_countdown: i32,
    /// Send the user's per-app notes to the model (`session.create.app_notes`).
    pub app_notes: bool,
    /// The first-run setup was finished (no onboarding overlay until reset).
    pub onboarded: bool,
    /// Open Freefall at login (registry Run key on Windows, XDG autostart on
    /// Linux); the platform layer applies it when it changes.
    pub launch_at_login: bool,
    /// Global shortcuts (`global-hotkey` syntax: "control+shift+space");
    /// Stop is always Esc twice and cannot be changed.
    pub open_shortcut: String,
    pub talk_shortcut: String,
    pub stop_shortcut: String,
    /// The selected microphone (a device name; empty: the system default).
    pub microphone: String,
    /// Check for a newer release once a day (asks GitHub, only tells you).
    pub update_daily: bool,
    /// How easily a pointer move counts as the user taking over (Settings >
    /// Safety): Sensitive / Standard / Assistive; Background keeps Standard.
    pub pointer_tolerance: freefall_client_core::safety::PointerTolerance,
    /// Companion flight speed: 0 careful .. 0.5 normal .. 1 fast.
    pub companion_speed: f64,
    /// Spoken replies engine: "system" (on this computer) or "openai" (cloud,
    /// needs an OpenAI key; falls back to the system voice without one).
    pub voice_engine_speech: String,
    /// The chosen voice: a system voice id/name or an OpenAI voice name.
    pub voice_name: String,
    /// Speech rate 0..1 (0.5 normal).
    pub voice_rate: f64,
    /// Local speech-to-text model in use (`parakeet:v3`, `canary:180m-flash`,
    /// `whisper:small`, `whisper:turbo`; empty: cloud/off as `stt` says).
    pub speech_model: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            mode: Mode::Background,
            drive_consent: false,
            target_app: String::new(),
            private_mode: false,
            confirmations: true,
            show_buddy: true,
            brain_url: freefall_client_core::protocol::DEFAULT_BRAIN_URL.into(),
            text: String::new(),
            drawings_paused: false,
            provider: String::new(),
            stt: String::new(),
            stt_language: String::new(),
            decider: String::new(),
            popover_pos: None,
            popover_height: None,
            follow_pointer: true,
            spoken_replies: false,
            memory_enabled: true,
            live_provider: String::new(),
            drawings_visible: false,
            hide_own_overlay: true,
            confirm_countdown: 10,
            app_notes: true,
            onboarded: false,
            launch_at_login: false,
            open_shortcut: "control+shift+space".into(),
            talk_shortcut: "control+shift+m".into(),
            stop_shortcut: "control+shift+escape".into(),
            microphone: String::new(),
            update_daily: false,
            pointer_tolerance: freefall_client_core::safety::PointerTolerance::Standard,
            companion_speed: 0.5,
            voice_engine_speech: "system".into(),
            voice_name: String::new(),
            voice_rate: 0.5,
            speech_model: String::new(),
        }
    }
}

/// The speech rate (0..1) scaled the way `spd-say` takes it (-100..100),
/// and the SAPI rate (-10..10) when `engine` is SAPI.
pub fn spd_rate(rate: f64) -> i32 {
    (((rate.clamp(0.0, 1.0) - 0.5) * 2.0) * 100.0).round() as i32
}
pub fn sapi_rate(rate: f64) -> i32 {
    (((rate.clamp(0.0, 1.0) - 0.5) * 2.0) * 10.0).round() as i32
}
/// OpenAI TTS speed: 0.5 -> 1x, 0 -> 0.5x, 1 -> 2x.
pub fn openai_speed(rate: f64) -> f64 {
    2f64.powf((rate.clamp(0.0, 1.0) - 0.5) * 2.0)
}
/// The voices the cloud engine accepts (OpenAI TTS).
pub const CLOUD_VOICES: [&str; 9] = [
    "alloy", "ash", "coral", "echo", "fable", "nova", "onyx", "sage", "shimmer",
];
/// The model the cloud engine uses.
pub const CLOUD_TTS_MODEL: &str = "gpt-4o-mini-tts";
/// The speech-to-text languages the brain offers ("" = detect).
pub const LANGUAGES: [(&str, &str); 12] = [
    ("", "Detect automatically"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fr", "French"),
    ("de", "German"),
    ("pt", "Portuguese (Brazil)"),
    ("ar", "Arabic"),
    ("hi", "Hindi"),
    ("zh", "Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("ru", "Russian"),
];

/// Clamp a confirmation countdown to the Settings range (1..=10 s).
pub fn clamp_countdown(n: i32) -> i32 {
    n.clamp(1, 10)
}

/// How the API key for the selected model is provided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// No key: the model runs on this computer or needs none (Ollama, Demo).
    None,
    /// A key was typed in Settings this run (memory only), or is saved in
    /// the UI's key store; it goes only to the brain this UI starts, as an
    /// environment variable.
    Typed,
    /// A key is saved in the UI's key store (`~/.freefall/keys.json`).
    Saved,
    /// A key is in the environment under this variable (name only).
    Env(&'static str),
}

/// The vendor part of a spec for display (never anything after `:`: a spec
/// may name a model, but no key is ever part of a spec).
fn vendor_leak_free(spec: &str) -> String {
    let v = vendor_of(spec);
    if v.is_empty() {
        "the model".into()
    } else {
        v.to_string()
    }
}

/// The vendor of a model spec (`openrouter:model` -> `openrouter`).
pub fn vendor_of(spec: &str) -> &str {
    spec.split_once(':').map_or(spec, |(v, _)| v).trim()
}

/// The environment variable a vendor's key is read from, if it needs one.
/// Mirrors `DEFAULT_KEY_ENVS` in the brain's `config.py`.
pub fn key_env_name(spec: &str) -> Option<&'static str> {
    Some(match vendor_of(spec).to_ascii_lowercase().as_str() {
        "openai" => "OPENAI_API_KEY",
        "anthropic" | "claude" => "ANTHROPIC_API_KEY",
        "gemini" | "google" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        "deepseek" => "DEEPSEEK_API_KEY",
        "vercel" => "AI_GATEWAY_API_KEY",
        "openai-compatible" => "OPENAI_COMPATIBLE_API_KEY",
        "ollama" => "OLLAMA_API_KEY",
        "deepgram" => "DEEPGRAM_API_KEY",
        "typesafe" => "TYPESAFE_API_KEY",
        "dashscope" => "DASHSCOPE_API_KEY",
        "dexter" => "FREEFALL_DEXTER_KEY",
        _ => return None,
    })
}

/// Whether a vendor needs no key at all (runs on this computer or is scripted).
pub fn needs_no_key(spec: &str) -> bool {
    matches!(
        vendor_of(spec).to_ascii_lowercase().as_str(),
        "local"
            | "fake"
            | "heuristic"
            | "none"
            | "off"
            | "ollama"
            | "lmstudio"
            | "vllm"
            | "nemotron"
            | "whisper-local"
            | "chatgpt"
            | "codex"
            | "parakeet"
            | "canary"
            | "whisper"
    )
}

/// The API key typed in Settings (in memory only; never serialized).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ApiKey {
    /// The vendor this key is for (the model spec's vendor).
    pub vendor: String,
    pub value: String,
}

impl Settings {
    /// The mode actually started with: Drive needs consent, and Background
    /// needs a bound app (a full-screen session cannot act).
    pub fn effective_mode(&self) -> Mode {
        match self.mode {
            Mode::Drive if !self.drive_consent => Mode::Background,
            Mode::Background if !(self.private_mode && !self.target_app.trim().is_empty()) => Mode::DryRun,
            other => other,
        }
    }

    /// What can be picked in the mode selector.
    pub fn drive_allowed(&self) -> bool {
        self.drive_consent
    }

    /// The planner spec sent to the brain (`--app-provider`), empty when the
    /// brain's config/env picks the model.
    pub fn provider_spec(&self) -> Option<&str> {
        let p = self.provider.trim();
        (!p.is_empty()).then_some(p)
    }
}

impl AppState {
    /// How the selected model's key is provided.
    pub fn key_source(&self) -> KeySource {
        let Some(spec) = self.settings.provider_spec() else {
            return KeySource::None;
        };
        let vendor = vendor_of(spec).to_ascii_lowercase();
        if needs_no_key(spec) {
            return KeySource::None;
        }
        if !self.api_key.value.is_empty() && self.api_key.vendor == vendor {
            return KeySource::Typed;
        }
        if self.keys.get(&vendor).is_some() {
            return KeySource::Saved;
        }
        if let Some(env) = key_env_name(spec)
            && std::env::var(env).is_ok_and(|v| !v.is_empty())
        {
            return KeySource::Env(env);
        }
        KeySource::None
    }

    /// The demo model notice (macOS's `ModelChoice.demoNotice`): a scripted
    /// model shows a plan but never clicks or types.
    pub fn demo_notice(&self) -> Option<String> {
        let spec = self.settings.provider_spec()?;
        (vendor_of(spec).eq_ignore_ascii_case("fake")).then(|| {
            "This is the Demo model. It is a scripted demo: it shows a plan and where it would act, but it never clicks or types. Pick a real model to get work done.".to_string()
        })
    }

    /// A model picked in Settings that needs a key and has none (typed,
    /// saved, or in the environment): the popover offers Settings, like the
    /// macOS app's "needs a real model" notice.
    pub fn key_missing(&self) -> Option<String> {
        let spec = self.settings.provider_spec()?;
        if crate::ui_state::needs_no_key(spec) || self.key_source() != KeySource::None {
            return None;
        }
        let vendor = vendor_of(spec).to_ascii_lowercase();
        let name: &str = match vendor.as_str() {
            "openrouter" => "OpenRouter",
            "openai" => "OpenAI",
            "anthropic" | "claude" => "Anthropic",
            "gemini" | "google" => "Google",
            "deepseek" => "DeepSeek",
            "vercel" => "Vercel",
            _ => return Some(vendor_leak_free(spec)),
        };
        Some(name.to_string())
    }

    /// Environment variables handed only to the brain this UI starts: the
    /// selected model's key, the Live provider's key, and the OpenAI key
    /// (speech-to-text and the safety checker when named), from the typed
    /// key, the saved key store or the environment. A key typed for another
    /// vendor never carries over. Never logged.
    pub fn brain_env(&self) -> Vec<(String, String)> {
        let spec = self.settings.provider_spec().unwrap_or("");
        let from_env = |env: &str| std::env::var(env).ok().filter(|v| !v.is_empty());
        let mut store = self.keys.clone();
        // The typed key (memory only, this run) wins over a saved key for
        // the same vendor, but only when that vendor is one the brain needs:
        // the selected provider, the Live provider, or OpenAI (speech and
        // safety check).
        let typed =
            (!self.api_key.value.is_empty() && !self.api_key.vendor.is_empty()).then_some(self.api_key.vendor.as_str());
        if let Some(vendor) = typed {
            let provider_vendor = vendor_of(spec).to_ascii_lowercase();
            let live_vendor = vendor_of(&self.settings.live_provider).to_ascii_lowercase();
            let live_env_vendor = match live_vendor.as_str() {
                "gemini-live" | "gemini" | "gemini-duplex" => "gemini",
                "openai-realtime" | "realtime" | "openai" => "openai",
                _ => "",
            };
            if vendor == provider_vendor || vendor == live_env_vendor || vendor == "openai" {
                store.keys.insert(vendor.to_string(), self.api_key.value.clone());
            }
        }
        crate::keys::brain_keys(spec, &self.settings.live_provider, &store, &from_env)
    }

    /// The openai key for the cloud voice (saved or environment).
    pub fn openai_key(&self) -> Option<String> {
        self.keys
            .get("openai")
            .map(str::to_string)
            .or_else(|| std::env::var("OPENAI_API_KEY").ok().filter(|k| !k.is_empty()))
    }

    /// The model a provider starts on: the benchmark's safe best overall,
    /// else the provider's default (the macOS app's `preselectedModel`).
    pub fn preselected_model(&self, provider_name: &str) -> String {
        let p = crate::keys::provider_by_name(provider_name);
        let picks = crate::picks::ModelPicks::load();
        if p.vendor == "ollama" {
            return p.default_model.to_string();
        }
        picks.default_model(p.vendor, p.default_model)
    }

    /// "Use my ChatGPT plan": whether the Codex CLI is signed in with a
    /// ChatGPT plan (cached). None until checked.
    pub fn chatgpt_signed_in(&self) -> Option<bool> {
        crate::gpt_plan::check()
    }
}

/// Where the UI settings live: `~/.freefall/ui-settings.json` (same folder
/// as the consent file; USERPROFILE first on Windows, HOME elsewhere).
pub fn settings_path() -> Option<std::path::PathBuf> {
    freefall_client_core::consent::default_path().map(|p| p.with_file_name("ui-settings.json"))
}

/// Load the saved settings (missing or unreadable: defaults). The API key is
/// never in this file.
pub fn load_settings(path: &std::path::Path) -> Settings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .map(|mut s| {
            s.text.clear();
            s
        })
        .unwrap_or_default()
}

/// Save the settings (the API key is not part of `Settings`, so it cannot be
/// written). Creates `~/.freefall` privately, like the consent file.
pub fn save_settings(path: &std::path::Path, settings: &Settings) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.is_dir() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
                    .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
        }
    }
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("cannot save {}: {e}", path.display()))
}

/// The pure app state (no session, no windows): the popover and overlay read
/// this and the native app forwards brain events into it.
pub struct AppState {
    pub settings: Settings,
    pub status: ConnectionStatus,
    pub status_note: String,
    pub label: BuddyState,
    pub session: Option<String>,
    pub brain: Option<String>,
    pub tasks: Vec<TaskRecord>,
    pub answer: Option<Answer>,
    pub draft: String,
    pub brain_note: Option<String>,
    pub log: Vec<String>,
    pub started: Option<std::time::Instant>,
    pub settings_open: bool,
    pub history_open: bool,
    /// The API key typed in Settings (memory only, never saved or logged).
    pub api_key: ApiKey,
    /// A Settings change that needs the brain restarted (model, key, voice).
    pub restart_brain: bool,
    /// Push to talk is recording the microphone (the mic button shows it).
    pub listening: bool,
    /// The level of the last microphone chunk (0..1), for the companion rings.
    pub mic_level: f64,
    /// Live mode is on (`live.state` on): the mic streams continuously and the
    /// live model watches the screen.
    pub live: bool,
    /// Live status detail: the provider and fps, or why it stopped.
    pub live_detail: Option<String>,
    /// Who is talking in Live mode ("user"/"agent"), from live.activity.
    pub live_who: Option<String>,
    /// The newest Live transcript line (role, text, final).
    pub live_transcript: Option<(String, String, bool)>,
    /// The local memory store (recent tasks and preferences).
    pub memory: freefall_client_core::memory::MemoryStore,
    /// The local saved routines (sent to the brain with `routines.set`).
    pub routines: freefall_client_core::routines::RoutineStore,
    /// A routine candidate the brain offered for review (Private mode,
    /// successful user task): the popover offers to save it.
    pub routine_candidate: Option<(String, freefall_client_core::protocol::brain::RoutinePlan)>,
    /// The per-app notes (same file the brain reads by name).
    pub notes: freefall_client_core::notes::AppNotes,
    /// The notes currently stored (refreshed after add/remove).
    pub notes_list: std::collections::BTreeMap<String, Vec<String>>,
    /// Shown in Settings when a note action failed.
    pub notes_error: Option<String>,
    /// The first-run onboarding is showing (Settings > General can reopen it).
    pub onboarding_open: bool,
    /// The onboarding page (0..=3).
    pub onboarding_step: usize,
    /// A problem line for Settings > About ("Copy a report").
    pub about_note: Option<String>,
    /// The update check's answer, shown in Settings > Startup.
    pub update_note: Option<String>,
    /// The microphone devices the system lists (Settings picker).
    pub mic_devices: Vec<String>,
    /// The launch-at-login note shown in Settings (applied by the platform).
    pub launch_note: Option<String>,
    /// Saved API keys per vendor (the UI's key store; never in ui-settings).
    pub keys: crate::keys::KeyStore,
    /// The key check's progress or answer for the selected vendor.
    pub key_check: Option<String>,
    /// The keys are being checked in a background thread.
    pub key_checking: bool,
    /// The local speech model states (`speech-model` output, one at a time).
    pub speech_states: std::collections::BTreeMap<String, SpeechModelState>,
    pub speech_working: Option<String>,
    pub speech_runtime: Option<String>,
    pub speech_removal_error: Option<String>,
    /// The update's current phase and the verified offer, if any.
    pub update_phase: UpdatePhase,
    /// The installed voices for the spoken-replies picker (id, label).
    pub voices: Vec<(String, String)>,
    /// Running apps for the Private-mode / notes pickers.
    pub running_apps: Vec<String>,
    /// Whether the on-device speech fallback was announced this session.
    pub fallback_noticed: bool,
    /// The last on-device fallback transcript (for the popover).
    pub last_heard: Option<String>,
    /// The app whose notes Remove is about to delete (asks first, as macOS does).
    pub pending_remove_note: Option<String>,
    /// The onboarding first-look result line (done, with time) or error.
    pub first_look_done: Option<String>,
    pub first_look_err: Option<String>,
    /// Whether the brain's config sends per-app notes (`notes --json`'s
    /// `enabled`); None until asked.
    pub notes_enabled: Option<bool>,
    pub created: Option<SessionCreated>,
    now: f64,
    serial: u64,
    pub last_error: Option<String>,
    /// Detail text while Working (a step description).
    status_extra: Option<String>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        AppState {
            settings: Settings::default(),
            status: ConnectionStatus::Off,
            status_note: String::new(),
            label: BuddyState::Idle,
            session: None,
            brain: None,
            tasks: Vec::new(),
            answer: None,
            draft: String::new(),
            brain_note: None,
            log: Vec::new(),
            started: None,
            settings_open: false,
            history_open: false,
            api_key: ApiKey::default(),
            restart_brain: false,
            listening: false,
            mic_level: 0.0,
            live: false,
            live_detail: None,
            live_who: None,
            live_transcript: None,
            memory: freefall_client_core::memory::MemoryStore::default_store(),
            routines: freefall_client_core::routines::RoutineStore::default_store(),
            routine_candidate: None,
            notes: freefall_client_core::notes::AppNotes::default_store(),
            notes_list: std::collections::BTreeMap::new(),
            notes_error: None,
            onboarding_open: false,
            onboarding_step: 0,
            about_note: None,
            update_note: None,
            mic_devices: Vec::new(),
            launch_note: None,
            keys: crate::keys::KeyStore::default_store(),
            key_check: None,
            key_checking: false,
            speech_states: std::collections::BTreeMap::new(),
            speech_working: None,
            speech_runtime: None,
            speech_removal_error: None,
            update_phase: UpdatePhase::Idle,
            voices: Vec::new(),
            running_apps: Vec::new(),
            fallback_noticed: false,
            last_heard: None,
            pending_remove_note: None,
            first_look_done: None,
            first_look_err: None,
            notes_enabled: None,
            created: None,
            now: 0.0,
            serial: 0,
            last_error: None,
            status_extra: None,
        }
    }

    /// Wall-clock seconds for memory entries (the store keeps real times, not
    /// the session clock).
    fn memory_now(&self) -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }

    /// Why Live mode cannot start with the current settings, or None. Live
    /// streams the microphone to its model, so voice that stays on this
    /// computer (whisper-local, a local speech model) refuses it.
    pub fn live_refused(&self) -> Option<String> {
        let stt = self.settings.stt.trim().to_ascii_lowercase();
        let vendor = stt.split(':').next().unwrap_or("").to_string();
        if matches!(vendor.as_str(), "whisper-local" | "parakeet" | "canary" | "whisper") {
            return Some(format!(
                "Live mode would stream your voice to its model, and speech is kept on this computer ({stt}). Pick a hosted speech model or another Live provider."
            ));
        }
        None
    }

    /// The planner memory context for `memory.set`: the stored context when
    /// memory is on, "" when it is off (the brain forgets its copy too).
    pub fn memory_context(&self) -> String {
        if self.settings.memory_enabled {
            self.memory.context()
        } else {
            String::new()
        }
    }

    pub fn now(&self) -> f64 {
        self.started.map(|s| s.elapsed().as_secs_f64()).unwrap_or(self.now)
    }

    /// Tests drive the clock directly.
    pub fn set_now(&mut self, now: f64) {
        self.now = now;
    }

    fn clock(&self) -> f64 {
        if self.started.is_some() { self.now() } else { self.now }
    }

    pub fn is_connected(&self) -> bool {
        self.status == ConnectionStatus::Connected
    }

    /// The header status text and dot: connected shows the companion's
    /// activity; a resting "Listening" shows only while actually listening.
    pub fn status_text(&self) -> (String, StatusDot) {
        if self.status != ConnectionStatus::Connected {
            let (t, d) = self.status.text();
            return (t.to_string(), d);
        }
        let s = match self.label {
            BuddyState::Listening | BuddyState::Idle => BuddyState::Idle,
            other => other,
        };
        match s {
            BuddyState::Idle => ("Ready".into(), StatusDot::Ok),
            BuddyState::Waiting | BuddyState::Paused => (s.word().into(), StatusDot::Hold),
            BuddyState::Error => (s.word().into(), StatusDot::Error),
            BuddyState::Done => (s.word().into(), StatusDot::Ok),
            _ => (s.word().into(), StatusDot::Ok),
        }
    }

    pub fn begin_connect(&mut self) {
        self.status = ConnectionStatus::Connecting;
        self.status_note.clear();
        self.started = Some(std::time::Instant::now());
    }

    pub fn connected(&mut self, created: &SessionCreated) {
        self.status = ConnectionStatus::Connected;
        self.status_note.clear();
        self.session = Some(created.session.clone());
        self.brain = Some(created.brain.clone());
        self.created = Some(created.clone());
        self.label = BuddyState::Idle;
        self.started = Some(std::time::Instant::now());
        self.now = 0.0;
        self.last_error = None;
    }

    pub fn unreachable(&mut self, why: impl Into<String>) {
        self.status = ConnectionStatus::Unreachable;
        self.status_note = why.into();
    }

    pub fn disconnected(&mut self) {
        self.status = ConnectionStatus::Off;
        self.session = None;
        self.started = None;
    }

    pub fn note(&mut self, line: impl Into<String>) {
        self.log.push(line.into());
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }

    pub fn on_label(&mut self, label: &str, detail: Option<&str>) {
        self.label = BuddyState::from_label(label);
        self.label_text_updated(label, detail);
    }

    /// Detail text while Working (a short description of the step).
    pub fn status_extra(&self) -> Option<&str> {
        self.status_extra.as_deref()
    }

    /// The companion shows "Working" with the detail text (a step), and
    /// rests on idle between tasks.
    fn label_text_updated(&mut self, label: &str, detail: Option<&str>) {
        if self.label == BuddyState::Working && detail.is_some() {
            self.status_extra = detail.map(str::to_string);
        } else if label != "Working" {
            self.status_extra = None;
        }
    }

    pub fn on_event(&mut self, ev: &BrainEvent) {
        match ev {
            BrainEvent::Label(l) => {
                self.on_label(&l.label, l.detail.as_deref());
            }
            BrainEvent::TaskUpdated(t) => self.on_task(t),
            BrainEvent::Say(s) => {
                self.answer = Some(Answer {
                    text: s.text.clone(),
                    kind: AnswerKind::Say,
                });
            }
            BrainEvent::Error(e) => {
                self.last_error = Some(e.message.clone());
                self.note(format!("brain error {}: {}", e.code, e.message));
                self.answer = Some(Answer {
                    text: e.message.clone(),
                    kind: AnswerKind::Problem,
                });
            }
            BrainEvent::LiveState(l) => {
                self.live = l.on;
                self.live_detail = if l.on {
                    l.provider.as_deref().map(|p| {
                        let name = p.rsplit(':').next().unwrap_or(p);
                        format!("{name} · {} fps", (l.fps.unwrap_or(1.0)).round() as i64)
                    })
                } else {
                    Some(l.error.clone().unwrap_or_else(|| "Live stopped".into()))
                };
                if !l.on {
                    self.live_who = None;
                    self.live_transcript = None;
                }
            }
            BrainEvent::LiveActivity(a) => {
                let who = match a.who {
                    freefall_client_core::protocol::brain::Speaker::User => "user",
                    freefall_client_core::protocol::brain::Speaker::Agent => "agent",
                };
                if a.active {
                    self.live_who = Some(who.to_string());
                } else if self.live_who.as_deref() == Some(who) {
                    self.live_who = None;
                }
            }
            BrainEvent::LiveTranscript(t) => {
                let role = match t.role {
                    freefall_client_core::protocol::brain::Speaker::User => "user",
                    freefall_client_core::protocol::brain::Speaker::Agent => "agent",
                };
                self.live_transcript = Some((role.to_string(), t.text.clone(), t.is_final.unwrap_or(false)));
            }
            BrainEvent::SafetyStarted(_) | BrainEvent::SafetyFinished(_) | BrainEvent::ClockReport(_) => {}
            _ => {}
        }
    }

    pub fn on_clock(&mut self, c: &ClockReport) {
        let prefix = format!("{}/", self.session.clone().unwrap_or_default());
        for t in &mut self.tasks {
            if !t.run.starts_with(&prefix) {
                continue;
            }
            if let Some(s) = t.steps.iter_mut().find(|s| s.id == c.cmd_id) {
                s.see = c.obs;
                s.send = c.net;
                s.think = c.inf;
                s.act = c.disp;
                s.app = c.app;
                s.check = c.fb;
            }
        }
    }

    fn on_task(&mut self, t: &TaskUpdated) {
        let id = match &t.task_id {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let key = format!("{}/{}", self.session.clone().unwrap_or_default(), id);
        let now = self.clock();
        if let Some(rec) = self.tasks.iter_mut().find(|r| r.run == key) {
            rec.state = t.state.clone();
            rec.title = t.title.clone();
            if rec.state == "done" || rec.state == "stopped" {
                rec.ended = rec.ended.or(Some(now));
            }
        } else {
            let ended = (t.state == "done" || t.state == "stopped").then_some(now);
            self.tasks.insert(
                0,
                TaskRecord {
                    run: key.clone(),
                    task_id: id.clone(),
                    title: t.title.clone(),
                    state: t.state.clone(),
                    mode: self.settings.effective_mode().as_str().to_string(),
                    started: now,
                    ended,
                    steps: Vec::new(),
                },
            );
            // Remember a task the user started (origin "user") when memory is
            // on: the planner context is sent on the next connect/update.
            if self.settings.memory_enabled && t.origin.as_deref() == Some("user") && t.state == "active" {
                self.memory.record(&t.title, self.memory_now());
            }
        }
        // A routine candidate is gated by the session (Private mode, the
        // user's own done task, Guide and full-screen never) and arrives via
        // `UiMsg::RoutineCandidate`, never straight from `task.updated`.
        if t.state != "done" {
            self.routine_candidate = None;
        }
        self.retain_history();
    }

    fn retain_history(&mut self) {
        let prefix = format!("{}/", self.session.clone().unwrap_or_default());
        let mut kept = 0;
        self.tasks.retain(|t| {
            if (t.state == "active" || t.state == "queued") && t.run.starts_with(&prefix) {
                return true;
            }
            kept += 1;
            kept <= 200
        });
    }

    /// The active task of this session.
    pub fn current(&self) -> Option<&TaskRecord> {
        let prefix = format!("{}/", self.session.clone().unwrap_or_default());
        self.tasks
            .iter()
            .find(|t| t.state == "active" && t.run.starts_with(&prefix))
    }

    /// Record a finished command as a step of the active task.
    pub fn record_step(&mut self, cmd_id: &str, line: &str, ok: bool, error: Option<&str>, via: Option<&str>) {
        let prefix = format!("{}/", self.session.clone().unwrap_or_default());
        let Some(rec) = self
            .tasks
            .iter_mut()
            .find(|t| t.state == "active" && t.run.starts_with(&prefix))
        else {
            return;
        };
        let status = if ok { StepStatus::Done } else { StepStatus::Failed };
        let step = Step {
            id: cmd_id.to_string(),
            line: line.to_string(),
            text: Step::words(line),
            status,
            ok,
            via: via.unwrap_or_default().to_string(),
            see: None,
            send: None,
            think: None,
            act: None,
            app: None,
            check: None,
        };
        if let Some(i) = rec.steps.iter().position(|s| s.id == cmd_id) {
            rec.steps[i] = step;
        } else {
            rec.steps.push(step);
        }
        if let Some(e) = error {
            let _ = e;
        }
    }

    /// Mark the pending confirmation as waiting in the active task's step
    /// list. `cmd_id` (when the brain named one) is the key the eventual
    /// command result replaces; otherwise a synthetic pending step is added.
    pub fn mark_waiting(&mut self, cmd_id: Option<&str>, summary: &str) {
        let prefix = format!("{}/", self.session.clone().unwrap_or_default());
        let Some(rec) = self
            .tasks
            .iter_mut()
            .find(|t| t.state == "active" && t.run.starts_with(&prefix))
        else {
            return;
        };
        let id = match cmd_id {
            Some(c) if !c.is_empty() => c.to_string(),
            _ => {
                self.serial += 1;
                format!("pending_{}", self.serial)
            }
        };
        if let Some(step) = rec.steps.iter_mut().find(|s| s.id == id) {
            step.status = StepStatus::Waiting;
            step.text = summary.to_string();
            return;
        }
        rec.steps.push(Step {
            id,
            line: summary.to_string(),
            text: summary.to_string(),
            status: StepStatus::Waiting,
            ok: true,
            via: String::new(),
            see: None,
            send: None,
            think: None,
            act: None,
            app: None,
            check: None,
        });
    }

    pub fn show_answer(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        self.answer = Some(Answer {
            text: t.to_string(),
            kind: AnswerKind::Say,
        });
    }

    pub fn show_problem(&mut self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        self.answer = Some(Answer {
            text: t.to_string(),
            kind: AnswerKind::Problem,
        });
    }

    pub fn recent(&self, limit: usize) -> Vec<RecentItem> {
        let now = self.clock();
        let prefix = format!("{}/", self.session.clone().unwrap_or_default());
        self.tasks
            .iter()
            .filter(|t| !(t.state == "active" && t.run.starts_with(&prefix)))
            .take(limit)
            .map(|t| RecentItem {
                title: t.title.clone(),
                landed: t.landed(),
                duration: t.duration(now),
                started: t.started,
                run: if t.run.starts_with(&prefix) {
                    t.run.clone()
                } else {
                    String::new()
                },
            })
            .collect()
    }

    /// Refresh the stored per-app notes (Settings > Privacy). A broken file
    /// shows the error instead of failing a task.
    pub fn refresh_notes(&mut self) {
        match self.notes.all() {
            Ok(list) => {
                self.notes_list = list;
                self.notes_error = None;
            }
            Err(e) => {
                self.notes_error = Some(e);
            }
        }
    }

    pub fn add_note(&mut self, app: &str, text: &str) -> bool {
        match self.notes.add(app, text) {
            Ok(_) => {
                self.refresh_notes();
                true
            }
            Err(e) => {
                self.notes_error = Some(e);
                self.refresh_notes();
                false
            }
        }
    }

    pub fn remove_notes(&mut self, app: &str) {
        if let Err(e) = self.notes.remove(app) {
            self.notes_error = Some(e);
        }
        self.refresh_notes();
    }

    /// Save the offered routine candidate under `name`.
    pub fn save_candidate_routine(&mut self, name: &str) -> bool {
        let Some((_, plan)) = self.routine_candidate.clone() else {
            return false;
        };
        match self.routines.add(name, &plan) {
            Ok(_) => {
                self.routine_candidate = None;
                true
            }
            Err(e) => {
                self.notes_error = Some(e);
                false
            }
        }
    }

    /// The saved routine names in the order Settings shows them.
    pub fn routine_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.routines.routines.iter().map(|r| r.name.clone()).collect();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    /// The Ask button: returns the trimmed request, clears the draft.
    pub fn submit_draft(&mut self) -> Option<String> {
        let t = self.draft.trim().to_string();
        if t.is_empty() {
            return None;
        }
        self.draft.clear();
        Some(t)
    }
}

/// What the session config should be for `settings` (the UI reconnects when
/// the mode changes, as the macOS app does).
pub fn confirm_policy(_settings: &Settings) -> ConfirmPolicy {
    ConfirmPolicy::Ask
}

/// Format seconds as m:ss.
pub fn elapsed_text(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Human "ago" text for Recent rows.
pub fn ago_text(started: f64, now: f64) -> String {
    let s = (now - started).max(0.0);
    if s < 3600.0 {
        format!("{} m", (s / 60.0).max(1.0) as u64)
    } else if s < 86400.0 {
        format!("{} h", (s / 3600.0) as u64)
    } else {
        format!("{} d", (s / 86400.0) as u64)
    }
}

/// Note for the mode selector, matching `InputMode.note` in the macOS app.
pub fn mode_note(mode: Mode) -> &'static str {
    match mode {
        Mode::DryRun => "Shows what it would do. Nothing is clicked.",
        Mode::Background => "Acts in your apps while you keep working. Your pointer stays put.",
        Mode::Drive => "Uses your real mouse and keyboard. Move to take over.",
        Mode::Guide => "Explains, points and draws. You do the clicking; it never acts.",
    }
}

/// Plain title for a mode in the selector.
pub fn mode_title(mode: Mode) -> &'static str {
    match mode {
        Mode::DryRun => "Dry-run",
        Mode::Background => "Background",
        Mode::Drive => "Drive",
        Mode::Guide => "Guide",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::protocol::LabelUpdated;

    fn created() -> SessionCreated {
        SessionCreated {
            session: "s_1".into(),
            brain: "freefall/0.3".into(),
            provider: Some("openai:gpt-6-luna".into()),
            decider: None,
            routines: None,
            stt: None,
            voice_local: None,
            owner_proof: None,
        }
    }

    #[test]
    fn step_words_cover_the_common_lines() {
        assert_eq!(Step::words("click 712 116"), "Clicked");
        assert_eq!(Step::words(r#"type "Jev""#), "Typed \"Jev\"");
        assert_eq!(Step::words("press control+t"), "Pressed control+t");
        assert_eq!(Step::words(r#"open "Safari""#), "Opened Safari");
        assert_eq!(Step::words("wait 250"), "Waited 250 ms");
        assert_eq!(Step::words(r#"say "hello""#), "Said \"hello\"");
        assert_eq!(Step::words(r#"done "finished""#), "finished");
        assert_eq!(Step::words(r#"point 10 20 "Search""#), "Pointed at \"Search\"");
        assert_eq!(Step::words("circle 1 2 3"), "Circled");
        assert_eq!(Step::words(r#"box 1 1 5 5 "Save""#), "Highlighted \"Save\"");
        assert_eq!(Step::words("arrow 1 1 30 30"), "Drew an arrow");
        assert_eq!(Step::words("pen 1 1 5 0"), "Drew");
        assert_eq!(Step::words("step 2 10 10"), "Showed step 2");
        assert_eq!(Step::words(r#"answer "x""#), "Answered");
        assert_eq!(Step::words("erase @a"), "Erased a drawing");
    }

    #[test]
    fn an_active_task_gets_steps_and_clock_reports() {
        let mut s = AppState::new();
        s.connected(&created());
        s.on_event(&BrainEvent::TaskUpdated(TaskUpdated {
            task_id: serde_json::json!(1),
            state: "active".into(),
            title: "search for Jev".into(),
            notes: None,
            origin: None,
            routine: None,
        }));
        assert_eq!(s.current().unwrap().title, "search for Jev");
        s.record_step("c1", "click 10 20", true, None, Some("uia"));
        s.on_clock(&ClockReport {
            cmd_id: "c1".into(),
            obs: Some(12.5),
            net: Some(1.0),
            inf: Some(300.0),
            line: None,
            disp: Some(3.0),
            app: None,
            fb: None,
        });
        let step = &s.current().unwrap().steps[0];
        assert_eq!(step.text, "Clicked");
        assert_eq!(step.status, StepStatus::Done);
        assert!((step.total_ms() - 316.5).abs() < 1e-6);
        s.on_event(&BrainEvent::TaskUpdated(TaskUpdated {
            task_id: serde_json::json!(1),
            state: "done".into(),
            title: "search for Jev".into(),
            notes: None,
            origin: None,
            routine: None,
        }));
        assert!(s.current().is_none());
        let recent = s.recent(5);
        assert_eq!(recent.len(), 1);
        assert!(recent[0].landed);
    }

    #[test]
    fn a_label_and_a_say_update_the_header_and_answer() {
        let mut s = AppState::new();
        s.connected(&created());
        s.on_event(&BrainEvent::Label(LabelUpdated {
            label: "Working".into(),
            detail: Some("Type Jev".into()),
        }));
        assert_eq!(s.label, BuddyState::Working);
        let (text, dot) = s.status_text();
        assert_eq!((text.as_str(), dot), ("Working", StatusDot::Ok));
        s.on_event(&BrainEvent::Say(freefall_client_core::protocol::Say {
            text: "Done!".into(),
        }));
        assert_eq!(s.answer.as_ref().unwrap().text, "Done!");
        assert_eq!(s.answer.as_ref().unwrap().kind, AnswerKind::Say);
        s.on_event(&BrainEvent::Label(LabelUpdated {
            label: "Listening".into(),
            detail: None,
        }));
        assert_eq!(s.status_text().0, "Ready", "resting Listening shows Ready");
    }

    #[test]
    fn settings_pick_the_effective_mode_safely() {
        let mut st = Settings::default();
        assert_eq!(st.effective_mode(), Mode::DryRun, "background without an app");
        st.private_mode = true;
        st.target_app = "notepad".into();
        assert_eq!(st.effective_mode(), Mode::Background);
        st.mode = Mode::Drive;
        assert_eq!(st.effective_mode(), Mode::Background, "drive needs consent");
        st.drive_consent = true;
        assert_eq!(st.effective_mode(), Mode::Drive);
        st.mode = Mode::Guide;
        assert_eq!(st.effective_mode(), Mode::Guide);
    }

    #[test]
    fn a_pending_confirmation_marks_its_step_waiting_and_the_model_reminds_about_a_missing_key() {
        let mut s = AppState::new();
        s.connected(&created());
        s.on_event(&BrainEvent::TaskUpdated(TaskUpdated {
            task_id: serde_json::json!(1),
            state: "active".into(),
            title: "send it".into(),
            notes: None,
            origin: None,
            routine: None,
        }));
        s.mark_waiting(Some("c_wait"), "press return (send)");
        let step = &s.current().unwrap().steps[0];
        assert_eq!((step.id.as_str(), step.status), ("c_wait", StepStatus::Waiting));
        assert_eq!(step.text, "press return (send)");
        // The command result replaces the waiting step.
        s.record_step("c_wait", "press return", true, None, Some("hid-events"));
        let step = &s.current().unwrap().steps[0];
        assert_eq!((step.status, step.text.as_str()), (StepStatus::Done, "Pressed return"));
        // Without a cmd_id a synthetic waiting step is added.
        s.mark_waiting(None, "delete the file");
        assert_eq!(s.current().unwrap().steps.len(), 2);
        assert_eq!(s.current().unwrap().steps[1].status, StepStatus::Waiting);
        // A model that needs a key with none typed or set is named in the
        // popover (and never by its model name or a key).
        let mut s = AppState::new();
        s.settings.provider = "openrouter:anthropic/claude-haiku-5.5".into();
        assert_eq!(s.key_missing().as_deref(), Some("OpenRouter"));
        s.settings.provider = "fake:demo".into();
        assert!(s.key_missing().is_none());
        s.settings.provider = "ollama:qwen2.5vl:7b".into();
        assert!(s.key_missing().is_none());
        assert!(s.demo_notice().is_none());
        s.settings.provider = "fake:demo".into();
        assert!(s.demo_notice().is_some());
        s.settings.provider = "".into();
        assert!(s.key_missing().is_none());
        // A saved key satisfies the missing-key notice.
        let mut s = AppState::new();
        s.settings.provider = "openai:gpt-6-luna".into();
        if std::env::var("OPENAI_API_KEY").is_err() {
            assert_eq!(s.key_missing().as_deref(), Some("OpenAI"));
            s.keys.keys.insert("openai".into(), "sk-saved".into());
            assert_eq!(s.key_source(), KeySource::Saved);
            assert!(s.key_missing().is_none());
            assert!(
                s.brain_env()
                    .iter()
                    .any(|(k, v)| k == "OPENAI_API_KEY" && v == "sk-saved")
            );
            s.keys.keys.remove("openai");
        }
    }

    #[test]
    fn settings_persist_without_the_api_key_and_keys_stay_in_memory() {
        let dir = std::env::temp_dir().join(format!("freefall-ui-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("ui-settings.json");
        let st = Settings {
            provider: "openrouter:anthropic/claude-haiku-5.5".into(),
            stt: "whisper-local".into(),
            stt_language: "en".into(),
            decider: "openai:gpt-6-luna".into(),
            drawings_paused: true,
            confirmations: false,
            popover_pos: Some([120.0, 40.0]),
            popover_height: Some(420.0),
            ..Settings::default()
        };
        save_settings(&path, &st).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("openrouter:anthropic/claude-haiku-5.5") && !text.contains("api_key"));
        let loaded = load_settings(&path);
        assert_eq!(loaded, st);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "~/.freefall stays private");
        }
        // A missing file: defaults.
        assert_eq!(load_settings(&dir.join("nope.json")), Settings::default());

        // The key source: none for keyless/local models, typed when pasted,
        // and the env variable is read only by name.
        let mut state = AppState::new();
        state.keys = crate::keys::KeyStore::at(Some(dir.join("keys.json")));
        state.settings.provider = "fake:demo".into();
        assert_eq!(state.key_source(), KeySource::None);
        state.settings.provider = "ollama:qwen2.5vl:7b".into();
        assert_eq!(state.key_source(), KeySource::None);
        state.settings.provider = "openrouter:anthropic/claude-haiku-5.5".into();
        assert_eq!(vendor_of(&state.settings.provider), "openrouter");
        assert_eq!(key_env_name(&state.settings.provider), Some("OPENROUTER_API_KEY"));
        state.api_key = ApiKey {
            vendor: "openrouter".into(),
            value: "sk-test".into(),
        };
        assert_eq!(state.key_source(), KeySource::Typed);
        assert_eq!(
            state.brain_env(),
            vec![("OPENROUTER_API_KEY".to_string(), "sk-test".to_string())]
        );
        // Another vendor's key does not apply; only the OpenAI key itself
        // (from the environment, here absent) would be handed over for it.
        state.settings.provider = "openai:gpt-6-luna".into();
        if std::env::var("OPENAI_API_KEY").is_err() {
            assert_eq!(state.key_source(), KeySource::None);
            assert!(state.brain_env().is_empty());
        }
        assert!(
            !state
                .brain_env()
                .iter()
                .any(|(k, v)| k.contains("OPENROUTER") || v == "sk-test")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_events_update_the_state_and_local_voice_refuses_live() {
        let mut s = AppState::new();
        s.connected(&created());
        s.on_event(&BrainEvent::LiveState(
            freefall_client_core::protocol::brain::LiveState {
                on: true,
                provider: Some("fake-live:demo".into()),
                fps: Some(2.0),
                audio_rate: Some(24000),
                error: None,
            },
        ));
        assert!(s.live);
        assert_eq!(s.live_detail.as_deref(), Some("demo · 2 fps"));
        s.on_event(&BrainEvent::LiveActivity(
            freefall_client_core::protocol::brain::LiveActivity {
                who: freefall_client_core::protocol::brain::Speaker::User,
                active: true,
                interrupted: None,
            },
        ));
        assert_eq!(s.live_who.as_deref(), Some("user"));
        s.on_event(&BrainEvent::LiveTranscript(
            freefall_client_core::protocol::brain::LiveTranscript {
                role: freefall_client_core::protocol::brain::Speaker::Agent,
                text: "Opening it".into(),
                is_final: None,
            },
        ));
        assert_eq!(
            s.live_transcript.as_ref().map(|t| (t.0.as_str(), t.1.as_str(), t.2)),
            Some(("agent", "Opening it", false))
        );
        // live.state off clears who/transcript; the error stays in live_detail.
        s.on_event(&BrainEvent::LiveState(
            freefall_client_core::protocol::brain::LiveState {
                on: false,
                provider: None,
                fps: None,
                audio_rate: None,
                error: Some("Voice stays on this Mac".into()),
            },
        ));
        assert!(!s.live);
        assert!(s.live_who.is_none() && s.live_transcript.is_none());
        assert_eq!(s.live_detail.as_deref(), Some("Voice stays on this Mac"));
        // Local speech (whisper-local, parakeet) refuses Live; hosted or off allows it.
        for (stt, refused) in [
            ("whisper-local", true),
            ("parakeet:v3", true),
            ("off", false),
            ("openai:gpt-4o-mini-transcribe", false),
            ("", false),
        ] {
            s.settings.stt = stt.into();
            assert_eq!(s.live_refused().is_some(), refused, "{stt}");
        }
    }

    #[test]
    fn memory_context_is_empty_when_memory_is_off() {
        let dir = std::env::temp_dir().join(format!("freefall-ui-memory-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = AppState::new();
        s.memory = freefall_client_core::memory::MemoryStore::at(dir.clone());
        s.memory.record("open the settings app", 1.0);
        assert!(s.memory_context().contains("open the settings app"));
        s.settings.memory_enabled = false;
        assert_eq!(s.memory_context(), "");
        s.settings.memory_enabled = true;
        assert!(s.memory_context().contains("open the settings app"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_settings_defaults_and_the_countdown_clamp() {
        let st = Settings::default();
        assert_eq!(st.confirm_countdown, 10);
        assert!(st.app_notes);
        assert!(!st.onboarded);
        assert!(!st.launch_at_login);
        assert_eq!(st.open_shortcut, "control+shift+space");
        assert_eq!(st.talk_shortcut, "control+shift+m");
        assert_eq!(st.stop_shortcut, "control+shift+escape");
        assert!(st.microphone.is_empty());
        assert!(!st.update_daily);
        assert_eq!(
            st.pointer_tolerance,
            freefall_client_core::safety::PointerTolerance::Standard
        );
        assert_eq!(st.companion_speed, 0.5);
        assert_eq!(st.voice_engine_speech, "system");
        assert_eq!(speech_model_named("parakeet:v3").unwrap().name, "Parakeet v3");
        assert!(speech_model_named("nope").is_none());
        assert_eq!(
            SpeechModelState::parse("progress 0.42"),
            Some(SpeechModelState::Downloading(0.42))
        );
        assert_eq!(SpeechModelState::parse("ready"), Some(SpeechModelState::Ready));
        assert_eq!(SpeechModelState::parse("missing"), Some(SpeechModelState::Missing));
        assert_eq!(
            SpeechModelState::parse("error boom"),
            Some(SpeechModelState::Failed("boom".into()))
        );
        assert_eq!(SpeechModelState::parse("other"), None);
        assert_eq!(spd_rate(0.5), 0);
        assert_eq!(spd_rate(1.0), 100);
        assert_eq!(sapi_rate(0.0), -10);
        assert!((openai_speed(0.5) - 1.0).abs() < 1e-9);
        assert!((openai_speed(1.0) - 2.0).abs() < 1e-9);
        assert_eq!(clamp_countdown(0), 1);
        assert_eq!(clamp_countdown(15), 10);
        assert_eq!(clamp_countdown(4), 4);
        // The new fields round-trip through the settings file (no key).
        let dir = std::env::temp_dir().join(format!("freefall-ui-newsettings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("ui-settings.json");
        let custom = Settings {
            confirm_countdown: 3,
            app_notes: false,
            onboarded: true,
            launch_at_login: true,
            talk_shortcut: "control+alt+t".into(),
            microphone: "USB Mic".into(),
            update_daily: true,
            ..Settings::default()
        };
        save_settings(&path, &custom).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("control+alt+t") && !text.contains("api_key"));
        assert_eq!(load_settings(&path), custom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn submit_trims_and_clears_the_draft() {
        let mut s = AppState::new();
        s.draft = "  scroll down  ".into();
        assert_eq!(s.submit_draft().as_deref(), Some("scroll down"));
        assert!(s.submit_draft().is_none());
        assert_eq!(elapsed_text(65.2), "1:05");
        assert_eq!(ago_text(0.0, 120.0), "2 m");
    }
}
