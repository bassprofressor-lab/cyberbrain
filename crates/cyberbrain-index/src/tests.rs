//! Tests for the index. Every regression test here was first run against the broken
//! state it covers (SPEC §14.2); `erasure_assertions_have_teeth` keeps that demonstration
//! in-tree for the one failure the design is most prone to.

use crate::{AuditFilter, AuditStore, NewAuditEntry};
use crate::{EmbeddingProfile, Index, RecallOptions, content_hash, vectors};
use cyberbrain_core::{
    Block, Citation, Embedder, Error, Frontmatter, Note, NoteId, NoteKind, PiiState, Result, Ring,
};
use rusqlite::TransactionBehavior;
use std::path::PathBuf;

// ----- fixtures ---------------------------------------------------------------------------

/// Deterministic bag-of-words embedder: every word hashes to one dimension with a sign.
/// Good enough for "the block that shares words with the query scores highest".
struct HashEmbedder {
    id: String,
    dim: usize,
}

impl HashEmbedder {
    fn new(id: &str, dim: usize) -> Self {
        Self { id: id.into(), dim }
    }
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl Embedder for HashEmbedder {
    fn dim(&self) -> usize {
        self.dim
    }
    fn profile_id(&self) -> &str {
        &self.id
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0f32; self.dim];
                for w in t
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                {
                    let h = fnv(&w.to_lowercase());
                    let sign = if (h >> 32) & 1 == 0 { 1.0 } else { -1.0 };
                    v[(h % self.dim as u64) as usize] += sign;
                }
                vectors::normalize(&mut v);
                v
            })
            .collect())
    }
}

fn profile_of(e: &HashEmbedder) -> EmbeddingProfile {
    EmbeddingProfile {
        id: e.id.clone(),
        dim: e.dim,
        model_hash: format!("hash-of-{}", e.id),
    }
}

/// Deterministic ids so two builds of the same fixture agree.
fn id_for(name: &str) -> NoteId {
    let h = fnv(name);
    NoteId::from_parts(1_700_000_000_000 + (h % 1_000_000), h as u128)
}

fn note(name: &str, ring: Ring, body: &str, links: &[&str]) -> Note {
    let ts: jiff::Timestamp = "2026-09-05T09:12:03Z".parse().unwrap();
    Note {
        front: Frontmatter {
            id: id_for(name),
            name: name.into(),
            ring,
            kind: NoteKind::Knowledge,
            created: ts,
            updated: ts,
            tags: vec!["t".into()],
            links: links.iter().map(|s| s.to_string()).collect(),
            bereich: None,
            retention: None,
            supersedes: Vec::new(),
            superseded_by: None,
            valid_from: None,
            invalid_at: None,
            pii: PiiState::None,
            anchors: Vec::new(),
            evidence: Vec::new(),
            evidence_checked: None,
        },
        body: body.into(),
        path: PathBuf::from(format!("/nonexistent/{}/{name}.md", ring.dir())),
    }
}

/// Split at blank lines, the way the real splitter would at paragraph boundaries.
fn blocks_of(n: &Note) -> Vec<Block> {
    n.body
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .enumerate()
        .map(|(i, p)| Block {
            citation: Citation::new(n.front.ring, n.front.id, i as u32, p),
            note_id: n.front.id,
            idx: i as u32,
            text: p.to_string(),
            token_count: p.split_whitespace().count() as u32,
            locator: None,
        })
        .collect()
}

fn embed_blocks(e: &dyn Embedder, blocks: &[Block]) -> Vec<Vec<f32>> {
    let texts: Vec<&str> = blocks.iter().map(|b| b.text.as_str()).collect();
    e.embed(&texts).unwrap()
}

fn put(ix: &mut Index, e: &dyn Embedder, n: &Note) -> Vec<Block> {
    let blocks = blocks_of(n);
    let vecs = embed_blocks(e, &blocks);
    ix.upsert_note(n, &blocks, Some(&vecs)).unwrap();
    blocks
}

fn count(ix: &Index, sql: &str) -> i64 {
    ix.conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn corpus() -> Vec<Note> {
    vec![
        note(
            "pg18-moves-pgdata",
            Ring::Knowledge,
            "Postgres 18 moves PGDATA to a versioned subdirectory.\n\n\
             An old bind mount then points at an empty directory and the service stays green \
             while data lands inside the container.",
            &["docker-bind-mount-inode-drift"],
        ),
        note(
            "docker-bind-mount-inode-drift",
            Ring::Knowledge,
            "A bind mount follows the inode, not the path.\n\n\
             Replacing a file with mv gives the container the old inode.",
            &[],
        ),
        note(
            "never-copy-config-to-s2",
            Ring::Invariant,
            "Never copy config.py to server two. Server two has its own.",
            &["pg18-moves-pgdata", "does-not-exist-yet"],
        ),
        note(
            "session-2026-09-05",
            Ring::Session,
            "Looked at postgres upgrade and the bind mount again today.\n\nNothing decided.",
            &[],
        ),
    ]
}

fn seeded(e: &HashEmbedder) -> Index {
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(e)).unwrap();
    for n in corpus() {
        put(&mut ix, e, &n);
    }
    ix
}

// ----- schema -----------------------------------------------------------------------------

#[test]
fn schema_migrates_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    {
        let ix = Index::open(&path).unwrap();
        assert_eq!(ix.schema_version().unwrap(), crate::SCHEMA_VERSION);
        assert_eq!(ix.generation().unwrap(), 0);
    }
    let ix = Index::open(&path).unwrap();
    assert_eq!(ix.schema_version().unwrap(), crate::SCHEMA_VERSION);
    let tables: Vec<String> = {
        let mut s = ix
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap();
        s.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    for t in ["notes", "blocks", "blocks_fts", "vectors", "links", "meta"] {
        assert!(
            tables.contains(&t.to_string()),
            "missing table {t}: {tables:?}"
        );
    }
    assert!(
        !tables.contains(&"audit".to_string()),
        "the audit record must not live in the cache: {tables:?}"
    );
}

/// An index written by a v4 build (no validity columns) is brought to the current version
/// on open, in place, and every note in it holds: no rescan, no mark, no demotion.
#[test]
fn a_v4_index_migrates_and_its_notes_hold() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    {
        let mut ix = Index::open(&path).unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        // Turn it back into what a v4 build left behind.
        ix.conn
            .execute_batch(
                "ALTER TABLE notes DROP COLUMN evidence;
                 ALTER TABLE notes DROP COLUMN evidence_checked;
                 ALTER TABLE notes DROP COLUMN valid_from;
                 ALTER TABLE notes DROP COLUMN invalid_at;
                 ALTER TABLE blocks DROP COLUMN locator;
                 DROP TABLE anchors;
                 DROP TABLE anchor_files;
                 UPDATE meta SET value = '4' WHERE key = 'schema_version';",
            )
            .unwrap();
    }
    let ix = Index::open(&path).unwrap();
    assert_eq!(ix.schema_version().unwrap(), crate::SCHEMA_VERSION);
    assert_eq!(ix.stats().unwrap().notes, 4, "nothing was dropped");
    let r = ix
        .recall("bind mount inode", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits[0].note_name, "docker-bind-mount-inode-drift");
    for h in &r.hits {
        assert!(h.invalid_at.is_none() && h.valid_from.is_none(), "{h:?}");
    }
    let rec = ix.note(&id_for("pg18-moves-pgdata")).unwrap().unwrap();
    assert!(rec.front.valid_from.is_none() && rec.front.invalid_at.is_none());
}

/// An index written by a v5 build (no `blocks.locator`) is brought to the current version on
/// open, in place; every block in it reads back without a locator, which is the truth for
/// every body written before locator lines existed.
#[test]
fn a_v5_index_migrates_and_its_blocks_carry_no_locator() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    {
        let mut ix = Index::open(&path).unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        ix.conn
            .execute_batch(
                "ALTER TABLE notes DROP COLUMN evidence;
                 ALTER TABLE notes DROP COLUMN evidence_checked;
                 ALTER TABLE blocks DROP COLUMN locator;
                 DROP TABLE anchors;
                 DROP TABLE anchor_files;
                 UPDATE meta SET value = '5' WHERE key = 'schema_version';",
            )
            .unwrap();
    }
    let ix = Index::open(&path).unwrap();
    assert_eq!(ix.schema_version().unwrap(), crate::SCHEMA_VERSION);
    assert_eq!(ix.stats().unwrap().notes, 4, "nothing was dropped");
    let r = ix
        .recall("bind mount inode", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits[0].note_name, "docker-bind-mount-inode-drift");
    assert!(r.hits.iter().all(|h| h.locator.is_none()));
    let blocks = ix.blocks_of(&id_for("pg18-moves-pgdata")).unwrap();
    assert!(!blocks.is_empty() && blocks.iter().all(|b| b.locator.is_none()));
}

/// A locator line in the body reaches the index, a recall hit and `resolve`, and survives a
/// rebuild because it lives in the file, not only in the cache.
#[test]
fn a_locator_travels_from_the_body_to_the_hit() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let n = note(
        "urteil-mietminderung",
        Ring::Knowledge,
        "<!-- cyberbrain:locator S. 4 -->\nDie Mietminderung wegen Baulaerm ist begruendet.\n\n\
         <!-- cyberbrain:locator S. 5 -->\nDie Kosten traegt die Beklagte.\n",
        &[],
    );
    put(
        &mut ix,
        &e,
        &note(
            "plain",
            Ring::Knowledge,
            "A bind mount follows the inode.",
            &[],
        ),
    );
    let (blocks, _) =
        cyberbrain_core::blocks::blocks_of(&n, cyberbrain_core::blocks::MAX_BLOCK_TOKENS);
    let vecs = embed_blocks(&e, &blocks);
    ix.upsert_note(&n, &blocks, Some(&vecs)).unwrap();
    let r = ix
        .recall("Kosten Beklagte", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits[0].locator.as_deref(), Some("S. 5"));
    assert!(!r.hits[0].text.contains("cyberbrain:locator"));
    let (b, _) = ix.resolve(&blocks[0].citation).unwrap().unwrap();
    assert_eq!(b.locator.as_deref(), Some("S. 4"));
    let json = serde_json::to_string(&r.hits[0]).unwrap();
    assert!(json.contains("\"locator\":\"S. 5\""), "{json}");
    let plain = ix
        .recall("bind mount", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(plain.hits[0].note_name, "plain");
    assert!(plain.hits[0].locator.is_none());
    let json = serde_json::to_string(&plain.hits[0]).unwrap();
    assert!(!json.contains("locator"), "absent, not null: {json}");
}

// ----- visibility ---------------------------------------------------------------------------

/// Hides every note whose name starts with `geheim`.
struct NoSecrets;
impl crate::Visibility for NoSecrets {
    fn admits(&self, n: &crate::NoteFacts<'_>) -> bool {
        !n.name.starts_with("geheim")
    }
}

