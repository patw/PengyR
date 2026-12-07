//! Chat history management.
//!
//! Stores chat sessions as a JSON array at `~/.config/pengy/chats.json`.
//! Shared between the GUI and any future CLI/web frontends.

use crate::attachments::AttachmentRef;
use crate::llm_client::Usage;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;
use std::{fs, io};

const CHATS_FILE: &str = "chats.json";

/// A single chat session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub messages: Vec<ChatMessage>,
    pub created_at: String,
    /// Per-tab model override. `None` means "follow the global default".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Per-tab effort override. None follows global settings; Some("") omits
    /// the provider option explicitly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Throughput of the last final API response, never cumulative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_response_tokens_per_second: Option<f64>,
    /// Cumulative token usage across every turn in this chat (not just the
    /// last one). `None` until the first turn reports usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    /// Where the title came from: "model" (generated) or "user" (typed).
    /// `None` is the automatic first-message title. Bulk Rename only retitles
    /// `None` chats, so this must round-trip or a chat saved here would be
    /// retitled again (and a hand-picked title lost) by the next run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_source: Option<String>,
}

/// A message in a chat (OpenAI-compatible format).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_details: Option<serde_json::Value>,
    /// When this message was created, local time (see `now_ts`). Never sent
    /// to a provider as a field: `provider_messages()` clears it, and with
    /// `timestamps_in_provider_view != "off"` renders it as a
    /// `[YYYY-MM-DD HH:MM:SS] ` prefix on tool (and optionally user) message
    /// content instead. `None` for every message written before this field
    /// existed, and for frontends that have not learned to write it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
}

/// Local wall-clock time, `YYYY-MM-DDTHH:MM:SS`, matching `Chat::created_at`.
///
/// Display-only metadata: `provider_messages()` clears it before any request is
/// built, so it never reaches a provider and costs no tokens. Stored in the
/// chat file, not the transcript body, so an existing chat keeps its messages
/// and simply has no timestamps -- nothing to migrate and nothing to backfill.
pub fn now_ts() -> String {
    jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S").to_string()
}

