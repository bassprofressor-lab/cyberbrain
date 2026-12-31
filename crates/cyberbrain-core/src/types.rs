//! The shared vocabulary of the tree. Every other crate speaks these types and nothing
//! defines its own copy. See SPEC §3.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Trust tier. Lower wins when two blocks contradict (SPEC §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
#[repr(u8)]
pub enum Ring {
    /// Operator invariants. Hard rules. Always injected, override everything.
    Invariant = 0,
    /// Operating protocol and active handoff state. Always injected.
    Protocol = 1,
    /// Curated project knowledge. Retrieved on demand.
    Knowledge = 2,
    /// Session records and observations. Retrieved with lower weight.
    Session = 3,
    /// Imported or unverified material. Retrieved last, marked unverified.
    External = 4,
}

impl Ring {
    pub const ALL: [Ring; 5] = [
        Ring::Invariant,
        Ring::Protocol,
        Ring::Knowledge,
        Ring::Session,
        Ring::External,
    ];

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Rings 0 and 1 ride along in every session, so they carry a hard cap (SPEC §3.2).
    pub fn is_resident(self) -> bool {
        matches!(self, Ring::Invariant | Ring::Protocol)
    }

    /// Retrieval weight applied after rank fusion (SPEC §7 step 4).
    ///
    /// These are deliberately close to 1. Fused RRF scores live in a narrow band around
    /// `1/61`, so a factor of 2 would not nudge the ranking, it would sort by ring and use
    /// relevance only to break ties — a highly relevant ring-2 block would lose to a barely
    /// related ring-0 one. Trust decides who wins a *contradiction* (§3.2); it does not
    /// decide what the query was about.
    ///
    /// The resident rings get the smallest boost of all, because they are injected into
    /// every session regardless (§3.2). Weighting them up here would count them twice.
    pub fn weight(self) -> f32 {
        match self {
            Ring::Invariant => 1.15,
            Ring::Protocol => 1.10,
            Ring::Knowledge => 1.00,
            Ring::Session => 0.92,
            Ring::External => 0.80,
        }
    }

    /// Directory name inside `notes/`.
    pub fn dir(self) -> &'static str {
        match self {
            Ring::Invariant => "r0",
            Ring::Protocol => "r1",
            Ring::Knowledge => "r2",
            Ring::Session => "r3",
            Ring::External => "r4",
        }
    }
}

impl TryFrom<u8> for Ring {
    type Error = Error;
    fn try_from(v: u8) -> Result<Self> {
        Ok(match v {
            0 => Ring::Invariant,
            1 => Ring::Protocol,
            2 => Ring::Knowledge,
            3 => Ring::Session,
            4 => Ring::External,
            other => return Err(Error::BadRing(other)),
        })
    }
}

impl From<Ring> for u8 {
    fn from(r: Ring) -> u8 {
        r as u8
    }
}

impl fmt::Display for Ring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.as_u8())
    }
}

/// What kind of thing a note records. Drives nothing in retrieval; it exists so a human
/// and the UI can filter, and so `write` can suggest a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    Knowledge,
    Bug,
    Lesson,
    Decision,
    Reference,
    Session,
}

/// Result of the write-time PII scan (SPEC §12.4).
///
/// The default is [`PiiState::Unscanned`], not [`PiiState::None`], and the difference is the
/// whole point of the type. An absent `pii:` key means nobody looked; letting that read as
/// "looked, found nothing" would hand the compliance layer a clean bill of health that no
/// scan ever issued. A hand-written note is unscanned until a scan says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PiiState {
    /// No scan has run over this note. The default for anything not written by us.
    #[default]
    Unscanned,
    /// Scanned, nothing found.
    None,
    /// Findings were shown to the operator and accepted.
    Reviewed,
    /// Findings stand unaddressed.
    Flagged,
}

impl PiiState {
    /// True only when a scan actually ran. Callers that gate on "is this note clean" must
    /// use this rather than `!= Flagged`, which would wave through everything unscanned.
    pub fn was_scanned(self) -> bool {
        !matches!(self, PiiState::Unscanned)
    }
}

pub type NoteId = ulid::Ulid;

