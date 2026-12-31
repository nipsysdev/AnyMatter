//! Integration tests for the anymatter-cli MCP server: spawn the real
//! binary over stdio, drive it with the rmcp client, and pin the
//! EOF-exit contract. The SwiftLM sidecar is faked with a
//! request-distinguishing std TcpListener server — no real model.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::ServiceExt;
use serde_json::{json, Value};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(tag: &str) -> PathBuf {
    let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "anymatter-cli-it-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cli_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_anymatter-cli"))
}

async fn spawn_cli(db: &Path, extra_env: &[(String, String)]) -> RunningService<RoleClient, ()> {
    let mut cmd = tokio::process::Command::new(cli_bin());
    cmd.arg("--db").arg(db);
    cmd.env_clear();
    cmd.env("ANYMATTER_DB", db);
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let transport = TokioChildProcess::new(cmd).expect("spawn anymatter-cli");
    ().serve(transport).await.expect("initialize anymatter-cli")
}

async fn call_tool(client: &RunningService<RoleClient, ()>, name: &str, arguments: Value) -> Value {
    let mut params = CallToolRequestParams::new(name.to_string());
    if let Some(map) = arguments.as_object() {
        params = params.with_arguments(map.clone());
    }
    let result = client.call_tool(params).await.expect("call tool");
    assert!(
        !result.is_error.unwrap_or(false),
        "tool {name} returned an error result"
    );
    match result.content.first() {
        Some(ContentBlock::Text(text)) => serde_json::from_str(&text.text).unwrap(),
        other => panic!("tool {name} returned non-text content: {other:?}"),
    }
}

/// Call expecting a tool-level error; returns the fixed error text.
async fn call_tool_error(
    client: &RunningService<RoleClient, ()>,
    name: &str,
    arguments: Value,
) -> String {
    let mut params = CallToolRequestParams::new(name.to_string());
    if let Some(map) = arguments.as_object() {
        params = params.with_arguments(map.clone());
    }
    let result = client.call_tool(params).await.expect("call tool");
    assert_eq!(
        result.is_error,
        Some(true),
        "tool {name} should be a tool-level error"
    );
    match result.content.first() {
        Some(ContentBlock::Text(text)) => text.text.clone(),
        other => panic!("tool {name} returned non-text content: {other:?}"),
    }
}

// Local copy of import::testdata::two_message_mbox — integration
// tests cannot see #[cfg(test)] items, so drift here is deliberate
// and must mirror the canonical home.
fn two_message_mbox() -> Vec<u8> {
    "From ann@example.test Thu Feb 20 14:04:05 2025\n\
     From: Ann One <ann@example.test>\n\
     To: Ben Two <ben@example.test>\n\
     Subject: Root note\n\
     Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
     Message-ID: <root@example.test>\n\
     Content-Type: text/plain; charset=utf-8\n\
     \n\
     The root body words.\n\
     \n\
     From bob@example.test Fri Feb 21 09:00:00 2025\n\
     From: bob@example.test\n\
     To: ann@example.test\n\
     Subject: Re: Root note\n\
     Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
     Message-ID: <reply@example.test>\n\
     In-Reply-To: <root@example.test>\n\
     References: <root@example.test>\n\
     Content-Type: text/plain; charset=utf-8\n\
     \n\
     Reply body words.\n"
        .to_string()
        .into_bytes()
}

// ---- fake SwiftLM ----

const HEALTH_OK: &str = r#"{"status":"ok","model":"fake-model"}"#;
const TYPED_REPLY: &str = "[]";
const EXTRACTION_REPLY: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;
const FILING_REPLY: &str = r#"{"action":"create","title":"Filed matter","observations":[]}"#;
const ROUTER_COUNTS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"count_mail","arguments":"{\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;
const ROUTER_SEARCH: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"search_mail","arguments":"{\"sender\":\"ann@example.test\",\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;
const ROUTER_DIRECT: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"answer_directly","arguments":"{\"lang\":\"en\"}"}}]},"finish_reason":"tool_calls"}]}"#;
const UNDECIDED_SENTENCE: &str =
    "I couldn't decide how to look that up — please try rephrasing the question.";
