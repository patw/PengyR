mod sigwatch;
mod typing;

use pengy_core::about;
use pengy_core::chat_manager::{self, Chat, ChatMessage};
use pengy_core::chat_search::{self, SearchEvent};
use pengy_core::config::{self, Config};
use pengy_core::llm_client::{self, Confirmation, LlmEvent, ToolConfirmation};
use pengy_core::task_manager;
use pengy_core::tools;

use rustyline::completion::{Completer, Pair};
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{history::FileHistory, Editor};
use rustyline::{
    Cmd, ConditionalEventHandler, Event, EventContext, EventHandler, KeyCode, KeyEvent, Modifiers,
    RepeatCount,
};
use rustyline::{Context, Helper};

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const BLUE: &str = "\x1b[34m";
const MAX_PANEL_WIDTH: usize = 140;
const MIN_PANEL_WIDTH: usize = 60;

// ── Slash command completion ──────────────────────────────────

/// Up/Down on an *empty* line recall a message queued during the turn for editing.
///
/// Returning `None` leaves the key to readline, so history navigation and ordinary
/// cursor movement are untouched -- the recall only wins on an empty line, which is
/// exactly where Up means "give me back what I typed while you were busy".
struct RecallQueuedHandler {
    /// -1 = newest (Up), +1 = oldest (Down).
    direction: i8,
}

impl ConditionalEventHandler for RecallQueuedHandler {
    fn handle(
        &self,
        _evt: &Event,
        _n: RepeatCount,
        _positive: bool,
        ctx: &EventContext,
    ) -> Option<Cmd> {
        if !ctx.line().is_empty() {
            return None;
        }
        let text = if self.direction < 0 {
            typing::take_newest()?
        } else {
            typing::take_oldest()?
        };
        Some(Cmd::Insert(1, text))
    }
}

/// Every slash command the REPL dispatches, for tab completion.
const SLASH_COMMANDS: &[&str] = &[
    "/help",
    "/new",
    "/show",
    "/tail",
    "/rename",
    "/title",
    "/clear",
    "/export",
    "/yolo",
    "/timestamps",
    "/config",
    "/model",
    "/models",
    "/list",
    "/load",
    "/search",
    "/baseurl",
    "/apikey",
    "/llm-timeout",
    "/timeout",
    "/download-max",
    "/agent",
    "/context-keep",
    "/system",
    "/delete",
    "/attach",
    "/attachments",
    "/compact",
    "/auto-compact",
    "/redact",
    "/tasks",
    "/task",
    "/queue",
    "/about",
    "/quit",
    "/exit",
    "/q",
];

/// Sub-arguments worth completing once the command is fully typed.
const SLASH_ARGS: &[(&str, &[&str])] = &[("/yolo", &["all", "safe", "none"]), ("/timestamps", &["off", "tools", "tools+user"]), ("/auto-compact", &["off", "auto", "262144", "1048576"])];

#[derive(Clone)]
struct PengyHelper;

impl Helper for PengyHelper {}

impl Completer for PengyHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let line_up_to_cursor = &line[..pos];
        let stripped = line_up_to_cursor.trim_start();

        // Only engage on lines starting with "/"
        if !stripped.starts_with('/') {
            return Ok((0, vec![]));
        }

        let parts: Vec<&str> = stripped.split_whitespace().collect();
        let completing_arg = parts.len() > 1
            || (parts.len() == 1 && line_up_to_cursor.ends_with(' ') && !stripped.ends_with(' '));

        let cursor_word = if line_up_to_cursor.ends_with(' ') {
            ""
        } else {
            parts.last().copied().unwrap_or("")
        };

        if completing_arg {
            // Complete arguments for known commands
            for (cmd, args) in SLASH_ARGS {
                if parts[0].eq_ignore_ascii_case(cmd) {
                    let matches: Vec<Pair> = args
                        .iter()
                        .filter(|a| a.starts_with(cursor_word))
                        .map(|a| Pair {
                            display: a.to_string(),
                            replacement: a.to_string(),
                        })
                        .collect();
                    let start = pos.saturating_sub(cursor_word.len());
                    return Ok((start, matches));
                }
            }
            return Ok((0, vec![]));
        }

        // Complete command names
        let matches: Vec<Pair> = SLASH_COMMANDS
            .iter()
            .filter(|c| c.starts_with(cursor_word))
            .map(|c| Pair {
                display: c.to_string(),
                replacement: c.to_string(),
            })
            .collect();
        let start = pos.saturating_sub(cursor_word.len());
        Ok((start, matches))
    }
}

impl Hinter for PengyHelper {
    type Hint = String;
    fn hint(&self, _line: &str, _pos: usize, _ctx: &Context<'_>) -> Option<String> {
        None
    }
}

impl Highlighter for PengyHelper {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        _default: bool,
    ) -> std::borrow::Cow<'b, str> {
        std::borrow::Cow::Borrowed(prompt)
    }
}

impl Validator for PengyHelper {
    fn validate(
        &self,
        _ctx: &mut rustyline::validate::ValidationContext,
    ) -> rustyline::Result<rustyline::validate::ValidationResult> {
        Ok(rustyline::validate::ValidationResult::Valid(None))
    }
}

const OUTPUT_MODES: [&str; 4] = ["pretty", "raw", "json", "silent"];

/// Report a command-line usage error and exit 2, matching the other frontends.
fn arg_error(msg: &str) -> ! {
    eprintln!("error: {}", msg);
    eprintln!("Try 'pengy-cli --help' for more information.");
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

// ── Invocation: where the prompt comes from, and which chat it may touch ──
//
// spec.md owns the table; this is its implementation, kept pure so the whole
// contract is unit-testable without a terminal, a pipe or a model.

/// What stdin is on this run.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum StdinKind {
    /// A terminal: no prompt on stdin, and reading it would block.
    Terminal,
    /// A pipe or a redirected file: it carries the prompt.
    Prompt,
    /// /dev/null, a closed descriptor, or a service manager handing over
    /// nothing. Never a prompt, never a REPL -- the cron and systemd case.
    Nothing,
}

/// Which entry point the run takes.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Mode {
    Repl,
    SingleShot,
}

/// The decision itself: mode, prompt text, and which conversation the run may
/// load and save.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    mode: Mode,
    prompt: Option<String>,
    /// The prompt arrived on stdin, which is what makes a run ephemeral.
    piped: bool,
    fresh: bool,
    resume: bool,
    no_save: bool,
}

/// Decide the run from the flags and what stdin is. Pure: the caller classifies
/// stdin and reads the piped prompt, so every row of spec.md's table is a test.
fn plan_invocation(
    prompt_args: &[&str],
    new: bool,
    cont: bool,
    interactive: bool,
    no_save: bool,
    stdin_kind: StdinKind,
    piped_prompt: Option<String>,
) -> Result<Plan, String> {
    if new && cont {
        return Err("--new and --continue cannot be combined".to_string());
    }
    let mut prompt = if prompt_args.is_empty() {
        None
    } else {
        Some(prompt_args.join(" "))
    };
    let mut piped = false;
    if prompt.is_none() && !interactive {
        if stdin_kind == StdinKind::Prompt {
            piped = true;
            prompt = piped_prompt.filter(|s| !s.is_empty());
        }
        if prompt.is_none() && stdin_kind != StdinKind::Terminal {
            return Err("no prompt given on argv or stdin".to_string());
        }
    }
    // A piped prompt is a harmless one-shot: ephemeral unless the caller named a
    // state explicitly, because an explicit flag is an instruction and the piped
    // default is only a default.
    let no_save = no_save || (piped && !(cont || new));
    let mode = if interactive || prompt.is_none() {
        Mode::Repl
    } else {
        Mode::SingleShot
    };
    Ok(Plan { mode, prompt, piped, fresh: new, resume: cont, no_save })
}

/// Classify this process's stdin without reading it.
#[cfg(unix)]
fn stdin_kind() -> StdinKind {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() {
        return StdinKind::Terminal;
    }
    // A character device never carries a prompt: /dev/null and a closed
    // descriptor both show up here, and reading them returns nothing useful.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(libc::STDIN_FILENO, &mut st) } != 0 {
        return StdinKind::Nothing;
    }
    if st.st_mode & libc::S_IFMT == libc::S_IFCHR {
        StdinKind::Nothing
    } else {
        StdinKind::Prompt
    }
}

#[cfg(not(unix))]
fn stdin_kind() -> StdinKind {
    use std::io::IsTerminal;
    // Windows has no /dev/null to stat; NUL reads as an empty pipe, which the
    // empty-prompt check below turns into the same exit 2.
    if std::io::stdin().is_terminal() {
        StdinKind::Terminal
    } else {
        StdinKind::Prompt
    }
}

/// All of stdin as one single-shot prompt.
///
/// One turn for the whole pipe: the REPL reads a line at a time, so a three-line
/// prompt used to become three API calls, each re-sending everything before it.
fn read_piped_prompt() -> Result<String, String> {
    use std::io::Read;
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| format!("could not read the prompt from stdin: {e}"))?;
    Ok(text.trim_end_matches('\n').to_string())
}

/// A chat that lives only in memory: `--no-save`, or a piped prompt.
fn ephemeral_chat(title: &str) -> Chat {
    Chat {
        id: uuid_v4(),
        title: title.to_string(),
        messages: vec![],
        created_at: chrono_now(),
        model: None,
        reasoning_effort: None,
        last_response_tokens_per_second: None,
        usage: None,
        title_source: None,
    }
}

/// Save *chat* unless this run is ephemeral.
fn persist_chat(no_save: bool, chat: &Chat) {
    if no_save {
        return;
    }
    chat_manager::save_chat(chat).ok();
}

fn main() {    // Durable attachment maintenance is exposed as a read-only report via /attachments.

    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--version" || a == "-v") {
        println!("Pengy v{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("Pengy CLI — chat with LLMs from the command line");
        println!();
        println!("Usage: pengy-cli [PROMPT...] [OPTIONS]");
        println!();
        println!("Arguments:");
        println!("  PROMPT...  Optional prompt for single-shot mode.");
        println!("             If omitted, a prompt is read from stdin when stdin is not a");
        println!("             terminal; otherwise the interactive REPL starts.");
        println!();
        println!("Options:");
        println!("  --no-save       Load nothing and save nothing: an empty, ephemeral chat.");
        println!("  -n, --new       Start an empty chat and persist it normally.");
        println!("  -c, --continue  Continue the most recent chat. The only way a");
        println!("                  non-interactive run resumes one.");
        println!("  -i, --interactive  Force the REPL even when stdin is not a terminal;");
        println!("                  a prompt on argv runs as the session's first line.");
        println!("  --model NAME    Set the model to use (overrides config).");
        println!("  --system MSG    Set the system message (overrides config).");
        println!("  --output FORMAT Output format: pretty, raw, json, silent (default: pretty).");
        println!("  --config-dir PATH  Use a custom config directory.");
        println!("  --              Treat all remaining arguments as prompt text.");
        println!("  -v, --version   Show version information and exit.");
        println!("  -h, --help      Show this help message and exit.");
        return;
    }

    let mut no_save = false;
    let mut new_flag = false;
    let mut continue_flag = false;
    let mut interactive_flag = false;
    let mut model_override: Option<String> = None;
    let mut system_override: Option<String> = None;
    let mut output_mode: String = "pretty".to_string();
    let mut config_dir: Option<String> = None;
    let mut prompt_args: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--no-save" => no_save = true,
            "-n" | "--new" => new_flag = true,
            "-c" | "--continue" => continue_flag = true,
            "-i" | "--interactive" => interactive_flag = true,
            "--model" => model_override = Some(require_value(&args, &mut i, "--model")),
            "--system" => system_override = Some(require_value(&args, &mut i, "--system")),
            "--output" => {
                output_mode = require_value(&args, &mut i, "--output");
                if !OUTPUT_MODES.contains(&output_mode.as_str()) {
                    arg_error(&format!(
                        "invalid --output value '{}' (expected: {})",
                        output_mode,
                        OUTPUT_MODES.join(", ")
                    ));
                }
            }
            "--config-dir" => config_dir = Some(require_value(&args, &mut i, "--config-dir")),
            "--" => {
                // Everything after -- is prompt text, even if it looks like a flag.
                prompt_args.extend(args[i + 1..].iter().cloned());
                break;
            }
            other => {
                // Unrecognised flags used to be appended to the prompt, so a
                // typo was silently sent to the model as part of the question.
                if other.starts_with('-') {
                    arg_error(&format!("unknown option '{}'", other));
                }
                prompt_args.push(other.to_string());
            }
        }
        i += 1;
    }
    let prompt_args: Vec<&str> = prompt_args.iter().map(|s| s.as_str()).collect();

    // ── Which mode, and which conversation ─────────────────────────────
    // Three inputs decide this and none of them used to be announced: argv, the
    // pipe, and the state flags.  A prompt on stdin makes the run a filter --
    // one single-shot turn that owns no history -- and a non-terminal stdin with
    // nothing on it is an error the caller sees, never a REPL nobody can answer.
    let stdin = stdin_kind();
    let piped_prompt = if prompt_args.is_empty() && !interactive_flag && stdin == StdinKind::Prompt {
        match read_piped_prompt() {
            Ok(text) => Some(text),
            Err(e) => arg_error(&e),
        }
    } else {
        None
    };
    let plan = match plan_invocation(
        &prompt_args,
        new_flag,
        continue_flag,
        interactive_flag,
        no_save,
        stdin,
        piped_prompt,
    ) {
        Ok(p) => p,
        Err(e) => arg_error(&e),
    };

    if let Some(ref dir) = config_dir {
        pengy_core::config::set_config_dir(dir);
    }

    let mut cli = PengyCli::new(plan.no_save, plan.fresh, plan.resume);

    if let Some(ref model) = model_override {
        cli.config.model = model.clone();
    }
    if let Some(ref sys) = system_override {
        cli.config.system_message = sys.clone();
    }
    cli.output_mode = output_mode;

    match plan.mode {
        // A prompt alongside --interactive runs as the session's first line.
        Mode::Repl => cli.run_interactive(plan.prompt.as_deref()),
        Mode::SingleShot => {
            cli.run_single_shot(plan.prompt.as_deref().unwrap_or(""));
            if cli.truncation_failed {
                std::process::exit(1);
            }
        }
    }
}

/// One line typed at an `ask_user_question` prompt.
#[derive(Debug, PartialEq)]
enum QuestionInput {
    Choice(usize),
    FreeText(String),
    Cancel,
    Blank,
    OutOfRange,
}

fn parse_question_input(line: &str, option_count: usize) -> QuestionInput {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return QuestionInput::Blank;
    }
    if trimmed.eq_ignore_ascii_case("c") {
        return QuestionInput::Cancel;
    }
    if let Ok(n) = trimmed.parse::<usize>() {
        if n >= 1 && n <= option_count {
            return QuestionInput::Choice(n);
        }
        return QuestionInput::OutOfRange;
    }
    // Anything else is a free-text answer, like the web/GUI "Other".
    QuestionInput::FreeText(trimmed.to_string())
}

