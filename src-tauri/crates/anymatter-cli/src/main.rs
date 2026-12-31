//! anymatter-cli: the headless MCP server exposing AnyMatter's store
//! pipeline to agents (the synthetic eval harness is the primary
//! client). Stdio transport; stdin EOF is the designed exit path and
//! the process must always leave exit code 0 on that path, with no
//! orphaned sidecar behind it. The MCP session serves immediately;
//! model endpoint resolution runs in the background into the shared
//! slot, so a cold sidecar never stalls the initialize handshake.
//!
//! Exit codes: 0 = clean stdin-EOF session (or a client that vanished
//! before initialize), 1 = store open or serve failure, 2 = missing
//! db path, 3 = store in use by another CLI session (the
//! single-instance store lock, acquired before the store opens).
//!
//! PRIVACY: stdout is protocol-only; every diagnostic goes to stderr
//! as fixed codes and counts, never message-derived text.

use std::path::PathBuf;
use std::process::exit;
use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars;
use rmcp::tool;
use rmcp::tool_router;
use rmcp::{ErrorData, ServiceExt};
use serde::{Deserialize, Serialize};

use anymatter_lib::headless::{
    ask_envelope, eval_labels_snapshot, health_snapshot, import_mbox, open_store, search_mail,
    seed_sender_facts, EndpointSlot, MailboxKind, PipelineRunner, PipelineState, SenderClassSeed,
    Store, StoreLock, StoreLockError, Versions,
};

fn main() {
    // Panic payloads can embed message-derived text; keep the
    // location, drop the payload (same rule as the app).
    std::panic::set_hook(Box::new(|info| match info.location() {
        Some(loc) => eprintln!("[anymatter:cli] panic at {loc}"),
        None => eprintln!("[anymatter:cli] panic"),
    }));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(run());
}

async fn run() {
    let Some(db_path) = db_from_argv_or_env() else {
        eprintln!("usage: anymatter-cli --db <PATH>  (or set ANYMATTER_DB)");
        exit(2);
    };
    // One CLI session per store: a second session would adopt the
    // same sidecar, and its exit would kill it for both. The lock is
    // held for the process lifetime; the kernel releases it on death.
    let _store_lock = match StoreLock::acquire(&db_path) {
        Ok(lock) => lock,
        Err(StoreLockError::Contended) => {
            eprintln!("[anymatter:cli] store in use by another session");
            exit(3);
        }
        Err(StoreLockError::Unavailable) => {
            eprintln!("[anymatter:cli] store open failed");
            exit(1);
        }
    };
    let store = match open_store(&db_path) {
        Ok(store) => Arc::new(store),
        Err(_) => {
            eprintln!("[anymatter:cli] store open failed");
            exit(1);
        }
    };
    // Orphan sweep before the resolver can spawn a fresh sidecar
    // (no-op unless ANYMATTER_MLX_SIDECAR resolves a binary).
    anymatter_lib::cli_startup_sweep();
    let slot = Arc::new(EndpointSlot::new());
    slot.spawn_resolver();

    let server = CliServer {
        store: store.clone(),
        slot: slot.clone(),
        pipeline: Arc::new(PipelineRunner::new(store)),
    };
    let service = match server.clone().serve(rmcp::transport::stdio()).await {
        Ok(service) => service,
        // A client that vanished before the initialize handshake
        // (probe spawn, dropped pipe) is a clean session of zero
        // requests, not a failure.
        Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => {
            eprintln!("[anymatter:cli] client closed before initialize");
            shutdown(&server);
            exit(0);
        }
        Err(_) => {
            eprintln!("[anymatter:cli] serve failed");
            shutdown(&server);
            exit(1);
        }
    };
    if service.waiting().await.is_err() {
        eprintln!("[anymatter:cli] serve loop failed");
        shutdown(&server);
        exit(1);
    }
    shutdown(&server);
    exit(0);
}

