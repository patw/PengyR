//! Streaming-transport tests for `llm_client::chat(stream=true)`, the same
//! cases as the Python edition's `tests/test_streaming.py` (plus the
//! `llm_timeout` stream semantics: the longest silence between chunks, never a
//! total deadline).
//!
//! A local HTTP server replays scripted server-sent-event streams:
//!
//! - text deltas concatenate to the final answer; usage comes from the final
//!   chunk; the request asks for `stream` + `stream_options.include_usage`
//! - coalescing: deltas never exceed the flush throttle and rejoin identically
//! - tool-call arguments arriving as JSON fragments assemble into one call
//! - a mid-reply drop shows a `stream_reset` and retries ONCE; the second
//!   attempt's answer is the one that becomes the `final_response`
//! - a second mid-reply drop reports the `stream_interrupted` error (nothing
//!   partial is returned as an answer)
//! - a failure before any delta is shown goes through the ordinary transport
//!   retry ladder (invisible retry — `retrying`, no `stream_reset`)
//! - an endpoint that rejects `stream_options` is retried without it
//! - `reasoning_content` streams as `reasoning_delta` events and is reassembled
//! - `stream=false` still issues the ordinary non-streaming call
//! - Stop mid-stream ends the turn quietly (no `stream_reset`)
//! - a stream whose total time exceeds `llm_timeout` still completes while
//!   chunks keep arriving; a silence longer than `llm_timeout` mid-reply is the
//!   drop path (reset + one retry)

use pengy_core::{chat_manager::ChatMessage, config, llm_client, tools};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use tokio::sync::mpsc;

// ── Scripted SSE server ───────────────────────────────────────────────

#[derive(Clone)]
struct Frame {
    delay_ms: u64,
    data: String,
}

impl Frame {
    fn now(data: String) -> Self {
        Frame { delay_ms: 0, data }
    }
    fn after(ms: u64, data: String) -> Self {
        Frame { delay_ms: ms, data }
    }
}

#[derive(Clone)]
enum Plan {
    /// Server-sent events, chunked.  `drop_after` closes the socket without
    /// the terminating chunk, which the client sees as a broken stream (the
    /// Python stub's `sse` / `sse_drop` plans).
    Sse { frames: Vec<Frame>, drop_after: bool },
    /// A plain JSON response (batch mode, or an HTTP error).
    Json { status: u16, body: serde_json::Value },
    /// Answer 400 when the request carries `stream_options`; otherwise the
    /// plan is skipped and the next one serves this request.
    RejectIfStreamOptions,
}

struct StubSse {
    base: String,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl StubSse {
    fn requests(&self) -> Vec<serde_json::Value> {
        self.requests.lock().unwrap().clone()
    }
}

fn respond_json(sock: &mut TcpStream, status: u16, body: &serde_json::Value) {
    let text = body.to_string();
    let reason = if status == 200 { "OK" } else { "Error" };
    let _ = write!(
        sock,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
    let _ = sock.flush();
    let _ = sock.shutdown(Shutdown::Both);
}

fn serve_conn(
    mut sock: TcpStream,
    script: Arc<Mutex<VecDeque<Plan>>>,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
) {
    let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let (start, length) = loop {
        let n = match sock.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&raw[..pos]).to_lowercase();
            let len: usize = headers
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse().ok())
                })
                .unwrap_or(0);
            break (pos + 4, len);
        }
    };
    while raw.len() < start + length {
        let n = match sock.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        raw.extend_from_slice(&buf[..n]);
    }
    let body: serde_json::Value =
        serde_json::from_slice(&raw[start..start + length]).unwrap_or(serde_json::Value::Null);
    requests.lock().unwrap().push(body.clone());

    let plan = loop {
        let next = script.lock().unwrap().pop_front();
        match next {
            Some(Plan::RejectIfStreamOptions) => {
                if body.get("stream_options").is_some() {
                    let err = serde_json::json!({"error": {
                        "message": "unknown field: stream_options",
                        "type": "invalid_request_error"}});
                    respond_json(&mut sock, 400, &err);
                    return;
                }
                continue;
            }
            Some(p) => break p,
            None => {
                let err = serde_json::json!({"error": {"message": "stub exhausted"}});
                respond_json(&mut sock, 200, &err);
                return;
            }
        }
    };

    match plan {
        Plan::Json { status, body } => respond_json(&mut sock, status, &body),
        Plan::Sse { frames, drop_after } => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        Cache-Control: no-cache\r\nTransfer-Encoding: chunked\r\n\
                        Connection: close\r\n\r\n";
            if sock.write_all(head.as_bytes()).is_err() {
                return;
            }
            let _ = sock.flush();
            for frame in frames {
                if frame.delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(frame.delay_ms));
                }
                let data = format!("data: {}\n\n", frame.data);
                let chunk = format!("{:x}\r\n{}\r\n", data.len(), data);
                if sock.write_all(chunk.as_bytes()).is_err() {
                    return;
                }
                let _ = sock.flush();
            }
            if drop_after {
                // No terminating chunk: the client sees a broken stream.
                drop(sock);
                return;
            }
            let done = "data: [DONE]\n\n";
            let _ = sock.write_all(format!("{:x}\r\n{}\r\n0\r\n\r\n", done.len(), done).as_bytes());
            let _ = sock.flush();
            let _ = sock.shutdown(Shutdown::Both);
        }
        Plan::RejectIfStreamOptions => unreachable!(),
    }
}

