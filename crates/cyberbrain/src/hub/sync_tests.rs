//! Two machines and a hub, without the socket between them: the same functions `hub pull` and
//! `hub push --notes` call on one side and the hub answers with on the other.

use std::collections::{BTreeMap, BTreeSet};

use cyberbrain_core::{NoteKind, Ring};
use cyberbrain_policy::Actor;

use super::store::HubStore;
use super::sync_access::Direction;
use super::synced::SyncState;
use super::tests::{collecting, grant_in_force};
use crate::app::{App, WriteOutcome, WriteRequest};

const NOW: &str = "2026-12-22T12:00:00Z";
const BEREICH: &str = "disposition";

struct Machine {
    _dir: tempfile::TempDir,
    app: App,
    token: String,
    state: SyncState,
    cursor: Option<String>,
}

impl Machine {
    fn new(hub: &HubStore, name: &str) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        App::init(&root, &Actor::Operator).unwrap();
        let app = App::open(Some(&root), Actor::Operator).unwrap();
        let (d, token) = hub.add_device(name, NOW).unwrap();
        grant_in_force(hub, name, &d.id, BEREICH, Direction::Both);
        Machine {
            _dir: dir,
            app,
            token,
            state: SyncState::default(),
            cursor: None,
        }
    }

    fn write(&self, name: &str, body: &str) {
        let r = self
            .app
            .write(WriteRequest {
                ring: Ring::Knowledge,
                kind: NoteKind::Knowledge,
                name: name.into(),
                body: body.into(),
                tags: Vec::new(),
                bereich: Some(Some(BEREICH.into())),
                retention: None,
                force: false,
                choice: None,
                expected_updated: None,
                supersedes: None,
                valid_from: None,
                invalid_at: None,
                arriving: None,
                anchors: Default::default(),
                evidence: Default::default(),
                dry_run: false,
            })
            .unwrap();
        assert!(matches!(r, WriteOutcome::Written(_)));
    }

    /// An editor on the file: other text under the same `updated`.
    fn edit_by_hand(&self, name: &str, body: &str) {
        let note = self.app.store().read(name).unwrap();
        let text = std::fs::read_to_string(&note.path).unwrap();
        std::fs::write(&note.path, text.replace(note.body.trim(), body)).unwrap();
    }

    fn text(&self, name: &str) -> Option<String> {
        self.app
            .store()
            .read(name)
            .ok()
            .map(|n| n.body.trim().to_string())
    }

    /// Returns how many notes were in conflict.
    fn push(&mut self, hub: &mut HubStore) -> usize {
        let offered = self.app.notes_to_offer(None, &self.state).unwrap().notes;
        let batch = serde_json::json!({ "notes": offered }).to_string();
        let a = super::ingest_notes(hub, &collecting(), Some(&self.token), &batch, NOW).unwrap();
        let conflicts: Vec<serde_json::Value> =
            a.conflicts.iter().map(|c| serde_json::json!(c)).collect();
        App::note_delivery(&offered, &conflicts, &mut self.state);
        conflicts.len()
    }

    fn pull(&mut self, hub: &HubStore, take: &[String]) -> crate::app::Pulled {
        let since = self.cursor.as_deref().filter(|_| take.is_empty());
        let f = super::fetch_notes(hub, Some(&self.token), since).unwrap();
        let notes: Vec<serde_json::Value> = f.notes.iter().map(|n| serde_json::json!(n)).collect();
        let p = self
            .app
            .apply_pulled(&notes, &[], false, false, &mut self.state, take)
            .unwrap();
        assert!(p.refused.is_empty(), "{:?}", p.refused);
        if p.conflicts.is_empty() {
            self.cursor = f.cursor;
        }
        p
    }
}

fn pair() -> (HubStore, Machine, Machine) {
    let hub = HubStore::in_memory().unwrap();
    let ben = Machine::new(&hub, "ben");
    let anna = Machine::new(&hub, "anna");
    (hub, ben, anna)
}

