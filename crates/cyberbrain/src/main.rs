//! Cyberbrain: cited, trust-tiered, local-first memory for AI coding agents.
//!
//! Original work, copyright 2026 Krynex Labs, licensed FSL-1.1-ALv2.
//! See `docs/SPEC.md` §0 for the clean-room boundary this project is built under.
//!
//! This file is dispatch. Every command is a thin adapter over [`app::App`]; the wiring of
//! the six crates lives in `app.rs` and nowhere else.

mod agentguard;
mod app;
mod audit_anchor;
mod audit_bridge;
mod backup;
mod canary;
mod cli;
mod daemon;
#[cfg(feature = "documents")]
mod documents;
mod expiry;
mod hook;
mod hostload;
mod hub;
mod identity;
mod import;
mod install;
mod lineage;
mod mcp;
mod render;
mod serve;
mod terminal;
mod transcript;
mod usage;
mod worktree;
mod writers;

use app::{
    App, AuditView, InvalidateRequest, RecallRequest, ScanOptions, WriteOutcome, WriteRequest,
};
use clap::Parser;
use cli::{Cli, Command, ExportFormat, PolicyCommand};
use cyberbrain_core::{Error, Result, Ring};
use cyberbrain_policy::{Actor, AuditFilter};
use serde::Serialize;
use std::io::{Read, Write};

/// How the command wants its output.
#[derive(Clone, Copy)]
struct Out {
    json: bool,
    quiet: bool,
}

impl Out {
    fn emit<T: Serialize>(self, value: &T, human: impl FnOnce(&T) -> String) -> Result<()> {
        if self.quiet {
            return Ok(());
        }
        let text = if self.json {
            serde_json::to_string_pretty(value)
                .map_err(|e| Error::Index(format!("report does not serialise: {e}")))?
        } else {
            human(value)
        };
        self.print(&text);
        Ok(())
    }

    /// Text that is already what `emit` would have made of a value (the daemon's answer).
    fn print(self, text: &str) {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(text.as_bytes());
        if !text.ends_with('\n') {
            let _ = stdout.write_all(b"\n");
        }
    }
}

/// SPEC §8.1: one failure taxonomy, three front ends. Delegates to the core, where the
/// names live beside the exit codes; kept as a crate-local alias so `serve` and `mcp` do
/// not each reach for a different spelling of the same thing.
fn error_code(e: &Error) -> &'static str {
    e.code()
}

fn report_error(e: &Error, json: bool) {
    eprintln!("{}", error_text(e, json));
}

/// The line `report_error` prints, so the daemon can hand back the same one.
fn error_text(e: &Error, json: bool) -> String {
    let code = e.exit_code();
    if json {
        serde_json::json!({
            "error": { "code": error_code(e), "message": e.to_string(), "exit_code": code }
        })
        .to_string()
    } else {
        let prefix = if code == 3 { "refused" } else { "error" };
        format!("cyberbrain: {prefix}: {e}")
    }
}

/// How the CLI shows a write's outcome; shared with the daemon.
fn render_write(o: &WriteOutcome) -> String {
    match o {
        WriteOutcome::Written(w) => render::written(w),
        WriteOutcome::Held { rendered, .. } => format!(
            "{rendered}Nothing was written. Re-run with --force to write it flagged, \
             or edit the body.\n"
        ),
        WriteOutcome::Conflict {
            name,
            current_updated,
        } => {
            format!("{name} changed at {current_updated} since it was read; nothing was written\n")
        }
        WriteOutcome::Quarantined(r) => format!(
            "Marked trust:untrusted and written by an agent: it waits for a person in \
             proposals/ instead of becoming a note.\n{}",
            render::proposed(r)
        ),
    }
}

/// The exit a write's outcome means: 0, 3 for a hold, an error for a conflict.
fn write_exit(o: &WriteOutcome) -> Result<i32> {
    match o {
        WriteOutcome::Written(_) | WriteOutcome::Quarantined(_) => Ok(0),
        WriteOutcome::Held { .. } => Ok(3),
        WriteOutcome::Conflict { .. } => Err(Error::StoreIntegrity(
            "the note changed since it was read".into(),
        )),
    }
}

/// Ask for the note's name before an erasure at a terminal (F10). True when it was typed.
fn confirm_forget(
    input: &mut dyn std::io::BufRead,
    out: &mut dyn std::io::Write,
    shown: &str,
    name: &str,
) -> bool {
    let _ = write!(
        out,
        "Forget {shown} for good? This cannot be undone.\nType the name to confirm: "
    );
    let _ = out.flush();
    let mut line = String::new();
    if input.read_line(&mut line).is_err() {
        return false;
    }
    line.trim() == name
}

/// The hub credential for `--as` (N10, review 2026-11-19). `--as -` reads it from the first
/// line of stdin; given literally on the command line it works as before but says that it is
/// readable in the process list and the shell history. `CYBERBRAIN_HUB_PRINCIPAL_TOKEN` is
/// the quiet way, and the one clap fills `--as` from when the option is absent.
fn credential(given: Option<&str>) -> Result<Option<String>> {
    let argv: Vec<String> = std::env::args().collect();
    credential_from(given, &argv, &mut std::io::stdin().lock())
}

fn credential_from(
    given: Option<&str>,
    argv: &[String],
    stdin: &mut dyn std::io::BufRead,
) -> Result<Option<String>> {
    let Some(given) = given else {
        return Ok(None);
    };
    if given == "-" {
        let mut line = String::new();
        stdin
            .read_line(&mut line)
            .map_err(|e| Error::Config(format!("cannot read the credential from stdin: {e}")))?;
        let t = line.trim().to_string();
        if t.is_empty() {
            return Err(Error::Config("--as -: stdin held no credential".into()));
        }
        return Ok(Some(t));
    }
    if argv
        .iter()
        .any(|a| a == given || a == &format!("--as={given}"))
    {
        eprintln!(
            "cyberbrain: the credential given with --as is readable in the process list and \
             your shell history; use `--as -` (stdin) or CYBERBRAIN_HUB_PRINCIPAL_TOKEN"
        );
    }
    Ok(Some(given.to_string()))
}

/// A backup holds every note of every bereich and, when asked, the signing key; a restore
/// starts a log. Neither is an agent's to do.
fn only_the_operator(what: &str) -> Result<()> {
    match cli_actor() {
        Actor::Agent(_) => Err(Error::Config(format!(
            "`{what}` is for the person who runs this store, not for an agent; run it at your \
             own terminal"
        ))),
        _ => Ok(()),
    }
}

/// Who is at this command line: the operator, or an agent running it through its shell?
///
/// 2026-09-25: every CLI command opened the store as `Actor::Operator`. An agent that ran
/// `cyberbrain write --ring 0` through Bash therefore passed the ring-owner check that 0.6.1
/// put into `App::write`, and the audit log recorded it as the operator — 3,437 of 4,062 rows
/// in one store said "operator", most of them agents. Claude Code sets `CLAUDECODE=1` for the
/// commands it runs; `CYBERBRAIN_AGENT=<name>` lets any other harness say the same.
///
/// This is attribution and a guard against the ordinary course of work, not a boundary
/// against an agent that sets out to lie: it controls its own environment. Unsetting the
/// variable next to a `cyberbrain` call is what the pre-tool-use hook refuses for Bash.
fn cli_actor() -> Actor {
    // The environment first; then, on Linux, the processes that started this one, because an
    // agent can drop the marker from its own environment but not from its ancestors' (F1,
    // audit 2026-11-04; `lineage.rs` says what that does not cover).
    agent_from_env(|k| std::env::var(k).ok())
        .or_else(lineage::agent_above_self)
        .unwrap_or(Actor::Operator)
}

fn agent_from_env(var: impl Fn(&str) -> Option<String>) -> Option<Actor> {
    let set = |k: &str| {
        var(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    if set("CLAUDECODE").is_some() {
        // A prefix of the session id is enough to find the session again; the whole id
        // would put a resumable handle into every audit row.
        let session: String = set("CLAUDE_CODE_SESSION_ID")
            .unwrap_or_default()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        return Some(Actor::Agent(if session.is_empty() {
            "claude-code".to_string()
        } else {
            format!("claude-code:{session}")
        }));
    }
    // 2026-11-28 (Prüfung Codex rust-v0.172.0, Gemini CLI v0.71.1): beide setzen eigene Marker für die
    // Befehle, die sie ausführen. Vorher galt ein Codex- oder Gemini-Agent hier als Operator und bestand die
    // Ring-0/1-Prüfung. Codex: CODEX_THREAD_ID/CODEX_SESSION_ID (codex-rs/core/src/exec_env.rs), Gemini:
    // GEMINI_CLI=1 (docs/tools/shell.md).
    let kurz = |v: String| -> String {
        v.chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect()
    };
    if let Some(id) = set("CODEX_THREAD_ID").or_else(|| set("CODEX_SESSION_ID")) {
        let id = kurz(id);
        return Some(Actor::Agent(if id.is_empty() {
            "codex".to_string()
        } else {
            format!("codex:{id}")
        }));
    }
    if set("GEMINI_CLI").is_some() {
        return Some(Actor::Agent("gemini-cli".to_string()));
    }
    set("CYBERBRAIN_AGENT").map(|n| {
        Actor::Agent(
            n.chars()
                .filter(|c| c.is_ascii_alphanumeric() || "-_.:".contains(*c))
                .take(64)
                .collect(),
        )
    })
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::Index(format!("cannot start the async runtime: {e}")))
}

/// Store a note the way `write` does: through the daemon when one runs, else here. A write
/// embeds its note, which costs the same model load a recall does; the daemon has it loaded
/// (`daemon.rs`). Unlike a recall, a write that reached the daemon is never repeated here:
/// `daemon::write` says whether it did.
fn write_note(app: &App, out: Out, req: WriteRequest) -> Result<i32> {
    match daemon::write(app.root(), &cli_actor(), &req, out.json)? {
        daemon::Answer::Done {
            stdout,
            stderr,
            code,
        } => {
            if let Some(text) = stdout.filter(|_| !out.quiet) {
                out.print(&text);
            }
            if let Some(line) = stderr {
                eprintln!("{line}");
            }
            Ok(code)
        }
        daemon::Answer::Local => {
            let outcome = app.write(req)?;
            out.emit(&outcome, render_write)?;
            write_exit(&outcome)
        }
    }
}

/// A `write --anchor` or `anchor` path as typed: relative to where the command runs, when
/// that names a file, so `cd src && cyberbrain anchor n lib.rs` means the file beside you.
/// Otherwise left as given, relative to the project. Made absolute here because a write may
/// be carried out by the daemon, whose working directory is not this one.
fn anchor_from_cwd(spec: &str) -> String {
    let (path, lines) = cyberbrain_core::anchor::split_spec(spec);
    let p = std::path::Path::new(path);
    if p.is_absolute() {
        return spec.to_string();
    }
    match std::env::current_dir().map(|d| d.join(p)) {
        Ok(abs) if abs.exists() => match lines {
            Some(l) => format!("{}:{l}", abs.display()),
            None => abs.display().to_string(),
        },
        _ => spec.to_string(),
    }
}

/// The person at the terminal reads what they sign and types its name.
///
/// A sign-off says a person checked the content, so it needs a person: stdin and stderr must
/// be a terminal, which an agent's shell is not, and the name has to be typed, not passed.
/// `--yes` does not exist on purpose. The actor check (`App::may_sign_off`) ran before this.
fn confirm_signoff(app: &App, name: &str, by: &str, withdraw: bool) -> Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(Error::PolicyRefusal {
            profile: "signoff".into(),
            reason: concat!(
                "a sign-off is typed by a person at a terminal; this command has no ",
                "terminal (stdin or stderr is redirected). Run it in your own shell"
            )
            .into(),
        });
    }
    let note = app.store().read(name)?;
    let mut err = std::io::stderr().lock();
    let _ = writeln!(
        err,
        "{} {} (ring {}, updated {})\n",
        if withdraw {
            "Withdraw your sign-off on"
        } else {
            "Sign off"
        },
        note.front.name,
        note.front.ring.as_u8(),
        &note.front.updated.to_string()[..10]
    );
    if !withdraw {
        const SHOWN: usize = 40;
        let lines: Vec<&str> = note.body.lines().collect();
        for l in lines.iter().take(SHOWN) {
            let _ = writeln!(err, "  | {l}");
        }
        if lines.len() > SHOWN {
            let _ = writeln!(
                err,
                "  | … {} more lines; read the whole note before signing: {}",
                lines.len() - SHOWN,
                cyberbrain_core::Slash(&note.path)
            );
        }
        for d in app.note_drift(&note) {
            let _ = writeln!(
                err,
                "\n  note: {} changed since {}; check it against the code as it is now",
                d.path,
                &d.since.to_string()[..10]
            );
        }
    }
    let _ = write!(
        err,
        "\nSigned as {by}. Type the note's name to confirm, anything else to stop: "
    );
    let _ = err.flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| Error::Io {
            path: "stdin".into(),
            source: e,
        })?;
    if line.trim() != note.front.name {
        return Err(Error::Config("not confirmed; nothing recorded".into()));
    }
    Ok(())
}

/// The label for the multipart part. whisper-server decodes by content, so a wrong guess
/// costs nothing; it only keeps the server's log readable.
fn audio_mime(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("wav") => "audio/wav",
        Some("mp3") => "audio/mpeg",
        Some("m4a" | "mp4" | "aac") => "audio/mp4",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("webm") => "audio/webm",
        Some("flac") => "audio/flac",
        _ => "application/octet-stream",
    }
}

/// `transcript-<file stem>-<date>`, made valid the way an import makes names valid.
fn transcript_name(path: &std::path::Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let day = jiff::ZonedDateTime::now().date();
    let base = import::slug::slugify(&format!("transcript {stem} {day}"));
    let name: String = base.chars().take(80).collect();
    name.trim_end_matches('-').to_string()
}

/// The note: one line saying where the text came from, then the text. With `segments`,
/// one paragraph per stretch of speech, each with its place in the recording, so a
/// sentence can be found again in the audio.
fn transcript_body(
    t: &cyberbrain_llm::Transcript,
    file_name: &str,
    segments: bool,
    header: bool,
) -> String {
    fn clock(s: f64) -> String {
        let s = s.max(0.0).round() as u64;
        if s >= 3600 {
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            format!("{}:{:02}", s / 60, s % 60)
        }
    }
    let mut out = String::new();
    if header {
        let length = t
            .duration_s
            .map(|d| format!(" · {}", clock(d)))
            .unwrap_or_default();
        out.push_str(&format!(
            "*Transcribed locally from `{file_name}`{length} · whisper {} · {}*\n\n",
            t.model,
            jiff::ZonedDateTime::now().date()
        ));
    }
    if segments && !t.segments.is_empty() {
        let lines: Vec<String> = t
            .segments
            .iter()
            .filter(|s| !s.text.is_empty())
            .map(|s| format!("[{}] {}", clock(s.start), s.text))
            .collect();
        out.push_str(&lines.join("\n\n"));
    } else {
        out.push_str(&t.text);
    }
    out
}

fn read_stdin() -> Result<String> {
    let mut s = String::new();
    std::io::stdin()
        .read_to_string(&mut s)
        .map_err(|e| Error::Io {
            path: "<stdin>".into(),
            source: e,
        })?;
    Ok(s)
}

/// The stack this program runs on, chosen rather than inherited.
///
/// The main thread's stack size is fixed by the linker and differs by platform: 8 MB on the
/// Linux this is developed on, 1 MB on Windows. Building the command tree is recursive, and
/// in a debug build — no inlining, every frame its full size — it is deep enough that 1 MB
/// is not enough. `cyberbrain --version` aborted with "thread 'main' has overflowed its
/// stack" before it had parsed anything.
///
/// The release build fits, which is the worst shape this bug could have: the build that
/// overflows is the one the tests run, so the Windows half of the test suite stopped running
/// while the shipped binary was fine. Sixteen megabytes is not a measurement of what is
/// needed; it is far enough above it that the next few subcommands do not bring this back.
const STACK_BYTES: usize = 16 * 1024 * 1024;