struct PengyCli {
    config: Config,
    current_chat: Option<Chat>,
    no_save: bool,
    /// This run may not inherit a conversation: `--new`, or `--no-save` without
    /// an explicit `--continue` (which is what `-c --no-save` is for).
    fresh: bool,
    /// `--continue`: resume the newest chat.  The only way a non-interactive run
    /// inherits one.
    resume: bool,
    /// Report a failed mid-turn save once, not per write.
    save_warned: std::cell::Cell<bool>,
    /// Report the headless-confirmation notice once, not per tool call.
    no_user_notice: std::cell::Cell<bool>,
    yolo_this_turn: bool,
    output_mode: String,
    truncation_failed: bool,
    /// One-shot run: any SIGINT/SIGTERM/SIGHUP ends the process, never just the turn.
    single_shot: bool,
    rt: tokio::runtime::Runtime,
    rl: Editor<PengyHelper, FileHistory>,
    hist_path: std::path::PathBuf,
    tool_ctx: Arc<tools::ToolContext>,
    /// The last /search's words, marked by `/load <#> <msg#>`.
    search_terms: Vec<String>,
}

impl PengyCli {
    fn new(no_save: bool, fresh: bool, resume: bool) -> Self {
        let config = config::load_config();
        *tools::USER_AGENT.lock().unwrap() = config.user_agent.clone();
        *tools::TOOL_TIMEOUT.lock().unwrap() = config.tool_timeout;
        *tools::TOOL_OUTPUT_MAX_CHARS.lock().unwrap() = config.tool_output_max_chars;
        *tools::DOWNLOAD_MAX_MB.lock().unwrap() = config.download_max_mb;
        *tools::IMAGE_MAX_DIMENSION.lock().unwrap() = config.image_max_dimension;
        *tools::IMAGE_MAX_MB.lock().unwrap() = config.image_max_mb;
        *tools::IMAGE_QUALITY.lock().unwrap() = config.image_quality;

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

        // ── readline history ────────────────────────────────
        let hist_path = dirs_next()
            .unwrap_or_else(|| Path::new(".").to_path_buf())
            .join(".local")
            .join("state")
            .join("pengy")
            .join("cli_history");
        let hist_dir = hist_path.parent().map(|p| p.to_path_buf());
        if let Some(dir) = &hist_dir {
            let _ = std::fs::create_dir_all(dir);
        }

        let mut rl: Editor<PengyHelper, FileHistory> = Editor::new().expect("rustyline editor");
        rl.set_helper(Some(PengyHelper));
        // A message typed while a turn ran can be pulled back for editing instead of
        // being sent verbatim: Up on an empty line takes the newest, Down the oldest.
        // Both fall through to readline on a non-empty line, so cursor keys and
        // history behave exactly as before.
        rl.bind_sequence(
            KeyEvent(KeyCode::Up, Modifiers::NONE),
            EventHandler::Conditional(Box::new(RecallQueuedHandler { direction: -1 })),
        );
        rl.bind_sequence(
            KeyEvent(KeyCode::Down, Modifiers::NONE),
            EventHandler::Conditional(Box::new(RecallQueuedHandler { direction: 1 })),
        );
        let _ = rl.load_history(&hist_path);

        Self {
            config,
            current_chat: None,
            no_save,
            // --no-save governs the load side as well as the write side now, so
            // it starts from nothing; an explicit --continue wins over that
            // implied default.
            fresh: fresh || (no_save && !resume),
            resume,
            save_warned: std::cell::Cell::new(false),
            no_user_notice: std::cell::Cell::new(false),
            yolo_this_turn: false,
            output_mode: "pretty".to_string(),
            truncation_failed: false,
            single_shot: false,
            rt,
            rl,
            hist_path,
            tool_ctx: Arc::new(tools::ToolContext::new()),
            search_terms: Vec::new(),
        }
    }

    /// A chat to work in: on disk normally, in memory when ephemeral.
    ///
    /// `--no-save` must leave the store untouched -- including the empty
    /// "New Chat" record `create_chat` writes on the way in, which used to
    /// survive a no-save run and be resumed by the next one.
    fn new_chat_record(&self, title: &str) -> Chat {
        if self.no_save {
            ephemeral_chat(title)
        } else {
            chat_manager::create_chat(title).unwrap()
        }
    }

    /// The most recent saved chat, or None (the index can outlive its file).
    fn newest_chat(&self) -> Option<Chat> {
        chat_manager::load_index()
            .first()
            .and_then(|e| chat_manager::get_chat(&e.id))
    }

    fn run_interactive(&mut self, first_line: Option<&str>) {
        println!();
        print_box(
            "",
            &[
                "🐧 Pengy CLI".to_string(),
                "Type your message and press Enter.  Try /help for available commands.".to_string(),
            ],
            Some(71),
        );

        // Which conversation to open: the newest, unless --new / --no-save asked
        // for a fresh one.  An ephemeral run must not even write the empty
        // record, or there would be something for the next run to resume.
        self.current_chat = if self.fresh { None } else { self.newest_chat() };
        if self.current_chat.is_some() {
            let chat = self.current_chat.as_ref().unwrap();
            let msg_count = chat.messages.len();
            let last_user = chat
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .and_then(|m| m.content.as_ref())
                .and_then(|v| v.as_str())
                .map(|s| last_message_lines(s))
                .unwrap_or_default();

            println!(
                "{}Resumed:{} {}{}{} {}({} messages){}",
                DIM, RESET, BOLD, chat.title, RESET, DIM, msg_count, RESET
            );
            if !last_user.is_empty() {
                println!("{}Last:{}", DIM, RESET);
                for line in last_user {
                    println!("  {}", line);
                }
            }
        } else {
            self.current_chat = Some(self.new_chat_record("New Chat"));
            if self.no_save {
                println!("{}New chat (not saved).{}", DIM, RESET);
            } else {
                println!("{}New chat created.{}", DIM, RESET);
            }
        }

        println!(
            "{}Model: {}  Tool Confirm: {}{}",
            DIM,
            self.config.model,
            self.confirm_display(),
            RESET
        );

        self.set_sudo_provider();

        if let Some(line) = first_line {
            self.dispatch_text(line);
        }

        loop {
            // A message typed while the last turn ran goes out before we ask for
            // anything: that is the whole point of queueing it.
            if !typing::is_empty() && !typing::is_held() {
                if let Some(queued) = typing::take_oldest() {
                    eprintln!(
                        "{}→ sending queued message: {}{}",
                        DIM,
                        truncate(&queued.replace('\n', " "), 60),
                        RESET
                    );
                    if !self.dispatch_text(&queued) {
                        break;
                    }
                    continue;
                }
            }

            let title = self
                .current_chat
                .as_ref()
                .map(|c| truncate(&c.title, 30))
                .unwrap_or_else(|| "?".to_string());
            let queue_note = if typing::is_empty() {
                String::new()
            } else if typing::is_held() {
                format!(" ({} queued, held)", typing::len())
            } else {
                format!(" ({} queued)", typing::len())
            };
            let prompt_label = format!("\n{} › You{}: ", title, queue_note);
            let line = match self.prompt(&prompt_label) {
                Some(l) => l,
                None => break,
            };

            let text = line.trim();
            if text.is_empty() {
                // Enter on an empty line releases the oldest queued message instead
                // of doing nothing -- how a queue parked by Ctrl-C gets going again.
                if let Some(queued) = typing::take_oldest() {
                    typing::set_held(false);
                    if !self.dispatch_text(&queued) {
                        break;
                    }
                }
                continue;
            }

            if !self.dispatch_text(text) {
                break;
            }
        }

        self.clear_sudo_provider();
        let _ = self.rl.save_history(&self.hist_path);
        println!("\nGoodbye!");
    }

