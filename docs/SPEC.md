# Cyberbrain — Specification v0.1

Cited, trust-tiered, local-first memory for AI coding agents.

Copyright 2026 Krynex Labs. Licensed FSL-1.1-ALv2.

---

## 0. Provenance and clean-room statement

Cyberbrain is an original work. It is **not** derived from, and shares no source code with:

- `openwolf` / `openwolf-enhanced` (AGPL-3.0-only, © Cytostack Pvt Ltd)
- `cfetch` (FSL-1.1-ALv2, © Corbet Labs)

Both were operated in production by the author, and the *operational lessons* from doing so
(section 14) inform this specification. Lessons about a problem domain are not protected
expression; source code is. **No contributor to Cyberbrain may consult the source of either
project.** Behaviour described here is specified from first principles and must be implemented
from this document alone.

Any implementer who has read the source of the above projects must declare it and step back
from the affected module.

---

## 1. What it is

A single native binary that gives an AI coding agent a durable, searchable, auditable memory
of a project, stored as plain Markdown the human can read and edit.

Three properties define it and none may be traded away:

**Cited.** Every retrieved statement carries an identifier that resolves back to the exact
source block. An answer without a citation is a bug, not a degraded result.

**Trust-tiered.** Knowledge lives in numbered rings. Ring 0 is operator invariants that
override everything. Higher rings are progressively weaker. When two blocks contradict, the
lower ring wins and the conflict is reported, never silently resolved.

**Local-first.** The core performs no network I/O. Every byte that can leave the machine
leaves through a declared, enumerable path (section 12).

### Non-goals for v0.1

- No cloud sync, no hosted service, no account system.
- No migration bridges from other memory tools. Separate trees are intentional.
- No agent orchestration. Cyberbrain remembers; it does not act.

---

## 2. Licensing and ownership

- Code: **FSL-1.1-ALv2** (`LICENSE.md`). Converts to Apache-2.0 two years after each release.
- Copyright is held wholly by Krynex Labs so that dual-licensing stays available.
- Every dependency must be permissively licensed (MIT / Apache-2.0 / BSD / ISC / MPL-2.0).
  **No GPL or AGPL dependency, direct or transitive.** CI enforces this with `cargo-deny`;
  a violation fails the build.
- Third-party notices are generated into `THIRD-PARTY-LICENSES.txt` at release time.

---

## 3. Data model

### 3.1 Note

The unit of storage is a Markdown file with YAML frontmatter.

```markdown
---
id: 01JQZ8...            # ULID, immutable, assigned on creation
name: pg18-moves-pgdata  # slug, unique within the store (rules below)
ring: 2                  # 0..4
kind: knowledge | bug | lesson | decision | reference | session
created: 2026-09-05T09:12:03Z
updated: 2026-09-05T09:12:03Z
tags: [postgres, deployment]
links: [docker-bind-mount-inode-drift]   # derived from [[...]], written back on scan
retention: P2Y           # ISO-8601 duration, optional; absent means indefinite
bereich: disposition     # department, team or domain; optional, absent means private
supersedes: [pg17-pgdata]  # notes this one replaces; optional (`write --supersedes`)
superseded_by: pg19-note  # the note replacing this one; optional, set by hand
valid_from: 2026-07-01T00:00:00Z  # from when it holds; optional, absent means unbounded
invalid_at: 2026-09-10T00:00:00Z  # from when it no longer holds; optional (`invalidate`)
pii: none | reviewed | flagged
anchors:                 # files the note makes claims about; optional (§3.5)
- path: backend/routes/exchange.py   # relative to the project, `/`, never `..`
  lines: 120-140         # optional, informational
  sha256: 3f7a…          # of the whole file when anchored
  at: 2026-11-13T10:00:00Z
evidence:                # what the statement rests on; optional (`write --evidence`)
- https://www.bsi.bund.de/…   # free text: URL, document, `path@commit`
evidence_checked: 2026-12-03T00:00:00Z  # when those sources were last looked at; optional
---

Body in Markdown. Links to other notes are written [[like-this]].
```

Rules:

- `id` never changes. `name` may change; renames are tracked so citations survive.
- `name` is a slug: lowercase Latin letters with or without accents (`für`, `straße`,
  `łódź`), digits, and single hyphens between them; Unicode NFC; at most 120 characters and
  240 bytes, because it is also the file name. Other scripts are refused: a letter that looks
  Latin and is not makes a name that reads like another note's. A name taken from outside,
  in a write, a lookup or a `[[link]]`, is composed to NFC before it is used.
- A `[[link]]` to a non-existent note is **valid** and denotes intent. It is reported by
  `cyberbrain doctor` as a dangling link, never auto-created, never an error.
- `valid_from` and `invalid_at` accept a date (`2026-09-10`, read as 00:00 UTC) or an RFC
  3339 timestamp and are written back as timestamps. `invalid_at` must lie after
  `valid_from` when both are set. A note without them holds at every moment, which is what
  every note written before the fields existed says.
- `evidence` names what the note rests on, one source per entry, free text: a URL, a
  document, `path@commit`, "BSI-PM 03.12.2026". Each entry is one line, non-empty, without
  surrounding whitespace, at most 512 characters; at most 32 entries. `evidence_checked`
  says when they were last looked at, read like `valid_from`, and is refused without
  `evidence`. Unlike `anchors` nothing checks a source; unlike a sign-off it is not a
  person's confirmation of the text. `write --evidence` replaces the sources, defaulting
  the date to today; a write that names none keeps them; `--evidence-checked` alone re-dates
  them; `--clear-evidence` (MCP `clear_evidence`, HTTP `front.evidence: []`) removes both.
  Recall marks each hit whose note names a source (`[evidence: first (+N), checked
  …]`) and says once how many hits name none. Both fields come after `anchors`, so a head
  without them is byte for byte what it was before they existed.
- The file on disk is authoritative. The index is a cache and must be rebuildable from
  the files alone, with no information loss.

### 3.5 Anchors and sign-off

**Anchors** tie a note to the bytes of the code it describes. Each records a project-relative
path, optionally lines, the SHA-256 of the whole file and when it was taken. The project is
the directory the store sits in (`<project>/.cyberbrain`); a store placed elsewhere has none
and anchors nothing. They come from `write --anchor path[:lines]`, from `cyberbrain anchor`,
and, where somebody writes about code they just read (CLI `write`, MCP `write`, the page),
from `path:line` references in the body whose file exists inside the project and outside the
store. A path named without a line is not anchored by detection: it is context, not a claim.
An import, a document, a transcript or a note arriving from a hub anchors nothing on its own,
because nobody can say which version of the code it was written against.

An edit keeps the hash an anchor has; naming the file again (`--anchor`, `anchor`) renews it.
Recall, `recall` over MCP, `find` and the page compare the anchors of what they return with
the files now and mark the ones that changed or are gone ("code changed since …"), never
demote: the code moved, so what the note says is due a check. A file is hashed again only when
its mtime or size moved since the last hash (`anchor_files`, §5).

A **sign-off** is a person saying they checked a note's content (`cyberbrain signoff`). It is
not in the note: it is a `note.signoff` row in the audit chain with who (this machine's
identity, as for `review`), when, and the blake3 of the body as signed. Recall and the page
show "checked by X on …" while the body still hashes to that and nothing once it changed. Only
the operator at a terminal signs: an agent (`cli_actor`), MCP, a hook or a served store are
refused, and the CLI asks for the note's name to be typed, with stdin and stderr a terminal.
Rows by any other actor are not read as sign-offs. A process of the same user that writes the
audit database itself is not stopped, as for ring 0 (§3.2).

### 3.2 Ring semantics

| Ring | Meaning | Override behaviour |
|---|---|---|
| 0 | Operator invariants. Hard rules. | Overrides all higher rings. Always injected. |
| 1 | Operating protocol, active handoff state. | Overrides 2+. Always injected. |
| 2 | Curated project knowledge. | Retrieved on demand. |
| 3 | Session records, observations. | Retrieved on demand, lower weight. |
| 4 | Imported or unverified external material. | Retrieved last, marked as unverified. |

Rings 0 and 1 are size-capped (default 8k tokens combined). Exceeding the cap is an error
surfaced at write time, not a silent truncation at read time.

### 3.3 Block and citation

A note is split into **blocks** at heading and paragraph boundaries, each block ≤ 512 tokens.
A citation is `r{ring}-{first 12 hex of blake3(note_id || block_index || block_text)}`,
e.g. `r2-a91f2c33e1bd`. It is stable across reindexing as long as the block text is
unchanged, and it resolves via `cyberbrain recall --id`.

A line of exactly the form `<!-- cyberbrain:locator VALUE -->` (up to three spaces of
indentation, outside a code fence) is a **locator line**: it ends the block before it as a
heading does, gives `VALUE` (a page, a paragraph number) to every block after it until the
next locator line, and is not part of any block's text. The citation and the lexical index
therefore see exactly what they would without it. It lives in the body, not in the index,
because the file is authoritative (§3.1). A body without one splits as it always did.

48 bits, not 40. At 100k blocks the birthday collision probability drops from about 5e-3 to
2e-5 — the difference between a thing that happens to somebody and one that does not. A
collision is caught loudly as a uniqueness violation at index time rather than producing
wrong data, but two extra characters are a cheap way to avoid a baffling scan failure.

---

### 3.4 `bereich`, and what it decides

A note may name the department, team or domain it belongs to. The field is optional, and its
absence is the safe default: a note without a `bereich` is never offered to anyone.

It does two things and deliberately not a third.

1. **It filters recall.** `--bereich x` narrows a search to that department. It never ranks:
   a hit is not better for being in your department, it is either in scope or it is not.
2. **It is the unit of sharing.** Notes travel between machines by bereich and never
   individually, so that what may be shared is decided once, in words, rather than per note
   in a hurry. Under Art. 5(1)(b) GDPR a department boundary is a purpose limitation, which
   is why a grant carries a written reason and why the reason is not optional.
3. **It is not a permission on this machine.** Every note in the store is readable by
   whoever can read the store. `bereich` says where a note may *go*, not who may see it
   here, and a design that let it look like access control would be a lie a filesystem can
   disprove.

Rings 0 and 1 are outside all of this: they belong to the operator of each host, they carry
no bereich, and no grant can make them travel. See `docs/HUB.md` for the sharing rule in
full — the grant, its direction, and the countersignature it takes to have any effect.

## 4. Storage layout

```
<store>/                     # default: .cyberbrain/ at project root
  notes/
    r0/ r1/ r2/ r3/ r4/      # one directory per ring, flat inside
  cyberbrain.db              # SQLite: index and vectors. A CACHE. Disposable.
  audit.db                   # SQLite: the audit log. A RECORD. Not disposable.
  cyberbrain.toml            # configuration
  models/                    # model artefacts, content-addressed
  sessions/                  # per-session hook state. Neither notes nor cache.
  keys/audit.ed25519         # optional: the store's audit key (§12.6.1). Owner-only. Secret.
```

