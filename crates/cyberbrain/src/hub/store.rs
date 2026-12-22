//! What the hub keeps: the devices it knows and the rows they sent.
//!
//! Its own SQLite file, not a store. A store is a project's memory; this is a record of what
//! other machines did, and conflating the two would put someone else's audit trail inside a
//! thing that has `forget` as a first-class operation.
//!
//! The same rule as the store's audit log applies here and for the same reason: `BEFORE
//! UPDATE` and `BEFORE DELETE` triggers abort. A hub whose rows can be edited is a hub whose
//! evidence is worth nothing, and "we would notice" is not a control.

use cyberbrain_core::{Error, Result};
use cyberbrain_policy::AuditEvent;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// The chain state of a device that has never sent anything.
pub const GENESIS: &str = "genesis";

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
    pub last_seen: Option<String>,
    /// Hash of the last row accepted from this device. The next bundle must anchor here.
    pub anchor: String,
    pub rows: i64,
    /// Version this device last reported. `None` until it has sent one.
    pub version: Option<String>,
    /// Why this device's last delivery was turned away, if one was.
    pub last_refusal: Option<String>,
    pub last_refusal_at: Option<String>,
    /// Where this device's chain starts on the hub after a purge: the hash of the last row
    /// removed, and its seq. `None` until something was purged, and then the chain starts at
    /// the genesis marker as it always did.
    pub floor_hash: Option<String>,
    pub floor_seq: Option<i64>,
    /// The machine this device is on, as its deliveries report it. Seats are counted by this:
    /// every project is its own device, and the licence promises a seat per machine.
    pub machine: Option<String>,
    /// When this device's token stops working; `None` for one without an end, which is
    /// every device registered before expiries existed.
    pub expires_at: Option<String>,
}

impl Device {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// What became of an offered note.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum NoteOutcome {
    /// Taken: either the hub held nothing, or the sender built on what it holds.
    Stored,
    /// The sender re-sent what is already held. Not an error and not a change.
    Unchanged,
    /// Two machines changed it without seeing each other. Both versions are kept and
    /// somebody has to say which one stands.
    Conflict { id: String, held_updated: String },
}

/// What an erasure actually removed. Counted rather than assumed.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct ErasureCount {
    pub notes: usize,
    pub conflicts: usize,
}

/// Two versions of one note that nobody has reconciled yet.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NoteConflict {
    pub id: String,
    pub bereich: String,
    pub name: String,
    pub held_updated: String,
    pub held_from_device: String,
    pub offered_updated: String,
    pub offered_from_device: String,
    pub offered_frontmatter: String,
    pub offered_body: String,
    pub based_on: Option<String>,
    pub detected_at: String,
}

/// One note the hub holds for a bereich.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SyncedNote {
    pub id: String,
    pub bereich: String,
    pub name: String,
    pub ring: u8,
    pub kind: String,
    pub updated: String,
    pub frontmatter: String,
    pub body: String,
    pub from_device: String,
}

pub struct HubStore {
    // Private, except to the tests in this module, which need to simulate the one attack
    // the triggers cannot stop: dropping them and rewriting a row. That is exactly the
    // shape the chain exists to catch, so it has to be reachable to prove it.
    #[cfg(not(test))]
    conn: Connection,
    #[cfg(test)]
    pub(super) conn: Connection,
}

fn ix<T>(r: rusqlite::Result<T>) -> Result<T> {
    r.map_err(|e| Error::Index(format!("hub store: {}", explain(e))))
}

/// SQLite's own words, plus what to do about them where we know.
///
/// "attempt to write a readonly database" is the message a person gets for running `hub add`
/// in an ordinary prompt: the record belongs to the service account, everybody else may read
/// it, and SQLite therefore opened it read-only. The sentence is accurate and tells the
/// reader nothing they can act on, which for a command they typed on purpose is the same as
/// telling them nothing.
pub(super) fn explain(e: rusqlite::Error) -> String {
    let text = e.to_string();
    let readonly = matches!(
        e,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::ReadOnly,
                ..
            },
            _
        )
    );
    if !readonly {
        return text;
    }
    let hint = if cfg!(windows) {
        concat!(
            "the record belongs to the account the hub service runs as, and this prompt is ",
            "not elevated. Open one with Run as administrator and try again."
        )
    } else {
        concat!(
            "the record belongs to the account the hub runs as. Try again as that user, or ",
            "with sudo."
        )
    };
    format!("{text} — {hint}")
}

/// Principal ids to names, for anything a person reads. See `HubStore::principal_names`.
#[derive(Debug, Clone, Default)]
pub struct Names(std::collections::HashMap<String, String>);

impl Names {
    /// The name behind an id. What is not a principal is shown as it is stored: `cli` and
    /// `hub-page` say how something was done, and an id nobody holds any more is still
    /// better than a blank.
    pub fn of<'a>(&'a self, who: &'a str) -> &'a str {
        self.0.get(who).map(String::as_str).unwrap_or(who)
    }
}

/// An editor's bereich written down and waiting for a countersignature.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingAssignment {
    pub principal: String,
    pub bereich: String,
    /// `hub-page`, `cli` or a principal's id.
    pub assigned_by: Option<String>,
    pub added_at: String,
}

/// What came of a countersignature attempt. Each one is a different sentence to the person
/// holding the credential, so they are not collapsed into a bool.
#[derive(Debug, Clone, PartialEq)]
pub enum CountersignOutcome {
    Signed,
    Unknown,
    Withdrawn,
    AlreadySigned {
        by: String,
    },
    /// The person who wrote the grant is the person trying to sign it.
    SamePerson,
}