/// One malloc arena, unless the operator set `MALLOC_ARENA_MAX` themselves.
///
/// Loading the tokenizer makes some half a million small allocations. glibc spreads them over
/// one arena per thread that touches the heap, and the model loads on another thread than the
/// one that started: measured 2026-09-29 on the orderflow store, a cold `recall` took 1.48 s
/// at 668 MB and 1.16 s at 570 MB with a single arena (mean of five, release build). Set
/// before any thread exists, which is the only time it is safe to change.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn one_malloc_arena() {
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: mallopt only adjusts allocator parameters; called before any other thread.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, 1);
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn one_malloc_arena() {}

fn main() {
    one_malloc_arena();
    // Named, because a stack overflow names the thread and "cyberbrain" is a better thing to
    // read in that message than "unnamed".
    let worker = std::thread::Builder::new()
        .name("cyberbrain".to_string())
        .stack_size(STACK_BYTES)
        .spawn(real_main);
    let code = match worker {
        Ok(h) => h.join().unwrap_or(2),
        // A machine that cannot spawn a thread has worse problems, and refusing to run at
        // all over it would be a worse answer than running on the stack we were given.
        Err(_) => real_main(),
    };
    std::process::exit(code);
}

fn real_main() -> i32 {
    // SPEC §8: 1 is a user error, 2 an internal one. clap exits 2 for a bad argument, the
    // usual convention for a usage error, and so `--ring 5` or `--stand kaputt` read as a
    // crash to every script that follows the spec (2026-09-29). Help and version still exit
    // 0; everything clap refuses is the user's to fix and exits 1.
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() { 1 } else { 0 };
        }
    };
    let out = Out {
        json: cli.json,
        quiet: cli.quiet,
    };
    match run(cli, out) {
        Ok(code) => code,
        Err(e) => {
            report_error(&e, out.json);
            e.exit_code()
        }
    }
}

/// Returns the exit code. `Ok(3)` is a policy decision that is not an error: the write was
/// held and printed, and the caller must answer.
fn run(cli: Cli, out: Out) -> Result<i32> {
    match cli.command {
        Command::Init { path, no_audit_key } => {
            let root = match path.or(cli.store) {
                Some(p) => p,
                None => std::env::current_dir()
                    .map_err(|e| Error::Io {
                        path: ".".into(),
                        source: e,
                    })?
                    .join(cyberbrain_core::config::DEFAULT_STORE_DIR),
            };
            let r = App::init_with(&root, &cli_actor(), !no_audit_key)?;
            out.emit(&r, render::init)?;
            return Ok(0);
        }
        Command::Restore { from, to } => {
            only_the_operator("restore")?;
            let to = match to.or(cli.store) {
                Some(p) => p,
                None => std::path::PathBuf::from(cyberbrain_core::config::DEFAULT_STORE_DIR),
            };
            let r = backup::restore(&from, &to)?;
            out.emit(&r, backup::render_restore)?;
            return Ok(0);
        }
        // SPEC §9.1: a hook never fails the harness. Until it is wired, it stands down
        // audibly on stderr and exits 0 with empty output, which is also what the Windows
        // CI job invoking it through cmd.exe requires.
        Command::Hook { event } => {
            hook::install_never_fail_guard();
            // Not `read_stdin()`: that returns an error on invalid UTF-8, and a hook that
            // errors on a malformed payload is a hook that failed the harness (SPEC §9.1).
            let mut raw = Vec::new();
            let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut raw);
            let stdin = String::from_utf8_lossy(&raw);
            // The session says which project it is in; that beats the directory this
            // process happens to have been started in. They agree today, and relying on
            // that would mean reading another project's memory the day they do not.
            let session_cwd = serde_json::from_str::<serde_json::Value>(&stdin)
                .ok()
                .and_then(|v| Some(std::path::PathBuf::from(v.get("cwd")?.as_str()?)));
            let opened = App::open_from(
                cli.store.as_deref(),
                session_cwd.as_deref(),
                Actor::Hook(hook::event_name(event).into()),
            );
            let out = hook::run_with(opened.as_ref().ok(), opened.as_ref().err(), event, &stdin);
            out.emit();
            // Always 0. An unreachable store, a malformed payload and an internal error are
            // all reported through stdout, never through the exit code.
            return Ok(out.exit_code);
        }

        Command::Guard => {
            hook::install_never_fail_guard();
            let mut raw = Vec::new();
            let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut raw);
            let out = hook::guard::run(&String::from_utf8_lossy(&raw));
            out.emit();
            return Ok(0);
        }

        Command::Serve {
            port,
            no_open,
            terminal,
            allow_resident_writes,
        } => {
            // Whoever starts it: an agent that runs `serve` is still an agent (2026-09-29;
            // this was `Actor::Operator` whoever it was).
            let app = App::open(cli.store.as_deref(), cli_actor())?;
            if !allow_resident_writes {
                app.refuse_resident_writes();
            }
            let app = std::sync::Arc::new(app);
            runtime()?.block_on(serve::serve(app, port, !no_open, terminal))?;
            return Ok(0);
        }
        Command::Daemon { idle_secs } => {
            let app = App::open(cli.store.as_deref(), Actor::System("daemon".into()))?;
            return daemon::serve(app, idle_secs);
        }
        Command::Mcp {
            http: Some(addr), ..
        } => {
            runtime()?.block_on(mcp::http::serve_http(cli.store.clone(), addr))?;
            return Ok(0);
        }
        Command::McpClient { command } => {
            match command {
                cli::McpClientCommand::Add { name, expires } => {
                    // N6 (2026-11-19): an agent issued itself a lasting bearer token for
                    // `mcp --http`, a way into the store that outlives its session.
                    if !matches!(cli_actor(), Actor::Operator | Actor::Cli) {
                        return Err(Error::PolicyRefusal {
                            profile: "mcp".into(),
                            reason: format!(
                                "a client token is a lasting way into the store, so the \
                                 operator issues it; {} is not the operator. Ask them to run \
                                 `cyberbrain mcp-client add {name}` in their own terminal",
                                cli_actor()
                            ),
                        });
                    }
                    let expires_at = expires
                        .as_deref()
                        .map(|e| expiry::parse(e, jiff::Timestamp::now()))
                        .transpose()?;
                    let token = mcp::clients::add(&name, expires_at.clone())?;
                    if let Some(at) = &expires_at {
                        println!("client {name} works until {at}.");
                    }
                    println!(
                        "client {name} registered. Its token, shown this once:\n\n  {token}\n\n\
                         Use it as `Authorization: Bearer <token>` against `mcp --http`. \
                         Requests run as agent:mcp:{name}; to treat everything it writes as \
                         from outside, add \"agent:mcp:{name}\" to [provenance] untrusted_clients."
                    );
                }
                cli::McpClientCommand::List => {
                    let now = jiff::Timestamp::now();
                    for c in mcp::clients::load() {
                        let until =
                            match (&c.expires_at, expiry::state(c.expires_at.as_deref(), now)) {
                                (None, _) => String::new(),
                                (Some(at), expiry::State::Expired) => format!("  expired {at}"),
                                (Some(at), expiry::State::Soon) => format!("  until {at} (soon)"),
                                (Some(at), _) => format!("  until {at}"),
                            };
                        println!("{}{until}", c.name);
                    }
                }
                cli::McpClientCommand::Remove { name } => {
                    if mcp::clients::remove(&name)? {
                        println!("client {name} removed");
                    } else {
                        return Err(Error::Config(format!("no client named {name}")));
                    }
                }
            }
            return Ok(0);
        }
        Command::Mcp { client, .. } => {
            let actor = match client.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
                Some(c) => Actor::Agent(format!(
                    "mcp:{}",
                    c.chars()
                        .filter(|ch| ch.is_ascii_alphanumeric() || "-_.:".contains(*ch))
                        .take(64)
                        .collect::<String>()
                )),
                None => Actor::Mcp,
            };
            let app = std::sync::Arc::new(App::open(cli.store.as_deref(), actor)?);
            runtime()?.block_on(mcp::serve_stdio(app))?;
            return Ok(0);
        }

        // A store is needed for its path, not its contents: the entry this writes names
        // the store so that a desktop client, which starts the process wherever it likes,
        // talks to this project and not to whichever one it lands in.
        Command::Install {
            ref client,
            ref project,
            ref name,
            undo,
            dry_run,
            compact_mod,
        } => {
            let project = match project {
                Some(p) => p.clone(),
                None => std::env::current_dir().map_err(|e| Error::Io {
                    path: ".".into(),
                    source: e,
                })?,
            };
            let store = match cli.store.as_deref() {
                Some(_) => app::discover_store(cli.store.as_deref())?,
                None => app::discover_store_from(Some(&project))?,
            };
            let opts = install::Options {
                clients: client.iter().copied().map(Into::into).collect(),
                project,
                store,
                name: name.clone(),
                undo,
                dry_run,
                compact_mod,
                env: install::Env::current(),
            };
            let r = install::run(&opts)?;
            out.emit(&r, render::install)?;
            return Ok(0);
        }

        // No store either: the hub keeps its own record of other machines' rows, and the
        // notes on this machine are none of its business.
        Command::Hub { ref command } => return run_hub(command, cli.store.as_deref(), out),

        // No store: the point of this one is that a person who was handed a file can check
        // it with nothing but the binary. Opening a store first would make it useless
        // exactly where it is needed.
        Command::VerifyExport {
            ref path,
            ref expect_key,
        } => {
            let text = std::fs::read_to_string(path).map_err(|e| Error::Io {
                path: path.clone(),
                source: e,
            })?;
            // One object is an erasure report; a bundle is one object per line and never
            // parses as a single one.
            let is_receipt = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("kind").and_then(|k| k.as_str()).map(str::to_owned))
                .is_some_and(|k| k == cyberbrain_policy::erasure::receipt::KIND);
            if is_receipt {
                use cyberbrain_policy::erasure::receipt;
                let checked = match expect_key {
                    Some(k) => receipt::verify_expecting(&text, k)?,
                    None => receipt::verify(&text)?,
                };
                out.emit(&checked, render::verify_receipt)?;
                return Ok(not_evidence_without_a_key(expect_key.is_some()));
            }
            let report = match expect_key {
                Some(k) => cyberbrain_policy::bundle::verify_expecting(&text, k)?,
                None => cyberbrain_policy::bundle::verify(&text)?,
            };
            out.emit(&report, render::verify_export)?;
            return Ok(not_evidence_without_a_key(expect_key.is_some()));
        }

        _ => {}
    }

    let app = App::open(cli.store.as_deref(), cli_actor())?;
    match cli.command {
        Command::Scan { full, dry_run } => {
            // A scan with something to embed loads the model, which the daemon already has
            // (`daemon.rs`); one with nothing to do is answered here in milliseconds. Like a
            // write, a scan that reached the daemon is never repeated here.
            if app.scan_has_work(full)? {
                match daemon::scan(app.root(), &cli_actor(), full, dry_run, out.json)? {
                    daemon::Answer::Done {
                        stdout,
                        stderr,
                        code,
                    } => {
                        if let Some(text) = stdout.filter(|_| !out.quiet) {
                            out.print(&text);
                        }
                        if let Some(line) = stderr {
                            eprintln!("{line}");
                        }
                        return Ok(code);
                    }
                    daemon::Answer::Local => {}
                }
            }
            let r = app.scan(ScanOptions { full, dry_run })?;
            out.emit(&r, render::scan)?;
        }
        Command::Recall {
            query,
            id,
            n,
            ring,
            bereich,
            stand,
            snapshots,
        } => {
            if let Some(id) = id {
                let r = app.recall_id(&id)?;
                out.emit(&r, render::expanded)?;
            } else {
                let query = query.ok_or_else(|| {
                    Error::Config("recall needs a query, or --id <citation>".into())
                })?;
                let ring = ring.map(Ring::try_from).transpose()?;
                let req = RecallRequest {
                    n: Some(n),
                    ring,
                    bereich,
                    at: stand,
                    snapshots,
                };
                // The resident daemon answers in milliseconds what takes this process over a
                // second to load for (`daemon.rs`); anything short of a clean answer lands here.
                if !out.quiet
                    && let Some(text) =
                        daemon::recall(app.root(), &cli_actor(), &query, &req, out.json)
                {
                    out.print(&text);
                    return Ok(0);
                }
                let r = runtime()?.block_on(app.recall(&query, &req))?;
                out.emit(&r, render::recall)?;
            }
        }
        Command::Find { symbol, limit } => {
            let r = app.find(&symbol, limit)?;
            out.emit(&r, render::find)?;
        }
        Command::Write {
            ring,
            kind,
            name,
            body,
            tags,
            bereich,
            retention,
            supersedes,
            valid_from,
            invalid_at,
            force,
            anchors,
            no_detect_anchors,
            evidence,
            evidence_checked,
            clear_evidence,
            dry_run,
        } => {
            let body = match body {
                Some(b) => b,
                None => read_stdin()?,
            };
            let anchors = crate::app::Anchoring {
                explicit: anchors.iter().map(|a| anchor_from_cwd(a)).collect(),
                detect: !no_detect_anchors,
            };
            let req = WriteRequest {
                ring: Ring::try_from(ring)?,
                kind: kind.into(),
                name,
                body,
                tags,
                bereich: bereich.clone().map(Some),
                retention: retention.clone().map(Some),
                force,
                choice: None,
                expected_updated: None,
                supersedes: (!supersedes.is_empty()).then_some(supersedes),
                valid_from: valid_from.map(Some),
                invalid_at: invalid_at.map(Some),
                arriving: None,
                dry_run,
                anchors,
                evidence: if clear_evidence {
                    crate::app::Evidencing::cleared()
                } else {
                    crate::app::Evidencing::given(evidence, evidence_checked)
                },
            };
            let code = write_note(&app, out, req)?;
            if code != 0 {
                return Ok(code);
            }
        }
        Command::Transcribe {
            file,
            ring,
            kind,
            name,
            tags,
            bereich,
            segments,
            print,
            force,
            dry_run,
        } => {
            let audio = std::fs::read(&file).map_err(|e| Error::Io {
                path: file.clone(),
                source: e,
            })?;
            let file_name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "audio".into());
            if !out.quiet && !out.json {
                eprintln!(
                    "transcribing {file_name} ({} MB) locally; on a CPU this takes about a quarter of the recording's length",
                    audio.len().div_ceil(1024 * 1024)
                );
            }
            let t = runtime()?.block_on(app.transcribe(&audio, &file_name, audio_mime(&file)))?;
            if print {
                if out.json {
                    out.emit(&t, |_| String::new())?;
                } else if !out.quiet {
                    out.print(&transcript_body(&t, &file_name, segments, false));
                }
                return Ok(0);
            }
            if t.text.is_empty() {
                return Err(Error::Config(format!(
                    "{file_name}: the server heard no speech; nothing written"
                )));
            }
            let name = match name {
                Some(n) => n,
                None => transcript_name(&file),
            };
            let req = WriteRequest {
                ring: Ring::try_from(ring)?,
                kind: kind.into(),
                name,
                body: transcript_body(&t, &file_name, segments, true),
                tags: if tags.iter().any(|t| t == "transcript") {
                    tags
                } else {
                    tags.into_iter().chain(["transcript".to_string()]).collect()
                },
                bereich: bereich.map(Some),
                retention: None,
                force,
                choice: None,
                expected_updated: None,
                supersedes: None,
                valid_from: None,
                invalid_at: None,
                arriving: None,
                dry_run,
                anchors: crate::app::Anchoring::default(),
                evidence: Default::default(),
            };
            let code = write_note(&app, out, req)?;
            if code != 0 {
                return Ok(code);
            }
        }
        Command::Propose {
            ring,
            kind,
            name,
            body,
            tags,
            bereich,
            retention,
            force,
            dry_run,
        } => {
            let who = identity::who(app.root())?;
            let body = match body {
                Some(b) => b,
                None => read_stdin()?,
            };
            let req = WriteRequest {
                ring: Ring::try_from(ring)?,
                kind: kind.into(),
                name,
                body,
                tags,
                bereich: bereich.clone().map(Some),
                retention: retention.clone().map(Some),
                force,
                choice: None,
                expected_updated: None,
                supersedes: None,
                valid_from: None,
                invalid_at: None,
                arriving: None,
                dry_run,
                anchors: crate::app::Anchoring::default(),
                evidence: Default::default(),
            };
            let outcome = app.propose(req, &who)?;
            out.emit(&outcome, |o| match o {
                app::Proposed::Written(r) => render::proposed(r),
                app::Proposed::Held { rendered, .. } => format!(
                    "{rendered}Nothing was proposed. Re-run with --force to propose it \
                     flagged, or edit the body.\n"
                ),
            })?;
            if matches!(outcome, app::Proposed::Held { .. }) {
                return Ok(3);
            }
        }

        Command::ProposeSession {
            transcript,
            latest,
            dry_run,
        } => {
            let path = match (transcript, latest) {
                (Some(p), _) => p,
                (None, true) => {
                    let home = std::env::var_os("HOME")
                        .or_else(|| std::env::var_os("USERPROFILE"))
                        .map(std::path::PathBuf::from)
                        .ok_or_else(|| {
                            Error::Config("no HOME to look for transcripts in".into())
                        })?;
                    let project = app.root().parent().unwrap_or(app.root()).to_path_buf();
                    transcript::latest(&home, &project).ok_or_else(|| {
                        Error::Config(format!(
                            "no transcript of {} under ~/.claude/projects/{}",
                            cyberbrain_core::Slash(&project),
                            transcript::project_key(&project)
                        ))
                    })?
                }
                (None, false) => {
                    return Err(Error::Config(
                        "say which session: --transcript <path> or --latest".into(),
                    ));
                }
            };
            let who = identity::who(app.root())?;
            let r = runtime()?.block_on(app.propose_session(&path, &who, dry_run))?;
            out.emit(&r, |r| {
                let mut t = format!("transcript: {}\n", r.transcript);
                if r.omitted_start {
                    t.push_str("the start of a long session was left out; the end was kept\n");
                }
                t.push_str(&match &r.proposed {
                    app::Proposed::Written(p) => render::proposed(p),
                    app::Proposed::Held { rendered, .. } => format!(
                        "{rendered}Nothing was proposed: the summary contains something that \
                         looks like personal data. Summarise by hand with `cyberbrain propose`.\n"
                    ),
                });
                t
            })?;
            if matches!(r.proposed, app::Proposed::Held { .. }) {
                return Ok(3);
            }
        }

        Command::Review {
            target,
            accept,
            reject,
            reason,
            force,
            from_agentguard,
            dry_run,
        } => {
            let Some(name) = target else {
                let waiting = app.proposals()?;
                out.emit(&waiting, |w| render::proposals(w))?;
                return Ok(0);
            };
            let accept = accept || from_agentguard;
            if accept == reject {
                return Err(Error::Config(
                    "say which: --accept or --reject. Listing what is waiting is \
                     `cyberbrain review` with no name"
                        .into(),
                ));
            }
            let req = app::ReviewRequest {
                name,
                accept,
                reason: reason.unwrap_or_default(),
                by: identity::who(app.root())?,
                force,
                from_agentguard,
                dry_run,
            };
            let r = app.review(req)?;
            out.emit(&r, render::reviewed)?;
        }

        Command::Invalidate {
            name,
            at,
            by,
            clear,
            dry_run,
        } => {
            let r = app.invalidate(InvalidateRequest {
                name,
                at,
                clear,
                by,
                dry_run,
            })?;
            out.emit(&r, render::invalidated)?;
        }
        Command::Anchor {
            name,
            files,
            remove,
            dry_run,
        } => {
            let r = app.anchor(crate::app::AnchorRequest {
                name,
                specs: files.iter().map(|f| anchor_from_cwd(f)).collect(),
                remove,
                dry_run,
            })?;
            out.emit(&r, render::anchored)?;
        }
        Command::Signoff {
            name,
            withdraw,
            dry_run,
        } => {
            // Asked first, so an agent hears no before anything is shown or asked.
            app.may_sign_off()?;
            let by = identity::who(app.root())?;
            confirm_signoff(&app, &name, &by, withdraw)?;
            let r = app.sign_off(&name, &by, withdraw, dry_run)?;
            out.emit(&r, render::signed_off)?;
        }
        Command::Canary { command } => {
            use cli::CanaryCommand;
            match command {
                CanaryCommand::Plant { kind, label, ring } => {
                    let ring = cyberbrain_core::Ring::try_from(ring)?;
                    let p = canary::plant(&app, kind, label.as_deref(), ring)?;
                    out.emit(&serde_json::json!(p), |v| {
                        format!(
                            "canary {} planted ({}, \"{}\") in note {} (ring {})\n\n\
                             The note is tagged `canary`. A use of its value anywhere but in \
                             that note is refused and recorded. `cyberbrain canary push` \
                             hands it to AgentGuard as well.\n",
                            v["fingerprint"].as_str().unwrap_or_default(),
                            v["kind"].as_str().unwrap_or_default(),
                            v["label"].as_str().unwrap_or_default(),
                            v["note"].as_str().unwrap_or_default(),
                            v["ring"]
                        )
                    })?;
                }
                CanaryCommand::List => {
                    let all = canary::list(&app)?;
                    out.emit(&serde_json::json!(all), |v| {
                        let rows = v.as_array().cloned().unwrap_or_default();
                        if rows.is_empty() {
                            return "no canaries; `cyberbrain canary plant` makes one\n".into();
                        }
                        let mut s = String::new();
                        for c in rows {
                            s.push_str(&format!(
                                "{}  {:<9} {:<24} {:<40} hits {}{}\n",
                                c["fingerprint"].as_str().unwrap_or_default(),
                                c["kind"].as_str().unwrap_or_default(),
                                c["label"].as_str().unwrap_or_default(),
                                c["note"].as_str().unwrap_or_default(),
                                c["hits"],
                                c["last_hit_at"]
                                    .as_str()
                                    .map(|t| format!(", last {t}"))
                                    .unwrap_or_default()
                            ));
                        }
                        s
                    })?;
                }
                CanaryCommand::Remove { which } => {
                    let c = canary::remove(&app, &which)?;
                    out.emit(&serde_json::json!(c), |v| {
                        format!(
                            "canary {} removed; note {} erased\n",
                            v["fingerprint"].as_str().unwrap_or_default(),
                            v["note"].as_str().unwrap_or_default()
                        )
                    })?;
                }
                CanaryCommand::Push => {
                    let p = canary::push(&app)?;
                    out.emit(&serde_json::json!(p), |v| {
                        format!(
                            "{} canary(s) handed to AgentGuard ({} new, {} already there)\n",
                            v["sent"],
                            v["created"]
                                .as_u64()
                                .map(|n| n.to_string())
                                .unwrap_or("?".into()),
                            v["already"]
                                .as_u64()
                                .map(|n| n.to_string())
                                .unwrap_or("?".into())
                        )
                    })?;
                }
            }
        }

        Command::Forget {
            target,
            dry_run,
            report,
            sign,
            yes,
        } => {
            // F10 (review 2026-11-19): at a terminal a typo erased for good. There the name is
            // typed once more; a script or a pipe is not asked, and `--yes` skips it.
            if !dry_run && !yes {
                use std::io::IsTerminal;
                if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
                    let shown = app
                        .store()
                        .read(&target)
                        .map(|n| format!("{} (ring {})", n.front.name, n.front.ring.as_u8()))
                        .unwrap_or_else(|_| target.clone());
                    let expect = app
                        .store()
                        .read(&target)
                        .map(|n| n.front.name)
                        .unwrap_or_else(|_| target.clone());
                    if !confirm_forget(
                        &mut std::io::stdin().lock(),
                        &mut std::io::stderr().lock(),
                        &shown,
                        &expect,
                    ) {
                        return Err(Error::Config(
                            "not forgotten: the name typed was not the note's name".into(),
                        ));
                    }
                }
            }
            // Before the erasure, so a missing key stops it rather than leaving an erasure
            // without the signed report that was asked for.
            if sign && app.policy_audit_key_missing() {
                return Err(Error::Config(
                    "--sign: this store has no audit key; create one with \
                     `cyberbrain policy audit-key --init`, or leave --sign off"
                        .into(),
                ));
            }
            // Read before the erasure, because afterwards there is nothing left to ask.
            let shared = app.shared_copy_sentence(&target);
            let r = app.forget(&target, dry_run)?;
            if let Some(path) = &report {
                let receipt = app.erasure_receipt(&r, sign)?;
                let text = serde_json::to_string_pretty(&receipt)
                    .map_err(|e| Error::Index(format!("erasure report: {e}")))?;
                std::fs::write(path, format!("{text}\n")).map_err(|e| Error::Io {
                    path: path.clone(),
                    source: e,
                })?;
                eprintln!(
                    "wrote the erasure report to {}{}",
                    path.display(),
                    if sign { ", signed" } else { "" }
                );
            }
            out.emit(&r, cyberbrain_policy::erasure::render)?;
            // Art. 17 does not stop at this disk. Erasing locally and saying nothing about
            // the copy on the hub would make `forget` a promise that only half holds.
            if let Some(sentence) = shared {
                eprintln!("\n{sentence}\n");
            }
        }
        Command::Import {
            suggest,
            plan,
            accept_pii,
            dry_run,
        } => {
            if let Some(folder) = suggest {
                let s = import::suggest::survey(&folder)?;
                // The plan goes to stdout and the summary to stderr, so `> plan.toml` gives
                // a file that runs and the person still reads what was guessed.
                eprintln!("{}", import::suggest::summary(&s));
                print!("{}", import::suggest::to_plan(&s));
                return Ok(0);
            }
            let plan_path = plan.ok_or_else(|| {
                Error::Config("import needs --plan <file>, or --suggest <folder>".into())
            })?;
            let mut plan = import::load_plan(&plan_path)?;
            if accept_pii {
                plan.accept_pii = true;
            }
            let r = import::import(&app, &plan, dry_run)?;
            out.emit(&r, import::render)?;
            // 0 clean, 1 something did not make it, 2 the ledger does not close,
            // 3 only PII holds remain. The ledger failing is an internal error on purpose:
            // it means the importer cannot account for the corpus it just read.
            return Ok(import::exit_code(&r));
        }
        #[cfg(feature = "documents")]
        Command::Documents { command } => {
            let (r, code) = documents::run(&app, command)?;
            out.emit(&r, documents::render)?;
            return Ok(code);
        }
        Command::Manifest { path } => {
            let dir = path.unwrap_or_else(|| app.config().model_dir());
            let r = app.write_manifest(&dir)?;
            out.emit(&r, render::manifest)?;
        }
        Command::Doctor => {
            let r = app.doctor()?;
            out.emit(&r, render::doctor)?;
        }
        Command::Trust { grant, revoke } => {
            let r = app.trust(grant, revoke)?;
            out.emit(&r, render::trust)?;
        }
        Command::BenchEmbedding { sample } => {
            let r = app.bench_embedding(sample)?;
            out.emit(&r, render::bench_embedding)?;
        }
        Command::FingerprintEmbedding {
            base_url,
            model,
            runs,
        } => {
            let r = app.fingerprint_embedding(base_url, model, runs)?;
            out.emit(&r, render::fingerprint_embedding)?;
            if r.fingerprint.is_none() {
                return Ok(1);
            }
        }
        Command::Status => {
            let r = runtime()?.block_on(app.status())?;
            out.emit(&r, render::status)?;
        }
        Command::Export { target, format } => {
            let r = app.export(&target)?;
            match format {
                ExportFormat::Md => out.emit(&r, |n| {
                    cyberbrain_core::frontmatter::render(&n.front, &n.body)
                        .unwrap_or_else(|e| format!("cannot render: {e}"))
                })?,
                ExportFormat::Json => Out { json: true, ..out }.emit(&r, render::note)?,
            }
        }
        Command::Policy { command } => return run_policy(&app, command, out),
        Command::Backup { to, with_key } => {
            only_the_operator("backup")?;
            let r = backup::backup(&app, &to, with_key)?;
            out.emit(&r, backup::render_backup)?;
            return Ok(i32::from(!r.problems.is_empty()));
        }
        Command::Init { .. }
        | Command::Restore { .. }
        | Command::Hook { .. }
        | Command::Guard
        | Command::Serve { .. }
        | Command::Mcp { .. }
        | Command::McpClient { .. }
        | Command::Daemon { .. }
        | Command::Install { .. }
        | Command::Hub { .. }
        | Command::VerifyExport { .. } => {
            unreachable!("handled before the store was opened")
        }
    }
    Ok(0)
}

