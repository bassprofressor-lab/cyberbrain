//! "Same topic, neither replaces the other" on recall (2026-12-04).
//!
//! Why: recall ranks a replaced note below its successor only when somebody said so
//! (`supersedes`, `superseded_by`, `invalidate --by`), and in the orderflow store 18 of
//! 3,399 notes did. Two versions of one fact then rank side by side and read as two
//! independent confirmations. The model check (`find_conflicts`) that could catch it runs
//! only across rings and, on a CPU host, almost never inside its budget.
//!
//! This mark needs no model: it compares the stored vectors of the hits already found.
//! Calibrated on 25 everyday questions against the orderflow store (1,115 hit pairs of
//! different notes): median cosine 0.590, p99 0.843, max 0.918; at 0.85, 8 pairs in 6 of 25
//! questions, every one a real pair of versions (0.6.1/0.6.2/0.6.3 of one release, "prepared"
//! next to "live", two handoffs of one list) and none of them linked. So: 0.85, at most two
//! per recall, only among the first ten hits.
//!
//! What it does not claim: that the two disagree, or which is right. It names both and the
//! command that records a replacement, if one is.

use super::*;
use cyberbrain_core::{Hit, SameTopic};
use std::collections::HashMap;

/// From the calibration above.
pub const SAME_TOPIC_MIN_COSINE: f32 = 0.85;
/// More than two would be noise on a line meant to be read.
pub const SAME_TOPIC_MAX: usize = 2;
/// Hits below this are rarely read; comparing them costs vector reads for nothing.
pub const SAME_TOPIC_FIRST_HITS: usize = 10;

impl App {
    /// The same-topic pairs among `hits`. Never fails a recall: an index that cannot be read
    /// here leaves the list empty, which only means no pair was named.
    pub(crate) fn same_topic(&self, hits: &[Hit]) -> Vec<SameTopic> {
        let head = &hits[..hits.len().min(SAME_TOPIC_FIRST_HITS)];
        if head.len() < 2 {
            return Vec::new();
        }
        let cits: Vec<&str> = head.iter().map(|h| h.citation.as_str()).collect();
        let vectors = match lock_index(&self.index) {
            Ok(ix) => ix.unit_vectors(&cits).unwrap_or_default(),
            Err(_) => return Vec::new(),
        };
        same_topic_pairs(head, &vectors, SAME_TOPIC_MIN_COSINE, SAME_TOPIC_MAX)
    }
}

/// Whether two hits are worth comparing: from different notes, both still holding, and
/// neither linking to the other (that relation is shown as "newer notes link here").
pub(super) fn comparable(a: &Hit, b: &Hit) -> bool {
    let open = |h: &Hit| h.superseded_by.is_none() && h.invalid_at.is_none();
    let linked = a.newer_links.iter().any(|l| l.name == b.note_name)
        || b.newer_links.iter().any(|l| l.name == a.note_name);
    a.note_id != b.note_id && open(a) && open(b) && !linked
}

/// Older by `updated`; without dates, the lower-ranked one, which is `b`, counts as older.
pub(super) fn first_is_older(a: &Hit, b: &Hit) -> bool {
    matches!((a.updated, b.updated), (Some(x), Some(y)) if x <= y)
}

