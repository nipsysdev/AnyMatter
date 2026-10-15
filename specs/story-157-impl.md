# Story #157 — implementation spec (fact-row redo + lookup_facts)

Locked product spec lives in Taiga #157 (2026-10-15). This file is the build-level contract for slices. All slices: NO commits (manager commits centrally), NO changes outside your slice's file list.

## Locked design recap

- Facts gain anchors: author person (already stored — semantics unchanged, provenance), ONE conversation (new column), MANY matters (via the conversation). No thing minting. Source-neutral vocabulary in new code (author, conversation — never sender/thread in new identifiers).
- Ask gains one router action `lookup_facts`: the model picks kind + who/what (+ version); code resolves deterministically at the finest matched grain (person → conversation → matter) and fills the FormValue straight from stored values. No match at any grain → honest miss (reuse the existing no_match fixed sentence path). The model never writes a graded value.
- Point-in-time = `version: current|previous` (OFFSET over newest-first ordering incl. superseded rows). No as-of dates in v1.
- LabelsDoc and eval grading are UNTOUCHED (additive columns are invisible to the eval mirror by construction — verified: serde(default), no deny_unknown_fields).

## Slice A — schema + write path (files: src-tauri/src/store/schema.rs, src-tauri/src/store/kb/facts.rs)

1. Migration v28 (append to MIGRATION_ARRAY, schema.rs:113; bump user_version — follow the existing M::up style):
   - `ALTER TABLE facts ADD COLUMN conversation_id INTEGER;`
   - `CREATE VIEW fact_matters AS SELECT f.id AS fact_id, mm.matter_entity_id AS matter_entity_id FROM facts f JOIN matter_members mm ON mm.conversation_id = f.conversation_id;` (see manager note: view, not materialized table, so re-filing a conversation never leaves stale fact links; matter_members PK(matter_entity_id, conversation_id) schema.rs:459-466.)
   - Backfill inside the same migration: `UPDATE facts SET conversation_id = (SELECT m.conversation_id FROM messages m WHERE m.rowid = facts.message_id) WHERE message_id IS NOT NULL AND conversation_id IS NULL;`
   - Index: `CREATE INDEX idx_facts_conversation ON facts(conversation_id);` and `CREATE INDEX idx_facts_kind_conversation ON facts(kind, conversation_id);`
2. Write path (kb/facts.rs record_verified_fact_tx): after resolving the evidence message, stamp `conversation_id` on the INSERT (lookup messages.conversation_id by evidence message rowid — the evidence span already carries message_id, facts/mod.rs:148-151). Do NOT touch supersession logic, VerifiedFactIn shape (derive conversation inside the tx), LabelsDoc, or typed.rs.
3. Tests (in the existing kb/facts.rs test module style): new write stamps conversation_id; old rows backfilled by migration (fresh-DB migration test following store/schema.rs:3031 pattern); view resolves facts→matters through matter_members for a multi-matter conversation.
4. Keep green: every test listed in the recon (kb/facts.rs :619-1098 suite, typed.rs suite, schema.rs v27 test, rebuild.rs version-survival).

## Slice B — resolver + executor (files: src-tauri/src/ask/facts.rs NEW, src-tauri/src/ask/mod.rs, src-tauri/src/ask/fixed.rs)

1. New module `ask/facts.rs`, plain fns on `&rusqlite::Connection` (mirror executor.rs style). Entry: `pub fn lookup_facts(conn: &Connection, kind: &str, subject: &str, version: Version) -> FactsLookup` with `enum Version { Current, Previous }`.
2. Resolution order, deterministic, first grain that matches wins:
   - PERSON: subject string → entity via alias book (reuse the sender-name/alias resolution seam used by ask/senders.rs + store/kb resolve_subject family). Match rule: case-insensitive alias/name exact → prefix; FTS-ranked top-1 otherwise; more than one equally-ranked distinct entity → treat as no-match at this grain.
   - CONVERSATION: subject words → messages.subject FTS (quoted-phrase rules per sqlite-fts5 skill: address-like tokens quoted) restricted to conversations that HAVE facts of this kind; bm25 top-1.
   - MATTER: matters.name (schema.rs:414) case-insensitive contains/prefix match → its conversations via matter_members → facts of this kind through the view.