fn spawn_stub(plans: Vec<Plan>) -> StubSse {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(Mutex::new(VecDeque::from(plans)));
    let reqs = requests.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(sock) = conn else { continue };
            let script = script.clone();
            let reqs = reqs.clone();
            std::thread::spawn(move || serve_conn(sock, script, reqs));
        }
    });
    StubSse { base, requests }
}

// ── Chunk builders (same shapes as the Python tests) ─────────────────

fn frame(delta: serde_json::Value, finish_reason: Option<&str>) -> String {
    serde_json::json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "created": 1700000000,
        "model": "fake-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    })
    .to_string()
}

fn usage_frame(prompt: u32, completion: u32) -> String {
    serde_json::json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "created": 1700000000,
        "model": "fake-model",
        "choices": [],
        "usage": {
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt + completion,
        },
    })
    .to_string()
}

fn text_frames(
    text: &str,
    piece: usize,
    finish_reason: Option<&str>,
    reasoning: Option<&str>,
) -> Vec<Frame> {
    let mut out = Vec::new();
    if let Some(r) = reasoning {
        out.push(Frame::now(frame(
            serde_json::json!({"role": "assistant", "reasoning_content": r}),
            None,
        )));
    }
    let chars: Vec<char> = text.chars().collect();
    for (i, chunk) in chars.chunks(piece.max(1)).enumerate() {
        let piece: String = chunk.iter().collect();
        let mut delta = serde_json::json!({"content": piece});
        if i == 0 {
            delta["role"] = serde_json::json!("assistant");
        }
        out.push(Frame::now(frame(delta, None)));
    }
    out.push(Frame::now(frame(serde_json::json!({}), finish_reason)));
    out.push(Frame::now(usage_frame(5, 20)));
    out
}

/// Text frames without the finish + usage tail (the partial stream that a
/// mid-reply drop throws away).
fn partial_frames(text: &str, piece: usize) -> Vec<Frame> {
    let mut frames = text_frames(text, piece, None, None);
    frames.truncate(frames.len() - 2);
    frames
}

fn tool_call_frames(name: &str, fragments: &[&str], preamble: &str) -> Vec<Frame> {
    let mut out = Vec::new();
    if !preamble.is_empty() {
        out.extend(partial_frames(preamble, 6));
    }
    out.push(Frame::now(frame(
        serde_json::json!({"tool_calls": [{
            "index": 0, "id": "call_1", "type": "function",
            "function": {"name": name, "arguments": ""}}]}),
        None,
    )));
    for fragment in fragments {
        out.push(Frame::now(frame(
            serde_json::json!({"tool_calls": [{
                "index": 0, "function": {"arguments": fragment}}]}),
            None,
        )));
    }
    out.push(Frame::now(frame(serde_json::json!({}), Some("tool_calls"))));
    out.push(Frame::now(usage_frame(5, 20)));
    out
}

// ── Turn harness ──────────────────────────────────────────────────────

/// One isolated config dir for the whole test binary.
fn ensure_config() {
    static ONCE: Once = Once::new();
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    ONCE.call_once(|| {
        let dir = DIR.get_or_init(|| tempfile::tempdir().unwrap());
        config::set_config_dir(dir.path().to_str().unwrap());
    });
}