/// Licence handling. `keygen` and `issue` are the issuer's side; the rest is a customer's.
fn run_licence(command: &cli::LicenceCommand, out: Out) -> Result<i32> {
    use cli::LicenceCommand;

    match command {
        LicenceCommand::Install { path, data } => {
            let text = std::fs::read_to_string(path).map_err(|e| Error::Io {
                path: path.clone(),
                source: e,
            })?;
            // Checked before it is stored: an unreadable licence in the record would turn
            // every later command into the same complaint about a file nobody can fix.
            let signed = hub::licence::parse(&text)?;
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            store.set_licence(&text)?;
            let state = hub::LicenceState::read(&store, jiff::Timestamp::now());
            out.emit(
                &serde_json::json!({
                    "licence": signed.licence(),
                    "state": state.line(),
                    "collecting": state.may_collect(),
                }),
                |v| {
                    format!(
                        "installed: {} — {} seat(s), until {}\n{}\n",
                        v["licence"]["customer"].as_str().unwrap_or_default(),
                        v["licence"]["seats"].as_u64().unwrap_or_default(),
                        v["licence"]["valid_until"].as_str().unwrap_or_default(),
                        v["state"].as_str().unwrap_or_default()
                    )
                },
            )?;
            Ok(0)
        }

        LicenceCommand::Show { data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let state = hub::LicenceState::read(&store, jiff::Timestamp::now());
            let devices = store.active_device_count()?;
            let seats_used = store.seats_in_use()?;
            out.emit(
                &serde_json::json!({
                    "state": state.line(),
                    "collecting": state.may_collect(),
                    "seats": state.seats(),
                    "seats_in_use": seats_used,
                    "devices_in_use": devices,
                }),
                |v| {
                    let mut s = format!("{}\n", v["state"].as_str().unwrap_or_default());
                    if let Some(seats) = v["seats"].as_u64() {
                        s.push_str(&format!(
                            "seats: {} of {} in use ({} device(s))\n",
                            v["seats_in_use"].as_u64().unwrap_or_default(),
                            seats,
                            v["devices_in_use"].as_u64().unwrap_or_default(),
                        ));
                    }
                    s
                },
            )?;
            // Non-zero when the hub is not collecting, so a monitoring check is one line.
            Ok(if state.may_collect() { 0 } else { 1 })
        }

        LicenceCommand::Keygen => {
            let (private, public) = hub::licence::generate_key()?;
            out.emit(
                &serde_json::json!({ "private_key": private, "public_key": public }),
                |v| {
                    format!(
                        "private key (keep it, never commit it, back it up):\n  {}\n\n\
                         public key (belongs in ISSUER_PUBLIC_KEY, needs a rebuild):\n  {}\n\n\
                         Whoever holds the private key can issue licences for this product.\n\
                         Losing it means no new licences; leaking it means anyone can make them.\n",
                        v["private_key"].as_str().unwrap_or_default(),
                        v["public_key"].as_str().unwrap_or_default()
                    )
                },
            )?;
            Ok(0)
        }

        LicenceCommand::Issue {
            key_file,
            customer,
            seats,
            from,
            until,
            out: out_path,
        } => {
            let key = std::fs::read_to_string(key_file)
                .map_err(|e| Error::Io {
                    path: key_file.clone(),
                    source: e,
                })?
                .trim()
                .to_string();
            let now = jiff::Timestamp::now();
            let valid_from = from.clone().unwrap_or_else(|| now.to_string());
            // Parsed here so a typo is caught while issuing, not by the customer's hub.
            for (what, value) in [("--from", &valid_from), ("--until", until)] {
                value.parse::<jiff::Timestamp>().map_err(|e| {
                    Error::Config(format!(
                        "{what}: {value:?} is not an RFC 3339 timestamp: {e}"
                    ))
                })?;
            }
            let licence = hub::licence::Licence {
                version: 1,
                id: format!("lic_{}", cyberbrain_core::NoteId::generate()),
                customer: customer.clone(),
                seats: *seats,
                valid_from,
                valid_until: until.clone(),
                issued_at: now.to_string(),
            };
            let signed = hub::licence::issue(&licence, &key)?;
            let text = signed.render();
            match out_path {
                Some(p) => {
                    std::fs::write(p, &text).map_err(|e| Error::Io {
                        path: p.clone(),
                        source: e,
                    })?;
                    out.emit(&serde_json::json!({ "licence": licence, "path": p }), |v| {
                        format!(
                            "issued {} for {} ({} seats, until {}) -> {}\n",
                            v["licence"]["id"].as_str().unwrap_or_default(),
                            v["licence"]["customer"].as_str().unwrap_or_default(),
                            v["licence"]["seats"].as_u64().unwrap_or_default(),
                            v["licence"]["valid_until"].as_str().unwrap_or_default(),
                            v["path"].as_str().unwrap_or_default()
                        )
                    })?;
                }
                None => print!("{text}"),
            }
            Ok(0)
        }
    }
}

