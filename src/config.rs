//! Configuration management for Pengy.
//!
//! Loads/saves `~/.config/pengy/settings.json` with defaults merged on load.
//! On first run, writes defaults to disk so the file can be hand-edited.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::{fs, io};

const CONFIG_DIR: &str = "pengy";
const CONFIG_FILE: &str = "settings.json";

/// Global override for config directory (set via --config-dir or
/// pengy_config_set_dir FFI).
static CONFIG_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// Override the config directory path.
pub fn set_config_dir(path: &str) {
    let _ = CONFIG_DIR_OVERRIDE.set(PathBuf::from(path));
}

/// The application configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_base_url")]
    pub base_url: String,

    #[serde(default)]
    pub api_key: String,

    #[serde(default = "default_model")]
    pub model: String,

    #[serde(default = "default_system_message")]
    pub system_message: String,

    /// "all" | "safe" | "none"
    #[serde(default = "default_tool_confirmation")]
    pub tool_confirmation: String,

    /// "off" | "tools" | "tools+user" — render a `[YYYY-MM-DD HH:MM:SS] `
    /// stamp from each message's stored `ts` into the provider view so the
    /// model can reason about elapsed time between its own actions. Recording
    /// `ts` is unconditional; this gates rendering only. The stamp is a pure
    /// function of the stored `ts` (design doc pengy-timestamps.md §2 I2), so
    /// the rendered history is byte-stable and cache-prefix-safe.
    #[serde(default = "default_timestamps_in_provider_view")]
    pub timestamps_in_provider_view: String,

    /// Optional reasoning effort. Empty string = provider default / omit.
    #[serde(default)]
    pub reasoning_effort: String,

    /// Preserve provider-returned reasoning fields in message history.
    #[serde(default)]
    pub preserve_reasoning: bool,

    /// Stream replies as they arrive (GUI, CLI and web). On by default;
    /// `false` restores the classic all-at-once render. The persisted message
    /// is identical either way.
    #[serde(default = "default_stream")]
    pub stream: bool,

    /// Number of recent turns to keep when compacting context. 0 = keep all.
    #[serde(default)]
    pub context_keep_turns: usize,
    #[serde(default = "default_auto_context_recovery")]
    pub auto_context_recovery: bool,
    #[serde(default = "default_recovery_keep_turns")]
    pub recovery_keep_turns: usize,
    #[serde(default)]
    pub output_token_limit: u64,
    #[serde(default = "default_output_token_parameter")]
    pub output_token_parameter: String,
    /// Explicit combined context window; zero disables proactive compaction unless auto is opted in.
    #[serde(default)]
    pub context_window: u64,
    #[serde(default)]
    pub context_windows: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub context_window_modes: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub context_window_auto: bool,
    #[serde(default = "default_compact_at_percent")]
    pub compact_at_percent: u64,
    /// Empty disables the bounded reasoning-only retry for unknown providers.
    #[serde(default)]
    pub empty_reply_thinking_off: String,
    #[serde(default)]
    pub empty_reply_thinking_off_models: std::collections::BTreeMap<String, String>,
    /// Preserve settings owned by other editions and future versions.
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
    /// Number of recent user turns whose media is included in provider context.
    #[serde(default = "default_attachment_context_keep_turns")]
    pub attachment_context_keep_turns: usize,

    /// UI scale percentage (75–200).
    #[serde(default = "default_ui_scale")]
    pub ui_scale: u32,

    /// Theme mode: "system" | "light" | "dark".
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,

    /// Accent colour: default | blue | teal | green | orange | red | pink | purple.
    #[serde(default = "default_theme_accent")]
    pub theme_accent: String,
    /// Whole label for the human's messages, glyph included -- the renderer adds
    /// nothing of its own, so deleting the emoji is a settings edit. `{username}`
    /// expands to the login name, the same value the system message gets, so there is
    /// no separate display-name setting: a name goes in the label itself. Blank
    /// restores the shipped default.
    #[serde(default)]
    pub user_label: String,

    /// Whole label for the assistant, glyph included. `{hostname}` expands to
    /// ' (host)' when `show_node_in_label` is on, and to nothing otherwise.
    /// Blank restores the shipped default.
    #[serde(default)]
    pub assistant_label: String,


    /// Name the answering machine in the assistant label, e.g. `Pengy (behopc)`.
    /// Matters because the same chats are opened on several machines.
    #[serde(default = "default_show_node_in_label")]
    pub show_node_in_label: bool,

    /// User-Agent header sent in HTTP requests.
    #[serde(default = "default_user_agent")]
    pub user_agent: String,

    /// LLM API request timeout in seconds.
    #[serde(default = "default_llm_timeout")]
    pub llm_timeout: u64,

    /// Tool execution timeout in seconds. 0 means no timeout.
    #[serde(default = "default_tool_timeout")]
    pub tool_timeout: u64,

    /// Max chars for tool output before head+tail snipping. 0 = no limit.
    #[serde(default = "default_tool_output_max_chars")]
    pub tool_output_max_chars: usize,

    /// Default max download size in MB. 0 = no limit.
    #[serde(default = "default_download_max_mb")]
    pub download_max_mb: u64,

    /// Max image dimension in pixels. Images larger than this are downscaled.
    #[serde(default = "default_image_max_dimension")]
    pub image_max_dimension: u32,

    /// Max image file size in MB. Images larger are compressed further.
    #[serde(default = "default_image_max_mb")]
    pub image_max_mb: f64,

    /// JPEG quality for image compression (0-100).
    #[serde(default = "default_image_quality")]
    pub image_quality: u8,
}