    /// Everything the REPL can do with one line: a slash command or a message.
    /// Returns false when the user asked to quit.
    ///
    /// Capturing runs for the duration: what the user types while the turn is in
    /// flight is queued, not dropped, and never lands in a prompt (each prompt
    /// suspends the capture itself).
    fn dispatch_text(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return true;
        }
        typing::start();
        let mut quit = false;
        if text.starts_with('/') {
            quit = !self.handle_slash(text);
        } else {
            let (resolved_text, file_content, images) = resolve_attachments(text);
            let final_text = if file_content.is_empty() {
                resolved_text
            } else {
                format!("{}\n{}", file_content, resolved_text)
            };
            self.send_text_with_attachments(&final_text, images);
        }
        // Announce anything captured but not yet shown, then hand the terminal back.
        self.announce_queued(typing::stop());
        // Callers read "false" as "the user asked to quit", so invert the local.
        !quit
    }

    /// Add captured lines to the queue and say so. Called from the turn loop as
    /// lines arrive, and once more when the turn ends.
    fn announce_queued(&self, lines: Vec<String>) {
        for line in lines {
            typing::enqueue(&line);
            eprintln!(
                "{}  \u{21e2} queued {}: {}{}",
                DIM,
                typing::len(),
                truncate(&line.replace('\n', " "), 60),
                RESET
            );
        }
    }

    fn run_single_shot(&mut self, prompt_text: &str) {
        self.single_shot = true;
        self.set_sudo_provider();

        // Which conversation this turn belongs to.  A single-shot run starts a
        // new chat -- it must never inherit one just because a session happens
        // to exist -- so the only way in is an explicit --continue.
        let mut chat = if self.resume { self.newest_chat() } else { None };
        if chat.is_none() {
            if self.resume {
                eprintln!("Nothing to continue; starting a new chat.");
            }
            chat = Some(self.new_chat_record("New Chat"));
        }
        let mut chat = chat.unwrap();
        if chat.title == "New Chat" {
            chat.title = truncate(prompt_text, 50);
        }
        chat.messages.push(ChatMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String(prompt_text.to_string())),
            attachments: vec![],
            tool_calls: vec![],
            tool_call_id: None,
            reasoning_content: None,
            reasoning: None,
            reasoning_details: None,
            ts: Some(chat_manager::now_ts()),
        });
        persist_chat(self.no_save, &chat);
        self.current_chat = Some(chat);

        self.drive_chat();
        self.clear_sudo_provider();
    }

    /// Append a user message to the active chat and drive the turn.
    ///
    /// The REPL's normal send path, factored out so `/task` can feed a
    /// rendered template through the exact same flow instead of duplicating
    /// it (mirrors Python's `PengyCLI._send_text`).
    fn send_text_with_attachments(&mut self, text: &str, attachments: Vec<pengy_core::attachments::AttachmentRef>) {

        if text.is_empty() || self.current_chat.is_none() { return; }
        let chat = self.current_chat.as_mut().unwrap();
        chat.messages.push(ChatMessage { role: "user".into(), content: Some(serde_json::Value::String(text.to_string())), attachments, tool_calls: vec![], tool_call_id: None, reasoning_content: None, reasoning: None, reasoning_details: None, ts: Some(chat_manager::now_ts()) });
        if chat.title == "New Chat" { chat.title = truncate(text, 50); }
        self.drive_chat();
    }


    fn send_text(&mut self, text: &str) {
        self.send_text_with_attachments(text, Vec::new());
    }

    // ── Chat driver ──────────────────────────────────────────────

    fn drive_chat(&mut self) {
        self.truncation_failed = false;
        let chat = self.current_chat.as_ref().unwrap();
        let messages = build_messages(chat, &self.config);
        let tc_mode = ToolConfirmation::from_str(&self.config.tool_confirmation);

        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
        let (confirm_tx, confirm_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::new(AtomicBool::new(false));

        let bu = self.config.base_url.clone();
        let ak = self.config.api_key.clone();
        let md = self.config.model.clone();
        let re = self.config.reasoning_effort.clone();
        let pr = self.config.preserve_reasoning;
        let lt = self.config.llm_timeout;
        let ts_mode = self.config.timestamps_in_provider_view.clone();
        // Streaming is a pretty-terminal feature; machine-readable modes and
        // piped runs stay batched.
        let stream = self.config.stream
            && self.output_mode == "pretty"
            && std::io::stdout().is_terminal();
        let cancel2 = cancel.clone();
        let ctx_for_task = self.tool_ctx.clone();
        *ctx_for_task.recovery.lock().unwrap() = pengy_core::context_recovery::Options::configured(&self.config, if self.no_save { "" } else { &chat.id });

        // Before the task starts: a signal from here on is this turn's.
        let _signals = sigwatch::TurnGuard::install(self.tool_ctx.clone(), self.single_shot);
        let task = self.rt.spawn(async move {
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
                stream,
                event_tx,
                confirm_rx,
                cancel2,
                ctx_for_task,
            )
            .await;
        });

        self.yolo_this_turn = false;
        eprint!("{}Thinking...{}", DIM, RESET);

        let mut expecting_api = true;
        let aborted = false;
        let mut interrupted = 0;
        // Live streaming region state (pretty TTY only).
        let mut stream_text = String::new();
        let mut stream_reasoning = String::new();
        let mut stream_live = false;

        loop {
            let Some(next) = self.next_event(&mut event_rx) else {
                interrupted = sigwatch::pending();
                break;
            };
            match next {
                Some(LlmEvent::ReasoningDelta { text }) => {
                    if stream {
                        if expecting_api {
                            eprint!("\r{}\r", " ".repeat(40));
                            expecting_api = false;
                        }
                        stream_reasoning.push_str(&text);
                        paint_live_stream(&stream_reasoning, &stream_text, &mut stream_live);
                    }
                }
                Some(LlmEvent::Delta { text }) => {
                    if stream {
                        if expecting_api {
                            eprint!("\r{}\r", " ".repeat(40));
                            expecting_api = false;
                        }
                        stream_text.push_str(&text);
                        paint_live_stream(&stream_reasoning, &stream_text, &mut stream_live);
                    }
                }
                Some(LlmEvent::StreamReset { message }) => {
                    if stream {
                        finish_live_stream(&mut stream_live, &mut stream_text, &mut stream_reasoning);
                        eprintln!("{}{}{}", YELLOW, message, RESET);
                    }
                }
                Some(LlmEvent::AssistantToolCalls { message }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    finish_live_stream(&mut stream_live, &mut stream_text, &mut stream_reasoning);
                    expecting_api = false;
                    self.yolo_this_turn = false;
                    if let Some(text) = message.content.as_ref().and_then(|c| c.as_str()) {
                        self.render_assistant_preamble(text);
                    }
                    self.current_chat.as_mut().unwrap().messages.push(message);
                    self.save_progress();
                }
                Some(LlmEvent::ContextCompacted { attempt, max_attempts, chars_removed, message, .. }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    expecting_api = true;
                    eprintln!("{}", message.unwrap_or_else(|| format!("Context limit — retrying with {chars_removed} fewer characters ({attempt}/{max_attempts})")));
                }
                Some(LlmEvent::Retrying {
                    attempt,
                    max_attempts,
                    delay_secs,
                    status_code,
                    message,
                    reason,
                }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    expecting_api = true; // RequestStarted restores the in-flight status after sleep
                    // A timeout carries no HTTP status when it is our own
                    // deadline, so the label stands alone there.
                    // A client-side timeout and a dropped route carry no HTTP
                    // status, so their labels stand alone.
                    let label = match reason.as_deref() {
                        Some("timeout") => "Timeout".to_string(),
                        Some("server") => format!("Server error (HTTP {status_code})"),
                        Some("unreachable") => "Unreachable".to_string(),
                        Some("empty") => "Empty response".to_string(),
                        _ => format!("Overloaded (HTTP {status_code})"),
                    };
                    eprintln!(
                        "{}{} — retrying in {:.1}s ({}/{}){}  {}",
                        YELLOW, label, delay_secs, attempt, max_attempts, RESET, message
                    );
                }
                Some(LlmEvent::RequestStarted { stage, .. }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    expecting_api = true;
                    eprint!("{}{}{}", DIM,
                        if stage == "summary" { "Summarizing context..." } else { "Thinking..." }, RESET);
                }
                Some(LlmEvent::ToolRequest {
                    name,
                    args,
                    tool_call_id,
                    ..
                }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    expecting_api = false;

                    let needs_confirm = tc_mode != ToolConfirmation::All
                        && !(tc_mode == ToolConfirmation::Safe && tools::is_readonly_tool(&name))
                        && !self.yolo_this_turn;

                    self.render_tool_request(&name, &args);

                    if needs_confirm {
                        let choice = self.prompt_tool_confirmation();
                        match choice {
                            1 => {
                                let _ = confirm_tx.send(Confirmation {
                                    tool_call_id,
                                    confirmed: true,
                                    yolo_turn: false,
                                    answers: None,
                                    unavailable: false,
                                });
                            }
                            2 => {
                                self.yolo_this_turn = true;
                                let _ = confirm_tx.send(Confirmation {
                                    tool_call_id,
                                    confirmed: true,
                                    yolo_turn: true,
                                    answers: None,
                                    unavailable: false,
                                });
                            }
                            3 => {
                                let _ = confirm_tx.send(Confirmation {
                                    tool_call_id,
                                    confirmed: false,
                                    yolo_turn: false,
                                    answers: None,
                                    unavailable: false,
                                });
                            }
                            5 => {
                                // No user available: decline, and say why to the
                                // model.  Not an abort -- the run carries on.
                                let _ = confirm_tx.send(Confirmation {
                                    tool_call_id,
                                    confirmed: false,
                                    yolo_turn: false,
                                    answers: None,
                                    unavailable: true,
                                });
                            }
                            _ => {
                                // Abort
                                println!("{}Run aborted by user.{}", RED, RESET);
                                let _ = confirm_tx.send(Confirmation {
                                    tool_call_id,
                                    confirmed: false,
                                    yolo_turn: false,
                                    answers: None,
                                    unavailable: false,
                                });
                                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                }
                Some(LlmEvent::QuestionRequest {
                    name: _,
                    args: _,
                    tool_call_id,
                    questions,
                    ..
                }) => {
                    // Headless (piped/scripted) run: nobody can answer, so the
                    // model is told to decide instead of a guessed option 1.
                    use std::io::IsTerminal;
                    if !std::io::stdin().is_terminal() {
                        let _ = confirm_tx.send(Confirmation {
                            tool_call_id: tool_call_id.clone(),
                            confirmed: false,
                            yolo_turn: false,
                            answers: None,
                            unavailable: true,
                        });
                        continue;
                    }
                    // Present questions to user and collect answers.  Exactly one
                    // Confirmation goes back for the whole form: the loop reads one,
                    // and any extra would be taken as approval of a later tool call.
                    eprintln!();
                    let mut answers = Vec::new();
                    let mut cancelled = false;
                    for q in questions.as_array().iter().flat_map(|a| a.iter()) {
                        let header = q
                            .get("header")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Question");
                        let question = q.get("question").and_then(|v| v.as_str()).unwrap_or("");
                        eprintln!("\x1b[1;36m{header}\x1b[0m");
                        eprintln!("\x1b[2m{question}\x1b[0m");
                        let opts = q.get("options").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        for (oi, opt) in opts.iter().enumerate() {
                            let label = opt.get("label").and_then(|v| v.as_str()).unwrap_or("?");
                            let desc = opt.get("description").and_then(|v| v.as_str()).unwrap_or("");
                            eprintln!("  [{}] {label}  \x1b[2m— {desc}\x1b[0m", oi + 1);
                        }
                        eprintln!();
                        if opts.is_empty() {
                            eprintln!("\x1b[2m  Type your own answer, or 'c' to cancel.\x1b[0m");
                        } else {
                            eprintln!("\x1b[2m  Choose 1-{}, 'c' = cancel, or type your own answer.\x1b[0m", opts.len());
                        }
                        // A prompt never consumes type-ahead: stop capturing (and drop
                        // a half-typed line) for as long as this form is being answered.
                        let was_capturing = typing::suspend();
                        let answer = loop {
                            let mut input = String::new();
                            if std::io::stdin().read_line(&mut input).unwrap_or(0) == 0 {
                                cancelled = true;
                                break None;
                            }
                            match parse_question_input(&input, opts.len()) {
                                QuestionInput::Choice(n) => {
                                    let label = opts
                                        .get(n - 1)
                                        .and_then(|opt| opt.get("label"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    break Some(label);
                                }
                                QuestionInput::FreeText(text) => break Some(text),
                                QuestionInput::Cancel => {
                                    eprintln!("\x1b[2m  Question cancelled.\x1b[0m");
                                    cancelled = true;
                                    break None;
                                }
                                QuestionInput::Blank => {
                                    if opts.is_empty() {
                                        eprintln!("\x1b[2m  Type your own answer, or 'c' to cancel.\x1b[0m");
                                    } else {
                                        eprintln!("\x1b[2m  Choose 1-{}, 'c' = cancel, or type your own answer.\x1b[0m", opts.len());
                                    }
                                }
                                QuestionInput::OutOfRange => {
                                    if opts.is_empty() {
                                        eprintln!("\x1b[2m  Type your own answer, or 'c' to cancel.\x1b[0m");
                                    } else {
                                        eprintln!("\x1b[2m  Please enter a number between 1 and {}. Type your own answer, or 'c' to cancel.\x1b[0m", opts.len());
                                    }
                                }
                            }
                        };
                        typing::resume(was_capturing);
                        if cancelled {
                            break;
                        }
                        if let Some(answer) = answer {
                            answers.push(answer);
                        }
                    }
                    let _ = confirm_tx.send(Confirmation {
                        tool_call_id: tool_call_id.clone(),
                        confirmed: !cancelled,
                        yolo_turn: false,
                        answers: if cancelled { None } else { Some(answers) },
                        unavailable: false,
                    });
                }
                Some(LlmEvent::QuestionResult {
                    tool_call_id,
                    content,
                    ts,
                    ..
                }) => {
                    // The LLM loop already has this on its own message list;
                    // persist it too, or the assistant tool_calls message
                    // above is left dangling in chat history. The event carries
                    // the creation-time ts; copy it so the persisted stamp is
                    // the one the provider view renders (one clock read).
                    self.current_chat
                        .as_mut()
                        .unwrap()
                        .messages
                        .push(ChatMessage {
                            role: "tool".into(),
                            content: Some(serde_json::Value::String(content)),
                            attachments: vec![],
                            tool_calls: vec![],
                            tool_call_id: Some(tool_call_id),
                            reasoning_content: None,
                            reasoning: None,
                            reasoning_details: None,
                            ts: if ts.is_empty() { None } else { Some(ts) },
                        });
                    self.save_progress();
                }
                Some(LlmEvent::ToolResult {
                    tool_call_id,
                    content,
                    declined,
                    ts,
                    ..
                }) => {
                    expecting_api = true;
                    self.render_tool_result(&content, declined);
                    self.current_chat
                        .as_mut()
                        .unwrap()
                        .messages
                        .push(ChatMessage {
                            role: "tool".into(),
                            content: Some(serde_json::Value::String(content)),
                            attachments: vec![],
                            tool_calls: vec![],
                            tool_call_id: Some(tool_call_id),
                            reasoning_content: None,
                            reasoning: None,
                            reasoning_details: None,
                            ts: if ts.is_empty() { None } else { Some(ts) },
                        });
                    self.save_progress();
                    eprint!("{}Thinking...{}", DIM, RESET);
                }
                Some(LlmEvent::FinalResponse {
                    content,
                    message,
                    usage,
                    ..
                }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    finish_live_stream(&mut stream_live, &mut stream_text, &mut stream_reasoning);
                    let totals =
                        chat_manager::add_usage(self.current_chat.as_mut().unwrap(), &usage);
                    self.render_final(&content, &usage, &totals);
                    self.current_chat
                        .as_mut()
                        .unwrap()
                        .messages
                        .push(message.unwrap_or(ChatMessage {
                            role: "assistant".into(),
                            content: Some(serde_json::Value::String(content)),
                            attachments: vec![],
                            tool_calls: vec![],
                            tool_call_id: None,
                            reasoning_content: None,
                            reasoning: None,
                            reasoning_details: None,
                            ts: None,
                        }));
                    break;
                }
                Some(LlmEvent::Error { kind, message }) => {
                    if expecting_api {
                        eprint!("\r{}\r", " ".repeat(40));
                    }
                    if kind == "truncated" {
                        self.truncation_failed = true;
                        if self.output_mode == "json" {
                            println!("{}", serde_json::json!({"error": {"type": kind, "message": message}}));
                        }
                    }
                    self.report_turn_error(&kind, &message);
                    break;
                }
                None => {
                    eprint!("\r{}\r", " ".repeat(40));
                    if !aborted {
                        println!("{}Chat ended unexpectedly.{}", RED, RESET);
                    }
                    break;
                }
            }
        }

        if interrupted != 0 {
            // The watcher has already killed the tool's process group.  Stop
            // the turn's task too; an in-flight API request is just dropped.
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            task.abort();
            eprint!("\r{}\r", " ".repeat(40));
            // Ctrl-C means stop: park whatever was typed while this turn ran rather
            // than spending it on the next one. Enter releases it, or Up edits it.
            typing::set_held(true);
        }

        // An abort or an error leaves the loop mid-turn, where the last
        // assistant message can hold tool_calls with no result behind them
        // (the API 400s on that next request).  Repair, then persist what the
        // turn got through.
        if !self.no_save {
            if let Some(chat) = self.current_chat.as_mut() {
                chat.messages = chat_manager::clean_dangling_tool_calls(&chat.messages);
                chat_manager::save_chat(chat).ok();
            }
        }

        if interrupted != 0 {
            if sigwatch::terminates(interrupted) {
                // Die by the signal rather than exiting 0: a caller that
                // stopped us must not read the run as a success.
                let message = format!("Interrupted by {}.", sigwatch::name(interrupted));
                if self.output_mode == "json" {
                    println!("{}", serde_json::json!({"error": {"type": "interrupted", "message": message}}));
                }
                eprintln!("\n{message}");
                sigwatch::die(interrupted);
            }
            println!("{}Interrupted.{}", DIM, RESET);
        }
    }

    /// The next event from the turn's task, or `None` once a signal arrived.
    ///
    /// Polls instead of `blocking_recv` so a signal is noticed within 100 ms
    /// even while a request or a tool is still running.
    fn next_event(
        &self,
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<LlmEvent>,
    ) -> Option<Option<LlmEvent>> {
        loop {
            if sigwatch::pending() != 0 {
                return None;
            }
            // Type-ahead is collected here, not between events: this loop polls
            // every 100 ms, while the outer one only runs when the turn emits
            // something -- which can be seconds away, exactly when the user is
            // typing. Announcing it promptly is the whole point.
            let captured = typing::collect();
            if !captured.is_empty() {
                eprint!("\r{}\r", " ".repeat(40));
                self.announce_queued(captured);
                eprint!("{}Thinking...{}", DIM, RESET);
            }
            let poll = async {
                tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
            };
            if let Ok(event) = self.rt.block_on(poll) {
                return Some(event);
            }
        }
    }

    /// Report a failed turn on stderr -- never as the assistant's answer.
    ///
    /// This text is Pengy's own (credential failures are translated to
    /// `/apikey` instructions) or the endpoint's, never the model's, so it must
    /// not go to stdout -- scripts and `--output json` parse stdout -- and must
    /// not be pushed into the chat.  Before this, a 401 was drawn inside the
    /// assistant's own box and written into `chats.json` as an assistant turn,
    /// where `/show`, `/export`, the GUI and the Web UI read it back as
    /// something the model had said.
    ///
    /// Interactive mode is otherwise unchanged: the REPL keeps running, only
    /// this turn is abandoned.
    fn report_turn_error(&self, kind: &str, message: &str) {
        // Colour only when stderr is a terminal, so a cron log or a captured
        // stream stays readable (matches the Python edition's `_print_stderr`).
        let (red, reset) = if io::stderr().is_terminal() {
            (RED, RESET)
        } else {
            ("", "")
        };
        if kind == llm_client::ERROR_KIND_CREDENTIALS {
            eprintln!("\n{red}\u{274c} {message}{reset}");
        } else {
            eprintln!("\n{red}Error: {message}{reset}");
        }
    }

    /// Persist mid-turn, so a crash can't take the turn's tool calls with it.
    ///
    /// One small per-chat file write; the whole store is not touched.  A failed
    /// write is reported once and the turn continues: the model's answer and the
    /// tool results are already real, and losing them to a full disk is the
    /// worse outcome.
    fn save_progress(&self) {
        if self.no_save {
            return;
        }
        if let Some(chat) = self.current_chat.as_ref() {
            if chat_manager::save_chat(chat).is_err() && !self.save_warned.get() {
                self.save_warned.set(true);
                eprintln!("Chat history is not being saved (disk full, or the chat \
                           directory is not writable). Continuing; the answer will \
                           still be shown.");
            }
        }
    }

    // ── Rendering ────────────────────────────────────────────────

    fn render_tool_request(&self, name: &str, args: &serde_json::Value) {
        if matches!(self.output_mode.as_str(), "json" | "silent") { return; }
        let mut args_str = serde_json::to_string_pretty(args).unwrap_or_default();
        if char_count(&args_str) > 4000 {
            args_str = format!("{}\n\n[... truncated ...]", take_chars(&args_str, 4000));
        }

        // Lead with a remote target so it is visible before the argument dump.
        let target = match args.get("host").and_then(|h| h.as_str()) {
            Some(host) if name == "run_bash" && !host.is_empty() => {
                format!(" on {}", sanitize_display(host))
            }
            _ => String::new(),
        };
        println!();
        print_box(
            &format!("🔧 Tool: {}{}", sanitize_display(name), target),
            &[sanitize_display(name), sanitize_display(&args_str)],
            None,
        );
    }

    fn render_tool_result(&self, content: &str, declined: bool) {
        if matches!(self.output_mode.as_str(), "json" | "silent") { return; }
        if declined {
            print_box("Tool output", &["Declined".to_string()], None);
            return;
        }

        let display = if char_count(content) > 4000 {
            format!("{}\n\n[... truncated ...]", take_chars(content, 4000))
        } else {
            content.to_string()
        };

        print_box("Tool output", &[sanitize_display(&display)], None);
    }

    /// Show the narration the model wrote alongside its tool calls.  It is
    /// persisted with the turn and shows up on a later `/show`, so a live run
    /// that skipped it looked like the model went straight to the tools with
    /// nothing to say.  `json` mode stays silent: its output is a single object
    /// built from the final response.
    fn render_assistant_preamble(&self, content: &str) {
        let content = content.trim();
        if content.is_empty() {
            return;
        }
        match self.output_mode.as_str() {
            "silent" | "json" => {}
            "raw" => println!("{}", content),
            _ => {
                println!();
                print_box(&config::chat_identity(&self.config).1, &[render_markdown_terminal(content)], None);
            }
        }
    }

    /// Renders the final response. `usage` is this turn's numbers; `totals`
    /// is the chat's running total across every turn so far (see
    /// `chat_manager::add_usage`) — a chat that's been going a while can burn
    /// far more context than the last turn alone suggests, which is exactly
    /// the pressure `/compact` and `/redact` exist to relieve.
    fn render_final(&self, content: &str, usage: &llm_client::Usage, totals: &llm_client::Usage) {
        match self.output_mode.as_str() {
            "silent" => return,
            "json" => {
                let result = serde_json::json!({"content": content, "usage": usage, "cumulative_usage": totals});
                println!(
                    "{}",
                    serde_json::to_string_pretty(&result).unwrap_or_default()
                );
                return;
            }
            "raw" => {
                if !content.trim().is_empty() {
                    println!("{}", content);
                }
                return;
            }
            _ => {} // pretty — fall through
        }

        let assistant_label = config::chat_identity(&self.config).1;
        if content.trim().is_empty() {
            print_box(&assistant_label, &["(empty response)".to_string()], None);
        } else {
            println!();
            let rendered = render_markdown_terminal(content);
            print_box(&assistant_label, &[rendered], None);
        }

        if usage.total_tokens > 0 {
            println!(
                "{}Tokens: {} in / {} out ({} total this turn, {} total this chat){}",
                DIM,
                usage.prompt_tokens,
                usage.completion_tokens,
                usage.total_tokens,
                totals.total_tokens,
                RESET
            );
        }
    }

    // ── Tool confirmation ────────────────────────────────────────

    fn prompt_tool_confirmation(&mut self) -> u8 {
        if !std::io::stdin().is_terminal() {
            // Headless (cron, script, CI): there is nobody to ask.  This used to
            // fall through `unwrap_or("1")` and EXECUTE the tool -- an unattended
            // run silently approving write tools it never showed anyone.
            // 5 = "no user available": the model is told, and the run carries on.
            if !self.no_user_notice.get() {
                self.no_user_notice.set(true);
                eprintln!("No terminal to confirm tool calls (non-interactive run). \
                           The model is being told; set tool_confirmation to all|safe \
                           to run tools unattended.");
            }
            return 5;
        }
        loop {
            let input = self.prompt(&format!(
                "  [1] Execute  [2] Yes to all this turn  [3] Decline  [4] Abort run  {}[1/2/3/4]{} ",
                BOLD, RESET
            ));
            // Ctrl-C / Ctrl-D (no line at all) aborts, as in the Python
            // edition.  It used to read as "1" and *execute* the tool the user
            // was trying to get away from.
            let Some(input) = input else {
                return 4;
            };
            match input.trim() {
                "1" => return 1,
                "2" => return 2,
                "3" => return 3,
                "4" => return 4,
                // Enter alone must never mean "run the tool": hammering Enter while
                // waiting used to approve the next write. Ask again instead.
                "" => println!("{}Press 1 to execute, 3 to decline.{}{}", DIM, RESET, ""),
                _ => println!("{}Please enter 1, 2, 3, or 4.{}", RED, RESET),
            }
        }
    }

    // ── Sudo ─────────────────────────────────────────────────────

    fn set_sudo_provider(&self) {
        self.tool_ctx.set_sudo_provider(Some(Box::new(|host: Option<&str>| {
            // Tool cards are written to stdout while this callback writes to
            // stderr. Flush the card before prompting so a terminal never
            // shows a bare password field followed by the command it belongs
            // to; this is especially visible when stdout is block-buffered.
            io::stdout().flush().ok();
            eprintln!();
            match host {
                // A remote run (run_bash host=) needs that machine's password.
                Some(host) => eprint!(
                    "{}🔐 Sudo authentication required on {} — enter the sudo password for {} (input hidden): {}",
                    YELLOW,
                    sanitize_display(host),
                    sanitize_display(host),
                    RESET
                ),
                None => eprint!(
                    "{}🔐 Sudo authentication required — enter your macOS password (input hidden): {}",
                    YELLOW, RESET
                ),
            }
            io::stderr().flush().ok();
            // The password prompt must not read type-ahead either: a queued message
            // would otherwise be submitted as the sudo password.
            let was_capturing = typing::suspend();
            let password = rpassword::read_password().ok();
            typing::resume(was_capturing);
            password
        })));
    }

    fn clear_sudo_provider(&self) {
        self.tool_ctx.set_sudo_provider(None);
    }

    // ── Slash commands ───────────────────────────────────────────

    fn handle_slash(&mut self, text: &str) -> bool {
        let parts: Vec<&str> = text.split_whitespace().collect();
        let cmd = parts[0].to_lowercase();
        let args = &parts[1..];

        match cmd.as_str() {
            "/quit" | "/exit" | "/q" => return false,
            "/help" => self.cmd_help(),
            "/new" => self.cmd_new(),
            "/show" => self.cmd_show(args),
            "/tail" => self.cmd_tail(args),
            "/rename" => self.cmd_rename(args),
            "/title" => self.cmd_title(),
            "/clear" => self.cmd_clear(),
            "/export" => self.cmd_export(args),
            "/config" => self.cmd_config(),
            "/model" => self.cmd_model(args),
            "/models" => self.cmd_models(),
            "/list" => self.cmd_list(),
            "/load" => self.cmd_load(args),
            "/search" => self.cmd_search(args),
            "/delete" => self.cmd_delete(args),
            "/yolo" => self.cmd_yolo(args),
            "/timestamps" => self.cmd_timestamps(args),
            "/baseurl" => self.cmd_baseurl(args),
            "/apikey" => self.cmd_apikey(args),
            "/llm-timeout" => self.cmd_llm_timeout(args),
            "/timeout" => self.cmd_timeout(args),
            "/download-max" => self.cmd_download_max(args),
            "/agent" => self.cmd_agent(args),
            "/context-keep" => self.cmd_context_keep(args),
            "/system" => self.cmd_system(args),
            "/attach" => self.cmd_attach(),
            "/attachments" => self.cmd_attachments(),
            "/compact" => self.cmd_compact(),
            "/auto-compact" => self.cmd_auto_compact(args),
            "/redact" => self.cmd_redact(args),
            "/tasks" => self.cmd_tasks(),
            "/task" => self.cmd_task(args),
            "/queue" => self.cmd_queue(args),
            "/about" => self.cmd_about(),
            _ => println!("{}Unknown command:{} {}  (try /help)", RED, RESET, cmd),
        }
        true
    }

    /// `/queue [clear]` -- what was typed while the last turn ran.
    fn cmd_queue(&mut self, args: &[&str]) {
        if matches!(args.first().map(|a| a.to_lowercase()).as_deref(), Some("clear")) {
            let n = typing::len();
            typing::clear();
            println!("{}Cleared {} queued message(s).{}", DIM, n, RESET);
            return;
        }
        if typing::is_empty() {
            println!(
                "{}No queued messages. Type while a turn runs and Enter queues it; \
                 Up on an empty line pulls the newest back for editing.{}",
                DIM, RESET
            );
            return;
        }
        println!();
        println!("{}Queued messages{} (oldest first){}", BOLD, DIM, RESET);
        for (i, preview) in typing::previews(72).iter().enumerate() {
            println!("  {}{}.{} {}", DIM, i + 1, RESET, preview);
        }
        println!(
            "{}Enter on an empty line sends the oldest · Up edits the newest · \
             Down the oldest · /queue clear drops them all{}",
            DIM, RESET
        );
    }

    fn cmd_help(&self) {
        println!();
        println!("{}Slash Commands{}", BOLD, RESET);
        println!("{}{}{}", DIM, "-".repeat(60), RESET);
        let cmds = [
            ("/help", "Show this help"),
            ("/new", "Start a new chat"),
            (
                "/show [N]",
                "Show full conversation (optional: last N messages)",
            ),
            ("/tail [N]", "Show the last N messages (default 5)"),
            ("/rename <title>", "Rename the current chat"),
            ("/title", "Generate a title for the current chat with the model"),
            ("/clear", "Clear the terminal screen"),
            ("/export [path]", "Export current chat as Markdown"),
            ("/config", "Show current configuration"),
            ("/model <name>", "Change the model"),
            ("/models", "Fetch available models from the endpoint"),
            ("/baseurl <url>", "Set the API base URL"),
            ("/apikey <key>", "Set the API key"),
            (
                "/llm-timeout <sec>",
                "Set LLM API request timeout in seconds",
            ),
            ("/timeout <sec>", "Set tool execution timeout in seconds"),
            (
                "/download-max <mb>",
                "Set default download size limit in MB (0 = no limit)",
            ),
            ("/agent <string>", "Set the user agent string"),
            ("/context-keep <n>", "Set how many recent turns to keep"),
            ("/yolo [all|safe|none]", "Set tool confirmation mode"),
            ("/timestamps [off|tools|tools+user]", "What the model sees of its own history timing"),
            ("/system [message...]", "Show or set the system message"),
            ("/compact", "Compact context by eliding old tool results"),
            ("/auto-compact [off|auto|tokens] [percent]", "Show/set selected-model proactive compaction; percent is shared"),
            (
                "/redact [N]",
                "Delete the last N messages (default 1) — repeatable up to the top",
            ),
            ("/tasks", "List saved prompt-template Tasks"),
            (
                "/task <#>",
                "Run a Task by its /tasks index, prompting for any %placeholders%",
            ),
            ("/list", "List recent chats"),
            ("/queue [clear]", "Show (or clear) messages queued while a turn ran"),
            ("/load <index> [msg#]", "Load a chat by its /list index; msg# (from /search) prints that message"),
            ("/search <words>", "Search chat titles and messages (any order; \"quote\" a phrase)"),
            ("/delete <index>", "Delete a chat by its /list index"),
            ("/attach", "Show file attachment help"),
            ("/attachments", "Show durable attachment storage usage (read-only)"),
            ("/about", "Show version, repo link, and license info"),
            ("/quit, /exit", "Exit Pengy CLI"),
        ];
        for (cmd, desc) in &cmds {
            println!("  {}{:<24}{} {}", CYAN, cmd, RESET, desc);
        }
    }

    fn cmd_new(&mut self) {
        self.current_chat = Some(self.new_chat_record("New Chat"));
        println!("{}✓ New chat created.{}", GREEN, RESET);
    }

    fn cmd_show(&self, args: &[&str]) {
        let chat = match self.current_chat.as_ref() {
            Some(c) => c,
            None => {
                println!("{}No active chat.{}", DIM, RESET);
                return;
            }
        };
        let msgs = &chat.messages;
        if msgs.is_empty() {
            println!("{}No messages in this chat.{}", DIM, RESET);
            return;
        }

        let limit: Option<usize> = if !args.is_empty() {
            match args[0].parse::<usize>() {
                Ok(n) if n > 0 => Some(n),
                _ => {
                    println!("{}Usage: /show [N]  — show last N messages{}", RED, RESET);
                    return;
                }
            }
        } else {
            None
        };

        let start = limit.map(|n| msgs.len().saturating_sub(n)).unwrap_or(0);
        let display = &msgs[start..];
        let total = msgs.len();

        println!();
        println!(
            "{}Conversation:{} {}{}{} {}({} messages total{}){}",
            BOLD,
            RESET,
            BOLD,
            chat.title,
            RESET,
            DIM,
            total,
            if limit.is_some() {
                format!(", showing last {}", display.len())
            } else {
                String::new()
            },
            RESET
        );
        println!("{}{}{}", DIM, "─".repeat(terminal_width().min(60)), RESET);

        for (j, msg) in display.iter().enumerate() {
            let i = start + j + 1; // 1-based index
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
                println!(
                    "{}{}#{} You:{}{} {}",
                    BLUE,
                    BOLD,
                    i,
                    RESET,
                    RESET,
                    truncate(&content, 200)
                );
            } else if role == "assistant" {
                let tc_names: Vec<String> = msg
                    .tool_calls
                    .iter()
                    .map(|tc| tc.function.name.clone())
                    .collect();
                if tc_names.is_empty() {
                    println!("{}{}#{} Assistant:{}{}", GREEN, BOLD, i, RESET, RESET);
                } else {
                    println!(
                        "{}{}#{} Assistant:{}{} (tool calls: {}){}",
                        GREEN,
                        BOLD,
                        i,
                        RESET,
                        DIM,
                        tc_names.join(", "),
                        RESET
                    );
                }
                if !content.is_empty() {
                    println!("{}  {}{}", DIM, truncate(&content, 100), RESET);
                }
            } else if role == "tool" {
                let tc_id = msg.tool_call_id.as_deref().unwrap_or("?");
                let short_id = tc_id.chars().take(8).collect::<String>();
                println!(
                    "{}{}#{} Tool [{}]:{}{} {}{}",
                    DIM,
                    DIM,
                    i,
                    short_id,
                    RESET,
                    DIM,
                    truncate(&content, 80),
                    RESET
                );
            } else if role == "system" {
                println!(
                    "{}{}#{} System:{}{} {}{}",
                    DIM,
                    DIM,
                    i,
                    RESET,
                    DIM,
                    truncate(&content, 100),
                    RESET
                );
            }
        }

        println!("{}{}{}", DIM, "─".repeat(terminal_width().min(60)), RESET);
    }

    fn cmd_tail(&self, args: &[&str]) {
        let n: usize = if !args.is_empty() {
            args[0].parse().unwrap_or(5)
        } else {
            5
        };
        let n_str = n.to_string();
        let fake_args: [&str; 1] = [&n_str];
        self.cmd_show(&fake_args);
    }

    fn cmd_rename(&mut self, args: &[&str]) {
        let chat = match self.current_chat.as_mut() {
            Some(c) => c,
            None => {
                println!("{}No active chat.{}", DIM, RESET);
                return;
            }
        };
        if args.is_empty() {
            println!("{}Usage: /rename <new title>{}", DIM, RESET);
            return;
        }
        let new_title = args.join(" ");
        let old_title = chat.title.clone();
        chat.title = new_title.clone();
        chat.title_source = Some(chat_manager::TITLE_SOURCE_USER.into());
        persist_chat(self.no_save, chat);
        println!(
            "{}✓ Renamed:{} {}{}{} → {}{}{}",
            GREEN, RESET, BOLD, old_title, RESET, BOLD, new_title, RESET
        );
    }

    /// Ask the configured model for a title and rename the current chat to it.
    fn cmd_title(&mut self) {
        let Some(chat) = self.current_chat.as_ref() else {
            println!("{}No active chat.{}", DIM, RESET);
            return;
        };
        println!("{}Generating title…{}", DIM, RESET);
        let result = self
            .rt
            .block_on(pengy_core::chat_title::generate_title(&self.config, chat));
        let new_title = match result {
            Ok(t) => t,
            Err(e) => {
                println!("{}Couldn't generate a title:{} {}", RED, RESET, sanitize_display(&e.to_string()));
                return;
            }
        };
        let chat = self.current_chat.as_mut().unwrap();
        let old_title = chat.title.clone();
        chat.title = new_title.clone();
        chat.title_source = Some(chat_manager::TITLE_SOURCE_MODEL.into());
        persist_chat(self.no_save, chat);
        println!(
            "{}✓ Renamed:{} {}{}{} → {}{}{}",
            GREEN, RESET, BOLD, sanitize_display(&old_title), RESET, BOLD, new_title, RESET
        );
    }

    fn cmd_clear(&self) {
        print!("\x1b[2J\x1b[H");
        println!(
            "{}Screen cleared. Use /show to see conversation.{}",
            DIM, RESET
        );
    }

    fn cmd_export(&self, args: &[&str]) {
        let chat = match self.current_chat.as_ref() {
            Some(c) => c,
            None => {
                println!("{}No active chat.{}", DIM, RESET);
                return;
            }
        };

        let out_path = if !args.is_empty() {
            Path::new(args[0]).to_path_buf()
        } else {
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
            let safe_title = truncate(safe_title.trim(), 50);
            let name = if safe_title.is_empty() {
                "chat".to_string()
            } else {
                safe_title
            };
            dirs_next()
                .unwrap_or_else(|| Path::new(".").to_path_buf())
                .join("Downloads")
                .join(format!("{}.md", name))
        };

        let mut lines: Vec<String> = Vec::new();
        lines.push(format!("# {}", chat.title));
        lines.push(format!("*Exported {}*", chrono_now().replace('T', " ")));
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
                for attachment in &msg.attachments {
                    lines.push(pengy_core::attachments::label(attachment));
                }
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
                lines.push(format!("*System: {}*", truncate(&content, 200)));
                lines.push(String::new());
            }
        }

        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        match std::fs::write(&out_path, lines.join("\n")) {
            Ok(_) => println!(
                "{}✓ Exported to:{} {}{}{}",
                GREEN,
                RESET,
                BOLD,
                out_path.display(),
                RESET
            ),
            Err(e) => println!("{}Error exporting:{} {}", RED, RESET, sanitize_display(&e.to_string())),
        }
    }

    fn cmd_config(&self) {
        println!();
        println!("{}Configuration{}", BOLD, RESET);
        println!("{}{}{}", DIM, "-".repeat(50), RESET);
        println!("  {}Base URL:{} {}", CYAN, RESET, self.config.base_url);
        println!("  {}Model:{} {}", CYAN, RESET, self.config.model);
        let masked = if self.config.api_key.len() > 8 {
            format!(
                "{}...{}",
                &self.config.api_key[..4],
                &self.config.api_key[self.config.api_key.len() - 4..]
            )
        } else if self.config.api_key.is_empty() {
            "(not set)".into()
        } else {
            "****".into()
        };
        println!("  {}API Key:{} {}", CYAN, RESET, masked);
        println!(
            "  {}Tool Confirmation:{} {}",
            CYAN,
            RESET,
            self.confirm_display()
        );
        println!(
            "  {}Timestamps in requests:{} {}",
            CYAN, RESET, self.config.timestamps_in_provider_view
        );
        println!(
            "  {}Context Keep Turns:{} {}",
            CYAN, RESET, self.config.context_keep_turns
        );
        println!(
            "  {}LLM Timeout:{} {}s",
            CYAN, RESET, self.config.llm_timeout
        );
        println!(
            "  {}Tool Timeout:{} {}s",
            CYAN, RESET, self.config.tool_timeout
        );
        println!("  {}User Agent:{} {}", CYAN, RESET, self.config.user_agent);
    }

    fn cmd_about(&self) {
        println!();
        println!("{}{}{}", BOLD, about::edition_line("Rust"), RESET);
        println!("{}{}{}", CYAN, about::GITHUB_URL, RESET);
        println!("{}{}{}", CYAN, about::WEBSITE_URL, RESET);
        println!();
        println!("{}", about::DESCRIPTION);
        println!();
        println!("{} {}{}{}", about::CATBEE_BLURB, CYAN, about::CATBEE_URL, RESET);
        println!();
        println!("{}", about::copyright_line());
        println!("{}{}{}", CYAN, about::license_url(), RESET);
    }

    fn cmd_model(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!("{}Current model:{} {}", DIM, RESET, self.config.model);
            println!("{}Usage: /model <name>{}", DIM, RESET);
            return;
        }
        let old = self.config.model.clone();
        self.config.model = args[0].to_string();
        self.save_config();
        println!(
            "{}Model changed:{} {} -> {}{}{}",
            GREEN, RESET, old, BOLD, self.config.model, RESET
        );
    }

    fn cmd_models(&mut self) {
        let base_url = self.config.base_url.trim_end_matches('/');
        let url = format!("{}/models", base_url);
        println!("{}Fetching models from {}...{}", DIM, url, RESET);

        let api_key = self.config.api_key.clone();
        let user_agent = self.config.user_agent.clone();
        let current_model = self.config.model.clone();

        match self.rt.block_on(async {
            let client = reqwest::Client::new();
            let resp: serde_json::Value = client
                .get(&url)
                .header("Authorization", format!("Bearer {}", api_key))
                .header("api-key", &api_key)
                .header("User-Agent", &user_agent)
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await?
                .json()
                .await?;
            Ok::<_, reqwest::Error>(resp)
        }) {
            Ok(data) => {
                let mut model_ids: Vec<String> = data["data"]
                    .as_array()
                    .map(|arr: &Vec<serde_json::Value>| {
                        arr.iter()
                            .filter_map(|m| m["id"].as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                model_ids.sort();

                if model_ids.is_empty() {
                    println!("{}No models returned.{}", YELLOW, RESET);
                    return;
                }

                println!();
                println!("{}Available Models{}", BOLD, RESET);
                println!("{}{}{}", DIM, "-".repeat(50), RESET);
                for mid in &model_ids {
                    let marker = if *mid == current_model {
                        format!(" {}(current){}", GREEN, RESET)
                    } else {
                        String::new()
                    };
                    println!("  {}{}{}{}", CYAN, mid, RESET, marker);
                }
            }
            Err(e) => println!("{}Error fetching models:{} {}", RED, RESET, sanitize_display(&e.to_string())),
        }
    }

    fn cmd_list(&self) {
        let chats = chat_manager::load_index();
        if chats.is_empty() {
            println!("{}No saved chats.{}", DIM, RESET);
            return;
        }

        println!();
        println!("{}Chat History{}", BOLD, RESET);
        println!("{}{}{}", DIM, "-".repeat(80), RESET);
        println!(
            "  {}{:<4} {:<30} {:>6}  {:<30}{}",
            DIM, "#", "Title", "Msgs", "Preview", RESET
        );

        let current_id = self
            .current_chat
            .as_ref()
            .map(|c| c.id.as_str())
            .unwrap_or("");

        for (i, chat) in chats.iter().enumerate() {
            let prefix = if chat.id == current_id { ">" } else { " " };
            println!(
                "  {}{:<4} {:<30} {:>6}  {}",
                prefix,
                i + 1,
                truncate(&chat.title, 28),
                chat.msg_count,
                truncate(&chat.preview, 28),
            );
        }
    }

    fn cmd_load(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Usage: /load <index> [msg#]  (use /list to see indices){}",
                DIM, RESET
            );
            return;
        }
        let msg_no = match args.get(1).map(|a| a.trim_start_matches('#').parse::<usize>()) {
            None => None,
            Some(Ok(n)) => Some(n),
            Some(Err(_)) => {
                println!("{}Invalid index. Use /list to see available chats.{}", RED, RESET);
                return;
            }
        };
        let idx: usize = match args[0].parse::<usize>() {
            Ok(i) if i >= 1 => i - 1,
            _ => {
                println!(
                    "{}Invalid index. Use /list to see available chats.{}",
                    RED, RESET
                );
                return;
            }
        };

        let chats = chat_manager::load_index();
        if idx >= chats.len() {
            println!("{}Index out of range.{}", RED, RESET);
            return;
        }

        if let Some(ref chat) = self.current_chat {
            persist_chat(self.no_save, chat);
        }

        let Some(loaded) = chat_manager::get_chat(&chats[idx].id) else {
            println!("{}Chat could not be loaded.{}", RED, RESET);
            return;
        };
        self.current_chat = Some(loaded);
        let c = self.current_chat.as_ref().unwrap();
        println!(
            "{}Loaded:{} {}{}{} {}({} messages){}",
            GREEN,
            RESET,
            BOLD,
            c.title,
            RESET,
            DIM,
            c.messages.len(),
            RESET
        );
        if let Some(n) = msg_no {
            self.show_message(n);
            return;
        }
        // Show tail for context
        self.cmd_tail(&["3"]);
    }

    /// Print message #n (1-based, as /show numbers it) in full, with the last
    /// /search's words marked.
    fn show_message(&self, n: usize) {
        let Some(chat) = self.current_chat.as_ref() else { return };
        let msgs = &chat.messages;
        if n < 1 || n > msgs.len() {
            println!("{}No message #{}; this chat has {}.{}", RED, n, msgs.len(), RESET);
            return;
        }
        let msg = &msgs[n - 1];
        let text = msg.content.as_ref().map(chat_search::text_of).unwrap_or_default();
        let text = if text.is_empty() { "(no text)".to_string() } else { text };
        let (human_label, assistant_label) = config::chat_identity(&self.config);
        let label = match msg.role.as_str() {
            "user" => human_label,
            "assistant" => assistant_label,
            other => {
                let mut c = other.chars();
                c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
            }
        };
        let color = if msg.role == "user" { BLUE } else { GREEN };
        let rule = "─".repeat(terminal_width().min(60).saturating_sub(label.len() + 8));
        println!("{}{}── #{} {} {}{}", color, BOLD, n, label, rule, RESET);
        println!("{}", highlight_terms(&sanitize_display(&text), &self.search_terms, ""));
        println!("{}── /show {} to read on from here{}", DIM, msgs.len() - n + 1, RESET);
    }

    fn cmd_search(&mut self, args: &[&str]) {
        let query = args.join(" ");
        let terms = chat_search::parse_query(&query);
        if terms.is_empty() {
            println!("{}Usage: /search <words>  (any order; \"quote\" a phrase){}", DIM, RESET);
            return;
        }
        // Number results the way /list does, so /load <#> opens one directly.
        let position: std::collections::HashMap<String, usize> = chat_manager::load_index()
            .into_iter()
            .enumerate()
            .map(|(i, e)| (e.id, i + 1))
            .collect();
        let progress = std::io::IsTerminal::is_terminal(&std::io::stderr());
        let mut results = Vec::new();
        let mut truncated = false;
        chat_search::search_chats(&query, chat_search::MAX_RESULTS, &|| false, &mut |event| match event {
            SearchEvent::Progress { scanned, total } if progress => {
                eprint!("\r{}Searching… {}/{}{}", DIM, scanned, total, RESET);
            }
            SearchEvent::Progress { .. } => {}
            SearchEvent::Done { truncated: t, .. } => truncated = t,
            result => results.push(result),
        });
        if progress {
            eprint!("\r\x1b[2K");
        }
        if results.is_empty() {
            println!("{}No chats match.{}", DIM, RESET);
            return;
        }
        for result in &results {
            let SearchEvent::Result { id, title, created_at, hits, .. } = result else { continue };
            let number = position.get(id).map_or("?".to_string(), |n| n.to_string());
            let title = if title.is_empty() { "Untitled" } else { title.as_str() };
            println!(
                "{}{:>4}{}  {}{}{}  {}{}{}",
                DIM,
                number,
                RESET,
                BOLD,
                highlight_terms(&sanitize_display(title), &terms, BOLD),
                RESET,
                DIM,
                created_at.chars().take(10).collect::<String>(),
                RESET
            );
            for hit in hits {
                // #N is the message number /show uses and /load <#> <N> prints.
                let who = if hit.role == "user" { "You:" } else { "AI: " };
                println!(
                    "{}      #{:<4} {}{} {}",
                    DIM,
                    hit.index + 1,
                    who,
                    RESET,
                    highlight_terms(&sanitize_display(&hit.snippet), &terms, "")
                );
            }
        }
        let n = results.len();
        let note = if truncated {
            format!("First {n} chats shown; add words to narrow the search.")
        } else {
            format!("{n} chat{} found.", if n == 1 { "" } else { "s" })
        };
        println!("{}{} /load <#> to open one, /load <#> <msg#> to read a match.{}", DIM, note, RESET);
        self.search_terms = terms;
    }

    fn cmd_delete(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Usage: /delete <index>  (use /list to see indices){}",
                DIM, RESET
            );
            return;
        }
        let idx: usize = match args[0].parse::<usize>() {
            Ok(i) if i >= 1 => i - 1,
            _ => {
                println!("{}Invalid index.{}", RED, RESET);
                return;
            }
        };

        let chats = chat_manager::load_index();
        if idx >= chats.len() {
            println!("{}Index out of range.{}", RED, RESET);
            return;
        }

        let target = &chats[idx];
        let title = target.title.clone();

        // Deletion is immediate and unrecoverable; a mistyped index shouldn't
        // silently destroy a chat.
        print!(
            "{}Delete \"{}\"? This cannot be undone. [y/N] {}",
            YELLOW, title, RESET
        );
        io::stdout().flush().ok();
        let mut answer = String::new();
        io::stdin().read_line(&mut answer).ok();
        if !answer.trim().eq_ignore_ascii_case("y") && !answer.trim().eq_ignore_ascii_case("yes") {
            println!("{}Cancelled.{}", DIM, RESET);
            return;
        }

        let is_current = self
            .current_chat
            .as_ref()
            .map(|c| c.id == target.id)
            .unwrap_or(false);

        chat_manager::delete_chat(&target.id).ok();
        println!("{}Deleted:{} {}{}{}", GREEN, RESET, BOLD, title, RESET);

        if is_current {
            let remaining = chat_manager::load_index();
            self.current_chat = remaining
                .first()
                .and_then(|e| chat_manager::get_chat(&e.id));
            if self.current_chat.is_some() {
                println!(
                    "{}Loaded:{} {}{}{}",
                    DIM,
                    RESET,
                    BOLD,
                    self.current_chat.as_ref().unwrap().title,
                    RESET
                );
            } else {
                self.current_chat = Some(self.new_chat_record("New Chat"));
                println!("{}New chat created.{}", DIM, RESET);
            }
        }
    }

    fn cmd_yolo(&mut self, args: &[&str]) {
        let modes = ["all", "safe", "none"];
        let current = &self.config.tool_confirmation;
        let new_mode = if !args.is_empty() && modes.contains(&args[0].to_lowercase().as_str()) {
            args[0].to_lowercase()
        } else {
            let idx = modes.iter().position(|m| m == current).unwrap_or(2);
            modes[(idx + 1) % 3].to_string()
        };

        self.config.tool_confirmation = new_mode;
        self.save_config();
        println!(
            "{}Tool Confirmation:{} {}{}{}",
            GREEN,
            RESET,
            BOLD,
            self.confirm_display(),
            RESET
        );
    }

    /// What timestamps the model sees on its own history. Stamps are recorded
    /// unconditionally; this gates *rendering* only, so "off" loses nothing but
    /// the prefixes themselves.
    fn cmd_timestamps(&mut self, args: &[&str]) {
        let modes = ["off", "tools", "tools+user"];
        let labels = [
            ("off", "off (no prefixes in the request)"),
            ("tools", "tool results (default)"),
            ("tools+user", "tool results and user messages"),
        ];
        let raw = args.first().map(|a| a.to_lowercase()).unwrap_or_default();
        let arg = match raw.as_str() {
            "none" => "off",
            "tool" => "tools",
            "user" | "tool+user" | "all" => "tools+user",
            other => other,
        };
        let mut current = self.config.timestamps_in_provider_view.clone();
        if !modes.contains(&current.as_str()) {
            current = "tools".to_string();
        }
        let new_mode = if modes.contains(&arg) {
            arg.to_string()
        } else if arg.is_empty() {
            let idx = modes.iter().position(|m| *m == current).unwrap_or(1);
            modes[(idx + 1) % modes.len()].to_string()
        } else {
            println!(
                "{}Unknown value.{} Use {}/timestamps off|tools|tools+user{} (no argument cycles).",
                RED, RESET, BOLD, RESET
            );
            return;
        };
        self.config.timestamps_in_provider_view = new_mode.clone();
        self.save_config();
        let label = labels
            .iter()
            .find(|(v, _)| *v == new_mode)
            .map(|(_, l)| *l)
            .unwrap_or("");
        println!("{}Timestamps in requests:{} {}{}{}", GREEN, RESET, BOLD, label, RESET);
    }

    fn cmd_baseurl(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!("{}Current base URL:{} {}", DIM, RESET, self.config.base_url);
            println!("{}Usage: /baseurl <url>{}", DIM, RESET);
            return;
        }
        let old = self.config.base_url.clone();
        self.config.base_url = args[0].to_string();
        self.save_config();
        println!(
            "{}Base URL changed:{} {} -> {}{}{}",
            GREEN, RESET, old, BOLD, self.config.base_url, RESET
        );
    }

    fn cmd_apikey(&mut self, args: &[&str]) {
        if args.is_empty() {
            let masked = if self.config.api_key.len() > 8 {
                format!(
                    "{}...{}",
                    &self.config.api_key[..4],
                    &self.config.api_key[self.config.api_key.len() - 4..]
                )
            } else if self.config.api_key.is_empty() {
                "(not set)".into()
            } else {
                "****".into()
            };
            println!("{}Current API key:{} {}", DIM, RESET, masked);
            println!("{}Usage: /apikey <key>{}", DIM, RESET);
            return;
        }
        self.config.api_key = args[0].to_string();
        self.save_config();
        println!("{}API key updated.{}", GREEN, RESET);
    }

    fn cmd_llm_timeout(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Current LLM timeout:{} {}s",
                DIM, RESET, self.config.llm_timeout
            );
            println!("{}Usage: /llm-timeout <seconds>{}", DIM, RESET);
            return;
        }
        match args[0].parse::<u64>() {
            Ok(secs) if secs >= 1 => {
                let old = self.config.llm_timeout;
                self.config.llm_timeout = secs;
                self.save_config();
                println!(
                    "{}LLM timeout changed:{} {}s -> {}{}s{}",
                    GREEN, RESET, old, BOLD, secs, RESET
                );
            }
            _ => println!(
                "{}Invalid number. Usage: /llm-timeout <seconds>{}",
                RED, RESET
            ),
        }
    }

    fn cmd_timeout(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Current tool timeout:{} {}s",
                DIM, RESET, self.config.tool_timeout
            );
            println!("{}Usage: /timeout <seconds>{}", DIM, RESET);
            return;
        }
        match args[0].parse::<u64>() {
            Ok(secs) if secs >= 1 => {
                let old = self.config.tool_timeout;
                self.config.tool_timeout = secs;
                self.save_config();
                *tools::TOOL_TIMEOUT.lock().unwrap() = secs;
                println!(
                    "{}Tool timeout changed:{} {}s -> {}{}s{}",
                    GREEN, RESET, old, BOLD, secs, RESET
                );
            }
            _ => println!("{}Invalid number. Usage: /timeout <seconds>{}", RED, RESET),
        }
    }

    fn cmd_download_max(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Current download max:{} {} MB",
                DIM, RESET, self.config.download_max_mb
            );
            println!("{}Usage: /download-max <mb> (0 = no limit){}", DIM, RESET);
            return;
        }
        match args[0].parse::<u64>() {
            Ok(mb) => {
                let old = self.config.download_max_mb;
                self.config.download_max_mb = mb;
                self.save_config();
                *tools::DOWNLOAD_MAX_MB.lock().unwrap() = mb;
                println!(
                    "{}Download max changed:{} {} MB -> {}{} MB{}",
                    GREEN, RESET, old, BOLD, mb, RESET
                );
            }
            _ => println!(
                "{}Invalid number. Usage: /download-max <mb> (0 = no limit){}",
                RED, RESET
            ),
        }
    }

    fn cmd_agent(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Current user agent:{} {}",
                DIM, RESET, self.config.user_agent
            );
            println!("{}Usage: /agent <string>{}", DIM, RESET);
            return;
        }
        let old = self.config.user_agent.clone();
        self.config.user_agent = args[0].to_string();
        self.save_config();
        *tools::USER_AGENT.lock().unwrap() = self.config.user_agent.clone();
        println!(
            "{}User agent changed:{} {} -> {}{}{}",
            GREEN, RESET, old, BOLD, self.config.user_agent, RESET
        );
    }

    fn cmd_auto_compact(&mut self, args: &[&str]) {
        let model = self.current_chat.as_ref().and_then(|c|c.model.clone()).filter(|s|!s.is_empty()).unwrap_or_else(||self.config.model.clone());
        if !args.is_empty() {
            let result = (|| -> Result<(),String> {
                if args.len()>2 { return Err("Usage: /auto-compact [off|auto|tokens] [percent]".into()); }
                let mode = if ["off","auto"].contains(&args[0]) {args[0]} else {"explicit"};
                let window = if mode=="explicit" {args[0].parse::<u64>().map_err(|_|"Invalid window; use off, auto, or positive tokens")?} else {0};
                let percent = if args.len()==2 {Some(args[1].parse::<u64>().map_err(|_|"Invalid threshold")?)} else {None};
                config::set_compaction_policy(&mut self.config,&model,mode,window,percent)?;
                self.save_config();Ok(())
            })();
            if let Err(error)=result {println!("{error}");return;}
        }
        let (mode,window)=config::compaction_policy(&self.config,&model);
        let label=if mode=="explicit" {format!("explicit {window} tokens")}else{mode};
        println!("Proactive compaction for {}: {label}; threshold {}%. Reactive recovery unchanged.",if model.is_empty(){"(no model selected)"}else{&model},self.config.compact_at_percent);
    }

    fn cmd_context_keep(&mut self, args: &[&str]) {
        if args.is_empty() {
            println!(
                "{}Current context keep turns:{} {}",
                DIM, RESET, self.config.context_keep_turns
            );
            println!(
                "{}Usage: /context-keep <turns> (0 = keep all){}",
                DIM, RESET
            );
            return;
        }
        match args[0].parse::<usize>() {
            Ok(turns) => {
                let old = self.config.context_keep_turns;
                self.config.context_keep_turns = turns;
                self.save_config();
                println!(
                    "{}Context keep turns changed:{} {} -> {}{}{}",
                    GREEN, RESET, old, BOLD, turns, RESET
                );
            }
            _ => println!(
                "{}Invalid number. Usage: /context-keep <turns>{}",
                RED, RESET
            ),
        }
    }

    fn cmd_system(&mut self, args: &[&str]) {
        if !args.is_empty() {
            let new_template = args.join(" ");
            self.config.system_message = new_template.clone();
            self.save_config();
            let rendered = config::render_system_message(&new_template);
            println!("{}System message updated.{}", GREEN, RESET);
            println!();
            println!("{}Template:{} {}", BOLD, RESET, new_template);
            println!("{}Rendered:{} {}", BOLD, RESET, rendered);
            return;
        }

        let rendered = if self.config.system_message.is_empty() {
            "(no system message)".to_string()
        } else {
            config::render_system_message(&self.config.system_message)
        };

        println!();
        println!("{}Template:{} {}", BOLD, RESET, self.config.system_message);
        println!("{}Rendered:{} {}", BOLD, RESET, rendered);
    }

    fn cmd_attachments(&self) {
        let mut refs = std::collections::BTreeSet::new();
        if let Some(chat) = &self.current_chat { for msg in &chat.messages { for a in &msg.attachments { refs.insert(a.id.clone()); } } }
        let report = pengy_core::attachments::storage_report(&refs);
        println!("{}{}{}", serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into()), RESET, "");
    }

    fn cmd_attach(&self) {
        println!("{}File attachment:{}", BOLD, RESET);
        println!(
            "  Use {}@path/to/file{} anywhere in your message to attach a text file.",
            CYAN, RESET
        );
        println!(
            "  Example: {}Look at @src/main.rs and fix the bug{}",
            DIM, RESET
        );
    }

    fn cmd_compact(&mut self) {
        let chat = match self.current_chat.as_mut() {
            Some(c) => c,
            None => {
                println!("{}No active chat.{}", DIM, RESET);
                return;
            }
        };
        let turns = if self.config.context_keep_turns == 0 {
            3
        } else {
            self.config.context_keep_turns
        };
        let old_count = chat.messages.len();
        chat.messages = chat_manager::elide_old_tool_results(&chat.messages, turns);
        let new_count = chat.messages.len();
        println!(
            "{}Compacted:{} elided tool results older than {} turns. ({} -> {} messages)",
            GREEN, RESET, turns, old_count, new_count
        );
        persist_chat(self.no_save, chat);
    }

    /// Delete the last N raw messages (default 1) from the current chat.
    ///
    /// This is the "undo the model's last step" button: repeatable all the
    /// way to an empty chat. It edits chats.json directly, so it wrecks
    /// prompt caching on most backends — that's the expected trade-off for
    /// pruning a wrong path out of context.
    fn cmd_redact(&mut self, args: &[&str]) {
        let chat = match self.current_chat.as_mut() {
            Some(c) => c,
            None => {
                println!("{}No active chat.{}", DIM, RESET);
                return;
            }
        };
        let n: usize = if args.is_empty() {
            1
        } else {
            match args[0].parse::<usize>() {
                Ok(n) if n >= 1 => n,
                _ => {
                    println!(
                        "{}Usage: /redact [N]  — delete the last N messages (default 1){}",
                        RED, RESET
                    );
                    return;
                }
            }
        };

        if chat.messages.is_empty() {
            println!("{}Chat is already empty.{}", DIM, RESET);
            return;
        }

        let before = chat.messages.len();
        for _ in 0..n.min(before) {
            chat.messages = chat_manager::redact_last_message(&chat.messages);
        }
        persist_chat(self.no_save, chat);

        let removed = before - chat.messages.len();
        let after = chat.messages.len();
        println!(
            "{}Redacted {} message(s).{} ({} -> {})",
            GREEN, removed, RESET, before, after
        );
        if after > 0 {
            let three = ["3"];
            self.cmd_show(&three);
        }
    }

    /// List saved prompt-template Tasks (shared with the GUI's Tasks dialog).
    fn cmd_tasks(&self) {
        let tasks = task_manager::load_tasks();
        if tasks.is_empty() {
            println!(
                "{}No tasks defined yet. Create one in the GUI's Tasks dialog (or add one to \
                 tasks.json), then run it here with /task <#>.{}",
                DIM, RESET
            );
            return;
        }
        println!();
        println!("{}Tasks{}", BOLD, RESET);
        println!("{}{}{}", DIM, "-".repeat(60), RESET);
        for (i, task) in tasks.iter().enumerate() {
            let mut preview = task.template.replace('\n', " ");
            if preview.chars().count() > 60 {
                let head: String = preview.chars().take(57).collect();
                preview = format!("{head}...");
            }
            println!(
                "  {}{:<3}{} {:<24} {}",
                CYAN,
                format!("{}.", i + 1),
                RESET,
                task.title,
                preview
            );
        }
        println!("{}Run one with /task <#>{}", DIM, RESET);
    }

    /// Run a Task: fill in its `%placeholders%`, then send it like a normal
    /// message.
    fn cmd_task(&mut self, args: &[&str]) {
        if self.current_chat.is_none() {
            println!("{}No active chat.{}", DIM, RESET);
            return;
        }
        if args.is_empty() {
            self.cmd_tasks();
            return;
        }

        let tasks = task_manager::load_tasks();
        let index: usize = match args[0].parse::<usize>() {
            Ok(n) if n >= 1 && n <= tasks.len() => n,
            _ => {
                println!(
                    "{}Usage: /task <#>  (use /tasks to see indices){}",
                    RED, RESET
                );
                return;
            }
        };
        let task = &tasks[index - 1];
        let placeholders = task_manager::extract_placeholders(&task.template);
        let mut values = std::collections::HashMap::new();
        for name in &placeholders {
            let label = format!("  {}: ", name);
            if let Some(value) = self.prompt(&label) {
                values.insert(name.clone(), value);
            }
        }

        let rendered = task_manager::render_template(&task.template, &values);
        let rendered = rendered.trim();
        if rendered.is_empty() {
            println!("{}This task produced an empty prompt.{}", YELLOW, RESET);
            return;
        }
        self.send_text(rendered);
    }

    // ── Helpers ──────────────────────────────────────────────────

    // "none" is the *safest* mode — it confirms every call. Labelling it "None"
    // read as "no confirmations", which is exactly backwards.
    fn confirm_display(&self) -> &str {
        match self.config.tool_confirmation.as_str() {
            "all" => "YOLO",
            "safe" => "Safe",
            _ => "Confirm All",
        }
    }

    fn save_config(&self) {
        config::save_config(&self.config).ok();
    }

    fn prompt(&mut self, prompt_str: &str) -> Option<String> {
        // A prompt must never consume type-ahead. Stop capturing first (which also
        // drops a half-typed line, so "1" answered to a half-finished sentence
        // cannot run a tool), then let readline own the terminal. Capturing resumes
        // afterwards if a turn is still running.
        let was_capturing = typing::suspend();
        let result = match self.rl.readline(prompt_str) {
            Ok(line) => {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    let _ = self.rl.add_history_entry(trimmed);
                }
                Some(line)
            }
            Err(
                rustyline::error::ReadlineError::Eof | rustyline::error::ReadlineError::Interrupted,
            ) => None,
            // Anything else used to quit the REPL silently, which made a terminal
            // problem look like a deliberate exit. Say so, then quit, as before.
            Err(err) => {
                eprintln!("{}readline error: {err}{}", DIM, RESET);
                None
            }
        };
        typing::resume(was_capturing);
        result
    }
}

