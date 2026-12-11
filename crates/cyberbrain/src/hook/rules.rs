//! User rules, injected with the prompt they fit (2026-12-11).
//!
//! What the user said must hold lives in ring 2, among thousands of other notes, and reached
//! the model only when the model thought to `recall` it. `[prompt_rules]` names a tag that
//! marks those notes. At each prompt the hook searches only that set (lexically, no
//! embedder: SPEC §6.5), keeps blocks that share at least `min_terms` prompt words, and
//! injects at most `max_notes` of them within `max_tokens`, each citation once per session.
//! A subagent gets what its session was shown, or the whole set when it fits.
//!
//! An empty tag turns this off and the hook behaves exactly as before. A failed lookup is a
//! stderr line, never a failed prompt.

use super::session::{RuleMark, SessionState};
use crate::app::App;
use cyberbrain_core::config::PromptRulesConfig;
use cyberbrain_index::RuleBlock;
use std::collections::HashSet;

/// The blocks to inject for `prompt`: best first, none already in `state`, at most
/// `max_notes`, together at most `max_tokens`. A block that does not fit is passed over
/// for a smaller one after it.
pub fn for_prompt(
    app: &App,
    cfg: &PromptRulesConfig,
    prompt: Option<&str>,
    state: Option<&SessionState>,
) -> cyberbrain_core::Result<Vec<RuleBlock>> {
    let (Some(prompt), false) = (prompt, cfg.tag.is_empty()) else {
        return Ok(Vec::new());
    };
    let seen: HashSet<&str> = state
        .map(|s| s.rules.iter().map(|m| m.citation.as_str()).collect())
        .unwrap_or_default();
    let mut used = 0usize;
    let mut out = Vec::new();
    for b in app.rule_hits(&cfg.tag, prompt, cfg.min_terms)? {
        if out.len() == cfg.max_notes {
            break;
        }
        if seen.contains(b.citation.as_str()) || used + b.tokens > cfg.max_tokens {
            continue;
        }
        used += b.tokens;
        out.push(b);
    }
    Ok(out)
}

/// For a subagent: every rule block when they fit `max_tokens` together, else the ones the
/// parent session was shown (`state.rules`), with their current text, within `max_tokens`.
/// A block edited since it was shown is found by note name and position.
pub fn for_subagent(
    app: &App,
    cfg: &PromptRulesConfig,
    state: Option<&SessionState>,
) -> cyberbrain_core::Result<Vec<RuleBlock>> {
    if cfg.tag.is_empty() {
        return Ok(Vec::new());
    }
    let all = app.rule_blocks(&cfg.tag)?;
    if all.iter().map(|b| b.tokens).sum::<usize>() <= cfg.max_tokens {
        return Ok(all);
    }
    let marks: &[RuleMark] = state.map(|s| s.rules.as_slice()).unwrap_or_default();
    let mut used = 0usize;
    let mut taken: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for m in marks {
        let current = all
            .iter()
            .find(|b| b.citation == m.citation)
            .or_else(|| all.iter().find(|b| b.name == m.name && b.idx == m.idx));
        let Some(b) = current else { continue };
        if !taken.insert(b.citation.as_str()) || used + b.tokens > cfg.max_tokens {
            continue;
        }
        used += b.tokens;
        out.push(b.clone());
    }
    Ok(out)
}

/// What the session state records for injected blocks.
pub fn marks(blocks: &[RuleBlock], now: &str) -> Vec<RuleMark> {
    blocks
        .iter()
        .map(|b| RuleMark {
            citation: b.citation.clone(),
            name: b.name.clone(),
            idx: b.idx,
            at: now.to_string(),
        })
        .collect()
}

/// The section the model sees. `heading` is its first line, `#` marks included.
pub fn render(blocks: &[RuleBlock], tag: &str, heading: &str, out: &mut String) {
    if blocks.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" });
    }
    out.push_str(&format!(
        "{heading}\n\nGilt; Quelle: Notiz mit Tag `{tag}`, also eine Vorgabe des Nutzers. \
         Nur Ring 0 und 1 stehen darüber. Jedem Block steht sein Zitat voran; `cyberbrain \
         recall --id <Zitat>` klappt ihn auf.\n\n"
    ));
    for b in blocks {
        out.push_str(&format!(
            "[{}] `{}`\n{}\n\n",
            b.citation,
            b.name,
            b.text.trim_end()
        ));
    }
}

/// For the audit row: citations, names and tokens of what was injected.
pub fn audit_detail(blocks: &[RuleBlock], tag: &str) -> serde_json::Value {
    serde_json::json!({
        "tag": tag,
        "citations": blocks.iter().map(|b| b.citation.as_str()).collect::<Vec<_>>(),
        "notes": blocks.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        "approx_tokens": blocks.iter().map(|b| b.tokens).sum::<usize>(),
    })
}
