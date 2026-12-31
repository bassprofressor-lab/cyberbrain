//! "These two notes of one ring may contradict each other" on recall (2026-12-31).
//!
//! Why: across rings the lower one wins and the model check says so. Inside a ring there is no
//! winner, SPEC §11 asks for both to be reported, and nothing did: two notes, "payments from
//! 500 euros need Ms Berger's approval" and "payments no longer need approval", came back at
//! 100 % and 98 % without a word. The model could not have helped, since on a CPU host its
//! check almost never ends inside the budget.
//!
//! So this reads the wording of the hits already found, needs neither a model nor vectors, and
//! names a pair only when one sentence of each speaks of the same thing and
//!
//! - one denies what the other states ("need" / "no longer need"),
//! - one says on and the other off ("enabled" / "disabled"), or allowed and forbidden, or
//! - the same quantity has two values ("port 8000" / "port 8080").
//!
//! Measured on the orderflow store: a warning on 1 of 40 everyday questions, and on 6 of 400
//! lists of the ten nearest neighbours of a random block, the hardest case there is, drawn
//! after the rules were fixed. Of 18 contradicting pairs written afterwards it finds 16; the
//! two it misses replace a name by another name ("stored in Falkenstein" / "in Helsinki").
//!
//! What it does not claim: that they do contradict, or which is right. It misses whatever is
//! said in different words. It prints two short quotes, because an answer must not grow.

use super::*;
use cyberbrain_core::{Disagreement, Hit};
use std::collections::{BTreeSet, HashSet};

/// One line per recall is read; a list of them is skipped.
pub const DISAGREE_MAX: usize = 1;
/// The same cut as `same_topic`: hits further down are rarely read.
const FIRST_HITS: usize = 10;
/// Sentences looked at per hit, so a very long section costs a bounded amount.
const MAX_SENTENCES: usize = 60;
/// Longer than this it is a table row or a log line, and shares words with everything.
const MAX_WORDS: usize = 25;
/// Words after a denial, and before it, that it is taken to speak of.
const DENIAL_REACH: usize = 3;
/// More parts than this between commas, colons and brackets are a listing, not a statement.
const MAX_PARTS: usize = 4;
/// Characters of a sentence quoted.
const QUOTE: usize = 70;

/// Words that turn a statement round, German and English.
fn denies(w: &str) -> bool {
    matches!(
        w,
        "nicht"
            | "nie"
            | "niemals"
            | "nichts"
            | "weder"
            | "not"
            | "no"
            | "never"
            | "cannot"
            | "neither"
    ) || (w.starts_with("kein") && w.len() <= 7)
        || w.ends_with("n't")
}

/// Words that name one end of a pair of states: the axis, and which end.
fn state(w: &str) -> Option<(u8, bool)> {
    Some(match w {
        "aktiv" | "aktiviert" | "eingeschaltet" | "angeschaltet" | "enabled" | "active"
        | "activated" => (0, true),
        "inaktiv" | "deaktiviert" | "abgeschaltet" | "ausgeschaltet" | "stillgelegt"
        | "disabled" | "inactive" | "deactivated" => (0, false),
        "erlaubt" | "zulässig" | "gestattet" | "allowed" | "permitted" => (1, true),
        "verboten" | "unzulässig" | "untersagt" | "gesperrt" | "forbidden" | "prohibited" => {
            (1, false)
        }
        "pflicht" | "verpflichtend" | "vorgeschrieben" | "required" | "mandatory" => (2, true),
        "freiwillig" | "optional" | "voluntary" => (2, false),
        _ => return None,
    })
}

/// What a sentence is about and what it says of it.
struct Sentence {
    text: String,
    /// Content words, cut to their first letters so that "Freigabe" meets "freigeben".
    about: BTreeSet<String>,
    /// Whether it denies anything, and the content words next to the denial.
    denied: bool,
    denies: BTreeSet<String>,
    states: Vec<(u8, bool)>,
    /// A plain number and the content word next to it, before and after.
    values: Vec<(String, Option<String>, Option<String>)>,
    /// Says "only this" or "this instead": a denial in other words, which must not be taken for
    /// the opposite of one.
    limits: bool,
    /// Dates, times, versions, numbered names: which day, release or part it speaks of.
    marks: BTreeSet<String>,
}

