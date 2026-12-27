use pengy_core::about;
use pengy_core::chat_manager::{self, Chat, ChatMessage, ChatSummary};
use pengy_core::chat_search::SearchEvent;
use pengy_core::chat_title;
use pengy_core::config::{self, Config};
use pengy_core::llm_client::{self, Confirmation, LlmEvent, ToolConfirmation};
use pengy_core::task_manager;
use pengy_core::tools;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use futures_util::stream::Stream;
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use std::pin::Pin;
use std::time::Duration;

const EVENT_LOG_GRACE: Duration = Duration::from_secs(10 * 60);

/// Report a command-line usage error and exit 2, matching the other frontends.
fn arg_error(msg: &str) -> ! {
    eprintln!("error: {}", msg);
    eprintln!("Try 'pengy-web --help' for more information.");
    std::process::exit(2);
}

/// Consume the value following a flag, or fail if it is missing.
fn require_value(args: &[String], i: &mut usize, flag: &str) -> String {
    *i += 1;
    match args.get(*i) {
        Some(v) => v.clone(),
        None => arg_error(&format!("option '{}' requires a value", flag)),
    }
}

fn parse_port(value: &str) -> u16 {
    match value.parse::<u16>() {
        Ok(p) if p > 0 => p,
        _ => arg_error(&format!("invalid port '{}' (expected 1-65535)", value)),
    }
}

/// Mid-turn persistence: a failed write is reported, never fatal.
///
/// By this point the model has answered and the tools have run, so a full disk
/// must not throw a finished turn away.  The user is told once per run that
/// history is no longer being saved; the answer still arrives.
fn save_progress(chat: &mut chat_manager::Chat, warned: &std::cell::Cell<bool>) {
    if chat_manager::save_chat_progress(chat).is_err() && !warned.get() {
        warned.set(true);
        eprintln!("Chat history is not being saved (disk full, or the chat directory \
                   is not writable). Continuing; the answer will still be shown.");
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Handle --version / -v before anything else
    if args.iter().any(|a| a == "--version" || a == "-v") {
        println!("Pengy v{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let mut host = String::from("127.0.0.1");
    let mut port: u16 = 5000;
    let mut config_dir: Option<String> = None;
    let mut trusted_hosts: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!("Pengy Web — chat with LLMs from your browser");
                println!();
                println!("Usage: pengy-web [OPTIONS]");
                println!();
                println!("Options:");
                println!("  --port PORT        Bind port (default: 5000)");
                println!("  --host HOST        Bind host (default: 127.0.0.1). Pass");
                println!("                     --host 0.0.0.0 to expose beyond localhost —");
                println!("                     this app has no authentication and exposes");
                println!("                     run_bash/run_python tools, so only do this");
                println!("                     on a trusted network.");
                println!("  --trusted-host HOST  Public hostname this server is reached");
                println!("                     as when behind a reverse proxy (e.g.");
                println!("                     pengy.example). Repeatable. Needed only");
                println!("                     for a proxy in front of a loopback bind.");
                println!("  --config-dir PATH  Use a custom config directory.");
                println!("  -v, --version      Show version information and exit.");
                println!("  -h, --help         Show this help message and exit.");
                return;
            }
            "--host" => host = require_value(&args, &mut i, "--host"),
            "--port" => {
                let v = require_value(&args, &mut i, "--port");
                port = parse_port(&v);
            }
            "--trusted-host" => trusted_hosts.push(require_value(&args, &mut i, "--trusted-host")),
            "--config-dir" => config_dir = Some(require_value(&args, &mut i, "--config-dir")),
            other => {
                // Unrecognised flags used to be discarded silently, so a typo
                // like --prot 8080 started the server on defaults.
                if other.starts_with('-') {
                    arg_error(&format!("unknown option '{}'", other));
                }
                // Bare number: the legacy positional PORT, still accepted.
                port = parse_port(other);
            }
        }
        i += 1;
    }

    if let Some(ref dir) = config_dir {
        config::set_config_dir(dir);
    }

    let state = AppState::new();

    let app = Router::new()
        .route("/", get(index))
        .route("/chat/new", post(new_chat))
        .route("/chat/{chat_id}", get(chat_view))
        .route("/chat/{chat_id}/send", post(chat_send))
        .route("/chat/{chat_id}/stream", get(chat_stream))
        .route("/chat/{chat_id}/confirm", post(chat_confirm))
        .route("/chat/{chat_id}/sudo", post(chat_sudo))
        .route("/chat/{chat_id}/stop", post(chat_stop))
        .route("/chat/{chat_id}/delete", post(chat_delete))
        .route("/chat/{chat_id}/export", get(chat_export))
        .route("/chat/{chat_id}/export/{format}", get(chat_export_bundle))
        .route("/chat/{chat_id}/rename", post(chat_rename))
        .route("/chat/{chat_id}/title/generate", post(chat_generate_title))
        .route("/chat/{chat_id}/redact", post(chat_redact))
        .route("/chat/{chat_id}/command", post(chat_command))
        .route("/search", get(search_api))
        .route("/tasks", get(list_tasks))
        .route("/tasks/render", post(render_task))
        .route("/settings", get(settings_get).post(settings_post))
        .route("/about", get(about_get))
        .route("/models", get(models_api))
        .route("/files", get(serve_file))
        .route("/attachments/{digest}/{derivative}", get(serve_attachment))
        .with_state(state)
        .layer(axum::middleware::from_fn_with_state(
            OriginGuard {
                bound_host: host.clone(),
                trusted_hosts: trusted_hosts
                    .iter()
                    .filter(|h| !h.trim().is_empty())
                    .map(|h| host_only(h))
                    .collect(),
            },
            origin_guard,
        ));

    // Bind before announcing, so a failure reports the failure rather than
    // printing a success banner and then panicking.
    let addr = format!("{}:{}", host, port);
    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind on {}: {}", addr, e);
            std::process::exit(1);
        }
    };

    println!("Pengy Web UI running at http://{}", addr);
    if !is_loopback_host(&host_only(&host)) {
        println!(
            "  note: bound beyond loopback — Pengy Web has no auth of its own, \
             so put it behind a proxy or a VM boundary."
        );
    }

    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("Server error: {}", e);
        std::process::exit(1);
    }
}

// ── Request origin guard ─────────────────────────────────────────
//
// Pengy Web has no authentication: anything that can reach it runs tools as
// the current user. Two browser-driven attacks defeat a loopback bind, since
// both are issued by the user's own browser:
//
//   CSRF          — a page on any origin auto-submits a form to 127.0.0.1 and
//                   rewrites settings (base_url, system_message, YOLO mode).
//   DNS rebinding — an attacker domain re-resolves to 127.0.0.1, so the
//                   browser treats it as same-origin and can *read* replies.
//
// Two cheap checks close both, with no tokens or sessions to thread through
// the templates.

#[derive(Clone)]
struct OriginGuard {
    bound_host: String,
    /// Extra hostnames accepted in Host *and* Origin, from --trusted-host.
    /// Required when running behind a reverse proxy on a loopback bind: nginx
    /// either forwards the public domain as Host (proxy_set_header Host $host)
    /// or forwards its own upstream address and leaves the browser's public
    /// Origin unmatched (nginx's default, Host $proxy_host). Naming the public
    /// hostname covers both.
    trusted_hosts: std::collections::HashSet<String>,
}

/// Strip any `:port` from a Host/Origin authority, keeping `[::1]` intact.
fn host_only(value: &str) -> String {
    let v = value.trim();
    if let Some(stripped) = v.strip_prefix('[') {
        // Bracketed IPv6 literal
        if let Some(end) = stripped.find(']') {
            return v[..end + 2].to_lowercase();
        }
    }
    // Only strip a trailing :port when it is unambiguous. A bare IPv6 literal
    // such as "::1" (from --host ::1) has many colons and no port.
    if v.matches(':').count() == 1 {
        return v[..v.find(':').unwrap()].to_lowercase();
    }
    v.to_lowercase()
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

/// Authority portion of an Origin header (`http://evil.com:5000` → `evil.com:5000`).
fn origin_authority(origin: &str) -> &str {
    match origin.find("://") {
        Some(i) => &origin[i + 3..],
        None => origin,
    }
}

async fn origin_guard(
    State(guard): State<OriginGuard>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, StatusCode> {
    let host = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    // 1. DNS rebinding: when bound to loopback the browser should only ever
    //    address us as localhost (or a --trusted-host name, for a proxy). An
    //    attacker-controlled name resolving to 127.0.0.1 arrives with that
    //    name in Host, so it fails here. Skipped
    //    when the operator explicitly bound a non-loopback address — they are
    //    fronting this with a proxy or VM boundary, and Host is then some
    //    arbitrary domain of their choosing.
    let host = host_only(host);
    if is_loopback_host(&host_only(&guard.bound_host))
        && !is_loopback_host(&host)
        && !guard.trusted_hosts.contains(&host)
    {
        return Err(StatusCode::FORBIDDEN);
    }

    // 2. CSRF: accept an Origin matching the Host the request was actually
    //    sent to, or any --trusted-host (a proxy may forward its own upstream
    //    Host while the browser reports the public origin). An attacker page's
    //    Origin is its own, and never either of those. Origin is absent on
    //    non-browser clients (curl) and on same-origin GETs, so only enforce
    //    it when present.
    if !matches!(req.method().as_str(), "GET" | "HEAD" | "OPTIONS") {
        if let Some(origin) = req
            .headers()
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        {
            let origin_host = host_only(origin_authority(origin));
            if origin_host != host && !guard.trusted_hosts.contains(&origin_host) {
                return Err(StatusCode::FORBIDDEN);
            }
        }
    }

    Ok(next.run(req).await)
}

// ── App State ────────────────────────────────────────────────────

#[derive(Clone)]
struct AppState {
    workers: Arc<Mutex<HashMap<String, Arc<WebWorker>>>>,
}

impl AppState {
    fn new() -> Self {
        Self {
            workers: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

// ── WebWorker ────────────────────────────────────────────────────

struct WebWorker {
    /// Append-only log of every SSE event produced by this worker.  Multiple
    /// concurrent SSE streams can read from it, and reconnecting clients can
    /// resume from where they left off using ``Last-Event-ID``.
    events: Arc<Mutex<Vec<SseEvent>>>,
    /// Watch channel that ticks the current length of ``events`` so streams
    /// know when new events are available without polling.
    event_count_tx: tokio::sync::watch::Sender<usize>,
    /// Set when the worker emits a terminal event (final_response/error).
    done: Arc<AtomicBool>,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<WorkerCommand>,
    cancel: Arc<AtomicBool>,
    sudo_state: Arc<(Mutex<Option<Option<String>>>, Condvar)>,
    /// Attached SSE consumers.  The prompt lease keys on this: a confirm,
    /// question or sudo prompt waits indefinitely while someone is watching, and
    /// is bounded when nobody is (see `prompt_watchdog`).
    viewers: Arc<AtomicUsize>,
    /// True while a confirm/question/sudo prompt is awaiting an answer.
    pending_prompt: Arc<AtomicBool>,
}

/// Increments the viewer count for the lifetime of one SSE stream.
struct ViewerGuard(Arc<AtomicUsize>);

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Prompt lease for a web run with nobody watching.
///
/// A prompt waits indefinitely while a browser is attached -- v1.11.4 removed
/// the silent expiry precisely so a prompt cannot expire under a user who
/// stepped away.  With no viewer attached, a notice is emitted each minute, and
/// after the lease the run is cancelled *with a notice*: a worker blocked
/// forever on a prompt nobody can see keeps its task alive and leaves the chat
/// showing an active run forever.
const PROMPT_LEASE_MINUTES: u32 = 30;

///
/// `pending` must be set only by a prompt that actually waits for an answer --
/// an auto-approved tool request is not one, or every long unattended run would
/// be "stopped" 30 minutes after its first tool call.  On expiry the waits are
/// woken, not just flagged: a confirm or question wait sits in `cmd_rx.recv()`
/// and a sudo wait on its condvar, and neither looks at `cancel`.  `cmd_tx` is
/// weak so the watchdog never keeps the channel open after Stop drops the
/// worker (Stop relies on that close to end the wait).
#[allow(clippy::too_many_arguments)]
fn prompt_watchdog(
    events: Arc<Mutex<Vec<SseEvent>>>,
    event_count_tx: tokio::sync::watch::Sender<usize>,
    viewers: Arc<AtomicUsize>,
    pending: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    cmd_tx: tokio::sync::mpsc::WeakUnboundedSender<WorkerCommand>,
    sudo_state: Arc<(Mutex<Option<Option<String>>>, Condvar)>,
) {
    tokio::spawn(async move {
        let mut idle_minutes = 0u32;
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            if done.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                return;
            }
            if !pending.load(Ordering::Relaxed) || viewers.load(Ordering::Relaxed) > 0 {
                idle_minutes = 0;
                continue;
            }
            idle_minutes += 1;
            let expiring = idle_minutes >= PROMPT_LEASE_MINUTES;
            let message = if expiring {
                format!("No browser has been attached to this chat for {PROMPT_LEASE_MINUTES} \
                         minutes, so the waiting run is being stopped. Open the chat to \
                         answer prompts, then send the message again.")
            } else {
                "Waiting for you to answer in this chat — no browser is currently \
                 attached. Open the chat to continue, or press Stop.".to_string()
            };
            let count = {
                let mut ev = events.lock().unwrap();
                ev.push(SseEvent::Notice { message });
                ev.len()
            };
            event_count_tx.send_replace(count);
            if expiring {
                cancel.store(true, Ordering::Relaxed);
                pending.store(false, Ordering::Relaxed);
                if let Some(tx) = cmd_tx.upgrade() {
                    let _ = tx.send(WorkerCommand::Cancel);
                }
                wake_sudo_wait(&sudo_state);
                return;
            }
        }
    });
}

/// Whether pushing `event` means the run is now waiting for the user.
fn arms_prompt_lease(event: &SseEvent) -> bool {
    matches!(event,
        SseEvent::ToolRequest { auto_approved: false, .. }
        | SseEvent::QuestionRequest { .. })
}

/// Count `stream` as an attached viewer until it is dropped.
fn attach_viewer<S: Stream>(stream: S, viewers: Arc<AtomicUsize>) -> impl Stream<Item = S::Item> {
    viewers.fetch_add(1, Ordering::Relaxed);
    let guard = ViewerGuard(viewers);
    // The guard is owned by the closure, so it drops with the stream when the
    // browser disconnects.  (It used to live inside a `stream::once` future,
    // which dropped it on the first poll: every stream counted as gone at once.)
    stream.map(move |item| {
        let _attached = &guard;
        item
    })
}

/// Release a sudo provider blocked on its condvar, answering "no password".
fn wake_sudo_wait(sudo_state: &(Mutex<Option<Option<String>>>, Condvar)) {
    let (lock, cvar) = sudo_state;
    *lock.lock().unwrap() = Some(None);
    cvar.notify_all();
}

#[derive(Clone)]
enum SseEvent {
    ToolRequest {
        name: String,
        args: serde_json::Value,
        tool_call_id: String,
        safe_id: String,
        summary: String,
        auto_approved: bool,
        /// Chat cumulative including this in-flight turn, so the navbar token
        /// badge can advance after every model round (see `live_usage`).
        cumulative_usage: llm_client::Usage,
    },
    ToolResult {
        tool_call_id: String,
        safe_id: String,
        name: String,
        content: String,
        declined: bool,
    },
    /// Narration the assistant emitted alongside its tool calls.  Persisted
    /// history renders it on reload, so it has to stream too or mid-turn
    /// commentary only shows up after a refresh.
    AssistantMessage {
        html: String,
    },
    /// Live answer text while a streamed reply is being read: the whole
    /// in-progress tail, plus the settled-block HTML whenever it changed
    /// (self-contained state — a reconnecting browser rebuilds from any one
    /// delta event, with no delta replay math).
    Delta { tail: String, html: Option<String> },
    /// Live thinking while a streamed reply is being read.
    ReasoningDelta { text: String },
    /// A mid-reply stream drop: the partial was discarded before the one
    /// retry. The browser clears its live bubble and shows the notice.
    StreamReset { message: String },
    FinalResponse {
        html: String,
        usage: llm_client::Usage,
        /// Running total across every turn in this chat, not just this one
        /// (see `chat_manager::add_usage`) -- the client's navbar badge shows
        /// this, since "how much context has this whole chat burned" is a
        /// more useful signal than the last turn alone.
        cumulative_usage: llm_client::Usage,
    },
    /// `host` is the remote machine the command runs on; `None` = local.
    SudoRequest {
        host: Option<String>,
    },
    QuestionRequest {
        name: String,
        args: serde_json::Value,
        questions: serde_json::Value,
        tool_call_id: String,
        safe_id: String,
        /// See [`SseEvent::ToolRequest`]. The ask_user_question round emits no
        /// tool_request, so it carries the live total itself.
        cumulative_usage: llm_client::Usage,
    },
    QuestionResult {
        tool_call_id: String,
        safe_id: String,
        name: String,
        content: String,
    },
    Retrying {
        attempt: u32,
        max_attempts: u32,
        delay_secs: f64,
        status_code: u16,
        message: String,
        /// `"timeout"` for a provider 408/504 answer or our own deadline;
        /// `None` for the 429/529 overload path. Serialized as `"reason"`.
        reason: Option<String>,
    },
    /// A request is (back) in flight after its announced backoff, or a
    /// context-recovery summary call is starting: the browser swaps the
    /// "retrying in Xs" card back to the live spinner.
    RequestStarted {
        stage: String,
        attempt: u32,
    },
    /// A harness notice (history not being saved, a prompt nobody is answering):
    /// shown to the user, never an answer, and the run keeps going.
    Notice {
        message: String,
    },
    ContextCompacted {
        attempt: u32,
        max_attempts: u32,
        chars_removed: usize,
        reason: Option<String>,
        message: Option<String>,
    },
    Error {
        message: String,
    },
}

enum WorkerCommand {
    Confirm {
        confirmed: bool,
        tool_call_id: String,
        yolo_turn: bool,
        answers: Option<Vec<String>>,
    },
    /// Stop a run blocked on a prompt (the prompt lease expired).  The worker
    /// treats it like Stop's closed channel: it leaves the loop and saves.
    Cancel,
}

fn safe_id(tool_call_id: &str) -> String {
    format!(
        "tc_{}",
        tool_call_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
    )
}
fn tool_summary(name: &str, args: &serde_json::Value) -> String {
    let Some(obj) = args.as_object() else {
        return String::new();
    };
    let secret = |key: &str| {
        matches!(
            key,
            "password"
                | "passwd"
                | "api_key"
                | "apikey"
                | "token"
                | "access_token"
                | "refresh_token"
                | "authorization"
                | "secret"
                | "private_key"
        )
    };
    let val = |key: &str| -> String {
        if secret(key) {
            return "[redacted]".into();
        }
        obj.get(key)
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string())
                    .replace('\n', " ")
                    .trim()
                    .to_owned()
            })
            .unwrap_or_default()
    };
    let mut s = match name {
        "read_file" | "write_file" | "replace_in_file" | "directory_tree" => val("path"),
        "read_multiple_files" => obj
            .get("paths")
            .and_then(|v| v.as_array())
            .map(|v| format!("{} files", v.len()))
            .unwrap_or_default(),
        "web_search" => val("query"),
        "fetch_url" => val("url"),
        "download_file" => {
            let f = val("filename");
            if f.is_empty() {
                val("url")
            } else {
                f
            }
        }
        "run_bash" => {
            let host = val("host");
            if host.is_empty() {
                val("command")
            } else {
                format!("{host}: {}", val("command"))
            }
        }
        "run_powershell" => val("command"),
        "run_python" => val("code"),
        "search_content" | "glob" => {
            let p = val("pattern");
            let path = val("path");
            if p.is_empty() {
                path
            } else if path.is_empty() {
                p
            } else {
                format!("{} in {}", p, path)
            }
        }
        "apply_changes" => obj
            .get("changes")
            .and_then(|v| v.as_array())
            .map(|v| format!("{} files", v.len()))
            .unwrap_or_default(),
        "ask_user_question" => obj
            .get("questions")
            .and_then(|v| v.as_array())
            .map(|v| format!("{} questions", v.len()))
            .unwrap_or_default(),
        _ => obj
            .iter()
            .find_map(|(k, v)| {
                if secret(k) {
                    None
                } else {
                    Some(v.as_str().unwrap_or("").replace('\n', " "))
                }
            })
            .unwrap_or_default(),
    };
    if s.chars().count() > 100 {
        s = format!("{}…", s.chars().take(97).collect::<String>().trim_end());
    }
    s
}

/// Cumulative usage preview for a mid-turn event: the chat's persisted total
/// plus the in-flight turn's running usage. Never written to disk -- the
/// authoritative total is produced by `chat_manager::add_usage` on the final
/// response, so a failed turn leaves no trace and repeated events cannot
/// double-count.
fn live_usage(chat: &chat_manager::Chat, turn: &llm_client::Usage) -> llm_client::Usage {
    let base = chat.usage.clone().unwrap_or_default();
    llm_client::Usage {
        prompt_tokens: base.prompt_tokens + turn.prompt_tokens,
        completion_tokens: base.completion_tokens + turn.completion_tokens,
        total_tokens: base.total_tokens + turn.total_tokens,
    }
}

fn sse_event_to_json(event: &SseEvent) -> String {
    match event {
        SseEvent::ToolRequest {
            name,
            args,
            tool_call_id,
            safe_id,
            summary,
            auto_approved,
            cumulative_usage,
        } => serde_json::json!({
            "type": "tool_request",
            "name": name,
            "args": args,
            "tool_call_id": tool_call_id,
            "safe_id": safe_id,
            "summary": summary,
            "auto_approved": auto_approved,
            "cumulative_usage": {
                "prompt_tokens": cumulative_usage.prompt_tokens,
                "completion_tokens": cumulative_usage.completion_tokens,
                "total_tokens": cumulative_usage.total_tokens,
            },
        })
        .to_string(),
        SseEvent::ToolResult {
            tool_call_id,
            safe_id,
            name,
            content,
            declined,
        } => serde_json::json!({
            "type": "tool_result",
            "tool_call_id": tool_call_id,
            "safe_id": safe_id,
            "name": name,
            "content": content,
            "declined": declined,
        })
        .to_string(),
        SseEvent::AssistantMessage { html } => serde_json::json!({
            "type": "assistant_message",
            "html": html,
        })
        .to_string(),
        SseEvent::Delta { tail, html } => {
            let mut v = serde_json::json!({"type": "delta", "tail": tail});
            if let Some(h) = html {
                v["html"] = serde_json::Value::String(h.clone());
            }
            v.to_string()
        }
        SseEvent::ReasoningDelta { text } => {
            serde_json::json!({"type": "reasoning_delta", "text": text}).to_string()
        }
        SseEvent::StreamReset { message } => {
            serde_json::json!({"type": "stream_reset", "message": message}).to_string()
        }
        SseEvent::FinalResponse {
            html,
            usage,
            cumulative_usage,
        } => serde_json::json!({
            "type": "final_response",
            "html": html,
            "usage": {
                "prompt_tokens": usage.prompt_tokens,
                "completion_tokens": usage.completion_tokens,
                "total_tokens": usage.total_tokens,
            },
            "cumulative_usage": {
                "prompt_tokens": cumulative_usage.prompt_tokens,
                "completion_tokens": cumulative_usage.completion_tokens,
                "total_tokens": cumulative_usage.total_tokens,
            },
        })
        .to_string(),
        SseEvent::SudoRequest { host } => {
            serde_json::json!({"type": "sudo_request", "host": host}).to_string()
        }
        SseEvent::QuestionRequest {
            name,
            args,
            questions,
            tool_call_id,
            safe_id,
            cumulative_usage,
        } => serde_json::json!({
            "type": "question_request",
            "name": name,
            "args": args,
            "questions": questions,
            "tool_call_id": tool_call_id,
            "safe_id": safe_id,
            "cumulative_usage": {
                "prompt_tokens": cumulative_usage.prompt_tokens,
                "completion_tokens": cumulative_usage.completion_tokens,
                "total_tokens": cumulative_usage.total_tokens,
            },
        })
        .to_string(),
        SseEvent::QuestionResult {
            tool_call_id,
            safe_id,
            name,
            content,
        } => serde_json::json!({
            "type": "question_result",
            "tool_call_id": tool_call_id,
            "safe_id": safe_id,
            "name": name,
            "content": content,
        })
        .to_string(),
        SseEvent::Retrying {
            attempt,
            max_attempts,
            delay_secs,
            status_code,
            message,
            reason,
        } => serde_json::json!({
            "type": "retrying",
            "attempt": attempt,
            "max_attempts": max_attempts,
            "delay_secs": delay_secs,
            "status_code": status_code,
            "message": message,
            "reason": reason,
        })
        .to_string(),
        SseEvent::RequestStarted { stage, attempt } =>
            serde_json::json!({"type": "request_started", "stage": stage, "attempt": attempt}).to_string(),
        SseEvent::Notice { message } =>
            serde_json::json!({"type": "notice", "message": message}).to_string(),
        SseEvent::ContextCompacted { attempt, max_attempts, chars_removed, reason, message } =>
            serde_json::json!({
                "type": "context_compacted", "attempt": attempt,
                "max_attempts": max_attempts, "chars_removed": chars_removed,
                "reason": reason, "message": message,
            }).to_string(),
        SseEvent::Error { message } => {
            serde_json::json!({"type": "error", "message": message}).to_string()
        }
    }
}

