//! `POST /command`: the command line, in the window.
//!
//! Every other endpoint here is a shape the page understands. This one is the command line
//! itself, and it is the real one: the line is tokenised, checked, and handed to **this same
//! binary** as arguments. What comes back is what a terminal would have shown, exit code
//! included.
//!
//! A subprocess rather than a call into `App`, and that is the whole design decision. The
//! alternative is a second dispatch beside the one in `main.rs` — a second place where
//! `write` decides what the PII gate means, a second place where an exit code is chosen, and
//! a second place to forget when a command grows an argument. SPEC §8 already refuses that
//! trade for `--dry-run`; it is the same trade. Two processes on one store is the condition
//! this store was built for anyway: the index and the audit log are WAL with a five-second
//! busy timeout, because `cyberbrain scan` at a prompt while `serve` is running has always
//! been allowed.
//!
//! **No shell.** The line is split here and the pieces become `argv` directly, so there is
//! nothing for a quote or a semicolon to escape into.

use super::error::{ApiError, ApiResult};
use super::{ServeState, blocking};
use crate::cli::{Cli, Command};
use axum::Json;
use axum::extract::State;
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// Long enough for a full rescan of a large store, short enough that a wedged child is not
/// a wedged page. A command that hits it is killed and says so.
const TIMEOUT: Duration = Duration::from_secs(120);

/// Output past this is cut. `recall -n 100` or an `export` of a long note can be large, and
/// what the page cannot draw it does not need to be sent.
const MAX_OUTPUT: usize = 256 * 1024;

/// Commands running at once from this window (S20). Each is a process with a store open; a
/// page or a local process that sends a hundred at once gets the 101st refused, not a
/// machine full of them.
pub const MAX_RUNNING: usize = 4;

/// One slot of [`MAX_RUNNING`], given back on drop. The count is the window's own
/// (`ServeState::running`), so two windows do not share one limit.
pub(crate) struct Slot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Slot {
    pub(crate) fn take(running: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Option<Slot> {
        use std::sync::atomic::Ordering;
        running
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_RUNNING).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(std::sync::Arc::clone(running)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Debug, Deserialize)]
pub struct CommandRequest {
    /// The line as typed, without the leading `cyberbrain`.
    pub line: String,
}

#[derive(Debug, Serialize)]
pub struct CommandResult {
    /// What was actually run, after tokenising. Shown back so a person can see how their
    /// quotes were read.
    pub argv: Vec<String>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    /// True when output was cut at [`MAX_OUTPUT`].
    pub truncated: bool,
}

pub async fn run(
    State(st): State<Arc<ServeState>>,
    headers: axum::http::HeaderMap,
    Json(req): Json<CommandRequest>,
) -> ApiResult<Json<CommandResult>> {
    crate::terminal::decision_guard(&st, &headers)?;
    let _slot = Slot::take(&st.running).ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "busy",
            format!("{MAX_RUNNING} commands are already running here; wait for one to finish"),
        )
    })?;
    let argv = tokenise(&req.line)
        .map_err(ApiError::bad_request)?
        .ok_or_else(|| ApiError::bad_request("there is no command in that line"))?;

    // The store is this window's, and saying otherwise is the one way this endpoint could
    // reach a store the person is not looking at.
    if argv
        .iter()
        .any(|a| a == "--store" || a.starts_with("--store="))
    {
        return Err(ApiError::bad_request(
            "`--store` is not accepted here: a command typed in this window runs against \
             this window's store. Open the other project in its own window.",
        ));
    }

    // Parsed here as well as by the child, because this is the check. A line that does not
    // parse gets clap's own message, which is the one a terminal would have given.
    let parsed = parse_line(argv.clone())?;
    if let Some(why) = refuse(&parsed.command) {
        return Err(ApiError::bad_request(why));
    }

    let exe = st.self_exe.clone();
    let root = st.app.root().to_path_buf();
    let args = argv.clone();
    // The child is a fresh process and would be the operator with nothing refused: rings 0
    // and 1 written and erased over HTTP after all, which the note routes refuse (audit
    // 2026-11-04). It inherits the refusal, and answers locally, because a resident daemon
    // has its own `App` that knows nothing of it.
    let refuses = st.app.refuses_resident_writes();
    let child_env = st.child_env.clone();

    let out = blocking(move || {
        let mut cmd = std::process::Command::new(&exe);
        for (k, v) in &child_env {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        if refuses {
            cmd.env(crate::app::REFUSE_RESIDENT_ENV, "1")
                .env("CYBERBRAIN_NO_DAEMON", "1");
        }
        let mut child = cmd
            .arg("--store")
            .arg(&root)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| ApiError::internal(format!("the command could not be started: {e}")))?;
        wait_with_timeout(&mut child)
    })
    .await?;

    let (stdout, cut_out) = cut(out.stdout);
    let (stderr, cut_err) = cut(out.stderr);
    Ok(Json(CommandResult {
        argv,
        stdout,
        stderr,
        exit_code: out.code,
        truncated: cut_out || cut_err,
    }))
}

