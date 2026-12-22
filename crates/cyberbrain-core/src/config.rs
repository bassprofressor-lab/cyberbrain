//! `<store>/cyberbrain.toml` (SPEC §4, §7, §11, §12).
//!
//! A missing file yields [`Config::default`]. A malformed file is `Error::Config` and the
//! message names the file and the offending key. Unknown keys are errors too: a typo in
//! `allow_public_endpoint` that silently reverts to the default is exactly the kind of
//! quiet failure this project exists to avoid — even if, in that particular case, the
//! default is the safe one.
//!
//! [`DEFAULT_TOML`] is the documented file `init` writes; it parses to `Config::default()`
//! and a test pins that equivalence, so the comments in it cannot drift from the code.

use crate::error::{Error, Result};
use crate::path::Slash;
use crate::types::Ring;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// File name inside the store.
pub const CONFIG_FILE: &str = "cyberbrain.toml";

/// Default store directory, relative to the project root (SPEC §4).
pub const DEFAULT_STORE_DIR: &str = ".cyberbrain";

/// The inference base URL every OpenAI-compatible local server answers on by default
/// (SPEC §11).
pub const DEFAULT_INFERENCE_URL: &str = "http://127.0.0.1:11434/v1";

/// Combined size cap for rings 0 and 1, in approximate tokens (SPEC §3.2).
pub const DEFAULT_RESIDENT_CAP_TOKENS: usize = 8192;

/// Compliance profile (SPEC §12). `Off` compiles the checks in and disables them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyProfile {
    Eu,
    Ch,
    Off,
}

impl PolicyProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyProfile::Eu => "eu",
            PolicyProfile::Ch => "ch",
            PolicyProfile::Off => "off",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where this configuration lives: the store root. Not a key in the file — a file
    /// inside the store naming a different store would be nonsense — but filled in by
    /// [`Config::load`] so every consumer has one place to ask.
    #[serde(skip)]
    pub store: PathBuf,
    pub rings: RingsConfig,
    pub handoff: HandoffConfig,
    pub prompt_rules: PromptRulesConfig,
    pub retrieval: RetrievalConfig,
    pub embedding: EmbeddingConfig,
    pub inference: InferenceConfig,
    pub transcription: TranscriptionConfig,
    pub policy: PolicyConfig,
    pub hub: HubConfig,
    pub governance: GovernanceConfig,
    pub provenance: ProvenanceConfig,
    pub clients: ClientsConfig,
    pub audit: AuditConfig,
    /// Keys this store's file sets to `true` that its user did not grant in the waivers file,
    /// and which [`Config::load`] therefore switched off (0.8.2, see [`crate::waivers`]). Not
    /// a key in the file: a store cannot declare its own waivers granted.
    #[serde(skip)]
    pub waivers_ignored: Vec<String>,
    /// Why the waivers file could not be used, when it exists and could not be read or parsed.
    /// Then nothing in it counts.
    #[serde(skip)]
    pub waivers_problem: Option<String>,
}

/// What a client may see and write (2026-10-03).
///
/// `bereiche` maps a client — the actor as the audit log writes it, `agent:mcp:seo` — to the
/// bereiche it is limited to. Such a client recalls only notes in them (a note without a
/// bereich is outside every limit), cannot expand a citation outside them, cannot search the
/// code index, and writes only into them: with one bereich listed an unset one is filled in,
/// with several it must name one. A client not listed is unlimited, as before, unless
/// `unlisted = "nothing"` (2026-11-07): then an agent not listed sees and writes nothing. That
/// is for a store several people reach over `mcp --http`, where a token created and forgotten
/// here would otherwise open the whole store. The operator is not an agent and stays unlimited.
///
/// ```toml
/// [clients]
/// unlisted = "nothing"
///
/// [clients.bereiche]
/// "agent:mcp:seo" = ["seo"]
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClientsConfig {
    pub unlisted: Unlisted,
    pub bereiche: std::collections::BTreeMap<String, Vec<String>>,
}

/// What an agent not named in `[clients.bereiche]` may see.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unlisted {
    /// Everything, as before 2026-11-07.
    #[default]
    Unlimited,
    /// Nothing: an empty list of bereiche.
    Nothing,
}

/// What the audit log records beyond writes, erasures and egress (2026-11-08).
///
/// `searches` decides which searches leave a row (`search.access`): who searched, with which
/// tool, the bereich asked for, the bereiche of what came back and how many hits. Never the
/// query in clear: a keyed hash says which searches were the same (SPEC §12.6.3). The rows
/// go to a log of their own, `search-audit.db`, kept for `search_retention_days`.
///
/// ```toml
/// [audit]
/// searches = "limited"         # "all" | "off"
/// search_retention_days = 365   # then deleted, with a report in the main log
/// ```
///
/// Not written into a fresh store's file, so a store without the section stays readable by
/// older binaries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditConfig {
    pub searches: SearchAudit,
    /// Days a `search.access` row is kept in the search log before it is deleted; a signed
    /// report of each deletion stays in the main log for good. 0 deletes at the next open.
    pub search_retention_days: u32,
}

/// A year: long enough to answer "who looked at this file" for the period a firm is usually
/// asked about, short enough not to become a standing record of everybody's working day.
pub const DEFAULT_SEARCH_RETENTION_DAYS: u32 = 365;

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            searches: SearchAudit::default(),
            search_retention_days: DEFAULT_SEARCH_RETENTION_DAYS,
        }
    }
}

/// Which searches the audit log records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchAudit {
    /// Those of clients `[clients]` limits to bereiche, and nobody else's. The default: a
    /// store that limits nobody records no searches, so the hooks of a single user do not
    /// put a row into the log for every prompt; a store that does limit somebody is one
    /// several people share, and there a limit nobody can account for afterwards is half a
    /// limit.
    #[default]
    Limited,
    /// Every search, the operator's and the hooks' as well.
    All,
    /// None.
    Off,
}

impl SearchAudit {
    pub fn as_str(self) -> &'static str {
        match self {
            SearchAudit::Limited => "limited",
            SearchAudit::All => "all",
            SearchAudit::Off => "off",
        }
    }
}

/// Clients whose writes are content from outside, whatever they say (C4, 2026-10-03).
///
/// `trust:untrusted` (see `provenance`) is set by whoever files the content, so an
/// integration that forgets it, or an agent talked out of it, files outside text as a
/// trusted note. Named here, a client cannot: every note it writes or proposes is stamped
/// `trust:untrusted` and `src:<client>`, a `trust:trusted` it sends is dropped, and the note
/// waits in `proposals/` for a person (SPEC §8.0.4).
///
/// Names are the actor as the audit log writes it: `agent:<CYBERBRAIN_AGENT>` for a CLI
/// agent, `agent:mcp:<name>` for `cyberbrain mcp --client <name>`, `mcp` for every MCP
/// client without a name. Not written into a fresh store's file: a store without the
/// section stays readable by older binaries.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProvenanceConfig {
    pub untrusted_clients: Vec<String>,
}

/// Where the pre-tool-use hook asks before a tool call runs (AgentGuard, 2026-09-25).
///
/// The key is deliberately **not** here, for the reason the hub token is not: this file sits
/// in the store and a store lives in a repository. It is read from `CYBERBRAIN_AGENTGUARD_KEY`
/// or `~/.config/cyberbrain/agentguard.key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GovernanceConfig {
    /// Base URL of the service. `None`: no tool call is sent anywhere.
    pub url: Option<String>,
    /// The tenant and agent the calls are reported as; the key must be bound to the agent.
    pub tenant: String,
    pub agent_id: String,
    /// `shadow`: the answer is recorded and never stops anything, and an unreachable service
    /// stops nothing either. `enforce`: deny and ask are carried out, and an unreachable
    /// service lets reads through and asks about everything else.
    pub mode: GovernanceMode,
    /// How long a tool call waits for the answer before it counts as unreachable.
    pub timeout_ms: u64,
    /// The tools whose calls are sent (F3, 2026-11-04). A name matches exactly; a name ending
    /// in `*` matches by prefix, so `mcp__*` is every MCP tool and `mcp__github__*` one
    /// server's. The default is the list the hook has always sent. A tool added here reaches
    /// the hook only once `cyberbrain install` has widened the pre-tool-use matcher, which it
    /// does from this list; until then the session start names the drift.
    pub tools: Vec<String>,
}

