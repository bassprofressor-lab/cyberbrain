//! What this store and its hub last agreed on, note by note.
//!
//! The pull used to compare `updated` stamps and let the newer one win. That is wrong in the
//! one case that matters: Ben changes a note and has not sent it, Anna changes it later and
//! sends, Ben pulls. Anna's stamp is newer, so Ben's text was replaced, on his disk and
//! nowhere else kept (2026-12-22). A stamp says when, never whether both sides moved. For
//! that each side has to be compared with the version both had last.

use std::collections::BTreeMap;

use cyberbrain_core::Frontmatter;
use serde::{Deserialize, Serialize};

/// The version of one note both sides had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Synced {
    /// The `updated` the hub held it under. Goes out as `based_on`.
    pub updated: String,
    /// `content_hash` of what the hub held. Goes out as `based_on_content`.
    pub hub: String,
    /// `content_hash` of what this store held after taking or sending it. Separate from
    /// `hub`, because a write may normalise what arrived.
    pub local: String,
}

/// Keyed by bereich and name: the hub holds a note per bereich, and one machine may receive
/// several.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncState {
    #[serde(default)]
    pub notes: BTreeMap<String, Synced>,
    /// What a store from before this file remembered: a stamp per name, no content. Read
    /// where `notes` has nothing, and never written.
    #[serde(skip)]
    pub stamps_only: BTreeMap<String, String>,
}

impl SyncState {
    fn key(bereich: &str, name: &str) -> String {
        format!("{bereich}/{name}")
    }

    pub fn get(&self, bereich: &str, name: &str) -> Option<&Synced> {
        self.notes.get(&Self::key(bereich, name))
    }

    pub fn set(&mut self, bereich: &str, name: &str, s: Synced) {
        self.notes.insert(Self::key(bereich, name), s);
    }

    /// The stamp an older version left for this note, where nothing better is known.
    pub fn old_stamp(&self, name: &str) -> Option<&str> {
        self.stamps_only.get(name).map(String::as_str)
    }

    /// This store has talked to its hub, but only ever with a version that kept no hashes.
    pub fn is_from_before(&self) -> bool {
        self.notes.is_empty() && !self.stamps_only.is_empty()
    }
}

/// What a note says, without what differs between two copies that say the same: its id, its
/// stamps, the finding of this machine's own gate, and the anchors and links each machine
/// derives itself. Both the hub and its clients compute it, so a field may be added here but
/// what an existing note hashes to must not change.
pub fn content_hash(f: &Frontmatter, body: &str) -> String {
    let kind = serde_json::to_value(f.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    digest(
        &f.name,
        f.ring.as_u8(),
        &kind,
        f.bereich.as_deref(),
        Some(f),
        None,
        body,
    )
}

/// The same for a note as it travels.
pub fn wire_hash(
    name: &str,
    ring: u8,
    kind: &str,
    bereich: Option<&str>,
    frontmatter: &str,
    body: &str,
) -> String {
    let front = cyberbrain_core::frontmatter::parse(std::path::Path::new(name), frontmatter)
        .ok()
        .map(|p| p.front);
    // Unreadable is not empty: two heads this version cannot read are the same only if they
    // are the same text.
    let unread = (front.is_none() && !frontmatter.trim().is_empty()).then_some(frontmatter);
    digest(name, ring, kind, bereich, front.as_ref(), unread, body)
}

fn digest(
    name: &str,
    ring: u8,
    kind: &str,
    bereich: Option<&str>,
    front: Option<&Frontmatter>,
    unread: Option<&str>,
    body: &str,
) -> String {
    let mut h = blake3::Hasher::new();
    // Length first, so no value can run into the next one.
    let mut put = |key: &str, value: &str| {
        h.update(format!("{key}:{}:", value.len()).as_bytes());
        h.update(value.as_bytes());
    };
    put("name", name);
    put("ring", &ring.to_string());
    put("kind", kind);
    put("bereich", bereich.unwrap_or_default());
    if let Some(f) = front {
        for t in &f.tags {
            put("tag", t);
        }
        for s in &f.supersedes {
            put("supersedes", s);
        }
        for e in &f.evidence {
            put("evidence", e);
        }
        for (key, value) in [
            ("retention", f.retention.clone()),
            ("superseded_by", f.superseded_by.clone()),
            ("valid_from", f.valid_from.map(|t| t.to_string())),
            ("invalid_at", f.invalid_at.map(|t| t.to_string())),
            (
                "evidence_checked",
                f.evidence_checked.map(|t| t.to_string()),
            ),
        ] {
            if let Some(v) = value {
                put(key, &v);
            }
        }
    }
    if let Some(text) = unread {
        put("head", text);
    }
    put("body", body.trim());
    h.finalize().to_hex().to_string()
}
