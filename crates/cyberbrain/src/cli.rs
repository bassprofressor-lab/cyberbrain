//! The command surface (SPEC §8). Definitions only: every command's behaviour lives in
//! `commands/`, and the composition of the six crates lives in `app.rs`.
//!
//! Exit codes are the spec's: 0 success, 1 user error, 2 internal error, 3 policy refusal.
//! `cyberbrain-core`'s `Error::exit_code()` is the single mapping, shared with the HTTP API
//! (§8.1) so that one failure taxonomy serves both front ends.

use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "cyberbrain",
    version,
    about = "Cited, trust-tiered, local-first memory for AI coding agents",
    long_about = None,
)]
pub struct Cli {
    /// Store to operate on. Defaults to `.cyberbrain` found from the working directory
    /// upwards, so a command works anywhere inside a project.
    #[arg(long, global = true, env = "CYBERBRAIN_STORE")]
    pub store: Option<PathBuf>,

    /// Machine-readable output. Every command that prints anything supports it.
    #[arg(long, global = true)]
    pub json: bool,

    /// Print less. Errors still go to stderr.
    #[arg(long, short, global = true)]
    pub quiet: bool,

    #[command(subcommand)]
    pub command: Command,
}

/// The command tree, built once and on the program's own stack.
///
/// Building it recurses with a frame that holds every subcommand, which in a debug build no
/// longer fits the 2 MB of a test thread, nor of a runtime's worker (seen when `backup` and
/// `restore` came in, 2026-12-22; before that `serve/command.rs`, 0.13.0).
pub fn tree() -> &'static clap::Command {
    static TREE: std::sync::OnceLock<clap::Command> = std::sync::OnceLock::new();
    TREE.get_or_init(|| {
        std::thread::Builder::new()
            .name("cyberbrain-command-tree".to_string())
            .stack_size(crate::STACK_BYTES)
            .spawn(<Cli as clap::CommandFactory>::command)
            .ok()
            .and_then(|t| t.join().ok())
            .unwrap_or_else(<Cli as clap::CommandFactory>::command)
    })
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a store and write a commented configuration file.
    Init {
        /// Where to create it. Defaults to `.cyberbrain` in the working directory.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Make the store without an audit key. Its log is then a hash chain only, which
        /// anybody who can write to the store can rewrite and re-hash without a trace;
        /// `policy audit-key --init` adds a key later.
        #[arg(long)]
        no_audit_key: bool,
    },

    /// Rebuild the index from the notes tree.
    Scan {
        /// Discard the index and rebuild everything. The audit log is untouched: it lives
        /// in its own file precisely so that this is safe.
        #[arg(long)]
        full: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// Search the store. Hybrid by default; there is no lexical-only mode, because a
    /// retrieval tool whose best mode is opt-in gets used in its worst mode.
    Recall {
        /// The query. Omit when using --id.
        query: Option<String>,
        /// Expand a citation to its full note instead of searching.
        #[arg(long, value_name = "CITATION", conflicts_with = "query")]
        id: Option<String>,
        /// How many hits to return.
        #[arg(long, short, default_value_t = 7)]
        n: usize,
        /// Restrict to exactly this ring.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=4))]
        ring: Option<u8>,
        /// Restrict to notes of this department, team or domain.
        #[arg(long)]
        bereich: Option<String>,
        /// Judge validity as of this day (YYYY-MM-DD, 00:00 UTC) or moment (RFC 3339):
        /// what had expired by then, or was not yet in force, is ranked down and marked.
        #[arg(long, value_name = "DATE", value_parser = moment)]
        stand: Option<jiff::Timestamp>,
        /// Search the snapshots kept before compactions too.
        #[arg(long)]
        snapshots: bool,
    },

    /// Exact line ranges for a symbol, so the agent reads a slice and not a file.
    Find {
        /// The symbol to locate: a function, type, class, constant or table name.
        symbol: String,
        /// Most hits to return before the result is reported as truncated.
        #[arg(long, short, default_value_t = 20)]
        limit: usize,
    },

    /// Write a note.
    ///
    /// The body comes from stdin unless --body is given. Only the first paragraph is
    /// shared with the MCP tool description (SPEC §9.2); anything after it is CLI-only,
    /// which is what lets this sentence mention stdin without leaking into a protocol
    /// where stdin means something else entirely.
    Write {
        /// Trust tier, 0 to 4. Lower is more trusted and wins a contradiction.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=4))]
        ring: u8,
        /// What the note records. Drives filtering and the write template, not retrieval.
        #[arg(long)]
        kind: NoteKindArg,
        /// Slug, unique in the store: lowercase letters (accents allowed), digits, hyphens.
        #[arg(long)]
        name: String,
        /// The note body as Markdown. Omit to read it from stdin.
        #[arg(long)]
        body: Option<String>,
        /// A tag. Repeat the flag for several.
        #[arg(long)]
        tags: Vec<String>,
        /// Which department, team or domain this note belongs to. Filters recall; never
        /// changes ranking. Absent is fine and stays the default.
        #[arg(long)]
        bereich: Option<String>,
        /// ISO-8601 duration, e.g. P2Y. Absent means keep indefinitely.
        #[arg(long)]
        retention: Option<String>,
        /// The name of a note this one replaces. Repeat for several. Recall then marks the
        /// old note and ranks it lower; the old note itself is not changed.
        #[arg(long)]
        supersedes: Vec<String>,
        /// From when what the note says holds: YYYY-MM-DD (00:00 UTC) or RFC 3339. Absent
        /// keeps what the note has; a new note without it holds as far back as anyone asks.
        #[arg(long, value_name = "DATE", value_parser = moment)]
        valid_from: Option<jiff::Timestamp>,
        /// From when what the note says no longer holds. Recall still finds it, ranked
        /// down and marked. Absent keeps what the note has.
        #[arg(long, value_name = "DATE", value_parser = moment)]
        invalid_at: Option<jiff::Timestamp>,
        /// Write despite PII findings, recording them as flagged rather than reviewed.
        #[arg(long)]
        force: bool,
        /// Anchor the note to a file of the project: `path` or `path:120` or `path:120-140`.
        /// Its SHA-256 is recorded now, and recall says "code changed since …" once the file
        /// differs. Repeat for several. `path:line` references in the body are anchored
        /// without it, when the file exists inside the project.
        #[arg(long = "anchor", alias = "anker", value_name = "PATH[:LINES]")]
        anchors: Vec<String>,
        /// Do not anchor `path:line` references found in the body.
        #[arg(long)]
        no_detect_anchors: bool,
        /// What the note rests on: a URL, a document, `path@commit`. Repeat for several;
        /// replaces the sources the note had. Recall shows the first. Absent keeps them.
        #[arg(long, value_name = "SRC")]
        evidence: Vec<String>,
        /// When the sources were last checked: YYYY-MM-DD (00:00 UTC) or RFC 3339. Defaults
        /// to today with --evidence; alone it re-dates the sources the note already has.
        #[arg(long, value_name = "DATE", value_parser = moment)]
        evidence_checked: Option<jiff::Timestamp>,
        /// Remove the note's sources and their check date.
        #[arg(long, conflicts_with_all = ["evidence", "evidence_checked"])]
        clear_evidence: bool,
        /// Run the real path with no-op writers and report what would have happened.
        #[arg(long)]
        dry_run: bool,
    },

    /// Anchor a note to files, renew its anchors, or drop them, without changing its text.
    ///
    /// Without files and without --remove, every anchor the note has is hashed again: say
    /// so after checking the note against the code as it is now, and recall stops saying
    /// "code changed". Rings 0 and 1 stay the operator's, as for every write.
    Anchor {
        /// Note name.
        name: String,
        /// `path`, `path:120` or `path:120-140`, relative to the project or absolute.
        #[arg(value_name = "PATH[:LINES]")]
        files: Vec<String>,
        /// Drop the anchor on this path (`path:lines` for one range only). Repeatable.
        #[arg(long, value_name = "PATH[:LINES]")]
        remove: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },

    /// Confirm, as a person, that you checked a note's content.
    ///
    /// Recall and the page then show "checked by <you> on <date>" for as long as the note's
    /// text stays what you signed. The sign-off goes into the audit chain with your
    /// identity (as for `review`) and the hash of the text. Only at a terminal, and only as
    /// the operator: an agent cannot sign, and neither can MCP, a hook or the page.
    Signoff {
        /// Note name.
        name: String,
        /// Take your sign-off back.
        #[arg(long)]
        withdraw: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// Transcribe a recording locally and keep the text as a note.
    ///
    /// The audio goes to the whisper.cpp server named in `[transcription]` (loopback or a
    /// private address, audited like every inference call) and nowhere else. The text is
    /// then written exactly as `write` would write it: PII check, audit row, index. With
    /// --print nothing is written and the text is only shown.
    Transcribe {
        /// The recording: WAV, MP3, M4A, OGG, WebM, FLAC, or a video with sound. Anything
        /// but 16 kHz WAV needs the server started with --convert.
        file: PathBuf,
        /// Trust tier, 0 to 4. Default 3, the session record: a transcript is what was
        /// said, not yet what the project knows.
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(0..=4))]
        ring: u8,
        #[arg(long, value_enum, default_value_t = NoteKindArg::Knowledge)]
        kind: NoteKindArg,
        /// Slug for the note. Default `transcript-<file name>-<date>`.
        #[arg(long)]
        name: Option<String>,
        /// A tag. Repeat for several; `transcript` is always added.
        #[arg(long)]
        tags: Vec<String>,
        #[arg(long)]
        bereich: Option<String>,
        /// One paragraph per stretch of speech, each with its time in the recording.
        #[arg(long)]
        segments: bool,
        /// Only show the text; write nothing.
        #[arg(long)]
        print: bool,
        /// Write despite PII findings, recording them as flagged rather than reviewed.
        #[arg(long)]
        force: bool,
        /// Run the real path with no-op writers and report what would have happened.
        #[arg(long)]
        dry_run: bool,
    },

    /// Declare that a note stopped holding, from a day on, without rewriting its text.
    ///
    /// Sets `invalid_at` in the note's head (and `superseded_by` with --by), writes one
    /// audit row and reindexes. Recall keeps finding the note, ranked down and marked
    /// "invalid since …". Rings 0 and 1 stay the operator's, as for every write.
    Invalidate {
        /// Note name.
        name: String,
        /// From when it no longer holds: YYYY-MM-DD (00:00 UTC) or RFC 3339. Default: now.
        #[arg(long, value_name = "DATE", value_parser = moment, conflicts_with = "clear")]
        at: Option<jiff::Timestamp>,
        /// The note that replaces it.
        #[arg(long, value_name = "NAME", conflicts_with = "clear")]
        by: Option<String>,
        /// Take the declaration back: the note holds again.
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// Write a note into `proposals/` for somebody else to accept.
    ///
    /// The same arguments as `write`, and the same PII gate — what differs is where it
    /// lands. A proposal is outside the notes tree, so it is not indexed and `recall`
    /// cannot return one: an unapproved ring 0 note that an agent could find would be an
    /// invariant nobody agreed to.
    Propose {
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=4))]
        ring: u8,
        #[arg(long)]
        kind: NoteKindArg,
        #[arg(long)]
        name: String,
        /// The body as Markdown. Omit to read it from stdin.
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        tags: Vec<String>,
        /// Which department, team or domain this note belongs to.
        #[arg(long)]
        bereich: Option<String>,
        #[arg(long)]
        retention: Option<String>,
        /// Propose despite PII findings, recording them as flagged.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// Summarise a Claude Code session with the local model and file it as a proposal
    /// (ring 3, kind session). Nothing enters the store until somebody accepts it with
    /// `review`. Needs `[inference]`.
    ProposeSession {
        /// The session transcript (`~/.claude/projects/<project>/<session>.jsonl`).
        #[arg(long, value_name = "PATH", conflicts_with = "latest")]
        transcript: Option<std::path::PathBuf>,
        /// The newest transcript of the project this store belongs to.
        #[arg(long)]
        latest: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// What is waiting, and accepting or rejecting it.
    ///
    /// A proposal cannot be reviewed by the person who made it. Who that was comes from the
    /// audit log rather than from the file, because the log is hash-chained and the file is
    /// a line of YAML anybody can edit. This is a workflow with a record, not an
    /// authentication: it stops a mistake, not a determined person.
    Review {
        /// The proposal. Omit it to list what is waiting.
        target: Option<String>,
        /// Take it: the note moves into its ring and is indexed.
        #[arg(long, conflicts_with = "reject")]
        accept: bool,
        /// Turn it down. Needs `--reason`, and the proposal file goes.
        #[arg(long)]
        reject: bool,
        /// Why it was turned down. The only place the proposer will look for it.
        #[arg(long)]
        reason: Option<String>,
        /// Accept even though the note changed after this was proposed.
        #[arg(long)]
        force: bool,
        /// Accept because an admin approved it in AgentGuard: the approval recorded at
        /// propose time is read back and must say `approved`.
        #[arg(long, conflicts_with = "reject")]
        from_agentguard: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// Erase a note and everything derived from it (GDPR Art. 17, SPEC §12.2).
    Forget {
        /// Note name or id.
        target: String,
        #[arg(long)]
        dry_run: bool,
        /// Also write a report of the erasure somebody else can check with `verify-export`:
        /// what went, whether the WAL was emptied, and the audit rows that record it.
        #[arg(long, value_name = "PATH")]
        report: Option<PathBuf>,
        /// Sign that report with the store's audit key (`policy audit-key --init`).
        #[arg(long, requires = "report")]
        sign: bool,
        /// At a terminal, do not ask to type the name first. Scripts and pipes are never
        /// asked.
        #[arg(long)]
        yes: bool,
    },

    /// Write the `manifest.json` that a model artefact needs, from the files themselves.
    ///
    /// Semantic search needs a model, the model needs a manifest naming the blake3 digest of
    /// each file, and until now there was no way to produce one: the field names appeared in
    /// no documentation and the hashing existed only inside tests. People were left to guess
    /// a JSON shape from a deserialisation error.
    Manifest {
        /// The folder holding `model.safetensors` and `tokenizer.json`. Defaults to
        /// `<store>/models/model2vec`, which is where the loader looks.
        #[arg(long)]
        path: Option<PathBuf>,
    },

    /// Report dangling links, ring-cap pressure, a stale index and orphaned vectors.
    Doctor,

    /// Show which waivers this store's cyberbrain.toml asks for (allow_public_endpoint,
    /// allow_overlay_network, allow_public_hub) and whether you granted them. Since 0.8.2 they
    /// take effect only when granted in your own waivers.toml, never by the store's file alone:
    /// a store lives in a repository, and whoever wrote the repository should not decide where
    /// your notes are sent.
    Trust {
        /// Grant exactly what the store asks for now.
        #[arg(long, conflicts_with = "revoke")]
        grant: bool,
        /// Remove every grant for this store.
        #[arg(long)]
        revoke: bool,
    },

    /// Measure the installed embedding models on this machine and say which one fits it:
    /// query latency and full-rebuild time on a sample of this store's blocks, against a
    /// table of measured retrieval quality. Asks the local Ollama; downloads nothing.
    BenchEmbedding {
        /// Blocks to embed per candidate. More is steadier and slower.
        #[arg(long, default_value_t = 128)]
        sample: usize,
    },

    /// Ask an OpenAI-compatible embedding server for the fingerprint `[embedding.openai]`
    /// needs: its vector for a fixed sentence, asked `--runs` times and hashed. The table to
    /// paste is printed only when every run agreed. Server and model default to that table.
    FingerprintEmbedding {
        /// The server's base URL with `/v1`, e.g. `http://127.0.0.1:1234/v1`.
        #[arg(long)]
        base_url: Option<String>,
        /// The model name as `GET <base-url>/models` lists it.
        #[arg(long)]
        model: Option<String>,
        /// How often to ask. One run cannot show that the server answers the same twice.
        #[arg(long, default_value_t = 3)]
        runs: usize,
    },

    /// Store health, embedding profile, inference endpoint, compliance profile.
    Status,

    /// Print a note.
    Export {
        target: String,
        #[arg(long, value_enum, default_value_t = ExportFormat::Md)]
        format: ExportFormat,
    },

    /// Bring an existing tree of Markdown notes into the store, driven by a mapping file.
    ///
    /// Deliberately generic. It handles a tree because the tree is Markdown, not because it
    /// knows what wrote it: every source-specific detail lives in the mapping file and none
    /// of it in the code.
    Import {
        /// Look at a folder and print a plan for it instead of importing. Nothing is
        /// written to the store: read the plan, fix the guesses, then run it with --plan.
        ///
        /// This is how a store stops being empty. Writing a mapping file means knowing the
        /// shape of a tree you have not read, which is the first thing between a company
        /// and a store with anything in it.
        #[arg(long, value_name = "FOLDER", conflicts_with = "plan")]
        suggest: Option<PathBuf>,
        /// TOML mapping file: what to take, what to skip, how to split, which ring.
        #[arg(long, required_unless_present = "suggest")]
        plan: Option<PathBuf>,
        /// Accept every PII finding in bulk. Holding several hundred imports one at a time
        /// is unusable, and an unusable gate gets bypassed rather than obeyed.
        #[arg(long)]
        accept_pii: bool,
        #[arg(long)]
        dry_run: bool,
    },

    /// Bring PDFs and scanned documents into the store: one note per document, every page under
    /// its own locator (`p. 3`), so a citation says which page to open. Pages without a text
    /// layer are recognised (OCR) when the models are installed. Remove one with `forget`.
    #[cfg(feature = "documents")]
    Documents {
        #[command(subcommand)]
        command: DocumentsCommand,
    },

    /// Serve the web UI and the HTTP API on loopback (SPEC §8.1, §13).
    Serve {
        #[arg(long, default_value_t = 7777)]
        port: u16,
        /// Do not open a browser.
        #[arg(long)]
        no_open: bool,
        /// Offer a terminal in the page: a real shell, `ssh`, whatever you would run at a
        /// prompt, in the project's directory.
        ///
        /// Off by default, and that is a decision rather than caution. Every other route
        /// this serves reads or writes notes; this one starts a process, so a store served
        /// for reading cannot be talked into starting one. With it on, the address printed
        /// at startup carries a token in its fragment — open that address and no other.
        #[arg(long)]
        terminal: bool,
        /// Let this server write rings 0 and 1. Off by default: it asks no credentials, so any
        /// program on this machine, an agent included, could set operator instructions
        /// through it. Without it, rings 0 and 1 are written at a terminal.
        #[arg(long)]
        allow_resident_writes: bool,
    },

    /// Agent harness integration. Reads the payload on stdin, answers on stdout.
    ///
    /// A hook never fails the harness: any internal error is recorded and the process
    /// still exits 0 with empty output (SPEC §9.1).
    Hook {
        #[arg(value_enum)]
        event: HookEvent,
    },

    /// Ask AgentGuard about one tool call, without a memory store (pre-tool-use payload on
    /// stdin). For the AgentGuard plugin: address, key and mode come from the environment
    /// (`CLAUDE_PLUGIN_OPTION_URL`/`_KEY`/`_MODE`, or `AGENTGUARD_URL` and friends). Like
    /// `hook`, it never fails the harness and always exits 0.
    Guard,

    /// Serve the same operations over MCP on stdio.
    Mcp {
        /// Name this client in the audit log as `agent:mcp:<name>` instead of `mcp`, so that
        /// `[provenance] untrusted_clients` can name it. Letters, digits and `-_.:`.
        #[arg(long, conflicts_with = "http")]
        client: Option<String>,
        /// Serve over HTTP at this address instead of stdio (Streamable HTTP, POST /mcp).
        /// Loopback or private addresses only; every request needs a client token from
        /// `cyberbrain mcp-client add`, and is served as `agent:mcp:<client>`.
        #[arg(long, value_name = "ADDR:PORT")]
        http: Option<std::net::SocketAddr>,
    },

    /// Decoys: a note with a credential nobody uses, watched for in every tool call and
    /// every note. A use anywhere but its own note is refused and recorded, by fingerprint.
    Canary {
        #[command(subcommand)]
        command: CanaryCommand,
    },

    /// The clients that may call `mcp --http`, one token each.
    McpClient {
        #[command(subcommand)]
        command: McpClientCommand,
    },

    /// Keep the model loaded and answer `recall` for this store over a local socket.
    ///
    /// Started by `recall` itself when none is running; not meant to be run by hand, though
    /// nothing stops it. Leaves on its own after `--idle-secs` without a request, or as
    /// soon as the binary, `cyberbrain.toml` or the model manifest changes. Set
    /// `CYBERBRAIN_NO_DAEMON=1` to keep every command in its own process.
    #[command(hide = true)]
    Daemon {
        #[arg(long, default_value_t = 1800)]
        idle_secs: u64,
    },

    /// Write this store into one file that can be restored, and check the file.
    ///
    /// Holds the notes, the proposals, the configuration and the audit log. Never writes over
    /// an existing file. The index, the embedding model and the signing key are left out and
    /// named. Safe while agents work with the store.
    Backup {
        /// The file to write, e.g. a dated name on another disk.
        to: PathBuf,
        /// Take the signing key along. Whoever has the file can then rewrite the audit log
        /// and sign it again; without the key a restore starts a new log and keeps the old.
        #[arg(long)]
        with_key: bool,
    },

    /// Make a store from a file `backup` wrote, and index it.
    ///
    /// Checks the whole file first. Never writes into a store that exists.
    Restore {
        from: PathBuf,
        /// Where to put it. Defaults to `.cyberbrain` in the working directory.
        #[arg(long, value_name = "DIR")]
        to: Option<PathBuf>,
    },

    /// Put this binary into an agent's own configuration: the hooks for Claude Code, the
    /// MCP server for a desktop client.
    ///
    /// Everything it writes belongs to another program, so nothing that is not ours is
    /// touched, our entries are marked, and the previous file is kept beside the new one.
    Install {
        /// Which client. Repeat the flag for several; omit for every one on this machine.
        #[arg(long, value_enum)]
        client: Vec<InstallClient>,
        /// The project whose `.claude/settings.json` gets the hooks. Defaults to the
        /// working directory.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Name of the MCP entry. A desktop client has no project of its own, so a second
        /// store on this machine needs a second name.
        #[arg(long, default_value = "cyberbrain")]
        name: String,
        /// Take our entries out again.
        #[arg(long)]
        undo: bool,
        /// Say what would change, and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Claude Code: also write the compaction mod into the project's
        /// `.claude/skills/cyberbrain-compact`. Before a compaction it keeps a snapshot of the
        /// conversation in ring 3 and tells the summary which citations to keep. Uses Claude
        /// Code's function hooks (early access); the shell PreCompact hook stays either way.
        #[arg(long)]
        compact_mod: bool,
    },

    /// Compliance operations (SPEC §12).
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },

    /// Collect audit rows from other machines (SPEC §8.2 does not apply: this is a
    /// different surface with its own, authenticated access).
    Hub {
        #[command(subcommand)]
        command: HubCommand,
    },

    /// Check an audit export somebody handed you.
    ///
    /// Needs no store, no configuration and no network: everything the check uses is in the
    /// file. Exits 0 only when the file holds and is signed with the key `--expect-key`
    /// names; 4 when it holds but was not checked against a key (consistent, not evidence:
    /// whoever can write the log can rewrite and re-hash it); 1 or 2 when it does not hold.
    VerifyExport {
        /// An audit bundle (`policy audit --export`) or an erasure report (`forget --report`).
        #[arg(value_name = "PATH")]
        path: PathBuf,
        /// The key the file must be signed with: its fingerprint, as `policy audit-key`
        /// prints it, or the whole public key. Without it a signature only shows that
        /// somebody signed.
        #[arg(long, value_name = "FINGERPRINT")]
        expect_key: Option<String>,
    },
}