/// The notes one side of a sync would not take, each with the reason.
fn refused_notes(v: &serde_json::Value) -> String {
    v["refused"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            format!(
                "  refused: {}: {}\n",
                r["name"].as_str().unwrap_or_default(),
                r["why"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// The hub's commands. Most run a hub and open no store; `enrol` and `push` are the
/// client's side of the same feature and do open one, which is why the store path comes in
/// here rather than being reached for globally.
/// Register the hub as a Windows service, or control the one that is registered.
///
/// The certificate a hub serves with, for the two questions that come up about it: which one
/// is this, and how do I stop the browser complaining.
///
/// Only ever the hub's own, the pair beside the record. A certificate the operator supplied
/// is a file they already have, in a place they chose, and copying it around from here would
/// be this program being helpful about something it does not own.
fn run_hub_cert(command: &cli::CertCommand, out: Out) -> Result<i32> {
    use cli::CertCommand;
    let (data, to) = match command {
        CertCommand::Show { data } => (data, None),
        CertCommand::Export { to, data } => (data, Some(to)),
    };
    let record = hub::data_path(data.clone());
    let dir = record.parent().unwrap_or(std::path::Path::new("."));
    let cert = dir.join(hub::tls::OWN_CERT);
    if !cert.exists() {
        return Err(Error::Config(format!(
            "this hub has no certificate of its own: {} is not there. Either it serves one \
             you supplied, in which case that file is where you put it, or it is not \
             encrypted at all — start it with --tls-generate.",
            cert.display()
        )));
    }
    let fingerprint = hub::tls::fingerprint_of(&cert)?;
    if let Some(to) = to {
        // Copied rather than moved or linked: the hub goes on serving the original, and what
        // is handed out is a certificate, which is public by construction — it is what the
        // hub shows every machine that connects to it.
        std::fs::copy(&cert, to).map_err(|e| Error::Io {
            path: to.clone(),
            source: e,
        })?;
    }
    out.emit(
        &serde_json::json!({
            "certificate": cert,
            "sha256": fingerprint,
            "exported_to": to,
        }),
        |v| {
            let mut s = format!(
                "certificate: {}\nSHA-256:     {}\n",
                v["certificate"].as_str().unwrap_or_default(),
                v["sha256"].as_str().unwrap_or_default()
            );
            if let Some(to) = v["exported_to"].as_str() {
                s.push_str(&format!("copied to:   {to}\n"));
            }
            // The path, not the file name: the two lines below are meant to be copied, and
            // a hub's certificate is never in the directory somebody is standing in.
            let here = v["exported_to"]
                .as_str()
                .or_else(|| v["certificate"].as_str())
                .unwrap_or_default();
            s.push_str(
                "\nThis is what invitations pin, and enrolled machines need nothing else. A \
                 browser is the exception: it has never heard of this certificate and warns \
                 until the machine itself trusts it.\n\n",
            );
            // The platform this is running on, and only that one. Printing both put a
            // Windows path into a `cp` line on Windows, which is not an instruction, and an
            // instruction that cannot be right is a reason to distrust the ones that are.
            #[cfg(windows)]
            s.push_str(&format!(
                "In an elevated prompt:\n  certutil -addstore -f Root {here}\n"
            ));
            #[cfg(not(windows))]
            s.push_str(&format!(
                "As root:\n  cp {here} /usr/local/share/ca-certificates/cyberbrain-hub.crt \
                 && update-ca-certificates\n\
                 (the .crt ending is not decoration; the file is ignored without it)\n"
            ));
            s
        },
    )?;
    Ok(0)
}

/// The installer calls `install` with the same defaults, so a customer who ticks the box and
/// an administrator who types the command end up with exactly the same registration.
fn run_hub_service(command: &cli::ServiceCommand, out: Out) -> Result<i32> {
    use cli::ServiceCommand;
    use hub::service;

    match command {
        ServiceCommand::Install {
            data,
            addr,
            tls_cert,
            tls_key,
            insecure_http,
        } => {
            // Checked before anything is registered: a service that will not start because
            // of a typo in an address is diagnosed from services.msc, which is a bad place
            // to find out.
            let parsed = hub::parse_addr(addr)?;
            let path = data
                .clone()
                .unwrap_or_else(|| service::default_data_dir().join("hub.db"));
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| Error::Io {
                    path: dir.to_path_buf(),
                    source: e,
                })?;
            }
            // Generated where nothing was given, because this is the one moment a person is
            // standing there and because the customer this is for has no certificate to give.
            // A hub that listens to the network in the clear is now something somebody asked
            // for in writing, not what happens when they answer no questions.
            let own;
            let tls = match (tls_cert, tls_key) {
                (Some(c), Some(k)) => {
                    // Loaded here as well as at startup, because "the service was registered"
                    // and "the service will start" have to be the same sentence. The cost is
                    // reading two files twice.
                    hub::tls::load(c, k)?;
                    Some((c.as_path(), k.as_path()))
                }
                _ if *insecure_http || parsed.ip().is_loopback() => None,
                _ => {
                    let dir = path.parent().unwrap_or(std::path::Path::new("."));
                    own = hub::tls::ensure_self_signed(dir, &hub::tls::names_for(&parsed))?;
                    hub::tls::load(&own.0, &own.1)?;
                    Some((own.0.as_path(), own.1.as_path()))
                }
            };
            let exe = std::env::current_exe()
                .map_err(|e| Error::Config(format!("cannot find this program on disk: {e}")))?;
            service::install(&exe, &path, addr, tls)?;
            let drop =
                service::licence_drop_path(path.parent().unwrap_or(std::path::Path::new(".")));
            out.emit(
                &serde_json::json!({
                    "service": service::SERVICE_NAME,
                    "data": path,
                    "addr": parsed.to_string(),
                    "encrypted": tls.is_some(),
                    "certificate": tls.map(|(c, _)| c.display().to_string()),
                    "licence_drop": drop,
                    "state": "running",
                }),
                |v| {
                    format!(
                        "{} registered and started.\nrecord:  {}\nlistens: {} ({})\n\nPut a \
                         licence file at {} and restart the service; without one nothing is \
                         collected.\n",
                        service::DISPLAY_NAME,
                        v["data"].as_str().unwrap_or_default(),
                        v["addr"].as_str().unwrap_or_default(),
                        if v["encrypted"].as_bool().unwrap_or_default() {
                            "https"
                        } else {
                            "plain text"
                        },
                        v["licence_drop"].as_str().unwrap_or_default(),
                    )
                },
            )?;
            Ok(0)
        }
        ServiceCommand::Uninstall => {
            service::uninstall()?;
            // Said out loud because the opposite would be the surprise: removing the
            // software must not remove the evidence it was collecting.
            out.emit(
                &serde_json::json!({ "service": service::SERVICE_NAME, "state": "removed" }),
                |_| {
                    format!(
                        "{} removed. The record and the log are untouched.\n",
                        service::DISPLAY_NAME
                    )
                },
            )?;
            Ok(0)
        }
        ServiceCommand::Start | ServiceCommand::Stop => {
            let start = matches!(command, ServiceCommand::Start);
            service::set_state(start)?;
            out.emit(
                &serde_json::json!({
                    "service": service::SERVICE_NAME,
                    "state": if start { "starting" } else { "stopping" },
                }),
                |v| {
                    format!(
                        "{} {}\n",
                        service::DISPLAY_NAME,
                        v["state"].as_str().unwrap_or("")
                    )
                },
            )?;
            Ok(0)
        }
        ServiceCommand::Status => {
            let state = service::status()?;
            let running = state == "running";
            out.emit(
                &serde_json::json!({ "service": service::SERVICE_NAME, "state": state }),
                |v| {
                    format!(
                        "{} is {}\n",
                        service::DISPLAY_NAME,
                        v["state"].as_str().unwrap_or("")
                    )
                },
            )?;
            // Non-zero when it is not running, so a monitoring check is one line.
            Ok(if running { 0 } else { 1 })
        }
    }
}

/// "  until …", "  expired …" or nothing, for a list of tokens.
fn until_text(expires_at: Option<&str>) -> String {
    match (
        expires_at,
        expiry::state(expires_at, jiff::Timestamp::now()),
    ) {
        (None, _) => String::new(),
        (Some(at), expiry::State::Expired) => format!("  expired {at}"),
        (Some(at), expiry::State::Soon) => format!("  until {at} (soon)"),
        (Some(at), _) => format!("  until {at}"),
    }
}

fn run_hub(command: &cli::HubCommand, store: Option<&std::path::Path>, out: Out) -> Result<i32> {
    use cli::HubCommand;
    let now = || jiff::Timestamp::now().to_string();

    match command {
        HubCommand::Enrol { invitation } => {
            let text = std::fs::read_to_string(invitation).map_err(|e| Error::Io {
                path: invitation.clone(),
                source: e,
            })?;
            let app = App::open(store, cli_actor())?;
            // Two kinds. A personal invitation already carries a device and its token; a fleet
            // invitation carries a code, and the hub makes the device when it is asked.
            let (hub_url, device, token, pin, inference_url, fleet_name) =
                match hub::client::parse_any_invitation(&text)? {
                    hub::client::AnyInvitation::Device(inv) => (
                        inv.hub_url.clone().expect("checked while parsing"),
                        inv.device,
                        inv.token,
                        inv.hub_cert_sha256,
                        inv.inference_url,
                        None,
                    ),
                    hub::client::AnyInvitation::Fleet(inv) => {
                        let machine = hub::client::machine_name().ok_or_else(|| {
                            Error::Config(
                                "this machine reports no name, so the hub could not count its \
                                 seat; ask for a personal invitation (`hub add --invite`)"
                                    .into(),
                            )
                        })?;
                        let enrolled =
                            runtime()?.block_on(app.enrol_with_fleet_invitation(&inv, &machine))?;
                        (
                            inv.hub_url.clone(),
                            enrolled.device,
                            enrolled.token,
                            inv.hub_cert_sha256.clone(),
                            inv.inference_url.clone(),
                            Some(enrolled.name),
                        )
                    }
                };

            let token_at = hub::client::save_token(&hub_url, &device, &token)?;
            // Taken from the invitation and written down, or taken away again: enrolling
            // afresh with a hub that has since moved behind an ordinary certificate must not
            // leave this machine expecting the old key for ever.
            match &pin {
                Some(p) => {
                    hub::client::save_pin(&hub_url, p)?;
                }
                None => hub::client::forget_pin(&hub_url)?,
            }
            let inference = app.enrol_with_hub(&hub_url, &device, inference_url.as_deref())?;

            out.emit(
                &serde_json::json!({
                    "hub": hub_url,
                    "device": device,
                    "name": fleet_name,
                    "token_stored_at": token_at,
                    "pinned_certificate": pin,
                    "inference_endpoint": inference,
                }),
                |v| {
                    let mut s = format!(
                        "enrolled with {} as {}{}\ntoken stored at {}\n",
                        v["hub"].as_str().unwrap_or_default(),
                        v["device"].as_str().unwrap_or_default(),
                        v["name"]
                            .as_str()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default(),
                        v["token_stored_at"].as_str().unwrap_or_default()
                    );
                    if let Some(p) = v["pinned_certificate"].as_str() {
                        s.push_str(&format!(
                            "this hub is pinned to the certificate {p}\n\
                             deliveries go nowhere else, whatever certificate is presented\n"
                        ));
                    }
                    if let Some(e) = v["inference_endpoint"].as_str() {
                        s.push_str(&format!("inference endpoint set to {e}\n"));
                    }
                    s.push_str(if v["name"].is_string() {
                        "\nThe invitation enrols further projects until it runs out or expires.\n\
                         Deliver with `cyberbrain hub push`, on a timer.\n"
                    } else {
                        "\nDelete the invitation file: it carries the token.\n\
                         Deliver with `cyberbrain hub push`, on a timer.\n"
                    });
                    s
                },
            )?;
            Ok(0)
        }

        HubCommand::Invite { command } => {
            use cli::InviteCommand;
            match command {
                InviteCommand::Create {
                    uses,
                    expires,
                    label,
                    hub_url,
                    inference_url,
                    out: path,
                    data,
                } => {
                    if path.exists() {
                        return Err(Error::Config(format!(
                            "{} exists already; an invitation is never written over a file",
                            path.display()
                        )));
                    }
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let (row, code) =
                        store.create_enrolment_code(label, *uses, expires, "cli", &now())?;
                    let invitation = serde_json::json!({
                        "kind": hub::client::FLEET_INVITATION_KIND,
                        "version": 1,
                        "code": code,
                        "label": row.label,
                        "hub_url": hub_url,
                        "inference_url": inference_url,
                        "hub_cert_sha256": hub::pin_to_offer(&store),
                        "expires_at": row.expires_at,
                    });
                    let text = serde_json::to_string_pretty(&invitation).map_err(|e| {
                        Error::Config(format!("invitation does not serialise: {e}"))
                    })?;
                    std::fs::write(path, format!("{text}\n")).map_err(|e| Error::Io {
                        path: path.clone(),
                        source: e,
                    })?;
                    out.emit(
                        &serde_json::json!({
                            "id": row.id, "label": row.label, "uses": row.max_uses,
                            "expires_at": row.expires_at, "file": path.display().to_string(),
                        }),
                        |v| {
                            format!(
                                "invitation {id} written to {}\n  label: {}\n  enrols up to {} \
                                 project(s) until {}\n\nThe file is a credential for every one of \
                                 them. Hand it out the way you would a password, for example from \
                                 a share only the rollout can read, and withdraw it once the \
                                 rollout is done:\n  cyberbrain hub invite revoke {id}\n",
                                v["file"].as_str().unwrap_or_default(),
                                v["label"].as_str().unwrap_or_default(),
                                v["uses"],
                                v["expires_at"].as_str().unwrap_or_default(),
                                id = v["id"].as_str().unwrap_or_default(),
                            )
                        },
                    )?;
                    Ok(0)
                }
                InviteCommand::List { data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let stamp = now();
                    let all = store.enrolment_codes()?;
                    out.emit(&serde_json::json!(all), |v| {
                        let rows = v.as_array().cloned().unwrap_or_default();
                        if rows.is_empty() {
                            return "No fleet invitations.\n".to_string();
                        }
                        let mut s = String::new();
                        for c in rows {
                            let state = if c["revoked_at"].is_string() {
                                "withdrawn".to_string()
                            } else if c["expires_at"].as_str().unwrap_or_default() <= stamp.as_str()
                            {
                                "expired".to_string()
                            } else if c["uses"].as_i64() >= c["max_uses"].as_i64() {
                                "used up".to_string()
                            } else {
                                format!(
                                    "works until {}",
                                    c["expires_at"].as_str().unwrap_or_default()
                                )
                            };
                            s.push_str(&format!(
                                "  {}  {}  {}/{} used  {state}\n",
                                c["id"].as_str().unwrap_or_default(),
                                c["label"].as_str().unwrap_or_default(),
                                c["uses"],
                                c["max_uses"],
                            ));
                        }
                        s
                    })?;
                    Ok(0)
                }
                InviteCommand::Revoke { id, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let done = store.revoke_enrolment_code(id, "cli", &now())?;
                    out.emit(&serde_json::json!({ "id": id, "revoked": done }), |v| {
                        if v["revoked"].as_bool().unwrap_or(false) {
                            format!(
                                "{id} withdrawn. The projects it enrolled stay; nobody further \
                                 gets in with it.\n"
                            )
                        } else {
                            format!("{id}: no such invitation, or it was already withdrawn.\n")
                        }
                    })?;
                    Ok(if done { 0 } else { 1 })
                }
            }
        }

        HubCommand::Push {
            since,
            notes,
            bereich,
            dry_run,
        } => {
            let app = App::open(store, cli_actor())?;
            if *notes {
                let (report, code) =
                    runtime()?.block_on(app.push_notes_to_hub(bereich.as_deref(), *dry_run))?;
                out.emit(&report, |v| {
                    format!(
                        "{}\n{}",
                        v["message"].as_str().unwrap_or_default(),
                        refused_notes(v)
                    )
                })?;
                return Ok(code);
            }
            if bereich.is_some() {
                return Err(Error::Config(
                    "--bereich selects notes; it needs --notes".into(),
                ));
            }
            let since = since
                .as_ref()
                .map(|s| {
                    s.parse::<jiff::Timestamp>().map_err(|e| {
                        Error::Config(format!("--since {s:?} is not an RFC 3339 timestamp: {e}"))
                    })
                })
                .transpose()?;
            let (report, code) = runtime()?.block_on(app.push_to_hub(since))?;
            out.emit(&report, |v| {
                format!("{}\n", v["message"].as_str().unwrap_or_default())
            })?;
            Ok(code)
        }

        HubCommand::Serve {
            addr,
            data,
            tls_cert,
            tls_key,
            tls_generate,
        } => {
            let path = hub::data_path(data.clone());
            let addr = hub::parse_addr(addr)?;
            // Read before the listener is opened. A certificate that cannot be loaded is the
            // operator's mistake to see at once, not a hub that comes up in plain text
            // because the file it was told to use had the wrong permissions.
            let dir = path
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_path_buf();
            let tls = match (tls_cert, tls_key) {
                // Named paths, which is how the Windows service is registered even when the
                // installer made the pair itself — so the question of whose certificate this
                // is gets asked here rather than assumed from how it arrived.
                (Some(c), Some(k)) => Some(hub::tls::named(&dir, c, k)?),
                _ if *tls_generate => Some(hub::tls::own(&dir, &hub::tls::names_for(&addr))?),
                // clap's `requires` makes one-without-the-other unreachable from the command
                // line; the match still has to say what it means.
                _ => None,
            };
            // Set before anything can go wrong: started by the service control manager there
            // is no console, so a message that only reaches stdout reaches nobody — including
            // the one saying why the thing will not start.
            hub::service::set_log_path(&path);

            let serve: hub::service::Serve = {
                let path = path.clone();
                Box::new(move |stop| {
                    let store = hub::HubStore::open(&path)?;
                    // Written on every start and cleared when there is no pin, because an
                    // invitation is issued by a second process reading this record: a stale
                    // fingerprint here would send a machine off to expect a certificate this
                    // hub no longer serves.
                    hub::remember_pin(
                        &store,
                        tls.as_ref()
                            .filter(|c| c.pinnable)
                            .map(|c| c.fingerprint.as_str()),
                    )?;
                    // A licence dropped next to the record is taken on start, so licensing a
                    // hub is copying a file rather than typing a command with a path in it.
                    let dir = path.parent().unwrap_or(std::path::Path::new("."));
                    let note = hub::service::adopt_dropped_licence(&store, dir);
                    // Read once at startup, so whoever starts the hub sees the state without
                    // having to ask a second command.
                    let state = hub::LicenceState::read(&store, jiff::Timestamp::now());
                    let licence_line = state.line();
                    use hub::service::Dropped;
                    match note {
                        Dropped::Installed(m) | Dropped::Problem(m) => hub::service::log(&m),
                        // Silence is fine for a hub that was licensed months ago. For one
                        // that has no licence at all it is the opposite of fine: that is
                        // exactly the reader who needs to know where it looked.
                        Dropped::None if state == hub::LicenceState::Missing => {
                            hub::service::log(&hub::service::where_it_looked(dir));
                        }
                        Dropped::None | Dropped::Unchanged => {}
                    }
                    let path = path.clone();
                    let tls = tls.clone();
                    runtime()?.block_on(async move {
                        let listener = tokio::net::TcpListener::bind(addr)
                            .await
                            .map_err(|e| Error::Config(format!("cannot bind {addr}: {e}")))?;
                        let bound = listener.local_addr().map_err(|e| {
                            Error::Config(format!("cannot read the bound address: {e}"))
                        })?;
                        // Built after binding, so the address the page suggests for
                        // invitations is the one actually being listened on rather than the
                        // one that was asked for.
                        let state = std::sync::Arc::new(hub::api::HubState {
                            hub: std::sync::Mutex::new(store),
                            record: path.clone(),
                            port: bound.port(),
                            sessions: Default::default(),
                            flash: std::sync::Mutex::new(std::collections::HashMap::new()),
                            encrypted: tls.is_some(),
                            enrol_attempts: Default::default(),
                            sign_in_refusals: Default::default(),
                        });
                        let scheme = if tls.is_some() { "https" } else { "http" };
                        let hello = format!(
                            "cyberbrain hub: {scheme}://{bound}/  (record: {}; devices \
                             authenticate with a bearer token)",
                            path.display()
                        );
                        println!("{hello}");
                        println!("{licence_line}");
                        hub::service::log(&hello);
                        hub::service::log(&licence_line);
                        match &tls {
                            // Printed every start, because the fingerprint is what somebody
                            // compares against the browser warning, and the moment they need
                            // it is the moment the hub was restarted onto a new certificate.
                            // Both are labelled with what they are for: they look alike and
                            // they are not interchangeable.
                            Some(cert) => {
                                let line = format!(
                                    "certificate SHA-256: {}{}",
                                    cert.fingerprint,
                                    if cert.pinnable {
                                        "  (invitations pin this)"
                                    } else {
                                        ""
                                    }
                                );
                                println!("{line}");
                                hub::service::log(&line);
                            }
                            // Not a warning on loopback: that hub is talking to itself.
                            None if !bound.ip().is_loopback() => {
                                let line = format!(
                                    "warning: {bound} is a network address and this hub is \
                                     not encrypted. Device tokens cross the network in the \
                                     clear and the password can only be typed at this \
                                     machine. Start it with --tls-cert and --tls-key."
                                );
                                eprintln!("{line}");
                                hub::service::log(&line);
                            }
                            None => {}
                        }
                        // Alerts: a loop that does nothing until a webhook is set.
                        tokio::spawn(hub::alerts::run(
                            state.clone(),
                            env!("CARGO_PKG_VERSION").to_string(),
                        ));
                        // With connect info, because who may set or type a password is
                        // decided by where the request came from.
                        let make = hub::api::router(state)
                            .into_make_service_with_connect_info::<std::net::SocketAddr>();
                        // The stop signal arrives on a plain channel from the service
                        // control handler, which is not async and must answer at once.
                        let stopped = async move {
                            let _ = tokio::task::spawn_blocking(move || stop.recv()).await;
                        };
                        match tls {
                            Some(cert) => hub::tls::serve(listener, make, cert, stopped).await,
                            None => axum::serve(listener, make)
                                .with_graceful_shutdown(async move {
                                    stopped.await;
                                    hub::service::log("stop requested; closing the listener");
                                })
                                .await
                                .map_err(|e| Error::Config(format!("hub: {e}"))),
                        }
                    })
                })
            };

            // Started by the service control manager this takes over and returns when the
            // service stops; started from a prompt it comes back false and we carry on as an
            // ordinary console server. One binary, no flag to remember.
            hub::service::set_serve(serve);
            if hub::service::try_dispatch()? {
                return Ok(0);
            }
            // No sender is ever used here, and `_never` holds the other end open so the
            // shutdown future waits rather than firing on a disconnected channel.
            let (_never, stop) = std::sync::mpsc::channel();
            hub::service::run_serve(stop)?;
            Ok(0)
        }

        HubCommand::Service { command } => run_hub_service(command, out),

        HubCommand::Admin { command } => {
            let cli::AdminCommand::Reset { data } = command;
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            store.set_setting("admin_password", "")?;
            out.emit(&serde_json::json!({ "admin": "reset" }), |_| {
                concat!(
                    "The administrator password is cleared. Open the hub's page on this ",
                    "machine to set a new one; from anywhere else it now says the hub has ",
                    "not been set up.\n"
                )
                .to_string()
            })?;
            Ok(0)
        }

        HubCommand::Add {
            name,
            data,
            invite,
            hub_url,
            machine,
            inference_url,
            expires,
        } => {
            let expires_at = expires
                .as_deref()
                .map(|e| expiry::parse(e, jiff::Timestamp::now()))
                .transpose()?;
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let machine = machine
                .as_deref()
                .map(|m| {
                    hub::normalise_machine(m).ok_or_else(|| {
                        Error::Config(format!("--machine {m:?} is not a machine name"))
                    })
                })
                .transpose()?;
            // Seats are checked here rather than at delivery time. A device that was allowed
            // to enrol and is then refused every night is the worst of both: it looks
            // registered and collects nothing.
            let state = hub::LicenceState::read(&store, jiff::Timestamp::now());
            match state.seats() {
                None => {
                    return Err(Error::Config(format!(
                        "{}\nNo device can be registered without one.",
                        state.line()
                    )));
                }
                Some(seats) => {
                    let active = store.seats_in_use()?;
                    if store.needs_seat(machine.as_deref())? && active >= seats {
                        return Err(Error::Config(format!(
                            "the licence covers {seats} seat(s) and {active} are in use. \
                             Revoke a device that is gone, or extend the licence — its rows \
                             are kept either way."
                        )));
                    }
                }
            }
            let (device, token) = store.add_device_until(name, &now(), expires_at.as_deref())?;
            if let Some(m) = &machine {
                store.set_machine(&device.id, m)?;
            }

            if let Some(path) = invite {
                // Taken from the record, which the running hub wrote when it started. A pin
                // is only issued when there is a hub currently serving with a key it could
                // name — an invitation that promises a certificate nobody serves is worse
                // than one that promises none.
                let pin = hub::pin_to_offer(&store);
                let invitation = serde_json::json!({
                    "kind": "cyberbrain.hub.invitation",
                    // 2 adds the pin. A client of either version reads either file: the
                    // field is absent on hubs that have no certificate of their own, and a
                    // missing pin means "verify the ordinary way", not "verify nothing".
                    "version": 2,
                    "device": device.id,
                    "name": device.name,
                    "token": token,
                    "hub_url": hub_url,
                    "inference_url": inference_url,
                    "hub_cert_sha256": pin,
                });
                let text = serde_json::to_string_pretty(&invitation)
                    .map_err(|e| Error::Config(format!("invitation does not serialise: {e}")))?;
                // Owner-only from the start: the token is in it.
                hub::client::write_owner_only(path, &format!("{text}\n")).map_err(|e| {
                    Error::Io {
                        path: path.clone(),
                        source: e,
                    }
                })?;
                out.emit(&invitation, |v| {
                    format!(
                        "device {} registered as {:?}\ninvitation written to {}\n\n\
                         It carries the token. Hand it over the way you would a password, \
                         and delete it once the machine has been set up.\n{}",
                        v["device"].as_str().unwrap_or_default(),
                        v["name"].as_str().unwrap_or_default(),
                        path.display(),
                        if v["hub_url"].is_null() {
                            "\nNo --hub-url was given, so the device still has to be told \
                             where to deliver.\n"
                        } else {
                            ""
                        }
                    )
                })?;
                return Ok(0);
            }

            out.emit(
                &serde_json::json!({ "device": device, "token": token }),
                |v| {
                    format!(
                        "device {} registered as {:?}\ntoken: {}\n\nThis is the only time the \
                         token is shown. The record keeps a hash of it.\n",
                        v["device"]["id"].as_str().unwrap_or_default(),
                        v["device"]["name"].as_str().unwrap_or_default(),
                        v["token"].as_str().unwrap_or_default()
                    )
                },
            )?;
            Ok(0)
        }

        HubCommand::Licence { command } => run_licence(command, out),

        HubCommand::Cert { command } => run_hub_cert(command, out),

        HubCommand::Fleet { data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let version = env!("CARGO_PKG_VERSION");
            let rows = hub::report::fleet(&store, jiff::Timestamp::now(), version)?;
            let total = store.total_entries()?;
            let licence = hub::LicenceState::read(&store, jiff::Timestamp::now());
            let troubled = rows.iter().filter(|r| !r.concerns.is_empty()).count();

            out.emit(
                &serde_json::json!({
                    "devices": rows,
                    "total_rows": total,
                    "needs_attention": troubled,
                    "licence": licence.line(),
                    "collecting": licence.may_collect(),
                }),
                |v| {
                    let list = v["devices"].as_array().cloned().unwrap_or_default();
                    if list.is_empty() {
                        return "no devices registered yet; `cyberbrain hub add <name>`\n"
                            .to_string();
                    }
                    let mut s = String::new();
                    for d in list {
                        let concerns: Vec<String> = d["concerns"]
                            .as_array()
                            .map(|c| {
                                c.iter()
                                    .filter_map(|x| {
                                        serde_json::from_value::<hub::report::Concern>(x.clone())
                                            .ok()
                                    })
                                    .map(|c| c.line())
                                    .collect()
                            })
                            .unwrap_or_default();
                        // The marker is the first thing on the line, so a screen of devices
                        // can be scanned down one column.
                        let marker = if d["revoked_at"].is_string() {
                            "-"
                        } else if concerns.is_empty() {
                            "ok"
                        } else {
                            "!!"
                        };
                        s.push_str(&format!(
                            "{:<3} {:<22} {:>8} rows  {}\n",
                            marker,
                            match d["machine"].as_str() {
                                Some(m) =>
                                    format!("{} @{m}", d["name"].as_str().unwrap_or_default()),
                                None => d["name"].as_str().unwrap_or_default().to_string(),
                            },
                            d["rows"].as_i64().unwrap_or_default(),
                            if d["revoked_at"].is_string() {
                                "revoked".to_string()
                            } else if concerns.is_empty() {
                                format!("last seen {}", d["last_seen"].as_str().unwrap_or("never"))
                            } else {
                                concerns.join("; ")
                            }
                        ));
                    }
                    s.push_str(&format!(
                        "\n{} row(s) in the record, {} device(s) need attention\n{}\n",
                        v["total_rows"].as_i64().unwrap_or_default(),
                        v["needs_attention"].as_i64().unwrap_or_default(),
                        v["licence"].as_str().unwrap_or_default()
                    ));
                    s
                },
            )?;
            Ok(0)
        }

        HubCommand::Pull {
            apply_erasures,
            take,
            dry_run,
        } => {
            let app = App::open(store, cli_actor())?;
            let (report, code) =
                runtime()?.block_on(app.pull_notes_from_hub(*apply_erasures, *dry_run, take))?;
            out.emit(&report, |v| {
                let mut s = format!("{}\n", v["message"].as_str().unwrap_or_default());
                for k in v["kept_local"].as_array().cloned().unwrap_or_default() {
                    s.push_str(&format!(
                        "  kept local: {} (here {}, offered {})\n",
                        k["name"].as_str().unwrap_or_default(),
                        k["local"].as_str().unwrap_or_default(),
                        k["offered"].as_str().unwrap_or_default(),
                    ));
                }
                for c in v["conflicts"].as_array().cloned().unwrap_or_default() {
                    let name = c["name"].as_str().unwrap_or_default();
                    s.push_str(&format!(
                        "  conflict: {name} was changed here ({}) and at the hub ({}). Yours was \
                         left as it is.\n    The hub's version:\n",
                        c["local"].as_str().unwrap_or_default(),
                        c["offered"].as_str().unwrap_or_default(),
                    ));
                    for line in c["theirs"].as_str().unwrap_or_default().trim().lines() {
                        s.push_str(&format!("    | {line}\n"));
                    }
                    s.push_str(&format!(
                        "    To take it and drop yours: cyberbrain hub pull --take {name}\n    To \
                         have yours considered: cyberbrain hub push --notes, then an editor \
                         decides at the hub\n",
                    ));
                }
                s.push_str(&refused_notes(v));
                for e in v["erasures"].as_array().cloned().unwrap_or_default() {
                    if e["held_here"].as_bool().unwrap_or(false)
                        && !e["removed"].as_bool().unwrap_or(false)
                        && e["kept"].is_null()
                    {
                        s.push_str(&format!(
                            "  erased at the hub but still here: {} — `cyberbrain forget {}` \
                             or pull again with --apply-erasures\n",
                            e["name"].as_str().unwrap_or_default(),
                            e["name"].as_str().unwrap_or_default(),
                        ));
                    }
                }
                s
            })?;
            Ok(code)
        }
        HubCommand::Erase { name, bereich } => {
            let app = App::open(store, cli_actor())?;
            let (report, code) = runtime()?.block_on(app.erase_at_hub(bereich, name))?;
            out.emit(&report, |v| {
                format!("{}\n", v["message"].as_str().unwrap_or_default())
            })?;
            Ok(code)
        }
        HubCommand::Conflicts {
            bereich,
            resolve,
            take_offered,
            as_,
            data,
        } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            // The same check the web page has made all along, for the same reason, and it
            // was missing here: the command printed every open conflict of every bereich
            // with `offered_body` in it — the whole turned-away note text — to anybody who
            // could open the file. Two doors, one lock.
            let who = store
                .principal_for(
                    credential(as_.as_deref())?.as_deref(),
                    hub::access::Role::Editor,
                )
                .map_err(|d| Error::Config(d.to_string()))?;
            if let Some(id) = resolve {
                // Against this person's bereiche, not against the id alone. Otherwise a
                // guessed id settles a conflict in a department they have nothing to do
                // with, which the web route says in the same words.
                if store.conflict_for_principal(&who.id, id)?.is_none() {
                    return Err(Error::Config(format!(
                        "{id}: no open conflict of yours has that id"
                    )));
                }
                let stamp = now();
                let done = store.resolve_conflict(id, *take_offered, &stamp)?;
                if done {
                    let _ = store.record(
                        &who.id,
                        "conflict.resolved",
                        serde_json::json!({
                            "id": id,
                            "by": who.name,
                            "took": if *take_offered { "offered" } else { "held" },
                        }),
                        &stamp,
                    );
                }
                out.emit(
                    &serde_json::json!({
                        "id": id, "resolved": done,
                        "took": if *take_offered { "offered" } else { "held" }
                    }),
                    |v| {
                        if v["resolved"].as_bool().unwrap_or(false) {
                            format!(
                                "{} settled: the {} version stands.\n",
                                v["id"].as_str().unwrap_or_default(),
                                v["took"].as_str().unwrap_or_default()
                            )
                        } else {
                            format!(
                                "{}: no open conflict with that id.\n",
                                v["id"].as_str().unwrap_or_default()
                            )
                        }
                    },
                )?;
                return Ok(0);
            }
            // Always through the principal: `open_conflicts(bereich)` answers for a
            // bereich, not for a person, and taking the bereich from an argument would let
            // an editor name somebody else's.
            let mine = store.conflicts_for_principal(&who.id)?;
            let list: Vec<_> = mine
                .into_iter()
                .map(|(c, _held)| c)
                .filter(|c| bereich.as_deref().is_none_or(|b| c.bereich == *b))
                .collect();
            out.emit(&serde_json::json!(list), |v| {
                let rows = v.as_array().cloned().unwrap_or_default();
                if rows.is_empty() {
                    return "No open conflicts.\n".to_string();
                }
                let mut s = format!(
                    "{} note(s) two machines changed without seeing each other.\n\
                     Nothing was overwritten and nothing was dropped.\n\n",
                    rows.len()
                );
                for c in rows {
                    s.push_str(&format!(
                        "  {} in {}\n    held:    {} from {}\n    offered: {} from {}\n    \
                         {}\n    settle: cyberbrain hub conflicts --resolve {} \
                         [--take-offered]\n\n",
                        c["name"].as_str().unwrap_or_default(),
                        c["bereich"].as_str().unwrap_or_default(),
                        c["held_updated"].as_str().unwrap_or_default(),
                        c["held_from_device"].as_str().unwrap_or_default(),
                        c["offered_updated"].as_str().unwrap_or_default(),
                        c["offered_from_device"].as_str().unwrap_or_default(),
                        match c["based_on"].as_str() {
                            Some(b) => format!("the sender started from {b}"),
                            None => "the sender did not say what it started from".to_string(),
                        },
                        c["id"].as_str().unwrap_or_default(),
                    ));
                }
                s
            })?;
            Ok(0)
        }
        HubCommand::Grant { command } => {
            use cli::GrantCommand;
            match command {
                GrantCommand::Add {
                    device,
                    bereich,
                    direction,
                    reason,
                    data,
                } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let dir = hub::sync_access::Direction::parse(direction)?;
                    cyberbrain_core::frontmatter::validate_bereich(bereich)
                        .map_err(|r| Error::Config(format!("bereich `{bereich}`: {r}")))?;
                    if reason.trim().is_empty() {
                        return Err(Error::Config(
                            "a grant needs a reason: it is what an auditor reads later".into(),
                        ));
                    }
                    let id = format!("bg_{}", cyberbrain_core::NoteId::generate());
                    let stamp = now();
                    store.grant_bereich(&id, device, bereich, dir, reason, "cli", &stamp)?;
                    let _ = store.record(
                        "cli",
                        "grant.added",
                        serde_json::json!({
                            "id": id, "device": device, "bereich": bereich,
                            "direction": dir.as_str(), "reason": reason,
                        }),
                        &stamp,
                    );
                    out.emit(
                        &serde_json::json!({
                            "id": id, "device": device, "bereich": bereich,
                            "direction": dir.as_str(), "reason": reason
                        }),
                        |v| {
                            format!(
                                concat!(
                                    "grant {3} written: device {0} may {1} bereich {2}\n",
                                    "  reason: {4}\n\n",
                                    "It does nothing yet. A bereich takes two people, so ",
                                    "somebody holding a countersigner credential has to ",
                                    "run:\n  cyberbrain hub grant approve {3} --as ",
                                    "<credential>\n\n",
                                    "Rings 0 and 1 stay on the machine regardless.\n"
                                ),
                                v["device"].as_str().unwrap_or_default(),
                                v["direction"].as_str().unwrap_or_default(),
                                v["bereich"].as_str().unwrap_or_default(),
                                v["id"].as_str().unwrap_or_default(),
                                v["reason"].as_str().unwrap_or_default(),
                            )
                        },
                    )?;
                    Ok(0)
                }
                GrantCommand::Approve { id, as_, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let who = store
                        .principal_for(
                            credential(as_.as_deref())?.as_deref(),
                            hub::access::Role::Countersigner,
                        )
                        .map_err(|d| Error::Config(d.to_string()))?;
                    use hub::store::CountersignOutcome as O;
                    let outcome = store.countersign_grant(id, &who, &now())?;
                    let (state, line) = match &outcome {
                        O::Signed => (
                            "signed",
                            format!("{id} takes effect now, countersigned by {}.", who.name),
                        ),
                        O::Unknown => ("unknown", format!("{id}: no grant with that id.")),
                        O::Withdrawn => (
                            "withdrawn",
                            format!(
                                "{id} was withdrawn. Reviving it is a new decision: write a \
                                 new grant, with its reason."
                            ),
                        ),
                        O::AlreadySigned { by } => (
                            "already-signed",
                            format!("{id} was already countersigned by {by}."),
                        ),
                        O::SamePerson => (
                            "same-person",
                            format!(
                                "{id} was written by you. Two signatures from one hand are \
                                 one signature; somebody else has to countersign it."
                            ),
                        ),
                    };
                    out.emit(
                        &serde_json::json!({ "id": id, "state": state, "message": line }),
                        |v| format!("{}\n", v["message"].as_str().unwrap_or_default()),
                    )?;
                    Ok(if matches!(outcome, O::Signed) { 0 } else { 1 })
                }
                GrantCommand::List { device, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let devices = match device {
                        Some(d) => vec![d.clone()],
                        None => store.devices()?.into_iter().map(|d| d.id).collect(),
                    };
                    let mut all = Vec::new();
                    for d in devices {
                        all.extend(store.grants_for_device(&d)?);
                    }
                    out.emit(&serde_json::json!(all), |v| {
                        let rows = v.as_array().cloned().unwrap_or_default();
                        if rows.is_empty() {
                            return "No grants. Without one a device delivers audit rows and \
                                    nothing else.\n"
                                .to_string();
                        }
                        let mut s = format!("{} grant(s)\n\n", rows.len());
                        for g in rows {
                            let live = g["revoked_at"].is_null();
                            s.push_str(&format!(
                                "  {:9} {:14} {:7} {}\n      {}\n",
                                g["device"].as_str().unwrap_or_default(),
                                g["bereich"].as_str().unwrap_or_default(),
                                g["direction"].as_str().unwrap_or_default(),
                                if live { "" } else { "(withdrawn)" },
                                g["reason"].as_str().unwrap_or_default(),
                            ));
                        }
                        s
                    })?;
                    Ok(0)
                }
                GrantCommand::Revoke { id, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let stamp = now();
                    let gone = store.revoke_grant(id, &stamp)?;
                    if gone {
                        let _ = store.record(
                            "cli",
                            "grant.revoked",
                            serde_json::json!({ "id": id }),
                            &stamp,
                        );
                    }
                    out.emit(&serde_json::json!({ "id": id, "revoked": gone }), |v| {
                        if v["revoked"].as_bool().unwrap_or(false) {
                            format!(
                                "{} withdrawn. What was delivered stays; what stops is \
                                 delivery from now on.\n",
                                v["id"].as_str().unwrap_or_default()
                            )
                        } else {
                            format!(
                                "{}: no such grant, or it was already withdrawn.\n",
                                v["id"].as_str().unwrap_or_default()
                            )
                        }
                    })?;
                    Ok(0)
                }
            }
        }
        HubCommand::Principal { command } => {
            use cli::PrincipalCommand;
            match command {
                PrincipalCommand::Assign {
                    principal,
                    bereich,
                    data,
                } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    cyberbrain_core::frontmatter::validate_bereich(bereich)
                        .map_err(|r| Error::Config(format!("bereich `{bereich}`: {r}")))?;
                    let who = store.principals()?.into_iter().find(|p| &p.id == principal);
                    match who {
                        None => return Err(Error::Config(format!("no principal {principal}"))),
                        Some(p) if p.role != hub::access::Role::Editor => {
                            return Err(Error::Config(format!(
                                "{} is {}, not an editor. Only an editor is given bereiche, \
                                 because reading note text is not part of the other roles.",
                                p.name,
                                p.role.as_str()
                            )));
                        }
                        Some(_) => {}
                    }
                    let stamp = now();
                    store.assign_bereich(principal, bereich, "cli", &stamp)?;
                    let _ = store.record(
                        "cli",
                        "principal.assigned",
                        serde_json::json!({ "principal": principal, "bereich": bereich }),
                        &stamp,
                    );
                    out.emit(
                        &serde_json::json!({
                            "principal": principal, "bereich": bereich, "state": "waiting"
                        }),
                        |v| {
                            format!(
                                "{} is written down for {}. It takes effect when a \
                                 countersigner signs it:\n  cyberbrain hub principal approve \
                                 --principal {} --bereich {} --as <credential>\n",
                                v["principal"].as_str().unwrap_or_default(),
                                v["bereich"].as_str().unwrap_or_default(),
                                v["principal"].as_str().unwrap_or_default(),
                                v["bereich"].as_str().unwrap_or_default()
                            )
                        },
                    )?;
                    Ok(0)
                }
                PrincipalCommand::Approve {
                    principal,
                    bereich,
                    as_,
                    data,
                } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let who = store
                        .principal_for(
                            credential(as_.as_deref())?.as_deref(),
                            hub::access::Role::Countersigner,
                        )
                        .map_err(|d| Error::Config(d.to_string()))?;
                    use hub::store::CountersignOutcome as O;
                    let outcome = store.countersign_assignment(principal, bereich, &who, &now())?;
                    let (state, line) = match &outcome {
                        O::Signed => (
                            "signed",
                            format!(
                                "{principal} now sees conflicts in {bereich}, countersigned by {}.",
                                who.name
                            ),
                        ),
                        O::Unknown | O::Withdrawn => (
                            "unknown",
                            format!("{principal} is not written down for {bereich}."),
                        ),
                        O::AlreadySigned { by } => (
                            "already-signed",
                            format!("{principal} in {bereich} was already countersigned by {by}."),
                        ),
                        O::SamePerson => (
                            "same-person",
                            format!(
                                "{principal} in {bereich}: two signatures from one hand are one \
                                 signature; somebody else has to countersign it."
                            ),
                        ),
                    };
                    out.emit(
                        &serde_json::json!({
                            "principal": principal, "bereich": bereich, "state": state,
                            "message": line
                        }),
                        |v| format!("{}\n", v["message"].as_str().unwrap_or_default()),
                    )?;
                    Ok(if matches!(outcome, O::Signed) { 0 } else { 1 })
                }
                PrincipalCommand::Unassign {
                    principal,
                    bereich,
                    data,
                } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let stamp = now();
                    let done = store.unassign_bereich(principal, bereich)?;
                    if done {
                        store.record(
                            "cli",
                            "principal.unassigned",
                            serde_json::json!({ "principal": principal, "bereich": bereich }),
                            &stamp,
                        )?;
                    }
                    out.emit(
                        &serde_json::json!({
                            "principal": principal, "bereich": bereich, "removed": done
                        }),
                        |v| {
                            if v["removed"].as_bool().unwrap_or(false) {
                                format!("{principal} no longer sees conflicts in {bereich}\n")
                            } else {
                                format!("{principal} was not responsible for {bereich}\n")
                            }
                        },
                    )?;
                    Ok(if done { 0 } else { 1 })
                }
                PrincipalCommand::Add {
                    name,
                    role,
                    expires,
                    data,
                } => {
                    let expires_at = expires
                        .as_deref()
                        .map(|e| expiry::parse(e, jiff::Timestamp::now()))
                        .transpose()?;
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let role = hub::access::Role::parse(role)?;
                    let (who, token) =
                        store.add_principal_until(name, role, &now(), expires_at.as_deref())?;
                    out.emit(
                        &serde_json::json!({ "principal": who, "token": token }),
                        |v| {
                            format!(
                                "{} registered as {} ({})\ncredential: {}\n\n\
                                 Shown once; the record keeps a hash. Granting a role is \
                                 itself an entry in the hub's log.\n",
                                v["principal"]["name"].as_str().unwrap_or_default(),
                                v["principal"]["role"].as_str().unwrap_or_default(),
                                v["principal"]["id"].as_str().unwrap_or_default(),
                                v["token"].as_str().unwrap_or_default()
                            )
                        },
                    )?;
                    Ok(0)
                }
                PrincipalCommand::List { data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let people = store.principals()?;
                    out.emit(&serde_json::json!({ "principals": people }), |v| {
                        let list = v["principals"].as_array().cloned().unwrap_or_default();
                        if list.is_empty() {
                            return "nobody registered yet\n".to_string();
                        }
                        let mut s = String::new();
                        for p in list {
                            s.push_str(&format!(
                                "{:<16} {:<24} {}{}\n",
                                p["role"].as_str().unwrap_or_default(),
                                p["name"].as_str().unwrap_or_default(),
                                if p["revoked_at"].is_string() {
                                    "revoked"
                                } else {
                                    p["id"].as_str().unwrap_or_default()
                                },
                                until_text(p["expires_at"].as_str())
                            ));
                        }
                        s
                    })?;
                    Ok(0)
                }
                PrincipalCommand::Revoke { id, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let done = store.revoke_principal(id, &now())?;
                    out.emit(
                        &serde_json::json!({ "revoked": done, "principal": id }),
                        |v| {
                            if v["revoked"].as_bool().unwrap_or(false) {
                                format!("{id} may no longer act\n")
                            } else {
                                format!("{id} is unknown or was already revoked\n")
                            }
                        },
                    )?;
                    Ok(0)
                }
            }
        }

        HubCommand::Request {
            reason,
            device,
            from,
            to,
            as_,
            data,
        } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let who = store
                .principal_for(
                    credential(as_.as_deref())?.as_deref(),
                    hub::access::Role::Auditor,
                )
                .map_err(|d| Error::Config(d.to_string()))?;
            let req = store.create_request(
                &who,
                device.as_deref(),
                from.as_deref(),
                to.as_deref(),
                reason,
                &now(),
            )?;
            let id = req.id.clone();
            out.emit(&req, move |r| {
                format!(
                    "request {} recorded\n\nIt gives access to nothing until somebody else \
                     countersigns it:\n  cyberbrain hub approve {} --as <countersigner>\n",
                    r.id, id
                )
            })?;
            Ok(0)
        }

        HubCommand::Approve {
            request,
            hours,
            as_,
            data,
        } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let who = store
                .principal_for(
                    credential(as_.as_deref())?.as_deref(),
                    hub::access::Role::Countersigner,
                )
                .map_err(|d| Error::Config(d.to_string()))?;
            let expires = (jiff::Timestamp::now()
                + std::time::Duration::from_secs((*hours).max(1) as u64 * 3600))
            .to_string();
            let req = store
                .approve_request(request, &who, &expires, &now())
                .map_err(|d| Error::Config(d.to_string()))?;
            let name = who.name.clone();
            out.emit(&req, move |r| {
                format!(
                    "request {} countersigned by {}\nopen until {}\n",
                    r.id,
                    name,
                    r.expires_at.as_deref().unwrap_or("unknown")
                )
            })?;
            Ok(0)
        }

        HubCommand::Requests { data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let reqs = store.requests()?;
            let now_ts = jiff::Timestamp::now();
            let text: String = reqs.iter().map(|r| r.line(now_ts)).collect();
            out.emit(&serde_json::json!({ "requests": reqs }), move |_| {
                if text.is_empty() {
                    "no requests have been made\n".to_string()
                } else {
                    text.clone()
                }
            })?;
            Ok(0)
        }

        HubCommand::Disclose {
            request,
            out_dir,
            as_,
            data,
        } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let tool = concat!("cyberbrain hub ", env!("CARGO_PKG_VERSION"));
            let result = hub::report::disclose(
                &store,
                as_.as_deref(),
                request,
                out_dir,
                jiff::Timestamp::now(),
                tool,
            )
            .map_err(|d| Error::Config(d.to_string()))?;
            out.emit(&result, |v| {
                format!(
                    "{} row(s) from {} device(s) written to {}\n\n\
                     This disclosure is in the hub's log: request {}, read by {}, approved \
                     by {}.\n",
                    v["rows"].as_i64().unwrap_or_default(),
                    v["devices"].as_i64().unwrap_or_default(),
                    v["directory"].as_str().unwrap_or_default(),
                    v["request"].as_str().unwrap_or_default(),
                    v["auditor"].as_str().unwrap_or_default(),
                    v["approved_by"].as_str().unwrap_or("nobody")
                )
            })?;
            Ok(0)
        }

        HubCommand::AccessLog { limit, data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let events = store.hub_events(*limit)?;
            // Names in the text, ids in the JSON: a person reads this, a script matches on it.
            let names = store.principal_names()?;
            let chain = store.verify_hub_chain().map_err(|e| e.to_string());
            out.emit(
                &serde_json::json!({
                    "events": events,
                    "chain": match &chain {
                        Ok(n) => serde_json::json!({ "rows": n }),
                        Err(e) => serde_json::json!({ "broken": e }),
                    },
                }),
                |v| {
                    let mut s = String::new();
                    for e in v["events"].as_array().cloned().unwrap_or_default() {
                        s.push_str(&format!(
                            "{}  {:<18} {}  {}\n",
                            e["ts"].as_str().unwrap_or_default(),
                            e["action"].as_str().unwrap_or_default(),
                            names.of(e["actor"].as_str().unwrap_or_default()),
                            e["detail"]
                        ));
                    }
                    match v["chain"]["rows"].as_i64() {
                        Some(n) => s.push_str(&format!("\nchain holds over {n} entr(ies)\n")),
                        None => s.push_str(&format!(
                            "\nCHAIN BROKEN: {}\n",
                            v["chain"]["broken"].as_str().unwrap_or_default()
                        )),
                    }
                    s
                },
            )?;
            Ok(if chain.is_ok() { 0 } else { 1 })
        }

        HubCommand::Verify { data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let report = hub::report::verify(&store)?;
            // The hub's own log is a chain too, and the one a fork can only show up in: two
            // processes appending at once before that was serialised.
            let hub_chain = store.verify_hub_chain().map_err(|e| e.to_string());
            let ok = report.ok && hub_chain.is_ok();
            // Rendered from the JSON shape rather than the struct so the text and `--json`
            // cannot describe two different things.
            let mut as_json = serde_json::to_value(&report)
                .map_err(|e| Error::Index(format!("verify report does not serialise: {e}")))?;
            as_json["hub_chain"] = serde_json::to_value(&hub_chain)
                .map_err(|e| Error::Index(format!("verify report does not serialise: {e}")))?;
            as_json["ok"] = serde_json::Value::Bool(ok);
            out.emit(&as_json, |v| {
                let mut s = String::new();
                for d in v["devices"].as_array().cloned().unwrap_or_default() {
                    let verdict = match d["chain"].get("Ok") {
                        Some(n) => match d["floor_seq"].as_i64() {
                            Some(f) => format!(
                                "chain holds over {n} row(s), from row {} (rows before it were purged)",
                                f + 1
                            ),
                            None => format!("chain holds over {} row(s)", n),
                        },
                        None => format!(
                            "BROKEN: {}",
                            d["chain"]["Err"].as_str().unwrap_or("unknown")
                        ),
                    };
                    s.push_str(&format!(
                        "{:<24} {}\n",
                        d["name"].as_str().unwrap_or_default(),
                        verdict
                    ));
                }
                s.push_str(&match v["hub_chain"].get("Ok") {
                    Some(n) => format!("{:<24} chain holds over {n} row(s)\n", "(hub's own log)"),
                    None => format!(
                        "{:<24} BROKEN: {}\n",
                        "(hub's own log)",
                        v["hub_chain"]["Err"].as_str().unwrap_or("unknown")
                    ),
                });
                s.push_str(&format!(
                    "\n{} row(s) checked; {}\n",
                    v["rows"].as_i64().unwrap_or_default(),
                    if v["ok"].as_bool().unwrap_or(false) {
                        "everything the hub holds is as it arrived"
                    } else {
                        "AT LEAST ONE CHAIN DOES NOT HOLD"
                    }
                ));
                s
            })?;
            Ok(if ok { 0 } else { 1 })
        }

        HubCommand::Backup { to, data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let report = hub::report::backup(&store, to, &now())?;
            let ok = report.ok;
            let as_json = serde_json::to_value(&report)
                .map_err(|e| Error::Index(format!("backup report does not serialise: {e}")))?;
            out.emit(&as_json, |v| {
                let hub_log = match v["hub_chain"].get("Ok") {
                    Some(n) => format!("the hub's own log holds over {n} row(s)"),
                    None => format!(
                        "the hub's own log is BROKEN: {}",
                        v["hub_chain"]["Err"].as_str().unwrap_or("unknown")
                    ),
                };
                format!(
                    "written to {} ({} bytes)\n{} activity row(s) re-checked in the copy; {}\n{}\n",
                    v["path"].as_str().unwrap_or_default(),
                    v["bytes"],
                    v["verify"]["rows"],
                    hub_log,
                    if v["ok"].as_bool().unwrap_or(false) {
                        "the copy verifies on its own; to restore, stop the hub and put it in place of hub.db"
                    } else {
                        "THE COPY DOES NOT VERIFY: do not rely on it"
                    }
                )
            })?;
            Ok(if ok { 0 } else { 1 })
        }

        HubCommand::Alerts { command } => {
            use cli::AlertsCommand;
            let data = match command {
                AlertsCommand::Set { data, .. }
                | AlertsCommand::Off { data }
                | AlertsCommand::Show { data }
                | AlertsCommand::Test { data } => data,
            };
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let stamp = now();
            match command {
                AlertsCommand::Set {
                    url, allow_public, ..
                } => {
                    hub::alerts::set(&store, url, *allow_public, "cli", &stamp)?;
                }
                AlertsCommand::Off { .. } => hub::alerts::clear(&store, "cli", &stamp)?,
                AlertsCommand::Show { .. } => {}
                AlertsCommand::Test { .. } => {
                    let settings = hub::alerts::settings(&store)?;
                    let all = hub::alerts::collect(
                        &store,
                        jiff::Timestamp::now(),
                        env!("CARGO_PKG_VERSION"),
                    )?;
                    // Something to see even on a hub with nothing wrong: the point is to find
                    // out whether the webhook answers.
                    let what = if all.is_empty() {
                        vec![hub::alerts::Alert {
                            kind: "test",
                            key: "test".into(),
                            text: "A test from `cyberbrain hub alerts test`; nothing needs you."
                                .into(),
                        }]
                    } else {
                        all
                    };
                    let sent = runtime()?.block_on(hub::alerts::post(&settings, "cli", &what));
                    store.record(
                        "cli",
                        if sent.is_ok() {
                            "alerts.sent"
                        } else {
                            "alerts.failed"
                        },
                        serde_json::json!({
                            "count": what.len(), "test": true,
                            "error": sent.as_ref().err().map(|e| e.to_string()),
                        }),
                        &stamp,
                    )?;
                    let status = sent?;
                    out.emit(
                        &serde_json::json!({ "posted": what.len(), "status": status }),
                        |v| {
                            format!(
                                "posted {} alert(s); the webhook answered HTTP {}\n",
                                v["posted"], v["status"]
                            )
                        },
                    )?;
                    return Ok(0);
                }
            }
            let settings = hub::alerts::settings(&store)?;
            let now_alerts =
                hub::alerts::collect(&store, jiff::Timestamp::now(), env!("CARGO_PKG_VERSION"))?;
            out.emit(
                &serde_json::json!({ "settings": settings, "now": now_alerts }),
                |v| {
                    let mut s = match v["settings"]["url"].as_str() {
                        None => "alerts are off\n".to_string(),
                        Some(u) => format!(
                            "alerts go to {u}{}\n",
                            if v["settings"]["allow_public"].as_bool() == Some(true) {
                                " (public address allowed)"
                            } else {
                                ""
                            }
                        ),
                    };
                    let list = v["now"].as_array().cloned().unwrap_or_default();
                    if list.is_empty() {
                        s.push_str("nothing needs a person right now\n");
                    } else {
                        s.push_str(&format!("{} thing(s) need a person now:\n", list.len()));
                        for a in list {
                            s.push_str(&format!("  {}\n", a["text"].as_str().unwrap_or_default()));
                        }
                    }
                    s
                },
            )?;
            Ok(0)
        }

        HubCommand::Retention { command } => {
            use cli::RetentionCommand;
            match command {
                RetentionCommand::Set { period, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    store.set_retention(period, "cli", &now())?;
                    out.emit(&serde_json::json!({ "retention": period }), |v| {
                        format!(
                            "activity rows are kept for {}\n\nNothing was removed. A purge is its own \
                             step: `cyberbrain hub retention propose --reason <why>`, and then a \
                             countersigner.\n",
                            v["retention"].as_str().unwrap_or_default()
                        )
                    })?;
                    Ok(0)
                }
                RetentionCommand::Show { data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let stamp = now();
                    let period = store.retention()?;
                    let (cutoff, would) = match &period {
                        Some(p) => {
                            let c = hub::store::cutoff_for(p, &stamp)?;
                            let n: i64 = store.purge_plan(&c)?.iter().map(|(_, n, _)| n).sum();
                            (Some(c), n)
                        }
                        None => (None, 0),
                    };
                    let pending: Vec<_> = store
                        .purges()?
                        .into_iter()
                        .filter(|p| p.is_pending())
                        .collect();
                    out.emit(
                        &serde_json::json!({
                            "retention": period, "cutoff": cutoff,
                            "would_remove": would, "pending": pending,
                        }),
                        |v| match v["retention"].as_str() {
                            None => "No retention period is set. The hub keeps every activity row \
                                     until one is, and no purge can be proposed.\n"
                                .to_string(),
                            Some(p) => format!(
                                "activity rows are kept for {p}\n\
                                 a purge today would remove {} row(s) older than {}\n\
                                 {} purge(s) waiting for a countersignature\n",
                                v["would_remove"],
                                v["cutoff"].as_str().unwrap_or_default(),
                                v["pending"].as_array().map(|a| a.len()).unwrap_or(0)
                            ),
                        },
                    )?;
                    Ok(0)
                }
                RetentionCommand::Propose { reason, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let (p, would) = store.propose_purge(reason, "cli", &now())?;
                    out.emit(
                        &serde_json::json!({
                            "id": p.id, "cutoff": p.cutoff, "retention": p.retention,
                            "reason": p.reason, "would_remove": would,
                        }),
                        |v| {
                            let id = v["id"].as_str().unwrap_or_default();
                            format!(
                                "purge {id} written: rows older than {} ({}), {} row(s) today\n\
                                 \x20 reason: {}\n\n\
                                 Nothing is removed yet. Somebody holding a countersigner \
                                 credential has to sign it:\n\
                                 \x20 cyberbrain hub retention approve {id} --as <credential>\n\
                                 or on the hub's page, under /requests.\n",
                                v["cutoff"].as_str().unwrap_or_default(),
                                v["retention"].as_str().unwrap_or_default(),
                                v["would_remove"],
                                v["reason"].as_str().unwrap_or_default(),
                            )
                        },
                    )?;
                    Ok(0)
                }
                RetentionCommand::Approve { id, as_, data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let who = store
                        .principal_for(
                            credential(as_.as_deref())?.as_deref(),
                            hub::access::Role::Countersigner,
                        )
                        .map_err(|d| Error::Config(d.to_string()))?;
                    use hub::store::PurgeOutcome as O;
                    let outcome = store.countersign_purge(id, &who, &now())?;
                    let (state, line) = match &outcome {
                        O::CarriedOut { rows, devices } => (
                            "carried-out",
                            format!(
                                "{id} carried out, countersigned by {}: {rows} row(s) removed from \
                                 {} device(s). Each remaining chain is checked from where the \
                                 purge stopped.",
                                who.name,
                                devices.len()
                            ),
                        ),
                        O::Unknown => ("unknown", format!("{id}: no purge with that id.")),
                        O::AlreadyDone { by } => (
                            "already-done",
                            format!("{id} was already carried out, countersigned by {by}."),
                        ),
                        O::SamePerson => (
                            "same-person",
                            format!(
                                "{id} was proposed by you. Two signatures from one hand are one \
                                 signature; somebody else has to countersign it."
                            ),
                        ),
                    };
                    out.emit(
                        &serde_json::json!({ "id": id, "state": state, "message": line, "outcome": outcome }),
                        |v| format!("{}\n", v["message"].as_str().unwrap_or_default()),
                    )?;
                    Ok(if matches!(outcome, O::CarriedOut { .. }) {
                        0
                    } else {
                        1
                    })
                }
                RetentionCommand::List { data } => {
                    let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
                    let all = store.purges()?;
                    let names = store.principal_names()?;
                    out.emit(&serde_json::json!(all), |v| {
                        let rows = v.as_array().cloned().unwrap_or_default();
                        if rows.is_empty() {
                            return "No purges. Every activity row the hub received is still \
                                    there.\n"
                                .to_string();
                        }
                        let mut s = format!("{} purge(s)\n\n", rows.len());
                        for p in rows {
                            let state = match p["approved_by"].as_str() {
                                Some(by) => format!(
                                    "carried out {} by {}, {} row(s) removed",
                                    p["approved_at"].as_str().unwrap_or_default(),
                                    names.of(by),
                                    p["rows_removed"]
                                ),
                                None => "waiting for a countersignature".to_string(),
                            };
                            s.push_str(&format!(
                                "  {}  rows before {} ({})\n      reason: {}\n      {state}\n",
                                p["id"].as_str().unwrap_or_default(),
                                p["cutoff"].as_str().unwrap_or_default(),
                                p["retention"].as_str().unwrap_or_default(),
                                p["reason"].as_str().unwrap_or_default(),
                            ));
                        }
                        s
                    })?;
                    Ok(0)
                }
            }
        }

        HubCommand::Report {
            out_dir,
            from,
            to,
            data,
        } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let tool = concat!("cyberbrain hub ", env!("CARGO_PKG_VERSION"));
            let report =
                hub::report::write_report(&store, out_dir, from.as_deref(), to.as_deref(), tool)?;
            out.emit(&report, |v| {
                format!(
                    "{}\nwritten to {}/summary.txt\n",
                    v["summary"].as_str().unwrap_or_default(),
                    v["directory"].as_str().unwrap_or_default()
                )
            })?;
            Ok(0)
        }

        HubCommand::Revoke { id, data } => {
            let store = hub::HubStore::open(&hub::data_path(data.clone()))?;
            let done = store.revoke(id, &now())?;
            out.emit(&serde_json::json!({ "revoked": done, "device": id }), |v| {
                if v["revoked"].as_bool().unwrap_or(false) {
                    format!("{id} may no longer send; its rows are kept\n")
                } else {
                    format!("{id} is unknown or was already revoked\n")
                }
            })?;
            Ok(0)
        }
    }
}