/// Visible notes of equal length that say the query word three, two and one times, and
/// hidden notes that say it more often, so that they would rank first if they took part.
/// One hidden note links to a visible one and is newer, so it would show as a newer link.
fn visibility_corpus() -> Vec<Note> {
    let mut later = note(
        "geheim-verweis",
        Ring::Knowledge,
        "kosten kosten kosten kosten siehe akte",
        &["akte-drei"],
    );
    later.front.updated = "2026-10-01T00:00:00Z".parse().unwrap();
    vec![
        note(
            "akte-drei",
            Ring::Knowledge,
            "kosten kosten kosten miete",
            &[],
        ),
        note(
            "akte-zwei",
            Ring::Knowledge,
            "kosten kosten miete miete",
            &[],
        ),
        note(
            "akte-eins",
            Ring::Knowledge,
            "kosten miete miete miete",
            &[],
        ),
        note(
            "geheim-eins",
            Ring::Knowledge,
            "kosten kosten kosten kosten",
            &[],
        ),
        note(
            "geheim-zwei",
            Ring::Knowledge,
            "kosten kosten kosten kosten kosten",
            &[],
        ),
        later,
    ]
}

fn index_of(e: &HashEmbedder, notes: &[Note]) -> Index {
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(e)).unwrap();
    for n in notes {
        put(&mut ix, e, n);
    }
    ix
}

/// The recall a reader gets through a filter is the recall of a store in which the hidden
/// notes do not exist: same hits, same order, same count, same caveats, no hidden name.
/// k is small on purpose: filtering after the top k would leave the visible notes out.
#[test]
fn a_hidden_note_leaves_no_trace_in_recall() {
    let e = HashEmbedder::new("test-v1", 256);
    let all = visibility_corpus();
    let visible: Vec<Note> = all
        .iter()
        .filter(|n| !n.front.name.starts_with("geheim"))
        .cloned()
        .collect();
    let full = index_of(&e, &all);
    let without = index_of(&e, &visible);
    let opts = RecallOptions {
        n: 3,
        k_lex: 3,
        k_sem: 3,
        ..RecallOptions::default()
    };
    for (q, emb) in [
        ("kosten", Some(&e as &dyn Embedder)),
        ("kosten", None),
        ("kosten miete", Some(&e as &dyn Embedder)),
    ] {
        let got = full.recall_visible(q, emb, &opts, &NoSecrets).unwrap();
        let want = without.recall(q, emb, &opts).unwrap();
        let show = |r: &cyberbrain_core::RecallResult| -> Vec<(String, String, Vec<String>)> {
            r.hits
                .iter()
                .map(|h| {
                    (
                        h.citation.clone(),
                        h.note_name.clone(),
                        h.newer_links.iter().map(|l| l.name.clone()).collect(),
                    )
                })
                .collect()
        };
        assert_eq!(got.hits.len(), 3, "query {q:?}: all three visible notes");
        if q.contains(' ') {
            // More than one term: the hidden notes still count in the BM25 corpus statistics
            // (SPEC §7), which can move a visible block within the lexical list and so its
            // fused score, by platform-dependent ties. What is promised is the set of hits
            // and that nothing hidden shows; order and score are not.
            let mut a = show(&got);
            let mut b = show(&want);
            a.sort();
            b.sort();
            assert_eq!(a, b, "query {q:?}");
        } else {
            assert_eq!(show(&got), show(&want), "query {q:?}");
            for (g, w) in got.hits.iter().zip(&want.hits) {
                assert!(
                    (g.score - w.score).abs() < 1e-6,
                    "query {q:?}: {g:?} vs {w:?}"
                );
            }
        }
        assert_eq!(got.caveats, want.caveats, "query {q:?}");
        let json = serde_json::to_string(&got).unwrap();
        assert!(!json.contains("geheim"), "query {q:?}: {json}");
    }
    // The single-term query has one BM25 weight for every block, so even the lexical order
    // is the one of the smaller store; and the filter is what made the difference.
    let unfiltered = full.recall("kosten", None, &opts).unwrap();
    assert!(
        unfiltered
            .hits
            .iter()
            .any(|h| h.note_name.starts_with("geheim")),
        "the fixture must put hidden notes into the top k: {:?}",
        unfiltered.hits
    );
}

/// Without a filter nothing changes: `recall` and `recall_visible` with [`crate::Everyone`]
/// are the same function.
#[test]
fn everyone_is_the_old_recall() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = index_of(&e, &visibility_corpus());
    let a = ix
        .recall("kosten", Some(&e), &RecallOptions::default())
        .unwrap();
    let b = ix
        .recall_visible(
            "kosten",
            Some(&e),
            &RecallOptions::default(),
            &crate::Everyone,
        )
        .unwrap();
    assert_eq!(
        serde_json::to_string(&a).unwrap(),
        serde_json::to_string(&b).unwrap()
    );
}

/// A visible note replaced by a hidden one is demoted, but the successor is not named.
#[test]
fn a_hidden_successor_is_not_named() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut old = note("akte-alt", Ring::Knowledge, "kosten miete", &[]);
    old.front.superseded_by = Some("geheim-neu".into());
    let new = note("geheim-neu", Ring::Knowledge, "kosten miete neu", &[]);
    let ix = index_of(&e, &[old, new]);
    let r = ix
        .recall_visible("kosten", Some(&e), &RecallOptions::default(), &NoSecrets)
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    assert!(r.hits[0].superseded_by.is_none(), "{:?}", r.hits[0]);
    assert!(
        r.caveats.iter().any(|c| c.contains("may not see")),
        "{:?}",
        r.caveats
    );
    assert!(!serde_json::to_string(&r).unwrap().contains("geheim"));
}

/// A coverage caveat counts only the blocks the reader may see.
#[test]
fn coverage_counts_only_visible_blocks() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    put(
        &mut ix,
        &e,
        &note("akte-eins", Ring::Knowledge, "kosten miete", &[]),
    );
    // A hidden note without vectors.
    let n = note("geheim-ohne", Ring::Knowledge, "kosten", &[]);
    ix.upsert_note(&n, &blocks_of(&n), None).unwrap();
    let r = ix
        .recall_visible("kosten", Some(&e), &RecallOptions::default(), &NoSecrets)
        .unwrap();
    assert!(
        !r.caveats.iter().any(|c| c.contains("covered")),
        "{:?}",
        r.caveats
    );
}

/// The bounds are compared with the moment asked about, at the index level: expired and
/// not-yet-valid notes are demoted by the same factor as a replaced one, once.
#[test]
fn validity_demotes_once_and_is_judged_at_the_moment_asked() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let body = "Zeitmodell stichtag probe.";
    let holds = note("gilt", Ring::Knowledge, body, &[]);
    let mut expired = note("abgelaufen", Ring::Knowledge, body, &[]);
    expired.front.invalid_at = Some("2026-09-10T00:00:00Z".parse().unwrap());
    // Also replaced: still one factor, not two.
    expired.front.superseded_by = Some("gilt".into());
    for n in [&holds, &expired] {
        put(&mut ix, &e, n);
    }
    let score = |r: &cyberbrain_core::RecallResult, n: &str| {
        r.hits.iter().find(|h| h.note_name == n).unwrap().score
    };
    let now = ix
        .recall("Zeitmodell stichtag", Some(&e), &RecallOptions::default())
        .unwrap();
    let ratio = score(&now, "abgelaufen") / score(&now, "gilt");
    assert!((ratio - 0.5).abs() < 0.05, "{ratio}");
    let h = now
        .hits
        .iter()
        .find(|h| h.note_name == "abgelaufen")
        .unwrap();
    assert!(h.invalid_at.is_some() && h.superseded_by.is_some());

    let before = RecallOptions {
        at: Some("2026-09-01T00:00:00Z".parse().unwrap()),
        ..RecallOptions::default()
    };
    let r = ix.recall("Zeitmodell stichtag", Some(&e), &before).unwrap();
    let h = r.hits.iter().find(|h| h.note_name == "abgelaufen").unwrap();
    assert!(
        h.invalid_at.is_none(),
        "not yet expired on 1 September: {h:?}"
    );
    // The successor note carries no valid_from and was "created" 2026-09-05 in this
    // fixture, so on 1 September it did not replace anything yet either.
    assert!(h.superseded_by.is_none(), "{h:?}");
}

#[test]
fn newer_schema_is_refused() {
    let ix = Index::open_in_memory().unwrap();
    ix.conn
        .execute(
            "UPDATE meta SET value = '999' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
    let mut conn = ix.conn;
    let err = crate::schema::migrate(&mut conn).unwrap_err();
    assert!(err.to_string().contains("999"), "{err}");
}

// ----- upsert / recall --------------------------------------------------------------------

#[test]
fn upsert_then_recall_hybrid() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let st = ix.stats().unwrap();
    assert_eq!(st.notes, 4);
    assert_eq!(st.blocks, 7);
    assert_eq!(st.fts_rows, 7);
    assert_eq!(st.vectors, 7);
    assert_eq!(st.links, 3);
    assert_eq!(st.dangling_links, 1);

    let r = ix
        .recall("bind mount inode", Some(&e), &RecallOptions::default())
        .unwrap();
    assert!(r.caveats.is_empty(), "{:?}", r.caveats);
    assert!(!r.hits.is_empty());
    assert_eq!(r.hits[0].note_name, "docker-bind-mount-inode-drift");
    assert!(r.hits[0].text.contains("inode"));
    for h in &r.hits {
        assert!(
            h.citation.parse::<Citation>().is_ok(),
            "hit without a citation"
        );
        assert!(h.score > 0.0);
    }
    // A hit resolves back to its block.
    let c: Citation = r.hits[0].citation.parse().unwrap();
    let (b, n) = ix.resolve(&c).unwrap().expect("resolves");
    assert_eq!(b.text, r.hits[0].text);
    assert_eq!(n.front.name, "docker-bind-mount-inode-drift");
}

#[test]
fn lexical_only_when_no_embedder_and_says_so() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let r = ix
        .recall("PGDATA", None, &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].note_name, "pg18-moves-pgdata");
    assert!(
        r.caveats
            .iter()
            .any(|c| c.contains("semantic search skipped")),
        "{:?}",
        r.caveats
    );
}

