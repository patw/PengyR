# Configuration

PengyR stores its settings in `~/.config/pengy/settings.json`. This file is shared across all three interfaces (GUI, CLI, Web) and all three editions (Python, Rust, C++).

## Core settings

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `base_url` | string | `http://127.0.0.1:11434/v1` | API endpoint for your LLM provider (a local Ollama server by default) |
| `api_key` | string | `""` | API key (stored in plaintext). A local server needs none |
| `model` | string | `""` | Model name to use. Deliberately empty by default: a local server ships no model of its own, and Pengy asks you to choose one instead of sending an empty name |
| `system_message` | string | *(see below)* | System prompt with `{date}`, `{username}`, `{hostname}`, `{osinfo}` placeholders |
| `tool_confirmation` | string | `none` | `all` (auto-approve everything), `safe` (auto-approve read-only tools), `none` (confirm every call) |

## Advanced settings

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `reasoning_effort` | string | `""` | For models that support it: `none`, `low`, `medium`, `high`, `xhigh`, `max`. Empty string uses the provider default. |
| `stream` | bool | `true` | Stream replies as they arrive (GUI, CLI, Web). Turn it off (Settings → UI → **Stream replies as they arrive**) for the classic render-at-once reply. The stored message is identical either way. |
| `preserve_reasoning` | bool | `false` | When true, keeps provider-specific reasoning fields in chat history. The tagged opaque `openai-proxy/reasoning-v1` continuation envelope is always retained for same-model tool turns even when this option is false. |
| `tool_timeout` | int | `300` | Max seconds a tool can run before being killed. `-1` = no timeout. |
| `tool_output_max_chars` | int | `250000` | Max characters in tool output before head+tail snipping kicks in. `0` = no limit. |
| `max_tool_calls_per_turn` | int | `25` | Max tool calls the LLM can make in a single turn before PengyR forces a response. |
| `ui_scale` | int | `100` | GUI only. UI scale percentage (75, 100, 125, 150, 175, 200). Restart required for full native-widget scaling. |
| `theme_mode` | string | `system` | GUI only. `system` (follow OS), `light`, or `dark`. |
| `theme_accent` | string | `default` | GUI only. `default`, `blue`, `teal`, `green`, `orange`, `red`, `pink`, or `purple`. |
| `window_geometry` | string | `""` | GUI only. Base64 of Qt's saved window geometry (size, position, maximized/fullscreen state), written on close and restored on the next launch. Managed by the GUI; there is nothing to set by hand, and deleting the key resets the window to its default size and position. |

## Context pressure and reply recovery (all editions)

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `context_window` | uint | `0` | Explicit combined window in tokens. Zero is off unless discovery is explicitly opted in. |
| `context_windows` | map<string,uint> | `{}` | Per-model override, including zero to disable that model. Examples: local 262144, fast 1048576, constrained local 131072. |
| `context_window_modes` | map<string,string> | `{}` | Selected-model `off`, `auto`, or `explicit` override from Settings/CLI. Takes precedence over legacy global/map values; Off/Auto retain saved numeric windows. |
| `context_window_auto` | bool | `false` | Opt into bounded, route-cached discovery when no explicit override applies. |
| `compact_at_percent` | uint | `75` | Proactive prompt threshold percentage, 1–100. An explicit output reserve may lower it. |
| `empty_reply_thinking_off` | string | `""` | One reasoning-only empty-stop retry: `reasoning_effort` or `enable_thinking`, only when supported. Empty disables. |
| `empty_reply_thinking_off_models` | map<string,string> | `{}` | Per-model thinking-off mechanism override; empty disables that model. |

Proactive mode/window/threshold are available in Qt Settings (LLM tab), web Settings, and `/auto-compact [off|auto|tokens] [percent]`. The remaining advanced fields can be edited in JSON; no model table or legacy context-window default is used. Without valid reported usage, the first request stays reactive. Full policy, bootstrap, hysteresis, budget and parity caveats: [context recovery](context-recovery.md).

## Web-only settings

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `web_port` | int | `5000` | Port for the web UI |
| `web_host` | string | `127.0.0.1` | Bind address for the web UI |
| `trusted_hosts` | string[] | `[]` | Additional hostnames to accept for CSRF/DNS-rebinding checks. Set via `--trusted-host` CLI flag. |

## Default system message

```text
You are Pengy, a helpful AI agent. You have tools and skills.
The current date is {date} and the user is {username} on host
{hostname} which is {osinfo}. WARNING: ALWAYS look at
~/Personal/skills/skill_index.md before running web search,
bash, running code or url fetch! Skills should ALWAYS be used
over tools!
```

## Config file location

| Platform | Path |
|----------|------|
| Linux | `~/.config/pengy/settings.json` |
| macOS | `~/Library/Application Support/pengy/settings.json` |
| Windows | `%APPDATA%\pengy\settings.json` |

## How to edit

**GUI:** Click the ⚙ button in the sidebar. Changes apply immediately.

**CLI:** Use `/config` to view current settings, `/model <name>` to switch models. Edit `settings.json` directly for advanced fields.

**Web:** Click the ⚙ button in the top-right navbar. Changes apply immediately.

All three interfaces read from and write to the same file. You can switch between them freely — your settings follow you.

### Desktop per-chat controls

The GUI sidebar’s **Effort** dropdown overrides `reasoning_effort` for that chat only and applies to the next message. **Global setting** follows the saved default; **Provider default** explicitly sends no reasoning hint. Offered levels are Off / none, Low, Medium, High, Extra high, and Max; support depends on the model/provider. Minimal is no longer offered, though legacy raw configuration remains readable.

**Last: … tok/s** is the final API response’s output tokens divided by its successful request wall time. It includes network latency, prompt processing, and reasoning, but excludes earlier tool calls, tool execution, confirmation waits, and retry backoff. It is not pure decoding speed. Missing usage shows `—`; the last measurement is saved with the chat, separately from cumulative token totals.

### Turn timestamps and turn separation (GUI)

New user and assistant messages created in the desktop GUI carry an optional `ts` field in the chat file — local wall-clock time, `YYYY-MM-DDTHH:MM:SS`, the same format as the chat's own `created_at`. The desktop transcript draws it at the right end of the role label's line, and draws a rule between one exchange and the next so a long conversation reads as a series of turns rather than one wall of text.

Three properties are worth knowing:

- **It is never sent to a provider.** `ts` is display metadata, and the Rust core clears it in `provider_messages()` — the single place every request's message list is built, including context-recovery and image-retry rebuilds. No timestamp text and no `ts` key reaches the wire, so it costs no tokens and cannot influence a reply.
- **Older chats are untouched.** The field is optional; a message without it renders the label alone, with no timestamp element. Nothing is backfilled or migrated, so an existing chat keeps its messages and simply shows no times.
- **The date appears only when it is not today** — `09:30` within the current day, `Nov 15 14:02` otherwise. Within one sitting the clock time is what matters; a column of repeated dates is noise.

Written by the desktop GUI only. The CLI and web frontends preserve timestamps on existing messages, but do not display them or timestamp new messages.