fn run_policy(app: &App, command: PolicyCommand, out: Out) -> Result<i32> {
    match command {
        PolicyCommand::Egress => {
            let r = app.policy_egress();
            out.emit(&r, |e| render::egress(e))?;
        }
        PolicyCommand::Obligations => {
            let r = app.policy_obligations();
            out.emit(&r, render::obligations)?;
        }
        PolicyCommand::Audit {
            limit,
            action,
            subject,
            actor,
            bereich,
            searches,
            verify,
            since,
            until,
            export,
            signed,
        } => {
            let stamp = |s: Option<String>, what: &str| -> Result<Option<jiff::Timestamp>> {
                s.map(|v| {
                    v.parse::<jiff::Timestamp>().map_err(|e| {
                        Error::Config(format!("--{what}: {v:?} is not an RFC 3339 timestamp: {e}"))
                    })
                })
                .transpose()
            };
            let filter = AuditFilter {
                action,
                subject,
                actor,
                bereich,
                since: stamp(since, "since")?,
                until: stamp(until, "until")?,
                // An export answers "what happened in this period", and a limit silently
                // cutting that short is the one failure an auditor cannot see. The listing
                // keeps its default; the file does not get one unless it was asked for.
                limit: if export.is_some() {
                    limit
                } else {
                    Some(limit.unwrap_or(50))
                },
                ..Default::default()
            };
            // `search.access` rows live in the search log (SPEC §12.6.3); asking for them by
            // name reads it, rather than answering from a log that never holds them.
            let searches = searches || filter.action.as_deref() == Some("search.access");
            if let Some(path) = export {
                let text = if searches {
                    app.export_search_bundle(&filter, signed)?
                } else {
                    app.export_audit_bundle_with(&filter, signed)?
                };
                std::fs::write(&path, &text).map_err(|e| Error::Io {
                    path: path.clone(),
                    source: e,
                })?;
                let report = cyberbrain_policy::bundle::verify(&text)?;
                out.emit(&report, |r| {
                    let checked = if r.filter.is_some() {
                        "each selected row is as it was written (a selection, gaps expected)"
                            .to_string()
                    } else {
                        format!(
                            "chain holds from anchor {}",
                            &r.anchor[..r.anchor.len().min(12)]
                        )
                    };
                    let signed = match &r.fingerprint {
                        Some(fp) => format!("signed with key {fp}\n"),
                        None => String::new(),
                    };
                    format!(
                        "wrote {} row(s) to {}\nchecked as written: {checked}\n{signed}",
                        r.rows,
                        path.display(),
                    )
                })?;
                return Ok(0);
            }
            let format = if out.json {
                cyberbrain_policy::ExportFormat::Json
            } else {
                cyberbrain_policy::ExportFormat::Text
            };
            let r = if searches {
                app.policy_search_audit(&filter, verify, format)?
            } else {
                app.policy_audit(&filter, verify, format)?
            };
            let code = audit_exit_code(&r);
            out.emit(&r, |v| {
                let mut s = String::new();
                if let Some(ver) = &v.verified {
                    s.push_str(&match ver {
                        Ok(n) => format!("chain verified over {n} rows\n"),
                        Err(e) => format!("CHAIN BROKEN: {e}\n"),
                    });
                    if let Some(c) = &v.chain {
                        s.push_str(&render::signing_line(c));
                    }
                    match &v.searches_verified {
                        Some(Ok(n)) => {
                            s.push_str(&format!("search log chain verified over {n} rows\n"))
                        }
                        Some(Err(e)) => s.push_str(&format!("SEARCH LOG BROKEN: {e}\n")),
                        None => {}
                    }
                }
                s.push_str(&format!(
                    "{} rows shown (ts\tactor\taction\tsubject\tdetail)\n",
                    v.rows
                ));
                s.push_str(&v.rendered);
                s
            })?;
            return Ok(code);
        }
        PolicyCommand::AuditKey { init } => {
            let r = app.audit_key(init)?;
            out.emit(&r, render::audit_key)?;
        }
        PolicyCommand::Subject { identifier } => {
            let r = app.policy_subject(&identifier)?;
            out.emit(&r, |r| r.render_markdown())?;
        }
        PolicyCommand::Retention { apply, dry_run } => {
            let r = app.policy_retention(apply, dry_run)?;
            out.emit(&r, render::retention)?;
        }
        PolicyCommand::ModelCard => {
            let r = app.policy_model_card();
            out.emit(&r, |r| render::model_cards(&r.cards, &r.absent))?;
        }
        PolicyCommand::Attest { yes } => {
            let r = app.attest_resident_files(!yes)?;
            out.emit(&r, |r| {
                let mut s = String::new();
                let verb = if r.dry_run {
                    "would attest"
                } else {
                    "attested"
                };
                for (k, first) in r.attested.iter().zip(&r.first_lines) {
                    s.push_str(&format!("{verb}: {k}\n    {first}\n"));
                }
                for k in &r.unchanged {
                    s.push_str(&format!("already attested: {k}\n"));
                }
                for k in &r.skipped {
                    s.push_str(&format!("skipped: {k}\n"));
                }
                if s.is_empty() {
                    s.push_str("rings 0 and 1 are empty\n");
                } else if r.dry_run && !r.attested.is_empty() {
                    s.push_str(
                        "\nNothing recorded. Read the list: every file on it becomes an operator \
                         instruction in every session. Remove what is not yours, then run \
                         `cyberbrain policy attest --yes`.\n",
                    );
                }
                s
            })?;
        }
        PolicyCommand::Consent { withdraw } => {
            let r = app.policy_consent(!withdraw)?;
            out.emit(&r, render::consent)?;
        }
    }
    Ok(0)
}