fn default_base_url() -> String {
    // A local server, not a hosted API.  Pengy's audience runs Ollama or
    // llama.cpp on their own machine, so the default endpoint is the one those
    // users already have: Ollama's OpenAI-compatible port.  It needs no API key.
    "http://127.0.0.1:11434/v1".into()
}
fn default_model() -> String {
    // Deliberately empty: a local server ships no model of its own (a fresh
    // `ollama list` is empty), so naming one would be a lie that fails on the
    // user's first message.  An empty model produces Pengy's own "pick a model"
    // instructions instead -- see llm_client::no_model_help.
    String::new()
}
fn default_system_message() -> String {
    "You are a helpful assistant named Pengy. \
     The current date is {date} and the user is {username} on host {hostname} which is {osinfo}."
        .into()
}
fn default_tool_confirmation() -> String {
    "none".into()
}
fn default_timestamps_in_provider_view() -> String {
    "tools".into()
}
fn default_compact_at_percent() -> u64 { 75 }
fn default_show_node_in_label() -> bool { true }
fn default_stream() -> bool { true }
fn default_auto_context_recovery() -> bool { true }
fn default_recovery_keep_turns() -> usize { 3 }
fn default_output_token_parameter() -> String { "max_tokens".into() }
fn default_attachment_context_keep_turns() -> usize { 4 }
fn default_ui_scale() -> u32 {
    100
}
fn default_theme_mode() -> String {
    "system".into()
}
fn default_theme_accent() -> String {
    "default".into()
}
fn default_user_agent() -> String {
    "PengyAgent/1.0".into()
}
fn default_llm_timeout() -> u64 {
    300
}
fn default_tool_timeout() -> u64 {
    300
}
fn default_tool_output_max_chars() -> usize {
    250000
}
fn default_download_max_mb() -> u64 {
    100
}
fn default_image_max_dimension() -> u32 {
    4096
}
fn default_image_max_mb() -> f64 {
    4.5
}
fn default_image_quality() -> u8 {
    85
}

impl Default for Config {
    fn default() -> Self {
        Self {
            base_url: default_base_url(),
            api_key: String::new(),
            model: default_model(),
            system_message: default_system_message(),
            tool_confirmation: default_tool_confirmation(),
            timestamps_in_provider_view: default_timestamps_in_provider_view(),
            reasoning_effort: String::new(),
            preserve_reasoning: false,
            stream: true,
            context_keep_turns: 0,
            auto_context_recovery: true,
            recovery_keep_turns: 3,
            output_token_limit: 0,
            output_token_parameter: default_output_token_parameter(),
            context_window: 0,
            context_windows: Default::default(),
            context_window_modes: Default::default(),
            context_window_auto: false,
            compact_at_percent: default_compact_at_percent(),
            empty_reply_thinking_off: String::new(),
            empty_reply_thinking_off_models: Default::default(),
            extra: Default::default(),
            attachment_context_keep_turns: default_attachment_context_keep_turns(),
            ui_scale: default_ui_scale(),
            theme_mode: default_theme_mode(),
            theme_accent: default_theme_accent(),
            user_label: String::new(),
            assistant_label: String::new(),
            show_node_in_label: default_show_node_in_label(),
            user_agent: default_user_agent(),
            llm_timeout: default_llm_timeout(),
            tool_timeout: default_tool_timeout(),
            tool_output_max_chars: default_tool_output_max_chars(),
            download_max_mb: default_download_max_mb(),
            image_max_dimension: default_image_max_dimension(),
            image_max_mb: default_image_max_mb(),
            image_quality: default_image_quality(),
        }
    }
}

/// Return the pengy config directory (`~/.config/pengy/`).
///
/// Resolution order (highest priority first), matching the Python edition:
///   1. [`set_config_dir`] — `--config-dir`, the `pengy_config_set_dir` FFI
///   2. `PENGY_CONFIG_DIR` env var — CI, test harnesses, throw-away runs
///   3. `$HOME/.config/pengy` — the default, shared with the other editions
///
/// The env var matters for anything driving a *built binary* rather than
/// linking the library: without it the only way to point an edition at a
/// scratch config was `HOME`, so a test run that forgot would silently use the
/// real settings — and the real API key.
pub fn pengy_config_dir() -> PathBuf {
    resolve_config_dir(
        CONFIG_DIR_OVERRIDE.get().cloned(),
        std::env::var_os("PENGY_CONFIG_DIR"),
        dirs::home_dir(),
    )
}