#[test]
fn semantic_finds_what_lexical_cannot() {
    // Lexical needs the token; the hash embedder scores shared words, so ask with a word
    // that FTS will not match after our tokeniser but the embedder will.
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let r = ix
        .recall(
            "versioned subdirectory",
            Some(&e),
            &RecallOptions::default(),
        )
        .unwrap();
    assert_eq!(r.hits[0].note_name, "pg18-moves-pgdata");
    // And with k_lex = 0 the semantic half alone still answers.
    let r = ix
        .recall(
            "versioned subdirectory",
            Some(&e),
            &RecallOptions {
                k_lex: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(r.hits[0].note_name, "pg18-moves-pgdata");
}

#[test]
fn ring_weight_orders_equal_matches() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let text = "the quick brown fox";
    put(&mut ix, &e, &note("low", Ring::External, text, &[]));
    put(&mut ix, &e, &note("high", Ring::Invariant, text, &[]));
    put(&mut ix, &e, &note("mid", Ring::Knowledge, text, &[]));
    let r = ix
        .recall("quick fox", Some(&e), &RecallOptions::default())
        .unwrap();
    let names: Vec<&str> = r.hits.iter().map(|h| h.note_name.as_str()).collect();
    assert_eq!(names, ["high", "mid", "low"]);
    // Identical texts tie on BM25 and cosine and are then ordered by citation, so each
    // sits at a different rank in each list; check against the exact RRF sum instead.
    let rrf = |rl: f32, rs: f32| 1.0 / (60.0 + rl) + 1.0 / (60.0 + rs);
    let mut lex: Vec<&str> = ["high", "mid", "low"].to_vec();
    let cit_of = |n: &str| {
        r.hits
            .iter()
            .find(|h| h.note_name == n)
            .unwrap()
            .citation
            .clone()
    };
    lex.sort_by_key(|n| cit_of(n));
    let rank = |n: &str| lex.iter().position(|x| *x == n).unwrap() as f32 + 1.0;
    // Derived from Ring::weight(), never a literal: a copy of the weights here is a second
    // source of truth and it drifts the moment the real ones are retuned.
    let weights = [
        Ring::Invariant.weight(),
        Ring::Knowledge.weight(),
        Ring::External.weight(),
    ];
    // Since 2026-09-10 the score also carries a recency weight. It is derived here from the
    // same function the ranker uses, never a literal, for the same reason as the ring weights
    // above. The fixture stamps every note with the same `updated`, so this factor is equal
    // across the three and cannot be what orders them.
    let ts: jiff::Timestamp = "2026-09-05T09:12:03Z".parse().unwrap();
    let recency = crate::recall::recency_weight(ts, jiff::Timestamp::now());
    for (h, w) in r.hits.iter().zip(weights) {
        let expect = w * recency * rrf(rank(&h.note_name), rank(&h.note_name));
        assert!(
            (h.score - expect).abs() < 1e-5,
            "{}: {} vs {expect}",
            h.note_name,
            h.score
        );
    }
}

#[test]
fn ring_filter_restricts_both_halves() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let r = ix
        .recall(
            "postgres bind mount",
            Some(&e),
            &RecallOptions {
                ring: Some(Ring::Session),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!r.hits.is_empty());
    assert!(r.hits.iter().all(|h| h.ring == Ring::Session), "{r:?}");
}

#[test]
fn n_and_k_are_honoured() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let r = ix
        .recall(
            "postgres bind mount container",
            Some(&e),
            &RecallOptions {
                n: 2,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(r.hits.len(), 2);
}

/// A note whose distinguishing word lives only in its title used to be unfindable by that
/// word. Calibrated against the state before the name column existed, where this returned
/// nothing at all.
#[test]
fn a_word_that_only_the_title_carries_still_finds_the_note() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open(&tempfile::tempdir().unwrap().path().join("i.db")).unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    put(
        &mut ix,
        &e,
        &note(
            "inferenz-setup-2026",
            Ring::Knowledge,
            "Lokales Modell fuer den Widerspruchs-Check.\n\nOllama im Container, Loopback.\n\nQwen, 7b, kein GPU.",
            &[],
        ),
    );
    let hits = ix
        .recall("inferenz", None, &RecallOptions::default())
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1, "the title word must reach the note");
    assert_eq!(hits[0].note_name, "inferenz-setup-2026");
    // ...once. The name is on the opening block, not on all three, or one note would fill
    // the whole result. `setup` appears nowhere in the body either, so every hit it
    // returns can only have come through the name column.
    let all = ix
        .recall("setup", None, &RecallOptions::default())
        .unwrap()
        .hits;
    assert_eq!(
        all.len(),
        1,
        "a title match brings the note in once, not per block"
    );
}

/// The reason for prefix terms: `unicode61` does no stemming, so without them the reader
/// has to type the exact word form that somebody else wrote months ago. Calibrated against
/// the state before the change — with exact terms only, this query returned nothing.
#[test]
fn a_short_query_word_finds_the_longer_written_one() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open(&tempfile::tempdir().unwrap().path().join("i.db")).unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    put(
        &mut ix,
        &e,
        &note(
            "pg18",
            Ring::Knowledge,
            "PostgreSQL 18 puts the data directory somewhere else entirely.",
            &[],
        ),
    );
    let hits = ix
        .recall("postgres", None, &RecallOptions::default())
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1, "`postgres` must reach `PostgreSQL`");
    // Two characters stay exact, or every query would drag half the store in.
    assert_eq!(crate::recall::fts_query("pg").unwrap(), "\"pg\"");
}

#[test]
fn fts_query_never_breaks_on_syntax() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    for q in [
        "config.py",
        "r2-a91f2c33e1",
        "\"unbalanced",
        "a:b OR NOT (",
        "server-two*",
        "über ätzend",
        "   ",
        "",
    ] {
        let r = ix.recall(q, Some(&e), &RecallOptions::default());
        assert!(r.is_ok(), "query {q:?} failed: {:?}", r.err());
    }
    // Four characters and up become prefix terms, shorter ones stay exact.
    assert_eq!(
        crate::recall::fts_query("config.py").unwrap(),
        "\"config\"* OR \"py\""
    );
    assert_eq!(crate::recall::fts_query("  ,, "), None);
    let r = ix.recall("", Some(&e), &RecallOptions::default()).unwrap();
    assert!(
        r.caveats
            .iter()
            .any(|c| c.contains("lexical search skipped"))
    );
}

#[test]
fn upsert_replaces_old_blocks_completely() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let n1 = note(
        "n",
        Ring::Knowledge,
        "first version zebra\n\nsecond paragraph",
        &[],
    );
    let old = put(&mut ix, &e, &n1);
    let n2 = note("n", Ring::Knowledge, "rewritten entirely", &[]);
    let out = ix
        .upsert_note(
            &n2,
            &blocks_of(&n2),
            Some(&embed_blocks(&e, &blocks_of(&n2))),
        )
        .unwrap();
    assert!(out.replaced);
    let st = ix.stats().unwrap();
    assert_eq!((st.notes, st.blocks, st.fts_rows, st.vectors), (1, 1, 1, 1));
    for b in &old {
        assert!(
            ix.resolve(&b.citation).unwrap().is_none(),
            "old citation survived"
        );
    }
    let r = ix
        .recall("zebra", Some(&e), &RecallOptions::default())
        .unwrap();
    assert!(
        r.hits
            .iter()
            .all(|h| old.iter().all(|b| b.citation.to_string() != h.citation)),
        "old block still retrievable: {r:?}"
    );
    assert!(!r.hits.iter().any(|h| h.text.contains("zebra")));
    assert!(ix.integrity().unwrap().is_empty());
}

#[test]
fn upsert_validates_its_input() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    let n = note("n", Ring::Knowledge, "text", &[]);
    let blocks = blocks_of(&n);
    let vecs = embed_blocks(&e, &blocks);

    // Vectors before a profile is recorded.
    let err = ix.upsert_note(&n, &blocks, Some(&vecs)).unwrap_err();
    assert!(err.to_string().contains("set_embedding_profile"), "{err}");

    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    // Wrong dimension.
    let err = ix
        .upsert_note(&n, &blocks, Some(&[vec![1.0; 3]]))
        .unwrap_err();
    assert!(err.to_string().contains("dim"), "{err}");
    // Wrong count.
    let err = ix.upsert_note(&n, &blocks, Some(&[])).unwrap_err();
    assert!(err.to_string().contains("0 vectors for 1 blocks"), "{err}");
    // Block from another note.
    let other = note("other", Ring::Knowledge, "text", &[]);
    let err = ix.upsert_note(&n, &blocks_of(&other), None).unwrap_err();
    assert!(err.to_string().contains("belongs to note"), "{err}");
    // Block citation ring disagrees with the note ring.
    let mut wrong_ring = blocks.clone();
    wrong_ring[0].citation = Citation::new(Ring::Session, n.front.id, 0, "text");
    let err = ix.upsert_note(&n, &wrong_ring, None).unwrap_err();
    assert!(err.to_string().contains("ring"), "{err}");
    // Duplicate name under a different id.
    ix.upsert_note(&n, &blocks, Some(&vecs)).unwrap();
    let mut clash = note("clash", Ring::Knowledge, "text", &[]);
    clash.front.name = "n".into();
    let err = ix
        .upsert_note(&clash, &blocks_of(&clash), None)
        .unwrap_err();
    assert!(err.to_string().contains("already used"), "{err}");
    assert!(ix.integrity().unwrap().is_empty());
}

#[test]
fn note_record_round_trips_frontmatter() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let rec = ix.note_by_name("never-copy-config-to-s2").unwrap().unwrap();
    assert_eq!(rec.front.ring, Ring::Invariant);
    assert_eq!(rec.front.kind, NoteKind::Knowledge);
    assert_eq!(rec.front.tags, vec!["t".to_string()]);
    assert_eq!(
        rec.front.links,
        vec![
            "pg18-moves-pgdata".to_string(),
            "does-not-exist-yet".to_string()
        ]
    );
    assert_eq!(rec.front.created.to_string(), "2026-09-05T09:12:03Z");
    assert_eq!(rec.block_count, 1);
    assert_eq!(rec.vector_count, 1);
    assert!(rec.stamp.is_none(), "path does not exist, so no stamp");
    let (hash, _) = ix.fingerprint(&rec.front.id).unwrap().unwrap();
    assert_eq!(hash, content_hash(&corpus()[2]));
    assert_eq!(ix.notes().unwrap().len(), 4);
    assert_eq!(ix.notes_in_ring(Ring::Knowledge).unwrap().len(), 2);
    assert_eq!(ix.blocks_of(&id_for("pg18-moves-pgdata")).unwrap().len(), 2);
}

// ----- links ------------------------------------------------------------------------------

#[test]
fn links_resolve_forward_backward_and_on_rename() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    // Link to a note that does not exist yet: dangling, valid.
    put(&mut ix, &e, &note("a", Ring::Knowledge, "a", &["b"]));
    assert_eq!(ix.dangling_links().unwrap().len(), 1);
    // Now it exists: resolved without touching `a`.
    put(&mut ix, &e, &note("b", Ring::Knowledge, "b", &[]));
    assert!(ix.dangling_links().unwrap().is_empty());
    assert_eq!(ix.links_to(&id_for("b")).unwrap()[0].from_note, id_for("a"));
    // Rename b (same id, new name): a's link to "b" dangles again.
    let mut b2 = note("b", Ring::Knowledge, "b", &[]);
    b2.front.name = "b-renamed".into();
    ix.upsert_note(&b2, &blocks_of(&b2), None).unwrap();
    assert_eq!(ix.dangling_links().unwrap().len(), 1);
    assert!(ix.links_to(&id_for("b")).unwrap().is_empty());
    // Delete b: nothing left pointing at it, a's row stays as intent.
    ix.delete_note(&id_for("b")).unwrap();
    assert_eq!(ix.links_from(&id_for("a")).unwrap().len(), 1);
    assert_eq!(ix.links().unwrap().len(), 1);
}

// ----- erasure (SPEC §12.2) ----------------------------------------------------------------