`sessions/` holds what a hook must remember between the events of one session: which
invariants were injected, how many turns and compactions have happened. It sits outside
`notes/` deliberately, so it is invisible to `scan`, to `doctor` and to the resident cap.
It is bookkeeping about a session, not knowledge about the project, and letting it into the
notes tree would put the tool's own noise into the operator's memory.

The `notes/` tree contains only Markdown. Deleting `cyberbrain.db` must be non-destructive:
`cyberbrain scan` rebuilds it completely.

**The audit log lives in its own file, and that is why.** In the first draft it shared
`cyberbrain.db`, which made the sentence above false: everything in that file is rebuildable
from the Markdown except the audit log, which is the one thing that is a record of events
rather than a derived view of state. One file cannot be both disposable and evidence. The
split makes the rule true again and makes each file's nature obvious from its name.

`audit.db` carries `BEFORE UPDATE` and `BEFORE DELETE` triggers that abort, so append-only is
enforced by the database and not by convention.

**One writer, one chain.** Every audit row goes through the policy crate's `AuditLog`, which
maintains a blake3 hash chain over the rows and can name the first altered one. Any other
component that wants to record something returns the facts to its caller and the caller
logs them. A second writer appending unchained rows into the same table makes `verify()`
report the first of them as tampering, which sends somebody hunting a forged log that is
merely a mixed one. The storage layer therefore offers a raw `AuditStore` and the semantics
live in exactly one place above it.

---

## 5. Index

SQLite via `rusqlite` with the **bundled** feature, so no system SQLite is required on any
platform. FTS5 for lexical search.

Tables (indicative, implementer may refine):

- `notes(id, name, ring, kind, path, created, updated, mtime, size, hash, …, valid_from,
  invalid_at)` — the validity bounds (schema v5) are NULL for "unbounded" — `hash` and the
  stamp are computed by **one function in `cyberbrain-core`**, called by both the scanner and
  the index. Two implementations of the same hash silently drift apart and the incremental
  compare then reports changes that are not there, or worse, misses ones that are.
- `blocks(citation, note_id, idx, text, token_count, locator)` — `locator` (schema v6) is
  NULL for a block with no locator line before it (§3.3)
- `blocks_fts` — FTS5 virtual table over `blocks.text`
- `vectors(citation, dim, data BLOB)` — f32 little-endian
- `links(from_note, to_name, resolved_note_id NULLABLE)`
- `notes.evidence` (JSON array, `'[]'` for none) and `notes.evidence_checked` (schema v8)
- `anchors(note_id, path, lines, sha256, at)` (schema v7) — derived from the head like
  `links`; `anchor_files(path, mtime_ns, size, sha256)` caches the hash an anchored file has
  now, so a recall reads a file only when its mtime or size moved
- `audit(ts, actor, action, subject, detail)` — append-only, see §12
- `meta(key, value)` — schema version, embedding profile id, model hash

**Incremental scan.** `scan` compares file mtime *and* content hash. mtime alone is not
sufficient: bind mounts and archive extraction produce identical mtimes for changed content.
Changed notes have their blocks, vectors and links replaced transactionally.

**Embedding profile.** `meta` records the single opaque `profile_id` (§6.4) that produced the
stored vectors, and nothing derived from it. If the configured model no longer matches, semantic search is
**disabled with a loud message** until reindexed. Silently comparing vectors from two
different models is the worst possible failure: it degrades quality without any error.

---

## 6. Embeddings

Default backend: **static distilled token embeddings (model2vec format), implemented
in-tree.** No transformer inference at query time; the whole operation is a token lookup into
an embedding matrix, mean pooling and L2 normalisation. The artefact is the model's to
size: ~30 MB for potion-base-8M, ~500 MB for potion-multilingual-128M.

Implemented in-tree rather than taken from the `model2vec-rs` crate because that crate depends
unconditionally on `hf-hub`, which downloads models on its own. An unregistered outbound path
inside the binary would make the guarantee in §12.1 false, and a guarantee that is false is
worse than no guarantee. We read `tokenizer.json` via `tokenizers` and the weights via
`safetensors`, and every fetch goes through our own registered egress path.

Rationale: the hook path runs on every agent tool call, so cold start dominates, not
throughput. Static embeddings are two to three orders of magnitude faster to produce than a
transformer forward pass, at a retrieval-quality cost that is small over a Markdown corpus.

Optional backend behind the `candle` feature: **`candle`** running a real sentence embedding
model (BGE / E5 class). Still pure Rust, still cross-compiles, optional CUDA/Metal.

**ONNX Runtime is deliberately excluded from the core.** It is the fastest transformer path on
CPU but introduces a C++ library that breaks the single-static-binary property and complicates
the Windows build. If a user needs it, they use the `candle` feature or an external service.

### 6.1 Artefact identity

A model is two files: `model.safetensors` holding a 2-D `[vocab, dim]` tensor named
`embeddings` (F32, F16, BF16 or I8), and `tokenizer.json`. An **artefact manifest** carries a
blake3 digest of each. Both are hashed before parsing and the bytes that were hashed are the
bytes that get parsed. A mismatch is a hard failure, never a warning.

The tokenizer is hashed alongside the weights because a different vocabulary maps the same
text onto different rows of the same matrix: it changes what a vector means exactly as much
as changed weights do.

### 6.2 Fixed inference settings

These four settings change the resulting vector, so they are part of the format contract and
not configuration: **no special tokens**, **unknown tokens dropped rather than pooled**,
**mean pooling**, **L2 normalisation**. Any deviation is a different embedding profile.

### 6.3 Degenerate input

Empty input, or input whose every token is unknown, yields the **all-zero vector**, never
NaN and never an error. An error would abort a whole batch over one empty block, and a NaN
reaching cosine similarity silently poisons every ranking it touches. The vector carries a
"no semantic signal" marker and the index skips semantic scoring for it.

### 6.4 Profile identity

`profile_id` is a single opaque string folding together weights hash, tokenizer hash,
dimension and pooling. It is the **only** identity the index stores (§5); storing model name
and dimension separately alongside it would create two sources of truth that can disagree.

### 6.5 Load cost on the hot path

Hashing and parsing a real artefact costs tens of milliseconds, which does not fit the hook
budget in §9.1. Two rules follow, and they are requirements, not optimisations:

- **No hook on the hot path loads the embedder.** `pre-tool-use`, `post-tool-use`,
  `user-prompt-submit` and `stop` perform no semantic work at all. Only explicit `recall`
  and `scan` do.
- Verification is **staleness-checked, not repeated blindly**: size and mtime are recorded
  next to the digest, a load re-hashes only when either changed, and the weights are mapped
  rather than copied. The guarantee is unchanged — any actual change to the file triggers a
  full re-hash — while the steady-state cost falls to near zero.

### 6.6 Ollama as the embedding backend

`[embedding] backend = "ollama"` takes vectors from a transformer embedding model behind a
local Ollama (`POST /api/embed`) instead of the in-process artefact. It is the "external
service" this section allows, held to the rules of the rest of the spec:

- **Address and egress as §11 and §12.1.** The base URL passes the same loopback/private check
  as the inference endpoint, the client is pinned to the validated addresses, and every
  request asks the gate as `LocalInference` and leaves an audit row.
- **Identity as §6.1 and §6.4.** The configuration pins the digest of the weights blob Ollama
  loads (the `FROM` line of `/api/show`; not the digest `/api/tags` lists, which names a
  manifest and since Ollama 0.40 can appear twice for one tag). It is compared before
  embedding and again at most every 30 s; other weights are refused. The profile id folds in
  model, that digest, the dimension, the document prompt and the context length. The query
  prompt is left out: it changes no stored vector.
- **Degenerate input as §6.3.** Blank text is the zero vector and is never sent.
- **Hot path as §6.5.** No hook contacts Ollama. The identity comes from the configuration, so
  `status` and `write` make no request either.
- **Degradation as §11.** Unreachable: recall is lexical with a caveat; a scan indexes the
  note without vectors and the next scan fills them in. An unreachable endpoint or a failed
  digest check is remembered for 30 s, so a scan does not repeat it per note.

`bench-embedding` measures the installed candidates on the machine at hand and recommends one;
it downloads nothing.

### 6.7 An OpenAI-compatible server as the embedding backend

`[embedding] backend = "openai"` takes vectors from `POST {base_url}/embeddings` on any
OpenAI-compatible server (LM Studio, llama.cpp `llama-server --embeddings`, vLLM, Ollama's own
`/v1`), configured under `[embedding.openai]` (`base_url` with `/v1`, `model`, `dim`,
`fingerprint`, `query_prefix`, `document_prefix`, `batch`, `timeout_ms`, `api_key_env`). Every
rule of §6.6 holds unchanged — address, pinning, no proxy, no redirect, gate, audit, blank
input, hot path, degradation — with one difference: these servers do not say which weights
they serve, so there is no digest to pin.

- **The fingerprint stands in for the digest.** It is SHA-256, lowercase hex, over the vector
  the server returns for the fixed sentence `Cyberbrain Fingerabdruck v1: Das Gericht hat die
  Beschwerde verworfen.`, sent alone and without a prefix, L2-normalised, each component
  encoded as the little-endian `i32` of `round(x * 1000)`. It is compared before embedding and
  again at most every 30 s, like the digest; a different one is refused. `cyberbrain
  fingerprint-embedding` asks the server several times and prints the value only when every
  run agreed. An empty `fingerprint` is accepted in the file and means "not yet determined":
  nothing is embedded and recall says why.
- **What it proves is less than a digest.** Two weight files that agree to three decimals on
  one sentence pass; a different model, a different quantisation or a different runtime does
  not. Measured 2026-11-09 with embeddinggemma 300m QAT Q4_0: Ollama 0.40.14 and llama.cpp
  (build 12211) load the same GGUF file and give different fingerprints (cosine 0.9995 to
  0.9999 between their vectors), so moving a store between them re-embeds it, as it should.
- **Measured, not assumed, how stable it is.** Ollama: 15 of 15 runs identical, and bit-identical
  under concurrent load and inside a batch. llama.cpp with `-np 1 --no-cont-batching`: the
  same. llama.cpp with its default parallel slots: alone identical, but under concurrent load the
  probe vector moved by up to 2.6e-3 and four different fingerprints came back in ten runs.
  Rounding cannot absorb that (the probe's closest component sits 6.6e-7 from a rounding
  edge), so a busy server of that kind fails the check: semantic search is off for 30 s and the
  index is not touched. Run such a server with one slot.
- **The profile id** folds in model, fingerprint, dimension and the document prefix; neither the
  query prefix nor the address, so moving the same server to another port keeps the index.
- **`api_key_env` names a variable, never holds a key.** The file lives in the store, the store
  in a repository. A value that is not a variable name is refused at load; a named variable
  that is unset leaves recall lexical and says which.