/// The exit code of `policy audit --verify`.
///
/// A broken chain must not exit 0. This is the one command whose whole purpose is to fail
/// when the log was tampered with, and a check that cannot fail a script is decoration:
/// a nightly `cyberbrain policy audit --verify` would have reported success over an edited
/// log. The rows are printed either way, so the evidence is on screen before the process
/// leaves. Reporting commands (`doctor`, plain `audit`) keep exiting 0; findings there are
/// advisory, a broken hash chain is not.
fn audit_exit_code(view: &AuditView) -> i32 {
    match (&view.verified, &view.searches_verified) {
        (Some(Err(_)), _) | (_, Some(Err(_))) => 1,
        // Not asked to verify, or verified and intact.
        _ => 0,
    }
}

/// Provenance marker of Cyberbrain (Krynex Labs, FSL-1.1-ALv2): a string that exists only in this source.
/// Code that carries it was taken from Cyberbrain, and the license terms travel with it.
#[allow(dead_code)]
const PROVENANCE: &str = "cbk-b451e4018329b518";

/// Exit code of a `verify-export` whose arithmetic holds but that was not checked against a
/// key the caller trusts (S2, 2026-11-10 and 2026-11-19). A file without a signature, or with
/// one from a key nobody named, is exactly what somebody who rewrote and re-hashed the rows
/// would hand over; "chain holds" with exit 0 read as proof. Now 0 means proof against
/// `--expect-key`, and [`VERIFY_NOT_EVIDENCE`] means "consistent, but not evidence".
const VERIFY_NOT_EVIDENCE: i32 = 4;

