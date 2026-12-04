//! The `---`-fenced YAML head of a note (SPEC §3.1): parse it, validate it, render it back.
//!
//! Rules this module enforces:
//!
//! - A malformed head is `Error::Frontmatter` naming the file and the reason. Never a
//!   panic, never a silent default. Unknown keys are rejected too: `tag:` instead of
//!   `tags:` would otherwise parse cleanly into an empty list and nobody would notice.
//! - Rendering writes fields in the order the spec lists them, which is the declaration
//!   order of [`Frontmatter`], so a parse → render round-trip is byte-stable.
//! - `name` is a slug of lowercase Latin letters (accents allowed), digits and hyphens, in
//!   NFC. It doubles as the file name inside the ring directory, so anything that is not a
//!   slug is rejected here before it can become a path.

use crate::error::{Error, Result};
use crate::types::Frontmatter;
use std::path::Path;

/// The fence line. Exactly three dashes, nothing else on the line.
const FENCE: &str = "---";

/// Keys the head may contain. Anything else is a typo or a field from another tool.
const KNOWN_KEYS: [&str; 18] = [
    "id",
    "name",
    "ring",
    "kind",
    "created",
    "updated",
    "tags",
    "links",
    "bereich",
    "retention",
    "supersedes",
    "superseded_by",
    "valid_from",
    "invalid_at",
    "pii",
    "anchors",
    "evidence",
    "evidence_checked",
];

/// A note file split into its two halves. `body` borrows from the input and starts after
/// the closing fence and at most one blank line, so it begins with content.
#[derive(Debug, Clone)]
pub struct Parsed<'a> {
    pub front: Frontmatter,
    pub body: &'a str,
}

/// Parse a whole note file. `path` is only used to name the file in errors.
pub fn parse<'a>(path: &Path, text: &'a str) -> Result<Parsed<'a>> {
    let fail = |reason: String| Error::Frontmatter {
        path: path.to_path_buf(),
        reason,
    };

    // A UTF-8 BOM before the fence is common when a file went through Windows tooling;
    // it is not part of the head.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    let (head, body) = split_fences(text).map_err(|r| fail(r.to_string()))?;

    // First pass: a generic mapping, so unknown keys and the wrong top-level shape get a
    // precise message instead of serde's "missing field" for something unrelated.
    let value: serde_norway::Value = serde_norway::from_str(head)
        .map_err(|e| fail(format!("{} (in the YAML head, {})", e, head_location(&e))))?;
    let mapping = match value {
        serde_norway::Value::Mapping(m) => m,
        serde_norway::Value::Null => return Err(fail("the head is empty".to_string())),
        other => {
            return Err(fail(format!(
                "the head must be a mapping of key: value pairs, found {}",
                yaml_kind(&other)
            )));
        }
    };
    for (key, value) in &mapping {
        match key {
            serde_norway::Value::String(k) if KNOWN_KEYS.contains(&k.as_str()) => {
                check_field(k, value).map_err(|why| fail(format!("field `{k}`: {why}")))?;
            }
            serde_norway::Value::String(k) => {
                return Err(fail(format!(
                    "unknown field `{k}`; known fields are {}",
                    KNOWN_KEYS.join(", ")
                )));
            }
            other => {
                return Err(fail(format!(
                    "keys must be plain strings, found {}",
                    yaml_kind(other)
                )));
            }
        }
    }

    // Second pass: the typed struct. Every field-level error from serde already names the
    // field ("missing field `ring`", "ring 7 does not exist").
    let front: Frontmatter = serde_norway::from_value(serde_norway::Value::Mapping(mapping))
        .map_err(|e| fail(e.to_string()))?;

    validate_head(&front).map_err(fail)?;

    Ok(Parsed { front, body })
}