impl WebWorker {
    fn start_with_messages(chat: Chat, config: Config, messages: Vec<ChatMessage>) -> Arc<Self> {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<WorkerCommand>();
        let cmd_weak = cmd_tx.downgrade();
        let cancel = Arc::new(AtomicBool::new(false));
        let sudo_state: Arc<(Mutex<Option<Option<String>>>, Condvar)> =
            Arc::new((Mutex::new(None), Condvar::new()));
        let viewers = Arc::new(AtomicUsize::new(0));
        let pending_prompt = Arc::new(AtomicBool::new(false));

        // Append-only event log shared by all SSE streams, with a watch channel
        // that notifies streams when new events are appended.
        let events = Arc::new(Mutex::new(Vec::new()));
        // `watch::Sender::send` fails — and leaves the stored value untouched —
        // when no receiver is alive, and SSE clients only subscribe once the
        // browser opens the EventSource after POST /send returns.  A fast turn
        // finishes first, so every `send` here would be a silent no-op and the
        // count would stay 0 while the event log filled up.  Use `send_replace`,
        // which always stores and notifies, so the count is correct whenever a
        // client does subscribe.
        let (event_count_tx, _) = tokio::sync::watch::channel(0usize);
        let done = Arc::new(AtomicBool::new(false));

        let worker = Arc::new(Self {
            events: events.clone(),
            event_count_tx: event_count_tx.clone(),
            done: done.clone(),
            cmd_tx,
            cancel: cancel.clone(),
            sudo_state: sudo_state.clone(),
            viewers: viewers.clone(),
            pending_prompt: pending_prompt.clone(),
        });

        *tools::USER_AGENT.lock().unwrap() = config.user_agent.clone();
        *tools::TOOL_TIMEOUT.lock().unwrap() = config.tool_timeout;
        *tools::TOOL_OUTPUT_MAX_CHARS.lock().unwrap() = config.tool_output_max_chars;
        *tools::DOWNLOAD_MAX_MB.lock().unwrap() = config.download_max_mb;
        *tools::IMAGE_MAX_DIMENSION.lock().unwrap() = config.image_max_dimension;
        *tools::IMAGE_MAX_MB.lock().unwrap() = config.image_max_mb;
        *tools::IMAGE_QUALITY.lock().unwrap() = config.image_quality;

        // Per-request tool context so concurrent chats don't share a sudo
        // provider or kill each other's subprocesses.
        let tool_ctx = std::sync::Arc::new(tools::ToolContext::new());
        {
            let events_sudo = events.clone();
            let event_count_tx_sudo = event_count_tx.clone();
            let sudo_state_provider = sudo_state.clone();
            let pending_sudo = pending_prompt.clone();
            tool_ctx.set_sudo_provider(Some(Box::new(move |host: Option<&str>| {
                let count;
                {
                    let mut ev = events_sudo.lock().unwrap();
                    ev.push(SseEvent::SudoRequest {
                        host: host.map(String::from),
                    });
                    count = ev.len();
                }
                // The run now waits for a password: the prompt lease applies.
                pending_sudo.store(true, Ordering::Relaxed);
                event_count_tx_sudo.send_replace(count);
                let (lock, cvar) = &*sudo_state_provider;
                let mut guard = lock.lock().unwrap();
                while guard.is_none() {
                    guard = cvar.wait(guard).unwrap();
                }
                guard.take().flatten()
            })));
        }

        let tc_mode = ToolConfirmation::from_str(&config.tool_confirmation);
        let mut chat = chat;

        tokio::spawn(async move {
            let messages = messages;
            let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
            let (confirm_tx, confirm_rx) = tokio::sync::mpsc::unbounded_channel();

            let bu = config.base_url.clone();
            let ak = config.api_key.clone();
            // No model configured (a local endpoint ships none): fall back to the
            // first one this endpoint last offered, so a chat that shows a model
            // in the navbar can actually be sent.  With no cache either,
            // llm_client's guard explains how to choose one.
            let md = if config.model.trim().is_empty() {
                pengy_core::model_cache::cached_models_for(&config.base_url)
                    .into_iter()
                    .next()
                    .unwrap_or_default()
            } else {
                config.model.clone()
            };
            let re = config.reasoning_effort.clone();
            let pr = config.preserve_reasoning;
            let lt = config.llm_timeout;
            let ts_mode = config.timestamps_in_provider_view.clone();
            let stream_flag = config.stream;
            let cancel2 = cancel.clone();
            let ctx_for_task = tool_ctx.clone();
            *ctx_for_task.recovery.lock().unwrap() = pengy_core::context_recovery::Options::configured(&config, &chat.id);

            tokio::spawn(async move {
                llm_client::chat(
                    &bu,
                    &ak,
                    &md,
                    messages,
                    tc_mode,
                    &re,
                    pr,
                    lt,
                    config::load_config().attachment_context_keep_turns,
                    &ts_mode,
                    stream_flag,
                    event_tx,
                    confirm_rx,
                    cancel2,
                    ctx_for_task,
                )
                .await;
            });

            let mut yolo_this_turn = false;
            let save_warned = std::cell::Cell::new(false);

            let push_event = |event: SseEvent| {
                // A prompt event means the run is now blocked on an answer; the
                // watchdog bounds that wait when nobody is attached.  Only a tool
                // request that needs confirming is one -- an auto-approved
                // request runs at once, and counting it left the lease armed for
                // the rest of the run, which then stopped every unattended run
                // ~30 minutes after its first tool call.  The sudo provider
                // pushes its own event and arms the lease itself.
                let is_prompt = arms_prompt_lease(&event);
                let count;
                {
                    let mut ev = events.lock().unwrap();
                    ev.push(event);
                    count = ev.len();
                }
                if is_prompt {
                    pending_prompt.store(true, Ordering::Relaxed);
                }
                event_count_tx.send_replace(count);
            };

            prompt_watchdog(events.clone(), event_count_tx.clone(),
                            viewers.clone(), pending_prompt.clone(),
                            cancel.clone(), done.clone(),
                            cmd_weak, sudo_state.clone());

            // Live streaming state: the reply text so far, and the length of
            // its settled-markdown prefix (already rendered to HTML).
            let mut stream_raw = String::new();
            let mut stream_cut = 0usize;
            loop {
                match event_rx.recv().await {
                    Some(LlmEvent::ReasoningDelta { text }) => {
                        push_event(SseEvent::ReasoningDelta { text });
                    }
                    Some(LlmEvent::Delta { text }) => {
                        stream_raw.push_str(&text);
                        let cut = pengy_core::stream_markdown::stream_markdown_prefix(&stream_raw);
                        let tail = stream_raw[cut..].to_string();
                        let html = if cut > stream_cut {
                            stream_cut = cut;
                            Some(render_markdown(&stream_raw[..cut]))
                        } else {
                            None
                        };
                        push_event(SseEvent::Delta { tail, html });
                    }
                    Some(LlmEvent::StreamReset { message }) => {
                        stream_raw.clear();
                        stream_cut = 0;
                        push_event(SseEvent::StreamReset { message });
                    }
                    Some(LlmEvent::AssistantToolCalls { message }) => {
                        stream_raw.clear();
                        stream_cut = 0;
                        yolo_this_turn = false;
                        let preamble = message
                            .content
                            .as_ref()
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        chat.messages.push(message);
                        save_progress(&mut chat, &save_warned);
                        if !preamble.is_empty() {
                            let rid = chat.messages.len() - 1;
                            push_event(SseEvent::AssistantMessage {
                                html: format!(
                                    "{}{}",
                                    render_reasoning_html(&reasoning_text(&chat.messages[rid]), rid),
                                    render_markdown(&preamble)
                                ),
                            });
                        }
                    }
                    Some(LlmEvent::ContextCompacted { attempt, max_attempts, chars_removed, message, reason }) => {
                        push_event(SseEvent::ContextCompacted { attempt, max_attempts, chars_removed, message, reason });
                    }
                    Some(LlmEvent::Retrying {
                        attempt,
                        max_attempts,
                        delay_secs,
                        status_code,
                        message,
                        reason,
                    }) => {
                        push_event(SseEvent::Retrying {
                            attempt,
                            max_attempts,
                            delay_secs,
                            status_code,
                            message,
                            reason,
                        });
                    }
                    Some(LlmEvent::RequestStarted { stage, attempt }) => {
                        push_event(SseEvent::RequestStarted { stage, attempt });
                    }
                    Some(LlmEvent::ToolRequest {
                        name,
                        args,
                        tool_call_id,
                        usage,
                    }) => {
                        let needs_confirm = tc_mode != ToolConfirmation::All
                            && !(tc_mode == ToolConfirmation::Safe
                                && tools::is_readonly_tool(&name))
                            && !yolo_this_turn;

                        let sid = safe_id(&tool_call_id);

                        push_event(SseEvent::ToolRequest {
                            name: name.clone(),
                            args: args.clone(),
                            tool_call_id: tool_call_id.clone(),
                            safe_id: sid,
                            summary: tool_summary(&name, &args),
                            auto_approved: !needs_confirm,
                            cumulative_usage: live_usage(&chat, &usage),
                        });

                        if needs_confirm {
                            match cmd_rx.recv().await {
                                Some(WorkerCommand::Confirm {
                                    confirmed,
                                    yolo_turn,
                                    ..
                                }) => {
                                    pending_prompt.store(false, Ordering::Relaxed);
                                    if yolo_turn {
                                        yolo_this_turn = true;
                                    }
                                    let _ = confirm_tx.send(Confirmation {
                                        tool_call_id,
                                        confirmed,
                                        yolo_turn,
                                        answers: None,
                                        unavailable: false,
                                    });
                                }
                                // Stop (channel closed) or an expired lease.
                                Some(WorkerCommand::Cancel) | None => break,
                            }
                        }
                    }
                    Some(LlmEvent::ToolResult {
                        tool_call_id,
                        name,
                        content,
                        declined,
                        ts,
                        ..
                    }) => {
                        let display = if content.len() > 3000 {
                            format!(
                                "{}\n... [truncated]",
                                truncate_on_char_boundary(&content, 3000)
                            )
                        } else {
                            content.clone()
                        };
                        chat.messages.push(ChatMessage {
                            role: "tool".into(),
                            content: Some(serde_json::Value::String(content)),
                            attachments: vec![],
                            tool_calls: vec![],
                            tool_call_id: Some(tool_call_id.clone()),
                            reasoning_content: None,
                            reasoning: None,
                            reasoning_details: None,
                            ts: if ts.is_empty() { None } else { Some(ts) },
                        });
                        save_progress(&mut chat, &save_warned);
                        push_event(SseEvent::ToolResult {
                            tool_call_id: tool_call_id.clone(),
                            safe_id: safe_id(&tool_call_id),
                            name,
                            content: display,
                            declined,
                        });
                    }
                    Some(LlmEvent::QuestionRequest {
                        name,
                        args,
                        tool_call_id,
                        questions,
                        usage,
                    }) => {
                        push_event(SseEvent::QuestionRequest {
                            name,
                            args,
                            questions: questions.clone(),
                            tool_call_id: tool_call_id.clone(),
                            safe_id: safe_id(&tool_call_id),
                            cumulative_usage: live_usage(&chat, &usage),
                        });

                        // Always wait for user answers (ask_user_question is always interactive)
                        match cmd_rx.recv().await {
                            Some(WorkerCommand::Confirm {
                                confirmed, answers, ..
                            }) => {
                                pending_prompt.store(false, Ordering::Relaxed);
                                let _ = confirm_tx.send(Confirmation {
                                    tool_call_id,
                                    confirmed,
                                    yolo_turn: false,
                                    answers,
                                    unavailable: false,
                                });
                            }
                            Some(WorkerCommand::Cancel) | None => break,
                        }
                    }
                    Some(LlmEvent::QuestionResult {
                        tool_call_id,
                        name,
                        content,
                        ts,
                        ..
                    }) => {
                        // The generator already has this on its own message
                        // list; persist it too, or the assistant tool_calls
                        // message above is left dangling in chat history.
                        chat.messages.push(ChatMessage {
                            role: "tool".into(),
                            content: Some(serde_json::Value::String(content.clone())),
                            attachments: vec![],
                            tool_calls: vec![],
                            tool_call_id: Some(tool_call_id.clone()),
                            reasoning_content: None,
                            reasoning: None,
                            reasoning_details: None,
                            ts: if ts.is_empty() { None } else { Some(ts) },
                        });
                        save_progress(&mut chat, &save_warned);
                        push_event(SseEvent::QuestionResult {
                            safe_id: safe_id(&tool_call_id),
                            tool_call_id,
                            name,
                            content,
                        });
                    }
                    Some(LlmEvent::FinalResponse {
                        content,
                        message,
                        usage,
                        ..
                    }) => {
                        stream_raw.clear();
                        stream_cut = 0;
                        chat.messages.push(message.unwrap_or(ChatMessage {
                            role: "assistant".into(),
                            content: Some(serde_json::Value::String(content.clone())),
                            attachments: vec![],
                            tool_calls: vec![],
                            tool_call_id: None,
                            reasoning_content: None,
                            reasoning: None,
                            reasoning_details: None,
                            ts: None,
                        }));
                        let cumulative_usage = chat_manager::add_usage(&mut chat, &usage);
                        let rid = chat.messages.len() - 1;
                        push_event(SseEvent::FinalResponse {
                            html: format!(
                                "{}{}",
                                render_reasoning_html(&reasoning_text(&chat.messages[rid]), rid),
                                render_markdown(&content)
                            ),
                            usage,
                            cumulative_usage,
                        });
                        save_progress(&mut chat, &save_warned);
                        done.store(true, Ordering::Relaxed);
                        break;
                    }
                    Some(LlmEvent::Error { kind: _, message }) => {
                        // The turn failed: this text is Pengy's own (credential
                        // failures are translated to /apikey instructions) or the
                        // endpoint's, never the model's.  It goes to the browser
                        // as an error and *nothing* is appended to the chat -- a
                        // 401 must not become a stored assistant turn.
                        push_event(SseEvent::Error {
                            message: message.clone(),
                        });
                        done.store(true, Ordering::Relaxed);
                        break;
                    }
                    None => {
                        push_event(SseEvent::Error {
                            message: "Chat ended unexpectedly".into(),
                        });
                        done.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }

            // Cancel and errors both leave the loop mid-turn, where the last
            // assistant message can hold tool_calls with no result behind them
            // (the API 400s on that next request).  Repair, then persist what
            // the turn got through.
            chat.messages = chat_manager::clean_dangling_tool_calls(&chat.messages);
            save_progress(&mut chat, &save_warned);
            // A run stopped by its prompt lease stays registered (Stop removes
            // its worker; the lease cannot), so mark it finished: open streams
            // end and the chat page no longer shows an active run.
            done.store(true, Ordering::Relaxed);

            tool_ctx.set_sudo_provider(None);
        });

        worker
    }
}

// ── Routes ───────────────────────────────────────────────────────

async fn index() -> impl IntoResponse {
    let chats = chat_manager::load_index();
    if !chats.is_empty() {
        Redirect::to(&format!("/chat/{}", chats[0].id))
    } else {
        let chat = chat_manager::create_chat("New Chat").unwrap();
        Redirect::to(&format!("/chat/{}", chat.id))
    }
}

async fn new_chat() -> impl IntoResponse {
    let chats = chat_manager::load_index();
    if let Some(first) = chats.first() {
        if first.title == "New Chat" && first.msg_count == 0 {
            return Redirect::to(&format!("/chat/{}", first.id));
        }
    }
    let chat = chat_manager::create_chat("New Chat").unwrap();
    Redirect::to(&format!("/chat/{}", chat.id))
}

async fn chat_view(
    Path(chat_id): Path<String>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let chat = match chat_manager::get_chat(&chat_id) {
        Some(c) => c,
        None => return Redirect::to("/").into_response(),
    };
    // Sidebar summaries only -- no message bodies needed to render the list.
    let chats = chat_manager::load_index();
    let config = config::load_config();
    let turns = group_messages(&chat.messages);
    let has_active_worker = state
        .workers
        .lock()
        .unwrap()
        .get(&chat_id)
        .map(|w| !w.done.load(Ordering::Relaxed))
        .unwrap_or(false);

    Html(templates::chat_page(
        &chat,
        &chats,
        &config,
        &turns,
        has_active_worker,
    ))
    .into_response()
}

#[derive(Deserialize)]
struct SendRequest {
    content: Option<String>,
    files: Option<Vec<AttachedFile>>,
}

#[derive(Deserialize)]
struct AttachedFile {
    name: String,
    data: String,
}

async fn chat_send(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
    Json(data): Json<SendRequest>,
) -> impl IntoResponse {
    let content = data.content.unwrap_or_default().trim().to_string();
    let config = config::load_config();

    // Handle file attachments — detect images vs text
    let mut text_blocks = Vec::new();
    let mut image_parts: Vec<serde_json::Value> = Vec::new();
    let mut attachment_refs: Vec<pengy_core::attachments::AttachmentRef> = Vec::new();
    let mut display_parts = Vec::new();

    if let Some(files) = &data.files {
        for f in files {
            let is_image = is_image_filename(&f.name);
            if is_image {
                if let Ok(decoded) = base64_decode(&f.data) {
                    // Write to temp file for preprocessing
                    let ext = std::path::Path::new(&f.name)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("png");
                    let tmp = std::env::temp_dir().join(format!(
                        "pengy_web_{}.{}",
                        std::process::id(),
                        ext
                    ));
                    if std::fs::write(&tmp, &decoded).is_ok() {
                        if let Ok(reference) = pengy_core::attachments::import_image(&tmp, &f.name, config.image_max_dimension, config.image_max_mb, config.image_quality) {
                            if let Some(url) = pengy_core::attachments::image_data_url(&reference, config.image_max_dimension, config.image_max_mb, config.image_quality) {
                                image_parts.push(serde_json::json!({"type":"image_url","image_url":{"url":url}}));
                                attachment_refs.push(reference);
                                display_parts.push(format!("[Image: {}]", f.name));
                            }
                        }
                        let _ = std::fs::remove_file(&tmp);
                    }
                }
            } else if let Ok(decoded) = base64_decode(&f.data) {
                // Attached text is paid for in context: capped against the
                // model's context window, with the cut announced in the message.
                let budget = pengy_core::text_attach::budget_for_model(&config, "");
                let (text, note) = pengy_core::text_attach::read_text_attachment_bytes(&decoded, budget);
                text_blocks.push(format!("[File: {}]\n```\n{}{}\n```", f.name, text, note));
            }
        }
    }

    // Build display content and API message content
    let (display_content, api_user_content) = if !image_parts.is_empty() {
        if !text_blocks.is_empty() {
            display_parts.push(text_blocks.join("\n\n"));
        }
        if !content.is_empty() {
            display_parts.push(content.clone());
        }
        let mut parts = image_parts.clone();
        if !text_blocks.is_empty() || !content.is_empty() {
            let combined = if !text_blocks.is_empty() {
                format!("{}\n{}", text_blocks.join("\n\n"), content)
            } else {
                content.clone()
            };
            parts.push(serde_json::json!({"type": "text", "text": combined}));
        }
        (display_parts.join("\n"), serde_json::Value::Array(parts))
    } else if !text_blocks.is_empty() {
        let combined = format!("{}\n{}", text_blocks.join("\n\n"), content);
        (combined.clone(), serde_json::Value::String(combined))
    } else {
        (content.clone(), serde_json::Value::String(content.clone()))
    };

    if content.is_empty() && text_blocks.is_empty() && image_parts.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Empty message"})),
        )
            .into_response();
    }

    let mut chat = match chat_manager::get_chat(&chat_id) {
        Some(c) => c,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "Chat not found"})),
            )
                .into_response()
        }
    };

    {
        let mut workers = state.workers.lock().unwrap();
        if let Some(existing) = workers.remove(&chat_id) {
            existing.cancel.store(true, Ordering::Relaxed);
        }
    }

    chat.messages.push(ChatMessage {
        role: "user".into(),
        content: Some(serde_json::Value::String(content.clone())),
        attachments: attachment_refs,
        tool_calls: vec![],
        tool_call_id: None,
        reasoning_content: None,
        reasoning: None,
        reasoning_details: None,
        ts: Some(chat_manager::now_ts()),
    });

    if chat.title == "New Chat" {
        chat.title = if display_content.len() > 50 {
            format!("{}...", truncate_on_char_boundary(&display_content, 47))
        } else {
            display_content.clone()
        };
    }
    chat_manager::save_chat(&chat).ok();

    // Build API messages — the last user message gets the real multimodal content
    let mut api_messages = build_messages(&chat, &config);
    // Replace the last user message's content with the real API payload
    for msg in api_messages.iter_mut().rev() {
        if msg.role == "user" {
            msg.content = Some(api_user_content.clone());
            break;
        }
    }

    let config = config::load_config();
    let worker = WebWorker::start_with_messages(chat.clone(), config, api_messages);

    state
        .workers
        .lock()
        .unwrap()
        .insert(chat_id.clone(), worker.clone());

    // A completed worker remains replayable for a bounded grace period, then
    // persisted chat history is authoritative. This cleanup is independent of
    // whether an SSE client reconnects.
    let workers = state.workers.clone();
    let cleanup_chat_id = chat_id.clone();
    let cleanup_worker = worker.clone();
    tokio::spawn(async move {
        while !cleanup_worker.done.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tokio::time::sleep(EVENT_LOG_GRACE).await;
        let mut workers = workers.lock().unwrap();
        if workers
            .get(&cleanup_chat_id)
            .is_some_and(|current| Arc::ptr_eq(current, &cleanup_worker))
        {
            workers.remove(&cleanup_chat_id);
        }
    });

    Json(serde_json::json!({"status": "ok", "title": chat.title})).into_response()
}

