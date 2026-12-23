//! `cyberbrain backup` and `cyberbrain restore`: one store on one machine, as one file.
//!
//! The file is an SQLite database with the store's files in it, each with its SHA-256. What
//! goes in is a list, not "everything but": a store's directory also collects things that
//! belong to other programs, and a copy that carries something nobody expected in it is
//! worse than one that says what it left out.
//!
//! In: the notes, the proposals, the configuration, the audit log. The index is rebuilt by
//! `restore`. The signing key only when asked for, because whoever holds the log and the key
//! together can rewrite the one and sign it with the other.
//!
//! As with `hub backup`, what is checked is the copy: the file is opened again after writing,
//! every hash is taken from what is in it, and the audit chain is walked in it.

use crate::app::{App, ScanOptions};
use crate::audit_bridge::{AUDIT_DB_FILE, AUDIT_KEY_FILE, StoreAuditSink};
use cyberbrain_core::config::CONFIG_FILE;
use cyberbrain_core::{Error, Result};
use cyberbrain_index::AuditStore;
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// What the file calls itself, and the version of its layout.
const KIND: &str = "cyberbrain.store.backup";
const VERSION: &str = "1";

/// The directories that are copied whole.
const TREES: [&str; 2] = ["notes", "proposals"];
/// How much of a file goes into one row. SQLite takes no value over a billion bytes, and the
/// audit log of a store in daily use grows by hundreds of megabytes a year.
const PART: usize = 1 << 20;
/// Copied only with `--with-key`.
const KEYS: &str = "keys";

#[derive(Debug, Clone, Serialize)]
pub struct BackupReport {
    pub path: String,
    pub bytes: u64,
    pub notes: usize,
    pub files: usize,
    pub audit_rows: usize,
    /// Whether the audit log in the copy is signed.
    pub signed: bool,
    pub with_key: bool,
    /// What the store's directory holds and the copy does not, by name.
    pub left_out: Vec<String>,
    /// What the check of the copy found. Empty when it holds.
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub store: String,
    pub taken: String,
    pub notes: usize,
    pub audit_rows: usize,
    /// The log of the backup, set aside, when it is signed and its key was not in the file.
    pub old_log: Option<String>,
    pub index_blocks: usize,
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// A directory for the unfinished, this account's alone, gone when it is dropped. The log
/// passes through it in the clear.
struct Scratch(PathBuf);

impl Scratch {
    fn beside(dir: &Path) -> Result<Self> {
        let path = dir.join(format!(
            ".cyberbrain-{}.tmp",
            cyberbrain_core::NoteId::generate()
        ));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&path).map_err(io(&path))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sql(e: rusqlite::Error) -> Error {
    Error::Index(format!("backup: {e}"))
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every regular file under `dir`, as paths from `root` with forward slashes. Links are not
/// followed: they are named in `left_out`, since what they point at is not in the store.
fn walk(root: &Path, dir: &Path, into: &mut Vec<String>, left_out: &mut Vec<String>) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io(dir)(e)),
    };
    for entry in entries {
        let entry = entry.map_err(io(dir))?;
        let path = entry.path();
        let name = path
            .strip_prefix(root)
            .expect("under the store")
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let kind = entry.file_type().map_err(io(&path))?;
        // A name that is not UTF-8 cannot be written down and found again, so it is said.
        if entry.file_name().to_str().is_none() {
            left_out.push(name);
        } else if kind.is_dir() {
            walk(root, &path, into, left_out)?;
        } else if kind.is_file() {
            into.push(name);
        } else {
            left_out.push(name);
        }
    }
    Ok(())
}

/// A copy of the audit log that is one state of it, taken while others may be writing.
fn log_copy(db: &Path, scratch: &Path) -> Result<Vec<u8>> {
    let to = scratch.join("log.db");
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
    let target = to
        .to_str()
        .ok_or_else(|| Error::Index(format!("{} is not valid UTF-8", to.display())))?;
    conn.execute("VACUUM INTO ?1", params![target])
        .map_err(sql)?;
    std::fs::read(&to).map_err(io(&to))
}

/// The chain of an audit log held in memory: rows, and whether they are signed.
fn walk_chain(log: &[u8], scratch: &Path) -> Result<(usize, bool)> {
    let at = scratch.join("check.db");
    std::fs::write(&at, log).map_err(io(&at))?;
    let sink = std::sync::Arc::new(StoreAuditSink::new(AuditStore::open(&at)?));
    let report = cyberbrain_policy::AuditLog::new(sink).verify_report()?;
    Ok((report.rows, report.signed > 0))
}

