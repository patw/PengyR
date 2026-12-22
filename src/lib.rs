//! Pengy core library — C FFI for Qt6 GUI
//!
//! The C++ Qt6 GUI creates a QThread that calls pengy_llm_chat().
//! Events are reported via callback. Tool confirmations block
//! on a condition variable that the Qt main thread signals.

pub mod about;
pub mod attachments;
pub mod chat_manager;
pub mod chat_search;
pub mod chat_title;
pub mod config;
pub mod context_recovery;
pub mod context_pressure;
pub mod context_windows;
pub mod image_utils;
pub mod image_capabilities;
pub mod llm_client;
pub mod model_cache;
pub mod stream_markdown;
pub mod task_manager;
pub mod text_attach;
pub mod tool_args;
pub mod tools;

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::{Arc, OnceLock};

// ── Global tokio runtime ──────────────────────────────────────────

static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn rt() -> &'static tokio::runtime::Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

// ── Helper: C string → Rust string ────────────────────────────────

unsafe fn cstr(s: *const c_char) -> String {
    if s.is_null() {
        String::new()
    } else {
        CStr::from_ptr(s).to_string_lossy().into_owned()
    }
}

fn to_c(s: &str) -> *mut c_char {
    CString::new(s).unwrap_or_default().into_raw()
}

// ── Config ────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn pengy_config_load() -> *mut c_char {
    to_c(&serde_json::to_string(&config::load_config()).unwrap_or_default())
}

#[no_mangle]
pub extern "C" fn pengy_config_save(json: *const c_char) -> bool {
    let s = unsafe { cstr(json) };
    serde_json::from_str::<config::Config>(&s)
        .map(|c| config::save_config(&c).is_ok())
        .unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn pengy_config_render(template: *const c_char) -> *mut c_char {
    to_c(&config::render_system_message(&unsafe { cstr(template) }))
}

// ── About ─────────────────────────────────────────────────────────

/// Return the About tab payload (version, links, blurbs) as a JSON object.
#[no_mangle]
pub extern "C" fn pengy_about_json() -> *mut c_char {
    to_c(&serde_json::to_string(&about::about_info("Rust")).unwrap_or_default())
}

// ── Model cache ──────────────────────────────────────────────────

/// Return the cached model list for *base_url* as a JSON array string.
/// Empty array `[]` if there is no cache or the endpoint does not match.
#[no_mangle]
pub extern "C" fn pengy_models_cached_for(base_url: *const c_char) -> *mut c_char {
    let models = model_cache::cached_models_for(&unsafe { cstr(base_url) });
    to_c(&serde_json::to_string(&models).unwrap_or_default())
}

/// Persist *models_json* (a JSON array of strings) as the cache for *base_url*.
#[no_mangle]
pub extern "C" fn pengy_models_cache_save(
    base_url: *const c_char,
    models_json: *const c_char,
) -> bool {
    let models: Vec<String> =
        serde_json::from_str(&unsafe { cstr(models_json) }).unwrap_or_default();
    model_cache::save_model_cache(&unsafe { cstr(base_url) }, &models).is_ok()
}

// ── Chats ─────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn pengy_chats_load() -> *mut c_char {
    to_c(&serde_json::to_string(&chat_manager::load_chats()).unwrap_or_default())
}

/// Sidebar summaries only (id, title, created_at, msg_count, preview).
///
/// `pengy_chats_load` serialises every message of every chat across the FFI
/// boundary just to draw a list of titles; this sends a few hundred bytes per
/// chat instead.
#[no_mangle]
pub extern "C" fn pengy_chat_index_load() -> *mut c_char {
    to_c(&serde_json::to_string(&chat_manager::load_index()).unwrap_or_default())
}