async fn chat_stream(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
) -> impl IntoResponse {
    // Browser sends Last-Event-ID on auto-reconnect. Resume right after it
    // so no messages are replayed twice.
    let (events, event_count_rx, done, start_index, viewers) = {
        let workers = state.workers.lock().unwrap();
        match workers.get(&chat_id) {
            Some(w) => {
                // Script-constructed EventSources cannot attach headers, so
                // accept its persisted cursor as `?after=`. Native automatic
                // reconnects continue to use Last-Event-ID.
                let last_id = query
                    .get("after")
                    .and_then(|v| v.parse::<usize>().ok())
                    .or_else(|| {
                        headers
                            .get("Last-Event-ID")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.parse::<usize>().ok())
                    });
                let start_index = match last_id {
                    Some(id) => id.saturating_add(1),
                    None => {
                        if w.done.load(Ordering::Relaxed) {
                            // Fresh connection to a finished worker: the chat
                            // page already rendered history server-side, so
                            // only replay the terminal event.
                            w.events.lock().unwrap().len().saturating_sub(1)
                        } else {
                            0
                        }
                    }
                };
                (
                    w.events.clone(),
                    w.event_count_tx.subscribe(),
                    w.done.clone(),
                    start_index,
                    w.viewers.clone(),
                )
            }
            None => {
                let error_stream = futures_util::stream::once(async move {
                    Ok::<_, Infallible>(
                        Event::default().data(r#"{"type":"error","message":"No active task"}"#),
                    )
                });
                return Sse::new(Box::pin(error_stream)
                    as Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>)
                .keep_alive(KeepAlive::default()).into_response();
            }
        }
    };

    // One attached viewer for the lifetime of this stream: the prompt lease keys
    // on the count (see `prompt_watchdog`).
    let stream = attach_viewer(async_stream(start_index, events, event_count_rx, done), viewers);
    Sse::new(Box::pin(stream) as Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn async_stream(
    start_index: usize,
    events: Arc<Mutex<Vec<SseEvent>>>,
    event_count_rx: tokio::sync::watch::Receiver<usize>,
    done: Arc<AtomicBool>,
) -> impl Stream<Item = Result<Event, Infallible>> {
    // Send retry:1000 first so browsers reconnect in 1s instead of default 3s
    let retry_event = Ok(Event::default().retry(std::time::Duration::from_millis(1000)));
    let retry_stream = futures_util::stream::once(async move { retry_event });

    let main_stream =
        futures_util::stream::unfold((start_index, event_count_rx), move |(mut index, mut rx)| {
            let events = events.clone();
            let done = done.clone();
            async move {
                loop {
                    // The mutex-guarded log is authoritative: an event is
                    // pushed before its count is published, so gating on the
                    // watch value too could only ever lose an event.
                    let len = {
                        let events = events.lock().unwrap();
                        if index < events.len() {
                            let ev = &events[index];
                            let json = sse_event_to_json(ev);
                            let event_id = index;
                            index += 1;
                            return Some((
                                Ok(Event::default().id(event_id.to_string()).data(json)),
                                (index, rx),
                            ));
                        }
                        events.len()
                    };
                    if done.load(Ordering::Relaxed) && index >= len {
                        return None;
                    }
                    // Wait for new events or emit a keepalive comment so
                    // proxies / mobile browsers don't drop the long-running SSE.
                    match tokio::time::timeout(std::time::Duration::from_secs(25), rx.changed())
                        .await
                    {
                        Ok(Ok(_)) => continue,
                        Ok(Err(_)) => return None, // sender dropped
                        Err(_) => {
                            return Some((Ok(Event::default().comment("keepalive")), (index, rx)));
                        }
                    }
                }
            }
        });

    retry_stream.chain(main_stream)
}

#[derive(Deserialize)]
struct ConfirmRequest {
    confirmed: Option<bool>,
    tool_call_id: Option<String>,
    yolo_turn: Option<bool>,
    answers: Option<Vec<String>>,
}

async fn chat_confirm(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
    Json(data): Json<ConfirmRequest>,
) -> impl IntoResponse {
    let worker = {
        let workers = state.workers.lock().unwrap();
        workers.get(&chat_id).cloned()
    };

    match worker {
        Some(w) => {
            // The prompt was answered: stop the unattended-prompt lease.
            w.pending_prompt.store(false, Ordering::Relaxed);
            let _ = w.cmd_tx.send(WorkerCommand::Confirm {
                confirmed: data.confirmed.unwrap_or(false),
                tool_call_id: data.tool_call_id.unwrap_or_default(),
                yolo_turn: data.yolo_turn.unwrap_or(false),
                answers: data.answers,
            });
            Json(serde_json::json!({"status": "ok"}))
        }
        None => Json(serde_json::json!({"error": "No active task"})),
    }
}

#[derive(Deserialize)]
struct SudoRequest {
    password: Option<String>,
}

async fn chat_sudo(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
    Json(data): Json<SudoRequest>,
) -> impl IntoResponse {
    let worker = {
        let workers = state.workers.lock().unwrap();
        workers.get(&chat_id).cloned()
    };

    match worker {
        Some(w) => {
            w.pending_prompt.store(false, Ordering::Relaxed);
            let (lock, cvar) = &*w.sudo_state;
            *lock.lock().unwrap() = Some(data.password);
            cvar.notify_one();
            Json(serde_json::json!({"status": "ok"}))
        }
        None => Json(serde_json::json!({"error": "No active task"})),
    }
}

async fn chat_delete(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
) -> impl IntoResponse {
    {
        let mut workers = state.workers.lock().unwrap();
        if let Some(w) = workers.remove(&chat_id) {
            w.cancel.store(true, Ordering::Relaxed);
        }
    }
    chat_manager::delete_chat(&chat_id).ok();
    Redirect::to("/")
}

async fn chat_stop(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
) -> impl IntoResponse {
    {
        let mut workers = state.workers.lock().unwrap();
        if let Some(w) = workers.remove(&chat_id) {
            w.cancel.store(true, Ordering::Relaxed);
            // Dropping the worker ends a confirm or question wait (its channel
            // closes), but a sudo wait blocks on a condvar and would hold its
            // thread forever.
            wake_sudo_wait(&w.sudo_state);
        }
    }
    Json(serde_json::json!({"status": "stopped"}))
}

// ── Export ───────────────────────────────────────────────────────

fn html_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;").replace('\'', "&#39;")
}

fn export_filename(title: &str, extension: &str) -> String {
    let safe: String = title.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' }).collect();
    let safe = safe.trim().chars().take(50).collect::<String>();
    format!("{}.{}", if safe.is_empty() { "chat" } else { &safe }, extension)
}

fn message_text(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(parts)) => parts.iter().filter_map(|p| p.get("text").and_then(|v| v.as_str())).collect::<Vec<_>>().join(" "),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

fn export_html(chat: &Chat) -> String {
    let title = html_escape(&chat.title);
    let mut html = format!("<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title><style>body{{font:16px system-ui;max-width:900px;margin:2em auto}}section{{margin:1.5em 0}}pre{{white-space:pre-wrap;background:#f5f5f5;padding:1em}}h3{{text-transform:capitalize}}</style></head><body><h1>{}</h1>", title, title);
    for msg in &chat.messages {
        let text = html_escape(&message_text(msg.content.as_ref()));
        html.push_str(&format!("<section><h3>{}</h3><pre>{}</pre>", html_escape(&msg.role), text));
        for reference in &msg.attachments {
            if reference.kind == "image" {
                let path = format!("attachments/{}.jpg", reference.id.strip_prefix("sha256:").unwrap_or(&reference.id));
                html.push_str(&format!("<p><img src=\"{}\" alt=\"{}\" style=\"max-width:100%\"></p>", path, html_escape(&reference.name)));
            } else { html.push_str(&format!("<p>{}</p>", html_escape(&pengy_core::attachments::label(reference)))); }
        }
        html.push_str("</section>");
    }
    html.push_str("</body></html>");
    html
}

async fn chat_export_bundle(Path((chat_id, format)): Path<(String, String)>) -> impl IntoResponse {
    if format != "html" && format != "zip" { return (StatusCode::BAD_REQUEST, "format must be html or zip").into_response(); }
    let chat = match chat_manager::get_chat(&chat_id) { Some(c) => c, None => return (StatusCode::NOT_FOUND, "Chat not found").into_response() };
    let html = export_html(&chat);
    if format == "html" {
        return (StatusCode::OK, [("Content-Type", "text/html; charset=utf-8"), ("Content-Disposition", &format!("attachment; filename=\"{}\"", export_filename(&chat.title, "html")))], html).into_response();
    }
    let mut bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut bytes);
        let mut archive = zip::ZipWriter::new(cursor);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        if archive.start_file("index.html", options).is_err() || std::io::Write::write_all(&mut archive, html.as_bytes()).is_err() { return (StatusCode::INTERNAL_SERVER_ERROR, "Could not create ZIP export").into_response(); }
        for reference in chat.messages.iter().flat_map(|m| m.attachments.iter()).filter(|r| r.kind == "image") {
            if let Ok(path) = pengy_core::attachments::derivative_path(&reference.id, "image-display-v1.jpg") {
                if let Ok(data) = std::fs::read(path) {
                    let name = format!("attachments/{}.jpg", reference.id.strip_prefix("sha256:").unwrap_or(&reference.id));
                    if archive.start_file(name, options).is_ok() { let _ = std::io::Write::write_all(&mut archive, &data); }
                }
            }
        }
        if archive.finish().is_err() { return (StatusCode::INTERNAL_SERVER_ERROR, "Could not finish ZIP export").into_response(); }
    }
    (StatusCode::OK, [("Content-Type", "application/zip"), ("Content-Disposition", &format!("attachment; filename=\"{}\"", export_filename(&chat.title, "zip")))], bytes).into_response()
}

async fn chat_export(Path(chat_id): Path<String>) -> impl IntoResponse {
    let chat = match chat_manager::get_chat(&chat_id) {
        Some(c) => c,
        None => return (StatusCode::NOT_FOUND, "Chat not found").into_response(),
    };

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# {}", chat.title));
    lines.push(format!(
        "*Exported {}*",
        jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S")
    ));
    lines.push(String::new());

    for msg in &chat.messages {
        let role = &msg.role;
        let content = msg
            .content
            .as_ref()
            .and_then(|v| {
                if v.is_string() {
                    v.as_str().map(String::from)
                } else if v.is_array() {
                    let parts: Vec<String> = v
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|p| {
                            if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                                t.to_string()
                            } else if p.get("image_url").is_some() {
                                "[image]".to_string()
                            } else {
                                String::new()
                            }
                        })
                        .collect();
                    Some(parts.join(" "))
                } else {
                    Some(v.to_string())
                }
            })
            .unwrap_or_default();

        if role == "user" {
            lines.push("### 🧑 You".to_string());
            lines.push(content);
            lines.push(String::new());
        } else if role == "assistant" {
            if !msg.tool_calls.is_empty() {
                lines.push("### 🤖 Assistant (tool calls)".to_string());
                for tc in &msg.tool_calls {
                    lines.push(format!("- **{}**", tc.function.name));
                    lines.push(format!("  ```json\n  {}\n  ```", tc.function.arguments));
                }
                lines.push(String::new());
            }
            if !content.is_empty() {
                lines.push("### 🤖 Assistant".to_string());
                lines.push(content);
                lines.push(String::new());
            }
        } else if role == "tool" {
            let tc_id = msg.tool_call_id.as_deref().unwrap_or("?");
            lines.push(format!("#### 🔧 Tool result (`{}`)", tc_id));
            lines.push("```".to_string());
            lines.push(content);
            lines.push("```".to_string());
            lines.push(String::new());
        } else if role == "system" {
            let truncated = if content.len() > 200 {
                format!("{}...", &content[..200])
            } else {
                content
            };
            lines.push(format!("*System: {}*", truncated));
            lines.push(String::new());
        }
    }

    let safe_title: String = chat
        .title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_title = safe_title.trim().chars().take(50).collect::<String>();
    let filename = if safe_title.is_empty() {
        "chat.md".to_string()
    } else {
        format!("{}.md", safe_title)
    };

    (
        StatusCode::OK,
        [
            ("Content-Type", "text/markdown; charset=utf-8"),
            (
                "Content-Disposition",
                &format!("attachment; filename=\"{}\"", filename),
            ),
        ],
        lines.join("\n"),
    )
        .into_response()
}

// ── NEW: Rename ──────────────────────────────────────────────────

#[derive(Deserialize)]
struct RenameRequest {
    title: Option<String>,
    /// "model" when the client saves an unedited generated title; anything a
    /// person typed is "user", which Bulk Rename never overwrites.
    source: Option<String>,
}

async fn chat_rename(
    Path(chat_id): Path<String>,
    Json(data): Json<RenameRequest>,
) -> impl IntoResponse {
    let new_title = data.title.unwrap_or_default().trim().to_string();
    if new_title.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Empty title"})),
        )
            .into_response();
    }

    let mut chat = match chat_manager::get_chat(&chat_id) {
        Some(c) => c,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "Chat not found"})),
            )
                .into_response()
        }
    };

    let source = match data.source.as_deref() {
        Some(chat_manager::TITLE_SOURCE_MODEL) => chat_manager::TITLE_SOURCE_MODEL,
        _ => chat_manager::TITLE_SOURCE_USER,
    };
    chat.title = new_title.clone();
    chat.title_source = Some(source.into());
    chat_manager::save_chat(&chat).ok();
    Json(serde_json::json!({"status": "ok", "title": new_title})).into_response()
}

/// Suggest a title with the configured model. Does not save it.
async fn chat_generate_title(Path(chat_id): Path<String>) -> impl IntoResponse {
    let Some(chat) = chat_manager::get_chat(&chat_id) else {
        return (StatusCode::NOT_FOUND, Json(serde_json::json!({"error": "Chat not found"}))).into_response();
    };
    let config = config::load_config();
    match chat_title::generate_title(&config, &chat).await {
        Ok(title) => Json(serde_json::json!({"title": title})).into_response(),
        Err(chat_title::TitleError::Unusable(m)) => {
            (StatusCode::BAD_REQUEST, Json(serde_json::json!({"error": m}))).into_response()
        }
        Err(chat_title::TitleError::Failed(m)) => {
            (StatusCode::BAD_GATEWAY, Json(serde_json::json!({"error": m}))).into_response()
        }
    }
}

// ── Redact ─────────────────────────────────────────────────────

#[derive(Deserialize, Default)]
struct RedactRequest {
    count: Option<serde_json::Value>,
}

/// Delete the last N raw messages (default 1) from the chat.
///
/// The context-pruning "undo" button: repeatable all the way to an empty
/// chat. Refused while a turn is in flight for this chat, since popping
/// messages out from under an in-progress LlmClient run (which holds its own
/// snapshot mid-run) would race with the worker's own saves.
async fn chat_redact(
    State(state): State<AppState>,
    Path(chat_id): Path<String>,
    body: Option<Json<RedactRequest>>,
) -> impl IntoResponse {
    let active = {
        let workers = state.workers.lock().unwrap();
        workers
            .get(&chat_id)
            .map(|w| !w.done.load(Ordering::Relaxed))
            .unwrap_or(false)
    };
    if active {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error": "Cannot redact while a response is in progress"})),
        )
            .into_response();
    }

    let count_value = body
        .and_then(|Json(b)| b.count)
        .unwrap_or(serde_json::json!(1));
    let n = match count_value
        .as_u64()
        .or_else(|| count_value.as_i64().filter(|v| *v >= 0).map(|v| v as u64))
    {
        Some(n) if n >= 1 => n as usize,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "count must be an integer"})),
            )
                .into_response()
        }
    };

    let mut chat = match chat_manager::get_chat(&chat_id) {
        Some(c) => c,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "Chat not found"})),
            )
                .into_response()
        }
    };

    let before = chat.messages.len();
    for _ in 0..n.min(before) {
        chat.messages = chat_manager::redact_last_message(&chat.messages);
    }
    chat_manager::save_chat(&chat).ok();

    Json(serde_json::json!({
        "status": "ok",
        "removed": before - chat.messages.len(),
        "message_count": chat.messages.len(),
    }))
    .into_response()
}

// ── Tasks (prompt templates) ──────────────────────────────────────
// Chat-independent: same store (tasks.json) as the GUI's Tasks dialog. The
// client fills placeholders, renders here, then feeds the result through the
// normal /send path.

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

/// Sidebar chat search (Enter in the search box): every result at once, as
/// `{"results": [...], "truncated": bool}` -- same shape as the Python edition.
async fn search_api(Query(params): Query<SearchQuery>) -> impl IntoResponse {
    let found = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        let mut truncated = false;
        pengy_core::chat_search::search_chats(
            &params.q,
            pengy_core::chat_search::MAX_RESULTS,
            &|| false,
            &mut |event| match event {
                SearchEvent::Result { .. } => results.push(event),
                SearchEvent::Done { truncated: t, .. } => truncated = t,
                SearchEvent::Progress { .. } => {}
            },
        );
        (results, truncated)
    })
    .await;
    match found {
        Ok((results, truncated)) => Json(serde_json::json!({"results": results, "truncated": truncated})).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "search failed").into_response(),
    }
}

async fn list_tasks() -> impl IntoResponse {
    let tasks: Vec<serde_json::Value> = task_manager::load_tasks()
        .into_iter()
        .map(|t| {
            let placeholders = task_manager::extract_placeholders(&t.template);
            serde_json::json!({
                "id": t.id,
                "title": t.title,
                "template": t.template,
                "placeholders": placeholders,
            })
        })
        .collect();
    Json(serde_json::json!({"tasks": tasks}))
}

#[derive(Deserialize)]
struct RenderTaskRequest {
    id: String,
    values: serde_json::Value,
}

async fn render_task(Json(data): Json<RenderTaskRequest>) -> impl IntoResponse {
    let task = match task_manager::get_task(&data.id) {
        Some(t) => t,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "Task not found"})),
            )
                .into_response()
        }
    };

    let values: std::collections::HashMap<String, String> = match data.values {
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect(),
        serde_json::Value::Null => std::collections::HashMap::new(),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "values must be an object"})),
            )
                .into_response()
        }
    };

    let prompt = task_manager::render_template(&task.template, &values)
        .trim()
        .to_string();
    Json(serde_json::json!({"prompt": prompt})).into_response()
}

// ── NEW: Slash Commands ──────────────────────────────────────────

#[derive(Deserialize)]
struct CommandRequest {
    command: Option<String>,
}

async fn chat_command(
    Path(chat_id): Path<String>,
    Json(data): Json<CommandRequest>,
) -> impl IntoResponse {
    let cmd_text = data.command.unwrap_or_default().trim().to_string();
    if !cmd_text.starts_with('/') {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "Not a command"})),
        )
            .into_response();
    }

    let parts: Vec<&str> = cmd_text.split_whitespace().collect();
    let cmd = parts[0].to_lowercase();
    let args: Vec<&str> = parts[1..].to_vec();

    let mut config = config::load_config();

    if cmd == "/yolo" {
        let modes = ["none", "safe", "all"];
        let current = &config.tool_confirmation;
        let new_mode = if !args.is_empty() && modes.contains(&args[0]) {
            args[0].to_string()
        } else {
            let idx = modes.iter().position(|m| m == current).unwrap_or(2);
            modes[(idx + 1) % 3].to_string()
        };
        config.tool_confirmation = new_mode.clone();
        config::save_config(&config).ok();

        let label = match new_mode.as_str() {
            "all" => "YOLO",
            "safe" => "Safe",
            _ => "Confirm All",
        };
        return Json(serde_json::json!({
            "type": "config",
            "message": format!("Tool Confirmation: {}", label),
            "config": {
                "model": config.model,
                "tool_confirmation": new_mode,
            }
        }))
        .into_response();
    }

    if cmd == "/model" && !args.is_empty() {
        config.model = args[0].to_string();
        config::save_config(&config).ok();
        return Json(serde_json::json!({
            "type": "config",
            "message": format!("Model: {}", args[0]),
            "config": {
                "model": args[0],
                "tool_confirmation": config.tool_confirmation,
            }
        }))
        .into_response();
    }

    if cmd == "/new" {
        let chat = chat_manager::create_chat("New Chat").unwrap();
        return Json(serde_json::json!({
            "type": "redirect",
            "url": format!("/chat/{}", chat.id),
        }))
        .into_response();
    }

    if cmd == "/export" {
        return Json(serde_json::json!({
            "type": "redirect",
            "url": format!("/chat/{}/export", chat_id),
        }))
        .into_response();
    }

    if cmd == "/rename" && !args.is_empty() {
        let new_title = args.join(" ");
        if let Some(mut chat) = chat_manager::get_chat(&chat_id) {
            chat.title = new_title.clone();
            chat.title_source = Some(chat_manager::TITLE_SOURCE_USER.into());
            chat_manager::save_chat(&chat).ok();
            return Json(serde_json::json!({
                "type": "rename",
                "title": new_title,
            }))
            .into_response();
        }
    }

    if cmd == "/title" {
        if let Some(mut chat) = chat_manager::get_chat(&chat_id) {
            let new_title = match chat_title::generate_title(&config, &chat).await {
                Ok(t) => t,
                Err(e) => {
                    return Json(serde_json::json!({
                        "type": "message",
                        "message": format!("Couldn't generate a title: {e}"),
                    }))
                    .into_response();
                }
            };
            chat.title = new_title.clone();
            chat.title_source = Some(chat_manager::TITLE_SOURCE_MODEL.into());
            chat_manager::save_chat(&chat).ok();
            return Json(serde_json::json!({"type": "rename", "title": new_title})).into_response();
        }
    }

    if cmd == "/help" {
        return Json(serde_json::json!({
            "type": "message",
            "message": "Slash commands: /new /yolo [none|safe|all] /model <name> /rename <title> /title /export /help",
        }))
        .into_response();
    }

    Json(serde_json::json!({
        "type": "message",
        "message": format!("Unknown command: {}. Try /help.", cmd),
    }))
    .into_response()
}

// ── NEW: Fetch Models API ────────────────────────────────────────

async fn models_api() -> impl IntoResponse {
    let config = config::load_config();
    let base_url = config.base_url.trim_end_matches('/');
    let url = format!("{}/models", base_url);

    let client = reqwest::Client::new();
    match client
        .get(&url)
        .header("Authorization", format!("Bearer {}", config.api_key))
        .header("api-key", &config.api_key)
        .header("User-Agent", &config.user_agent)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
    {
        Ok(resp) => match resp.json::<serde_json::Value>().await {
            Ok(data) => {
                let mut model_ids: Vec<String> = data["data"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|m| m["id"].as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                model_ids.sort();
                Json(serde_json::json!({"models": model_ids}))
            }
            Err(e) => Json(serde_json::json!({"error": e.to_string()})),
        },
        Err(e) => Json(serde_json::json!({"error": e.to_string()})),
    }
}

// ── File serving for local images ───────────────────────────────────

async fn serve_attachment(
    axum::extract::Path((digest, derivative)): axum::extract::Path<(String, String)>,
) -> impl IntoResponse {
    if !regex::Regex::new(r"^[0-9a-f]{64}$").unwrap().is_match(&digest) || !matches!(derivative.as_str(), "thumbnail" | "display") {
        return (StatusCode::BAD_REQUEST, "Invalid attachment").into_response();
    }
    let name = if derivative == "thumbnail" { "thumbnail-256-v1.jpg" } else { "image-display-v1.jpg" };
    let id = format!("sha256:{digest}");
    let path = match pengy_core::attachments::derivative_path(&id, name) { Ok(p) => p, Err(_) => return (StatusCode::BAD_REQUEST, "Invalid attachment").into_response() };
    match tokio::fs::read(path).await {
        Ok(data) => (StatusCode::OK, [(axum::http::header::CONTENT_TYPE, "image/jpeg"), (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff")], data).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Attachment not found").into_response(),
    }
}

async fn serve_file(
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let raw_path = params.get("path").map(String::as_str).unwrap_or("");
    if raw_path.is_empty() {
        return (StatusCode::BAD_REQUEST, "Missing path parameter").into_response();
    }

    // Expand ~ and resolve symlinks
    let path = match std::path::Path::new(raw_path).canonicalize() {
        Ok(p) => p,
        Err(_) => return (StatusCode::NOT_FOUND, "File not found").into_response(),
    };

    if !path.is_file() {
        return (StatusCode::NOT_FOUND, "File not found").into_response();
    }

    // Security: only serve files under allowed directories
    let home = match std::env::var_os("HOME") {
        Some(h) => std::path::PathBuf::from(h),
        None => return (StatusCode::FORBIDDEN, "Access denied").into_response(),
    };

    let allowed = [
        home.join("Pictures"),
        home.join("Downloads"),
        home.join("Desktop"),
        std::path::PathBuf::from("/tmp"),
    ];

    let is_allowed = allowed
        .iter()
        .any(|root| path == *root || path.starts_with(root));

    if !is_allowed {
        return (StatusCode::FORBIDDEN, "Access denied").into_response();
    }

    // Guess MIME type from extension
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("bmp") => "image/bmp",
        _ => "image/png", // default for unknown (most plots are PNG)
    };

    match tokio::fs::read(&path).await {
        Ok(data) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, mime)],
            data,
        )
            .into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Cannot read file").into_response(),
    }
}

// ── Settings ─────────────────────────────────────────────────────

async fn settings_get() -> impl IntoResponse {
    let config = config::load_config();
    let chats = chat_manager::load_index();
    Html(templates::settings_page(&config, &chats, false))
}

async fn about_get() -> impl IntoResponse {
    let chats = chat_manager::load_index();
    Html(templates::about_page(&chats))
}

#[derive(Deserialize)]
struct SettingsForm {
    base_url: Option<String>,
    model: Option<String>,
    system_message: Option<String>,
    user_agent: Option<String>,
    api_key: Option<String>,
    tool_confirmation: Option<String>,
    timestamps_in_provider_view: Option<String>,
    reasoning_effort: Option<String>,
    preserve_reasoning: Option<String>,
    llm_timeout: Option<String>,
    tool_timeout: Option<String>,
    tool_output_max_chars: Option<String>,
    download_max_mb: Option<String>,
    context_keep_turns: Option<String>,
    compaction_model: Option<String>,
    compaction_mode: Option<String>,
    compaction_window: Option<String>,
    compact_at_percent: Option<String>,
    theme_mode: Option<String>,
}

async fn settings_post(Form(form): Form<SettingsForm>) -> impl IntoResponse {
    let mut config = config::load_config();

    if let Some(v) = form.base_url {
        config.base_url = v.trim().to_string();
    }
    // Shared with the desktop app; anything but the three modes is ignored
    // rather than saved.
    if let Some(v) = &form.theme_mode {
        if matches!(v.as_str(), "system" | "light" | "dark") {
            config.theme_mode = v.clone();
        }
    }
    if let Some(v) = form.model {
        config.model = v.trim().to_string();
    }
    if let Some(v) = form.system_message {
        config.system_message = v.trim().to_string();
    }
    if let Some(v) = form.user_agent {
        config.user_agent = v.trim().to_string();
    }
    if let Some(v) = &form.api_key {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            config.api_key = trimmed.to_string();
        }
    }
    if let Some(v) = &form.tool_confirmation {
        if ["all", "safe", "none"].contains(&v.as_str()) {
            config.tool_confirmation = v.clone();
        }
    }
    if let Some(v) = &form.timestamps_in_provider_view {
        if ["off", "tools", "tools+user"].contains(&v.as_str()) {
            config.timestamps_in_provider_view = v.clone();
        }
    }
    if let Some(v) = &form.reasoning_effort {
        if [
            "", "none", "minimal", "low", "medium", "high", "xhigh", "max",
        ]
        .contains(&v.as_str())
        {
            config.reasoning_effort = v.clone();
        }
    }
    config.preserve_reasoning = form.preserve_reasoning.is_some();
    if let Some(v) = &form.llm_timeout {
        if let Ok(n) = v.parse::<u64>() {
            config.llm_timeout = n.max(1);
        }
    }
    if let Some(v) = &form.tool_timeout {
        if let Ok(n) = v.parse::<u64>() {
            config.tool_timeout = n.max(1);
        }
    }
    if let Some(v) = &form.tool_output_max_chars {
        if let Ok(n) = v.parse::<usize>() {
            config.tool_output_max_chars = n;
        }
    }
    if let Some(v) = &form.download_max_mb {
        if let Ok(n) = v.parse::<u64>() {
            config.download_max_mb = n;
        }
    }
    if let Some(v) = &form.context_keep_turns {
        if let Ok(n) = v.parse::<usize>() {
            config.context_keep_turns = n;
        }
    }

    if let Some(mode)=&form.compaction_mode {
        let selected=form.compaction_model.as_deref().unwrap_or(&config.model).trim().to_string();
        let result=(|| -> Result<(),String> {
            if selected!=config.model {return Err("Compaction model does not match selected model".into());}
            let window=if mode=="explicit" {form.compaction_window.as_deref().unwrap_or("0").parse::<u64>().map_err(|_|"Invalid window")?}else{0};
            let percent=form.compact_at_percent.as_deref().map(|s|s.parse::<u64>().map_err(|_|"Invalid threshold".to_string())).transpose()?;
            let selected=selected.to_string();
            config::set_compaction_policy(&mut config,&selected,mode,window,percent)
        })();
        if let Err(error)=result {return (StatusCode::BAD_REQUEST,error).into_response();}
    }
    config::save_config(&config).ok();

    let chats = chat_manager::load_index();
    Html(templates::settings_page(&config, &chats, true)).into_response()
}

// ── Base64 decode helper ─────────────────────────────────────────

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(input)
        .map_err(|e| e.to_string())
}

fn is_image_filename(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
        || lower.ends_with(".bmp")
}

// ── Message grouping ─────────────────────────────────────────────

struct Turn {
    turn_type: TurnType,
}

enum TurnType {
    // `index` is the message's position in the chat's stored messages, which
    // search hits point at (rendered as id="msg-<index>").
    User { content: String, attachments: Vec<pengy_core::attachments::AttachmentRef>, index: usize },
    Assistant { html: String, index: usize },
    ToolUse { events: Vec<ToolEvent> },
}

