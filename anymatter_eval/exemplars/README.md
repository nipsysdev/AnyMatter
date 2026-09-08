# Exemplar pack

Few-shot reference material for the eval content-generation layer
(story #84): one real-looking email per file, so generated mail looks
like mail instead of LLM-default prose. Assembled by story #91.

## Layout and format

One type per directory, files named `NN-slug.eml`. Every file is a
valid RFC 822 message whose provenance lives in `X-AnyMatter-Exemplar-*`
headers (Type, Source, License, Safe-Usage, Notes) ahead of the
standard headers. Consumers injecting exemplars into prompts MUST
strip those X- headers first — they carry the real upstream URLs that
make the pack traceable and are never prompt material.

Cast names and products are consistent *within* a directory but not
across directories; exemplars ground per-type style, not the scenario
cast — the world file (story #83) owns that.

| Type | Count | Sourced from | License | Safe-usage |
|---|---|---|---|---|
| spam | 10 | SpamAssassin public corpus 2003 (spam + hard_ham) + hand-written modern shapes (invoice-zip, BEC gift-card, account-expiry) | corpus: no formal license, research use; hand-written: project-original | anonymized (corpus) / verbatim (hand-written) |
| phishing | 6 | Nazario phishing corpus (phishing-2023) | CC-BY-4.0, attribution in every file | anonymized |
| mailing_list | 5 | ASF parquet-dev monthly mbox (June 2025) via lists.apache.org `mbox.lua` | public ASF mail archive | anonymized |
| transactional | 6 | Postmark templates (MIT), mailgen (Apache-2.0) | MIT / Apache-2.0 | verbatim / anonymized |
| calendar | 6 | icalendar test fixtures (BSD-style), libical test-data (MPL-2.0/LGPL); email wrappers hand-written | per file | verbatim / anonymized |
| notification | 6 | Thunderbird mailnews bugmail fixtures (MPL-2.0) + hand-written same-sender trio (mention / receipt / digest from one `notifications@`) | MPL-2.0 / project-original | verbatim |
| otp | 13 | hand-written per `docs/research/content-patterns.md` §1 | project-original | verbatim |
| personal | 12 | hand-written per content-patterns §8/§10/§11; Enron is structure-reference only, nothing mined | project-original | verbatim |

## Safe-usage modes

- **verbatim** — synthetic or project-original; may enter prompts as-is.
- **anonymized** — mined from real corpora, then transformed: every
  address/URL host moved to fictional domains (path and parameter
  shape preserved — that shape is the signal), names replaced,
  dates modernized. Prompt-safe after the recorded transformation.
- **structure-only** — may inform shape decisions but must never be
  pasted into a prompt. (No file currently carries this mode.)

The same-sender trio in `notification/` is deliberate: one
`notifications@` address playing three different shapes (individual
event, receipt, weekly digest) is the classifier stress case.

## PII policy and enforcement

No real names, addresses, hosts, phone numbers, or trackers may enter
prompts or generated output. Allowed domains everywhere (headers and
bodies): `example.com` / `example.net` / `example.org` and any
`*.example`, `*.example.com`, `*.test`, `*.invalid`, `*.localhost`.

This is enforced, not aspirational: `tests/exemplars.rs` scans every
file (addresses, URL hosts including userinfo tricks and the spaced-URL
phishing tell, bare domain tokens) and pins per-type count floors.
Provenance header lines are exempt from the scan — they are the
citation, and they are stripped before prompt use.

## Regeneration notes

Raw corpora are not vendored. Re-download (to a directory outside the
repo) from the URLs in each file's Source header or the skill
`synthetic-email-exemplar-sources`; the anonymization pass then
re-applies by hand — there is no script, by design: each specimen's
transformation is a judgment call recorded in its Notes header.
