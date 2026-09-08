# Structured-output options for the AnyMatter expander (z.ai GLM API)

Research date: 2026-09-08. Scope: making GLM 5.3 via the z.ai API
(`https://api.z.ai/api/coding/paas/v4/chat/completions`) emit large,
strictly-valid structured JSON (fictional email universes: cast, threads,
emails with ~15 fields each, staged calls). Observed failure classes:
wrong field types, invented keys, placeholder ids, missing required
fields, duplicated entities, ignored count instructions, arithmetic
constraint drift. All sources are public URLs; no personal data.

---

## 1. Does z.ai support strict JSON Schema constrained decoding?

**No — the native z.ai API has no `response_format: {"type": "json_schema"}`.
Only `text` and `json_object` exist.** Findings, primary sources first:

- The official OpenAPI spec for `POST /paas/v4/chat/completions` defines
  `response_format.type` as an enum of exactly `text` and `json_object`.
  No `json_schema`, no `strict`, no `name`/`schema` sub-fields.
  https://docs.z.ai/api-reference/llm/chat-completion
- The z.ai "Structured Output" guide shows exactly the pattern the
  AnyMatter expander already uses: put the schema **in the system prompt**,
  set `response_format={"type":"json_object"}`, then **validate
  client-side** with `jsonschema` and handle `ValidationError` yourself.
  Models listed as supporting it: glm-5, glm-4.7, glm-4.6, glm-4.5, etc.
  https://docs.z.ai/guides/capabilities/struct-output
- An independently verified GLM-5.3 hands-on matrix (2026-08-14, real API
  calls) states it explicitly: "`response_format` supports `text` and
  `json_object`; the upstream does not list a `json_schema` mode. When you
  need strict schema conformance, embed the JSON Schema in the prompt and
  validate client-side."
  https://aihubmix.com/blog/glm-5-3-hands-on-guide-always-on-thinking-three-effort-levels-and-the-api-support-matrix
- Zhipu's mainland docs (docs.bigmodel.cn) mirror the same json-object +
  schema-in-prompt pattern for GLM; no json_schema mode documented there
  either. A V2EX thread confirms domestic models historically shipped
  JSON *mode*, not JSON *schema* enforcement.
  https://docs.bigmodel.cn / https://v2ex.com/t/1152314

**What `json_object` guarantees vs not** (per OpenAI's canonical
comparison, which the whole industry inherited): valid JSON *syntax*, but
**no schema adherence** — wrong types, invented keys, and missing fields
are all expected failure modes of JSON mode. That matches the expander's
observed failure classes exactly.
https://developers.openai.com/api/docs/guides/structured-outputs

**Tool/function calling IS supported** and is the alternative structured
channel: `tools[]` with `function.parameters` as a JSON Schema object,
up to 128 functions, `tool_choice` **`auto` only** (no forced
`{"type":"function"}`, no `strict` flag), `tool_calls[].function.arguments`
returned as a JSON string; `tool_stream` supported on GLM-5.3/5.2/5.1/5/4.7/4.6.
https://docs.z.ai/guides/capabilities/function-calling
Caveats: z.ai does not document strict-mode constrained decoding for tool
arguments either — arguments are model-generated JSON that you must still
validate, and there are real-world reports of malformed tool-argument JSON
from GLM-5-family models (see §4).

**OpenRouter's "supports structured outputs" on GLM pages is not z.ai
native support.** OpenRouter implements `json_schema` per *provider
endpoint*: it routes only to endpoints that support it and notes
enforcement "varies by provider: some guarantee schema-conforming output,
while others translate your schema ... or treat it as a strong hint".
GLM-4.6/4.7/5/5.2 pages list several providers (DeepInfra, Novita,
AtlasCloud, ...) — inference platforms that add their own constrained
decoding (vLLM/SGLang-style) in front of GLM weights.
https://openrouter.ai/docs/guides/features/structured-outputs,
https://openrouter.ai/z-ai/glm-5.2

