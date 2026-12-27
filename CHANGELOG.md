# Changelog

## v1.18.5 — 2026-12-27

- **Loose Markdown lists stay one list across blank lines.** A blank line between items made both renderers close the open list (`web/src/main.rs`, `gui/chatview.cpp`), so a blank-line-separated ordered list became one `<ol>` per item and every line rendered as 1. Blank lines now leave `ul`/`ol` open; the next non-list block or EOF closes it. Tests cover loose ordered/unordered lists and paragraph-closes-list controls in the web renderer and Qt chat view.
- **The Qt `ask_user_question` dialog now has the web/CLI free-text "Other" choice.** `gui/questionotherchoice.h` adds an Other radio plus text field per question; typing selects it, it defaults checked when options are empty, submit uses the trimmed field text, and all-blank answers cancel. `gui/mainwindow.cpp` wires it into each question's button group. Tests in `gui/tests/test_question_option_wrap.cpp`.
- **The Rust CLI accepts a free-text answer and `c` cancels at `ask_user_question`.** `cli/src/main.rs` keeps `1..N` option selection, adds `c`/`C` cancel, accepts any other nonempty text as the free-text "Other" answer, re-asks on blank/out-of-range input, and supports zero-option questions. Tests: parser unit test and PTY `question_accepts_free_text_other` in `cli/tests/typeahead.rs`.

## v1.18.4 — 2026-12-25

- **A previous turn's settled markdown never leaks into the next turn's streaming bubble.** `ChatView::renderStreaming()` cached the settled-markdown prefix HTML across turns and never cleared it on bubble start, `streamDiscard`, `streamMarkIncomplete` or `clear()`: whenever `committed` was empty — the whole thinking phase, and the first paragraph before a blank line, heading or fence settles — the render still returned the previous turn's cached HTML beneath the live reasoning card. The cache is now cleared on every bubble-lifecycle transition (`streamAppend`/`streamAppendReasoning` on a new bubble, `streamDiscard`, `streamMarkIncomplete`, `clear`), and the cached HTML is emitted only when `committed` is non-empty.
- **Dragging the scrollbar thumb no longer fights the stream.** `QScrollBar` emits `actionTriggered(SliderMove)` on every mouse move during a thumb drag; `onScrollAction()` did not ignore it and called `endDrag()` on the first pixel of movement, so the 120 ms streaming flushes rebuilt the document and reset the scrollbar mid-drag. `SliderMove` is now ignored in `onScrollAction()`, `applyAnchor()` forces layout and clamps the anchor position (a live reasoning card auto-collapsing shrinks the document, and an unclamped `setPosition()` fails and leaves the cursor at 0), and `noteUserScroll()` compares against `min(maximum, bottomValue())` so follow mode re-attaches at the real end.
- **Tests:** `gui/tests/test_chatview_markdown.cpp` — turn 1's committed paragraph never reappears under turn 2's thinking card or initial tail (`cached == cold`), and a thumb drag keeps renders deferred through a stream flush.

## v1.18.3 — 2026-12-24

- **A reasoning-only assistant message keeps its reasoning card — live and on reload.** A tool-call round writes no narration, so the persisted assistant message is `content: ""` + `reasoning_content` + `tool_calls`. `ChatView::renderMessage` returned an empty string for it and `MainWindow` only appended an assistant card when the content was non-empty (both the live `assistant_tool_calls` path and the tab reload path), so the thinking card streamed, auto-collapsed when the round completed, and then vanished — the transcript showed tool cards with no thinking between them. The card is now drawn whenever a message has reasoning, and only a message with neither content nor reasoning stays blank.

- **A streaming flush no longer flashes the output window or stalls above the live text.** `setHtml()` resets the vertical bar to the top and leaves its range on a guess until Qt's lazy layout has finished (measured on a 400-block document: the bar reported 39600 while the text ended at 34920). `ChatView::settle()` trusted `bar->maximum()`, so each 120 ms flush painted the window twice at two different scroll positions — the full-window flash — and landed short of the end when the guess was low, so the reply streamed below the visible area. `render()` now forces the layout and puts the bar on the real end (`documentSize().height() - viewport().height()`) before returning, `settle()`/`settleNow()` use the same target, and `noteUserScroll()` compares against it. Measured with a paint probe on a 60-turn document: 122 paints for 60 flushes before, 61 after, each at the true end. Tests: `tests/test_chatview_markdown.cpp` (reasoning-only card, `cached == cold`; a stream flush lands on the true end before and after the event loop turns).

## v1.18.2 — 2026-12-23

- **Streaming parity with the Python edition: `llm_timeout` is the longest silence between chunks in a streamed turn, not a total deadline.** `reqwest::ClientBuilder::timeout()` is documented as a total request timeout through the response body ("applied from when the request starts connecting until the response body has finished"), so a long but steadily-arriving stream was cut off at `llm_timeout`, reset, retried and then reported `stream_interrupted` — while the Python edition (httpx read timeout) kept streaming. The client is now built per transport: batch keeps `.timeout(llm_timeout)` (total wall clock per attempt); stream uses `.read_timeout(llm_timeout)` (resets on every read) plus `.connect_timeout(llm_timeout)`. Same rule as Python (`spec.md`, "Request shape": "total wall clock per attempt in batch mode, the longest silence between chunks when streaming") and PengyCPP.

- **A stream failure before any delta now goes through the ordinary transport retry ladder.** `read_stream` returned one flat `Err((emitted, detail))` and the caller treated every read failure as the mid-stream path: a pre-delta drop retried once silently (no `retrying` notice, no timeout/unreachable budget) and a second one reported `stream_interrupted` where Python invisibly retries through the normal transport policy. `read_stream` now returns `StreamReadError` (`Cancelled` / `Transport { emitted, error, detail }`), and a pre-delta transport failure calls the same `handle_transport_failure` helper a failed `send()` uses (the old `Err(e)` arm body, moved out so there is one ladder). A `Cancelled` read ends the turn quietly (no `stream_reset`); the second post-delta drop emits only `stream_interrupted` — one `stream_reset` per turn, as in Python.

- **Tests:** new `tests/streaming.rs` — scripted SSE server covering text concatenation, coalescing, tool-call fragment assembly, mid-reply drop → reset → one retry, second drop → `stream_interrupted` (one reset), pre-delta drop → invisible retry (`retrying`, no reset), `stream_options` 400 fallback, reasoning deltas, batch mode unchanged, Stop mid-stream, and both `llm_timeout` directions (a stream whose total exceeds the limit completes while gaps stay under it; a gap longer than the limit is the drop path).

## v1.18.1 — 2026-12-23

- **A Halogen prompt-over-HALOGEN_CTX 400 is recognised as a context limit, so recovery runs instead of surfacing the raw error.** peonist-ai/halogen-flash-server answers a prompt over the context with a 400 whose error has `code: null` and `type: "invalid_request_error"` — only the message says the overflow ("the prompt does not fit: it is N tokens and the context is M, K tokens over. Shorten the prompt, or raise the context (HALOGEN_CTX, and HALOGEN_ROPE_YARN for more than the native 262144)."; its `/v1/messages` route says "prompt is too long: N tokens > M maximum"). Neither wording was in `CONTEXT_ERROR_PHRASES`, so the 400 was a generic non-retryable error and the reactive block was skipped, surfacing the raw Halogen text. Added `"prompt does not fit"` and `"prompt is too long"` to the phrase list; the sibling `max_tokens ... does not fit` 400 is deliberately NOT matched — the prompt itself fits. Tests: `context_error_requires_explicit_signal` (both Halogen wordings, the Anthropic-route message, and the budget-error negative control).

## v1.18.0 — 2026-12-22