// ── Free functions ────────────────────────────────────────────────

fn dirs_next() -> Option<std::path::PathBuf> {
    std::env::var("HOME").ok().map(std::path::PathBuf::from)
}

fn terminal_width() -> usize {
    // `$COLUMNS` is optional and commonly stale: terminal multiplexers and
    // GUI terminal apps resize the PTY without updating it. A panel sized from
    // that stale value is physically soft-wrapped by the terminal before its
    // right border, producing the ragged boxes users see. Query stdout's PTY
    // first; only non-terminal/Windows fall back to COLUMNS and then 120.
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::ioctl(
                libc::STDOUT_FILENO,
                libc::TIOCGWINSZ,
                &mut size as *mut libc::winsize,
            )
        };
        if result == 0 && usize::from(size.ws_col) >= MIN_PANEL_WIDTH {
            return usize::from(size.ws_col);
        }
    }

    std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|w| *w >= MIN_PANEL_WIDTH)
        .unwrap_or(120)
}

fn last_message_lines(text: &str) -> Vec<String> {
    let width = terminal_width().saturating_sub(2).max(20);
    let mut lines = Vec::new();
    for source in text.trim().lines() {
        let mut rest = source.to_string();
        while rest.chars().count() > width {
            lines.push(rest.chars().take(width).collect());
            rest = rest.chars().skip(width).collect();
            if lines.len() == 10 {
                break;
            }
        }
        if lines.len() == 10 {
            break;
        }
        lines.push(rest);
    }
    if lines.len() > 10 {
        lines.truncate(10);
    }
    if lines.len() == 10 && text.lines().count() > 10 {
        lines[9].push('…');
    }
    lines
}