/// Five letters are the part German and English inflection leaves alone. A path, an address or
/// an identifier is one name and stays whole.
fn stem(w: &str) -> String {
    if w.chars().all(char::is_alphabetic) {
        w.chars().take(5).collect()
    } else {
        w.to_string()
    }
}

/// A whole number of its own: not a date, a time, a version, a hash or a year.
fn plain_number(raw: &str) -> bool {
    !raw.is_empty()
        && raw.chars().all(|c| c.is_ascii_digit())
        && !(raw.len() == 4 && (raw.starts_with("19") || raw.starts_with("20")))
}

fn read(text: &str) -> Option<Sentence> {
    let mut raw: Vec<&str> = Vec::new();
    // Which part of the sentence a word stands in: a denial does not reach past a comma.
    let mut part: Vec<usize> = Vec::new();
    let mut parts = 0;
    for piece in text.split_whitespace() {
        let w = piece.trim_matches(|c: char| !c.is_alphanumeric());
        parts += usize::from(w.is_empty() || piece.starts_with(['(', '"', '\u{201e}']));
        if !w.is_empty() {
            raw.push(w);
            part.push(parts);
        }
        parts += usize::from(piece.ends_with([',', ':', ')', '"', '\u{201c}']));
    }
    if raw.len() < 3 || raw.len() > MAX_WORDS || parts > MAX_PARTS {
        return None;
    }
    let low: Vec<String> = raw
        .iter()
        .map(|w| w.to_lowercase().replace('\u{2019}', "'"))
        .collect();
    let content = |w: &str| {
        !cyberbrain_index::is_filler(w)
            && !denies(w)
            && state(w).is_none()
            && w.chars().count() > 2
            && !w.chars().any(|c| c.is_ascii_digit())
    };
    let word = |i: usize| low.get(i).filter(|w| content(w)).map(|w| stem(w));
    let mut s = Sentence {
        text: text.to_string(),
        about: BTreeSet::new(),
        denied: false,
        denies: BTreeSet::new(),
        states: Vec::new(),
        values: Vec::new(),
        limits: false,
        marks: BTreeSet::new(),
    };
    for (i, w) in low.iter().enumerate() {
        s.limits |= matches!(
            w.as_str(),
            "nur"
                | "ohne"
                | "without"
                | "statt"
                | "stattdessen"
                | "sondern"
                | "only"
                | "instead"
                | "but"
        );
        if denies(w) {
            s.denied = true;
            let near = i.saturating_sub(DENIAL_REACH)..=i + DENIAL_REACH;
            s.denies.extend(
                near.filter(|k| part.get(*k) == Some(&part[i]))
                    .filter_map(word),
            );
        } else if let Some(st) = state(w) {
            s.states.push(st);
        } else if plain_number(w) {
            let before = i.checked_sub(1).and_then(word);
            s.values.push((w.clone(), before, word(i + 1)));
        } else if content(w) {
            s.about.insert(stem(w));
        } else if w.chars().any(|c| c.is_ascii_digit()) {
            s.marks.insert(w.clone());
        }
    }
    Some(s)
}

/// The sentences of a block. A full stop, `!`, `?` or `;` followed by a space ends one, and so
/// does the end of a paragraph or list item; a line break inside one does not. Code blocks,
/// headings, tables and quotes are left out.
fn sentences(block: &str) -> Vec<Sentence> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut fenced = false;
    let mut open = false;
    for line in block.lines() {
        let line = line.trim();
        if line.starts_with("```") {
            fenced = !fenced;
        }
        // `*Für: …*` is the line of search words some stores open a note with.
        let skipped = fenced
            || line.is_empty()
            || line.starts_with(['#', '|', '>', '`'])
            || line.starts_with("*Für:");
        if skipped {
            open = false;
            continue;
        }
        let item = line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || line
                .split_once(['.', ')'])
                .is_some_and(|(n, rest)| plain_number(n) && rest.starts_with(' '));
        match paragraphs.last_mut() {
            Some(p) if open && !item => {
                p.push(' ');
                p.push_str(line);
            }
            _ => paragraphs.push(line.to_string()),
        }
        open = true;
    }
    let mut out = Vec::new();
    for p in &paragraphs {
        let bytes = p.as_bytes();
        let mut start = 0;
        for (i, b) in bytes.iter().enumerate() {
            let ends = matches!(b, b'.' | b'!' | b'?' | b';')
                && bytes[i + 1..]
                    .iter()
                    .find(|n| !matches!(n, b'*' | b'_' | b'`' | b')' | b'"'))
                    .is_none_or(|n| *n == b' ');
            if ends || i + 1 == bytes.len() {
                out.extend(read(p[start..=i].trim()));
                start = i + 1;
                if out.len() >= MAX_SENTENCES {
                    return out;
                }
            }
        }
    }
    out
}

