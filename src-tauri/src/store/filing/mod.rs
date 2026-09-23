//! The incremental filing pipeline. `tick` drives it: claim one
//! conversation per invocation (scheduler order from `ordering`), ask
//! the model once (assign-or-create, `llm`), and land the decision
//! through the kb ledger writers in a single transaction. `automated`
//! supplies the human/automated scheduling hint from headers captured
//! at ingestion (`message_sniff_headers`, v20); `candidates` builds
//! the lineage + FTS candidate list; bookkeeping rows live in
//! `message_filings` (v19). Persistence choices and laws are
//! documented in `tick`'s docblock.

// The tree is fully built and test-reached, but nothing in the lib
// calls filing_tick until the wave-4 loop wires it into the cadence.
#![allow(dead_code)]

pub mod automated;
pub mod candidates;
pub mod llm;
pub mod ordering;
pub mod tick;