struct ToolEvent {
    name: String,
    args: serde_json::Value,
    tool_call_id: String,
    safe_id: String,
    summary: String,
    result: Option<String>,
    declined: bool,
}

fn group_messages(raw_messages: &[ChatMessage]) -> Vec<Turn> {
    let messages = chat_manager::clean_dangling_tool_calls(raw_messages);
    // The repair only drops and inserts tool messages, so the n-th non-tool
    // message here is the n-th non-tool message of the stored chat.
    let mut positions = raw_messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role != "tool")
        .map(|(n, _)| n);
    let mut turns = Vec::new();
    let mut i = 0;

    while i < messages.len() {
        let msg = &messages[i];
        let index = if msg.role == "tool" { 0 } else { positions.next().unwrap_or(0) };

        if msg.role == "user" {
            let content = msg
                .content
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            turns.push(Turn {
                turn_type: TurnType::User { content, attachments: msg.attachments.clone(), index },
            });
            i += 1;
        } else if msg.role == "assistant" {
            let content = msg
                .content
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            if !msg.tool_calls.is_empty() {
                if !content.is_empty() {
                    turns.push(Turn {
                        turn_type: TurnType::Assistant {
                            html: format!(
                                "{}{}",
                                render_reasoning_html(&reasoning_text(msg), index),
                                render_markdown(&content)
                            ),
                            index,
                        },
                    });
                }

                let mut events: Vec<ToolEvent> = msg
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        let args: serde_json::Value =
                            serde_json::from_str(&tc.function.arguments).unwrap_or_default();
                        ToolEvent {
                            name: tc.function.name.clone(),
                            args: args.clone(),
                            tool_call_id: tc.id.clone(),
                            safe_id: safe_id(&tc.id),
                            summary: tool_summary(&tc.function.name, &args),
                            result: None,
                            declined: false,
                        }
                    })
                    .collect();

                i += 1;
                while i < messages.len() && messages[i].role == "tool" {
                    let tc_id = messages[i]
                        .tool_call_id
                        .as_deref()
                        .unwrap_or("")
                        .to_string();
                    let result = messages[i]
                        .content
                        .as_ref()
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    for ev in &mut events {
                        if ev.tool_call_id == tc_id {
                            ev.declined = result == "Tool execution was declined by user."
                                || result == "Tool execution was cancelled by user.";
                            ev.result = Some(result.clone());
                        }
                    }
                    i += 1;
                }

                turns.push(Turn {
                    turn_type: TurnType::ToolUse { events },
                });
            } else {
                if !content.is_empty() {
                    turns.push(Turn {
                        turn_type: TurnType::Assistant {
                            html: format!(
                                "{}{}",
                                render_reasoning_html(&reasoning_text(msg), index),
                                render_markdown(&content)
                            ),
                            index,
                        },
                    });
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    turns
}

// ── Markdown rendering ───────────────────────────────────────────

/// The model's reasoning text for a stored message, if any.
fn reasoning_text(m: &ChatMessage) -> String {
    m.reasoning_content
        .as_ref()
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// Collapsible reasoning card for an assistant message, like the tool cards.
/// Completed turns show it collapsed with a first-line preview (the live stream
/// already showed the thinking expanded while the model was writing it).
fn render_reasoning_html(reasoning: &str, rid: usize) -> String {
    let trimmed = reasoning.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let first_line = trimmed.lines().next().unwrap_or("");
    let preview = if first_line.chars().count() > 120 {
        format!("{}…", first_line.chars().take(120).collect::<String>())
    } else {
        first_line.to_string()
    };
    format!(
        r##"<div class="reasoning-card mb-1"><div class="reasoning-header" data-bs-toggle="collapse" data-bs-target="#reasoning-{rid}" role="button" aria-expanded="false"><i class="bi bi-lightbulb text-info" style="font-size:.8rem"></i><span class="fw-semibold">Reasoning</span><span class="reasoning-preview text-muted">{preview}</span><i class="bi bi-chevron-down ms-auto" style="font-size:.7rem"></i></div><div class="collapse" id="reasoning-{rid}"><pre class="reasoning-output">{body}</pre></div></div>"##,
        preview = html_escape(&preview),
        body = html_escape(trimmed),
    )
}

fn render_markdown(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }

    let mut html = String::new();
    let mut in_code_block = false;
    let mut in_paragraph = false;
    let mut in_ul = false;
    let mut in_ol = false;
    let mut in_blockquote = false;
    let mut table_lines: Vec<String> = Vec::new();

    let close_lists = |in_ul: &mut bool, in_ol: &mut bool, html: &mut String| {
        if *in_ul {
            html.push_str("</ul>\n");
            *in_ul = false;
        }
        if *in_ol {
            html.push_str("</ol>\n");
            *in_ol = false;
        }
    };

    for line in text.lines() {
        if !table_lines.is_empty()
            && !in_code_block
            && !(line.trim().starts_with('|') && line.trim().ends_with('|'))
        {
            html.push_str(&render_table(&table_lines));
            table_lines.clear();
        }
        if line.starts_with("```") {
            if in_code_block {
                html.push_str("</code></pre>\n");
                in_code_block = false;
            } else {
                if in_paragraph {
                    html.push_str("</p>\n");
                    in_paragraph = false;
                }
                close_lists(&mut in_ul, &mut in_ol, &mut html);
                if in_blockquote {
                    html.push_str("</blockquote>\n");
                    in_blockquote = false;
                }
                html.push_str("<pre><code>");
                in_code_block = true;
            }
            continue;
        }

        if in_code_block {
            html.push_str(&escape_html(line));
            html.push('\n');
            continue;
        }

        let trimmed = line.trim();

        if trimmed.is_empty() {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            // A blank line makes a list "loose"; it does not end the list.
            // Leave in_ul/in_ol open — the next non-list block or EOF closes it.
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            continue;
        }

        if trimmed.starts_with("### ") {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            html.push_str(&format!("<h3>{}</h3>\n", inline_markdown(&trimmed[4..])));
        } else if trimmed.starts_with("## ") {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            html.push_str(&format!("<h2>{}</h2>\n", inline_markdown(&trimmed[3..])));
        } else if trimmed.starts_with("# ") {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            html.push_str(&format!("<h1>{}</h1>\n", inline_markdown(&trimmed[2..])));
        } else if trimmed.starts_with("> ") || trimmed == ">" {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if !in_blockquote {
                html.push_str("<blockquote>\n");
                in_blockquote = true;
            }
            let content = trimmed.strip_prefix("> ").unwrap_or("");
            if !content.is_empty() {
                html.push_str(&format!("<p>{}</p>\n", inline_markdown(content)));
            }
        } else if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            if in_ol {
                html.push_str("</ol>\n");
                in_ol = false;
            }
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            if !in_ul {
                html.push_str("<ul>\n");
                in_ul = true;
            }
            html.push_str(&format!("<li>{}</li>\n", inline_markdown(&trimmed[2..])));
        } else if is_ordered_list_item(trimmed) {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            if in_ul {
                html.push_str("</ul>\n");
                in_ul = false;
            }
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            if !in_ol {
                html.push_str("<ol>\n");
                in_ol = true;
            }
            let content = trimmed.splitn(2, ". ").nth(1).unwrap_or("");
            html.push_str(&format!("<li>{}</li>\n", inline_markdown(content)));
        } else if trimmed.starts_with('|') && trimmed.ends_with('|') {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            table_lines.push(trimmed.to_string());
            continue;
        } else {
            if in_paragraph {
                html.push_str("</p>\n");
                in_paragraph = false;
            }
            close_lists(&mut in_ul, &mut in_ol, &mut html);
            if in_blockquote {
                html.push_str("</blockquote>\n");
                in_blockquote = false;
            }
            if !in_paragraph {
                html.push_str("<p>");
                in_paragraph = true;
            } else {
                html.push_str("<br>");
            }
            html.push_str(&inline_markdown(trimmed));
            html.push('\n');
        }
    }

    if !table_lines.is_empty() {
        html.push_str(&render_table(&table_lines));
    }
    if in_code_block {
        html.push_str("</code></pre>\n");
    }
    if in_ul {
        html.push_str("</ul>\n");
    }
    if in_ol {
        html.push_str("</ol>\n");
    }
    if in_blockquote {
        html.push_str("</blockquote>\n");
    }
    if in_paragraph {
        html.push_str("</p>\n");
    }

    fix_file_urls(&html)
}

fn is_ordered_list_item(line: &str) -> bool {
    let dot_pos = match line.find(". ") {
        Some(p) => p,
        None => return false,
    };
    let prefix = &line[..dot_pos];
    !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit())
}

fn render_table(lines: &[String]) -> String {
    fn parse_row(line: &str) -> Vec<String> {
        let trimmed = line.trim().trim_matches('|');
        trimmed.split('|').map(|c| c.trim().to_string()).collect()
    }

    fn is_separator(line: &str) -> bool {
        let trimmed = line.trim().trim_matches('|');
        trimmed
            .split('|')
            .all(|c| c.trim().chars().all(|ch| ch == '-' || ch == ':') && !c.trim().is_empty())
    }

    if lines.is_empty() {
        return String::new();
    }

    let mut html = String::from("<table>\n");

    let has_header = lines.len() >= 2 && is_separator(&lines[1]);

    if has_header {
        let cells = parse_row(&lines[0]);
        html.push_str("<thead><tr>");
        for cell in &cells {
            html.push_str(&format!("<th>{}</th>", inline_markdown(cell)));
        }
        html.push_str("</tr></thead>\n");
    }

    let body_start = if has_header { 2 } else { 0 };
    if body_start < lines.len() {
        html.push_str("<tbody>\n");
        for line in &lines[body_start..] {
            if is_separator(line) {
                continue;
            }
            let cells = parse_row(line);
            html.push_str("<tr>");
            for cell in &cells {
                html.push_str(&format!("<td>{}</td>", inline_markdown(cell)));
            }
            html.push_str("</tr>\n");
        }
        html.push_str("</tbody>\n");
    }

    html.push_str("</table>\n");
    html
}

// Compiled once. `inline_markdown` runs for every heading, paragraph, list item
// and table cell, so building these per call recompiled five regexes thousands
// of times when rendering a long chat.
static IMG_RE: std::sync::LazyLock<regex::Regex> =
    // URLs may hold one level of balanced parentheses (Wikipedia's Foo_(bar)).
    std::sync::LazyLock::new(|| regex::Regex::new(r"!\[([^\]]*)\]\(((?:[^()\s]|\([^()\s]*\))+)\)").unwrap());
static CODE_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"`([^`]+)`").unwrap());
static BOLD_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\*\*([^*]+)\*\*").unwrap());
static ITALIC_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\*([^*]+)\*").unwrap());
static LINK_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\[([^\]]+)\]\(((?:[^()\s]|\([^()\s]*\))+)\)").unwrap());

/// Whether a link or image URL (already HTML-escaped) may keep its URL.
/// Model output is untrusted -- it can echo a fetched page -- and a
/// `javascript:` link would run in this origin, which can drive the whole
/// API.  Scheme-less URLs (relative and local file paths, #anchors) are fine.
/// Same rule as the Python and C++ editions.
fn safe_url(escaped_url: &str) -> bool {
    // Browsers ignore whitespace and control characters inside a scheme.
    let plain: String = escaped_url
        .replace("&amp;", "&")
        .chars()
        .filter(|c| *c > ' ')
        .collect::<String>()
        .to_ascii_lowercase();
    match plain.split_once(':') {
        Some((scheme, _))
            if !scheme.is_empty()
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) =>
        {
            matches!(scheme, "http" | "https" | "mailto" | "file")
        }
        _ => true,
    }
}

fn inline_markdown(text: &str) -> String {
    let escaped = escape_html(text);
    // Inline code is copied through untouched; the other rules only see the
    // text between code spans, so `*args*` in code stays as written.
    let mut result = String::with_capacity(escaped.len());
    let mut pos = 0;
    for m in CODE_RE.captures_iter(&escaped) {
        let whole = m.get(0).unwrap();
        result.push_str(&inline_text(&escaped[pos..whole.start()]));
        result.push_str(&format!("<code>{}</code>", &m[1]));
        pos = whole.end();
    }
    result.push_str(&inline_text(&escaped[pos..]));
    result
}