/// Whether a note's name carries a day ("stand-21-11", "audit-2026-10-10"). Such a note reports
/// what was counted that day, and the next report has other numbers without contradicting it.
fn of_a_day(name: &str) -> bool {
    let two = |p: &str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
    let parts: Vec<&str> = name.split('-').collect();
    parts.windows(2).any(|w| two(w[0]) && two(w[1]))
}

/// How strongly two sentences speak of the same thing while saying opposite things of it, or
/// `None`. The number only orders pairs.
fn opposed(a: &Sentence, b: &Sentence, values: bool) -> Option<f32> {
    // "Rolling back to 0.6.8 needs …" and "… to 0.6.9 does not" are two subjects.
    if !a.marks.is_empty() && !b.marks.is_empty() && a.marks.is_disjoint(&b.marks) {
        return None;
    }
    let shared = a.about.intersection(&b.about).count();
    let fewer = a.about.len().min(b.about.len());
    let all = a.about.union(&b.about).count();
    if shared < 2 || fewer == 0 {
        return None;
    }
    let (of_fewer, of_all) = (shared as f32 / fewer as f32, shared as f32 / all as f32);
    // One value replaced by another leaves the rest of the sentence standing.
    let other_value = values
        && shared >= 3
        && of_all >= 0.7
        && a.denied == b.denied
        && [a, b]
            .iter()
            .all(|s| s.marks.is_empty() && s.values.len() <= 2)
        && a.values.iter().any(|(x, xb, xa)| {
            b.values.iter().any(|(y, yb, ya)| {
                x != y && ((xb.is_some() && xb == yb) || (xa.is_some() && xa == ya))
            }) && !b.values.iter().any(|(y, ..)| x == y)
        });
    let other_state = a
        .states
        .iter()
        .any(|(axis, end)| b.states.iter().any(|(x, e)| x == axis && e != end));
    let turned = match (other_state, a.denied != b.denied) {
        // "not disabled" and "enabled" agree.
        (true, denied) => !denied,
        // The denial has to touch what both speak of: "deployed, no tests" denies tests.
        (false, denied) => {
            denied
                && !a.limits
                && !b.limits
                && a.denies
                    .union(&b.denies)
                    .any(|w| a.about.contains(w) && b.about.contains(w))
        }
    };
    let same_thing = of_fewer >= 0.75 && of_all >= 0.5;
    ((turned && same_thing) || other_value).then_some(of_all + shared as f32 / 100.0)
}

fn quote(s: &str) -> String {
    let s = s.trim_start_matches(['-', '*', ' ']);
    match s.char_indices().nth(QUOTE) {
        None => s.to_string(),
        Some((at, _)) => format!("{}\u{2026}", s[..at].trim_end()),
    }
}