**Bottom line:** on the z.ai endpoint there is no API-level schema
enforcement today. Schema conformance must come from prompt + client-side
validation + retries, or from restructuring the task (§2/§3), or from a
different serving path (OpenRouter providers, or self-hosting GLM weights
behind vLLM/SGLang/xgrammar).

---

## 2. Industry best practice for 500–3000-line LLM JSON

Consensus across OpenAI docs, practitioner reports, and benchmarks:

**a) Don't emit the whole artifact in one call — decompose until each
unit is verifiable, then verify each unit.**
- The "generate one big JSON blob" failure modes are catalogued almost
  identically to AnyMatter's: schema drift (types change between runs),
  all-or-nothing failure (one bad token kills 200+ lines), no partial
  recovery, hallucinated filler for required fields, and degradation that
  grows with output length ("The longer the output, the more likely it
  seems to miss quotations, or mix things up").
  https://dev.to/aws-builders/llms-suck-at-generating-large-structured-data-tips-on-how-to-get-your-ai-agent-to-do-it-reliably-3mop,
  https://www.reddit.com/r/LocalLLaMA/comments/16e8qa0/generating_json_with_self_hosted_llm/
- OpenAI's own structured-outputs guidance: when outputs still contain
  mistakes, "try adjusting your instructions, providing examples in the
  system instructions, or **splitting tasks into simpler subtasks**".
  https://developers.openai.com/api/docs/guides/structured-outputs
- A production report at similar scale (annotating 5,000-word chapters):
  one-shot structured JSON "would silently drop the last third of lines
  or invent characters that were never registered"; switching to
  per-item validated calls fixed it (same URL as the dev.to post,
  comments).

**b) Generate → validate → repair with the error fed back (the
instructor loop).** Validate each response against a typed schema; on
failure, send the exact validation error back to the model and retry
(2–3×). This is the core of Instructor (Pydantic in, retries with
error context) and it demonstrably beats catch-and-reparse.
https://python.useinstructor.com/concepts/validation/,
https://python.useinstructor.com/learning/validation/retry_mechanisms/
For Rust the same loop is just serde + a validator + one follow-up
message containing the error string.

**c) Few-shot with a complete valid example beats schema-in-prompt
alone; best is both.** Even where a strict output_schema exists, Google's
ADK maintainers recommend still providing few-shot examples "to guide
the model on the content and ensure reliable, accurate structured
output". z.ai's own guide embeds a full example JSON alongside the
schema. https://github.com/google/adk-python/discussions/3071,
https://docs.z.ai/guides/capabilities/struct-output

**d) Constrained decoding engines (outlines / xgrammar / llguidance /
OpenAI strict / Gemini) are the only *guarantee* of schema conformance —
but they guarantee syntax/shape, not content.**
- JSONSchemaBench (10K real-world schemas, 6 engines): engines differ in
  schema coverage and latency; format validity is the enforced property.
  https://arxiv.org/abs/2501.10868
- "Constrained decoding provides a format guarantee, not a semantic
  guarantee ... when the model doesn't know the value, it produces a
  plausible-sounding fabrication rather than expressing uncertainty" —
  i.e., even with strict decoding, AnyMatter's *arithmetic drift and
  count violations* would not be fixed by grammar alone.
  https://tianpan.co/blog/2026-04-16-grammar-constrained-generation-output-reliability
- "Let Me Speak Freely?" (EMNLP 2024 Industry): format restrictions can
  *degrade* task accuracy (reasoning) on some models; loose
  "reply in JSON" instructions were less harmful than strict
  constrained decoding on then-current models. Treat constrained
  decoding as a syntax tool, not a quality tool, and keep semantic
  constraints (counts, arithmetic, referential integrity) in code.
  https://arxiv.org/abs/2408.02442