struct Finished {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: i32,
}

/// Wait for the child, and kill it if it outstays [`TIMEOUT`].
///
/// Parses the line on a thread with the program's own stack (`STACK_BYTES` in `main.rs`).
///
/// Building clap's command tree is recursive and, in a debug build, deep. The server thread has
/// whatever stack its runtime gave it: 2 MB for a test thread, 1 MB for a Windows main thread.
/// When `write` grew `--evidence` (0.13.0), this check overflowed the stack of the Windows test
/// run, and with it the whole test binary. The program itself never parses on such a thread,
/// and now this check does not either.
fn parse_line(argv: Vec<String>) -> ApiResult<Cli> {
    let worker = std::thread::Builder::new()
        .name("cyberbrain-command-parse".to_string())
        .stack_size(crate::STACK_BYTES)
        .spawn(move || Cli::try_parse_from(std::iter::once("cyberbrain".to_string()).chain(argv)))
        .map_err(|e| ApiError::internal(format!("could not start the parser thread: {e}")))?;
    worker
        .join()
        .map_err(|_| ApiError::internal("the command line parser panicked".to_string()))?
        .map_err(|e| ApiError::bad_request(e.to_string()))
}

/// The pipes are drained on threads of their own rather than after the wait: a child that
/// fills a pipe nobody is reading blocks on the write, and a wait for a process that is
/// blocked on us is a wait that never ends.
fn wait_with_timeout(child: &mut std::process::Child) -> ApiResult<Finished> {
    use std::io::Read;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = out.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = err.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = std::time::Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(e) => {
                return Err(ApiError::internal(format!(
                    "the command could not be waited for: {e}"
                )));
            }
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let stdout = out.join().unwrap_or_default();
    let mut stderr = err.join().unwrap_or_default();
    match status {
        Some(s) => Ok(Finished {
            stdout,
            stderr,
            // A signal leaves no code. 128 + signal is what a shell reports, and the number
            // matters less than not claiming success.
            code: s.code().unwrap_or(-1),
        }),
        None => {
            stderr.extend_from_slice(
                format!(
                    "\ncyberbrain: no answer after {} seconds, so the command was stopped.\n",
                    TIMEOUT.as_secs()
                )
                .as_bytes(),
            );
            Ok(Finished {
                stdout,
                stderr,
                code: -1,
            })
        }
    }
}

fn cut(bytes: Vec<u8>) -> (String, bool) {
    let cut = bytes.len() > MAX_OUTPUT;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cut {
        // On a char boundary, because the cut is in bytes and the text is not.
        let mut end = MAX_OUTPUT.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n…output cut here.\n");
    }
    (text, cut)
}