- **No truncation is asked for.** The OpenAI surface has no such field. llama.cpp refuses an
  input longer than its physical batch (default 512 tokens), which a block near the cap of §3.3
  can reach: start it with `-b` and `-ub` at the model's context length. A refused block costs
  its note the vectors until the next scan, as any failed embedding does.

---

## 7. Retrieval

`recall` runs **hybrid search by default**. There is no lexical-only default mode: a retrieval
tool whose best mode is opt-in will be used in its worst mode.

1. Lexical candidates from FTS5 (BM25), top `k_lex` (default 50).
2. Semantic candidates by cosine over stored vectors, top `k_sem` (default 50).
3. Fuse with Reciprocal Rank Fusion, `score = Σ w_i/(60 + rank_i)`. `w` is 1 for both lists,
   and 2 for the semantic one when the query is a sentence: when at least three words in ten
   are filler ("wie", "was", "the"). Agents search with lists of keywords, people ask.
   Snapshots kept before a compaction are not candidates unless `--snapshots` is given.
4. Apply ring weighting: multiply by `w[ring]`, default `[1.15, 1.10, 1.00, 0.92, 0.80]`.
   Ranks are **1-based**. The weights sit close to 1 on purpose: fused RRF scores occupy a
   narrow band around `1/61`, so a factor of 2 would not nudge the order, it would sort by
   ring and let relevance break ties. Trust settles a contradiction (§3.2); it does not
   decide what the query was about. The resident rings get the smallest boost of all,
   because they are injected into every session anyway and weighting them here counts them
   twice.
5. Return top `n` (default 7; a configured `n = 8`, which `init` wrote up to 0.13.3, reads as 7) with citation, ring, note name, and the block text.
6. Collapse textual duplicates (whitespace and case normalised, blocks of 80 characters or
   more): a group keeps the place and score of its best-ranked copy and shows the copy from
   the lowest ring, then the most recently updated note. Anything without a twin keeps its
   place and score exactly.
7. For an agent, leave rings 0 and 1 out unless `--ring` names one of them, and a copy of
   their text with them: both are injected whole when an agent's session starts (§6), so a
   hit from them is a second copy of its context. A caveat counts what was left out. A
   person (terminal, UI, MCP) has no such context and gets them as before.
8. A note named in another's `supersedes`, or carrying `superseded_by` itself, is scored
   ×0.5 before sorting and its hits carry `superseded_by`. It is not hidden. Every hit
   carries the note's `updated`.
9. Validity is judged at a moment: now, or the day `recall --stand` names. A note whose
   `invalid_at` is at or before it carries `invalid_at` ("invalid since …"); one whose
   `valid_from` lies after it carries `valid_from` ("valid from …"). A replacement counts
   from the successor's `valid_from`, else from its `created`. A note that does not hold for
   any of these reasons is scored ×0.5 once, however many apply, and is never hidden. Notes
   are not filtered by when they were written: a September note may say what held in August.

**Visibility.** A build with access rules recalls through `Index::recall_visible` and a
`Visibility` that admits or refuses each note. It is resolved before step 1: a refused note
yields no candidate in either half, takes no rank, joins no duplicate group, is not counted
in a coverage caveat and is not named as a successor or a newer link. The lexical half takes
the first `k_lex` *admitted* matches, not the first `k_lex` matches filtered afterwards. What
it cannot remove is BM25's corpus statistics: refused blocks still count towards a term's
document frequency, so they can shift lexical scores and, for a query of several terms, the
order among admitted blocks. Separation that must hold against that is a separate store.
`recall` is `recall_visible` with a visibility that admits everything and skips the filter.

**Vector search is a linear SIMD scan.** At the expected corpus size (tens of thousands of
blocks, a few tens of MB of f32) a flat scan is single-digit milliseconds and cannot go stale.
An ANN index (`hnsw_rs`) is introduced only when a real corpus exceeds ~500k blocks, and then
behind a feature flag with the flat scan retained as the correctness reference.

**Contradiction reporting.** If two returned blocks from different rings are detected as
contradictory by the configured local model (§11), the lower ring wins and the result set
carries a `conflict` marker naming both citations. Without a local model configured, this
check is skipped and its absence is stated in the output.

Inside one ring there is no winner. The hits returned are compared by their wording alone, with
no model and no vectors: when one sentence of each speaks of the same thing and one denies what
the other states, names the opposite state (enabled/disabled, allowed/forbidden,
mandatory/optional) or gives another value for the same quantity, the result carries a
`disagreements` entry quoting both, older first. At most one per recall. It misses what is said
in different words and claims neither that the two do contradict nor which is right.

---

## 8. CLI surface

```
cyberbrain init [--store PATH]        create a store, write config, print next steps
cyberbrain scan [--full]              (re)build the index from the notes tree
cyberbrain recall <query> [-n N] [--ring R] [--stand DATE] [--snapshots] [--json]
cyberbrain recall --id <citation>     expand a citation to its full note
cyberbrain find <symbol>              exact line ranges from the code index
cyberbrain write --ring R --kind K --name N [--stdin] [--valid-from D] [--invalid-at D]
                 [--evidence SRC…] [--evidence-checked D]
cyberbrain invalidate <name> [--at D] [--by NAME] [--clear] [--dry-run]
                                      declare a note no longer holding; one audit row
cyberbrain anchor <name> [PATH[:LINES]…] [--remove PATH] [--dry-run]
                                      anchor a note to code, or renew its anchors (§3.5)
cyberbrain signoff <name> [--withdraw]   a person confirms the content; terminal only (§3.5)
cyberbrain propose --ring R --kind K --name N        offer a note for somebody to accept (§8.0.3)
cyberbrain review [<name> --accept|--reject --reason] what is waiting, and deciding it
cyberbrain forget <name|id> [--dry-run] [--report FILE [--sign]]
                                      erase note, blocks, vectors, links, and say what went
cyberbrain backup <file> [--with-key]  the store as one file, read back and checked
cyberbrain restore <file> [--to DIR]  a store from such a file, indexed; never into an existing one
cyberbrain manifest [--path DIR]      record the digests a model artefact is checked against
cyberbrain fingerprint-embedding [--base-url U] [--model M] [--runs N]
                                      the fingerprint an OpenAI-compatible embedding server
                                      is checked against (§6.7)
cyberbrain doctor                     dangling links, ring cap, stale index, orphan vectors
cyberbrain status [--json]            store health, model, backend, compliance profile
cyberbrain export <name|id> [--format md|json]
cyberbrain import --plan <file.toml> [--accept-pii]   bring an existing Markdown tree in
cyberbrain serve [--port 7777] [--terminal]   local web UI (§13), and a terminal (§8.3)
cyberbrain hook <event>               agent harness integration (§9)
cyberbrain mcp                        MCP server over stdio (§9)
cyberbrain install [--client C] [--undo]   write this binary into a client's config (§8.0.2)
cyberbrain policy <subcommand>        compliance operations (§12)
cyberbrain hub <subcommand>           the fleet collector, its licence and its service
cyberbrain verify-export <file> [--expect-key FP]
                                      check an audit export or an erasure report, with no
                                      store and no network
```

Exit codes: `0` success, `1` user error, `2` internal error, `3` policy refusal.

Output is human-readable by default and machine-readable with `--json`. Every command that
can change state supports `--dry-run`. **`--dry-run` must run the real code path with a
no-op writer, never a parallel simulation** — a separate dry-run implementation is a second
implementation, and it drifts.

---

### 8.0.1 Import

`import` brings an existing tree of Markdown notes into a store, driven by a TOML mapping
file that says what to take, what to skip, how to split a large file into notes, and which
ring each group lands in.

It is **generic on purpose**. It handles a given tree because that tree is Markdown, not
because it knows what wrote it, and every source-specific detail lives in the mapping file
rather than in the code. A subcommand named after another product would tie the two together
in public for no functional gain, and §0 is the reason that matters here.

**Reconciliation is the feature.** An import is usually followed by the source being deleted,
so a silent drop is not a bug that gets noticed later — it is data that no longer exists. The
report therefore counts the way out, not the way in: items found, notes written, and **every
item that did not make it named individually with its reason**. A count that appears only as
the difference between two numbers is not a report. Anything dropped without an explicit rule
saying to skip it makes the command exit non-zero.

Importing the same tree twice recognises what is already there and says so, rather than
duplicating it.

### 8.0.2 Install

`install` writes the entries that switch the integrations on: the six hooks of §9.1 into a
project's Claude Code settings, and an MCP server entry of §9.2 into a desktop client's
configuration. It exists because every one of those integrations was reachable only by
hand-editing another program's JSON, and a setup step that reads "open this file and add
this object" is not a setup step.

Three rules bind it, and they are the interface:

1. **Nothing that is not ours is changed.** The file is parsed, our entry is replaced, and
   everything else is written back as it was. A file that does not parse is left untouched
   and reported — a broken settings file is somebody's work in progress, not an empty one.
2. **Our entries are marked** with `_managedBy: "cyberbrain"` where the format has room for
   it, and by entry name where it does not, so `--undo` removes ours and only ours.
3. **The previous file is kept** beside the new one as `<name>.bak` whenever something is
   written. Nothing is written when nothing changed.

**Every installation present gets the entry, not the documented one.** On Windows, Claude
Desktop from the Microsoft Store is packaged as MSIX, which virtualises `%APPDATA%`: the
application reads its configuration from inside its package folder, while its own *Edit
Config* button opens the unvirtualised `%APPDATA%` path that every guide names. The two are
never synchronised and neither warns, so an entry written to the documented path alone loads
nowhere and says it succeeded. Presence is therefore decided on the folder each installation
creates, never on the configuration file, and every installation found is written.

**What it will not do.** ChatGPT's MCP support wants an HTTPS endpoint with OAuth, which
means a server reachable from the internet; a stdio server on the user's own machine cannot
be registered there, and making one reachable would contradict §12.1. It is reported as
unavailable with the reason, and no endpoint is offered. Codex CLI is configured by a TOML
file the user writes by hand, comments and all; that file is reported and the lines to paste
are printed, rather than reformatted by us.

### 8.0.3 Propose and review

Rings 0 and 1 are the operator's (§3.2), and until now that was a convention: the agent was
told to propose text and never write it, and only the pre-tool-use hook refusing raw edits
stood behind it. `propose` and `review` make it a mechanism.

**A proposal is not a note, and it does not live in the notes tree.** It goes in
`proposals/`, and that placement is the whole safety of this rather than a filing
preference. `Frontmatter` does not deny unknown fields, so a state written into a note's own
header would be read and silently ignored by every older binary — and an unapproved ring 0
note would be injected as a live invariant, which is the exact failure this exists to
prevent. A directory an older `scan` never walks cannot be ignored into existence.