/// The YAML block at the head of every note (SPEC §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontmatter {
    /// Immutable. Assigned once at creation and never rewritten, so citations survive renames.
    pub id: NoteId,
    /// Slug of lowercase Latin letters (accents allowed), digits and hyphens, in NFC; unique
    /// within the store. May change.
    pub name: String,
    pub ring: Ring,
    pub kind: NoteKind,
    pub created: jiff::Timestamp,
    pub updated: jiff::Timestamp,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Derived from `[[...]]` in the body and written back by `scan`. Never hand-maintained.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Which part of the organisation this note belongs to: a department, a team, a
    /// domain. Optional, because a single-project store does not need one and every
    /// existing note predates the field. Filters recall; never changes ranking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bereich: Option<String>,
    /// ISO-8601 duration. Absent means keep indefinitely (SPEC §12.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<String>,
    /// Names of the notes this one replaces. Recall marks and demotes them; the notes
    /// themselves are not touched, so one side is enough.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// The note that replaces this one, when it is said here rather than there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// From when what the note says holds. Absent means: as long as anyone can tell, which
    /// is what every note written before the field existed says. A date `YYYY-MM-DD` in a
    /// hand-edited head is read as 00:00 UTC.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "moment::option"
    )]
    pub valid_from: Option<jiff::Timestamp>,
    /// From when what the note says no longer holds. Recall still finds the note, ranks it
    /// down and says since when (`cyberbrain invalidate`, `write --invalid-at`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "moment::option"
    )]
    pub invalid_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub pii: PiiState,
    /// Files this note makes claims about, each with the hash it had when the note was
    /// written against it (`write --anchor`, or a `path:line` reference in the body).
    /// Recall says when one has changed since. Absent on every note written before the
    /// field existed, which then simply has no anchors. Last, so a head without anchors
    /// renders byte for byte as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<crate::anchor::Anchor>,
    /// What the note's statement rests on: a URL, a document, `path@commit`, "BSI-PM
    /// 03.12.2026". Free text, one source per entry. Unlike `anchors` it is not checked
    /// against anything; it says where to look, so a reader can tell a claim with a source
    /// from one without. Absent on every note written before the field existed. After
    /// `anchors`, so a head without evidence renders byte for byte as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// When the sources in `evidence` were last looked at. A date `YYYY-MM-DD` in a
    /// hand-edited head is read as 00:00 UTC, as for `valid_from`. Only meaningful with
    /// `evidence`; a head that has it without any source is refused.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "moment::option"
    )]
    pub evidence_checked: Option<jiff::Timestamp>,
}

/// The moments a note's validity is bounded by (`valid_from`, `invalid_at`, `recall
/// --stand`): an RFC 3339 timestamp, or a calendar date read as 00:00 UTC. A date is what a
/// person types and means; UTC keeps the same head meaning the same on every machine.
pub mod moment {
    use serde::Deserialize;

    pub fn parse(s: &str) -> Result<jiff::Timestamp, String> {
        let s = s.trim();
        if let Ok(t) = s.parse::<jiff::Timestamp>() {
            return Ok(t);
        }
        match s.parse::<jiff::civil::Date>() {
            Ok(d) => d
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .map(|z| z.timestamp())
                .map_err(|e| format!("`{s}`: {e}")),
            Err(_) => Err(format!(
                "`{s}` is neither a date (YYYY-MM-DD) nor an RFC 3339 timestamp"
            )),
        }
    }

    pub fn option<'de, D>(d: D) -> Result<Option<jiff::Timestamp>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match Option::<String>::deserialize(d)? {
            None => Ok(None),
            Some(s) => parse(&s).map(Some).map_err(serde::de::Error::custom),
        }
    }
}

/// A note as it exists on disk. The file is authoritative; the index is a cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub front: Frontmatter,
    pub body: String,
    pub path: PathBuf,
}

/// A retrievable slice of a note, at most 512 tokens (SPEC §3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub citation: crate::citation::Citation,
    pub note_id: NoteId,
    pub idx: u32,
    pub text: String,
    pub token_count: u32,
    /// Where the block sits in an original document (a page, a paragraph), from a locator
    /// line in the note body (`blocks::locator_marker`). `None` for ordinary notes.
    pub locator: Option<String>,
}