#[cfg(feature = "documents")]
#[derive(Debug, Subcommand)]
pub enum DocumentsCommand {
    /// Add PDFs, or every PDF under a folder. An unchanged file is skipped, a changed one
    /// replaces its note; a note of the same name from elsewhere is never overwritten.
    Add {
        /// PDF files or folders.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// The department, team or matter the documents belong to (the note's `bereich`).
        /// Recall can be limited to it with `--bereich`, the same flag as there.
        #[arg(long = "bereich", value_name = "BEREICH")]
        area: Option<String>,
        /// Documents read at the same time. Each recognition pipeline holds its models in
        /// memory (about 0.7 GB), so on a laptop this is also the memory limit.
        #[arg(long)]
        threads: Option<usize>,
        /// Accept every PII finding in bulk, as `import --accept-pii`.
        #[arg(long)]
        accept_pii: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// The documents in this store: note name, pages, source file and area.
    List {
        #[arg(long = "bereich", value_name = "BEREICH")]
        area: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    /// Every path by which bytes may leave this machine, and whether it is enabled.
    Egress,
    /// What the active profile claims about the law, with the basis and the confidence.
    Obligations,
    /// The audit log.
    Audit {
        /// Most rows to show. Defaults to 50 for the listing; an export without this flag
        /// covers the whole period, because a silently truncated period is the one mistake
        /// an auditor cannot see in the file.
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        action: Option<String>,
        #[arg(long)]
        subject: Option<String>,
        /// Only rows by this actor, exactly as the log writes it: `agent:mcp:anna`, `operator`.
        #[arg(long)]
        actor: Option<String>,
        /// Only rows that name this bereich: searches that returned or asked for it, changes
        /// to `[clients]` that granted or withdrew it.
        #[arg(long)]
        bereich: Option<String>,
        /// Read the search log (`search-audit.db`, `search.access` rows) instead of the main
        /// log. Implied by `--action search.access`.
        #[arg(long)]
        searches: bool,
        /// Verify the hash chain and name the first altered row.
        #[arg(long)]
        verify: bool,
        /// Start of the period, inclusive. RFC 3339, e.g. 2026-01-01T00:00:00Z.
        #[arg(long, value_name = "TIMESTAMP")]
        since: Option<String>,
        /// End of the period, inclusive.
        #[arg(long, value_name = "TIMESTAMP")]
        until: Option<String>,
        /// Write the selected rows to a file as a self-checking bundle, for somebody else
        /// to verify. Implies no limit unless --limit is given explicitly.
        #[arg(long, value_name = "PATH")]
        export: Option<PathBuf>,
        /// Sign the exported bundle with the store's audit key.
        #[arg(long, requires = "export")]
        signed: bool,
    },
    /// The store's audit key: the Ed25519 key that signs new audit rows, signed exports and
    /// erasure reports. Shows its fingerprint, which is what a recipient checks against.
    ///
    /// Without a key nothing is signed, as before. Rows written before the key are kept and
    /// still verify; they are reported as unsigned.
    AuditKey {
        /// Make the key, if the store has none. It goes to keys/audit.ed25519 in the store,
        /// readable by the owner only. Restart `serve`, `mcp` and the daemon afterwards, so
        /// they sign too.
        #[arg(long)]
        init: bool,
    },
    /// Everything stored about an identifier (GDPR Art. 15).
    Subject { identifier: String },
    /// Notes whose retention has expired.
    Retention {
        /// Erase what is due, through the same path as `forget`.
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Identity, source, licence and hash of every model artefact in use.
    ModelCard,
    /// Declare the files now in rings 0 and 1 to be the operator's. A resident note is
    /// injected into sessions only while its file is what the operator last wrote through
    /// cyberbrain; run this once after upgrading, and after editing a resident note by hand.
    ///
    /// Without --yes it only shows what it would attest, each file with its first line:
    /// attesting a file somebody else put there would make it an operator instruction.
    Attest {
        /// Record the attestation. Without it, nothing is recorded.
        #[arg(long)]
        yes: bool,
    },
    /// Record consent for the one model download, or withdraw it.
    Consent {
        #[arg(long)]
        withdraw: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HookEvent {
    /// Everything at once: rings 0/1, handoff, digest. What installs before 0.7.10 call.
    SessionStart,
    /// Session start, first half: rings 0 and 1, the session state and the audit row.
    SessionRings,
    /// Session start, second half: the handoff, the store digest and how to use the store.
    /// Claude Code caps each hook's output at 10,000 characters on its own, so two hooks
    /// for one event double the room before rings 0/1 are cut to a preview (0.7.10).
    SessionContext,
    /// A subagent was started (0.8.5): rings 0 and 1 and how to reach the store, as the
    /// subagent's opening context. A subagent gets no session start of its own, so without
    /// this it knows only what its brief repeats of the rules.
    SubagentStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    Stop,
    PreCompact,
    /// Called by the Claude Code compaction mod (`install --compact-mod`), not by a settings
    /// hook: the conversation on stdin, a bounded snapshot into ring 3, and instructions for
    /// the summary on stdout. The shell `pre-compact` hook keeps counting either way.
    PreCompactSnapshot,
}

/// The clients `install` knows. Not every one is written to: see `install`'s module
/// documentation for why ChatGPT is absent and Codex is printed rather than edited.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum InstallClient {
    ClaudeCode,
    ClaudeDesktop,
    Codex,
}

impl From<InstallClient> for crate::install::Client {
    fn from(c: InstallClient) -> Self {
        use crate::install::Client as C;
        match c {
            InstallClient::ClaudeCode => C::ClaudeCode,
            InstallClient::ClaudeDesktop => C::ClaudeDesktop,
            InstallClient::Codex => C::Codex,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ExportFormat {
    Md,
    Json,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum NoteKindArg {
    Knowledge,
    Bug,
    Lesson,
    Decision,
    Reference,
    Session,
}

impl From<NoteKindArg> for cyberbrain_core::NoteKind {
    fn from(k: NoteKindArg) -> Self {
        use cyberbrain_core::NoteKind as N;
        match k {
            NoteKindArg::Knowledge => N::Knowledge,
            NoteKindArg::Bug => N::Bug,
            NoteKindArg::Lesson => N::Lesson,
            NoteKindArg::Decision => N::Decision,
            NoteKindArg::Reference => N::Reference,
            NoteKindArg::Session => N::Session,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_surface_is_well_formed() {
        tree().clone().debug_assert();
    }

    /// SPEC §8 lists the commands; this pins the list so one cannot quietly disappear.
    #[test]
    fn every_command_in_the_spec_is_reachable() {
        let cmd = tree();
        let names: Vec<&str> = cmd.get_subcommands().map(|s| s.get_name()).collect();
        for expected in [
            "init", "scan", "recall", "find", "write", "forget", "doctor", "status", "export",
            "import", "serve", "hook", "mcp", "policy",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} is missing from the CLI"
            );
        }
    }

    /// The compliance surface is only worth something if it can be printed. The obligation
    /// catalogue existed from the first profile and was reachable from nowhere for months.
    #[test]
    fn the_policy_surface_can_print_what_it_claims() {
        let cmd = tree();
        let policy = cmd.find_subcommand("policy").unwrap();
        let subs: Vec<&str> = policy.get_subcommands().map(|s| s.get_name()).collect();
        for expected in [
            "egress",
            "obligations",
            "audit",
            "subject",
            "retention",
            "model-card",
        ] {
            assert!(subs.contains(&expected), "policy {expected} is missing");
        }
    }

    /// Every state-changing command takes --dry-run (SPEC §8).
    #[test]
    fn state_changing_commands_offer_dry_run() {
        let cmd = tree();
        for name in ["scan", "write", "forget", "import"] {
            let sub = cmd.find_subcommand(name).unwrap();
            assert!(
                sub.get_arguments().any(|a| a.get_long() == Some("dry-run")),
                "{name} must offer --dry-run"
            );
        }
        let policy = cmd.find_subcommand("policy").unwrap();
        let retention = policy.find_subcommand("retention").unwrap();
        assert!(
            retention
                .get_arguments()
                .any(|a| a.get_long() == Some("dry-run"))
        );
    }

    #[test]
    fn all_hook_events_exist() {
        // Seven harness events; session start comes whole or in two halves; and the
        // snapshot the compaction mod calls, which no settings hook does.
        assert_eq!(HookEvent::value_variants().len(), 10);
    }
}

#[derive(Debug, Subcommand)]
pub enum AdminCommand {
    /// Forget the password. The next visit from the hub's own machine sets a new one.
    ///
    /// The way back in when somebody leaves or a password is lost. It needs access to the
    /// record, which is to say access to the machine — the same thing that would let anyone
    /// read the record with a SQLite tool, so this hands out nothing new.
    Reset {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServiceCommand {
    /// Register the service and start it. Needs an elevated prompt.
    Install {
        /// Where the record lives. Defaults to %PROGRAMDATA%\\Cyberbrain\\hub.db — outside
        /// the install directory, because the record outlives the program.
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
        /// What to listen on. The default reaches the network: a hub only its own machine
        /// can talk to collects nothing.
        #[arg(long, default_value = "0.0.0.0:7788")]
        addr: String,
        /// PEM certificate chain the service serves with. Kept in the registration, so an
        /// upgrade does not quietly drop back to plain text.
        #[arg(long, value_name = "PATH", requires = "tls_key")]
        tls_cert: Option<PathBuf>,
        /// The private key for --tls-cert, PEM.
        #[arg(long, value_name = "PATH", requires = "tls_cert")]
        tls_key: Option<PathBuf>,
        /// Register it anyway with no certificate, listening to the network in the clear.
        /// Deliberately ugly to type: it is a decision, not a default.
        #[arg(long)]
        insecure_http: bool,
    },
    /// Stop the service and remove the registration. The record is left alone.
    Uninstall,
    /// Start it now. It starts by itself on boot; this is for after a licence was dropped in.
    Start,
    /// Stop it. The record stays, and clients buffer until it is back.
    Stop,
    /// Whether it is registered and what it is doing.
    Status,
}

#[derive(Debug, Subcommand)]
pub enum HubCommand {
    /// Run the collector. Unlike `serve`, the address is a parameter — a hub only its own
    /// machine can reach is not a hub, which is why this surface authenticates.
    Serve {
        #[arg(long, default_value = "127.0.0.1:7788")]
        addr: String,
        /// Where the record lives.
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
        /// PEM certificate chain to serve with. Given together with --tls-key, the hub
        /// speaks https and a password may be typed into it from a desk rather than only
        /// at the machine.
        #[arg(long, value_name = "PATH", requires = "tls_key")]
        tls_cert: Option<PathBuf>,
        /// The private key for --tls-cert, PEM.
        #[arg(long, value_name = "PATH", requires = "tls_cert")]
        tls_key: Option<PathBuf>,
        /// Make a certificate of its own beside the record if there is not one yet, and
        /// serve with it. For a network with no certificate authority: invitations issued
        /// afterwards carry its fingerprint, and the machines that get one trust it.
        #[arg(long, conflicts_with = "tls_cert")]
        tls_generate: bool,
    },
    /// Register a machine and print its token. The token is shown once and stored only as a
    /// hash, so a copy of the record is not a set of working credentials.
    Add {
        name: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
        /// Write an invitation file for this device instead of printing the token loose.
        /// It carries everything the machine needs, so nobody assembles it by hand.
        #[arg(long, value_name = "PATH")]
        invite: Option<PathBuf>,
        /// Address the device should deliver to, for the invitation.
        #[arg(long, value_name = "URL")]
        hub_url: Option<String>,
        /// The machine this device is on. A second project on a machine that already has a
        /// device takes no new seat; without this, the seat is settled by the first delivery.
        #[arg(long)]
        machine: Option<String>,
        /// Address of the shared inference endpoint, if there is one. This is the setting
        /// from docs/SHARED-INFERENCE.md, carried along so it is not typed into every store
        /// by hand.
        #[arg(long, value_name = "URL")]
        inference_url: Option<String>,
        /// When the device's token stops working: a period (P90D, P1Y), a date (2027-03-31)
        /// or a timestamp. Without it the token works until the device is revoked.
        #[arg(long)]
        expires: Option<String>,
    },
    /// The administrator account for the hub's page.
    Admin {
        #[command(subcommand)]
        command: AdminCommand,
    },
    /// Register the hub as a Windows service, or control the one that is registered.
    ///
    /// The installer does this on its own when the box is ticked. It is here for
    /// administrators who would rather see the command than a wizard, and because an
    /// unattended rollout needs something to call.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Set this store up to deliver to a hub, from an invitation file.
    Enrol { invitation: PathBuf },
    /// Fleet invitations: one file that enrols many projects, for a rollout.
    ///
    /// A personal invitation (`hub add --invite`) is one device and its token. A fleet
    /// invitation is a code: each project that enrols with it gets a device of its own from
    /// the hub, until the code runs out or expires.
    Invite {
        #[command(subcommand)]
        command: InviteCommand,
    },
    /// Deliver this store's audit rows to the hub it was enrolled with.
    ///
    /// Nothing is buffered separately: the audit log is the buffer, and a failed delivery
    /// changes nothing here. Meant for a timer — once an hour is plenty.
    Push {
        /// Send rows from this point rather than the whole log. The hub skips what it
        /// already has, so a generous window costs bandwidth and nothing else.
        #[arg(long, value_name = "TIMESTAMP")]
        since: Option<String>,
        /// Send notes instead of audit rows: the ones carrying a bereich, in rings 2 to 4.
        /// A separate flag and a separate egress purpose, because content and evidence are
        /// different decisions. Refused unless allow_note_sync is set.
        #[arg(long)]
        notes: bool,
        /// Only this bereich. Without it, every bereich this store has notes for is offered
        /// and the hub keeps what this device was granted.
        #[arg(long)]
        bereich: Option<String>,
        /// Say what would be sent and send nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Install, inspect or issue a licence.
    Licence {
        #[command(subcommand)]
        command: LicenceCommand,
    },
    /// The certificate this hub serves with: what it is, and how to make a browser accept it.
    Cert {
        #[command(subcommand)]
        command: CertCommand,
    },
    /// Devices, when they were last heard from, and what is wrong with any of them.
    Fleet {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// People and their roles: who administers, who may ask to see activity, who approves.
    Principal {
        #[command(subcommand)]
        command: PrincipalCommand,
    },
    /// Take what the hub holds for this machine, in the bereiche it may receive.
    ///
    /// Timid on purpose: a note this machine changed since the last pull is reported and
    /// left alone, never overwritten. Erasures are reported and only acted on with
    /// --apply-erasures, because deleting a local file because a network message said so is
    /// not something to do quietly.
    Pull {
        /// Also delete notes the hub says were erased.
        #[arg(long)]
        apply_erasures: bool,
        /// Replace this note with the hub's version even though it was changed here. What this
        /// machine wrote is gone after that; copy out first what should stay. Repeatable.
        #[arg(long, value_name = "NOTE")]
        take: Vec<String>,
        /// Say what would happen and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Ask the hub to erase its copy of a note (GDPR Art. 17). Works even where sharing has
    /// since been switched off: withdrawing is not the same act as sharing.
    Erase {
        /// The note's name.
        name: String,
        #[arg(long)]
        bereich: String,
    },
    /// Notes two machines changed without seeing each other, and deciding which stands.
    ///
    /// An editor's work, and needs an editor's credential: a conflict is two note texts,
    /// and `admin` is state only. There is no listing across every bereich, because there
    /// is nobody whose job that would be.
    Conflicts {
        /// One of your bereiche, or all of yours when omitted.
        #[arg(long)]
        bereich: Option<String>,
        /// Settle this one instead of listing. Has to be one of yours.
        #[arg(long, value_name = "ID")]
        resolve: Option<String>,
        /// With --resolve: take the version that was turned away. Without it the held
        /// version stands. Either way the conflict is closed with a record of which way.
        #[arg(long)]
        take_offered: bool,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Which bereich a device may share, and why. Without a grant a device delivers audit
    /// rows and nothing else; rings 0 and 1 are never eligible, whatever is granted.
    Grant {
        #[command(subcommand)]
        command: GrantCommand,
    },
    /// Ask to see activity. Needs an auditor credential, and somebody else to approve it.
    Request {
        /// Why. The countersigner reads this and nothing else decides for them.
        #[arg(long)]
        reason: String,
        /// One device, or all of them when omitted.
        #[arg(long, value_name = "DEVICE")]
        device: Option<String>,
        #[arg(long, value_name = "TIMESTAMP")]
        from: Option<String>,
        #[arg(long, value_name = "TIMESTAMP")]
        to: Option<String>,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Countersign a request. Needs a countersigner credential, and cannot be your own.
    Approve {
        request: String,
        /// How long the window stays open.
        #[arg(long, default_value_t = crate::hub::access::DEFAULT_WINDOW_HOURS)]
        hours: i64,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Every request ever made, and what became of it.
    Requests {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Read the activity an approved request covers, into a directory.
    Disclose {
        request: String,
        #[arg(long, value_name = "PATH")]
        out_dir: PathBuf,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// The hub's own log: roles granted, requests, approvals, disclosures.
    AccessLog {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Re-check every chain the hub holds, against the rows as they are on disk now.
    ///
    /// Exits non-zero when a chain does not hold. Meant for a nightly job: the arrival
    /// check cannot answer whether the database was replaced afterwards.
    Verify {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Write a copy of the record that can be restored, and check the copy.
    ///
    /// Safe while the hub runs. Never writes over an existing file, and exits non-zero when
    /// the copy does not verify. The copy holds every activity row and every shared note, so
    /// keep it where the hub itself is kept.
    Backup {
        /// The file to write, e.g. a dated name on a backup share.
        to: PathBuf,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// How long activity rows are kept, and removing the ones past that.
    ///
    /// Setting a period removes nothing. A purge is written down by one person and carried
    /// out when a countersigner signs it, and every step goes into the hub's own log.
    Retention {
        #[command(subcommand)]
        command: RetentionCommand,
    },
    /// Post what needs the hub's operators to one webhook: countersignatures waiting, the
    /// licence ending, devices gone quiet, governance calls failing. Off until a URL is set.
    Alerts {
        #[command(subcommand)]
        command: AlertsCommand,
    },
    /// What the fleet did in a period, as state: one line per device with its row count
    /// and whether its chain holds.
    ///
    /// Not the rows. Those are activity, and reaching them takes `hub request`, somebody
    /// else's `hub approve`, and `hub disclose` — which writes the same verifiable files
    /// this command used to write for anybody who ran it.
    Report {
        /// Directory to write into. Created if it does not exist.
        #[arg(long, value_name = "PATH")]
        out_dir: PathBuf,
        #[arg(long, value_name = "TIMESTAMP")]
        from: Option<String>,
        #[arg(long, value_name = "TIMESTAMP")]
        to: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Stop a device from sending. Its rows stay: revoking is not a deletion.
    Revoke {
        id: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum InviteCommand {
    /// Write a fleet invitation file.
    Create {
        /// How many projects it may enrol.
        #[arg(long)]
        uses: i64,
        /// How long it works, in days or weeks, at most P90D.
        #[arg(long, default_value = "P14D")]
        expires: String,
        /// Which rollout this is. The log names it for every device it enrolls.
        #[arg(long)]
        label: String,
        /// Address the machines reach the hub at.
        #[arg(long, value_name = "URL")]
        hub_url: String,
        /// Address of the shared inference endpoint, if there is one.
        #[arg(long, value_name = "URL")]
        inference_url: Option<String>,
        /// The file to write. Never written over.
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Every fleet invitation: how often it was used and whether it still works.
    List {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Withdraw a fleet invitation. What it enrolled stays; nobody further gets in.
    Revoke {
        id: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AlertsCommand {
    /// Turn alerts on, or point them at another webhook. Loopback or private range only,
    /// unless --allow-public is given (a team chat's webhook usually is public).
    Set {
        url: String,
        #[arg(long)]
        allow_public: bool,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Turn alerts off.
    Off {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Where alerts go, and what would be posted now.
    Show {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Post everything that needs a person now, due or not: to try the webhook.
    Test {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RetentionCommand {
    /// Set the period, in days, weeks, months or years: P90D, P18M, P2Y.
    Set {
        period: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// The period, what a purge would remove today, and what is waiting to be signed.
    Show {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Write down a purge of every activity row older than the period. Removes nothing yet.
    Propose {
        /// Why, e.g. the clause of the works agreement. The countersigner reads it, and so
        /// does an auditor later.
        #[arg(long)]
        reason: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Countersign a purge, which carries it out at once. Needs a countersigner, and not the
    /// person who proposed it.
    Approve {
        id: String,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Every purge: when, why, who signed, and how many rows went.
    List {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CertCommand {
    /// Where the certificate is, what its fingerprint is, and what to do with it.
    Show {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Write a copy somewhere it can be handed out: a share, a group policy, an email.
    /// Only the certificate; the key stays where it is.
    Export {
        /// Where to write it. The file is a public thing — it is what the hub shows every
        /// machine that connects to it.
        to: PathBuf,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum LicenceCommand {
    /// Put a licence into this hub's record.
    Install {
        path: PathBuf,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// What the installed licence says, and how long it has left.
    Show {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Make a key pair. The issuer keeps the private half; the public half belongs in the
    /// binary, which means a rebuild — that is the point of a trust anchor.
    Keygen,
    /// Sign a licence. Needs the private key, so this is the issuer's command, not a
    /// customer's.
    Issue {
        /// File holding the signing key as hex. Never passed on the command line, where it
        /// would end up in the shell history and in `ps`.
        #[arg(long, value_name = "PATH")]
        key_file: PathBuf,
        #[arg(long)]
        customer: String,
        #[arg(long)]
        seats: usize,
        /// RFC 3339. Defaults to now.
        #[arg(long, value_name = "TIMESTAMP")]
        from: Option<String>,
        /// RFC 3339, inclusive.
        #[arg(long, value_name = "TIMESTAMP")]
        until: String,
        /// Where to write it. Prints to stdout when absent.
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CanaryCommand {
    /// Make a decoy value, file it in a note that reads like the real thing (tagged
    /// `canary`), and start watching for it.
    Plant {
        #[arg(long, value_enum, default_value = "api-key")]
        kind: crate::canary::Kind,
        /// What it is for, in your words; shown in lists and alerts, never in the note.
        #[arg(long)]
        label: Option<String>,
        #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(2..=4))]
        ring: u8,
    },
    /// The decoys, with their hits. Never the values.
    List,
    /// Take one away, by fingerprint or note name; its note is erased.
    Remove { which: String },
    /// Hand every decoy to AgentGuard, so it watches its agents for them too. Needs
    /// `[governance] url` and a key with the scope `koeder:write`.
    Push,
}

#[derive(Debug, Subcommand)]
pub enum McpClientCommand {
    /// Register a client and print its token. The token is shown once and not stored.
    Add {
        name: String,
        /// When the token stops working: a period (P30D, P6M, P1Y), a date (2027-03-31) or
        /// a timestamp. Without it the token works until it is removed.
        #[arg(long)]
        expires: Option<String>,
    },
    /// The registered clients, by name.
    List,
    /// Remove a client; its token stops working at the next request.
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
pub enum GrantCommand {
    /// Grant a device one bereich, in one direction.
    Add {
        #[arg(long, value_name = "DEVICE")]
        device: String,
        #[arg(long)]
        bereich: String,
        /// send, receive or both. Receiving admits foreign content and sending discloses
        /// your own; they are different risks, so they are separate rights.
        #[arg(long, default_value = "both")]
        direction: String,
        /// Why this department may share with that one. A countersigner or an auditor reads
        /// this later, and under Art. 5(1)(b) GDPR a purpose nobody wrote down is one that
        /// cannot be shown.
        #[arg(long)]
        reason: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Countersign a grant so it takes effect. Needs a countersigner, and not the one who
    /// wrote it.
    ///
    /// A bereich takes two people on purpose: whoever runs the hub can register a device
    /// and read its token out of the invitation file, so if that same person could point a
    /// bereich at it, every note text on the hub would be one form away from them.
    Approve {
        id: String,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// What has been granted, to whom, and what was withdrawn.
    List {
        /// One device, or all of them when omitted.
        #[arg(long, value_name = "DEVICE")]
        device: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Withdraw a grant. The record of it stays; what stops is future delivery.
    Revoke {
        id: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PrincipalCommand {
    /// Put a person in charge of a bereich. Only an `editor` has these: seeing note text is
    /// not part of running the machine, so an administrator gets none. It takes effect when
    /// a countersigner signs it (`principal approve`).
    Assign {
        #[arg(long, value_name = "PRINCIPAL")]
        principal: String,
        #[arg(long)]
        bereich: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Countersign an editor's bereich, which makes it take effect. Needs a countersigner,
    /// and not the person who wrote it.
    Approve {
        #[arg(long, value_name = "PRINCIPAL")]
        principal: String,
        #[arg(long)]
        bereich: String,
        /// The credential. `-` reads it from stdin; on the command line it shows in `ps`.
        #[arg(long, value_name = "TOKEN", env = "CYBERBRAIN_HUB_PRINCIPAL_TOKEN")]
        as_: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Take a bereich away from an editor.
    Unassign {
        #[arg(long, value_name = "PRINCIPAL")]
        principal: String,
        #[arg(long)]
        bereich: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    /// Register a person and print their credential once.
    Add {
        name: String,
        /// admin | auditor | countersigner | editor
        #[arg(long)]
        role: String,
        /// When the credential stops working: a period (P90D, P1Y), a date (2027-03-31) or a
        /// timestamp. Without it the credential works until it is revoked.
        #[arg(long)]
        expires: Option<String>,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    List {
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
    Revoke {
        id: String,
        #[arg(long, value_name = "PATH")]
        data: Option<PathBuf>,
    },
}

/// `--stand`, `--valid-from`, `--invalid-at`, `invalidate --at`: a date or a timestamp.
fn moment(s: &str) -> Result<jiff::Timestamp, String> {
    cyberbrain_core::types::moment::parse(s)
}