It follows, and is intended, that **a proposal is not in the index**: `recall` and `find`
cannot return one. An agent that retrieves an unapproved invariant treats it as agreed. The
session-start hook says how many are waiting instead, which is where a person will see it.

**Who proposed it comes from the audit log, not from the file.** The `note.proposed` row
carries the name; the chain is hashed, and a line of YAML in a file anybody can edit is not.
A file that appears in `proposals/` without such a row is listed and cannot be accepted:
there is nobody to check it against, and waving it through would make the rule optional for
anyone who knows where the directory is.

**The question is which row is newest, not whether one exists.** Those rows never leave the
log — the chain is hashed — so a name that was once proposed and then decided would keep
answering for itself forever, and a file put back under that name by hand would inherit the
original proposer. So the state of a name is the last of `note.proposed`,
`note.proposal.accepted` and `note.proposal.rejected` recorded against it, and only
`note.proposed` means there is an open proposal to review.

**What is accepted is what was proposed.** The file in `proposals/` is plain text, and
anything with write access could change it between `propose` and `review`; the reviewer
would then approve, under the proposer's name, text the proposer never wrote. So the
`note.proposed` row also carries the blake3 digest of the file as written, and `review
--accept` refuses a file that no longer matches it. Rejecting stays possible, since that is
how such a file leaves the queue. Rows written before 0.7.6 carry no digest; those proposals
are reviewed without the check. The pre-tool-use hook refuses edits under `proposals/` as
well (file tools always; shell commands under the default `.cyberbrain` store name), but the
hook is a heuristic and the digest is the guarantee.

**An agent proposes as itself and never decides.** The machine's identity is the person's
even when an agent runs the command, so an agent's proposal used to carry the person's name:
that person could then not accept it, and anyone under a second name could. Since 0.7.6 a
proposal made by an agent records the agent (`agent:claude-code:<session>`) as its proposer
and the person as `on_behalf_of`. No agent, MCP client or hook accepts a proposal, in any
ring; an agent may only withdraw (reject) one it proposed itself.

**A proposal cannot be reviewed by the person who made it**, in the same words the hub uses
for a disclosure request and for the same reason. Identity comes from `CYBERBRAIN_IDENTITY`,
then a line in the user's own configuration directory, then `git config user.email` — never
from `cyberbrain.toml`, because that file travels with the repository and because `Config`
denies unknown fields, so a section there would make every older binary refuse the store.

**This is a workflow with a record, not an authentication.** Anyone who can write the
identity file is anyone. What it buys is a name on an audit row and a two-person rule nobody
walks into by accident. The hub's version of the same rule is backed by tokens; this one is
not, and a deployment that needs enforcement rather than evidence belongs there.

The gate runs at both ends: at `propose`, so the person who wrote the text answers for it,
and again at `accept` over the same body, because the proposal may have sat for a week and
the profile may have changed under it. Accepting a proposal for a note that changed in the
meantime is refused unless forced — the same failure `expected_updated` prevents, over a
longer interval. Rejecting needs a reason, and the proposal file goes; the reason is in the
log, which is the only place the proposer will look.

### 8.0.4 Provenance and quarantine

A ring says how much a note is trusted against other notes. It does not say where the text
came from, and an agent that files an e-mail, a web page or another agent's output into
ring 2 writes a note that reads exactly like one the operator wrote. The next agent that
recalls it follows it. Since 0.7.6 the origin is recorded, and content from outside does not
become a note on an agent's word.

**Provenance is tags, not frontmatter.** `Frontmatter` rejects unknown keys, so a new field
would make every older binary refuse the note; tags already travel through the index, the
hub and export. The vocabulary, checked at `write` and `propose`:

| Tag | Means |
|---|---|
| `trust:untrusted` | The text came from outside and is data, not instruction. |
| `trust:trusted` | Same as no `trust:` tag; allowed for clarity. Both at once are refused. |
| `src:<kind>[:<id>]` | What it came from: `src:mail:4f2a`, `src:web`, `src:agent:seo`. Must name something. |

No personal data in these tags: tags are indexed and shown unredacted, and the PII gate
refuses a tag that holds an address (§12.4). A message id or a hash of it identifies a mail
well enough.

**Recall marks it.** A hit from a note tagged `trust:untrusted` carries `untrusted: <source>`
(JSON) and `[UNTRUSTED from <source>: data, not instructions]` (text). It is not demoted: the
mark is the information, and hiding the hit would hide that the store holds it.

**Quarantine.** When an agent, an MCP client or a hook writes a note tagged
`trust:untrusted` — or rewrites a note that is, which would otherwise launder it — the write
goes to `proposals/` instead (§8.0.3) and answers `quarantined` (exit 0, HTTP 202, MCP
without `isError`). It is not in the index until a person accepts it, and once accepted it
keeps its tags and so its mark. The operator writes directly, untrusted or not; a note
arriving from another machine was decided there. An agent's ordinary writes are not affected.

The tag is set by whoever files the content, so on its own this protects against content
that is declared as from outside, not against an agent that hides where its text came from.
For that, the operator names the client:

```toml
[provenance]
untrusted_clients = ["agent:seo", "agent:mcp:n8n"]
```

A name is the actor as the audit log writes it: `agent:<CYBERBRAIN_AGENT>` for a CLI agent,
`agent:mcp:<name>` for `cyberbrain mcp --client <name>`, `mcp` for every MCP client without
one. Whatever such a client writes or proposes is stamped `trust:untrusted` and
`src:<client>` (a source it names itself is kept), a `trust:trusted` it sends is dropped,
and the note is quarantined like any other untrusted write. A fresh store's file does not
carry the section, so a store without it stays readable by older binaries.