/// The checks on a typed head that serde cannot express. Shared by [`parse`] and
/// [`render`], so that no write path can put a head on disk that the next read refuses:
/// a caller that forgot one of these checks used to produce a note nobody could open.
fn validate_head(front: &Frontmatter) -> std::result::Result<(), String> {
    validate_name(&front.name).map_err(|r| format!("name `{}`: {r}", front.name))?;
    if let Some(b) = &front.bereich {
        validate_bereich(b).map_err(|r| format!("bereich `{b}`: {r}"))?;
    }
    if let Some(r) = &front.retention {
        validate_retention(r).map_err(|why| format!("retention `{r}`: {why}"))?;
    }
    for n in front.supersedes.iter().chain(&front.superseded_by) {
        validate_name(n).map_err(|r| format!("supersession names `{n}`, which {r}"))?;
    }
    for a in &front.anchors {
        crate::anchor::validate(a).map_err(|why| format!("anchor {why}"))?;
    }
    validate_evidence(&front.evidence)?;
    if front.evidence_checked.is_some() && front.evidence.is_empty() {
        return Err(
            "evidence_checked is set but evidence names no source; a check of \
                    nothing is not a check"
                .to_string(),
        );
    }
    validate_validity(front.valid_from, front.invalid_at)
}

/// Most sources one note may name. A note that rests on more than this is a reading list.
pub const MAX_EVIDENCE: usize = 32;
/// Longest single source, in characters: room for a long URL, not for a pasted document.
pub const MAX_EVIDENCE_CHARS: usize = 512;

/// The sources in `evidence`: each non-empty, on one line, without surrounding whitespace,
/// at most [`MAX_EVIDENCE_CHARS`] characters, and at most [`MAX_EVIDENCE`] of them.
pub fn validate_evidence(sources: &[String]) -> std::result::Result<(), String> {
    if sources.len() > MAX_EVIDENCE {
        return Err(format!(
            "evidence names {} sources; at most {MAX_EVIDENCE} are allowed",
            sources.len()
        ));
    }
    for s in sources {
        let why = if s.trim().is_empty() {
            Some("must not be empty".to_string())
        } else if s.trim() != s {
            Some("must not start or end with whitespace".to_string())
        } else if s.chars().count() > MAX_EVIDENCE_CHARS {
            Some(format!("must be at most {MAX_EVIDENCE_CHARS} characters"))
        } else if s.chars().any(|c| c.is_control()) {
            Some("must be one line without control characters".to_string())
        } else {
            None
        };
        if let Some(why) = why {
            return Err(format!("evidence source `{s}` {why}"));
        }
    }
    Ok(())
}

/// A note cannot stop holding before it starts to: `invalid_at` must lie after
/// `valid_from` when both are set. Either alone is always fine.
pub fn validate_validity(
    valid_from: Option<jiff::Timestamp>,
    invalid_at: Option<jiff::Timestamp>,
) -> std::result::Result<(), String> {
    match (valid_from, invalid_at) {
        (Some(from), Some(until)) if until <= from => Err(format!(
            "invalid_at {until} is not after valid_from {from}; a note cannot stop holding \
             before it starts to"
        )),
        _ => Ok(()),
    }
}

/// Render a head and body back into file text. Inverse of [`parse`]: the output starts
/// with the fence, ends the head with a fence, then one blank line, then the body,
/// byte for byte — the body is the human's text and is not normalised here.
pub fn render(front: &Frontmatter, body: &str) -> Result<String> {
    // Checked here as well as in `parse`, so no write path can put a head on disk that
    // the next read would refuse.
    validate_head(front).map_err(|reason| Error::Frontmatter {
        path: Path::new(&format!("{}.md", front.name)).to_path_buf(),
        reason,
    })?;
    let yaml = serde_norway::to_string(front).map_err(|e| Error::Frontmatter {
        path: Path::new(&format!("{}.md", front.name)).to_path_buf(),
        reason: format!("cannot serialise: {e}"),
    })?;
    let mut out = String::with_capacity(yaml.len() + body.len() + 16);
    out.push_str(FENCE);
    out.push('\n');
    out.push_str(&yaml);
    if !yaml.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(FENCE);
    out.push('\n');
    out.push('\n');
    out.push_str(body);
    Ok(out)
}

/// A `bereich` names a department, team or domain. It is typed in filters and on the command
/// line, so it may not carry whitespace or path separators; beyond that it stays free, because
/// an organisation's own labels ("30-Assets", "Disposition") are not ours to reshape.
pub fn validate_bereich(bereich: &str) -> std::result::Result<(), &'static str> {
    if bereich.is_empty() {
        return Err("must not be empty");
    }
    if bereich.chars().count() > 64 {
        return Err("must be at most 64 characters");
    }
    if bereich.chars().any(|c| c.is_whitespace()) {
        return Err("must not contain whitespace");
    }
    if bereich.contains('/') || bereich.contains('\\') {
        return Err("must not contain a path separator");
    }
    if bereich.chars().any(|c| c.is_control()) {
        return Err("must not contain control characters");
    }
    Ok(())
}