impl HubStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| Error::Io {
                path: parent.to_path_buf(),
                source: e,
            })?;
        }
        let conn = ix(Connection::open(path))?;
        // The record holds note text, people and their credentials' hashes: the owner's alone
        // (S18, 2026-11-10: hub.db, its WAL and backups were 0644). SQLite gives the WAL and
        // shared-memory files the database's own mode, so this covers them as they appear.
        owner_only(path);
        // The CLI opens this file while the server holds it open too. Without a timeout the
        // second writer fails at once with "database is locked" instead of waiting its turn.
        ix(conn.busy_timeout(std::time::Duration::from_secs(10)))?;
        let s = Self { conn };
        s.migrate()?;
        Ok(s)
    }

    /// Write a consistent copy of the whole record to `to`, for `hub backup`.
    ///
    /// `VACUUM INTO`, not a file copy. The record runs in WAL mode, so the newest rows may
    /// still live in `hub.db-wal`, and a copy of `hub.db` alone opens, verifies and misses
    /// them; the first version did exactly that. This reads one snapshot through SQLite, so
    /// deliveries keep arriving while it runs, and the copy is a single file with no WAL of
    /// its own to lose. Never over an existing file: replacing last night's backup with a
    /// broken one is how a backup disappears.
    pub fn backup_to(&self, to: &Path) -> Result<()> {
        if to.exists() {
            // A user error, not an I/O failure: the command was asked for something it will
            // not do, and exit 1 says so where exit 2 would read as a crash.
            return Err(Error::Config(format!(
                "{}: a backup is never written over an existing file; pick a new name",
                to.display()
            )));
        }
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| Error::Io {
                path: parent.to_path_buf(),
                source: e,
            })?;
        }
        let target = to.to_str().ok_or_else(|| {
            Error::Index(format!(
                "{} is not valid UTF-8, which SQLite needs for a file name",
                to.display()
            ))
        })?;
        ix(self.conn.execute("VACUUM INTO ?1", params![target]))?;
        owner_only(to);
        Ok(())
    }

    #[cfg(test)]
    pub fn in_memory() -> Result<Self> {
        let conn = ix(Connection::open_in_memory())?;
        let s = Self { conn };
        s.migrate()?;
        Ok(s)
    }

    pub(super) fn migrate(&self) -> Result<()> {
        ix(self.conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;

             CREATE TABLE IF NOT EXISTS devices (
                 id          TEXT PRIMARY KEY,
                 name        TEXT NOT NULL,
                 token_hash  TEXT NOT NULL UNIQUE,
                 created_at  TEXT NOT NULL,
                 revoked_at  TEXT,
                 last_seen   TEXT,
                 anchor      TEXT NOT NULL,
                 rows        INTEGER NOT NULL DEFAULT 0,
                 version     TEXT,
                 -- The last delivery this device made that was turned away, and why.
                 -- Without it a gap is invisible: a delivery that does not continue the
                 -- chain is refused, so it leaves no rows — and the fleet view would show a
                 -- device that simply went quiet, which is a different problem with a
                 -- different fix.
                 last_refusal    TEXT,
                 last_refusal_at TEXT
             );

             CREATE TABLE IF NOT EXISTS entries (
                 device      TEXT NOT NULL REFERENCES devices(id),
                 seq         INTEGER NOT NULL,
                 ts          TEXT NOT NULL,
                 actor       TEXT NOT NULL,
                 action      TEXT NOT NULL,
                 subject     TEXT NOT NULL,
                 detail      TEXT NOT NULL,
                 hash        TEXT NOT NULL,
                 received_at TEXT NOT NULL,
                 PRIMARY KEY (device, seq)
             );

             -- Append-only, enforced by the database rather than by everyone remembering.
             CREATE TRIGGER IF NOT EXISTS entries_no_update
                 BEFORE UPDATE ON entries
                 BEGIN SELECT raise(ABORT, 'the hub record is append-only'); END;
             -- A fleet invitation: one code that enrols up to `max_uses` projects until
             -- `expires_at`. Only its hash is kept, like a device token, so a copy of the
             -- record is not a working invitation.
             CREATE TABLE IF NOT EXISTS enrolment_codes (
                 id         TEXT PRIMARY KEY,
                 code_hash  TEXT NOT NULL UNIQUE,
                 label      TEXT NOT NULL,
                 max_uses   INTEGER NOT NULL,
                 uses       INTEGER NOT NULL DEFAULT 0,
                 expires_at TEXT NOT NULL,
                 created_by TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 revoked_at TEXT
             );

             -- A purge of old activity rows under the hub's retention period: written down by
             -- one person, carried out when a second one signs (`countersign_purge`).
             CREATE TABLE IF NOT EXISTS purges (
                 id           TEXT PRIMARY KEY,
                 cutoff       TEXT NOT NULL,
                 retention    TEXT NOT NULL,
                 reason       TEXT NOT NULL,
                 proposed_by  TEXT NOT NULL,
                 created_at   TEXT NOT NULL,
                 approved_by  TEXT,
                 approved_at  TEXT,
                 rows_removed INTEGER
             );

             -- Holds a row only inside the transaction that carries out a purge. The delete
             -- trigger on `entries` (see `upgrade_delete_trigger`) lets a row go only while its
             -- device has a window here and the row lies below it.
             CREATE TABLE IF NOT EXISTS purge_window (
                 device    TEXT PRIMARY KEY,
                 below_seq INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS entries_by_ts ON entries(ts);

             -- One row, holding the licence text. In the record rather than a file beside
             -- it so that moving the hub moves its licence with it.
             CREATE TABLE IF NOT EXISTS settings (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );

             -- People, as opposed to machines. Same token discipline as devices.
             CREATE TABLE IF NOT EXISTS principals (
                 id         TEXT PRIMARY KEY,
                 name       TEXT NOT NULL,
                 role       TEXT NOT NULL,
                 token_hash TEXT NOT NULL UNIQUE,
                 created_at TEXT NOT NULL,
                 revoked_at TEXT
             );

             -- Requests to read activity, and what became of them.
             CREATE TABLE IF NOT EXISTS access_requests (
                 id           TEXT PRIMARY KEY,
                 requester    TEXT NOT NULL REFERENCES principals(id),
                 device       TEXT,
                 from_ts      TEXT,
                 to_ts        TEXT,
                 reason       TEXT NOT NULL,
                 created_at   TEXT NOT NULL,
                 approved_by  TEXT REFERENCES principals(id),
                 approved_at  TEXT,
                 expires_at   TEXT,
                 disclosures  INTEGER NOT NULL DEFAULT 0
             );

             -- The hub own events: roles granted, requests made, approvals, disclosures.
             -- Its own chain, because these are the hub actions rather than any device
             -- rows, and asking who looked -- and whether anyone removed that afterwards --
             -- needs the same answer as every other row here.
             CREATE TABLE IF NOT EXISTS hub_audit (
                 seq    INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts     TEXT NOT NULL,
                 actor  TEXT NOT NULL,
                 action TEXT NOT NULL,
                 detail TEXT NOT NULL,
                 prev   TEXT NOT NULL,
                 hash   TEXT NOT NULL
             );
             CREATE TRIGGER IF NOT EXISTS hub_audit_no_update
                 BEFORE UPDATE ON hub_audit
                 BEGIN SELECT raise(ABORT, 'the hub audit is append-only'); END;
             CREATE TRIGGER IF NOT EXISTS hub_audit_no_delete
                 BEFORE DELETE ON hub_audit
                 BEGIN SELECT raise(ABORT, 'the hub audit is append-only'); END;

             -- Which bereich a device may send or receive, and why. The reason is not
             -- decoration: a department boundary is a purpose limitation, and a purpose
             -- nobody wrote down cannot be shown to anybody later.
             CREATE TABLE IF NOT EXISTS bereich_grants (
                 id         TEXT PRIMARY KEY,
                 device     TEXT NOT NULL REFERENCES devices(id),
                 bereich    TEXT NOT NULL,
                 direction  TEXT NOT NULL CHECK (direction IN ('send','receive','both')),
                 reason     TEXT NOT NULL,
                 granted_by TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 -- Both NULL until a second person signs. A grant in that state is written
                 -- down and moves nothing; see `sync_access::BereichGrant::is_effective`.
                 approved_by TEXT,
                 approved_at TEXT,
                 revoked_at TEXT
             );
             CREATE INDEX IF NOT EXISTS bereich_grants_device
                 ON bereich_grants(device, bereich);

             -- Notes the hub holds on behalf of a bereich. The hub is a relay, not the
             -- authority: `name` is unique per bereich, and the newest `updated` wins, so a
             -- hub that loses this table costs a re-push and not a decision.
             CREATE TABLE IF NOT EXISTS synced_notes (
                 id          TEXT NOT NULL,
                 bereich     TEXT NOT NULL,
                 name        TEXT NOT NULL,
                 ring        INTEGER NOT NULL CHECK (ring BETWEEN 2 AND 4),
                 kind        TEXT NOT NULL,
                 updated     TEXT NOT NULL,
                 body        TEXT NOT NULL,
                 frontmatter TEXT NOT NULL,
                 from_device TEXT NOT NULL REFERENCES devices(id),
                 received_at TEXT NOT NULL,
                 PRIMARY KEY (bereich, name)
             );
             CREATE INDEX IF NOT EXISTS synced_notes_bereich ON synced_notes(bereich);

             -- Two machines changed the same note without seeing each other's change. The
             -- offered version is kept beside the held one rather than dropped: last-write-
             -- wins is not a resolution, it is a loss that nobody was told about.
             CREATE TABLE IF NOT EXISTS note_conflicts (
                 id                  TEXT PRIMARY KEY,
                 bereich             TEXT NOT NULL,
                 name                TEXT NOT NULL,
                 held_updated        TEXT NOT NULL,
                 held_from_device    TEXT NOT NULL,
                 offered_updated     TEXT NOT NULL,
                 offered_from_device TEXT NOT NULL,
                 offered_frontmatter TEXT NOT NULL,
                 offered_body        TEXT NOT NULL,
                 based_on            TEXT,
                 detected_at         TEXT NOT NULL,
                 resolved_at         TEXT,
                 resolution          TEXT
             );
             -- Which bereiche a person is responsible for. Only `editor` principals have
             -- these: an admin has none and gets none, because seeing note text is not part
             -- of running the machine.
             -- An assignment takes effect when a countersigner signs it (S18): until then
             -- `approved_at` is NULL and the editor sees nothing of the bereich.
             CREATE TABLE IF NOT EXISTS principal_bereiche (
                 principal   TEXT NOT NULL REFERENCES principals(id),
                 bereich     TEXT NOT NULL,
                 added_at    TEXT NOT NULL,
                 assigned_by TEXT,
                 approved_by TEXT,
                 approved_at TEXT,
                 PRIMARY KEY (principal, bereich)
             );

             CREATE INDEX IF NOT EXISTS note_conflicts_open
                 ON note_conflicts(bereich, name) WHERE resolved_at IS NULL;

             -- A note that was erased. Deliberately carries no text: a record that an
             -- erasure happened must not be a copy of what was erased. It exists so a
             -- machine that delivers the note again learns it was withdrawn, rather than
             -- quietly recreating it (GDPR Art. 17).
             CREATE TABLE IF NOT EXISTS erasures (
                 bereich     TEXT NOT NULL,
                 name        TEXT NOT NULL,
                 erased_at   TEXT NOT NULL,
                 by_device   TEXT NOT NULL,
                 PRIMARY KEY (bereich, name)
             );

             -- The hub's own count of what it took in. Every held note and every erasure
             -- carries the value it was given (`sync_seq`), and a puller's cursor is a value
             -- of this count. One row, only ever counted up.
             CREATE TABLE IF NOT EXISTS sync_clock (
                 id   INTEGER PRIMARY KEY CHECK (id = 1),
                 seq  INTEGER NOT NULL
             );",
        ))?;
        self.add_missing_columns()?;
        self.guard_hub_chain()?;
        self.upgrade_delete_trigger()
    }

    /// One row per predecessor in the hub's chain, enforced by SQLite as well as by `record`.
    ///
    /// Only where the chain has not forked already: the rows are append-only, so a hub that
    /// forked before appending was serialised keeps its fork, and an index that cannot be
    /// built must not stop that hub from opening. `verify_hub_chain` names the fork instead.
    fn guard_hub_chain(&self) -> Result<()> {
        let forked: bool = ix(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM hub_audit GROUP BY prev HAVING COUNT(*) > 1)",
            [],
            |r| r.get(0),
        ))?;
        if !forked {
            ix(self.conn.execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS hub_audit_one_successor ON hub_audit(prev)",
                [],
            ))?;
        }
        Ok(())
    }

    /// The one delete trigger on `entries`, created here rather than in the schema batch.
    ///
    /// It refuses every delete except inside a purge, and there only below the window the
    /// purge opened for that device. A hub created before purges existed has the
    /// unconditional version, and `CREATE TRIGGER IF NOT EXISTS` would leave it that way
    /// forever, so it is replaced once, recognisably: the new one names `purge_window`.
    fn upgrade_delete_trigger(&self) -> Result<()> {
        let sql: Option<String> = ix(self
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'entries_no_delete'",
                [],
                |r| r.get(0),
            )
            .optional())?;
        if sql.as_deref().is_some_and(|s| s.contains("purge_window")) {
            return Ok(());
        }
        ix(self.conn.execute_batch(
            "BEGIN IMMEDIATE;
             DROP TRIGGER IF EXISTS entries_no_delete;
             CREATE TRIGGER entries_no_delete
                 BEFORE DELETE ON entries
                 WHEN NOT EXISTS (SELECT 1 FROM purge_window w
                                  WHERE w.device = old.device AND old.seq < w.below_seq)
                 BEGIN SELECT raise(ABORT, 'the hub record is append-only'); END;
             COMMIT;",
        ))
    }

    /// Bring an existing record up to the current shape.
    ///
    /// `CREATE TABLE IF NOT EXISTS` does nothing to a table that already exists, so a hub
    /// upgraded in place would keep the columns it was created with and fail on the first
    /// query that names a new one. This record is meant to hold a decade of evidence;
    /// upgrading the program must not mean starting it over.
    fn add_missing_columns(&self) -> Result<()> {
        // Only ever additive, and only with a NULL default: a migration that rewrites rows
        // in an append-only record is a contradiction.
        //
        // `approved_by`/`approved_at` arriving NULL is the point rather than a side effect.
        // Grants written before a countersignature was required stop moving notes when the
        // hub is upgraded, and the refusal names the one step that revives them. The other
        // reading — treat what is already there as signed — would carry the hole over the
        // upgrade and call it compatibility.
        for (table, column, ddl) in [
            (
                "devices",
                "version",
                "ALTER TABLE devices ADD COLUMN version TEXT",
            ),
            (
                "devices",
                "last_refusal",
                "ALTER TABLE devices ADD COLUMN last_refusal TEXT",
            ),
            (
                "devices",
                "last_refusal_at",
                "ALTER TABLE devices ADD COLUMN last_refusal_at TEXT",
            ),
            (
                "bereich_grants",
                "approved_by",
                "ALTER TABLE bereich_grants ADD COLUMN approved_by TEXT",
            ),
            (
                "bereich_grants",
                "approved_at",
                "ALTER TABLE bereich_grants ADD COLUMN approved_at TEXT",
            ),
            (
                "devices",
                "floor_hash",
                "ALTER TABLE devices ADD COLUMN floor_hash TEXT",
            ),
            (
                "devices",
                "floor_seq",
                "ALTER TABLE devices ADD COLUMN floor_seq INTEGER",
            ),
            (
                "devices",
                "machine",
                "ALTER TABLE devices ADD COLUMN machine TEXT",
            ),
            // Where the sync count stood when a grant took effect. A device's cursor may be past
            // the notes of a bereich it is granted later, so a fetch delivers that bereich from
            // the start until the cursor has passed this value. NULL on grants from before:
            // they took effect long ago and need no second delivery.
            (
                "bereich_grants",
                "effective_seq",
                "ALTER TABLE bereich_grants ADD COLUMN effective_seq INTEGER",
            ),
            // When a token stops working. NULL on everything registered before expiries
            // existed, which is "never", as it always was.
            (
                "devices",
                "expires_at",
                "ALTER TABLE devices ADD COLUMN expires_at TEXT",
            ),
            (
                "principals",
                "expires_at",
                "ALTER TABLE principals ADD COLUMN expires_at TEXT",
            ),
            // What the offered version was, beyond its text, so taking it takes all of it.
            // NULL on conflicts raised before; those keep the held ring and kind.
            (
                "note_conflicts",
                "offered_ring",
                "ALTER TABLE note_conflicts ADD COLUMN offered_ring INTEGER",
            ),
            (
                "note_conflicts",
                "offered_kind",
                "ALTER TABLE note_conflicts ADD COLUMN offered_kind TEXT",
            ),
            // NULL on rows from before the count. They are older than every cursor the
            // count ever hands out, and the first fetch after the upgrade sends them anyway,
            // because the cursor it brings is a timestamp the hub no longer reads.
            (
                "synced_notes",
                "sync_seq",
                "ALTER TABLE synced_notes ADD COLUMN sync_seq INTEGER",
            ),
            (
                "erasures",
                "sync_seq",
                "ALTER TABLE erasures ADD COLUMN sync_seq INTEGER",
            ),
            // S18 (2026-11-20): an editor's bereich takes a countersignature, as a grant does,
            // and for the reason given above an assignment from before arrives unsigned: the
            // editor sees that bereich again once a countersigner has signed it.
            (
                "principal_bereiche",
                "assigned_by",
                "ALTER TABLE principal_bereiche ADD COLUMN assigned_by TEXT",
            ),
            (
                "principal_bereiche",
                "approved_by",
                "ALTER TABLE principal_bereiche ADD COLUMN approved_by TEXT",
            ),
            (
                "principal_bereiche",
                "approved_at",
                "ALTER TABLE principal_bereiche ADD COLUMN approved_at TEXT",
            ),
        ] {
            if !self.has_column(table, column)? {
                ix(self.conn.execute(ddl, []))?;
            }
        }
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let mut stmt = ix(self.conn.prepare(&format!("PRAGMA table_info({table})")))?;
        let names = ix(stmt.query_map([], |r| r.get::<_, String>(1)))?;
        for n in names {
            if ix(n)? == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Register a device. Returns it with the plaintext token, which is the only time that
    /// value exists anywhere: the table keeps a hash, so a stolen database is not a set of
    /// working credentials.
    pub fn add_device(&self, name: &str, now: &str) -> Result<(Device, String)> {
        self.add_device_until(name, now, None)
    }

    /// [`Self::add_device`] with a token that stops working at `expires_at` (RFC 3339).
    pub fn add_device_until(
        &self,
        name: &str,
        now: &str,
        expires_at: Option<&str>,
    ) -> Result<(Device, String)> {
        let id = format!("dev_{}", cyberbrain_core::NoteId::generate());
        let token = format!("cbh_{}", secret_part());
        let device = Device {
            id: id.clone(),
            name: name.to_string(),
            created_at: now.to_string(),
            revoked_at: None,
            last_seen: None,
            anchor: GENESIS.to_string(),
            rows: 0,
            version: None,
            last_refusal: None,
            last_refusal_at: None,
            floor_hash: None,
            floor_seq: None,
            machine: None,
            expires_at: expires_at.map(str::to_string),
        };
        ix(self.conn.execute(
            "INSERT INTO devices (id, name, token_hash, created_at, anchor, expires_at)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![id, name, token_hash(&token), now, GENESIS, expires_at],
        ))?;
        // In the chain, like a role grant, and for the same reason: a new device is a new
        // pair of eyes on whatever it is later granted, and it used to appear out of
        // nothing. Recorded inside the store rather than at the two call sites, so neither
        // the web form nor `hub add` can be the one that forgets.
        self.record(
            "hub",
            "device.registered",
            serde_json::json!({ "device": device.id, "name": name, "expires_at": expires_at }),
            now,
        )?;
        Ok((device, token))
    }

    pub fn device_by_token(&self, token: &str) -> Result<Option<Device>> {
        let hash = token_hash(token);
        ix(self
            .conn
            .query_row(
                "SELECT id, name, created_at, revoked_at, last_seen, anchor, rows, version,
                        last_refusal, last_refusal_at, floor_hash, floor_seq, machine, expires_at
                 FROM devices WHERE token_hash = ?",
                params![hash],
                row_to_device,
            )
            .optional())
    }

    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, name, created_at, revoked_at, last_seen, anchor, rows, version,
                    last_refusal, last_refusal_at, floor_hash, floor_seq, machine, expires_at
             FROM devices ORDER BY created_at, id",
        ))?;
        let rows = ix(stmt.query_map([], row_to_device))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Revoking is a state, not a deletion: the rows a device sent stay, and so does the
    /// record of who sent them.
    pub fn revoke(&self, id: &str, now: &str) -> Result<bool> {
        let n = ix(self.conn.execute(
            "UPDATE devices SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
            params![now, id],
        ))?;
        // Only when something changed: revoking twice is not two events, and a log that
        // says otherwise is a log somebody has to explain.
        if n > 0 {
            self.record(
                "hub",
                "device.revoked",
                serde_json::json!({ "device": id }),
                now,
            )?;
        }
        Ok(n > 0)
    }

    /// Append verified rows for a device and move its anchor on.
    ///
    /// The caller has already checked the bundle and that its anchor matches this device's.
    /// One transaction: a half-accepted bundle would leave an anchor nobody can continue
    /// from, and the next delivery would look like tampering.
    pub fn append(
        &mut self,
        device: &Device,
        rows: &[AuditEvent],
        new_anchor: &str,
        version: Option<&str>,
        now: &str,
    ) -> Result<i64> {
        let tx = ix(self.conn.transaction())?;
        let mut seq = device.rows;
        for e in rows {
            seq += 1;
            let hash = e.chain_hash().unwrap_or_default();
            ix(tx.execute(
                "INSERT INTO entries (device, seq, ts, actor, action, subject, detail, hash, received_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    device.id,
                    seq,
                    e.ts.to_string(),
                    e.actor,
                    e.action,
                    e.subject,
                    e.detail.to_string(),
                    hash,
                    now
                ],
            ))?;
        }
        ix(tx.execute(
            // A successful delivery clears the refusal: the device is not in that state any
            // more, and a stale complaint in the fleet view is worse than none.
            "UPDATE devices SET anchor = ?, rows = ?, last_seen = ?,
                 version = coalesce(?, version),
                 last_refusal = NULL, last_refusal_at = NULL
             WHERE id = ?",
            params![new_anchor, seq, now, version, device.id],
        ))?;
        ix(tx.commit())?;
        Ok(seq)
    }

    /// Record that a delivery was turned away. Also counts as contact: the device did
    /// reach us, it just could not be taken.
    pub fn note_refusal(&self, device: &str, reason: &str, now: &str) -> Result<()> {
        ix(self.conn.execute(
            "UPDATE devices SET last_refusal = ?, last_refusal_at = ?, last_seen = ?
             WHERE id = ?",
            params![reason, now, now, device],
        ))
        .map(|_| ())
    }

    /// Rows of one device, oldest first: sequence, timestamp and action, never the detail.
    ///
    /// Deliberately narrow. The hub holds other people's audit trails, and a convenience
    /// method that hands out whole rows is how the "collects but does not read" rule would
    /// quietly stop being true. The report in a later slice builds on this shape.
    #[allow(dead_code)] // the fleet report is the next slice; the shape is fixed here.
    pub fn entries(&self, device: &str, limit: usize) -> Result<Vec<(i64, String, String)>> {
        let mut stmt = ix(self
            .conn
            .prepare("SELECT seq, ts, action FROM entries WHERE device = ? ORDER BY seq LIMIT ?"))?;
        let rows = ix(stmt.query_map(params![device, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// One row of the settings table, for the things that are not the licence.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        ix(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?",
                params![key],
                |r| r.get(0),
            )
            .optional())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        ix(self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        ))
        .map(|_| ())
    }

    pub fn clear_setting(&self, key: &str) -> Result<()> {
        ix(self
            .conn
            .execute("DELETE FROM settings WHERE key = ?", params![key]))
        .map(|_| ())
    }

    /// Every setting whose key starts with `prefix`, as (key, value).
    pub fn settings_with_prefix(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = ix(self
            .conn
            .prepare("SELECT key, value FROM settings WHERE substr(key, 1, ?1) = ?2"))?;
        let rows = ix(stmt.query_map(params![prefix.len() as i64, prefix], |r| {
            Ok((r.get(0)?, r.get(1)?))
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Devices whose governance calls failed since `since`, by name, with how many. Read from
    /// the audit rows the devices delivered: a failed call closes its egress ticket as
    /// `egress.failed` (or `egress.abandoned`) with the subject `governance:<origin>`.
    pub fn governance_failures_since(&self, since: &str) -> Result<Vec<(String, String, i64)>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT d.id, d.name, COUNT(*) FROM entries e JOIN devices d ON d.id = e.device
             WHERE e.action IN ('egress.failed', 'egress.abandoned')
               AND e.subject LIKE 'governance:%' AND e.ts >= ?1
               AND d.revoked_at IS NULL
             GROUP BY d.id, d.name ORDER BY d.name",
        ))?;
        let rows = ix(stmt.query_map(params![since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Decoys used on devices since `since`: device id, device name, the fingerprint as the
    /// device recorded it (`canary:<fingerprint>`), and how often. The hub never has a value.
    pub fn canary_hits_since(&self, since: &str) -> Result<Vec<(String, String, String, i64)>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT d.id, d.name, e.subject, COUNT(*) FROM entries e JOIN devices d ON d.id = e.device
             WHERE e.action = 'canary.hit' AND e.ts >= ?1
             GROUP BY d.id, d.name, e.subject ORDER BY d.name, e.subject",
        ))?;
        let rows = ix(stmt.query_map(params![since], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// The installed licence text, if there is one.
    pub fn licence_text(&self) -> Result<Option<String>> {
        ix(self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'licence'",
                [],
                |r| r.get(0),
            )
            .optional())
    }

    pub fn set_licence(&self, text: &str) -> Result<()> {
        ix(self.conn.execute(
            "INSERT INTO settings (key, value) VALUES ('licence', ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![text],
        ))
        .map(|_| ())
    }

    /// Devices that count against the seat limit: everything not revoked.
    ///
    /// Revoked devices are excluded on purpose — a seat freed by someone leaving should be
    /// usable, and their rows stay either way.
    pub fn active_device_count(&self) -> Result<usize> {
        ix(self.conn.query_row(
            "SELECT count(*) FROM devices WHERE revoked_at IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        ))
        .map(|n| n as usize)
    }

    /// Seats in use: machines, not devices.
    ///
    /// Every project a person opens is its own store, so its own device with its own chain,
    /// and the licence promises a seat per machine. Devices that report the same machine share
    /// a seat. A device that has not yet said which machine it is on counts as one of its own
    /// until it does, because guessing would hand out seats nobody paid for.
    pub fn seats_in_use(&self) -> Result<usize> {
        ix(self.conn.query_row(
            "SELECT count(DISTINCT coalesce(machine, id)) FROM devices WHERE revoked_at IS NULL",
            [],
            |r| r.get::<_, i64>(0),
        ))
        .map(|n| n as usize)
    }

    /// Whether registering a device on this machine takes a seat: not when a device that can
    /// still send already reports the same machine.
    pub fn needs_seat(&self, machine: Option<&str>) -> Result<bool> {
        let Some(m) = machine else {
            return Ok(true);
        };
        let n: i64 = ix(self.conn.query_row(
            "SELECT count(*) FROM devices WHERE revoked_at IS NULL AND machine = ?",
            params![m],
            |r| r.get(0),
        ))?;
        Ok(n == 0)
    }

    /// Record which machine a device is on. It comes from the device itself, so it is exactly
    /// as trustworthy as the machine that sends it, which is the trust an offline licence
    /// already rests on.
    pub fn set_machine(&self, device: &str, machine: &str) -> Result<()> {
        ix(self.conn.execute(
            "UPDATE devices SET machine = ? WHERE id = ?",
            params![machine, device],
        ))
        .map(|_| ())
    }

    /// One device's rows, rebuilt as audit events in the order they were accepted.
    ///
    /// The detail column holds the row's JSON exactly as it arrived, `_chain` included, so
    /// what comes back out is what the client signed into its chain — which is the only
    /// reason a report can be re-verified by somebody else.
    pub fn rows_of(&self, device: &str) -> Result<Vec<AuditEvent>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT ts, actor, action, subject, detail FROM entries
             WHERE device = ? ORDER BY seq",
        ))?;
        let rows = ix(stmt.query_map(params![device], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        }))?;
        let mut out = Vec::new();
        for r in rows {
            let (ts, actor, action, subject, detail) = ix(r)?;
            out.push(AuditEvent {
                ts: ts
                    .parse()
                    .map_err(|e| Error::Index(format!("hub store: stored ts {ts:?}: {e}")))?,
                actor,
                action,
                subject,
                detail: serde_json::from_str(&detail)
                    .map_err(|e| Error::Index(format!("hub store: stored detail: {e}")))?,
            });
        }
        Ok(out)
    }

    pub fn total_entries(&self) -> Result<i64> {
        ix(self
            .conn
            .query_row("SELECT count(*) FROM entries", [], |r| r.get(0)))
    }
}

fn row_to_device(r: &rusqlite::Row<'_>) -> rusqlite::Result<Device> {
    Ok(Device {
        id: r.get(0)?,
        name: r.get(1)?,
        created_at: r.get(2)?,
        revoked_at: r.get(3)?,
        last_seen: r.get(4)?,
        anchor: r.get(5)?,
        rows: r.get(6)?,
        version: r.get(7)?,
        last_refusal: r.get(8)?,
        last_refusal_at: r.get(9)?,
        floor_hash: r.get(10)?,
        floor_seq: r.get(11)?,
        machine: r.get(12)?,
        expires_at: r.get(13)?,
    })
}

/// The secret half of a device token, a person's credential or an enrolment code: 256 random
/// bits in hex (S20: it was a ULID, 80 random bits beside a readable timestamp).
fn secret_part() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the operating system has randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Tokens are stored as a hash, like passwords, for the same reason.
fn token_hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_never_stored_in_the_clear() {
        let s = HubStore::in_memory().unwrap();
        let (_, token) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        let stored: String = s
            .conn
            .query_row("SELECT token_hash FROM devices", [], |r| r.get(0))
            .unwrap();
        assert_ne!(stored, token);
        assert_eq!(stored, token_hash(&token));
        assert!(s.device_by_token(&token).unwrap().is_some());
        assert!(s.device_by_token("cbh_wrong").unwrap().is_none());
    }

    #[test]
    fn tokens_carry_256_random_bits() {
        let s = HubStore::in_memory().unwrap();
        let (_, a) = s.add_device("a", "2026-09-07T00:00:00Z").unwrap();
        let (_, b) = s.add_device("b", "2026-09-07T00:00:00Z").unwrap();
        for t in [&a, &b] {
            let secret = t.strip_prefix("cbh_").unwrap();
            assert_eq!(secret.len(), 64, "{t}");
            assert!(secret.chars().all(|c| c.is_ascii_hexdigit()), "{t}");
        }
        assert_ne!(a, b);
    }

    #[test]
    fn a_new_device_starts_at_genesis() {
        let s = HubStore::in_memory().unwrap();
        let (d, _) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        assert_eq!(d.anchor, GENESIS);
        assert_eq!(d.rows, 0);
        assert!(d.is_active());
    }

    #[test]
    fn revoking_keeps_the_device_and_its_rows() {
        let s = HubStore::in_memory().unwrap();
        let (d, token) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        assert!(s.revoke(&d.id, "2026-09-08T00:00:00Z").unwrap());
        let back = s.device_by_token(&token).unwrap().unwrap();
        assert!(!back.is_active(), "a revoked device is still findable");
        // Revoking twice is not an error, but it is not a second event either.
        assert!(!s.revoke(&d.id, "2026-09-09T00:00:00Z").unwrap());
    }

    #[test]
    fn the_record_refuses_to_be_edited() {
        let mut s = HubStore::in_memory().unwrap();
        let (d, _) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        let event = AuditEvent {
            ts: "2026-09-07T00:00:01Z".parse().unwrap(),
            actor: "operator".into(),
            action: "note.write".into(),
            subject: "note:x".into(),
            detail: serde_json::json!({"_chain": {"prev": "genesis", "hash": "abc", "at": "t"}}),
        };
        s.append(&d, &[event], "abc", Some("0.2.1"), "2026-09-07T00:00:02Z")
            .unwrap();

        let update = s
            .conn
            .execute("UPDATE entries SET action = 'note.forget'", [])
            .unwrap_err()
            .to_string();
        assert!(update.contains("append-only"), "{update}");
        let delete = s
            .conn
            .execute("DELETE FROM entries", [])
            .unwrap_err()
            .to_string();
        assert!(delete.contains("append-only"), "{delete}");
    }

    fn rows(n: usize) -> Vec<AuditEvent> {
        (1..=n)
            .map(|i| AuditEvent {
                ts: format!("2026-09-07T00:00:0{i}Z").parse().unwrap(),
                actor: "operator".into(),
                action: "note.write".into(),
                subject: format!("note:{i}"),
                detail: serde_json::json!({}),
            })
            .collect()
    }

    /// The window a purge opens admits the rows below it, for its own device, and nothing else.
    #[test]
    fn a_purge_window_lets_only_rows_below_it_go() {
        let mut s = HubStore::in_memory().unwrap();
        let (d, _) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        let (other, _) = s.add_device("desk", "2026-09-07T00:00:00Z").unwrap();
        s.append(&d, &rows(3), "a", None, "2026-09-07T00:00:04Z")
            .unwrap();
        s.append(&other, &rows(3), "b", None, "2026-09-07T00:00:04Z")
            .unwrap();
        s.conn
            .execute(
                "INSERT INTO purge_window (device, below_seq) VALUES (?, 2)",
                params![d.id],
            )
            .unwrap();

        let above = s
            .conn
            .execute(
                "DELETE FROM entries WHERE device = ? AND seq >= 2",
                params![d.id],
            )
            .unwrap_err()
            .to_string();
        assert!(above.contains("append-only"), "{above}");
        let elsewhere = s
            .conn
            .execute(
                "DELETE FROM entries WHERE device = ? AND seq < 2",
                params![other.id],
            )
            .unwrap_err()
            .to_string();
        assert!(elsewhere.contains("append-only"), "{elsewhere}");
        assert_eq!(
            s.conn
                .execute(
                    "DELETE FROM entries WHERE device = ? AND seq < 2",
                    params![d.id]
                )
                .unwrap(),
            1
        );
    }

    /// A hub created before purges existed has the unconditional trigger; opening it replaces
    /// that once, and the replacement still refuses a delete outside a purge.
    #[test]
    fn a_hub_from_before_purges_gets_the_trigger_that_knows_them() {
        let mut s = HubStore::in_memory().unwrap();
        s.conn
            .execute_batch(
                "DROP TRIGGER entries_no_delete;
                 CREATE TRIGGER entries_no_delete BEFORE DELETE ON entries
                 BEGIN SELECT raise(ABORT, 'the hub record is append-only'); END;",
            )
            .unwrap();
        s.upgrade_delete_trigger().unwrap();
        let sql: String = s
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'entries_no_delete'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(sql.contains("purge_window"), "{sql}");

        let (d, _) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        s.append(&d, &rows(1), "a", None, "2026-09-07T00:00:02Z")
            .unwrap();
        let delete = s
            .conn
            .execute("DELETE FROM entries", [])
            .unwrap_err()
            .to_string();
        assert!(delete.contains("append-only"), "{delete}");
    }

    /// A hub from before the sync count opens with the column added, and what it already
    /// held is still delivered: once in full, and not again after that.
    #[test]
    fn a_hub_from_before_the_sync_count_keeps_delivering_what_it_held() {
        let s = HubStore::in_memory().unwrap();
        s.conn
            .execute_batch(
                "ALTER TABLE synced_notes DROP COLUMN sync_seq;
                 ALTER TABLE erasures DROP COLUMN sync_seq;
                 DROP TABLE sync_clock;",
            )
            .unwrap();
        let (d, _) = s.add_device("laptop", "2026-09-07T00:00:00Z").unwrap();
        s.conn
            .execute(
                "INSERT INTO synced_notes (id, bereich, name, ring, kind, updated, frontmatter,
                     body, from_device, received_at)
                 VALUES ('01ARZ3NDEKTSV4RRFFQ69G5FAV', 'disposition', 'old', 2, 'knowledge',
                     '2026-09-07T00:00:00Z', 'fm', 'text', ?1, '2026-09-07T00:00:00Z')",
                params![d.id],
            )
            .unwrap();
        s.migrate().unwrap();
        assert_eq!(s.synced_notes_after("disposition", None).unwrap().len(), 1);
        assert!(
            s.synced_notes_after("disposition", Some(s.sync_clock().unwrap()))
                .unwrap()
                .is_empty()
        );
        s.write_synced_note(
            "01ARZ3NDEKTSV4RRFFQ69G5FAW",
            "disposition",
            "new",
            2,
            "knowledge",
            "2026-09-01T00:00:00Z",
            "fm",
            "text",
            &d.id,
            "2026-09-08T00:00:00Z",
        )
        .unwrap();
        let after = s.synced_notes_after("disposition", Some(0)).unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].name, "new");
    }

    /// The CLI opens `hub.db` itself while the server runs, so two processes append to the
    /// hub's chain. Reading the last hash and appending were two steps with nothing around
    /// them, and two writers could both continue the same row: a fork the triggers then keep
    /// for good. Two connections stand in for the two processes.
    #[test]
    fn two_writers_on_one_hub_keep_one_chain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        HubStore::open(&path).unwrap();
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let s = HubStore::open(&path).unwrap();
                    for i in 0..100 {
                        s.record(
                            &format!("w{w}"),
                            "test.event",
                            serde_json::json!({ "i": i }),
                            "2026-10-25T00:00:00Z",
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().expect("a writer failed");
        }
        let s = HubStore::open(&path).unwrap();
        assert_eq!(s.verify_hub_chain().unwrap(), 400);
    }

    /// A chain that forked before appending was serialised cannot be repaired (the rows are
    /// append-only), so `verify` has to say what it is: which row continues which, a second
    /// time.
    #[test]
    fn a_forked_hub_chain_is_named_as_a_fork() {
        let s = HubStore::in_memory().unwrap();
        let first = s.record("a", "one", serde_json::json!({}), "t1").unwrap();
        s.record("a", "two", serde_json::json!({}), "t2").unwrap();
        // A hub from before the guard: no unique index, so the losing writer of a race could
        // append a second row after `first`.
        s.conn
            .execute_batch("DROP INDEX hub_audit_one_successor")
            .unwrap();
        ix(s.conn.execute(
            "INSERT INTO hub_audit (ts, actor, action, detail, prev, hash)
             VALUES ('t2', 'b', 'other', '{}', ?1, 'whatever')",
            params![first],
        ))
        .unwrap();
        let err = s.verify_hub_chain().unwrap_err().to_string();
        assert!(err.contains("forked"), "{err}");
        assert!(err.contains("row 3") && err.contains("row 1"), "{err}");

        // Such a hub still opens: the guard is left out where it cannot be built, and new
        // rows go on after the newest one.
        s.migrate().unwrap();
        let index: i64 = s
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'hub_audit_one_successor'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 0);
        s.record("a", "three", serde_json::json!({}), "t3").unwrap();
    }

    #[test]
    fn a_resolved_conflict_keeps_its_decision_and_drops_the_texts() {
        let s = HubStore::in_memory().unwrap();
        s.conn
            .execute(
                "INSERT INTO note_conflicts (id, bereich, name, held_updated, held_from_device,
                     offered_updated, offered_from_device, offered_frontmatter, offered_body,
                     detected_at)
                 VALUES ('c1', 'dispo', 'tour', 't1', 'dev_a', 't2', 'dev_b', 'name: tour',
                         'Die abgelehnte Fassung', 't3')",
                [],
            )
            .unwrap();
        assert!(
            s.resolve_conflict("c1", false, "2026-09-07T00:00:05Z")
                .unwrap()
        );
        let (body, front, resolution): (String, String, String) = s
            .conn
            .query_row(
                "SELECT offered_body, offered_frontmatter, resolution FROM note_conflicts",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((body.as_str(), front.as_str()), ("", ""));
        assert_eq!(resolution, "held");
    }
}