/// The tools sent to the governance service unless `[governance] tools` says otherwise.
/// PowerShell and WebSearch since 2026-11-28 (Prüfung gegen Claude Code 2.1.332): PowerShell is the
/// default shell on Windows, and a search query is a way out for data as much as a fetch is.
pub const GOVERNED_TOOLS_DEFAULT: [&str; 8] = [
    "Bash",
    "PowerShell",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
];

impl Default for GovernanceConfig {
    fn default() -> Self {
        Self {
            url: None,
            tenant: String::new(),
            agent_id: "claude-code".to_string(),
            mode: GovernanceMode::Shadow,
            timeout_ms: 1000,
            tools: GOVERNED_TOOLS_DEFAULT.map(String::from).to_vec(),
        }
    }
}

impl GovernanceConfig {
    /// Whether a call of `tool` is sent.
    pub fn governs(&self, tool: &str) -> bool {
        self.tools.iter().any(|t| match t.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => t == tool,
        })
    }
}

/// Whether `entry` is a usable `[governance] tools` entry: letters, digits, `_` and `-`, and at
/// most one `*`, at the end. Anything else would also be read as a regular expression by the
/// harness's matcher.
pub fn valid_tool_pattern(entry: &str) -> bool {
    let name = entry.strip_suffix('*').unwrap_or(entry);
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GovernanceMode {
    #[default]
    Shadow,
    Enforce,
}

/// Where this store delivers its audit rows, if anywhere.
///
/// The token is deliberately **not** here. This file sits inside the store, and a store is
/// meant to live in a repository — a credential in it would be committed by the second
/// person who ran `git add .`. It goes in the user's own configuration directory instead,
/// or in `CYBERBRAIN_HUB_TOKEN`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HubConfig {
    /// Base URL of the hub. `None` means this store was never enrolled and sends nothing.
    pub url: Option<String>,
    /// The hub must be loopback or private-range unless this is set, the same rule as the
    /// inference endpoint and for the same reason.
    pub allow_public_hub: bool,
    /// Whether this store shares its notes with the hub, not only its audit rows. Off by
    /// default and separate from enrolment: being enrolled is a decision about evidence,
    /// sharing notes is a decision about content, and one must not become the other by
    /// upgrade. Rings 0 and 1 never travel regardless of this.
    #[serde(default)]
    pub allow_note_sync: bool,
    /// Device id, for the operator's benefit when reading the file. The token is what
    /// authenticates; this only says which device this store believes it is.
    pub device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RingsConfig {
    /// Rings 0 and 1 together may not exceed this many (approximate) tokens. Enforced at
    /// write time (SPEC §3.2).
    pub resident_cap_tokens: usize,
}

/// The newest handoff note, shown at session start beside the resident rings (2026-10-01).
///
/// A handoff is written at the end of one session for the start of the next: what was done,
/// what to run first, what is open. Kept in ring 2 or 3 it is found only by somebody who
/// already thinks to ask for it, and a fresh session does not. Moving it into ring 1 would
/// make it the operator's to write and resident forever, which a note that is stale by the
/// next evening should not be.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HandoffConfig {
    /// A note in ring 2 or 3 counts as a handoff when its name contains one of these,
    /// ignoring case. Empty: no handoff is ever shown.
    pub name_contains: Vec<String>,
    /// A handoff whose `updated` is older than this is not shown. A week-old handoff is a
    /// record, not a plan, and presenting it as the latest misleads.
    pub max_age_days: u32,
    /// Blocks beyond this many (approximate) tokens are left out, with their citations
    /// listed so the rest can be expanded with `recall --id`.
    pub max_tokens: usize,
}

/// Rules the user gave, matched against each prompt and injected with it (2026-12-11).
///
/// Notes carrying `tag` are a small, deliberately marked set: what the user said must hold.
/// `user-prompt-submit` searches only that set, lexically, and injects the blocks that share
/// at least `min_terms` words with the prompt, at most `max_notes` notes and `max_tokens`
/// tokens, each citation once per session. A subagent gets the ones its session was shown.
/// An empty `tag` turns all of it off.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PromptRulesConfig {
    /// Notes with this tag are the rules. Empty: nothing is matched or injected.
    pub tag: String,
    /// At most this many notes per prompt, one block each.
    pub max_notes: usize,
    /// At most this many (approximate) tokens per prompt, and for a subagent's start.
    pub max_tokens: usize,
    /// A block counts only when this many distinct prompt words (four characters or more,
    /// as prefixes) occur in its text or its note's name.
    pub min_terms: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetrievalConfig {
    /// Lexical candidates from FTS5 (SPEC §7 step 1).
    pub k_lex: usize,
    /// Semantic candidates by cosine (SPEC §7 step 2).
    pub k_sem: usize,
    /// Results returned (SPEC §7 step 5).
    pub n: usize,
    /// The constant in reciprocal rank fusion, `1 / (rrf_k + rank)` (SPEC §7 step 3).
    pub rrf_k: u32,
    /// Multiplier per ring 0..4 after fusion (SPEC §7 step 4).
    pub ring_weights: [f32; 5],
}

impl RetrievalConfig {
    pub fn weight(&self, ring: Ring) -> f32 {
        self.ring_weights[ring.as_u8() as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingConfig {
    /// Directory holding the model artefact. Relative paths are relative to the store.
    pub model_path: PathBuf,
    /// Embedding profile the vectors must match (SPEC §5). Interpreted by
    /// `cyberbrain-embed`; the index refuses to compare vectors from a different one.
    pub profile: String,
    /// Where the model artefact may be fetched from, if it is missing. The egress gate
    /// permits `ModelDownload` only towards this exact host, so an empty value means the
    /// artefact must be placed by hand and nothing may be downloaded at all.
    pub model_source: Option<String>,
    /// Whether the operator has agreed to that one download (SPEC §12.1: "once, on
    /// explicit consent"). Persisted rather than held in memory, because consent that is
    /// forgotten on restart gets asked for again until somebody clicks it away.
    pub model_download_consent: bool,
    /// Who produces the vectors. `model2vec` (the default) reads the artefact under
    /// `model_path` in process. `ollama` asks a local Ollama for them, configured under
    /// `[embedding.ollama]`; `openai` asks any OpenAI-compatible server (LM Studio,
    /// llama.cpp, vLLM), configured under `[embedding.openai]`. With either, the artefact keys
    /// above are not read.
    pub backend: EmbeddingBackend,
    /// Settings for `backend = "ollama"`. Required there, ignored otherwise.
    pub ollama: Option<OllamaEmbeddingConfig>,
    /// Settings for `backend = "openai"`. Required there, ignored otherwise.
    pub openai: Option<OpenAiEmbeddingConfig>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EmbeddingBackend {
    /// Static token embeddings from a hash-verified artefact, in process (SPEC §6).
    #[default]
    Model2vec,
    /// A transformer embedding model served by a local Ollama (`POST /api/embed`).
    Ollama,
    /// An embedding model behind a local OpenAI-compatible server (`POST /v1/embeddings`).
    #[serde(rename = "openai")]
    OpenAi,
}

/// An embedding model behind a local OpenAI-compatible server: LM Studio, llama.cpp
/// (`llama-server --embeddings`), vLLM, or Ollama's own `/v1`.
///
/// These servers do not say which weights they serve, so `fingerprint` stands where the
/// Ollama digest stands: the SHA-256 of the vector the server returns for a fixed sentence,
/// rounded (SPEC §6.7). `cyberbrain fingerprint-embedding` computes it. A server answering
/// with another is refused, never silently mixed into the index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenAiEmbeddingConfig {
    /// Base URL with `/v1`, e.g. `http://127.0.0.1:1234/v1`. Held to the same address rules
    /// as `inference.base_url`. No default: there is no one port these servers agree on.
    pub base_url: String,
    /// Model name as `GET {base_url}/models` lists it.
    pub model: String,
    /// Vector dimension the model returns. Part of the profile; a different answer is refused.
    pub dim: usize,
    /// 64 hex digits from `cyberbrain fingerprint-embedding`. Empty until then, and nothing
    /// is embedded while it is.
    pub fingerprint: String,
    /// Prepended to every query.
    pub query_prefix: String,
    /// Prepended to every block.
    pub document_prefix: String,
    /// Blocks per request during a scan.
    pub batch: usize,
    /// Per-request timeout. A cold model load is part of the first request.
    pub timeout_ms: u64,
    /// Name of an environment variable holding a key (vLLM `--api-key`), sent as a bearer
    /// token. The name, never the key: this file lives in the store, the store in a repository.
    pub api_key_env: String,
}

impl Default for OpenAiEmbeddingConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            dim: 0,
            fingerprint: String::new(),
            query_prefix: String::new(),
            document_prefix: String::new(),
            batch: 32,
            timeout_ms: 120_000,
            api_key_env: String::new(),
        }
    }
}

