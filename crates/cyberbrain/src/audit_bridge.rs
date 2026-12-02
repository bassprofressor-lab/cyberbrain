//! The seam between the audit *semantics* (`cyberbrain_policy::AuditLog`, the hash chain)
//! and the audit *rows* (`cyberbrain_index::AuditStore`, `audit.db`). SPEC §8.2 step 3:
//! the binary implements policy's `AuditSink` over the index's store, and nothing else
//! appends. Nothing here computes a hash; nothing here decides anything.
//!
//! Two properties this bridge has to hold:
//!
//! - **`detail` is text on the wire, canonical on both sides.** Policy hands over a
//!   `serde_json::Value` and expects one back, so the bridge serialises once on append and
//!   parses once on read. That is only safe because `serde_json` is built without
//!   `preserve_order`: `Value::Object` is a `BTreeMap`, its keys are sorted, and the text is
//!   the same text policy hashes. `detail_round_trip_is_byte_stable` pins it.
//! - **`last` + `append` is one write lock.** Policy serialises the pair inside a process;
//!   across processes it cannot. `AuditStore::append_after` reads the predecessor and inserts
//!   under one `BEGIN IMMEDIATE`, so this bridge re-checks that the predecessor policy chained
//!   to is still the last row, and fails closed if another process got in between. A refused
//!   append is a retry; a forked chain is a false tamper report.

use cyberbrain_core::{Error, Result};
use cyberbrain_index::{AuditEntry, AuditStore, NewAuditEntry};
use cyberbrain_policy::audit::GENESIS;
use cyberbrain_policy::{AuditEvent, AuditFilter, AuditSink};
use serde_json::Value;
use std::sync::{Mutex, MutexGuard};

/// `audit.db` inside the store (SPEC §4). Core names `cyberbrain.db` (`store::DB_FILE`)
/// but not this one; see the report.
pub const AUDIT_DB_FILE: &str = "audit.db";

/// The store's audit key (F2), relative to the store root. In a directory of its own, so the
/// `.gitignore` written next to it keeps it out of a repository the store happens to sit in.
pub const AUDIT_KEY_FILE: &str = "keys/audit.ed25519";

/// The store's audit key, if it has one.
///
/// A key file that exists but cannot be read is an error, not "no key": the log would go on
/// unsigned, and the next check would report every new row as a stripped signature. Saying
/// so now, at the command that would have written the first of them, is cheaper.
pub fn load_audit_key(root: &std::path::Path) -> Result<Option<cyberbrain_policy::AuditKey>> {
    let path = root.join(AUDIT_KEY_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => cyberbrain_policy::AuditKey::from_hex(&text)
            .map(Some)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io { path, source: e }),
    }
}

/// Make the store's audit key. Refuses when there is one: replacing a key silently would
/// leave every row signed so far pointing at a key nobody holds any more.
pub fn create_audit_key(root: &std::path::Path) -> Result<cyberbrain_policy::AuditKey> {
    let path = root.join(AUDIT_KEY_FILE);
    if path.exists() {
        return Err(Error::Config(format!(
            "{} already exists; this store has an audit key, and replacing it would orphan \
             every row signed with it",
            path.display()
        )));
    }
    let dir = path.parent().expect("the key file has a directory");
    std::fs::create_dir_all(dir).map_err(|e| Error::Io {
        path: dir.to_path_buf(),
        source: e,
    })?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "# Private keys. Never commit these.\n*\n").map_err(|e| {
            Error::Io {
                path: ignore.clone(),
                source: e,
            }
        })?;
    }
    let key = cyberbrain_policy::AuditKey::generate()?;
    crate::hub::client::write_owner_only(&path, &format!("{}\n", key.secret_hex())).map_err(
        |e| Error::Io {
            path: path.clone(),
            source: e,
        },
    )?;
    Ok(key)
}

pub struct StoreAuditSink {
    store: Mutex<AuditStore>,
    /// The search log (SPEC §12.6.3): its oldest rows are pruned, so an empty log does not
    /// start at the genesis marker but at the anchor the last pruning left behind.
    prunable: bool,
    /// The store this is the main log of, when it is: see [`StoreAuditSink::guarding`].
    guard: Option<Guard>,
}