/// A note name in its one spelling: Unicode NFC.
///
/// `ü` can be one code point, or `u` followed by a combining diaeresis. Both print the same,
/// and as a file name or a key they are two different strings: two notes that read as one,
/// or a link that never finds the note it names. Everything that takes a name from outside
/// (a write, a lookup, a link target) passes it through here first, so only the composed
/// form is ever stored, and [`validate_name`] refuses the other one.
pub fn normalize_name(name: &str) -> std::borrow::Cow<'_, str> {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(name)
}

/// A lowercase Latin letter, with or without an accent: Basic Latin, Latin-1 Supplement,
/// Latin Extended-A and -B, Latin Extended Additional. `÷` sits inside Latin-1 and is not a
/// letter; `is_lowercase` settles that and every capital in the same blocks.
pub fn is_name_letter(c: char) -> bool {
    c.is_ascii_lowercase()
        || (matches!(c, '\u{00DF}'..='\u{00FF}' | '\u{0100}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}')
            && c.is_lowercase())
}

/// Why a string is not an acceptable note name, or `Ok` if it is.
///
/// A name is a slug: lowercase letters and digits with single hyphens between them. The
/// letters are Latin, accented or not (`für`, `straße`, `łódź`), so a team can name things in
/// its own language. Other scripts stay out: a Cyrillic `а` cannot be told from a Latin `a`,
/// and a name that reads like another note's is a way to put words in its place.
///
/// The name must be NFC ([`normalize_name`]) and at most 120 characters and 240 bytes. It
/// becomes `<name>.md` inside a ring directory, and 255 bytes is where file systems stop. The
/// character rule also rules out every path-traversal shape (`..`, `/`, `\`, drive letters).
pub fn validate_name(name: &str) -> std::result::Result<(), &'static str> {
    if name.is_empty() {
        return Err("must not be empty");
    }
    if name.chars().count() > 120 {
        return Err("must be at most 120 characters");
    }
    if name.len() > 240 {
        return Err("must be at most 240 bytes");
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err("must not start or end with a hyphen");
    }
    if name.contains("--") {
        return Err("must not contain consecutive hyphens");
    }
    if !icu_normalizer::ComposingNormalizerBorrowed::new_nfc().is_normalized(name) {
        return Err(
            "must be in Unicode NFC: an accented letter as one character, not a letter followed by a combining mark",
        );
    }
    if !name
        .chars()
        .all(|c| is_name_letter(c) || c.is_ascii_digit() || c == '-')
    {
        return Err(
            "must be a slug: lowercase Latin letters (accents allowed), digits and hyphens",
        );
    }
    Ok(())
}

/// ISO-8601 duration of the calendar-ish shape used in the spec (`P2Y`, `P30D`, `PT12H`,
/// `P1Y6M`). Only the shape is checked here; the policy layer interprets it.
pub fn validate_retention(s: &str) -> std::result::Result<(), &'static str> {
    let rest = s.strip_prefix('P').ok_or("must start with `P`")?;
    if rest.is_empty() {
        return Err("has no components after `P`");
    }
    let (date, time) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };
    if time == Some("") {
        return Err("has a `T` with no time components after it");
    }
    let check = |part: &str, allowed: &str| -> std::result::Result<(), &'static str> {
        let mut digits = 0usize;
        // Position of the last unit seen inside `allowed`; units must strictly advance.
        let mut last_unit: Option<usize> = None;
        for ch in part.chars() {
            if ch.is_ascii_digit() {
                digits += 1;
            } else if let Some(unit) = allowed.find(ch) {
                if digits == 0 {
                    return Err("a unit letter must follow a number");
                }
                if last_unit.is_some_and(|prev| unit <= prev) {
                    return Err("units must appear in descending order without repeats");
                }
                last_unit = Some(unit);
                digits = 0;
            } else {
                return Err("contains a character that is neither a digit nor a unit");
            }
        }
        if digits != 0 {
            return Err("ends with a number that has no unit");
        }
        Ok(())
    };
    check(date, "YMWD")?;
    if let Some(t) = time {
        check(t, "HMS")?;
    }
    Ok(())
}