pub fn backup(app: &App, to: &Path, with_key: bool) -> Result<BackupReport> {
    let root = app.root();
    if to.exists() {
        return Err(Error::Config(format!(
            "{}: a backup is never written over an existing file; pick a new name",
            to.display()
        )));
    }
    let parent = to
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(io(parent))?;
    let inside = parent.canonicalize().map_err(io(parent))?;
    if inside.starts_with(root.canonicalize().map_err(io(root))?) {
        return Err(Error::Config(format!(
            "{} is inside the store; whatever loses the store loses the backup with it",
            to.display()
        )));
    }

    let mut left_out = Vec::new();
    let mut names = vec![CONFIG_FILE.to_string()];
    for tree in TREES {
        walk(root, &root.join(tree), &mut names, &mut left_out)?;
    }
    if with_key {
        walk(root, &root.join(KEYS), &mut names, &mut left_out)?;
    }
    for entry in std::fs::read_dir(root).map_err(io(root))? {
        let name = entry
            .map_err(io(root))?
            .file_name()
            .to_string_lossy()
            .into_owned();
        let taken = name == CONFIG_FILE
            || name == ".gitignore"
            || name.starts_with(AUDIT_DB_FILE)
            || TREES.contains(&name.as_str())
            || (with_key && name == KEYS);
        if !taken {
            left_out.push(name);
        }
    }
    left_out.sort();

    // Beside the target, so the finished file only has to be renamed: what carries the name
    // the operator gave is whole and checked.
    let scratch = Scratch::beside(parent)?;
    let part = scratch.path().join("backup.part");
    {
        let conn = Connection::open(&part).map_err(sql)?;
        conn.execute_batch(
            "PRAGMA journal_mode = OFF;
             CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE files (path TEXT PRIMARY KEY, sha256 TEXT NOT NULL);
             CREATE TABLE parts (path TEXT NOT NULL, n INTEGER NOT NULL, bytes BLOB NOT NULL,
                                 PRIMARY KEY (path, n));
             BEGIN;",
        )
        .map_err(sql)?;
        let put = |name: &str, bytes: &[u8]| -> Result<()> {
            conn.execute(
                "INSERT INTO files (path, sha256) VALUES (?1, ?2)",
                params![name, hash(bytes)],
            )
            .map_err(sql)?;
            for (n, part) in bytes.chunks(PART).enumerate() {
                conn.execute(
                    "INSERT INTO parts (path, n, bytes) VALUES (?1, ?2, ?3)",
                    params![name, n as i64, part],
                )
                .map_err(sql)?;
            }
            Ok(())
        };
        for name in &names {
            let path = root.join(name);
            match std::fs::read(&path) {
                Ok(bytes) => {
                    put(name, &bytes)?;
                }
                // A note erased between the listing and here. It is gone, and that is right.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(&path)(e)),
            }
        }
        // Last, so every note in the copy has its row in the log that is in the copy.
        put(
            AUDIT_DB_FILE,
            &log_copy(&root.join(AUDIT_DB_FILE), scratch.path())?,
        )?;
        for (k, v) in [
            ("kind", KIND.to_string()),
            ("version", VERSION.to_string()),
            ("taken", jiff::Timestamp::now().to_string()),
            ("program", env!("CARGO_PKG_VERSION").to_string()),
            ("with_key", with_key.to_string()),
        ] {
            conn.execute("INSERT INTO meta VALUES (?1, ?2)", params![k, v])
                .map_err(sql)?;
        }
        conn.execute_batch("COMMIT;").map_err(sql)?;
    }
    // Opened for writing: Windows refuses to flush a handle that can only read.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&part)
        .and_then(|f| f.sync_all())
        .map_err(io(&part))?;

    let held = Held::open(&part)?;
    let problems = held.problems.clone();
    let mut report = BackupReport {
        path: to.display().to_string(),
        bytes: std::fs::metadata(&part).map_err(io(&part))?.len(),
        notes: held.notes(),
        files: held.files.len(),
        audit_rows: held.audit_rows,
        signed: held.signed,
        with_key,
        left_out,
        problems,
    };
    if report.problems.is_empty() {
        owner_only(&part)?;
        // `hard_link`, not `rename`: it fails when the name was taken in the meantime.
        if std::fs::hard_link(&part, to).is_err() {
            if to.exists() {
                return Err(Error::Config(format!(
                    "{} appeared while the backup was being written; nothing was replaced",
                    to.display()
                )));
            }
            std::fs::rename(&part, to).map_err(io(to))?;
        }
    } else {
        report.path = String::new();
    }
    app.policy().audit().record_raw(
        &cyberbrain_policy::Actor::Operator.to_string(),
        "store.backup",
        "store",
        json!({
            "file": to.display().to_string(),
            "notes": report.notes,
            "with_key": with_key,
            "ok": report.problems.is_empty(),
        }),
    )?;
    Ok(report)
}

