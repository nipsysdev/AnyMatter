# Reference vocabulary — how corpus-v2 mail refers to ongoing work

Status: Sanctioned cross-reference vocabulary for corpus v2 · story #112 deliverable D3 · EN shapes mined (m) from the 2026-10-07 real-mail study, FR shapes authored (adj). Consumed by the generator's fill notes (`expand/skeleton/filler.rs::extend_note_context`), the subject brief (`generate/compile.rs::subject_brief` + matter fallback), question wording (spec §6), and the evidence gate's sanctioned-forms list (spec §7).

## 1. Purpose and laws

Corpus-v2 human mail refers to ongoing work the way real people do. A reader meets a matter through THESE forms — a name woven into a typed phrase, or a back-reference that carries no name at all.

- **Realism law** (spec §2 law 2): no form stamps a label. Never "matter:", "re: M01", "[M03]", or any id-shaped token. A matter surfaces as its name, a sanctioned short form, or not at all.
- **One-anchor law** (the Q03 lesson): a shape instance carries at most ONE anchor. "the <X> deal" names one thing — never "the <X> rebrand announcement" or any form that demands two terms at once.
- **Band law**: MATTER-REFERRING forms are the body-anchor evidence route; CHAIN-REFERRING forms are the thread-connection route. Together they land inside D1's member-evidence band (0.65–0.88 overall; per-matter profiles in D1 §2). Chain forms are a rare save, never a uniform crutch: back-reference compensation ≤0.10.
- **Typeable law**: every shape reads as something a person types. RE:/FW: prefixes are thread machinery (D1 subject shapes), not vocabulary; vocabulary shapes are typed words in bodies and fresh-send subjects, never mid-thread subject rewrites.

## 2. EN shape catalogue

Slot grammar: `<X>` = a matter-name token — the full matter name or its sanctioned short form/alias, never an id; `<note>` = the referenced message (note, email, message, thread); `<call>` = the referenced event (call, meeting, discussion); `<date>` = relative or weekday only (§3).

| Template | Class | Usage |
|---|---|---|
| `the <X> deal` | MATTER-REFERRING | The era's signature anchor (era-stable); "this <X> deal" also sanctioned; category word also takes transaction, program |
| `the <X> project` | MATTER-REFERRING | Long-running work; bodies and fresh-send subjects |
| `the <X> contract` | MATTER-REFERRING | Negotiation and legal arcs |
| `the <X> proposal` | MATTER-REFERRING | Bid and offer arcs |
| `the <X> case` | MATTER-REFERRING | Legal/regulatory-flavored matters only |
| `about <X>` | MATTER-REFERRING | Most neutral reference; also the sanctioned question-wording form (spec §6) |
| `regarding <X>` | MATTER-REFERRING | Stiffer register; same family as the row below |
| `in regard to <X>` | MATTER-REFERRING | Mined variant of regarding; distinct surface structure, so separately listed |
| `following up on <X>` | MATTER-REFERRING | Chase and nudge beats |
| `circling back on <X>` | MATTER-REFERRING | Re-opened threads |
| `wrt <X>` | MATTER-REFERRING | Terse-persona register |
| `back to <X>` | MATTER-REFERRING | Returning after a detour |
| `<X> — quick update` | MATTER-REFERRING | Fresh-send subject shape; the dash form a person types |
| `for <X> review` | MATTER-REFERRING | Hand-off beats; also approval, signature |
| `the <X> team` | MATTER-REFERRING | People-side reference; also "the <X> side" |
| `following up` | CHAIN-REFERRING | Bare opener; "to follow up" and "to recap" are the same shape; no anchor |
| `as discussed` | CHAIN-REFERRING | Also as mentioned, as agreed |
| `per our <call>` | CHAIN-REFERRING | Also "from our <call>"; the event must have happened |
| `your <note> of <date>` | CHAIN-REFERRING | e.g. "your email of Tuesday"; dayparts postpose bare ("your note this morning") |
| `the <note> below` | CHAIN-REFERRING | Quoted-content pointer; mined family also includes "below <chain>" |
| `circling back` | CHAIN-REFERRING | Bare, deictic — the thread names the topic |
| `wrt that` | CHAIN-REFERRING | Deictic; also "about that" |
| `<date>'s <call>` | CHAIN-REFERRING | e.g. "this morning's call" |
| `the attached` | CHAIN-REFERRING | Only when the email genuinely carries an attachment |

## 3. Slot constraints