/// The resolution itself, with every input passed in.
///
/// Kept separate from [`pengy_config_dir`] because the real inputs are a
/// process-global `OnceLock` and the environment: a test that set either would
/// change the answer for every later test in the same binary.
fn resolve_config_dir(
    override_dir: Option<PathBuf>,
    env: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir;
    }
    if let Some(env) = env {
        if !env.is_empty() {
            return expand_home(PathBuf::from(env), home);
        }
    }
    let mut p = home.unwrap_or_else(|| PathBuf::from("."));
    p.push(".config");
    p.push(CONFIG_DIR);
    p
}

/// Expand a leading `~` so `PENGY_CONFIG_DIR=~/scratch` behaves as a shell user
/// expects (the Python edition's `expanduser()`).
fn expand_home(path: PathBuf, home: Option<PathBuf>) -> PathBuf {
    let Ok(rest) = path.strip_prefix("~") else {
        return path;
    };
    match home {
        Some(home) => home.join(rest),
        None => path,
    }
}

/// Return the path to the config file.
fn config_path() -> PathBuf {
    let mut p = pengy_config_dir();
    p.push(CONFIG_FILE);
    p
}

/// Parse a settings file's text, tolerating a leading UTF-8 BOM.
///
/// A BOM is legal in JSON and real tools write one — PowerShell 5.1's
/// `Set-Content -Encoding utf8` always does. `serde_json` rejects it, and the
/// old code then treated a perfectly good file as corrupt: renamed to
/// `settings.corrupt-<n>`, defaults restored, model cleared to the built-in
/// endpoint. PengyCPP's Qt parser already skips a BOM and the Python edition was
/// fixed alongside this one, so all three read the same file.
fn parse_settings(text: &str) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
}

/// Load configuration from disk, merging with defaults.
/// On first run, writes the defaults so the file exists for hand-editing.
pub fn load_config() -> Config {
    let path = config_path();

    match fs::read_to_string(&path) {
        // A UTF-8 BOM is legal in a JSON file and real tools write one —
        // PowerShell 5.1's `Set-Content -Encoding utf8` always does. `serde_json`
        // rejects it, which used to send a perfectly good settings file down the
        // corruption path: renamed to `settings.corrupt-<n>`, defaults restored,
        // model cleared to the built-in endpoint. The Python edition had the same
        // bug (it opened with `encoding="utf-8"`); PengyCPP's Qt parser already
        // skipped the BOM. Strip it so all three read the same file.
        Ok(text) => match parse_settings(&text) {
            Ok(raw) => merge_saved(&raw),
            Err(_) => {
                // Corrupt file — backup and start fresh
                backup_corrupt_file(&path);
                let config = Config::default();
                save_config(&config).ok();
                config
            }
        },
        Err(_) => {
            // No file yet — write defaults
            let config = Config::default();
            save_config(&config).ok();
            config
        }
    }
}