fn owner_only(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(io(path))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// A backup file, read and checked.
struct Held {
    files: BTreeMap<String, Vec<u8>>,
    taken: String,
    audit_rows: usize,
    signed: bool,
    problems: Vec<String>,
}

impl Held {
    fn open(path: &Path) -> Result<Self> {
        let not_one = |why: &str| {
            Error::Config(format!(
                "{} is not a backup of a store: {why}",
                path.display()
            ))
        };
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| not_one(&e.to_string()))?;
        let meta = |key: &str| {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| {
                r.get::<_, String>(0)
            })
        };
        let kind = meta("kind").map_err(|e| not_one(&e.to_string()))?;
        if kind != KIND {
            return Err(not_one(&format!("it calls itself {kind:?}")));
        }
        let version = meta("version").map_err(sql)?;
        if version != VERSION {
            return Err(Error::Config(format!(
                "{} has layout {version}, which this program does not read; use a newer one",
                path.display()
            )));
        }
        let mut problems = Vec::new();
        let sound: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(sql)?;
        if sound != "ok" {
            problems.push(format!("the file is damaged: {sound}"));
        }
        let mut files = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare("SELECT path, sha256 FROM files")
                .map_err(sql)?;
            let mut parts = conn
                .prepare("SELECT bytes FROM parts WHERE path = ?1 ORDER BY n")
                .map_err(sql)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(sql)?;
            for row in rows {
                let (name, sha) = row.map_err(sql)?;
                let mut bytes = Vec::new();
                for part in parts
                    .query_map([&name], |r| r.get::<_, Vec<u8>>(0))
                    .map_err(sql)?
                {
                    bytes.extend(part.map_err(sql)?);
                }
                if !allowed(&name) {
                    problems.push(format!("{name:?} does not belong in a store"));
                } else if hash(&bytes) != sha {
                    problems.push(format!("{name} does not match its hash"));
                }
                files.insert(name, bytes);
            }
        }
        for name in [CONFIG_FILE, AUDIT_DB_FILE] {
            if !files.contains_key(name) {
                problems.push(format!("{name} is missing"));
            }
        }
        let scratch = Scratch::beside(&std::env::temp_dir())?;
        let (audit_rows, signed) = match files.get(AUDIT_DB_FILE) {
            None => (0, false),
            Some(log) => walk_chain(log, scratch.path()).unwrap_or_else(|e| {
                problems.push(format!("the audit log does not hold: {e}"));
                (0, false)
            }),
        };
        Ok(Self {
            taken: meta("taken").unwrap_or_default(),
            files,
            audit_rows,
            signed,
            problems,
        })
    }

    fn notes(&self) -> usize {
        self.files
            .keys()
            .filter(|n| n.starts_with("notes/") && n.ends_with(".md"))
            .count()
    }
}

/// Whether a name from a backup may be written into a store. The file may come from
/// anywhere, so this is what keeps `../` and an absolute path out.
fn allowed(name: &str) -> bool {
    if name == CONFIG_FILE || name == AUDIT_DB_FILE {
        return true;
    }
    let mut parts = Path::new(name).components();
    !name.contains('\\')
        && !name.contains(':')
        && matches!(parts.next(), Some(Component::Normal(first))
            if TREES.iter().any(|t| first == *t) || first == KEYS)
        && parts.clone().next().is_some()
        && parts.all(|c| matches!(c, Component::Normal(_)))
}