- `<date>` takes relative or weekday forms only — this morning, this afternoon, yesterday, last week, Tuesday. Never month-day or ISO: the date validator bans those surfaces in human-class bodies.
- `<X>` takes the full matter name OR its sanctioned short form/alias from the roster alias pins — never "M01"-style ids. When the full name is multiword, tight shapes prefer the short form ("the Halcyon deal", never "the Halcyon rebrand deal" — that stacks a second term). Alias choice stays under the existing alias-sanctioning rules: a forbidden surface never receives an alias; that sender falls back to the full name or a chain form.
- `<note>`/`<call>` take only the listed nouns, and the referenced thing must exist — a real prior email or calendar event in the corpus.

## 4. FR shapes (adj — authored; the study corpora are EN-only)

FR slot values: `<note>` = message, mail, courriel; `<call>` = appel, réunion, échange; `<date>` = ce matin, hier, mardi, la semaine dernière (relative only, same law). Register (tu/vous) follows the persona relationship; templates show the tu-form. Tuned with the D2 FR exemplar pack.

| Template | Class | Usage |
|---|---|---|
| `le dossier <X>` | MATTER-REFERRING | The canonical FR reference to ongoing work |
| `le projet <X>` | MATTER-REFERRING | Long-running work |
| `à propos de <X>` | MATTER-REFERRING | Neutral; "au sujet de <X>" is the same shape |
| `pour suivre sur <X>` | MATTER-REFERRING | Follow-up beats |
| `pour revenir à <X>` | MATTER-REFERRING | Circling back |
| `comme convenu` | CHAIN-REFERRING | As agreed |
| `comme discuté` | CHAIN-REFERRING | As discussed |
| `suite à notre <call>` | CHAIN-REFERRING | e.g. "suite à notre appel" |
| `ton <note> de <date>` | CHAIN-REFERRING | e.g. "ton message de ce matin" |
| `le <note> ci-dessous` | CHAIN-REFERRING | The note below |
| `pour faire suite` | CHAIN-REFERRING | Bare follow-up opener |

## 5. Body-side restatement law

Topics are restated in bodies; subjects stay verbatim within threads (measured: carried subjects verbatim 100%, mid-thread rewrites ≈0%, fresh same-topic sends without RE: 29.5% restate the topic in the body — study §A). D1's thread-law knobs govern the generator: fresh same-topic body-restatement target 0.30 (band 0.25–0.35), mid-thread subject rewrite 0, back-ref compensation ≤0.10. A fresh send about an ongoing matter may use a MATTER-REFERRING shape as its subject; a reply never rewrites the subject it carries.

## 6. Machine-facing list

The exact set a Rust const will encode: template strings with placeholders, tagged matter/chain. A word swapped inside a template (category word, tu/vous, per/from, à propos/au sujet) is a realization of that template, not a new entry; a distinct surface structure gets its own line.

```yaml
sanctioned_shapes:
  - "the <X> deal"            # matter
  - "the <X> project"         # matter
  - "the <X> contract"        # matter
  - "the <X> proposal"        # matter
  - "the <X> case"            # matter
  - "about <X>"               # matter
  - "regarding <X>"           # matter
  - "in regard to <X>"        # matter
  - "following up on <X>"     # matter
  - "circling back on <X>"    # matter
  - "wrt <X>"                 # matter
  - "back to <X>"             # matter
  - "<X> — quick update"      # matter
  - "for <X> review"          # matter
  - "the <X> team"            # matter
  - "following up"            # chain
  - "as discussed"            # chain
  - "per our <call>"          # chain
  - "your <note> of <date>"   # chain
  - "the <note> below"        # chain
  - "circling back"           # chain
  - "wrt that"                # chain
  - "<date>'s <call>"         # chain
  - "the attached"            # chain
  - "le dossier <X>"          # matter
  - "le projet <X>"           # matter
  - "à propos de <X>"         # matter
  - "pour suivre sur <X>"     # matter
  - "pour revenir à <X>"      # matter
  - "comme convenu"           # chain
  - "comme discuté"           # chain
  - "suite à notre <call>"    # chain
  - "ton <note> de <date>"    # chain
  - "le <note> ci-dessous"    # chain
  - "pour faire suite"        # chain
```

## 7. Provenance

- EN shapes mined from study §C (Enron interpersonal n=224,402 + SpamAssassin ham n=850, 2026-10-07). The report lists shape families with corpus-level counts; per-family occurrence numbers, if needed, live in the `.study-realmail/` aggregates. Countable anchors cited here: back-reference phrases on 6% (4/66) of anchor-poor emails; fresh same-topic sends without RE: 29.5%; carried subjects verbatim 100%.
- FR shapes authored (adj) for the ~19% FR share, matched to French business-mail register; refined against the D2 FR exemplar pack.
- `.study-realmail/` stays local and gitignored; no verbatim real-email text or real names appear in this doc — every example is placeholder-anonymized ("the <X> deal", "your <note> of <date>", "per our <call>").