/// Images, emphasis and links in already-escaped text outside code spans.
fn inline_text(escaped: &str) -> String {
    // Images — must come before link regex so ![alt](url) isn't partially matched
    let mut result = IMG_RE
        .replace_all(escaped, |c: &regex::Captures| {
            if safe_url(&c[2]) {
                format!(r#"<img src="{}" alt="{}">"#, &c[2], &c[1])
            } else {
                format!(r#"<img alt="{}">"#, &c[1])
            }
        })
        .to_string();

    result = BOLD_RE
        .replace_all(&result, "<strong>$1</strong>")
        .to_string();

    result = ITALIC_RE.replace_all(&result, "<em>$1</em>").to_string();

    LINK_RE
        .replace_all(&result, |c: &regex::Captures| {
            if safe_url(&c[2]) {
                format!(r#"<a href="{}">{}</a>"#, &c[2], &c[1])
            } else {
                format!("<a>{}</a>", &c[1])
            }
        })
        .to_string()
}

/// Percent-encode a file path for use in a query string.
fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Replace ``file://`` image URLs with ``/files?path=`` URLs that browsers
/// can load.  Browsers block ``file://`` from HTTP pages as a security
/// restriction.
static FILE_URL_RE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r#"src="file://([^"]+)""#).unwrap());

fn fix_file_urls(html: &str) -> String {
    let re: &regex::Regex = &FILE_URL_RE;
    re.replace_all(html, |caps: &regex::Captures| {
        let path = &caps[1];
        // Expand ~ to the user's home directory
        let expanded = if let (Some(home), Some(suffix)) =
            (std::env::var_os("HOME"), path.strip_prefix('~'))
        {
            format!("{}{}", home.to_string_lossy(), suffix)
        } else {
            path.to_string()
        };
        let encoded = percent_encode_path(&expanded);
        format!(r#"src="/files?path={}""#, encoded)
    })
    .to_string()
}

fn truncate_on_char_boundary(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

// ── Build messages ───────────────────────────────────────────────

fn build_messages(chat: &Chat, config: &Config) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    if !config.system_message.is_empty() {
        messages.push(ChatMessage {
            role: "system".into(),
            content: Some(serde_json::Value::String(config::render_system_message(
                &config.system_message,
            ))),
            attachments: vec![],
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        });
    }
    let raw = chat_manager::clean_dangling_tool_calls(&chat.messages);
    let raw = chat_manager::elide_old_tool_results(&raw, config.context_keep_turns);
    messages.extend(raw);
    messages
}

// ── HTML Templates ───────────────────────────────────────────────

mod templates {
    use super::*;

    /// The configured theme mode, validated; "system" is resolved client-side.
    pub fn theme_mode(config: &Config) -> &'static str {
        match config.theme_mode.as_str() {
            "light" => "light",
            "dark" => "dark",
            _ => "system",
        }
    }

    fn base(
        title: &str,
        sidebar_chats: &str,
        navbar_center: &str,
        main: &str,
        extra_style: &str,
        scripts: &str,
    ) -> String {
        // Sidebar chat search, shared verbatim with the Python and C++ editions.
        let search_js = include_str!("../templates/chat-search.js");
        // Theme: the shared resolver script + colour tokens (see the file).
        let theme_head = include_str!("../templates/theme-head.html");
        let theme_mode = theme_mode(&config::load_config());
        let bs_theme = if theme_mode == "dark" { "dark" } else { "light" };
        format!(
            r##"<!DOCTYPE html>
<html lang="en" data-bs-theme="{bs_theme}" data-theme-mode="{theme_mode}">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover">
  <title>{title}</title>
{theme_head}
  <link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/bootstrap@5.3.3/dist/css/bootstrap.min.css">
  <link rel="stylesheet" href="https://cdn.jsdelivr.net/npm/bootstrap-icons@1.11.3/font/bootstrap-icons.min.css">
  <style>
    html, body {{ height: 100%; }}
    .app-shell {{ display: flex; flex-direction: column; height: 100vh; height: 100dvh; }}
    .app-body {{ display: flex; flex: 1; min-height: 0; overflow: hidden; }}
    @media (min-width: 768px) {{
      body {{ display: flex; flex-direction: row; }}
      #sidebarOffcanvas {{
        position: relative !important; transform: none !important; visibility: visible !important;
        width: 260px !important; height: 100vh !important; height: 100dvh !important; flex-shrink: 0;
        border-right: 1px solid var(--bs-border-color); display: flex !important;
        flex-direction: column; z-index: auto !important; top: auto !important;
        bottom: auto !important; left: auto !important;
      }}
      #sidebarOffcanvas ~ .offcanvas-backdrop {{ display: none !important; }}
      .app-shell {{ flex: 1; min-width: 0; }}
      #sidebarOffcanvas .offcanvas-header {{ display: none; }}
      #sidebarOffcanvas .offcanvas-body {{ padding: 0; display: flex; flex-direction: column; overflow: hidden; }}
    }}
    #sidebarOffcanvas .offcanvas-header {{ border-bottom: 1px solid var(--bs-border-color); }}
    #sidebarOffcanvas .offcanvas-body {{ display: flex; flex-direction: column; padding: 0; overflow: hidden; }}
    .chat-list {{ overflow-y: auto; flex: 1; }}
    .chat-list-item {{ display: flex; align-items: center; padding: 0.5rem 0.75rem; border-radius: 6px; text-decoration: none; color: var(--bs-body-color); gap: 0.4rem; min-height: 44px; }}
    .chat-list-item:hover {{ background: var(--bs-secondary-bg); color: var(--bs-body-color); }}
    .chat-list-item.active {{ background: var(--bs-tertiary-bg); }}
    .chat-list-item .chat-title {{ overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 0.85rem; flex: 1; }}
    .chat-list-item .delete-btn {{ opacity: 0; border: none; background: none; color: var(--bs-secondary-color); padding: 0.25rem 0.35rem; font-size: 0.8rem; flex-shrink: 0; min-width: 28px; min-height: 28px; }}
    @media (hover: none) and (pointer: coarse) {{ .chat-list-item .delete-btn {{ opacity: 0.5; }} }}
    .chat-list-item:hover .delete-btn {{ opacity: 1; }}
    /* The chat bubble doubles as the Edit Chat button: it turns into a pencil on hover. */
    .chat-list-item .edit-btn {{ border: none; background: none; color: var(--bs-secondary-color); padding: 0; margin: -0.25rem 0 -0.25rem -0.35rem; font-size: 0.8rem; flex-shrink: 0; min-width: 28px; min-height: 28px; border-radius: 4px; }}
    .chat-list-item .edit-btn .bi-pencil {{ display: none; }}
    .chat-list-item .edit-btn:hover, .chat-list-item .edit-btn:focus-visible {{ color: var(--bs-primary); background: var(--bs-tertiary-bg); }}
    .chat-list-item .edit-btn:hover .bi-pencil, .chat-list-item .edit-btn:focus-visible .bi-pencil {{ display: inline; }}
    .chat-list-item .edit-btn:hover .bi-chat-left-text, .chat-list-item .edit-btn:focus-visible .bi-chat-left-text {{ display: none; }}
    .chat-list-item .delete-btn:hover {{ color: var(--bs-danger); }}
    .messages-area {{ flex: 1; overflow-y: auto; -webkit-overflow-scrolling: touch; padding: 1rem 0.75rem; }}
    @media (min-width: 576px) {{ .messages-area {{ padding: 1.25rem 1rem; }} }}
    .msg-user {{ display: flex; justify-content: flex-end; margin-bottom: 0.85rem; }}
    .bubble-user {{ max-width: 85%; background: var(--bs-secondary-bg); border-radius: 18px 18px 4px 18px; padding: 0.6rem 1rem; white-space: pre-wrap; word-break: break-word; font-size: 0.9rem; }}
    .msg-assistant {{ display: flex; justify-content: flex-start; margin-bottom: 0.85rem; }}
    .bubble-assistant {{ max-width: 90%; background: var(--bs-tertiary-bg); border-radius: 4px 18px 18px 18px; padding: 0.75rem 1rem; font-size: 0.9rem; word-break: break-word; }}
    .msg-tool {{ margin-bottom: 0.5rem; }}
    .tool-card {{ background: var(--bs-body-bg); border: 1px solid var(--bs-border-color); border-left: 3px solid #f9e2af; border-radius: 6px; padding: 0.5rem 0.75rem; max-width: 90%; font-size: 0.82rem; }}
    .tool-card.declined {{ border-left-color: var(--bs-danger); }}
    .tool-card.done {{ border-left-color: var(--bs-success); }}
    .tool-header {{ cursor: pointer; user-select: none; display: flex; align-items: center; gap: 0.4rem; }}
    .tool-summary {{ min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1; font-size: 0.78rem; }}
    .tool-args, .tool-output {{ background: var(--pengy-code-bg); border-radius: 4px; padding: 0.5rem 0.6rem; margin-top: 0.4rem; max-height: 250px; overflow-y: auto; white-space: pre-wrap; word-break: break-all; font-size: 0.78rem; color: var(--pengy-code-fg); }}
    .msg-thinking {{ display: flex; align-items: center; gap: 0.5rem; margin-bottom: 0.85rem; color: var(--bs-secondary-color); font-size: 0.85rem; }}
    /* Reasoning card (collapsible like tool cards) + live-stream bubble */
    .reasoning-card {{ background: var(--bs-body-bg); border: 1px solid var(--bs-border-color); border-left: 3px solid var(--bs-info); border-radius: 6px; padding: 0.5rem 0.75rem; max-width: 90%; font-size: 0.82rem; }}
    .reasoning-header {{ cursor: pointer; user-select: none; display: flex; align-items: center; gap: 0.4rem; }}
    .reasoning-preview {{ min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1; font-size: 0.78rem; }}
    .reasoning-output {{ background: var(--pengy-code-bg); border-radius: 4px; padding: 0.5rem 0.6rem; margin-top: 0.4rem; margin-bottom: 0; max-height: 250px; overflow-y: auto; white-space: pre-wrap; word-break: break-word; font-size: 0.78rem; color: var(--pengy-code-fg); }}
    .live-tail {{ white-space: pre-wrap; }}
    /* ── Jump to bottom ──────────────────────────────────────── */
    #jumpBottomBtn {{
      position: absolute;
      right: 1rem;
      top: -3rem;
      z-index: 5;
      border-radius: 999px;
      width: 2.5rem;
      height: 2.5rem;
      padding: 0;
      display: none;
      box-shadow: 0 2px 8px rgba(0,0,0,.25);
    }}
    #jumpBottomBtn.show {{ display: block; }}
    .input-area {{
      position: relative;
      padding: 0.6rem 0.75rem; border-top: 1px solid var(--bs-border-color); background: var(--bs-body-bg);
      padding-bottom: max(0.6rem, env(safe-area-inset-bottom, 0px)); }}
    @media (min-width: 576px) {{ .input-area {{ padding: 0.75rem 1rem; }} }}
    #messageInput {{ resize: none; max-height: 180px; overflow-y: auto; font-size: 16px; }}
    /* The queue strip: messages typed while a turn is running. pre-line so a
       textContent string keeps its line breaks without any innerHTML. */
    #queueStrip {{
      white-space: pre-line; font-size: 0.8rem; line-height: 1.35;
      padding: 4px 8px; margin-bottom: 4px;
      border: 1px solid var(--bs-border-color); border-radius: 6px;
      background: var(--bs-tertiary-bg); }}
    .markdown-body {{ line-height: 1.6; }}
    .markdown-body p {{ margin-bottom: 0.5rem; }}
    .markdown-body p:last-child {{ margin-bottom: 0; }}
    .markdown-body h1,.markdown-body h2,.markdown-body h3 {{ margin-top:0.75rem; margin-bottom:0.4rem; }}
    .markdown-body pre {{ background: var(--pengy-code-bg); color: var(--pengy-code-fg); border-radius: 4px; padding: 0.75rem; overflow-x: auto; }}
    .markdown-body code {{ font-size: 0.84em; }}
    .markdown-body :not(pre)>code {{ background: var(--pengy-code-bg); color: var(--pengy-inline-code-fg); padding: 0.1em 0.3em; border-radius: 3px; }}
    .markdown-body table {{ width:100%; border-collapse:collapse; margin-bottom:0.5rem; }}
    .markdown-body th,.markdown-body td {{ border:1px solid var(--bs-border-color); padding:0.25rem 0.5rem; }}
    .markdown-body ul,.markdown-body ol {{ padding-left:1.5rem; margin-bottom:0.5rem; }}
    .markdown-body blockquote {{ border-left: 3px solid var(--bs-border-color); margin: 0.5rem 0; padding-left: 0.75rem; color: var(--bs-secondary-color); }}
    .usage-line {{ font-size: 0.75rem; color: var(--bs-secondary-color); margin-top: 0.4rem; }}
    .attachment-grid {{ display:flex; flex-wrap:wrap; gap:.4rem; margin-bottom:.45rem; }}
    .attachment-grid:empty {{ display:none; }}
    .attachment-thumb {{ width:96px; height:96px; object-fit:cover; border-radius:6px; }}
    .attachment-unavailable {{ font-size:.78rem; color:var(--bs-secondary-color); }}
    /* Chat search results: a title line plus up to three snippet lines. */
    .search-result {{ display: block; padding: 0.4rem 0.75rem; border-radius: 6px; text-decoration: none; color: var(--bs-body-color); font-size: 0.85rem; }}
    .search-result:hover {{ background: var(--bs-secondary-bg); color: var(--bs-body-color); }}
    .search-result .result-title {{ font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }}
    .search-result .result-hit {{ color: var(--bs-secondary-color); font-size: 0.8rem; overflow-wrap: anywhere; }}
    .search-result .result-hit b {{ color: var(--bs-body-color); }}
    mark.search-hit {{ padding: 0 1px; border-radius: 2px; }}
    .msg-user[id], .msg-assistant[id] {{ scroll-margin-top: 0.75rem; }}
    {extra_style}
  </style>
</head>
<body>
  <div class="offcanvas offcanvas-start" tabindex="-1" id="sidebarOffcanvas" aria-labelledby="sidebarTitle">
    <div class="offcanvas-header">
      <h6 class="offcanvas-title fw-bold mb-0" id="sidebarTitle">Pengy</h6>
      <button type="button" class="btn-close" data-bs-dismiss="offcanvas" aria-label="Close"></button>
    </div>
    <div class="offcanvas-body">
      <div class="p-2">
        <form action="/chat/new" method="post">
          <button type="submit" class="btn btn-outline-primary w-100" data-bs-dismiss="offcanvas">
            <i class="bi bi-plus-lg"></i> New Chat
          </button>
        </form>
      </div>
      <div class="px-2 pb-2">
        <div class="input-group input-group-sm">
          <span class="input-group-text"><i class="bi bi-search"></i></span>
          <input type="search" id="chatSearch" class="form-control" autocomplete="off"
                 placeholder="Search chats (Ctrl+K)" aria-label="Search chats"
                 title="Type to filter by title. Press Enter to search message text too. Words can be in any order; &quot;quote&quot; an exact phrase.">
        </div>
      </div>
      <div id="searchResults" class="px-2 pb-2" hidden>
        <div class="small text-muted px-1 pb-1" id="searchStatus"></div>
        <div id="searchResultList"></div>
      </div>
      <div class="chat-list px-2 pb-2" id="chatList">
        {sidebar_chats}
      </div>
      <div class="mt-auto border-top p-2 d-md-none">
        <a href="/settings" class="btn btn-outline-secondary w-100"
           onclick="dismissSidebar(event)">
          <i class="bi bi-gear me-1"></i> Settings
        </a>
      </div>
    </div>
  </div>
  <div class="app-shell">
    <nav class="navbar bg-body-tertiary border-bottom px-2 py-2 flex-shrink-0">
      <div class="d-flex align-items-center gap-1">
        <button class="btn btn-outline-secondary d-md-none" type="button" data-bs-toggle="offcanvas" data-bs-target="#sidebarOffcanvas" aria-label="Open sidebar">
          <i class="bi bi-list"></i>
        </button>
        <span class="fw-bold text-nowrap" style="cursor:pointer" title="Double-click to rename" id="navTitle">Pengy</span>
        <form action="/chat/new" method="post" class="d-md-none ms-1">
          <button type="submit" class="btn btn-outline-primary" title="New Chat" aria-label="New Chat">
            <i class="bi bi-plus-lg"></i>
          </button>
        </form>
      </div>
      <div class="d-flex align-items-center gap-1">
        {navbar_center}
        <a href="/settings" class="btn btn-outline-secondary" aria-label="Settings">
          <i class="bi bi-gear"></i><span class="d-none d-sm-inline ms-1">Settings</span>
        </a>
      </div>
    </nav>
    <div class="app-body">
      <div class="flex-grow-1 d-flex flex-column overflow-hidden">
        {main}
      </div>
    </div>
  </div>
  <script src="https://cdn.jsdelivr.net/npm/bootstrap@5.3.3/dist/js/bootstrap.bundle.min.js"></script>
  <script>
    function dismissSidebar(event) {{
      const offcanvas = document.getElementById('sidebarOffcanvas');
      if (!offcanvas) return;
      const bsOffcanvas = bootstrap.Offcanvas.getInstance(offcanvas);
      if (bsOffcanvas && offcanvas.classList.contains('show')) {{
        event.preventDefault();
        bsOffcanvas.hide();
        offcanvas.addEventListener('hidden.bs.offcanvas', function() {{
          window.location.href = event.currentTarget.href;
        }}, {{ once: true }});
      }}
    }}

    document.addEventListener('click', function(e) {{
      const link = e.target.closest('.chat-list-item');
      if (!link) return;
      const offcanvas = document.getElementById('sidebarOffcanvas');
      if (!offcanvas) return;
      const bsOffcanvas = bootstrap.Offcanvas.getInstance(offcanvas);
      if (bsOffcanvas && offcanvas.classList.contains('show')) {{ bsOffcanvas.hide(); }}
    }});
  </script>
  <script>
{search_js}
  </script>
  {scripts}
</body>
</html>"##
        )
    }

    fn render_sidebar_chats(chats: &[ChatSummary], active_id: &str) -> String {
        let mut html = String::new();
        for c in chats {
            let active_class = if c.id == active_id { " active" } else { "" };
            html.push_str(&format!(
                r##"<a href="/chat/{id}" class="chat-list-item{active_class}" data-chat-id="{id}">
  <button type="button" class="edit-btn" title="Edit chat (rename, generate title, export)" aria-label="Edit chat" onclick="event.preventDefault(); event.stopPropagation(); openEditChat('{id}')">
    <i class="bi bi-chat-left-text"></i><i class="bi bi-pencil"></i>
  </button>
  <span class="chat-title">{title}</span>
  <form action="/chat/{id}/delete" method="post" style="display:inline" onclick="event.stopPropagation()">
    <button type="submit" class="delete-btn" title="Delete chat" onclick="return confirm('Delete this chat?')">
      <i class="bi bi-x"></i>
    </button>
  </form>
</a>"##,
                id = c.id,
                title = escape_html(&c.title),
            ));
        }
        html
    }

    pub fn chat_page(
        chat: &Chat,
        chats: &[ChatSummary],
        config: &Config,
        turns: &[Turn],
        has_active_worker: bool,
    ) -> String {
        let sidebar = render_sidebar_chats(chats, &chat.id);

        let tc_badge = match config.tool_confirmation.as_str() {
            "all" => {
                r#"<span class="badge text-bg-warning small" id="navConfirmBadge">YOLO</span>"#
            }
            "safe" => r#"<span class="badge text-bg-info small" id="navConfirmBadge">Safe</span>"#,
            _ => {
                r#"<span class="badge text-bg-secondary small" id="navConfirmBadge">Confirm All</span>"#
            }
        };
        let tokens_badge = match &chat.usage {
            Some(u) if u.total_tokens > 0 => format!(
                r#"<span class="text-muted small d-none d-md-inline ms-2" id="navTokens" title="Cumulative token usage for this chat">{} tokens</span>"#,
                u.total_tokens
            ),
            _ => r#"<span class="text-muted small d-none d-md-inline ms-2" id="navTokens" title="Cumulative token usage for this chat" hidden>0 tokens</span>"#.to_string(),
        };
        let navbar_center = format!(
            r#"<span class="text-muted small d-none d-sm-inline" id="navModel">{}</span> {}
{}
<div class="d-none d-md-flex align-items-center gap-1">
  <button class="btn btn-outline-secondary btn-sm" onclick="openTasks()" title="Run a saved prompt template">
    <i class="bi bi-list-task"></i>
  </button>
  <button class="btn btn-outline-secondary btn-sm" onclick="exportChat()" title="Export chat as Markdown">
    <i class="bi bi-download"></i>
  </button>
  <button class="btn btn-outline-secondary btn-sm" onclick="redactLast()" title="Redact last message — delete the last message from context (repeatable)">
    <i class="bi bi-eraser"></i>
  </button>
</div>
<div class="dropdown d-md-none">
  <button class="btn btn-outline-secondary btn-sm dropdown-toggle" type="button" data-bs-toggle="dropdown" aria-expanded="false" title="More actions">
    <i class="bi bi-three-dots-vertical"></i>
  </button>
  <ul class="dropdown-menu dropdown-menu-end">
    <li><a class="dropdown-item" href="javascript:void(0)" onclick="openTasks(); return false;"><i class="bi bi-list-task me-2"></i>Tasks</a></li>
    <li><a class="dropdown-item" href="javascript:void(0)" onclick="exportChat(); return false;"><i class="bi bi-download me-2"></i>Export</a></li>
    <li><a class="dropdown-item" href="javascript:void(0)" onclick="redactLast(); return false;"><i class="bi bi-eraser me-2"></i>Redact Last</a></li>
  </ul>
</div>"#,
            escape_html(&config.model),
            tc_badge,
            tokens_badge
        );

        let mut messages_html = String::new();

        if turns.is_empty() {
            messages_html.push_str(
                r#"<div class="text-center text-muted py-5">
  <div style="font-size:2.5rem">&#x1F427;</div>
  <div class="mt-2">Start a conversation</div>
</div>"#,
            );
        }

        for turn in turns {
            match &turn.turn_type {
                TurnType::User { content, attachments, index } => {
                    let cards: String = attachments.iter().map(|a| if a.kind == "image" && a.id.starts_with("sha256:") { let d = &a.id[7..]; format!(r#"<img class="attachment-thumb" src="/attachments/{}/thumbnail" alt="{}" loading="lazy">"#, d, escape_html(&a.name)) } else { format!("<span class=\"attachment-unavailable\">Attachment unavailable: {}</span>", escape_html(&a.name)) }).collect();
                    messages_html.push_str(&format!(
                        r#"<div class="msg-user" id="msg-{}"><div class="bubble-user"><div class="attachment-grid">{}</div>{}</div></div>"#,
                        index, cards, escape_html(content)
                    ));
                }
                TurnType::Assistant { html, index } => {
                    messages_html.push_str(&format!(
                        r#"<div class="msg-assistant" id="msg-{}"><div class="bubble-assistant"><div class="markdown-body">{}</div></div></div>"#,
                        index, html
                    ));
                }
                TurnType::ToolUse { events } => {
                    messages_html.push_str(r#"<div class="msg-tool">"#);
                    for ev in events {
                        let status_class = if ev.declined {
                            "declined"
                        } else if ev.result.is_some() {
                            "done"
                        } else {
                            ""
                        };
                        let badge = if ev.declined {
                            r#"<span class="badge bg-danger ms-1">declined</span>"#
                        } else if ev.result.is_some() {
                            r#"<span class="badge bg-success ms-1">done</span>"#
                        } else {
                            r#"<span class="badge bg-secondary ms-1">?</span>"#
                        };

                        let args_str = serde_json::to_string_pretty(&ev.args).unwrap_or_default();

                        let result_html = match &ev.result {
                            Some(r) if ev.declined => {
                                r#"<div class="text-danger small mt-1 ps-1">Declined by user</div>"#
                                    .to_string()
                            }
                            Some(r) => {
                                let display = if r.len() > 3000 {
                                    format!("{}...", truncate_on_char_boundary(r, 3000))
                                } else {
                                    r.clone()
                                };
                                format!(
                                    r#"<pre class="tool-output">{}</pre>"#,
                                    escape_html(&display)
                                )
                            }
                            None => String::new(),
                        };

                        messages_html.push_str(&format!(
                            r##"<div class="tool-card mb-1 {status_class}" id="{safe_id}">
  <div class="tool-header" data-bs-toggle="collapse" data-bs-target="#body-{safe_id}">
    <i class="bi bi-gear-fill text-warning" style="font-size:0.8rem"></i>
    <code class="fw-semibold text-warning">{name}</code>
    {summary}
    {badge}
    <i class="bi bi-chevron-down ms-auto" style="font-size:0.7rem"></i>
  </div>
  <div class="collapse" id="body-{safe_id}">
    <pre class="tool-args">{args}</pre>
    {result_html}
  </div>
</div>"##,
                            safe_id = ev.safe_id,
                            name = escape_html(&ev.name),
                            summary = if ev.summary.is_empty() {
                                String::new()
                            } else {
                                format!(
                                    r#"<span class="tool-summary text-muted" title="{}">{}</span>"#,
                                    escape_html(&ev.summary),
                                    escape_html(&ev.summary)
                                )
                            },
                            args = escape_html(&args_str),
                        ));
                    }
                    messages_html.push_str("</div>");
                }
            }
        }

        let chat_id_json = serde_json::to_string(&chat.id).unwrap_or_default();
        let chat_title_json = serde_json::to_string(&chat.title).unwrap_or_default();

        let main_content = format!(
            r##"<div class="messages-area" id="messagesArea">{messages_html}</div>
<div class="input-area">
  <button type="button" id="jumpBottomBtn" class="btn btn-secondary"
          title="Jump to latest" aria-label="Jump to latest">
    <i class="bi bi-arrow-down"></i>
  </button>
  <div id="queueStrip" class="d-none" aria-live="polite"></div>
  <form id="messageForm" class="d-flex gap-2" novalidate>
    <input type="file" id="fileInput" style="display:none" multiple onchange="handleFiles(this.files)">
    <button type="button" id="attachBtn" class="btn btn-outline-secondary align-self-end"
            title="Attach files" onclick="document.getElementById('fileInput').click()">
      <i class="bi bi-paperclip"></i>
    </button>
    <textarea id="messageInput" class="form-control" rows="1" placeholder="Message... (Enter to send, Shift+Enter for newline, / for commands)" autocomplete="off" autofocus></textarea>
    <button type="submit" id="sendBtn" class="btn btn-primary align-self-end">
      <i class="bi bi-send-fill"></i>
    </button>
    <button type="button" id="stopBtn" class="btn btn-danger align-self-end d-none">
      <i class="bi bi-stop-fill"></i>
    </button>
  </form>
  <div id="filePreview" class="mt-1 d-none">
    <small class="text-muted">Attached: <span id="fileNames"></span>
      <a href="#" onclick="clearFiles()" class="text-danger ms-1">clear</a></small>
  </div>
</div>
<div class="modal fade" id="confirmModal" tabindex="-1" data-bs-backdrop="static">
  <div class="modal-dialog modal-lg">
    <div class="modal-content">
      <div class="modal-header">
        <h6 class="modal-title">
          <i class="bi bi-gear-fill text-warning me-2"></i>
          Tool Request: <code id="confirmToolName"></code>
        </h6>
        <button type="button" class="btn-close" onclick="confirmTool(false)" aria-label="Decline and close"></button>
      </div>
      <div class="modal-body">
        <pre id="confirmToolArgs" class="tool-args" style="max-height:300px"></pre>
      </div>
      <div class="modal-footer">
        <button class="btn btn-sm btn-outline-danger" onclick="confirmTool(false)">
          <i class="bi bi-x-circle me-1"></i>Decline
        </button>
        <button class="btn btn-sm btn-outline-warning" onclick="confirmTool(true, true)">
          <i class="bi bi-lightning-fill me-1"></i>Yes to All This Turn
        </button>
        <button class="btn btn-sm btn-success" onclick="confirmTool(true)">
          <i class="bi bi-check-circle me-1"></i>Execute
        </button>
      </div>
    </div>
  </div>
</div>
<div class="modal fade" id="sudoModal" tabindex="-1" data-bs-backdrop="static">
  <div class="modal-dialog modal-sm">
    <div class="modal-content">
      <div class="modal-header">
        <h6 class="modal-title">
          <i class="bi bi-shield-lock text-warning me-2"></i>sudo password<span id="sudoHost"></span>
        </h6>
      </div>
      <div class="modal-body">
        <input type="password" id="sudoPasswordInput" class="form-control" placeholder="Enter password...">
      </div>
      <div class="modal-footer">
        <button class="btn btn-sm btn-outline-secondary" onclick="submitSudo(null)">Cancel</button>
        <button class="btn btn-sm btn-warning" onclick="submitSudo()">Submit</button>
      </div>
    </div>
  </div>
</div>
<!-- Edit Chat Modal: rename, generate a title with the model, export -->
<div class="modal fade" id="renameModal" tabindex="-1">
  <div class="modal-dialog">
    <div class="modal-content">
      <div class="modal-header">
        <h6 class="modal-title">Edit Chat</h6>
        <button type="button" class="btn-close" data-bs-dismiss="modal" aria-label="Close"></button>
      </div>
      <div class="modal-body">
        <label for="renameInput" class="form-label small text-muted">Title</label>
        <div class="input-group">
          <input type="text" id="renameInput" class="form-control" value="" placeholder="Chat title...">
          <button class="btn btn-outline-secondary" type="button" id="generateTitleBtn" onclick="generateTitle()" title="Generate a title with the configured model">
            <i class="bi bi-stars"></i> Generate
          </button>
        </div>
        <div class="small text-danger mt-2" id="editChatError" hidden></div>
      </div>
      <div class="modal-footer">
        <a class="btn btn-sm btn-outline-secondary me-auto" id="editChatExport" href="#" target="_blank">
          <i class="bi bi-download"></i> Export as Markdown
        </a>
        <button class="btn btn-sm btn-outline-secondary" data-bs-dismiss="modal">Cancel</button>
        <button class="btn btn-sm btn-primary" onclick="doRename()">Save</button>
      </div>
    </div>
  </div>
</div>
<div class="modal fade" id="tasksModal" tabindex="-1">
  <div class="modal-dialog">
    <div class="modal-content">
      <div class="modal-header">
        <h6 class="modal-title">Tasks</h6>
        <button type="button" class="btn-close" data-bs-dismiss="modal" aria-label="Close"></button>
      </div>
      <div class="modal-body">
        <div id="tasksListView">
          <p class="text-muted small" id="tasksEmptyHint" hidden>
            No tasks saved yet — create one in the desktop app's Tasks dialog
            (they're shared across all three frontends).
          </p>
          <div id="tasksList" class="list-group"></div>
        </div>
        <div id="tasksFormView" hidden>
          <button type="button" class="btn btn-sm btn-link ps-0 mb-2" onclick="showTasksList()">&larr; Back to Tasks</button>
          <h6 id="tasksFormTitle" class="mb-3"></h6>
          <div id="tasksFormFields"></div>
        </div>
      </div>
      <div class="modal-footer">
        <button class="btn btn-sm btn-outline-secondary" data-bs-dismiss="modal">Cancel</button>
        <button id="tasksRunBtn" class="btn btn-sm btn-primary" onclick="runSelectedTask()" hidden>Run</button>
      </div>
    </div>
  </div>
</div>
<div class="modal fade" id="questionModal" tabindex="-1" data-bs-backdrop="static">
  <div class="modal-dialog modal-lg">
    <div class="modal-content">
      <div class="modal-header">
        <h6 class="modal-title">
          <i class="bi bi-question-circle text-info me-2"></i>
          Question
        </h6>
      </div>
      <div class="modal-body" id="questionModalBody"></div>
      <div class="modal-footer">
        <button class="btn btn-sm btn-outline-danger" onclick="submitQuestion(null)">
          <i class="bi bi-x-circle me-1"></i>Cancel
        </button>
        <button class="btn btn-sm btn-success" onclick="submitQuestion()">
          <i class="bi bi-check-circle me-1"></i>Submit Answers
        </button>
      </div>
    </div>
  </div>
</div>"##
        );

        // Marks and scrolls to search hits (#hits=…), shared with the other editions.
        let search_hits_js = include_str!("../templates/search-hits.js");
        let scripts = format!(
            r##"<script>
const CHAT_ID = {chat_id_json};
const CHAT_TITLE = {chat_title_json};
const HAS_ACTIVE_WORKER = {has_active_worker};
let isProcessing = false;
// Messages typed while a turn was running, oldest first. Mirrors the desktop
// windows' MessageQueue: shown in #queueStrip, drained one per finished turn,
// parked (not spent) when the user presses Stop.
let queuedMessages = [];   // {{content, files}}
let queueHeld = false;
let eventSource = null;
let sseCursor = sessionStorage.getItem('pengy_sse_cursor_' + CHAT_ID) || '';
let pendingToolCallId = null;
let pendingQuestionId = null;
let pendingQuestions = [];
let thinkingEl = null;
let liveStream = null;
let confirmModal, sudoModal, renameModal, questionModal, tasksModal;
let tasksCache = [];
let selectedTask = null;
let pendingFiles = [];
let wakeLock = null;

document.addEventListener('DOMContentLoaded', () => {{
  if (!revealSearchHits()) scrollToBottom();
  window.addEventListener('hashchange', revealSearchHits);
  confirmModal = new bootstrap.Modal(document.getElementById('confirmModal'));
  sudoModal    = new bootstrap.Modal(document.getElementById('sudoModal'));
  renameModal  = new bootstrap.Modal(document.getElementById('renameModal'));
  questionModal = new bootstrap.Modal(document.getElementById('questionModal'));
  tasksModal   = new bootstrap.Modal(document.getElementById('tasksModal'));
  document.title = CHAT_TITLE + ' — Pengy';
  document.getElementById('navTitle').textContent = 'Pengy';
  document.getElementById('sudoPasswordInput').addEventListener('keydown', e => {{
    if (e.key === 'Enter') submitSudo();
  }});
  document.getElementById('renameInput').addEventListener('keydown', e => {{
    if (e.key === 'Enter') doRename();
  }});
  document.getElementById('stopBtn').addEventListener('click', stopGeneration);
  document.getElementById('jumpBottomBtn').addEventListener('click', scrollToBottom);
  document.getElementById('messagesArea').addEventListener('scroll', updateJumpBtn, {{ passive: true }});
  document.getElementById('navTitle').addEventListener('dblclick', showRename);

  // ── Mobile resilience: visibility & bfcache ───────────────────
  document.addEventListener('visibilitychange', () => {{
    if (document.visibilityState === 'visible' && isProcessing) {{
      acquireWakeLock();
      // CONNECTING is EventSource's normal automatic reconnect state.
      if (!eventSource || eventSource.readyState === EventSource.CLOSED) {{
        openSSE();
      }}
    }}
  }});
  window.addEventListener('pageshow', (event) => {{
    if (event.persisted && isProcessing) {{
      acquireWakeLock();
      // CONNECTING is EventSource's normal automatic reconnect state.
      if (!eventSource || eventSource.readyState === EventSource.CLOSED) {{
        openSSE();
      }}
    }}
  }});
  const draft = sessionStorage.getItem('pengy_draft_' + CHAT_ID);
  if (draft) {{
    document.getElementById('messageInput').value = draft;
    sessionStorage.removeItem('pengy_draft_' + CHAT_ID);
  }}

  // Auto-resume SSE if page loaded with active worker
  if (HAS_ACTIVE_WORKER) {{
    setProcessing(true);
    showThinking();
    openSSE();
  }}
}});

{search_hits_js}
function scrollToBottom() {{
  const area = document.getElementById('messagesArea');
  area.scrollTop = area.scrollHeight;
  updateJumpBtn();
}}

// ── Sticky scroll: only follow new content if user was at bottom ─
const NEAR_BOTTOM_PX = 60;

function isNearBottom() {{
  const area = document.getElementById('messagesArea');
  return area.scrollHeight - area.scrollTop - area.clientHeight <= NEAR_BOTTOM_PX;
}}

function updateJumpBtn() {{
  const btn = document.getElementById('jumpBottomBtn');
  if (btn) btn.classList.toggle('show', !isNearBottom());
}}

function appendToArea(el) {{
  const pinned = isNearBottom();
  document.getElementById('messagesArea').appendChild(el);
  if (pinned) scrollToBottom(); else updateJumpBtn();
}}

function escHtml(text) {{
  const d = document.createElement('div');
  d.textContent = text;
  return d.innerHTML;
}}

// escHtml is safe for element content but leaves quotes intact, which would
// let model-supplied text break out of an attribute. Use this inside "...".
function escAttr(text) {{
  return escHtml(text).replace(/"/g, '&quot;');
}}

function safeId(toolCallId) {{
  return 'tc_' + toolCallId.replace(/[^a-zA-Z0-9]/g, '');
}}

const SUMMARY_SECRET_KEYS = new Set(['password','passwd','api_key','apikey','token','access_token','refresh_token','authorization','secret','private_key']);
function toolSummary(name, args) {{
  if (!args || typeof args !== 'object' || Array.isArray(args)) return '';
  const val = key => SUMMARY_SECRET_KEYS.has(key.toLowerCase()) ? '[redacted]' : (typeof args[key] === 'string' ? args[key].replace(/\n/g, ' ').trim() : args[key] == null ? '' : String(args[key]));
  let s = '';
  if (['read_file','write_file','replace_in_file','directory_tree'].includes(name)) s = val('path');
  else if (name === 'read_multiple_files') s = Array.isArray(args.paths) ? `${{args.paths.length}} files` : '';
  else if (name === 'web_search') s = val('query'); else if (name === 'fetch_url') s = val('url');
  else if (name === 'download_file') s = val('filename') || val('url'); else if (name === 'run_bash') s = (val('host') ? `${{val('host')}}: ` : '') + val('command'); else if (name === 'run_powershell') s = val('command'); else if (name === 'run_python') s = val('code');
  else if (['search_content','glob'].includes(name)) s = val('pattern') + (val('path') ? ` in ${{val('path')}}` : '');
  else if (name === 'apply_changes') s = Array.isArray(args.changes) ? `${{args.changes.length}} files` : '';
  else if (name === 'ask_user_question') s = Array.isArray(args.questions) ? `${{args.questions.length}} questions` : '';
  return s.length <= 100 ? s : s.slice(0, 97).trimEnd() + '…';
}}

// ── Screen wake lock ─────────────────────────────────────────
// A turn can run for minutes with no user input, and a phone that sleeps
// mid-turn suspends the SSE connection.  These are called from
// setProcessing() on every send, so they must never throw: an undefined
// acquireWakeLock() used to abort doSend() right after the Stop button was
// shown, leaving the UI processing forever with the message never posted.

async function acquireWakeLock() {{
  // Undefined on non-secure origins (http://<lan-ip>) and unsupported browsers.
  if (wakeLock || !navigator.wakeLock) return;
  try {{
    wakeLock = await navigator.wakeLock.request('screen');
    // The browser drops the lock on its own when the page is hidden; clear
    // our handle so the visibilitychange path can re-acquire it.
    wakeLock.addEventListener('release', () => {{ wakeLock = null; }});
  }} catch (err) {{
    // NotAllowedError when the page is already hidden — not worth surfacing.
    wakeLock = null;
  }}
}}

function releaseWakeLock() {{
  if (!wakeLock) return;
  const lock = wakeLock;
  wakeLock = null;
  try {{
    Promise.resolve(lock.release()).catch(() => {{}});
  }} catch (err) {{ /* already released */ }}
}}

function setProcessing(val) {{
  isProcessing = val;
  // The composer stays live while a turn runs: Enter now queues instead of
  // dropping the message.
  const input = document.getElementById('messageInput');
  input.disabled = false;
  input.placeholder = val
    ? 'Pengy is working — Enter queues your next message'
    : 'Message... (Enter to send, Shift+Enter for newline, / for commands)';
  document.getElementById('sendBtn').disabled = false;
  document.getElementById('stopBtn').classList.toggle('d-none', !val);
  if (val) {{
    acquireWakeLock();
  }} else {{
    releaseWakeLock();
  }}
  if (!val) document.getElementById('messageInput').focus();
  renderQueue();
}}

// ── Queue of messages typed while a turn runs ────────────────

function renderQueue() {{
  const strip = document.getElementById('queueStrip');
  if (!strip) return;
  if (queuedMessages.length === 0) {{
    strip.textContent = '';
    strip.classList.add('d-none');
    return;
  }}
  const hint = queueHeld
    ? 'held after Stop — Enter to send'
    : isProcessing
      ? 'sends when this turn ends — ↑ edit newest · ↓ edit oldest'
      : 'Enter to send — ↑ edit newest · ↓ edit oldest';
  const lines = [`⏳ Queued ${{queuedMessages.length}} · ${{hint}}`];
  queuedMessages.forEach((m, i) => {{
    const first = (m.content || '').split('\n')[0].slice(0, 70);
    const n = m.files.length;
    const label = first || `[${{n}} file${{n === 1 ? '' : 's'}}]`;
    lines.push(`${{i + 1}}. ${{label}}`);
  }});
  // textContent, never innerHTML: the text comes from the user's own message.
  strip.textContent = lines.join('\n');
  strip.classList.remove('d-none');
}}

function enqueueMessage(content, files) {{
  if (!content && (!files || files.length === 0)) return;
  queuedMessages.push({{content, files: files || []}});
  queueHeld = false;   // typing while it runs means "send when you are done"
  renderQueue();
}}

function releaseQueued() {{
  // Not gated on queueHeld: this is the explicit user action (Enter, or a turn
  // that ended on its own), and it is how a queue parked by Stop gets going again.
  if (isProcessing || queuedMessages.length === 0) return;
  queueHeld = false;
  const next = queuedMessages.shift();
  renderQueue();
  pendingFiles = next.files;
  if (pendingFiles.length > 0) showFilePreview();
  document.getElementById('messageInput').value = next.content;
  doSend();
}}

function recallQueued(direction) {{
  if (queuedMessages.length === 0) return;
  const input = document.getElementById('messageInput');
  if (input.value.trim() !== '') return;   // a draft keeps the cursor keys
  const item = direction < 0 ? queuedMessages.pop() : queuedMessages.shift();
  input.value = item.content;
  pendingFiles = item.files;
  if (pendingFiles.length > 0) showFilePreview();
  renderQueue();
  input.focus();
  input.dispatchEvent(new Event('input'));   // re-run the autosize listener
}}

function handleFiles(files) {{
  for (const f of files) {{
    const reader = new FileReader();
    reader.onload = (e) => {{
      const base64 = e.target.result.split(',')[1];
      const mimeMatch = e.target.result.match(/^data:([^;]+);/);
      const mime = mimeMatch ? mimeMatch[1] : f.type || '';
      pendingFiles.push({{name: f.name, data: base64, mime: mime}});
      showFilePreview();
    }};
    reader.readAsDataURL(f);
  }}
  document.getElementById('fileInput').value = '';
}}

function showFilePreview() {{
  const names = pendingFiles.map(f => f.name).join(', ');
  document.getElementById('fileNames').textContent = names;
  document.getElementById('filePreview').classList.remove('d-none');
  document.getElementById('attachBtn').classList.add('active');
}}

function clearFiles() {{
  pendingFiles = [];
  document.getElementById('filePreview').classList.add('d-none');
  document.getElementById('attachBtn').classList.remove('active');
}}

function stopGeneration() {{
  if (confirmModal._isShown) {{
    confirmModal.hide();
    if (pendingToolCallId) {{
      fetch(`/chat/${{CHAT_ID}}/confirm`, {{
        method: 'POST',
        headers: {{'Content-Type': 'application/json'}},
        body: JSON.stringify({{confirmed: false, tool_call_id: pendingToolCallId, yolo_turn: false}}),
      }});
      pendingToolCallId = null;
    }}
  }}
  // The worker blocks on the answer channel — unblock it before stopping.
  if (questionModal._isShown) {{
    submitQuestion(null);
  }}
  if (sudoModal._isShown) {{
    sudoModal.hide();
    fetch(`/chat/${{CHAT_ID}}/sudo`, {{
      method: 'POST',
      headers: {{'Content-Type': 'application/json'}},
      body: JSON.stringify({{password: null}}),
    }});
  }}
  fetch(`/chat/${{CHAT_ID}}/stop`, {{ method: 'POST' }})
    .catch(err => console.error('Stop error:', err));
  if (eventSource) {{ eventSource.close(); eventSource = null; }}
  hideThinking();
  setProcessing(false);
  // Stop means stop: park the queue rather than spending it. Enter in an empty
  // composer releases it.
  if (queuedMessages.length > 0) {{
    queueHeld = true;
    renderQueue();
  }}
}}

function showThinking() {{
  hideThinking();
  thinkingEl = document.createElement('div');
  thinkingEl.className = 'msg-thinking';
  thinkingEl.innerHTML = '<div class="spinner-border spinner-border-sm" role="status"></div><span>Thinking...</span>';
  appendToArea(thinkingEl);
}}

function hideThinking() {{
  if (thinkingEl) {{ thinkingEl.remove(); thinkingEl = null; }}
}}

function showContextCompacted(data) {{
  // A harness notice, not model output: a persistent highlighted card, matching
  // the Python edition's alert-info (and the desktop's "notice" role). It used
  // to replace the spinner with a plain grey status line. The spinner stays, as
  // in the Python edition.
  hideThinking();
  showThinking();
  const el = document.createElement('div');
  el.className = 'alert alert-info py-2';
  el.textContent = data.message || `Context limit — retrying with ${{Number(data.chars_removed).toLocaleString()}} fewer tool-output characters; attempt ${{data.attempt}} of ${{data.max_attempts}}`;
  appendToArea(el);
}}

// A harness notice (history not being saved, a prompt nobody is answering,
// context recovery with the full history retained): a persistent highlighted
// card, never an assistant answer.  Same alert-info surface as
// showContextCompacted above, matching the Python and C++ editions.
function appendRecoveryNotice(message) {{
  const el = document.createElement('div');
  el.className = 'alert alert-info py-2';
  el.textContent = message;
  appendToArea(el);
}}

function showRetrying(data) {{
  hideThinking();
  thinkingEl = document.createElement('div');
  thinkingEl.className = 'msg-thinking';
  const delay = (data.delay_secs != null ? data.delay_secs : 0);
  // Why the request is being re-sent: provider timeout, 5xx, a route that
  // dropped mid-task; anything else on this event is 429/529 overload.
  const labels = {{timeout: 'Timeout', server: 'Server error', unreachable: 'Unreachable', empty: 'Empty response'}};
  const label = labels[data.reason] || 'Overloaded';
  thinkingEl.innerHTML = '<div class="spinner-border spinner-border-sm" role="status"></div>' +
    `<span>${{label}} — retrying in ${{delay.toFixed(1)}}s (${{data.attempt}}/${{data.max_attempts}})</span>`;
  appendToArea(thinkingEl);
}}

function exportChat() {{
  window.open(`/chat/${{CHAT_ID}}/export`, '_blank');
}}

// ── Edit Chat (rename / generate title / export) ─────────────
// Opened from any sidebar row's chat bubble, or by double-clicking the
// navbar title for the current chat. Generate only fills the field;
// nothing is written until Save.

let editChatId = CHAT_ID;
let editChatOriginal = '';
let generatedTitle = '';
let titleRequest = 0;

function showRename() {{
  openEditChat(CHAT_ID);
}}

function openEditChat(chatId) {{
  editChatId = chatId;
  titleRequest++;  // a reply for a previously opened chat must not land here
  const row = document.querySelector(`[data-chat-id="${{chatId}}"] .chat-title`);
  const current = chatId === CHAT_ID
    ? document.title.replace(' — Pengy', '')
    : (row ? row.textContent.trim() : '');
  editChatOriginal = current;
  generatedTitle = '';
  document.getElementById('renameInput').value = current;
  document.getElementById('editChatExport').href = `/chat/${{chatId}}/export`;
  setEditChatError('');
  resetGenerateBtn();
  renameModal.show();
  setTimeout(() => document.getElementById('renameInput').select(), 300);
}}

function setEditChatError(text) {{
  const el = document.getElementById('editChatError');
  el.textContent = text;
  el.hidden = !text;
}}

function resetGenerateBtn() {{
  const btn = document.getElementById('generateTitleBtn');
  btn.disabled = false;
  btn.innerHTML = '<i class="bi bi-stars"></i> Generate';
}}

function generateTitle() {{
  const btn = document.getElementById('generateTitleBtn');
  const request = ++titleRequest;
  btn.disabled = true;
  btn.innerHTML = '<span class="spinner-border spinner-border-sm" role="status"></span> Generating…';
  setEditChatError('');
  fetch(`/chat/${{editChatId}}/title/generate`, {{method: 'POST'}})
    .then(r => r.json().then(data => ({{ok: r.ok, data}})))
    .then(({{ok, data}}) => {{
      if (request !== titleRequest) return;
      if (!ok || !data.title) {{
        setEditChatError("Couldn't generate a title: " + (data.error || 'unknown error'));
        return;
      }}
      const input = document.getElementById('renameInput');
      generatedTitle = data.title;
      input.value = data.title;
      input.focus();
    }})
    .catch(err => {{
      if (request === titleRequest) setEditChatError("Couldn't generate a title: " + err);
    }})
    .finally(() => {{ if (request === titleRequest) resetGenerateBtn(); }});
}}

function doRename() {{
  const newTitle = document.getElementById('renameInput').value.trim();
  if (!newTitle) return;
  const chatId = editChatId;
  titleRequest++;
  renameModal.hide();
  // Saving an untouched title is a no-op, so it can't mark an automatic title
  // as hand-picked (which would hide it from Bulk Rename).
  if (newTitle === editChatOriginal && !generatedTitle) return;
  const source = newTitle === generatedTitle ? 'model' : 'user';
  fetch(`/chat/${{chatId}}/rename`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{title: newTitle, source}}),
  }})
  .then(r => r.json())
  .then(data => {{
    if (data.title) {{
      const el = document.querySelector(`[data-chat-id="${{chatId}}"] .chat-title`);
      if (el) el.textContent = data.title;
      if (chatId === CHAT_ID) document.title = data.title + ' — Pengy';
    }}
  }});
}}

// ── Redact last ──────────────────────────────────────────────
// Context-pruning "undo": deletes the last raw message from the chat.
// Repeatable straight up to an empty chat — each click just reloads the
// page against the freshly-trimmed history, same as a normal chat load.

function redactLast() {{
  if (isProcessing) {{
    alert('Cannot redact while a response is in progress.');
    return;
  }}
  fetch(`/chat/${{CHAT_ID}}/redact`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{count: 1}}),
  }})
  .then(r => r.json().then(data => ({{ok: r.ok, data}})))
  .then(({{ok, data}}) => {{
    if (!ok) {{
      alert(data.error || 'Redact failed.');
      return;
    }}
    location.reload();
  }})
  .catch(err => console.error('Redact error:', err));
}}