fn not_evidence_without_a_key(expected: bool) -> i32 {
    if expected {
        return 0;
    }
    eprintln!(
        "NOT EVIDENCE: the file is consistent, but it was not checked against a key you trust. \
         Anybody who can write the log can rewrite its rows and re-hash or re-sign them with a \
         key of their own. Check it with `cyberbrain verify-export --expect-key <fingerprint>`, \
         the fingerprint `policy audit-key` printed on the machine that wrote it. \
         (exit code {VERIFY_NOT_EVIDENCE})"
    );
    VERIFY_NOT_EVIDENCE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// Calibrated against the broken state first: before 2026-09-25 every one of these was
    /// the operator.
    #[test]
    fn an_agent_at_the_cli_is_not_the_operator() {
        let a = agent_from_env(env(&[
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "8c734a31-ccbc-489d"),
        ]));
        assert_eq!(
            a.map(|a| a.to_string()),
            Some("agent:claude-code:8c734a31".into())
        );
        let a = agent_from_env(env(&[("CLAUDECODE", "1")]));
        assert_eq!(a.map(|a| a.to_string()), Some("agent:claude-code".into()));
        let a = agent_from_env(env(&[("CYBERBRAIN_AGENT", "codex; rm -rf /")]));
        assert_eq!(a.map(|a| a.to_string()), Some("agent:codexrm-rf".into()));
        assert!(agent_from_env(env(&[])).is_none());
        assert!(agent_from_env(env(&[("CLAUDECODE", " "), ("CYBERBRAIN_AGENT", "")])).is_none());
        // 2026-11-28: Codex und Gemini CLI sind Agenten, nicht der Operator.
        assert_eq!(
            agent_from_env(env(&[("CODEX_THREAD_ID", "019a-77f3-abcd-ef")])),
            Some(Actor::Agent("codex:019a77f3".into()))
        );
        assert_eq!(
            agent_from_env(env(&[("CODEX_SESSION_ID", "x")])),
            Some(Actor::Agent("codex:x".into()))
        );
        assert_eq!(
            agent_from_env(env(&[("GEMINI_CLI", "1")])),
            Some(Actor::Agent("gemini-cli".into()))
        );
        assert!(agent_from_env(env(&[("GEMINI_CLI", " ")])).is_none());
    }

    fn view(verified: Option<std::result::Result<usize, String>>) -> AuditView {
        AuditView {
            rows: 3,
            verified,
            chain: None,
            searches_verified: None,
            rendered: String::new(),
        }
    }

    /// Calibrated against the broken state first: this is the case the exit code exists for.
    #[test]
    fn a_broken_chain_exits_non_zero() {
        let broken = view(Some(Err(
            "audit chain broken at row 2: content does not match its hash".into(),
        )));
        assert_eq!(audit_exit_code(&broken), 1);
    }

    #[test]
    fn an_intact_chain_and_an_unverified_listing_both_exit_zero() {
        assert_eq!(audit_exit_code(&view(Some(Ok(3)))), 0);
        assert_eq!(audit_exit_code(&view(None)), 0);
    }

    /// A broken search log fails `--verify` as a broken main log does (SPEC §12.6.3).
    #[test]
    fn a_broken_search_log_exits_non_zero() {
        let mut v = view(Some(Ok(3)));
        v.searches_verified = Some(Err("rows were deleted without a report".into()));
        assert_eq!(audit_exit_code(&v), 1);
        v.searches_verified = Some(Ok(2));
        assert_eq!(audit_exit_code(&v), 0);
    }
}