const UNAVAILABLE_SENTENCE: &str = "The local model isn't available right now — it may still be warming up. Please try again in a moment.";
const PLAIN_ANSWER: &str = "Two messages, both about the root note.";
const ROUTER_PROSE: &str = r#"{"choices":[{"message":{"role":"assistant","content":"I would rather just answer in prose."},"finish_reason":"stop"}]}"#;
const ROUTER_EMPTY_TOOL_CALLS: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[]},"finish_reason":"tool_calls"}]}"#;
const ROUTER_BAD_TOOL: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"delete_mail","arguments":"{\"everything\":true}"}}]},"finish_reason":"tool_calls"}]}"#;
const ROUTER_SEARCH_NO_LANG: &str = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c0","type":"function","function":{"name":"search_mail","arguments":"{\"sender\":\"ann@example.test\"}"}}]},"finish_reason":"tool_calls"}]}"#;
const CORRECTIVE_MARKER: &str = "was not a valid call to one of the tools";
const MISSING_LANG_MARKER: &str = "omitted the lang parameter";
const MISSING_LANG_TOOL_REPLY: &str = "tool call is missing the lang parameter";

/// Minimal SwiftLM stand-in on an ephemeral port: GET /health answers
/// the ready probe; POST /v1/chat/completions is classified by the
/// prompt it carries (layer-1 extraction vs ask router vs ask
/// responder) and answered with canned assistant content.
fn spawn_fake_swiftlm() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake swiftlm");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || loop {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(sock) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(sock);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            continue;
        }
        let is_health = request_line.starts_with("GET /health");
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => break,
                Ok(_) if header.trim_end().is_empty() => break,
                Ok(_) => {
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut body);
        }
        let response = if is_health {
            HEALTH_OK.to_string()
        } else {
            let body = String::from_utf8_lossy(&body);
            // Discriminators must match the system prompts at
            // their sources: facts/layer1.rs ("You extract
            // structured facts"), ask/router.rs ("You convert a
            // question"), ask/context.rs ("You are AnyMatter").
            if body.contains("You convert a question") {
                // Wire contract of the tools seam: the router request
                // must carry the menu and disabled thinking, and the
                // reply must put the tool call in the top-level
                // tool_calls channel — decide() reads only that
                // channel, so a content-wrapped canned reply routes
                // to the undecided terminal (the raw shape matches
                // spawn_fake_swiftlm_first_reply_router).
                assert!(
                    body.contains("\"tools\"") && body.contains("search_mail"),
                    "router request missing the tools menu"
                );
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap()["enable_thinking"],
                    Value::Bool(false),
                    "router request must disable thinking"
                );
                ROUTER_COUNTS.to_string()
            } else {
                let content = if body.contains("You extract typed facts from one email message") {
                    TYPED_REPLY
                } else if body.contains("You extract structured facts") {
                    EXTRACTION_REPLY
                } else if body.contains("You file one email conversation") {
                    FILING_REPLY
                } else if body.contains("You are AnyMatter") {
                    PLAIN_ANSWER
                } else {
                    // A misrouted request means the fake no longer
                    // models the real prompt set — fail loudly
                    // instead of answering garbage.
                    panic!(
                        "fake swiftlm: completion request matched no discriminator (len={}): \
                          tried 'You extract typed facts from one email message', 'You extract structured facts', 'You convert a question', \
                          'You file one email conversation', 'You are AnyMatter'",
                        body.len()
                    );
                };
                json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": content},
                        "finish_reason": "stop"
                    }]
                })
                .to_string()
            }
        };
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        let _ = stream.write_all(http.as_bytes());
        let _ = stream.flush();
    });
    port
}

// ---- tests ----

/// Fake whose router seam scripts the FIRST router completion from a
/// canned reply body and answers every later router call with the
/// counts tool call, exercising the corrective retry over the real
/// wire. Every router request body is captured for the test to
/// assert on.
fn spawn_fake_swiftlm_first_reply_router(
    first_router_reply: &'static str,
    router_requests: Arc<Mutex<Vec<Value>>>,
) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind retry fake swiftlm");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || loop {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(sock) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(sock);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            continue;
        }
        let is_health = request_line.starts_with("GET /health");
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => break,
                Ok(_) if header.trim_end().is_empty() => break,
                Ok(_) => {
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut body);
        }
        let response = if is_health {
            HEALTH_OK.to_string()
        } else {
            let body = String::from_utf8_lossy(&body);
            if body.contains("You convert a question") {
                router_requests
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).expect("router body parses"));
                // First reply: the scripted failure → corrective
                // retry. Later replies: the counts tool call.
                let seen = router_requests.lock().unwrap().len();
                if seen == 1 {
                    first_router_reply.to_string()
                } else {
                    ROUTER_COUNTS.to_string()
                }
            } else if body.contains("You are AnyMatter") {
                json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": PLAIN_ANSWER},
                        "finish_reason": "stop"
                    }]
                })
                .to_string()
            } else {
                panic!(
                    "fake swiftlm: completion request matched no discriminator (len={}): \
                     tried 'You convert a question', 'You are AnyMatter'",
                    body.len()
                );
            }
        };
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        let _ = stream.write_all(http.as_bytes());
        let _ = stream.flush();
    });
    port
}