async fn run_turn(
    base: &str,
    stream: bool,
    llm_timeout: u64,
    preserve_reasoning: bool,
    confirmation: llm_client::ToolConfirmation,
) -> Vec<llm_client::LlmEvent> {
    ensure_config();
    let ctx = Arc::new(tools::ToolContext::new());
    let (event_tx, mut rx) = mpsc::unbounded_channel();
    let (_confirm_tx, confirm_rx) = mpsc::unbounded_channel();
    let cancel = Arc::new(AtomicBool::new(false));
    llm_client::chat(
        base,
        "key",
        "fake-model",
        vec![ChatMessage::new("user", Some(serde_json::json!("hi")))],
        confirmation,
        "",
        preserve_reasoning,
        llm_timeout,
        4,
        "off",
        stream,
        event_tx,
        confirm_rx,
        cancel,
        ctx,
    )
    .await;
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    events
}

fn deltas(events: &[llm_client::LlmEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            llm_client::LlmEvent::Delta { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn reasoning_deltas(events: &[llm_client::LlmEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            llm_client::LlmEvent::ReasoningDelta { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn final_event(events: &[llm_client::LlmEvent]) -> Option<&llm_client::LlmEvent> {
    events
        .iter()
        .rev()
        .find(|e| matches!(e, llm_client::LlmEvent::FinalResponse { .. }))
}

fn final_content(events: &[llm_client::LlmEvent]) -> Option<String> {
    match final_event(events) {
        Some(llm_client::LlmEvent::FinalResponse { content, .. }) => Some(content.clone()),
        _ => None,
    }
}

fn error_events(events: &[llm_client::LlmEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            llm_client::LlmEvent::Error { kind, message } => {
                Some((kind.clone(), message.clone()))
            }
            _ => None,
        })
        .collect()
}

fn stream_resets(events: &[llm_client::LlmEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, llm_client::LlmEvent::StreamReset { .. }))
        .count()
}

fn retrying_reasons(events: &[llm_client::LlmEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            llm_client::LlmEvent::Retrying { reason, .. } => reason.clone(),
            _ => None,
        })
        .collect()
}

fn events_contain_delta(events: &[llm_client::LlmEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, llm_client::LlmEvent::Delta { .. }))
}

// ── Tests ─────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn stream_text_end_to_end() {
    let stub = spawn_stub(vec![Plan::Sse {
        frames: text_frames(
            "Hello streaming world, nice to meet you.",
            6,
            Some("stop"),
            None,
        ),
        drop_after: false,
    }]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    let text = "Hello streaming world, nice to meet you.";
    assert_eq!(deltas(&events).concat(), text);
    match final_event(&events) {
        Some(llm_client::LlmEvent::FinalResponse { content, message, usage, .. }) => {
            assert_eq!(content, text);
            assert_eq!(message.as_ref().unwrap().content, Some(serde_json::json!(text)));
            assert_eq!(
                (usage.prompt_tokens, usage.completion_tokens, usage.total_tokens),
                (5, 20, 25)
            );
        }
        other => panic!("expected final_response, got {other:?}"),
    }
    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["stream"], serde_json::json!(true));
    assert_eq!(
        requests[0]["stream_options"],
        serde_json::json!({"include_usage": true})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deltas_are_coalesced_not_per_chunk() {
    // 60 six-character chunks: far fewer than 60 delta events reach the UI.
    let text = "abcdef".repeat(60);
    let stub = spawn_stub(vec![Plan::Sse {
        frames: text_frames(&text, 6, Some("stop"), None),
        drop_after: false,
    }]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty());
    let ds = deltas(&events);
    assert_eq!(ds.concat(), text);
    assert!(ds.len() < 60, "expected coalescing, got {} deltas", ds.len());
    // The last one is the final flush; every earlier one stays near the throttle.
    for d in &ds[..ds.len() - 1] {
        assert!(d.len() <= 64 + 6, "coalesced delta too large: {}", d.len());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_tool_call_fragments_assemble() {
    let stub = spawn_stub(vec![
        Plan::Sse {
            frames: tool_call_frames("read_file", &["{\"path\": \"mi", "ssing.txt\"}"], "Checking the file. "),
            drop_after: false,
        },
        Plan::Sse {
            frames: text_frames("Done.", 6, Some("stop"), None),
            drop_after: false,
        },
    ]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::All,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(final_content(&events).as_deref(), Some("Done."));
    let calls: Vec<&ChatMessage> = events
        .iter()
        .filter_map(|e| match e {
            llm_client::LlmEvent::AssistantToolCalls { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1);
    let tc = &calls[0].tool_calls[0];
    assert_eq!(tc.id, "call_1");
    assert_eq!(tc.function.name, "read_file");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&tc.function.arguments).unwrap(),
        serde_json::json!({"path": "missing.txt"})
    );
    let requests: Vec<&serde_json::Value> = events
        .iter()
        .filter_map(|e| match e {
            llm_client::LlmEvent::ToolRequest { args, .. } => Some(args),
            _ => None,
        })
        .collect();
    assert_eq!(requests[0], &serde_json::json!({"path": "missing.txt"}));
    // The preamble streamed as live text before the tool cards.
    assert!(deltas(&events).concat().starts_with("Checking the file. "));
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_stream_drop_resets_and_retries_once() {
    let partial = "This first attempt will be thrown away. ".repeat(3); // > flush threshold
    let stub = spawn_stub(vec![
        Plan::Sse {
            frames: partial_frames(&partial, 6),
            drop_after: true,
        },
        Plan::Sse {
            frames: text_frames("The retry answer.", 6, Some("stop"), None),
            drop_after: false,
        },
    ]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(stream_resets(&events), 1);
    let reset_at = events
        .iter()
        .position(|e| matches!(e, llm_client::LlmEvent::StreamReset { .. }))
        .unwrap();
    let shown: String = deltas(&events[..reset_at]).concat();
    assert!(partial.starts_with(&shown), "+{shown}+ not a prefix of the partial");
    assert!(shown.len() >= 64, "expected shown partial text, got {}", shown.len());
    assert_eq!(final_content(&events).as_deref(), Some("The retry answer."));
    assert_eq!(deltas(&events[reset_at..]).concat(), "The retry answer.");
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn second_mid_stream_drop_reports_interrupted() {
    let partial = "partial answer that will vanish. ".repeat(3);
    let stub = spawn_stub(vec![
        Plan::Sse {
            frames: partial_frames(&partial, 6),
            drop_after: true,
        },
        Plan::Sse {
            frames: partial_frames(&partial, 6),
            drop_after: true,
        },
    ]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    let errors = error_events(&events);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, llm_client::ERROR_KIND_STREAM_INTERRUPTED);
    assert!(final_event(&events).is_none());
    assert_eq!(stream_resets(&events), 1);
    assert!(deltas(&events).concat().contains("partial answer"));
}

#[tokio::test(flavor = "multi_thread")]
async fn pre_delta_drop_is_an_invisible_retry() {
    // The stream drops with zero chunks sent: nothing was displayed, so the
    // ordinary transport retry ladder handles it like a batch failure and the
    // user never sees a stream_reset.
    let stub = spawn_stub(vec![
        Plan::Sse {
            frames: vec![],
            drop_after: true,
        },
        Plan::Sse {
            frames: text_frames("Recovered after an invisible retry.", 6, Some("stop"), None),
            drop_after: false,
        },
    ]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(
        error_events(&events).is_empty(),
        "{:?}",
        error_events(&events)
    );
    assert_eq!(stream_resets(&events), 0);
    assert_eq!(
        final_content(&events).as_deref(),
        Some("Recovered after an invisible retry.")
    );
    assert!(
        !retrying_reasons(&events).is_empty(),
        "expected a retrying notice, got {events:?}"
    );
    assert_eq!(stub.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn endpoint_rejecting_stream_options_is_retried_without_it() {
    let stub = spawn_stub(vec![
        Plan::RejectIfStreamOptions,
        Plan::Sse {
            frames: text_frames("Still streams.", 6, Some("stop"), None),
            drop_after: false,
        },
    ]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(final_content(&events).as_deref(), Some("Still streams."));
    let requests = stub.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(
        requests[0]["stream_options"],
        serde_json::json!({"include_usage": true})
    );
    assert!(requests[1].get("stream_options").is_none());
    assert_eq!(requests[1]["stream"], serde_json::json!(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn reasoning_streams_as_its_own_deltas() {
    let stub = spawn_stub(vec![Plan::Sse {
        frames: text_frames("Answer.", 6, Some("stop"), Some("thinking out loud ")),
        drop_after: false,
    }]);

    let events = run_turn(
        &stub.base,
        true,
        30,
        true,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(deltas(&events).concat(), "Answer.");
    assert_eq!(reasoning_deltas(&events).concat(), "thinking out loud ");
    match final_event(&events) {
        Some(llm_client::LlmEvent::FinalResponse { message, .. }) => {
            assert_eq!(
                message.as_ref().unwrap().reasoning_content,
                Some(serde_json::json!("thinking out loud "))
            );
        }
        other => panic!("expected final_response, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_mode_is_unchanged() {
    let stub = spawn_stub(vec![Plan::Json {
        status: 200,
        body: serde_json::json!({
            "id": "chatcmpl-1", "object": "chat.completion", "created": 1700000000,
            "model": "fake-model",
            "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "Batch answer."}}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 20, "total_tokens": 25},
        }),
    }]);

    let events = run_turn(
        &stub.base,
        false,
        30,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(final_content(&events).as_deref(), Some("Batch answer."));
    assert!(!events_contain_delta(&events));
    assert_eq!(stream_resets(&events), 0);
    let requests = stub.requests();
    assert!(requests[0].get("stream").is_none() || requests[0]["stream"] == serde_json::json!(false));
    assert!(requests[0].get("stream_options").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_mid_stream_ends_the_turn() {
    // Frames arrive slowly enough that Stop is seen after the first delta: the
    // turn must end quietly — no stream_reset, no stream_interrupted error.
    let frames: Vec<Frame> = text_frames(&"A long answer ".repeat(20), 6, Some("stop"), None)
        .into_iter()
        .map(|f| Frame::after(40, f.data))
        .collect();
    let stub = spawn_stub(vec![Plan::Sse {
        frames,
        drop_after: false,
    }]);

    ensure_config();
    let ctx = Arc::new(tools::ToolContext::new());
    let (event_tx, mut rx) = mpsc::unbounded_channel();
    let (_confirm_tx, confirm_rx) = mpsc::unbounded_channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_watch = cancel.clone();
    let base = stub.base.clone();
    let turn = tokio::spawn(async move {
        llm_client::chat(
            &base,
            "key",
            "fake-model",
            vec![ChatMessage::new("user", Some(serde_json::json!("hi")))],
            llm_client::ToolConfirmation::None,
            "",
            false,
            30,
            4,
            "off",
            true,
            event_tx,
            confirm_rx,
            cancel,
            ctx,
        )
        .await;
    });

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        if matches!(ev, llm_client::LlmEvent::Delta { .. }) {
            cancel_watch.store(true, Ordering::Relaxed);
        }
        events.push(ev);
    }
    turn.await.unwrap();

    assert!(events_contain_delta(&events), "expected a delta before Stop");
    assert_eq!(stream_resets(&events), 0, "{events:?}");
    let errors = error_events(&events);
    assert!(
        !errors.iter().any(|(k, _)| k == llm_client::ERROR_KIND_STREAM_INTERRUPTED),
        "{errors:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn long_stream_does_not_hit_a_total_deadline() {
    // Total stream time (~2 s) exceeds llm_timeout (1 s) while every gap
    // between chunks is well under it: `llm_timeout` bounds the silence
    // between chunks, never the total — Python spec, "Request shape".
    let mut frames = Vec::new();
    for (i, part) in ["slow ", "steady ", "stream ", "still ", "here."].iter().enumerate() {
        let _ = i;
        let delta = serde_json::json!({"content": part});
        frames.push(Frame::after(400, frame(delta, None)));
    }
    frames.push(Frame::now(frame(serde_json::json!({}), Some("stop"))));
    frames.push(Frame::now(usage_frame(5, 20)));
    let stub = spawn_stub(vec![Plan::Sse {
        frames,
        drop_after: false,
    }]);

    let events = run_turn(
        &stub.base,
        true,
        1,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(stream_resets(&events), 0, "{events:?}");
    assert!(retrying_reasons(&events).is_empty(), "{events:?}");
    assert_eq!(
        final_content(&events).as_deref(),
        Some("slow steady stream still here.")
    );
    assert_eq!(stub.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stream_gap_longer_than_timeout_is_a_mid_reply_drop() {
    // After a delta has been shown, a silence longer than llm_timeout is the
    // mid-reply drop path: stream_reset, one retry, then the retry's answer.
    let mut frames = partial_frames(
        "partial text that reaches the flush threshold, which needs more than sixty-four characters. ",
        6,
    );
    frames.push(Frame::after(
        1500,
        frame(serde_json::json!({"content": "too late"}), None),
    ));
    let stub = spawn_stub(vec![
        Plan::Sse {
            frames,
            drop_after: false,
        },
        Plan::Sse {
            frames: text_frames("Retry after the gap.", 6, Some("stop"), None),
            drop_after: false,
        },
    ]);

    let events = run_turn(
        &stub.base,
        true,
        1,
        false,
        llm_client::ToolConfirmation::None,
    )
    .await;

    assert!(error_events(&events).is_empty(), "{:?}", error_events(&events));
    assert_eq!(stream_resets(&events), 1, "{events:?}");
    assert_eq!(final_content(&events).as_deref(), Some("Retry after the gap."));
    assert_eq!(stub.requests().len(), 2);
}