impl OpenAiEmbeddingConfig {
    /// As [`OllamaEmbeddingConfig::profile_id`]: model, fingerprint, dimension and the document
    /// prefix, which changes every stored vector. Neither the query prefix nor the address is
    /// in it: moving the same model to another port must not wipe the index.
    pub fn profile_id(&self) -> String {
        let settings = blake3::hash(self.document_prefix.as_bytes()).to_hex();
        let fp: String = self
            .fingerprint
            .trim()
            .chars()
            .take(12)
            .collect::<String>()
            .to_ascii_lowercase();
        format!(
            "openai-{}-{fp}-d{}-{}",
            self.model,
            self.dim,
            &settings[..12]
        )
    }
}

/// A transformer embedding model behind a local Ollama.
///
/// Measured on this project's own notes (2026-10-08, 34 questions, dense only): potion-
/// multilingual-128M found the right note in the top three for 65 % of them,
/// embeddinggemma:300m-qat-q4_0 for 94 %. The price is a forward pass per block: about 20 ms
/// per query and ten minutes for a full rebuild of ~5 400 blocks on a 12-core CPU.
///
/// What the model2vec manifest does for the artefact, `digest` does here: the vectors are
/// only as comparable as the weights behind a tag, and a tag can be pulled again and point
/// at different ones. The digest is what Ollama reports for the model; a server answering
/// with another is refused, never silently mixed into the index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OllamaEmbeddingConfig {
    /// Ollama's own base URL, without `/v1`: the embedding route and the digest are not part
    /// of the OpenAI surface. Held to the same address rules as `inference.base_url`.
    pub base_url: String,
    /// Model tag as Ollama lists it, e.g. `embeddinggemma:300m-qat-q4_0`.
    pub model: String,
    /// Digest of the weights blob Ollama loads for the model: the hex after `sha256-` in the
    /// `FROM` line of `ollama show --modelfile <model>`. Not the digest `ollama list` shows,
    /// which names a manifest and, since Ollama 0.40, can appear twice for one tag.
    pub digest: String,
    /// Vector dimension the model returns. Part of the profile; a different answer is refused.
    pub dim: usize,
    /// Prepended to every query. EmbeddingGemma is trained with `task: search result | query: `.
    pub query_prefix: String,
    /// Prepended to every block. EmbeddingGemma: `title: none | text: `.
    pub document_prefix: String,
    /// Context window per input, in the model's tokens. Longer blocks are truncated to it.
    pub num_ctx: u32,
    /// Blocks per request during a scan.
    pub batch: usize,
    /// Per-request timeout. A cold model load is part of the first request.
    pub timeout_ms: u64,
    /// How long Ollama keeps the model in memory after a request (Ollama's own syntax,
    /// `"30m"`, `"-1"` for always). The first query after it was unloaded pays about a
    /// second for the load; its default of five minutes made that most queries here.
    pub keep_alive: String,
}

impl Default for OllamaEmbeddingConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:11434".into(),
            model: String::new(),
            digest: String::new(),
            dim: 0,
            query_prefix: String::new(),
            document_prefix: String::new(),
            num_ctx: 512,
            batch: 32,
            timeout_ms: 120_000,
            keep_alive: "30m".into(),
        }
    }
}

impl OllamaEmbeddingConfig {
    /// The one identity the index stores for vectors from this model (SPEC §6.4): model,
    /// digest, dimension and everything that changes a stored vector. The query prefix is
    /// left out on purpose, because it changes no stored vector; editing it must not wipe
    /// the index.
    pub fn profile_id(&self) -> String {
        let mut h = blake3::Hasher::new();
        h.update(self.document_prefix.as_bytes());
        h.update(&[0]);
        h.update(&self.num_ctx.to_le_bytes());
        let settings = h.finalize().to_hex();
        // Normalised the way the digest check compares it, so the same weights written as
        // `sha256:ABC…` and `abc…` are one profile. Raw, the prefix ate seven of the twelve
        // characters, left five hex digits to tell models apart and rebuilt the index for
        // a spelling change.
        let digest = self.digest.trim();
        let digest = digest.strip_prefix("sha256:").unwrap_or(digest);
        let digest: String = digest
            .chars()
            .take(12)
            .collect::<String>()
            .to_ascii_lowercase();
        format!(
            "ollama-{}-{digest}-d{}-{}",
            self.model,
            self.dim,
            &settings[..12]
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InferenceConfig {
    /// OpenAI-compatible base URL (SPEC §11).
    pub base_url: String,
    /// Off by default: the base URL must be loopback or a private range unless the
    /// operator says otherwise, explicitly, here.
    pub allow_public_endpoint: bool,
    /// Permits `100.64.0.0/10`. That range is carrier-grade NAT, where an address is
    /// usually somebody else's machine, but it is also what overlay networks such as
    /// Tailscale hand out to reach your own GPU box. The two are indistinguishable from
    /// the address alone, so this is its own switch rather than being folded into
    /// `allow_public_endpoint`: a setting whose name misdescribes what the operator is
    /// agreeing to is a consent failure, not a convenience.
    #[serde(default)]
    pub allow_overlay_network: bool,
    /// Model name sent to the endpoint. `None` lets the server pick its default.
    pub model: Option<String>,
    /// Per-request timeout. The LLM layer is optional; it must never hang a core path.
    pub timeout_ms: u64,
    /// How long a recall may wait for the contradiction check before it hands the hits over
    /// unchecked. Separate from `timeout_ms` because the two answer different questions:
    /// that one is how long a call may take, this one is how long a *person* waits for
    /// hits that were ready in milliseconds. On a CPU-only box one check over eight blocks
    /// took 126 s here, so the whole recall did too, while the search itself cost 3 ms.
    /// A skipped check is said out loud in the caveats, and 0 means wait as long as
    /// `timeout_ms` allows.
    #[serde(default = "default_contradiction_budget_ms")]
    pub contradiction_budget_ms: u64,
    /// cgroup v2 directory of the process serving `base_url`, when it is on this machine
    /// and the operator wants its CPU and memory attributed exactly. Something like
    /// `/sys/fs/cgroup/system.slice/docker-<id>.scope`. Left unset, the load page still
    /// shows machine-wide figures and says that they are machine-wide. It is configured
    /// rather than detected because the only automatic route runs through a container
    /// runtime's proxy process, and an attribution that is wrong but looks exact is worse
    /// than none.
    #[serde(default)]
    pub load_cgroup: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    pub profile: PolicyProfile,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            store: PathBuf::from(DEFAULT_STORE_DIR),
            rings: RingsConfig::default(),
            handoff: HandoffConfig::default(),
            prompt_rules: PromptRulesConfig::default(),
            retrieval: RetrievalConfig::default(),
            embedding: EmbeddingConfig::default(),
            inference: InferenceConfig::default(),
            transcription: TranscriptionConfig::default(),
            policy: PolicyConfig::default(),
            hub: HubConfig::default(),
            governance: GovernanceConfig::default(),
            provenance: ProvenanceConfig::default(),
            clients: ClientsConfig::default(),
            audit: AuditConfig::default(),
            waivers_ignored: Vec::new(),
            waivers_problem: None,
        }
    }
}

impl Default for RingsConfig {
    fn default() -> Self {
        Self {
            resident_cap_tokens: DEFAULT_RESIDENT_CAP_TOKENS,
        }
    }
}

impl Default for HandoffConfig {
    fn default() -> Self {
        Self {
            name_contains: vec!["handoff".to_string()],
            max_age_days: 7,
            max_tokens: 200,
        }
    }
}

impl Default for PromptRulesConfig {
    fn default() -> Self {
        Self {
            tag: String::new(),
            max_notes: 3,
            max_tokens: 600,
            min_terms: 2,
        }
    }
}

impl RetrievalConfig {
    /// How many hits an answer has when nobody asks for a number.
    ///
    /// `n = 8` reads as 7. Every `init` up to 0.13.3 wrote that line, so it says which version
    /// made the store and nothing about a choice. Since compaction snapshots are left out,
    /// eight hits are 9 % more text than eight were before, in every search of every session;
    /// seven are 4 % less. Any other number is taken as it stands.
    pub fn hits(&self) -> usize {
        if self.n == 8 { 7 } else { self.n }
    }
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            k_lex: 50,
            k_sem: 50,
            n: 7,
            rrf_k: 60,
            ring_weights: [
                Ring::Invariant.weight(),
                Ring::Protocol.weight(),
                Ring::Knowledge.weight(),
                Ring::Session.weight(),
                Ring::External.weight(),
            ],
        }
    }
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            model_path: PathBuf::from("models/model2vec"),
            profile: "static-model2vec".to_string(),
            model_source: None,
            model_download_consent: false,
            backend: EmbeddingBackend::Model2vec,
            ollama: None,
            openai: None,
        }
    }
}