impl ChatMessage {
    pub fn new(role: impl Into<String>, content: Option<serde_json::Value>) -> Self {
        Self {
            role: role.into(),
            content,
            attachments: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(serde_json::Value::String(content.into())),
            attachments: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

impl Chat {
    pub fn new(title: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            title: title.to_string(),
            messages: Vec::new(),
            created_at: jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S").to_string(),
            model: None,
            reasoning_effort: None,
            last_response_tokens_per_second: None,
            usage: None,
            title_source: None,
        }
    }
}

// ---------------------------------------------------------------------------
// storage layout
// ---------------------------------------------------------------------------
// Chats live one per file in `<config>/chats/<id>.json`.
//
// The previous layout was a single `<config>/chats.json` array, so every save
// rewrote the whole corpus. Per-chat files make saving and opening proportional
// to the chat you touched instead of to everything you have ever said.
//
// `<config>/chats/index.json` caches the sidebar summary (id, title,
// created_at, message count, preview) so listing chats is one small read
// instead of one per chat. It is a *cache*, never the source of truth: if it is
// missing, stale, corrupt, or loses a race between two frontends, it is rebuilt
// by scanning the directory. The per-chat files are authoritative.
//
// The legacy `chats.json` is still read, so a machine that switches between the
// Python, Rust and C++ editions doesn't appear to lose history. It is never
// appended to — it stays as a one-time seed. The single exception:
// `delete_chat` removes a deleted chat's entry from it too, so a later legacy
// re-import can't silently resurrect it.

const CHATS_DIR: &str = "chats";
const INDEX_FILE: &str = "index.json";
const INDEX_VERSION: u32 = 1;
const PREVIEW_CHARS: usize = 200;

/// The per-chat record cached in `index.json`. Every field is derived from the
/// chat file, so the whole index can be regenerated at any time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub msg_count: usize,
    pub preview: String,
    /// Always written (null = automatic title), matching the Python edition:
    /// an index entry *without* the key means "unknown, read the chat file".
    #[serde(default)]
    pub title_source: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct IndexFile {
    version: u32,
    #[serde(default)]
    legacy_seen: Option<(u64, u64)>, // (mtime nanos, size)
    #[serde(default)]
    chats: Vec<ChatSummary>,
}

/// Serialises index read-modify-write within this process. Across processes the
/// id-set check in `ensure_current` repairs whatever a lost race dropped.
static INDEX_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// The pre-split single-file store. Read-only; never written or removed.
fn legacy_path() -> PathBuf {
    let mut p = crate::config::pengy_config_dir();
    p.push(CHATS_FILE);
    p
}

fn chats_dir() -> PathBuf {
    let mut p = crate::config::pengy_config_dir();
    p.push(CHATS_DIR);
    p
}

fn chat_file(chat_id: &str) -> PathBuf {
    chats_dir().join(format!("{chat_id}.json"))
}

fn index_path() -> PathBuf {
    chats_dir().join(INDEX_FILE)
}

fn stat_key(path: &std::path::Path) -> Option<(u64, u64)> {
    let md = fs::metadata(path).ok()?;
    let nanos = md
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((nanos, md.len()))
}

/// Write `value` as pretty JSON to `target` atomically (temp file + rename).
fn atomic_write<T: Serialize>(target: &std::path::Path, value: &T) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = target.with_extension("json.tmp");
    fs::write(&tmp, &json)?;
    fs::rename(&tmp, target)
}

/// Read and parse a JSON file, moving it aside if it is corrupt.
fn read_json<T: for<'de> Deserialize<'de>>(path: &std::path::Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<T>(&text) {
        Ok(v) => Some(v),
        Err(_) => {
            backup_corrupt_file(path);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// summaries & index
// ---------------------------------------------------------------------------

/// First user message, truncated -- what `/list` and the sidebar show.
fn preview_of(chat: &Chat) -> String {
    for m in &chat.messages {
        if m.role != "user" {
            continue;
        }
        let text = match &m.content {
            Some(serde_json::Value::String(s)) => s.clone(),
            // Multipart (image) content: use the first text part.
            Some(serde_json::Value::Array(parts)) => parts
                .iter()
                .find(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
                .and_then(|p| p.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        return text.chars().take(PREVIEW_CHARS).collect();
    }
    String::new()
}

fn summarize(chat: &Chat) -> ChatSummary {
    ChatSummary {
        id: chat.id.clone(),
        title: chat.title.clone(),
        created_at: chat.created_at.clone(),
        msg_count: chat.messages.len(),
        preview: preview_of(chat),
        title_source: chat.title_source.clone(),
    }
}

/// Newest first. `created_at` is unique in practice; id breaks ties.
fn sort_summaries(v: &mut [ChatSummary]) {
    v.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
}

fn sort_chats(v: &mut [Chat]) {
    v.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// ids of the per-chat files, from one directory read.
fn chat_ids_on_disk() -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    let Ok(entries) = fs::read_dir(chats_dir()) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == INDEX_FILE || !name.ends_with(".json") {
            continue;
        }
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            out.insert(name[..name.len() - 5].to_string());
        }
    }
    out
}

/// Read every per-chat file. The fallback when the index can't be trusted.
fn scan_chats() -> Vec<Chat> {
    let mut chats: Vec<Chat> = chat_ids_on_disk()
        .iter()
        .filter_map(|id| read_json::<Chat>(&chat_file(id)))
        .collect();
    sort_chats(&mut chats);
    chats
}

fn read_index() -> Option<IndexFile> {
    let idx = read_json::<IndexFile>(&index_path())?;
    if idx.version != INDEX_VERSION {
        return None;
    }
    Some(idx)
}

fn write_index(mut entries: Vec<ChatSummary>, legacy_seen: Option<(u64, u64)>) {
    sort_summaries(&mut entries);
    let _ = atomic_write(
        &index_path(),
        &IndexFile {
            version: INDEX_VERSION,
            legacy_seen,
            chats: entries,
        },
    );
}

/// Regenerate the index from the authoritative per-chat files.
fn rebuild_index(legacy_seen: Option<(u64, u64)>) -> Vec<ChatSummary> {
    let mut entries: Vec<ChatSummary> = scan_chats().iter().map(summarize).collect();
    sort_summaries(&mut entries);
    write_index(entries.clone(), legacy_seen);
    entries
}

/// Copy `chats.json` entries that have no per-chat file yet.
///
/// Existing per-chat files always win -- this only ever adds.
fn import_legacy() {
    let Some(legacy) = read_json::<Vec<Chat>>(&legacy_path()) else {
        return;
    };
    let have = chat_ids_on_disk();
    for chat in legacy {
        if chat.id.is_empty() || have.contains(&chat.id) {
            continue;
        }
        let _ = atomic_write(&chat_file(&chat.id), &chat);
    }
}

/// Bring the index in line with disk, then return its entries.
///
/// Steady state is one directory read plus one small parse. The expensive paths
/// (importing `chats.json`, rescanning every chat) run only when the cheap
/// checks say something actually changed.
fn ensure_current() -> Vec<ChatSummary> {
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _ = fs::create_dir_all(chats_dir());

    let idx = read_index();
    let legacy_now = stat_key(&legacy_path());

    // chats.json appeared or was rewritten -- most likely by the Python or C++
    // edition on a machine that runs more than one. Re-import so its chats
    // become visible here.
    if legacy_now.is_some() && idx.as_ref().and_then(|i| i.legacy_seen) != legacy_now {
        import_legacy();
        return rebuild_index(legacy_now);
    }

    let Some(idx) = idx else {
        return rebuild_index(legacy_now);
    };

    // The index is a cache: if it disagrees with the directory (a frontend
    // crashed mid-write, or two raced on index.json), rebuild from files.
    let indexed: std::collections::HashSet<String> =
        idx.chats.iter().map(|c| c.id.clone()).collect();
    if indexed != chat_ids_on_disk() {
        return rebuild_index(legacy_now);
    }

    idx.chats
}

/// Insert or replace summaries without rescanning everything.
fn update_index_entries(chats: &[Chat]) {
    if chats.is_empty() {
        return;
    }
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let idx = read_index();
    let legacy_seen = idx
        .as_ref()
        .and_then(|i| i.legacy_seen)
        .or_else(|| stat_key(&legacy_path()));

    let mut entries = match idx {
        Some(i) => i.chats,
        None => scan_chats().iter().map(summarize).collect(),
    };
    let ids: std::collections::HashSet<&str> = chats.iter().map(|c| c.id.as_str()).collect();
    entries.retain(|e| !ids.contains(e.id.as_str()));
    entries.extend(chats.iter().map(summarize));
    write_index(entries, legacy_seen);
}

fn drop_index_entry(chat_id: &str) {
    let _guard = INDEX_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let Some(idx) = read_index() else { return };
    let legacy_seen = idx.legacy_seen;
    let mut entries = idx.chats;
    entries.retain(|e| e.id != chat_id);
    write_index(entries, legacy_seen);
}

// ---------------------------------------------------------------------------
// public API
// ---------------------------------------------------------------------------

/// Chat summaries, newest first.
///
/// This is what sidebars and `/list` want. It reads one small file instead of
/// every chat, so prefer it over [`load_chats`] where message bodies aren't
/// actually needed.
pub fn load_index() -> Vec<ChatSummary> {
    ensure_current()
}

/// Every chat in full, newest first.
///
/// Only use this when message bodies are genuinely required; it reads every
/// chat file. [`load_index`] is far cheaper for listing.
pub fn load_chats() -> Vec<Chat> {
    ensure_current();
    scan_chats()
}

/// Save each of `chats`, leaving every other chat alone.
///
/// Additive on purpose: it writes and updates, but never deletes. Use
/// [`delete_chat`] to remove a chat.
pub fn save_chats(chats: &[Chat]) -> io::Result<()> {
    fs::create_dir_all(chats_dir())?;
    for chat in chats {
        if chat.id.is_empty() {
            continue;
        }
        atomic_write(&chat_file(&chat.id), chat)?;
    }
    update_index_entries(chats);
    Ok(())
}

/// Create a new chat and persist it.
pub fn create_chat(title: &str) -> io::Result<Chat> {
    let chat = Chat::new(title);
    ensure_current();
    fs::create_dir_all(chats_dir())?;
    atomic_write(&chat_file(&chat.id), &chat)?;
    update_index_entries(std::slice::from_ref(&chat));
    Ok(chat)
}

/// Delete a chat by ID.
pub fn delete_chat(chat_id: &str) -> io::Result<()> {
    ensure_current();
    let _ = fs::remove_file(chat_file(chat_id));
    drop_index_entry(chat_id);
    remove_from_legacy(chat_id);
    Ok(())
}

/// Drop `chat_id` from the legacy `chats.json` seed, so a deleted chat can't be
/// resurrected by a later legacy import (triggered by an index rebuild or an
/// externally rewritten `chats.json`).
fn remove_from_legacy(chat_id: &str) {
    let Some(legacy) = read_json::<Vec<Chat>>(&legacy_path()) else {
        return;
    };
    let original_len = legacy.len();
    let filtered: Vec<Chat> = legacy.into_iter().filter(|c| c.id != chat_id).collect();
    if filtered.len() != original_len {
        let _ = atomic_write(&legacy_path(), &filtered);
    }
}

/// Save a single chat -- one small file write, not the whole store.
pub fn save_chat(chat: &Chat) -> io::Result<()> {
    if chat.id.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(chats_dir())?;
    atomic_write(&chat_file(&chat.id), chat)?;
    update_index_entries(std::slice::from_ref(chat));
    Ok(())
}

/// Save an in-flight chat without clobbering out-of-band metadata edits.
///
/// A worker owns its copy of the chat for the whole run, so a rename that
/// lands mid-run (a different copy, saved by another task) would be
/// overwritten by the worker's next write. Adopt the on-disk title first;
/// messages still come from the worker's copy, which is the newer one.
pub fn save_chat_progress(chat: &mut Chat) -> io::Result<()> {
    if chat.id.is_empty() {
        return Ok(());
    }
    if let Some(on_disk) = read_json::<Chat>(&chat_file(&chat.id)) {
        if !on_disk.title.is_empty() && on_disk.title != chat.title {
            chat.title = on_disk.title;
        }
        if on_disk.title_source.is_some() && on_disk.title_source != chat.title_source {
            chat.title_source = on_disk.title_source;
        }
    }
    save_chat(chat)
}

/// Where a chat's title came from, stored as `Chat::title_source`.  `None`
/// is the automatic first-message title (and every chat from before the
/// field).  Bulk Rename only touches `None` ones, which makes it resumable and
/// leaves hand-picked titles alone.  Same values as the Python and C++ editions.
pub const TITLE_SOURCE_MODEL: &str = "model";
pub const TITLE_SOURCE_USER: &str = "user";

/// Change only the title (and its source) of a stored chat.
///
/// Returns `Ok(false)` if the chat no longer exists.  Re-reads the chat
/// immediately before writing instead of saving a copy the caller loaded
/// earlier, so a long-running caller (Bulk Rename) cannot write back stale
/// messages over ones another frontend saved in the meantime.
pub fn set_chat_title(chat_id: &str, title: &str, source: Option<&str>) -> io::Result<bool> {
    let Some(mut chat) = get_chat(chat_id) else {
        return Ok(false);
    };
    chat.title = title.to_string();
    if let Some(source) = source {
        chat.title_source = Some(source.to_string());
    }
    save_chat(&chat)?;
    Ok(true)
}

/// Get a chat by ID.
pub fn get_chat(chat_id: &str) -> Option<Chat> {
    if let Some(chat) = read_json::<Chat>(&chat_file(chat_id)) {
        return Some(chat);
    }
    // Not split out yet (first run after upgrade, or written by another
    // edition): fall back to the legacy store.
    ensure_current();
    read_json::<Chat>(&chat_file(chat_id))
}

/// A stored chat's file as raw bytes, for chat search's pre-check (which
/// skips most files without a JSON parse).  Ids come from the index.
pub fn read_chat_bytes(chat_id: &str) -> io::Result<Vec<u8>> {
    fs::read(chat_file(chat_id))
}

/// Clean dangling tool calls so the message list is valid for the API.
///
/// Handles two corruption cases:
/// - assistant tool_calls with no following tool result → synthesizes a cancelled result
/// - orphan `role: "tool"` messages with no preceding tool_calls → dropped
pub fn clean_dangling_tool_calls(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut cleaned: Vec<ChatMessage> = Vec::new();
    let mut pending_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut i = 0;

    while i < messages.len() {
        let msg = &messages[i];
        i += 1;

        if msg.role == "tool" {
            if let Some(ref tc_id) = msg.tool_call_id {
                if pending_ids.contains(tc_id) {
                    pending_ids.remove(tc_id);
                    cleaned.push(msg.clone());
                }
                // else: orphan — drop it
            }
            continue;
        }

        cleaned.push(msg.clone());

        if msg.role == "assistant" && !msg.tool_calls.is_empty() {
            let tc_ids: std::collections::HashSet<String> =
                msg.tool_calls.iter().map(|tc| tc.id.clone()).collect();
            pending_ids.extend(tc_ids.clone());

            // Consume any following tool messages that match
            while i < messages.len() && messages[i].role == "tool" {
                if let Some(ref tc_id) = messages[i].tool_call_id {
                    if pending_ids.contains(tc_id) {
                        pending_ids.remove(tc_id);
                        cleaned.push(messages[i].clone());
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }

            // Synthesize cancelled results for unsatisfied IDs
            let unsatisfied: Vec<String> = tc_ids.intersection(&pending_ids).cloned().collect();
            for missing_id in unsatisfied {
                pending_ids.remove(&missing_id);
                cleaned.push(ChatMessage {
                    role: "tool".into(),
                    content: Some(serde_json::Value::String(
                        "Tool execution was cancelled by user.".into(),
                    )),
                    attachments: vec![],
                    tool_calls: vec![],
                    tool_call_id: Some(missing_id),
                    reasoning_content: None,
                    reasoning: None,
                    reasoning_details: None,
                    ts: None,
                });
            }
        }
    }

    cleaned
}

/// Replace tool-result content in messages older than `keep_turns` turns.
/// A "turn" is a user message and everything until the next user message.
pub fn elide_old_tool_results(messages: &[ChatMessage], keep_turns: usize) -> Vec<ChatMessage> {
    if keep_turns == 0 {
        return messages.to_vec();
    }

    // Find indices of all user messages (turn boundaries)
    let user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "user")
        .map(|(i, _)| i)
        .collect();

    if user_indices.is_empty() {
        return messages.to_vec();
    }

    // Determine which turns are recent
    let num_turns = user_indices.len();
    let mut recent_indices: std::collections::HashSet<usize> = std::collections::HashSet::new();

    for (turn_idx, &start) in user_indices.iter().enumerate() {
        let turns_from_end = num_turns - turn_idx;
        if turns_from_end <= keep_turns {
            let end = if turn_idx + 1 < num_turns {
                user_indices[turn_idx + 1]
            } else {
                messages.len()
            };
            for idx in start..end {
                recent_indices.insert(idx);
            }
        }
    }

    messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            if msg.role == "tool" && !recent_indices.contains(&idx) {
                ChatMessage {
                    content: Some(serde_json::Value::String(
                        "[tool output from earlier turn elided]".into(),
                    )),
                    ..msg.clone()
                }
            } else {
                msg.clone()
            }
        })
        .collect()
}

/// Drop the last message and repair any dangling `tool_calls` it leaves
/// behind.
///
/// One "redact" call pops exactly one raw message off the end -- a tool
/// result, an assistant `tool_calls` request, or a final response.
///
/// Popping a tool result can't just fall through to
/// [`clean_dangling_tool_calls`]: that function *synthesizes* a "cancelled"
/// placeholder for any `tool_calls` entry left unsatisfied, so a naive
/// pop-then-repair would regenerate an equivalent stub every time and
/// redaction could never advance past it. Instead the popped `tool_call_id`
/// is struck directly from its assistant message's `tool_calls` list; if
/// that empties the list (and the assistant left no other text), the
/// now-empty assistant message is dropped too, so redacting a
/// single-tool-call round removes it in one call, not two.
///
/// Safe to call repeatedly down to an empty list.
pub fn redact_last_message(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut messages: Vec<ChatMessage> = messages.to_vec();
    let last = messages.pop().unwrap();

    if last.role == "tool" {
        if let Some(ref last_id) = last.tool_call_id {
            // Find the assistant message that declared this tool_call_id --
            // not necessarily the immediately preceding message, since a
            // multi-tool round has several tool results trailing one
            // assistant message.
            for i in (0..messages.len()).rev() {
                if messages[i].role != "assistant" {
                    continue;
                }
                if messages[i].tool_calls.iter().any(|tc| &tc.id == last_id) {
                    let remaining: Vec<ToolCall> = messages[i]
                        .tool_calls
                        .iter()
                        .filter(|tc| &tc.id != last_id)
                        .cloned()
                        .collect();
                    if !remaining.is_empty() {
                        messages[i].tool_calls = remaining;
                    } else {
                        let has_text = messages[i]
                            .content
                            .as_ref()
                            .and_then(|c| c.as_str())
                            .map(|s| !s.is_empty())
                            .unwrap_or(false);
                        if has_text {
                            messages[i].tool_calls = Vec::new();
                        } else {
                            messages.remove(i);
                        }
                    }
                }
                break;
            }
        }
    }

    clean_dangling_tool_calls(&messages)
}

/// Accumulate one turn's token usage into the chat's running total.
///
/// `LlmEvent::FinalResponse` reports usage for that turn only (reset every
/// call), so without this each frontend only ever showed the *last* turn's
/// numbers -- no signal for how much context a long-running chat has
/// actually burned through. Stored on `chat.usage` (not tab/session-only
/// state) so the running total persists across reloads and is visible from
/// any frontend, not just the process that made the call. Mutates and
/// returns `chat.usage`.
pub fn add_usage(chat: &mut Chat, usage: &Usage) -> Usage {
    let totals = chat.usage.get_or_insert_with(|| Usage {
        prompt_tokens: 0,
        completion_tokens: 0,
        total_tokens: 0,
    });
    totals.prompt_tokens += usage.prompt_tokens;
    totals.completion_tokens += usage.completion_tokens;
    totals.total_tokens += usage.total_tokens;
    totals.clone()
}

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

#[cfg(test)]
mod tests {

    #[test]
    fn a_stored_timestamp_survives_a_round_trip() {
        // The chat file must keep `ts` -- if it were dropped on load, the
        // transcript would lose every timestamp on the next reload.
        let mut msg = ChatMessage::new("user", Some(serde_json::json!("hello")));
        msg.ts = Some(now_ts());
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"ts\""), "ts must be serialised: {json}");
        let back: ChatMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.ts, msg.ts);
    }

    #[test]
    fn a_message_without_a_timestamp_loads_and_stays_absent() {
        // Every message written before this field existed has no `ts`. Loading
        // must not invent one, and saving must not add the key.
        let back: ChatMessage =
            serde_json::from_str(r#"{"role":"user","content":"old"}"#).unwrap();
        assert_eq!(back.ts, None);
        let json = serde_json::to_string(&back).unwrap();
        assert!(!json.contains("\"ts\""), "absent must stay absent: {json}");
    }

    #[test]
    fn the_cleaned_view_keeps_timestamps() {
        // clean_dangling_tool_calls runs on the *stored* history before it is
        // sent, so it must not be the thing that eats `ts` -- that is
        // provider_messages' job, and only there.
        let mut user = ChatMessage::new("user", Some(serde_json::json!("hello")));
        user.ts = Some("2026-12-01T09:30:00".into());
        let cleaned = clean_dangling_tool_calls(&[user]);
        assert_eq!(cleaned[0].ts.as_deref(), Some("2026-12-01T09:30:00"));
    }

    #[test]
    fn now_ts_is_the_stored_format() {
        // Same shape as Chat::created_at, which the GUI parses for display.
        let ts = now_ts();
        assert_eq!(ts.len(), 19, "{ts}");
        assert_eq!(ts.as_bytes()[4], b'-');
        assert_eq!(ts.as_bytes()[10], b'T');
        assert_eq!(ts.as_bytes()[13], b':');
        assert_eq!(ts.as_bytes()[16], b':');
        assert!(ts.starts_with(&jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string()));
    }
    use super::*;

    fn user_msg(content: &str) -> ChatMessage {
        ChatMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String(content.into())),
            attachments: vec![],
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        }
    }

