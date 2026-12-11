//! Rules the user gave, found for a prompt (2026-12-11).
//!
//! Recall searches the whole store and fuses lexical with semantic ranks; a prompt hook may
//! not load the embedder (SPEC §6.5), and a lexical-only recall over thousands of notes would
//! put unasked-for hits into every prompt. This module searches something much smaller: only
//! the notes that carry one tag, a set somebody marked on purpose as "what the user said".
//! Within it a block counts only when at least `min_terms` distinct words of the prompt occur
//! in it, so a shared filler word is not a match.
//!
//! Validity is judged as recall judges it: a note whose `invalid_at` has passed, whose
//! `valid_from` lies ahead, or that another note replaces (`superseded_by` on it, or a
//! successor's `supersedes`, both as [`Index::superseded_at`] reads them) is left out. Rings 0 and 1 are left
//! out too: they are injected whole already.

use crate::recall::fts_query;
use crate::{Index, SqlResultExt};
use cyberbrain_core::{Result, Ring};
use std::collections::{HashMap, HashSet};

/// Prompt words shorter than this do not count towards `min_terms` and are not searched.
const MIN_TERM_CHARS: usize = 4;
/// Distinct prompt words searched at most; the rest of a long prompt is ignored.
const MAX_TERMS: usize = 32;
/// FTS rows read at most. The tagged set is small; this only bounds a pathological one.
const MAX_ROWS: usize = 500;

/// One block of a rule note.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleBlock {
    pub name: String,
    pub ring: Ring,
    pub citation: String,
    pub idx: u32,
    pub text: String,
    pub tokens: usize,
    /// BM25, sign flipped so that higher is better. 0 for [`Index::rule_blocks`].
    pub score: f64,
    /// Distinct prompt words found in the block or the note name. 0 for
    /// [`Index::rule_blocks`].
    pub matched_terms: usize,
}

/// Lowercased, with the diacritics FTS5's `remove_diacritics` drops most often in German
/// and French text folded the same way, so the term check agrees with what FTS matched.
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ä' | 'à' | 'á' | 'â' => 'a',
            'ö' | 'ò' | 'ó' | 'ô' => 'o',
            'ü' | 'ù' | 'ú' | 'û' => 'u',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty())
}

/// The distinct prompt words that count: four characters or more, folded, first
/// [`MAX_TERMS`] in prompt order.
pub fn prompt_terms(prompt: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in words(prompt) {
        if w.chars().count() < MIN_TERM_CHARS {
            continue;
        }
        let f = fold(w);
        if seen.insert(f.clone()) {
            out.push(f);
            if out.len() == MAX_TERMS {
                break;
            }
        }
    }
    out
}

/// How many of `terms` are a prefix of some word in `text` or `name`.
fn matched(terms: &[String], text: &str, name: &str) -> usize {
    let have: HashSet<String> = words(text).chain(words(name)).map(fold).collect();
    terms
        .iter()
        .filter(|t| have.iter().any(|w| w.starts_with(t.as_str())))
        .count()
}

struct Row {
    block: RuleBlock,
    valid_from: Option<String>,
    invalid_at: Option<String>,
}

impl Index {
    /// For each note tagged `tag` (rings 2..4, valid at `at`), its best block for `prompt`:
    /// lexical (FTS5 BM25 over the prompt's words as [`fts_query`] builds them), and only
    /// when at least `min_terms` distinct prompt words occur in the block or the note name.
    /// Best first. Empty for an empty tag or a prompt without a word of four characters.
    pub fn rule_hits(
        &self,
        tag: &str,
        prompt: &str,
        min_terms: usize,
        at: jiff::Timestamp,
    ) -> Result<Vec<RuleBlock>> {
        if tag.is_empty() {
            return Ok(Vec::new());
        }
        let terms = prompt_terms(prompt);
        if terms.len() < min_terms.max(1) {
            return Ok(Vec::new());
        }
        let Some(q) = fts_query(&terms.join(" ")) else {
            return Ok(Vec::new());
        };
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT n.name, n.ring, b.citation, b.idx, b.text, b.token_count, f.rank, \
                 n.valid_from, n.invalid_at \
                 FROM blocks_fts f JOIN blocks b ON b.id = f.rowid JOIN notes n ON n.id = b.note_id \
                 WHERE f.blocks_fts MATCH ?1 AND n.ring >= 2 \
                 AND EXISTS (SELECT 1 FROM json_each(n.tags) t WHERE t.value = ?2) \
                 ORDER BY f.rank, b.citation LIMIT ?3",
            )
            .ix()?;
        let rows = stmt
            .query_map(rusqlite::params![q, tag, MAX_ROWS as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, f64>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })
            .ix()?;
        let mut found = Vec::new();
        for r in rows {
            let (name, ring, citation, idx, text, tokens, rank, from, until) = r.ix()?;
            let n = matched(&terms, &text, &name);
            if n < min_terms {
                continue;
            }
            found.push(Row {
                block: RuleBlock {
                    name,
                    ring: Ring::try_from(ring as u8)?,
                    citation,
                    idx: idx as u32,
                    text,
                    tokens: tokens.max(0) as usize,
                    score: -rank,
                    matched_terms: n,
                },
                valid_from: from,
                invalid_at: until,
            });
        }
        let mut out = Vec::new();
        let mut taken = HashSet::new();
        for b in self.still_valid(found, at)? {
            // Rows come best first, so the first block of a note is its best.
            if taken.insert(b.name.clone()) {
                out.push(b);
            }
        }
        Ok(out)
    }

    /// Every block of every note tagged `tag` (rings 2..4, valid at `at`), by note name and
    /// block order. For a subagent's start, where there is no prompt to match.
    pub fn rule_blocks(&self, tag: &str, at: jiff::Timestamp) -> Result<Vec<RuleBlock>> {
        if tag.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT n.name, n.ring, b.citation, b.idx, b.text, b.token_count, \
                 n.valid_from, n.invalid_at \
                 FROM notes n JOIN blocks b ON b.note_id = n.id \
                 WHERE n.ring >= 2 \
                 AND EXISTS (SELECT 1 FROM json_each(n.tags) t WHERE t.value = ?1) \
                 ORDER BY n.name, b.idx",
            )
            .ix()?;
        let rows = stmt
            .query_map([tag], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })
            .ix()?;
        let mut found = Vec::new();
        for r in rows {
            let (name, ring, citation, idx, text, tokens, from, until) = r.ix()?;
            found.push(Row {
                block: RuleBlock {
                    name,
                    ring: Ring::try_from(ring as u8)?,
                    citation,
                    idx: idx as u32,
                    text,
                    tokens: tokens.max(0) as usize,
                    score: 0.0,
                    matched_terms: 0,
                },
                valid_from: from,
                invalid_at: until,
            });
        }
        self.still_valid(found, at)
    }

    /// The blocks whose note holds at `at`, in the order given.
    fn still_valid(&self, rows: Vec<Row>, at: jiff::Timestamp) -> Result<Vec<RuleBlock>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let moment =
            |s: &Option<String>| s.as_deref().and_then(|s| s.parse::<jiff::Timestamp>().ok());
        let replaced: HashMap<String, String> = self.superseded_at(at)?;
        Ok(rows
            .into_iter()
            .filter(|r| {
                !replaced.contains_key(&r.block.name)
                    && moment(&r.invalid_at).is_none_or(|t| t > at)
                    && moment(&r.valid_from).is_none_or(|t| t <= at)
            })
            .map(|r| r.block)
            .collect())
    }
}