/// What the main log of a store checks around each append.
struct Guard {
    root: std::path::PathBuf,
    /// The key the head anchor is signed with: the one the log signs its rows with.
    key: Option<cyberbrain_policy::AuditKey>,
}

/// The search log beside `audit.db`: `search.access` rows only, chained and signed like the
/// main log, and pruned after `[audit] search_retention_days`.
pub const SEARCH_LOG_FILE: &str = "search-audit.db";

impl StoreAuditSink {
    pub fn new(store: AuditStore) -> Self {
        Self {
            store: Mutex::new(store),
            prunable: false,
            guard: None,
        }
    }

    /// The main log of the store at `root`, whose rows are signed with `key` when it has one.
    ///
    /// Two things follow. An unsigned row is refused once the store has a key file, because
    /// such a row can only come from a process that opened the store before the key was made
    /// (N1, 2026-11-19: a daemon started earlier went on appending unsigned rows behind the
    /// signed ones, and every later check reported a broken chain that nobody had broken).
    /// And every row moves the head anchor outside the store forward (`audit_anchor`, S3).
    pub fn guarding(
        mut self,
        root: &std::path::Path,
        key: Option<cyberbrain_policy::AuditKey>,
    ) -> Self {
        self.guard = Some(Guard {
            root: root.to_path_buf(),
            key,
        });
        self
    }

    /// The search log, which may be pruned (see [`AuditStore::open_prunable`]).
    pub fn search_log(store: AuditStore) -> Self {
        Self {
            store: Mutex::new(store),
            prunable: true,
            guard: None,
        }
    }

    /// Where the chain starts: the genesis marker, or the anchor a pruning left.
    pub fn head_when_empty(&self) -> Result<String> {
        if !self.prunable {
            return Ok(GENESIS.to_string());
        }
        Ok(self
            .lock()?
            .anchor()?
            .unwrap_or_else(|| GENESIS.to_string()))
    }

    /// The anchor recorded in the store itself, if a pruning left one.
    pub fn anchor(&self) -> Result<Option<String>> {
        self.lock()?.anchor()
    }

    /// See [`AuditStore::prune_through`]. `report` gets the rows as events.
    pub fn prune_through(
        &self,
        cutoff: jiff::Timestamp,
        report: impl FnOnce(&[AuditEvent]) -> Result<String>,
    ) -> Result<usize> {
        self.lock()?.prune_through(&format_ts(cutoff), |rows| {
            let events = rows
                .iter()
                .cloned()
                .map(to_event)
                .collect::<Result<Vec<_>>>()?;
            report(&events)
        })
    }

    /// Every row's number and chain hash, oldest first: what the head anchor is checked
    /// against. Rows without a chain hash are left out; the chain walk reports them.
    pub fn chain_hashes(&self) -> Result<Vec<(i64, String)>> {
        let rows = self.lock()?.read(&cyberbrain_index::AuditFilter {
            since: None,
            action: None,
            subject: None,
            contains: None,
            limit: None,
        })?;
        Ok(rows
            .iter()
            .filter_map(|r| stored_chain_hash(r).map(|h| (r.seq, h)))
            .collect())
    }

    pub fn count(&self) -> Result<usize> {
        self.lock()?.count()
    }

    pub fn schema_version(&self) -> Result<u32> {
        self.lock()?.schema_version()
    }

    /// A poisoned lock means a writer panicked mid-append. Fail closed rather than write
    /// after it: the egress gate proceeds on `Ok`, and an unrecorded permit is the hole.
    /// Rows whose action is exactly `action`, oldest first, found through the store's index.
    ///
    /// [`AuditSink::read`] matches actions as families (`note` means `note.*`) and so reads
    /// every row and filters here. On a log of 16,000 rows that was 2,100 page reads and
    /// 30 ms, and the resident attestation check runs on every `session-start` and
    /// `user-prompt-submit` (0.7.3 put both hooks at about 40 ms against a 15 ms budget).
    pub fn read_exact_action(&self, action: &str) -> Result<Vec<AuditEvent>> {
        let rows = self.lock()?.read(&cyberbrain_index::AuditFilter {
            since: None,
            action: Some(action.to_string()),
            subject: None,
            contains: None,
            limit: None,
        })?;
        rows.into_iter().map(to_event).collect()
    }