3. Fact pick within the resolved grain: live statuses only (auto_accepted, user_confirmed, user_override), `ORDER BY valid_from_unix_ms DESC NULLS LAST, id DESC`; Current = LIMIT 1, Previous = LIMIT 1 OFFSET 1 (previous deliberately INCLUDES superseded rows — they are the history). Live-status set and precedence must reuse the existing definitions in store/facts (do not invent a second precedence law).
4. Return `FactsLookup { found: Option<ResolvedFact>, grain: Grain }`; ResolvedFact carries kind, value_date, value_number, value text, and the source conversation's subject + date (no evidence field — for promise/status the text value itself is the verbatim sentence). Nothing found at any grain → found: None.
5. mod.rs: add `Retrieval::Facts(FactsLookup)` variant (mod.rs:762-771), an execute() arm for Action::Facts calling the resolver through the existing `exec` closure (mod.rs:614-622), and an ask_once arm mirroring the counts arm (mod.rs:1416-1441): build the form — deadline → FormValue date (value_date ISO), amount → number (value_number parsed), promise/status → text (stored value) — plus ONE FormRow note row (kind label + source line), deliver_form, return fixed sentence. Drop the `#[cfg_attr(not(test), allow(dead_code))]` on FormValue constructors (form.rs:118) — this is their first producer. Miss → bare_form + existing no_match fixed sentence (fixed.rs:45) — NO responder call in either path.
6. fixed.rs: bilingual sentences — hit: EN "From the fact layer: {value-line}" / FR equivalent; miss reuses no_match. Follow existing counts_sentence pattern.
7. Tests: resolver tests with the executor.rs `synced()` fixture-store harness (executor.rs:706-808) covering: person-grain hit, conversation-grain hit (fascia-shaped), matter-grain hit (name match), previous-version picks the superseded row, no grain matches → None, ambiguous person → miss. ask_once-level test with the FakeRouter pattern (mod.rs:1780-1848) asserting form value + no responder call.

## Slice C — router registration (files: src-tauri/src/ask/router.rs)

Register `lookup_facts` per the recon checklist (every point): Action variant `Facts` router.rs:18-23; prompt bullet + examples (one EN, one FR, one version=previous example) :89-158; ToolSpec :165-284 with params kind (enum deadline|amount|promise|status), subject (string — "the who/what the question names, copied from the question"), version (enum current|previous, optional default current), lang; tool_action :288-296; corrective_instruction :302-310; coerce whitelist arm :460-476 (Senders precedent); keep who_is backstop (:676-695) untouched and add a test that a who-is question still routes Search. Update the prompt-count tests (:1217, :1229) and the corrective-string test (:1213). Tool-choice guidance in the prompt must say: fact questions about a deadline/amount/promise/status → lookup_facts; questions that merely mention a date but ask for mail → search_mail.

## Slice D — frontend value-only forms (files: src/modules/chat/AnswerFormView.tsx, src/modules/chat/store.ts)

Today the value head renders only inside the `rows.length > 0` branch (AnswerFormView.tsx:197-225) — a value-only form falls to plainText. Fix: render ValueHead whenever form.value exists; keep the note row rendering path unchanged. Amount line: Intl.NumberFormat with the existing locale() helper; date already localized. Types in store.ts: no shape changes needed (FormValue exists :45-65) — only if the note row needs a field. Keep the shadcn discipline (no new components; existing patterns only).

## Verification (manager-run after slices)

1. Full bar per skills/anymatter-refactor-verification (read from disk at that point): workspace cargo tests, anymatter_eval suite, root vitest + eval-GUI suite, tsc, fmt, clippy.
2. Before/after eval: BEFORE = existing run record anymatter_eval/runs/northlight-machine-20261015T043145Z-1309bcd.report.txt (main @1309bcd, 2/29). AFTER = fresh real-model run on the branch; compare value-question outcomes + routing decisions (Q10/Q32 must stay refusals).
3. Checkpoint: honest numbers to Xav before any target talk.