// ── Tasks ─────────────────────────────────────────────────────
// Prompt templates shared with the GUI's Tasks dialog (tasks.json). Selecting
// one fills in its %placeholders%, renders it server-side, then routes the
// result through the normal send path — same shape as messageInput -> doSend().

function openTasks() {{
  fetch('/tasks')
    .then(r => r.json())
    .then(data => {{
      tasksCache = data.tasks || [];
      renderTasksList();
      showTasksList();
      tasksModal.show();
    }})
    .catch(err => console.error('Failed to load tasks:', err));
}}

function renderTasksList() {{
  const list = document.getElementById('tasksList');
  const empty = document.getElementById('tasksEmptyHint');
  list.innerHTML = '';
  empty.hidden = tasksCache.length > 0;

  for (const task of tasksCache) {{
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'list-group-item list-group-item-action';
    const title = document.createElement('div');
    title.className = 'fw-semibold';
    title.textContent = task.title;
    const preview = document.createElement('div');
    preview.className = 'text-muted small text-truncate';
    preview.textContent = task.template;
    btn.appendChild(title);
    btn.appendChild(preview);
    btn.addEventListener('click', () => selectTask(task.id));
    list.appendChild(btn);
  }}
}}

function showTasksList() {{
  document.getElementById('tasksListView').hidden = false;
  document.getElementById('tasksFormView').hidden = true;
  document.getElementById('tasksRunBtn').hidden = true;
  selectedTask = null;
}}

function selectTask(id) {{
  selectedTask = tasksCache.find(t => t.id === id);
  if (!selectedTask) return;

  document.getElementById('tasksFormTitle').textContent = selectedTask.title;
  const fields = document.getElementById('tasksFormFields');
  fields.innerHTML = '';
  for (const name of selectedTask.placeholders) {{
    const wrap = document.createElement('div');
    wrap.className = 'mb-2';
    const label = document.createElement('label');
    label.className = 'form-label small mb-1';
    label.textContent = name;
    const input = document.createElement('input');
    input.type = 'text';
    input.className = 'form-control form-control-sm task-field-input';
    input.dataset.name = name;
    wrap.appendChild(label);
    wrap.appendChild(input);
    fields.appendChild(wrap);
  }}

  document.getElementById('tasksListView').hidden = true;
  document.getElementById('tasksFormView').hidden = false;
  document.getElementById('tasksRunBtn').hidden = false;
  if (selectedTask.placeholders.length > 0) {{
    fields.querySelector('.task-field-input').focus();
  }}
}}

function runSelectedTask() {{
  if (!selectedTask) return;
  const values = {{}};
  document.querySelectorAll('#tasksFormFields .task-field-input').forEach(input => {{
    values[input.dataset.name] = input.value;
  }});

  fetch('/tasks/render', {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{id: selectedTask.id, values}}),
  }})
  .then(r => r.json().then(data => ({{ok: r.ok, data}})))
  .then(({{ok, data}}) => {{
    if (!ok) {{
      alert(data.error || 'Failed to run task.');
      return;
    }}
    if (!data.prompt) {{
      alert('This task produced an empty prompt.');
      return;
    }}
    tasksModal.hide();
    document.getElementById('messageInput').value = data.prompt;
    doSend();
  }})
  .catch(err => console.error('Task render error:', err));
}}

// ── Cumulative token usage ───────────────────────────────────

function updateCumulativeTokens(cumulativeUsage) {{
  const el = document.getElementById('navTokens');
  const total = cumulativeUsage && cumulativeUsage.total_tokens;
  if (!total) return;
  el.textContent = `${{total.toLocaleString()}} tokens`;
  el.hidden = false;
}}

function doSend() {{
  const input = document.getElementById('messageInput');
  const content = input.value.trim();

  if (isProcessing) {{
    // A turn is running: hold the message instead of dropping it. Enter on an
    // empty composer releases the oldest queued message.
    if (!content && pendingFiles.length === 0) {{
      releaseQueued();
      return;
    }}
    enqueueMessage(content, pendingFiles.slice());
    pendingFiles = [];
    clearFiles();
    input.value = '';
    input.style.height = 'auto';
    return;
  }}

  if (!content && pendingFiles.length === 0) {{
    // Idle: Enter on an empty composer releases what is waiting (how a queue
    // parked by Stop gets going again).
    releaseQueued();
    return;
  }}

  if (content.startsWith('/') && pendingFiles.length === 0) {{
    handleSlashCommand(content);
    input.value = '';
    input.style.height = 'auto';
    return;
  }}

  input.value = '';
  input.style.height = 'auto';
  sseCursor = '';
  sessionStorage.removeItem('pengy_sse_cursor_' + CHAT_ID);

  const placeholder = document.querySelector('#messagesArea .text-center.text-muted');
  if (placeholder) placeholder.remove();

  const displayContent = content + (pendingFiles.length > 0 ? ' [attached: ' + pendingFiles.map(f => f.name).join(', ') + ']' : '');
  appendUserMessage(displayContent);
  setProcessing(true);
  showThinking();

  const body = {{content}};
  if (pendingFiles.length > 0) {{
    body.files = pendingFiles;
    pendingFiles = [];
    clearFiles();
  }}

  fetch(`/chat/${{CHAT_ID}}/send`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify(body),
  }})
  .then(r => r.json())
  .then(data => {{
    if (data.title) {{
      const el = document.querySelector(`[data-chat-id="${{CHAT_ID}}"] .chat-title`);
      if (el) el.textContent = data.title;
      document.title = data.title + ' — Pengy';
    }}
    openSSE();
  }})
  .catch(err => {{
    console.error('Send error:', err);
    hideThinking();
    appendError('Failed to send: ' + err);
    setProcessing(false);
  }});
}}

function handleSlashCommand(text) {{
  fetch(`/chat/${{CHAT_ID}}/command`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{command: text}}),
  }})
  .then(r => r.json())
  .then(data => {{
    switch (data.type) {{
      case 'config':
        appendSystemMessage(data.message);
        if (data.config) {{
          if (data.config.model) {{
            document.getElementById('navModel').textContent = data.config.model;
          }}
          const badge = document.getElementById('navConfirmBadge');
          const tc = data.config.tool_confirmation;
          if (tc === 'all') {{ badge.className = 'badge text-bg-warning small'; badge.textContent = 'YOLO'; }}
          else if (tc === 'safe') {{ badge.className = 'badge text-bg-info small'; badge.textContent = 'Safe'; }}
          else {{ badge.className = 'badge text-bg-secondary small'; badge.textContent = 'Confirm All'; }}
        }}
        break;
      case 'redirect':
        window.location.href = data.url;
        break;
      case 'rename':
        if (data.title) {{
          const el = document.querySelector(`[data-chat-id="${{CHAT_ID}}"] .chat-title`);
          if (el) el.textContent = data.title;
          document.title = data.title + ' — Pengy';
        }}
        appendSystemMessage('Chat renamed to: ' + data.title);
        break;
      case 'message':
        appendSystemMessage(data.message);
        break;
    }}
  }});
}}

function appendSystemMessage(msg) {{
  const el = document.createElement('div');
  el.className = 'mb-2';
  el.innerHTML = `<div class="alert alert-info py-1 px-2 mb-0 small"><i class="bi bi-info-circle me-1"></i>${{escHtml(msg)}}</div>`;
  appendToArea(el);
}}

document.getElementById('messageForm').addEventListener('submit', e => {{
  e.preventDefault();
  doSend();
}});

document.getElementById('messageInput').addEventListener('keydown', e => {{
  if (e.key === 'Enter' && !e.shiftKey) {{
    e.preventDefault();
    doSend();
    return;
  }}
  // Up/Down on an empty composer step through the queue for editing; with a draft
  // in the box they must stay ordinary cursor keys.
  if ((e.key === 'ArrowUp' || e.key === 'ArrowDown') && e.target.value === '') {{
    e.preventDefault();
    recallQueued(e.key === 'ArrowUp' ? -1 : 1);
  }}
}});

document.getElementById('messageInput').addEventListener('input', function() {{
  this.style.height = 'auto';
  this.style.height = Math.min(this.scrollHeight, 180) + 'px';
}});

// Mobile Firefox (and some other browsers) can leave the input hidden behind
// the on-screen keyboard when it first gains focus. Force it into view.
document.getElementById('messageInput').addEventListener('focus', () => {{
  setTimeout(() => {{
    const input = document.getElementById('messageInput');
    if (window.visualViewport) {{
      const bottom = input.getBoundingClientRect().bottom;
      const viewportBottom = window.visualViewport.height + window.visualViewport.offsetTop;
      if (bottom > viewportBottom) {{
        window.scrollBy({{ top: bottom - viewportBottom + 16, behavior: 'auto' }});
      }}
    }} else {{
      input.scrollIntoView({{ block: 'nearest', behavior: 'auto' }});
    }}
  }}, 50);
}});

// The live event stream is gone while a turn is still in flight.  Persisted
// chat history is authoritative, so reload: the server re-renders everything
// the turn committed and re-arms the stream if the worker is still running.
// The cursor in sessionStorage is deliberately kept — that is what lets the
// reloaded page resume the stream instead of replaying it from the start.
function reloadToSync() {{
  const draft = document.getElementById('messageInput').value;
  if (draft) sessionStorage.setItem('pengy_draft_' + CHAT_ID, draft);
  window.location.reload();
}}

function openSSE() {{
  // Preserve CONNECTING: it retains browser-managed Last-Event-ID.
  if (eventSource && eventSource.readyState !== EventSource.CLOSED) return;
  if (eventSource) {{ eventSource.close(); eventSource = null; }}
  const url = `/chat/${{CHAT_ID}}/stream` + (sseCursor ? `?after=${{encodeURIComponent(sseCursor)}}` : '');
  eventSource = new EventSource(url);
  eventSource.onmessage = e => {{
    if (e.lastEventId) {{
      sseCursor = e.lastEventId;
      sessionStorage.setItem('pengy_sse_cursor_' + CHAT_ID, sseCursor);
    }}
    handleEvent(JSON.parse(e.data));
  }};
  eventSource.onerror = () => {{
    // Don't close immediately — EventSource auto-reconnects. Only act
    // if CLOSED (non-retryable HTTP status), then reload to sync.
    if (eventSource && eventSource.readyState === EventSource.CLOSED) {{
      eventSource.close();
      eventSource = null;
      if (isProcessing) {{
        reloadToSync();
      }} else {{
        hideThinking();
        setProcessing(false);
      }}
    }}
    // If CONNECTING, let the browser auto-reconnect.
  }};
}}

function handleEvent(data) {{
  switch (data.type) {{
    case 'reasoning_delta': {{
      hideThinking();
      const live = ensureLiveStream();
      live.reasoning.hidden = false;
      live.reasoningBody.textContent += data.text || '';
      updateLiveScroll();
      break;
    }}
    case 'delta': {{
      // State-based: the committed-block HTML (when it changed) and the whole
      // in-progress tail. A reconnect landing on any delta rebuilds the bubble.
      hideThinking();
      const live = ensureLiveStream();
      if (data.html !== undefined) live.committed.innerHTML = data.html;
      live.tail.textContent = data.tail || '';
      if (data.html || (data.tail || '').trim()) live.reasoning.hidden = true;
      updateLiveScroll();
      break;
    }}
    case 'stream_reset': {{
      clearLiveStream();
      hideThinking();
      showThinking();
      appendRecoveryNotice(data.message || 'Connection dropped mid-reply — retrying once.');
      break;
    }}
    case 'tool_request':
      hideThinking();
      clearLiveStream();
      // Intermediate rounds carry the running turn usage: advance the badge
      // now instead of waiting for final_response.
      if (data.cumulative_usage) updateCumulativeTokens(data.cumulative_usage);
      appendToolRequest(data);
      if (!data.auto_approved) {{
        pendingToolCallId = data.tool_call_id;
        document.getElementById('confirmToolName').textContent = data.name;
        document.getElementById('confirmToolArgs').textContent = JSON.stringify(data.args, null, 2);
        confirmModal.show();
      }} else {{
        showThinking();
      }}
      break;
    case 'tool_result':
      hideThinking();
      updateToolResult(data);
      showThinking();
      break;
    case 'retrying':
      showRetrying(data);
      break;
    case 'request_started':
      // The announced backoff is over and the request is in flight again
      // (a retry, or a context-recovery summary call): swap the stale
      // "retrying in Xs" card back to the live spinner.
      hideThinking();
      showThinking();
      break;
    case 'context_compacted':
      showContextCompacted(data);
      break;
    case 'notice':
      // A harness notice (history not being saved, a prompt nobody is
      // answering): shown, never an answer, and the run keeps going.
      appendRecoveryNotice(data.message || '');
      break;
    case 'final_response':
      hideThinking();
      clearLiveStream();
      appendAssistantMessage(data.html, data.usage);
      updateCumulativeTokens(data.cumulative_usage);
      eventSource.close(); eventSource = null;
      sessionStorage.removeItem('pengy_sse_cursor_' + CHAT_ID);
      setProcessing(false);
      // The turn ended on its own: send what was queued while it ran. (Stop parks
      // the queue instead, and a failed turn holds it for the user to decide.)
      releaseQueued();
      break;
    case 'question_request':
      hideThinking();
      if (data.cumulative_usage) updateCumulativeTokens(data.cumulative_usage);
      appendToolRequest(Object.assign({{}}, data, {{auto_approved: false}}));
      showQuestionModal(data);
      break;
    case 'question_result':
      hideThinking();
      updateToolResult(data);
      showThinking();
      break;
    case 'assistant_message':
      // Mid-turn narration that arrives before the tool calls it precedes.
      // The live bubble was this same text streaming; replace it.
      hideThinking();
      clearLiveStream();
      appendAssistantMessage(data.html, null);
      showThinking();
      break;
    case 'sudo_request':
      hideThinking();
      document.getElementById('sudoPasswordInput').value = '';
      // textContent, never innerHTML: the host string comes from the model.
      document.getElementById('sudoHost').textContent = data.host ? ` for ${{data.host}}` : '';
      sudoModal.show();
      setTimeout(() => document.getElementById('sudoPasswordInput').focus(), 300);
      break;
    case 'error':
      hideThinking();
      clearLiveStream();
      if (data.message === 'No active task') {{
        if (eventSource) {{ eventSource.close(); eventSource = null; }}
        if (isProcessing) {{
          reloadToSync();
        }} else {{
          setProcessing(false);
        }}
        return;
      }}
      appendError(data.message || 'Unknown error');
      if (eventSource) {{ eventSource.close(); eventSource = null; }}
      setProcessing(false);
      break;
  }}
}}