/// Router fake with a SCRIPTED reply sequence: router calls answer
/// from the list in order, and anything past the script gets the
/// counts tool call — so a test scripting a two-call retry sequence
/// is never starved by a later unexpected call. Every router request
/// body is captured for assertions.
fn spawn_fake_swiftlm_scripted_router(
    script: Vec<&'static str>,
    router_requests: Arc<Mutex<Vec<Value>>>,
) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind scripted fake swiftlm");
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(0usize));
    std::thread::spawn(move || loop {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(sock) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(sock);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            continue;
        }
        let is_health = request_line.starts_with("GET /health");
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => break,
                Ok(_) if header.trim_end().is_empty() => break,
                Ok(_) => {
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut body);
        }
        let response = if is_health {
            HEALTH_OK.to_string()
        } else {
            let body = String::from_utf8_lossy(&body);
            if body.contains("You convert a question") {
                router_requests
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).expect("router body parses"));
                let call = {
                    let mut seen = seen.lock().unwrap();
                    let reply = script.get(*seen).copied().unwrap_or(ROUTER_COUNTS);
                    *seen += 1;
                    reply
                };
                call.to_string()
            } else if body.contains("You are AnyMatter") {
                json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": PLAIN_ANSWER},
                        "finish_reason": "stop"
                    }]
                })
                .to_string()
            } else {
                panic!(
                    "fake swiftlm: completion request matched no discriminator (len={}): \
                     tried 'You convert a question', 'You are AnyMatter'",
                    body.len()
                );
            }
        };
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        let _ = stream.write_all(http.as_bytes());
        let _ = stream.flush();
    });
    port
}

/// Router-terminal fake: EVERY router completion answers with the
/// same scripted reply. The first-reply fake cannot serve this role —
/// its later replies are hard-coded to the counts tool call so a
/// scripted failure always recovers — and the undecided terminal
/// needs prose on BOTH the first router call and the corrective
/// retry. Discriminator logic is unchanged from the other fakes.
fn spawn_fake_swiftlm_router_always(router_reply: &'static str) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind terminal fake swiftlm");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || loop {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Ok(sock) = stream.try_clone() else {
            continue;
        };
        let mut reader = BufReader::new(sock);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            continue;
        }
        let is_health = request_line.starts_with("GET /health");
        let mut content_length = 0usize;
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => break,
                Ok(_) if header.trim_end().is_empty() => break,
                Ok(_) => {
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            let _ = reader.read_exact(&mut body);
        }
        let response = if is_health {
            HEALTH_OK.to_string()
        } else {
            let body = String::from_utf8_lossy(&body);
            if body.contains("You convert a question") {
                router_reply.to_string()
            } else if body.contains("You are AnyMatter") {
                json!({
                    "choices": [{
                        "message": {"role": "assistant", "content": PLAIN_ANSWER},
                        "finish_reason": "stop"
                    }]
                })
                .to_string()
            } else {
                panic!(
                    "fake swiftlm: completion request matched no discriminator (len={}): \
                     tried 'You convert a question', 'You are AnyMatter'",
                    body.len()
                );
            }
        };
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        let _ = stream.write_all(http.as_bytes());
        let _ = stream.flush();
    });
    port
}