/// Which commands this surface will not run, and why in each case.
///
/// Written as an exhaustive match on purpose. A command added to the CLI stops this
/// compiling until somebody decides whether it belongs in a window, which is the only way
/// a list like this stays true.
fn refuse(command: &Command) -> Option<&'static str> {
    match command {
        // Before the arm that lets `forget` through: the report is a path, and a path is the
        // one argument this surface does not take, for the reason `policy audit --export` is
        // refused below.
        Command::Forget {
            report: Some(_), ..
        } => Some(
            "`forget --report` writes a file wherever it is pointed, and this surface has no \
             authentication. Forget without it, or write the report at a prompt.",
        ),
        // The same for a transcript named by path: it reads any file it is pointed at and
        // says whether one exists (C25, 2026-10-31). `--latest` finds this project's own.
        Command::ProposeSession {
            transcript: Some(_),
            ..
        } => Some(
            "`propose-session --transcript` reads a file wherever it is pointed, and this \
             surface has no authentication. Use `propose-session --latest`, or name the file \
             at a prompt.",
        ),
        Command::Backup { .. } | Command::Restore { .. } => Some(
            "`backup` and `restore` write files wherever they are pointed, and this surface has \
             no authentication. Run them at a prompt.",
        ),
        // Fine here: they read or change this store, which is what this window is.
        Command::Scan { .. }
        | Command::Recall { .. }
        | Command::Find { .. }
        | Command::Write { .. }
        | Command::Invalidate { .. }
        // A head-only write like `invalidate`, under the same ring owner's rule.
        | Command::Anchor { .. }
        | Command::Forget { .. }
        | Command::Doctor
        | Command::Status
        // Reads the index and asks the local Ollama through the audited inference path.
        | Command::BenchEmbedding { .. }
        | Command::FingerprintEmbedding { .. }
        | Command::Export { .. }
        // The review workflow belongs here more than anywhere: it is this store's own
        // business, and the window is where the person reviewing already is.
        | Command::Propose { .. }
        | Command::ProposeSession { .. }
        | Command::Review { .. }
        // This store's own decoys. Nothing here prints a value, and `push` goes only to the
        // governance service the store is configured with.
        | Command::Canary { .. } => None,

        // Not the whole of `policy`: one of its subcommands writes a file wherever it is
        // pointed, and this surface has no authentication.
        Command::Policy { command } => refuse_policy(command),

        // Showing is harmless. Granting writes the user's own waivers file, the one thing a
        // store must not be able to decide for itself, so it is done at a prompt by a person.
        Command::Trust {
            grant: false,
            revoke: false,
        } => None,
        Command::Trust { .. } => Some(
            "`trust --grant` and `--revoke` change your own waivers file, which decides where \
             this store may send notes; that is done at a terminal, not from a page without \
             authentication.",
        ),
        // Listing is this store's own business. Adding reads files wherever it is pointed, and
        // this surface has no authentication: the same reason as `transcribe` below.
        #[cfg(feature = "documents")]
        Command::Documents {
            command: crate::cli::DocumentsCommand::List { .. },
        } => None,
        #[cfg(feature = "documents")]
        Command::Documents { .. } => Some(
            "`documents add` reads files wherever it is pointed, and this surface has no \
             authentication. Add documents at a prompt.",
        ),
        // A sign-off says a person checked the content, and this surface cannot tell who is
        // asking. The command would refuse anyway (no terminal); said here so the page says why.
        Command::Signoff { .. } => Some(
            "`signoff` records that a person checked a note, and this surface has no \
             authentication. Sign off in your own terminal.",
        ),
        Command::Transcribe { .. } => Some(
            "`transcribe` reads a file wherever it is pointed, and this surface has no \
             authentication. Use the microphone button to dictate, or transcribe at a prompt.",
        ),
        Command::Serve { .. } => {
            Some("`serve` is what is answering this: the page you are reading is a running one.")
        }
        Command::Mcp { .. } => {
            Some("`mcp` speaks a protocol over stdin and stdout, and there is no terminal here.")
        }
        Command::McpClient { .. } => Some(
            "`mcp-client` hands out tokens that let a program on the network act on this \
             store; that is done at a terminal, not from a page without authentication.",
        ),
        Command::Daemon { .. } => Some(
            "`daemon` is started by `recall` itself and runs until it has been idle; there is \
             nothing to run by hand here.",
        ),
        Command::Hook { .. } => {
            Some("`hook` is called by an agent harness, with the session's payload on stdin.")
        }
        Command::Guard => {
            Some("`guard` is called by an agent harness, with the tool call's payload on stdin.")
        }
        Command::Init { .. } => {
            Some("`init` creates a store, and this window already has one open.")
        }
        Command::Install { .. } => Some(
            "`install` writes into other programs' configuration files, which is not this \
             store's business. It is in the launcher's menu, and at a prompt.",
        ),
        // Both of these read files from anywhere on disk by name. This surface is loopback
        // and has no authentication because nothing it holds leaves the machine — turning it
        // into a way to read any file would make that sentence false.
        Command::Import { .. } => Some(
            "`import` reads a plan and every file it names from anywhere on disk. This \
             surface has no authentication, so it is a prompt's job.",
        ),
        Command::Manifest { .. } => Some(
            "`manifest` writes a file into a folder you name, and this surface has no \
             authentication. It is a one-off setup step; run it at a prompt.",
        ),
        Command::VerifyExport { .. } => Some(
            "`verify-export` reads a file somebody handed you, from wherever you put it. \
             This surface has no authentication, so it is a prompt's job.",
        ),
        Command::Hub { .. } => Some(
            "`hub` is a different surface with an authentication of its own, and this is not it.",
        ),
    }
}