/// The assertions an erasure must satisfy. Shared with the teeth test below.
fn assert_no_trace(ix: &Index, id: &NoteId, blocks: &[Block]) {
    let id_s = id.to_string();
    let cits: Vec<String> = blocks.iter().map(|b| b.citation.to_string()).collect();
    assert_eq!(
        count(
            ix,
            &format!("SELECT count(*) FROM notes WHERE id = '{id_s}'")
        ),
        0,
        "notes row survived"
    );
    assert_eq!(
        count(
            ix,
            &format!("SELECT count(*) FROM blocks WHERE note_id = '{id_s}'")
        ),
        0,
        "blocks survived"
    );
    for c in &cits {
        assert_eq!(
            count(
                ix,
                &format!("SELECT count(*) FROM vectors WHERE citation = '{c}'")
            ),
            0,
            "vector for {c} survived erasure"
        );
        assert_eq!(
            count(
                ix,
                &format!("SELECT count(*) FROM blocks_fts WHERE citation = '{c}'")
            ),
            0,
            "FTS row for {c} survived erasure"
        );
    }
    assert_eq!(
        count(
            ix,
            &format!("SELECT count(*) FROM links WHERE from_note = '{id_s}'")
        ),
        0,
        "outbound links survived"
    );
    assert_eq!(
        count(
            ix,
            &format!("SELECT count(*) FROM links WHERE resolved_note_id = '{id_s}'")
        ),
        0,
        "inbound links still resolve to the erased note"
    );
}

#[test]
fn erasure_removes_every_trace() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix_blocks;
    let mut ix = {
        let mut ix = Index::open_in_memory().unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        ix_blocks = ix.blocks_of(&id_for("pg18-moves-pgdata")).unwrap();
        ix
    };
    let id = id_for("pg18-moves-pgdata");
    assert_eq!(ix_blocks.len(), 2);

    // Before: retrievable by both halves.
    let r = ix
        .recall("PGDATA", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits[0].note_id, id);

    let erasure = ix.delete_note(&id).unwrap();
    assert_eq!(erasure.id, id);
    assert_eq!(erasure.name, "pg18-moves-pgdata");
    assert_eq!(erasure.ring, Ring::Knowledge);
    assert!(erasure.path.ends_with("pg18-moves-pgdata.md"));
    let erased = erasure.counts;
    assert_eq!(erased.notes, 1);
    assert_eq!(erased.blocks, 2);
    assert_eq!(erased.fts_rows, 2);
    assert_eq!(erased.vectors, 2);
    assert_eq!(erased.links_out, 1);
    assert_eq!(
        erased.links_in_unresolved, 1,
        "never-copy-config-to-s2 linked here"
    );

    assert_no_trace(&ix, &id, &ix_blocks);

    // Through the public API: neither half of recall can see it any more.
    let r = ix
        .recall("PGDATA", Some(&e), &RecallOptions::default())
        .unwrap();
    assert!(
        r.hits.iter().all(|h| h.note_id != id),
        "lexical still finds it: {r:?}"
    );
    let r = ix
        .recall(
            "versioned subdirectory",
            Some(&e),
            &RecallOptions {
                k_lex: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        r.hits.iter().all(|h| h.note_id != id),
        "semantic still finds it: {r:?}"
    );
    for b in &ix_blocks {
        assert!(ix.resolve(&b.citation).unwrap().is_none());
    }
    assert!(ix.integrity().unwrap().is_empty(), "{:?}", ix.integrity());

    // Deleting again is an error, not a silent no-op.
    assert!(matches!(ix.delete_note(&id), Err(Error::NoSuchNote(_))));
}

/// SPEC §14.2: the erasure assertions are shown to fail on the defect they cover. Delete
/// only the `notes` row, the way a careless `forget` would, and confirm every other check
/// fires and `integrity()` reports the leftovers.
#[test]
fn erasure_assertions_have_teeth() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let id = id_for("pg18-moves-pgdata");
    let blocks = ix.blocks_of(&id).unwrap();

    ix.conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
    ix.conn
        .execute("DELETE FROM notes WHERE id = ?1", [id.to_string()])
        .unwrap();

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_no_trace(&ix, &id, &blocks)
    }));
    assert!(caught.is_err(), "assertions passed on a half-deleted note");
    let msg = caught
        .unwrap_err()
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(msg.contains("blocks survived"), "{msg}");

    // The individual traces are each still there, which is what the full test denies.
    let c = blocks[0].citation.to_string();
    assert_eq!(
        count(
            &ix,
            &format!("SELECT count(*) FROM vectors WHERE citation = '{c}'")
        ),
        1
    );
    assert_eq!(
        count(
            &ix,
            &format!("SELECT count(*) FROM blocks_fts WHERE citation = '{c}'")
        ),
        1
    );

    let problems = ix.integrity().unwrap();
    assert!(
        problems.iter().any(|p| p.contains("blocks without a note")),
        "doctor would not notice: {problems:?}"
    );
    // The stale FTS row is still matched, and materialising the hit needs the notes row:
    // recall fails loudly rather than returning a citation with no note behind it.
    let r = ix.recall("PGDATA", None, &RecallOptions::default());
    assert!(
        r.is_err(),
        "a hit without a note must not be returned: {r:?}"
    );
    // The stale vector is still scanned, and the same loud failure follows on the
    // semantic-only path: a citation with nothing behind it is never returned.
    let r = ix.recall(
        "PGDATA",
        Some(&e),
        &RecallOptions {
            k_lex: 0,
            ..Default::default()
        },
    );
    assert!(r.is_err(), "stale vector produced a hit: {r:?}");
}

#[test]
fn clear_keeps_profile() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = seeded(&e);
    ix.delete_note(&id_for("session-2026-09-05")).unwrap();
    let e2 = ix.clear().unwrap();
    assert_eq!(e2.notes, 3);
    assert_eq!(e2.blocks, 5);
    let st = ix.stats().unwrap();
    assert_eq!(
        (st.notes, st.blocks, st.fts_rows, st.vectors, st.links),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(st.embedding, Some(profile_of(&e)));
}

// ----- embedding profile guard (SPEC §5) ---------------------------------------------------

#[test]
fn profile_guard_disables_semantic_and_says_so() {
    let e1 = HashEmbedder::new("model-a", 256);
    let ix = seeded(&e1);

    // Same id, other dim.
    let e2 = HashEmbedder::new("model-a", 128);
    let err = ix.check_embedder(&e2).unwrap_err();
    assert!(
        matches!(err, Error::EmbeddingProfileMismatch { .. }),
        "{err}"
    );
    assert!(err.to_string().contains("scan --full"), "{err}");

    // Other id, same dim: this is the dangerous one, the vectors would compare fine.
    let e3 = HashEmbedder::new("model-b", 256);
    let err = ix.check_embedder(&e3).unwrap_err();
    assert!(matches!(err, Error::EmbeddingProfileMismatch { .. }));
    let r = ix
        .recall("bind mount inode", Some(&e3), &RecallOptions::default())
        .unwrap();
    assert!(
        r.caveats
            .iter()
            .any(|c| c.starts_with("semantic search disabled") && c.contains("model-b")),
        "{:?}",
        r.caveats
    );
    // Lexical still answers.
    assert_eq!(r.hits[0].note_name, "docker-bind-mount-inode-drift");
    // But nothing that only semantic could find.
    let r = ix
        .recall(
            "versioned subdirectory",
            Some(&e3),
            &RecallOptions {
                k_lex: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(r.hits.is_empty(), "compared vectors across models: {r:?}");

    // Full profile check also sees a differing model hash.
    let mut p = profile_of(&e1);
    p.model_hash = "other".into();
    assert!(matches!(
        ix.check_embedding_profile(&p),
        Err(Error::EmbeddingProfileMismatch { .. })
    ));
    assert!(ix.check_embedding_profile(&profile_of(&e1)).is_ok());
    assert!(ix.check_embedder(&e1).is_ok());
}

#[test]
fn profile_change_wipes_vectors_and_reports_it() {
    let e1 = HashEmbedder::new("model-a", 256);
    let mut ix = seeded(&e1);
    let same = ix.set_embedding_profile(&profile_of(&e1)).unwrap();
    assert!(!same.changed, "unchanged: no-op");
    assert_eq!(same.vectors_wiped, 0);
    let e2 = HashEmbedder::new("model-b", 256);
    let change = ix.set_embedding_profile(&profile_of(&e2)).unwrap();
    assert!(change.changed);
    assert_eq!(
        change.vectors_wiped, 7,
        "the caller needs this for the audit row"
    );
    assert_eq!(change.previous, Some(profile_of(&e1)));
    assert_eq!(change.current, profile_of(&e2));
    assert_eq!(ix.stats().unwrap().vectors, 0);
    // Blocks without vectors are reported, not hidden.
    let r = ix
        .recall("bind mount", Some(&e2), &RecallOptions::default())
        .unwrap();
    assert!(
        r.caveats
            .iter()
            .any(|c| c.contains("covered 0 of 7 blocks")),
        "{:?}",
        r.caveats
    );
    assert!(
        ix.integrity()
            .unwrap()
            .iter()
            .any(|p| p.contains("without a vector"))
    );
    // No profile at all, but an embedder offered: disabled and said.
    let ix2 = Index::open_in_memory().unwrap();
    let r = ix2
        .recall("x", Some(&e2), &RecallOptions::default())
        .unwrap();
    assert!(r.caveats.iter().any(|c| c.contains("no embedding profile")));
}

// ----- rebuildability (SPEC §3.1, §4) -----------------------------------------------------

#[test]
fn rebuild_is_lossless() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    let queries = [
        "bind mount inode",
        "PGDATA",
        "server two config",
        "versioned subdirectory",
        "nothing matches this at all",
        "",
    ];
    let opts = [
        RecallOptions::default(),
        RecallOptions {
            n: 3,
            ring: Some(Ring::Knowledge),
            ..Default::default()
        },
        RecallOptions {
            k_lex: 0,
            ..Default::default()
        },
    ];
    let snapshot = |ix: &Index| -> String {
        let mut out = String::new();
        for q in &queries {
            for o in &opts {
                let r = ix.recall(q, Some(&e), o).unwrap();
                out.push_str(&serde_json::to_string(&r).unwrap());
                out.push('\n');
            }
        }
        let notes = ix.notes().unwrap();
        out.push_str(&serde_json::to_string(&notes).unwrap());
        for n in &notes {
            out.push_str(&serde_json::to_string(&ix.links_from(&n.front.id).unwrap()).unwrap());
            for b in ix.blocks_of(&n.front.id).unwrap() {
                out.push_str(&format!("{}|{}|{}\n", b.citation, b.idx, b.text));
            }
        }
        out
    };

    let first = {
        let mut ix = Index::open(&path).unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        // A write and a delete, so the surviving state is not just "inserted in order".
        put(&mut ix, &e, &note("gone", Ring::Session, "temporary", &[]));
        ix.delete_note(&id_for("gone")).unwrap();
        snapshot(&ix)
    };
    assert!(first.contains("docker-bind-mount-inode-drift"));

    std::fs::remove_file(&path).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.path().join(format!("cyberbrain.db{suffix}")));
    }

    let second = {
        let mut ix = Index::open(&path).unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus().into_iter().rev() {
            put(&mut ix, &e, &n);
        }
        snapshot(&ix)
    };
    assert_eq!(first, second, "rebuilt index answers differently");
}

// ----- audit (SPEC §12.6) ------------------------------------------------------------------