#[tokio::test]
async fn lists_exactly_the_expected_tools_and_reports_health() {
    let dir = scratch_dir("tools");
    let client = spawn_cli(&dir.join("m.db"), &[]).await;

    let tools = client.list_all_tools().await.expect("list tools");
    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "ask_query",
            "eval_labels",
            "health",
            "ingest_corpus",
            "pipeline_status",
            "run_pipeline",
            "search_mail_eval",
            "seed_sender_facts",
        ]
    );

    let health = call_tool(&client, "health", json!({})).await;
    assert_eq!(health["schema_version"], json!(1));
    assert_eq!(health["store"]["active"], json!(true));
    assert_eq!(health["store"]["messages"], json!(0));
    assert_eq!(health["model"]["configured"], json!(false));
    assert_eq!(health["model"]["healthy"], json!(false));
    assert_eq!(health["versions"]["extraction_version"], json!(4));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ingest_corpus_then_eval_labels_round_trips() {
    let dir = scratch_dir("ingest");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let client = spawn_cli(&dir.join("m.db"), &[]).await;

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["schema_version"], json!(1));
    assert_eq!(report["messages"], json!(2));
    assert_eq!(report["conversations"], json!(1));
    assert_eq!(report["bodies_ready"], json!(2));
    assert_eq!(report["bodies_unavailable"], json!(0));

    let labels = call_tool(&client, "eval_labels", json!({})).await;
    let messages = labels["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    let mut rfc_ids: Vec<&str> = messages
        .iter()
        .filter_map(|message| message["rfc_message_id"].as_str())
        .collect();
    rfc_ids.sort_unstable();
    assert_eq!(rfc_ids, vec!["reply@example.test", "root@example.test"]);
    assert!(messages
        .iter()
        .all(|message| message["origin"] == json!("import")));
    assert!(messages
        .iter()
        .all(|message| message["sender"].is_string() && message["subject"].is_string()));
    assert!(messages
        .iter()
        .all(|message| message["fail_reason"].is_null()));
    assert_eq!(labels["conversations"].as_array().unwrap().len(), 1);
    assert_eq!(labels["schema_version"], json!(1));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Import failures surface as tool-level errors with the fixed
/// string — not as JSON-RPC protocol errors.
#[tokio::test]
async fn ingest_failure_is_a_tool_error_not_a_protocol_error() {
    let dir = scratch_dir("ingest-err");
    let client = spawn_cli(&dir.join("m.db"), &[]).await;
    let error = call_tool_error(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": "/nonexistent/anymatter-it-corpus.mbox" }),
    )
    .await;
    assert_eq!(error, "mbox file unreadable");
    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The declared mailbox kind lands on the mailbox row, an unknown
/// kind is a fixed tool error, and both files of the two-file corpus
/// layout coexist as separate import mailboxes.
#[tokio::test]
async fn ingest_declares_the_mailbox_kind() {
    let dir = scratch_dir("ingest-kind");
    let db = dir.join("m.db");
    let corpus = dir.join("corpus.mbox");
    let sent = dir.join("sent.mbox");
    std::fs::write(&corpus, two_message_mbox()).unwrap();
    std::fs::write(&sent, two_message_mbox()).unwrap();
    let client = spawn_cli(&db, &[]).await;

    let archive = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": corpus.to_string_lossy() }),
    )
    .await;
    assert_eq!(archive["messages"], json!(2));
    let sent_report = call_tool(
        &client,
        "ingest_corpus",
        json!({
            "mbox_path": sent.to_string_lossy(),
            "mailbox_kind": "sent",
        }),
    )
    .await;
    assert_eq!(sent_report["messages"], json!(2));

    let labels = call_tool(&client, "eval_labels", json!({})).await;
    let messages = labels["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert!(messages
        .iter()
        .all(|message| message["origin"] == json!("import")));

    let error = call_tool_error(
        &client,
        "ingest_corpus",
        json!({
            "mbox_path": corpus.to_string_lossy(),
            "mailbox_kind": "junk",
        }),
    )
    .await;
    assert_eq!(error, "unknown mailbox kind");

    drop(client);
    // Re-open the store file directly: the kind lives in the
    // mailboxes row, which labels does not expose.
    let conn =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let kinds: Vec<(String, String)> = conn
        .prepare("SELECT url, kind FROM mailboxes ORDER BY mail_rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        kinds,
        vec![
            ("mbox-import://sent".to_string(), "sent".to_string()),
            ("mbox-import://corpus".to_string(), "archive".to_string()),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// seed_sender_facts resolves corpus Message-IDs through the store,
/// lands one sender_class fact per resolved message, reports unknown
/// mids without failing, and rejects bad vocabulary with a fixed
/// error.
#[tokio::test]
async fn seed_sender_facts_resolves_and_writes_facts() {
    let dir = scratch_dir("seed");
    let corpus = dir.join("corpus.mbox");
    std::fs::write(&corpus, two_message_mbox()).unwrap();
    let client = spawn_cli(&dir.join("m.db"), &[]).await;
    call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": corpus.to_string_lossy() }),
    )
    .await;

    let doc = call_tool(
        &client,
        "seed_sender_facts",
        json!({ "seeds": [
            { "rfc_message_id": "root@example.test", "sender_class": "person" },
            { "rfc_message_id": "reply@example.test", "sender_class": "newsletter" },
            { "rfc_message_id": "ghost@example.test", "sender_class": "system" },
        ]}),
    )
    .await;
    assert_eq!(doc["schema_version"], json!(1));
    assert_eq!(doc["resolved"], json!(2));
    assert_eq!(doc["unknown"], json!(1));
    assert_eq!(doc["unknown_mids"], json!(["ghost@example.test"]));

    let labels = call_tool(&client, "eval_labels", json!({})).await;
    let sender_classes: Vec<(String, String)> = labels["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|fact| {
            fact["kind"] == json!("message_meta") && fact["predicate"] == json!("sender_class")
        })
        .map(|fact| {
            (
                fact["model_id"].as_str().unwrap().to_string(),
                fact["value"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        sender_classes,
        vec![
            ("builtin/eval-seed-v1".to_string(), "person".to_string()),
            ("builtin/eval-seed-v1".to_string(), "newsletter".to_string()),
        ]
    );

    let error = call_tool_error(
        &client,
        "seed_sender_facts",
        json!({ "seeds": [
            { "rfc_message_id": "root@example.test", "sender_class": "robot" },
        ]}),
    )
    .await;
    assert_eq!(error, "unknown sender class");
    let error = call_tool_error(&client, "seed_sender_facts", json!({ "seeds": [] })).await;
    assert_eq!(error, "empty seed list");

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn model_flow_drains_pipeline_and_answers_ask() {
    let dir = scratch_dir("model");
    let db = dir.join("m.db");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let port = spawn_fake_swiftlm();
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    // The MCP session serves before model resolution finishes, so
    // health may briefly report warming; wait for the external
    // endpoint to land.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let health = loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            assert_eq!(health["model"]["healthy"], json!(true));
            break health;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(health["model"]["model"], json!("fake-model"));
    assert_eq!(health["model"]["warming"], json!(false));

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["messages"], json!(2));

    let started = call_tool(&client, "run_pipeline", json!({})).await;
    assert_eq!(started["started"], json!(true));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        let status = call_tool(&client, "pipeline_status", json!({})).await;
        if status["idle_done"] == json!(true) {
            break status;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pipeline did not reach idle: {status}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(status["extracted"], json!(2));
    assert_eq!(status["processed"], json!(2));
    assert_eq!(status["last_error"], json!(null));
    // The filing drain ran after extraction: both messages of the one
    // conversation carry filed bookkeeping rows, nothing pending.
    assert_eq!(status["filing"]["filed"], json!(2));
    assert_eq!(status["filing"]["pending"], json!(0));
    assert_eq!(status["filing"]["failed"], json!(0));
    // The embeddings drain ran as a phase: this child env (cleared at
    // spawn) stages no e5 model, so the skip is recorded visibly and
    // the drain still reached idle.
    assert_eq!(status["embeddings"]["skipped_no_model"], json!(true));
    assert_eq!(status["embeddings"]["embedded"], json!(0));
    assert_eq!(status["last_error"], json!(null));
    // The additive progress batch reports nothing once the drain is
    // done: no phase is active.
    assert_eq!(status["phase"], json!(null));
    assert_eq!(status["progress"], json!(null));

    let labels = call_tool(&client, "eval_labels", json!({})).await;
    let messages = labels["messages"].as_array().unwrap();
    assert!(messages
        .iter()
        .all(|message| message["extraction_state"] == json!("extracted")));
    let facts = labels["facts"].as_array().unwrap();
    assert!(facts.len() >= 4, "meta facts for both messages: {facts:?}");
    assert!(facts
        .iter()
        .all(|fact| fact["model_id"] == json!("fake-model")));
    // The filing drain minted one matter and filed the conversation
    // into it.
    let matters = labels["kb_matters"].as_array().unwrap();
    assert_eq!(matters.len(), 1, "one conversation, one created matter");
    assert!(matters[0]["name"].as_str().is_some_and(|n| !n.is_empty()));
    assert_eq!(matters[0]["status"], json!("active"));
    assert_eq!(matters[0]["conversation_ids"].as_array().unwrap().len(), 1);

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "how many messages?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    let answer = ask["answer"].as_str().unwrap();
    assert!(!answer.is_empty());
    assert_eq!(ask["model"], json!("fake-model"));
    // The typed form rides the envelope end-to-end: counts-backed,
    // no rows, no model prose.
    assert_eq!(ask["form"]["outcome"], json!("answered"));
    assert_eq!(ask["form"]["lang"], json!("en"));
    assert_eq!(ask["form"]["tool"], json!("count_mail"));
    assert!(ask["form"]["rows"].as_array().unwrap().is_empty());
    assert_eq!(ask["form"]["counts"]["total"], json!(2));
    assert_eq!(ask["form"]["counts"]["unread"], json!(2));
    assert_eq!(ask["form"]["plainText"], json!(null));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The corrective retry over the real wire: a prose (no tool call)
/// first router reply must not fail the ask — one retry recovers a
/// counts decision, and the retry request carries the same tools
/// menu plus the protocol-correct failed-turn framing.
#[tokio::test]
async fn ask_recovers_from_prose_router_reply_via_corrective_retry() {
    let dir = scratch_dir("ask-retry");
    let db = dir.join("m.db");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let router_requests = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_fake_swiftlm_first_reply_router(ROUTER_PROSE, Arc::clone(&router_requests));
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["messages"], json!(2));

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "how many messages?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["router"]["provenance"], json!("retried"));
    assert_eq!(ask["router"]["action"], json!("counts"));
    let answer = ask["answer"].as_str().unwrap();
    assert!(
        answer.contains('2'),
        "counts answer over two messages: {answer}"
    );

    let requests = router_requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "exactly one corrective retry over the wire"
    );
    assert_eq!(
        requests[0]["tools"], requests[1]["tools"],
        "the retry carried the same tools menu"
    );
    let names: Vec<&str> = requests[1]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "search_mail",
            "count_mail",
            "list_senders",
            "lookup_facts",
            "answer_directly"
        ]
    );
    let retry_turns = requests[1]["messages"].as_array().unwrap();
    assert_eq!(retry_turns.len(), 3);
    assert_eq!(retry_turns[0]["role"], json!("user"));
    assert_eq!(retry_turns[1]["role"], json!("assistant"));
    assert!(retry_turns[1]["content"]
        .as_str()
        .unwrap()
        .contains("prose"));
    assert!(retry_turns[2]["content"]
        .as_str()
        .unwrap()
        .contains(CORRECTIVE_MARKER));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The false-unavailable regression over the real wire: a reply with
/// recognizable assistant evidence (null content, EMPTY tool_calls,
/// finish_reason tool_calls) has no usable channel — the corrective
/// retry must fire and recover, never the unavailability terminal.
#[tokio::test]
async fn ask_recovers_from_empty_tool_calls_reply_over_the_wire() {
    let dir = scratch_dir("ask-retry-empty-tools");
    let db = dir.join("m.db");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let router_requests = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_fake_swiftlm_first_reply_router(
        ROUTER_EMPTY_TOOL_CALLS,
        Arc::clone(&router_requests),
    );
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["messages"], json!(2));

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "how many messages?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["router"]["provenance"], json!("retried"));
    assert_eq!(ask["router"]["action"], json!("counts"));

    let requests = router_requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "empty tool_calls fired the corrective retry, not unavailability"
    );
    let retry_turns = requests[1]["messages"].as_array().unwrap();
    assert_eq!(retry_turns.len(), 3);
    assert_eq!(retry_turns[1]["role"], json!("assistant"));
    assert_eq!(retry_turns[1]["content"], json!(""));
    assert!(retry_turns[2]["content"]
        .as_str()
        .unwrap()
        .contains(CORRECTIVE_MARKER));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The corrective retry echo for a failed TOOL call is
/// protocol-correct: the assistant turn carries its tool_calls, a
/// tool-role message keyed to the call id answers it with the fixed
/// invalid-tool string, and only then does the corrective instruction
/// arrive as the user turn.
#[tokio::test]
async fn ask_retry_echoes_failed_tool_call_with_tool_role_message() {
    let dir = scratch_dir("ask-retry-tool-echo");
    let db = dir.join("m.db");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let router_requests = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_fake_swiftlm_first_reply_router(ROUTER_BAD_TOOL, Arc::clone(&router_requests));
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["messages"], json!(2));

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "how many messages?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["router"]["provenance"], json!("retried"));
    assert_eq!(ask["router"]["action"], json!("counts"));

    let requests = router_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let retry_turns = requests[1]["messages"].as_array().unwrap();
    assert_eq!(retry_turns.len(), 4);
    assert_eq!(retry_turns[0]["role"], json!("user"));
    assert_eq!(retry_turns[1]["role"], json!("assistant"));
    let echoed_call = &retry_turns[1]["tool_calls"][0];
    assert_eq!(echoed_call["id"], json!("c0"));
    assert_eq!(echoed_call["function"]["name"], json!("delete_mail"));
    assert_eq!(
        echoed_call["function"]["arguments"],
        json!("{\"everything\":true}")
    );
    assert_eq!(retry_turns[2]["role"], json!("tool"));
    assert_eq!(retry_turns[2]["tool_call_id"], json!("c0"));
    assert_eq!(
        retry_turns[2]["content"],
        json!("invalid tool or arguments")
    );
    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The missing-lang retry over the real wire: a first reply carrying
/// a VALID search call without `lang` is its own corrective class —
/// the tool-role echo names the missing parameter (not
/// invalid-arguments) and the user turn is the missing-lang
/// instruction — and the retry's tagged call answers with retried
/// provenance and the envelope's lang field set.
#[tokio::test]
async fn ask_missing_lang_retry_recovers_over_the_wire() {
    let dir = scratch_dir("ask-retry-missing-lang");
    let db = dir.join("m.db");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let router_requests = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_fake_swiftlm_scripted_router(
        vec![ROUTER_SEARCH_NO_LANG, ROUTER_SEARCH],
        Arc::clone(&router_requests),
    );
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["messages"], json!(2));

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "what did ann send?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["router"]["action"], json!("search"));
    assert_eq!(ask["router"]["provenance"], json!("retried"));
    assert_eq!(ask["form"]["outcome"], json!("answered"));
    assert_eq!(ask["form"]["lang"], json!("en"));
    assert_eq!(ask["form"]["tool"], json!("search_mail"));

    let requests = router_requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "exactly one missing-lang retry over the wire"
    );
    let retry_turns = requests[1]["messages"].as_array().unwrap();
    assert_eq!(retry_turns.len(), 4);
    assert_eq!(retry_turns[0]["role"], json!("user"));
    assert_eq!(retry_turns[1]["role"], json!("assistant"));
    let echoed_call = &retry_turns[1]["tool_calls"][0];
    assert_eq!(echoed_call["function"]["name"], json!("search_mail"));
    assert_eq!(
        echoed_call["function"]["arguments"],
        json!("{\"sender\":\"ann@example.test\"}"),
        "the languageless call echoes verbatim"
    );
    assert_eq!(retry_turns[2]["role"], json!("tool"));
    assert_eq!(retry_turns[2]["tool_call_id"], json!("c0"));
    assert_eq!(retry_turns[2]["content"], json!(MISSING_LANG_TOOL_REPLY));
    assert_eq!(retry_turns[3]["role"], json!("user"));
    assert!(retry_turns[3]["content"]
        .as_str()
        .unwrap()
        .contains(MISSING_LANG_MARKER));
    assert!(
        !retry_turns[3]["content"]
            .as_str()
            .unwrap()
            .contains(CORRECTIVE_MARKER),
        "the missing-lang class must not reuse the invalid-tool instruction"
    );

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A valid first router tool call executes without the corrective
/// retry, and the envelope carries the typed search form: one message
/// row with the stored subject and the mirror's sender display name.
#[tokio::test]
async fn ask_search_envelope_carries_typed_rows_form_over_the_wire() {
    let dir = scratch_dir("ask-form-rows");
    let db = dir.join("m.db");
    let mbox_path = dir.join("corpus.mbox");
    std::fs::write(&mbox_path, two_message_mbox()).unwrap();
    let router_requests = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_fake_swiftlm_first_reply_router(ROUTER_SEARCH, Arc::clone(&router_requests));
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let report = call_tool(
        &client,
        "ingest_corpus",
        json!({ "mbox_path": mbox_path.to_string_lossy() }),
    )
    .await;
    assert_eq!(report["messages"], json!(2));

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "what did ann send?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["router"]["action"], json!("search"));
    assert_eq!(ask["router"]["provenance"], json!("model"));
    assert_eq!(ask["router"]["hit_count"], json!(1));

    assert_eq!(ask["form"]["outcome"], json!("answered"));
    assert_eq!(ask["form"]["tool"], json!("search_mail"));
    assert!(ask["form"]["counts"].is_null());
    assert_eq!(ask["form"]["plainText"], json!(null));
    let rows = ask["form"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one hit for the scoped sender");
    assert_eq!(rows[0]["kind"], json!("message"));
    assert_eq!(rows[0]["subject"], json!("Root note"));
    assert_eq!(rows[0]["senderDisplay"], json!("Ann One"));
    assert_eq!(rows[0]["senderAddress"], json!("ann@example.test"));
    assert!(rows[0]["dateUnixS"].is_i64());

    let requests = router_requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "a valid first tool call must not fire the corrective retry"
    );

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The tool-less direct-answer path: the responder's model prose is
/// both the answer and the form's plainText payload — no rows, no
/// counts.
#[tokio::test]
async fn ask_answer_directly_form_carries_plain_text_over_the_wire() {
    let dir = scratch_dir("ask-form-direct");
    let db = dir.join("m.db");
    let router_requests = Arc::new(Mutex::new(Vec::new()));
    let port = spawn_fake_swiftlm_first_reply_router(ROUTER_DIRECT, Arc::clone(&router_requests));
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "what can you do?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["answer"], json!(PLAIN_ANSWER));

    assert_eq!(ask["form"]["outcome"], json!("answered"));
    assert_eq!(ask["form"]["lang"], json!("en"));
    assert_eq!(ask["form"]["tool"], json!("answer_directly"));
    assert_eq!(ask["form"]["plainText"], json!(PLAIN_ANSWER));
    assert!(ask["form"]["rows"].as_array().unwrap().is_empty());
    assert!(ask["form"]["counts"].is_null());

    let requests = router_requests.lock().unwrap();
    assert_eq!(requests.len(), 1);

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// All-prose router replies: the first call AND the corrective retry
/// both fail to produce a tool call, so the undecided terminal
/// answers with its fixed sentence and a bare undecided form.
#[tokio::test]
async fn ask_undecided_terminal_emits_bare_undecided_form_over_the_wire() {
    let dir = scratch_dir("ask-form-undecided");
    let db = dir.join("m.db");
    let port = spawn_fake_swiftlm_router_always(ROUTER_PROSE);
    let client = spawn_cli(
        &db,
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "what is in my mail?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["answer"], json!(UNDECIDED_SENTENCE));
    assert_eq!(ask["router"]["action"], json!("undecided"));
    assert_eq!(ask["router"]["provenance"], json!("undecided"));
    assert_eq!(ask["router"]["degraded"], json!(true));

    assert_eq!(ask["form"]["outcome"], json!("undecided"));
    assert_eq!(ask["form"]["lang"], json!("en"));
    assert!(ask["form"]["tool"].is_null());
    assert!(ask["form"]["rows"].as_array().unwrap().is_empty());
    assert!(ask["form"]["counts"].is_null());
    assert_eq!(ask["form"]["plainText"], json!(null));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Transport death at ask time: an external base URL resolves to
/// Ready without a health wait, then the router call fails at the
/// transport — the unavailable terminal answers with its fixed
/// sentence and a bare unavailable form.
#[tokio::test]
async fn ask_unavailable_terminal_emits_bare_unavailable_form_over_the_wire() {
    let dir = scratch_dir("ask-form-unavailable");
    // Reserve a loopback port and free it: nothing listens there.
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind reserved port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let client = spawn_cli(
        &dir.join("m.db"),
        &[(
            "ANYMATTER_MLX_BASE_URL".to_string(),
            format!("http://127.0.0.1:{port}"),
        )],
    )
    .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let health = call_tool(&client, "health", json!({})).await;
        if health["model"]["configured"] == json!(true) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "model endpoint never resolved: {health}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let ask = call_tool(
        &client,
        "ask_query",
        json!({ "question": "how many messages?" }),
    )
    .await;
    assert_eq!(ask["status"], json!("ok"));
    assert_eq!(ask["answer"], json!(UNAVAILABLE_SENTENCE));
    assert_eq!(ask["router"]["action"], json!("unavailable"));
    assert_eq!(ask["router"]["provenance"], json!("unavailable"));
    assert_eq!(ask["router"]["degraded"], json!(true));

    assert_eq!(ask["form"]["outcome"], json!("unavailable"));
    assert_eq!(ask["form"]["lang"], json!("en"));
    assert!(ask["form"]["tool"].is_null());
    assert!(ask["form"]["rows"].as_array().unwrap().is_empty());
    assert!(ask["form"]["counts"].is_null());
    assert_eq!(ask["form"]["plainText"], json!(null));

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stdin_eof_exits_with_code_zero() {
    let dir = scratch_dir("eof");
    let mut child = tokio::process::Command::new(cli_bin())
        .arg("--db")
        .arg(dir.join("m.db"))
        .env_clear()
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn anymatter-cli");
    tokio::time::sleep(Duration::from_millis(750)).await;
    drop(child.stdin.take());
    let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
        .await
        .expect("exits after stdin EOF")
        .expect("wait status");
    assert_eq!(status.code(), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bad_arguments_exit_with_code_two() {
    let dir = scratch_dir("usage");
    let status = tokio::process::Command::new(cli_bin())
        .arg("nonsense")
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .expect("run anymatter-cli with bad args");
    assert_eq!(status.code(), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The single-instance store lock: while an initialized first session
/// holds the store, a second CLI on the same db fails fast with exit
/// code 3 and the fixed stderr line — long before it could adopt the
/// first session's sidecar.
#[tokio::test]
async fn second_cli_on_the_same_store_exits_code_3_immediately() {
    let dir = scratch_dir("store-lock");
    let db = dir.join("m.db");
    let client = spawn_cli(&db, &[]).await;

    let mut second = tokio::process::Command::new(cli_bin());
    second.arg("--db").arg(&db);
    second.env_clear();
    second.env("ANYMATTER_DB", &db);
    second.stdin(std::process::Stdio::null());
    second.stdout(std::process::Stdio::piped());
    second.stderr(std::process::Stdio::piped());
    let started = std::time::Instant::now();
    let output = second.output().await.expect("spawn second cli");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the contended session must exit immediately"
    );
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "[anymatter:cli] store in use by another session\n"
    );

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}