/// Locate the fences and return `(yaml, body)`. Handles CRLF by accepting `---\r` as a
/// fence line; the YAML parser copes with `\r\n` inside the head on its own.
fn split_fences(text: &str) -> std::result::Result<(&str, &str), &'static str> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().ok_or("file is empty")?;
    if first.trim_end_matches(['\r', '\n']) != FENCE {
        return Err("must start with a `---` line");
    }
    let head_start = first.len();
    let mut pos = head_start;
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == FENCE {
            let head = &text[head_start..pos];
            let mut body = &text[pos + line.len()..];
            // One blank line after the closing fence is layout, not body.
            body = body
                .strip_prefix("\r\n")
                .or_else(|| body.strip_prefix('\n'))
                .unwrap_or(body);
            return Ok((head, body));
        }
        pos += line.len();
    }
    Err("the head is never closed by a second `---` line")
}

/// Deserialise one field into its type so a bad value is reported under its own name.
/// `serde_norway::from_value` on the whole struct loses the field path for errors that
/// come from inside a type's own parser (a bad timestamp says "failed to parse four
/// digit integer as year" and nothing else).
fn check_field(key: &str, value: &serde_norway::Value) -> std::result::Result<(), String> {
    use crate::types::{NoteId, NoteKind, PiiState, Ring};
    fn as_<T: serde::de::DeserializeOwned>(
        v: &serde_norway::Value,
    ) -> std::result::Result<(), String> {
        serde_norway::from_value::<T>(v.clone())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    match key {
        "id" => as_::<NoteId>(value),
        "name" => as_::<String>(value),
        "ring" => as_::<Ring>(value),
        "kind" => as_::<NoteKind>(value),
        "created" | "updated" => as_::<jiff::Timestamp>(value),
        "tags" | "links" | "supersedes" => as_::<Vec<String>>(value),
        "superseded_by" => as_::<Option<String>>(value),
        "evidence" => as_::<Vec<String>>(value),
        "valid_from" | "invalid_at" | "evidence_checked" => match value {
            serde_norway::Value::Null => Ok(()),
            serde_norway::Value::String(s) => crate::types::moment::parse(s).map(|_| ()),
            other => Err(format!(
                "expected a date (YYYY-MM-DD) or an RFC 3339 timestamp, found {}",
                yaml_kind(other)
            )),
        },
        "bereich" => as_::<Option<String>>(value),
        "retention" => as_::<Option<String>>(value),
        "pii" => as_::<PiiState>(value),
        "anchors" => as_::<Vec<crate::anchor::Anchor>>(value),
        _ => Ok(()),
    }
}

fn head_location(e: &serde_norway::Error) -> String {
    match e.location() {
        // +1: the head starts on line 2 of the file, after the opening fence.
        Some(loc) => format!("file line {}, column {}", loc.line() + 1, loc.column()),
        None => "position unknown".to_string(),
    }
}

fn yaml_kind(v: &serde_norway::Value) -> &'static str {
    match v {
        serde_norway::Value::Null => "null",
        serde_norway::Value::Bool(_) => "a boolean",
        serde_norway::Value::Number(_) => "a number",
        serde_norway::Value::String(_) => "a string",
        serde_norway::Value::Sequence(_) => "a list",
        serde_norway::Value::Mapping(_) => "a mapping",
        serde_norway::Value::Tagged(_) => "a tagged value",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{NoteKind, PiiState, Ring};

    const SPEC_EXAMPLE: &str = "\
---
id: 01ARZ3NDEKTSV4RRFFQ69G5FAV
name: pg18-moves-pgdata
ring: 2
kind: knowledge
created: 2026-09-05T09:12:03Z
updated: 2026-09-05T09:12:03Z
tags:
- postgres
- deployment
links:
- docker-bind-mount-inode-drift
retention: P2Y
pii: none
---

Body in Markdown. Links to other notes are written [[like-this]].
";

    fn p() -> &'static Path {
        Path::new("notes/r2/pg18-moves-pgdata.md")
    }

    #[test]
    fn parses_the_spec_example() {
        let parsed = parse(p(), SPEC_EXAMPLE).unwrap();
        let f = &parsed.front;
        assert_eq!(f.id.to_string(), "01ARZ3NDEKTSV4RRFFQ69G5FAV");
        assert_eq!(f.name, "pg18-moves-pgdata");
        assert_eq!(f.ring, Ring::Knowledge);
        assert_eq!(f.kind, NoteKind::Knowledge);
        assert_eq!(f.created.to_string(), "2026-09-05T09:12:03Z");
        assert_eq!(f.tags, ["postgres", "deployment"]);
        assert_eq!(f.links, ["docker-bind-mount-inode-drift"]);
        assert_eq!(f.retention.as_deref(), Some("P2Y"));
        assert_eq!(f.pii, PiiState::None);
        assert_eq!(
            parsed.body,
            "Body in Markdown. Links to other notes are written [[like-this]].\n"
        );
    }

    #[test]
    fn round_trip_is_byte_stable_and_keeps_spec_field_order() {
        let parsed = parse(p(), SPEC_EXAMPLE).unwrap();
        let rendered = render(&parsed.front, parsed.body).unwrap();
        assert_eq!(rendered, SPEC_EXAMPLE);
        let again = parse(p(), &rendered).unwrap();
        assert_eq!(again.body, parsed.body);
        assert_eq!(
            serde_norway::to_string(&again.front).unwrap(),
            serde_norway::to_string(&parsed.front).unwrap()
        );

        // Field order as the spec lists it.
        let head_keys: Vec<&str> = rendered
            .lines()
            .skip(1)
            .take_while(|l| *l != FENCE)
            .filter(|l| !l.starts_with(['-', ' ']))
            .map(|l| l.split(':').next().unwrap())
            .collect();
        assert_eq!(
            head_keys,
            [
                "id",
                "name",
                "ring",
                "kind",
                "created",
                "updated",
                "tags",
                "links",
                "retention",
                "pii"
            ]
        );
    }

    #[test]
    fn optional_fields_may_be_absent_and_are_not_written_when_empty() {
        let text = "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 0\nkind: bug\n\
                    created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\nbody";
        let parsed = parse(p(), text).unwrap();
        assert!(parsed.front.tags.is_empty());
        assert!(parsed.front.links.is_empty());
        assert_eq!(parsed.front.retention, None);
        // An absent `pii:` means nobody scanned, NOT that a scan came back clean. Reading it
        // as `None` would hand the compliance layer a clean bill of health no scan issued.
        assert_eq!(parsed.front.pii, PiiState::Unscanned);
        assert!(!parsed.front.pii.was_scanned());
        assert_eq!(parsed.body, "body");
        let rendered = render(&parsed.front, parsed.body).unwrap();
        assert!(!rendered.contains("tags"), "{rendered}");
        assert!(!rendered.contains("links"), "{rendered}");
        assert!(!rendered.contains("retention"), "{rendered}");
        // pii is always written, and it round-trips as `unscanned` rather than collapsing
        // into `none`: "nobody looked" and "looked, found nothing" are different facts and
        // the compliance layer acts differently on each.
        assert!(rendered.contains("pii: unscanned"), "{rendered}");
    }

    #[test]
    fn accepts_crlf_and_bom() {
        let text = SPEC_EXAMPLE.replace('\n', "\r\n");
        let text = format!("\u{feff}{text}");
        let parsed = parse(p(), &text).unwrap();
        assert_eq!(parsed.front.name, "pg18-moves-pgdata");
        assert!(parsed.body.starts_with("Body in Markdown"));
    }

    #[test]
    fn body_keeps_leading_content_after_one_blank_line() {
        let text = "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\nkind: lesson\n\
                    created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\n\n\n# two blanks\n";
        let parsed = parse(p(), text).unwrap();
        assert_eq!(parsed.body, "\n# two blanks\n");
    }

    #[test]
    fn head_can_be_the_entire_file() {
        let text = "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\nkind: lesson\n\
                    created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---";
        let parsed = parse(p(), text).unwrap();
        assert_eq!(parsed.body, "");
    }

    fn expect_reason(text: &str, needle: &str) {
        match parse(p(), text) {
            Err(Error::Frontmatter { path, reason }) => {
                assert_eq!(path, p());
                assert!(
                    reason.contains(needle),
                    "reason {reason:?} lacks {needle:?}"
                );
            }
            other => panic!("expected a frontmatter error containing {needle:?}, got {other:?}"),
        }
    }

    #[test]
    fn malformed_heads_name_the_file_and_the_reason() {
        expect_reason("", "empty");
        expect_reason("no fence\n", "must start with");
        expect_reason("---\nid: x\n", "never closed");
        expect_reason("---\n---\nbody", "head is empty");
        expect_reason("---\n- a\n- b\n---\n", "must be a mapping");
        expect_reason("---\nid: [unclosed\n---\n", "YAML head");
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nkind: bug\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\n",
            "missing field `ring`",
        );
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 7\nkind: bug\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\n",
            "ring 7 does not exist",
        );
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\nkind: poem\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\n",
            "poem",
        );
        expect_reason(
            "---\nid: not-a-ulid\nname: a\nring: 2\nkind: bug\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\n",
            "id",
        );
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\nkind: bug\n\
             created: yesterday\nupdated: 2026-09-05T09:12:03Z\n---\n",
            "created",
        );
    }

    const VALIDITY_HEAD: &str = "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\n\
        kind: bug\ncreated: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n";

    /// A person writes a date; the head keeps it as a timestamp at 00:00 UTC, and the
    /// rendered head reads back to the same value.
    #[test]
    fn validity_takes_a_date_or_a_timestamp_and_round_trips() {
        let text = format!(
            "{VALIDITY_HEAD}valid_from: 2026-07-01\ninvalid_at: 2026-09-10T08:30:00Z\n---\n\nx\n"
        );
        let parsed = parse(p(), &text).unwrap();
        assert_eq!(
            parsed.front.valid_from.unwrap().to_string(),
            "2026-07-01T00:00:00Z"
        );
        assert_eq!(
            parsed.front.invalid_at.unwrap().to_string(),
            "2026-09-10T08:30:00Z"
        );
        let rendered = render(&parsed.front, parsed.body).unwrap();
        let again = parse(p(), &rendered).unwrap();
        assert_eq!(again.front, parsed.front);
        // Absent stays absent: a head without the fields renders without them.
        let plain = parse(p(), SPEC_EXAMPLE).unwrap();
        assert!(plain.front.valid_from.is_none() && plain.front.invalid_at.is_none());
        assert!(!render(&plain.front, plain.body).unwrap().contains("valid"));
    }

    #[test]
    fn validity_that_ends_before_it_starts_is_refused() {
        expect_reason(
            &format!("{VALIDITY_HEAD}valid_from: 2026-09-10\ninvalid_at: 2026-09-01\n---\n"),
            "not after valid_from",
        );
        expect_reason(
            &format!("{VALIDITY_HEAD}invalid_at: gestern\n---\n"),
            "field `invalid_at`",
        );
    }

    #[test]
    fn unknown_keys_are_an_error_not_a_silent_default() {
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\nkind: bug\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\ntag: [x]\n---\n",
            "unknown field `tag`",
        );
    }

    #[test]
    fn bad_names_are_rejected() {
        for bad in [
            "",
            "Has-Upper",
            "under_score",
            "../escape",
            "sub/dir",
            "back\\slash",
            "-leading",
            "trailing-",
            "double--hyphen",
            "space here",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?} should be rejected");
        }
        for good in ["a", "pg18-moves-pgdata", "bug-231", "x1-y2-z3"] {
            assert!(validate_name(good).is_ok(), "{good:?} should be accepted");
        }
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: ../escape\nring: 2\nkind: bug\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\n---\n",
            "name `../escape`",
        );
    }

    #[test]
    fn latin_letters_with_accents_make_a_name() {
        for good in [
            "ümlaut",
            "für",
            "auslieferung-für-kunden",
            "straße",
            "łódź",
            "café-crème",
            "ångström-2",
        ] {
            assert!(validate_name(good).is_ok(), "{good:?} should be accepted");
        }
        // 120 letters of two bytes each is at the limit and still fits a file name.
        assert!(validate_name(&"ü".repeat(120)).is_ok());
    }

    /// What stays out now that names are not ASCII only, and why each one matters.
    #[test]
    fn a_name_is_not_uppercase_decomposed_a_lookalike_or_too_long() {
        let bad: [(String, &str); 7] = [
            (
                "Für".into(),
                "capitals fold differently on every file system",
            ),
            (
                "fu\u{308}r".into(),
                "`für` in other bytes: two files that read as one name",
            ),
            (
                "\u{440}\u{430}ss".into(),
                "Cyrillic р and а read as the Latin `pass`",
            ),
            ("αβγ".into(), "not a Latin letter"),
            ("a÷b".into(), "in the Latin-1 block, but not a letter"),
            (
                "ü".repeat(60) + &"a".repeat(61),
                "121 characters in 181 bytes: the character limit, not the byte limit",
            ),
            (
                "ệ".repeat(81),
                "81 characters, but 243 bytes: past what a file name holds with `.md`",
            ),
        ];
        for (name, why) in &bad {
            assert!(
                validate_name(name).is_err(),
                "{name:?} should be rejected: {why}"
            );
        }
    }

    #[test]
    fn retention_shape_is_checked() {
        for good in ["P2Y", "P30D", "PT12H", "P1Y6M", "P1W", "P1DT2H30M", "P0D"] {
            assert!(validate_retention(good).is_ok(), "{good}");
        }
        for bad in [
            "", "2Y", "P", "PT", "PY", "P2", "P2X", "P1M2Y", "P2Y1Y", "P1D2H",
        ] {
            assert!(validate_retention(bad).is_err(), "{bad}");
        }
        expect_reason(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: a\nring: 2\nkind: bug\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\nretention: 2 years\n---\n",
            "retention `2 years`",
        );
    }

    #[test]
    fn render_refuses_a_bad_name() {
        let parsed = parse(p(), SPEC_EXAMPLE).unwrap();
        let mut front = parsed.front;
        front.name = "Not A Slug".into();
        assert!(matches!(render(&front, ""), Err(Error::Frontmatter { .. })));
    }

    #[test]
    fn render_refuses_every_head_that_parse_would_refuse() {
        // Whatever `render` puts on disk, the next `parse` has to accept: a note written
        // through a path that skipped a check would otherwise be unreadable afterwards.
        let front = parse(p(), SPEC_EXAMPLE).unwrap().front;
        let mut bereich = front.clone();
        bereich.bereich = Some("a b".into());
        let mut retention = front.clone();
        retention.retention = Some("2 years".into());
        let mut supersedes = front.clone();
        supersedes.supersedes = vec!["Not A Slug".into()];
        let mut superseded_by = front.clone();
        superseded_by.superseded_by = Some("../escape".into());
        for (what, bad) in [
            ("bereich", bereich),
            ("retention", retention),
            ("supersedes", supersedes),
            ("superseded_by", superseded_by),
        ] {
            assert!(
                matches!(render(&bad, ""), Err(Error::Frontmatter { .. })),
                "{what} was rendered"
            );
        }
    }
}