/// The case the check of 2026-12-22 found, step by step. Against 0.13.3 Ben's text was gone:
/// "1 note(s) taken, 0 kept".
#[test]
fn a_pull_never_replaces_a_change_that_was_not_sent() {
    let (mut hub, mut ben, mut anna) = pair();
    ben.write("tor-11", "Grundfassung");
    ben.push(&mut hub);
    anna.pull(&hub, &[]);
    ben.write("tor-11", "Ben: Notruf zuerst");
    anna.write("tor-11", "Anna: Tor klemmt");
    assert_eq!(anna.push(&mut hub), 0);

    let p = ben.pull(&hub, &[]);
    assert_eq!(ben.text("tor-11").unwrap(), "Ben: Notruf zuerst");
    assert_eq!(p.conflicts.len(), 1);
    assert!(
        p.conflicts[0]["theirs"]
            .as_str()
            .unwrap()
            .contains("Tor klemmt")
    );

    // Sending it afterwards must not replace Anna's at the hub either: seeing a version is
    // not agreeing to it. And sending twice is one conflict, not two.
    assert_eq!(ben.push(&mut hub), 1);
    assert_eq!(ben.push(&mut hub), 1);
    assert_eq!(hub.open_conflicts(BEREICH).unwrap().len(), 1);
    assert!(
        hub.synced_notes(BEREICH).unwrap()[0]
            .body
            .contains("Tor klemmt")
    );

    // The advice the conflict used to give, `hub pull`, leaves his text where it is.
    assert_eq!(ben.pull(&hub, &[]).conflicts.len(), 1);
    assert_eq!(ben.text("tor-11").unwrap(), "Ben: Notruf zuerst");

    // Asked for by name, the hub's version comes, and the two are in step again.
    ben.pull(&hub, &["tor-11".into()]);
    assert_eq!(ben.text("tor-11").unwrap(), "Anna: Tor klemmt");
    ben.write("tor-11", "Beides: Notruf zuerst, Tor klemmt");
    assert_eq!(ben.push(&mut hub), 0);
    anna.pull(&hub, &[]);
    assert_eq!(
        anna.text("tor-11").unwrap(),
        "Beides: Notruf zuerst, Tor klemmt"
    );
}

/// An editor's decision for the version that was turned away reaches both machines.
#[test]
fn a_decided_conflict_arrives_on_both_machines() {
    let (mut hub, mut ben, mut anna) = pair();
    ben.write("tor", "eins");
    ben.push(&mut hub);
    anna.pull(&hub, &[]);
    ben.write("tor", "von Ben");
    anna.write("tor", "von Anna");
    anna.push(&mut hub);
    ben.push(&mut hub);
    let id = hub.open_conflicts(BEREICH).unwrap()[0].id.clone();
    hub.resolve_conflict(&id, true, NOW).unwrap();
    // Ben's stamp is the older one; the hub's word counts for a machine that changed nothing.
    assert!(anna.pull(&hub, &[]).conflicts.is_empty());
    assert!(ben.pull(&hub, &[]).conflicts.is_empty());
    assert_eq!(anna.text("tor").unwrap(), "von Ben");
    assert_eq!(ben.text("tor").unwrap(), "von Ben");
}

/// A change made in an editor keeps the stamp. It counts as a change all the same.
#[test]
fn an_edit_by_hand_is_a_change() {
    let (mut hub, mut ben, mut anna) = pair();
    ben.write("tor", "eins");
    ben.push(&mut hub);
    anna.pull(&hub, &[]);
    ben.edit_by_hand("tor", "von Hand");
    anna.write("tor", "von Anna");
    anna.push(&mut hub);
    assert_eq!(ben.pull(&hub, &[]).conflicts.len(), 1);
    assert_eq!(ben.text("tor").unwrap(), "von Hand");
}

/// A store that only ever kept stamps (up to 0.13.3).
#[test]
fn a_store_without_hashes_is_safe_and_not_flooded() {
    let (mut hub, mut ben, mut anna) = pair();
    for n in ["gleich", "neu", "hand", "beide"] {
        ben.write(n, &format!("{n} eins"));
    }
    ben.push(&mut hub);
    anna.pull(&hub, &[]);
    // Back to what the old version remembered: a stamp per name.
    let stamps: BTreeMap<String, String> = hub
        .synced_notes(BEREICH)
        .unwrap()
        .into_iter()
        .map(|n| (n.name, n.updated))
        .collect();
    let old = SyncState {
        stamps_only: stamps,
        ..Default::default()
    };
    assert!(old.is_from_before());
    for n in ["neu", "hand", "beide"] {
        ben.write(n, &format!("{n} von Ben"));
    }
    ben.push(&mut hub);
    anna.state = old;
    std::thread::sleep(std::time::Duration::from_millis(20));
    anna.edit_by_hand("hand", "hand von Anna");
    anna.write("beide", "beide von Anna");

    let mut fresh = Machine {
        cursor: None,
        ..anna
    };
    let p = fresh.pull(&hub, &[]);
    let names: BTreeSet<&str> = p
        .conflicts
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BTreeSet::from(["hand", "beide"]));
    assert_eq!(fresh.text("neu").unwrap(), "neu von Ben");
    assert_eq!(fresh.text("hand").unwrap(), "hand von Anna");
    assert_eq!(fresh.text("beide").unwrap(), "beide von Anna");
    // And sending does not go over Ben's version on the strength of a stamp.
    assert_eq!(fresh.push(&mut hub), 2);
}