/// The `policy` subcommands, and the one that names a path.
///
/// The reasoning that kept `import` and `verify-export` out was right and half-sized: it
/// said those two read files from anywhere on disk, and stopped there. `policy audit
/// --export <path>` is the same class in the other direction, and it was the only argument
/// of its kind among the commands that were let through — so a `POST /command` from any
/// local process wrote a file wherever it liked, over whatever was already there, including
/// this store's own hash-chained audit log.
///
/// Exhaustive on `PolicyCommand`, so a subcommand added later has to be decided here rather
/// than inherited.
fn refuse_policy(command: &crate::cli::PolicyCommand) -> Option<&'static str> {
    use crate::cli::PolicyCommand as P;
    match command {
        P::Audit {
            export: Some(_), ..
        } => Some(
            "`policy audit --export` writes a file wherever it is pointed, and this surface \
             has no authentication. Read the log without it, or export it at a prompt.",
        ),
        P::AuditKey { init: true } => Some(
            "`policy audit-key --init` makes the key every later audit row is signed with, and \
             this surface cannot tell who is asking. Run it in your own terminal.",
        ),
        P::Attest { .. } => Some(
            "`policy attest` declares whatever lies in rings 0 and 1 to be the operator's, and \
             this surface cannot tell who is asking. Run it in your own terminal.",
        ),
        P::Audit { .. }
        | P::AuditKey { init: false }
        | P::Egress
        | P::Obligations
        | P::Subject { .. }
        | P::Retention { .. }
        | P::ModelCard
        | P::Consent { .. } => None,
    }
}

/// Split a typed line into arguments the way a person expects, and no further.
///
/// Single and double quotes group, and whitespace separates. Deliberately not a shell: no
/// variable expansion, no glob, no `&&`, no pipe, no redirection, because none of those
/// would be honoured downstream and a half-shell is worse than none. An unclosed quote is an
/// error, not a guess.
///
/// **A backslash is a character, not an escape — except before a quote.** This started as
/// "a backslash escapes whatever follows", which is the rule a Unix shell has and exactly
/// the wrong one here. Windows is where this feature lives: the desktop launcher always
/// starts a terminal, and the first thing anybody types into one is a path.
/// `C:\Users\me\tool.exe` became `C:Usersmetool.exe`, and a saved connection passed its
/// own validation and then never started. So a backslash stands for itself, and only
/// `\"`, `\'` and `\\` mean anything — which is all that is needed to put a quote inside a
/// quoted argument.
///
/// Inside single quotes nothing is special at all, which is the one thing every shell agrees
/// on and what somebody pasting a Windows path in quotes will expect.
pub fn tokenise(line: &str) -> Result<Option<Vec<String>>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        match (quote, c) {
            // Literal everywhere inside single quotes, backslash included.
            (Some('\''), c) if c != '\'' => {
                cur.push(c);
                has = true;
            }
            (_, '\\') => {
                // Only a quote or another backslash is escaped. Anything else keeps the
                // backslash, because on the platform this runs on it is a path separator.
                match chars.peek() {
                    Some('"') | Some('\'') | Some('\\') => {
                        cur.push(chars.next().unwrap_or('\\'));
                    }
                    _ => cur.push('\\'),
                }
                has = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => {
                cur.push(c);
                has = true;
            }
            (None, '\'') | (None, '"') => {
                quote = Some(c);
                // An empty quoted string is an argument: `--body ""` means something.
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, c) => {
                cur.push(c);
                has = true;
            }
        }
    }
    if quote.is_some() {
        return Err("there is a quote in that line that is never closed".into());
    }
    if has {
        out.push(cur);
    }
    Ok((!out.is_empty()).then_some(out))
}

#[cfg(test)]
mod slot_tests {
    use super::*;

    #[test]
    fn no_more_than_max_running_at_once() {
        let running = std::sync::Arc::default();
        let held: Vec<Slot> = std::iter::from_fn(|| Slot::take(&running))
            .take(MAX_RUNNING + 3)
            .collect();
        assert_eq!(held.len(), MAX_RUNNING);
        assert!(Slot::take(&running).is_none());
        drop(held);
        assert!(Slot::take(&running).is_some(), "given back on drop");
    }
}
