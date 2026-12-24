# PengyR — Application Specification

## Overview

PengyR is a Rust + Qt6 rewrite of [Pengy](https://github.com/patw/pengy) — a local-first AI agent application that connects to any OpenAI-compatible LLM API and gives the model a set of tools to operate on the user's machine. Three frontends: Qt6 desktop GUI, CLI, and Web UI.

> PengyR shares `~/.config/pengy/` with the Python Pengy and PengyCPP. Settings and chat history are fully interoperable between all three applications.

> **Canonical contracts live in the Python Pengy spec.** This document describes how *this*
> edition is built. The cross-edition rules every Pengy must satisfy — on-disk formats, tool
> contracts, and especially the **LLM Loop Contract** (message-ordering invariants, dangling
> tool-call repair, context elision, context-overflow recovery, retry/backoff) — are specified once in `Pengy/spec.md` and
> are not repeated here. Read that first if you are porting Pengy to a new language.

---

## Technology Stack

- **Core Language:** Rust (stable, edition 2021)
- **GUI Framework:** Qt6 via C++17 (CMake build)
- **CLI:** Rust binary with ANSI terminal output, rpassword for sudo
- **Web UI:** Axum + SSE streaming, Bootstrap 5 (CDN)
- **Async Runtime:** tokio (multi-threaded, 4 workers)
- **LLM Client:** `reqwest` (HTTP/HTTPS) + `serde_json` (OpenAI API types); `primp` for browser-grade TLS fingerprinting on web_search; completions stream by default (`stream: false` = batch)
- **Markdown Rendering:** Qt's built-in QTextBrowser markdown subset + custom regex transforms (GUI); simple regex-based converter (Web)
- **FFI Boundary:** Rust `extern "C"` → C++ header `pengy_ffi.h`
- **Storage:** JSON files in `~/.config/pengy/` (shared with Python Pengy and PengyCPP)

---

## Architecture

```
┌─────────────────────────────────────────────────────────────────────┐
│  Frontends                                                          │
│                                                                     │
│  ┌─ Qt6 GUI (C++17) ─────────────┐  ┌─ CLI (Rust) ──────────────┐ │
│  │ ChatHistory / ChatView /       │  │ Interactive REPL           │ │
│  │ ChatInput / SettingsDialog     │  │ Single-shot mode           │ │
│  │ ChatWorker (QThread → FFI)     │  │ Slash commands             │ │
│  └────────────┬───────────────────┘  └────────────┬──────────────┘ │
│               │ C FFI boundary                      │ direct Rust    │
│               │                                    │                │
│  ┌─ Web UI (Rust/Axum) ──────────┐                │                │
│  │ Bootstrap 5 + SSE streaming    │                │                │
│  │ WebWorker per active chat      │                │                │
│  └────────────┬───────────────────┘                │                │
│               │ direct Rust                        │                │
├───────────────┴────────────────────────────────────┴────────────────┤
│  Rust Core Library (pengy_core)                                     │
│  ┌──────────┐ ┌──────────────┐ ┌──────────┐                      │
│  │ config   │ │ chat_manager │ │ tools    │                      │
│  └──────────┘ └──────────────┘ └──────────┘                      │
│  ┌──────────────────────────────────────────┐                      │
│  │ llm_client (tokio async chat loop)       │                      │
│  └──────────────────────────────────────────┘                      │
└─────────────────────────────────────────────────────────────────────┘
```

### Source Layout

```
PengyR/
├── Cargo.toml                  # Workspace root + Rust core library
├── src/
│   ├── lib.rs                  # Public modules + C FFI exports + global tokio runtime
│   ├── config.rs               # Settings load/save + system message rendering
│   ├── chat_manager.rs         # Per-chat files + index, title_source, redact, usage
│   ├── chat_search.rs          # Chat search (rules in Pengy/spec.md "Chat Search")
│   ├── chat_title.rs           # Edit Chat / Bulk Rename title generation
│   ├── task_manager.rs         # Prompt-template Tasks CRUD (~/.config/pengy/tasks.json)
│   ├── tools.rs                # 16 OpenAI function-calling tools (17 on Windows)
│   ├── tool_args.rs            # Tool-call argument validation and coercion
│   ├── llm_client.rs           # Async LLM chat loop (tokio channels)
│   ├── attachments.rs, image_utils.rs, image_capabilities.rs   # Durable image attachments
│   ├── context_pressure.rs, context_recovery.rs, context_windows.rs  # Context management
│   ├── model_cache.rs          # Cached model list per base URL
│   └── about.rs                # Edition name, links and blurb
├── cli/src/
│   ├── main.rs                 # Interactive REPL + single-shot mode + slash commands
│   └── sigwatch.rs             # SIGINT/SIGTERM/SIGHUP handling (see Pengy/spec.md)
├── web/
│   ├── src/main.rs             # Axum server + SSE + Bootstrap 5 UI
│   └── templates/              # theme-head.html, chat-search.js, search-hits.js (shared
│                               #   verbatim with PengyCPP), compaction-settings.html
├── gui/
│   ├── CMakeLists.txt          # Cross-platform CMake (finds Qt6 + Rust lib)
│   ├── pengy_ffi.h             # C declarations matching the Rust FFI (authoritative list)
│   ├── main.cpp                # Entry point — QApplication setup
│   ├── mainwindow.cpp/h        # Tabbed main window, confirmation flow, search jumps
│   ├── chathistory.cpp/h       # Left sidebar — search, chat list, quick settings  ┐
│   ├── chatsearch.h            # ChatSearch interface (run over FFI: chatsearch_ffi.cpp)
│   ├── editchatdialog.cpp/h    # Edit Chat: rename, Generate, Export              │ shared
│   ├── bulkrename.cpp/h        # Settings → UI → Bulk Rename Chats                │ verbatim
│   ├── chattitle.h             # ChatTitle interface (FFI: chattitle_ffi.cpp)      ┘ with PengyCPP
│   ├── chatview.cpp/h          # Right-top — QTextBrowser markdown, tool blocks, revealHits
│   ├── chatinput.cpp/h         # Right-bottom — message input
│   ├── chatworker.cpp/h        # QThread worker — calls pengy_llm_chat_run()
│   ├── settingsdialog.cpp/h    # Settings dialog (tabs) + Fetch Models
│   ├── toolconfirmdialog.cpp/h # Tool confirmation dialog
│   ├── tasksdialog.cpp/h       # Prompt-template Tasks manager/player
│   ├── themehelper.h, iconhelper.h  # Light/dark/accent theme, themed SVG icons
│   └── tests/                  # Standalone Qt test binaries (ctest)
├── tests/                      # Rust integration tests (chat search, title FFI, storage, …)
├── appimage/
│   ├── build.sh                # Bundles PengyR-x86_64.AppImage
│   ├── pengy.desktop           # Linux desktop entry
│   └── pengy.png               # App icon (256×256)
└── install.sh                  # Install CLI + Web to ~/.local/bin/
```

---

## FFI Design

The Rust core exposes a C ABI via `extern "C"`. The C++ GUI includes `pengy_ffi.h` and links the static library. Treat the checked-in header as the authoritative symbol list: implementation evolution can add FFI helpers, so a hard-coded count is not a stable contract.

### Config Functions

| Function | Signature | Returns |
|----------|-----------|---------|
| `pengy_config_load` | `() → *mut c_char` | JSON string of current config |
| `pengy_config_save` | `(json: *const c_char) → bool` | Success |
| `pengy_config_render` | `(template: *const c_char) → *mut c_char` | Rendered system message |

### Chat Functions

| Function | Signature | Returns |
|----------|-----------|---------|
| `pengy_chats_load` | `() → *mut c_char` | JSON array of all chats |
| `pengy_chat_index_load` | `() → *mut c_char` | JSON array of index summaries (sidebar; no message bodies) |
| `pengy_chat_create` | `(title: *const c_char) → *mut c_char` | New chat JSON |
| `pengy_chat_delete` | `(id: *const c_char) → bool` | Success |
| `pengy_chat_save` | `(json: *const c_char) → bool` | Success |
| `pengy_chat_get` | `(id: *const c_char) → *mut c_char` | Chat JSON or NULL |
| `pengy_clean_messages` | `(json: *const c_char) → *mut c_char` | Cleaned message array |
| `pengy_messages_redact_last` | `(json: *const c_char) → *mut c_char` | Message array with the last message popped (redact "undo"; see `chat_manager::redact_last_message`) |
| `pengy_chat_add_usage` | `(chat_json: *const c_char, usage_json: *const c_char) → *mut c_char` | Chat JSON with this turn's usage folded into the persisted running total (`chat.usage`) |

### Title and Search Functions

| Function | Signature | Returns |
|----------|-----------|---------|
| `pengy_title_generate` | `(chat_json) → *mut c_char` | `{"title"}` or `{"error", "unusable"}` — blocking (one model request) |
| `pengy_title_bulk_step` | `(chat_id, redo: bool) → *mut c_char` | Bulk Rename's whole per-chat step on the Rust side: `{"status": renamed\|unchanged\|kept\|skipped\|failed, …}` |
| `pengy_title_bulk_targets` | `(redo: bool) → *mut c_char` | JSON array of chat ids a run would visit |
| `pengy_search_chats` | `(query, limit: usize, on_event, userdata) → void` | Streams chat-search events as JSON to `on_event(event_json, userdata) → bool`; returning false cancels before the next chat file. Blocking |

### Tool Functions

| Function | Signature | Returns |
|----------|-----------|---------|
| `pengy_tool_is_readonly` | `(name: *const c_char) → bool` | Whether tool is read-only |
| `pengy_tool_set_user_agent` | `(ua: *const c_char) → void` | Set HTTP User-Agent |
| `pengy_tool_set_timeout` | `(secs: u64) → void` | Set tool execution timeout |

### LLM Chat Function

| Function | Signature |
|----------|-----------|
| `pengy_llm_chat_run` | `(base_url, api_key, model, messages_json, tool_confirmation, confirm_state, sudo_state, on_event_cb, userdata) → bool` |

This is the FFI conversation driver used by the Qt GUI. Called from a `QThread`, it blocks until the conversation completes. Events (`tool_request`, `tool_result`, `assistant_tool_calls`, `final_response`) are reported via the C callback `on_event`. Tool confirmation uses a shared `ConfirmState` struct that the Qt main thread signals via `sendConfirmation()`. The CLI and Web frontends bypass this FFI layer and call `llm_client::chat()` directly via tokio channels.

```c
typedef struct {
    int32_t status;     // 0=idle, 1=pending, 2=confirmed, 3=declined
    bool yolo_turn;     // "Yes to all this turn" flag
} ConfirmState;

typedef struct {
    int32_t status;         // 0=idle, 1=pending, 2=provided, 3=cancelled
    uint8_t password[256];  // null-terminated password buffer
} SudoState;
```

### Memory Management

`pengy_free(ptr)` must be called on every non-NULL string returned by the FFI. These strings are allocated by Rust (`CString::into_raw`) and freed by calling `CString::from_raw` + `drop`.

---

## Desktop UI Layout

```
┌────────────────────┬──────────────────────────────────────────────────┐
│ [+ New Chat][⚙][☰] │                                                  │
│ [🔍 Search chats ] │           Chat View (Markdown)                   │
│                    │                                                  │
│  ─────────────     │  🧑 You                                          │
│  Chat 1            │  Can you list files in /tmp?                     │
│  Chat 2            │                                                  │
│  Chat 3            │  ┌─ Tool block (collapsed) ──────────────────┐  │
│                    │  │ ▶ Tool: run_bash [command='ls /tmp']       │  │
│  ─────────────     │  └──────────────────────────────────────────┘  │
│  Model: llama3.2   │                                                  │
│  Effort: Global    │  🤖 Assistant                                    │
│                    │  Here are the files in /tmp: ...                 │
│                    │                                                  │
│                    │  ─────────────────────────────────────────────   │
│                    │  [Type a message...                ] [⏹ Stop]  │
└────────────────────┴──────────────────────────────────────────────────┘
```

### Left Pane (Sidebar)
- **+ New Chat button** — Creates a new chat session. Inserts one row into the chat list (`ChatHistoryWidget::addChat`) rather than reloading the whole list, so the cost doesn't scale with total chat count.
- **⚙ Settings and Tasks** — square icon buttons beside New Chat (tooltip + accessible name carry the label): the settings dialog and the prompt-template Tasks manager/player (`TasksDialog`)
- **Search box** — Ctrl+K / Ctrl+Shift+F; typing filters rows by title, Enter runs a message search on a worker thread (`ChatSearch::run`) and shows results in place of the list; clicking one opens the chat and calls `ChatView::revealHits()`. Esc returns to the list. Rules: Pengy/spec.md "Chat Search"
- **Chat history list** — Scrollable, sorted newest first; click to load; each row has Edit (pencil: `EditChatDialog` — rename, Generate, Export) and Delete buttons
- **Quick settings panel** — Status dot, per-tab model and Effort selectors, cumulative chat token totals, and last-final-response tok/s. Tool confirmation remains in Settings.

### Input Row
- **Redact button** — Deletes the last raw message from the active chat (`pengy_messages_redact_last`), repeatable all the way to an empty chat. Refused while a turn is in flight. A context-pruning "undo" for when the model goes down a wrong path; wrecks prompt caching for that chat.
- **Stop button** — Cancels the running generation (shown only while a turn is in flight)

### Per-chat Effort and last-response throughput (v1.11.0)

The desktop sidebar replaces the Tool Confirm display with an **Effort** dropdown; the
confirmation policy remains global and accessible in Settings. **Global setting** follows
`config.reasoning_effort`; **Provider default** explicitly omits the request hint. The offered
levels are `none`, `low`, `medium`, `high`, `xhigh`, and `max`, subject to provider support.
`minimal` is not offered in GUI/web Settings or the sidebar; legacy raw values remain readable.
Changes are saved immediately and apply to the next message, not an already-running worker.

The optional per-chat `reasoning_effort` string is an override: missing/null means use the
global setting, while `""` explicitly means omit the provider option. The optional numeric
`last_response_tokens_per_second` stores only the last final API response's throughput.
Both fields survive chat save/reload and cumulative-usage updates across editions; neither
is a provider message field. New chats omit both. Switching tabs refreshes effort and metrics,
including clearing token labels for an empty/unmeasured chat.

The core final-response event adds optional `tokens_per_second`: API-reported
`usage.completion_tokens` for that final response divided by monotonic wall time for its
successful HTTP request through complete body consumption. Do not divide accumulated turn
usage or time the whole tool loop. The rate includes latency, prompt processing, and reasoning;
it excludes preceding API calls, tool execution, human confirmation waits, and retry backoff.
No provider-specific generation-duration heuristic is used. Missing usage or invalid duration
means no rate (`—`); zero output tokens is a valid zero rate. The GUI saves the metric even
when final text is empty. Existing cumulative `chat.usage` remains separate.

### Right-Top Pane (Chat View)
- Markdown-rendered chat messages via `QTextBrowser`
- **User messages:** bold dark-blue `🧑 You` label, plain body text
- **Assistant messages:** bold dark-green `🤖 Assistant` label, markdown-converted body
- **Tool blocks:** collapsed by default (`▶ Tool: name [args…]`); click to expand and show args + result
- **Reasoning cards** (collapsible) above an assistant message that returned reasoning, including a reasoning-only message (a tool-call round writes no narration — the card is the whole of that message); **notice / error cards** for harness messages, never labelled as the assistant
- Syntax-highlighted code blocks via custom HTML rendering
- Follows new output by default and stays on the last line as it arrives. Scrolling back (wheel, keyboard, scrollbar) holds the reading position, and coming back to the bottom resumes following. Intent comes from real input events only — a re-render must never flip the mode — and the held position is a document position, not a pixel offset, so output growing below it (or an image finishing its load above it) does not drag the view. A scrollbar drag defers re-rendering until the thumb is released. Every render settles on the **laid-out** end of the document (`documentLayout()->documentSize()`, computed before returning), never on the scrollbar's own maximum: `setHtml()` resets the bar and reports a guessed range until Qt's lazy layout finishes, so settling on it painted the window at the wrong place and again a tick later — the streaming flash. `revealHits()` (a search jump) marks the search words in the hit messages, anchors the first and holds position until the next send — so every user/assistant `appendMessage` passes its `chat["messages"]` index as `source`

### Right-Bottom Pane (Chat Input)
- **Attach button** — Opens file picker; supports text files and images
- **Image paste** — Clipboard images pasted directly into the chat
- **Text input** — Multi-line text area; Enter to send, Shift+Enter for newline
- On send: attached file contents are injected into the message

---

## ChatView Rendering

The `ChatView` widget (`QTextBrowser`) renders messages as HTML with inline CSS:

| Message type | Appearance |
|---|---|
| User | Bold dark-blue `🧑 You` label, plain body (HTML-escaped, `white-space: pre-wrap`) |
| Assistant | Bold dark-green `🤖 Assistant` label, markdown-converted body |
| Tool block (collapsed) | `▶ Tool: name [args…] (running…)` — clickable toggle link |
| Tool block (expanded) | `▼ Tool: name` + **Arguments:** `<pre>` block + **Result:** `<pre>` block |

### Markdown Pipeline

`markdownToHtml()` applies transforms in order:

1. **HTML-escape** the entire input (`toHtmlEscaped()`) — prevents literal `< > " &` from breaking QTextBrowser's HTML parser
2. **Fenced code blocks** — ` ```lang\n...\n``` ` → `<pre><code>...</code></pre>`
3. **Tables** — `| a | b |` rows → `<table>` HTML
4. **Inline code** — `` `code` `` → `<code>code</code>`
5. **Bold** — `**text**` → `<b>text</b>`
6. **Italic** — `*text*` → `<i>text</i>`
7. **Qt table hack** — `<table>` → `<table cellspacing="0">` (Qt doesn't support `border-collapse: collapse`)
8. **Paragraphize** — split on `\n\n`, wrap plain text in `<p>`, convert `\n` to `<br>`; leave block HTML elements untouched

### Tool Block Toggling

Tool calls are stored as unified `tool_block` messages (not separate `tool_request` + `tool_result`). An `m_expandedTools` QSet tracks which blocks are expanded. Clicking the `▶/▼` toggle link calls `mousePressEvent` which flips the set and re-renders.

---

## CLI Interface

The CLI binary (`pengy-cli`) provides an interactive REPL and single-shot mode. It uses the Rust core directly (no FFI).

### Entry Points

```bash
# Interactive REPL
pengy-cli

# Single-shot
pengy-cli "What is the capital of France?"

# Single-shot without saving
pengy-cli --no-save "quick question"
```

Flags (shared with the Python and C++ CLIs): `--no-save`, `-n/--new`, `-c/--continue`, `-i/--interactive`, `--model NAME`, `--system MSG`, `--output pretty|raw|json|silent`, `--config-dir PATH`, `-v/--version`. `--model` and `--system` are in-memory overrides — they never modify `settings.json`.

### Invocation: where the prompt comes from

*Conformance: required. The Python edition is the reference; its
`tests/test_cli_invocation.py` drives this table end to end, and
`plan_invocation()` in `cli/src/main.rs` is the pure decision both compiled
editions test row by row.*

A prompt is read from argv, or from stdin when stdin is a pipe or a redirected
file. Nothing is inferred from the *absence* of a prompt alone: a non-terminal
stdin with nothing on it is an error, never a REPL nobody can see or answer.

| stdin | prompt source | behaviour |
|:--|:--|:--|
| pipe or redirect, with content | stdin, as **one turn** | single-shot, **ephemeral** (fresh in-memory chat, nothing written) |
| pipe or redirect, empty | — | **exit 2**, `error: no prompt given on argv or stdin` |
| `/dev/null`, a closed descriptor, no stdin | — | **exit 2** — the cron/systemd case |
| a terminal, no prompt | — | REPL, resuming the newest chat |
| argv (`pengy-cli "q"`, `… -- "q"`) | argv | single-shot; history kept unless `--no-save` |
| `-i` / `--interactive` | argv prompt runs as the session's first line | REPL (the escape hatch for scripted `/command` sessions) |

Two rules carry the table, and both are easy to get wrong in a fix:

1. **Ephemeral keys on the prompt's *source*, not on "stdin is not a TTY".** A
   cron entry, a systemd unit and `< /dev/null` all run without a terminal, and a
   caller that passes its prompt as argv must keep recording history there. A
   prompt that arrived on stdin, and only that, makes the run ephemeral.
2. **An explicit state flag beats the piped default.** `printf … | pengy-cli -c`
   resumes and saves, and `-n` persists, because the caller asked.

The whole pipe is one turn. The REPL reads a line at a time, so a three-line
prompt used to become three API calls, each re-sending everything before it.

### Chat state: `--no-save`, `--new`, `--continue`

State is explicit in both directions. `--no-save` used to govern only the *write*
side, so a script could avoid persisting a chat and still inherit a 400k-token
conversation it never asked for; it now means "load nothing and save nothing",
including the empty record `create_chat()` used to leave behind.

| invocation | loads | saves |
|:--|:--|:--|
| `pengy-cli` (terminal, no flags) | newest chat | yes |
| `pengy-cli --new` | nothing | yes |
| `pengy-cli --no-save` | **nothing** | **no** |
| `pengy-cli --continue` | newest chat | yes |
| `pengy-cli -c --no-save` | newest chat | no (read the last session, dirty nothing) |
| `printf … \| pengy-cli` | nothing (piped default) | **no** (piped default) |
| `printf … \| pengy-cli -c` | newest chat | yes (explicit beats the default) |

In an ephemeral session nothing at all reaches the store — not the turn, not the
mid-turn progress saves, not a `/rename`, `/redact`, `/compact` or `/new`. The
chat lives in memory and is gone when the process exits.

### Interactive Mode

On startup:
1. Loads the most recent per-chat record from `chats/` (or creates a new one if none exist)
2. Shows a welcome banner with model name and tool confirmation status
3. Enters the REPL loop: prompt → send → stream events → loop

The main thread drives the tokio channel receiver. Tool confirmation blocks on user input with a 3-choice menu: Execute / Yes to all this turn / Decline.

### Single-Shot Mode

1. Creates a throw-away chat (persisted unless `--no-save` is passed, or unless the prompt came from stdin)
2. Sends the prompt, drives the conversation to completion, and exits
3. Useful for scripting: `pengy-cli "summarize this file" && pengy-cli "translate to French"`
4. Resumes a conversation only with `--continue` — a single-shot run never inherits one just because a session exists

### Slash Commands

| Command | Description |
|---------|-------------|
| `/help` | Show the command reference table |
| `/new` | Start a new chat session |
| `/show [n]` | Show the full conversation (optional: last n messages) |
| `/tail [n]` | Show the last n messages (default 5) |
| `/rename <title>` | Rename the current chat (marks the title `"user"`) |
| `/title` | Generate a title with the configured model (marks it `"model"`) |
| `/clear` | Clear the terminal screen |
| `/export [path]` | Export the current chat as Markdown |
| `/yolo [all\|safe\|none]` | Set tool confirmation: all (YOLO), safe (read-only), none — cycles if no arg |
| `/config` | Show current configuration (base URL, model, timeout, etc.) |
| `/model <name>` | Switch models (e.g. `/model llama3.2`) |
| `/models` | Fetch available models from the endpoint's `GET /v1/models` |
| `/baseurl <url>` | Change the API base URL |
| `/apikey <key>` | Set the API key |
| `/timeout <sec>` | Set tool execution timeout |
| `/agent <string>` | Set the user agent string |
| `/context-keep <n>` | Set context elision keep-turns (0 = keep all) |
| `/system [message]` | Show or set the system message template |
| `/list` | List recent chats with index, title, message count, and creation date |
| `/load <index> [msg#]` | Load a chat by its `/list` index; with `msg#` (as `/search` and `/show` number messages), print that message with the last search's words marked instead of the last 3 |
| `/search <words>` | Search titles and user/assistant messages (Pengy/spec.md "Chat Search"); results numbered with their `/list` index, snippets with `#msg` |
| `/delete <index>` | Delete a chat by its `/list` index |
| `/compact` | Elide old tool results to free context window space |
| `/auto-compact [off\|auto\|<tokens>] [percent]` | Show/set proactive compaction for the selected model |
| `/llm-timeout <sec>` / `/download-max <mb>` | Set LLM request timeout / default download cap |
| `/redact [n]` | Delete the last n messages (default 1) — repeatable up to the top |
| `/tasks` | List saved prompt-template Tasks |
| `/task <#>` | Run a Task by its `/tasks` index, prompting for any `%placeholders%` |
| `/attach` | Attach a text file (or use `@path` inline in your prompt) |
| `/attachments` | Show durable attachment-storage usage (read-only) |
| `/about` | Show edition, version and links |
| `/quit`, `/exit`, `/q` | Exit the CLI |

### File Attachments

The `@path/to/file` syntax anywhere in a message reads the file's contents and injects it as a fenced code block before the user's prompt.

---

## Web Interface

The Web binary (`pengy-web [port]`) runs an Axum HTTP server (default port 5000) with a Bootstrap 5 UI. Intended for single-user personal use; SSL and authentication are expected to be handled by a reverse proxy (nginx).

### Entry Points

```bash
pengy-web                            # localhost:5000
pengy-web --port 8080                # custom port (a bare `8080` is still accepted)
pengy-web --port 8080 --host 0.0.0.0 # expose beyond localhost (no auth — trusted networks only)
pengy-web --trusted-host pengy.example.com   # public hostname when reverse-proxying
pengy-web --config-dir PATH          # custom config directory
```

The server prints its URL on startup; it does not auto-open a browser.

### Layout

```
┌──navbar: 🐧 PengyR  [model] [Confirm badge]  [⚙]──────────┐
│                                                             │
│  ┌─sidebar (260px)─┐  ┌─chat area──────────────────────┐  │
│  │  [+ New Chat]   │  │  message history (scrollable)  │  │
│  │  [🔍 Search   ] │  │                                │  │
│  │  💬 Chat 1 [×] │  │  User bubble (right-aligned)   │  │
│  │  💬 Chat 2 [×] │  │  🔧 tool card (collapsed)       │  │
│  │  💬 Chat 3 [×] │  │  Assistant bubble (markdown)   │  │
│  └─────────────────┘  │                                │  │
│   (offcanvas on mob.) │  ┌──input + [Send]────────────┐│  │
│                        │  └────────────────────────────┘│  │
│                        └────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────┘
```

- **Sidebar** — New Chat, the search box (Ctrl+K; `templates/chat-search.js`, shared with the other editions) and the chat list. Each row's chat bubble is the Edit Chat button (a pencil on hover): rename, Generate (`POST /chat/:id/title/generate`, which only suggests), Export.
- **Search jumps** — results link to `/chat/:id#hits=<i>,<j>&terms=<JSON>`; user/assistant turns carry `id="msg-<index>"` (index into the stored messages, counted before the dangling-tool-call repair) and `templates/search-hits.js` marks the words and scrolls to the first hit.
- **Theme** — `<html data-bs-theme="…" data-theme-mode="…">` from the shared `theme_mode`; `templates/theme-head.html` (shared with PengyCPP) resolves `system` before the stylesheets and defines the `--pengy-*` colour tokens. Settings has a Theme select.
- **Model output** — `render_markdown()` escapes HTML before applying markdown, and links/images keep only `http`, `https`, `mailto`, `file` or scheme-less URLs (`safe_url`).

### Routes

| Method | Path | Description |
|--------|------|-------------|
| GET | `/` | Redirect to most recent chat (or create new) |
| POST | `/chat/new` | Create a new chat session |
| GET | `/chat/:id` | Render chat page (server-side history) |
| POST | `/chat/:id/send` | Append user message, start WebWorker |
| GET | `/chat/:id/stream` | SSE endpoint — streams events until final response |
| POST | `/chat/:id/confirm` | Unblock tool confirmation (confirmed/declined/yolo) |
| POST | `/chat/:id/sudo` | Provide sudo password to blocked worker |
| POST | `/chat/:id/stop` | Cancel running generation for a chat |
| POST | `/chat/:id/delete` | Delete chat and redirect to index |
| GET | `/chat/:id/export` | Download the chat as a Markdown file |
| GET | `/chat/:id/export/:format` | Export bundle (with attachments) |
| POST | `/chat/:id/rename` | Rename a chat (marks the title `"user"`) |
| POST | `/chat/:id/title/generate` | Suggest a model-generated title (Edit Chat); saves nothing |
| POST | `/chat/:id/redact` | Delete the last N raw messages (default 1); 409 while a turn is in flight |
| POST | `/chat/:id/command` | Web slash commands typed in the chat input |
| GET | `/tasks` | List saved prompt-template Tasks with their placeholders |
| POST | `/tasks/render` | Render a Task's template with the given placeholder values |
| GET | `/search?q=<words>` | Chat search: `{results: [...], truncated}` |
| GET | `/models` | Fetch available models from the endpoint (settings page Fetch button) |
| GET | `/files?path=` | Serve a local file the model linked |
| GET | `/attachments/:digest/:derivative` | Serve a durable attachment's display derivative |
| GET/POST | `/settings` | View/update all config fields |
| GET | `/about` | About page |

### SSE Event Types

| Type | Payload | Browser action |
|------|---------|---------------|
| `assistant_message` | `html` | Append the narration written alongside tool calls (includes the collapsed reasoning card when the message carries reasoning) |
| `tool_request` | `name`, `args`, `auto_approved` | Append tool card; if not auto-approved, show confirmation modal |
| `question_request` / `question_result` | questions / answers | `ask_user_question` card |
| `request_started` / `retrying` / `context_compacted` / `notice` | status fields / message | Status line during backoff; notice card |
| `tool_result` | `content`, `declined` | Update tool card body and badge |
| `delta` | `tail`, plus `html` only when the settled-block HTML changed | Update the live assistant bubble: committed markdown HTML + plain growing tail |
| `reasoning_delta` | `text` | Append live thinking to the live reasoning card; hidden once answer text starts |
| `stream_reset` | `message` | Discard the live bubble (mid-reply drop before the one retry); show a notice |
| `final_response` | `html`, `usage`, `cumulative_usage` | Replace any live bubble with the assistant bubble; `cumulative_usage` (running total across the chat, via `chat_manager::add_usage`) updates the navbar token badge |
| `sudo_request` | `host` (string, or null for local) | Show sudo password modal naming the host |
| `error` | `message` | Append error alert, re-enable input |
| `keepalive` | — | SSE comment (`: keepalive`); browser ignores |

### Tool Confirmation Flow (Web)

```
SSE sends tool_request (auto_approved=false)
       │
       ▼
Browser shows Bootstrap modal (tool name + args JSON)
       │
       ├── Execute              → POST /confirm {confirmed: true}
       ├── Yes to all this turn → POST /confirm {confirmed: true, yolo_turn: true}
       └── Decline              → POST /confirm {confirmed: false}
              │
              ▼
       WebWorker command channel receives → generator resumes
```

### Worker Model

Each active chat gets a `WebWorker` that spawns a tokio task driving `llm_client::chat()`. The worker forwards `LlmEvent`s to an SSE channel and receives confirmations/sudo passwords via a command channel. Workers are stored in a shared `HashMap<String, Arc<WebWorker>>` and cleaned up when the SSE stream drains.

---

## Message Flow

```
User types message → Enter
       │
       ▼
User message appended to chat view and message history
       │
       ▼
System message rendered (templates filled) and prepended
       │
       ▼
LLM API call (streamed by default; stream: false = one full response)
       │
       ├── No tool calls → render final response → save chat
       │
       └── Tool call(s) → confirm/execute loop → final response → save chat
```

**Note:** The system message is **not** stored in `chat["messages"]` — it is prepended at request time so templates are always fresh.

---

## Tool Confirmation Flow

```
LLM responds with tool_calls
       │
       ├─ tool_confirmation = "all" ──► auto-approve → execute → loop
       │
       ├─ tool_confirmation = "safe" & tool is read-only ──► auto-approve → loop
       │
       └─ Otherwise
              │
              ▼
        Modal dialog (tool name + full JSON args)
              │
              ├── Execute              → execute → feed result → loop
              ├── Yes to All This Turn → execute + yolo for rest of turn → loop
              └── Decline              → "Tool execution was declined by user." → loop
```

Each frontend handles tool confirmation differently:

- **GUI:** The `ChatWorker` (on a `QThread`) calls `pengy_llm_chat_run()` which blocks when it needs tool confirmation. The Rust side sets `ConfirmState.status = 1` (pending) and spins (5ms). The Qt main thread shows a modal dialog and on user choice sets `status = 2` (confirmed) or `3` (declined).
- **CLI:** The main thread calls `blocking_recv()` on the event channel. When a `ToolRequest` arrives that needs confirmation, it prompts the user (1/2/3) and sends the result on the confirm channel.
- **Web:** The `WebWorker` task receives events and forwards them as SSE. When confirmation is needed, it blocks on a command channel. The browser POSTs to `/chat/:id/confirm` which sends the command.

---

## Settings Dialog (Desktop)

Five tabs (same layout in all three editions):

| Tab | Fields |
|-----|--------|
| **UI** | UI Scale (75–200%, takes effect on relaunch); Theme mode (System / Light / Dark); Accent color; **Bulk Rename Chats** (warning with a "rename all again" checkbox, then a progress dialog; resumable via `title_source`) |
| **LLM** | Base URL; API Key (masked, stored in settings.json); Model (editable combo, **Fetch** calls `GET /v1/models`); System Message; Reasoning effort; Preserve reasoning; LLM timeout; Proactive compaction (mode and window for the selected model, threshold for all) |
| **Tools** | Tool Confirmation (YOLO / Safe / None); Keep tool results; Tool timeout (-1 = none); Max tool output; Max download; User Agent |
| **Extras** | Skills folder, Install Skills, Add to System Message, Open Folder, Browse BotSkills — local operations only |
| **About** | Edition, version, links, license |

---

## Data Storage

Shared with Python Pengy and PengyCPP at `~/.config/pengy/`.

### Settings File: `~/.config/pengy/settings.json`

```json
{
  "base_url": "http://127.0.0.1:11434/v1",
  "api_key": "",
  "model": "",
  "system_message": "You are a helpful assistant named Pengy. The current date is {date} and the user is {username} on host {hostname} which is {osinfo}.",
  "tool_confirmation": "none",
  "reasoning_effort": "",
  "preserve_reasoning": false,
  "context_keep_turns": 0,
  "attachment_context_keep_turns": 4,
  "ui_scale": 100,
  "theme_mode": "system",
  "theme_accent": "default",
  "user_agent": "PengyAgent/1.0",
  "llm_timeout": 300,
  "tool_timeout": 300,
  "tool_output_max_chars": 250000,
  "download_max_mb": 100,
  "image_max_dimension": 4096,
  "image_max_mb": 4.5,
  "image_quality": 85
}
```

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `base_url` | string | `http://127.0.0.1:11434/v1` | OpenAI-compatible API endpoint — a local Ollama server by default |
| `api_key` | string | (empty) | API key; a local server needs none |
| `model` | string | (empty) | Model name. No default on purpose: a local server ships no model, so an unset model makes Pengy print "pick a model" instructions (`/models`, `/model <name>`) instead of sending `model: ""` |
| `system_message` | string | (see above) | Template; `{date}`, `{username}`, `{hostname}`, `{osinfo}` filled at send time |
| `tool_confirmation` | string | `"none"` | `"all"` (YOLO), `"safe"` (read-only auto), `"none"` (prompt all) |
| `reasoning_effort` | string | `""` | Passed as `reasoning_effort` on API calls when set (`none`…`max`; `""` = provider default) |
| `preserve_reasoning` | bool | `false` | Keep reasoning fields on assistant messages sent back to the API |
| `stream` | bool | `true` | Stream replies as they arrive (GUI, CLI, Web). `false` restores the classic all-at-once render; the persisted message is identical either way |
| `context_keep_turns` | int | `0` | Recent turns whose tool results are kept; older ones elided. 0 = keep all |
| `attachment_context_keep_turns` | int | `4` | Recent turns whose durable image attachments are resolved into provider requests; `0` sends no historical attachments |
| `ui_scale` | int | `100` | Sets `QT_SCALE_FACTOR` on next launch (75/100/110/125/135/150/175/200); CLI ignores it |
| `theme_mode` | string | `"system"` | Theme for the desktop app and the web UI: `"system"`, `"light"`, or `"dark"` |
| `theme_accent` | string | `"default"` | Desktop accent color (`default`/`blue`/`teal`/`green`/`orange`/`red`/`pink`/`purple`) |
| `user_agent` | string | `PengyAgent/1.0` | User-Agent header for HTTP requests |
| `llm_timeout` | int | `300` | HTTP timeout in seconds for each LLM API request: total wall clock per attempt for a batch request, the longest silence between chunks for a streamed one (`reqwest` `timeout()` vs `read_timeout()`) |
| `tool_timeout` | int | `300` | Timeout in seconds for tool execution (-1 = no timeout) |
| `tool_output_max_chars` | int | `250000` | Tool output longer than this is snipped head+tail. 0 = no limit |
| `download_max_mb` | int | `100` | Default maximum download size for `download_file` in MB. Per-call `max_size_mb` overrides it; `0` = no limit |
| `image_max_dimension` | int | `4096` | Attached images are downscaled so neither side exceeds this (px) |
| `image_max_mb` | float | `4.5` | Attached images are re-encoded until under this size (MB) |
| `image_quality` | int | `85` | JPEG quality (0–100) used when re-encoding attached images |

Also persisted, with the same names and meanings as in `Pengy/spec.md` ("Settings File"): `auto_context_recovery`, `recovery_keep_turns`, `output_token_limit`, `output_token_parameter`, `context_window`, `context_windows`, `context_window_modes`, `context_window_auto`, `compact_at_percent`, `empty_reply_thinking_off`, `empty_reply_thinking_off_models`, `skills_dir`.

### System Message Templating

`config::render_system_message(template)` is called at send time (not at save time), so `{date}` always reflects today. Variables:

| Placeholder | Source |
|------------|--------|
| `{date}` | `jiff::ZonedDateTime::now().strftime("%B %d, %Y")` |
| `{username}` | `whoami::username()` |
| `{hostname}` | `hostname::get()` |
| `{osinfo}` | `std::env::consts::OS` + `std::env::consts::ARCH` |

### Chat and attachment storage

**Conformance: required.** The current shared layout is defined in the canonical Python spec's
**Data Storage** section and is not the old single `chats.json` layout: authoritative chats live
one-per-file at `~/.config/pengy/chats/<uuid>.json`; `chats/index.json` is a rebuildable summary
cache. Legacy `~/.config/pengy/chats.json` is imported as a compatibility seed only, and deletion
must also remove its old entry so it cannot resurrect. Chat messages retain `user`, `assistant`
(including `tool_calls`), and `tool` roles; optional `chat.usage` is cumulative token usage.
Optional `chat.reasoning_effort` and `chat.last_response_tokens_per_second` follow the per-chat
control contract above and are preserved by chat storage and usage accumulation. Optional `chat.model` (per-tab
override) and `chat.title_source` (`"model"`, `"user"`, or absent — see `Pengy/spec.md`) round-trip
the same way (`Chat.title_source`, `ChatSummary.title_source`, always written to the index).

Image attachments are durable content-addressed references in `message.attachments`, with source
objects and display/thumbnail derivatives under `~/.config/pengy/attachments/`. Never persist
base64 image payloads in chat JSON. Preserve unknown reference fields, validate `sha256:<digest>`
paths before loading/serving, and resolve only bounded recent image turns into provider content
parts. See the canonical attachment schema and path contract in `Pengy/spec.md`.

---

## Tools

All 16 tools from Python Pengy are implemented in Rust (`src/tools.rs`):

| Tool | Read-only | Description |
|------|:---:|-------------|
| `read_file` | ✅ | Read a local text file. Expands `~`; `offset`/`limit` page through long files. |
| `read_image` | ✅ | Look at an image file (screenshot, photo, diagram, chart) — added to the conversation for the model to see directly. PNG, JPEG, GIF, WebP, BMP, TIFF; large images are downscaled automatically. |
| `read_multiple_files` | ✅ | Read up to 20 files at once; per-file budget follows `tool_output_max_chars`, with a 5× total batch budget. |
| `write_file` | ❌ | Write content to a file (creates parent dirs). |
| `replace_in_file` | ❌ | Exact string replacement; must match exactly once. |
| `apply_changes` | ❌ | Transactional multi-file exact-text edits; all-or-nothing, `dry_run` diff preview. |
| `run_bash` | ❌ | Execute a bash command (optional `cwd`; optional `host` runs it over ssh; sudo via `SUDO_ASKPASS` with passwords cached per host). On Windows remote-only: `host` is required. |
| `run_powershell` | ❌ | Windows only. Run a PowerShell script locally (optional `cwd`); see "Windows tool surface". |
| `run_python` | ❌ | Write code to temp file and execute with `python3` (optional `cwd`). |
| `web_search` | ✅ | DuckDuckGo search via `primp` (browser-impersonating HTTP, 5s timeout). |
| `download_file` | ❌ | Stream a file to a configurable directory (default `~/Downloads/`) with configurable size limits. |
| `fetch_url` | ✅ | Fetch URL text content (strips HTML; global output limit with optional `max_chars`). |
| `directory_tree` | ✅ | Visual directory tree (Unicode box-drawing, 500 entry cap). |
| `search_content` | ✅ | Literal text search by default, or regex when `regex=true`, with context lines and region grouping. |
| `glob` | ✅ | Find files by glob pattern (`**/*.py`); respects skip dirs (`.git`, `node_modules`, etc.). |
| `todowrite` | ✅ | Structured task list (`[ ]`/`[→]`/`[✓]`) for tracking complex multi-step operations. |
| `ask_user_question` | — | Ask the user clarifying multiple-choice questions. Handled by the harness, never reaches `execute_tool`. |

Tool execution runs on the tokio runtime via `tokio::task::spawn_blocking` for CPU/IO-heavy operations. Sudo password is cached in memory for the duration of the LLM run and cleared when the run completes.

**Binary output guard:** `snip_tool_output()` — the shared truncation point for `run_bash`, `run_python`, `directory_tree`, `search_content`, and `glob` — runs a `looks_binary()` heuristic first (a NUL byte anywhere in the first 4KB, or a non-printable/control-character ratio over ~25%) and blocks the output outright with a short diagnostic instead of loading a binary blob into context. `run_bash`/`run_python` decode command output leniently (`String::from_utf8_lossy`) rather than strictly, so output that isn't valid UTF-8 reaches the guard as text instead of vanishing or erroring.

**Argument validation, safe writes, line endings, search coverage:** shared with the other editions and specified in `Pengy/spec.md` ("Tools"). `ask_user_question` is checked against its schema by `tools::validate_question_arguments` before the user is asked; a CLI with no TTY answers it with `NO_USER_ANSWER` (see `Pengy/spec.md`, `ask_user_question`). `tool_args::normalize_arguments()` (called first in `execute_tool_inner`) coerces unambiguous slips and rejects unknown/misplaced/missing keys before any handler runs; `llm_client` keeps malformed tool-call JSON as `{"_raw_arguments": …}` (`tool_args::parse_raw_arguments`) so the model is told instead of the tool running with `{}`. `StagedWrite` backs `write_file`/`replace_in_file`/`apply_changes` (temp file + rename, mode/owner kept, symlinks followed, read-only targets refused); `apply_changes` stages every file before renaming any and returns a difflib-format unified diff (`unified_diff`). `match_newlines` keeps CRLF files CRLF. `download_file` streams to a temp file renamed into place only on success. `search_content` sniffs content (NUL in the first 8 KB, >10 MB) instead of an extension allowlist, searches hidden directories but prunes the noise list (never the root), and matches `file_glob` against the relative path when it contains `/`. `glob` matches the whole relative path (`glob_to_regex`). Regression tests: `hardening_tests` in `tools.rs`.

---

## App Identity

- **Application name:** "PengyR" (set via `QApplication::setApplicationName("PengyR")`)
- **Icon:** `pengy.png` (256×256) — loaded at startup via `QApplication::setWindowIcon`
- The desktop app shows in taskbar, alt-tab, and window decorations on X11/XWayland. On native Wayland, the provided `pengy.desktop` file may be needed for taskbar icon.
- The CLI uses no icon but displays the penguin emoji (🐧) in its welcome banner.

---

## Build & Packaging

### Linux Native

```bash
./build_linux.sh
# → gui/build/pengy          (~13 MB, links Rust statically, Qt6 dynamically)
# → target/release/pengy-cli  (standalone binary)
# → target/release/pengy-web  (standalone binary)

# Install CLI + Web to ~/.local/bin/
./install.sh --prebuilt
```

### Linux AppImage (GUI only)

```bash
./build_linux.sh
cd appimage && ./build.sh
# → PengyR-x86_64.AppImage  (~41 MB, fully portable)
```

The AppImage bundles:
- The `pengy` binary (~13 MB, Rust statically linked)
- Qt6 shared libraries + platform plugins (XCB + Wayland)
- Wayland shell integration plugins (xdg-shell, wl-shell, etc.)
- Wayland graphics integration + decoration plugins
- Image format plugins (JPEG, GIF, ICO, SVG)
- Network/SSL dependencies

### Linux .deb

```bash
./build_deb.sh
# → pengy_<version>_amd64.deb
```

### macOS

```bash
brew install qt@6 cmake
./build_macos.sh [arm64|x86_64]
# → Pengy.app
# → PengyR-macOS-<arch>.dmg
```

### Windows

```
build_windows.bat
# → gui\build_windows\Release\pengy.exe
# → PengyR-Windows\ (bundled with windeployqt)
```

---

## Design Decisions

**Rust core + C FFI instead of pure Rust GUI:** The Rust GUI ecosystem (egui, iced, slint) lacks the maturity of Qt for complex desktop applications. Qt6 via C++ provides a proven widget toolkit with native look-and-feel on all platforms. The C FFI boundary is thin — C strings (JSON), bools and two small shared structs; `gui/pengy_ffi.h` is the authoritative list.

**Static linking of Rust core:** The Rust library is compiled as a static archive (`.a` / `.lib`) and linked into the Qt6 binary. This eliminates runtime Rust dependencies in the final binary. The trade-off is a larger binary (~13 MB) but simpler deployment.

**Blocking LLM call on QThread:** Instead of the Python generator pattern, the Rust `pengy_llm_chat_run()` blocks the calling QThread until the conversation ends. Events are pushed via a C callback. Tool confirmation uses a shared struct + busy-wait (5ms spin) rather than a condition variable, because tokio async and blocking condvars don't compose well. The 5ms spin is negligible for an app that's already waiting on network I/O.

**Qt native markdown instead of a markdown library:** Qt's `QTextBrowser` supports a subset of Markdown natively (bold, italic, links, code). Custom regex transforms add fenced code blocks, tables, and paragraph breaks. This avoids pulling in a Rust or C++ markdown library that would need to match Python's `markdown` + `pygments` output.

**Context management:** ported from Python Pengy, whose spec owns the policy ("Context-overflow recovery", and the `auto_context_recovery` / `compact_at_percent` / `context_window*` settings). `context_recovery.rs` recovers from a provider context-limit error by summarising older turns into a checkpoint in the provider-request copy — the persisted chat and its tool IDs stay intact and tools are not rerun; `context_pressure.rs` and `context_windows.rs` add proactive compaction once a request reaches `compact_at_percent` of the selected model's window (explicit, or discovered when the mode is `auto`). CLI, GUI and web show `context_compacted` progress. This is separate from the per-tool output cap and `context_keep_turns` elision.

**Message schema compatibility:** Chat messages use the same JSON schema as Python Pengy — `{"role": "user", "content": "..."}`, `{"role": "assistant", "content": "...", "tool_calls": [...]}`, `{"role": "tool", "tool_call_id": "...", "content": "..."}`. The internal ChatView representation uses unified `tool_block` messages (combining request + result) for rendering, but the persisted format matches the Python version exactly.

**Streaming by default, batch as fallback (v1.18.0):** The LLM client requests a streamed
completion by default (`stream: true`). Deltas are **view events only** (never persisted,
never executed, never sent back); the chunk stream is reassembled into the ordinary
completion shape so the length/context checks, tool loop, retry policy and persistence run
the batch code unchanged. `stream: false` restores batch requests exactly. Same contract as
the Python edition (`pengy/core/llm_client.py::_stream_request`): coalesced 64-char / 0.05 s
`delta` and `reasoning_delta` events; a post-delta drop emits `stream_reset` and retries
once, a second drop raises the `stream_interrupted` error and nothing partial is saved (the
second drop has no reset of its own — one `stream_reset` per turn); a pre-delta failure goes
through the ordinary transport retry ladder (timeout/unreachable budgets, `retrying` notice,
no reset), never the mid-stream path; `stream_options.include_usage` (400 → retry once
without it); tool-call fragments buffered until the stream ends. `llm_timeout` follows the
Python spec's rule per transport: total wall clock per attempt for batch, the longest
silence between chunks when streaming (`read_timeout`, not a total deadline). Frontends
render settled
markdown blocks (`stream_markdown::stream_markdown_prefix`) as markdown and the growing tail
as plain text; live reasoning shows in the reasoning card, expanded until answer text starts.

**Sudo via `SUDO_ASKPASS`:** Same approach as Python Pengy — detect `sudo` in bash commands, prompt for password, then rewrite every `sudo` to `sudo -A` and point `SUDO_ASKPASS` at a 0700 script in a private temp directory that `cat`s a 0600 password file beside it (never an environment variable, which every child of the command could print). The directory is removed when the command ends, or by the CLI's signal path (`cleanup_askpass_helpers`). Password cached in memory for the duration of the LLM run. No PTY complexity. See Python Pengy's spec for why this replaced piping the password to stdin with a single `sudo -S` rewrite: that broke on pipelines, redirects, earlier stdin readers, and any second `sudo`.

**Windows tool surface (`run_powershell`):** Ported from Python Pengy (see its spec for the full rationale). `tool_definitions()` is `platform_tools(base_tool_definitions(), cfg!(windows), …)`: POSIX gets the base list unchanged; Windows gets `run_powershell` inserted before a remote-only `run_bash` (`host` required, and a local call is rejected by `windows_local_run_bash_error`); no other description names a shell, so nothing else changes. PowerShell is resolved once (`POWERSHELL`): `pwsh` on PATH, else `powershell`, else `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe`; never `cmd.exe`. The description states the version (5.1 gets a list of syntax differences) and the elevation state (`IsUserAnAdmin` from shell32); there is no Windows elevation flow. The script is written to a `pengy-<pid>-<nanos>.ps1` temp file and run as `<ps> -NoLogo -NoProfile -NonInteractive -Command <POWERSHELL_PRELUDE>`; the prelude (byte-identical with the other editions, no double quotes) reads the file as UTF-8, compiles it with `[ScriptBlock]::Create`, turns off progress output and pwsh's ANSI rendering, sets UTF-8 output, exits 1 on a parse error, and otherwise exits with `$LASTEXITCODE` (1 if the script throws). Tool subprocesses on Windows get `CREATE_NO_WINDOW` (`hide_console`), and `terminate_process_group` runs `taskkill /T /F` by absolute path. `powershell_tests` covers the surface and, when `pwsh` is on PATH (it runs on Linux too), the live prelude.

**Remote sudo (`run_bash` `host`):** Ported from Python Pengy (see its spec, "Remote sudo", for the full rationale). With `host` set, the command runs over `ssh -T -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=15 -- <host> sh -s`, and the remote wrapper script (`REMOTE_WRAPPER` / `kRemoteWrapper`, byte-identical across editions — a test pins its SHA-256) is written to ssh's stdin with the password, command and cwd substituted as POSIX single-quoted literals in a single pass. Nothing sensitive is on any argv; the wrapper recreates the askpass helper on the remote side and removes it on exit. Pengy never infers a host from `ssh …` text; hosts must match `[A-Za-z0-9._@:%-]+` without a leading `-`. The elevation rules and `sudo -A` rewrite are unchanged. The sudo provider receives the host (`Option<&str>`, `None` = local; the GUI receives it through `SudoState.host`) so every frontend's prompt names the machine; passwords are cached per host and a failed sudo authentication (classic sudo or sudo-rs wording, local or remote) evicts that host's entry. Stop: ssh runs in its own process group registered with the `ToolContext`, and Rust waits on the ssh process (output goes to temp files, never pipes) rather than on output EOF. The script is fed from a writer thread that hands `ChildStdin` back when done; it is dropped only after ssh exits, which is what closes the remote channel and fires the wrapper's watcher. Because the Qt GUI links the core into a C++ `main` (where SIGPIPE is not ignored), `ignore_default_sigpipe()` replaces a *default* SIGPIPE action with `SIG_IGN` before the first remote run so a write to a dead ssh fails with EPIPE instead of killing the app. Exit 255 with ssh's own error text gets a key-auth/known_hosts hint appended.

**System message templating at send time:** Templates are resolved fresh on every send so `{date}` is always accurate regardless of when the config was saved.

**Cargo workspace for multi-binary:** The core is a library crate (`lib` + `staticlib` + `cdylib`) at the workspace root. CLI and Web are separate binary crates in `cli/` and `web/` that depend on the core via `path = ".."`. This lets `cargo build --release` produce all three outputs, while CMake still finds `libpengy_core.a` in `target/release/` for the GUI.

**CLI with no TUI framework:** The CLI uses raw ANSI escape codes for colors instead of a TUI library. This keeps the binary small and avoids terminal compatibility issues.

**Web with embedded templates:** The Web UI builds its HTML in Rust rather than using a template engine. Keep SSE delivery replayable: append every event to the per-chat event log before notifying clients, assign monotonic event ids, and replay from `Last-Event-ID`/the explicit cursor. A completed turn may finish before the browser creates its EventSource, so subscriber presence must never decide whether an event is retained.

---

## Feature Parity (vs Python Pengy)

| Feature | Status | Notes |
|---------|:---:|-------|
| OpenAI-compatible LLM API | ✅ | Same API format and tool calling |
| 16 tools | ✅ | All tools ported |
| Qt6 desktop GUI | ✅ | Three-pane layout, markdown, tool blocks |
| CLI (interactive REPL + single-shot) | ✅ | Same slash-command set as Python, @path attachments |
| Web UI (SSE streaming) | ✅ | Axum + Bootstrap 5, mirrors Python Flask UI |
| File attachments (GUI) | ✅ | Image + text file support |
| Image paste from clipboard | ✅ | |
| Image download rendering | ✅ | Async HTTP fetch in QTextBrowser |
| Tool confirmation (YOLO/Safe/None) | ✅ | All three frontends |
| Sudo password support | ✅ | All three frontends |
| Context elision | ✅ | `elide_old_tool_results` wired to config |
| Binary output guard | ✅ | `looks_binary()` blocks binary blobs before they reach context (`run_bash`/`run_python`/`directory_tree`/`search_content`/`glob`) |
| Redact last message | ✅ | `redact_last_message()`; all three frontends, repeatable to an empty chat |
| Cumulative token usage | ✅ | `add_usage()`; persisted `chat.usage`, shown by all three frontends |
| Chat export to Markdown | ✅ | Edit Chat dialog (GUI), Edit Chat modal / navbar (Web), `/export` (CLI) |
| Edit Chat + Bulk Rename (`title_source`) | ✅ | All three frontends; `chat_title.rs` + FFI |
| Chat search + jump to message | ✅ | All three frontends; `chat_search.rs` + `pengy_search_chats` |
| Settings dialog + Fetch Models | ✅ | GUI dialog + Web settings page + CLI `/config` |
| Tasks (prompt templates) | ✅ | All three frontends — GUI Tasks dialog, CLI `/tasks` + `/task <#>`, Web Tasks modal — stored in shared `tasks.json` |
| Theme system (mode + accent) | ✅ | Desktop GUI (mode + accent) and Web UI (mode); `theme_mode`/`theme_accent` in settings.json |
| Reasoning effort / preservation | ✅ | `reasoning_effort`/`preserve_reasoning` settings |
| Skills system | ✅ | Skills are markdown docs loaded via system message (skill files ship in the Python repo) |

---

## Dependencies

### Rust Core (Cargo.toml)

| Crate | Purpose |
|-------|---------|
| `tokio` | Async runtime (multi-threaded, 4 workers) |
| `reqwest` | HTTP client (rustls with aws-lc-rs + platform verifier) |
| `primp` | Browser-impersonating HTTP client (TLS/JA3/JA4/HTTP2 fingerprinting) |
| `serde` / `serde_json` | JSON serialization |
| `scraper` | HTML parsing for `fetch_url` |
| `regex` | Pattern matching in tools and markdown |
| `walkdir` | Directory tree traversal |
| `jiff` | Date/time for system message templates (chrono is unmaintained -- RUSTSEC-2026-0543) |
| `uuid` | Chat session IDs |
| `dirs` | XDG config directory resolution |
| `once_cell` | Lazy statics |
| `futures-util` | Stream utilities for tokio channels |
| `url` | URL parsing |
| `image` | Image attachments and preprocessing |
| `sha2` / `base64` | Attachment content addressing and data URLs |

### CLI (cli/Cargo.toml)

| Crate | Purpose |
|-------|---------|
| `rpassword` | Secure sudo password input (no echo) |
| `rustyline` | Line editing, history and slash-command completion |
| `libc` | Signal handling (`sigwatch.rs`) |
| `reqwest` | `/models` endpoint fetch |
| `regex` | @path file attachment resolution |

### Web (web/Cargo.toml)

| Crate | Purpose |
|-------|---------|
| `axum` | HTTP framework (routing, SSE, forms) |
| `futures-util` | Stream construction for SSE |
| `regex` | Markdown-to-HTML conversion |
| `zip` | Chat export bundles |

### C++ GUI (CMakeLists.txt)

| Dependency | Purpose |
|-----------|---------|
| Qt6::Core | Foundation classes |
| Qt6::Widgets | GUI toolkit |
| Qt6::Network | Network information plugin |
| Qt6::Svg | Themed SVG icons |
| OpenSSL | SSL/TLS for Qt networking |

### Build Tools

| Tool | Purpose |
|------|---------|
| Rust (stable) | Compile core library |
| CMake ≥ 3.16 | Build Qt6 GUI |
| C++17 compiler | GCC ≥ 8, Clang ≥ 7, MSVC 2019+ |
| linuxdeploy + plugin-qt | AppImage bundling (Linux only) |

---

## License

MIT