// ---------------------------------------------------------------------------------------
// People, requests, and the hub's own chain (slice 7).

use super::access::{AccessRequest, Denied, Principal, Role};

/// One event in the hub's own audit chain.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HubEvent {
    pub seq: i64,
    pub ts: String,
    pub actor: String,
    pub action: String,
    pub detail: serde_json::Value,
    pub hash: String,
}

impl HubStore {
    // ----- note sync: grants and the notes themselves ------------------------------------

    /// Every grant recorded for a device, revoked ones included. `sync_access::may_move`
    /// needs the withdrawn ones to tell "never granted" from "taken away", which are
    /// different answers to whoever reads the refusal.
    pub fn grants_for_device(&self, device: &str) -> Result<Vec<super::sync_access::BereichGrant>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, device, bereich, direction, reason, granted_by, created_at,
                    approved_by, approved_at, revoked_at
             FROM bereich_grants WHERE device = ? ORDER BY created_at",
        ))?;
        let rows = ix(stmt.query_map(params![device], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
            ))
        }))?;
        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                device,
                bereich,
                direction,
                reason,
                granted_by,
                created_at,
                approved_by,
                approved_at,
                revoked_at,
            ) = ix(row)?;
            out.push(super::sync_access::BereichGrant {
                id,
                device,
                bereich,
                direction: super::sync_access::Direction::parse(&direction)?,
                reason,
                granted_by,
                created_at,
                approved_by,
                approved_at,
                revoked_at,
            });
        }
        Ok(out)
    }

    /// One grant, by id.
    pub fn grant(&self, id: &str) -> Result<Option<super::sync_access::BereichGrant>> {
        let device: Option<String> = ix(self
            .conn
            .query_row(
                "SELECT device FROM bereich_grants WHERE id = ?",
                params![id],
                |r| r.get(0),
            )
            .optional())?;
        let Some(device) = device else {
            return Ok(None);
        };
        Ok(self
            .grants_for_device(&device)?
            .into_iter()
            .find(|g| g.id == id))
    }

    /// Let a grant take effect. The second of the two people a bereich takes.
    ///
    /// Refuses the person who wrote it, whatever role they hold: two signatures from one
    /// hand are one signature. Refuses a grant that is already signed, so "countersigned by"
    /// names the person who actually decided rather than the last one to run the command,
    /// and refuses a withdrawn one, because reviving it is a new decision and should look
    /// like one.
    pub fn countersign_grant(
        &self,
        id: &str,
        who: &super::access::Principal,
        now: &str,
    ) -> Result<CountersignOutcome> {
        let Some(g) = self.grant(id)? else {
            return Ok(CountersignOutcome::Unknown);
        };
        if g.revoked_at.is_some() {
            return Ok(CountersignOutcome::Withdrawn);
        }
        if let Some(by) = &g.approved_by {
            return Ok(CountersignOutcome::AlreadySigned {
                by: self.principal_names()?.of(by).to_string(),
            });
        }
        if g.granted_by == who.id {
            return Ok(CountersignOutcome::SamePerson);
        }
        let seq = self.next_sync_seq()?;
        ix(self.conn.execute(
            "UPDATE bereich_grants SET approved_by = ?, approved_at = ?, effective_seq = ?
             WHERE id = ? AND approved_at IS NULL",
            params![who.id, now, seq, id],
        ))?;
        self.record(
            &who.id,
            "grant.countersigned",
            serde_json::json!({
                "id": g.id,
                "device": g.device,
                "bereich": g.bereich,
                "direction": g.direction.as_str(),
                "granted_by": g.granted_by,
                "by": who.name,
            }),
            now,
        )?;
        Ok(CountersignOutcome::Signed)
    }

    /// Record a grant. The caller checks that the granter is an administrator; this writes.
    ///
    /// One argument per column, and a struct to carry them would be a second name for the
    /// row that already has one.
    #[allow(clippy::too_many_arguments)]
    pub fn grant_bereich(
        &self,
        id: &str,
        device: &str,
        bereich: &str,
        direction: super::sync_access::Direction,
        reason: &str,
        granted_by: &str,
        now: &str,
    ) -> Result<()> {
        self.grantable_device(device)?;
        ix(self.conn.execute(
            "INSERT INTO bereich_grants
                (id, device, bereich, direction, reason, granted_by, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                id,
                device,
                bereich,
                direction.as_str(),
                reason,
                granted_by,
                now
            ],
        ))?;
        Ok(())
    }

    /// Whether a grant may name this device, and if not, a sentence that gets the person to
    /// the one they meant.
    ///
    /// The foreign key refused an unknown device already, as "index: hub store: FOREIGN KEY
    /// constraint failed" — true, and useless to somebody who typed the name `hub add` was
    /// given, which is the obvious thing to type. `hub fleet` prints names, not ids, so the
    /// refusal carries the ids itself rather than sending them to look.
    fn grantable_device(&self, device: &str) -> Result<()> {
        const LISTED: usize = 20;
        let devices = self.devices()?;
        if let Some(d) = devices.iter().find(|d| d.id == device) {
            return match &d.revoked_at {
                None => Ok(()),
                Some(at) => Err(Error::Config(format!(
                    "device {} ({}) was revoked at {at}; a grant for it would never move a note",
                    d.id, d.name
                ))),
            };
        }
        let active: Vec<&Device> = devices.iter().filter(|d| d.is_active()).collect();
        let named: Vec<&&Device> = active.iter().filter(|d| d.name == device).collect();
        let why = match named.as_slice() {
            [d] => format!(
                "`{device}` is a device's name; a grant takes its id: --device {}",
                d.id
            ),
            [] if active.is_empty() => {
                format!("this hub has no device `{device}`, and no active device at all")
            }
            [] if active.len() <= LISTED => format!(
                "this hub has no device `{device}`. Its devices:\n{}",
                active
                    .iter()
                    .map(|d| format!("  {}  {}", d.id, d.name))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
            [] => format!(
                "this hub has no device `{device}`; `cyberbrain hub fleet --json` lists all {} \
                 devices with their ids",
                active.len()
            ),
            many => format!(
                "`{device}` is the name of {} devices; give the id of the one you mean:\n{}",
                many.len(),
                many.iter()
                    .map(|d| format!("  {}  created {}", d.id, d.created_at))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        };
        Err(Error::Config(why))
    }

    pub fn revoke_grant(&self, id: &str, now: &str) -> Result<bool> {
        let n = ix(self.conn.execute(
            "UPDATE bereich_grants SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
            params![now, id],
        ))?;
        Ok(n > 0)
    }

    /// What became of one offered note.
    #[allow(clippy::too_many_arguments)]
    pub fn offer_synced_note(
        &self,
        id: &str,
        bereich: &str,
        name: &str,
        ring: u8,
        kind: &str,
        updated: &str,
        frontmatter: &str,
        body: &str,
        based_on: Option<&str>,
        based_on_content: Option<&str>,
        from_device: &str,
        now: &str,
    ) -> Result<NoteOutcome> {
        type Held = (String, String, String, String, u8, String);
        let held: Option<Held> = ix(self
            .conn
            .query_row(
                "SELECT updated, from_device, frontmatter, body, ring, kind
                 FROM synced_notes WHERE bereich = ? AND name = ?",
                params![bereich, name],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional())?;

        match held {
            // Nothing held: nothing to conflict with.
            None => {
                self.write_synced_note(
                    id,
                    bereich,
                    name,
                    ring,
                    kind,
                    updated,
                    frontmatter,
                    body,
                    from_device,
                    now,
                )?;
                Ok(NoteOutcome::Stored)
            }
            Some((held_updated, held_device, held_front, held_body, held_ring, held_kind)) => {
                let hash = |ring: u8, kind: &str, front: &str, body: &str| {
                    super::synced::wire_hash(name, ring, kind, Some(bereich), front, body)
                };
                let held_content = hash(held_ring, &held_kind, &held_front, &held_body);
                // Saying what is held is not a conflict, and not news either: storing it again
                // would hand every device the whole bereich after every delivery. The stamp
                // alone does not say that: a note edited by hand keeps its `updated`, and
                // taking the stamp for the text dropped that edit without a word.
                if (updated == held_updated || based_on == Some(held_updated.as_str()))
                    && hash(ring, kind, frontmatter, body) == held_content
                {
                    return Ok(NoteOutcome::Unchanged);
                }
                // The sender says which version it started from. Equal means it saw what the
                // hub holds and moved on from there: a continuation, and safe to take.
                if based_on == Some(held_updated.as_str())
                    && based_on_content.is_none_or(|c| c == held_content)
                {
                    self.write_synced_note(
                        id,
                        bereich,
                        name,
                        ring,
                        kind,
                        updated,
                        frontmatter,
                        body,
                        from_device,
                        now,
                    )?;
                    return Ok(NoteOutcome::Stored);
                }
                // Offered before and still undecided: one conflict, not one per delivery.
                // Compared by what it says: a hand edit gets a new stamp each time it is sent.
                let offered_content = hash(ring, kind, frontmatter, body);
                let mut stmt = ix(self.conn.prepare(
                    "SELECT id, COALESCE(offered_ring, ?4), COALESCE(offered_kind, ?5),
                            offered_frontmatter, offered_body
                     FROM note_conflicts
                     WHERE bereich = ?1 AND name = ?2 AND offered_from_device = ?3
                       AND held_updated = ?6 AND resolved_at IS NULL",
                ))?;
                let rows = ix(stmt.query_map(
                    params![bereich, name, from_device, ring, kind, held_updated],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, u8>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    },
                ))?;
                for row in rows {
                    let (id, r, k, f, b) = ix(row)?;
                    if hash(r, &k, &f, &b) == offered_content {
                        return Ok(NoteOutcome::Conflict { id, held_updated });
                    }
                }
                // Anything else is two machines that did not see each other. Keep both.
                let cid = format!("nc_{}", cyberbrain_core::NoteId::generate());
                ix(self.conn.execute(
                    "INSERT INTO note_conflicts
                        (id, bereich, name, held_updated, held_from_device, offered_updated,
                         offered_from_device, offered_frontmatter, offered_body, based_on,
                         detected_at, offered_ring, offered_kind)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        cid,
                        bereich,
                        name,
                        held_updated,
                        held_device,
                        updated,
                        from_device,
                        frontmatter,
                        body,
                        based_on,
                        now,
                        ring,
                        kind
                    ],
                ))?;
                Ok(NoteOutcome::Conflict {
                    id: cid,
                    held_updated,
                })
            }
        }
    }

    /// Hold a note on behalf of a bereich, unconditionally. Callers reach this through
    /// `offer_synced_note`, which is where the decision lives.
    #[allow(clippy::too_many_arguments)]
    fn write_synced_note(
        &self,
        id: &str,
        bereich: &str,
        name: &str,
        ring: u8,
        kind: &str,
        updated: &str,
        frontmatter: &str,
        body: &str,
        from_device: &str,
        now: &str,
    ) -> Result<()> {
        let seq = self.next_sync_seq()?;
        ix(self.conn.execute(
            "INSERT INTO synced_notes
                (id, bereich, name, ring, kind, updated, frontmatter, body, from_device,
                 received_at, sync_seq)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(bereich, name) DO UPDATE SET
                id = excluded.id, ring = excluded.ring, kind = excluded.kind,
                updated = excluded.updated, frontmatter = excluded.frontmatter,
                body = excluded.body, from_device = excluded.from_device,
                received_at = excluded.received_at, sync_seq = excluded.sync_seq",
            params![
                id,
                bereich,
                name,
                ring,
                kind,
                updated,
                frontmatter,
                body,
                from_device,
                now,
                seq
            ],
        ))?;
        Ok(())
    }

    /// Count one more thing taken in, and return its number.
    ///
    /// The cursor a puller keeps used to be the newest `updated` it had seen, which is the
    /// writer's clock. A note written offline at 12:00 and pushed at 13:00 then sat below the
    /// cursor of a device that pulled at 12:30 and never arrived there. The hub's own count
    /// orders by arrival, which is the order a puller needs.
    fn next_sync_seq(&self) -> Result<i64> {
        ix(self.conn.query_row(
            "INSERT INTO sync_clock (id, seq) VALUES (1, 1)
             ON CONFLICT(id) DO UPDATE SET seq = seq + 1
             RETURNING seq",
            [],
            |r| r.get(0),
        ))
    }

    /// The newest number `next_sync_seq` has handed out, 0 before the first.
    pub fn sync_clock(&self) -> Result<i64> {
        ix(self
            .conn
            .query_row("SELECT seq FROM sync_clock WHERE id = 1", [], |r| r.get(0))
            .optional())
        .map(|v| v.unwrap_or(0))
    }

    /// Erase a note the hub holds, everywhere it holds it.
    ///
    /// Four places carry the text, not one: the held note's body and frontmatter, and the
    /// offered body and frontmatter of every conflict about it. An erasure that only clears
    /// `synced_notes` leaves the text sitting in a conflict row, which is the same data with
    /// a different column name.
    ///
    /// Returns how many rows in each, so the caller can say what was actually removed rather
    /// than assert that something was.
    pub fn erase_note(
        &self,
        bereich: &str,
        name: &str,
        by_device: &str,
        now: &str,
    ) -> Result<ErasureCount> {
        let notes = ix(self.conn.execute(
            "DELETE FROM synced_notes WHERE bereich = ? AND name = ?",
            params![bereich, name],
        ))?;
        let conflicts = ix(self.conn.execute(
            "DELETE FROM note_conflicts WHERE bereich = ? AND name = ?",
            params![bereich, name],
        ))?;
        // The tombstone carries no text. It is what stops the next delivery from recreating
        // what somebody asked to have removed.
        let seq = self.next_sync_seq()?;
        ix(self.conn.execute(
            "INSERT INTO erasures (bereich, name, erased_at, by_device, sync_seq)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(bereich, name) DO UPDATE SET
                erased_at = excluded.erased_at, by_device = excluded.by_device,
                sync_seq = excluded.sync_seq",
            params![bereich, name, now, by_device, seq],
        ))?;
        Ok(ErasureCount { notes, conflicts })
    }

    /// Whether this bereich holds a note of this name, as a held note, a conflict row or an
    /// earlier erasure. An erasure marker is only written for one it does (S15): a marker
    /// travels to every receiver of the bereich, and one for a name the bereich never held is
    /// about somebody else's note.
    pub fn bereich_knows_note(&self, bereich: &str, name: &str) -> Result<bool> {
        ix(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM synced_notes WHERE bereich = ?1 AND name = ?2)
                 OR EXISTS (SELECT 1 FROM note_conflicts WHERE bereich = ?1 AND name = ?2)
                 OR EXISTS (SELECT 1 FROM erasures WHERE bereich = ?1 AND name = ?2)",
            params![bereich, name],
            |r| r.get(0),
        ))
    }

    /// Was this note erased, and when? Checked before taking a delivery, so a machine that
    /// still has its own copy cannot put it back.
    pub fn erased_at(&self, bereich: &str, name: &str) -> Result<Option<String>> {
        ix(self
            .conn
            .query_row(
                "SELECT erased_at FROM erasures WHERE bereich = ? AND name = ?",
                params![bereich, name],
                |r| r.get::<_, String>(0),
            )
            .optional())
    }

    /// Every text column of every table, concatenated. Only for the erasure test, which
    /// checks the whole record rather than a list of columns: a table added later must not
    /// be able to reintroduce erased text without that test noticing.
    #[cfg(test)]
    pub fn dump_all_text(&self) -> Result<String> {
        let mut out = String::new();
        let mut tables = Vec::new();
        {
            let mut stmt = ix(self
                .conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table'"))?;
            let rows = ix(stmt.query_map([], |r| r.get::<_, String>(0)))?;
            for r in rows {
                tables.push(ix(r)?);
            }
        }
        for t in tables {
            let mut stmt = ix(self.conn.prepare(&format!("SELECT * FROM \"{t}\"")))?;
            let cols = stmt.column_count();
            let rows = ix(stmt.query_map([], move |r| {
                let mut line = String::new();
                for i in 0..cols {
                    if let Ok(v) = r.get::<_, String>(i) {
                        line.push_str(&v);
                        line.push('\n');
                    }
                }
                Ok(line)
            }))?;
            for r in rows {
                out.push_str(&ix(r)?);
            }
        }
        Ok(out)
    }

    /// Notes a device may fetch: everything held in the bereiche it holds a receive grant
    /// in, taken in after `after` on the hub's count (`sync_clock`). The filter is by grant
    /// and not by request, so asking for a bereich you were not granted returns nothing
    /// rather than an error — a fetch is not a place to learn which departments exist.
    pub fn notes_for_device(&self, device: &str, after: Option<i64>) -> Result<Vec<SyncedNote>> {
        let grants = self.grants_for_device(device)?;
        let mut out = Vec::new();
        // `is_effective`, not `is_active`: a grant nobody countersigned is written down and
        // inert. These two loops are the reading side of the same rule `may_move` states,
        // and they answer without asking it — so the rule has to hold here in its own
        // right, or the operator writes themselves a grant and reads the department.
        for g in grants.iter().filter(|g| {
            g.is_effective()
                && matches!(
                    g.direction,
                    super::sync_access::Direction::Receive | super::sync_access::Direction::Both
                )
        }) {
            out.extend(self.synced_notes_after(&g.bereich, self.after_for(&g.id, after)?)?);
        }
        Ok(out)
    }

    /// The cursor to apply to one grant: the device's own, unless the grant took effect after
    /// it, in which case none, so the bereich is delivered from the start once.
    fn after_for(&self, grant: &str, after: Option<i64>) -> Result<Option<i64>> {
        let Some(a) = after else { return Ok(None) };
        let effective: Option<i64> = ix(self.conn.query_row(
            "SELECT effective_seq FROM bereich_grants WHERE id = ?",
            params![grant],
            |r| r.get(0),
        ))?;
        Ok(match effective {
            Some(e) if e > a => None,
            _ => Some(a),
        })
    }

    /// Erasures in the bereiche a device may receive. Sent alongside the notes so a puller
    /// learns that something was withdrawn, not merely that it stopped being offered —
    /// which are indistinguishable if only present notes travel.
    pub fn erasures_for_device(
        &self,
        device: &str,
        after: Option<i64>,
    ) -> Result<Vec<(String, String, String)>> {
        let grants = self.grants_for_device(device)?;
        let mut out = Vec::new();
        // `is_effective`, not `is_active`: a grant nobody countersigned is written down and
        // inert. These two loops are the reading side of the same rule `may_move` states,
        // and they answer without asking it — so the rule has to hold here in its own
        // right, or the operator writes themselves a grant and reads the department.
        for g in grants.iter().filter(|g| {
            g.is_effective()
                && matches!(
                    g.direction,
                    super::sync_access::Direction::Receive | super::sync_access::Direction::Both
                )
        }) {
            let mut stmt = ix(self.conn.prepare(
                "SELECT bereich, name, erased_at FROM erasures
                 WHERE bereich = ? AND (?2 IS NULL OR COALESCE(sync_seq, 0) > ?2)
                 ORDER BY erased_at",
            ))?;
            let rows = ix(stmt
                .query_map(params![g.bereich, self.after_for(&g.id, after)?], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                }))?;
            for r in rows {
                out.push(ix(r)?);
            }
        }
        Ok(out)
    }

    /// Write down that a person is to be in charge of a bereich. Only meaningful for an
    /// `editor`; the caller checks the role, this writes. It takes effect when somebody else
    /// countersigns it ([`countersign_assignment`](Self::countersign_assignment)): an editor
    /// reads the note texts of their bereiche, and the administrator who writes this must not
    /// be the one who decides it (S18). Asking again for one already there changes nothing.
    pub fn assign_bereich(
        &self,
        principal: &str,
        bereich: &str,
        by: &str,
        now: &str,
    ) -> Result<()> {
        ix(self.conn.execute(
            "INSERT INTO principal_bereiche (principal, bereich, added_at, assigned_by)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(principal, bereich) DO NOTHING",
            params![principal, bereich, now, by],
        ))?;
        Ok(())
    }

    /// The second signature on an assignment. Refuses the person who wrote it, one already
    /// signed and one that is not there, as [`countersign_grant`](Self::countersign_grant)
    /// does, and puts both names in the hub's log.
    pub fn countersign_assignment(
        &self,
        principal: &str,
        bereich: &str,
        who: &super::access::Principal,
        now: &str,
    ) -> Result<CountersignOutcome> {
        let row: Option<(Option<String>, Option<String>)> = ix(self
            .conn
            .query_row(
                "SELECT assigned_by, approved_by FROM principal_bereiche
                 WHERE principal = ? AND bereich = ?",
                params![principal, bereich],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional())?;
        let Some((assigned_by, approved_by)) = row else {
            return Ok(CountersignOutcome::Unknown);
        };
        if let Some(by) = approved_by {
            return Ok(CountersignOutcome::AlreadySigned {
                by: self.principal_names()?.of(&by).to_string(),
            });
        }
        // The editor is never the countersigner of their own reading, whatever role the
        // credential was checked for; and two signatures from one hand are one.
        if assigned_by.as_deref() == Some(who.id.as_str()) || principal == who.id {
            return Ok(CountersignOutcome::SamePerson);
        }
        ix(self.conn.execute(
            "UPDATE principal_bereiche SET approved_by = ?, approved_at = ?
             WHERE principal = ? AND bereich = ? AND approved_at IS NULL",
            params![who.id, now, principal, bereich],
        ))?;
        let names = self.principal_names()?;
        self.record(
            &who.id,
            "principal.assignment_countersigned",
            serde_json::json!({
                "principal": principal,
                "name": names.of(principal),
                "bereich": bereich,
                "assigned_by": assigned_by,
                "by": who.name,
            }),
            now,
        )?;
        Ok(CountersignOutcome::Signed)
    }

    /// Assignments written and not yet countersigned, for the countersigner's page.
    pub fn pending_assignments(&self) -> Result<Vec<PendingAssignment>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT principal, bereich, assigned_by, added_at FROM principal_bereiche
             WHERE approved_at IS NULL ORDER BY added_at, principal, bereich",
        ))?;
        let rows = ix(stmt.query_map([], |r| {
            Ok(PendingAssignment {
                principal: r.get(0)?,
                bereich: r.get(1)?,
                assigned_by: r.get(2)?,
                added_at: r.get(3)?,
            })
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Every bereich written down for a person, and whether it is countersigned.
    pub fn assignments_of(&self, principal: &str) -> Result<Vec<(String, bool)>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT bereich, approved_at IS NOT NULL FROM principal_bereiche
             WHERE principal = ? ORDER BY bereich",
        ))?;
        let rows = ix(stmt.query_map(params![principal], |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Take a bereich away from a person. Whether there was one to take.
    pub fn unassign_bereich(&self, principal: &str, bereich: &str) -> Result<bool> {
        let n = ix(self.conn.execute(
            "DELETE FROM principal_bereiche WHERE principal = ? AND bereich = ?",
            params![principal, bereich],
        ))?;
        Ok(n > 0)
    }

    /// The bereiche a person is responsible for: the countersigned ones, and only those.
    pub fn bereiche_of(&self, principal: &str) -> Result<Vec<String>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT bereich FROM principal_bereiche
             WHERE principal = ? AND approved_at IS NOT NULL ORDER BY bereich",
        ))?;
        let rows = ix(stmt.query_map(params![principal], |r| r.get::<_, String>(0)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Open conflicts this person may see: the ones in their bereiche, and no others.
    /// Filtering here rather than at the page means a mistake in a template cannot widen it.
    ///
    /// The held text is fetched alongside. A conflict row holds only the version that was
    /// turned away; showing that on its own asks somebody to choose between a text and a
    /// blank, which is not a choice.
    pub fn conflicts_for_principal(&self, principal: &str) -> Result<Vec<(NoteConflict, String)>> {
        let mut out = Vec::new();
        for b in self.bereiche_of(principal)? {
            for c in self.open_conflicts(&b)? {
                let held: Option<String> = ix(self
                    .conn
                    .query_row(
                        "SELECT body FROM synced_notes WHERE bereich = ? AND name = ?",
                        params![c.bereich, c.name],
                        |r| r.get(0),
                    )
                    .optional())?;
                let held = held.unwrap_or_else(|| {
                    "(the held version is no longer here — it was erased or replaced)".into()
                });
                out.push((c, held));
            }
        }
        Ok(out)
    }

    /// One conflict, but only if this person is responsible for its bereich.
    pub fn conflict_for_principal(
        &self,
        principal: &str,
        id: &str,
    ) -> Result<Option<NoteConflict>> {
        Ok(self
            .conflicts_for_principal(principal)?
            .into_iter()
            .map(|(c, _)| c)
            .find(|c| c.id == id))
    }

    /// Conflicts nobody has decided yet. Open ones only: a resolved conflict is history and
    /// belongs in the log, not in a list of things waiting for a person.
    pub fn open_conflicts(&self, bereich: &str) -> Result<Vec<NoteConflict>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, bereich, name, held_updated, held_from_device, offered_updated,
                    offered_from_device, offered_frontmatter, offered_body, based_on, detected_at
             FROM note_conflicts
             WHERE bereich = ? AND resolved_at IS NULL
             ORDER BY detected_at",
        ))?;
        let rows = ix(stmt.query_map(params![bereich], |r| {
            Ok(NoteConflict {
                id: r.get(0)?,
                bereich: r.get(1)?,
                name: r.get(2)?,
                held_updated: r.get(3)?,
                held_from_device: r.get(4)?,
                offered_updated: r.get(5)?,
                offered_from_device: r.get(6)?,
                offered_frontmatter: r.get(7)?,
                offered_body: r.get(8)?,
                based_on: r.get(9)?,
                detected_at: r.get(10)?,
            })
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Settle one conflict. `take_offered` replaces what is held with the version that was
    /// turned away; otherwise the held version stands. Either way the conflict is closed
    /// with a note of which way it went, so the decision is not folded into the data.
    pub fn resolve_conflict(&self, id: &str, take_offered: bool, now: &str) -> Result<bool> {
        // One transaction: the check that the held version is still the one the conflict was
        // about, the replacement, and the closing. Two separate statements let a delivery in
        // between be overwritten by a decision made about the version before it.
        ix(self.conn.execute_batch("BEGIN IMMEDIATE"))?;
        let done = self.resolve_conflict_in_tx(id, take_offered, now);
        match done {
            Ok(v) => {
                ix(self.conn.execute_batch("COMMIT"))?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    fn resolve_conflict_in_tx(&self, id: &str, take_offered: bool, now: &str) -> Result<bool> {
        let c: Option<(NoteConflict, Option<i64>, Option<String>)> = ix(self
            .conn
            .query_row(
                "SELECT id, bereich, name, held_updated, held_from_device, offered_updated,
                        offered_from_device, offered_frontmatter, offered_body, based_on,
                        detected_at, offered_ring, offered_kind
                 FROM note_conflicts WHERE id = ? AND resolved_at IS NULL",
                params![id],
                |r| {
                    Ok((
                        NoteConflict {
                            id: r.get(0)?,
                            bereich: r.get(1)?,
                            name: r.get(2)?,
                            held_updated: r.get(3)?,
                            held_from_device: r.get(4)?,
                            offered_updated: r.get(5)?,
                            offered_from_device: r.get(6)?,
                            offered_frontmatter: r.get(7)?,
                            offered_body: r.get(8)?,
                            based_on: r.get(9)?,
                            detected_at: r.get(10)?,
                        },
                        r.get(11)?,
                        r.get(12)?,
                    ))
                },
            )
            .optional())?;
        let Some((c, offered_ring, offered_kind)) = c else {
            return Ok(false);
        };
        if take_offered {
            let held: Option<String> = ix(self
                .conn
                .query_row(
                    "SELECT updated FROM synced_notes WHERE bereich = ? AND name = ?",
                    params![c.bereich, c.name],
                    |r| r.get(0),
                )
                .optional())?;
            match held {
                None => {
                    return Err(Error::Config(format!(
                        "{}: the hub no longer holds {} in {}, so there is nothing to replace",
                        c.id, c.name, c.bereich
                    )));
                }
                Some(h) if h != c.held_updated => {
                    // Taking the offered version now would replace a version nobody decided
                    // about. The conflict stays open, to be looked at against what is held.
                    return Err(Error::Config(format!(
                        "{}: {} changed since this conflict was raised (held {} then, {} now); \
                         look at it again before deciding",
                        c.id, c.name, c.held_updated, h
                    )));
                }
                Some(_) => {}
            }
            // A new number, or the devices that already pulled the held version would never
            // be told it was replaced.
            let seq = self.next_sync_seq()?;
            ix(self.conn.execute(
                "UPDATE synced_notes
                 SET updated = ?, frontmatter = ?, body = ?, from_device = ?, received_at = ?,
                     sync_seq = ?, ring = COALESCE(?, ring), kind = COALESCE(?, kind)
                 WHERE bereich = ? AND name = ?",
                params![
                    c.offered_updated,
                    c.offered_frontmatter,
                    c.offered_body,
                    c.offered_from_device,
                    now,
                    seq,
                    offered_ring,
                    offered_kind,
                    c.bereich,
                    c.name
                ],
            ))?;
        }
        ix(self.conn.execute(
            // The texts go with the resolution. The decision (which way, when) is the record;
            // keeping the version that lost would keep a second copy of a department's
            // text for as long as the hub lives, for no purpose anybody could name.
            "UPDATE note_conflicts SET resolved_at = ?, resolution = ?,
                 offered_frontmatter = '', offered_body = '' WHERE id = ?",
            params![now, if take_offered { "offered" } else { "held" }, id],
        ))?;
        Ok(true)
    }

    /// What the hub holds for a bereich, newest first. The program itself reads through
    /// `synced_notes_after`; this is what the tests ask.
    #[cfg(test)]
    pub fn synced_notes(&self, bereich: &str) -> Result<Vec<SyncedNote>> {
        self.synced_notes_after(bereich, None)
    }

    /// What the hub holds for a bereich and took in after `after` on its own count, newest
    /// first. Rows from before the count have none and read as 0.
    fn synced_notes_after(&self, bereich: &str, after: Option<i64>) -> Result<Vec<SyncedNote>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, bereich, name, ring, kind, updated, frontmatter, body, from_device
             FROM synced_notes
             WHERE bereich = ?1 AND (?2 IS NULL OR COALESCE(sync_seq, 0) > ?2)
             ORDER BY updated DESC",
        ))?;
        let rows = ix(stmt.query_map(params![bereich, after], |r| {
            Ok(SyncedNote {
                id: r.get(0)?,
                bereich: r.get(1)?,
                name: r.get(2)?,
                ring: r.get::<_, i64>(3)? as u8,
                kind: r.get(4)?,
                updated: r.get(5)?,
                frontmatter: r.get(6)?,
                body: r.get(7)?,
                from_device: r.get(8)?,
            })
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Append to the hub's own chain. Every call in this file that changes who may see what
    /// goes through here, so "it happened but was not recorded" is not a reachable state.
    pub fn record(
        &self,
        actor: &str,
        action: &str,
        detail: serde_json::Value,
        now: &str,
    ) -> Result<String> {
        // Reading the last hash and appending after it are one step or the chain forks: the
        // CLI and the server are two processes on one file, and the server's mutex is not
        // seen by the CLI. `BEGIN IMMEDIATE` takes SQLite's write lock before the read, which
        // holds across processes. A caller already inside a transaction (a purge, an
        // enrolment) began it with `BEGIN IMMEDIATE` and holds that lock already.
        if !self.conn.is_autocommit() {
            return self.append_hub_event(actor, action, &detail, now);
        }
        ix(self.conn.execute_batch("BEGIN IMMEDIATE"))?;
        match self.append_hub_event(actor, action, &detail, now) {
            Ok(hash) => {
                ix(self.conn.execute_batch("COMMIT"))?;
                Ok(hash)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    fn append_hub_event(
        &self,
        actor: &str,
        action: &str,
        detail: &serde_json::Value,
        now: &str,
    ) -> Result<String> {
        let prev = self.last_hub_hash()?;
        let detail_text = detail.to_string();
        // Same rule as the store's audit chain: prev, timestamp, actor, action, detail,
        // each terminated, so a reader can recompute it without knowing this code.
        let mut h = blake3::Hasher::new();
        for part in [prev.as_str(), now, actor, action] {
            h.update(part.as_bytes());
            h.update(b"\n");
        }
        h.update(detail_text.as_bytes());
        let hash = h.finalize().to_hex().to_string();
        ix(self.conn.execute(
            "INSERT INTO hub_audit (ts, actor, action, detail, prev, hash)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![now, actor, action, detail_text, prev, hash],
        ))?;
        Ok(hash)
    }

    fn last_hub_hash(&self) -> Result<String> {
        ix(self
            .conn
            .query_row(
                "SELECT hash FROM hub_audit ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional())
        .map(|h| h.unwrap_or_else(|| GENESIS.to_string()))
    }

    /// The hub's latest `limit` events, oldest of them first.
    ///
    /// The latest, not the first: this was `ORDER BY seq LIMIT`, so once a hub had more
    /// entries than the limit, the countersigner's page and `hub access-log` showed its first
    /// days forever and nothing that happened since.
    pub fn hub_events(&self, limit: usize) -> Result<Vec<HubEvent>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT seq, ts, actor, action, detail, hash FROM
                 (SELECT * FROM hub_audit ORDER BY seq DESC LIMIT ?)
             ORDER BY seq",
        ))?;
        let rows = ix(stmt.query_map(params![limit as i64], |r| {
            Ok(HubEvent {
                seq: r.get(0)?,
                ts: r.get(1)?,
                actor: r.get(2)?,
                action: r.get(3)?,
                detail: serde_json::from_str(&r.get::<_, String>(4)?)
                    .unwrap_or(serde_json::Value::Null),
                hash: r.get(5)?,
            })
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Recompute the hub's own chain. Same question as `hub verify` asks of device rows.
    pub fn verify_hub_chain(&self) -> Result<usize> {
        let mut stmt = ix(self
            .conn
            .prepare("SELECT ts, actor, action, detail, prev, hash FROM hub_audit ORDER BY seq"))?;
        let rows = ix(stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        }))?;
        let mut prev = GENESIS.to_string();
        let mut n = 0usize;
        // Row number by hash, to tell a fork from a gap.
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for row in rows {
            let (ts, actor, action, detail, stored_prev, stored_hash) = ix(row)?;
            n += 1;
            if stored_prev != prev {
                // A row that continues an earlier row, not the one before it, is what two
                // writers appending at once left behind. It cannot be repaired here (the rows
                // are append-only) and is not a deletion, so it is named for what it is.
                let earlier = if stored_prev == GENESIS {
                    Some(0)
                } else {
                    seen.get(&stored_prev).copied()
                };
                if let Some(m) = earlier {
                    let after = if m == 0 {
                        "the start of the chain".to_string()
                    } else {
                        format!("row {m}")
                    };
                    return Err(Error::Index(format!(
                        "hub audit chain forked at row {n} ({action}): it continues {after}, \
                         which row {} already continued. Two writers appended at once; the \
                         rows are kept as they are",
                        m + 1
                    )));
                }
                return Err(Error::Index(format!(
                    "hub audit chain broken at row {n} ({action}): a row was removed, \
                     reordered or inserted"
                )));
            }
            let mut h = blake3::Hasher::new();
            for part in [prev.as_str(), &ts, &actor, &action] {
                h.update(part.as_bytes());
                h.update(b"\n");
            }
            h.update(detail.as_bytes());
            let want = h.finalize().to_hex().to_string();
            if want != stored_hash {
                return Err(Error::Index(format!(
                    "hub audit chain broken at row {n} ({action}): the row was edited"
                )));
            }
            seen.insert(stored_hash.clone(), n);
            prev = stored_hash;
        }
        Ok(n)
    }

    /// A credential without an end. The program itself always goes through
    /// [`Self::add_principal_until`]; this is what the tests ask.
    #[cfg(test)]
    pub fn add_principal(&self, name: &str, role: Role, now: &str) -> Result<(Principal, String)> {
        self.add_principal_until(name, role, now, None)
    }

    /// [`Self::add_principal`] with a credential that stops working at `expires_at`.
    pub fn add_principal_until(
        &self,
        name: &str,
        role: Role,
        now: &str,
        expires_at: Option<&str>,
    ) -> Result<(Principal, String)> {
        let id = format!("who_{}", cyberbrain_core::NoteId::generate());
        let token = format!("cbp_{}", secret_part());
        ix(self.conn.execute(
            "INSERT INTO principals (id, name, role, token_hash, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![id, name, role.as_str(), token_hash(&token), now, expires_at],
        ))?;
        self.record(
            "hub",
            "role.granted",
            serde_json::json!({
                "principal": id, "name": name, "role": role.as_str(), "expires_at": expires_at,
            }),
            now,
        )?;
        Ok((
            Principal {
                id,
                name: name.to_string(),
                role,
                created_at: now.to_string(),
                revoked_at: None,
                expires_at: expires_at.map(str::to_string),
            },
            token,
        ))
    }

    pub fn principal_by_token(&self, token: &str) -> Result<Option<Principal>> {
        let hash = token_hash(token);
        ix(self
            .conn
            .query_row(
                "SELECT id, name, role, created_at, revoked_at, expires_at FROM principals
                 WHERE token_hash = ?",
                params![hash],
                row_to_principal,
            )
            .optional())
    }

    /// Every principal's id with the name people know them by, withdrawn ones included:
    /// somebody who countersigned last year and has since left still signed it.
    ///
    /// What a signature, a grant or a log row stores is the id, because a name is not
    /// unique and may change. What a person reads has to be the name — "already
    /// countersigned by who_01M2…" answers nothing for the person who wanted to know who.
    pub fn principal_names(&self) -> Result<Names> {
        Ok(Names(
            self.principals()?
                .into_iter()
                .map(|p| (p.id, p.name))
                .collect(),
        ))
    }

    pub fn principals(&self) -> Result<Vec<Principal>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, name, role, created_at, revoked_at, expires_at FROM principals
             ORDER BY created_at, id",
        ))?;
        let rows = ix(stmt.query_map([], row_to_principal))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    pub fn revoke_principal(&self, id: &str, now: &str) -> Result<bool> {
        let n = ix(self.conn.execute(
            "UPDATE principals SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
            params![now, id],
        ))?;
        if n > 0 {
            self.record(
                "hub",
                "role.revoked",
                serde_json::json!({ "principal": id }),
                now,
            )?;
        }
        Ok(n > 0)
    }

    /// Authenticate a person and check their role in one step, so no caller can do the
    /// first and forget the second.
    pub fn principal_for(
        &self,
        token: Option<&str>,
        need: Role,
    ) -> std::result::Result<Principal, Denied> {
        let token = token.ok_or_else(|| {
            Denied::NotAuthorised(
                "no credential; pass --as <token> or set CYBERBRAIN_HUB_PRINCIPAL_TOKEN".into(),
            )
        })?;
        let who = self
            .principal_by_token(token)
            .map_err(|e| Denied::NotAuthorised(format!("cannot check the credential: {e}")))?
            .ok_or_else(|| Denied::NotAuthorised("unknown credential".into()))?;
        if !who.is_active() {
            return Err(Denied::NotAuthorised(format!("{} was revoked", who.name)));
        }
        if let Some(at) = who.expired_at(jiff::Timestamp::now()) {
            // On record, like a refused sign-in: a credential used after its end is somebody
            // who was not renewed, or a copy somebody kept.
            let _ = self.record(
                &who.id,
                "credential.expired",
                serde_json::json!({ "principal": who.id, "expired_at": at }),
                &jiff::Timestamp::now().to_string(),
            );
            return Err(Denied::NotAuthorised(format!(
                "the credential of {} expired at {at}; an administrator issues a new one",
                who.name
            )));
        }
        if who.role != need {
            return Err(Denied::WrongRole {
                need,
                has: who.role,
            });
        }
        Ok(who)
    }

    pub fn create_request(
        &self,
        requester: &Principal,
        device: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        reason: &str,
        now: &str,
    ) -> Result<AccessRequest> {
        // The device is one the hub knows. Its id becomes a file name when the request is
        // disclosed, and an unchecked one (`../x`) would be written outside the directory the
        // auditor chose.
        if let Some(d) = device
            && !self.devices()?.iter().any(|known| known.id == d)
        {
            return Err(Error::Config(format!(
                "there is no device {d:?} on this hub; `cyberbrain hub fleet` lists them"
            )));
        }
        let id = format!("req_{}", cyberbrain_core::NoteId::generate());
        ix(self.conn.execute(
            "INSERT INTO access_requests (id, requester, device, from_ts, to_ts, reason, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![id, requester.id, device, from, to, reason, now],
        ))?;
        self.record(
            &requester.id,
            "access.requested",
            serde_json::json!({
                "request": id, "device": device, "from": from, "to": to, "reason": reason,
            }),
            now,
        )?;
        Ok(AccessRequest {
            id,
            requester: requester.id.clone(),
            requester_name: requester.name.clone(),
            device: device.map(str::to_owned),
            from: from.map(str::to_owned),
            to: to.map(str::to_owned),
            reason: reason.to_string(),
            created_at: now.to_string(),
            approved_by: None,
            approved_by_name: None,
            approved_at: None,
            expires_at: None,
            disclosures: 0,
        })
    }

    pub fn request(&self, id: &str) -> Result<Option<AccessRequest>> {
        ix(self
            .conn
            .query_row(
                "SELECT r.id, r.requester, p.name, r.device, r.from_ts, r.to_ts, r.reason,
                        r.created_at, r.approved_by, q.name, r.approved_at, r.expires_at,
                        r.disclosures
                 FROM access_requests r
                 JOIN principals p ON p.id = r.requester
                 LEFT JOIN principals q ON q.id = r.approved_by
                 WHERE r.id = ?",
                params![id],
                row_to_request,
            )
            .optional())
    }

    pub fn requests(&self) -> Result<Vec<AccessRequest>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT r.id, r.requester, p.name, r.device, r.from_ts, r.to_ts, r.reason,
                    r.created_at, r.approved_by, q.name, r.approved_at, r.expires_at,
                    r.disclosures
             FROM access_requests r
             JOIN principals p ON p.id = r.requester
             LEFT JOIN principals q ON q.id = r.approved_by
             ORDER BY r.created_at DESC",
        ))?;
        let rows = ix(stmt.query_map([], row_to_request))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Countersign. The caller has already checked the role; this enforces the part that is
    /// about identity rather than permission.
    pub fn approve_request(
        &self,
        id: &str,
        by: &Principal,
        expires_at: &str,
        now: &str,
    ) -> std::result::Result<AccessRequest, Denied> {
        let req = self
            .request(id)
            .map_err(|e| Denied::NotAuthorised(e.to_string()))?
            .ok_or_else(|| Denied::NotApproved(id.to_string()))?;
        if req.requester == by.id {
            return Err(Denied::SamePerson);
        }
        self.conn
            .execute(
                "UPDATE access_requests SET approved_by = ?, approved_at = ?, expires_at = ?
                 WHERE id = ? AND approved_at IS NULL",
                params![by.id, now, expires_at, id],
            )
            .map_err(|e| Denied::NotAuthorised(format!("cannot record the approval: {e}")))?;
        let _ = self.record(
            &by.id,
            "access.approved",
            serde_json::json!({ "request": id, "expires_at": expires_at }),
            now,
        );
        self.request(id)
            .map_err(|e| Denied::NotAuthorised(e.to_string()))?
            .ok_or_else(|| Denied::NotApproved(id.to_string()))
    }

    /// Note that rows were handed out under a request.
    pub fn note_disclosure(&self, id: &str, by: &str, rows: usize, now: &str) -> Result<()> {
        // The count and the chain row together or neither: a count that says a disclosure
        // happened with no row saying who made it is the gap this record exists to close.
        ix(self.conn.execute_batch("BEGIN IMMEDIATE"))?;
        let done = (|| -> Result<()> {
            ix(self.conn.execute(
                "UPDATE access_requests SET disclosures = disclosures + 1 WHERE id = ?",
                params![id],
            ))?;
            self.record(
                by,
                "access.disclosed",
                serde_json::json!({ "request": id, "rows": rows }),
                now,
            )?;
            Ok(())
        })();
        match done {
            Ok(()) => ix(self.conn.execute_batch("COMMIT")),
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

/// 0600 where there are modes. Best effort: a file system without them (a mounted share)
/// keeps whatever it has, and the record still opens.
fn owner_only(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [
            path.to_path_buf(),
            path.with_extension("db-wal"),
            path.with_extension("db-shm"),
        ] {
            if p.exists() {
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn row_to_principal(r: &rusqlite::Row<'_>) -> rusqlite::Result<Principal> {
    Ok(Principal {
        id: r.get(0)?,
        name: r.get(1)?,
        // An unknown role is no role. It became Admin here (S20, 2026-11-10): a row written by
        // a newer hub, or edited by hand, handed out every right there is.
        role: {
            let raw = r.get::<_, String>(2)?;
            Role::parse(&raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    format!("{e}; refusing to guess one").into(),
                )
            })?
        },
        created_at: r.get(3)?,
        revoked_at: r.get(4)?,
        expires_at: r.get(5)?,
    })
}

fn row_to_request(r: &rusqlite::Row<'_>) -> rusqlite::Result<AccessRequest> {
    Ok(AccessRequest {
        id: r.get(0)?,
        requester: r.get(1)?,
        requester_name: r.get(2)?,
        device: r.get(3)?,
        from: r.get(4)?,
        to: r.get(5)?,
        reason: r.get(6)?,
        created_at: r.get(7)?,
        approved_by: r.get(8)?,
        approved_by_name: r.get(9)?,
        approved_at: r.get(10)?,
        expires_at: r.get(11)?,
        disclosures: r.get(12)?,
    })
}

// ---------------------------------------------------------------------------------------
// How long activity rows are kept, and removing the ones past that (retention).

/// A purge: every device's rows older than `cutoff` go, once a second person has signed.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Purge {
    pub id: String,
    pub cutoff: String,
    pub retention: String,
    pub reason: String,
    pub proposed_by: String,
    pub created_at: String,
    pub approved_by: Option<String>,
    pub approved_at: Option<String>,
    pub rows_removed: Option<i64>,
}

impl Purge {
    pub fn is_pending(&self) -> bool {
        self.approved_at.is_none()
    }
}

/// What became of a countersignature on a purge.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum PurgeOutcome {
    /// Carried out: how many rows went, in total and per device.
    CarriedOut {
        rows: i64,
        devices: Vec<(String, i64)>,
    },
    Unknown,
    AlreadyDone {
        by: String,
    },
    /// The person who proposed it is the person trying to sign it.
    SamePerson,
}

impl HubStore {
    /// The retention period, as an ISO-8601 duration, if one was set.
    pub fn retention(&self) -> Result<Option<String>> {
        self.setting("retention")
    }

    /// Set how long activity rows are kept. Setting it removes nothing: a purge is a separate,
    /// countersigned step, because a typo in a period must not be able to delete a year.
    pub fn set_retention(&self, period: &str, by: &str, now: &str) -> Result<()> {
        cutoff_for(period, now)?;
        self.set_setting("retention", period)?;
        self.record(
            by,
            "retention.set",
            serde_json::json!({ "retention": period }),
            now,
        )?;
        Ok(())
    }

    /// Per device: how many rows a purge with this cutoff removes, and the seq it stops below.
    ///
    /// A prefix of the chain, never a selection. Everything before the first row that is not
    /// old enough goes, and nothing after it, even a row that looks old: a removed row in the
    /// middle would cut a hole no floor can bridge.
    ///
    /// "Old" is by the hub's clock, `received_at`, not the device's `ts` (S18, 2026-11-20). A
    /// device's clock is the device's: one set years back had what it delivered yesterday
    /// purged at the next signature, one running ahead kept what the agreement says must go.
    /// The period an agreement sets is how long the hub holds a row, and the hub knows when it
    /// took each one in.
    pub fn purge_plan(&self, cutoff: &str) -> Result<Vec<(String, i64, i64)>> {
        let mut out = Vec::new();
        for d in self.devices()? {
            let boundary: i64 = ix(self.conn.query_row(
                "SELECT coalesce(
                     (SELECT min(seq) FROM entries WHERE device = ?1 AND received_at >= ?2),
                     (SELECT coalesce(max(seq), 0) + 1 FROM entries WHERE device = ?1))",
                params![d.id, cutoff],
                |r| r.get(0),
            ))?;
            let n: i64 = ix(self.conn.query_row(
                "SELECT count(*) FROM entries WHERE device = ? AND seq < ?",
                params![d.id, boundary],
                |r| r.get(0),
            ))?;
            out.push((d.id, n, boundary));
        }
        Ok(out)
    }

    /// Write a purge down. Removes nothing; the countersignature does.
    pub fn propose_purge(&self, reason: &str, by: &str, now: &str) -> Result<(Purge, i64)> {
        if reason.trim().is_empty() {
            return Err(Error::Config(
                "a purge needs a reason: the countersigner reads it, and so does an auditor later"
                    .into(),
            ));
        }
        let Some(retention) = self.retention()? else {
            return Err(Error::Config(
                "no retention period is set; run `cyberbrain hub retention set <period>` first"
                    .into(),
            ));
        };
        let cutoff = cutoff_for(&retention, now)?;
        let would = self
            .purge_plan(&cutoff)?
            .iter()
            .map(|(_, n, _)| n)
            .sum::<i64>();
        let p = Purge {
            id: format!("pg_{}", cyberbrain_core::NoteId::generate()),
            cutoff,
            retention,
            reason: reason.to_string(),
            proposed_by: by.to_string(),
            created_at: now.to_string(),
            approved_by: None,
            approved_at: None,
            rows_removed: None,
        };
        ix(self.conn.execute(
            "INSERT INTO purges (id, cutoff, retention, reason, proposed_by, created_at)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![
                p.id,
                p.cutoff,
                p.retention,
                p.reason,
                p.proposed_by,
                p.created_at
            ],
        ))?;
        self.record(
            by,
            "purge.proposed",
            serde_json::json!({
                "id": p.id, "cutoff": p.cutoff, "retention": p.retention,
                "reason": p.reason, "would_remove": would,
            }),
            now,
        )?;
        Ok((p, would))
    }

    /// Every purge, oldest first.
    pub fn purges(&self) -> Result<Vec<Purge>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, cutoff, retention, reason, proposed_by, created_at, approved_by,
                    approved_at, rows_removed
             FROM purges ORDER BY created_at, id",
        ))?;
        let rows = ix(stmt.query_map([], |r| {
            Ok(Purge {
                id: r.get(0)?,
                cutoff: r.get(1)?,
                retention: r.get(2)?,
                reason: r.get(3)?,
                proposed_by: r.get(4)?,
                created_at: r.get(5)?,
                approved_by: r.get(6)?,
                approved_at: r.get(7)?,
                rows_removed: r.get(8)?,
            })
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// The second signature, and the purge itself.
    ///
    /// One transaction around all of it, the record included: rows removed without the entry
    /// that says so, or an entry for rows that are still there, are both states nobody should
    /// be able to find. Each device's chain gets a floor, the hash of its last removed row,
    /// so what remains still verifies (`report::verify` starts there).
    pub fn countersign_purge(
        &self,
        id: &str,
        who: &super::access::Principal,
        now: &str,
    ) -> Result<PurgeOutcome> {
        let Some(p) = self.purges()?.into_iter().find(|p| p.id == id) else {
            return Ok(PurgeOutcome::Unknown);
        };
        if let Some(by) = &p.approved_by {
            return Ok(PurgeOutcome::AlreadyDone {
                by: self.principal_names()?.of(by).to_string(),
            });
        }
        if p.proposed_by == who.id {
            return Ok(PurgeOutcome::SamePerson);
        }
        ix(self.conn.execute_batch("BEGIN IMMEDIATE"))?;
        let carried = (|| -> Result<PurgeOutcome> {
            let mut devices = Vec::new();
            let mut total = 0i64;
            for (device, n, boundary) in self.purge_plan(&p.cutoff)? {
                if n == 0 {
                    continue;
                }
                let (floor_seq, floor_hash): (i64, String) = ix(self.conn.query_row(
                    "SELECT seq, hash FROM entries WHERE device = ? AND seq < ?
                     ORDER BY seq DESC LIMIT 1",
                    params![device, boundary],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                ))?;
                ix(self.conn.execute(
                    "INSERT INTO purge_window (device, below_seq) VALUES (?, ?)",
                    params![device, boundary],
                ))?;
                let removed = ix(self.conn.execute(
                    "DELETE FROM entries WHERE device = ? AND seq < ?",
                    params![device, boundary],
                ))? as i64;
                ix(self
                    .conn
                    .execute("DELETE FROM purge_window WHERE device = ?", params![device]))?;
                ix(self.conn.execute(
                    "UPDATE devices SET floor_hash = ?, floor_seq = ? WHERE id = ?",
                    params![floor_hash, floor_seq, device],
                ))?;
                total += removed;
                devices.push((device, removed));
            }
            ix(self.conn.execute(
                "UPDATE purges SET approved_by = ?, approved_at = ?, rows_removed = ? WHERE id = ?",
                params![who.id, now, total, id],
            ))?;
            self.record(
                &who.id,
                "purge.carried_out",
                serde_json::json!({
                    "id": id, "cutoff": p.cutoff, "retention": p.retention,
                    "proposed_by": p.proposed_by, "by": who.name, "rows": total,
                    "devices": devices.iter()
                        .map(|(d, n)| serde_json::json!({ "device": d, "rows": n }))
                        .collect::<Vec<_>>(),
                }),
                now,
            )?;
            Ok(PurgeOutcome::CarriedOut {
                rows: total,
                devices,
            })
        })();
        match carried {
            Ok(outcome) => {
                ix(self.conn.execute_batch("COMMIT"))?;
                Ok(outcome)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }
}

/// `now` minus a retention period, in whole seconds so it compares the way the stored
/// timestamps do. Only calendar periods of more than nothing: `PT12H` is a valid duration and
/// no retention period, and `P0D` would purge everything the moment it is signed.
pub fn cutoff_for(period: &str, now: &str) -> Result<String> {
    let bad = |why: String| Error::Config(format!("retention `{period}`: {why}"));
    cyberbrain_core::frontmatter::validate_retention(period).map_err(|w| bad(w.to_string()))?;
    if period.contains('T') {
        return Err(bad(
            "give it in days, weeks, months or years; hours are not a retention period".into(),
        ));
    }
    let span: jiff::Span = period.parse().map_err(|e| bad(format!("{e}")))?;
    if span.is_zero() {
        return Err(bad(
            "a retention period of nothing would purge everything".into()
        ));
    }
    let now: jiff::Timestamp = now
        .parse()
        .map_err(|e| Error::Config(format!("timestamp `{now}`: {e}")))?;
    let then = now
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .checked_sub(span)
        .map_err(|e| bad(format!("{e}")))?
        .timestamp();
    jiff::Timestamp::from_second(then.as_second())
        .map(|t| t.to_string())
        .map_err(|e| bad(format!("{e}")))
}

// ---------------------------------------------------------------------------------------
// Fleet invitations: one code that enrols many projects, until it runs out or expires.

/// A fleet invitation's code as the hub keeps it: a hash, a limit and an end.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EnrolmentCode {
    pub id: String,
    pub label: String,
    pub max_uses: i64,
    pub uses: i64,
    pub expires_at: String,
    pub created_by: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// Why a machine was not enrolled.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "refused", content = "detail", rename_all = "kebab-case")]
pub enum EnrolRefusal {
    /// No such code, or one that was withdrawn. One answer for both, so a guessed code
    /// learns nothing from the reply.
    UnknownCode,
    Expired(String),
    UsedUp(i64),
    NotLicensed(String),
    NoSeat(usize),
    BadRequest(String),
}

impl std::fmt::Display for EnrolRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EnrolRefusal::UnknownCode => write!(
                f,
                "the hub does not know this invitation's code, or it was withdrawn; ask for a new invitation"
            ),
            EnrolRefusal::Expired(at) => {
                write!(f, "this invitation expired at {at}; ask for a new one")
            }
            EnrolRefusal::UsedUp(n) => write!(
                f,
                "this invitation has enrolled {n} project(s), which is all it allows; ask for a new one"
            ),
            EnrolRefusal::NotLicensed(line) => write!(f, "{line}"),
            EnrolRefusal::NoSeat(seats) => write!(
                f,
                "the licence covers {seats} machine(s) and all of them are in use; revoke a machine \
                 that is gone, or extend the licence"
            ),
            EnrolRefusal::BadRequest(m) => write!(f, "{m}"),
        }
    }
}

/// The part of a device's name that says which project it is: the folder's name, as one word.
pub fn project_label(raw: &str) -> Option<String> {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join("-");
    let label: String = joined
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\')
        .take(64)
        .collect();
    (!label.is_empty()).then_some(label)
}

/// When an invitation stops working: `now` plus a period in days or weeks, at most ninety
/// days. A code is a credential for many machines, and one that outlives its rollout is one
/// that somebody finds in a mailbox next year.
pub fn invitation_expiry(period: &str, now: &str) -> Result<String> {
    let bad = |why: String| Error::Config(format!("--expires `{period}`: {why}"));
    cyberbrain_core::frontmatter::validate_retention(period).map_err(|w| bad(w.to_string()))?;
    if !period
        .chars()
        .skip(1)
        .all(|c| c.is_ascii_digit() || c == 'D' || c == 'W')
    {
        return Err(bad("give it in days or weeks, e.g. P14D".into()));
    }
    let span: jiff::Span = period.parse().map_err(|e| bad(format!("{e}")))?;
    let start: jiff::Timestamp = now
        .parse()
        .map_err(|e| Error::Config(format!("timestamp `{now}`: {e}")))?;
    let zoned = start.to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let end = zoned
        .checked_add(span)
        .map_err(|e| bad(format!("{e}")))?
        .timestamp();
    let limit = zoned
        .checked_add(jiff::Span::new().days(90))
        .map_err(|e| bad(format!("{e}")))?
        .timestamp();
    if end <= start {
        return Err(bad(
            "an invitation that expires at once enrols nobody".into()
        ));
    }
    if end > limit {
        return Err(bad(
            "at most 90 days: a code for many machines should not outlive its rollout".into(),
        ));
    }
    jiff::Timestamp::from_second(end.as_second())
        .map(|t| t.to_string())
        .map_err(|e| bad(format!("{e}")))
}

impl HubStore {
    /// Issue a fleet invitation's code. Returns the code once; the record keeps its hash.
    pub fn create_enrolment_code(
        &self,
        label: &str,
        max_uses: i64,
        expires: &str,
        by: &str,
        now: &str,
    ) -> Result<(EnrolmentCode, String)> {
        if label.trim().is_empty() {
            return Err(Error::Config(
                "an invitation needs a label: it is how the log says which rollout a device came from"
                    .into(),
            ));
        }
        if !(1..=1000).contains(&max_uses) {
            return Err(Error::Config("--uses has to be between 1 and 1000".into()));
        }
        let expires_at = invitation_expiry(expires, now)?;
        let code = format!("cbe_{}", secret_part());
        let c = EnrolmentCode {
            id: format!("ec_{}", cyberbrain_core::NoteId::generate()),
            label: label.trim().to_string(),
            max_uses,
            uses: 0,
            expires_at,
            created_by: by.to_string(),
            created_at: now.to_string(),
            revoked_at: None,
        };
        ix(self.conn.execute(
            "INSERT INTO enrolment_codes
                 (id, code_hash, label, max_uses, expires_at, created_by, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                c.id,
                token_hash(&code),
                c.label,
                c.max_uses,
                c.expires_at,
                c.created_by,
                c.created_at
            ],
        ))?;
        self.record(
            by,
            "invitation.created",
            serde_json::json!({
                "id": c.id, "label": c.label, "max_uses": c.max_uses, "expires_at": c.expires_at,
            }),
            now,
        )?;
        Ok((c, code))
    }

    /// Every fleet invitation ever issued, oldest first.
    pub fn enrolment_codes(&self) -> Result<Vec<EnrolmentCode>> {
        let mut stmt = ix(self.conn.prepare(
            "SELECT id, label, max_uses, uses, expires_at, created_by, created_at, revoked_at
             FROM enrolment_codes ORDER BY created_at, id",
        ))?;
        let rows = ix(stmt.query_map([], |r| {
            Ok(EnrolmentCode {
                id: r.get(0)?,
                label: r.get(1)?,
                max_uses: r.get(2)?,
                uses: r.get(3)?,
                expires_at: r.get(4)?,
                created_by: r.get(5)?,
                created_at: r.get(6)?,
                revoked_at: r.get(7)?,
            })
        }))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(ix(r)?);
        }
        Ok(out)
    }

    /// Withdraw an invitation. Devices it already enrolled stay; nobody further gets in.
    pub fn revoke_enrolment_code(&self, id: &str, by: &str, now: &str) -> Result<bool> {
        let n = ix(self.conn.execute(
            "UPDATE enrolment_codes SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
            params![now, id],
        ))?;
        if n > 0 {
            self.record(
                by,
                "invitation.revoked",
                serde_json::json!({ "id": id }),
                now,
            )?;
        }
        Ok(n > 0)
    }

    /// A machine asking for a device of its own with a fleet invitation's code.
    ///
    /// One transaction around the checks and the registration, so two machines using the last
    /// use of a code at the same moment cannot both get in. The order is the order of the
    /// questions: is this a code at all, is it still good, is there a licence, is there a seat
    /// for this machine. A second project on a machine that already has a seat takes none.
    pub fn enrol_with_code(
        &self,
        code: &str,
        machine: &str,
        project: &str,
        licence: &super::LicenceState,
        now: &str,
    ) -> Result<std::result::Result<(Device, String), EnrolRefusal>> {
        let Some(machine) = super::normalise_machine(machine) else {
            return Ok(Err(EnrolRefusal::BadRequest(
                "the machine name is empty or not one word".into(),
            )));
        };
        let Some(project) = project_label(project) else {
            return Ok(Err(EnrolRefusal::BadRequest(
                "the project name is empty".into(),
            )));
        };
        ix(self.conn.execute_batch("BEGIN IMMEDIATE"))?;
        let outcome = (|| -> Result<std::result::Result<(Device, String), EnrolRefusal>> {
            let row: Option<(String, String, i64, i64, String, Option<String>)> = ix(self
                .conn
                .query_row(
                    "SELECT id, label, max_uses, uses, expires_at, revoked_at
                     FROM enrolment_codes WHERE code_hash = ?",
                    params![token_hash(code)],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )
                .optional())?;
            let Some((id, label, max_uses, uses, expires_at, revoked_at)) = row else {
                return Ok(Err(EnrolRefusal::UnknownCode));
            };
            if revoked_at.is_some() {
                return Ok(Err(EnrolRefusal::UnknownCode));
            }
            if now >= expires_at.as_str() {
                return Ok(Err(EnrolRefusal::Expired(expires_at)));
            }
            if uses >= max_uses {
                return Ok(Err(EnrolRefusal::UsedUp(uses)));
            }
            let Some(seats) = licence.seats() else {
                return Ok(Err(EnrolRefusal::NotLicensed(licence.line())));
            };
            if self.needs_seat(Some(&machine))? && self.seats_in_use()? >= seats {
                return Ok(Err(EnrolRefusal::NoSeat(seats)));
            }
            let (mut device, token) = self.add_device(&format!("{machine}/{project}"), now)?;
            self.set_machine(&device.id, &machine)?;
            device.machine = Some(machine.clone());
            ix(self.conn.execute(
                "UPDATE enrolment_codes SET uses = uses + 1 WHERE id = ?",
                params![id],
            ))?;
            self.record(
                "enrolment",
                "device.enrolled",
                serde_json::json!({
                    "device": device.id, "machine": machine, "project": project,
                    "invitation": id, "label": label,
                }),
                now,
            )?;
            Ok(Ok((device, token)))
        })();
        match outcome {
            Ok(o) => {
                ix(self.conn.execute_batch("COMMIT"))?;
                Ok(o)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Put a refused enrolment in the hub's own log: why, from where, and what the machine
    /// said it was called. The names are the caller's and unverified, so they are cut down to
    /// what a device name may hold and never trusted as more than a claim.
    pub fn record_enrol_refusal(
        &self,
        refusal: &EnrolRefusal,
        machine: &str,
        project: &str,
        from: &str,
        now: &str,
    ) -> Result<String> {
        self.record(
            "enrolment",
            "enrolment.refused",
            serde_json::json!({
                "from": from,
                "machine": super::normalise_machine(machine)
                    .map(|m| m.chars().take(64).collect::<String>()),
                "project": project_label(project),
                "refusal": refusal,
            }),
            now,
        )
    }

    /// Put a refused sign-in in the hub's own log. `what` says which form and, for a
    /// credential that was withdrawn, whose it was; never what was typed.
    pub fn record_sign_in_refusal(
        &self,
        from: &str,
        mut what: serde_json::Value,
        now: &str,
    ) -> Result<String> {
        what["from"] = serde_json::json!(from);
        self.record("sign-in", "login.refused", what, now)
    }

    /// Say that more refused sign-ins came from an address than are written down, once per
    /// window, so a quiet log after a burst is not read as the burst having stopped.
    pub fn record_sign_ins_unrecorded(
        &self,
        from: &str,
        seconds: u64,
        now: &str,
    ) -> Result<String> {
        self.record(
            "sign-in",
            "login.unrecorded",
            serde_json::json!({
                "from": from,
                "recorded": super::attempts::MAX_RECORDED,
                "for_seconds": seconds,
            }),
            now,
        )
    }

    /// Say that an address was turned away for guessing, once per lock, with how long.
    pub fn record_enrol_lock(&self, from: &str, seconds: u64, now: &str) -> Result<String> {
        self.record(
            "enrolment",
            "enrolment.locked",
            serde_json::json!({
                "from": from,
                "unknown_codes": super::attempts::MAX_GUESSES,
                "for_seconds": seconds,
            }),
            now,
        )
    }
}