/// Three seconds: long enough for a small model on a GPU to answer over eight blocks,
/// short enough that a person does not think the tool hung.
fn default_contradiction_budget_ms() -> u64 {
    3_000
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_INFERENCE_URL.to_string(),
            allow_public_endpoint: false,
            allow_overlay_network: false,
            model: None,
            timeout_ms: 30_000,
            contradiction_budget_ms: default_contradiction_budget_ms(),
            load_cgroup: None,
        }
    }
}

/// Speech to text through a local whisper.cpp server (2026-10-26).
///
/// Off until `base_url` is set: no address is validated and nothing is contacted before
/// the operator names one, as the inference layer waits for `inference.model`. The model is
/// whatever the server was started with; `model_label` only names it in the audit log and
/// in the header of a transcribed note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TranscriptionConfig {
    /// Base URL of `whisper-server`, e.g. `http://127.0.0.1:8178`. `None` turns
    /// transcription off.
    pub base_url: Option<String>,
    /// Spoken language as a whisper code, or `auto`.
    pub language: String,
    pub model_label: String,
    /// Whole-request timeout. An hour of speech is about 15 minutes on a 12-core CPU.
    pub timeout_ms: u64,
    /// The largest recording accepted, in megabytes, from the CLI and from the browser.
    pub max_upload_mb: u64,
    // No waivers of its own: the egress register decides public and overlay addresses by
    // `inference.allow_public_endpoint` and `inference.allow_overlay_network`, so a second
    // pair here would read as consent and change nothing. The recording is the same kind
    // of egress as a prompt, and one agreement covers both.
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            base_url: None,
            language: "de".into(),
            model_label: "large-v3-turbo".into(),
            timeout_ms: 1_800_000,
            max_upload_mb: 200,
        }
    }
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            profile: PolicyProfile::Eu,
        }
    }
}

/// The documented default configuration, as written by `cyberbrain init`. Parses to
/// `Config::default()` — pinned by a test.
pub const DEFAULT_TOML: &str = r#"# Cyberbrain configuration. Every key below is optional; a missing key takes the
# default shown here. Unknown keys are an error, so a typo cannot silently revert a
# setting to its default.

[rings]
# Rings 0 and 1 are injected into every session, so together they carry a hard cap,
# in approximate tokens. Exceeding it fails the write; nothing is truncated at read time.
resident_cap_tokens = 8192

[handoff]
# Session start also shows the newest note in ring 2 or 3 whose name contains one of these
# (ignoring case), so a session finds what the previous one left for it without having to
# know to ask. It is shown as what it is: ring 2 or 3, dated, outranked by rings 0 and 1.
# An empty list turns this off.
name_contains = ["handoff"]
# Older than this, a handoff is not shown at all.
max_age_days = 7
# Longer than this (approximate tokens), the remaining blocks are listed by citation only.
# The first block is always shown. Every token here is paid on every request of the session,
# so the default shows the opening block and points at the rest.
max_tokens = 200

[prompt_rules]
# Notes carrying this tag are rules the user gave. Each prompt is matched against them
# (lexically, only within that set) and the blocks that fit are injected with it, each
# citation once per session; a subagent gets the ones its session was shown. Empty: off.
tag = ""
# At most this many notes, one block each, per prompt.
max_notes = 3
# At most this many approximate tokens per prompt, and for a subagent's start.
max_tokens = 600
# A block fits only when this many distinct prompt words (four characters or more, matched
# as prefixes) occur in its text or its note's name. Keeps short filler words out.
min_terms = 2

[retrieval]
# Hybrid search: lexical (BM25) and semantic candidates, fused by reciprocal rank
# fusion, weighted by ring, top n returned.
k_lex = 50
k_sem = 50
n = 7
rrf_k = 60
# Multiplier per ring 0..4 after fusion. Lower rings are more trusted.
ring_weights = [1.15, 1.10, 1.00, 0.92, 0.80]

[embedding]
# Directory of the model artefact, relative to the store unless absolute.
model_path = "models/model2vec"
# Profile id the stored vectors must match; a mismatch disables semantic search loudly.
profile = "static-model2vec"
# Where the artefact may be fetched from if it is missing. The egress gate permits a model
# download towards this exact host and nowhere else. Left unset, nothing may be downloaded
# and the artefact has to be placed by hand.
# model_source = "https://example.org/potion-base-8M"
# Your agreement to that one download. It is stored rather than asked each run, because
# consent that is forgotten on restart just gets clicked away.
model_download_consent = false
# Who produces the vectors: "model2vec" (the artefact above, in process), "ollama" (a local
# Ollama, under [embedding.ollama]) or "openai" (any OpenAI-compatible server: LM Studio,
# llama.cpp, vLLM). Same address rules as [inference], every request in the audit log.
# backend = "model2vec"
#
# [embedding.openai]
# base_url = "http://127.0.0.1:1234/v1"
# model = "text-embedding-embeddinggemma-300m"   # as GET <base_url>/models names it
# dim = 768
# The server names no weights; this pins them instead. `cyberbrain fingerprint-embedding`
# prints it. A server answering with another is refused, never mixed into the index.
# fingerprint = ""
# query_prefix = "task: search result | query: "
# document_prefix = "title: none | text: "
# The NAME of an environment variable holding a key (vLLM --api-key), never the key itself.
# api_key_env = ""

[inference]
# OpenAI-compatible endpoint for the optional local LLM layer (Ollama, LM Studio,
# NVIDIA PAIR, vLLM, llama.cpp ...). Must be loopback or a private range unless
# allow_public_endpoint is set. Every call is recorded in the audit log.
base_url = "http://127.0.0.1:11434/v1"
allow_public_endpoint = false

# Permits 100.64.0.0/10. That is carrier-grade NAT, where an address usually belongs to
# somebody else, but it is also the range Tailscale and similar overlays hand out for your
# own machines. Turn this on only if you know the endpoint is yours.
allow_overlay_network = false
# model = "qwen3:8b"
timeout_ms = 30000
# How long a recall waits for the contradiction check. The hits are ready in milliseconds;
# this is the wait a person notices. Over budget, the hits come back with a caveat saying
# the check did not run. 0 waits as long as timeout_ms.
contradiction_budget_ms = 3000
# cgroup v2 directory of the process serving base_url, when it runs on this machine and you
# want the load page to attribute its CPU and memory exactly rather than machine-wide. The
# page asks for this by name, and until now the only place the name appeared was a doc
# comment in the source. Configured and not detected on purpose: the automatic route runs
# through a container runtime's proxy process, and an attribution that is wrong but looks
# exact is worse than none.
# load_cgroup = "/sys/fs/cgroup/system.slice/docker-<id>.scope"