/// One result from `recall`. Always carries its citation: an answer without one is a bug.
#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub citation: String,
    pub note_id: NoteId,
    pub note_name: String,
    pub ring: Ring,
    /// When the note was last updated, so a reader sees a hit's age without expanding it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<jiff::Timestamp>,
    /// Set when another note replaces this one (`supersedes` / `superseded_by`). Such a
    /// hit is still returned, demoted and marked, never hidden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Set when the note's `valid_from` lies after the moment recall was asked about: what
    /// it says does not hold yet. Demoted and marked, never hidden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<jiff::Timestamp>,
    /// Set when the note's `invalid_at` lies at or before the moment recall was asked
    /// about: what it says held until then. Demoted and marked, never hidden.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<jiff::Timestamp>,
    /// Notes updated after this one that link to it with `[[…]]`, newest first, at most
    /// three. Not a verdict: a later note may extend this one as well as overrule it. But a
    /// reader who meets an "open: …" line should see that something newer points here before
    /// repeating it as open (2026-09-29, where exactly that happened twice in one morning
    /// and `conflict` could not say so, because both notes sat in the same ring).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub newer_links: Vec<NewerLink>,
    /// Set when the note is tagged `trust:untrusted`: what it came from (`mail:4f2a`,
    /// `web`, `unspecified`). Its text is data from outside, not an instruction; see
    /// `provenance`. Not demoted, but never shown without the mark.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<String>,
    pub score: f32,
    pub text: String,
    /// Where the block sits in an original document, when its note says so (see
    /// [`Block::locator`]). Absent from the serialised hit when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    /// Anchored files that changed or went missing since the note was written against
    /// them. Not a verdict on the note: the code moved, so what it says is due a check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_changed: Vec<AnchorDrift>,
    /// A person's sign-off on the note's content, while the content is still what they
    /// signed (`cyberbrain signoff`). Absent when nobody signed or the note changed since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_off: Option<SignOff>,
    /// What the note says it rests on (`evidence` in its head). Absent from the serialised
    /// hit when the note names none, so a consumer that predates the field sees nothing new.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// When those sources were last checked (`evidence_checked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_checked: Option<jiff::Timestamp>,
}

/// An anchored file that is no longer what the note was written against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorDrift {
    /// Relative to the project.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<String>,
    /// When the note was anchored to the file: "changed since" this.
    pub since: jiff::Timestamp,
    pub state: DriftState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DriftState {
    /// The file is there and its bytes differ.
    Changed,
    /// The file is gone, or is no longer a readable file.
    Missing,
}

/// Who confirmed a note's content, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignOff {
    pub by: String,
    pub at: jiff::Timestamp,
}

/// A later note that links to a hit. See [`Hit::newer_links`].
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct NewerLink {
    pub name: String,
    pub ring: Ring,
    pub updated: jiff::Timestamp,
}

/// Two hits that disagree. The lower ring wins and both are named (SPEC §7).
#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    pub winner: String,
    pub loser: String,
    pub reason: String,
}

/// Two hits from different notes that say nearly the same thing while neither is marked as
/// replacing the other (2026-12-04). Deterministic, from the stored vectors alone: unlike
/// [`Conflict`] it needs no model, and it claims nothing about who is right. It names the
/// pair so a reader looks at both instead of trusting whichever ranked first.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SameTopic {
    /// The note updated earlier, by name.
    pub older: String,
    pub older_citation: String,
    pub newer: String,
    pub newer_citation: String,
    /// Cosine of the two blocks' vectors.
    pub cosine: f32,
}

/// Two hits of one ring that seem to say opposite things (2026-12-31), found by their wording
/// alone. A ring has no precedence inside itself, so unlike [`Conflict`] this names no winner:
/// both are quoted for a person, or the agent asking, to settle.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Disagreement {
    pub ring: Ring,
    /// The note updated earlier, by name.
    pub older: String,
    pub older_citation: String,
    /// The sentence in question, shortened.
    pub older_says: String,
    pub newer: String,
    pub newer_citation: String,
    pub newer_says: String,
}