fn panel_width(requested: Option<usize>) -> usize {
    requested
        .unwrap_or_else(|| terminal_width().saturating_sub(2))
        .clamp(MIN_PANEL_WIDTH, MAX_PANEL_WIDTH)
}

/// Return terminal-display tokens: printable Unicode scalar values and whole
/// ANSI escape sequences. Escape sequences are zero columns wide and must never
/// be split while wrapping a panel line.
fn display_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch != '\u{1b}' {
            tokens.push(ch.to_string());
            continue;
        }

        // Keep an entire ANSI sequence as one zero-width token. The renderer
        // only emits CSI SGR sequences today, but accepting OSC/DCS too keeps
        // this helper safe if future renderers add hyperlinks or titles.
        let mut end = start + ch.len_utf8();
        match chars.peek().map(|(_, c)| *c) {
            Some('[') => {
                // Consume the `[` introducer before looking for a CSI final.
                // Without this, `[` itself (0x5b) is mistaken for the final
                // byte, tokenizing `ESC [` separately and leaking the remaining
                // SGR parameters (`1m`, `36m`, ...) into visible panel text.
                let (idx, bracket) = chars.next().expect("peeked CSI introducer");
                end = idx + bracket.len_utf8();
                while let Some((idx, c)) = chars.next() {
                    end = idx + c.len_utf8();
                    if ('\u{40}'..='\u{7e}').contains(&c) { break; }
                }
            }
            Some(']') | Some('P') | Some('_') | Some('^') | Some('X') => {
                let (idx, introducer) = chars.next().expect("peeked string introducer");
                end = idx + introducer.len_utf8();
                while let Some((idx, c)) = chars.next() {
                    end = idx + c.len_utf8();
                    if c == '\u{07}' { break; }
                    if c == '\u{1b}' && chars.peek().map(|(_, next)| *next) == Some('\\') {
                        let (idx, slash) = chars.next().unwrap();
                        end = idx + slash.len_utf8();
                        break;
                    }
                }
            }
            Some(_) => {
                if let Some((idx, c)) = chars.next() { end = idx + c.len_utf8(); }
            }
            None => {}
        }
        tokens.push(s[start..end].to_string());
    }
    tokens
}