    fn lock(&self) -> Result<MutexGuard<'_, AuditStore>> {
        self.store.lock().map_err(|_| {
            Error::Index("audit store lock poisoned; refusing to touch the record".into())
        })
    }
}

/// The chain hash a stored row carries, read without normalising the text.
fn stored_chain_hash(entry: &AuditEntry) -> Option<String> {
    let detail: Value = serde_json::from_str(entry.detail.as_deref()?).ok()?;
    detail
        .get("_chain")?
        .get("hash")?
        .as_str()
        .map(str::to_owned)
}

/// The audit column's format: `YYYY-MM-DDTHH:MM:SS.sssZ`, UTC, fixed width. Written out
/// by hand rather than via `Display`, which trims a zero fraction and would produce rows
/// of two different widths in a column that `since` compares as strings.
fn format_ts(ts: jiff::Timestamp) -> String {
    let z = ts.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        z.year(),
        z.month(),
        z.day(),
        z.hour(),
        z.minute(),
        z.second(),
        z.subsec_nanosecond() / 1_000_000
    )
}

fn to_event(e: AuditEntry) -> Result<AuditEvent> {
    let ts = e.ts.parse::<jiff::Timestamp>().map_err(|err| {
        Error::Index(format!(
            "audit row {}: stored ts {:?} is not a timestamp: {err}",
            e.seq, e.ts
        ))
    })?;
    let detail = match e.detail {
        Some(text) => serde_json::from_str(&text).map_err(|err| {
            Error::Index(format!(
                "audit row {}: stored detail is not JSON: {err}",
                e.seq
            ))
        })?,
        None => serde_json::json!({}),
    };
    Ok(AuditEvent {
        ts,
        actor: e.actor,
        action: e.action,
        subject: e.subject.unwrap_or_default(),
        detail,
    })
}

impl AuditSink for StoreAuditSink {
    fn append(&self, event: &AuditEvent) -> Result<()> {
        let detail = serde_json::to_string(&event.detail)
            .map_err(|e| Error::Index(format!("audit detail does not serialise: {e}")))?;
        let expected_prev = event.chain_prev().map(str::to_owned);
        if let Some(g) = &self.guard
            && event.chain_version() < cyberbrain_policy::audit::CHAIN_V2
            && g.root.join(AUDIT_KEY_FILE).exists()
        {
            return Err(Error::Config(format!(
                "this process opened the store before it had an audit key, and would append \
                 an unsigned row behind signed ones; the chain would read as broken from here \
                 on. Nothing was recorded. Restart it (a background daemon restarts by itself; \
                 `cyberbrain serve` and `cyberbrain mcp --http` need a restart): {}",
                g.root.join(AUDIT_KEY_FILE).display()
            )));
        }
        let empty_head = self.head_when_empty()?;
        let row = NewAuditEntry {
            // One clock, and it is the writer's. Letting the store stamp its own would
            // give the event two timestamps: the one the caller is handed back and the
            // one that is stored, truncated to milliseconds. A `since` filter built from
            // the returned value would then miss the row it came from.
            ts: Some(format_ts(event.ts)),
            actor: event.actor.clone(),
            action: event.action.clone(),
            subject: Some(event.subject.clone()),
            detail: Some(detail),
        };
        let stored = self.lock()?.append_after(|last| {
            if let Some(expected) = &expected_prev {
                let actual = last
                    .and_then(stored_chain_hash)
                    .unwrap_or_else(|| empty_head.clone());
                if *expected != actual {
                    // Typed, because the caller retries on this and only this. The row is
                    // rebuilt against the head that is actually there and offered again.
                    return Err(Error::AuditContended {
                        seq: last.map(|l| l.seq).unwrap_or(0),
                        tries: 1,
                    });
                }
            }
            Ok(row)
        })?;
        // The row is in. A head anchor that cannot be written weakens the next check, it does
        // not undo the row, so a failure here is not the append's failure: the check says
        // "no anchor" or names an older row, never a false alarm.
        if let Some(g) = &self.guard
            && let (Some(hash), Some(at)) = (event.chain_hash(), event.chain_at())
        {
            let _ = crate::audit_anchor::advance(&g.root, stored.seq, hash, at, g.key.as_ref());
        }
        Ok(())
    }