/// The pure part, for tests: pairs of hits from different notes whose unit vectors score at
/// least `min`, best first, at most `max`, one per pair of notes. Left out: a hit already
/// marked replaced or no longer valid (the reader is told so on its line), and a pair where
/// one note links to the other (the relation is shown as "newer notes link here").
pub fn same_topic_pairs(
    hits: &[Hit],
    vectors: &HashMap<String, Vec<f32>>,
    min: f32,
    max: usize,
) -> Vec<SameTopic> {
    let mut best: HashMap<(NoteId, NoteId), (f32, usize, usize)> = HashMap::new();
    for i in 0..hits.len() {
        for j in i + 1..hits.len() {
            let (a, b) = (&hits[i], &hits[j]);
            if !comparable(a, b) {
                continue;
            }
            let (Some(va), Some(vb)) = (vectors.get(&a.citation), vectors.get(&b.citation)) else {
                continue;
            };
            if va.len() != vb.len() {
                continue;
            }
            let c = cyberbrain_index::vectors::dot(va, vb);
            if c.is_nan() || c < min {
                continue;
            }
            let key = if a.note_id < b.note_id {
                (a.note_id, b.note_id)
            } else {
                (b.note_id, a.note_id)
            };
            let e = best.entry(key).or_insert((c, i, j));
            if c > e.0 {
                *e = (c, i, j);
            }
        }
    }
    let mut pairs: Vec<(f32, usize, usize)> = best.into_values().collect();
    pairs.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
    pairs.truncate(max);
    pairs
        .into_iter()
        .map(|(c, i, j)| {
            let (a, b) = (&hits[i], &hits[j]);
            let (old, new) = if first_is_older(a, b) { (a, b) } else { (b, a) };
            SameTopic {
                older: old.note_name.clone(),
                older_citation: old.citation.clone(),
                newer: new.note_name.clone(),
                newer_citation: new.citation.clone(),
                cosine: c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cyberbrain_core::NewerLink;

    fn hit(cit: &str, name: &str, id: NoteId, day: &str) -> Hit {
        Hit {
            citation: cit.into(),
            note_id: id,
            note_name: name.into(),
            ring: Ring::Knowledge,
            updated: Some(format!("{day}T00:00:00Z").parse().unwrap()),
            superseded_by: None,
            valid_from: None,
            invalid_at: None,
            newer_links: Vec::new(),
            untrusted: None,
            score: 1.0,
            text: String::new(),
            locator: None,
            code_changed: Vec::new(),
            signed_off: None,
            evidence: Vec::new(),
            evidence_checked: None,
        }
    }

    fn unit(v: &[f32]) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.iter().map(|x| x / n).collect()
    }

    fn vecs(pairs: &[(&str, &[f32])]) -> HashMap<String, Vec<f32>> {
        pairs
            .iter()
            .map(|(c, v)| (c.to_string(), unit(v)))
            .collect()
    }

    /// Two notes, nearly one vector, no link: named, the older first. Calibrated against the
    /// state before: there was no such list at all.
    #[test]
    fn near_identical_unlinked_notes_are_named_older_first() {
        let (x, y) = (NoteId::generate(), NoteId::generate());
        let hits = vec![
            hit("r2-a", "paket-live", x, "2026-12-03"),
            hit("r2-b", "paket-vorbereitet", y, "2026-12-01"),
        ];
        let v = vecs(&[("r2-a", &[1.0, 0.1, 0.0]), ("r2-b", &[1.0, 0.0, 0.1])]);
        let got = same_topic_pairs(&hits, &v, 0.85, 2);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].older, "paket-vorbereitet");
        assert_eq!(got[0].newer, "paket-live");
        assert!(got[0].cosine > 0.98);
    }

    /// Below the threshold, the same note twice, a replaced hit, an expired hit, a linked
    /// pair: none is named.
    #[test]
    fn related_or_dissimilar_hits_are_not_named() {
        let (x, y) = (NoteId::generate(), NoteId::generate());
        let near = vecs(&[("r2-a", &[1.0, 0.1]), ("r2-b", &[1.0, 0.12])]);
        let far = vecs(&[("r2-a", &[1.0, 0.0]), ("r2-b", &[0.3, 1.0])]);
        let base = || {
            vec![
                hit("r2-a", "a", x, "2026-12-03"),
                hit("r2-b", "b", y, "2026-12-01"),
            ]
        };
        assert!(
            same_topic_pairs(&base(), &far, 0.85, 2).is_empty(),
            "dissimilar"
        );
        assert_eq!(
            same_topic_pairs(&base(), &near, 0.85, 2).len(),
            1,
            "the control"
        );

        let mut same = base();
        same[1].note_id = x;
        assert!(
            same_topic_pairs(&same, &near, 0.85, 2).is_empty(),
            "one note"
        );

        let mut replaced = base();
        replaced[1].superseded_by = Some("a".into());
        assert!(
            same_topic_pairs(&replaced, &near, 0.85, 2).is_empty(),
            "replaced"
        );

        let mut expired = base();
        expired[0].invalid_at = Some("2026-12-02T00:00:00Z".parse().unwrap());
        assert!(
            same_topic_pairs(&expired, &near, 0.85, 2).is_empty(),
            "invalid"
        );

        let mut linked = base();
        linked[1].newer_links.push(NewerLink {
            name: "a".into(),
            ring: Ring::Knowledge,
            updated: "2026-12-03T00:00:00Z".parse().unwrap(),
        });
        assert!(
            same_topic_pairs(&linked, &near, 0.85, 2).is_empty(),
            "linked"
        );

        let mut no_vector = base();
        no_vector[1].citation = "r2-none".into();
        assert!(
            same_topic_pairs(&no_vector, &near, 0.85, 2).is_empty(),
            "no vector"
        );
    }

    /// Three versions of one note give three pairs; two are shown, the closest first, and
    /// two blocks of one pair of notes count once.
    #[test]
    fn at_most_max_pairs_best_first_one_per_note_pair() {
        let (x, y, z) = (NoteId::generate(), NoteId::generate(), NoteId::generate());
        let hits = vec![
            hit("r2-a", "v3", x, "2026-12-03"),
            hit("r2-b", "v2", y, "2026-12-02"),
            hit("r2-a2", "v3", x, "2026-12-03"),
            hit("r2-c", "v1", z, "2026-12-01"),
        ];
        let v = vecs(&[
            ("r2-a", &[1.0, 0.05, 0.0]),
            ("r2-a2", &[1.0, 0.06, 0.0]),
            ("r2-b", &[1.0, 0.0, 0.0]),
            ("r2-c", &[1.0, 0.0, 0.4]),
        ]);
        let got = same_topic_pairs(&hits, &v, 0.85, 2);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!((got[0].older.as_str(), got[0].newer.as_str()), ("v2", "v3"));
        assert!(got[0].cosine >= got[1].cosine);
        let names: Vec<_> = got
            .iter()
            .map(|p| (p.older.clone(), p.newer.clone()))
            .collect();
        let uniq: std::collections::HashSet<_> = names.iter().collect();
        assert_eq!(uniq.len(), names.len(), "one per note pair: {names:?}");
    }
}