[transcription]
# Speech to text with a local whisper.cpp server (`whisper-server --convert`), for
# `cyberbrain transcribe` and the dictation button in the web UI. Off until base_url is
# set. Same rule as [inference]: loopback or a private range only, every call audited,
# and the waivers there (allow_public_endpoint, allow_overlay_network) apply here too.
# base_url = "http://127.0.0.1:8178"
language = "de"
# Names the model the server was started with, for the audit log and the note header.
model_label = "large-v3-turbo"
timeout_ms = 1800000
max_upload_mb = 200

[hub]
# Set by `cyberbrain hub enrol <invitation>`. Without a url this store sends nothing, and
# `audit-sync` shows as disabled in `cyberbrain policy egress`. The device token is not
# here on purpose: this file lives in the store, and a store lives in a repository.
# url = "https://hub.example.internal:7788"
allow_public_hub = false
# Share notes with the hub, not only audit rows. Off until somebody decides otherwise:
# enrolling a store is about evidence, sharing its notes is about content. Rings 0 and 1
# stay on this machine either way, and so does any note without a `bereich`.
allow_note_sync = false

[policy]
# eu | ch | off. "off" compiles the checks in and disables them.
profile = "eu"
"#;

impl Config {
    /// Path of the config file inside a store.
    pub fn path_in(store: &Path) -> PathBuf {
        store.join(CONFIG_FILE)
    }

    /// Load `<store>/cyberbrain.toml`. Missing file: defaults. Malformed file:
    /// `Error::Config` naming the file and the key.
    pub fn load(store: &Path) -> Result<Config> {
        let path = Self::path_in(store);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Config {
                    store: store.to_path_buf(),
                    ..Config::default()
                });
            }
            Err(e) => {
                return Err(Error::Io { path, source: e });
            }
        };
        let mut cfg = Self::parse(&text, &path)?;
        cfg.store = store.to_path_buf();
        let (waivers, problem) = crate::waivers::load();
        cfg.apply_waivers(crate::waivers::grant_for(&waivers, store));
        cfg.waivers_problem = problem;
        Ok(cfg)
    }

    /// Switch off every waiver key the store sets and `grant` does not cover, and list it in
    /// [`Config::waivers_ignored`]. Both have to say yes: the store's file that it needs the
    /// waiver, the user's file that this store may have it (0.8.2, [`crate::waivers`]).
    pub fn apply_waivers(&mut self, grant: crate::waivers::Grant) {
        self.waivers_ignored.clear();
        for key in crate::waivers::KEYS {
            let flag = match key {
                "inference.allow_public_endpoint" => &mut self.inference.allow_public_endpoint,
                "inference.allow_overlay_network" => &mut self.inference.allow_overlay_network,
                "hub.allow_public_hub" => &mut self.hub.allow_public_hub,
                _ => continue,
            };
            if *flag && !grant.allows(key) {
                *flag = false;
                self.waivers_ignored.push(key.to_string());
            }
        }
    }

    /// The waiver keys this store's file asks for, granted or not. Read from the file again,
    /// because [`Config::load`] has already switched off the ungranted ones.
    pub fn waivers_requested(store: &Path) -> Result<Vec<String>> {
        let path = Self::path_in(store);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::Io { path, source: e }),
        };
        let raw = Self::parse(&text, &path)?;
        Ok(crate::waivers::KEYS
            .iter()
            .filter(|k| match **k {
                "inference.allow_public_endpoint" => raw.inference.allow_public_endpoint,
                "inference.allow_overlay_network" => raw.inference.allow_overlay_network,
                "hub.allow_public_hub" => raw.hub.allow_public_hub,
                _ => false,
            })
            .map(|k| k.to_string())
            .collect())
    }

    /// Parse config text. `path` only names the file in errors.
    pub fn parse(text: &str, path: &Path) -> Result<Config> {
        let cfg: Config = toml::from_str(text).map_err(|e| {
            Error::Config(format!(
                "{}: {}{}",
                Slash(path),
                key_at(text, e.span())
                    .map(|k| format!("key `{k}`: "))
                    .unwrap_or_default(),
                e
            ))
        })?;
        cfg.validate(path)?;
        Ok(cfg)
    }

    /// Semantic checks that a type system cannot express. Each failure names its key.
    pub fn validate(&self, path: &Path) -> Result<()> {
        let bad =
            |key: &str, why: String| Error::Config(format!("{}: key `{key}`: {why}", Slash(path)));
        if self.rings.resident_cap_tokens == 0 {
            return Err(bad(
                "rings.resident_cap_tokens",
                "must be greater than 0".into(),
            ));
        }
        if let Some(t) = self
            .governance
            .tools
            .iter()
            .find(|t| !valid_tool_pattern(t))
        {
            return Err(bad(
                "governance.tools",
                format!(
                    "{t:?} is not a tool name; use letters, digits, `_` and `-`, with an \
                     optional `*` at the end (`mcp__*`)"
                ),
            ));
        }
        if self.handoff.max_tokens == 0 {
            return Err(bad("handoff.max_tokens", "must be greater than 0".into()));
        }
        if self
            .handoff
            .name_contains
            .iter()
            .any(|p| p.trim().is_empty())
        {
            return Err(bad(
                "handoff.name_contains",
                "an empty entry would match every note".into(),
            ));
        }
        for (key, v) in [
            ("prompt_rules.max_notes", self.prompt_rules.max_notes),
            ("prompt_rules.max_tokens", self.prompt_rules.max_tokens),
            ("prompt_rules.min_terms", self.prompt_rules.min_terms),
        ] {
            if v == 0 {
                return Err(bad(key, "must be greater than 0".into()));
            }
        }
        if self.prompt_rules.tag != self.prompt_rules.tag.trim() {
            return Err(bad(
                "prompt_rules.tag",
                "leading or trailing whitespace would never match a tag".into(),
            ));
        }
        for (key, v) in [
            ("retrieval.k_lex", self.retrieval.k_lex),
            ("retrieval.k_sem", self.retrieval.k_sem),
            ("retrieval.n", self.retrieval.n),
        ] {
            if v == 0 {
                return Err(bad(key, "must be greater than 0".into()));
            }
        }
        if self.retrieval.rrf_k == 0 {
            return Err(bad("retrieval.rrf_k", "must be greater than 0".into()));
        }
        for (i, w) in self.retrieval.ring_weights.iter().enumerate() {
            if !w.is_finite() || *w < 0.0 {
                return Err(bad(
                    "retrieval.ring_weights",
                    format!("entry {i} is {w}; weights must be finite and not negative"),
                ));
            }
        }
        if self.embedding.profile.trim().is_empty() {
            return Err(bad("embedding.profile", "must not be empty".into()));
        }
        if self.embedding.model_path.as_os_str().is_empty() {
            return Err(bad("embedding.model_path", "must not be empty".into()));
        }
        if self.embedding.backend == EmbeddingBackend::Ollama {
            let Some(o) = &self.embedding.ollama else {
                return Err(bad(
                    "embedding.ollama",
                    "backend = \"ollama\" needs an [embedding.ollama] table".into(),
                ));
            };
            if o.model.trim().is_empty() {
                return Err(bad("embedding.ollama.model", "must not be empty".into()));
            }
            let hex = o.digest.strip_prefix("sha256:").unwrap_or(&o.digest);
            if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(bad(
                    "embedding.ollama.digest",
                    format!(
                        "{:?} is not a weights digest; copy the 64 hex digits after `sha256-` \
                         in the FROM line of `ollama show --modelfile {}`",
                        o.digest, o.model
                    ),
                ));
            }
            if o.dim == 0 {
                return Err(bad("embedding.ollama.dim", "must be greater than 0".into()));
            }
            if o.num_ctx == 0 || o.batch == 0 || o.timeout_ms == 0 {
                return Err(bad(
                    "embedding.ollama",
                    "num_ctx, batch and timeout_ms must be greater than 0".into(),
                ));
            }
        }
        if self.embedding.backend == EmbeddingBackend::OpenAi {
            let Some(o) = &self.embedding.openai else {
                return Err(bad(
                    "embedding.openai",
                    "backend = \"openai\" needs an [embedding.openai] table".into(),
                ));
            };
            endpoint_host(&o.base_url)
                .map_err(|why| bad("embedding.openai.base_url", why.to_string()))?;
            if o.model.trim().is_empty() {
                return Err(bad("embedding.openai.model", "must not be empty".into()));
            }
            if o.dim == 0 {
                return Err(bad("embedding.openai.dim", "must be greater than 0".into()));
            }
            // Empty is allowed: it is the state between choosing a server and running
            // `fingerprint-embedding` against it, which reads this table. Search is lexical
            // until it is filled in, and says why.
            let fp = o.fingerprint.trim();
            if !fp.is_empty() && fp.len() != 64 || !fp.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(bad(
                    "embedding.openai.fingerprint",
                    format!(
                        "{:?} is not a fingerprint; `cyberbrain fingerprint-embedding` prints \
                         the 64 hex digits for the configured server and model",
                        o.fingerprint
                    ),
                ));
            }
            if o.batch == 0 || o.timeout_ms == 0 {
                return Err(bad(
                    "embedding.openai",
                    "batch and timeout_ms must be greater than 0".into(),
                ));
            }
            let name = &o.api_key_env;
            if !name.is_empty()
                && (name.starts_with(|c: char| c.is_ascii_digit())
                    || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            {
                // Said this way because what lands here is usually the key itself.
                return Err(bad(
                    "embedding.openai.api_key_env",
                    "must be the name of an environment variable (letters, digits, _), \
                     never the key itself"
                        .into(),
                ));
            }
        }
        if self.inference.timeout_ms == 0 {
            return Err(bad("inference.timeout_ms", "must be greater than 0".into()));
        }
        let host = endpoint_host(&self.inference.base_url)
            .map_err(|why| bad("inference.base_url", why.to_string()))?;
        // The LLM layer refuses an IPv6 zone, which it cannot pin a connection to. Said
        // here by name, because read as an address it is "not a private range", which
        // points at the wrong setting.
        if host.contains('%') {
            return Err(bad(
                "inference.base_url",
                format!(
                    "host `{host}` carries an IPv6 zone (the part after %); zones are not \
                     supported. Use a routable or unique-local address (fd00::/8) of that \
                     machine, or a host name"
                ),
            ));
        }
        // The overlay switch admits 100.64/10 literals and nothing else. The address
        // check in the LLM layer and the egress gate already honour it; without it here,
        // `parse` refused the endpoint first and the only way through was
        // `allow_public_endpoint`, the wider consent this switch exists to spare.
        let overlay_ok = self.inference.allow_overlay_network && host_is_overlay(&host);
        if !self.inference.allow_public_endpoint && !overlay_ok && host_is_overlay(&host) {
            return Err(bad(
                "inference.base_url",
                format!(
                    "host `{host}` is in 100.64.0.0/10, which is carrier-grade NAT and also \
                     what overlay networks such as Tailscale hand out. Set \
                     inference.allow_overlay_network = true if this endpoint is yours"
                ),
            ));
        }
        if !self.inference.allow_public_endpoint && !overlay_ok && !host_is_local(&host) {
            return Err(bad(
                "inference.base_url",
                format!(
                    "host `{host}` is not loopback or a private range; project notes would \
                     be sent off the machine. Set inference.allow_public_endpoint = true \
                     only if that is what you want, and grant it with `cyberbrain trust --grant` (SPEC §11)"
                ),
            ));
        }
        Ok(())
    }

    /// Serialise. Comments from [`DEFAULT_TOML`] are not preserved; use that constant when
    /// writing a fresh file.
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::Config(format!("cannot serialise: {e}")))
    }

    /// Write [`DEFAULT_TOML`] into a store. Refuses to overwrite an existing file.
    pub fn write_default(store: &Path) -> Result<PathBuf> {
        let path = Self::path_in(store);
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        // 0600 from the start (S20): it names the hub, the device and the inference endpoint,
        // and there is no reason another account on this machine should read it.
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&path).map_err(io)?;
        std::io::Write::write_all(&mut f, DEFAULT_TOML.as_bytes()).map_err(io)?;
        f.sync_all().map_err(io)?;
        Ok(path)
    }

    /// The embedding model directory, absolute or store-relative resolved.
    pub fn model_dir(&self) -> PathBuf {
        if self.embedding.model_path.is_absolute() {
            self.embedding.model_path.clone()
        } else {
            self.store.join(&self.embedding.model_path)
        }
    }
}

