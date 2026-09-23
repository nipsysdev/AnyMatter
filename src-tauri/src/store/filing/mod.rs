//! The incremental filing pipeline. `tick` drives it: claim one
//! conversation per invocation (scheduler order from `ordering`), ask
//! the model once (assign-or-create, `llm`), and land the decision
//! through the kb ledger writers in a single transaction. `automated`
//! supplies the human/automated scheduling hint from headers captured
//! at ingestion (`message_sniff_headers`, v20); `candidates` builds
//! the lineage + FTS candidate list; bookkeeping rows live in
//! `message_filings` (v19). Persistence choices and laws are
//! documented in `tick`'s docblock.
//!
//! Production callers: the ingest filing backfill loop (GUI cadence)
//! and the headless `PipelineRunner` filing drain share `tick::filing_tick`.

pub(crate) mod automated;
pub(crate) mod candidates;
pub(crate) mod llm;
pub(crate) mod ordering;
pub(crate) mod tick;