#[no_mangle]
pub extern "C" fn pengy_chat_create(title: *const c_char) -> *mut c_char {
    let t = unsafe { cstr(title) };
    match chat_manager::create_chat(if t.is_empty() { "New Chat" } else { &t }) {
        Ok(c) => to_c(&serde_json::to_string(&c).unwrap_or_default()),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn pengy_chat_delete(id: *const c_char) -> bool {
    chat_manager::delete_chat(&unsafe { cstr(id) }).is_ok()
}

#[no_mangle]
pub extern "C" fn pengy_chat_save(json: *const c_char) -> bool {
    serde_json::from_str::<chat_manager::Chat>(&unsafe { cstr(json) })
        .map(|c| chat_manager::save_chat(&c).is_ok())
        .unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn pengy_chat_get(id: *const c_char) -> *mut c_char {
    match chat_manager::get_chat(&unsafe { cstr(id) }) {
        Some(c) => to_c(&serde_json::to_string(&c).unwrap_or_default()),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn pengy_clean_messages(json: *const c_char) -> *mut c_char {
    let msgs: Vec<chat_manager::ChatMessage> =
        serde_json::from_str(&unsafe { cstr(json) }).unwrap_or_default();
    to_c(
        &serde_json::to_string(&chat_manager::clean_dangling_tool_calls(&msgs)).unwrap_or_default(),
    )
}

/// Context-pruning "undo": pop the last raw message. See
/// `chat_manager::redact_last_message`. Safe to call repeatedly down to an
/// empty list.
#[no_mangle]
pub extern "C" fn pengy_messages_redact_last(json: *const c_char) -> *mut c_char {
    let msgs: Vec<chat_manager::ChatMessage> =
        serde_json::from_str(&unsafe { cstr(json) }).unwrap_or_default();
    to_c(&serde_json::to_string(&chat_manager::redact_last_message(&msgs)).unwrap_or_default())
}

/// Accumulate one turn's token usage into the chat's running total and
/// return the updated `Chat` JSON (so the GUI can both persist it via
/// `pengy_chat_save` and read `chat.usage` back for display). See
/// `chat_manager::add_usage`.
#[no_mangle]
pub extern "C" fn pengy_chat_add_usage(
    chat_json: *const c_char,
    usage_json: *const c_char,
) -> *mut c_char {
    let mut chat: chat_manager::Chat = match serde_json::from_str(&unsafe { cstr(chat_json) }) {
        Ok(c) => c,
        Err(_) => return std::ptr::null_mut(),
    };
    let usage: llm_client::Usage = match serde_json::from_str(&unsafe { cstr(usage_json) }) {
        Ok(u) => u,
        Err(_) => return std::ptr::null_mut(),
    };
    chat_manager::add_usage(&mut chat, &usage);
    to_c(&serde_json::to_string(&chat).unwrap_or_default())
}

// ── Chat titles (Edit Chat / Bulk Rename) ─────────────────────────

fn title_result(result: Result<String, chat_title::TitleError>) -> *mut c_char {
    let json = match result {
        Ok(title) => serde_json::json!({"title": title}),
        Err(chat_title::TitleError::Unusable(m)) => serde_json::json!({"error": m, "unusable": true}),
        Err(chat_title::TitleError::Failed(m)) => serde_json::json!({"error": m, "unusable": false}),
    };
    to_c(&json.to_string())
}

/// Generate a title for `chat_json` (the caller's live copy, e.g. an open tab)
/// with the saved default model.  Blocks for the request: call it off the UI
/// thread.  Returns `{"title": ...}` or `{"error": ..., "unusable": bool}`;
/// `unusable` means nothing to name the chat from / an empty reply, not an
/// endpoint failure.
#[no_mangle]
pub extern "C" fn pengy_title_generate(chat_json: *const c_char) -> *mut c_char {
    let chat: chat_manager::Chat = match serde_json::from_str(&unsafe { cstr(chat_json) }) {
        Ok(c) => c,
        Err(e) => return title_result(Err(chat_title::TitleError::Unusable(e.to_string()))),
    };
    let config = config::load_config();
    title_result(rt().block_on(chat_title::generate_title(&config, &chat)))
}

/// Bulk Rename's per-chat step, done entirely on the Rust side so a huge chat
/// never crosses the FFI boundary: load `chat_id`, skip it unless its
/// `title_source` wants renaming (`redo` as in `bulk_rename_targets`), generate
/// a title and write it with `set_chat_title(.., "model")`.  Blocks; call off
/// the UI thread.  Returns `{"status": "renamed"|"unchanged"|"kept"|"skipped"
/// |"failed", "title"?, "error"?}`.
#[no_mangle]
pub extern "C" fn pengy_title_bulk_step(chat_id: *const c_char, redo: bool) -> *mut c_char {
    let id = unsafe { cstr(chat_id) };
    let Some(chat) = chat_manager::get_chat(&id) else {
        return to_c(&serde_json::json!({"status": "skipped"}).to_string());
    };
    if !chat_title::wants_rename(chat.title_source.as_deref(), redo) {
        return to_c(&serde_json::json!({"status": "kept"}).to_string());
    }
    let config = config::load_config();
    let result = rt().block_on(chat_title::generate_title(&config, &chat));
    let old_title = chat.title.clone();
    drop(chat); // some chats are hundreds of MB; don't hold two at once
    let json = match result {
        Err(chat_title::TitleError::Unusable(_)) => serde_json::json!({"status": "skipped"}),
        Err(chat_title::TitleError::Failed(m)) => serde_json::json!({"status": "failed", "error": m}),
        // Written (and marked) even when unchanged, so the next run skips it.
        Ok(title) => match chat_manager::set_chat_title(&id, &title, Some(chat_manager::TITLE_SOURCE_MODEL)) {
            Ok(true) if title == old_title => serde_json::json!({"status": "unchanged", "title": title}),
            Ok(true) => serde_json::json!({"status": "renamed", "title": title}),
            Ok(false) => serde_json::json!({"status": "skipped"}),
            Err(e) => serde_json::json!({"status": "failed", "error": e.to_string()}),
        },
    };
    to_c(&json.to_string())
}

/// JSON array of chat IDs a Bulk Rename run would visit (see
/// `chat_title::bulk_rename_targets`).
#[no_mangle]
pub extern "C" fn pengy_title_bulk_targets(redo: bool) -> *mut c_char {
    to_c(&serde_json::to_string(&chat_title::bulk_rename_targets(redo)).unwrap_or_default())
}

// ── Chat search ───────────────────────────────────────────────────

/// Receives one chat-search event as JSON (see `chat_search::SearchEvent`);
/// returning false cancels the search before the next chat file.
pub type SearchEventFn = extern "C" fn(event_json: *const c_char, userdata: *mut c_void) -> bool;

/// Search chat history (see `chat_search::search_chats`), calling `on_event`
/// on this thread for every event, `done` last.  Blocking: call off the UI
/// thread.  `limit` 0 means the default (`chat_search::MAX_RESULTS`).
#[no_mangle]
pub extern "C" fn pengy_search_chats(
    query: *const c_char,
    limit: usize,
    on_event: SearchEventFn,
    userdata: *mut c_void,
) {
    let query = unsafe { cstr(query) };
    let limit = if limit == 0 { chat_search::MAX_RESULTS } else { limit };
    let keep_going = std::cell::Cell::new(true);
    let cancelled = || !keep_going.get();
    chat_search::search_chats(&query, limit, &cancelled, &mut |event| {
        let json = CString::new(serde_json::to_string(&event).unwrap_or_default()).unwrap_or_default();
        if !on_event(json.as_ptr(), userdata) {
            keep_going.set(false);
        }
    });
}

// ── Tasks ─────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn pengy_tasks_load() -> *mut c_char {
    to_c(&serde_json::to_string(&task_manager::load_tasks()).unwrap_or_default())
}

#[no_mangle]
pub extern "C" fn pengy_tasks_save(json: *const c_char) -> bool {
    let tasks: Vec<task_manager::Task> =
        serde_json::from_str(&unsafe { cstr(json) }).unwrap_or_default();
    task_manager::save_tasks(&tasks).is_ok()
}

#[no_mangle]
pub extern "C" fn pengy_task_create(
    title: *const c_char,
    template_str: *const c_char,
) -> *mut c_char {
    match task_manager::create_task(&unsafe { cstr(title) }, &unsafe { cstr(template_str) }) {
        Ok(t) => to_c(&serde_json::to_string(&t).unwrap_or_default()),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn pengy_task_update(
    id: *const c_char,
    title: *const c_char,
    template_str: *const c_char,
) -> *mut c_char {
    match task_manager::update_task(&unsafe { cstr(id) }, &unsafe { cstr(title) }, &unsafe {
        cstr(template_str)
    }) {
        Ok(Some(t)) => to_c(&serde_json::to_string(&t).unwrap_or_default()),
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn pengy_task_delete(id: *const c_char) -> bool {
    task_manager::delete_task(&unsafe { cstr(id) }).is_ok()
}

#[no_mangle]
pub extern "C" fn pengy_task_placeholders(template_str: *const c_char) -> *mut c_char {
    to_c(
        &serde_json::to_string(&task_manager::extract_placeholders(&unsafe {
            cstr(template_str)
        }))
        .unwrap_or_default(),
    )
}

#[no_mangle]
pub extern "C" fn pengy_task_render(
    template_str: *const c_char,
    values_json: *const c_char,
) -> *mut c_char {
    let values: std::collections::HashMap<String, String> =
        serde_json::from_str(&unsafe { cstr(values_json) }).unwrap_or_default();
    to_c(&task_manager::render_template(
        &unsafe { cstr(template_str) },
        &values,
    ))
}

// ── Tools ─────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn pengy_tool_is_readonly(name: *const c_char) -> bool {
    tools::is_readonly_tool(&unsafe { cstr(name) })
}

#[no_mangle]
pub extern "C" fn pengy_tool_set_user_agent(ua: *const c_char) {
    *tools::USER_AGENT.lock().unwrap() = unsafe { cstr(ua) };
}

#[no_mangle]
pub extern "C" fn pengy_tool_set_timeout(secs: u64) {
    *tools::TOOL_TIMEOUT.lock().unwrap() = secs;
}

#[no_mangle]
pub extern "C" fn pengy_tool_set_download_max_mb(mb: u64) {
    *tools::DOWNLOAD_MAX_MB.lock().unwrap() = mb;
}

#[no_mangle]
pub extern "C" fn pengy_tool_set_output_max_chars(chars: usize) {
    *tools::TOOL_OUTPUT_MAX_CHARS.lock().unwrap() = chars;
}

#[no_mangle]
pub extern "C" fn pengy_tool_set_image_limits(max_dimension: u32, max_mb: f64, quality: u8) {
    *tools::IMAGE_MAX_DIMENSION.lock().unwrap() = max_dimension;
    *tools::IMAGE_MAX_MB.lock().unwrap() = max_mb;
    *tools::IMAGE_QUALITY.lock().unwrap() = quality;
}

// ── LLM Chat ──────────────────────────────────────────────────────
//
// Called from a QThread. Blocks until the conversation ends.
// Events are sent via `on_event` callback.
// Tool confirmations use a shared CondVar: the thread sets
// `confirm_state` to Pending(1) and waits; the Qt main thread
// sets it to Confirmed(2, yolo) or Declined(0).

pub type EventFn = extern "C" fn(event_json: *const c_char, userdata: *mut c_void);

/// Shared confirmation state between QThread and Qt main thread.
#[repr(C)]
pub struct ConfirmState {
    /// 0 = idle, 1 = pending, 2 = confirmed, 3 = declined
    pub status: i32,
    pub yolo_turn: bool,
}

/// Shared sudo password state between QThread and Qt main thread.
#[repr(C)]
pub struct SudoState {
    /// 0 = idle, 1 = pending, 2 = provided, 3 = cancelled
    pub status: i32,
    pub password: [u8; 256],
    /// Host the prompt is for, NUL-terminated; empty = the local machine.
    /// Written by the worker before it sets status=1.
    pub host: [u8; 256],
}

/// Shared question state between QThread and Qt main thread.
///
/// When the LLM asks a question, the worker sets status=1 and writes the
/// questions JSON.  The Qt main thread polls, shows a dialog, writes the
/// answers JSON and sets status=2 (answered) or 3 (cancelled).
#[repr(C)]
pub struct QuestionState {
    /// 0 = idle, 1 = pending, 2 = answered, 3 = cancelled
    pub status: i32,
    /// JSON-serialised questions array, NUL-terminated.
    pub questions_json: [u8; 16384],
    /// JSON-serialised answers array (list of strings), NUL-terminated.
    pub answers_json: [u8; 4096],
}

#[no_mangle]
pub extern "C" fn pengy_llm_chat_run(
    base_url: *const c_char,
    api_key: *const c_char,
    model: *const c_char,
    messages_json: *const c_char,
    tool_confirmation: *const c_char,
    reasoning_effort: *const c_char,
    preserve_reasoning: bool,
    stream: bool,
    confirm_state: *mut ConfirmState,
    sudo_state: *mut SudoState,
    question_state: *mut QuestionState,
    on_event: Option<EventFn>,
    userdata: *mut c_void,
    run: *mut Arc<tools::ToolContext>,
) -> bool {
    let bu = unsafe { cstr(base_url) };
    let ak = unsafe { cstr(api_key) };
    let md = unsafe { cstr(model) };
    let ms = unsafe { cstr(messages_json) };
    let tc_str = unsafe { cstr(tool_confirmation) };
    let re_str = unsafe { cstr(reasoning_effort) };

    let messages: Vec<chat_manager::ChatMessage> = serde_json::from_str(&ms).unwrap_or_default();
    let tc_mode = llm_client::ToolConfirmation::from_str(&tc_str);

    // Per-run tool context: either the handle the GUI created (so cancel can
    // target this run's subprocesses) or a fresh one if none was supplied.
    let tool_ctx: Arc<tools::ToolContext> = if run.is_null() {
        Arc::new(tools::ToolContext::new())
    } else {
        unsafe { (*run).clone() }
    };

    // Wire up a per-run sudo password provider if a SudoState pointer was given.
    // Scoped to this run's ToolContext so concurrent tabs never clobber one
    // another's provider or cached password.
    if !sudo_state.is_null() {
        let sudo_ptr = sudo_state as usize; // safe to send across threads
        let sudo_cancelled = tool_ctx.cancelled.clone();
        tool_ctx.set_sudo_provider(Some(Box::new(move |host: Option<&str>| {
            let state = sudo_ptr as *mut SudoState;
            unsafe {
                // Host names are validated ssh destinations (plain ASCII);
                // truncation only affects the prompt text.
                let bytes = host.unwrap_or("").as_bytes();
                let len = bytes.len().min((*state).host.len() - 1);
                let buf = &mut (*state).host;
                buf[..len].copy_from_slice(&bytes[..len]);
                buf[len] = 0;
                std::ptr::write_volatile(&mut (*state).status, 1);
            } // pending
              // Busy-wait for Qt main thread to respond
            loop {
                // Stop must release the blocking provider even if the GUI is
                // closing or no one can answer the prompt any more.
                if sudo_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    unsafe { std::ptr::write_volatile(&mut (*state).status, 0) };
                    return None;
                }
                let status = unsafe { std::ptr::read_volatile(&(*state).status) };
                if status == 2 {
                    // Password provided — read from the buffer
                    let bytes = unsafe { &(*state).password };
                    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    let pw = String::from_utf8_lossy(&bytes[..len]).into_owned();
                    unsafe {
                        std::ptr::write_volatile(&mut (*state).status, 0);
                    } // reset
                    return Some(pw);
                }
                if status == 3 {
                    // Cancelled
                    unsafe {
                        std::ptr::write_volatile(&mut (*state).status, 0);
                    } // reset
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        })));
    }

    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
    let (confirm_tx, confirm_rx) = tokio::sync::mpsc::unbounded_channel();

    let cancel = tool_ctx.cancelled.clone();
    let cancel2 = tool_ctx.cancelled.clone();
    let ctx_for_task = tool_ctx.clone();
    let ts_mode = config::load_config().timestamps_in_provider_view;
    let mut task_handle = Some(rt().spawn(async move {
        llm_client::chat(
            &bu,
            &ak,
            &md,
            messages,
            tc_mode,
            &re_str,
            preserve_reasoning,
            config::load_config().llm_timeout,
            config::load_config().attachment_context_keep_turns,
            &ts_mode,
            stream,
            event_tx,
            confirm_rx,
            cancel2,
            ctx_for_task,
        )
        .await;
    }));

    let result = 'outer: loop {
        match event_rx.blocking_recv() {
            Some(event) => {
                // Send event to C++ callback
                if let Some(ref cb) = on_event {
                    let json = serde_json::to_string(&event).unwrap_or_default();
                    if let Ok(cjson) = CString::new(json) {
                        cb(cjson.as_ptr(), userdata);
                    }
                }

                match &event {
                    llm_client::LlmEvent::ToolRequest { name, .. } => {
                        // Check if we need user confirmation
                        let needs_confirm = tc_mode != llm_client::ToolConfirmation::All
                            && !(tc_mode == llm_client::ToolConfirmation::Safe
                                && tools::is_readonly_tool(name));

                        if needs_confirm && !confirm_state.is_null() {
                            // Signal the Qt thread: "we need confirmation"
                            unsafe {
                                std::ptr::write_volatile(&mut (*confirm_state).status, 1);
                            }
                            // Busy-wait for Qt to respond (runs on QThread, not main thread)
                            loop {
                                let status =
                                    unsafe { std::ptr::read_volatile(&(*confirm_state).status) };
                                if status == 2 || status == 3 {
                                    break;
                                }
                                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                    let _ = confirm_tx.send(llm_client::Confirmation {
                                        tool_call_id: String::new(),
                                        confirmed: false,
                                        yolo_turn: false,
                                        answers: None,
                                        unavailable: false,
                                    });
                                    break 'outer false;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            let (confirmed, yolo) = unsafe {
                                let status = std::ptr::read_volatile(&(*confirm_state).status);
                                (status == 2, (*confirm_state).yolo_turn)
                            };
                            unsafe {
                                std::ptr::write_volatile(&mut (*confirm_state).status, 0);
                            }
                            let _ = confirm_tx.send(llm_client::Confirmation {
                                tool_call_id: String::new(),
                                confirmed,
                                yolo_turn: yolo,
                                answers: None,
                                unavailable: false,
                            });
                        }
                        // else: auto-confirmed or safe — the generator handles it
                    }
                    llm_client::LlmEvent::QuestionRequest {
                        questions,
                        tool_call_id,
                        ..
                    } => {
                        if !question_state.is_null() {
                            // Serialise questions into the shared buffer
                            let q_json = serde_json::to_string(questions).unwrap_or_default();
                            let q_bytes = q_json.as_bytes();
                            let q_len = q_bytes.len().min(16383);
                            unsafe {
                                let qs = &mut *question_state;
                                qs.questions_json[..q_len].copy_from_slice(&q_bytes[..q_len]);
                                qs.questions_json[q_len] = 0;
                                std::ptr::write_volatile(&mut qs.status, 1);
                            }
                            // Busy-wait for Qt main thread to respond
                            loop {
                                let status =
                                    unsafe { std::ptr::read_volatile(&(*question_state).status) };
                                if status == 2 || status == 3 {
                                    break;
                                }
                                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                    let _ = confirm_tx.send(llm_client::Confirmation {
                                        tool_call_id: tool_call_id.clone(),
                                        confirmed: false,
                                        yolo_turn: false,
                                        answers: None,
                                        unavailable: false,
                                    });
                                    break 'outer false;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            let (answered, answers_buf) = unsafe {
                                let qs = &*question_state;
                                let s = std::ptr::read_volatile(&qs.status);
                                (s == 2, qs.answers_json)
                            };
                            unsafe {
                                std::ptr::write_volatile(&mut (*question_state).status, 0);
                            }
                            let answers: Vec<String> = if answered {
                                let ans_str = String::from_utf8_lossy(&answers_buf)
                                    .trim_end_matches('\0')
                                    .to_string();
                                serde_json::from_str(&ans_str).unwrap_or_default()
                            } else {
                                vec![]
                            };
                            let _ = confirm_tx.send(llm_client::Confirmation {
                                tool_call_id: tool_call_id.clone(),
                                confirmed: answered,
                                yolo_turn: false,
                                answers: if answered { Some(answers) } else { None },
                                unavailable: false,
                            });
                        }
                    }
                    llm_client::LlmEvent::FinalResponse { .. } => {
                        break true;
                    }
                    // A failed turn is terminal for this run -- the error event
                    // has already been handed to the frontend above.  Breaking
                    // here stops the `None` arm below from following it with a
                    // "Chat ended unexpectedly" *final response*, which the GUI
                    // would append as a second, bogus assistant message right
                    // after the real error.
                    llm_client::LlmEvent::Error { .. } => {
                        break true;
                    }
                    _ => {}
                }
            }
            None => {
                // Channel closed without FinalResponse — task likely panicked.
                // Await the handle to get the panic message and forward it.
                let err_msg = if let Some(h) = task_handle.take() {
                    match rt().block_on(async { h.await }) {
                        Ok(()) => "Chat ended unexpectedly".to_string(),
                        Err(e) => format!("Internal error: {e}"),
                    }
                } else {
                    "Chat ended unexpectedly".to_string()
                };
                if let Some(ref cb) = on_event {
                    let event = llm_client::LlmEvent::FinalResponse {
                        content: err_msg,
                        message: None,
                        tokens_per_second: None,
                        usage: llm_client::Usage {
                            prompt_tokens: 0,
                            completion_tokens: 0,
                            total_tokens: 0,
                        },
                    };
                    let json = serde_json::to_string(&event).unwrap_or_default();
                    if let Ok(cjson) = CString::new(json) {
                        cb(cjson.as_ptr(), userdata);
                    }
                }
                break true;
            }
        }
    };

    // Clean up this run's sudo provider + cached password.
    tool_ctx.set_sudo_provider(None);

    result
}

#[no_mangle]
pub extern "C" fn pengy_run_set_recovery(run: *mut Arc<tools::ToolContext>, chat_id: *const c_char) {
    if run.is_null() { return; }
    let id = unsafe { cstr(chat_id) };
    let config = config::load_config();
    *unsafe { &*run }.recovery.lock().unwrap() = context_recovery::Options::configured(&config, &id);
}

/// Create a per-run tool context.  The GUI owns the handle for the lifetime of
/// a worker and passes it to `pengy_llm_chat_run` and `pengy_llm_cancel` so a
/// Stop only kills that run's subprocesses.  Free it with `pengy_run_free`.
#[no_mangle]
pub extern "C" fn pengy_run_new() -> *mut Arc<tools::ToolContext> {
    Box::into_raw(Box::new(Arc::new(tools::ToolContext::new())))
}

#[no_mangle]
pub extern "C" fn pengy_run_free(run: *mut Arc<tools::ToolContext>) {
    if !run.is_null() {
        drop(unsafe { Box::from_raw(run) });
    }
}

#[no_mangle]
pub extern "C" fn pengy_llm_cancel(run: *mut Arc<tools::ToolContext>) {
    if !run.is_null() {
        unsafe {
            let ctx = &*run;
            ctx.cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
            ctx.kill_all();
        }
    }
}

// ── Config dir override ──────────────────────────────────────────

#[no_mangle]
pub extern "C" fn pengy_config_set_dir(path: *const c_char) {
    let p = unsafe { cstr(path) };
    if !p.is_empty() {
        config::set_config_dir(&p);
    }
}

// ── Image preprocessing ──────────────────────────────────────────

/// Preprocess an image file for LLM vision API use.
/// Returns a JSON string: `{"bytes_base64":"...", "mime":"image/jpeg"}` or null on error.
/// Caller must free with `pengy_free()`.
#[no_mangle]
pub extern "C" fn pengy_image_preprocess(
    path: *const c_char,
    max_dimension: u32,
    max_mb: f64,
    quality: u8,
) -> *mut c_char {
    let p = unsafe { cstr(path) };
    let dim = if max_dimension == 0 {
        image_utils::DEFAULT_MAX_DIMENSION
    } else {
        max_dimension
    };
    let mb = if max_mb <= 0.0 {
        image_utils::DEFAULT_MAX_MB
    } else {
        max_mb
    };
    let q = if quality == 0 {
        image_utils::DEFAULT_QUALITY
    } else {
        quality
    };

    match image_utils::preprocess(std::path::Path::new(&p), dim, mb, q) {
        Ok(result) => {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD.encode(&result.bytes);
            let json = serde_json::json!({
                "bytes_base64": b64,
                "mime": result.mime,
            });
            to_c(&json.to_string())
        }
        Err(_) => std::ptr::null_mut(),
    }
}

// ── Attachments ───────────────────────────────────────────────────
#[no_mangle]
pub extern "C" fn pengy_attachment_import_image(path: *const c_char, name: *const c_char, max_dimension: u32, max_mb: f64, quality: u8) -> *mut c_char {
    let p = unsafe { cstr(path) }; let n = unsafe { cstr(name) };
    match attachments::import_image(std::path::Path::new(&p), &n, if max_dimension == 0 {4096} else {max_dimension}, if max_mb <= 0.0 {4.5} else {max_mb}, if quality == 0 {85} else {quality}) {
        Ok(reference) => to_c(&serde_json::to_string(&reference).unwrap_or_default()),
        // Keep the FFI result structured so the desktop client can explain an
        // import failure instead of presenting an opaque null-pointer error.
        Err(error) => to_c(&serde_json::json!({"error": error}).to_string()),
    }
}

#[no_mangle]
pub extern "C" fn pengy_attachment_data_url(ref_json: *const c_char, max_dimension: u32, max_mb: f64, quality: u8) -> *mut c_char {
    let raw = unsafe { cstr(ref_json) };
    let Ok(reference) = serde_json::from_str::<attachments::AttachmentRef>(&raw) else { return std::ptr::null_mut(); };
    match attachments::image_data_url(&reference, if max_dimension == 0 {4096} else {max_dimension}, if max_mb <= 0.0 {4.5} else {max_mb}, if quality == 0 {85} else {quality}) {
        Some(url) => to_c(&url), None => std::ptr::null_mut(),
    }
}



#[no_mangle]
pub extern "C" fn pengy_free(s: *mut c_char) {
    if !s.is_null() {
        unsafe {
            drop(CString::from_raw(s));
        }
    }
}