**e) Counts and arithmetic are the model's weakest spot — the standard
fix is to stop asking.** Loop in the caller to produce exactly N items
(one call per item or small batch), and compute sums/shares in code.
This is the recurring answer in the practitioner literature above
(builder pattern, per-item validation) and matches the expander's
"asked for 12 emails, delivered 8" failure: counts asked in prose are
requests, not constraints.

---

## 3. "LLM as content filler, code as architect"

Three concrete patterns, in rising order of structure:

**a) Template with typed holes** — code owns the JSON document and IDs;
the model only ever produces small fragments (string fields, enum
values, short arrays) that code splices in. Invalid-output surface
collapses to "is this string acceptable", which is trivially
checkable. This is the direct fix for wrong-types/invented-keys/
placeholder-ids: the model never emits keys, ids, or structure at all.

**b) Builder/accumulator tools** — give the model `add_person`,
`add_thread`, `add_email` style tool calls whose parameters are a JSON
Schema; each call is a validation checkpoint that can reject bad input
*immediately with a message the model sees on the next turn*; the
structured output accumulates outside the token window. Reported as
"the most reliable way" to get large structured data out of LLMs; the
same article's commenters confirm the pattern at production scale
(book-chapter annotation) and add the dedupe lesson: builder tools need
idempotency keys / merge rules, "otherwise a model that revisits
evidence will happily append near-duplicates forever" — exactly
AnyMatter's duplicated-entities failure.
https://dev.to/aws-builders/llms-suck-at-generating-large-structured-data-tips-on-how-to-get-your-ai-agent-to-do-it-reliably-3mop

**c) Staged pipeline with code-owned invariants** — the expander already
does staged calls; the missing piece is which side owns the invariants.
In all reported patterns, deterministic structure (ids, counts, foreign
keys, share arithmetic, date ordering) is generated by code, and the
model fills prose fields only. OpenAI's framing is the same: response
schemas structure what the model says, but "they are not a replacement
for validation, product logic, or safety handling".
https://chatai.guide/api/structured-outputs/

**Evidence on relative effect:** there is no controlled public A/B of
template-holes vs full-JSON on one model, but the convergent evidence
is strong: every production report at 500+ lines of structured output
that fixed reliability did it by shrinking the model's structural
responsibility (per-item calls / builder tools), not by prompt-tuning
the big blob. The failure classes that disappear first are precisely
AnyMatter's: wrong types, invented keys, placeholder ids, duplicates,
count drift. What remains is content quality, which no structural fix
addresses.

---

## 4. GLM-5.3 / 5.3-Flash specifics

- **`thinking: {"type":"disabled"}` is not honored on GLM-5.3.** Verified
  2026-08-14: thinking is always on; `disabled` returns HTTP 200 and is
  silently converted to `reasoning_effort: "low"` — reasoning tokens are
  still generated. The expander's "thinking disabled" is therefore
  likely a no-op on this model family. To minimize thinking, send
  `reasoning_effort: "low"` explicitly.
  https://aihubmix.com/blog/glm-5-3-hands-on-guide-always-on-thinking-three-effort-levels-and-the-api-support-matrix
- **JSON mode on GLM-5.3 = `json_object` only** (verified same source,
  consistent with §1). GLM-5.3-Flash: function calls + JSON mode work,
  but "support varies by provider; some gateways mark structured output
  as unsupported" — structured-output support is a property of the
  serving endpoint, not the weights.
  https://www.datacamp.com/blog/glm-5-3-flash