/// A rule of this machine is not replaced by a note that happens to have its name.
#[test]
fn a_shared_note_does_not_replace_a_ring_0_rule() {
    let (mut hub, mut ben, mut anna) = pair();
    let rule = anna.app.store().root().join("notes/r0/tor.md");
    std::fs::write(&rule, "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FB0\nname: tor\nring: 0\nkind: decision\ncreated: 2026-09-01T00:00:00Z\nupdated: 2026-09-01T00:00:00Z\n---\n\nRegel.\n").unwrap();
    ben.write("tor", "etwas anderes");
    ben.push(&mut hub);
    let f = super::fetch_notes(&hub, Some(&anna.token), None).unwrap();
    let notes: Vec<serde_json::Value> = f.notes.iter().map(|n| serde_json::json!(n)).collect();
    let p = anna
        .app
        .apply_pulled(
            &notes,
            &[],
            false,
            false,
            &mut anna.state,
            &["tor".to_string()],
        )
        .unwrap();
    assert_eq!(p.refused.len(), 1);
    assert!(rule.is_file());
    assert_eq!(anna.text("tor").unwrap(), "Regel.");
}

/// 1,000 random runs of two machines writing, editing by hand, sending, pulling, taking the
/// hub's version, and an editor deciding. Every text ever written has to be somewhere: on a
/// machine, at the hub, in an open conflict, or replaced by one that was written on top of it
/// by somebody who had it in front of them. A person dropping a version by name (`--take`, the
/// editor's decision) is the only other way out.
#[test]
fn no_text_is_lost_in_a_thousand_random_runs() {
    let mut seed: u64 = 0x2212_2026;
    let mut roll = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let (mut conflicts, mut settled) = (0, 0);
    for batch in 0..100 {
        let (mut hub, ben, anna) = pair();
        let mut machines = [ben, anna];
        for run in 0..10 {
            let note = format!("notiz-{run}");
            // text -> the text its writer had in front of them
            let mut parent: BTreeMap<String, Option<String>> = BTreeMap::new();
            let mut dropped: BTreeSet<String> = BTreeSet::new();
            let mut log = Vec::new();
            for step in 0..12 {
                let who = roll(2) as usize;
                let m = &mut machines[who];
                let before = m.text(&note);
                let op = roll(10);
                log.push(format!("{who}:{op}"));
                match op {
                    0..=2 => {
                        let text = format!("fassung {batch} {run} {step} von {who}");
                        m.write(&note, &text);
                        parent.insert(text, before);
                    }
                    3 if before.is_some() => {
                        let text = format!("von hand {batch} {run} {step} von {who}");
                        m.edit_by_hand(&note, &text);
                        parent.insert(text, before);
                    }
                    4..=5 => conflicts += m.push(&mut hub),
                    8 if step % 3 == 0 => {
                        let held = hub.synced_notes(BEREICH).unwrap();
                        if held.iter().any(|n| n.name == note) {
                            m.pull(&hub, std::slice::from_ref(&note));
                            dropped.extend(before.filter(|b| Some(b) != m.text(&note).as_ref()));
                        }
                    }
                    9 => {
                        let open = hub.open_conflicts(BEREICH).unwrap();
                        if let Some(c) = open.iter().find(|c| c.name == note) {
                            let take = roll(2) == 0;
                            let held = hub.synced_notes(BEREICH).unwrap();
                            let held = held.iter().find(|n| n.name == note).unwrap();
                            // Refused when the held version moved on; then nothing is dropped.
                            if hub.resolve_conflict(&c.id, take, NOW).is_ok() {
                                settled += 1;
                                let lost = if take { &held.body } else { &c.offered_body };
                                dropped.insert(lost.trim().to_string());
                            }
                        }
                    }
                    _ => {
                        m.pull(&hub, &[]);
                    }
                }

                let mut present: BTreeSet<String> =
                    machines.iter().filter_map(|m| m.text(&note)).collect();
                for n in hub.synced_notes(BEREICH).unwrap() {
                    present.insert(n.body.trim().to_string());
                }
                for c in hub.open_conflicts(BEREICH).unwrap() {
                    present.insert(c.offered_body.trim().to_string());
                }
                // Covered: here itself, or something still here was written on top of it.
                let mut covered = BTreeSet::new();
                for text in present.iter().chain(&dropped) {
                    let mut at = Some(text.clone());
                    while let Some(t) = at {
                        at = parent.get(&t).cloned().flatten();
                        covered.insert(t);
                    }
                }
                for text in parent.keys() {
                    assert!(
                        covered.contains(text),
                        "lost {text:?} in run {batch}/{run}, steps {log:?}"
                    );
                }
            }
        }
    }
    assert!(
        conflicts > 100,
        "only {conflicts} conflicts, nothing tested"
    );
    assert!(settled > 20, "only {settled} decisions, nothing tested");
}