/// Best effort: the key on the line where a TOML error points. The error message from
/// `toml` already shows the line; this puts the key name up front where a script or a
/// grep can find it.
fn key_at(text: &str, span: Option<std::ops::Range<usize>>) -> Option<String> {
    let start = span?.start.min(text.len());
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[start..].find('\n').map_or(text.len(), |i| start + i);
    let line = text[line_start..line_end].trim();
    if line.starts_with('[') {
        return Some(line.trim_matches(['[', ']']).trim().to_string());
    }
    let key = line.split('=').next()?.trim();
    if key.is_empty() || key.starts_with('#') {
        return None;
    }
    // Prefix with the enclosing table, if any.
    let table = text[..line_start]
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('['))
        .map(|l| l.trim_matches(['[', ']']).trim().to_string());
    Some(match table {
        Some(t) => format!("{t}.{key}"),
        None => key.to_string(),
    })
}

/// The host part of `scheme://host[:port]/...`, without brackets. Only `http` and
/// `https` are accepted.
pub fn endpoint_host(url: &str) -> std::result::Result<String, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("`{url}` is not a URL; expected http://host:port/v1"))?;
    if scheme != "http" && scheme != "https" {
        return Err(format!("scheme `{scheme}` is not http or https"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped
            .split_once(']')
            .map(|(h, _)| h)
            .ok_or_else(|| "unterminated `[` in IPv6 host".to_string())?
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    Ok(host.to_ascii_lowercase())
}

/// Loopback, link-local or RFC 1918 / ULA private, judged from the literal only. A host
/// *name* other than `localhost` is treated as public: we do not resolve names, and a
/// name that resolves to a private address today may not tomorrow. Fail closed.
pub fn host_is_local(host: &str) -> bool {
    use std::net::{IpAddr, Ipv4Addr};
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.to_ipv4_mapped().is_some_and(|v4: Ipv4Addr| {
                    v4.is_loopback() || v4.is_private() || v4.is_link_local()
                })
            // `::` is deliberately NOT local. It is the unspecified address: legitimate
            // as a bind target, meaningless as a destination. Treating it as local here
            // disagreed with the egress gate, which refuses it as non-unicast, and two
            // components disagreeing about what counts as local is how a hole opens.
        }
        Err(_) => false,
    }
}

/// An IP literal in `100.64.0.0/10` (RFC 6598 shared address space), also as an
/// IPv4-mapped IPv6 address. Judged from the literal only, like [`host_is_local`]: a host
/// name is never taken for an overlay address, whatever it resolves to.
pub fn host_is_overlay(host: &str) -> bool {
    use std::net::{IpAddr, Ipv4Addr};
    let shared = |v4: Ipv4Addr| {
        let [a, b, _, _] = v4.octets();
        a == 100 && (b & 0b1100_0000) == 0b0100_0000
    };
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => shared(v4),
        Ok(IpAddr::V6(v6)) => v6.to_ipv4_mapped().is_some_and(shared),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {

    /// 0.8.2: a waiver the store's file sets is off unless the user granted it, and listed
    /// as ignored; a granted one stays on; a grant the store did not ask for opens nothing.
    #[test]
    fn a_waiver_counts_only_when_the_store_asks_and_the_user_grants() {
        use crate::waivers::Grant;
        let text = "[inference]\nbase_url = \"https://llm.example.org/v1\"\nallow_public_endpoint = true\n\n[hub]\nallow_public_hub = true\n";
        let mut cfg = Config::parse(text, Path::new("cyberbrain.toml")).unwrap();
        cfg.apply_waivers(Grant::default());
        assert!(!cfg.inference.allow_public_endpoint);
        assert!(!cfg.hub.allow_public_hub);
        assert_eq!(
            cfg.waivers_ignored,
            ["inference.allow_public_endpoint", "hub.allow_public_hub"]
        );

        let mut cfg = Config::parse(text, Path::new("cyberbrain.toml")).unwrap();
        let mut g = Grant::default();
        g.set("inference.allow_public_endpoint", true);
        g.set("inference.allow_overlay_network", true);
        cfg.apply_waivers(g);
        assert!(cfg.inference.allow_public_endpoint);
        assert!(
            !cfg.inference.allow_overlay_network,
            "a grant alone switches nothing on"
        );
        assert_eq!(cfg.waivers_ignored, ["hub.allow_public_hub"]);
    }

    #[test]
    fn waivers_requested_reads_the_file_not_the_effective_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(CONFIG_FILE),
            "[inference]\nallow_overlay_network = true\n",
        )
        .unwrap();
        assert_eq!(
            Config::waivers_requested(dir.path()).unwrap(),
            ["inference.allow_overlay_network"]
        );
    }

    use super::*;

    fn p() -> &'static Path {
        Path::new("/store/cyberbrain.toml")
    }

    const OLLAMA: &str = r#"