function appendUserMessage(content) {{
  const el = document.createElement('div');
  el.className = 'msg-user';
  el.innerHTML = `<div class="bubble-user">${{escHtml(content)}}</div>`;
  document.getElementById('messagesArea').appendChild(el);
  scrollToBottom();
}}

function appendToolRequest(data) {{
  const sid = safeId(data.tool_call_id);
  // A replayed event (reconnect) must not duplicate a card already on screen.
  if (document.getElementById(sid)) return;
  data.summary = data.summary || toolSummary(data.name, data.args);
  const el = document.createElement('div');
  el.className = 'msg-tool';
  el.innerHTML = `
    <div class="tool-card mb-1" id="${{sid}}">
      <div class="tool-header" data-bs-toggle="collapse" data-bs-target="#body-${{sid}}">
        <i class="bi bi-gear-fill text-warning" style="font-size:.8rem"></i>
        <code class="fw-semibold text-warning">${{escHtml(data.name)}}</code>
        ${{data.summary ? `<span class="tool-summary text-muted" title="${{escAttr(data.summary)}}">${{escHtml(data.summary)}}</span>` : ''}}
        <span class="badge bg-secondary ms-1" id="badge-${{sid}}">
          ${{data.auto_approved ? 'running...' : 'pending'}}
        </span>
        <i class="bi bi-chevron-down ms-auto" style="font-size:.7rem"></i>
      </div>
      <div class="collapse" id="body-${{sid}}">
        <pre class="tool-args">${{escHtml(JSON.stringify(data.args, null, 2))}}</pre>
        <div id="result-${{sid}}">
          <span class="text-muted small">${{data.auto_approved ? 'Running...' : 'Awaiting confirmation...'}}</span>
        </div>
      </div>
    </div>`;
  appendToArea(el);
}}

function updateToolResult(data) {{
  const sid = safeId(data.tool_call_id);
  const card = document.getElementById(sid);
  if (card) {{
    card.classList.remove('declined', 'done');
    card.classList.add(data.declined ? 'declined' : 'done');
    const badge = document.getElementById(`badge-${{sid}}`);
    if (badge) {{
      badge.className = `badge ms-1 ${{data.declined ? 'bg-danger' : 'bg-success'}}`;
      badge.textContent = data.declined ? 'declined' : 'done';
    }}
  }}
  const pinned = isNearBottom();
  const resultArea = document.getElementById(`result-${{sid}}`);
  if (resultArea) {{
    if (data.declined) {{
      resultArea.innerHTML = '<div class="text-danger small mt-1 ps-1">Declined by user</div>';
    }} else {{
      resultArea.innerHTML = `<pre class="tool-output">${{escHtml(data.content)}}</pre>`;
    }}
  }}
  if (pinned) scrollToBottom(); else updateJumpBtn();
}}

// Live streaming bubble: committed markdown html + plain growing tail, and a
// dim reasoning card while there is no answer text yet. The server sends the
// settled-block html only when it changed; the tail is the whole in-progress
// block, so any single delta event rebuilds the bubble.
function ensureLiveStream() {{
  if (liveStream) return liveStream;
  const el = document.createElement('div');
  el.className = 'msg-assistant';
  el.innerHTML = `
    <div class="bubble-assistant">
      <div class="reasoning-card mb-1 live-reasoning" hidden>
        <div class="reasoning-header">
          <i class="bi bi-lightbulb text-info" style="font-size:.8rem"></i>
          <span class="fw-semibold">Reasoning</span>
        </div>
        <pre class="reasoning-output"></pre>
      </div>
      <div class="markdown-body">
        <div class="live-committed"></div><div class="live-tail"></div>
      </div>
    </div>`;
  appendToArea(el);
  liveStream = {{
    el,
    committed: el.querySelector('.live-committed'),
    tail: el.querySelector('.live-tail'),
    reasoning: el.querySelector('.live-reasoning'),
    reasoningBody: el.querySelector('.live-reasoning .reasoning-output'),
  }};
  return liveStream;
}}

function clearLiveStream() {{
  if (liveStream) {{ liveStream.el.remove(); liveStream = null; }}
}}

function updateLiveScroll() {{
  if (isNearBottom()) scrollToBottom(); else updateJumpBtn();
}}

function appendAssistantMessage(html, usage) {{
  const el = document.createElement('div');
  el.className = 'msg-assistant';
  let usageHtml = '';
  if (usage && (usage.prompt_tokens || usage.completion_tokens)) {{
    const tot = (usage.prompt_tokens || 0) + (usage.completion_tokens || 0);
    usageHtml = `<div class="usage-line">
      ${{(usage.prompt_tokens||0).toLocaleString()}} in /
      ${{(usage.completion_tokens||0).toLocaleString()}} out
      (${{tot.toLocaleString()}} total)
    </div>`;
  }}
  el.innerHTML = `
    <div class="bubble-assistant">
      <div class="markdown-body">${{html || '<em class="text-muted">(empty response)</em>'}}</div>
      ${{usageHtml}}
    </div>`;
  appendToArea(el);
}}

function appendError(message) {{
  const el = document.createElement('div');
  el.className = 'mb-3';
  el.innerHTML = `<div class="alert alert-danger py-2 mb-0"><i class="bi bi-exclamation-triangle me-2"></i>${{escHtml(message)}}</div>`;
  appendToArea(el);
}}

function confirmTool(confirmed, yoloTurn = false) {{
  confirmModal.hide();
  if (!pendingToolCallId) return;
  const sid = safeId(pendingToolCallId);
  const badge = document.getElementById(`badge-${{sid}}`);
  if (badge) {{
    if (confirmed) {{
      badge.className = 'badge ms-1 ' + (yoloTurn ? 'text-bg-warning' : 'text-bg-secondary');
      badge.textContent = yoloTurn ? 'yolo' : 'running...';
    }} else {{
      badge.className = 'badge ms-1 bg-danger';
      badge.textContent = 'declined';
    }}
  }}
  fetch(`/chat/${{CHAT_ID}}/confirm`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{confirmed, tool_call_id: pendingToolCallId, yolo_turn: yoloTurn}}),
  }});
  if (confirmed) showThinking();
  pendingToolCallId = null;
}}

function submitSudo(override) {{
  sudoModal.hide();
  const password = override !== undefined ? override
    : document.getElementById('sudoPasswordInput').value || null;
  document.getElementById('sudoPasswordInput').value = '';
  fetch(`/chat/${{CHAT_ID}}/sudo`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{password}}),
  }});
  showThinking();
}}

function showQuestionModal(data) {{
  pendingQuestionId = data.tool_call_id;
  pendingQuestions = Array.isArray(data.questions) ? data.questions : [];

  const body = document.getElementById('questionModalBody');
  body.innerHTML = pendingQuestions.map((q, qi) => {{
    const options = Array.isArray(q.options) ? q.options : [];
    // Radio values are option indices — labels stay out of attributes and are
    // looked up from pendingQuestions on submit.
    const opts = options.map((opt, oi) => `
      <div class="form-check mb-2">
        <input class="form-check-input question-option" type="radio"
               name="q${{qi}}" id="q${{qi}}o${{oi}}" value="${{oi}}" ${{oi === 0 ? 'checked' : ''}}>
        <label class="form-check-label" for="q${{qi}}o${{oi}}">
          <span class="fw-semibold">${{escHtml(opt.label || '')}}</span>
          ${{opt.description ? `<div class="text-muted small">${{escHtml(opt.description)}}</div>` : ''}}
        </label>
      </div>`).join('');
    return `
      <div class="mb-4">
        <div class="fw-semibold text-info small text-uppercase mb-1">${{escHtml(q.header || ('Question ' + (qi + 1)))}}</div>
        <div class="mb-2">${{escHtml(q.question || '')}}</div>
        ${{opts}}
        <div class="form-check">
          <input class="form-check-input question-option" type="radio" name="q${{qi}}"
                 id="q${{qi}}other" value="__other__" ${{options.length ? '' : 'checked'}}>
          <label class="form-check-label" for="q${{qi}}other">Other</label>
          <input type="text" class="form-control form-control-sm mt-1" id="q${{qi}}otherText"
                 placeholder="Your own answer..."
                 oninput="document.getElementById('q${{qi}}other').checked = true">
        </div>
      </div>`;
  }}).join('');

  questionModal.show();
}}