pub fn restore(from: &Path, to: &Path) -> Result<RestoreReport> {
    if !from.is_file() {
        return Err(Error::Config(format!("{} is not a file", from.display())));
    }
    if to.exists() && std::fs::read_dir(to).map_err(io(to))?.next().is_some() {
        return Err(Error::Config(format!(
            "{} is there and not empty; a restore never writes into an existing store. Move it \
             away first, or name another place with --to",
            to.display()
        )));
    }
    let held = Held::open(from)?;
    if !held.problems.is_empty() {
        return Err(Error::Index(format!(
            "the backup does not hold, so nothing was restored: {}",
            held.problems.join("; ")
        )));
    }
    let parent = to
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(io(parent))?;
    let part = Scratch::beside(parent)?;
    let has_key = held.files.contains_key(AUDIT_KEY_FILE);
    // A signed log goes on only with the key that signed it. Without it every further row
    // would read as a stripped signature, so the old log is set aside whole, as evidence,
    // and a new one with a key of its own starts and says where the old one ended.
    let aside = (held.signed && !has_key)
        .then(|| format!("{AUDIT_DB_FILE}.until-{}", held.taken.replace(':', "")));
    for (name, bytes) in &held.files {
        let name = match &aside {
            Some(a) if name == AUDIT_DB_FILE => a,
            _ => name,
        };
        let path = part.path().join(name);
        let dir = path.parent().expect("inside the store");
        std::fs::create_dir_all(dir).map_err(io(dir))?;
        std::fs::write(&path, bytes).map_err(io(&path))?;
        if name.starts_with(AUDIT_DB_FILE) || name.starts_with(KEYS) || name == CONFIG_FILE {
            owner_only(&path)?;
        }
    }
    let ignore = part.path().join(".gitignore");
    std::fs::write(&ignore, crate::app::STORE_GITIGNORE).map_err(io(&ignore))?;
    if aside.is_some() {
        crate::audit_bridge::create_audit_key(part.path())?;
    }
    if to.exists() {
        std::fs::remove_dir(to).map_err(io(to))?;
    }
    std::fs::rename(part.path(), to).map_err(io(to))?;

    // An anchor left here by a store that stood in this place names a row this log may not
    // have. It goes, as with `init`, and the first row says what it named.
    let anchor = crate::audit_anchor::load(to).ok().flatten();
    if let Some(old) = crate::audit_anchor::path_for(to) {
        let _ = std::fs::remove_file(old);
    }
    let app = App::open(Some(to), cyberbrain_policy::Actor::Operator)?;
    app.policy().audit().record_raw(
        &cyberbrain_policy::Actor::Operator.to_string(),
        "store.restored",
        "store",
        json!({
            "taken": held.taken,
            "rows_in_backup": held.audit_rows,
            "log_in_backup_sha256": hash(&held.files[AUDIT_DB_FILE]),
            "log_set_aside": aside,
            "replaced_anchor": anchor.map(|a| json!({ "row": a.row, "hash": a.hash, "at": a.at })),
        }),
    )?;
    let scan = app.scan(ScanOptions::default())?;
    Ok(RestoreReport {
        store: to.display().to_string(),
        taken: held.taken.clone(),
        notes: held.notes(),
        audit_rows: held.audit_rows,
        old_log: aside.map(|a| PathBuf::from(to).join(a).display().to_string()),
        index_blocks: scan.index.blocks,
    })
}

pub fn render_backup(r: &BackupReport) -> String {
    if !r.problems.is_empty() {
        return format!(
            "The copy does not hold and was thrown away:\n  {}\n",
            r.problems.join("\n  ")
        );
    }
    let mut s = format!(
        "Backed up to {}\n  {} note(s), {} file(s), {} audit row(s), {} bytes\n  read back and \
         checked: every file matches its hash, the audit chain holds\n",
        r.path, r.notes, r.files, r.audit_rows, r.bytes
    );
    s.push_str(if r.with_key {
        "  the signing key is in this file: whoever has it can rewrite the audit log and sign \
         it again\n"
    } else if r.signed {
        "  the signing key is not in it. A restore sets this log aside and starts a new one; \
         --with-key takes the key along\n"
    } else {
        ""
    });
    if !r.left_out.is_empty() {
        s.push_str(&format!("  left out: {}\n", r.left_out.join(", ")));
    }
    s.push_str("A note you `forget` later is still in this file; delete old backups with it.\n");
    s
}

pub fn render_restore(r: &RestoreReport) -> String {
    let mut s = format!(
        "Restored to {}\n  {} note(s) as of {}, {} block(s) indexed\n",
        r.store, r.notes, r.taken, r.index_blocks
    );
    match &r.old_log {
        Some(p) => s.push_str(&format!(
            "  the audit log of {} row(s) is kept at {p}; a new one has started with a new key.\n  \
             Rings 0 and 1 have to be declared yours again: cyberbrain policy attest\n",
            r.audit_rows
        )),
        None => s.push_str(&format!(
            "  the audit log goes on after its {} row(s)\n",
            r.audit_rows
        )),
    }
    s.push_str(
        "Notes erased after the backup was taken are back: `forget` them again.\nThe embedding \
         model is not in a backup. Without it the search is by words only.\n",
    );
    s
}