fn ansi_token(token: &str) -> bool {
    token.starts_with('\u{1b}')
}

fn char_width(ch: char) -> usize {
    // Combining marks and zero-width joiners occupy no terminal columns.
    if matches!(ch, '\u{0300}'..='\u{036f}' | '\u{200b}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}') {
        return 0;
    }
    match ch {
        '\u{1F300}'..='\u{1FAFF}' | '\u{2600}'..='\u{27BF}' => 2,
        '\u{1100}'..='\u{115F}'
        | '\u{2E80}'..='\u{A4CF}'
        | '\u{AC00}'..='\u{D7A3}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FE10}'..='\u{FE19}'
        | '\u{FE30}'..='\u{FE6F}'
        | '\u{FF00}'..='\u{FF60}'
        | '\u{FFE0}'..='\u{FFE6}' => 2,
        _ => 1,
    }
}

fn visual_width(s: &str) -> usize {
    display_tokens(s)
        .iter()
        .filter(|token| !ansi_token(token))
        .map(|token| token.chars().map(char_width).sum::<usize>())
        .sum()
}

fn pad_to_width(s: &str, width: usize) -> String {
    let used = visual_width(s);
    if used >= width {
        s.to_string()
    } else {
        format!("{}{}", s, " ".repeat(width - used))
    }
}