/// Pairs of hits of one ring, from different notes, that seem to say opposite things; best
/// first, at most `max`. Left out as in `same_topic_pairs`: a hit already marked replaced or
/// no longer valid, and a pair of which one links to the other.
pub fn disagreements(hits: &[Hit], max: usize) -> Vec<Disagreement> {
    let head = &hits[..hits.len().min(FIRST_HITS)];
    let read: Vec<Vec<Sentence>> = head.iter().map(|h| sentences(&h.text)).collect();
    let mut found: Vec<(f32, Disagreement)> = Vec::new();
    for i in 0..head.len() {
        for j in i + 1..head.len() {
            let (a, b) = (&head[i], &head[j]);
            if a.ring != b.ring || !same_topic::comparable(a, b) {
                continue;
            }
            let values = !of_a_day(&a.note_name) && !of_a_day(&b.note_name);
            let best = read[i]
                .iter()
                .flat_map(|x| read[j].iter().map(move |y| (x, y)))
                .filter_map(|(x, y)| opposed(x, y, values).map(|s| (s, x, y)))
                .max_by(|p, q| p.0.total_cmp(&q.0));
            let Some((score, x, y)) = best else { continue };
            let ((old, ox), (new, nx)) = if same_topic::first_is_older(a, b) {
                ((a, x), (b, y))
            } else {
                ((b, y), (a, x))
            };
            found.push((
                score,
                Disagreement {
                    ring: a.ring,
                    older: old.note_name.clone(),
                    older_citation: old.citation.clone(),
                    older_says: quote(&ox.text),
                    newer: new.note_name.clone(),
                    newer_citation: new.citation.clone(),
                    newer_says: quote(&nx.text),
                },
            ));
        }
    }
    found.sort_by(|x, y| y.0.total_cmp(&x.0));
    let mut seen = HashSet::new();
    found.retain(|(_, d)| seen.insert((d.older.clone(), d.newer.clone())));
    found.truncate(max);
    found.into_iter().map(|(_, d)| d).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(a: &str, b: &str) -> bool {
        let (x, y) = (sentences(a), sentences(b));
        x.iter()
            .any(|s| y.iter().any(|t| opposed(s, t, true).is_some()))
    }

    #[test]
    fn opposite_statements_about_one_thing() {
        for (a, b) in [
            (
                "Zahlungen ab 500 Euro brauchen die Freigabe von Frau Berger.",
                "Zahlungen brauchen keine Freigabe mehr, auch nicht ab 500 Euro.",
            ),
            (
                "The nightly backup copies the audit log.",
                "The nightly backup does not copy the audit log.",
            ),
            (
                "Der Trendfilter ist im Livehandel aktiviert.",
                "Der Trendfilter ist im Livehandel deaktiviert.",
            ),
            (
                "Remote access for suppliers is allowed.",
                "Remote access for suppliers is forbidden.",
            ),
            (
                "Das Backend lauscht intern auf Port 8000.",
                "Das Backend lauscht intern auf Port 8080.",
            ),
            (
                "Rechnungen gehen nach 14 Tagen in Mahnung.",
                "Rechnungen gehen nach 30 Tagen in Mahnung.",
            ),
        ] {
            assert!(says(a, b), "{a} / {b}");
            assert!(says(b, a), "{b} / {a}");
        }
    }

    #[test]
    fn agreement_and_other_subjects_stay_quiet() {
        for (a, b) in [
            // The same statement twice.
            (
                "Zahlungen brauchen keine Freigabe mehr.",
                "Zahlungen ab 500 Euro brauchen keine Freigabe.",
            ),
            // Denied, but of something else.
            (
                "Zahlungen ab 500 Euro brauchen die Freigabe von Frau Berger.",
                "Frau Berger ist im August nicht im Büro.",
            ),
            // Two negations of a state meet the state.
            (
                "Der Trendfilter ist im Livehandel nicht deaktiviert.",
                "Der Trendfilter ist im Livehandel aktiviert.",
            ),
            // Dates, versions and years move on without contradicting anything.
            (
                "Das Paket Kanzlei wurde am 14.12.2026 als 0.9.1 ausgeliefert.",
                "Das Paket Kanzlei wurde am 24.12.2026 als 0.10.0 ausgeliefert.",
            ),
            // Two values of two things.
            (
                "Der Dienst Suche läuft auf Port 8000 hinter nginx.",
                "Der Dienst Export schreibt nach 14 Tagen eine Datei.",
            ),
            // "Only this" and "not that" agree.
            (
                "Der Trendfilter senkt nur das Volumen im Livehandel.",
                "Der Trendfilter senkt im Livehandel das Volumen, nicht den Gewinn.",
            ),
            // Two releases.
            (
                "Der Rückweg auf 0.6.8 braucht keine Datenrücksicherung.",
                "Der Rückweg auf 0.6.9 braucht eine Datenrücksicherung.",
            ),
            // Half a sentence at the end of a line is not one.
            (
                "Ein Serverpfad ist dort\nnichts wert, die Datei muss mit.",
                "Ein Serverpfad ist dort nichts wert.",
            ),
            // Code is not a statement.
            (
                "```\nbackup copies the audit log\n```",
                "The backup does not copy the audit log.",
            ),
        ] {
            assert!(!says(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn a_quote_is_short_and_cuts_between_characters() {
        let q = quote(&format!("- {}", "ä".repeat(200)));
        assert_eq!(q.chars().count(), QUOTE + 1);
        assert_eq!(quote("* kurz"), "kurz");
    }
}