[embedding]
backend = "ollama"

[embedding.ollama]
model = "embeddinggemma:300m-qat-q4_0"
digest = "9284ddb28f3e32696e612d3bf6bf9666c560c0aa6106f8be01f71d147d5c5cb2"
dim = 768
query_prefix = "task: search result | query: "
document_prefix = "title: none | text: "
"#;

    #[test]
    fn an_ollama_backend_parses_with_its_defaults() {
        let cfg = Config::parse(OLLAMA, p()).unwrap();
        assert_eq!(cfg.embedding.backend, EmbeddingBackend::Ollama);
        let o = cfg.embedding.ollama.unwrap();
        assert_eq!(o.base_url, "http://127.0.0.1:11434");
        assert_eq!((o.num_ctx, o.batch), (512, 32));
        assert!(
            o.profile_id()
                .starts_with("ollama-embeddinggemma:300m-qat-q4_0-9284ddb28f3e-d768-")
        );
    }

    const OPENAI: &str = r#"
[embedding]
backend = "openai"

[embedding.openai]
base_url = "http://127.0.0.1:1234/v1"
model = "text-embedding-embeddinggemma-300m"
dim = 768
fingerprint = "5c0b4f7d3e2a1908f6e5d4c3b2a1908f7e6d5c4b3a291807f6e5d4c3b2a19080"
"#;

    #[test]
    fn an_openai_backend_parses_and_its_profile_names_model_fingerprint_and_dimension() {
        let cfg = Config::parse(OPENAI, p()).unwrap();
        assert_eq!(cfg.embedding.backend, EmbeddingBackend::OpenAi);
        let o = cfg.embedding.openai.unwrap();
        assert_eq!((o.batch, o.timeout_ms), (32, 120_000));
        assert!(
            o.profile_id()
                .starts_with("openai-text-embedding-embeddinggemma-300m-5c0b4f7d3e2a-d768-"),
            "{}",
            o.profile_id()
        );
        let mut moved = o.clone();
        moved.base_url = "http://127.0.0.1:8080/v1".into();
        moved.query_prefix = "query: ".into();
        assert_eq!(
            moved.profile_id(),
            o.profile_id(),
            "address and query prefix"
        );
        let mut doc = o.clone();
        doc.document_prefix = "passage: ".into();
        assert_ne!(doc.profile_id(), o.profile_id());
    }

    #[test]
    fn an_openai_backend_without_its_table_or_with_a_bad_fingerprint_is_refused() {
        let err = Config::parse("[embedding]\nbackend = \"openai\"\n", p()).unwrap_err();
        assert!(err.to_string().contains("embedding.openai"), "{err}");
        let bad = OPENAI.replace(
            "5c0b4f7d3e2a1908f6e5d4c3b2a1908f7e6d5c4b3a291807f6e5d4c3b2a19080",
            "5c0b4f7d3e2a",
        );
        let err = Config::parse(&bad, p()).unwrap_err();
        assert!(
            err.to_string().contains("embedding.openai.fingerprint"),
            "{err}"
        );
        let unset = OPENAI.replace(
            "5c0b4f7d3e2a1908f6e5d4c3b2a1908f7e6d5c4b3a291807f6e5d4c3b2a19080",
            "",
        );
        assert!(
            Config::parse(&unset, p()).is_ok(),
            "empty is the state before fingerprint-embedding ran"
        );
    }

    #[test]
    fn an_api_key_where_its_variable_name_belongs_is_refused() {
        let with = |v: &str| OPENAI.to_string() + &format!("api_key_env = {v:?}\n");
        assert!(Config::parse(&with("VLLM_API_KEY"), p()).is_ok());
        let err = Config::parse(&with("sk-live-abc123"), p()).unwrap_err();
        assert!(err.to_string().contains("never the key itself"), "{err}");
    }

    #[test]
    fn an_ollama_backend_without_its_table_is_refused() {
        let err = Config::parse("[embedding]\nbackend = \"ollama\"\n", p()).unwrap_err();
        assert!(err.to_string().contains("embedding.ollama"), "{err}");
    }

    #[test]
    fn a_digest_that_is_not_one_is_refused() {
        let bad = OLLAMA.replace(
            "9284ddb28f3e32696e612d3bf6bf9666c560c0aa6106f8be01f71d147d5c5cb2",
            "9284ddb28f3e",
        );
        let err = Config::parse(&bad, p()).unwrap_err();
        assert!(err.to_string().contains("embedding.ollama.digest"), "{err}");
    }

    #[test]
    fn the_digest_counts_the_same_with_or_without_its_sha256_prefix() {
        let base = Config::parse(OLLAMA, p())
            .unwrap()
            .embedding
            .ollama
            .unwrap();
        let mut prefixed = base.clone();
        prefixed.digest = format!("sha256:{}", base.digest);
        assert_eq!(prefixed.profile_id(), base.profile_id());
        let mut upper = base.clone();
        upper.digest = format!("sha256:{}", base.digest.to_ascii_uppercase());
        assert_eq!(upper.profile_id(), base.profile_id());
    }

    #[test]
    fn the_query_prefix_does_not_change_the_profile_but_the_document_prefix_does() {
        let base = Config::parse(OLLAMA, p())
            .unwrap()
            .embedding
            .ollama
            .unwrap();
        let mut q = base.clone();
        q.query_prefix = "query: ".into();
        assert_eq!(q.profile_id(), base.profile_id());
        let mut d = base.clone();
        d.document_prefix = String::new();
        assert_ne!(d.profile_id(), base.profile_id());
        let mut w = base.clone();
        w.digest = "0".repeat(64);
        assert_ne!(w.profile_id(), base.profile_id());
    }

    #[test]
    fn documented_default_file_parses_to_the_defaults() {
        let cfg = Config::parse(DEFAULT_TOML, p()).unwrap();
        assert_eq!(cfg, Config::default());
    }

    /// Every store made before 2026-12-22 carries `n = 8`, written by `init`.
    #[test]
    fn the_old_written_default_reads_as_the_new_one_and_any_other_number_stands() {
        let hits = |n: usize| {
            let c = RetrievalConfig {
                n,
                ..RetrievalConfig::default()
            };
            c.hits()
        };
        assert_eq!(RetrievalConfig::default().hits(), 7);
        assert_eq!([hits(8), hits(7), hits(9), hits(3)], [7, 7, 9, 3]);
    }

    #[test]
    fn defaults_are_what_the_spec_says() {
        let c = Config::default();
        assert_eq!(c.store, PathBuf::from(".cyberbrain"));
        assert_eq!(c.rings.resident_cap_tokens, 8192);
        assert_eq!(
            (c.retrieval.k_lex, c.retrieval.k_sem, c.retrieval.n),
            (50, 50, 7)
        );
        assert_eq!(c.retrieval.rrf_k, 60);
        assert_eq!(c.retrieval.ring_weights, [1.15, 1.10, 1.00, 0.92, 0.80]);
        // Pinned against Ring::weight() rather than a literal: the config derives its
        // defaults from there, and a second literal is a second source of truth that drifts.
        assert_eq!(
            c.retrieval.weight(Ring::Invariant),
            Ring::Invariant.weight()
        );
        for r in Ring::ALL {
            assert_eq!(
                c.retrieval.weight(r),
                r.weight(),
                "{r} drifted from Ring::weight()"
            );
        }
        assert_eq!(c.inference.base_url, "http://127.0.0.1:11434/v1");
        assert!(!c.inference.allow_public_endpoint);
        assert!(!c.inference.allow_overlay_network);
        assert_eq!(c.policy.profile, PolicyProfile::Eu);
    }

    #[test]
    fn missing_file_yields_defaults_with_the_store_filled_in() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(cfg.store, dir.path());
        assert_eq!(cfg.rings, RingsConfig::default());
        assert_eq!(cfg.model_dir(), dir.path().join("models/model2vec"));
    }

    #[test]
    fn partial_file_fills_the_rest_with_defaults() {
        let cfg = Config::parse("[retrieval]\nn = 3\n[policy]\nprofile = \"ch\"\n", p()).unwrap();
        assert_eq!(cfg.retrieval.n, 3);
        assert_eq!(cfg.retrieval.k_lex, 50);
        assert_eq!(cfg.policy.profile, PolicyProfile::Ch);
        assert_eq!(cfg.inference, InferenceConfig::default());
    }

    #[test]
    fn empty_file_is_the_defaults() {
        let mut cfg = Config::parse("", p()).unwrap();
        cfg.store = Config::default().store;
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn write_default_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = Config::write_default(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_TOML);
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(cfg.rings, Config::default().rings);
        assert!(
            Config::write_default(dir.path()).is_err(),
            "must not overwrite"
        );
    }

    /// S20: the configuration names the hub, the inference endpoint and the policy profile,
    /// and was created readable by every account. Created 0600 now, not tightened after.
    #[cfg(unix)]
    #[test]
    fn the_default_configuration_is_created_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = Config::write_default(dir.path()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{mode:o}");
    }

    #[test]
    fn to_toml_round_trips() {
        let mut cfg = Config::default();
        cfg.inference.model = Some("qwen3:8b".into());
        cfg.retrieval.n = 12;
        let text = cfg.to_toml().unwrap();
        let mut back = Config::parse(&text, p()).unwrap();
        back.store = cfg.store.clone();
        assert_eq!(back, cfg);
    }

    fn expect_config_error(text: &str, needle: &str) {
        match Config::parse(text, p()) {
            Err(Error::Config(msg)) => {
                assert!(msg.contains("/store/cyberbrain.toml"), "{msg}");
                assert!(msg.contains(needle), "message {msg:?} lacks {needle:?}");
            }
            other => panic!("expected Config error containing {needle:?}, got {other:?}"),
        }
    }

    #[test]
    fn malformed_file_names_the_key() {
        expect_config_error("[retrieval]\nk_lex = \"fifty\"\n", "retrieval.k_lex");
        expect_config_error("[retrieval]\nring_weights = [1.0, 2.0]\n", "ring_weights");
        expect_config_error("[policy]\nprofile = \"us\"\n", "policy.profile");
        expect_config_error(
            "[inference]\nallow_public_endpoint = \"yes\"\n",
            "allow_public_endpoint",
        );
        expect_config_error(
            "[inference]\nalow_public_endpoint = true\n",
            "alow_public_endpoint",
        );
        expect_config_error("[retrival]\nn = 3\n", "retrival");
        expect_config_error("[retrieval]\nn = 0\n", "retrieval.n");
        expect_config_error(
            "[rings]\nresident_cap_tokens = 0\n",
            "rings.resident_cap_tokens",
        );
        expect_config_error(
            "[retrieval]\nring_weights = [1.0, 1.0, -1.0, 1.0, 1.0]\n",
            "retrieval.ring_weights",
        );
        expect_config_error("this is not toml", "cyberbrain.toml");
    }

    #[test]
    fn public_endpoint_is_refused_unless_allowed() {
        expect_config_error(
            "[inference]\nbase_url = \"https://api.openai.com/v1\"\n",
            "inference.base_url",
        );
        expect_config_error("[inference]\nbase_url = \"http://8.8.8.8/v1\"\n", "8.8.8.8");
        // A bare hostname is public until proven otherwise: we do not resolve names.
        expect_config_error(
            "[inference]\nbase_url = \"http://ollama.local:11434/v1\"\n",
            "ollama.local",
        );
        let ok = Config::parse(
            "[inference]\nbase_url = \"https://api.openai.com/v1\"\nallow_public_endpoint = true\n",
            p(),
        )
        .unwrap();
        assert!(ok.inference.allow_public_endpoint);
        for local in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:1234/v1",
            "http://[::1]:11434/v1",
            "http://10.0.0.5:8000/v1",
            "http://192.168.1.20:11434/v1",
            "http://172.16.4.4/v1",
            "http://[fd00::1]:11434/v1",
        ] {
            Config::parse(&format!("[inference]\nbase_url = \"{local}\"\n"), p())
                .unwrap_or_else(|e| panic!("{local} should be accepted: {e}"));
        }
        expect_config_error("[inference]\nbase_url = \"11434\"\n", "not a URL");
        expect_config_error("[inference]\nbase_url = \"ftp://127.0.0.1/\"\n", "scheme");
    }

    #[test]
    fn allow_overlay_network_admits_an_overlay_endpoint_and_nothing_else() {
        // Without the switch a 100.64/10 endpoint is refused, and the refusal names the
        // switch that would admit it rather than the wider public one.
        let err = Config::parse(
            "[inference]\nbase_url = \"http://100.101.102.103:11434/v1\"\n",
            p(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("allow_overlay_network"), "{err}");
        for overlay in [
            "http://100.101.102.103:11434/v1",
            "http://100.64.0.1/v1",
            "http://100.127.255.254/v1",
            "http://[::ffff:100.100.1.1]/v1",
        ] {
            let c = Config::parse(
                &format!("[inference]\nbase_url = \"{overlay}\"\nallow_overlay_network = true\n"),
                p(),
            )
            .unwrap_or_else(|e| panic!("{overlay} should be accepted: {e}"));
            assert!(!c.inference.allow_public_endpoint);
        }
        // The overlay switch opens 100.64/10 and nothing next to it.
        for public in [
            "http://100.128.0.1/v1",
            "http://100.63.255.255/v1",
            "http://8.8.8.8/v1",
            "http://gpu.tailnet.ts.net/v1",
        ] {
            expect_config_error(
                &format!("[inference]\nbase_url = \"{public}\"\nallow_overlay_network = true\n"),
                "inference.base_url",
            );
        }
    }

    #[test]
    fn an_ipv6_zone_in_the_base_url_is_named_as_such() {
        expect_config_error(
            "[inference]\nbase_url = \"http://[fe80::1%25eth0]:11434/v1\"\n",
            "zone",
        );
    }

    #[test]
    fn endpoint_host_extraction() {
        assert_eq!(
            endpoint_host("http://127.0.0.1:11434/v1").unwrap(),
            "127.0.0.1"
        );
        assert_eq!(endpoint_host("http://[::1]:11434/v1").unwrap(), "::1");
        assert_eq!(
            endpoint_host("http://user:pw@Host.Example/v1").unwrap(),
            "host.example"
        );
        assert_eq!(endpoint_host("http://localhost").unwrap(), "localhost");
        assert!(endpoint_host("http:///v1").is_err());
        assert!(host_is_local("localhost"));
        assert!(!host_is_local("localhost.evil.com"));
        assert!(!host_is_local("100.64.0.1"), "CGNAT is not private");
        // `::` and `0.0.0.0` are bind addresses, not destinations. The egress gate refuses
        // them as non-unicast, and core has to agree: two components with different ideas
        // of "local" is how a hole opens between them.
        assert!(
            !host_is_local("::"),
            "the unspecified address is not a destination"
        );
        assert!(
            !host_is_local("0.0.0.0"),
            "the unspecified address is not a destination"
        );
        assert!(host_is_local("::1"));
        assert!(host_is_local("fd00::1"));
        assert!(host_is_local("192.168.1.10"));
        assert!(!host_is_local("203.0.113.7"));
    }
}