- **Replies stream by default — the 1.0 batching assumption retired (same contract as the Python edition).** `llm_client::chat(..., stream: bool)` sends `stream: true` + `stream_options: {include_usage: true}` (an endpoint that 400s on `stream_options` is retried once without it) and reads the SSE stream into the **ordinary completion JSON body** — content, `reasoning_content` / `reasoning_details`, tool-call fragments keyed by index, `finish_reason`, usage — so every downstream check, the tool loop, the retry policy and persistence run the batch code unchanged. Deltas are view events only: `LlmEvent::Delta`, `LlmEvent::ReasoningDelta`, `LlmEvent::StreamReset`, coalesced 64 chars / 0.05 s from one arrival-ordered queue; a partial reply is never persisted, never executed, never sent back. A failure before the first delta is retried invisibly; a post-delta drop emits `stream_reset` and retries **once**, and a second drop reports `ERROR_KIND_STREAM_INTERRUPTED` (`stream_interrupted`) with nothing partial saved. `stream_markdown::stream_markdown_prefix` is the shared settled-block rule (a block settles at a blank line outside a fence, a closing fence line, or an ATX heading line); settled blocks render as markdown once, the growing tail as plain text. Setting `stream` (default `true`) in Settings → UI as "Stream replies as they arrive"; `stream: false` restores batch requests exactly. The FFI (`pengy_llm_chat_run`) gained a `stream` parameter, passed by `ChatWorker` from the config.

  **GUI:** the chat view gained a live streaming bubble (`ChatView::streamAppend` / `streamAppendReasoning` / `streamDiscard` / `streamMarkIncomplete`) painted on a 120 ms flush timer (≤ ~8 repaints/s). Live reasoning uses the ordinary collapsible reasoning card, expanded while the model thinks and auto-collapsed once answer text starts (a manual click overrides the auto state for the turn); `final_response` replaces the live bubble in one render, a failed/abandoned turn keeps it labelled "not saved". **CLI:** a `rich`-free live region written with ANSI save/restore-cursor + clear-to-end (no line accounting, so wrapping cannot corrupt it): settled blocks through the terminal markdown renderer, the tail plain, reasoning dim while there is no answer yet; the round ends by clearing the region and printing the same boxed render the batch path prints — pretty TTY only, `--output json|raw|silent` and piped runs stay batched. **Web:** `SseEvent::Delta` is state-based (the whole in-progress tail, plus the settled prefix's HTML only when it changed — a reconnecting browser rebuilds the bubble from any one event), plus `ReasoningDelta` and `StreamReset`; the page gets a live bubble and a collapsible reasoning card that is also rendered for stored messages on reload and in `assistant_message` / `final_response` above the answer (the web UI never rendered reasoning before). 

- **The GUI saves mid-turn after every tool round (the "lost the whole turn" bug).** A kill or crash between an assistant tool-call message and its results used to lose the entire turn's messages from disk: the chat was written at send and at turn end only, and the `assistant_tool_calls` / `tool_result` handlers appended to in-memory `session->chat` without saving (the Python edition saved after each). Both handlers now persist the chat after appending, so a dead process loses at most the in-flight request — the completed tool calls and their results are on disk to resume from. Same behaviour as the Python edition's `save_chat` after every tool round.

- **Version 1.18.0** (workspace Cargo.toml; Cargo.lock's three pengy entries; gui/Info.plist). `SPEC.md`, `docs/configuration.md`, `docs/faq.md`, `docs/api-compatibility.md` and `README.md` updated to match (streaming transport, SSE event table, `stream` setting, the rewritten design decision). Rust tests: `stream_markdown` module tests; the PTY typeahead stub learned to answer streamed requests with SSE; `cargo test --workspace` green; the Qt GUI builds.


## v1.17.1 — 2026-12-10

- **A piped prompt is one ephemeral turn, and `--no-save` finally means what its name says.** P1+P2 of `~/Personal/Research/pengy-cli-fixes.md`, ported from the Python edition, which measured the incident on behoserver 2026-12-08: a three-line prompt piped into `pengy-cli --no-save` inherited a 547-message, ~409k-token audit conversation and re-sent it once per line (2,829,782 prompt tokens, 6m02s) where the same prompt as an argv word cost 2,685 tokens and 31s. Same defect here, same shape: the dispatch was "no prompt on argv, therefore the REPL", so a pipe started a session that resumes the newest chat. Now the whole pipe is read to EOF and sent as **one** single-shot turn in a fresh in-memory chat that writes nothing at all — not the turn, not the mid-run progress saves, not a `/rename`, `/redact`, `/compact` or `/new`. A non-terminal stdin with nothing on it (`/dev/null`, a closed descriptor, a unit that forgot its prompt) exits **2** with `error: no prompt given on argv or stdin` instead of opening a REPL nobody can answer, and `-i/--interactive` forces the REPL with an argv prompt running as its first line.

  State is explicit in both directions. `--no-save` now implies a fresh chat on the *load* side as well as the write side — including the empty "New Chat" record `create_chat()` used to leave behind for the next run to resume — `-n/--new` starts empty and persists, `-c/--continue` resumes and is the only way a non-interactive run inherits a conversation, and `-c --no-save` reads the last session without dirtying it. An explicit flag beats the piped default (`printf … | pengy-cli -c` resumes and saves), and `--new` with `--continue` is a usage error. Ephemerality keys on where the prompt *came from*, not on "stdin is not a TTY", so a cron or systemd job that passes its prompt as argv keeps recording history exactly as before. One scripted pattern does break, on purpose: piping `/commands` into `pengy-cli` (a here-doc, a test harness) is now a prompt, not a session, so it needs `-i` or a pty — the CLI's own integration harness was changed to pass `-i` for exactly that reason.

  The decision is a pure function (`plan_invocation` in `cli/src/main.rs`) so every row of the two tables in `SPEC.md` is a unit test without a terminal, a pipe or a model: 14 cases in the CLI's test module, alongside the Python edition's end-to-end `tests/test_cli_invocation.py` and the C++ edition's `test_cli_invocation.cpp`. `SPEC.md` gains the two tables and drops the "compiled editions are expected to follow" note. Verified end to end against a stub SSE endpoint on both binaries: a three-line pipe produced **one** request whose single user message held all three lines and wrote **zero** chat files; `/dev/null` exited 2; `--new -c` exited 2 with the usage error; and the `--new` control wrote a chat plus its index entry. Behaviour is identical in the Python, Rust and C++ editions.

- **The question dialog's options wrap instead of widening the window.** An option is a sentence — "Wipe the target and rebuild it  —  This destroys every partition, including the recovery partition…" — and a `QRadioButton` draws its text on one line, so the dialog grew to the width of the longest option and the rest sat behind a horizontal scrollbar; the width cap the dialog computes was being overridden by the content's own minimum. Each option is now a `WrappingRadio` (`gui/wrappingradio.h`): the text stays on the button, where the answer is read from, and a child `QLabel` wraps and draws it. Qt's buttons cannot wrap their own text, and the label has to be inside the button rather than beside it, because a `QRadioButton` only reacts to a click within its indicator plus its own text rect — a sibling label is neither, so clicking the visible text of a neighbouring-label row silently does nothing. Three details are the difference between working and nearly working: the label's minimum width is forced to 1 (its default minimum is the longest unbreakable run, so one long path or URL is wider than the dialog and the wrapping never gets a chance to help); the margin that clears the indicator comes from `PM_ExclusiveIndicatorWidth` + `PM_RadioButtonLabelSpacing` rather than a constant, so a stylesheet that enlarges the indicator still leaves the text clear of it; and `sizeHint()` is forwarded to the layout, because the button's own hint is the width of the whole unwrapped sentence. The indicator is drawn against the first line rather than centred in the row, so a two-line option does not float it between the lines. The `Label  —  Description` separator is lifted into the header as `kOptionSeparator`/`optionText()` because the dialog builds the text with it and splits the chosen text back into an answer with it; a separator that drifted would make every answer the whole sentence.

  Verified in the `dev` distrobox: gui `ctest` 13/13 with the new `pengy_question_option_wrap_test` (7 cases — a long option renders on 3+ lines with the dialog's minimum width inside 520px, an unbreakable path does not set the minimum, clicking the option's text selects it, a click past the end of the text does too, the button keeps its text so the answer is unchanged, the size hint is the wrapped one, and a stylesheet-enlarged indicator still clears the label). The defect itself was measured rather than assumed, with a control binary building the same option row both ways: a plain `QRadioButton` sets a **995px** minimum width for the long option and **767px** for the path one, the `WrappingRadio` **130px** and **202px**. Adapted from kodekrash's [question-option-wrap branch](https://github.com/kodekrash/PengyR/tree/question-option-wrap); credit to kodekrash.

- **The AppImage build finds Qt6 by asking qmake instead of hardcoding Debian's layout.** `appimage/build.sh` set `QT6_PLUGINS=/usr/lib/x86_64-linux-gnu/qt6/plugins` and copied the Qt Wayland runtime libraries from that same multiarch directory, so on Fedora, Arch or any host with a different Qt packaging it found no plugins at all and failed the Wayland guard with a message about missing packages that were in fact installed. The plugin directory now comes from `qmake6 -query QT_INSTALL_PLUGINS`, falling back to `/usr/lib64`, the multiarch path and `/usr/lib` — each candidate checked for a `platforms/` directory, so a wrong answer from a stub qmake is ignored rather than trusted — with a clear error (and a `QT6_PLUGINS` override) if none qualifies. The library directory is derived as the plugin directory's grandparent instead of a second hardcoded path that can disagree with the first. Verified three ways: this host, whose `qmake6` is a wrapper pointing at a build tree that no longer exists, falls back to its own `/usr/lib64/qt6/plugins`; the `dev` distrobox resolves through qmake to `/usr/lib/x86_64-linux-gnu/qt6/plugins` with the library directory derived beside it; and removing every candidate makes the script exit 1 with the new message instead of continuing. Adapted from kodekrash's fork commit `dcd39e6`, built and verified there on Fedora 45 / Qt 6.11.2; credit to kodekrash.

- **The provider-view timestamps setting is finally reachable: Settings → LLM > "Timestamps in requests".** v1.17.0 shipped `timestamps_in_provider_view` with three values (`off` | `tools` | `tools+user`) and no control anywhere in the UI, so two of them were only reachable by hand-editing `settings.json` — found by the operator testing the macOS build, where the agent's own read was that the tool-result stamps are the high-value ones. The dialog, the web settings page and a new `/timestamps [off|tools|tools+user]` slash command (no argument cycles, shorthand aliases accepted) now offer the three-way choice, and an unknown or typo'd saved value resolves to the shipped default (`tools`) instead of item 0, which would have made the next Save silently write `off` for a user who never touched the control; the core already treats an unknown mode as `tools`. The test lives in `gui/tests/test_settings_extras.cpp` and is shared verbatim with PengyCPP.

- **A UTF-8 BOM in `settings.json` no longer costs you your configuration.** `load_config()` parsed with `serde_json::from_str`, which rejects a BOM, so a perfectly good settings file went down the corruption path: renamed to `settings.corrupt-<n>`, defaults restored, model cleared to the built-in endpoint. The parse now goes through `parse_settings()`, which strips a leading `\u{feff}`. Found on the Windows test VM (PowerShell 5.1's `Set-Content -Encoding utf8` always writes a BOM), and the editions disagreed at the time — the Python edition had the same bug and is fixed alongside, while PengyCPP's Qt parser already skipped the BOM. Tests: `config::tests::bom_prefixed_settings_parse_and_are_not_corrupt` (parity between a plain and a BOM'd file, plus a negative control that broken JSON is still an error, so the corruption path is not disabled).

- **The AppImage build derives the Qt6 library directory from qmake, not from the plugin directory's grandparent.** The v1.17.1 tag went red in CI on both Qt editions with `ERROR: 'libQt6WaylandClient.so.6' is missing from .../usr/lib`: `QT6_LIBS=$(dirname $(dirname $QT6_PLUGINS))` assumes `<libdir>/qt6/plugins`, which is Debian's and Fedora's shape, but aqt installs `<prefix>/plugins` with the libraries in `<prefix>/lib`, so the grandparent is one directory too high and the Wayland runtime family is never copied. The post-build guard caught it, which is what it is for, but it should not have been reachable: the directory now comes from `qmake6 -query QT_INSTALL_LIBS`, falling back to `<prefix>/lib` when it exists and to the grandparent otherwise, so all three layouts resolve. Verified with three controls and the real box: the aqt shape (`/tmp/aqt/Qt/6.10.3/gcc_64/plugins` → `.../gcc_64/lib`), the Debian shape (`/usr/lib/x86_64-linux-gnu/qt6/plugins` → `/usr/lib/x86_64-linux-gnu`), and a qmake6 that answers a bogus lib path (falls through to `<prefix>/lib`); Ubuntu 26.04 with system Qt resolves through qmake. The macOS, Windows and `.deb` artifacts of v1.17.1 were unaffected.

## v1.17.0 — 2026-12-08

- **The model can see when it acted: tool results carry a timestamp into the provider view.** Every tool result is stamped at creation (`ts`, local `YYYY-MM-DDTHH:MM:SS` — the shape the desktop GUI has been writing for user/assistant messages since `0719442`) and `provider_messages()` renders `[YYYY-MM-DD HH:MM:SS] ` from that stored value onto tool messages (and user messages when configured), so the agent can tell "still waiting" from "concluded it hung" without spending a `date` call, and read elapsed time between its own actions. New setting `timestamps_in_provider_view` (`"off"` | `"tools"` | `"tools+user"`, default `"tools"`) gates *rendering only* — recording `ts` is unconditional. The `tool_result`/`question_result` events carry their `ts`, so the CLI, web and GUI persists store exactly what the model saw (one clock read per message); the CLI and web now also stamp user messages at append. The stamp is a pure function of the stored `ts`: byte-stable and cache-prefix-safe (a stamp derived from "now" at render time would zero the prefix cache). Synthetic repair messages are never stamped; assistant/system are never rendered; existing chats without `ts` render unchanged (no backfill). Verified end-to-end against the local model: flag on, it quoted the stamps and computed the elapsed seconds between two tool results; flag off, it reported no prefixes. Tests: 9 new/updated in `src/llm_client.rs` + `src/config.rs`. Design doc: `~/Personal/Research/pengy-timestamps.md` (rev. 2026-12-07).

- **Config fix found by the above: `load_config()`'s hand-rolled allowlist silently dropped saved values for `attachment_context_keep_turns` and `image_max_dimension` / `image_max_mb` / `image_quality`.** Those are typed `Config` fields with no read in the merge, and the `extra` filter then dropped them as "known" keys — so a saved value was lost on load *and* on the next save. The merge is now a testable pure function (`merge_saved()`), the five reads are in, and `merge_saved_reads_every_typed_key` pins them: adding a `Config` field now has a named place to update and a test that fails if you forget.

- **Docs: using Claude directly, without a proxy.** `docs/api-compatibility.md` documents Anthropic's OpenAI-compatible endpoint (`https://api.anthropic.com/v1`, verified 2026-12-05 against their compatibility docs): what works (chat, streaming, tools, vision), what is ignored (`reasoning_effort`, image `detail`, ...), what 400s, and what needs `openai-proxy` instead (prompt caching, thinking, PDFs, citations, Responses API). Pengy's own defaults trip none of the 400 cases. No code change.

- **Dependency refresh: CVE-laden lock, chrono -> jiff, reqwest/axum to current majors.** The lock was refreshed to the latest compatible versions (url 2.5.8 -> 2.5.9, cookie 0.18.1 -> 0.18.3, rustix 1.1.4 -> 1.1.6, pin-project-lite 0.2.17 -> 0.2.19, plus the patch/minor chain the old lock was behind). `cargo audit` reports zero vulnerabilities (the one remaining warning is `paste`, unmaintained with no fix -- a dependency of `image`'s AVIF encoder, not security-relevant to the chat client). Direct-dependency migrations: `chrono` (unmaintained, RUSTSEC-2026-0543) -> `jiff` (strftime-compatible, same formats); `reqwest` 0.12 -> 0.13 (`rustls-tls-native-roots` removed -- `rustls` now verifies against native OS roots via rustls-platform-verifier, `query`/`form` are opt-in features); `axum` 0.7 -> 0.8 (path syntax `/:param` -> `/{param}`); `scraper` 0.21 -> 0.29; `dirs` 5 -> 7; `sha2` 0.10 -> 0.11 (digest `Output` no longer implements `LowerHex` -- format via `.iter()` + `format!("{b:02x}")`); `base64` 0.22 -> 0.23; `rand` 0.8 -> 0.10; `rustyline` 15 -> 19; `windows-sys` 0.48 -> 0.101. `primp` is deliberately held at `=2.0.1` (with `primp-rustls` pinned at 0.23.43 in the lock): primp 2.0.2 pulls primp-rustls 0.23.47, which regresses the TLS-path certificate brotli chain from brotli 9.1.x / decompressor 6.2.0 (fixed) to brotli 8.0.4 / decompressor 5.0.3 (the CVE-2026-111497 block-switch defect). The lock's body path and TLS path are both on the fixed brotli chain (9.1.3 / 6.4.1). Un-pin when the fork fixes its brotli deps.

- **`run_python` works on Windows: the interpreter is resolved, not assumed.** `python_interpreter()` returned the bare name `python3`, which Windows does not provide -- python.org's installer creates `python.exe` and the `py` launcher -- while the *Microsoft Store app-execution alias* at `%LOCALAPPDATA%\\Microsoft\\WindowsApps\\python3.exe` does answer to that name. The stub prints "Python was not found; run without arguments to install from the Microsoft Store" and exits 9009, so `run_python` failed on any Windows box that had not set `PENGY_PYTHON`. It now returns `Option<PathBuf>`: `PENGY_PYTHON` -> `VIRTUAL_ENV` -> `py` -> `python` -> `python3`, skipping the `WindowsApps` directory outright (a by-name lookup stops at the first match, and the first match is the stub), and `None` makes the tool say `Python 3 was not found ... or set PENGY_PYTHON` instead of spawning a stub. Same fix as PengyCPP; the Python edition never had it (`sys.executable`).

- **The model is told when Python is missing, instead of finding out mid-turn.** Same change as PengyCPP: `run_python`'s description gains a conditional clause only when no interpreter resolves (install it and restart Pengy, or use `run_powershell`/`run_bash` instead), the error text says to restart (the resolver reads the process PATH, which a new install does not change), and a `WindowsApps` candidate is validated by executing it (`--version`, exit 0) so a real Store Python is accepted while the alias stub is rejected.

## v1.16.4 — 2026-12-02

- **Every chat tab keeps its own composer.** Draft text, attachments and queue strips are tab-local; switching tabs restores the draft, and a new tab starts empty. Sending, queue recall/release and window-wide drops route to the correct chat. Unsent drafts remain memory-only and are not saved to chats/settings. Adapted from kodekrash's [per-tab-composer branch](https://github.com/kodekrash/PengyR/tree/per-tab-composer); credit to kodekrash.

## v1.16.3 — 2026-12-02

- **Each chat tab shows its own live status dot.** Green means idle, red means thinking, and orange means a tool is running; a tooltip spells out the state. The sidebar and tabs use one shared status-dot painter and the configured circle/gel style. Background tabs retain independent states, and the old `●` title prefix is removed. Adapted from kodekrash's [PengyR tab-status-dots branch](https://github.com/kodekrash/PengyR/tree/tab-status-dots) (commits `a2a3506` and `bfb9bd7`); credit to kodekrash.

## v1.16.2 — 2026-12-01

- **The sidebar status dot is drawn, not a 14px glyph -- and can be a gel bead.** The indicator was a `●` glyph hardcoded at 14 px with no `ui_scale` or device-pixel-ratio handling: measured on the app's own UI font it left only ~3 px of ink in a 13 px slot, and no amount of fontconfig can fix a hardcoded diameter. It is now a drawn shape: diameter 13 px at 100 % scale (derived from `scaledSize`), drawn at the viewport's device pixel ratio into a 4x supersampled buffer with antialiasing, transparent in the blink-off state. New Settings → UI > "Status dot": **Flat circle** (the default, what ships) or a **Gel bead** -- a translucent bead, vertical gradient, top-left glint and a faint bounce highlight, with the saturation boost gated on chroma so a neutral (grey) indicator stays neutral. Applied live; persisted as `status_dot_style` in config.

  The flat circle is the load-bearing part -- it is font-independent, so it renders identically on machines that do not have the dev machine's Nerd Font. The gel bead's parameters (saturation boost, cap/bounce amounts, glint size) are invented, not measured -- the issue that motivated this never included its patch, only its design -- so treat the bead as a look-and-feel experiment, say so if it reads wrong at real size, and do not ship it as a default. Verified: gui builds clean, `pengy_chathistory_test` asserts non-empty ink at 13 px logical size for both styles, empty ink when blinking off, and that an unknown style value normalizes to the flat circle.

- **The desktop window reopens where you left it.** The window's size, position, and maximized/fullscreen state are now stashed on close (Qt's own `saveGeometry()`, base64-encoded into settings.json as `window_geometry`) and restored on launch, before the window is shown and after setup -- restoring handles a saved geometry that points at a screen that is no longer present. First launch keeps the existing defaults.

- **The desktop transcript shows message timestamps and separates exchanges.** New user and assistant messages carry an optional `ts` timestamp, local wall-clock time in the same `YYYY-MM-DDTHH:MM:SS` format as the chat's own `created_at`, stored in chat history and rendered at the right end of the role label's line (clock time within the current day, date and time otherwise). A rule is drawn between one exchange and the next so a long conversation reads as a series of turns. The timestamp is **never sent to a provider**: the Rust core clears it in `provider_messages()`, the one place every request's message list is built. Messages without a timestamp (all older chats, CLI and web-written ones) render the label alone.

- **The composer pastes plain text, not markup.** An HTML clipboard payload (a browser's page selection, a chat client's rich selection) previously inserted its markup into the compose box. The composer now refuses rich text at the MIME level (`setAcceptRichText(false)`, `canInsertFromMimeData` handing only image/HTML-with-text to the base) and converts an HTML-only payload to plain text (`QTextDocumentFragment::fromHtml().toPlainText()`). Image pastes are unchanged; plain-text insertions go through the normal path.


## v1.16.1 — 2026-11-22

- **The CLI queues what you type during a turn, and a prompt can no longer eat it.** Type-ahead was never *handled*: the REPL is inside the turn, so the only thing holding it was the terminal's line discipline. That made it lossy (rustyline kept one buffered line and dropped the rest -- measured 1 of 3), invisible, and unsafe: a confirmation read it as the answer, and because `""` mapped to option 1, a bare Enter pressed while waiting silently **executed** the next tool. Now a capture thread owns stdin for the duration of a turn (`cli/src/typing.rs`): it polls fd 0, completes lines, and the turn loop announces each one as `⇢ queued 2: …` (collected inside `next_event`'s 100 ms poll, so it lands while the model is still thinking). The queue is drained one message per finished turn, so three lines typed mid-turn become three turns in order instead of one. **Every prompt suspends the capture first** -- readline, `ask_user_question`, and the sudo password -- and drops a half-typed line, so a prompt can only ever see what was typed at that prompt; empty input at a confirmation now re-asks (`Press 1 to execute, 3 to decline.`) and an invalid choice at a question re-asks instead of silently picking option 1. **Ctrl-C parks** the queue (`You (2 queued, held)`) rather than spending it; Enter on an empty line releases the oldest, and **Up/Down on an empty line** recall the newest/oldest entry into the line for editing (a rustyline `ConditionalEventHandler`, so cursor keys and history behave exactly as before on a non-empty line). `/queue [clear]` lists or drops what is waiting. Nothing is persisted: an unsent message must never appear in `chats.json`. All of it is a no-op when stdin is not a terminal (cron, `--output json`, piped runs) and on Windows.

  Verified: `cargo test -p pengy-cli` -- 20 unit (five new in `typing`: FIFO/LIFO, blank lines rejected, preview elision, held flag, empty-queue safety), 30 CLI integration, 5 signal, and **two new PTY tests** (`cli/tests/typeahead.rs`) that drive the real binary through a pseudo-terminal against a stub endpoint: three lines typed mid-turn all arrive as three turns in order, and a queued message survives a tool confirmation while a bare Enter re-asks instead of executing. Both fail against the previous build. `--output json` still emits one valid document, and `cargo build --release` is clean.

- **A message typed while a turn runs is queued instead of thrown away -- and Enter no longer kills the turn.** Enter in the composer used to reach `sendMessage` → `processResponse` → `abandonWorkerFor`, which cancelled the running worker: typing a second thought while the agent worked silently discarded the first one. Now `sendMessage` looks at the tab. Busy: the message goes into a per-tab `MessageQueue` (`gui/messagequeue.h`) and the composer grows a strip above it -- `⏳ Queued (2) · sends when this turn ends` -- with one numbered, elided line per entry. Idle: `startTurn`, which is the old `sendMessage` body, unchanged. When a turn ends on its own the head of the queue is released as the next message, in order; the drain works for a background tab too, without touching the visible Stop button.

  Three semantics worth knowing. **Stop parks the queue** rather than spending it (`held after Stop — Enter to send`), so the next thing that runs is the user's decision, and Enter on an *empty* composer releases the oldest entry -- that is also how a parked queue gets going again. **A failed turn holds** the queue for the same reason. **Up/Down on an empty composer** recall the newest/oldest entry into the composer for editing; they are intercepted only when the composer is empty, so cursor movement is untouched while a draft is open, and the entry leaves the queue while it is edited, so nothing can be sent twice. Attachments survive queueing: text files are embedded at submit time exactly as before, and a recalled message re-attaches its image paths. The placeholder states what Enter will do (`Pengy is working — type your next message and press Enter to queue it`), because that is the one thing a queued-input UI must never leave ambiguous. Nothing is ever persisted: a message that was never sent must not appear in `chats.json` as if it had been.

  Verified in the dev guest: gui builds clean; `ctest` 10/11 with two new targets -- `pengy_messagequeue_test` (FIFO/LIFO/takeOldest, blank payloads rejected, the held flag, preview elision and the image placeholder) and `pengy_chatinput_queue_test` (strip contents and HTML escaping, the placeholder per state, Enter on empty asking for a release instead of sending, Up/Down intercepted only on an empty composer). The one failure, `pengy_chatview_markdown_test`'s "bottom resumes following", is pre-existing and environment-specific: that target compiles only `chatview.cpp` and its own test, neither of which this change touches, and it passes against the host's Qt offscreen. The window-level drain has no automated test **in this edition**: it needs a live worker against a real endpoint, so what is covered here is the state machine, the composer and the composition of the two; the window was smoke-tested offscreen against a throw-away `PENGY_CONFIG_DIR` (starts clean, connects the new signals, no queue shown). The Python edition covers the same wiring end-to-end with `tests/test_queue_window.py` (real `MainWindow`, stubbed LLM), and the C++ edition shares this composer and window shape; the drain remains a manual check in both compiled editions.

- **The web UI has the same queue, and its composer no longer goes dead during a turn.** `#messageInput` used to be `disabled` for the whole turn, so there was nowhere to type at all. It now stays live: Enter queues, a strip above the composer counts what is waiting, the turn's own end releases the head, Stop parks the queue instead of spending it, Enter on an empty composer releases the oldest entry, and Up/Down on an empty box recall one for editing. The strip is built with `textContent`, never `innerHTML` -- the preview is the user's own message text. Verified end-to-end in a real browser (Playwright/Chromium) against a stub endpoint: 13/13 checks, including "the queued message is sent by itself when the turn ends" and the parked-after-Stop path. Ported to all three editions' web UIs (this one, PengyCPP's and the Python edition's) -- three separate page implementations, each verified the same way.

## v1.16.0 — 2026-11-22

- **Chat role labels say who is speaking, and every part of the label is a setting.** Issue #3 (kodekrash), adopted as proposed: resolved at render time from this node's config, nothing written to a chat file, `actor` field out of scope. Labels are complete config strings (`user_label` default `You 🧑`, `assistant_label` default `Pengy{hostname} 🤖`) expanded by `config::chat_identity()` with `{username}` / `{hostname}`, the system message's own placeholder vocabulary; the CLI box titles and `/show` print the derived string verbatim, and the Qt view draws it verbatim after escaping. Deleting the emoji, moving it before the name, or renaming the agent are settings edits; label order standardised on label-first.

  Two fields, one per role, plus `show_node_in_label` (default on → `Pengy (hostname)`). `{username}` is the login name, so there is no third "display name" setting -- it would only ever fill a placeholder in the label field next to it. `display_name` was added and removed again within this unreleased cycle; it is dropped on load, including from `extra`, where Rust preserves unknown keys and a retired key would otherwise be written back on every save. A blank (or whitespace-only) field restores the shipped default, and so does a field that expands to nothing, so a cleared box cannot render a label-less transcript. Settings → UI shows both fields **prefilled with the full default string** via the new `gui/chatlabels.h`, shared by the window's derivation and the dialog (PengyCPP uses `configDefaultUserLabel()` / `configDefaultAssistantLabel()` for the same purpose), and saving the default text back stores empty so today's default is not pinned. `role-user` / `role-assistant` class names untouched; an empty hostname renders `Pengy`, not `Pengy ()`; serde defaults keep older settings.json files parsing unchanged.

  Verified in the dev guest: `cargo test` green across all targets (lib, cli and web integration suites), cli+web build clean, gui 9/9 with -DPENGY_BUILD_TESTS=ON. `tests/test_settings_extras.cpp` (shared with PengyCPP) asserts the boxes open prefilled and that saving the defaults stores empty -- it fails against the previous build, where the fields open empty. Two lessons encoded as tests: `#[serde(default)]` on a `String` deserialises a missing key to empty, not to the struct's `Default`, so a non-empty default needs `#[serde(default = "fn")]`; and `cargo test --lib` skips `cli/tests/`, which is where the `/show` label assertion lives.

- **Attached text files are capped against the model's context window.** Rust side (`src/text_attach.rs`, used by the CLI and web frontends): attached text used to go into the prompt whole, so a 5 MB file was ~1.3M tokens against a 256K window and the turn could not succeed. Budget = a quarter of the model's context window at 3.5 bytes/token, deliberately pessimistic (measured on the fleet engine: 4.13 bytes/token prose, 3.97 source; tokenizers differ per model), floor 32 KB, ceiling 1 MB, read from `context_windows[model]` / `context_window`. `read_text_attachment_bytes` truncates and appends `N of M bytes embedded; the rest is truncated, not omitted silently`; `oversized_reason` refuses a text file over 1 MB at attach time. The Qt side (gui/chatinput.cpp, shared with the C++ edition) carries the same budget in ChatInputWidget, set by MainWindow from config. Verified in the dev guest: `cargo test --lib` 371 passed (7 new), cli+web build clean, gui tests 9/9 green.

- **Drops land anywhere in the window, and dragged images are accepted.** Port of patw/Pengy#1 (merged as 8094c29), identical to the C++ edition, which shares these gui files. Only the composer accepted drops, so a file released over the transcript, the sidebar, the tab bar or a splitter gutter was discarded with no feedback, and a payload arriving as raw image data with no file URL (a picture dragged out of a browser, a chat client or a screenshot tool) was ignored by every target. MainWindow now accepts drops and delegates every decision to the composer's own rules (canAcceptDrag / handleDrop); the transcript turns acceptDrops off explicitly so an editable view could never start swallowing drops; the drag image and the clipboard image share one save path (imageFromMime), which also removes the 0-byte PNG the paste path left behind when image.save() failed. gui/tests/test_chatinput_drop.cpp gained the raw-image drag case and the window-level accept/attach rules; test_chatview_markdown.cpp asserts the transcript declines drops. Verified in the dev guest: 9/9 gui tests green with -DPENGY_BUILD_TESTS=ON, and the transcript check reproduces as a failure against the pre-port source.

## v1.15.5 — 2026-11-21

- **The chat view follows output again, and scrolling back now stays where you put it.** Same defect as the Python edition: the view inferred "keep following?" from the scrollbar after each render, but setHtml() replaces the document, resets the bar and keeps moving the maximum over several layout passes by itself, so a reset was read as "the user scrolled up" and every render after it restored a stale pixel offset while new output arrived below. Intent now comes from real input events only (wheel, the view's scroll keys, scrollbar actions and drags), the reading position is held by document position plus sub-line offset instead of a pixel offset, a coalesced settle pass re-asserts it while Qt's layout is still moving (rangeChanged re-arms it), returning to the bottom resumes following, and a held scrollbar thumb defers the rebuild instead of being reset under the pointer.

- **Following output holds the reading spot across a burst of renders.** The first cut of the above recaptured the reading spot at the start of every render, but `setHtml()` had already reset the bar to the top, so the second render of a burst (a turn emits several cards back to back, and the deferred scroll work runs after them) captured the *document start* and parked the view there — the chat jumped to the very top of the conversation on every new card, and again after scrolling back to the bottom. The reading spot is now captured only where it is trustworthy: when a real input event moves the bar, after a search jump lands. A render never reads the viewport, and any queued settle is applied before a wheel notch, key press or scrollbar action is allowed to move or be read from the bar. Regression test: three cards appended with no event loop between them must leave the scroll value untouched (with the previous code it failed exactly as reported: reading 2777, after burst 0).

Verified: all 8 gui test targets pass under `ctest` (`-DPENGY_BUILD_TESTS=ON`) and the `pengy` gui binary builds; `pengy_chatview_markdown_test`'s scroll block drives real wheel/key/scrollbar events, and it fails at "programmatic scroll keeps following" when the old geometry rule is spliced back in, and at "a burst of output moved the reading spot" when the capture-in-render is restored. Ported to the Python and C++ editions.

## v1.15.4 — 2026-11-12

- **`insert_after` says so when it splices onto an existing line instead of starting one.** Same defect as the Python edition: it is a character splice, so `text` without a leading newline is appended to the anchor's line (`beta` + `X` becomes `betaX`), and `text` without a trailing newline runs into the following line when the anchor ends the line (`beta\n` + `X` becomes `beta\nXgamma`). In `.env`, YAML, CSV, a Makefile or a commented-out setting both results are valid text, so the damage was silent. The splice semantics are deliberately unchanged; the result now names the file, the line and the missing newline on a dry run and a real write alike, and the schema descriptions and `spec.md` say where the text lands.
- **Every tool description checked against the code, one claim at a time.** Three claims were false: `run_python` said only printed output comes back (stderr is appended — the behaviour is right, the text was not), `glob` claimed to skip `vendor` directories it does not skip, and `search_content`'s `max_results` reads as a maximum of matches when it caps contiguous match **blocks**. Two behaviours were wrong: `read_file` counted a trailing newline as an extra line, so every file ending in `\n` reported N+1 lines and `offset=N+1` returned a phantom empty line instead of "past the end"; and a capped **single-file** `search_content` dropped its truncation flag, so five blocks came back with nothing to say the rest of the log existed. Line counts now match `wc -l` (whole-file reads stay byte-identical), and a capped single-file search ends with `(results truncated at N match blocks; raise max_results or narrow the pattern)`. The descriptions are also tighter — the sudo rule, `dry_run`'s diff behaviour and `expected_matches` were each stated twice — a net 58 fewer tokens per request.
- **The `sudo` lexer now understands heredocs, and the three editions agree case for case.** The privilege check is a small shell lexical pass; this one had no heredoc state at all, so a body line containing a parenthesis followed by the command name was read as a subshell invocation and the whole call was rejected with "Elevation required" (it cost two commit attempts on 2026-11-12), while a here-string or `<<-EOF` made everything after it look like body text, so a genuine `sudo` there was never seen. It also gained the `command …` and `env …` wrapper forms the Python edition already accepted.

The shared rule is now written down in `spec.md` ("sudo support") and pinned by one 17-case table in every edition (`test_sudo_span_parser_matches_the_shared_case_table`, Rust `sudo_span_parser_matches_the_python_case_table`, C++ `sudoGuardUnderstandsHeredocsAndHereStrings`).

Verified: `cargo test --workspace` green (364 in the core crate); the new tests (line counting, capped single-file search, the sudo case table) are mutation-checked. Ported to the Python and C++ editions.

## v1.15.3 — 2026-11-11

- **The live PowerShell tests no longer sabotage each other.** All three share one process: `live_timeout_kills_and_cleans_up` sets the global `TOOL_TIMEOUT` to 2 seconds and then counts the temp `.ps1` files in the shared temp directory, while the other two run their own commands under that same global. When they overlap, a cold `pwsh` start exceeds 2 seconds and an unrelated test fails with `Command timed out after 2 seconds` — the v1.15.2 CI failure on GitHub's runner, where they had passed by timing luck on the two previous tags. All three now serialize on the same guard the timeout test already used, so the global is only ever mutated while nothing else is running. Found because the dev guest has no `pwsh`, so `check_release.sh` skips these tests locally and only CI exercises them; the guest now has 7.7.0 installed.
- **A turn that fills the window now recovers on its own instead of asking you to retry.** Every elision stage protects the active turn — reasoning is only stripped before the last user message, and tool-call arguments have the same boundary — so inside one long agentic turn the ladder could only spend its four attempts on tool-output previews and stubs. When those were not enough the turn failed with `Generation limit reached … Pengy retried after 4 context reduction(s) without success`, and typing "try again" then recovered immediately, because the new user message moved the boundary and the same payload could be elided (measured 2026-11-11: `historical reasoning; 306008 fewer characters`, then `tool call arguments; 371360 fewer characters`, then the answer). A last-resort `active turn` stage now does that without waiting for the user: it keeps the newest four messages intact, elides everything older in the current turn (reasoning and tool-call arguments), and runs at most once per chat, only after every cheaper stage is spent. A regression test drives a full turn against a stub engine that answers `finish_reason=length` for anything over the window — before the change it ended in exactly the error above after four reductions, now it recovers on the fifth and answers.
- **`run_powershell` output no longer carries ANSI escape codes.** pwsh colours error records even when stdout and stderr are pipes, and the prelude's `$PSStyle.OutputRendering = 'PlainText'` only suppresses that from 7.5 onwards: on 7.4.6 `Write-Error 'bad'` still arrives as `ESC[31;1mWrite-Error: ESC[31;1mbadESC[0m` (measured 2026-11-11, with `TERM` unset and inherited alike), so the model was reading escape sequences. Captured stdout and stderr are now stripped of CSI colours, OSC hyperlinks and other escapes at the boundary, whatever `pwsh` version is installed. A script writing escape codes itself is stripped too — the tool's contract is plain text. Tests cover the stripper and, on a live `pwsh`, a script that writes to the raw console stream, which `OutputRendering` does not touch on any version.

Verified: workspace build, Qt GUI build and `cargo test --workspace` green (the live PowerShell tests now actually run — pwsh 7.7.0 is installed in the dev guest, which is why the previous release's CI-only failure got through); `pengy`, `pengy-cli` and `pengy-web` all report v1.15.3.

## v1.15.2 — 2026-11-10

- **A route that refuses image input by wording is now recognized.** Fireworks' GLM router answers *any* image part — a 1×1 PNG included — with `400 Invalid image or video input`, while text-only requests on the same route succeed, so the phrase means "no vision here", not "this image is corrupt". It is now treated like the other unsupported-input signals: the turn continues with images suppressed and the model told only file metadata is available. Corpus-image errors ("Invalid image URL", "Unsupported image format") still fail loudly, and a corrupt image still surfaces its real error.
- **A stored tool call whose arguments never parsed no longer breaks the chat.** A length-capped or malformed generation is saved verbatim (the transcript stays honest, and running it already failed cleanly), but replaying that raw string is not safe: an engine that parses every call's arguments — Basalt/Strata among them — answers the whole request `400 Expecting ',' delimiter: line 1 column N`, so one bad entry made every later turn in that chat fail on `local` while the same chat kept working on a lenient hosted API. The provider view now repairs such a call into a stable handle (character count, SHA-256, 160-character preview) while keeping its `id`/`type`/`name`, so assistant→tool pairing and the prompt prefix cache stay valid. The transcript is not modified. `scripts/repair_tool_args.py` does the same for chat files already on disk (dry run by default, backs up, verifies).
- **The repair script refuses to run under a live Pengy.** The desktop app holds every chat it has opened in memory and writes that copy back on save and on exit, so a repair applied underneath it is silently undone: on 2026-11-10 the script repaired a chat at 19:31, the GUI exited at 19:43 and restored the byte-identical poisoned string, and the next turn failed with the same `400` again. `--apply` now detects a running `pengy` and exits 3 with instructions (quit, repair, start again) instead of reporting success; `--force` overrides. A running `pengy-web`/`pengy-cli` is reported as a warning, since only a session actively using that chat can restore it.

Verified: workspace build, Qt GUI build and `cargo test --workspace` green; `pengy`, `pengy-cli` and `pengy-web` all report v1.15.2.

## v1.15.1 — 2026-11-09

- **Context recovery measures the whole provider payload, not just message text.** The size metric ignored `tool_calls`, which are the bulk of a tool-heavy history (a `write_file` body, a `run_bash` heredoc): a 1 MB request looked like 75 K characters, so every reduction looked larger than the history it replaced, could never commit, and the turn failed on a hard-wall engine.
- **Tool-call arguments from completed turns are elided for free.** Each call's arguments become a small handle (tool name, character count, SHA-256, 160-character preview) while the call's `id`/`type`/`name` and its matching result are kept, so provider pairing stays valid and the prompt prefix cache still matches. No summary request is spent; arguments of 512 characters or fewer are left alone.
- **A reduction now frees the answer room it creates.** The derived output allowance is re-derived for every attempt from the view actually being sent. It was computed once per turn, so a request retried after a reduction still asked for the pre-reduction budget and the engine answered inside it — the "Generation limit reached before an answer was produced" shape.
- **An endpoint that refuses the allowance parameter no longer loses the turn.** When a provider answers 400 because it does not accept `max_tokens` (OpenAI's reasoning models require `max_completion_tokens`), Pengy drops the *derived* allowance, retries the turn without it, and remembers the route for the rest of the process. A configured `output_token_limit` keeps its explicit error.
- **The summary allowance is 8,192 tokens, not 2,048.** At 2,048 an answer-room engine spent 1,536 on thinking and cut the 500-word checkpoint at 512, so summaries never committed and recovery could not finish. A checkpoint cut off at the allowance is now accepted from 200 characters instead of discarding the transcript and paying for the same prompt again.

## v1.15.0 — 2026-11-07

- **Edit Chat replaces the sidebar's Save button.** The pencil on each chat (the chat bubble in the web UI, `/title` in the CLI) opens one dialog: rename the chat, have the configured model **Generate** a title, or export it as Markdown as before. Generate reads only the user and assistant text — never tool calls or tool output — and at most its first 6,000 characters, so a chat of any size costs one small request.
- **Bulk Rename Chats (Settings → UI).** Titles every chat with the configured default model, behind a warning and a progress bar, with Stop between chats. Each chat records where its title came from (`title_source`: generated, typed, or the automatic first-message title), so a run only touches automatic titles, never a name you typed, and resumes where it left off after a stop or a crash. "Rename all chats again" also redoes generated ones.
- **Chat search.** A search box under New Chat (Ctrl+K): typing filters the list by title instantly; Enter also searches message text and shows matching chats with highlighted snippets. Words can be in any order and in different messages; `"quotes"` keep a phrase together. Only your messages and the model's replies are searched — tool output buried the real hits — newest first, with title matches on top. No index: it scans the chat files, skipping most without parsing them (about 0.1–0.4 s for 360 chats / 112 MB). CLI: `/search <words>`, numbered like `/list`.
- **Jump to message.** Opening a search result shows the matching messages with your words marked, instead of the end of the chat — in the desktop app, the web UI (also for the chat already open) and the CLI (`/load <#> <msg#>` prints the match in full).
- **Desktop sidebar:** Settings and Tasks are now icon buttons beside New Chat, which frees the row the search box sits in.
- **Search highlighting is right after emoji.** Snippet positions are counted in Unicode code points in every edition; the web UIs indexed them as UTF-16 and bolded one character off after an emoji.
- **A `javascript:` or `data:` link in a model reply no longer survives into the web UI.** Model output can echo a fetched page, and that page shares an origin with an API that can switch on YOLO and send messages. Links and images keep only `http`, `https`, `mailto`, `file` and scheme-less URLs. Link URLs may now contain parentheses (Wikipedia's `Foo_(bar)`).
- **Critical: stopping a tool could log the whole desktop session out.** `terminate_process_group` spawned `kill -9 -<pgid>`, and procps-ng 4.0.x's `kill` (Ubuntu 24.04 among others) reads that argument as an unknown option and signals `-(its first digit)` instead — for a process group starting with 1, `kill(-1, SIGKILL)`: every process the user owns. Any Stop, Ctrl-C or signal during a tool could trigger it. It now calls `kill(2)` directly and never signals group 0 or 1.
- **Web: dark mode.** The web UI follows the shared `theme_mode` setting like the Python edition: explicit light/dark rendered server-side (works without JS), "Follow system" resolved before first paint and followed live, and a Theme select in web Settings. The light-only code and tool colours became theme tokens.
- **Web rendering:** image attachments show as tiles instead of full-size, an empty attachment row no longer adds a gap to every message you send, and `*`/`**` inside inline code stay literal.

Verified: `cargo test --workspace` green (including the signal tests and the remote-stop test), 8/8 GUI tests; the desktop app checked in offscreen screenshots and the web UI in a headless browser, light and dark.

## v1.14.3 — 2026-11-03

- **Settings → Extras is setup-only.** Removed Fill In My Profile and all Settings-to-chat prompt wiring. Installing the bundled skills/index and adding the system-message pointer are local operations; Open Folder opens the selected folder in the OS file manager, and Browse BotSkills opens the external browser. No Extras action invokes the LLM. The user_profile skill remains bundled and can be used from normal chat. Removed profile-template scanning from Settings and added local-only regression coverage.

## v1.14.2 — 2026-11-02

- **`run_bash`'s schema now says what it actually does.** The description was vague enough to mislead: it states that stdin is closed so a prompt fails instead of waiting, that `host` runs the command on that machine with that machine's cwd and paths (and that wrapping the command in ssh yourself is wrong), and that `elevated` must accompany an explicit root command — `elevated` alone is rejected, not ignored. Identical wording in all three editions, so the model gets one contract rather than three.
- **Three latent macOS packaging bugs, all exposed by a universal2 Qt.** They had been invisible because Homebrew ships an arm64-only Qt. Qt 6.10's `macdeployqt` rejects the codesign-suppression flag outright and failed the build (the bundler signs explicitly at the end anyway); `otool -L` on a fat Mach-O prints a per-architecture header carrying the build path, which `fix_macos_dependencies.py` treated as a dependency and reported as "Unresolved/nonportable dependency: QtCore → itself"; and the same headers tripped the shell portability guard, reporting a clean `libqcocoa.dylib` as nonportable. Both are fixed, with a regression test plus a negative control that still rejects a genuinely missing dependency. The packaging test also stopped asserting the literal flag string and asserts the intent instead.
- **Qt is one version everywhere: 6.10.3.** The GUI targets had drifted to 6.4.2 (Ubuntu 24.04's apt Qt, used by both CI and the release build), 6.5.3 (Windows, `win64_msvc2019_64`) and whatever `brew install qt@6` resolved to on macOS. All three platforms now install 6.10.3 through `install-qt-action`, Linux included, so CI builds the Qt a release ships. **Windows is the ceiling, not a choice:** Qt publishes no 6.11.x or 6.12.x desktop package for Windows at all — the Windows index stops at 6.10.3 while macOS and Linux carry 6.12.0 (checked on download.qt.io and two mirrors) — which is exactly why these pins had drifted. 6.10.3 is the newest version that exists on every platform, so it is the alignment point; raising it later is one number per workflow. `build_macos.sh` now prefers `$QT_ROOT_DIR` instead of hard-overriding `CMAKE_PREFIX_PATH` with the Homebrew prefix, which is what pinned macOS to brew in the first place. Verified locally against the pinned Qt: the GUI links the 6.10.3 `libQt6Core.so.6` and 6/6 Qt tests pass.

- **TLS and HTTP updated: rustls 0.23.40 → 0.23.46, rustls-webpki 0.103.13 → 0.103.16, h2 0.4.15 → 0.4.20, tokio 1.52.3 → 1.54.1.** rustls-webpki was accepting distrusted intermediates; the rustls set covers a TLS 1.3 handshake boundary bug, secret-leaking `Debug` impls, brotli certificate decompression to 1 GiB before authentication, and an unauthenticated ServerHello downgrade. All of it sits on the HTTPS path to the LLM provider.
- **zstd 0.13.3 → 0.13.4 and zstd-safe 7.2.4 → 7.4.0** — 14 advisories (use-after-free, out-of-bounds reads, double free) reachable through primp decompressing responses from remote servers.
- **zip 2.4.2 → 9.2.2** (the web chat export) and **primp 1 → 2**, which brings primp-rustls 0.23.40 → 0.23.43 and primp-h2 0.4.15 → 0.4.19. The `zip` advisories are all on the extraction path; our use is write-only, so this is hygiene rather than exposure.
- **Residual, tracked:** primp vendors its own rustls fork, and its newest release tops out at 0.23.43 against upstream's 0.23.46 — so three rustls advisories (secret-leaking `Debug`, brotli cert decompression, ServerHello downgrade) stay live in that fork until primp refreshes. `fxhash` and `paste` are unmaintained with no fix published (pulled in by `selectors` and `rav1e`). `quinn-proto` stays in `Cargo.lock` with six advisories but is not in the compiled graph — `cargo tree -i` finds no path to it.
- **CI now runs pinned bytes.** Every `uses:` is pinned to a commit SHA, and the AppImage tooling comes from dated linuxdeploy releases with a `sha256sum -c` check instead of the rolling `continuous` tag — that job holds `contents: write` and publishes release assets, so it was the most valuable thing to hijack. `dtolnay/rust-toolchain` gains `with: toolchain: stable`, without which pinning the ref selects no toolchain.

Verified: OSV reports three remaining packages (`fxhash`, `paste`, `quinn-proto`) with their reasons recorded above; `cargo test --workspace` 338 passed with only the known dev-guest remote-test failure.

## v1.14.1 — 2026-11-02

- **The new-user `pengy_bio` skill no longer ships someone else's fleet, a stale tool list, or a wrong `--no-save` rule.** It listed seven hostnames and their LAN addresses: a new user has none of those machines, and the published wheel carried the operator's network around with it. The tool section claimed 11 tools and left out ones the agent actually has, so it now tells the agent that the live tool schema is authoritative and that a tool missing from it does not exist. Single-shot mode was documented twice as not saving history while `pengy/cli/main.py` saves by default, and the cron example omitted `--no-save` — a cron job written from that page would have filled the user's chat sidebar. The chats path is `~/.config/pengy/chats/<id>.json`, not a `chats.json` array, and the dangling `../scheduler/` link pointed at a skill the bundle does not contain.
The starter `memory` skill searched the way grep does, so a question phrased in
the user's own words came back empty. It now ranks, and it no longer loses notes
when two writes land at once. The skill is shared verbatim with the other two
editions (`memory.py` is stdlib Python, installed from the resource bundle), so
this is an asset re-sync plus a test that proves the shipped bytes work.

- **`search` is BM25 over text, subject and tags — not a substring AND.** Any query word can match, more matching words rank higher, an exact phrase lifts a note further, and plurals/tenses meet each other. Identifiers stay searchable whole and in parts. Measured on a 73-note store with 24 hand-annotated queries: Recall@5 **.486 → .965**, MRR **.500 → .958**, zero-result queries **12/24 → 0/24**; paraphrase queries went **.000 → .958**. Exit codes stay usable in a shell chain (0 matched, 1 nothing, 2 bad query).
- **Notes can be corrected without being rewritten.** `add --supersedes ID` retires the older note (hidden from `search`/`list`, still there under `--all`, counted by `stats`); identical text is not stored twice unless `--force` is given.
- **Concurrent writers no longer collide, and `forget` no longer takes out a neighbour.** Writes take an exclusive `fcntl` lock and are appended+fsynced individually; `forget` deletes exactly the record you were shown, backs the store up to `memory.jsonl.bak`, and preserves a hand-broken line verbatim. Re-measured: 40 parallel adds → 40 unique ids (was 36), and 60 adds racing 20 forgets kept all 60 new notes (was 47).
- **A Qt test runs the installed script end to end** (`theInstalledMemorySkillActuallyWorks`), asserting that a paraphrase finds the note, that a duplicate is not stored twice, and that the store holds two notes. It skips when `python3` is absent rather than failing a build without it.
- **CI now runs the Qt tests at all.** The six test binaries were registered with `add_test` and no job ever executed them — the GUI job built and checked the binaries existed. A reverted skill asset was therefore invisible. `ctest` now runs all six offscreen; verified locally 6/6 on Ubuntu 24.04 / Qt 6.4 before enabling it.

## v1.14.0 — 2026-10-31

- **Settings → Extras installs the starter skills, in one press.** New fourth tab (between Tools and About). It detects the skills folder — no folder, or a folder without `skill_index.md`, counts as not installed — and lights up an **Install Skills** button in the accent colour only while something is missing. Installing copies the five bundled starter skills (`user_profile`, `memory`, `botskills`, `pengy_bio`, `sysinfo`) out of the Qt resource system without overwriting any existing file, and appends the skills pointer to the system message on the LLM tab exactly once (matched on the bare `skill_index.md`, so a hand-written pointer in another spelling is never doubled). The pointer is a checkbox, so it can be declined.
- **The skills folder is a setting, and the tab shows which one is in use.** `skills_dir` (empty = `~/skills`, the documented default) can point at a synced or shared tree. Resolution is: `skills_dir` → the folder named by the system message *if it exists* → `~/skills`, so a fleet whose message says `~/Personal/skills/skill_index.md` is not mistaken for an empty install. Path field plus Browse, **Add to System Message** for a tree that is already there, **Open Folder**, and **Browse BotSkills**.
- **Fill In My Profile starts the interview.** One press emits `promptRequested`, closes Settings, lets the main window save `skills_dir` and the system message, and only then sends the prompt that reads `user_profile/user_profile_skill.md` and interviews the user. It is enabled only when that skill is actually installed, and the tab lights exactly one action at a time: install → interview → nothing.
- **Installed skills keep usable permissions.** Qt copies a resource file's read-only flag through, so every copied file is explicitly set to 0644 — and 0755 for `.py`/`.sh`, which the skill docs invoke as `./memory.py`. Without it a user could not edit the skills they were just given.
- **The shared logic is one header, `gui/skillshelper.h`, with its own test target** (`pengy_skills_test`, 12 cases) covering root resolution, "installed" detection, a non-destructive install, the append-once pointer and the profile marker. It is byte-identical to PengyCPP's copy, and its rules mirror the Python edition's `pengy/core/skills_install.py`.
- **No core change was needed.** `skills_dir` round-trips through `Config`'s `#[serde(flatten)] extra` map, so the CLI and web UI preserve it untouched.

## v1.13.1 — 2026-10-27

The `ask_user_question` dialog was unreadable on COSMIC. It opened with its option list collapsed to a ~70px strip, so the choices could not be seen, let alone clicked; GNOME was unaffected.

- **cosmic-comp opens a new toplevel at its *minimum* size, and a dialog that publishes a maximum width loses its requested height.** `setMaximumWidth(750)` on the question dialog made a `resize(584, 394)` arrive as `xdg_toplevel.configure(584, 140)` — the layout minimum, header and buttons only. Measured on the same session: no constraint → 584x394, `setMinimumWidth(450)` → 584x394, `setMaximumWidth(750)` → 584x140, both → 584x140. `resize()` is only a suggestion on Wayland; a minimum size is the part of the request a compositor must honour.
- **The dialog now publishes the size it wants instead of a maximum.** No window min/max constraints: the 750px width cap is applied to the computed content size (and bounded by the screen), the scroll area gets a minimum height so options stay visible, and the wanted height is set as the dialog's minimum before the advisory `resize()`. Verified on COSMIC at 120% scale: one question → 584x394 with every option visible, three questions → 584x650 with a scrollbar, one pathological 1900px-wide option → 750 wide with a horizontal scrollbar. Unchanged geometry on compositors that honour `resize()` (X11/offscreen measurements are byte-identical to v1.13.0).
- **The other dialogs were audited for the same pattern and are not affected.** No other toplevel sets a maximum size hint: the tool-confirmation dialog (840x480), task editor (560x380), sudo prompt and placeholder prompt are honoured in full, the tasks dialog's list scrolls, and the image preview sizes itself from a pixmap-derived minimum. The settings dialog is the only one COSMIC trims (579x570 → 579x494) and it degrades cleanly — every field stays readable and the system-message box keeps its scrollbar.

## v1.13.0 — 2026-10-23

Opt-in proactive context compaction and bounded reply recovery, shipped across the Python, Rust and C++ editions.

- **Opt-in proactive context compaction in Python, Rust and C++.** Set `context_window` or per-model `context_windows`, or explicitly opt into bounded discovery with `context_window_auto`. Defaults remain off; `compact_at_percent` defaults to 75. No legacy model-window table or fixed characters/token divisor.
- **Settings and CLI controls.** Qt LLM Settings and web Settings expose per-model Off / Auto-discover / Explicit window, with a shared threshold. `/auto-compact [off|auto|tokens] [percent]` shows/changes the same policy. Other models, reactive recovery, saved windows and checkpoints are preserved.
- **Provider-calibrated pressure before every tool round.** Pair actual request text/schema/argument characters with `usage.prompt_tokens`. Cold starts send normally; validated calibration survives later turns in the same process. Output reserve, hysteresis, and bounded proactive steps preserve reactive recovery capacity.
- **Reuse the provider-only recovery ladder.** Historical reasoning, tool previews/stubs, and protected-turn history summaries reduce the outgoing view only. Original transcripts and tool outputs remain intact; completed tools are never replayed. Failed proactive summaries keep the previous view and still permit the request. CLI, desktop and web render an accurate proactive notice.
- **Bounded reply recovery.** Long `length` stops with no requested output cap get one additional reduction attempt. Reasoning-only empty `stop` replies get one thinking-off retry when a supported endpoint/model mechanism is configured. Bounded summaries use only that explicitly configured mechanism; normal conversation effort is unchanged.
- **Shared configuration and caches.** Native editions preserve unknown settings. Route-specific window caches and checkpoints share formats across all editions; discovery recognizes selected-model metadata and Strata's explicit context-limit message without confusing prompt size with window size.
- **Validation and local testing guide.** Shared arithmetic and loop fixtures cover 128K/256K/1M windows, thresholds, budgets, missing usage, failure safety and reply retries. Rust live tests passed on DeepSeek V4.1 Flash and Strata/Qwen 3.8, including a 249K-character mid-turn tool result whose unreduced view was genuinely refused. Python/C++ ports are regression-tested, not separately live-validated. See `docs/proactive-context-local-testing.md` and the linked live evidence.

## v1.12.5

- **HTTPS trusts the operating system's roots, not a copy compiled into the binary.** reqwest was built with `rustls-tls`, which embeds webpki-roots: a frozen copy of the Mozilla list that kept trusting `emSign ECC Root CA - G3` after the eMudhra compromise (2026-10) had distros remove it. The core, CLI and web crates now use `rustls-tls-native-roots`, so the LLM client, downloads and fetches verify against the OS store (`/etc/ssl/certs` on Linux, the system store on Windows and macOS) and pick up future removals with OS updates. primp (web search) cannot be limited to native roots — it always merges its own webpki list — so `Cargo.lock` moves webpki-roots 1.0.8 → 1.0.10, the first release without that root. `pengy-cli`, `pengy-web` and `libpengy_core.a` no longer contain it.

## v1.12.4

- **An interrupted `pengy-cli` cleans up before it dies.** `pengy-cli` is mostly run by other programs as a one-shot subagent, and a caller that gives up on it sends SIGTERM (or SIGINT/SIGHUP). With the default actions the process died on the spot, skipping the turn's cleanup: the running tool's process group (its own session, so the signal never reached it) kept running, a sudo askpass password file stayed in the temp directory, and the dangling `tool_calls` repair never ran. The new `cli/src/sigwatch.rs` routes SIGINT/SIGTERM/SIGHUP during a turn (`TurnGuard`): the handler only records the signal and writes a byte to a pipe, and a watcher thread kills the tool's process group (`ToolContext::kill_all`), removes askpass files (`tools::cleanup_askpass_helpers`, backed by the new `LIVE_ASKPASS` registry) and — when the signal ends the process — re-raises it if the main thread has not finished within a second (it can be blocked in a prompt), restoring the terminal first. `drive_chat` polls instead of blocking on the event channel, so the signal is noticed within 100 ms even while a request or a tool is still running; the turn is abandoned, the chat repaired and saved, and then the process dies by that same signal — in single-shot, or for SIGTERM/SIGHUP anywhere — so the caller sees exactly what it saw before (killed by SIGTERM, status 143) and an interrupted run never exits 0. With `--output json`, stdout also gets `{"error": {"type": "interrupted", "message": …}}` so it stays a valid document. Interactive Ctrl-C during a turn stops that turn and returns to the prompt; Ctrl-C at an empty prompt still quits. A second signal during cleanup ends the process at once. Windows keeps its defaults. Tests in `cli/tests/signals.rs` (the real CLI against a stub endpoint).

## v1.12.3

- **A removed or submitted file chip no longer leaves a dangling Qt child.** `removeChip`/`clearChips` (Qt GUI) called `deleteLater()` on the chip without detaching it from the chips row, so the widget stayed in the row's child list until the deferred delete ran. With no event loop delivering `DeferredDelete` (a pytest run), a later widget teardown walked the freed chip inside `QObject::~QObject` and segfaulted -- the single-process full-suite crash in the Python edition's `test_tabs`. Each chip is now detached with `setParent(nullptr)` before the deferred delete.

- **Unsupported image inputs are remembered per endpoint/model.** A confirmed unsupported-image API error now records a small persistent route entry in `image_rejections/`. Subsequent turns, new clients, tabs, and app restarts omit image parts for that same route instead of resending the original image and rejecting it again. Other endpoints/models are unaffected; malformed image URLs/formats and unrelated errors never set the flag. Original chat attachments remain available for viewing, export, and a different vision-capable route. The omission notice is attached once beside the first omitted image in the model-facing request, not appended as a new user message after every tool round. Delete the route entry (or the cache directory) to retry if provider capabilities change. Rust additionally removes attachment references before image rehydration. Cache schema/route keys are shared by all three editions; failed cache writes retain the observation in-process without failing the turn. Regression tests cover cross-turn suppression, fresh clients, switching routes/models, new `read_image` results, reset, and unrelated errors.

- **A retry announces when it launches: `LlmEvent::RequestStarted`.** `Retrying` announces a backoff pause ("Timeout — retrying in 0.9s (1/3)"); the moment that sub-second sleep ends, the retry request is in flight — bounded only by `llm_timeout` (300 s by default), with no event until it resolves. A surface that has just shown the pause therefore advertised a finished backoff for the whole attempt. The new event fires when the attempt launches (`stage: "turn"`, same `attempt` its announcement promised, after it — never before), and before every context-recovery summary call (`stage: "summary"`), which were previously invisible from end to end: the recovery's own retries slept and re-sent with **no events at all**, on any frontend. `recover()` summary retries now emit ordinary `Retrying` notices too. Frontends: the web UI swaps the stale "retrying in Xs" card back to the live spinner; the Qt sidebar flips to "Thinking…"; the CLI explicitly prints its in-flight indicator. Pinned by `every_retry_announcement_is_followed_by_a_launch_notice` in `tests/ffi_event_contract.rs` and the recovery `loop_tests`.

- **Retry chains share a 31-second admission window.** Every retry category shares a clock opened at the first retry decision. Further retry decisions must occur within 31 seconds and remain within their attempt-count budget. This is **not a hard total wall-clock deadline**: an already admitted request retains `llm_timeout`, and an approved backoff may outlast the window. At the default 300-second timeout, one full-length retry prevents admitting another. The live 20-second-timeout experiment ended after three attempts (~63 s), not two attempts or exactly twice the timeout. C++ and Python now use the same admission policy.

- **Desktop status follows request events, not delayed timers.** The sidebar returns to Thinking when the core announces that a retry is in flight. Context-recovery notices keep the in-flight indicator running too. No fallback timer can change a newer turn on the same tab.

- **The Settings model fetch has a 15-second wall deadline.** Both inactivity and total wait are bounded. Results are posted through a guarded dialog reference on the UI thread, so closing Settings during a fetch cannot dereference a deleted dialog. Timeout failures include the network error.

## v1.12.2

- **`apply_changes` diffs stay small when the edits are far apart.** `match_lines` in `tools.rs`, shared with the C++ edition. The diff's line matcher fell back to "one replace" whenever the region between the first and last edit was too big for its LCS table (4M cells, about 2000 x 2000 lines), so two 2-line edits 2042 lines apart in a 4024-line `Cargo.lock` printed a single `@@ -358,2049 +358,2049 @@` hunk: every untouched line in between shown as removed and re-added, ~4100 lines of output for a 2-line change. A region over the cap is now split on lines that occur exactly once on each side (kept in order by a longest increasing subsequence, as patience diff does) and each gap is matched the same way, so the same edit prints two 7-line hunks in any size of file. Only a large region with no such line at all keeps the coarse replace. Regression tests: `hardening_tests` in `tools.rs`.
- **A failed `does_not_contain` shows the line it matched.** Postconditions are plain substring tests over the whole edited file, comments and strings included, and the error only said "still contains forbidden text", so a guard that matched the caller's own docstring looked exactly like an edit that had left the bad code in, and got retried blind. The error now reads `postcondition 0: <path> still contains forbidden text at line 4: """No longer builds an httpx.Request.""" (+1 more)` (the line trimmed, a line over 160 characters cut to a window around the match), and the schema description says what the check tests. Identical text in all three editions.
- **A timed-out command returns what it printed before it was killed.** `run_bash` (local and `host=`), `run_powershell` and `run_python` threw the output away on timeout and returned only "Command timed out after N seconds", which is the worst case for a watcher or a long build: the last lines are what explain the hang. The result is now `Error: Command timed out after N seconds. Output before it was killed:` followed by the output, snipped and binary-guarded like any other. With no output the message is unchanged.
- **The web prompt lease no longer stops long unattended runs.** v1.12.1's lease had two bugs that together cancelled any web run still going about 30 minutes after its first tool call, browser open or not. `ViewerGuard` lived inside a `stream::once` future and was dropped on the stream's first poll, so every attached browser counted as gone at once. And every `tool_request` armed the lease, including auto-approved ones (`all` mode, `safe` with read-only tools, after "yes to all"), and only an answer cleared it. Now `attach_viewer` holds the guard for the stream's lifetime, and `arms_prompt_lease` counts only a confirm that waits or a question. The sudo provider arms the lease itself; before, it pushed its event directly and was never leased. On expiry the lease used to set `cancel` only, which neither a confirm/question wait (blocked in `cmd_rx.recv()`) nor a sudo wait (blocked on its condvar) ever looks at. So the run said "being stopped" and stayed blocked forever. The watchdog now sends `WorkerCommand::Cancel` through a weak sender (it must not keep the channel open, because Stop relies on its close) and wakes the sudo wait, and the worker marks itself done. Stop now also wakes a sudo wait, which held its thread forever. Tests on a paused clock in `web/src/main.rs` (`tokio` `test-util`, dev-only).
- **Ctrl-C / Ctrl-D at the CLI's tool confirmation aborts instead of executing.** `prompt_tool_confirmation` mapped "no line" to `"1"`, so on a terminal the keys a user presses to get out ran the tool. Both now take the "[4] Abort run" path, matching the Python edition. Verified on a pty against a stub endpoint: before, Ctrl-D wrote the file and the run continued; now nothing is written and there is no further model request.

## v1.12.0

- **Tool-call arguments are validated against the tool's own schema before anything runs.** Models — small local ones especially — routinely send arguments that are *almost* right: `"3"` for an integer, `"true"` for a boolean, a bare string where a list is expected, or a key in the wrong place. Until now each handler read only the keys it knew about, so a misplaced key (`dry_run` inside a per-file change) or a mistyped value (`dry_run: "true"`) was silently replaced by its default — and a "preview" wrote files. `tool_args::normalize_arguments` now runs first in `execute_tool_inner`: unambiguous slips are coerced silently (a numeric string or integral float for an integer, `"true"`/`"false"` in any case or `0`/`1` for a boolean, a single value where an array is expected, a JSON-encoded string where an array or object is expected, an enum value in the wrong case), `null` counts as an absent key, and anything else rejects the whole call with an error naming the offending key — an unknown key at any depth (the error lists the valid keys, sorted, and names a top-level key used in a nested object as "a top-level argument"), a missing required key, or a value that can't be coerced. Malformed tool-call JSON is kept as `{"_raw_arguments": …}` (`tool_args::parse_raw_arguments`) and reported to the model ("were not valid JSON") instead of running the tool with `{}`, and one level of double encoding is unwrapped. `ask_user_question` never reaches `execute_tool`; the harness checks it against the same schema first (`tools::validate_question_arguments`), so a malformed or empty `questions` list goes back to the model as an error instead of reaching the user as a broken form. The messages are identical across the three editions.
- **Writes are atomic.** `write_file`, `replace_in_file` and `apply_changes` no longer write a target in place: each stages a hidden temp file beside the target (`StagedWrite`), checks and syncs it, copies the target's permission bits (and owner where allowed), then renames it over the target — so a failed write (disk full, quota) leaves the original intact and no stray file. Symlinks are followed (the link survives, its target is edited), a target the user made read-only is refused as a plain open would be, and a directory that won't allow a temp file falls back to a checked in-place write. `apply_changes` stages every changed file before renaming any (a staging failure reports "no changes applied" and discards all temps), and returns a difflib-format unified diff (`unified_diff`; 3 lines of context, every line newline-terminated) in all editions. Duplicate paths — including two spellings of one file, or a file and a link to it — are rejected.
- **Editing a Windows file no longer converts it to LF.** Files are read without newline translation, and when an exact-text edit (`old_str`, `old`, `anchor`) has no match as typed, contains `\n` but no `\r`, and the file uses CRLF, `match_newlines` retries it with CRLF and the replacement is written the same way.
- **`replace_in_file` gains `replace_all`.** `old_str` still has to match exactly once by default; the multiple-match error now points at `replace_all=true`, which replaces every occurrence and replies `✅ Replaced N occurrence(s) in <path>.` (zero matches is still an error).
- **`search_content` searches by content, not by extension.** An extension allowlist silently hid whole languages (`.cs`, `.vue`, `.tf`, `.ps1`), logs and extensionless scripts, and the model got "No matches" with no hint that the files were never searched. A file is now skipped only if it has a known binary extension, holds a NUL byte in its first 8 KB, or is over 10 MB (`search_skip_reason`); hidden directories and files are searched (`.github`, `.config`, `.env`) and only the noise list (`.git`, `node_modules`, `__pycache__`, tool caches, `.venv`, `.cache`, `*.egg-info`) is pruned, never the search root itself. Adds `ignore_case`, matches `file_glob` against the file name when it has no `/` and the root-relative path when it does, visits files in sorted order, and always reports how many files were searched and how many were skipped on a no-match reply.
- **`glob` matches the whole relative path.** `*` and `?` stay within one path segment, `**/` spans directories, and `{a,b}` lists alternatives (`glob_to_regex`). Hidden directories are walked only when the pattern names one (`.github/**/*.yml`) and hidden files only when the last segment starts with `.`; results are directories first (trailing `/`), then by path.
- **`download_file` never clobbers an existing file with a failed download.** The body streams into a hidden temp file that replaces the destination only once complete, so an HTTP error, size cap, stall or write error leaves any same-name file untouched (a successful download still overwrites).
- **Terser tool descriptions.** Descriptions now state only the contract a model wouldn't assume (what comes back, limits, what is skipped); "don't do X" guidance moved into the error the mistake produces, which costs tokens only when the mistake happens. The schemas (names, parameters, every description string, nested ones included) are byte-identical across the three editions. A canary eval on a local Qwen model (24 tasks) showed the terse set (−32% schema tokens) with no loss in pass rate. Regression tests: `hardening_tests` in `tools.rs`.
- **A headless CLI run no longer reads as a refusal.** `ask_user_question` in a run with no TTY on stdin (`pengy-cli "…" < /dev/null`, scripts, CI) has nobody to answer, and "User cancelled the question." made models read it as a refusal and stop with nothing done. The CLI now replies with `unavailable: true` and the model gets `NO_USER_ANSWER`: take the clearly most reasonable option and state the assumption, but leave a pure guess undone and say what is needed. The wording was chosen by eval — "choose and continue" made the model invent a target value for "change the currency"; this version still acts where the repo makes one answer clear ("bump the timeout" → 60, stated) and stops where it doesn't.

## v1.12.1

- **Provider timeouts are retried, not fatal.** Pengy asks for the whole reply in one non-streaming request, so a timeout usually means the endpoint was *busy* — a single-slot llama.cpp server, a proxy whose upstream ran out of time, a slow engine whose prefill ate the budget — and until now it was the one failure with no recovery: only 429/529 were retried, so a single timeout ended the turn with "Could not reach … (timed out)". A **408 Request Timeout**, a **504 Gateway Timeout**, and reqwest's own timeout (`llm_timeout` elapsing with no answer at all, `error.is_timeout()`) now re-send the request on the same backoff ladder as 429/529 (1s, 2s, 4s, honouring `Retry-After`), with a budget of **3 per request** — deliberately smaller than the 5 used for overload, because each attempt costs up to `llm_timeout` of wall clock and five at the 300 s default would hang a turn for ~25 minutes. Cancel is polled during every backoff sleep (`sleep_interruptible`), so a long chain is escapable. Once the budget is spent the user gets the ordinary timeout message, unchanged. The context-recovery summary request gets the same budget (its prefill is exactly what blows the timeout on a slow engine). Plain connection failures — refused, DNS, TLS — are deliberately *not* retried: the endpoint is not there, and retrying only delays the "is your server running?" help. `LlmEvent::Retrying` gains `reason: "timeout"`, so the CLI, desktop and web now read "Timeout — retrying in 2.1s (2/3)" instead of "Overloaded". Core: `MAX_TIMEOUT_RETRIES`/`TIMEOUT_STATUSES`/`pause_after_timeout`/`sleep_interruptible` in `llm_client.rs`; tests in `tests/ffi_event_contract.rs` (the `llm_timeout` regression test now pins a *bounded* chain, since the turn spends its budget before reporting the timeout).

- **Transient endpoint failures no longer end a long task.** Same contract as the Python edition, in `llm_client.rs` / `chat_manager.rs`: **500/502/503** (proxy restart, rolling deploy, crashed upstream) were fatal on the first hit, as was a **connection that drops mid-task** (server restart, OOM kill, sleep/wake, VM address change — indistinguishable from "your server is not running", fatal in 0 s), and a **mid-turn history save** threw away an answer the model had already produced. 502/503 retry 3 times, 500 once (a 500 is often the request's own fault), on the same ladder as 429/529. A connection failure is retried 3× only once this endpoint has answered in this process (`endpoint_has_answered`, keyed by base URL); first contact keeps failing fast so the "is your server running?" help arrives immediately. CLI and web mid-turn saves report a failed write once and continue. A retry never changes the reported failure: when the retry itself fails with nothing more informative, the error that started the chain is reported. `LlmEvent::Retrying.reason` gains `"server"` and `"unreachable"`; CLI, web and Qt label them "Server error" / "Unreachable" / "Timeout". Tests in `tests/ffi_event_contract.rs` (502/503 retry, 500's single retry, mid-session refusal retried, first-contact refusal not retried, chain keeps the original error).

- **A 200 that carries no answer is now a failed turn, in every edition.** Same contract as the Python edition. **No `choices` at all** (the shape a proxy answers when it loses its upstream mid-generation) is retried **once** and then reported actionably — the check moved into the request loop, where the retry machinery lives, so the response body is read on success and the choices check can re-send. **A message with neither content nor tool calls** ended the turn as a completed answer: the chat stored a blank assistant message the next turn reads back as something the model said. It is now an `error` event with `kind: "empty"`, never delivered as a reply. The message names the observed causes, including the documented field case (BotTalk `ff4f1c1f`): a reasoning model whose whole output allowance goes to reasoning tokens answers with empty content and `finish_reason=stop` — when reasoning is present the message points at the output allowance and reasoning effort. `finish_reason=length` stays on the generation-limit path; an empty message with tool calls is still a normal round. The summary request's no-choices case now says so instead of degrading to the generic "incomplete". Tests in `tests/ffi_event_contract.rs` (no-choices retried then reported, recovery, empty reply reported and never delivered, reasoning hint, and the two negative controls). Note for future tests here: the FFI harness passes `tool_confirmation="none"`, which *waits* for a confirmation no test sends — a test exercising a tool round must use `"safe"`.

- **A prompt nobody can answer no longer strands a run.** Same contract as the Python edition. **Headless CLI:** `prompt_tool_confirmation` used to fall through `unwrap_or("1")` on EOF and **execute** the tool — an unattended run silently approving write tools it never showed anyone. With no TTY it now returns a "no user available" code, the core reports `NO_USER_CONFIRM` to the model (not a refusal), and the run carries on. **Web worker with the tab closed:** the confirm/sudo/question waits are now bounded by a *lease* — `prompt_watchdog` announces each minute while a prompt is unanswered and no SSE viewer is attached, and stops the run with a notice after 30 minutes. Attached viewers (`WebWorker::viewers`, tracked by the SSE stream via `ViewerGuard`) keep the indefinite wait that v1.11.4 asked for. New `SseEvent::Notice` (non-terminal) for the announcements. Tests: two core tests in `llm_client.rs` (headless decline wording + real-decline control).

- **The Rust web UI no longer calls a function it never defined.** The v1.12.0 `notice` event handler in the web chat page called `appendRecoveryNotice(...)`, which exists in the Python edition's template but was never added to the Rust one — so every harness notice (a history save that failed, a prompt nobody is answering, context recovery that kept the full history) threw a `ReferenceError` in the browser and showed nothing, in the release that shipped the notice feature. The function is now defined in the Rust template with the same body the Python edition uses, and it renders the same `alert-info` card the C++ edition builds inline. Caught by the existing `chat_template_defines_every_function_it_calls` test, which diffs every call site in the generated chat page against its definitions.

## v1.11.5

- **The token count advances during a turn, not only when it ends.** The sidebar's "Tokens: N in / M out" label and the web navbar badge only updated on `final_response`, so a long agentic turn showed a stale count until control returned to the user. `LlmEvent::ToolRequest` and `LlmEvent::QuestionRequest` now carry the turn's running usage (a `#[serde(default)]` field, so older producers still deserialise), and the GUI and web UI add it to the persisted chat total, so the count ticks after every model round. The value is display-only: the authoritative total is still written once, by `add_usage` on the final response, so repeated events cannot double-count and a failed turn leaves the stored total untouched.

- **The desktop Status bubble no longer blows out the sidebar during context recovery.** The sidebar's Status label sizes to its own text, and the context-compaction event set a full sentence there — "Context limit — retrying with N fewer tool-output characters (a/b)" — which raised the window's minimum width from 498 px to 864 px and pushed the left split open. It now reads a constant "Context recovery". The event's `chars_removed`/`attempt`/`max_attempts` fields are unchanged. The 429/529 "Overloaded — retrying in Xs (a/b)" message is deliberately left verbose: those states are rare and indicate a downstream inference problem worth seeing in full.
- **Harness notices and turn errors no longer masquerade as assistant messages.** The context-recovery line and the failed-turn error text were appended as ordinary assistant messages, so they carried the "Assistant 🤖" label and read as answers. Both now render on their own highlighted card via new `notice` and `error` roles in `ChatView`, using fixed light/dark `notice_*` (info) and `error_*` (danger) surfaces — Bootstrap's `alert-info`/`alert-danger` colours, so the desktop matches the web. The tokens live only in the base themes, so every accent keeps them. The Python and C++ editions get the same roles and colours, and the web UI now shows the same highlighted alert the Python web already had for context recovery (it previously rendered a plain grey status line that vanished on the next event).
- **The context-recovery notice is no longer invisible for tool-output compaction.** Full context recovery emits a `message`; the lighter tool-output compaction path emits none, and this desktop required a non-empty message — so that path showed no notice at all, while the Python desktop fell back to a default line. All three desktops now fall back to the same text (`"Context recovery — full history retained."`).

## v1.11.4

- **The GUI now honors the configured LLM timeout.** `pengy_llm_chat_run()` passed a hardcoded 300 s to the chat loop and never read `config.llm_timeout`, so the desktop app's "LLM timeout" setting — which the Settings dialog still wrote — had no effect on real requests; only the CLI and Web UI honored it. The FFI now reads the setting the same way they do, so a slow local model no longer fails as "Could not reach <url> (timed out)" at 300 s with no way to raise it from the desktop app. The GUI also now propagates the image limits (`image_max_dimension`/`image_max_mb`/`image_quality`) to the core via `pengy_tool_set_image_limits`, which the CLI and Web UI already did — the LLM-side image parts and `read_image` previously used the core defaults regardless of the setting.

## v1.11.3

- **Recover from short truncated replies, not just empty ones.** A `finish_reason: length` reply with a lead-in sentence (e.g. "Redoing it properly:") or a truncated tool call now triggers automatic context recovery when the provider reports fewer than 1,024 completion tokens (and fewer than `output_token_limit`, if set) — too short to be an output cap, so the window was nearly full. Previously only an empty reply qualified, and long agentic runs failed outright. The truncated reply is discarded and no tool from it runs. Longer or unreported completions still fail safely. Length errors now include prompt/completion token counts and say whether recovery was attempted.

- **Reserve the final context-recovery retry for history.** Attempt 4 prioritizes a summary of eligible older completed turns instead of allowing reasoning/tool reductions to consume the entire retry budget. If no eligible turns or insufficient summary-call budget exist, the last attempt remains available for tool compaction. Failed or non-reducing summaries stop safely; the active task, recent-turn protection, full transcript, and four-attempt limit are unchanged.

- **Harden macOS packaging.** Create the compressed DMG directly instead of mounting a writable image to set a cosmetic icon attribute. Deploy only the required Qt plugin families, repair residual bundle-local library paths, and verify signatures and isolated binary launches before packaging. Adds packaging regressions; application behavior and the v1.11.2 tag are unchanged.

## v1.11.2

- **Automatic context recovery.** On explicit context overflow or an empty length-truncated reply, progressively reduce a provider-only conversation view: omit historical reasoning text, preview/stub large tool results, then summarize old completed turns. Protect instructions, the active task/tool chain and recent turns; keep required continuation state and the full transcript. Bounded retries and tool-free summary calls never rerun completed tools. Durable validated checkpoints avoid restoring oversized history next turn; recovery notices explain what changed. Optional output-token allowance and recovery settings are documented in `docs/context-recovery.md`.

## v1.11.1

- **Report generation truncation instead of a successful blank answer.** Completions with `finish_reason: length` now fail clearly before tool execution or assistant-history persistence. Partial text is labelled incomplete in the error; truncated tool calls are never executed. No automatic retry or context reduction is attempted because a generation cap does not prove context overflow. Single-shot CLI returns exit 1 and a structured error in JSON mode. Token-budget and history-compaction policies are unchanged.

## v1.11.0

- Remove the legacy Minimal reasoning-effort option from the GUI quick-settings dropdown and GUI/web Settings lists; all other options are unchanged.

- **Per-tab reasoning effort and last-response throughput in the GUI.** The quick-settings panel replaces the Tool Confirm display with an Effort selector, saved with each chat. Global setting follows Settings; Provider default explicitly omits the reasoning hint. Last-response tok/s uses API-reported output tokens divided by the final successful HTTP request's wall time (including network/prefill/reasoning, excluding tools and retry waits), and is saved with the chat rather than accumulated. Missing API usage displays —; cumulative token totals remain separate and now reset correctly when switching to an empty tab. Tool-confirmation policy remains available in Settings.

- **AppImage packaging guard works with newer Qt (no behaviour change on Qt 6.4).** The post-package check required the standalone library `libQt6WaylandEglClientHwIntegration.so.6` to be bundled. Qt 6.5 and later (including 6.10) instead ship the Wayland EGL client integration as a `wayland-graphics-integration-client` plugin, so on those hosts the guard failed the build and exited non-zero *after* `linuxdeploy` had already produced a correct AppImage — which aborted any `set -e` caller (e.g. `newpengy.sh`) before it could install the new AppImage, leaving the previous version's file in place. The guard now accepts either the Qt ≤ 6.4 standalone library or the Qt ≥ 6.5 plugin. Building the AppImage also requires `patchelf` and `qmlimportscanner` (from `qt6-declarative-dev-tools`) on `PATH`; the `qmlimportscanner` half of this is the same failure mode documented for v1.9.2.

- **Reliable proxy continuation.** Preserve opaque proxy reasoning/continuation envelopes across tool calls and saved-chat resumes, even when visible reasoning preservation is off; drop model-bound proxy state when switching models.
- Coordinated v1.11.0 release across the Python, Rust, and C++ editions.

## v1.10.0

- **Native PowerShell on Windows (`run_powershell`, ported from Python Pengy).** On Windows the model now gets `run_powershell` for local commands instead of a `run_bash` that tried to start `bash.exe`, which a clean Windows install doesn't have. It uses PowerShell 7 (`pwsh`) when installed and otherwise the Windows PowerShell 5.1 that ships with Windows (never `cmd.exe`). The tool description tells the model which version it has, and whether PengyR is running as Administrator: if not, admin-only steps are reported back to the user instead of attempted through `Start-Process -Verb RunAs` or `sudo`. Scripts are run from a UTF-8 temp file compiled with `[ScriptBlock]::Create` (the prelude is byte-identical across editions), so there is no command-line quoting, no execution-policy prompt, and no `-EncodedCommand` for endpoint security to flag. Output is plain UTF-8 text with no ANSI colour or progress noise, and a script that throws or fails to parse exits 1. On Windows `run_bash` is kept only for remote hosts (`host` is required); remote sudo works exactly as on Linux and macOS. Linux and macOS are unchanged.
- **No console flashes on Windows.** Tool subprocesses (PowerShell, ssh, Python, and the `taskkill` used by Stop) start with `CREATE_NO_WINDOW`, and `taskkill` is invoked by its absolute System32 path.
- **No console window behind the Windows GUI.** `pengy.exe` is now built as a Windows GUI app (`add_executable(pengy WIN32 …)`), so launching it from Explorer or a shortcut no longer opens a console window next to it. `--help` and `--version` attach to the terminal that launched them, so they still print. The `hostname` lookup behind the `{hostname}` system-message placeholder now also starts with `CREATE_NO_WINDOW`; without it, the windowed app would have flashed a console on every render.
- **Windows exe icon.** `pengy.exe` now embeds the Pengy icon (`gui/pengy.ico`, 16–256px, via `gui/pengy.rc`), so Explorer, the taskbar and shortcuts show it instead of the generic Windows program icon.
- **Windows MSI installer.** Releases now include `PengyR-Windows-<version>.msi` next to the zip. It installs per user into `%LocalAppData%\Programs\PengyR` (no admin prompt), adds a Start menu shortcut, and replaces the previous version on upgrade; uninstalling leaves chats and settings alone. Built with WiX v5 from `msi/pengy.wxs` via `msi/build.ps1`, and every release build installs, upgrades and uninstalls it on the CI runner before publishing.
- **Windows builds bundle the MSVC runtime.** The zip and MSI ship the Visual C++ runtime DLLs next to `pengy.exe` instead of windeployqt's `vc_redist.x64.exe`, so PengyR starts on a clean Windows install without a separate runtime install.

- **Retire stale sudo and question dialogs with their worker.** If a tab's worker finished, was stopped, or was replaced while a sudo password prompt or an `ask_user_question` dialog it had raised was still open, the dialog lingered and answered a worker that was gone. Those prompts are now tracked against the worker that raised them and are dismissed when it exits, and queued questions from a retired worker are dropped.
- Coordinated v1.10.0 release across the Python, Rust, and C++ editions.

## v1.9.3

- **Image previews and save controls.** Drag and drop image files into the chat input, preview attached images before sending, remove individual images, and save images shown in chat to disk. Includes regression tests for drag-and-drop and image preview.
- Coordinated v1.9.3 release across the Python, Rust, and C++ editions.

## v1.9.2

- **Restore Linux downloads.** The v1.9.1 Linux release job built the .deb but failed before uploading either Linux asset because linuxdeploy-plugin-qt could not find `qmlimportscanner`. Install `qt6-declarative-dev-tools` on the release runner, then rebuild and upload the AppImage and .deb together. The v1.9.1 tag remains unchanged.

## v1.9.1

- **Recover from aggregate context-limit errors without rerunning tools.** Explicit provider context-overflow responses (HTTP 400/413/422 with recognized code or message) trigger at most four request-only tool-result reductions: retain head/tail previews first, then stub older results, protecting the latest tool result until necessary. Full tool events and saved history stay intact, including assistant calls and matching tool IDs. The CLI, GUI, and web surface `context_compacted` progress. Stub-server tests cover successful recovery, original history, no repeated tools, unrelated 400s, and failures with no eligible tool output. The per-tool output cap remains a separate safety limit; proactive aggregate budgeting is not part of this release.
- **Fix: AppImage Wayland plugins now use only the bundled Qt runtime.** Manually
  bundled Wayland plugins did not receive the AppImage-local RPATH that
  `linuxdeploy` gives its auto-discovered XCB plugin. On rolling-release hosts
  with a newer system Qt (such as CachyOS/Arch Qt 6.11), the loader mixed the
  host `libQt6WaylandClient` with PengyR's Qt 6.4 runtime and native Wayland
  startup aborted. The package now patches the Wayland plugin RPATHs, bundles
  the complete Qt Wayland library family (including EGL hardware integration),
  and verifies both conditions during the build.
- **CI cache isolation.** Separate Cargo cache keys for check, tests, and GUI prevent jobs with different profiles from sharing build outputs. The tests job now caches dependencies only (not compiled `target/ci` objects); prior Rust test jobs had spent over 45 minutes in the build/test step and timed out. The release workflow is unchanged.

## v1.9.0

- **Remote sudo over ssh (ported from Python Pengy).** `run_bash` takes an optional `host`: the command runs on that machine over ssh (key-based login required), and `sudo` there works exactly like local sudo — explicit `sudo` plus `elevated=true`, a password prompt that names the host in the GUI, Web, and CLI, and delivery through a single-use `SUDO_ASKPASS` helper on the remote side, so the password is never on an argv or in the command's environment. Passwords are cached per host for the run and never offered to another host; a failed sudo authentication (local or remote) now discards the cached password instead of replaying it. Stop kills the remote command and cleans up its askpass directory. The wrapper script is byte-identical to Python's (a test pins its hash); placeholder substitution is single-pass, so a password or command containing placeholder text can't break the quoting. The FFI `SudoState` struct gained a `host` field.
- **Actually fixed web sudo password prompts hanging.** `run_bash` called the sudo password provider directly on a Tokio worker thread, and the web provider blocks that thread on a `Condvar` until the browser answers. Publishing `sudo_request` had just woken the SSE stream task, and a task woken from a worker thread goes into that worker's LIFO slot, which other workers cannot steal. The stream that should deliver the prompt was therefore stuck behind the blocked thread, and the UI spun forever. Reopening the chat "fixed" it only because the new stream ran on a free worker and replayed the event log. The provider now runs via `spawn_blocking`. `ask_user_question` was never affected because it waits with `.await`. A multi-thread regression test (`sudo_provider_block_does_not_starve_woken_tasks`) fails without the fix. The v1.8.7 SSE padding has been removed: it was not the cause, and the hang reproduces with plain `curl`.

## v1.8.7

- **Attempted fix for web sudo password prompts; did not fix them.** Added a 2KB SSE comment prelude on the theory that browsers buffered the first small event. That theory was wrong, and the prelude was removed in the next release (see Unreleased).

## v1.8.6

- **CLI panel layout and emoji handling are reliable.** ANSI styling is measured as zero-width and is kept intact across wraps, so Rust's Markdown/tool panels retain aligned right borders. Complex UTF-8 emoji (including joined emoji, flags, variation selectors, and keycaps) are preserved in all CLI editions.
- **Fixed a critical fast-web-turn replay race.** The web event log is authoritative even before a browser subscribes: event counts are retained and SSE replay no longer loses a completed response when it finishes before `EventSource` attaches. The web UI also defines its wake-lock helpers before send-state code uses them.
- **Skills and specs are current.** README and skills documentation now direct users to [BotSkills](https://skills.catbee.ca) for inspectable reusable skill packages. Cross-edition specs now document durable attachment storage, per-chat files/index, current Tasks surfaces, and SSE replay requirements.

- **The defaults are local now, not OpenAI.** `base_url` is
  `http://127.0.0.1:11434/v1` — Ollama's OpenAI-compatible port, which needs no
  API key — and `model` is **empty**, because a local server ships no model of
  its own (a fresh `ollama list` is empty, so naming one would just fail on the
  user's first message). This is the audience the app is for: people running
  Ollama or llama.cpp on their own machine, not people with an OpenAI account.
  Existing `settings.json` files are untouched — anything already configured
  wins, and nothing is rewritten.
- **An unset model explains itself instead of being sent.** Until a model is
  chosen, `llm_client::chat` emits an `error` event with `kind: "config"`
  carrying `no_model_help()`: `/models` to list what the endpoint offers,
  `/model <name>` to pick one, `ollama pull <name>` if the list is empty, or
  Fetch Models in the GUI/Web UI. No request is made, so the endpoint never sees
  `model: ""`. The GUI sidebar and Web UI fall back to the first model the
  endpoint last advertised, so what they show is what a send will use.
- **An endpoint that never answers says so usefully.** With a local default, a
  connection failure is the likeliest first-run mistake, and `API error: error
  sending request for url (...)` is not an instruction. Local endpoints now get
  "Nothing answered at <url> — is your local model server running?" plus
  `ollama serve` and `/baseurl`; remote endpoints get "Could not reach <url>".
- `credential_help` now says the default local endpoint needs no key.

- **A failed API call is no longer shown — or stored — as the model's answer.**
  A non-2xx response (a fresh install's `401`, a `500`, a transport failure, an
  unparseable body) used to be delivered as a `FinalResponse` whose `content`
  was the error text. Every frontend treats a final response as the assistant's
  reply, so the CLI drew it inside the assistant's own box, the GUI rendered it
  as a message from the model, and all three **wrote it into the chat file as an
  assistant turn** — where `/show`, `/export` and the other editions' UIs read
  it back later as something the model had said. Failures now travel as a
  dedicated `LlmEvent::Error { kind, message }`, are reported on **stderr**, and
  are persisted as nothing. Interactive mode still keeps running.
- **Missing or rejected credentials explain Pengy's own configuration.** The
  endpoint's message is not actionable for a Pengy user: a fresh install gets
  "You didn't provide an API key. You need to provide your API key in an
  Authorization header using Bearer auth" (and the Python SDK's client-side
  error told users to set `OPENAI_API_KEY`, an environment variable no edition
  of Pengy reads). `401`/`403`, or any credential wording in the body, is now
  translated into instructions naming `pengy-cli /apikey`, `/baseurl`, `/model`,
  `/config`, the shared `settings.json` and the Web UI Settings page, plus an
  explicit note that environment variables are not used. The translation lives
  in `llm_client`, so the CLI, GUI and Web UI all get it. Wording is shared with
  the Python and C++ editions.
- Token usage is no longer reported for a turn that failed. Accumulated usage
  used to ride along on the error's final response; it does not now, which
  matches the Python edition (an error raises there, so no usage is recorded
  either).

Tests: `cargo test --workspace` — 277 passing (5 new in `llm_client`,
`tests/ffi_event_contract.rs` for the GUI's FFI path, and a black-box CLI case
covering a rejected credential), plus the two GUI `ctest` suites.

## v1.8.4

- **Fix: `run_bash` `elevated=true` without a `sudo` invocation no longer runs
  silently unprivileged.** `elevated` was only a guard for a literal `sudo`
  command word; a command with `elevated=true` and no `sudo` fell through and
  ran as the ordinary user — no password prompt, no elevation, no error. It now
  fails loudly with an explicit message, so every elevation stays an explicit,
  auditable `sudo` call. The `run_bash` tool description no longer implies that
  `elevated=true` elevates on its own. Regression tests added.

## v1.8.3

- **Fix: image attachment import on macOS and every other platform.** Durable
  attachment objects use extensionless SHA-256 filenames; derivative generation
  previously reopened those objects with filename-based format detection and
  rejected valid PNGs as an unknown image type. Preprocessing now identifies the
  format from image bytes, and the regression suite covers extensionless objects.
- **More reliable macOS image paste.** The Qt input accepts both `QPixmap` and
  `QImage` clipboard payloads, accommodating the native `NSImage` representation
  commonly supplied by macOS. Image-import errors now include the underlying
  reason instead of only a generic failure dialog.

## v1.8.2

- **Fix: AppImage crashed on startup on Wayland-only compositors (niri/sway/Hyprland).**
  The Linux AppImage shipped with only the `xcb` Qt platform plugin, so on a
  Wayland-only session Qt selected the `wayland` plugin, found it missing, and
  aborted (`qFatal` → SIGABRT) before the window opened. `appimage/build.sh` now
  bundles `libqwayland.so` + `libQt6WaylandClient.so.6` and the wayland
  shell/graphics/decoration plugins, **fails the build** (instead of silently
  warning) if the wayland plugin is unavailable, and verifies it landed in the
  artifact. The release workflow installs `qt6-wayland` on the Linux runner.

## v1.8.1

- **CLI: sanitize ANSI/control chars in tool & error display.** Untrusted
  tool/compiler output was echoed to the terminal verbatim, so ANSI escape
  sequences could move the cursor, clear the screen, or skew the `print_box`
  width math. A new `sanitize_display()` strips CSI/OSC/DCS/single-byte escapes
  and non-`\n`/`\t` C0/DEL control chars from the tool-result, tool-request, and
  error-display paths. Display-only: raw bytes to the model are unchanged, and
  emoji/wide glyphs pass through untouched. Covered by `sanitize_display` unit
  tests in `cli/src/main.rs`.
- **About window & page.** A new `About` tab (via the `pengy_about_json` FFI) and
  an `/about` route — backed by a shared `src/about.rs` — show the edition name +
  version, a short description, the project repo/website/license links, and a
  Catbee attribution, consistent across the CLI, GUI, and web.

## v1.8.0

- **Durable, content-addressed attachment storage** (attachment schema v1):
  chat JSON now stores small `sha256:` references; validated source bytes and
  bounded image derivatives live under `<config>/attachments/objects|derivatives`,
  written atomically and never stored as base64/data URLs.
- **Attachment rendering across the CLI, desktop GUI, and web UI.** CLI shows
  `[image: …]`/`[attachment: …]` labels and a read-only `/attachments` storage
  report; GUI and web render image thumbnails from a new
  `/attachments/<digest>/<derivative>` route, with an "attachment unavailable"
  placeholder for missing or unknown kinds.
- **Provider message handling improvements.** Provider data URLs are derived
  transiently only during request assembly, and only for the most recent
  `attachment_context_keep_turns` user turns (new config option, default 4).
  Legacy `[Image: filename]` strings remain plain text and are never inferred as
  attachment records.
- **Web chat export** now supports self-contained HTML and ZIP bundles
  (`/chat/<id>/export/html`, `/export/zip`) in addition to Markdown; both embed
  attachment images instead of referencing external paths.
- **Expanded attachment tests** (storage layout, missing/unknown kinds, legacy
  placeholders, markdown/html/zip exports).

## v1.7.3

- **Safer sudo handling.** `run_bash` now requires explicit `elevated=true` before invoking sudo, ignores sudo mentions in quotes/comments/data, and scopes cached sudo credentials to each web worker. Rust and C++ editions flush tool output before the hidden-password prompt for reliable terminal ordering.
- **Sudo password no longer sits in the child environment.** The `SUDO_ASKPASS` helper no longer receives the password through the environment; it's written to a private `0600` file that only the `0700` askpass script reads, so grandchildren / `printenv` can't observe it. Single-use and cleaned up on exit.
- **Binary guard for file/URL tool reads.** `read_file`, `read_multiple_files`, and `fetch_url` now reject content that decodes as UTF-8 but is actually binary (e.g. UTF-16 NUL-interleaved text) that would flood context, on top of the v1.7.2 command-output guard.
- **CLI `/download-max` command** added, matching the `download_max_mb` setting.
- **The LLM "retrying" (429/529) backoff event is now surfaced.** The CLI, Qt GUI, and web UI show it instead of hanging silently.
- **Delete-chat hygiene.** Deleting a chat now also trims it out of the legacy `chats.json` seed, so a later legacy re-import can't silently resurrect it.
- Tests added/updated for all of the above (including the resolve-attachments missing-path warning).

## v1.7.2

Ported from the Python edition, keeping the three editions in feature sync.

- **CLI integration tests.** `cli/tests/cli_integration.rs` adds 20 tests
  covering the CLI's own command layer for the first time (previously zero
  coverage for any slash command, not just the new ones). Spawns the real
  `pengy-cli` binary as a subprocess per test with an isolated config dir,
  including one full end-to-end turn against an in-process stub LLM server.
- **Binary guard.** `snip_tool_output()` (the shared choke point for
  `run_bash`, `run_python`, `directory_tree`, `search_content`, and `glob`)
  now runs a `looks_binary()` heuristic first: a NUL byte anywhere in the
  first 4KB, or a non-printable/control-char ratio over ~25%, blocks the
  output outright with a short diagnostic instead of loading it into context.
  `read_and_remove()` (used by `run_bash`/`run_python`) also switched from
  `fs::read_to_string`'s strict decoding — which silently turned any
  invalid-UTF-8 output into an *empty string* via `unwrap_or_default()` — to
  lossy decoding, so that content reaches the guard as text instead of
  vanishing without a trace.
- **Redact last message.** `chat_manager::redact_last_message()` pops exactly
  one raw message off the end of a chat per call — a tool result, an
  assistant `tool_calls` request, or a final response — repeatable all the
  way to an empty chat. A popped tool result strikes its id directly from the
  assistant's `tool_calls` list rather than falling through to
  `clean_dangling_tool_calls()`'s "cancelled" synthesis, which would
  regenerate an identical stub forever and never let redaction advance.
  Wired as `/redact [N]` in the CLI, a redact button in the Web navbar
  (`POST /chat/:id/redact`, refused with 409 while a turn is in flight), and
  a "Redact" button in the GUI input row (`pengy_messages_redact_last` FFI).
- **Tasks in the CLI and Web UI.** Previously GUI-only; `/tasks` and
  `/task <#>` in the CLI, and a Tasks modal (`GET /tasks`, `POST
  /tasks/render`) in the Web UI, both routing the rendered prompt through the
  normal send path.
- **Cumulative token usage.** `chat_manager::add_usage()` accumulates each
  turn's token counts into `chat.usage` (persisted, not session-only state),
  so the running total for a chat survives reloads and tab switches instead
  of only ever showing the last turn's numbers. All three frontends show it
  next to the model/tool-confirmation status.
- **GUI: "New Chat" sidebar performance.** Two stacked costs scaling with
  total chat count made "New Chat" visibly slow with more than a couple dozen
  chats: `pengyIcon()` rebuilt a 15-pixmap `QIcon` from scratch on every call
  even though every sidebar row requests the same `(name, color)` (fixed with
  a cache), and `createNewChat()` called `loadChats()`'s full
  clear-and-rebuild on every click (fixed with `ChatHistoryWidget::addChat()`,
  a single-row insert). Fixing the full rebuild uncovered a real regression:
  `closeTab()`/`loadIntoNewTab()` delete an abandoned empty "New Chat" from
  disk but never removed its sidebar row, previously masked by the full
  rebuild that ran right after — without it, closing an empty chat and
  clicking New Chat again left a permanent ghost row each time. Fixed with
  the matching `ChatHistoryWidget::removeChat()`.
- **GUI: quick-settings whitespace gap.** The "no cached model list" hint
  label was only text-cleared once populated, not hidden — an empty `QLabel`
  still claims a line of layout height, leaving a permanent gap above "Tool
  Confirm:". Now hidden outright when a model list exists.
- **Settings: two more UI scale options.** 110% and 135% added alongside the
  existing 75/100/125/150/175/200% steps.

## v1.7.0

- **Ask the user a question, interactively.** The web UI now surfaces
  `ask_user_question` in an interactive modal showing the model's options and a
  free-text "Other" field, and routes the answers (submit or cancel) back through
  a new `POST /chat/<id>/answer` endpoint. The assistant's preamble narration is
  also streamed live instead of only appearing after a reload.
- **Narration now renders before the tool cards.** The text the model writes
  alongside its tool calls is persisted but was dropped from the live run — and
  the reload path put it *after* the tool cards. CLI, desktop GUI, and web now
  render it live, and the reload path renders it first (shared
  `assistantDisplayMessage` helper).
- **`PENGY_CONFIG_DIR` for built binaries.** Anything driving a built pingy-cli /
  pengy-web binary can now point it at a scratch config instead of silently using
  the real settings (and API key). It sits between the explicit override and the
  default `~/.config/pengy`; a leading `~` is expanded, matching the Python and
  C++ editions. Resolution is factored into a pure `resolve_config_dir` so tests
  pass every input in.
- **Web hardening:** tool cards are de-duplicated on SSE reconnect, and
  attribute content is escaped (`escAttr`) so model-supplied text can't break
  out of `title="…"`.

## v1.6.4

- **Incremental persistence — a turn reaches disk before it finishes.** The CLI
  (`save_progress()`) and web worker (`chat_manager::save_chat_progress`) write
  after every message a run produces (assistant tool calls, tool results,
  question answers, final reply) instead of only when it finishes, and the user
  message is persisted up front. A crash, cancel, or API error mid-tool-loop
  used to silently drop the whole turn's tool calls while the user message
  stayed on disk.
- **Mid-run renames are preserved.** `save_chat_progress` re-reads the on-disk
  title before each write, so a rename landing mid-run is no longer clobbered by
  the worker's stale in-memory snapshot.
- **Dangling tool calls are repaired on any run end.** Every run-ending path
  (final response, error, cancel) runs `clean_dangling_tool_calls` before the
  last save, synthesizing a placeholder tool message for any orphaned assistant
  `tool_calls` so the next request does not go wrong.
- Extended `chat_storage` tests cover `save_chat_progress` keeping out-of-band
  title edits.

## v1.6.3

- **Fix: Stop button left the sidebar status bubble stuck.** Pressing Stop cleared
the tab's thinking/tool-running state but never refreshed the quick-settings
status dot, so the bubble stayed on "Thinking…" (blinking red) or
"Running Tool…" (orange) instead of returning to green "Idle". The Stop handler
now repaints the status bubble, matching the normal completion and error paths.
Fixed in all three editions (Python, C++, Rust).

## v1.6.2

- **Persistent model list and per-tab model selection (desktop GUI):** the sidebar
  "Model:" field is now an editable dropdown, pre-populated from a persistent model
  list cached in `~/.config/pengy/models_cache.json` (shared across the Python, Rust
  and C++ editions). Each chat tab remembers its own model — stored on the chat
  record — overriding the global default, and the dropdown follows the active tab.
  Settings → Fetch refreshes and re-persists the list; a hint appears under the
  dropdown when no cache has been fetched yet.

## v1.6.1

- **Qt local-image rendering fix:** raw HTML `<img>` tags now render canonical
  `file:///…` local URLs correctly in the desktop chat view. The loader also
  accepts absolute local paths emitted by models.

- **Tooling updates:**
  - `download_file` now streams directly to a configurable directory (default
    `~/Downloads`), returns the saved path and byte size, overwrites same-name
    files, supports per-call `max_size_mb` limits (`0` = unlimited), and uses a
    120-second no-data stall timeout so large transfers can finish.
  - `fetch_url` and `read_multiple_files` now follow the configured global tool
    output limit; `fetch_url` also accepts a `max_chars` override.
  - `run_bash` and `run_python` accept an optional `cwd` working directory.
  - `search_content` matches literal text by default; pass `regex=true` for
    regular-expression searches. Tool descriptions now document their limits,
    safety behavior, and argument semantics more precisely.
- **Tool defaults and controls:** tool execution now defaults to 300 seconds
  (matching the documented setting), and the new `download_max_mb` setting
  controls the default download cap (100 MB by default, `0` = unlimited).

## v1.6.0

- **New `read_image` tool** — the agent can inspect local images (screenshots,
  photos, diagrams, charts, rendered plots) and attach them to the conversation
  so vision-capable models can describe what they show.
  - Images decoded, preprocessed (resize/compress to configurable limits), and
    base64-encoded via Rust `image` crate
  - Parked on `ToolContext` (not the tool return value) because the API only
    accepts string content in `role: "tool"` messages
  - Attached as a follow-up user message with `image_url` parts after the tool
    loop completes
  - Added to `is_readonly_tool()` safe-list for auto-approval in "safe" mode
  - Limits backed by `IMAGE_MAX_DIMENSION`, `IMAGE_MAX_MB`, `IMAGE_QUALITY`
    statics, shared across all frontends
  - Tests: image attachment in LLM loop, error handling, chat storage
    round-trips for multipart image content
- **Graceful degradation for text-only models**: if the API returns HTTP 400
  because the model doesn't support vision inputs, the `image_url` parts are
  automatically stripped from all messages, a clarifying note is appended, and
  the conversation retries without the image — instead of emitting a
  `LlmEvent::FinalResponse` with "API error (HTTP 400)" and ending the chat.
  Implemented in all three editions (Python, C++, Rust).
- **Fix: tool output truncation now cuts on line boundaries and separates file
  reads from command output**:
  - `read_file` / `read_multiple_files`: truncate from the head only
    (contiguous, no middle gap) — the head has imports/declarations, the rest
    can be paged via `offset`
  - `run_bash` / `run_python`: remain tail-biased (head + tail, middle snipped)
    — command echo at the start, errors at the end, disposable middle
  - Both seams cut on full line boundaries so the model never sees a broken
    half-line fragment
  - Whole-file reads that fit within the limit stay bare — no `[Lines X-Y]`
    header to parse
  - Truncated file headers show the exact continuation offset for easy paging
  - Giant single-line files fall back to character-boundary cutting
- **Updated README screenshots** — new settings, templates, and main UI images.

## v1.5.9

- Fix web SSE reconnect race: replaced the single-use mpsc receiver with an
  append-only event log + `tokio::sync::watch` channel. SSE events now carry
  monotonic IDs and reconnects resume via `Last-Event-ID`, so a phone sleep /
  tab switch can no longer drop the `final_response` and leave the UI stuck on
  "Thinking…".
- Mobile web layout fixes: remove the double-counted safe-area padding that
  created a gap below the input bar, allow Firefox Android to scroll a focused
  prompt above its software keyboard, and explicitly bring that prompt into
  view on focus.

## v1.5.7

- `run_bash` now authenticates sudo via `SUDO_ASKPASS` instead of piping the password to stdin — fixes sudo in pipelines (`echo x | sudo tee f`), with redirected stdin, after a command that reads stdin, and for the second and later `sudo` in one command
- Fixed `search_content` tool output limits — wasn't respecting the global snip setting
- Added missing `qt6-svg-dev` to CI workflows (Linux build fix)
- `glob` tool now auto-extracts directory prefix from patterns like `~/src/*.rs`
- Added `QuestionState` for `ask_user_question` in the Qt6 GUI

## v1.5.4

- Fixed `todowrite` and `apply_changes` tool schemas so the LLM generates valid calls
- Added schema-content tests to catch this class of bug automatically

## v1.5.3

- Fixed scrollbar jumping in chat view when new content arrived
- Refreshed the UI with consistent icon set
- Harmonized output limits across tools

## v1.5.2

- Added `apply_changes` tool — multi-file transactional edits with dry-run diff preview
- Raised default tool output limit from 50 KB to 250 KB
- Harmonized `directory_tree` and `read_multiple_files` limit handling

## v1.5.1

- Added origin guard for web UI (CSRF/DNS rebinding protection) with `--trusted-host` flag
- Added `ask_user_question` support to the web worker
- Robust CLI argument parsing across all entry points
- Status dot in GUI sidebar shows live connection state

## v1.5.0

- **Three new tools** — `glob`, `todowrite`, `ask_user_question`
- **Tabbed chat** — multiple concurrent sessions, each with its own worker thread
- Fixed threading: `m_cancelled` is now atomic, and `pengy_llm_cancel` actually reaches the running thread
- Per-tab tool context means stopping one tab won't kill another

## v1.4.5

- Context management: tool results snipped (head + tail) when they exceed the configured limit
- CI split into separate Rust test and GUI build stages

## v1.4.4

- Chat history rewritten: per-chat files + index.json for faster loading at scale
- HTML render cache turned O(n²) re-renders into O(n)
- Sidebar performance improvements

## v1.4.3

- UI audit parity with Python edition: confirmation labels, delete confirmations, auto-grow input, CLI tab completion, web sticky scroll, navbar/badge theme prep

## v1.4.2 – v1.4.1

- Performance: faster chat load and render, cleaned up hardcoded paths

## v1.4.0

- Configurable LLM timeout setting
- Mobile-friendly web UI
- Default tool timeout bumped from 60s to 300s

## v1.3.11

- Image preprocessing for LLM vision APIs
- Web UI renders local images via `/files` route with `![alt](url)` markdown support
- Exponential backoff on 429/529 HTTP status from LLM providers

## v1.3.9 – v1.3.7

- Added `--config-dir`, `--version`, `--no-browser` flags to `pengy-web`
- Fixed tool call display, better 500 handling
- Bugfixes and quality-of-life improvements

## v1.3.5 – v1.3.4

- Reasoning traces displayed for models that emit them
- CLI and Web UX/UI improvements
- Added `--model`, `--output`, `--config-dir`, `--system`, `--no-browser` CLI flags

## v1.3.3 – v1.3.1

- Stop button in web UI
- Many GUI fixes (wider dropdowns, shorter task previews, themed dialogs)
- Fixed Qt theme application

## v1.3.0

- **Theme system** — light/dark/system modes with accent colours, font scaling
- **Tasks** — reusable prompt templates with `%placeholder%` tokens
- Font scaling fix — markdown and code fonts now track the configured UI scale

## v1.2.x

- Reasoning effort and reasoning history options for compatible models
- CI/CD fixes for Windows (MSVC compat, Qt version pinning), macOS (Homebrew trust), Linux (thin LTO to prevent OOM)
- Cross-edition documentation and interop testing