fn char_count(s: &str) -> usize {
    s.chars().count()
}

fn take_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Sanitize untrusted text for terminal display: strip ANSI escape sequences
/// (CSI, OSC, DCS, and single-byte escapes) and C0/DEL control characters,
/// keeping newline/tab. This keeps injected tool/compiler output from moving
/// the cursor, clearing the screen, or skewing the box width math (visual_width
/// counts raw chars, so stray escape bytes misalign the panel). Display-only:
/// the raw bytes sent to the model are untouched.
/// Mark every case-insensitive occurrence of `terms` in `text` bold yellow,
/// returning to `base` style after each.  Left unmarked if lowercasing
/// changes the text's length (positions would not line up).
fn highlight_terms(text: &str, terms: &[String], base: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    if terms.is_empty() || lower.len() != chars.len() {
        return text.to_string();
    }
    let mut marked = vec![false; chars.len()];
    for term in terms {
        let t: Vec<char> = term.chars().collect();
        let mut i = 0;
        while !t.is_empty() && i + t.len() <= lower.len() {
            if lower[i..i + t.len()] == t[..] {
                marked[i..i + t.len()].iter_mut().for_each(|m| *m = true);
                i += t.len();
            } else {
                i += 1;
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    for (i, c) in chars.iter().enumerate() {
        if marked[i] && (i == 0 || !marked[i - 1]) {
            out.push_str(BOLD);
            out.push_str(YELLOW);
        }
        out.push(*c);
        if marked[i] && (i + 1 == chars.len() || !marked[i + 1]) {
            out.push_str(RESET);
            out.push_str(base);
        }
    }
    out
}

fn sanitize_display(s: &str) -> String {
    fn is_csi_final(c: char) -> bool {
        ('\u{40}'..='\u{7e}').contains(&c)
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            let u = c as u32;
            if c == '\n' || c == '\t' {
                out.push(c);
            } else if !(u < 0x20 || u == 0x7f) {
                out.push(c);
            }
            continue;
        }
        // c == ESC: skip the entire escape sequence.
        match chars.peek().copied() {
            // CSI: ESC [ parameter/private bytes then a final 0x40..0x7e byte.
            Some('[') => {
                chars.next();
                for cc in chars.by_ref() {
                    if is_csi_final(cc) {
                        break;
                    }
                }
            }
            // OSC/DCS/APC/PM/SOS run until ST (ESC \) or BEL (OSC).
            Some(']') | Some('P') | Some('_') | Some('^') | Some('X') => {
                chars.next();
                loop {
                    match chars.next() {
                        None | Some('\u{07}') => break,
                        Some('\u{1b}') => {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                        Some(_) => {}
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

fn wrap_line(line: &str, width: usize) -> Vec<String> {
    if line.is_empty() { return vec![String::new()]; }

    // Preserve ANSI sequences as zero-column tokens, but make wrapping
    // word-aware. The earlier ANSI fix wrapped one printable character at a
    // time, which kept borders flush but produced ugly `pro|jects` splits in
    // ordinary prose. Long unbroken tokens still split as a last resort.
    let mut out = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut pending_space = String::new();
    let mut word = String::new();
    let mut word_width = 0usize;
    let mut active_style = String::new();

    let append_long_word = |out: &mut Vec<String>, current: &mut String, current_width: &mut usize,
                                word: &str, active_style: &str| {
        for token in display_tokens(word) {
            if ansi_token(&token) { current.push_str(&token); continue; }
            let ch = token.chars().next().expect("printable token");
            let ch_width = char_width(ch);
            if *current_width > 0 && *current_width + ch_width > width {
                if !active_style.is_empty() { current.push_str(RESET); }
                out.push(current.trim_end().to_string());
                *current = active_style.to_string();
                *current_width = 0;
            }
            current.push_str(&token);
            *current_width += ch_width;
        }
    };
    let flush_word = |out: &mut Vec<String>, current: &mut String, current_width: &mut usize,
                          pending_space: &mut String, word: &mut String, word_width: &mut usize,
                          active_style: &str| {
        if word.is_empty() { return; }
        let space_width = visual_width(pending_space);
        if *current_width > 0 && *current_width + space_width + *word_width > width {
            if !active_style.is_empty() { current.push_str(RESET); }
            out.push(current.trim_end().to_string());
            *current = active_style.to_string();
            *current_width = 0;
            pending_space.clear();
        }
        if *word_width > width {
            if *current_width > 0 {
                if !active_style.is_empty() { current.push_str(RESET); }
                out.push(current.trim_end().to_string());
                *current = active_style.to_string();
                *current_width = 0;
            }
            append_long_word(out, current, current_width, word, active_style);
        } else {
            if *current_width > 0 && !pending_space.is_empty() {
                current.push_str(pending_space);
                *current_width += space_width;
            }
            current.push_str(word);
            *current_width += *word_width;
        }
        pending_space.clear();
        word.clear();
        *word_width = 0;
    };

    for token in display_tokens(line) {
        if ansi_token(&token) {
            // An escape belongs to the current word unless it follows a
            // boundary; in both cases it remains zero width and is retained.
            word.push_str(&token);
            if token.ends_with('m') {
                if token == "\x1b[0m" { active_style.clear(); }
                else { active_style.push_str(&token); }
            }
            continue;
        }
        let ch = token.chars().next().expect("printable token");
        if ch == '\t' || ch.is_whitespace() {
            flush_word(&mut out, &mut current, &mut current_width, &mut pending_space,
                       &mut word, &mut word_width, &active_style);
            if ch == '\t' {
                pending_space.push_str(&" ".repeat(4 - (current_width % 4)));
            } else {
                pending_space.push(ch);
            }
            continue;
        }
        word_width += char_width(ch);
        word.push_str(&token);
    }
    flush_word(&mut out, &mut current, &mut current_width, &mut pending_space,
               &mut word, &mut word_width, &active_style);

    if !current.is_empty() { out.push(current.trim_end().to_string()); }
    if out.is_empty() { out.push(String::new()); }
    out
}

fn print_box(title: &str, blocks: &[String], requested_width: Option<usize>) {
    let width = panel_width(requested_width);
    let inner = width.saturating_sub(4);
    let title_width = visual_width(title);

    if title.is_empty() {
        println!("╭{}╮", "─".repeat(width.saturating_sub(2)));
    } else {
        let dash_count = width.saturating_sub(title_width + 6);
        println!("╭─ {}  {}╮", title, "─".repeat(dash_count));
    }

    for block in blocks {
        for raw_line in block.lines() {
            for line in wrap_line(raw_line, inner) {
                println!("│ {} │", pad_to_width(&line, inner));
            }
        }
        if block.ends_with('\n') {
            println!("│ {} │", " ".repeat(inner));
        }
    }

    println!("╰{}╯", "─".repeat(width.saturating_sub(2)));
    // A sudo-provider callback writes its password request to stderr from the
    // tool thread. Explicitly flush stdout so the complete tool card is shown
    // before that prompt, even when stdout is block-buffered by the terminal.
    io::stdout().flush().ok();
}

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

fn truncate(text: &str, max_len: usize) -> String {
    let preview = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = preview.chars().count();
    if count <= max_len {
        preview
    } else {
        let keep = max_len.saturating_sub(3);
        format!("{}...", preview.chars().take(keep).collect::<String>())
    }
}

fn resolve_attachments(text: &str) -> (String, String, Vec<pengy_core::attachments::AttachmentRef>) {
    let re = regex::Regex::new(r"@(\S+)").unwrap();
    let mut resolved = text.to_string();
    let mut blocks = Vec::new();
    let mut images = Vec::new();

    for cap in re.captures_iter(text) {
        let raw = &cap[1];
        let path_str = raw.trim_end_matches(|c: char| ",;:.!?)]}".contains(c));
        if path_str.is_empty() {
            continue;
        }
        let path = Path::new(path_str);
        if path.exists() && path.is_file() {
            if path.extension().and_then(|e| e.to_str()).map(|e| matches!(e.to_ascii_lowercase().as_str(), "png"|"jpg"|"jpeg"|"gif"|"webp"|"bmp")).unwrap_or(false) {
                if let Ok(reference) = pengy_core::attachments::import_image(path, path.file_name().and_then(|n| n.to_str()).unwrap_or("image"), 4096, 4.5, 85) {
                    images.push(reference);
                    resolved = resolved.replacen(&cap[0], "", 1);
                }
            } else if let Ok(content_bytes) = std::fs::read(path) {
                // Attached text is paid for in context, so it is capped against
                // the model's context window and the cut is announced.
                let cfg = pengy_core::config::load_config();
                let budget = pengy_core::text_attach::budget_for_model(&cfg, "");
                let (content, note) = pengy_core::text_attach::read_text_attachment_bytes(&content_bytes, budget);
                blocks.push(format!(
                    "[File: {}]\n```\n{}{}\n```",
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(path_str),
                    content,
                    note
                ));
                resolved = resolved.replacen(&cap[0], "", 1);
            }
        }
    }

    (resolved.trim().to_string(), blocks.join("\n\n"), images)
}

fn uuid_v4() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn chrono_now() -> String {
    jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S").to_string()
}

// ── Markdown-to-terminal renderer ───────────────────────────────────

/// Redraw the live streaming region in place.
///
/// The cursor is saved once at the start of the reply region; each redraw
/// restores it and clears to the end of the screen, so the region can grow
/// without line accounting (and without touching what scrolled above it).
/// Settled markdown blocks render through the terminal markdown renderer;
/// the growing tail prints as plain text (the settled-block rule keeps a
/// half-typed construct from being shown formatted).
fn paint_live_stream(reasoning: &str, text: &str, live: &mut bool) {
    if !*live {
        print!("\x1b[s");
        *live = true;
    }
    print!("\x1b[u\x1b[J");
    if !reasoning.is_empty() && text.is_empty() {
        print!("{}{}{}\n", DIM, reasoning, RESET);
    }
    if !text.is_empty() {
        let cut = pengy_core::stream_markdown::stream_markdown_prefix(text);
        if cut > 0 {
            let rendered = render_markdown_terminal(&text[..cut]);
            print!("{}", rendered);
            if !rendered.ends_with('\n') {
                println!();
            }
        }
        print!("{}", &text[cut..]);
    }
    let _ = io::stdout().flush();
}

/// Erase the live region and forget its text (the caller re-renders finished
/// output itself — the final box, the preamble box — or prints a notice).
fn finish_live_stream(live: &mut bool, text: &mut String, reasoning: &mut String) {
    if *live {
        print!("\x1b[u\x1b[J");
        let _ = io::stdout().flush();
        *live = false;
    }
    text.clear();
    reasoning.clear();
}

fn render_markdown_terminal(text: &str) -> String {
    let mut out = String::new();
    let mut in_code_block = false;
    let mut in_list = false;
    let mut list_num = 0u32;
    let lines: Vec<&str> = text.lines().collect();

    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("```") {
            if in_code_block {
                in_code_block = false;
                out.push_str(&format!("{}{}\n", DIM, RESET));
            } else {
                if in_list {
                    out.push_str(&format!("{}\n", RESET));
                    in_list = false;
                }
                in_code_block = true;
                out.push_str(&format!("{}", DIM));
            }
            continue;
        }

        if in_code_block {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let trimmed = line.trim();

        if trimmed.is_empty() {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            if i + 1 < lines.len() && !lines[i + 1].trim().is_empty() {
                out.push('\n');
            }
            continue;
        }

        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            out.push_str(&format!(
                "{}{}{}\n",
                DIM,
                "─".repeat(terminal_width().min(60)),
                RESET
            ));
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("### ") {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            out.push_str(&format!("{}{}{}\n\n", BOLD, render_inline(rest), RESET));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("## ") {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            out.push_str(&format!("{}{}{}\n\n", BOLD, render_inline(rest), RESET));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            out.push_str(&format!("{}{}{}\n\n", BOLD, render_inline(rest), RESET));
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("> ") {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            out.push_str(&format!("  {}│{} {}\n", DIM, RESET, render_inline(rest)));
            continue;
        }
        if trimmed == ">" {
            if in_list {
                out.push_str(&format!("{}\n", RESET));
                in_list = false;
            }
            out.push_str(&format!("  {}│{}\n", DIM, RESET));
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            if !in_list {
                in_list = true;
            }
            out.push_str(&format!("  {}•{} {}\n", CYAN, RESET, render_inline(rest)));
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("1. ") {
            if !in_list {
                in_list = true;
                list_num = 0;
            }
            list_num += 1;
            out.push_str(&format!(
                "  {}{}.{} {}\n",
                CYAN,
                list_num,
                RESET,
                render_inline(rest)
            ));
            continue;
        }
        if let Some(dot_pos) = trimmed.find(". ") {
            let prefix = &trimmed[..dot_pos];
            if prefix.chars().all(|c| c.is_ascii_digit()) && !prefix.is_empty() {
                if !in_list {
                    in_list = true;
                    list_num = 0;
                }
                list_num += 1;
                let rest = &trimmed[dot_pos + 2..];
                out.push_str(&format!(
                    "  {}{}.{} {}\n",
                    CYAN,
                    list_num,
                    RESET,
                    render_inline(rest)
                ));
                continue;
            }
        }

        if in_list {
            out.push_str(&format!("{}\n", RESET));
            in_list = false;
        }
        out.push_str(&render_inline(trimmed));
        out.push('\n');
    }

    if in_code_block {
        out.push_str(&format!("{}\n", RESET));
    }
    if in_list {
        out.push_str(&format!("{}\n", RESET));
    }

    out.trim_end_matches('\n').to_string() + "\n"
}

fn render_inline(text: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        if chars[i] == '`' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '`') {
                let code: String = chars[i + 1..i + 1 + end].iter().collect();
                result.push_str(&format!("{}{}{}{}{}", DIM, CYAN, code, RESET, RESET));
                i += end + 2;
                continue;
            }
        }

        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) = find_double(&chars, i + 2, '*') {
                let inner: String = chars[i + 2..end].iter().collect();
                result.push_str(&format!("{}{}{}", BOLD, render_inline(&inner), RESET));
                i = end + 2;
                continue;
            }
        }

        if chars[i] == '*' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '*') {
                let inner: String = chars[i + 1..i + 1 + end].iter().collect();
                result.push_str(&format!(
                    "{}\x1b[3m{}{}",
                    RESET,
                    render_inline(&inner),
                    RESET
                ));
                i += end + 2;
                continue;
            }
        }

        if chars[i] == '[' {
            if let Some(bracket_end) = chars[i + 1..].iter().position(|&c| c == ']') {
                let after = i + 1 + bracket_end + 1;
                if after < chars.len() && chars[after] == '(' {
                    if let Some(paren_end) = chars[after + 1..].iter().position(|&c| c == ')') {
                        let link_text: String = chars[i + 1..i + 1 + bracket_end].iter().collect();
                        let url: String = chars[after + 1..after + 1 + paren_end].iter().collect();
                        result.push_str(&format!("{}{}{} ({})", CYAN, link_text, RESET, url));
                        i = after + 1 + paren_end + 1;
                        continue;
                    }
                }
            }
        }

        result.push(chars[i]);
        i += 1;
    }

    result
}

fn find_double(chars: &[char], from: usize, ch: char) -> Option<usize> {
    let mut i = from;
    while i + 1 < chars.len() {
        if chars[i] == ch && chars[i + 1] == ch {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{pad_to_width, parse_question_input, render_markdown_terminal, sanitize_display, visual_width, wrap_line, QuestionInput};

    #[test]
    fn strips_csi_color_codes() {
        assert_eq!(sanitize_display("\x1b[31mred\x1b[0m"), "red");
    }

    #[test]
    fn csi_sgr_is_one_zero_width_display_token() {
        // ESC [ is an introducer, not a complete sequence. A split here used
        // to print `1m` / `36m` into assistant panels and let styling absorb
        // following box-drawing characters.
        let styled = "\x1b[1;36mcyan bold\x1b[0m";
        assert_eq!(visual_width(styled), visual_width("cyan bold"));
        assert_eq!(wrap_line(styled, 80), vec![styled]);
    }

    #[test]
    fn styled_markdown_wraps_without_leaking_sgr_parameters() {
        let styled = "\x1b[36m•\x1b[0m \x1b[1mMost interesting:\x1b[0m Pengy";
        let rendered = wrap_line(styled, 24).join("\n");
        assert!(rendered.contains("\x1b[1mMost interesting:"));
        assert!(!rendered.contains("\x1b[1m\x1b[0mMost"));
        for line in wrap_line(styled, 24) {
            assert!(visual_width(&line) <= 24, "line was {line:?}");
        }
    }

    #[test]
    fn rendered_markdown_stays_box_safe_with_bold_lists_and_quotes() {
        let markdown = "**Potentially—but not proven.**\n\n> \"A quoted claim.\"\n\n- **Most interesting:** Pengy\n- BotTalk and BotSkills";
        let rendered = render_markdown_terminal(markdown);
        // The actual renderer emits ANSI, then wrap_line must retain complete
        // escapes. No bare SGR final byte may be visible beside model text.
        for raw in rendered.lines() {
            for line in wrap_line(raw, 72) {
                assert!(visual_width(&line) <= 72, "line was {line:?}");
                // `mMost` is valid inside the full `ESC[1mMost` token, but
                // must disappear once full ANSI controls are removed. If the
                // tokenizer splits CSI at ESC[, sanitize_display leaves the
                // bare `m` behind and this assertion fails.
                let visible = sanitize_display(&line);
                assert!(!visible.contains("mMost") && !visible.contains("mBotTalk"),
                        "leaked ANSI final in {line:?} -> {visible:?}");
            }
        }
    }

    #[test]
    fn strips_other_control_chars_but_keeps_newline_tab() {
        // C0 control bytes (other than \n, \t) and DEL are dropped.
        assert_eq!(sanitize_display("a\x00b\x07c\x1fd"), "abcd");
        assert_eq!(sanitize_display("line1\nline2\tend"), "line1\nline2\tend");
    }

    #[test]
    fn leaves_plain_text_alone() {
        let s = "FAIL: [tests/test_mediainfo.cpp(125)] did not parse";
        assert_eq!(sanitize_display(s), s);
    }

    #[test]
    fn keeps_emoji_and_multibyte() {
        // Emoji (surrogate/full-width) must pass through untouched.
        assert_eq!(sanitize_display("🔧 Tool 🐧"), "🔧 Tool 🐧");
        assert_eq!(sanitize_display("line\n☀️ done"), "line\n☀️ done");
    }

    #[test]
    fn strips_osc_title_sequence() {
        // OSC sets a window title; it must be dropped, not echoed to the tty.
        assert_eq!(sanitize_display("a\x1b]0;evil-title\x07b"), "ab");
    }

    #[test]
    fn strips_multiple_consecutive_escapes() {
        assert_eq!(sanitize_display("\x1b[1m\x1b[35mhi\x1b[0m"), "hi");
    }

    #[test]
    fn ansi_markdown_does_not_shift_panel_right_edge() {
        // render_markdown_terminal emits SGR sequences around inline Markdown.
        // They consume bytes but zero terminal columns, and must not affect
        // wrapping or the padding used before a panel's right border.
        let styled = "\x1b[1mA bold response with enough words to wrap cleanly\x1b[0m";
        let lines = wrap_line(styled, 20);
        assert!(lines.len() > 1);
        for line in lines {
            assert!(visual_width(&line) <= 20, "line was {line:?}");
            assert_eq!(visual_width(&pad_to_width(&line, 20)), 20);
        }
    }

    #[test]
    fn tabs_expand_to_a_stable_box_width() {
        for line in wrap_line("one\ttwo\tthree", 12) {
            assert!(visual_width(&line) <= 12);
            assert_eq!(visual_width(&pad_to_width(&line, 12)), 12);
        }
    }

    #[test]
    fn wrapping_at_panel_width_never_needs_terminal_soft_wrap() {
        // If every rendered content line plus its `│ ` / ` │` framing is at
        // most the panel width, a terminal with that exact PTY width cannot
        // wrap the right edge onto a second physical row.
        let panel_width = 80;
        let inner = panel_width - 4;
        let content = "A detailed response should wrap at spaces before the right border.";
        for line in wrap_line(content, inner) {
            assert!(visual_width(&line) + 4 <= panel_width, "line was {line:?}");
        }
    }

    #[test]
    fn ordinary_prose_wraps_at_words_not_mid_word() {
        let lines = wrap_line("the foundation layer emerging underneath projects", 20);
        assert_eq!(lines, vec!["the foundation layer", "emerging underneath", "projects"]);
        assert!(lines.iter().all(|line| !line.ends_with("pro") && !line.starts_with("jects")));
    }

    #[test]
    fn emoji_and_joined_emoji_keep_panel_edges_aligned() {
        let emoji = "✨ Great work! 👨\u{200d}💻 🚀 ☕\u{fe0f} 🇨🇦 1\u{fe0f}\u{20e3} ❤️";
        for line in wrap_line(emoji, 16) {
            assert!(visual_width(&line) <= 16, "line was {line:?}");
            assert_eq!(visual_width(&pad_to_width(&line, 16)), 16);
        }
    }

    // ── The invocation contract (spec.md, "Invocation: where the prompt comes
    // from") ─────────────────────────────────────────────────────
    //
    // plan_invocation is pure so every row of the table is a test without a
    // terminal, a pipe or a model. The Python edition drives the same table
    // end-to-end (tests/test_cli_invocation.py); this is the edition that cannot
    // stand up a stub endpoint cheaply, so it pins the decision and leaves the
    // IO to one thin function each.
    use super::{ephemeral_chat, plan_invocation, Mode, StdinKind};

    fn plan(
        args: &[&str],
        new: bool,
        cont: bool,
        interactive: bool,
        no_save: bool,
        kind: StdinKind,
        piped: Option<&str>,
    ) -> Result<super::Plan, String> {
        plan_invocation(args, new, cont, interactive, no_save, kind, piped.map(|s| s.to_string()))
    }

    #[test]
    fn a_terminal_with_no_prompt_is_the_repl() {
        let p = plan(&[], false, false, false, false, StdinKind::Terminal, None).unwrap();
        assert_eq!(p.mode, Mode::Repl);
        assert_eq!(p.prompt, None);
        assert!(!p.piped && !p.no_save && !p.fresh && !p.resume);
    }

    #[test]
    fn a_piped_prompt_is_one_ephemeral_turn() {
        let p = plan(&[], false, false, false, false, StdinKind::Prompt, Some("a\nb\nc")).unwrap();
        assert_eq!(p.mode, Mode::SingleShot);
        // The whole pipe, not a line at a time.
        assert_eq!(p.prompt.as_deref(), Some("a\nb\nc"));
        assert!(p.piped, "the prompt came from stdin");
        // Ephemeral by default: nothing is loaded and nothing is saved.
        assert!(p.no_save);
    }

    #[test]
    fn an_empty_pipe_is_an_error() {
        let err = plan(&[], false, false, false, false, StdinKind::Prompt, Some("")).unwrap_err();
        assert_eq!(err, "no prompt given on argv or stdin");
    }

    #[test]
    fn devnull_never_opens_the_repl() {
        // The cron case: a unit that forgot its prompt used to inherit a session.
        let err = plan(&[], false, false, false, false, StdinKind::Nothing, None).unwrap_err();
        assert_eq!(err, "no prompt given on argv or stdin");
    }

    #[test]
    fn an_argv_prompt_under_devnull_keeps_its_history() {
        // Ephemeral keys on where the prompt came from, not on "stdin is not a tty".
        let p = plan(&["hello"], false, false, false, false, StdinKind::Nothing, None).unwrap();
        assert_eq!(p.mode, Mode::SingleShot);
        assert_eq!(p.prompt.as_deref(), Some("hello"));
        assert!(!p.piped);
        assert!(!p.no_save, "an argv prompt still records history");
    }

    #[test]
    fn an_argv_prompt_wins_over_a_pipe() {
        let p = plan(&["hello"], false, false, false, false, StdinKind::Prompt, Some("ignored")).unwrap();
        assert_eq!(p.prompt.as_deref(), Some("hello"));
        assert!(!p.piped);
        assert!(!p.no_save);
    }

    #[test]
    fn continue_is_the_only_way_a_pipe_resumes() {
        let p = plan(&[], false, true, false, false, StdinKind::Prompt, Some("and then?")).unwrap();
        assert!(p.resume);
        // The prompt did arrive on stdin -- that is what `piped` records -- but
        // an explicit -c overrides what it would otherwise imply.
        assert!(p.piped);
        assert!(!p.no_save, "an explicit flag beats the piped default");
    }

    #[test]
    fn continue_with_no_save_reads_without_writing() {
        let p = plan(&[], false, true, false, true, StdinKind::Prompt, Some("and then?")).unwrap();
        assert!(p.resume && p.no_save);
    }

    #[test]
    fn new_wins_over_the_piped_default_and_persists() {
        let p = plan(&[], true, false, false, false, StdinKind::Prompt, Some("hello")).unwrap();
        assert!(p.fresh);
        assert!(!p.no_save);
    }

    #[test]
    fn new_and_continue_together_are_a_usage_error() {
        let err = plan(&[], true, true, false, false, StdinKind::Nothing, None).unwrap_err();
        assert_eq!(err, "--new and --continue cannot be combined");
    }

    #[test]
    fn no_save_on_a_terminal_is_the_repl_with_nothing_loaded_or_saved() {
        let p = plan(&[], false, false, false, true, StdinKind::Terminal, None).unwrap();
        assert_eq!(p.mode, Mode::Repl);
        assert!(p.no_save);
        // new() turns that into "do not resume" unless --continue was given.
        assert!(p.no_save && !p.resume);
    }

    #[test]
    fn interactive_forces_the_repl_without_reading_stdin() {
        let p = plan(&[], false, false, true, false, StdinKind::Prompt, Some("ignored")).unwrap();
        assert_eq!(p.mode, Mode::Repl);
        assert_eq!(p.prompt, None);
        assert!(!p.piped, "nothing was taken from stdin");
        assert!(!p.no_save);
    }

    #[test]
    fn interactive_runs_an_argv_prompt_as_the_first_line() {
        let p = plan(&["hello"], false, false, true, false, StdinKind::Nothing, None).unwrap();
        assert_eq!(p.mode, Mode::Repl);
        assert_eq!(p.prompt.as_deref(), Some("hello"));
    }

    #[test]
    fn an_ephemeral_chat_lives_only_in_memory() {
        let chat = ephemeral_chat("New Chat");
        assert!(!chat.id.is_empty());
        assert_eq!(chat.title, "New Chat");
        assert!(chat.messages.is_empty());
    }

    #[test]
    fn question_input_accepts_numbers_free_text_and_cancel() {
        assert_eq!(parse_question_input("1", 2), QuestionInput::Choice(1));
        assert_eq!(parse_question_input(" 2\n", 2), QuestionInput::Choice(2));
        assert_eq!(parse_question_input("3", 2), QuestionInput::OutOfRange);
        assert_eq!(parse_question_input("0", 2), QuestionInput::OutOfRange);
        assert_eq!(parse_question_input("", 2), QuestionInput::Blank);
        assert_eq!(parse_question_input("  \n", 2), QuestionInput::Blank);
        assert_eq!(parse_question_input("c", 2), QuestionInput::Cancel);
        assert_eq!(parse_question_input("C\n", 2), QuestionInput::Cancel);
        assert_eq!(
            parse_question_input("  custom answer  ", 2),
            QuestionInput::FreeText("custom answer".into())
        );
        assert_eq!(
            parse_question_input("custom", 0),
            QuestionInput::FreeText("custom".into())
        );
    }
}