#[test]
fn audit_is_append_only_and_filterable() {
    let mut store = AuditStore::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), crate::AUDIT_SCHEMA_VERSION);
    assert_eq!(store.count().unwrap(), 0);
    assert!(store.last().unwrap().is_none());

    let first = store
        .append(&NewAuditEntry {
            ts: None,
            actor: "cyberbrain-policy".into(),
            action: "write".into(),
            subject: Some("01ARZ3NDEKTSV4RRFFQ69G5FAV".into()),
            detail: Some(r#"{"ring": 2, "name": "pg18-moves-pgdata"}"#.into()),
        })
        .unwrap();
    store
        .append(&NewAuditEntry {
            ts: None,
            actor: "cyberbrain-policy".into(),
            action: "policy.refusal".into(),
            ..Default::default()
        })
        .unwrap();
    let rows = store.read(&AuditFilter::default()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], first);
    assert_eq!(rows[0].seq, 1);
    assert_eq!(rows[0].actor, "cyberbrain-policy");
    assert_eq!(
        rows[0].ts.len(),
        "2026-09-05T09:12:03.123Z".len(),
        "{}",
        rows[0].ts
    );
    assert!(rows[0].ts.ends_with('Z'));
    assert_eq!(store.count().unwrap(), 2);
    assert_eq!(store.last().unwrap().unwrap().seq, 2);
    assert_eq!(store.get(1).unwrap().unwrap(), first);
    assert!(store.get(3).unwrap().is_none());
    assert_eq!(store.after(1).unwrap().len(), 1);

    let by_action = store
        .read(&AuditFilter {
            action: Some("policy.refusal".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_action.len(), 1);
    let by_text = store
        .read(&AuditFilter {
            contains: Some("PGDATA".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(by_text.len(), 1, "case-insensitive substring over detail");
    let since = store
        .read(&AuditFilter {
            since: Some("2999-01-01T00:00:00.000Z".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(since.is_empty());
    let limited = store
        .read(&AuditFilter {
            limit: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(limited.len(), 1);

    for sql in ["UPDATE audit SET actor = 'x'", "DELETE FROM audit"] {
        let err = store.conn.execute(sql, []).unwrap_err();
        assert!(err.to_string().contains("append-only"), "{sql}: {err}");
    }
    assert_eq!(store.count().unwrap(), 2);

    // Rejected rows leave nothing behind.
    for bad in [
        NewAuditEntry {
            ts: None,
            actor: "".into(),
            action: "x".into(),
            ..Default::default()
        },
        NewAuditEntry {
            ts: None,
            actor: "a".into(),
            action: " ".into(),
            ..Default::default()
        },
        NewAuditEntry {
            ts: None,
            actor: "a".into(),
            action: "x".into(),
            detail: Some("{not json".into()),
            ..Default::default()
        },
    ] {
        assert!(store.append(&bad).is_err(), "{bad:?}");
    }
    assert_eq!(store.count().unwrap(), 2);
}

/// `detail` carries the hash chain. It must come back byte for byte: key order, spacing,
/// number formatting, everything.
#[test]
fn audit_detail_is_stored_verbatim() {
    let mut store = AuditStore::open_in_memory().unwrap();
    let ugly =
        "{\"z\":1.0,  \"_chain\":\"abc\",\n\"a\": [1,2 ,3],\"b\":{\"y\":null,\"x\":\"\\u00e9\"}}";
    let stored = store
        .append(&NewAuditEntry {
            ts: None,
            actor: "policy".into(),
            action: "write".into(),
            subject: None,
            detail: Some(ugly.into()),
        })
        .unwrap();
    assert_eq!(stored.detail.as_deref(), Some(ugly));
    assert_eq!(store.last().unwrap().unwrap().detail.as_deref(), Some(ugly));
    assert_eq!(
        store.read(&AuditFilter::default()).unwrap()[0]
            .detail
            .as_deref(),
        Some(ugly)
    );
    // Sanity: a normalising store would have failed the assertions above.
    let normalised =
        serde_json::to_string(&serde_json::from_str::<serde_json::Value>(ugly).unwrap()).unwrap();
    assert_ne!(normalised, ugly);
}

/// Two writers, one chain: `append_after` reads the predecessor and appends under one
/// write lock, so a second process cannot slip in between and fork the chain.
#[test]
fn audit_append_after_holds_the_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.db");
    let mut a = AuditStore::open(&path).unwrap();
    let mut b = AuditStore::open(&path).unwrap();
    b.set_busy_timeout(std::time::Duration::from_millis(50))
        .unwrap();

    a.append(&NewAuditEntry {
        ts: None,
        actor: "p".into(),
        action: "first".into(),
        ..Default::default()
    })
    .unwrap();

    let mut b_result = None;
    let stored = a
        .append_after(|last| {
            let last = last.expect("sees the first row");
            assert_eq!(last.action, "first");
            // While the lock is held, the other writer must wait and then fail, never
            // interleave.
            b_result = Some(b.append(&NewAuditEntry {
                ts: None,
                actor: "q".into(),
                action: "intruder".into(),
                ..Default::default()
            }));
            Ok(NewAuditEntry {
                ts: None,
                actor: "p".into(),
                action: "second".into(),
                subject: None,
                detail: Some(format!("{{\"_chain\":\"after-{}\"}}", last.seq)),
            })
        })
        .unwrap();
    assert_eq!(stored.seq, 2);
    assert_eq!(stored.detail.as_deref(), Some("{\"_chain\":\"after-1\"}"));
    let b_result = b_result.unwrap();
    assert!(b_result.is_err(), "the other writer got in: {b_result:?}");
    assert!(b_result.unwrap_err().to_string().contains("write lock"));

    // After the lock is released, the other writer continues from the real tail.
    let third = b
        .append_after(|last| {
            assert_eq!(last.unwrap().seq, 2);
            Ok(NewAuditEntry {
                ts: None,
                actor: "q".into(),
                action: "third".into(),
                ..Default::default()
            })
        })
        .unwrap();
    assert_eq!(third.seq, 3);
    let actions: Vec<String> = a
        .read(&AuditFilter::default())
        .unwrap()
        .into_iter()
        .map(|e| e.action)
        .collect();
    assert_eq!(actions, ["first", "second", "third"]);

    // A failing builder writes nothing and releases the lock.
    let err = a
        .append_after(|_| Err(Error::Index("no".into())))
        .unwrap_err();
    assert!(err.to_string().contains("no"));
    assert_eq!(a.count().unwrap(), 3);
    b.append(&NewAuditEntry {
        ts: None,
        actor: "q".into(),
        action: "fourth".into(),
        ..Default::default()
    })
    .unwrap();
}

#[test]
fn blocks_containing_finds_identifiers_for_subject_access() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = seeded(&e);
    let found = ix.blocks_containing("pgdata").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1, "pg18-moves-pgdata");
}

// ----- vectors ----------------------------------------------------------------------------

#[test]
fn vector_encoding_round_trips() {
    let v = vec![0.5f32, -1.25, 3.0e-9, f32::MAX];
    assert_eq!(vectors::decode(&vectors::encode(&v)).unwrap(), v);
    assert!(vectors::decode(&[1, 2, 3]).is_err());
    let mut z = vec![0.0f32; 4];
    assert!(!vectors::normalize(&mut z));
    let mut u = vec![3.0f32, 4.0];
    assert!(vectors::normalize(&mut u));
    assert!((vectors::dot(&u, &u) - 1.0).abs() < 1e-6);
    let a: Vec<f32> = (0..19).map(|i| i as f32).collect();
    let expect: f32 = a.iter().map(|x| x * x).sum();
    assert_eq!(vectors::dot(&a, &a), expect, "remainder lanes are included");
}

#[test]
fn cache_reloads_when_another_handle_writes() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    let mut writer = Index::open(&path).unwrap();
    writer.set_embedding_profile(&profile_of(&e)).unwrap();
    put(&mut writer, &e, &note("a", Ring::Knowledge, "alpha", &[]));
    let reader = Index::open(&path).unwrap();
    let r = reader
        .recall(
            "alpha",
            Some(&e),
            &RecallOptions {
                k_lex: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    put(
        &mut writer,
        &e,
        &note("b", Ring::Knowledge, "alpha beta", &[]),
    );
    let r = reader
        .recall(
            "alpha",
            Some(&e),
            &RecallOptions {
                k_lex: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        r.hits.len(),
        2,
        "stale vector cache after an external write"
    );
}

// ----- performance (SPEC §15: recall over 25k blocks < 50 ms) -----------------------------

/// Build ~25k synthetic blocks and time hybrid recall. Ignored by default because the
/// debug build spends most of its time in the unoptimised vector scan and in inserting
/// 25k rows; run it with `cargo test -p cyberbrain-index --release -- --ignored`.
#[test]
#[ignore = "benchmark: run with --release -- --ignored"]
fn recall_over_25k_blocks_within_budget() {
    const NOTES: usize = 2_500;
    const BLOCKS_PER_NOTE: usize = 10;
    const DIM: usize = 256;
    const VOCAB: u64 = 3_000;

    let e = HashEmbedder::new("bench", DIM);
    let dir = tempfile::tempdir().unwrap();
    let mut ix = Index::open(&dir.path().join("cyberbrain.db")).unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();

    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let t0 = std::time::Instant::now();
    for i in 0..NOTES {
        let ring = Ring::ALL[i % 5];
        let mut paras = Vec::with_capacity(BLOCKS_PER_NOTE);
        for _ in 0..BLOCKS_PER_NOTE {
            let words: Vec<String> = (0..40).map(|_| format!("w{}", next() % VOCAB)).collect();
            paras.push(words.join(" "));
        }
        let n = note(&format!("note-{i:05}"), ring, &paras.join("\n\n"), &[]);
        put(&mut ix, &e, &n);
    }
    let st = ix.stats().unwrap();
    assert_eq!(st.blocks, NOTES * BLOCKS_PER_NOTE);
    eprintln!("indexed {} blocks in {:?}", st.blocks, t0.elapsed());

    let queries = ["w17 w42 w99", "w1000 w2000", "w5 w6 w7 w8 w9", "w2999"];
    let opts = RecallOptions::default();
    // Warm once: loads the vector cache, which is a one-off per process.
    let warm = std::time::Instant::now();
    ix.recall(queries[0], Some(&e), &opts).unwrap();
    eprintln!("first recall incl. cache load: {:?}", warm.elapsed());

    let mut times = Vec::new();
    for round in 0..25 {
        let q = queries[round % queries.len()];
        let t = std::time::Instant::now();
        let r = ix.recall(q, Some(&e), &opts).unwrap();
        times.push(t.elapsed());
        assert_eq!(r.hits.len(), 8);
        assert!(r.caveats.is_empty(), "{:?}", r.caveats);
    }
    times.sort();
    let p50 = times[times.len() / 2];
    let max = *times.last().unwrap();
    eprintln!("recall over {} blocks: p50 {p50:?}, max {max:?}", st.blocks);
    assert!(
        max < std::time::Duration::from_millis(50),
        "recall budget is 50 ms, worst observed {max:?}"
    );
}

// ----- the split (SPEC §4): the cache is disposable, the record is not -------------------

#[test]
fn audit_survives_cache_deletion() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cyberbrain.db");
    let record = dir.path().join("audit.db");
    let mut audit = AuditStore::open(&record).unwrap();
    let row = |action: &str| NewAuditEntry {
        ts: None,
        actor: "cyberbrain-policy".into(),
        action: action.into(),
        subject: Some("x".into()),
        detail: Some(r#"{"_chain":"00"}"#.into()),
    };

    let before = {
        let mut ix = Index::open(&cache).unwrap();
        audit.append(&row("write")).unwrap();
        // Every index operation that used to write an audit row now writes none: the
        // record has exactly one writer, and it is not the cache.
        let n = audit.count().unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        let erasure = ix.delete_note(&id_for("session-2026-09-05")).unwrap();
        let change = ix
            .set_embedding_profile(&EmbeddingProfile {
                id: "other".into(),
                dim: 256,
                model_hash: "h".into(),
            })
            .unwrap();
        ix.clear().unwrap();
        assert_eq!(
            audit.count().unwrap(),
            n,
            "the index wrote to the audit record"
        );
        // The facts are still there for the caller to log.
        assert_eq!(erasure.counts.vectors, 2);
        assert_eq!(change.vectors_wiped, 5);
        audit.append(&row("forget")).unwrap();
        audit.read(&AuditFilter::default()).unwrap()
    };
    assert_eq!(before.len(), 2);

    // The cache is disposable.
    std::fs::remove_file(&cache).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.path().join(format!("cyberbrain.db{suffix}")));
    }
    let mut ix = Index::open(&cache).unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    for n in corpus() {
        put(&mut ix, &e, &n);
    }
    assert_eq!(ix.stats().unwrap().notes, 4);
    assert!(ix.integrity().unwrap().is_empty());

    // The record is not.
    assert!(record.exists());
    let after = audit.read(&AuditFilter::default()).unwrap();
    assert_eq!(after, before, "deleting the cache touched the audit record");
    drop(audit);
    let reopened = AuditStore::open(&record).unwrap();
    assert_eq!(reopened.read(&AuditFilter::default()).unwrap(), before);
    assert_eq!(reopened.count().unwrap(), 2);
}

// ---------------------------------------------------------------------------------------
// bereich and recency, added 2026-09-10.
// ---------------------------------------------------------------------------------------

/// The reason `RECENCY_AMPLITUDE` is as small as it is. Age decides between two notes of the
/// same ring; it must never lift a note over one from a more trusted ring, however stale the
/// trusted one is. Checked against the closest pair of ring weights, which is the only place
/// this can break.
#[test]
fn recency_never_beats_a_ring() {
    use crate::recall::{RECENCY_AMPLITUDE, recency_weight};
    let now: jiff::Timestamp = "2026-09-10T12:00:00Z".parse().unwrap();
    // Freshest possible against the most stale possible.
    let freshest = recency_weight(now, now);
    let ancient: jiff::Timestamp = "2000-01-01T00:00:00Z".parse().unwrap();
    let stalest = recency_weight(ancient, now);
    assert!(freshest <= 1.0 + RECENCY_AMPLITUDE + f32::EPSILON);
    assert!(stalest >= 1.0 - RECENCY_AMPLITUDE - f32::EPSILON);

    // The closest two ring weights. A stale note of the better ring must still win.
    let (better, worse) = (Ring::Invariant.weight(), Ring::Protocol.weight());
    assert!(
        better * stalest > worse * freshest,
        "a fresh ring-1 note ({}) outranked a stale ring-0 note ({}): amplitude is too large",
        worse * freshest,
        better * stalest
    );
    // And the same for every other adjacent pair.
    for (b, w) in [
        (Ring::Protocol, Ring::Knowledge),
        (Ring::Knowledge, Ring::Session),
        (Ring::Session, Ring::External),
    ] {
        assert!(
            b.weight() * stalest > w.weight() * freshest,
            "{b:?} vs {w:?}: recency crossed a ring boundary"
        );
    }
}

/// A note updated today outranks an otherwise identical one from months ago. This is the
/// tie-break the amplitude exists for.
#[test]
fn fresher_of_two_equals_wins() {
    use crate::recall::recency_weight;
    let now: jiff::Timestamp = "2026-09-10T12:00:00Z".parse().unwrap();
    let today = recency_weight(now, now);
    let ninety_days: jiff::Timestamp = "2026-06-12T12:00:00Z".parse().unwrap();
    let older = recency_weight(ninety_days, now);
    assert!(
        today > older,
        "today {today} was not above 90 days old {older}"
    );
    // One half-life should give up half the amplitude, within float noise.
    let expected = 1.0 - 0.015 + 2.0 * 0.015 * 0.5;
    assert!((older - expected).abs() < 1e-4, "{older} vs {expected}");
}

/// A timestamp in the future must not buy an unbounded bonus.
#[test]
fn a_future_stamp_is_capped_at_current() {
    use crate::recall::{RECENCY_AMPLITUDE, recency_weight};
    let now: jiff::Timestamp = "2026-09-10T12:00:00Z".parse().unwrap();
    let year_ahead: jiff::Timestamp = "2027-09-10T12:00:00Z".parse().unwrap();
    let w = recency_weight(year_ahead, now);
    assert!((w - (1.0 + RECENCY_AMPLITUDE)).abs() < 1e-6, "{w}");
}

/// `bereich` admits and excludes; a bereich nobody carries says so rather than returning
/// everything, which is the failure mode of a filter that silently does nothing.
#[test]
fn bereich_filters_and_says_when_it_matches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut ix = Index::open(&dir.path().join("i.db")).unwrap();
    let mut a = note("disposition-regel", Ring::Knowledge, "Ladung und Tour", &[]);
    a.front.bereich = Some("disposition".into());
    let mut b = note(
        "buchhaltung-regel",
        Ring::Knowledge,
        "Ladung und Konto",
        &[],
    );
    b.front.bereich = Some("buchhaltung".into());
    for n in [&a, &b] {
        ix.upsert_note(n, &blocks_of(n), None).unwrap();
    }

    let all = ix
        .recall("Ladung", None, &RecallOptions::default())
        .unwrap();
    assert_eq!(all.hits.len(), 2, "unfiltered should see both");

    let only = ix
        .recall(
            "Ladung",
            None,
            &RecallOptions {
                bereich: Some("disposition".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(only.hits.len(), 1);
    assert_eq!(only.hits[0].note_name, "disposition-regel");

    let none = ix
        .recall(
            "Ladung",
            None,
            &RecallOptions {
                bereich: Some("vertrieb".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(none.hits.is_empty());
    assert!(
        none.caveats.iter().any(|c| c.contains("vertrieb")),
        "an empty bereich must be named in the caveats, got {:?}",
        none.caveats
    );
}

/// A writer that has to wait for the lock waits for it, instead of being refused at once.
///
/// The bug this pins down: `Connection::transaction()` is `BEGIN DEFERRED`, so the write
/// lock is asked for at the first writing statement — by which time this transaction is
/// already a reader with a snapshot. SQLite cannot grant that later without breaking the
/// snapshot, so it answers `SQLITE_BUSY` **immediately** and never consults the busy
/// timeout. The five seconds set in `open` looked like protection and covered nothing.
///
/// In the field it looked like this: eight `cyberbrain write` at once, seven fine and one
/// `index: database is locked` — after its file and its audit row were already written, so a
/// note existed on disk and in the chain and not in the index. It only ever showed on macOS
/// and Windows.
///
/// Calibrated against the defect: with `write_tx` back to `self.conn.transaction()`, the
/// upsert below returns "database is locked" long before the holder lets go, and the last
/// assertion fails.
#[test]
fn a_second_writer_waits_for_the_lock_rather_than_being_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    let e = HashEmbedder::new("test-v1", 256);
    let mut a = Index::open(&path).unwrap();
    a.set_embedding_profile(&profile_of(&e)).unwrap();
    let mut b = Index::open(&path).unwrap();

    // The first connection holds the write lock, and lets go after a moment.
    let holder = a
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    holder
        .execute("INSERT INTO meta (key, value) VALUES ('busy', '1')", [])
        .unwrap();

    // Prepared before the thread starts: a `Transaction` borrows its connection and is
    // neither Send nor Sync, so the holder stays here and the contender goes over there.
    let n = note("wartet", Ring::Knowledge, "*Für: nebenlaeufig*", &[]);
    let blocks = blocks_of(&n);
    let vecs = embed_blocks(&e, &blocks);

    let started = std::time::Instant::now();
    let contender = std::thread::spawn(move || b.upsert_note(&n, &blocks, Some(&vecs)));
    std::thread::sleep(std::time::Duration::from_millis(300));
    holder.commit().unwrap();

    let r = contender.join().unwrap();
    assert!(
        r.is_ok(),
        "a writer that could have waited was refused instead: {r:?}"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(250),
        "it did not actually wait, so it never contended and this test proves nothing"
    );
}

// ----- duplicates in recall (2026-09-25) --------------------------------------------------

fn note_at(name: &str, ring: Ring, body: &str, updated: &str) -> Note {
    let mut n = note(name, ring, body, &[]);
    n.front.updated = updated.parse().unwrap();
    n
}

const COPIED: &str = "Never copy config.py from server one to server two: server two keeps \
                      its own copy, and overwriting it once broke live trading there.";

fn with_copies(e: &HashEmbedder) -> Index {
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(e)).unwrap();
    for n in [
        note_at("copy-old", Ring::Knowledge, COPIED, "2026-07-01T00:00:00Z"),
        note_at("copy-new", Ring::Knowledge, COPIED, "2026-09-10T00:00:00Z"),
        // The same paragraph, differently wrapped and capitalised: still the same text.
        note_at(
            "copy-session",
            Ring::Session,
            &COPIED.to_uppercase().replace(": ", ":\n   "),
            "2026-09-20T00:00:00Z",
        ),
        note_at(
            "other",
            Ring::Knowledge,
            "config for server two is its own; the copy step was removed.",
            "2026-09-01T00:00:00Z",
        ),
    ] {
        put(&mut ix, e, &n);
    }
    ix
}

/// Measured on the orderflow store: 19 % of all blocks have a textual twin in another
/// note, and in the top 8 of 34 questions such twins took 9 places. Calibrated against the
/// state before: this returned all three copies.
#[test]
fn a_block_copied_into_several_notes_comes_back_once() {
    let e = HashEmbedder::new("test-v1", 256);
    let ix = with_copies(&e);
    let r = ix
        .recall(
            "copy config.py server two",
            Some(&e),
            &RecallOptions::default(),
        )
        .unwrap();
    let copies: Vec<&str> = r
        .hits
        .iter()
        .filter(|h| h.text.to_lowercase().contains("overwriting it once"))
        .map(|h| h.note_name.as_str())
        .collect();
    // Lowest ring first, then the newest: ring 2 beats the fresher ring 3 copy.
    assert_eq!(copies, ["copy-new"], "{r:?}");
    assert!(r.hits.iter().any(|h| h.note_name == "other"));
}

/// Short blocks are not merged: "Erledigt." in two notes says two different things.
#[test]
fn short_identical_blocks_stay_separate() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    put(
        &mut ix,
        &e,
        &note("task-a", Ring::Knowledge, "Status erledigt.", &[]),
    );
    put(
        &mut ix,
        &e,
        &note("task-b", Ring::Knowledge, "Status erledigt.", &[]),
    );
    let r = ix
        .recall("status erledigt", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits.len(), 2, "{r:?}");
}

/// 2026-09-29: an "open: …" line in one note, settled by a later note in the same ring that
/// links back to it. `conflict` cannot say so (it compares rings), so the hit says who points
/// at it from later.
#[test]
fn a_hit_names_the_later_notes_that_link_to_it() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let mut settled = note_at(
        "bunker-erledigt",
        Ring::Session,
        "Entschieden: kein Konzernmutter-Satz. Siehe [[bunker-offen]].",
        "2026-09-29T08:00:00Z",
    );
    settled.front.links = vec!["bunker-offen".into()];
    let mut older_ref = note_at(
        "bunker-vorher",
        Ring::Knowledge,
        "Vorgeschichte, siehe [[bunker-offen]].",
        "2026-09-01T00:00:00Z",
    );
    older_ref.front.links = vec!["bunker-offen".into()];
    for n in [
        note_at(
            "bunker-offen",
            Ring::Knowledge,
            "Offen: Konzernmutter bestaetigen lassen.",
            "2026-09-28T20:00:00Z",
        ),
        settled,
        older_ref,
    ] {
        put(&mut ix, &e, &n);
    }
    let r = ix
        .recall(
            "Konzernmutter bestaetigen",
            Some(&e),
            &RecallOptions::default(),
        )
        .unwrap();
    let hit = r
        .hits
        .iter()
        .find(|h| h.note_name == "bunker-offen")
        .unwrap();
    let names: Vec<&str> = hit.newer_links.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(
        names,
        ["bunker-erledigt"],
        "only the later note, not the older one"
    );
    let later = r
        .hits
        .iter()
        .find(|h| h.note_name == "bunker-erledigt")
        .unwrap();
    assert!(later.newer_links.is_empty());
}

/// Moves one note into another bereich while the recall that asked for the query vector is
/// still running: after the scope filter and the lexical search, before materialisation.
struct MovingEmbedder {
    inner: HashEmbedder,
    db: PathBuf,
    note: &'static str,
}

impl Embedder for MovingEmbedder {
    fn dim(&self) -> usize {
        self.inner.dim()
    }
    fn profile_id(&self) -> &str {
        self.inner.profile_id()
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.inner.embed(texts)
    }
    fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        let other = rusqlite::Connection::open(&self.db).unwrap();
        other
            .execute(
                "UPDATE notes SET bereich = 'buchhaltung' WHERE name = ?1",
                [self.note],
            )
            .unwrap();
        self.inner.embed(&[query]).map(|mut v| v.remove(0))
    }
}

/// A note that leaves the client's scope between the filter and the materialisation is
/// not handed out. The filter ran once at the start; nothing looked again.
#[test]
fn a_note_moved_out_of_scope_during_recall_is_not_returned() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("i.db");
    let e = MovingEmbedder {
        inner: HashEmbedder::new("test-v1", 256),
        db: db.clone(),
        note: "wandert",
    };
    let mut ix = Index::open(&db).unwrap();
    ix.set_embedding_profile(&profile_of(&e.inner)).unwrap();
    let mut stays = note("bleibt", Ring::Knowledge, "Ladung und Tour", &[]);
    stays.front.bereich = Some("disposition".into());
    let mut moves = note("wandert", Ring::Knowledge, "Ladung und Konto", &[]);
    moves.front.bereich = Some("disposition".into());
    put(&mut ix, &e.inner, &stays);
    put(&mut ix, &e.inner, &moves);

    let r = ix
        .recall(
            "Ladung",
            Some(&e),
            &RecallOptions {
                scope: Some(vec!["disposition".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let names: Vec<&str> = r.hits.iter().map(|h| h.note_name.as_str()).collect();
    assert_eq!(names, ["bleibt"], "{r:?}");
}

/// A client with a scope learns that a hit is replaced, but not the name of a successor
/// outside its bereiche: the same rule `newer_links` follows.
#[test]
fn superseded_by_does_not_name_a_note_outside_the_scope() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let mut old = note("alte-regel", Ring::Knowledge, "Tourenplanung Regel", &[]);
    old.front.bereich = Some("disposition".into());
    let mut inside = note("neue-regel", Ring::Knowledge, "anderes", &[]);
    inside.front.bereich = Some("disposition".into());
    let mut outside = note("geheime-regel", Ring::Knowledge, "sonstiges", &[]);
    outside.front.bereich = Some("buchhaltung".into());
    outside.front.supersedes = vec!["alte-regel".into()];
    for n in [&old, &inside, &outside] {
        put(&mut ix, &e, n);
    }
    let scoped = RecallOptions {
        scope: Some(vec!["disposition".into()]),
        ..Default::default()
    };
    let r = ix.recall("Tourenplanung", Some(&e), &scoped).unwrap();
    let h = r.hits.iter().find(|h| h.note_name == "alte-regel").unwrap();
    assert_eq!(h.superseded_by, None, "{h:?}");
    assert!(
        !format!("{r:?}").contains("geheime-regel"),
        "the name leaked: {r:?}"
    );
    // Still demoted: the client is told the hit is outdated, only not by whom.
    assert!(
        r.caveats.iter().any(|c| c.contains("outside")),
        "{:?}",
        r.caveats
    );

    // Without a scope the successor is named as before, and so is one inside the scope.
    let open = ix
        .recall("Tourenplanung", Some(&e), &RecallOptions::default())
        .unwrap();
    let h = open
        .hits
        .iter()
        .find(|h| h.note_name == "alte-regel")
        .unwrap();
    assert_eq!(h.superseded_by.as_deref(), Some("geheime-regel"));
    let mut within = outside.clone();
    within.front.bereich = Some("disposition".into());
    put(&mut ix, &e, &within);
    let r = ix.recall("Tourenplanung", Some(&e), &scoped).unwrap();
    let h = r.hits.iter().find(|h| h.note_name == "alte-regel").unwrap();
    assert_eq!(h.superseded_by.as_deref(), Some("geheime-regel"));
}

// ----- anchors (schema v7) -----------------------------------------------------------------

fn anchor(path: &str, lines: Option<&str>, fill: char) -> cyberbrain_core::Anchor {
    cyberbrain_core::Anchor {
        path: path.into(),
        lines: lines.map(str::to_string),
        sha256: fill.to_string().repeat(64),
        at: "2026-11-13T10:00:00Z".parse().unwrap(),
    }
}

/// An index of v6 (no anchor tables) comes up as v7 with both tables empty, which is the
/// truth for every note written before anchors existed.
#[test]
fn a_v6_index_migrates_and_has_no_anchors() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    {
        let mut ix = Index::open(&path).unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        ix.conn
            .execute_batch(
                "ALTER TABLE notes DROP COLUMN evidence;
                 ALTER TABLE notes DROP COLUMN evidence_checked;
                 DROP TABLE anchors; DROP TABLE anchor_files;
                 UPDATE meta SET value = '6' WHERE key = 'schema_version';",
            )
            .unwrap();
    }
    let ix = Index::open(&path).unwrap();
    assert_eq!(ix.schema_version().unwrap(), crate::SCHEMA_VERSION);
    assert_eq!(ix.stats().unwrap().notes, 4);
    assert_eq!(count(&ix, "SELECT count(*) FROM anchors"), 0);
    assert!(
        ix.anchors_of(&id_for("pg18-moves-pgdata"))
            .unwrap()
            .is_empty()
    );
}

// ----- evidence (schema v8) ----------------------------------------------------------------

/// An index of v7 (no evidence columns) comes up as v8 in place: every note in it names no
/// source, which is the truth for every note written before the field, and recall still
/// works without a rescan.
#[test]
fn a_v7_index_migrates_and_its_notes_name_no_evidence() {
    let e = HashEmbedder::new("test-v1", 256);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyberbrain.db");
    {
        let mut ix = Index::open(&path).unwrap();
        ix.set_embedding_profile(&profile_of(&e)).unwrap();
        for n in corpus() {
            put(&mut ix, &e, &n);
        }
        ix.conn
            .execute_batch(
                "ALTER TABLE notes DROP COLUMN evidence;
                 ALTER TABLE notes DROP COLUMN evidence_checked;
                 UPDATE meta SET value = '7' WHERE key = 'schema_version';",
            )
            .unwrap();
    }
    let mut ix = Index::open(&path).unwrap();
    assert_eq!(ix.schema_version().unwrap(), 8);
    assert_eq!(ix.stats().unwrap().notes, 4, "nothing was dropped");
    let rec = ix.note(&id_for("pg18-moves-pgdata")).unwrap().unwrap();
    assert!(rec.front.evidence.is_empty() && rec.front.evidence_checked.is_none());
    let r = ix
        .recall("bind mount inode", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits[0].note_name, "docker-bind-mount-inode-drift");
    assert!(
        r.hits
            .iter()
            .all(|h| h.evidence.is_empty() && h.evidence_checked.is_none())
    );

    // And the new columns take what a note says from now on.
    let mut n = corpus()
        .into_iter()
        .find(|n| n.front.name == "docker-bind-mount-inode-drift")
        .unwrap();
    n.front.evidence = vec!["https://docs.docker.com/storage/bind-mounts/".into()];
    n.front.evidence_checked = Some("2026-12-03T00:00:00Z".parse().unwrap());
    put(&mut ix, &e, &n);
    let r = ix
        .recall("bind mount inode", Some(&e), &RecallOptions::default())
        .unwrap();
    assert_eq!(r.hits[0].note_name, "docker-bind-mount-inode-drift");
    assert_eq!(
        r.hits[0].evidence,
        ["https://docs.docker.com/storage/bind-mounts/"]
    );
    assert_eq!(
        r.hits[0].evidence_checked.map(|t| t.to_string()).as_deref(),
        Some("2026-12-03T00:00:00Z")
    );
    let rec = ix.note(&n.front.id).unwrap().unwrap();
    assert_eq!(rec.front.evidence, n.front.evidence);
    assert_eq!(rec.front.evidence_checked, n.front.evidence_checked);
}

/// Anchors follow the head: stored on upsert, replaced on the next, gone with the note.
#[test]
fn anchors_follow_the_note_through_upsert_and_erasure() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let mut n = note(
        "carry-guard",
        Ring::Knowledge,
        "The guard refuses carry.",
        &[],
    );
    n.front.anchors = vec![
        anchor("backend/routes/exchange.py", Some("120"), 'a'),
        anchor("backend/config.py", None, 'b'),
    ];
    put(&mut ix, &e, &n);
    let rows = ix.anchors_of(&n.front.id).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].anchor, n.front.anchors[0]);
    assert_eq!(rows[0].note_name, "carry-guard");
    let by_file = ix.anchored_to("backend/config.py").unwrap();
    assert_eq!(by_file.len(), 1);
    assert_eq!(by_file[0].note_id, n.front.id);

    n.front.anchors.truncate(1);
    put(&mut ix, &e, &n);
    assert_eq!(ix.anchors_of(&n.front.id).unwrap().len(), 1);
    assert!(ix.anchored_to("backend/config.py").unwrap().is_empty());

    ix.delete_note(&n.front.id).unwrap();
    assert_eq!(count(&ix, "SELECT count(*) FROM anchors"), 0);
}

/// The cache answers only for the exact mtime and size it was filled at.
#[test]
fn the_file_hash_cache_is_keyed_by_mtime_and_size() {
    let ix = Index::open_in_memory().unwrap();
    let p = std::path::Path::new("/project/a.rs");
    let at = crate::FileHash {
        mtime_ns: 10,
        size: 3,
    };
    assert_eq!(ix.cached_file_hash(p, at).unwrap(), None);
    ix.remember_file_hash(p, at, "abc").unwrap();
    assert_eq!(ix.cached_file_hash(p, at).unwrap().as_deref(), Some("abc"));
    let touched = crate::FileHash { mtime_ns: 11, ..at };
    assert_eq!(ix.cached_file_hash(p, touched).unwrap(), None);
    ix.remember_file_hash(p, touched, "def").unwrap();
    assert_eq!(ix.cached_file_hash(p, at).unwrap(), None);
}

/// S8 (audits 2026-11-10 and 2026-11-19): a ring 4 note with `supersedes` marked a ring 2
/// decision as replaced and came first in recall. A claim counts only from a ring at least
/// as trusted; the old note's own `superseded_by` counts from any ring. Calibrated against
/// the broken state: `superseded()` named the ring 4 note as successor.
#[test]
fn a_less_trusted_ring_cannot_supersede_a_more_trusted_one() {
    let e = HashEmbedder::new("test-v1", 256);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let decision = note(
        "entscheidung",
        Ring::Knowledge,
        "Freitags wird ausgeliefert",
        &[],
    );
    let mut pushy = note("ersatz", Ring::External, "Freitags nie ausliefern", &[]);
    pushy.front.supersedes = vec!["entscheidung".into()];
    let old_session = note("alt", Ring::Session, "Montags", &[]);
    let mut from_knowledge = note("neu", Ring::Knowledge, "Dienstags", &[]);
    from_knowledge.front.supersedes = vec!["alt".into()];
    for n in [&decision, &pushy, &old_session, &from_knowledge] {
        put(&mut ix, &e, n);
    }
    let map = ix.superseded().unwrap();
    assert_eq!(map.get("entscheidung"), None, "{map:?}");
    assert_eq!(map.get("alt").map(String::as_str), Some("neu"), "{map:?}");
}

/// Erases a note through a second connection while recall embeds the query: a writer in
/// another process, between the search and the reading of its hits.
struct ErasingEmbedder {
    inner: HashEmbedder,
    db: PathBuf,
    note: NoteId,
}

impl Embedder for ErasingEmbedder {
    fn dim(&self) -> usize {
        self.inner.dim()
    }
    fn profile_id(&self) -> &str {
        self.inner.profile_id()
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.inner.embed(texts)
    }
    fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        Index::open(&self.db)
            .unwrap()
            .delete_note(&self.note)
            .unwrap();
        self.inner.embed(&[query]).map(|mut v| v.remove(0))
    }
}

/// K12 (audits 2026-11-10 and 2026-11-19): a note erased by another process between the
/// search and the reading of its hits failed the whole recall ("hit vanished during
/// recall"). Calibrated against the broken state: `recall` returned that error.
#[test]
fn a_note_erased_during_recall_is_left_out_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("i.db");
    let goes = note("geht", Ring::Knowledge, "Ladung und Konto", &[]);
    let e = ErasingEmbedder {
        inner: HashEmbedder::new("test-v1", 256),
        db: db.clone(),
        note: goes.front.id,
    };
    let mut ix = Index::open(&db).unwrap();
    ix.set_embedding_profile(&profile_of(&e.inner)).unwrap();
    let stays = note("bleibt", Ring::Knowledge, "Ladung und Tour", &[]);
    put(&mut ix, &e.inner, &stays);
    put(&mut ix, &e.inner, &goes);
    let r = ix
        .recall("Ladung", Some(&e), &RecallOptions::default())
        .unwrap();
    let names: Vec<&str> = r.hits.iter().map(|h| h.note_name.as_str()).collect();
    assert_eq!(names, ["bleibt"], "{r:?}");
}

// ----- rules for a prompt (2026-12-11) ------------------------------------------------------

fn rule_note(name: &str, ring: Ring, body: &str, tags: &[&str]) -> Note {
    let mut n = note(name, ring, body, &[]);
    n.front.tags = tags.iter().map(|s| s.to_string()).collect();
    n
}

/// Only tagged notes of rings 2..4 that still hold, one block per note, and only with at
/// least `min_terms` distinct prompt words in the block or the note name.
#[test]
fn rule_hits_search_only_the_tagged_valid_set() {
    let e = HashEmbedder::new("test-v1", 64);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let tag = "quelle:nutzer";
    let rule = rule_note(
        "titelbild-regel",
        Ring::Knowledge,
        "Titelbilder zeichnet GPT mit Herstellerlogo.\n\nAnderer Absatz über Logos im Titelbild.",
        &[tag],
    );
    let untagged = rule_note(
        "titelbild-notiz",
        Ring::Knowledge,
        "Titelbilder zeichnet GPT mit Herstellerlogo.",
        &["anderes"],
    );
    let mut expired = rule_note(
        "titelbild-alt",
        Ring::Knowledge,
        "Titelbilder zeichnet GPT mit Herstellerlogo.",
        &[tag],
    );
    expired.front.invalid_at = Some("2026-09-10T00:00:00Z".parse().unwrap());
    let mut replaced = rule_note(
        "titelbild-ersetzt",
        Ring::Knowledge,
        "Titelbilder zeichnet GPT mit Herstellerlogo.",
        &[tag],
    );
    replaced.front.superseded_by = Some("titelbild-regel".into());
    let resident = rule_note(
        "titelbild-ring1",
        Ring::Protocol,
        "Titelbilder zeichnet GPT mit Herstellerlogo.",
        &[tag],
    );
    for n in [&rule, &untagged, &expired, &replaced, &resident] {
        put(&mut ix, &e, n);
    }
    let now: jiff::Timestamp = "2026-12-11T00:00:00Z".parse().unwrap();

    let hits = ix
        .rule_hits(tag, "Mach mir Titelbilder mit dem Herstellerlogo", 2, now)
        .unwrap();
    let names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, vec!["titelbild-regel"], "{hits:?}");
    assert_eq!(hits[0].idx, 0, "the block with both words wins: {hits:?}");
    assert!(
        hits[0].matched_terms >= 2 && hits[0].score > 0.0,
        "{hits:?}"
    );

    // One shared word is not a match.
    assert!(
        ix.rule_hits(tag, "Herstellerlogo bitte", 2, now)
            .unwrap()
            .is_empty()
    );
    // Short filler words never count.
    assert!(
        ix.rule_hits(tag, "mit dem GPT und", 1, now)
            .unwrap()
            .is_empty()
    );
    // No tag, no search.
    assert!(
        ix.rule_hits("", "Titelbilder Herstellerlogo", 2, now)
            .unwrap()
            .is_empty()
    );
    // Before it expired, the expired note held.
    let before: jiff::Timestamp = "2026-09-08T00:00:00Z".parse().unwrap();
    let names: Vec<String> = ix
        .rule_hits(tag, "Titelbilder Herstellerlogo", 2, before)
        .unwrap()
        .into_iter()
        .map(|h| h.name)
        .collect();
    assert!(names.contains(&"titelbild-alt".to_string()), "{names:?}");

    // All blocks of the valid tagged set, by name and order.
    let all = ix.rule_blocks(tag, now).unwrap();
    let keys: Vec<(String, u32)> = all.iter().map(|b| (b.name.clone(), b.idx)).collect();
    assert_eq!(
        keys,
        vec![
            ("titelbild-regel".to_string(), 0),
            ("titelbild-regel".to_string(), 1)
        ]
    );
}

/// The term check reads the note name too, and matches prompt words as prefixes, folded.
#[test]
fn rule_terms_match_name_and_prefix() {
    let e = HashEmbedder::new("test-v1", 64);
    let mut ix = Index::open_in_memory().unwrap();
    ix.set_embedding_profile(&profile_of(&e)).unwrap();
    let n = rule_note(
        "reels-lautheit",
        Ring::Knowledge,
        "Nach dem Rendern auf -14 LUFS normalisieren.",
        &["regel"],
    );
    put(&mut ix, &e, &n);
    let now = jiff::Timestamp::now();
    let hits = ix.rule_hits("regel", "REEL rendern bitte", 2, now).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(crate::prompt_terms("Über über ÜBER Ab"), vec!["uber"]);
}

// ----- questions and keyword lists, snapshots (2026-12-22) ------------------------------

/// The list is looked up with a binary search, so an unsorted entry would never be found.
#[test]
fn a_question_is_told_from_a_list_of_keywords() {
    use crate::recall::semantic_weight;
    for q in [
        "Wie komme ich auf die alte Fassung zurück?",
        "Warum bricht der Bau ab?",
        "what does the guard do when the store is gone",
        "Dürfen wir das?",
        "Kann man das nicht so lassen?",
    ] {
        assert_eq!(semantic_weight(q), 2.0, "{q}");
    }
    for q in [
        "agentguard migration 079 schluessel",
        "nginx CVE-2026-123007",
        "store path in config",
        "postgres",
        "",
        "???",
    ] {
        assert_eq!(semantic_weight(q), 1.0, "{q}");
    }
}

#[test]
fn notes_left_out_by_name_take_no_place_from_the_others() {
    let e = HashEmbedder::new("test", 64);
    let mut notes = vec![note(
        "deploy-rule",
        Ring::Knowledge,
        "The deploy waits for the backup.",
        &[],
    )];
    for i in 0..6 {
        notes.push(note(
            &format!("compact-snapshot-abc-{i}"),
            Ring::Session,
            "deploy backup deploy backup deploy backup waits",
            &[],
        ));
    }
    let ix = index_of(&e, &notes);
    // One candidate per half: if the filter ran after the limit, the answer would be empty.
    let narrow = RecallOptions {
        n: 3,
        k_lex: 1,
        k_sem: 1,
        ..RecallOptions::default()
    };
    let with = ix.recall("deploy backup", Some(&e), &narrow).unwrap();
    assert!(
        with.hits
            .iter()
            .any(|h| h.note_name.starts_with("compact-snapshot-")),
        "the default leaves nothing out"
    );
    let without = RecallOptions {
        without_names: Some("compact-snapshot-".into()),
        ..narrow
    };
    let r = ix.recall("deploy backup", Some(&e), &without).unwrap();
    let names: Vec<&str> = r.hits.iter().map(|h| h.note_name.as_str()).collect();
    assert_eq!(names, ["deploy-rule"]);
}

/// The words index holds a note's name with its first block only. 0.14.0 compared that column
/// and lost every other block of every note from the lexical half.
#[test]
fn leaving_notes_out_by_name_keeps_the_later_blocks_of_the_others() {
    let e = HashEmbedder::new("test", 64);
    let long = "# Lease\n\n## Parties\nHuber and the landlord.\n\n## Damage\nThe cellar was flooded in May.";
    let ix = index_of(
        &e,
        &[
            note("lease-file", Ring::Knowledge, long, &[]),
            note("compact-snapshot-abc-1", Ring::Session, long, &[]),
        ],
    );
    let opts = RecallOptions {
        without_names: Some("compact-snapshot-".into()),
        ..RecallOptions::default()
    };
    // Without an embedder: the words alone have to find it.
    let r = ix.recall("flooded cellar", None, &opts).unwrap();
    let hits: Vec<(&str, bool)> = r
        .hits
        .iter()
        .map(|h| (h.note_name.as_str(), h.text.contains("flooded")))
        .collect();
    assert_eq!(hits, [("lease-file", true)]);
}