- **Long structured outputs from the GLM-5 family are a known weak
  point across providers** (not z.ai-specific), especially malformed
  JSON in tool-call arguments under long contexts:
  - vLLM: GLM-5.1 tool-call parsing fails intermittently; related
    GLM-5 streaming issues ("arguments ... cannot be parsed into JSON").
    https://github.com/vllm-project/vllm/issues/42400
  - GLM-5 via NVIDIA NIM: "tool calls intermittently contain malformed
    JSON arguments (missing/truncated braces), causing repeated parse
    failures and retry loops". https://github.com/zai-org/GLM-5/issues/15
  - GLM-5.1 on Ollama cloud: "malformed JSON in tool call arguments —
    often truncation, missing closing braces" specifically **in long
    contexts**. https://github.com/NousResearch/hermes-agent/issues/13042
  - GLM-4.6/5.2 via Fireworks: edit/write tool calls rejected as
    invalid JSON, hard session failures.
    https://github.com/charmbracelet/crush/issues/3153
  These are serving-stack reports (not the z.ai API itself), but they
  all share AnyMatter's signature: the longer the structured output,
  the more likely truncation/shape errors.
- **Instruction-following on counts**: no public GLM-5.3-specific bug
  tracker admission found; count drift on long generation is generic
  LLM behavior (§2e), and GLM docs recommend no mitigation beyond
  prompt instructions. Treat count compliance as unfixable-by-prompt.
- Parameter notes that interact with the above: temperature range
  [0.0, 1.0] default 1.0 (z.ai silently accepts out-of-range on some
  APIs), top_p [0.01, 1.0] default 0.95, max output 128K (131,072),
  `tool_choice` supports only `auto` (plus `none` on chat completions),
  parallel tool calls declared supported on GLM-5.3.

---

## Recommendation for AnyMatter expander

Ranked by expected reliability gain per unit of work:

1. **Move all structure and invariants into Rust; let the model fill
   typed holes only.** Code generates the universe skeleton: ids
   (`P01`/`T01`/`E01` assigned deterministically), exact counts (loop
   until N entities exist), cross-references (sender/recipient ids from
   the code-owned cast list), share/class arithmetic (derive shares in
   code from target percentages the model picks), and the JSON document
   itself. Per call the model returns ONLY prose fields for one entity
   (or one email): subject, body, summaries, persona traits — strings
   and enums. This deletes wrong-types, invented keys, placeholder ids,
   missing fields, duplicates, count drift, and arithmetic drift *by
   construction*. (§2a, §3a/b — the pattern every production report at
   this scale converged on.)
2. **Shrink the unit of generation to one entity per call + validate +
   repair-with-error.** Keep `response_format json_object` (syntax
   guarantee), validate each fragment with serde types
   (`deny_unknown_fields`, enums, length bounds), and on failure retry
   once with the exact validation error in the follow-up message
   (instructor-style loop). Failures become local: one bad field costs
   one regeneration, not the universe. (§2a/b)
3. **Prompt upgrades inside whatever shape remains:** embed both a
   compact schema AND one complete valid example (few-shot) for each
   fragment type; state key names as closed sets ("use exactly these
   keys, no others"); pin `reasoning_effort: "low"` and accept that
   thinking is not disableable on 5.3. (§2c, §4)
4. **Tool-calling as the fragment channel** — `add_email`,
   `add_thread` builder functions with schema-typed parameters — is the
   natural evolution of #2 if plain-JSON fragments still drift: it gets
   schema-typed arguments and per-call rejection with feedback. On z.ai
   it is NOT a strict-decoding guarantee (no strict mode, `auto` only)
   and GLM-5-family malformed-arguments reports exist, so it is a
   channel change, not a correctness guarantee. (§1, §3b, §4)
5. **If hard schema enforcement ever becomes a requirement:** route the
   expander through a provider endpoint with native `json_schema`
   constrained decoding (OpenRouter GLM providers with
   `require_parameters`, or self-hosted GLM weights behind
   vLLM/SGLang with xgrammar guided_json) — and remember the format-
   not-semantics caveat: counts/arithmetic still belong in code, and
   strict constraint can slightly hurt content quality ("Let Me Speak
   Freely"). Lowest priority for AnyMatter; options 1–2 remove the
   need. (§1, §2d)