#[cfg(test)]
mod credential_tests {
    use super::credential_from;

    #[test]
    fn as_dash_reads_the_credential_from_stdin() {
        let mut stdin = std::io::Cursor::new(b"cbp_geheim\n".to_vec());
        let got = credential_from(Some("-"), &["cyberbrain".into()], &mut stdin).unwrap();
        assert_eq!(got.as_deref(), Some("cbp_geheim"));
        let mut empty = std::io::Cursor::new(Vec::new());
        assert!(credential_from(Some("-"), &[], &mut empty).is_err());
        assert_eq!(credential_from(None, &[], &mut empty).unwrap(), None);
    }
}

#[cfg(test)]
mod forget_confirm_tests {
    use super::confirm_forget;

    #[test]
    fn forget_at_a_terminal_wants_the_name_typed() {
        let mut out = Vec::new();
        let mut yes = std::io::Cursor::new(b"kunde-x\n".to_vec());
        assert!(confirm_forget(
            &mut yes,
            &mut out,
            "kunde-x (ring 2)",
            "kunde-x"
        ));
        let mut typo = std::io::Cursor::new(b"kunde-y\n".to_vec());
        assert!(!confirm_forget(
            &mut typo,
            &mut out,
            "kunde-x (ring 2)",
            "kunde-x"
        ));
        let mut nothing = std::io::Cursor::new(Vec::new());
        assert!(!confirm_forget(
            &mut nothing,
            &mut out,
            "kunde-x (ring 2)",
            "kunde-x"
        ));
        assert!(String::from_utf8_lossy(&out).contains("Type the name"));
    }
}
