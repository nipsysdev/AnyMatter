//! anymatter-cli: the headless MCP server exposing AnyMatter's store
//! pipeline to agents (the synthetic eval harness is the primary
//! client). Stdio transport; stdin EOF is the designed exit path and
//! the process must always leave exit code 0 on that path, with no
//! orphaned sidecar behind it.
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

use anymatter_lib::headless::labels::Versions;
use anymatter_lib::headless::{
    ask_envelope, eval_labels_snapshot, health_snapshot, import_mbox, open_store, ModelEndpoint,
    PipelineRunner,
};
use anymatter_lib::store::Store;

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
    let endpoint = {
        let resolve = tokio::task::spawn_blocking(move || {
            anymatter_lib::headless::model::resolve_endpoint(&pidfile, SPAWN_HEALTH_TIMEOUT)
        });
        match resolve.await {
            Ok(endpoint) => Arc::new(endpoint),
            Err(_) => {
                eprintln!("[anymatter:cli] model resolve failed");
                exit(1);
            }
        }
    };
    eprintln!(
        "[anymatter:cli] model endpoint kind={}",
        endpoint.kind_code()
    );

    let server = CliServer {
        store: store.clone(),
        endpoint: endpoint.clone(),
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
    let _ = service.waiting().await;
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
    server.endpoint.shutdown();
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
    state: anymatter_lib::headless::pipeline::PipelineState,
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
    endpoint: Arc<ModelEndpoint>,
    pipeline: Arc<PipelineRunner>,
}

#[tool_router(server_handler)]
impl CliServer {
    #[tool(
        description = "Import an mboxrd corpus file into the store (path, not bytes). Primary use: synthetic eval corpus ingestion; re-importing the same file stem is an error."
    )]
    async fn ingest_corpus(
        &self,
        Parameters(IngestParams { mbox_path }): Parameters<IngestParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let path = PathBuf::from(mbox_path);
        let report = tokio::task::spawn_blocking(move || import_mbox(&store, &path))
            .await
            .map_err(|_| ErrorData::internal_error("ingest task failed", None))?
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        json_result(IngestDoc {
            schema_version: 1,
            messages: report.messages,
            conversations: report.conversations,
            bodies_ready: report.bodies_ready,
            bodies_unavailable: report.bodies_unavailable,
        })
    }

    #[tool(
        description = "Start the extraction pipeline drain (layer-1 LLM extraction over body-ready messages) until idle. Requires a configured model endpoint. Primary use: synthetic eval fact extraction."
    )]
    async fn run_pipeline(&self) -> Result<CallToolResult, ErrorData> {
        let (base_url, model) = match self.endpoint.as_ref() {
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
        description = "Snapshot of the extraction pipeline run: counters, idle flag, last fixed error code, and the four derivation versions."
    )]
    async fn pipeline_status(&self) -> Result<CallToolResult, ErrorData> {
        json_result(PipelineStatusDoc {
            schema_version: 1,
            versions: Versions::current(),
            state: self.pipeline.snapshot(),
        })
    }

    #[tool(
        description = "Grounded question over the store: router LLM call, SQL retrieval, responder LLM call. Returns a versioned envelope with a fixed-code status. Primary use: synthetic eval Q&A checks."
    )]
    async fn ask_query(
        &self,
        Parameters(AskParams { question }): Parameters<AskParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let endpoint = self.endpoint.clone();
        let envelope =
            tokio::task::spawn_blocking(move || ask_envelope(&store, &endpoint, &question))
                .await
                .map_err(|_| ErrorData::internal_error("ask task failed", None))?;
        json_result(envelope)
    }

    #[tool(
        description = "The stable eval labels document: every message, conversation, and fact row with derivation versions. Primary use: synthetic eval grading (schema_version pins the contract)."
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
        description = "Liveness snapshot: store open state and message count, model endpoint configuration and health, derivation versions."
    )]
    async fn health(&self) -> Result<CallToolResult, ErrorData> {
        let store = self.store.clone();
        let endpoint = self.endpoint.clone();
        let doc = tokio::task::spawn_blocking(move || health_snapshot(&store, &endpoint))
            .await
            .map_err(|_| ErrorData::internal_error("health task failed", None))?;
        json_result(doc)
    }
}