    fn assistant_msg(content: &str) -> ChatMessage {
        ChatMessage {
            role: "assistant".into(),
            content: Some(serde_json::Value::String(content.into())),
            attachments: vec![],
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        }
    }

    fn assistant_with_tools(tool_ids: &[&str]) -> ChatMessage {
        ChatMessage {
            role: "assistant".into(),
            content: Some(serde_json::Value::String(String::new())),
            attachments: vec![],
            tool_calls: tool_ids
                .iter()
                .map(|id| ToolCall {
                    id: id.to_string(),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "test_tool".into(),
                        arguments: "{}".into(),
                    },
                })
                .collect(),
            tool_call_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        }
    }

    fn tool_msg(tool_call_id: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: "tool".into(),
            content: Some(serde_json::Value::String(content.into())),
            attachments: vec![],
            tool_calls: vec![],
            tool_call_id: Some(tool_call_id.into()),
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: None,
        }
    }

    // ── Chat struct tests ──────────────────────────────────────────

    #[test]
    fn chat_new_generates_unique_ids() {
        let c1 = Chat::new("Chat 1");
        let c2 = Chat::new("Chat 2");
        assert_ne!(c1.id, c2.id);
        assert_eq!(c1.title, "Chat 1");
        assert!(c1.messages.is_empty());
    }

    #[test]
    fn chat_serde_round_trip() {
        let mut chat = Chat::new("Test");
        chat.messages.push(user_msg("hello"));
        chat.messages.push(assistant_msg("hi there"));
        let json = serde_json::to_string(&chat).unwrap();
        let chat2: Chat = serde_json::from_str(&json).unwrap();
        assert_eq!(chat2.id, chat.id);
        assert_eq!(chat2.title, "Test");
        assert_eq!(chat2.messages.len(), 2);
    }

    #[test]
    fn chat_effort_and_last_response_rate_round_trip() {
        let mut chat = Chat::new("Test");
        let json = serde_json::to_value(&chat).unwrap();
        assert!(json.get("reasoning_effort").is_none());
        assert!(json.get("last_response_tokens_per_second").is_none());
        for effort in ["", "high", "max"] {
            chat.reasoning_effort = Some(effort.into());
            chat.last_response_tokens_per_second = Some(42.5);
            let restored: Chat = serde_json::from_value(serde_json::to_value(&chat).unwrap()).unwrap();
            assert_eq!(restored.reasoning_effort.as_deref(), Some(effort));
            assert_eq!(restored.last_response_tokens_per_second, Some(42.5));
        }
        let legacy = r#"{"id":"x","title":"old","messages":[],"created_at":"2026-01-01T00:00:00"}"#;
        let restored: Chat = serde_json::from_str(legacy).unwrap();
        assert!(restored.reasoning_effort.is_none());
        assert!(restored.last_response_tokens_per_second.is_none());
    }

    #[test]
    fn chat_model_override_is_optional_and_round_trips() {
        // Default: no override, and the field is omitted from JSON.
        let chat = Chat::new("Test");
        assert_eq!(chat.model, None);
        assert!(!serde_json::to_string(&chat).unwrap().contains("\"model\""));

        // With an override: round-trips, and an old chat without the field
        // deserialises to None (backwards compatible).
        let mut chat2 = Chat::new("Test");
        chat2.model = Some("deepseek-chat".into());
        let json = serde_json::to_string(&chat2).unwrap();
        assert_eq!(
            serde_json::from_str::<Chat>(&json).unwrap().model,
            Some("deepseek-chat".into())
        );

        let legacy = r#"{"id":"x","title":"old","messages":[],"created_at":"2026-01-01T00:00:00"}"#;
        assert_eq!(serde_json::from_str::<Chat>(legacy).unwrap().model, None);
    }

    #[test]
    fn chat_message_with_tool_calls_round_trip() {
        let msg = assistant_with_tools(&["tc-1", "tc-2"]);
        let json = serde_json::to_string(&msg).unwrap();
        let msg2: ChatMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(msg2.tool_calls.len(), 2);
        assert_eq!(msg2.tool_calls[0].id, "tc-1");
        assert_eq!(msg2.tool_calls[1].id, "tc-2");
        assert_eq!(msg2.tool_calls[0].function.name, "test_tool");
    }

    #[test]
    fn chat_message_without_tool_calls_omits_field() {
        let msg = user_msg("hello");
        let json = serde_json::to_string(&msg).unwrap();
        assert!(!json.contains("tool_calls"));
        assert!(!json.contains("tool_call_id"));
    }

    // ── clean_dangling_tool_calls tests ────────────────────────────

    #[test]
    fn clean_no_tool_calls_unchanged() {
        let msgs = vec![user_msg("hi"), assistant_msg("hello")];
        let cleaned = clean_dangling_tool_calls(&msgs);
        assert_eq!(cleaned.len(), 2);
    }

    #[test]
    fn clean_complete_tool_call_unchanged() {
        let msgs = vec![
            user_msg("do something"),
            assistant_with_tools(&["tc-1"]),
            tool_msg("tc-1", "result"),
            assistant_msg("done"),
        ];
        let cleaned = clean_dangling_tool_calls(&msgs);
        assert_eq!(cleaned.len(), 4);
        assert_eq!(cleaned[2].role, "tool");
        assert_eq!(
            cleaned[2].content.as_ref().unwrap().as_str().unwrap(),
            "result"
        );
    }

    #[test]
    fn clean_dangling_tool_call_synthesizes_cancelled() {
        let msgs = vec![
            user_msg("do something"),
            assistant_with_tools(&["tc-1"]),
            // missing tool result for tc-1
            user_msg("next question"),
        ];
        let cleaned = clean_dangling_tool_calls(&msgs);
        // Should be: user, assistant_with_tools, synthesized tool result, user
        assert_eq!(cleaned.len(), 4);
        assert_eq!(cleaned[2].role, "tool");
        assert_eq!(cleaned[2].tool_call_id.as_deref(), Some("tc-1"));
        assert!(cleaned[2]
            .content
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("cancelled"));
    }

    #[test]
    fn clean_orphan_tool_message_dropped() {
        let msgs = vec![
            user_msg("hi"),
            tool_msg("orphan-id", "stale result"),
            assistant_msg("hello"),
        ];
        let cleaned = clean_dangling_tool_calls(&msgs);
        assert_eq!(cleaned.len(), 2);
        assert_eq!(cleaned[0].role, "user");
        assert_eq!(cleaned[1].role, "assistant");
    }

    #[test]
    fn clean_multiple_tool_calls_partial_results() {
        let msgs = vec![
            user_msg("do two things"),
            assistant_with_tools(&["tc-1", "tc-2"]),
            tool_msg("tc-1", "result 1"),
            // tc-2 missing
        ];
        let cleaned = clean_dangling_tool_calls(&msgs);
        // user, assistant, tool(tc-1), synthesized tool(tc-2)
        assert_eq!(cleaned.len(), 4);
        assert_eq!(cleaned[2].tool_call_id.as_deref(), Some("tc-1"));
        assert_eq!(cleaned[3].role, "tool");
        assert_eq!(cleaned[3].tool_call_id.as_deref(), Some("tc-2"));
        assert!(cleaned[3]
            .content
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("cancelled"));
    }

    #[test]
    fn clean_multiple_tool_calls_all_satisfied() {
        let msgs = vec![
            assistant_with_tools(&["tc-1", "tc-2", "tc-3"]),
            tool_msg("tc-1", "r1"),
            tool_msg("tc-2", "r2"),
            tool_msg("tc-3", "r3"),
        ];
        let cleaned = clean_dangling_tool_calls(&msgs);
        assert_eq!(cleaned.len(), 4);
        assert!(cleaned
            .iter()
            .all(|m| m.role == "assistant" || m.role == "tool"));
    }

    #[test]
    fn clean_empty_messages() {
        let cleaned = clean_dangling_tool_calls(&[]);
        assert!(cleaned.is_empty());
    }

    // ── elide_old_tool_results tests ───────────────────────────────

    #[test]
    fn elide_keep_zero_returns_unchanged() {
        let msgs = vec![
            user_msg("q1"),
            assistant_with_tools(&["tc-1"]),
            tool_msg("tc-1", "long result data"),
            assistant_msg("done"),
        ];
        let elided = elide_old_tool_results(&msgs, 0);
        assert_eq!(elided.len(), msgs.len());
        assert_eq!(
            elided[2].content.as_ref().unwrap().as_str().unwrap(),
            "long result data"
        );
    }

    #[test]
    fn elide_keeps_recent_turn_intact() {
        let msgs = vec![
            user_msg("old question"),
            assistant_with_tools(&["tc-old"]),
            tool_msg("tc-old", "old tool output"),
            assistant_msg("old answer"),
            user_msg("new question"),
            assistant_with_tools(&["tc-new"]),
            tool_msg("tc-new", "new tool output"),
            assistant_msg("new answer"),
        ];
        let elided = elide_old_tool_results(&msgs, 1);
        // Old tool result should be elided
        assert!(elided[2]
            .content
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .contains("elided"));
        // New tool result should be preserved
        assert_eq!(
            elided[6].content.as_ref().unwrap().as_str().unwrap(),
            "new tool output"
        );
    }

    #[test]
    fn elide_no_user_messages_returns_unchanged() {
        let msgs = vec![assistant_msg("system init")];
        let elided = elide_old_tool_results(&msgs, 1);
        assert_eq!(elided.len(), 1);
    }

    #[test]
    fn elide_keep_all_turns() {
        let msgs = vec![
            user_msg("q1"),
            tool_msg("tc-1", "result 1"),
            user_msg("q2"),
            tool_msg("tc-2", "result 2"),
        ];
        let elided = elide_old_tool_results(&msgs, 10);
        // All turns kept since keep_turns > actual turns
        assert_eq!(
            elided[1].content.as_ref().unwrap().as_str().unwrap(),
            "result 1"
        );
        assert_eq!(
            elided[3].content.as_ref().unwrap().as_str().unwrap(),
            "result 2"
        );
    }

    #[test]
    fn elide_non_tool_messages_never_modified() {
        let msgs = vec![
            user_msg("old"),
            assistant_msg("old answer"),
            user_msg("new"),
            assistant_msg("new answer"),
        ];
        let elided = elide_old_tool_results(&msgs, 1);
        assert_eq!(
            elided[1].content.as_ref().unwrap().as_str().unwrap(),
            "old answer"
        );
    }

    #[test]
    fn multipart_image_content_roundtrips_through_serialization() {
        let json = r#"[
            {"role": "system", "content": "You are helpful"},
            {"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
                {"type": "text", "text": "What is this?"}
            ]}
        ]"#;

        let msgs: Vec<ChatMessage> = serde_json::from_str(json).unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(msgs[0].content.as_ref().unwrap().is_string());
        assert!(msgs[1].content.as_ref().unwrap().is_array());

        let payload = serde_json::json!({
            "model": "test",
            "messages": msgs,
        });

        let out = serde_json::to_string(&payload).unwrap();
        assert!(out.contains(r#""type":"image_url"#));
        assert!(out.contains("iVBORw0KGgo="));
        assert!(out.contains(r#""type":"text"#));
        assert!(!out.contains("tool_calls"));
    }

    // ── redact_last_message tests ──────────────────────────────────

    #[test]
    fn redact_empty_is_noop() {
        assert!(redact_last_message(&[]).is_empty());
    }

    #[test]
    fn redact_pops_plain_final_response() {
        let msgs = vec![user_msg("hello"), assistant_msg("hi there")];
        let redacted = redact_last_message(&msgs);
        assert_eq!(redacted.len(), 1);
        assert_eq!(redacted[0].role, "user");
    }

    #[test]
    fn redact_single_tool_call_removes_whole_round() {
        // Popping the last (and only) tool result of a round strikes it from
        // its assistant's tool_calls list; since nothing is left of that
        // assistant message, it's dropped too rather than left as a
        // dangling stub that redaction could never get past.
        let msgs = vec![
            user_msg("hello"),
            assistant_with_tools(&["tc-1"]),
            tool_msg("tc-1", "file contents"),
        ];
        let redacted = redact_last_message(&msgs);
        assert_eq!(redacted.len(), 1);
        assert_eq!(redacted[0].role, "user");
    }

    #[test]
    fn redact_one_of_two_tool_calls_keeps_sibling_result() {
        let msgs = vec![
            user_msg("hello"),
            assistant_with_tools(&["tc-1", "tc-2"]),
            tool_msg("tc-1", "result1"),
            tool_msg("tc-2", "result2"),
        ];
        let redacted = redact_last_message(&msgs);
        assert_eq!(redacted.len(), 3);
        assert_eq!(redacted[1].tool_calls.len(), 1);
        assert_eq!(redacted[1].tool_calls[0].id, "tc-1");
        assert_eq!(redacted[2].tool_call_id.as_deref(), Some("tc-1"));
        assert_eq!(
            redacted[2].content.as_ref().unwrap().as_str().unwrap(),
            "result1"
        );
    }

    #[test]
    fn redact_repeated_calls_walk_back_to_empty() {
        let msgs = vec![
            user_msg("hello"),
            assistant_with_tools(&["tc-1"]),
            tool_msg("tc-1", "file contents"),
        ];
        let step1 = redact_last_message(&msgs);
        assert_eq!(step1.len(), 1);
        let step2 = redact_last_message(&step1);
        assert!(step2.is_empty());
        // Calling again on an already-empty list must not panic.
        let step3 = redact_last_message(&step2);
        assert!(step3.is_empty());
    }

    #[test]
    fn redact_does_not_mutate_input() {
        let original = vec![user_msg("a"), assistant_msg("b")];
        let original_copy = original.clone();
        let _ = redact_last_message(&original);
        assert_eq!(original.len(), original_copy.len());
        assert_eq!(original[0].role, original_copy[0].role);
    }

    // ── add_usage tests ─────────────────────────────────────────────

    #[test]
    fn add_usage_creates_and_accumulates() {
        let mut chat = Chat::new("Test");
        assert!(chat.usage.is_none());

        let totals = add_usage(
            &mut chat,
            &Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
            },
        );
        assert_eq!(totals.total_tokens, 15);
        assert_eq!(chat.usage.as_ref().unwrap().total_tokens, 15);

        let totals = add_usage(
            &mut chat,
            &Usage {
                prompt_tokens: 20,
                completion_tokens: 8,
                total_tokens: 28,
            },
        );
        assert_eq!(totals.prompt_tokens, 30);
        assert_eq!(totals.completion_tokens, 13);
        assert_eq!(totals.total_tokens, 43);
        assert_eq!(chat.usage.as_ref().unwrap().total_tokens, 43);
    }

    #[test]
    fn chat_usage_omitted_from_json_until_set() {
        let chat = Chat::new("Test");
        let json = serde_json::to_string(&chat).unwrap();
        assert!(!json.contains("usage"));
    }
}