fn db_from_argv_or_env() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--db" => Some(PathBuf::from(path)),
        (None, None, None) => std::env::var_os("ANYMATTER_DB")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        _ => None,
    }
}

fn shutdown(server: &CliServer) {
    server.pipeline.stop_and_join();
    server.slot.shutdown();
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct IngestParams {
    mbox_path: String,
    /// Mailbox role the import declares: "archive" (default) or
    /// "sent". Unknown values are a tool error.
    #[serde(default)]
    mailbox_kind: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct AskParams {
    question: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SearchMailEvalParams {
    terms: String,
    limit: u32,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SeedSenderFactsParams {
    seeds: Vec<SeedSenderClassParam>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SeedSenderClassParam {
    rfc_message_id: String,
    sender_class: String,
}

#[derive(Serialize)]
struct IngestDoc {
    schema_version: u32,
    messages: u64,
    conversations: u64,
    bodies_ready: u64,
    bodies_unavailable: u64,
}

#[derive(Serialize)]
struct StartedDoc {
    schema_version: u32,
    started: bool,
}

#[derive(Serialize)]
struct PipelineStatusDoc {
    schema_version: u32,
    versions: Versions,
    /// Flattened into one flat status object for the eval client's
    /// polling.
    #[serde(flatten)]
    state: PipelineState,
}

fn json_result<T: Serialize>(doc: T) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::json(doc)?]))
}

fn fixed_error(code: &str) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(code)]))
}

/// The per-tool spawn_blocking wrapper: a panicked task surfaces as
/// the tool's fixed internal error. Callers keep their specific
/// result-shape mapping.
async fn blocking_tool<T, F>(task: &'static str, work: F) -> Result<T, ErrorData>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ErrorData::internal_error(task, None))
}

#[derive(Clone)]
struct CliServer {
    store: Arc<Store>,
    slot: Arc<EndpointSlot>,
    pipeline: Arc<PipelineRunner>,
}

