//! anymatter-cli: the headless MCP server exposing AnyMatter's store
//! pipeline to agents (the synthetic eval harness is the primary
//! client). Stdio transport; stdin EOF is the designed exit path and
//! the process must always leave exit code 0 on that path, with no
//! orphaned sidecar behind it. The MCP session serves immediately;
//! model endpoint resolution runs in the background into the shared
//! slot, so a cold sidecar never stalls the initialize handshake.
//!
//! PRIVACY: stdout is protocol-only; every diagnostic goes to stderr
//! as fixed codes and counts, never message-derived text.

use std::path::PathBuf;
use std::process::exit;
use std::sync::Arc;
use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars;
use rmcp::tool;
use rmcp::tool_router;
use rmcp::{ErrorData, ServiceExt};
use serde::{Deserialize, Serialize};

use anymatter_lib::headless::{
    ask_envelope, eval_labels_snapshot, health_snapshot, import_mbox, open_store, EndpointSlot,
    EndpointStatus, ModelEndpoint, PipelineRunner, PipelineState, Store, Versions,
};

/// How long a freshly spawned sidecar has to become healthy before
/// the CLI gives up on the model and runs model-less.
const SPAWN_HEALTH_TIMEOUT: Duration = Duration::from_secs(300);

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
    let store = match open_store(&db_path) {
        Ok(store) => Arc::new(store),
        Err(_) => {
            eprintln!("[anymatter:cli] store open failed");
            exit(1);
        }
    };
    let pidfile = db_path.with_file_name("anymatter-cli-mlx.pid");
    let slot = Arc::new(EndpointSlot::new());
    slot.spawn_resolver(pidfile, SPAWN_HEALTH_TIMEOUT);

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
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct AskParams {
    question: String,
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
    #[serde(flatten)]
    state: PipelineState,
}

fn json_result<T: Serialize>(doc: T) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::json(doc)?]))
}

fn fixed_error(code: &str) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::error(vec![ContentBlock::text(code)]))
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
        description = "Import an mboxrd corpus file into the store (path, not bytes; absolute path recommended). Primary use: synthetic eval corpus ingestion; re-importing the same file stem is an error."
    )]
    async fn ingest_corpus(
        &self,
        Parameters(IngestParams { mbox_path }): Parameters<IngestParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let path = PathBuf::from(mbox_path);
        match tokio::task::spawn_blocking(move || import_mbox(&store, &path)).await {
            Ok(Ok(report)) => json_result(IngestDoc {
                schema_version: 1,
                messages: report.messages,
                conversations: report.conversations,
                bodies_ready: report.bodies_ready,
                bodies_unavailable: report.bodies_unavailable,
            }),
            // Import errors are fixed strings by contract.
            Ok(Err(e)) => fixed_error(&e.to_string()),
            Err(_) => Err(ErrorData::internal_error("ingest task failed", None)),
        }
    }

    #[tool(
        description = "Start the extraction pipeline drain (layer-1 LLM extraction over body-ready messages, one layer-0 pass at idle) until idle. Requires a usable model endpoint; returns the fixed error 'model warming' while the sidecar is still starting. Primary use: synthetic eval fact extraction."
    )]
    async fn run_pipeline(&self) -> Result<CallToolResult, ErrorData> {
        let endpoint = match self.slot.status() {
            EndpointStatus::Warming | EndpointStatus::Confirming { .. } => {
                return fixed_error("model warming");
            }
            EndpointStatus::Unavailable(code) => return fixed_error(code),
            EndpointStatus::Ready { endpoint } => endpoint,
        };
        let (base_url, model) = match endpoint.as_ref() {
            ModelEndpoint::External { base_url, model }
            | ModelEndpoint::Spawned {
                base_url, model, ..
            } => (base_url.clone(), model.clone()),
            ModelEndpoint::None => return fixed_error("model not configured"),
        };
        match self.pipeline.start_network(&base_url, &model) {
            Ok(()) => json_result(StartedDoc {
                schema_version: 1,
                started: true,
            }),
            Err(code) => fixed_error(code),
        }
    }

    #[tool(
        description = "Snapshot of the extraction pipeline run: counters, idle flag, last fixed error code, and the four derivation versions. terminal ⟺ running=false; idle_done=success; last_error=failure; retries do not revisit transport-failed messages (grade per-message extraction_state from eval_labels)."
    )]
    async fn pipeline_status(&self) -> Result<CallToolResult, ErrorData> {
        json_result(PipelineStatusDoc {
            schema_version: 1,
            versions: Versions::current(),
            state: self.pipeline.snapshot(),
        })
    }

    #[tool(
        description = "Grounded question over the store: router LLM call, SQL retrieval, responder LLM call. Questions truncate at 1000 chars. Status vocabulary: ok | model warming | model not configured | model spawn failed | model unhealthy | model shutdown | ask requires the local model | empty question | store inactive | search failed | ask failed. Primary use: synthetic eval Q&A checks."
    )]
    async fn ask_query(
        &self,
        Parameters(AskParams { question }): Parameters<AskParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let status = self.slot.status();
        let envelope =
            tokio::task::spawn_blocking(move || ask_envelope(&store, &status, &question))
                .await
                .map_err(|_| ErrorData::internal_error("ask task failed", None))?;
        json_result(envelope)
    }

    #[tool(
        description = "The stable eval labels document: every message, conversation, and fact row with derivation versions. Current fact claim = source model AND status candidate|auto_accepted (superseded rows are audit trail only); classification is currently unwritten by the headless pipeline (no production classifier). Primary use: synthetic eval grading (schema_version pins the contract)."
    )]
    async fn eval_labels(&self) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let doc = tokio::task::spawn_blocking(move || eval_labels_snapshot(&store))
            .await
            .map_err(|_| ErrorData::internal_error("labels task failed", None))?;
        match doc {
            Ok(doc) => json_result(doc),
            Err(code) => fixed_error(&code),
        }
    }

    #[tool(
        description = "Liveness snapshot: store open state and message count, model endpoint configuration, health, and warming flag, derivation versions."
    )]
    async fn health(&self) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let status = self.slot.status();
        let env_configured = self.slot.env_configured();
        let doc =
            tokio::task::spawn_blocking(move || health_snapshot(&store, &status, env_configured))
                .await
                .map_err(|_| ErrorData::internal_error("health task failed", None))?;
        json_result(doc)
    }
}