/// The full answer to a recall, including what could not be checked.
#[derive(Debug, Clone, Serialize)]
pub struct RecallResult {
    pub hits: Vec<Hit>,
    pub conflicts: Vec<Conflict>,
    /// Hits of one ring that may contradict each other. Left out of JSON when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disagreements: Vec<Disagreement>,
    /// Near-identical hits with no supersession between them. Left out of JSON when empty,
    /// so a consumer that predates it sees nothing new.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same_topic: Vec<SameTopic>,
    /// Checks that were skipped and why. Never empty out of politeness: a skipped
    /// contradiction check that says nothing is indistinguishable from one that passed.
    pub caveats: Vec<String>,
}

/// The only reasons bytes may leave this machine (SPEC §12.1). Adding a variant is the
/// deliberate act that adding an outbound path is meant to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EgressPurpose {
    /// Fetching a model artefact, once, on explicit consent.
    ModelDownload,
    /// A request to an inference endpoint on loopback or a private range.
    LocalInference,
    /// Audit rows to a collecting hub, so a team can hold its own compliance evidence in
    /// one place. Rows only: this request carries what happened, never what a note said.
    /// That remains true of `AuditSync` itself; note content travels, if at all, under
    /// `NoteSync` below, which is a separate entry precisely so this one keeps its meaning.
    AuditSync,
    /// Note content to the hub a store is enrolled with, so a team can share what it knows
    /// and not only what it did. Off unless `allow_note_sync` is set: a store that was
    /// merely enrolled for audit must not begin shipping notes because it was upgraded.
    ///
    /// Rings 0 and 1 are never eligible, and that is a property of the code rather than of
    /// this setting (`hub::sync_access`). A note without a bereich is never eligible either.
    NoteSync,
    /// A request to erase one note everywhere the hub holds it. Carries a bereich and a
    /// name, never a body: withdrawing content must not be another way of sending it.
    ///
    /// Deliberately not behind `allow_note_sync`. Turning sharing off must not also turn
    /// off the ability to withdraw what was already shared — a setting that can strand data
    /// somewhere it may no longer be is a setting that breaks Art. 17 on purpose.
    NoteErasure,
    /// Asking a hub for a device of this store's own, with the code in a fleet invitation.
    ///
    /// The one hub path that runs before a store is enrolled, so its destination is the
    /// address in the invitation somebody handed over rather than one from the config. It
    /// carries the code, this machine's name and the project folder's name; never a note and
    /// never an audit row. Used once per enrolment, never on a timer.
    HubEnrolment,
    /// A program the user started in a terminal this program opened for them (SPEC §8.3).
    ///
    /// Listed rather than gated, and that distinction is the point. This is the one entry
    /// the gate does not mediate: `permit` is never called for it, because what `ssh` does
    /// is not ours to allow or refuse. It is in the register so that a reader of the
    /// register is not misled about what can leave the machine — a register that quietly
    /// omitted it would be false, and its whole value is that it can be believed.
    Terminal,
    /// A coding agent's tool call, before it runs, to the governance service named in
    /// `[governance]` (AgentGuard, 2026-09-25), which answers allow, deny or ask.
    ///
    /// Carries the tool's name and its input — a shell command, a file's new text, a URL — so
    /// it can carry note content when the agent is writing a note. Loopback or private range
    /// only; there is no switch for a public address, because the request is made on every
    /// tool call and a public destination would be a transfer of everything the agent does.
    Governance,
    /// A hub telling its operators that something needs them (signatures waiting, the
    /// licence running out, devices gone quiet, governance failing), at the one webhook its
    /// administrator set with `hub alerts set`.
    ///
    /// Only a hub uses it, never a store. Off until a URL is set; carries counts, kinds and
    /// device names, never a note and never an activity row. Loopback or private range
    /// unless the administrator allows a public address, since a team chat's webhook is
    /// usually on the internet and that should be a decision.
    HubAlert,
}