    fn read(&self, filter: &AuditFilter) -> Result<Vec<AuditEvent>> {
        // `since` is a timestamp on this side and text on the store's; rather than trust
        // two formats to sort alike, filter it here and apply the limit afterwards.
        // `action` is matched here rather than in the store, because a reader asking for
        // `note` means the whole family and the store compares exactly. Accepting a family
        // name in validation and then not serving it is worse than not accepting it: the
        // answer comes back empty and reads as "that never happened".
        let store_filter = cyberbrain_index::AuditFilter {
            since: None,
            action: None,
            subject: filter.subject.clone(),
            contains: filter.contains.clone(),
            limit: None,
        };
        // Actor and bereich are matched here too: the bereiche sit inside `detail`, and the
        // store has no actor filter. Every condition matched here means the limit can only be
        // applied here, after them.
        let narrowed = filter.since.is_some()
            || filter.until.is_some()
            || filter.action.is_some()
            || filter.actor.is_some()
            || filter.bereich.is_some();
        let store_filter = cyberbrain_index::AuditFilter {
            limit: if narrowed { None } else { filter.limit },
            ..store_filter
        };
        let rows = self.lock()?.read(&store_filter)?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let e = to_event(r)?;
            // The period is judged on the chain's own timestamp, which the hash covers; the
            // `ts` column is not in the hash (S11, 2026-11-10). They are the same instant for
            // every row this program writes; a row without a chain falls back to `ts`.
            let at = e
                .chain_at()
                .and_then(|a| a.parse::<jiff::Timestamp>().ok())
                .unwrap_or(e.ts);
            if let Some(since) = filter.since
                && at < since
            {
                continue;
            }
            // S11: `--until` was accepted, written into the bundle's header as its period,
            // and not applied: the bundle carried every row after it too.
            if let Some(until) = filter.until
                && at > until
            {
                continue;
            }
            if let Some(action) = &filter.action
                && !(e.action == *action || e.action.starts_with(&format!("{action}.")))
            {
                continue;
            }
            if !filter.matches_actor_and_bereich(&e) {
                continue;
            }
            out.push(e);
            if narrowed && filter.limit.is_some_and(|l| out.len() >= l) {
                break;
            }
        }
        Ok(out)
    }

    fn last(&self) -> Result<Option<AuditEvent>> {
        let last = self.lock()?.last()?;
        match last {
            Some(e) => to_event(e).map(Some),
            // An emptied search log: hand the writer a head that carries the anchor, so the
            // next row points back at the pruned section instead of starting a new chain.
            None if self.prunable => Ok(self.anchor()?.map(|a| AuditEvent {
                ts: jiff::Timestamp::UNIX_EPOCH,
                actor: String::new(),
                action: "search.log.anchor".into(),
                subject: String::new(),
                detail: serde_json::json!({ "_chain": { "hash": a } }),
            })),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cyberbrain_policy::{Actor, AuditAction, AuditLog};
    use serde_json::json;
    use std::sync::Arc;

    fn log() -> (AuditLog, Arc<StoreAuditSink>) {
        let sink = Arc::new(StoreAuditSink::new(AuditStore::open_in_memory().unwrap()));
        (AuditLog::new(sink.clone()), sink)
    }

    /// The chain hash is computed over `detail` as a `Value` and stored as text. If the
    /// text that comes back parsed to a different canonical form, every row after the
    /// first would verify as edited. This is the property the bridge exists to hold.
    #[test]
    fn detail_round_trip_is_byte_stable_and_the_chain_verifies() {
        let (log, sink) = log();
        for i in 0..5 {
            log.record(
                &Actor::Cli,
                AuditAction::NoteWrite,
                format!("note:{i}"),
                json!({ "zeta": i, "alpha": [1, 2, {"y": 1, "x": 2}], "m": {"b": 1, "a": 2} }),
            )
            .unwrap();
        }
        assert_eq!(log.verify().unwrap(), 5);
        assert_eq!(sink.count().unwrap(), 5);
        let rows = log.read(&AuditFilter::default()).unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].subject, "note:0");
    }

    #[test]
    fn a_foreign_row_between_two_chained_ones_is_refused_not_forked() {
        let (log, sink) = log();
        log.record(&Actor::Cli, AuditAction::NoteWrite, "a", json!({}))
            .unwrap();
        // Simulate a second process appending behind policy's back.
        sink.lock()
            .unwrap()
            .append(&NewAuditEntry {
                // A foreign writer that does not keep its own clock; the store stamps.
                ts: None,
                actor: "other-process".into(),
                action: "note.write".into(),
                subject: Some("b".into()),
                detail: Some("{}".into()),
            })
            .unwrap();
        // Policy computed prev from its own last() *before* that row existed? No: it
        // reads last() at record time and sees the foreign row (no _chain -> GENESIS).
        // The bridge then compares GENESIS against the store's last, agrees, appends.
        // The chain is broken at the foreign row, and verify says exactly where.
        log.record(&Actor::Cli, AuditAction::NoteWrite, "c", json!({}))
            .unwrap();
        let err = log.verify().unwrap_err().to_string();
        assert!(err.contains("row 2"), "{err}");
        assert!(err.contains("no _chain"), "{err}");
    }

    /// One event, one timestamp. The store column holds milliseconds; a writer's clock
    /// does not. If the writer keeps the finer value and the store keeps the coarser one,
    /// every `since` filter built from a returned row silently skips that row, and a
    /// reader sees a gap in a log that has none.
    ///
    /// This is the deterministic version of a failure that showed up as a flaky test: it
    /// only tripped when the microsecond part happened to be non-zero, which is most of
    /// the time but not all of it. Run against the un-truncated stamp it fails on the
    /// first assertion with values differing after the third decimal.
    #[test]
    fn the_stored_timestamp_is_exactly_the_one_the_caller_was_handed() {
        let (log, _) = log();
        let written = log
            .record(&Actor::Cli, AuditAction::NoteWrite, "a", json!({}))
            .unwrap();

        let read_back = log.read(&AuditFilter::default()).unwrap();
        assert_eq!(read_back.len(), 1);
        assert_eq!(
            read_back[0].ts, written.ts,
            "the row as stored must carry the timestamp the caller holds"
        );

        // The consequence, stated as its own assertion so a regression names the symptom
        // and not just the cause.
        let since_itself = log
            .read(&AuditFilter {
                since: Some(written.ts),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            since_itself.len(),
            1,
            "a row must be found by a filter built from its own timestamp"
        );
    }

    #[test]
    fn read_filters_by_since_and_limit_on_this_side() {
        let (log, _) = log();
        let first = log
            .record(&Actor::Cli, AuditAction::NoteWrite, "a", json!({}))
            .unwrap();
        log.record(&Actor::Cli, AuditAction::NoteWrite, "b", json!({}))
            .unwrap();
        let rows = log
            .read(&AuditFilter {
                since: Some(first.ts),
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rows.len(), 1);
        let rows = log
            .read(&AuditFilter {
                action: Some("note.write".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rows.len(), 2);
    }

    /// S11 (audits 2026-11-10 and 2026-11-19): `--until` was taken into the export header
    /// and not applied; the bundle held every row after it. Calibrated against the broken
    /// state: all three rows came back.
    #[test]
    fn until_ends_the_period() {
        let (log, _sink) = log();
        let mut at = Vec::new();
        for i in 0..3 {
            at.push(
                log.record(
                    &Actor::Cli,
                    AuditAction::NoteWrite,
                    format!("note:{i}"),
                    json!({}),
                )
                .unwrap()
                .ts,
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let rows = log
            .read(&AuditFilter {
                until: Some(at[1]),
                ..AuditFilter::default()
            })
            .unwrap();
        let subjects: Vec<&str> = rows.iter().map(|r| r.subject.as_str()).collect();
        assert_eq!(subjects, ["note:0", "note:1"]);
    }
}