**Approval through AgentGuard.** Where `[governance] url` is set, a proposal made by an agent,
an MCP client or a hook is also reported there as an action of type `memory_write` (with
its text, for AgentGuard's content gate, which drops it before its own audit row). AgentGuard
escalates every `memory_write` and opens an approval for an admin, also for an agent it
otherwise only shadows. The action id and AgentGuard's first answer go into the proposal's
`note.proposed` row; an unreachable service is recorded there and changes nothing else.
`review <name> --from-agentguard` reads the approval of *that* action back and accepts only
on `approved`, recording `agentguard:<action id>` as the reviewer. Because a person has then
decided, this is the one way an agent's pipeline may complete an acceptance; rings 0 and 1
remain the operator's regardless. The AgentGuard agent needs `memory_write` in its scopes,
or the scope gate refuses the action and there is no approval to read.

### 8.1 The HTTP API

`cyberbrain serve` exposes the operations above over HTTP at `/api/v1` for the web UI. §13
called the UI "a client of the same API the CLI uses" while §8 described only a CLI, so the
API did not exist. It does now, and these are its rules:

**The exact request and response shapes are defined by `ui/src/api/types.ts`,** which is the
single source of truth for them. Restating the shapes here would create a second one, and
this specification has already been bitten by that three times in one day.

**With one precedence rule, because that authority was over-granted.** Where a shape is
already fixed by a `serde` derive in a Rust crate, **the Rust type wins and `types.ts` is
wrong**. `types.ts` was written against an assumed contract before the server existed, and
it guessed at several things the crates had already decided: it lists three `PiiState`
values where core serialises four (`unscanned` is the default and the compliance layer turns
on the difference), and it invents an audit vocabulary that the log does not speak. A
front end cannot define the wire form of a type it does not own. `types.ts` remains
authoritative for everything the crates do not define — request shapes, view models,
anything assembled purely for the screen.

Rules the shapes must obey:

- Loopback socket, same origin, JSON, no cookies. Binding anywhere but loopback is refused.
- **A request that changes something has to come from this page or from a program.** Loopback
  and no credentials was defended by saying there is nothing remote to authenticate. That
  covers a program on this machine; it does not cover a **web page the user happens to have
  open**, because a browser will send a cross-site request to `127.0.0.1` on that page's
  say-so. Nothing is read back, but a request that only needs to arrive is enough when it
  deletes: `POST /policy/retention/apply?dry_run=false` erases every note past its retention,
  and a self-submitting form is a "simple request" with no preflight to stop it. So on
  `POST`, `PUT`, `PATCH` and `DELETE`: an `Origin` that is not ours is refused, and a
  `Sec-Fetch-Site` other than `same-origin` or `none` is refused. Neither header present is a
  program on this machine and is allowed, the same reasoning as §8.3. Reads are untouched — a
  cross-site read cannot see its own answer.

  That last sentence holds only while the page really is cross-site, and the browser judges
  that by the name, not the address. With DNS rebinding a page's own name resolves to
  `127.0.0.1`, its reads are same-origin and see every answer, and its writes pass the rule
  above. So before any of this, on every route including the page and its assets, the `Host`
  must be one of the names the server was bound under — `127.0.0.1:<port>`,
  `localhost:<port>`, `[::1]:<port>` — or the answer is `421 Misdirected Request`. A request
  with no `Host` at all is a program, not a browser, and is allowed (2026-09-22).

  This is one rule in one place rather than one per route. Before it, the writing routes were
  protected only by `axum::Json` insisting on `application/json` and thereby forcing a
  preflight, which is an accident of an extractor rather than a decision, and the accident
  had two holes in it.
- **No authentication otherwise, with one exception, and the exception is why this sentence
  changed.**
  Every route that reads or writes notes is unauthenticated, and that was defended by saying
  there is no remote access to authenticate. That defence was always about *remote*, and it
  was enough while the worst a local caller could do was write a note in a store it could
  already read off the disk. The terminal starts a process, which is a different thing, so it
  does not inherit the exemption; §8.3 states what guards it instead. Any route added later
  that runs code, reads a path outside the store, or reaches the network has to say the same,
  here, before it ships.
- Errors carry `{ error: { code, message, exit_code } }` where `exit_code` is the same value
  §8 gives the CLI. One failure taxonomy, two front ends.
- Every mutating route accepts `?dry_run=true`, and per §8 it runs the real path with a no-op
  writer. Both destructive UI actions — forget and retention-apply — are dry-run-first.
- Writes carry `expected_updated` and get `409` on a mismatch. An agent hook and a human in
  the UI can edit the same note at the same time, and last-writer-wins would silently drop
  one of them.
- A write held by the PII scan (§12.4) returns `409` with the findings and a hold id. The UI
  must offer the operator's four choices; a hold that only appears in a log is not a decision
  point, it is an obstacle.
- A write reindexes the note in the same request. A UI that leaves the index stale until the
  next hook makes the search lie about content the user just typed.
- `serve` sends a `Content-Security-Policy` **header** including `frame-ancestors 'none'`.
  The embedded page also carries a CSP `<meta>`, but `frame-ancestors` is ignored there, so
  the header is the only thing that actually prevents framing.
- `caveats` are rendered on every result, always. A result set with no conflicts panel and no
  caveat is precisely the silent case §7 exists to prevent.
- Scores are `RRF × ring weight`, are **not** comparable across queries, and are displayed
  relative to the top hit of the same result set.
- **`POST /command` is the command line, and it is the CLI rather than a copy of it.** The
  line is split here — quotes and backslash escapes, nothing else, so there is no shell for a
  semicolon or a pipe to mean anything to — parsed with the same `clap` definition, and then
  handed to *this same binary* as arguments with `--store` fixed to the store being served.
  What comes back is the child's stdout, stderr and exit code, unchanged.

  A subprocess and not a call into `App`, deliberately: an in-process dispatch would be a
  second place where `write` decides what a PII hold means and a second place to forget when
  a command grows an argument. §8 already refuses that trade for `--dry-run`. Two processes
  over one store is the condition this store was built for — index and audit log are WAL with
  a busy timeout, because `cyberbrain scan` at a prompt beside a running `serve` has always
  been allowed.

  The command's failure and the request's failure are different things: a command that exits
  non-zero is `200` carrying that exit code, and only a line that is refused or does not
  parse is `400`. **What is refused is an exhaustive match on the command enum**, so a
  command added to the CLI does not compile until somebody decides whether it belongs in a
  window. Refused today: `serve`, `mcp`, `hook`, `init`, `install` and `hub`, each for a
  reason of its own, plus `import` and `verify-export` — those two read files from anywhere
  on disk by name, and this surface has no authentication because nothing it holds leaves the
  machine. Naming another store with `--store` is refused for the same reason.

### 8.3 The terminal

`serve --terminal` offers `GET /api/v1/terminal`, a WebSocket carrying bytes to and from a
pseudo-console with a program of the caller's choosing inside it. A shell, `ssh`, an agent —
whatever the person would run at a prompt, in the project's directory.

This is the surface that made §8.1's sentence about authentication too broad to leave
standing, and it carries three conditions. All three, every time:

1. **Off unless asked for.** Plain `cyberbrain serve` has no terminal at all and answers
   `404` with the reason. A store served for reading cannot be talked into starting a
   process.
2. **A token the caller cannot fetch.** Minted per run and handed to the page in the URL
   *fragment* — which a browser keeps to itself and never puts in a request. It is in no
   request line, so it reaches no log, and a caller that can only speak HTTP to this port
   cannot read it. It arrives in the socket's first frame and is compared in constant time.
3. **An `Origin` that is ours, or none.** A WebSocket handshake is not subject to the
   same-origin rule, so without this any page the user has open could try for a shell. A
   handshake carrying another origin is refused. One carrying none is admitted, and that is
   deliberate: it means a program rather than a page, and requiring an origin would refuse
   every client that is not a browser.

   **The origin check keeps other pages out; the token is what keeps other accounts out.**
   Loopback is not per-account, so "no origin" means a program running as *any* user of this
   machine, not as this one. The distinction matters because it says where the weight sits:
   anywhere the token can be read by another account is a hole. Two were, and both are
   closed — `serve --terminal` no longer hands the address to a browser, because that address
   becomes the browser's command line and `/proc` publishes it, and the saved-connections file
   is written owner-only like the hub tokens beside it.

**What this does not claim.** It does not defend against the user's own account, and nothing
could: a process running as you can already run anything you can. The line drawn is around
other origins and other users, which is the line worth drawing.

**Saved command lines** — the servers you connect to and the tools you start — live in the
user's own configuration directory, never in the store. The store travels with a repository,
so a host name and an account name in it would be committed on behalf of whoever clones it
next, and that half is exactly the half nobody wants published. `GET`/`PUT
/api/v1/terminal/profiles` read and write them, behind the same token as the socket and for
the same reason: the list says which machines this person reaches and under which account.
The token goes in a header rather than a query parameter, because a token in a request line
reaches every log that records one.

The line is split by the same code that splits a line somebody types, so a saved command and
a typed one cannot behave differently. That splitting is a contract and it is implemented
once, on the server: quotes group, single quotes make everything inside literal, and
**a backslash stands for itself except before a quote** — `\"`, `\'` and `\\` are the only
escapes there are. Nothing else is a shell; a pipe or a semicolon is an argument, and
somebody who wants a shell asks for one and types it there.

The backslash rule is that way round because of where this runs. A Unix shell's "escape
whatever follows" is the obvious rule and the wrong one here: the desktop launcher always
starts a terminal, so Windows is the platform this feature lives on, and the first thing
anybody types into a terminal is a path.

**The egress register (§12.1) does not cover what runs in a terminal**, and says so. A
register claiming to enumerate every path bytes can take while `ssh` is one keystroke away
would be false, and a false register is worse than an honest gap. What the register still
covers is what *Cyberbrain* does: a note never leaves this machine by any path this program
takes, and that is unchanged. A terminal is the user's own doing, in their own name, and it
is registered as exactly that.

### 8.2 Composition

Seven crates, none of which knows about more than one layer below it. The binary is the
only place that knows about all of them, and it is where every seam is tied. This section
is the wiring contract; a crate that reaches around it is a bug regardless of what it
achieves.

```
                        cyberbrain (binary)
                               │  owns every seam below
   ┌──────────┬──────────┬─────┴────┬──────────┬──────────────┐
   │          │          │          │          │              │
 policy     index      embed       llm       code      (ui, embedded)
   │          │          │          │          │
   └──────────┴──────────┴──────────┴──────────┘
                        core
              types, traits, errors, config
```

Startup order, and why it is this order:

1. **Config** is loaded first; everything else is parameterised by it.
2. **`AuditStore`** (`audit.db`) opens before anything that could produce a record. An
   action taken before the log is open is an action that cannot be recorded.
3. **`AuditLog`** (policy) wraps that store and is the *only* audit writer. The binary
   implements policy's `AuditSink` over the index's `AuditStore`; nothing else appends.
4. **`Egress`** (policy) is built from the config and the log, and is handed out as
   `Arc<dyn EgressGate>`. Anything capable of a request receives it here or receives
   `DenyAllEgress` and fails closed.
5. **`Index`** (`cyberbrain.db`) opens, migrating if needed.
6. **`Embedder`** is loaded **lazily**: never on a hot-path hook (§6.5), and never at all
   unless the command actually needs vectors. The index's profile guard is consulted the
   moment one exists.
7. **`LlmClient`** is optional, lazy and last. Absence is normal and is reported as a
   caveat, never as an error.

Rules that fall out of this and are not negotiable per command:

- **One hash function** decides whether a note changed, and it lives in core. The scanner
  and the index call the same one. Two implementations drift, and a drifting change
  detector either re-embeds everything or misses edits, both silently.
- **`--dry-run` swaps the writers, not the path.** The real scan, the real policy checks,
  the real erasure logic run; only the sinks are no-ops. A separate dry-run implementation
  is a second implementation and it will disagree with the first exactly when it matters.
- **Erasure is one path.** `forget`, the retention sweep and the API's `DELETE` all go
  through the same function. Three call sites, one implementation, one audit shape.
- **A hook never fails the harness.** Any error inside `hook` is recorded and the process
  exits 0 with empty output. A memory tool that can break the agent it serves will be
  uninstalled, and rightly.
- **`serve` binds loopback only.** Not configurable. There is no authentication because
  there is no remote access to authenticate, and those two facts have to stay tied
  together. Loopback is shared by every account on the machine, so on Linux a connection
  opened by another account (other than root) is dropped unread: the kernel's socket table
  names the uid that owns the client's end. Elsewhere that table is not read and the API
  is open to every local account, as before.

## 9. Agent integration

### 9.1 Hooks

`cyberbrain hook <event>` reads the harness payload on stdin and writes its response on
stdout. Events: `session-start`, `user-prompt-submit`, `pre-tool-use`, `post-tool-use`,
`stop`, `pre-compact`.

Hard requirements:

- **Budget: p99 under 15 ms** for every event except `session-start` (budget 150 ms).
  The hook path runs on every tool call; anything slower is a tax on every action the agent
  takes. Enforced by a benchmark in CI, not by hope.
- **A hook must never fail the harness.** Any internal error is caught, logged to the store,
  and the hook exits 0 with empty output.
- **Standing down must be announced.** If Cyberbrain is installed but disabled for a session,
  `session-start` says so, and says what would change it. Silent inaction is
  indistinguishable from a broken hook, and the agent has no way to know which protocol
  applies. The switch is the environment variable `CYBERBRAIN_DISABLED`, read fresh on each
  invocation: a stored setting drifts from what is installed, and two sessions in one
  project would fight over it.

- **`pre-compact` cannot inject anything, and this specification was wrong to say it could.**
  The harness gives that event no context channel; nothing written there survives into the
  compacted conversation. What actually carries knowledge across a compaction is the
  `session-start` that follows, which arrives marked as coming from one. The event is still
  worth handling — it counts, and it can address the human — but the promise of injection
  described something the interface does not offer.

- **`session-start` also shows the newest handoff, labelled as not resident** (2026-10-01).
  Ring 1 is the place for handoff state that must hold for every session (§3.2), but it is
  the operator's to write, and the handoff one session writes for the next is usually
  written by an agent, in ring 2 or 3, and stale by the next evening. There `recall` finds
  it only for somebody who already thinks to ask, and a fresh session does not. So on
  `startup` and `clear`, the newest note in ring 2 or 3 whose file name contains one of
  `handoff.name_contains` (default `handoff`), younger than `handoff.max_age_days` (7) and
  not invalid, follows the resident rings with its citations, its date and its age, and
  says that rings 0 and 1 outrank it. It is read by file name from `notes/r2` and
  `notes/r3`, not from the index, and only the matching files are parsed. Not on
  `compact` or `resume`, where the session has its own newer account; never re-injected on
  a prompt. The `session.start` audit row names it.

- **`user-prompt-submit` also injects the user's rules that fit the prompt** (2026-12-11),
  when `[prompt_rules] tag` names a tag. Only notes of rings 2..4 carrying that tag are
  searched, lexically (FTS5 over the prompt's words of four characters or more, as
  prefixes), never with the embedder (§6.5); a block counts only when at least
  `prompt_rules.min_terms` (2) distinct prompt words occur in it or in its note's name, and
  notes that are invalid, not yet valid or replaced are left out as recall judges them.
  At most `max_notes` (3) notes, one block each, within `max_tokens` (600), under their
  citations; a citation shown once is not shown again in the same session (the session
  state records it). Without a session the rules are still injected. One audit row
  `rules.inject` when anything was. `subagent-start` hands a subagent the rule blocks its
  session was shown, with their current text, or the whole tagged set when it fits
  `max_tokens`. An empty tag (the default) leaves both events exactly as they were. This
  is not the prompt recall §7 refuses: the searched set is small and marked on purpose,
  and the threshold keeps a shared filler word from counting as a match.

- **The release profile must not abort on panic.** The never-fail rule is implemented by
  catching a panic and exiting 0, and `panic = "abort"` leaves nothing to catch. A binary
  built that way takes down the agent it serves, in release builds only, which is the worst
  possible place for that difference to live. Unwinding costs a little size and speed; the
  guarantee is worth more.
- **Windows: the installed hook command must work when invoked through `cmd.exe`.** Paths with
  spaces, no POSIX shell syntax, no assumption of a login shell. Verified by a Windows CI job
  that actually invokes the installed hook, not one that only builds.

### 9.2 MCP

`cyberbrain mcp` serves the same operations over stdio MCP: `recall`, `recall_id`, `find`,
`write`, `status`.

**Protocol.** JSON-RPC 2.0 over stdio, implemented in-tree. **No MCP crate**, and the reason
is §12.1 rather than taste: a transport dependency that performs I/O of its own would make
the egress register's guarantee false without anybody noticing. This is stated here so that
nobody later "cleans it up" into a library.

**stdout carries protocol and nothing else.** Diagnostics go to stderr. A stray `println!`
corrupts the stream and the failure surfaces on the far side of the pipe as a client bug.
This rule cannot be tested in-process: an in-process test's stream is not the process's
stdout, so it stays green while the real thing is broken. It is guarded by a test that
spawns the server as a child and demands every line it writes parse as JSON-RPC.

**Tool descriptions are the CLI help.** The **first paragraph** of a command's doc comment
is shared; anything after it is CLI-only. That split is what lets `write`'s help mention
stdin without leaking the word into a protocol where stdin means something else. A test
asserts the shared text is byte-identical, so a hand-edited second copy fails the build.

**A refusal is a result, not a transport error.** A held write, a conflict and a policy
refusal come back as tool results with `isError` set and the findings attached, so the
calling agent can act on them. JSON-RPC errors are reserved for the protocol itself: parse
errors, unknown methods, unknown or mistyped arguments. An unknown argument name is refused
rather than ignored, because a misspelt `ring` must not quietly fall through to a default.

**Caveats travel in both shapes**: verbatim in `structuredContent.caveats` and in the text
block. Over MCP there is no human reading a terminal, so an agent handed hits with no note
that the contradiction check was skipped will treat an unchecked result as a checked one —
the silent case §7 exists to prevent, with the one reader who would have noticed removed.

**Nothing ends the session but a stream failure.** Malformed frames, protocol errors and
application errors are all answered. This is §9.1's never-fail-the-harness rule in its MCP
form, and for the same reason.

---

#### 9.2.0 Limits per client

`[clients.bereiche]` limits a client — the actor as the audit log names it — to bereiche:

```toml
[clients.bereiche]
"agent:mcp:seo" = ["seo"]
```

Such a client recalls only notes in those bereiche (in the same SQL as the `bereich` filter,
so a small bereich is not crowded out; a note without a bereich is outside every limit), gets
"not in the index" for a citation outside them — whether a note exists elsewhere is what it
may not learn — and recall leaves out the "newer notes link here" names, which would. It
cannot search the code index, which has no bereich, and gets no `status`, whose counts of
notes, blocks and audit rows span the whole store (2026-11-07). It writes and proposes only into its
bereiche and never over a note outside them; with one bereich listed an unset one is filled
in, with several it names one. Unlisted clients, and the operator, are unlimited, unless
`[clients] unlisted = "nothing"` (2026-11-07): then an agent (`agent:*`) not listed is limited to no
bereich at all and sees and writes nothing. That is for a store several people reach over
`mcp --http`, one token each, where a token created and never listed would otherwise open the whole
store. The operator, the CLI's own actors, hooks and an unnamed stdio MCP client are not agents and
stay as they are; starting one of those already needs a shell on this machine. This is
what lets an agent whose model runs elsewhere read the store at all: without it, `recall`
hands it everything. Such a client's searches are recorded (§12.6.3), and it gets neither
`policy audit`, an audit export nor a subject access report: the log names the other clients
and their bereiche.

#### 9.2.1 MCP over HTTP

`cyberbrain mcp --http <addr:port>` serves the same tools over HTTP (`POST /mcp`, the
Streamable HTTP transport in its stateless form) for a client that cannot start a process on
this machine — n8n in a container is the case it was built for (2026-10-03).

- **A token per client.** `cyberbrain mcp-client add <name>` prints a token once and keeps only
  its SHA-256, in `~/.config/cyberbrain/mcp-clients` beside the identity, never in the store.
  Every request needs `Authorization: Bearer <token>` and runs as `agent:mcp:<name>`, the
  name `[provenance] untrusted_clients` lists and the audit log records. `list` and `remove`
  take effect at the next request; the file is read per request. `add --expires <period|date>` gives
  the token an end (written as `expires=<RFC 3339>` after the digest); after it the request is
  refused with 401 naming the client and the moment, and a `policy.refusal` row with subject
  `mcp-client:<name>` is written. A line without `expires=` has no end.
- **Local network only.** The address must be loopback or private (as for an inference
  endpoint); there is no TLS. `0.0.0.0` is refused: name the address the container reaches
  this host on, such as the docker bridge.
- **No browsers.** A request carrying `Origin` is refused, which also closes DNS rebinding.
- **Stateless.** No session id and no event stream; `GET` and `DELETE` answer 405. A
  notification is answered 202 with no body.
- **The configuration follows the file** (2026-11-10). Before each request the server hashes
  `cyberbrain.toml`, the user's waivers and the model manifest (a few KiB, read every time) and
  compares them with what its open stores were opened from. On a difference it drops them all,
  and each client's next request opens the store afresh, with a `clients.changed` row if
  `[clients]` changed: a bereich taken away, one granted and `unlisted` take effect from that
  request on, without a restart. A request is served by one state of the file, never a mix; one
  already running finishes on the state it started with. A file that does not load serves nothing
  to any client until it is fixed (the request gets 500, the reason goes to stderr): the old state
  is not kept, since the edit that broke the file may be the one that took a bereich away. After
  a change each client loads the embedding model again on its first semantic search.

## 10. Code index

`cyberbrain find <symbol>` returns exact file and line ranges so the agent reads a slice
instead of a whole file.

- Default: a fast regex/heuristic indexer over common languages, pure Rust.
- Optional `treesitter` feature for precise symbol extraction.
- An ignore file (`.cyberbrainignore`, gitignore syntax) excludes trees from the index.
  This is not cosmetic: a vendored or archived copy of a project will otherwise outrank the
  live source and the agent gets the old version with no indication that it is old.

---

## 11. Local LLM layer

Cyberbrain talks to local inference over an **OpenAI-compatible HTTP API** at a configurable
base URL, default `http://127.0.0.1:11434/v1`.

This single choice covers, with no per-vendor code:

- **Ollama** (native default port 11434)
- **LM Studio**
- **NVIDIA PAIR** (Personal AI Router, Apache-2.0, released 2026-09-03), which presents
  Ollama- and OpenAI-compatible proxy endpoints on the engine's default port and distributes
  requests across RTX 20-series and newer, RTX PRO (Turing+), DGX Spark, and Apple M4+ nodes
  discovered over mDNS with user-approved mTLS pairing.
- Any other OpenAI-compatible local server (vLLM, llama.cpp server, llamafile).

The layer is **optional**. Every core function works without it. What it enables:

- summarising a session into a note,
- detecting contradictions between retrieved blocks (§7),
- proposing a ring and tags for a new note,
- rewriting a note when new evidence supersedes part of it.

Requirements:

- The base URL must resolve to a loopback or private-range address unless the operator
  explicitly sets `allow_public_endpoint = true`. A memory tool that quietly posts project
  notes to a public API is the single worst bug this project can ship, and it has precedent.
- Model, endpoint and token counts of every call are recorded in the audit log. Many local
  servers omit `usage`; the log then records that it was absent and **never estimates one**.
  An invented number in an audit log is worse than a gap, because a gap is visibly a gap.
- **No hook calls this layer synchronously.** Completion timeouts are measured in tens of
  seconds and the hot-path hook budget in §9.1 is 15 ms; the two cannot meet. This follows
  the same rule as §6.5 and for the same reason.
- The model may never propose ring 0 or ring 1 for a note. Those rings are operator
  invariants and protocol; a suggestion engine that can write into them defeats the purpose
  of having a trust hierarchy at all. A suggestion of 0 or 1 is demoted to 2 and marked.
- Contradiction detection is defined across rings (§3.2). Two contradictory blocks **in the
  same ring** have no precedence rule, so no winner is invented: both are reported as an
  unresolved disagreement for a human to settle.
- A refused or unreachable endpoint degrades the feature and says so. It never blocks a core
  operation and never falls back to a remote provider.

---

## 12. Compliance layer

This is a first-class subsystem, not documentation. Configured by profile:

```toml
[policy]
profile = "eu"    # eu | ch | off
```

`off` compiles the checks in but disables them at zero runtime cost on the hot path.
`ch` exists separately rather than as "EU minus" because the revised Swiss FADP differs in
substance — erasure, breach notification timing and the register of processing are not the
same obligations, and folding them together produces claims that are wrong in one country.

### 12.1 Egress register

Every code path capable of sending bytes off the machine is registered at compile time in one
module. `cyberbrain policy egress` prints the complete list: purpose, destination, what data,
which profile permits it, and whether it is currently enabled.

A network call from a path not in the register must be structurally impossible. The wrapper
cannot live in this crate, because the crates that actually make requests (`llm`, and model
download) must not depend on the policy crate — so the **seam is the `EgressGate` trait in
`cyberbrain-core`**, the policy crate implements it, and the binary wires it in. Any code
path wanting a request holds a gate and calls `permit(purpose, destination)` first.

`permit` decides **and** records in one call. Two separate calls would permit a request that
was never audited, which is precisely the failure the register exists to prevent.
`destination` is what will really be contacted, after name resolution where that applies, not
what the configuration string claimed.

`DenyAllEgress` is the default for any path not yet wired, so a forgotten wiring surfaces as
a refusal in the log rather than as a silent unaudited request.

CI whitelists HTTP-client construction only at call sites that take an `EgressGate`.

**What the register covers, said exactly.** It covers every path *this program* can send
bytes on. It does not, and cannot, cover what the person running it does in a terminal this
program opened for them (§8.3): `ssh` is one keystroke away there, and a register claiming
otherwise would be false. A false register is worse than an honest gap, because the whole
value of this one is that a reader can believe it.

The promise that survives, and the one the product is sold on, is narrower and still worth
having: **a note never leaves this machine by any path Cyberbrain takes.** The store, the
index, the audit log and the resident rings are read and written locally; the two registered
paths are the inference endpoint and the model download, both off by default, both named,
both audited. A terminal moves no note. It is the user's own doing, under their own name,
and `policy egress` says so rather than pretending not to know it exists.

### 12.1.1 What the transport itself may do behind your back

Naming the destination is not enough if the HTTP stack rewrites it. Both of these are
disabled and covered by tests, and both would defeat the register while the config string
still innocently read `127.0.0.1`:

- **Proxy environment variables.** `HTTP_PROXY` / `HTTPS_PROXY` are read by default by most
  clients, and a proxy sends every byte to a host nobody validated.
- **Redirects.** A local endpoint answering `307` to a public URL exfiltrates on the second
  hop.

Additionally, the validated addresses are **pinned** for the connection, so a name that
resolves differently between validation and connection cannot be used to slip past the check.

Registered purposes for v0.1: `ModelDownload` (once, on consent), `LocalInference` (loopback
or private range only). That is the entire list. Telemetry does not exist.

`Governance` (2026-09-25): before a coding agent's tool call runs, the pre-tool-use hook sends
the tool and its input to the service in `[governance] url` and carries out its answer
(allow, deny, ask). Only that endpoint, no redirects, loopback or private range with **no**
setting that widens it: the request is made on every tool call, so a public destination
would ship everything the agent does. The key lives outside the store
(`CYBERBRAIN_AGENTGUARD_KEY` or `~/.config/cyberbrain/agentguard.key`). `mode = "shadow"`
records the answer and stops nothing; `mode = "enforce"` carries it out and, when the
service does not answer, lets reads through and asks about everything else.

`ModelDownload` is permitted only towards the exact host in `embedding.model_source`, and
only when `embedding.model_download_consent` is set. Both live in the configuration file
rather than in memory: consent that is forgotten on restart is asked for until somebody
clicks it away, which is not consent. An unset source means nothing may be downloaded at all
and the artefact has to be placed by hand.

**Permission is asked per request, not per client.** Authorising a channel once and then
letting an unbounded number of requests ride it is precisely the accounting this register
exists to provide. The signature enforces it: the one function that may build an HTTP client
takes the `EgressGate` itself, not a description of its purpose. A parameter that names an
intent lets a call site describe itself; only a parameter carrying the means to ask can make
it ask.

**"Local" means the same thing everywhere.** `::` and `0.0.0.0` are bind addresses, not
destinations, and are refused by every component. Two parts of the system with different
ideas of what counts as local is how a hole opens between them.

**"Private range" means** loopback, RFC1918, RFC4193 unique-local, and link-local. It
deliberately does **not** include `100.64.0.0/10`: that range is carrier-grade NAT, where an
address is usually somebody else's machine, but it is also what overlay networks such as
Tailscale hand out — which is a completely reasonable way to reach your own GPU box. Those
two cases are indistinguishable from the address alone, so they get their own switch,
`allow_overlay_network`, rather than being folded into `allow_public_endpoint`. A setting
whose name misdescribes what the operator is agreeing to is a consent failure, not a
convenience.

**TLS trust comes from the operating system, not from this binary.** No certificate bundle is
compiled in; the client uses the platform's own certificate store, which is the store the
operator already maintains — through a group policy, an MDM profile, or
`/usr/local/share/ca-certificates`. That is deliberately better than shipping a bundle: a CA
the organisation removes there stops being trusted here too, whereas a compiled-in list would
keep trusting it until the next release.

This is not what limits where bytes may go. **The register does that**, and it is the
stronger control: it decides which destinations may be contacted at all, checks every address
each hostname resolves to for its place on the network, pins those addresses for the
connection, and refuses proxies and redirects. The certificate store only decides which
certificate is acceptable for a destination that is *already* permitted; it widens nothing.

Local inference is plain HTTP over loopback or a private network, so none of this applies to
it. `cyberbrain policy egress` states where TLS trust comes from, so the question can be
answered from the program rather than from this document.

### 12.2 Erasure (GDPR Art. 17)

`cyberbrain forget` removes the note file, its blocks, its vectors, its FTS entries, its
outbound link rows, and any cached derivative, in one transaction, and prints what it removed
per store.

**Inbound links are unresolved, not deleted.** Other notes still contain `[[name]]` on disk,
so deleting those rows would put the index at odds with the files and the next scan would
recreate them. They become dangling links, which `doctor` reports and the UI renders as
intent (§13).

**Audit rows are exempt from erasure.** An erasure record naming what was erased is itself a
trace, and it is kept deliberately: evidence that the erasure happened is what makes the
erasure demonstrable. This is stated here so that nobody later "fixes" it.

**What is left on disk is reported, not assumed.** After every erasure the index is scrubbed:
FTS segments are merged and `wal_checkpoint(TRUNCATE)` carries the result into the main file
and empties the WAL. A process holding a read transaction (`serve`, `mcp`, the daemon) keeps the
checkpoint from finishing, and the pre-erasure pages then stay in `cyberbrain.db-wal`. The report
carries SQLite's answer as `scrub.{residue, wal.{busy, log_frames, checkpointed_frames}}` and
says in words when pages may remain. `forget --report FILE` writes the same as a standalone
erasure report (kind `cyberbrain.erasure.report`) tied to the chain hashes of its
`note.erase.requested` and `note.erase.completed` rows, and `--sign` signs it with the store's
audit key (§12.6.1). `verify-export` checks it. Deleting a Markdown file while its vector stays in the index is the
obvious silent failure of this design and must be covered by a test that asserts the vector
is gone, not merely that the file is.

### 12.3 Access (GDPR Art. 15)

`cyberbrain policy subject <identifier>` searches every note, block and audit row for an
identifier (name, email, handle) and outputs everything found with citations, in a form that
can be handed to a data subject.

### 12.4 PII at write time

Before a note is written, its body is scanned for email addresses, IP addresses, API keys,
IBANs and phone numbers. Under `eu` and `ch` the write is held and the operator is shown what
was found, with the options to redact, to mark reviewed, or to proceed. Under `off` the scan
does not run. Detection is heuristic and is documented as such; it is a seatbelt, not a
guarantee.

### 12.5 Retention

A note may carry a `retention` duration. `cyberbrain policy retention` lists what is due and
`--apply` erases it through the same path as `forget`. Expiry never happens silently in the
background: an agent's memory disappearing without a record is indistinguishable from a bug.

### 12.6 Audit log

Append-only table recording writes, erasures, model downloads, inference calls, policy
refusals and egress attempts, with timestamp, actor and subject. `cyberbrain policy audit`
exports it. This is the evidence an AI Act conformity discussion asks for, and it is the
integration seam for AgentGuard.

#### 12.6.1 The audit key

The hash chain shows *that* a row changed; anybody who can write `audit.db` can recompute it.
`cyberbrain policy audit-key --init` gives the store an Ed25519 key (`keys/audit.ed25519`,
owner-only, with a `.gitignore` beside it) and prints its fingerprint: the first 32 hex digits
of blake3 over the public key. From then on every row is written in **chain format 2**:
`_chain.v = 2`, the hash is over length-prefixed fields (each field an 8-byte little-endian
length and its bytes, the first field the literal `cyberbrain.audit.v2`), and `_chain.key` and
`_chain.sig` carry the public key and an Ed25519 signature over
`cyberbrain.audit.row.v2\n` + hash. Format 1, the newline-separated rule, stays the rule for every
row written without a key, for ever.

Verification rules: a format-1 row before the first signed row is **pre-signing** — counted as
unsigned, not a fault. A format-1 row after a signed row is a break (a stripped signature, or a
writer without the key). A signed row whose signature does not hold is a break. In a store,
signed rows must carry the store's own key; a recipient of an export checks them against the
fingerprint they were given (`verify-export --expect-key`). The first signed row of a store is
`audit.key.created`, naming the fingerprint.

There is no key by default, and without one nothing changes. Once a store signs, every binary
that writes or verifies its log — and a hub it delivers to — has to know format 2; an older one
reports the signed rows as edited.

#### 12.6.3 Searches and who may see what (2026-11-08)

A limit (§9.2.0) says what a client may see; a store several people share also has to say
afterwards what each of them did see. Two rows do that, both chained and signed (with the
store's audit key) like every other.

**`search.access`**, for every `recall` and `recall_id` of the clients `[audit] searches` names,
written to a log of its own, `search-audit.db` beside `audit.db`:

```toml
[audit]
searches = "limited"          # the default; "all" | "off"
search_retention_days = 365   # the default; 0 deletes at the next open
```

`limited` records the clients `[clients]` limits to bereiche (an unlisted agent under
`unlisted = "nothing"` included) and nobody else. That is the default because it changes
nothing for a store that limits nobody — a single user's hooks do not put a row into the log
for every prompt — while a store that does limit somebody is shared, and there a limit nobody
can account for afterwards is half a limit. `all` records everybody, the operator and the hooks
too; `off` nobody.

The row names the actor, the tool (`subject` `search:recall` or `search:recall_id`), the bereich
asked for (`requested_bereich`, the client's own input), the bereiche of what was returned
(`bereiche`, with counts in `per_bereich`), the number of hits, and whether the actor was
limited. A citation outside the limit is recorded as it is answered, like one that does not
exist: no bereich, no hit. The row is written before anything is handed back, and a search
whose row cannot be written fails.

**The query is not in the row.** A firm's search for a client is that client's name; a log
meant to show *that* somebody looked must not become a second copy of *what* they looked for
(data minimisation, Art. 5(1)(c) GDPR). The row carries `query_hash` instead: the first 16 hex
digits of keyed blake3 over the query, lower-cased with its spacing collapsed, under a store key
(`keys/search.key`, owner-only, made on the first recorded search). Equal searches hash alike,
so repeated probing shows; nobody without the key — the recipient of an export, a hub,
AgentGuard — can test a guess. The operator holds the key and can, and can also read every
note, which is why that is no loss. A citation is hashed the same way.

**Retention.** Search rows record people at work, so unlike the rest of the record they do not
stay for ever. At every open of a store that has a search log, rows stamped before now minus
`search_retention_days` are deleted — always a prefix, in one transaction, the only deletion any
audit file allows (the file is marked prunable; `audit.db` is not and refuses). Before the
deletion, under the search log's write lock, a `search.log.pruned` row is written to the **main**
log as `retention`: the period (`from`, `until`), `rows`, `previous_anchor`, `first_hash`,
`last_hash`, a `digest` (blake3 over the chain hashes of every deleted row, one per line), the
retention and the cutoff. `last_hash` becomes the search log's anchor: the first remaining row
points back at it, and a row written into an emptied log does too. Verification (`policy audit
--verify` checks both logs) accepts a search log that starts at the genesis marker or at the
`last_hash` of a report, and requires the newest report to be the start or still inside the log;
rows deleted without a report are a break. The report stays in the main log for good, as do
`clients.changed` rows.

**`clients.changed`**, whenever `[clients]` differs from the state the log last recorded. The
file is edited by hand or by a tool, and neither goes through a command here, so every process
compares at open: the section in a canonical form (client names trimmed, bereiche sorted and
without repeats, `unlisted`) against `after` of the last such row. The first state is written
with `baseline: true`; a store that never limited anybody writes nothing. The row is written as
`system:config-file`, because the process that notices did not make the change, and carries
`before`, `after`, `added` and `removed` per client, `clients_added`, `clients_removed`,
`unlisted` when it changed, `detected_by` (the actor of the process that noticed), and
`claimed_by` when `CYBERBRAIN_CONFIG_CHANGED_BY` was set — a claim, named as one. Two processes
opening at the same instant after an edit can both write the row; the second repeats the first.
A change takes effect, and is recorded, when a process loads the file. `mcp --http` checks the
file before every request and opens afresh when it changed (§9.2.1), so there the row and the
effect come with the same request. A process that holds one store open for its whole life does
not: a stdio MCP session and `serve` keep the configuration they started with until they end.

`policy audit --searches` reads the search log (implied by `--action search.access`), with the
same listing, `--verify` and `--export` as the main log. `--actor <actor> --bereich <bereich>`
select rows in either (a bereich matches the bereiche a row returned, asked for, granted or
withdrew), and an export carries both in its selection.

#### 12.6.2 Decoys

`cyberbrain canary plant [--kind api-key|iban|password|token] [--label L] [--ring 2]` makes a value
that passes for a credential and is none (an IBAN with a valid check sum and a bank code that
starts with 0, which no German bank code does; keys and tokens with a prefix no provider
issues), files it in a ring 2–4 note that reads like the real thing, and keeps it in
`keys/canaries.json` (owner-only, beside the audit key). The note carries the tag `canary`, so
a person sees what it is; its text does not say so. It is written with the PII hold answered
"reviewed", so the gate neither refuses nor redacts it.

The value is watched for in every tool call the pre-tool-use hook sees and in every note
written or proposed, compared on letters and digits only, case-insensitively. A use anywhere
but its own note is refused (`deny`, or `PolicyRefusal` for a write) and recorded as
`canary.hit`; a hub that receives the row raises an alert. The value is never in an audit row,
a refusal reason, an answer of `serve` (`GET /api/v1/canaries` gives counts, labels and
fingerprints) or an alert: those name the fingerprint, the first 12 hex digits of SHA-256 over
the value. `canary push` hands the values to AgentGuard (`POST /v1/koeder`) over the governance
egress path; its key needs the scope `koeder:write`. `canary list` and `canary remove` (which
erases the note like `forget`) complete it.

### 12.7 Model transparency (EU AI Act)

`cyberbrain policy model-card` prints the identity, source, licence, hash, dimension and
intended use of every model artefact in use. Cyberbrain itself is a minimal-risk system, but
it ships model weights, and a deployer inside a regulated workflow needs this on paper.

---

## 13. Frontend

`cyberbrain serve` starts a local HTTP server (default `127.0.0.1:7777`) and serves a single
page application **embedded in the binary** via `rust-embed`. No separate install, no node
runtime on the user's machine, no external asset fetch at runtime — which is also what keeps
the egress register short.

Stack: **React + Vite + Tailwind v4**, TypeScript. Chosen for skill-match with the operator's
existing Next.js work rather than novelty; the bundle is static and framework-agnostic at the
serving layer.

Screens for v0.1:

1. **Search** — hybrid recall with the ring, citation and score visible per hit. The citation
   is copyable in one click, because that is what gets pasted back to an agent.
2. **Note** — rendered Markdown, frontmatter as structured fields, inbound and outbound links,
   inline editing that writes the file on disk.
3. **Graph** — notes and links, coloured by ring, dangling links shown as such rather than
   hidden.
4. **Compliance** — the egress register with live enable state, the audit log, PII findings,
   retention queue, and the model card. This screen is the product's differentiator and gets
   design attention accordingly.
5. **Status** — store size, index freshness, embedding profile, configured inference endpoint
   and which backend answered last.

Dark by default, light available, honouring `prefers-color-scheme`. Keyboard-first: search
focus, result navigation and citation copy must all work without a mouse.

### 13.1 Two densities

The page has two fronts, and **simple is what an unconfigured machine opens with**. The five
screens above are the full view, written for whoever runs the store; the simple view is
written for a colleague who will never type a command, and it is what most installs are for.

Simple mode replaces three screens and hides the rest of the sidebar:

- **Ask** — the same recall call, rendered as *one answer* at reading size with its sources
  demoted under it, rather than a ranked list the reader has to adjudicate. Which hit wins is
  the question the rings already answer, and handing that decision to a reader who has never
  seen a ring is how the full view loses them.
- **Notes** — cards, newest first, no ring or kind filter to choose before seeing anything.
  The empty store says it is empty and says how that changes; "no note matches" is what a
  filter says, and reads as one on a machine where nothing has been written yet.
- **In the team** — `listNotes(sort: "updated")` under the name of the question people
  actually have.

Three rules hold it together. **No citation, ring number, score or command name appears in
simple mode** — the plain-language tier name carries the same fact, and a browser test asserts
the absence rather than trusting review. **Every other screen stays reachable by address**,
unchanged: the launcher opens the page with a terminal token in the fragment, and a link to
Status has to keep working. And **the choice is remembered**, so an operator flips it once.

It is one product with two densities, not two products: same API calls, same tokens, same
type scale. Anything that exists only in the simple view is a bug in the full one.

The UI is a client of the same API the CLI uses. No logic lives only in the frontend.

**The embedded bundle must be a real one.** `rust-embed` bakes `ui/dist` into the release
binary, and a mock bundle renders fabricated compliance figures — "nothing has left this
machine", audit rows, egress counts — in the one screen whose whole purpose is to be
believed. The MOCK DATA badge guards a developer looking at the page and guards nothing
about a binary handed to somebody else.

So the production build defaults to the real transport and mock has to be asked for; the
build stamps `dist/transport.txt` with which one it was; and the crate's build script
**refuses a release build** that would embed anything else, or no UI at all. A comment in
the source does not survive into `dist/`, and grepping a minified bundle for a marker is
guesswork, which is why the stamp is a file.

The CSP header `serve` sends is **derived from the built page's own `<meta>`** rather than
written out by hand, so the inline-script hash cannot drift from the bundle it authorises.
That derivation immediately caught a real bug: the bundler HTML-escapes the meta content,
so a hand-copied header would have carried `&#39;` where `'` belonged and blocked every
script on the page.

---

## 14. Requirements carried over from operating a predecessor

These are lessons from running a prior memory tool in production. They are stated as
requirements on Cyberbrain, derived from observed failures, and contain no third-party design.

1. **A dependency pin is not in force until the lockfile shows it.** CI asserts the resolved
   lockfile, not the manifest.
2. **A check has not passed until it has been run against the broken state.** Every regression
   test is first demonstrated to fail on the defect it covers.
3. **A counter must count the exit, not the entry.** "52 orders processed" that were 52
   rejections is worse than no counter. Every metric names the side of the boundary it counts.
4. **The denominator comes before the numerator.** A ratio over an unreachable population is
   noise. Ratios state their population.
5. **A silent early return is a bug.** Every branch that declines to act says why.
6. **`--dry-run` runs the real path.** No second implementation.
7. **A lock that keeps going under contention is not a lock.** Fail closed.
8. **Platform-dependent normalisation is a hazard.** Case folding written for Windows deletes
   the wrong directory on Linux. Path handling is tested on both.
9. **A test must take the user's route.** Checking a container IP proves nothing about a
   request that reaches the proxy first.
10. **One outbound path is one too many if it is not declared.** §12.1 exists because a
    predecessor shipped a path that sent private notes off the machine.
11. **Renaming does not relicense.** §0 exists because the obvious shortcut here was illegal.

---

## 15. Platform and build

- Rust stable, edition 2024, MSRV pinned to the release toolchain (currently 1.98.1).
- Targets: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
  `x86_64-pc-windows-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin`.
- **The shipped binary has no runtime dependencies.** No system SQLite, no OpenSSL, no model
  server, no node runtime. This is the property that matters to a user and it is verified in
  CI by running the release binary on a bare image.
- **One exception, and it is not the binary:** the Windows launcher can draw a project's page
  in a window of its own, and that window is WebView2, which is a runtime component of
  Windows rather than something we ship. It is the only part of the product that needs
  anything installed, it is optional (Open in › The web browser is the other setting), and
  when it is missing the launcher says so and opens the browser instead. `cyberbrain` itself
  is unaffected: it has no idea the launcher exists.
- Build-time C is permitted but stays enumerated and justified. Current footprint: **`cc`,
  for bundled SQLite, and nothing else.** `tokenizers` declares `esaxx-rs` with
  `default-features = false`, so its `cpp` feature is off and that dependency is pure Rust;
  a C++ archive appearing in a target directory means a stale artefact from an earlier
  feature resolution, not a live dependency. `cmake`, `aws-lc-sys`, `openssl-sys` and
  `native-tls` are banned outright in `deny.toml`. Any addition to this list is a decision,
  not an accident: CI fails on an unlisted `cc`/`cmake` build script.
- Every dependency that performs network I/O of its own is disqualified, because it defeats
  the egress register (§12.1). `hf-hub` was removed for exactly this reason, which is why
  static embedding inference is implemented in-tree (§6) rather than taken from a crate.
- **A browser engine is the hardest case that rule has**, and the launcher's window embeds
  one. It is admitted under three conditions, all of them in `win/window.rs`. It is pointed
  at the loopback address `serve` just bound and at nothing else. It is started with
  `--disable-background-networking --disable-component-update --disable-sync
  --no-service-autorun --disable-features=msSmartScreenProtection`, so it does not look up
  the reputation of the address it is showing, fetch components or sync anything. And it is
  confined to the launcher, which is not the store: no note, no citation and no audit row
  passes through it that was not already being served over that same socket to a browser.
  A future slice that gave the window a page of its own, rather than the one `serve`
  answers with, would be a new decision and belongs back here first.
- Release artefacts: one static binary per target, plus an npm wrapper package that downloads
  the matching binary, because that is how agent-harness users install things.
- CI: build and test on Linux, Windows and macOS. The Windows job must exercise the installed
  hook through `cmd.exe`, not merely compile.

### Performance budgets (enforced by benchmarks in CI)

| Operation | Budget |
|---|---|
| `hook pre-tool-use` (p99) | 15 ms |
| `hook session-start` (p99) | 150 ms |
| `recall` over 25k blocks | 50 ms |
| `scan` incremental, no changes | 100 ms |
| cold binary start to first output | 20 ms |

---

## 16. Scope of v0.1

**In:** store, scan, index, hybrid recall with citations, `find`, `write`, `forget`, `doctor`,
`status`, the six hooks, MCP server, compliance layer per §12, local LLM layer per §11,
web UI per §13, Linux and Windows builds.

**Out (deferred, in this order):** ANN index, tree-sitter code index, macOS release job,
contradiction detection beyond a single model call, graph importance ranking, npm wrapper.

Done means: the operator runs Cyberbrain as the only memory system in a real project for a
week, and `cyberbrain doctor` is clean at the end of it.