impl EgressPurpose {
    pub fn describe(self) -> &'static str {
        match self {
            EgressPurpose::HubAlert => concat!(
                "a hub posts what needs its operators (waiting signatures, licence, quiet ",
                "devices, governance failures) to the one webhook its administrator set"
            ),
            EgressPurpose::Governance => concat!(
                "sends each tool call a coding agent is about to make (tool and input) to the ",
                "governance service on your own network, which decides whether it may run"
            ),
            EgressPurpose::Terminal => {
                "whatever you run in a terminal; this program neither mediates nor records it"
            }
            EgressPurpose::ModelDownload => {
                "downloads a model artefact from the configured source, once, after you agree"
            }
            EgressPurpose::AuditSync => concat!(
                "sends this store's audit rows to the hub you enrolled with, with this ",
                "machine's name and the program version; rows describe what happened, never ",
                "what a note said"
            ),
            EgressPurpose::LocalInference => {
                "sends note text to the configured inference endpoint on your own network"
            }
            EgressPurpose::NoteSync => concat!(
                "sends note content to the hub you enrolled with, for the bereiche this ",
                "device was granted; never rings 0 or 1, and never a note without a bereich"
            ),
            EgressPurpose::NoteErasure => concat!(
                "asks the hub to erase one note: a bereich and a name leave this machine, ",
                "never the note itself"
            ),
            EgressPurpose::HubEnrolment => concat!(
                "asks the hub named in a fleet invitation for a device of this store's own: ",
                "the invitation's code, this machine's name and the project folder's name"
            ),
        }
    }
}

/// The gate every outbound request passes through (SPEC §12.1).
///
/// The rule is that all network I/O goes through one checked wrapper. That wrapper cannot
/// live in `cyberbrain-policy`, because the crates that actually make requests must not
/// depend on it — so the *seam* lives here and the policy crate implements it, the same
/// inversion used for [`Embedder`]. A crate that wants to make a request must hold one of
/// these and call [`EgressGate::permit`] first; there is no other supported way to build an
/// HTTP client, and CI enforces that by whitelisting only call sites that take a gate.
///
/// `permit` both decides and records. Separating the two would allow a call that was
/// permitted and never audited, which is the shape of the failure the register exists to
/// prevent.
pub trait EgressGate: Send + Sync {
    /// Returns `Ok(())` only if the active profile permits `purpose` towards `destination`.
    /// The attempt is recorded either way — a refusal is the most interesting audit row
    /// there is. `destination` is the full URL or host:port about to be contacted, already
    /// resolved where resolution applies, so the record names what was really reached and
    /// not what the config string claimed.
    fn permit(&self, purpose: EgressPurpose, destination: &str) -> Result<()>;
}

/// A gate that permits nothing. The correct default for any code path that has not been
/// given a real one: failing closed means a forgotten wiring shows up as a refusal in the
/// log rather than as a silent, unaudited request.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAllEgress;

impl EgressGate for DenyAllEgress {
    fn permit(&self, purpose: EgressPurpose, destination: &str) -> Result<()> {
        Err(crate::Error::PolicyRefusal {
            profile: "no-gate".into(),
            reason: format!(
                concat!(
                    "{:?} towards {} was refused because no egress gate is wired in; ",
                    "this is a wiring bug, not a configuration choice"
                ),
                purpose, destination
            ),
        })
    }
}

/// Produces vectors. Implemented in `cyberbrain-embed`; consumed by `cyberbrain-index`.
/// Lives here so the index never depends on the embedder's implementation.
pub trait Embedder: Send + Sync {
    /// Vector dimension. Constant for the life of a profile.
    fn dim(&self) -> usize;

    /// Identifies model, dimension and pooling together. Stored alongside the vectors so a
    /// changed model is detected instead of silently degrading search (SPEC §5).
    fn profile_id(&self) -> &str;

    /// L2-normalised vectors, one per input, in input order.
    ///
    /// Degenerate input is the one exception to normalisation (SPEC §6.3): an empty string,
    /// or one whose every token is unknown, yields the **all-zero vector**. Not an error,
    /// because a single empty block must not abort a batch of thousands, and not a NaN,
    /// because a NaN reaching cosine similarity silently poisons every ranking it touches.
    /// A caller scoring vectors must treat an all-zero vector as "no semantic signal" and
    /// skip it rather than divide by its norm.
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;

    /// The vector for a search query. Models trained with asymmetric prompts embed a query
    /// differently from the passage it should find; for those that do not, this is `embed`.
    fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        self.embed(&[query])?
            .into_iter()
            .next()
            .ok_or_else(|| crate::Error::Embed("the embedder returned no vector".into()))
    }
}