#[cfg(test)]
mod bomb_tests {
    use super::*;

    /// C22 (review 2026-10-31) said the head is materialised as a YAML value before any
    /// check, so anchors with aliases (nine levels of ten, 10^9 elements from a few hundred
    /// bytes) would exhaust memory. Measured: serde_norway's repetition limit refuses it in
    /// well under a second. Kept so that a parser change that loses the limit is noticed.
    #[test]
    fn an_alias_bomb_in_the_head_is_refused_quickly() {
        let mut head = String::from("a: &a [x, x, x, x, x, x, x, x, x, x]\n");
        let mut prev = 'a';
        for c in 'b'..='j' {
            head.push_str(&format!(
                "{c}: &{c} [*{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}]\n"
            ));
            prev = c;
        }
        let text = format!("---\n{head}---\nbody\n");
        let started = std::time::Instant::now();
        let err = parse(Path::new("notes/r2/bomb.md"), &text).unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert!(err.to_string().contains("repetition limit"), "{err}");
    }
}

#[cfg(test)]
mod evidence_tests {
    use super::*;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// A head as every note written before `evidence` has it, anchors last.
    fn old_head() -> String {
        format!(
            "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\nname: carry-guard\nring: 2\nkind: knowledge\n\
             created: 2026-09-05T09:12:03Z\nupdated: 2026-09-05T09:12:03Z\ntags:\n- carry\n\
             valid_from: 2026-09-01T00:00:00Z\npii: none\nanchors:\n- path: src/lib.rs\n  \
             lines: 1-3\n  sha256: {SHA}\n  at: 2026-11-13T10:00:00Z\n---\n\nBody.\n"
        )
    }