function submitQuestion(override) {{
  questionModal.hide();
  if (!pendingQuestionId) return;

  const tool_call_id = pendingQuestionId;
  const sid = safeId(tool_call_id);
  let answered = override !== null;
  let answers = [];

  if (answered) {{
    answers = pendingQuestions.map((q, qi) => {{
      const picked = document.querySelector(`input[name="q${{qi}}"]:checked`);
      if (!picked) return '';
      if (picked.value === '__other__') {{
        return (document.getElementById(`q${{qi}}otherText`).value || '').trim();
      }}
      const opt = (q.options || [])[Number(picked.value)];
      return opt ? (opt.label || '') : '';
    }});
    // An empty "Other" with nothing typed is not an answer.
    if (answers.every(a => !a)) answered = false;
  }}

  const badge = document.getElementById(`badge-${{sid}}`);
  if (badge) {{
    badge.className = 'badge ms-1 ' + (answered ? 'text-bg-secondary' : 'bg-danger');
    badge.textContent = answered ? 'answering...' : 'cancelled';
  }}

  fetch(`/chat/${{CHAT_ID}}/confirm`, {{
    method: 'POST',
    headers: {{'Content-Type': 'application/json'}},
    body: JSON.stringify({{confirmed: answered, tool_call_id: tool_call_id,
                           yolo_turn: false, answers: answered ? answers : []}}),
  }});

  pendingQuestionId = null;
  pendingQuestions = [];
  showThinking();
}}
</script>"##
        );

        base(
            &format!("{} — Pengy", escape_html(&chat.title)),
            &sidebar,
            &navbar_center,
            &main_content,
            "",
            &scripts,
        )
    }

    pub fn settings_page(config: &Config, chats: &[ChatSummary], saved: bool) -> String {
        let compaction_json=serde_json::json!({"context_window":config.context_window,"context_windows":config.context_windows,"context_window_modes":config.context_window_modes,"context_window_auto":config.context_window_auto}).to_string().replace('<',"\\u003c").replace('>',"\\u003e").replace('&',"\\u0026");
        let compaction_controls=include_str!("../templates/compaction-settings.html").replace("{{COMPACTION_JSON}}",&compaction_json).replace("{{COMPACT_PERCENT}}",&config.compact_at_percent.to_string());
        let sidebar = {
            let mut html = String::new();
            for c in chats {
                html.push_str(&format!(
                    r#"<a href="/chat/{}" class="chat-list-item" data-chat-id="{}">
  <i class="bi bi-chat-left-text small text-muted flex-shrink-0"></i>
  <span class="chat-title">{}</span>
</a>"#,
                    c.id,
                    c.id,
                    escape_html(&c.title)
                ));
            }
            html
        };

        let saved_alert = if saved {
            r#"<div class="alert alert-success alert-dismissible fade show py-2" role="alert">
  <i class="bi bi-check-circle me-2"></i>Settings saved.
  <button type="button" class="btn-close btn-close-sm" data-bs-dismiss="alert"></button>
</div>"#
        } else {
            ""
        };

        let theme_options: String = [("system", "Follow system"), ("light", "Light"), ("dark", "Dark")]
            .iter()
            .map(|(value, label)| {
                let sel = if theme_mode(config) == *value { " selected" } else { "" };
                format!(r#"<option value="{value}"{sel}>{label}</option>"#)
            })
            .collect();
        let tc_none_sel = if config.tool_confirmation == "none" {
            " selected"
        } else {
            ""
        };
        let tc_safe_sel = if config.tool_confirmation == "safe" {
            " selected"
        } else {
            ""
        };
        let tc_all_sel = if config.tool_confirmation == "all" {
            " selected"
        } else {
            ""
        };
        // Provider-view timestamps: stamps are recorded unconditionally, this gates
        // rendering only. An unknown stored value highlights the shipped default.
        let ts_mode = if ["off", "tools", "tools+user"].contains(&config.timestamps_in_provider_view.as_str()) {
            config.timestamps_in_provider_view.clone()
        } else {
            "tools".to_string()
        };
        let ts_off_sel = if ts_mode == "off" { " selected" } else { "" };
        let ts_tools_sel = if ts_mode == "tools" { " selected" } else { "" };
        let ts_toolsuser_sel = if ts_mode == "tools+user" { " selected" } else { "" };
        let reasoning_default_sel = if config.reasoning_effort.is_empty() {
            " selected"
        } else {
            ""
        };
        let reasoning_none_sel = if config.reasoning_effort == "none" {
            " selected"
        } else {
            ""
        };
        let reasoning_low_sel = if config.reasoning_effort == "low" {
            " selected"
        } else {
            ""
        };
        let reasoning_medium_sel = if config.reasoning_effort == "medium" {
            " selected"
        } else {
            ""
        };
        let reasoning_high_sel = if config.reasoning_effort == "high" {
            " selected"
        } else {
            ""
        };
        let reasoning_xhigh_sel = if config.reasoning_effort == "xhigh" {
            " selected"
        } else {
            ""
        };
        let reasoning_max_sel = if config.reasoning_effort == "max" {
            " selected"
        } else {
            ""
        };
        let preserve_reasoning_checked = if config.preserve_reasoning {
            " checked"
        } else {
            ""
        };
        let api_key_status = if config.api_key.is_empty() {
            "not set"
        } else {
            "set"
        };

        let main_content = format!(
            r##"<div class="overflow-y-auto flex-grow-1 p-4">
  <div class="mx-auto" style="max-width:640px">
    {saved_alert}
    <h5 class="fw-bold mb-4">Settings</h5>
    <form method="post">
      <div class="mb-3">
        <label class="form-label fw-semibold">Base URL</label>
        <input type="url" name="base_url" class="form-control" value="{base_url}" placeholder="https://api.openai.com/v1">
        <div class="form-text">OpenAI-compatible API endpoint</div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">API Key</label>
        <input type="password" name="api_key" class="form-control" placeholder="Leave blank to keep current key" autocomplete="new-password">
        <div class="form-text">Current: {api_key_status}</div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Model</label>
        <div class="input-group">
          <input type="text" name="model" id="modelInput" class="form-control" value="{model}" placeholder="llama3.2">
          <button type="button" id="fetchModelsBtn" class="btn btn-outline-secondary" onclick="fetchModels()">
            <i class="bi bi-cloud-download me-1"></i>Fetch
          </button>
        </div>
        <div id="modelsList" class="mt-2 d-none"></div>
      </div>
      {compaction_controls}
      <div class="mb-3">
        <label class="form-label fw-semibold">Tool Confirmation</label>
        <select name="tool_confirmation" class="form-select">
          <option value="none"{tc_none_sel}>Confirm every tool call</option>
          <option value="safe"{tc_safe_sel}>Auto-approve read-only tools (Safe)</option>
          <option value="all"{tc_all_sel}>YOLO — approve everything automatically</option>
        </select>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Timestamps in Requests</label>
        <select name="timestamps_in_provider_view" class="form-select">
          <option value="off"{ts_off_sel}>Off — no prefixes in the request</option>
          <option value="tools"{ts_tools_sel}>Tool results (default)</option>
          <option value="tools+user"{ts_toolsuser_sel}>Tool results and user messages</option>
        </select>
        <div class="form-text">What the model sees of its own history timing. Rendering only — stamps are always recorded</div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Theme</label>
        <select name="theme_mode" class="form-select">{theme_options}</select>
        <div class="form-text">Shared with the desktop app via <code>theme_mode</code></div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Reasoning Effort</label>
        <select name="reasoning_effort" class="form-select">
          <option value=""{reasoning_default_sel}>Provider default — do not send</option>
          <option value="none"{reasoning_none_sel}>Off / none</option>
          <option value="low"{reasoning_low_sel}>Low</option>
          <option value="medium"{reasoning_medium_sel}>Medium</option>
          <option value="high"{reasoning_high_sel}>High</option>
          <option value="xhigh"{reasoning_xhigh_sel}>Extra high</option>
          <option value="max"{reasoning_max_sel}>Max</option>
        </select>
        <div class="form-text">Optional best-effort parameter. Provider default omits it.</div>
      </div>
      <div class="form-check mb-3">
        <input type="checkbox" name="preserve_reasoning" value="1" class="form-check-input" id="preserve_reasoning"{preserve_reasoning_checked}>
        <label class="form-check-label" for="preserve_reasoning">Preserve returned reasoning fields</label>
        <div class="form-text">Keeps reasoning_content/reasoning/reasoning_details when providers return them.</div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">LLM Timeout (seconds)</label>
        <input type="number" name="llm_timeout" class="form-control" value="{llm_timeout}" min="1" max="3600">
        <div class="form-text">HTTP timeout for each LLM API request</div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Tool Timeout (seconds)</label>
        <input type="number" name="tool_timeout" class="form-control" value="{tool_timeout}" min="1" max="3600">
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Max Tool Output (chars, 0=no limit)</label>
        <input type="number" name="tool_output_max_chars" class="form-control" value="{tool_output_max_chars}" min="0" max="500000" step="1000">
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Max Download (MB, 0=no limit)</label>
        <input type="number" name="download_max_mb" class="form-control" value="{download_max_mb}" min="0" step="100">
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">Context Keep Turns</label>
        <input type="number" name="context_keep_turns" class="form-control" value="{context_keep_turns}" min="0">
        <div class="form-text">Elide tool results older than N turns (0 = keep all)</div>
      </div>
      <div class="mb-3">
        <label class="form-label fw-semibold">User Agent</label>
        <input type="text" name="user_agent" class="form-control" value="{user_agent}">
      </div>
      <div class="mb-4">
        <label class="form-label fw-semibold">System Message Template</label>
        <textarea name="system_message" class="form-control" rows="4" placeholder="You are a helpful assistant...">{system_message}</textarea>
        <div class="form-text">Placeholders: <code>{{date}}</code>, <code>{{username}}</code>, <code>{{hostname}}</code>, <code>{{osinfo}}</code></div>
      </div>
      <button type="submit" class="btn btn-primary">
        <i class="bi bi-floppy me-1"></i>Save Settings
      </button>
      <a href="/" class="btn btn-outline-secondary ms-2">Cancel</a>
      <a href="/about" class="btn btn-link ms-2">About Pengy</a>
    </form>
  </div>
</div>
<script>
async function fetchModels() {{
  const btn = document.getElementById('fetchModelsBtn');
  const list = document.getElementById('modelsList');
  btn.disabled = true;
  btn.innerHTML = '<span class="spinner-border spinner-border-sm me-1"></span>Fetching...';
  list.classList.add('d-none');

  try {{
    const resp = await fetch('/models');
    const data = await resp.json();
    if (data.error) {{
      list.innerHTML = `<div class="text-danger small">Error: ${{data.error}}</div>`;
    }} else if (data.models && data.models.length > 0) {{
      let html = '<div class="small fw-semibold mb-1">Available models (click to select):</div>';
      const current = document.getElementById('modelInput').value;
      list.innerHTML = html;
      for (const m of data.models) {{
        const badge = document.createElement('span');
        const isActive = m === current;
        badge.className = 'badge text-bg-secondary me-1 mb-1' + (isActive ? ' active fw-bold' : '');
        badge.style.cursor = 'pointer';
        badge.style.fontSize = '0.8rem';
        badge.textContent = m;
        badge.addEventListener('click', () => {{
          document.getElementById('modelInput').value = m;
          document.getElementById('modelInput').dispatchEvent(new Event('change'));
          list.querySelectorAll('.badge').forEach(b => b.classList.remove('active', 'fw-bold'));
          badge.classList.add('active', 'fw-bold');
        }});
        list.appendChild(badge);
      }}
    }} else {{
      list.innerHTML = '<div class="text-muted small">No models returned.</div>';
    }}
    list.classList.remove('d-none');
  }} catch (e) {{
    list.innerHTML = `<div class="text-danger small">Failed: ${{e}}</div>`;
    list.classList.remove('d-none');
  }} finally {{
    btn.disabled = false;
    btn.innerHTML = '<i class="bi bi-cloud-download me-1"></i>Fetch';
  }}
}}
</script>"##,
            base_url = escape_html(&config.base_url),
            model = escape_html(&config.model),
            llm_timeout = config.llm_timeout,
            tool_timeout = config.tool_timeout,
            tool_output_max_chars = config.tool_output_max_chars,
            download_max_mb = config.download_max_mb,
            context_keep_turns = config.context_keep_turns,
            user_agent = escape_html(&config.user_agent),
            system_message = escape_html(&config.system_message),
            reasoning_default_sel = reasoning_default_sel,
            reasoning_none_sel = reasoning_none_sel,
            reasoning_low_sel = reasoning_low_sel,
            reasoning_medium_sel = reasoning_medium_sel,
            reasoning_high_sel = reasoning_high_sel,
            reasoning_xhigh_sel = reasoning_xhigh_sel,
            reasoning_max_sel = reasoning_max_sel,
            preserve_reasoning_checked = preserve_reasoning_checked,
        );

        base("Settings — Pengy", &sidebar, "", &main_content, "", "")
    }

    pub fn about_page(chats: &[ChatSummary]) -> String {
        let sidebar = {
            let mut html = String::new();
            for c in chats {
                html.push_str(&format!(
                    r#"<a href="/chat/{}" class="chat-list-item" data-chat-id="{}">
  <i class="bi bi-chat-left-text small text-muted flex-shrink-0"></i>
  <span class="chat-title">{}</span>
</a>"#,
                    c.id,
                    c.id,
                    escape_html(&c.title)
                ));
            }
            html
        };

        let info = about::about_info("Rust");

        let main_content = format!(
            r##"<div class="overflow-y-auto flex-grow-1 p-4">
  <div class="mx-auto" style="max-width:640px">
    <h5 class="fw-bold mb-1">{edition_line}</h5>
    <p class="mb-1"><a href="{github_url}" target="_blank" rel="noopener">{github_url}</a></p>
    <p class="mb-3"><a href="{website_url}" target="_blank" rel="noopener">{website_url}</a></p>
    <p>{description}</p>
    <p>{catbee_blurb} <a href="{catbee_url}" target="_blank" rel="noopener">{catbee_url}</a></p>
    <p class="text-body-secondary mb-1">{copyright}</p>
    <p><a href="{license_url}" target="_blank" rel="noopener">{license_name}</a></p>
    <a href="/settings" class="btn btn-outline-secondary mt-2">Back to Settings</a>
  </div>
</div>"##,
            edition_line = escape_html(&info.edition_line),
            github_url = escape_html(&info.github_url),
            website_url = escape_html(&info.website_url),
            description = escape_html(&info.description),
            catbee_blurb = escape_html(&info.catbee_blurb),
            catbee_url = escape_html(&info.catbee_url),
            copyright = escape_html(&info.copyright),
            license_url = escape_html(&info.license_url),
            license_name = escape_html(&info.license_name),
        );

        base("About — Pengy", &sidebar, "", &main_content, "", "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_html_ampersand() {
        assert_eq!(escape_html("a&b"), "a&amp;b");
    }

    #[test]
    fn escape_html_less_than() {
        assert_eq!(escape_html("<tag>"), "&lt;tag&gt;");
    }

    #[test]
    fn escape_html_greater_than() {
        assert_eq!(escape_html("x>y"), "x&gt;y");
    }

    #[test]
    fn escape_html_double_quote() {
        assert_eq!(escape_html(r#"say "hi""#), "say &quot;hi&quot;");
    }

    #[test]
    fn escape_html_single_quote() {
        assert_eq!(escape_html("it's"), "it&#x27;s");
    }

    #[test]
    fn escape_html_combined() {
        assert_eq!(
            escape_html(r#"<script>alert("xss&stuff")</script>"#),
            "&lt;script&gt;alert(&quot;xss&amp;stuff&quot;)&lt;/script&gt;"
        );
    }

    #[test]
    fn escape_html_combined_with_single_quote() {
        assert_eq!(
            escape_html(r#"<img src=x onerror='alert(1)'>"#),
            "&lt;img src=x onerror=&#x27;alert(1)&#x27;&gt;"
        );
    }

    #[test]
    fn truncate_on_char_boundary_within_limit() {
        assert_eq!(truncate_on_char_boundary("hello", 10), "hello");
    }

    #[test]
    fn truncate_on_char_boundary_ascii_truncates() {
        assert_eq!(truncate_on_char_boundary("hello world", 5), "hello");
    }

    #[test]
    fn truncate_on_char_boundary_multibyte_backs_up() {
        let base = "a".repeat(2999);
        let s = format!("{base}🐧tail");
        let result = truncate_on_char_boundary(&s, 3000);
        assert_eq!(result.len(), 2999);
        assert!(std::str::from_utf8(result.as_bytes()).is_ok());
    }

    #[test]
    fn chat_title_truncation_emoji_start_does_not_panic() {
        let content = "🐧".repeat(20);
        let result = truncate_on_char_boundary(&content, 47);
        assert!(std::str::from_utf8(result.as_bytes()).is_ok());
    }

    #[tokio::test]
    async fn async_stream_replays_from_start_index_and_ends_when_done() {
        let events = Arc::new(Mutex::new(vec![
            SseEvent::SudoRequest { host: None },
            SseEvent::FinalResponse {
                html: "<p>hi</p>".into(),
                usage: llm_client::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
                cumulative_usage: llm_client::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
            },
        ]));
        let (_tx, rx) = tokio::sync::watch::channel(2usize);
        let done = Arc::new(AtomicBool::new(true));
        let stream = async_stream(1, events, rx, done);
        let items: Vec<_> = stream.collect().await;
        // retry directive + the FinalResponse event starting at index 1
        assert_eq!(items.len(), 2);
    }

    #[tokio::test]
    async fn async_stream_waits_for_late_events_when_not_done() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = tokio::sync::watch::channel(0usize);
        let done = Arc::new(AtomicBool::new(false));
        let events2 = events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            {
                let mut ev = events2.lock().unwrap();
                ev.push(SseEvent::SudoRequest { host: None });
            }
            let _ = tx.send(1);
        });
        let stream = async_stream(0, events, rx, done);
        let items: Vec<_> = stream.collect().await;
        assert_eq!(items.len(), 2); // retry + SudoRequest
    }

    /// The whole turn can finish before the browser's EventSource connects.
    /// The event log must still replay to the first subscriber — regression
    /// test for `watch::Sender::send` silently dropping the count (and with it
    /// every event) while no receiver was alive.
    #[tokio::test]
    async fn events_pushed_before_any_subscriber_still_replay() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (tx, _) = tokio::sync::watch::channel(0usize);
        let done = Arc::new(AtomicBool::new(false));

        // A complete turn, with no SSE client attached yet.
        {
            let mut ev = events.lock().unwrap();
            ev.push(SseEvent::FinalResponse {
                html: "<p>hi</p>".into(),
                usage: llm_client::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
                cumulative_usage: llm_client::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
            });
            // Exactly what the old code did: a `send` with no receiver alive,
            // which fails and leaves the published count at 0.
            let _ = tx.send(ev.len());
        }
        done.store(true, Ordering::Relaxed);

        // Now the browser connects.
        let stream = async_stream(0, events, tx.subscribe(), done);
        let items: Vec<_> = stream.collect().await;
        assert_eq!(items.len(), 2); // retry + FinalResponse
    }

    fn event_log(
        events: Vec<SseEvent>,
    ) -> (
        Arc<Mutex<Vec<SseEvent>>>,
        tokio::sync::watch::Receiver<usize>,
        Arc<AtomicBool>,
    ) {
        let count = events.len();
        let events = Arc::new(Mutex::new(events));
        let (_tx, rx) = tokio::sync::watch::channel(count);
        (events, rx, Arc::new(AtomicBool::new(true)))
    }

    #[tokio::test]
    async fn reconnect_replays_only_events_after_cursor() {
        let (events, rx, done) = event_log(vec![
            SseEvent::ToolRequest {
                name: "read_file".into(),
                args: serde_json::json!({}),
                tool_call_id: "tool-1".into(),
                safe_id: "tc_tool1".into(),
                summary: String::new(),
                auto_approved: false,
                cumulative_usage: Default::default(),
            },
            SseEvent::ToolResult {
                tool_call_id: "tool-1".into(),
                safe_id: "tc_tool1".into(),
                name: "read_file".into(),
                content: "ok".into(),
                declined: false,
            },
            SseEvent::FinalResponse {
                html: "<p>done</p>".into(),
                usage: llm_client::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
                cumulative_usage: llm_client::Usage {
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    total_tokens: 0,
                },
            },
        ]);
        let items: Vec<_> = async_stream(1, events, rx, done).collect().await;
        // retry directive plus result and final; event 0/tool request is not replayed.
        assert_eq!(items.len(), 3);
    }

    #[tokio::test]
    async fn disconnected_stream_can_resume_final_response_exactly_once() {
        let events = Arc::new(Mutex::new(vec![SseEvent::ToolRequest {
            name: "write_file".into(),
            args: serde_json::json!({}),
            tool_call_id: "tool-1".into(),
            safe_id: "tc_tool1".into(),
            summary: String::new(),
            auto_approved: false,
            cumulative_usage: Default::default(),
        }]));
        let (tx, rx) = tokio::sync::watch::channel(1usize);
        let done = Arc::new(AtomicBool::new(false));

        // The first client has seen event 0 and disconnects. The worker makes
        // progress while no stream is consuming it.
        events.lock().unwrap().push(SseEvent::ToolResult {
            tool_call_id: "tool-1".into(),
            safe_id: "tc_tool1".into(),
            name: "write_file".into(),
            content: "written".into(),
            declined: false,
        });
        events.lock().unwrap().push(SseEvent::FinalResponse {
            html: "<p>done</p>".into(),
            usage: llm_client::Usage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
            },
            cumulative_usage: llm_client::Usage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
            },
        });
        done.store(true, Ordering::Relaxed);
        let _ = tx.send(3);

        let items: Vec<_> = async_stream(1, events, rx, done).collect().await;
        // retry + exactly the missed result and final response.
        assert_eq!(items.len(), 3);
    }

    /// Every function the page's inline script calls must actually be defined
    /// in that script.  `acquireWakeLock`/`releaseWakeLock` were called from
    /// `setProcessing()` but never defined, so the `ReferenceError` aborted
    /// `doSend()` between showing the Stop button and issuing `POST /send` —
    /// the message was never sent and the UI hung "processing" forever.
    #[test]
    fn chat_template_defines_every_function_it_calls() {
        let chat = Chat::new("Template test");
        let page = templates::chat_page(&chat, &[], &Config::default(), &[], true);

        // Only the <script> bodies — CSS (`var(`, `env(`, `@media (`) and
        // prose in comments would otherwise read as calls.
        let mut html = String::new();
        for chunk in page.split("<script>").skip(1) {
            let body = chunk.split("</script>").next().unwrap_or("");
            for line in body.lines() {
                // Strip `//` line comments, keeping `://` inside URLs.
                let code = match line.find("//") {
                    Some(i) if !line[..i].ends_with(':') => &line[..i],
                    _ => line,
                };
                html.push_str(code);
                html.push('\n');
            }
        }

        // Page-local definitions: `function f(`, and `const/let/var f = ` forms
        // (arrow functions, `new bootstrap.Modal(...)`, cached elements, ...).
        let def_fn = regex::Regex::new(r"function\s+([A-Za-z_$][\w$]*)\s*\(").unwrap();
        let def_var =
            regex::Regex::new(r"(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*[=;,]").unwrap();
        let mut defined: std::collections::HashSet<&str> = def_fn
            .captures_iter(&html)
            .chain(def_var.captures_iter(&html))
            .map(|c| c.get(1).unwrap().as_str())
            .collect();

        // Globals supplied by the browser, Bootstrap, or JS syntax that merely
        // looks like a call (`if (`, `catch (`, `new Foo(`, ...).
        const AMBIENT: &[&str] = &[
            "if", "for", "while", "switch", "catch", "return", "typeof", "function", "await",
            "new", "else", "do", "delete", "void", "in", "of", "case", "yield",
            "fetch", "setTimeout", "setInterval", "clearTimeout", "clearInterval",
            "requestAnimationFrame", "alert", "confirm", "prompt", "parseInt", "parseFloat",
            "isNaN", "encodeURIComponent", "decodeURIComponent", "escape", "unescape",
            "Promise", "JSON", "Object", "Array", "String", "Number", "Boolean", "Set", "Map",
            "Date", "Math", "Error", "RegExp", "Symbol", "BigInt", "Intl",
            "EventSource", "FileReader", "FormData", "Blob", "URL", "URLSearchParams",
            "AbortController", "Image", "Audio", "MutationObserver", "IntersectionObserver",
            "TextEncoder", "TextDecoder", "CustomEvent", "Event",
            "document", "window", "navigator", "location", "history", "console",
            "sessionStorage", "localStorage", "bootstrap", "structuredClone", "queueMicrotask",
        ];
        defined.extend(AMBIENT);

        // Call sites: `name(` on one line, not preceded by `.` (method call)
        // or a word char (part of a longer identifier).  Requiring the paren
        // on the same line keeps prose inside template literals ("… out\n(12
        // total)") from reading as a call.
        let call = regex::Regex::new(r"([A-Za-z_$][\w$]*)[ \t]*\(").unwrap();
        let bytes = html.as_bytes();
        let mut missing: Vec<&str> = Vec::new();
        for m in call.captures_iter(&html) {
            let name = m.get(1).unwrap();
            let start = name.start();
            if start > 0 {
                let prev = bytes[start - 1];
                if prev == b'.' || prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'$' {
                    continue;
                }
            }
            let name = name.as_str();
            if !defined.contains(name) && !missing.contains(&name) {
                missing.push(name);
            }
        }

        assert!(
            missing.is_empty(),
            "chat page script calls undefined function(s): {missing:?}"
        );
    }

    #[test]
    fn chat_template_has_cursor_safe_mobile_reconnect_logic() {
        let chat = Chat::new("Template test");
        let html = templates::chat_page(&chat, &[], &Config::default(), &[], true);
        assert!(html.contains("sessionStorage.getItem('pengy_sse_cursor_'"));
        assert!(html.contains("?after=${encodeURIComponent(sseCursor)}"));
        assert!(html.contains("readyState === EventSource.CLOSED"));
        assert!(html.contains("behavior: 'auto'"));
        assert!(!html.contains("readyState !== EventSource.OPEN"));
        assert!(!html.contains("behavior: 'instant'"));
    }

    // Mid-turn narration is persisted (and rendered on reload), so it has to
    // reach the browser live too — it used to be saved and never streamed.
    #[test]
    fn assistant_message_event_serializes() {
        let json = sse_event_to_json(&SseEvent::AssistantMessage {
            html: "<p>checking</p>".into(),
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "assistant_message");
        assert_eq!(v["html"], "<p>checking</p>");
    }

    #[test]
    fn theme_mode_is_validated() {
        let mut config = Config::default();
        for (set, want) in [("dark", "dark"), ("light", "light"), ("system", "system"), ("DARK", "system"), ("", "system")] {
            config.theme_mode = set.into();
            assert_eq!(templates::theme_mode(&config), want);
        }
    }

    #[test]
    fn pages_are_themed_with_tokens_not_hardcoded_colours() {
        let page = templates::about_page(&[]);
        let tag = &page[page.find("<html").unwrap()..];
        let tag = &tag[..tag.find('>').unwrap()];
        assert!(tag.contains("data-bs-theme=") && tag.contains("data-theme-mode="), "{tag}");
        // The resolver runs before the stylesheet, so a dark page never flashes light.
        let resolver = page.find("prefers-color-scheme").unwrap();
        assert!(resolver < page.find("bootstrap.min.css").unwrap());
        for token in ["--pengy-code-bg", "--pengy-code-fg", "--pengy-inline-code-fg"] {
            assert!(page.matches(token).count() >= 3, "{token} not defined for both themes and used");
        }
        // Colours belong in the token block; the tool-card accent is a
        // deliberate theme-agnostic highlight.
        let after_tokens = &page[page.find("[data-bs-theme=\"dark\"]").unwrap()..];
        let after_tokens = &after_tokens[after_tokens.find("</style>").unwrap()..];
        let hex = regex::Regex::new(r"#[0-9a-fA-F]{6}\b").unwrap();
        let strays: Vec<&str> = hex
            .find_iter(after_tokens)
            .map(|m| m.as_str())
            .filter(|h| !h.eq_ignore_ascii_case("#f9e2af"))
            .collect();
        assert!(strays.is_empty(), "hardcoded colours outside the token block: {strays:?}");
    }

    #[test]
    fn rendered_links_keep_only_safe_schemes_and_code_stays_literal() {
        let html = render_markdown(
            "[bad](javascript:alert(1)) [bad2](JaVa\tScript:x) [ok](https://x.org) [w](https://en.wikipedia.org/wiki/Foo_(bar)) [rel](/tmp/a.txt) ![i](data:text/html,x)",
        );
        assert!(!html.to_lowercase().contains("javascript") && !html.contains("data:"), "{html}");
        assert!(html.contains(r#"<a>bad</a>"#), "{html}");
        assert!(html.contains(r#"href="https://x.org""#), "{html}");
        assert!(html.contains(r#"href="https://en.wikipedia.org/wiki/Foo_(bar)""#), "{html}");
        assert!(html.contains("/tmp/a.txt"), "{html}");
        assert!(html.contains(r#"<img alt="i">"#), "{html}");
        let html = render_markdown("call `f(*args*, **kw**)` then *done*");
        assert!(html.contains("<code>f(*args*, **kw**)</code>") && html.contains("<em>done</em>"), "{html}");
        // Raw HTML from the model is shown, never parsed.
        assert!(render_markdown("<img src=x onerror=alert(1)>").contains("&lt;img"));
    }

    #[test]
    fn loose_lists_keep_one_ol_across_blank_lines() {
        // A blank line between items makes the list "loose" (CommonMark);
        // it must not split into one <ol> per item, each restarting at 1.
        let html = render_markdown("1. Red\n\n2. Green\n\n3. Blue");
        assert_eq!(html.matches("<ol>").count(), 1, "{html}");
        assert_eq!(html.matches("<li>").count(), 3, "{html}");
        assert!(html.contains("<li>Red</li>") && html.contains("<li>Green</li>") && html.contains("<li>Blue</li>"), "{html}");
        // Negative control: a following paragraph still ends the list.
        let html = render_markdown("1. Red\n\n2. Green\n\nafter");
        assert_eq!(html.matches("<ol>").count(), 1, "{html}");
        assert!(html.contains("</ol>\n<p>after\n</p>"), "{html}");
    }

    #[test]
    fn loose_unordered_lists_keep_one_ul_across_blank_lines() {
        let html = render_markdown("- Red\n\n- Green");
        assert_eq!(html.matches("<ul>").count(), 1, "{html}");
        assert_eq!(html.matches("<li>").count(), 2, "{html}");
        // Negative control: a following paragraph still ends the list.
        let html = render_markdown("- Red\n\n- Green\n\nafter");
        assert_eq!(html.matches("<ul>").count(), 1, "{html}");
        assert!(html.contains("</ul>\n<p>after\n</p>"), "{html}");
    }

    #[test]
    fn messages_carry_their_stored_index_for_search_jumps() {
        let msg: fn(&str, &str) -> ChatMessage = |role, text| ChatMessage::new(role, Some(serde_json::json!(text)));
        let mut asks = msg("assistant", "Reading.");
        asks.tool_calls = vec![chat_manager::ToolCall {
            id: "c1".into(),
            call_type: "function".into(),
            function: chat_manager::FunctionCall { name: "glob".into(), arguments: "{}".into() },
        }];
        let mut orphan = msg("tool", "stray");
        orphan.tool_call_id = Some("nobody".into());
        // No result for c1 (the repair inserts a placeholder) and an orphan
        // tool message (the repair drops it): both shift raw positions.
        let raw = vec![msg("user", "read it"), asks, orphan, msg("assistant", "the nginx answer")];
        let mut chat = Chat::new("t");
        chat.messages = raw.clone();
        let turns = group_messages(&raw);
        let html = templates::chat_page(&chat, &[], &Config::default(), &turns, false);
        for (id, text) in [("msg-0", "read it"), ("msg-1", "Reading."), ("msg-3", "the nginx answer")] {
            let at = html.find(&format!("id=\"{id}\"")).unwrap_or_else(|| panic!("{id} missing"));
            assert!(html[at..].find(text).unwrap() < 200, "{id} should hold {text:?}");
        }
        assert!(!html.contains("id=\"msg-2\""));
        // Sidebar search box and the hit-revealing script are on the page.
        assert!(html.contains("id=\"chatSearch\"") && html.contains("id=\"chatList\""));
        assert!(html.contains("function revealSearchHits()") && html.contains("function runSearch()"));
    }

    #[test]
    fn chat_template_renders_mid_turn_assistant_text() {
        let chat = Chat::new("Template test");
        let html = templates::chat_page(&chat, &[], &Config::default(), &[], true);
        assert!(html.contains("case 'assistant_message'"));
    }

    // The question card is built from name/args like any other tool card, and
    // the result completes that same card.
    #[test]
    fn question_events_carry_card_fields() {
        let json = sse_event_to_json(&SseEvent::QuestionRequest {
            name: "ask_user_question".into(),
            args: serde_json::json!({"questions": []}),
            questions: serde_json::json!([]),
            tool_call_id: "call-q".into(),
            safe_id: safe_id("call-q"),
            cumulative_usage: llm_client::Usage {
                prompt_tokens: 11,
                completion_tokens: 3,
                total_tokens: 14,
            },
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["type"], "question_request");
        assert_eq!(v["name"], "ask_user_question");
        assert_eq!(v["safe_id"], "tc_callq");
        assert_eq!(v["cumulative_usage"]["total_tokens"], 14);

        let json = sse_event_to_json(&SseEvent::QuestionResult {
            tool_call_id: "call-q".into(),
            safe_id: safe_id("call-q"),
            name: "ask_user_question".into(),
            content: "**Approach**: Rebase".into(),
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["safe_id"], "tc_callq");
        assert_eq!(v["content"], "**Approach**: Rebase");
    }

    #[test]
    fn live_usage_adds_the_turn_to_the_persisted_total() {
        let mut chat = Chat::new("Live tokens");
        chat.usage = Some(llm_client::Usage {
            prompt_tokens: 1000,
            completion_tokens: 500,
            total_tokens: 1500,
        });
        let turn = llm_client::Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
        };
        let live = live_usage(&chat, &turn);
        assert_eq!(
            (
                live.prompt_tokens,
                live.completion_tokens,
                live.total_tokens
            ),
            (1010, 505, 1515)
        );
        // The preview never writes the persisted total; add_usage owns that.
        assert_eq!(chat.usage.unwrap().total_tokens, 1500);
    }

    #[test]
    fn live_usage_defaults_a_chat_with_no_history_to_the_turn() {
        let chat = Chat::new("First turn");
        let turn = llm_client::Usage {
            prompt_tokens: 7,
            completion_tokens: 2,
            total_tokens: 9,
        };
        assert_eq!(live_usage(&chat, &turn).total_tokens, 9);
    }

    // Option labels must never be interpolated into HTML attributes: radios
    // carry the option index and the label is looked up on submit.
    #[test]
    fn question_modal_uses_index_values_and_defaults_to_first_option() {
        let chat = Chat::new("Template test");
        let html = templates::chat_page(&chat, &[], &Config::default(), &[], true);
        assert!(html.contains("value=\"${oi}\""));
        assert!(html.contains("${oi === 0 ? 'checked' : ''}"));
        assert!(!html.contains("value=\"${escHtml(opt.label)}\""));
        assert!(html.contains("function escAttr"));
    }

    #[test]
    fn sudo_request_event_names_host() {
        let remote: serde_json::Value = serde_json::from_str(&sse_event_to_json(
            &SseEvent::SudoRequest {
                host: Some("web1".into()),
            },
        ))
        .unwrap();
        assert_eq!(remote, serde_json::json!({"type": "sudo_request", "host": "web1"}));
        let local: serde_json::Value =
            serde_json::from_str(&sse_event_to_json(&SseEvent::SudoRequest { host: None }))
                .unwrap();
        assert_eq!(local, serde_json::json!({"type": "sudo_request", "host": null}));
    }

    #[test]
    fn tool_summary_redacts_and_bounds_arguments() {
        assert_eq!(
            tool_summary("read_file", &serde_json::json!({"path": "/tmp/x"})),
            "/tmp/x"
        );
        assert_eq!(
            tool_summary("custom", &serde_json::json!({"api_key": "secret"})),
            ""
        );
        assert_eq!(
            tool_summary("run_bash", &serde_json::json!({"command": "uptime", "host": "web1"})),
            "web1: uptime"
        );
        assert_eq!(
            tool_summary("run_powershell", &serde_json::json!({"command": "Get-Service sshd"})),
            "Get-Service sshd"
        );
        assert!(
            tool_summary("run_bash", &serde_json::json!({"command": "x".repeat(200)}))
                .chars()
                .count()
                <= 100
        );
    }

    // ── Prompt lease ─────────────────────────────────────────────

    fn tool_request(auto_approved: bool) -> SseEvent {
        SseEvent::ToolRequest {
            name: "write_file".into(),
            args: serde_json::json!({}),
            tool_call_id: "tool-1".into(),
            safe_id: "tc_tool1".into(),
            summary: String::new(),
            auto_approved,
            cumulative_usage: Default::default(),
        }
    }

    #[test]
    fn only_a_prompt_that_waits_arms_the_lease() {
        // An auto-approved request runs at once; counting it left the lease
        // armed and stopped every unattended run ~30 minutes in.
        assert!(!arms_prompt_lease(&tool_request(true)));
        assert!(arms_prompt_lease(&tool_request(false)));
        assert!(!arms_prompt_lease(&SseEvent::Notice { message: String::new() }));
    }

    #[tokio::test]
    async fn a_viewer_counts_until_its_stream_is_dropped() {
        let viewers = Arc::new(AtomicUsize::new(0));
        let mut stream = Box::pin(attach_viewer(
            futures_util::stream::iter([1, 2]).chain(futures_util::stream::pending()),
            viewers.clone(),
        ));
        assert_eq!(stream.next().await, Some(1));
        assert_eq!(stream.next().await, Some(2));
        // Polled and still open: still attached (the old guard dropped here).
        assert_eq!(viewers.load(Ordering::Relaxed), 1);
        drop(stream);
        assert_eq!(viewers.load(Ordering::Relaxed), 0);
    }

    struct Lease {
        events: Arc<Mutex<Vec<SseEvent>>>,
        viewers: Arc<AtomicUsize>,
        pending: Arc<AtomicBool>,
        cancel: Arc<AtomicBool>,
        sudo: Arc<(Mutex<Option<Option<String>>>, Condvar)>,
        cmd_rx: tokio::sync::mpsc::UnboundedReceiver<WorkerCommand>,
        _cmd_tx: tokio::sync::mpsc::UnboundedSender<WorkerCommand>,
    }

    fn start_lease(viewers: usize) -> Lease {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (count_tx, _) = tokio::sync::watch::channel(0usize);
        let viewers = Arc::new(AtomicUsize::new(viewers));
        let pending = Arc::new(AtomicBool::new(true));
        let cancel = Arc::new(AtomicBool::new(false));
        let sudo = Arc::new((Mutex::new(None), Condvar::new()));
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        prompt_watchdog(events.clone(), count_tx, viewers.clone(), pending.clone(),
                        cancel.clone(), Arc::new(AtomicBool::new(false)),
                        cmd_tx.downgrade(), sudo.clone());
        Lease { events, viewers, pending, cancel, sudo, cmd_rx, _cmd_tx: cmd_tx }
    }

    fn notices(events: &Arc<Mutex<Vec<SseEvent>>>) -> usize {
        events.lock().unwrap().iter().filter(|e| matches!(e, SseEvent::Notice { .. })).count()
    }

    #[tokio::test(start_paused = true)]
    async fn an_attached_viewer_keeps_the_prompt_waiting() {
        let lease = start_lease(1);
        tokio::time::sleep(std::time::Duration::from_secs(90 * 60)).await;
        assert_eq!(notices(&lease.events), 0);
        assert!(!lease.cancel.load(Ordering::Relaxed));
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_lease_wakes_every_wait_it_stops() {
        let mut lease = start_lease(0);
        tokio::time::sleep(std::time::Duration::from_secs(29 * 60 + 30)).await;
        assert_eq!(notices(&lease.events), 29);
        assert!(!lease.cancel.load(Ordering::Relaxed));
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        assert_eq!(notices(&lease.events), 30);
        assert!(lease.cancel.load(Ordering::Relaxed));
        assert!(!lease.pending.load(Ordering::Relaxed));
        // A confirm/question wait sits in cmd_rx and a sudo wait on its condvar;
        // setting `cancel` alone released neither.
        assert!(matches!(lease.cmd_rx.try_recv(), Ok(WorkerCommand::Cancel)));
        assert_eq!(*lease.sudo.0.lock().unwrap(), Some(None));
    }

    #[tokio::test(start_paused = true)]
    async fn a_viewer_returning_restarts_the_lease() {
        let lease = start_lease(0);
        tokio::time::sleep(std::time::Duration::from_secs(20 * 60 + 30)).await;
        lease.viewers.store(1, Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_secs(5 * 60)).await;
        lease.viewers.store(0, Ordering::Relaxed);
        // 20 more unattended minutes: under a fresh 30-minute lease.
        tokio::time::sleep(std::time::Duration::from_secs(20 * 60)).await;
        assert!(!lease.cancel.load(Ordering::Relaxed));
    }
    #[test]
    fn proactive_event_forwards_reason_and_message_to_one_notice() {
        let ev=SseEvent::ContextCompacted{attempt:1,max_attempts:4,chars_removed:9000,
            reason:Some("proactive".into()),message:Some("Compacting before the window fills".into())};
        let data:serde_json::Value=serde_json::from_str(&sse_event_to_json(&ev)).unwrap();
        assert_eq!(data["reason"],"proactive");
        assert_eq!(data["message"],"Compacting before the window fills");
    }

    #[test]
    fn settings_page_exposes_compaction_modes_and_escapes_model_keys() {
        let mut c=Config::default();c.model="local".into();c.context_window_modes.insert("local".into(),"off".into());
        c.context_windows.insert("</script><script>bad()</script>".into(),1048576);
        let page=templates::settings_page(&c,&[],false);
        for field in ["compaction_mode","compaction_window","compact_at_percent","Auto-discover"] {assert!(page.contains(field));}
        assert!(!page.contains("</script><script>bad()"));
        assert!(page.contains("\\u003c/script"));
    }

}