/// Merge saved JSON over [`Config::default`].
///
/// A hand-rolled allowlist: every typed field is read explicitly, and unknown
/// keys are preserved in [`Config::extra`]. A typed field that is not listed
/// here is **silently dropped** on load — and then filtered out of `extra`
/// as "known", so the saved value is lost in both directions. (Found while
/// wiring `timestamps_in_provider_view`; the same bug was eating
/// `attachment_context_keep_turns` and the image limits.) **Adding a
/// `Config` field? Add its read here**, and extend
/// `merge_saved_reads_every_typed_key` below.
fn merge_saved(raw: &serde_json::Value) -> Config {
    let mut config = Config::default();
    // Merge saved values over defaults
    if let Some(obj) = raw.as_object() {
                    if let Some(v) = obj.get("base_url") {
                        if let Some(s) = v.as_str() {
                            config.base_url = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("api_key") {
                        if let Some(s) = v.as_str() {
                            config.api_key = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("model") {
                        if let Some(s) = v.as_str() {
                            config.model = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("system_message") {
                        if let Some(s) = v.as_str() {
                            config.system_message = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("tool_confirmation") {
                        if let Some(s) = v.as_str() {
                            config.tool_confirmation = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("reasoning_effort") {
                        if let Some(s) = v.as_str() {
                            config.reasoning_effort = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("preserve_reasoning") {
                        if let Some(b) = v.as_bool() {
                            config.preserve_reasoning = b;
                        }
                    }
                    if let Some(v) = obj.get("stream") {
                        if let Some(b) = v.as_bool() {
                            config.stream = b;
                        }
                    }
                    if let Some(b) = obj.get("auto_context_recovery").and_then(|v| v.as_bool()) { config.auto_context_recovery = b; }
                    if let Some(n) = obj.get("recovery_keep_turns").and_then(|v| v.as_u64()) { config.recovery_keep_turns = n as usize; }
                    if let Some(n) = obj.get("output_token_limit").and_then(|v| v.as_u64()) { config.output_token_limit = n; }
                    if let Some(s) = obj.get("output_token_parameter").and_then(|v| v.as_str()) { config.output_token_parameter = s.into(); }
                    if let Some(n) = obj.get("context_window").and_then(|v| v.as_u64()) { config.context_window = n; }
                    if let Some(b) = obj.get("context_window_auto").and_then(|v| v.as_bool()) { config.context_window_auto = b; }
                    if let Some(n) = obj.get("compact_at_percent").and_then(|v| v.as_u64()) { config.compact_at_percent = n; }
                    if let Some(s) = obj.get("user_label").and_then(|v| v.as_str()) { config.user_label = s.into(); }
                    if let Some(s) = obj.get("assistant_label").and_then(|v| v.as_str()) { config.assistant_label = s.into(); }
                    if let Some(b) = obj.get("show_node_in_label").and_then(|v| v.as_bool()) { config.show_node_in_label = b; }
                    if let Some(v) = obj.get("context_windows") { config.context_windows = serde_json::from_value(v.clone()).unwrap_or_default(); }
                    if let Some(v) = obj.get("context_window_modes") { config.context_window_modes = serde_json::from_value(v.clone()).unwrap_or_default(); }
                    if let Some(s) = obj.get("empty_reply_thinking_off").and_then(|v| v.as_str()) { config.empty_reply_thinking_off = s.into(); }
                    if let Some(v) = obj.get("empty_reply_thinking_off_models") { config.empty_reply_thinking_off_models = serde_json::from_value(v.clone()).unwrap_or_default(); }
                    let known = serde_json::to_value(Config::default()).unwrap();
                    config.extra = obj.iter().filter(|(k, _)| known.get(*k).is_none()).map(|(k,v)| (k.clone(),v.clone())).collect();
                    // Retired setting: kept as an "extra" it would be written back on
                    // every save, so drop it (the labels carry the human name now).
                    config.extra.remove("display_name");
                    if let Some(v) = obj.get("context_keep_turns") {
                        if let Some(n) = v.as_u64() {
                            config.context_keep_turns = n as usize;
                        }
                    }
                    if let Some(v) = obj.get("ui_scale") {
                        if let Some(n) = v.as_u64() {
                            config.ui_scale = n as u32;
                        }
                    }
                    if let Some(v) = obj.get("theme_mode") {
                        if let Some(s) = v.as_str() {
                            config.theme_mode = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("theme_accent") {
                        if let Some(s) = v.as_str() {
                            config.theme_accent = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("user_agent") {
                        if let Some(s) = v.as_str() {
                            config.user_agent = s.to_string();
                        }
                    }
                    if let Some(v) = obj.get("llm_timeout") {
                        if let Some(n) = v.as_u64() {
                            config.llm_timeout = n;
                        }
                    }
                    if let Some(v) = obj.get("tool_timeout") {
                        if let Some(n) = v.as_u64() {
                            config.tool_timeout = n;
                        }
                    }
                    if let Some(v) = obj.get("tool_output_max_chars") {
                        if let Some(n) = v.as_u64() {
                            config.tool_output_max_chars = n as usize;
                        }
                    }
                    if let Some(v) = obj.get("download_max_mb") {
                        if let Some(n) = v.as_u64() {
                            config.download_max_mb = n;
                        }
                    }
                    // Found missing by the timestamps work: typed fields no
                    // read below covered were silently dropped (see
                    // merge_saved's doc comment). Keep in sync with the struct
                    // and the regression test.
                    if let Some(n) = obj.get("attachment_context_keep_turns").and_then(|v| v.as_u64()) { config.attachment_context_keep_turns = n as usize; }
                    if let Some(n) = obj.get("image_max_dimension").and_then(|v| v.as_u64()) { config.image_max_dimension = n as u32; }
                    if let Some(n) = obj.get("image_max_mb").and_then(|v| v.as_f64()) { config.image_max_mb = n; }
                    if let Some(n) = obj.get("image_quality").and_then(|v| v.as_u64()) { config.image_quality = n as u8; }
                    if let Some(s) = obj.get("timestamps_in_provider_view").and_then(|v| v.as_str()) { config.timestamps_in_provider_view = s.into(); }
                }
    config
}

/// Save configuration to disk atomically.
pub fn save_config(config: &Config) -> io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let json = serde_json::to_string_pretty(config)?;

    // Atomic write: temp file + rename
    let mut tmp = path.clone();
    tmp.set_extension("tmp");
    fs::write(&tmp, &json)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Rename a corrupt file so data is recoverable.
fn backup_corrupt_file(path: &std::path::Path) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let backup = path.with_file_name(format!(
        "{}.corrupt-{}",
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown"),
        ts
    ));
    let _ = fs::rename(path, &backup);
}

/// Fill dynamic placeholders in the system message template.
pub fn render_system_message(template: &str) -> String {
    let today = jiff::ZonedDateTime::now().strftime("%B %d, %Y").to_string();
    let username = whoami();
    let hostname = hostname();
    let osinfo = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);

    template
        .replace("{date}", &today)
        .replace("{username}", &username)
        .replace("{hostname}", &hostname)
        .replace("{osinfo}", &osinfo)
}

fn whoami() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".into())
}
/// The name Pengy calls itself, and the glyphs the shipped label templates use.
/// The glyphs live in the templates, not in the renderer: a label string is
/// drawn verbatim, so dropping the emoji is a settings edit.
pub const AGENT_NAME: &str = "Pengy";
pub const USER_GLYPH: &str = "\u{1F9D1}";
pub const ASSISTANT_GLYPH: &str = "\u{1F916}";

fn label_field(configured: &str, default: &str) -> String {
    let trimmed = configured.trim();
    if trimmed.is_empty() { default.to_string() } else { trimmed.to_string() }
}

/// The shipped default for each label field. The UI shows these in its fields so
/// the default shape is visible, and saving one back stores empty rather than
/// pinning today's default into the config file.
pub fn default_user_label() -> String { format!("You {USER_GLYPH}") }
pub fn default_assistant_label() -> String {
    format!("{AGENT_NAME}{{hostname}} {ASSISTANT_GLYPH}")
}

/// (human label, assistant label) for the chat role labels, derived from this
/// node's config. `{username}` and `{hostname}` expand the way they do in the
/// system-message template; leaving a token out of a label simply omits that
/// value, there is no hidden appending. `{username}` is the login name, so there
/// is no separate display-name setting -- a name goes in the label itself.
/// Display-only: nothing is written to a chat file, so existing chats need no
/// migration -- "who answered this" is a property of the machine rendering it,
/// and chats are shared between machines. A blank field restores the default.
pub fn chat_identity(config: &Config) -> (String, String) {
    let host_slot = if config.show_node_in_label {
        let host = hostname();
        if host.is_empty() { String::new() } else { format!(" ({host})") }
    } else {
        String::new()
    };
    let expand = |tmpl: &str| -> String {
        tmpl.replace("{username}", &whoami()).replace("{hostname}", &host_slot).trim().to_string()
    };
    let user = expand(&label_field(&config.user_label, &default_user_label()));
    let assistant = expand(&label_field(&config.assistant_label, &default_assistant_label()));
    // A label that expands to nothing must not render a label-less chat.
    (
        if user.is_empty() { default_user_label() } else { user },
        if assistant.is_empty() { default_assistant_label() } else { assistant },
    )
}

fn hostname() -> String {
    let mut cmd = std::process::Command::new("hostname");
    // Runs on every system-message render; without this the windowed GUI
    // flashes a console each time on Windows.
    crate::tools::hide_console(&mut cmd);
    cmd.output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn chat_identity_defaults_to_you_and_names_the_node() {
        let cfg = Config::default();
        let (human, assistant) = chat_identity(&cfg);
        assert_eq!(human, default_user_label(), "the human side defaults to You");
        assert!(assistant.starts_with(AGENT_NAME));
        assert!(assistant.contains('('), "the node is named by default");
    }

    #[test]
    fn chat_labels_carry_their_glyphs_and_the_renderer_adds_none() {
        // The whole point: deleting the emoji is a settings edit, not a code edit.
        let cfg = Config::default();
        let (human, assistant) = chat_identity(&cfg);
        assert!(human.contains(USER_GLYPH), "the shipped label carries its glyph");
        assert!(assistant.contains(ASSISTANT_GLYPH));

        let mut cfg = Config::default();
        cfg.user_label = "{username}".into();
        cfg.assistant_label = AGENT_NAME.into();
        let (plain_human, plain_assistant) = chat_identity(&cfg);
        assert_eq!(plain_human, whoami(), "{{username}} is the login name");
        assert_eq!(plain_assistant, AGENT_NAME);

        // Naming yourself is writing the name into the label -- there is no separate
        // display-name setting to reconcile it against.
        cfg.user_label = "Pat".into();
        assert_eq!(chat_identity(&cfg).0, "Pat");

        // Glyph-first is expressible the same way.
        cfg.user_label = format!("{USER_GLYPH} Pat");
        assert_eq!(chat_identity(&cfg).0, format!("{USER_GLYPH} Pat"));
    }

    #[test]
    fn a_blank_label_template_restores_the_shipped_one() {
        // A cleared settings field must not render an empty label.
        let mut cfg = Config::default();
        cfg.user_label = "   ".into();
        cfg.assistant_label = "".into();
        let (human, assistant) = chat_identity(&cfg);
        assert!(!human.is_empty() && !assistant.is_empty());
        assert!(human.contains(USER_GLYPH));
        assert!(assistant.contains(ASSISTANT_GLYPH));
    }

    #[test]
    fn the_username_token_expands_to_the_login_name() {
        // Same value the system message gets for {username}, so the label can
        // never be worse-informed than the prompt.
        let mut cfg = Config::default();
        cfg.user_label = "{username}".into();
        let (human, _) = chat_identity(&cfg);
        assert_eq!(human, whoami());
    }

    #[test]
    fn chat_identity_can_drop_the_node_from_the_label() {
        let mut cfg = Config::default();
        cfg.show_node_in_label = false;
        let (_, assistant) = chat_identity(&cfg);
        assert!(!assistant.contains('('));
        assert!(assistant.starts_with(AGENT_NAME));
        // A template without the token never names the machine: no hidden appending.
        cfg.show_node_in_label = true;
        cfg.assistant_label = format!("{AGENT_NAME} {ASSISTANT_GLYPH}");
        let (_, tokenless) = chat_identity(&cfg);
        assert_eq!(tokenless, format!("{AGENT_NAME} {ASSISTANT_GLYPH}"));
    }

    #[test]
    fn chat_identity_defaults_survive_an_older_settings_file() {
        // A settings.json written before these keys existed must parse, and the
        // node must default to named.
        let mut value = serde_json::to_value(Config::default()).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("user_label");
        obj.remove("assistant_label");
        obj.remove("show_node_in_label");
        let cfg: Config = serde_json::from_value(value).unwrap();
        assert!(cfg.user_label.is_empty() && cfg.assistant_label.is_empty());
        assert!(cfg.show_node_in_label, "node naming is on by default");
        let (human, assistant) = chat_identity(&cfg);
        assert!(human.starts_with("You"));
        assert!(assistant.starts_with(AGENT_NAME));
    }

    use super::*;
    use std::ffi::OsString;

    // ── Config directory resolution ──────────────────────────────
    // Without PENGY_CONFIG_DIR the only way to point a *built binary* at a
    // scratch config was $HOME, so anything driving pengy-cli/pengy-web that
    // forgot silently used the real settings — and the real API key.

    fn home() -> Option<PathBuf> {
        Some(PathBuf::from("/home/tester"))
    }

    #[test]
    fn config_dir_defaults_under_home() {
        assert_eq!(
            resolve_config_dir(None, None, home()),
            PathBuf::from("/home/tester/.config/pengy")
        );
    }

    #[test]
    fn config_dir_env_var_wins_over_home() {
        assert_eq!(
            resolve_config_dir(None, Some(OsString::from("/tmp/scratch")), home()),
            PathBuf::from("/tmp/scratch")
        );
    }

    #[test]
    fn config_dir_explicit_override_wins_over_env() {
        assert_eq!(
            resolve_config_dir(
                Some(PathBuf::from("/explicit")),
                Some(OsString::from("/tmp/scratch")),
                home()
            ),
            PathBuf::from("/explicit")
        );
    }

    #[test]
    fn config_dir_empty_env_var_falls_back_to_home() {
        assert_eq!(
            resolve_config_dir(None, Some(OsString::new()), home()),
            PathBuf::from("/home/tester/.config/pengy")
        );
    }

    #[test]
    fn config_dir_env_var_expands_leading_tilde() {
        assert_eq!(
            resolve_config_dir(None, Some(OsString::from("~/scratch")), home()),
            PathBuf::from("/home/tester/scratch")
        );
    }

    #[test]
    fn config_dir_tilde_only_inside_path_is_literal() {
        assert_eq!(
            resolve_config_dir(None, Some(OsString::from("/tmp/~backup")), home()),
            PathBuf::from("/tmp/~backup")
        );
    }

    #[test]
    fn config_default_has_expected_values() {
        let c = Config::default();
        // The defaults are local-first on purpose: Ollama's port, no key, and no
        // model (a local server ships none).
        assert_eq!(c.base_url, "http://127.0.0.1:11434/v1");
        assert!(!c.base_url.contains("openai"));
        assert_eq!(c.api_key, "");
        assert_eq!(c.model, "");
        assert_eq!(c.tool_confirmation, "none");
        assert_eq!(c.reasoning_effort, "");
        assert!(!c.preserve_reasoning);
        assert_eq!(c.ui_scale, 100);
        assert_eq!(c.tool_timeout, 300);
        assert_eq!(c.tool_output_max_chars, 250_000);
        assert_eq!(c.download_max_mb, 100);
        assert_eq!(c.llm_timeout, 300);
        assert_eq!(c.image_max_dimension, 4096);
        assert!((c.image_max_mb - 4.5).abs() < 0.001);
        assert_eq!(c.image_quality, 85);
        assert_eq!(c.reasoning_effort, "");
        assert!(!c.preserve_reasoning);
        assert_eq!(c.context_keep_turns, 0);
        assert!(c.api_key.is_empty());
    }

    #[test]
    fn config_serde_round_trip() {
        let c = Config {
            base_url: "http://localhost:8080/v1".into(),
            api_key: "sk-test".into(),
            model: "llama3".into(),
            system_message: "You are {username}".into(),
            tool_confirmation: "safe".into(),
            timestamps_in_provider_view: "tools+user".into(),
            reasoning_effort: "high".into(),
            preserve_reasoning: true,
            stream: true,
            context_keep_turns: 5,
            auto_context_recovery: true,
            recovery_keep_turns: 3,
            output_token_limit: 0,
            output_token_parameter: default_output_token_parameter(),
            context_window: 0,
            context_windows: Default::default(),
            context_window_modes: Default::default(),
            context_window_auto: false,
            compact_at_percent: default_compact_at_percent(),
            empty_reply_thinking_off: String::new(),
            empty_reply_thinking_off_models: Default::default(),
            extra: Default::default(),
            attachment_context_keep_turns: 4,
            ui_scale: 150,
            theme_mode: "dark".into(),
            theme_accent: "purple".into(),
            user_label: String::new(),
            assistant_label: String::new(),
            show_node_in_label: true,
            user_agent: "TestAgent/1.0".into(),
            llm_timeout: 120,
            tool_timeout: 120,
            tool_output_max_chars: 30000,
            download_max_mb: 500,
            image_max_dimension: 2048,
            image_max_mb: 3.0,
            image_quality: 70,
        };
        let json = serde_json::to_string(&c).unwrap();
        let c2: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(c2.base_url, c.base_url);
        assert_eq!(c2.api_key, c.api_key);
        assert_eq!(c2.model, c.model);
        assert_eq!(c2.tool_confirmation, c.tool_confirmation);
        assert_eq!(c2.timestamps_in_provider_view, c.timestamps_in_provider_view);
        assert_eq!(c2.reasoning_effort, c.reasoning_effort);
        assert_eq!(c2.preserve_reasoning, c.preserve_reasoning);
        assert_eq!(c2.context_keep_turns, c.context_keep_turns);
        assert_eq!(c2.ui_scale, c.ui_scale);
        assert_eq!(c2.theme_mode, c.theme_mode);
        assert_eq!(c2.theme_accent, c.theme_accent);
        assert_eq!(c2.llm_timeout, c.llm_timeout);
        assert_eq!(c2.tool_timeout, c.tool_timeout);
        assert_eq!(c2.tool_output_max_chars, c.tool_output_max_chars);
        assert_eq!(c2.download_max_mb, c.download_max_mb);
        assert_eq!(c2.image_max_dimension, c.image_max_dimension);
        assert!((c2.image_max_mb - c.image_max_mb).abs() < 0.001);
        assert_eq!(c2.image_quality, c.image_quality);
    }

    #[test]
    fn config_deserialize_with_missing_fields_uses_defaults() {
        let json = r#"{"api_key": "sk-test", "model": "custom-model"}"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert_eq!(c.api_key, "sk-test");
        assert_eq!(c.model, "custom-model");
        assert_eq!(c.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(c.tool_confirmation, "none");
        assert_eq!(c.timestamps_in_provider_view, "tools");
        assert_eq!(c.reasoning_effort, "");
        assert!(!c.preserve_reasoning);
        assert_eq!(c.ui_scale, 100);
        assert_eq!(c.tool_timeout, 300);
        assert_eq!(c.tool_output_max_chars, 250_000);
        assert_eq!(c.download_max_mb, 100);
        assert_eq!(c.llm_timeout, 300);
        assert_eq!(c.image_max_dimension, 4096);
    }

    #[test]
    fn merge_saved_reads_every_typed_key() {
        // Regression for the silent-drop bug in load_config's hand-rolled
        // allowlist: a typed field that no read covers is lost on load, and
        // filtered out of `extra` as "known", so the saved value vanished in
        // both directions. Found while wiring timestamps_in_provider_view;
        // the last four had the same bug before it. Adding a Config field?
        // Add its read in merge_saved and cover it here.
        let raw = serde_json::json!({
            "base_url": "http://example:1234/v1",
            "timestamps_in_provider_view": "off",
            "attachment_context_keep_turns": 9,
            "image_max_dimension": 1024,
            "image_max_mb": 1.5,
            "image_quality": 55,
            "tool_confirmation": "safe",
            "future_setting": {"keep": "me"},
        });
        let c = merge_saved(&raw);
        assert_eq!(c.base_url, "http://example:1234/v1");
        assert_eq!(c.timestamps_in_provider_view, "off");
        assert_eq!(c.attachment_context_keep_turns, 9);
        assert_eq!(c.image_max_dimension, 1024);
        assert!((c.image_max_mb - 1.5).abs() < f64::EPSILON);
        assert_eq!(c.image_quality, 55);
        assert_eq!(c.tool_confirmation, "safe");
        // Typed keys must not leak into extra; unknown keys must stay there.
        assert!(c.extra.contains_key("future_setting"));
        for k in ["timestamps_in_provider_view", "attachment_context_keep_turns",
                  "image_max_dimension", "image_max_mb", "image_quality", "base_url"] {
            assert!(!c.extra.contains_key(k), "{k} is a typed field, must not land in extra");
        }
    }

    #[test]
    fn config_deserialize_empty_object_uses_all_defaults() {
        let c: Config = serde_json::from_str("{}").unwrap();
        let d = Config::default();
        assert_eq!(c.base_url, d.base_url);
        assert_eq!(c.model, d.model);
        assert_eq!(c.tool_confirmation, d.tool_confirmation);
        assert_eq!(c.reasoning_effort, d.reasoning_effort);
        assert_eq!(c.preserve_reasoning, d.preserve_reasoning);
        assert_eq!(c.ui_scale, d.ui_scale);
        assert_eq!(c.image_max_dimension, d.image_max_dimension);
    }

    #[test]
    fn render_system_message_replaces_all_placeholders() {
        let template = "Date: {date}, User: {username}, Host: {hostname}, OS: {osinfo}";
        let rendered = render_system_message(template);
        assert!(!rendered.contains("{date}"));
        assert!(!rendered.contains("{username}"));
        assert!(!rendered.contains("{hostname}"));
        assert!(!rendered.contains("{osinfo}"));
    }

    #[test]
    fn render_system_message_no_placeholders_unchanged() {
        let template = "Hello, world!";
        assert_eq!(render_system_message(template), "Hello, world!");
    }

    #[test]
    fn render_system_message_empty_string() {
        assert_eq!(render_system_message(""), "");
    }

    #[test]
    fn render_system_message_contains_os_info() {
        let rendered = render_system_message("{osinfo}");
        assert!(rendered.contains(std::env::consts::OS));
        assert!(rendered.contains(std::env::consts::ARCH));
    }

    #[test]
    fn bom_prefixed_settings_parse_and_are_not_corrupt() {
        // Found on the Windows VM 2026-12-08: PowerShell 5.1's
        // `Set-Content -Encoding utf8` writes a BOM, and the loader quarantined
        // the user's settings as corrupt and came up on the built-in endpoint.
        let json = r#"{"base_url":"http://test:1234/v1","timestamps_in_provider_view":"tools+user"}"#;
        let plain = parse_settings(json).expect("plain JSON must parse");
        let bommed = parse_settings(&format!("\u{feff}{json}")).expect("BOM-prefixed JSON must parse too");
        assert_eq!(plain, bommed, "the BOM must not change what the file means");
        let c = merge_saved(&bommed);
        assert_eq!(c.base_url, "http://test:1234/v1");
        assert_eq!(c.timestamps_in_provider_view, "tools+user");
        // Negative control: genuinely broken JSON must still be an error, so the
        // corruption path is not silently disabled by this fix.
        assert!(parse_settings("\u{feff}{not json").is_err());
    }

    #[test]
    fn config_save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let c = Config {
            base_url: "http://test:1234/v1".into(),
            api_key: "sk-round-trip".into(),
            model: "test-model".into(),
            ..Config::default()
        };
        let json = serde_json::to_string_pretty(&c).unwrap();
        fs::write(&path, &json).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let c2: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(c2.base_url, "http://test:1234/v1");
        assert_eq!(c2.api_key, "sk-round-trip");
        assert_eq!(c2.model, "test-model");
    }
    #[test]
    fn per_model_policy_modes_preserve_other_models_and_reactive_recovery() {
        let mut c=Config::default();c.model="local".into();c.context_windows.insert("fast".into(),1048576);
        set_compaction_policy(&mut c,"local","explicit",262144,Some(80)).unwrap();
        assert_eq!(compaction_policy(&c,"local"),("explicit".into(),262144));
        set_compaction_policy(&mut c,"local","off",0,None).unwrap();
        assert_eq!(c.context_windows["local"],262144);assert_eq!(c.context_windows["fast"],1048576);
        assert!(c.auto_context_recovery);assert!(!c.context_window_auto);
        set_compaction_policy(&mut c,"local","auto",0,None).unwrap();
        assert_eq!(compaction_policy(&c,"local").0,"auto");
        assert!(set_compaction_policy(&mut c,"local","explicit",0,None).is_err());
        assert!(set_compaction_policy(&mut c,"local","off",0,Some(101)).is_err());
        assert!(set_compaction_policy(&mut c,"","auto",0,None).is_err());
    }

    #[test]
    fn proactive_defaults_and_future_settings_roundtrip() {
        let c: Config = serde_json::from_value(serde_json::json!({
            "context_window":262144,"context_windows":{"fast":1048576,"constrained":131072,"off":0},
            "context_window_auto":true,"compact_at_percent":75,
            "empty_reply_thinking_off_models":{"local":"reasoning_effort"},
            "future_setting":{"keep":"me"},"open_tabs":["chat"]
        })).unwrap();
        assert_eq!(c.context_windows["fast"],1048576);
        assert_eq!(c.context_windows["off"],0);
        let json=serde_json::to_value(&c).unwrap();
        assert_eq!(json["future_setting"]["keep"],"me");
        assert_eq!(json["open_tabs"],serde_json::json!(["chat"]));
        let defaults=Config::default();
        assert_eq!(defaults.context_window,0); assert!(!defaults.context_window_auto);
        assert!(defaults.context_windows.is_empty());assert_eq!(defaults.compact_at_percent,75);
        assert!(defaults.empty_reply_thinking_off.is_empty());
    }

}

pub fn compaction_policy(config: &Config, model: &str) -> (String, u64) {
    let window = config.context_windows.get(model).copied().unwrap_or(config.context_window);
    let mode = config.context_window_modes.get(model).filter(|s| ["off","auto","explicit"].contains(&s.as_str())).cloned()
        .unwrap_or_else(|| if window>0 {"explicit".into()} else if config.context_windows.contains_key(model) || !config.context_window_auto {"off".into()} else {"auto".into()});
    (mode, window)
}
pub fn set_compaction_policy(config: &mut Config, model: &str, mode: &str, window: u64, percent: Option<u64>) -> Result<(), String> {
    if model.trim().is_empty() {return Err("Select a model before changing proactive compaction".into());}
    if !["off","auto","explicit"].contains(&mode) {return Err("Mode must be off, auto, or explicit".into());}
    if mode=="explicit" && !(1..=2147483647).contains(&window) {return Err("Explicit window must be 1–2147483647 tokens".into());}
    if percent.is_some_and(|p| !(1..=100).contains(&p)) {return Err("Threshold must be 1–100 percent".into());}
    config.context_window_modes.insert(model.into(), mode.into());
    if mode=="explicit" {config.context_windows.insert(model.into(),window);}
    if let Some(p)=percent {config.compact_at_percent=p;}
    Ok(())
}