    fn p() -> &'static Path {
        Path::new("notes/r2/carry-guard.md")
    }

    #[test]
    fn a_head_without_evidence_renders_byte_for_byte_as_before() {
        let text = old_head();
        let parsed = parse(p(), &text).unwrap();
        assert!(parsed.front.evidence.is_empty());
        assert!(parsed.front.evidence_checked.is_none());
        assert_eq!(render(&parsed.front, parsed.body).unwrap(), text);
    }

    #[test]
    fn a_head_with_evidence_round_trips() {
        let text = old_head().replace(
            "---\n\nBody.",
            "evidence:\n- https://www.bsi.bund.de/pm-2026-12-03\n- nis2.md@abc1234\n\
             evidence_checked: 2026-12-03\n---\n\nBody.",
        );
        let first = parse(p(), &text).unwrap();
        assert_eq!(
            first.front.evidence,
            ["https://www.bsi.bund.de/pm-2026-12-03", "nis2.md@abc1234"]
        );
        assert_eq!(
            first.front.evidence_checked.unwrap().to_string(),
            "2026-12-03T00:00:00Z",
            "a date is read as 00:00 UTC, as for valid_from"
        );
        let rendered = render(&first.front, first.body).unwrap();
        // After anchors, so an old head only grows at its end.
        assert!(
            rendered.contains(
                "  at: 2026-11-13T10:00:00Z\nevidence:\n- https://www.bsi.bund.de/pm-2026-12-03\n\
                 - nis2.md@abc1234\nevidence_checked: 2026-12-03T00:00:00Z\n---\n"
            ),
            "{rendered}"
        );
        let again = parse(p(), &rendered).unwrap();
        assert_eq!(again.front, first.front);
        assert_eq!(again.body, first.body);
        assert_eq!(render(&again.front, again.body).unwrap(), rendered);
    }

    #[test]
    fn bad_evidence_is_refused_on_parse_and_on_render() {
        let front = parse(p(), &old_head()).unwrap().front;
        let with = |sources: &[&str]| {
            let mut f = front.clone();
            f.evidence = sources.iter().map(|s| s.to_string()).collect();
            f
        };
        let long = "x".repeat(MAX_EVIDENCE_CHARS + 1);
        let many: Vec<String> = (0..=MAX_EVIDENCE).map(|i| format!("src-{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let mut checked_alone = front.clone();
        checked_alone.evidence_checked = Some("2026-12-03T00:00:00Z".parse().unwrap());
        for (what, bad) in [
            ("empty", with(&[""])),
            ("blank", with(&["   "])),
            ("padded", with(&[" https://a.example "])),
            ("two lines", with(&["a\nb"])),
            ("too long", with(&[long.as_str()])),
            ("too many", with(&many)),
            ("checked without sources", checked_alone),
        ] {
            let err = render(&bad, "Body.\n").expect_err(what);
            assert!(err.to_string().contains("evidence"), "{what}: {err}");
        }
        // The same head from disk is refused by parse, naming the field.
        let text = old_head().replace("---\n\nBody.", "evidence:\n- ''\n---\n\nBody.");
        let err = parse(p(), &text).unwrap_err().to_string();
        assert!(err.contains("evidence"), "{err}");
        let text = old_head().replace("---\n\nBody.", "evidence: nis2.md\n---\n\nBody.");
        let err = parse(p(), &text).unwrap_err().to_string();
        assert!(err.contains("field `evidence`"), "{err}");
        let text = old_head().replace("---\n\nBody.", "evidence_checked: gestern\n---\n\nBody.");
        let err = parse(p(), &text).unwrap_err().to_string();
        assert!(err.contains("field `evidence_checked`"), "{err}");
    }
}