#[tool_router(server_handler)]
impl CliServer {
    #[tool(
        description = "Import an mboxrd corpus file into the store (path, not bytes; absolute path recommended). Optional mailbox_kind declares the mailbox role: 'archive' (default) or 'sent' — sent activates own-address derivation and the other sent-mail consumers. Primary use: synthetic eval corpus ingestion (corpus.mbox as archive, sent.mbox as sent); re-importing the same file stem is an error. The report's conversations counts conversations this import created; a batch that only joins existing ones reports 0."
    )]
    async fn ingest_corpus(
        &self,
        Parameters(IngestParams {
            mbox_path,
            mailbox_kind,
        }): Parameters<IngestParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let kind = match mailbox_kind.as_deref() {
            None | Some("archive") => MailboxKind::Archive,
            Some("sent") => MailboxKind::Sent,
            Some(_) => return fixed_error("unknown mailbox kind"),
        };
        let store = self.store.clone();
        let path = PathBuf::from(mbox_path);
        match blocking_tool("ingest task failed", move || {
            import_mbox(&store, &path, kind)
        })
        .await
        {
            Ok(Ok(report)) => json_result(IngestDoc {
                schema_version: 1,
                messages: report.messages,
                conversations: report.conversations,
                bodies_ready: report.bodies_ready,
                bodies_unavailable: report.bodies_unavailable,
            }),
            // Import errors are fixed strings by contract.
            Ok(Err(e)) => fixed_error(&e.to_string()),
            Err(e) => Err(e),
        }
    }

    #[tool(
        description = "Seed ground-truth sender-class facts: one message_meta/sender_class fact per message, keyed by the app's message id resolved from each rfc Message-ID (angle-bracket-stripped, the LabelsDoc form; import ids are negative). sender_class vocabulary: person | business | system | newsletter. Lands through the same store path as model facts, so canonical precedence applies — call AFTER run_pipeline to make the seeds the newest facts per key and override model opinions. Unknown Message-IDs are counted and listed in the result, not fatal; the tool errors only on total failure (empty list, unknown class vocabulary, nothing resolved, inactive store). Primary use: deterministic corpus grading and sender-classification fixtures."
    )]
    async fn seed_sender_facts(
        &self,
        Parameters(SeedSenderFactsParams { seeds }): Parameters<SeedSenderFactsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let payload: Vec<SenderClassSeed> = seeds
            .into_iter()
            .map(|seed| SenderClassSeed {
                rfc_message_id: seed.rfc_message_id,
                sender_class: seed.sender_class,
            })
            .collect();
        match blocking_tool("seed task failed", move || {
            seed_sender_facts(&store, &payload)
        })
        .await
        {
            Ok(Ok(doc)) => json_result(doc),
            Ok(Err(code)) => fixed_error(code),
            Err(e) => Err(e),
        }
    }

    #[tool(
        description = "Start the extraction pipeline drain (layer-1 LLM extraction over body-ready messages) until idle, then the filing drain (one assign-or-create LLM call per conversation into matters) until idle, then the embeddings drain (local e5 model over message passages, env ANYMATTER_EMBEDDINGS_MODEL; skipped and recorded when no model is staged), then one layer-0 pass. Requires a usable model endpoint; returns the fixed error 'model warming' while the sidecar is still starting. Primary use: synthetic eval fact extraction."
    )]
    async fn run_pipeline(&self) -> Result<CallToolResult, ErrorData> {
        let status = self.slot.status();
        let endpoint = match status.ready() {
            Ok(endpoint) => endpoint,
            Err(code) => return fixed_error(code),
        };
        let (base_url, model) = endpoint.config();
        match self.pipeline.start_network(base_url, model) {
            Ok(()) => json_result(StartedDoc {
                schema_version: 1,
                started: true,
            }),
            Err(code) => fixed_error(code),
        }
    }

    #[tool(
        description = "Snapshot of the extraction pipeline run: counters, idle flag, last fixed error code, and the four derivation versions. terminal ⟺ running=false; idle_done=success (extraction AND filing drains both reached idle, and the embeddings drain reached idle or recorded its skip); retries do not revisit transport-failed messages (grade per-message extraction_state from eval_labels). Additive filing counters (filed/tags_only/pending/failed) summarize the filing drain's message_filings bookkeeping (tags_only = gate declines, including create-suppressions); additive embeddings counters (embedded, skipped_no_model, elapsed_ms) summarize the embeddings drain — skipped_no_model=true means the semantic layer did not run because no e5 model was staged. Additive progress batch: while a drain phase runs, phase (extracting | filing | embedding) and progress {done, total, rate_per_sec, elapsed_ms, eta_ms} describe the CURRENT phase — done is per-run, total = done + live remaining (denominators read at snapshot time, not per tick; a failed read reports progress null, never a 0-total object), rate is the whole-phase average over ACTIVE time (ask-priority pause windows excluded, so rate and ETA hold steady while an ask runs), elapsed_ms is additive wall-clock milliseconds since the current phase began (pause windows included — elapsed is real time, only the rate uses active time; present whenever progress is, warm-up included — only the stderr line withholds it), and eta_ms is null until 5 items complete in the phase (a wrong ETA is worse than none); phase and progress are both null whenever no phase is active — between phases, during the layer-0 finishing pass, and on the idle landing. Additive live facts: last_email {sender, subject} names the last email whose extraction completed (replaced at each write completion, only ever set when both fields are known); email_facts lists that email's facts as {kind, subject, predicate, value}, oldest to newest, replaced wholesale at each write completion and capped at the newest 16; facts_total counts every fact written so far this run; last_matter is the name resolved from the latest Filed outcome (replaced per filing); matter_emails lists the subjects filed into that matter, oldest to newest, cleared when the next filing lands in a different matter and capped at the newest 30; filings_total counts every message filed so far this run. schema_version stays 1."
    )]
    async fn pipeline_status(&self) -> Result<CallToolResult, ErrorData> {
        let pipeline = self.pipeline.clone();
        let doc = blocking_tool("pipeline status task failed", move || PipelineStatusDoc {
            schema_version: 1,
            versions: Versions::current(),
            state: pipeline.snapshot(),
        })
        .await?;
        json_result(doc)
    }

    #[tool(
        description = "Grounded question over the store: router LLM call, SQL retrieval, deterministic answer rendering. Routed asks (search, counts, and plain list_senders) answer as typed forms rendered by code — no responder call; a terms-narrowed list_senders ask adds verified model picking; only tool-less questions get a responder LLM call for direct prose. Questions truncate at 1000 chars. Status vocabulary: ok | model warming | model not configured | model spawn failed | model unhealthy | model shutdown | ask requires the local model | empty question | store inactive | search failed | ask failed. On routed asks the result carries a router trace: decision fields (incl. unread_only and conversation; the action field carries search | counts | senders | none, or the terminal name unavailable | undecided when no decision was made), provenance (model | retried | unavailable | undecided), a backstop flag (deterministic who-is guard rewrote the decision), a degraded flag (truncated router output or no decision at all), the retrieval hit count, and on narrowed list_senders asks the picked/verified/filtered verification counts. The typed answer form (form field) is present whenever the ask reached a terminal outcome; it carries outcome (answered | no_tool | no_match | undecided | unavailable), lang (en | fr), the router tool that ran, code-rendered rows (each row carries an always-present kind: message | person | conversation, plus senderDisplay, senderAddress, subject, dateUnixS, and for person rows messageCount and group) for search and sender-list answers, counts (incl. scope fields) for count answers, per-row interpretation lines in notes, droppedRows (model-invented rows discarded), and plainText on the direct-answer path and as the sender-list tail (the automated-mail sentence, or the filtered-picks note). Primary use: synthetic eval Q&A checks."
    )]
    async fn ask_query(
        &self,
        Parameters(AskParams { question }): Parameters<AskParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let status = self.slot.status();
        let envelope = blocking_tool("ask task failed", move || {
            ask_envelope(&store, &status, &question)
        })
        .await?;
        json_result(envelope)
    }

    #[tool(
        description = "The synthetic eval's door to the app's real keyword search: runs the store's production bm25 search over the raw query terms with no rewrite, no ask layer, and no model, and returns the ranked SearchHit rows (message_id is the app's numeric message id as a JSON string, sent comes from the folder, snippets need a match). Primary use: French keyword-search retrieval measurement — this is the eval's instrument, not a product feature."
    )]
    async fn search_mail_eval(
        &self,
        Parameters(SearchMailEvalParams { terms, limit }): Parameters<SearchMailEvalParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        match blocking_tool("search task failed", move || {
            search_mail(&store, &terms, limit)
        })
        .await
        {
            Ok(Ok(doc)) => json_result(doc),
            Ok(Err(code)) => fixed_error(&code),
            Err(e) => Err(e),
        }
    }

    #[tool(
        description = "The stable eval labels document: every message, conversation, fact, KB person, and KB matter row with derivation versions. Current fact claim = source model AND status candidate|auto_accepted (superseded rows are audit trail only); classification is currently unwritten by the headless pipeline (no production classifier). Primary use: synthetic eval grading (schema_version pins the contract)."
    )]
    async fn eval_labels(&self) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        match blocking_tool("labels task failed", move || eval_labels_snapshot(&store)).await {
            Ok(Ok(doc)) => json_result(doc),
            Ok(Err(code)) => fixed_error(&code),
            Err(e) => Err(e),
        }
    }

    #[tool(
        description = "Liveness snapshot: store open state and message count, model endpoint configuration, health, and warming flag, derivation versions."
    )]
    async fn health(&self) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let status = self.slot.status();
        let env_configured = self.slot.env_configured();
        let doc = blocking_tool("health task failed", move || {
            health_snapshot(&store, &status, env_configured)
        })
        .await?;
        json_result(doc)
    }
}
