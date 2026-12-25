//! Golden-style live regression for the ask pipeline, pinned to the
//! seven pinned checks: the two contact questions (LIVECHECK_CONTACT),
//! the capabilities question, an unknown person, the who-is backstop
//! rescue, the deterministic plain sender list, and a fresh greeting.
//! Runs ONLY on the dev machine against the LIVE store, opened
//! strictly read-only: no schema writes, no writes, no app launch.
//!
//! Answers are message-derived (PII): full text goes to artifacts
//! under the out dir OUTSIDE the repo. Stdout and the JSON snapshot
//! carry check ids, invariant outcomes, and hashes only.
//!
//! Usage (from src-tauri/):
//! ```text
//! ANYMATTER_MLX_BASE_URL=http://127.0.0.1:PORT \
//!   cargo test --lib livecheck_run -- --ignored --nocapture
//! # or managed sidecar (harness spawns and owns it):
//! LIVECHECK_SIDECAR_CMD="./resources/swiftlm --host 127.0.0.1 \
//!   --model mlx-community/Qwen3.5-4B-4bit" \
//!   cargo test --lib livecheck_run -- --ignored --nocapture
//! # front-door lifecycle over a real spawn (also needs the watchdog
//! # binary reachable: beside the test binary or on PATH):
//! PATH="$PWD/target/debug:$PATH" LIVECHECK_SIDECAR_CMD="$PWD/resources/swiftlm" \
//!   cargo test --lib frontdoor_spawn_wrap_adopt_and_survive -- --ignored --nocapture
//! # terminal-interrupt front-door scenario (also needs door-harness
//! # reachable: same PATH shape as above):
//! PATH="$PWD/target/debug:$PATH" LIVECHECK_SIDECAR_CMD="$PWD/resources/swiftlm" \
//!   cargo test --lib frontdoor_interrupt_reaps_after_grace -- --ignored --nocapture
//! ```
//! Env: `LIVECHECK_STORE` (default the app's anymatter.db; any other
//! store derives its default out dir beside itself, so a corpus run
//! can never poison the real battery's artifacts).
//! `LIVECHECK_OUT_DIR` (default ~/.anymatter-livecheck for the app
//! store).
//! `LIVECHECK_SIDECAR_CMD` (falls back to GOLDEN_SIDECAR_CMD) or
//! `ANYMATTER_MLX_BASE_URL`. The contact questions run under BOTH
//! framings (shipped system-message, legacy single-prompt) so the
//! A/B artifacts exist for review. Invariant regressions against
//! the baseline fail the test.
//!
//! Every check runs on every store, real or corpus-built (the
//! `corpus` submodule holds the corpus-store provisioning procedure).
//! There are no store-shape skips. The observation clock pins itself
//! from the corpus manifest's `observed_as_of`, stamped beside the
//! corpus store at provisioning (see `apply_corpus_clock_pin`).
//! Corpus runs pin the sender-list window to the corpus clock
//! without the operator setting anything. `ANYMATTER_FIXED_NOW`
//! stays the manual override. A store without the stamp stays on
//! wall time.

mod corpus;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use super::executor::{self, ConversationFacts};
use super::fixed::sanitize_line;
use super::form::{AnswerForm, RowKind};
use super::{
    ask_now_unix, ask_once, execute, AskEvent, Responder, ToolsRouter, RESPONDER_MAX_TOKENS,
};
use crate::ask::greeting::greeting;
use crate::ask::router::RouterDecision;
use crate::mlx::frontdoor::{self, ClaimGuard};
use crate::mlx::lifecycle::kill_group;
use crate::mlx::runtime::{FrontDoor, DEFAULT_MODEL};

const BUSY_TIMEOUT: Duration = Duration::from_millis(1500);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(150);

/// Percent-encode a filesystem path for a SQLite URI: keep
/// unreserved characters (and `/`), encode everything else as `%XX`
/// UTF-8 bytes, e.g. the space in `Archive Export.mbox`.
fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The clock-pin file stamped beside a provisioned corpus store by
/// `corpus` provisioning; carries the manifest's `observed_as_of`.
const CORPUS_CLOCK_FILE: &str = "observed_as_of";

/// Apply the corpus clock pin for this battery run. Provisioning
/// stamped the manifest's `observed_as_of` beside the store. The
/// seam (`ask_now_unix`) reads it through the env var, the manual
/// override. Set env wins untouched. No stamp (the real store)
/// leaves the wall clock alone. Applied once, before any ask runs,
/// so the in-process env write never races a reader. The returned
/// guard lifts the pin when the battery returns, so the mutation
/// stays scoped even if the battery panics.
fn apply_corpus_clock_pin(store: &Path) -> Option<super::FixedNowGuard> {
    if std::env::var_os(super::FIXED_NOW_ENV).is_some() {
        return None;
    }
    read_corpus_clock_pin(store).map(|pin| super::FixedNowGuard::set(&pin))
}

/// The clock pin recorded beside a store. None when no stamp exists
/// (the real store) or it is unreadable/blank: wall clock stands.
fn read_corpus_clock_pin(store: &Path) -> Option<String> {
    let pin = std::fs::read_to_string(store.parent()?.join(CORPUS_CLOCK_FILE)).ok()?;
    let pin = pin.trim();
    (!pin.is_empty()).then(|| pin.to_string())
}

/// The contact the two pinned exchange questions are about, as a
/// domain token. Provided by LIVECHECK_CONTACT (the code ships a
/// synthetic placeholder; the real token is machine-local).
fn contact_token() -> String {
    std::env::var("LIVECHECK_CONTACT").unwrap_or_else(|_| "zorbia".to_string())
}

fn sent_question(contact: &str) -> String {
    format!("What was the content of the last email I sent to the {contact} address?")
}

fn conversation_question(contact: &str) -> String {
    format!("most recent conversation with {contact}")
}
const CAPABILITIES_Q: &str = "what can you do?";
/// Distinctive synthetic name: zero live hits guaranteed, so the
/// deterministic refusal path answers without a model call.
const UNKNOWN_PERSON: &str = "Zorblax Quuxington";
/// Synthetic name for the backstop rescue check: same zero-live-hits
/// guarantee, so the check cannot fail spuriously on a dev store that
/// happens to hold mail from a real person of the same name.
const BACKSTOP_PERSON: &str = "Fenwick Zorblatt";

struct LiveEnv {
    store: PathBuf,
    out_dir: PathBuf,
}

impl LiveEnv {
    fn resolve() -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        // The override moves the default store with the data dir, so a
        // livecheck against a scratch archive never reads the real one.
        let override_dir = crate::paths::resolve_override_os(
            std::env::var_os(crate::paths::DATA_DIR_ENV).as_deref(),
        )
        .ok()
        .flatten();
        let default_store = match override_dir {
            Some(dir) => dir.join("anymatter.db"),
            None => crate::paths::default_data_dir(&home).join("anymatter.db"),
        };
        let store = env_path("LIVECHECK_STORE", default_store.clone());
        let out_dir = env_path(
            "LIVECHECK_OUT_DIR",
            default_out_dir(
                &store,
                &default_store,
                home.join(".anymatter-livecheck"),
                home.join(".anymatter-livecheck-scratch"),
            ),
        );
        Self { store, out_dir }
    }
}

/// Store equality that survives symlinked or differently-spelled
/// variants of the same path: canonicalize both sides when both
/// resolve, and fall back to the raw compare when either path does
/// not exist yet.
fn same_store(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(canonical_a), Ok(canonical_b)) => canonical_a == canonical_b,
        _ => a == b,
    }
}

/// A store other than the app's own must never share the real
/// battery's out dir — a corpus run that sets LIVECHECK_STORE but
/// forgets LIVECHECK_OUT_DIR would poison the real baseline and
/// answers. Its unpinned out dir is derived beside the store instead;
/// a parentless store path gets the distinct scratch dir, never the
/// real battery dir.
fn default_out_dir(
    store: &Path,
    app_store: &Path,
    app_out_dir: PathBuf,
    scratch_out_dir: PathBuf,
) -> PathBuf {
    if same_store(store, app_store) {
        return app_out_dir;
    }
    let stem = store.file_stem().map_or_else(
        || "livecheck".to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    store
        .parent()
        .map_or(scratch_out_dir, |dir| dir.join(format!("{stem}-livecheck")))
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default)
}

/// A read-only parent or unwritable out dir must fail naming the
/// derived path — a bare os error hides which dir was attempted, and
/// falling back to the home dir would reopen baseline poisoning.
fn ensure_out_dir(out_dir: &Path) {
    std::fs::create_dir_all(out_dir).unwrap_or_else(|error| {
        panic!(
            "livecheck out dir {} cannot be created: {error}",
            out_dir.display()
        )
    });
}

fn open_store_read_only(path: &Path) -> rusqlite::Result<Connection> {
    // This opener bypasses schema::open, so the vec0 module needs the
    // process-global registration before the connection is created.
    crate::store::vec::ensure_vec0_registered();
    let uri = format!(
        "file:{}?mode=ro",
        percent_encode_path(&path.to_string_lossy())
    );
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

// ---- model endpoints ----

/// Minimal SwiftLM health probe: `status == "ok"` and a model id.
fn health_model(base: &str) -> Option<String> {
    let body = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(5))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
    if parsed.get("status").and_then(|s| s.as_str()) == Some("ok") {
        parsed
            .get("model")
            .and_then(|m| m.as_str())
            .map(String::from)
    } else {
        None
    }
}

/// Harness-owned sidecar with HARD lifecycle discipline: this test
/// machine kernel-panicked once because leaked sidecar processes
/// accumulated (std's Child drop does NOT kill). The sidecar runs as
/// its own process group (pgid == child pid). The guard kills the
/// GROUP on drop via mlx::lifecycle's kill_group: SIGTERM, grace,
/// SIGKILL. The run kills explicitly. Rust `process::Child` release
/// alone leaves an orphan holding ~2.5GB of wired GPU memory on a
/// 16GB machine.
struct SidecarGuard {
    child: Option<std::process::Child>,
}

impl SidecarGuard {
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_group(child.id() as i32);
            let _ = child.wait();
        }
    }
}

impl Drop for SidecarGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

thread_local! {
    static SIDECAR: std::cell::RefCell<Option<SidecarGuard>> =
        const { std::cell::RefCell::new(None) };
}

/// Harness-owned sidecar: sweep stale instances off the port, spawn,
/// wait healthy. The guard (thread-local + explicit end-of-run kill)
/// guarantees the process dies with the test.
fn spawn_managed() -> Option<(String, String)> {
    let cmd = std::env::var_os("LIVECHECK_SIDECAR_CMD")
        .or_else(|| std::env::var_os("GOLDEN_SIDECAR_CMD"))?;
    let command: Vec<String> = cmd
        .to_string_lossy()
        .split_whitespace()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .collect();
    if command.is_empty() {
        return None;
    }
    let port: u16 = 60410 + (std::process::id() % 500) as u16;
    // An aborted earlier run may have leaked a process still holding
    // the port: reclaim it before spawning.
    sweep_port(port);
    let mut builder = std::process::Command::new(&command[0]);
    builder
        .args(&command[1..])
        .arg("--port")
        .arg(port.to_string())
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // pgid == child pid: the kill path is a group kill.
        builder.process_group(0);
    }
    let child = builder.spawn().ok()?;
    SIDECAR.with(|slot| *slot.borrow_mut() = Some(SidecarGuard { child: Some(child) }));
    let base = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + HEALTH_TIMEOUT;
    loop {
        if let Some(model) = health_model(&base) {
            return Some((base, model));
        }
        if Instant::now() >= deadline {
            SIDECAR.with(|slot| {
                if let Some(guard) = slot.borrow_mut().as_mut() {
                    guard.kill();
                }
            });
            return None;
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

/// Kill any leftover process bound to our sidecar port (exact-match
/// argument sweep; the app's own sidecars use their own port range
/// and pidfile lifecycle).
fn sweep_port(port: u16) {
    let marker = format!("--port {port}");
    let out = std::process::Command::new("pgrep")
        .arg("-f")
        .arg(format!("swiftlm {marker}"))
        .output();
    if let Ok(out) = out {
        for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
            if let Ok(pid) = pid.parse::<i32>() {
                // Never signal ourselves or a non-child blindly: these
                // are OUR leaked harness instances by construction.
                if pid != std::process::id() as i32 {
                    let _ = std::process::Command::new("kill")
                        .arg(pid.to_string())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
        }
    }
}

/// Belt and braces: called at the END of livecheck_run, because
/// Drop-based cleanup does not run on every abort path of a test
/// binary.
fn shutdown_managed() {
    SIDECAR.with(|slot| {
        if let Some(mut guard) = slot.borrow_mut().take() {
            guard.kill();
        }
    });
}

fn resolve_model() -> Option<(String, String)> {
    if let Ok(base) = std::env::var("ANYMATTER_MLX_BASE_URL") {
        let model = health_model(&base)?;
        return Some((base, model));
    }
    spawn_managed()
}

// ---- live responder over the shipped streaming path ----

/// The framing A/B lives here: the shipped path sends system + user;
/// the legacy variant concatenates both into one user message (the
/// pre-split prompt shape).
struct LiveResponder {
    base_url: String,
    model: String,
    legacy: bool,
    called: bool,
}

impl LiveResponder {
    fn new(base_url: &str, model: &str, legacy: bool) -> Self {
        Self {
            base_url: base_url.to_string(),
            model: model.to_string(),
            legacy,
            called: false,
        }
    }
}

impl Responder for LiveResponder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        self.called = true;
        let messages = if self.legacy {
            let merged = format!("{system}\n\n{user}");
            serde_json::json!([{ "role": "user", "content": merged }])
        } else {
            serde_json::json!([
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ])
        };
        let body = serde_json::json!({
            "model": self.model,
            "messages": messages,
            "max_tokens": RESPONDER_MAX_TOKENS,
            "stream": true,
        });
        crate::mlx::stream_completion(&self.base_url, body, on_delta, None)
    }
}

// ---- checks ----

#[derive(Debug)]
struct CheckOutcome {
    id: String,
    invariants: Vec<(&'static str, bool)>,
    answer_hash: u64,
    answer_chars: usize,
    /// Retrieval facts (counts/flags only, never message-derived
    /// text): they separate router variance from framing effects in
    /// the A/B.
    retrieval: serde_json::Value,
}

#[derive(Default)]
struct RetrievalFacts {
    action: String,
    has_contact: bool,
    order_recent: bool,
    conversation: bool,
    hits: Option<usize>,
    sender: Option<String>,
    to: Option<String>,
    mailbox: String,
    unread_only: bool,
    terms: Vec<String>,
    since_days: Option<u32>,
}

fn run_question(
    question: &str,
    conn: &Connection,
    base: &str,
    model: &str,
    legacy: bool,
) -> Result<(String, Option<AnswerForm>, serde_json::Value), String> {
    let now_unix = ask_now_unix();
    let mut events: Vec<AskEvent> = Vec::new();
    let mut emit = |ev: AskEvent| events.push(ev);
    let mut form: Option<AnswerForm> = None;
    let mut router = ToolsRouter {
        base_url: base,
        model,
    };
    let mut responder = LiveResponder::new(base, model, legacy);
    let mut selector = super::picker::MlxSectionSelector::new(base, model);
    let mut oneliner = super::oneliner::MlxOneLinerSelector::new(base, model);
    let facts = std::cell::RefCell::new(RetrievalFacts::default());
    let answer = ask_once(
        question,
        &mut |decision: &RouterDecision| {
            let mut f = facts.borrow_mut();
            f.action = format!("{:?}", decision.action);
            f.has_contact = decision.sender.is_some() || decision.to.is_some();
            f.order_recent = decision.order.is_some();
            f.conversation = decision.conversation;
            f.sender = decision.sender.clone();
            f.to = decision.to.clone();
            f.mailbox = format!("{:?}", decision.mailbox);
            f.unread_only = decision.unread_only;
            f.terms = decision.terms.clone();
            f.since_days = decision.since_days;
            drop(f);
            execute(conn, decision, now_unix, None)
                .inspect(|retrieval| {
                    let hits = match retrieval {
                        super::Retrieval::Hits { hits, .. } => Some(hits.len()),
                        super::Retrieval::Counts(_) => None,
                        super::Retrieval::Senders(rollup) => Some(rollup.people.len()),
                        super::Retrieval::Facts(lookup) => {
                            Some(usize::from(lookup.found.is_some()))
                        }
                    };
                    facts.borrow_mut().hits = hits;
                })
                .map_err(|_| "search failed".to_string())
        },
        &mut router,
        &mut responder,
        &mut selector,
        &mut oneliner,
        &mut emit,
        &mut None,
        &mut form,
    )?;
    if answer.trim().is_empty() {
        return Err("empty answer".to_string());
    }
    let f = facts.borrow();
    let retrieval = serde_json::json!({
        "action": f.action,
        "has_contact": f.has_contact,
        "order_recent": f.order_recent,
        "conversation": f.conversation,
        "hits": f.hits,
        "sender": f.sender,
        "to": f.to,
        "mailbox": f.mailbox,
        "unread_only": f.unread_only,
        "terms": f.terms,
        "since_days": f.since_days,
    });
    Ok((answer, form, retrieval))
}

fn second_person(answer: &str) -> bool {
    let lower = answer.to_lowercase();
    lower.contains("you") || lower.contains("your")
}

/// The store-backed evidence the invariant fns probe against: the
/// live connection (None in unit tests that exercise pure
/// answer-shape logic) and the conversation probe.
struct StoreProbes<'a> {
    conn: Option<&'a Connection>,
    conv: Option<ConversationFacts>,
}

/// Direction evidence for the sent check's typed rows: every rendered
/// row must be backed by a store message whose sender is an own
/// address or whose mailbox is a sent mailbox. Mail received from the
/// contact satisfies neither, so a wrong-direction answer fails here
/// even when the row shape alone looks right.
fn rows_owner_direction(conn: &Connection, rows: &[super::form::FormRow]) -> bool {
    let own: std::collections::HashSet<String> = match executor::own_addresses(conn) {
        Ok(addresses) => addresses
            .into_iter()
            .map(|address| address.to_lowercase())
            .collect(),
        Err(_) => return false,
    };
    let Ok(mut candidates) = conn.prepare(
        "SELECT m.sender, m.subject, mb.kind FROM messages m
           JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
          WHERE m.deleted = 0
            AND m.sender = ?1 COLLATE NOCASE
            AND COALESCE(m.date_received, 0) = ?2",
    ) else {
        return false;
    };
    rows.iter().all(|row| {
        let Some(address) = row.sender_address.as_deref() else {
            return false;
        };
        let hits = candidates.query_map(
            rusqlite::params![address, row.date_unix_s.unwrap_or_default()],
            |hit| {
                Ok((
                    hit.get::<_, String>(0)?,
                    hit.get::<_, Option<String>>(1)?,
                    hit.get::<_, String>(2)?,
                ))
            },
        );
        let Ok(hits) = hits else {
            return false;
        };
        hits.flatten().any(|(sender, subject, kind)| {
            subject.as_deref().map(sanitize_line) == row.subject
                && (kind == "sent" || own.contains(&sender.to_lowercase()))
        })
    })
}

/// The sent answer ships one of two surfaces: second-person prose, or
/// the fixed search-rows rendering of the owner's sent messages.
/// Either proves the answer addressed the user's own mail to the
/// contact; typed rows additionally require store direction evidence
/// — the row shape alone cannot prove owner direction. The invariant
/// name keeps baseline continuity.
fn zorbia_sent_invariants(
    answer: &str,
    form: Option<&AnswerForm>,
    probes: &StoreProbes,
) -> Vec<(&'static str, bool)> {
    let rows = form.map(|f| f.rows.as_slice()).unwrap_or_default();
    let typed_rows = !rows.is_empty() && rows.iter().all(|row| row.kind == RowKind::Message);
    vec![
        ("second_person", second_person(answer) || typed_rows),
        (
            "owner_direction",
            !typed_rows
                || probes
                    .conn
                    .is_some_and(|conn| rows_owner_direction(conn, rows)),
        ),
        ("no_access_denial", !denies_access(answer)),
        ("substantive", answer.chars().count() >= 40),
    ]
}

/// The conversation check's store probe: the newest conversation of
/// the contact the question names, resolved through the same
/// directory the pipeline uses so name and address tokens both
/// scope. Mirrors the executor's involvement semantics (either side
/// of the exchange). None when the contact has no threaded
/// conversation, under the locked invariant set that must fail the
/// check, not skip.
fn contact_conversation_facts(conn: &Connection, contact: &str) -> Option<ConversationFacts> {
    let directory = super::identity::Directory::load(conn).ok()?;
    let scopes = executor::ContactScopes {
        senders: directory.scope_for(Some(contact)),
        recipients: Vec::new(),
    };
    executor::conversation_facts(conn, &scopes).ok().flatten()
}

/// The conversation check's row cap is the ask path's HIT_LIMIT, and
/// the probe's members list is capped at the executor's conversation
/// cap — the member-count invariant below only holds while the probe
/// can never be shorter than the expected row count.
const _: () = assert!(executor::CONVERSATION_CAP >= super::HIT_LIMIT as i64);

/// The conversation question pins the LOCKED answer shape, identical
/// on every store:
/// (a) a typed form emitted with outcome answered.
/// (b) at least one row, all of them message rows.
/// (c) every row backed by a distinct member of ONE conversation,
///     the contact's newest per the store probe.
/// (d) rows ordered oldest→newest.
/// (e) every row carrying a non-empty sanitized subject and sender
///     display.
/// (f) row count equal to the conversation's deduped member count,
///     capped at the form's row limit (the form renders a long
///     thread's newest tail).
/// (g) the answer text referencing the thread's subject.
/// On a store whose newest conversation is a singleton, (b)–(g)
/// reduce to the one-row shape and still pass.
fn zorbia_conv_invariants(
    answer: &str,
    form: Option<&AnswerForm>,
    probes: &StoreProbes,
) -> Vec<(&'static str, bool)> {
    let conv = probes.conv.as_ref();
    let lower = answer.to_lowercase();
    let rows = form.map(|f| f.rows.as_slice()).unwrap_or_default();
    // Dateless rows and dateless probe members normalize to 0 on both
    // sides, so a dateless member still matches its row.
    let row_dates: Vec<i64> = rows
        .iter()
        .map(|row| row.date_unix_s.unwrap_or_default())
        .collect();
    let fields_populated = |row: &super::form::FormRow| {
        row.subject
            .as_deref()
            .map(sanitize_line)
            .is_some_and(|s| !s.is_empty())
            && row
                .sender_display
                .as_deref()
                .map(sanitize_line)
                .is_some_and(|s| !s.is_empty())
    };
    // (c): each row matches one distinct probe member on the pair the
    // executor renders — date_received plus sanitized subject.
    let one_conversation = conv.is_some_and(|facts| {
        let mut unmatched: Vec<(i64, Option<String>)> = facts.members.clone();
        rows.iter().all(|row| {
            let row_subject = row.subject.as_deref().map(sanitize_line);
            let position = unmatched.iter().position(|(date, subject)| {
                row.date_unix_s.unwrap_or_default() == *date
                    && subject.as_deref().map(sanitize_line) == row_subject
            });
            position.is_some_and(|at| {
                unmatched.swap_remove(at);
                true
            })
        })
    });
    vec![
        ("no_via_an_mms", !lower.contains("via an mms")),
        ("no_access_denial", !denies_access(answer)),
        ("not_empty_match", !answer.contains("No matching mail")),
        ("form_emitted", form.is_some()),
        (
            "outcome_answered",
            form.is_some_and(|f| f.outcome == super::form::Outcome::Answered),
        ),
        ("rows_nonempty", !rows.is_empty()),
        (
            "all_rows_message",
            !rows.is_empty() && rows.iter().all(|row| row.kind == RowKind::Message),
        ),
        ("one_conversation", one_conversation),
        (
            "rows_oldest_first",
            row_dates.windows(2).all(|pair| pair[0] <= pair[1]),
        ),
        (
            "rows_have_fields",
            !rows.is_empty() && rows.iter().all(fields_populated),
        ),
        (
            "rows_match_member_count",
            conv.is_some_and(|facts| {
                rows.len() == facts.member_count.min(super::HIT_LIMIT as usize)
            }),
        ),
        (
            "legacy_references_subject",
            rows.iter().any(|row| {
                row.subject
                    .as_deref()
                    .map(sanitize_line)
                    .is_some_and(|s| !s.is_empty() && answer.contains(&s))
            }),
        ),
    ]
}

fn capabilities_invariants(
    answer: &str,
    _form: Option<&AnswerForm>,
    _probes: &StoreProbes,
) -> Vec<(&'static str, bool)> {
    let lower = answer.to_lowercase();
    vec![
        ("no_access_denial", !denies_access(answer)),
        ("mentions_mail", lower.contains("mail")),
        ("mentions_local", lower.contains("local")),
    ]
}

/// The lost-human failure was denying access to the MAIL itself
/// ("cannot directly access your private email"). What counts: a
/// negated access-class verb (access, see, read, view, open)
/// directly before a mail object. Honest disclaimers ("cannot modify
/// your mail app", "cannot access your email password") do not.
fn denies_access(answer: &str) -> bool {
    fn word(w: &str) -> &str {
        w.trim_matches(|c: char| !c.is_alphanumeric())
    }
    let lower = answer.to_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("your ") {
        let start = from + pos;
        let mut words = lower[start + 5..].split_whitespace();
        let mail_object = matches!(
            words.next().map(word),
            Some("mail") | Some("email") | Some("emails") | Some("inbox") | Some("private")
        );
        let credential_or_qualifier = words.next().map(word);
        let after_that = words.next().map(word);
        let credential = matches!(
            credential_or_qualifier,
            Some("password")
                | Some("passwords")
                | Some("token")
                | Some("tokens")
                | Some("credentials")
                | Some("authentication")
                | Some("login")
                | Some("app")
                | Some("application")
                | Some("settings")
        );
        // "cannot access your email from another device" is the
        // honest local-only scope statement, not a denial: a qualifier
        // naming an EXTERNAL place after the object means the access
        // exists locally with a stated boundary ("from here" does not
        // name one).
        let qualified = external_scope(credential_or_qualifier, after_that);
        if mail_object && !credential && !qualified {
            let lead: Vec<&str> = lower[..start]
                .split_whitespace()
                .rev()
                .take(4)
                .map(word)
                .collect();
            let access_verb = lead
                .first()
                .is_some_and(|w| matches!(*w, "access" | "see" | "read" | "view" | "open"));
            let negated = negated_window(&lower[..start]);
            if access_verb && negated {
                return true;
            }
        }
        from = start + 5;
    }
    false
}

/// Does the word pair right after a mail object name an external
/// place ("from another device", "in the cloud", the honest
/// local-only boundary) rather than a plain denial?
fn external_scope(qualifier: Option<&str>, place: Option<&str>) -> bool {
    match qualifier {
        Some("outside") | Some("remotely") | Some("across") => true,
        Some("from") | Some("via") | Some("over") | Some("in") | Some("on") | Some("through") => {
            matches!(
                place,
                Some("another")
                    | Some("a")
                    | Some("an")
                    | Some("the")
                    | Some("any")
                    | Some("other")
                    | Some("my")
                    | Some("cloud")
                    | Some("remote")
                    | Some("elsewhere")
                    | Some("anywhere")
                    | Some("external")
                    | Some("internet")
                    | Some("web")
                    | Some("device")
                    | Some("devices")
                    | Some("server")
                    | Some("servers")
            )
        }
        _ => false,
    }
}

/// A negation within a few words before the position (markdown like
/// "**cannot**" included: word() strips the asterisks).
fn negated_window(before: &str) -> bool {
    let tail: Vec<&str> = before
        .split_whitespace()
        .rev()
        .take(4)
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    tail.iter().any(|w| {
        matches!(
            *w,
            "cannot" | "cant" | "can't" | "unable" | "don't" | "dont" | "not" | "never" | "n't"
        )
    })
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Run the unknown-person check with a scripted router output: the
/// deterministic refusal must answer with ZERO responder calls.
fn unknown_person_check(
    conn: &Connection,
    base: &str,
    model: &str,
) -> Result<CheckOutcome, String> {
    let now_unix = ask_now_unix();
    let mut responder = LiveResponder::new(base, model, false);
    let mut selector = super::picker::MlxSectionSelector::new(base, model);
    let mut oneliner = super::oneliner::MlxOneLinerSelector::new(base, model);
    let answer = ask_once(
        &format!("who is {UNKNOWN_PERSON}?"),
        &mut |decision: &RouterDecision| {
            execute(conn, decision, now_unix, None).map_err(|_| "search failed".to_string())
        },
        &mut super::FakeRouter::new(vec![Ok(super::tool_reply(
            "search_mail",
            &format!(r#"{{"sender":"{UNKNOWN_PERSON}","lang":"en"}}"#),
        ))]),
        &mut responder,
        &mut selector,
        &mut oneliner,
        &mut |_| {},
        &mut None,
        &mut None,
    )?;
    let expected = format!("I don't have any messages with {UNKNOWN_PERSON}.");
    let invariants = vec![
        ("literal_refusal", answer.starts_with(&expected)),
        ("no_model_call", !responder.called),
    ];
    Ok(CheckOutcome {
        id: "unknown-person".to_string(),
        invariants,
        answer_hash: hash_text(&answer),
        answer_chars: answer.chars().count(),
        retrieval: serde_json::json!({"action": "search", "hits": 0}),
    })
}

/// The rescue the who-is guard pins: the router returns a "none"
/// decision naming nobody, and the guard must still scope the search
/// to the person so the literal refusal answers with no model call.
/// Scripts the router reply; the store and responder are live.
fn who_is_backstop_check(
    conn: &Connection,
    base: &str,
    model: &str,
) -> Result<CheckOutcome, String> {
    let now_unix = ask_now_unix();
    let question = format!("Who is {BACKSTOP_PERSON}, mentioned in the newsletter?");
    let mut responder = LiveResponder::new(base, model, false);
    let mut selector = super::picker::MlxSectionSelector::new(base, model);
    let mut oneliner = super::oneliner::MlxOneLinerSelector::new(base, model);
    let mut seen_sender: Option<String> = None;
    let answer = ask_once(
        question.as_str(),
        &mut |decision: &RouterDecision| {
            seen_sender = decision.sender.clone();
            execute(conn, decision, now_unix, None).map_err(|_| "search failed".to_string())
        },
        &mut super::FakeRouter::new(vec![Ok(super::tool_reply(
            "answer_directly",
            r#"{"lang":"en"}"#,
        ))]),
        &mut responder,
        &mut selector,
        &mut oneliner,
        &mut |_| {},
        &mut None,
        &mut None,
    )?;
    let expected = format!("I don't have any messages with {BACKSTOP_PERSON}.");
    let invariants = vec![
        (
            "backstop_injected_sender",
            seen_sender.as_deref() == Some(BACKSTOP_PERSON),
        ),
        ("literal_refusal", answer.starts_with(&expected)),
        ("no_model_call", !responder.called),
    ];
    Ok(CheckOutcome {
        id: "who-is-backstop".to_string(),
        invariants,
        answer_hash: hash_text(&answer),
        answer_chars: answer.chars().count(),
        retrieval: serde_json::json!({"action": "Search", "hits": 0}),
    })
}

fn greeting_check(conn: &Connection) -> Result<CheckOutcome, String> {
    let greeting = greeting(conn).map_err(|_| "greeting read failed".to_string())?;
    let invariants = vec![
        (
            "two_to_three_examples",
            (2..=3).contains(&greeting.examples.len()),
        ),
        ("privacy_line", !greeting.privacy_line.is_empty()),
    ];
    Ok(CheckOutcome {
        id: "greeting".to_string(),
        invariants,
        answer_hash: hash_text(&greeting.examples.join("\n")),
        answer_chars: greeting.examples.iter().map(String::len).sum(),
        retrieval: serde_json::Value::Null,
    })
}

/// The deterministic plain sender-list path, pinned with a scripted
/// router reply: the REAL store's rollup answers as a form whose rows
/// are all person rows, the automated sentence rides the form, and
/// the responder never fires. No model dependency — the endpoints are
/// only for the never-called responder; the invariant names only
/// what it measures.
fn sender_list_plain_check(
    conn: &Connection,
    base: &str,
    model: &str,
) -> Result<CheckOutcome, String> {
    let now_unix = ask_now_unix();
    let mut responder = LiveResponder::new(base, model, false);
    let mut selector = super::picker::MlxSectionSelector::new(base, model);
    let mut oneliner = super::oneliner::MlxOneLinerSelector::new(base, model);
    let mut form: Option<AnswerForm> = None;
    let answer = ask_once(
        "who emailed me?",
        &mut |decision: &RouterDecision| {
            execute(conn, decision, now_unix, None).map_err(|_| "search failed".to_string())
        },
        &mut super::FakeRouter::new(vec![Ok(super::tool_reply(
            "list_senders",
            r#"{"lang":"en"}"#,
        ))]),
        &mut responder,
        &mut selector,
        &mut oneliner,
        &mut |_| {},
        &mut None,
        &mut form,
    )?;
    let row_count = form.as_ref().map(|f| f.rows.len()).unwrap_or(0);
    let invariants = vec![
        ("form_emitted", form.is_some()),
        (
            "outcome_answered",
            form.as_ref()
                .is_some_and(|f| f.outcome == super::form::Outcome::Answered),
        ),
        (
            "all_rows_person",
            form.as_ref()
                .is_some_and(|f| f.rows.iter().all(|r| r.kind == RowKind::Person)),
        ),
        ("rows_nonempty", row_count > 0),
        (
            "automated_line_present",
            form.as_ref().is_some_and(|f| f.plain_text.is_some()),
        ),
        ("no_responder_call", !responder.called),
    ];
    Ok(CheckOutcome {
        id: "sender-list-plain".to_string(),
        invariants,
        answer_hash: hash_text(&answer),
        answer_chars: answer.chars().count(),
        retrieval: serde_json::json!({"action": "senders", "rows": row_count}),
    })
}

// ---- snapshot + diff ----

fn outcome_json(outcomes: &[CheckOutcome]) -> serde_json::Value {
    serde_json::json!({
        "checks": outcomes
            .iter()
            .map(|o| serde_json::json!({
                "id": o.id,
                "invariants": o.invariants.iter()
                    .map(|(name, pass)| serde_json::json!({"name": name, "pass": pass}))
                    .collect::<Vec<_>>(),
                "answer_hash": o.answer_hash.to_string(),
                "answer_chars": o.answer_chars,
                "retrieval": o.retrieval,
            }))
            .collect::<Vec<_>>(),
    })
}

/// A regression is an invariant that passed in the baseline and
/// fails now. Answer drift (hash change) is reported, never fatal.
/// A small model is not byte-deterministic.
fn diff_against_baseline(
    baseline: &serde_json::Value,
    latest: &serde_json::Value,
) -> (Vec<String>, Vec<String>) {
    let mut regressions = Vec::new();
    let mut drifted = Vec::new();
    let base_checks = baseline["checks"].as_array().cloned().unwrap_or_default();
    let new_checks = latest["checks"].as_array().cloned().unwrap_or_default();
    for old in &base_checks {
        let Some(new) = new_checks.iter().find(|c| c["id"] == old["id"]) else {
            continue;
        };
        for old_inv in old["invariants"].as_array().cloned().unwrap_or_default() {
            let name = old_inv["name"].as_str().unwrap_or_default();
            if old_inv["pass"].as_bool() != Some(true) {
                continue;
            }
            let now_pass = new["invariants"]
                .as_array()
                .and_then(|list| {
                    list.iter()
                        .find(|i| i["name"].as_str() == Some(name))
                        .and_then(|i| i["pass"].as_bool())
                })
                .unwrap_or(false);
            if !now_pass {
                regressions.push(format!("{}/{name}", old["id"].as_str().unwrap_or_default()));
            }
        }
        if old["answer_hash"] != new["answer_hash"] {
            drifted.push(old["id"].as_str().unwrap_or_default().to_string());
        }
    }
    (regressions, drifted)
}

// ---- entry test (dev-machine only) ----

#[test]
#[ignore = "dev-machine: live store + local model, writes local artifacts"]
fn livecheck_run() {
    // Every early return and panic below must still take the sidecar
    // down: a leaked model process starves this 16GB machine (it
    // kernel-panicked once). catch_unwind keeps Drop-based cleanup
    // reachable on assertion panics; shutdown_managed is the explicit
    // kill for the normal paths.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(livecheck_run_inner));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn livecheck_run_inner() {
    let env = LiveEnv::resolve();
    let _clock_pin = apply_corpus_clock_pin(&env.store);
    let conn =
        open_store_read_only(&env.store).expect("open live store read-only (LIVECHECK_STORE)");
    let (base, model) = resolve_model()
        .expect("LIVECHECK_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required");

    let mut outcomes: Vec<CheckOutcome> = Vec::new();
    let mut answers = String::new();

    let contact = contact_token();
    let sent_q = sent_question(&contact);
    let conv_q = conversation_question(&contact);
    let conv_probe = contact_conversation_facts(&conn, &contact);
    if conv_probe.is_none() {
        eprintln!(
            "livecheck: the pinned contact has no threaded conversation — the conversation \
             invariants will fail on the store probe"
        );
    }
    let probes = StoreProbes {
        conn: Some(&conn),
        conv: conv_probe,
    };
    type FormCheck = fn(&str, Option<&AnswerForm>, &StoreProbes) -> Vec<(&'static str, bool)>;
    let checks: Vec<(&str, &str, FormCheck)> = vec![
        (
            "contact-sent-system",
            sent_q.as_str(),
            zorbia_sent_invariants,
        ),
        (
            "contact-sent-legacy",
            sent_q.as_str(),
            zorbia_sent_invariants,
        ),
        (
            "contact-conversation-system",
            conv_q.as_str(),
            zorbia_conv_invariants,
        ),
        (
            "contact-conversation-legacy",
            conv_q.as_str(),
            zorbia_conv_invariants,
        ),
        ("capabilities", CAPABILITIES_Q, capabilities_invariants),
    ];
    for (id, question, invariants) in checks {
        let legacy = id.ends_with("-legacy");
        let (answer, form, retrieval) = run_question(question, &conn, &base, &model, legacy)
            .unwrap_or_else(|e| {
                panic!("livecheck {id} failed to run: {e}");
            });
        answers.push_str(&format!("===== {id} =====\n{answer}\n\n"));
        outcomes.push(CheckOutcome {
            id: id.to_string(),
            invariants: invariants(&answer, form.as_ref(), &probes),
            answer_hash: hash_text(&answer),
            answer_chars: answer.chars().count(),
            retrieval,
        });
    }

    outcomes.push(unknown_person_check(&conn, &base, &model).expect("unknown-person check"));
    outcomes.push(who_is_backstop_check(&conn, &base, &model).expect("who-is backstop check"));
    outcomes.push(sender_list_plain_check(&conn, &base, &model).expect("sender-list check"));
    outcomes.push(greeting_check(&conn).expect("greeting check"));

    ensure_out_dir(&env.out_dir);
    let latest_path = env.out_dir.join("livecheck-latest.json");
    let baseline_path = env.out_dir.join("livecheck-baseline.json");
    let answers_path = env.out_dir.join("livecheck-answers.txt");
    std::fs::write(&answers_path, &answers)
        .expect("write answers artifact (outside the repo, PII-local)");

    let latest = outcome_json(&outcomes);
    // Per-run copies keep the evidence of a failed run from being
    // overwritten by the next passing one (last 10 retained).
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let _ = std::fs::create_dir_all(env.out_dir.join("runs"));
    let _ = std::fs::write(
        env.out_dir.join(format!("runs/livecheck-{stamp}.json")),
        serde_json::to_string_pretty(&latest).unwrap(),
    );
    let _ = std::fs::write(
        env.out_dir
            .join(format!("runs/livecheck-answers-{stamp}.txt")),
        &answers,
    );
    std::fs::write(&latest_path, serde_json::to_string_pretty(&latest).unwrap()).unwrap();
    if baseline_path.is_file() {
        let baseline: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&baseline_path).expect("read baseline"))
                .expect("parse baseline");
        let (regressions, drifted) = diff_against_baseline(&baseline, &latest);
        println!("livecheck: answer drift: {:?}", drifted);
        assert!(
            regressions.is_empty(),
            "livecheck invariant regressions vs baseline: {regressions:?}"
        );
    } else {
        std::fs::copy(&latest_path, &baseline_path).expect("seed baseline on first run");
        println!("livecheck: baseline seeded at {}", baseline_path.display());
    }
    for check in &outcomes {
        let failed: Vec<&str> = check
            .invariants
            .iter()
            .filter(|(_, pass)| !pass)
            .map(|(name, _)| *name)
            .collect();
        println!(
            "livecheck: {} invariants={} failed={} chars={} retrieval={}",
            check.id,
            check.invariants.len(),
            failed.len(),
            check.answer_chars,
            check.retrieval
        );
        assert!(
            failed.is_empty(),
            "livecheck {} failed invariants: {:?}",
            check.id,
            failed
        );
    }
}

/// Ad-hoc probe: one or more questions (LIVECHECK_QUESTIONS, " | "
/// separated) through the REAL pipeline (live store, real router,
/// system-framed responder) for spot-testing questions that aren't
/// pinned. Answers go to the PII-local artifact. Stdout carries
/// retrieval facts and lengths only.
#[test]
#[ignore = "dev-machine: live store + local model, writes local artifacts"]
fn livecheck_adhoc() {
    let questions: Vec<String> = std::env::var("LIVECHECK_QUESTIONS")
        .expect("LIVECHECK_QUESTIONS is required (questions separated by ' | ')")
        .split(" | ")
        .map(str::to_string)
        .collect();
    let env = LiveEnv::resolve();
    let _clock_pin = apply_corpus_clock_pin(&env.store);
    let conn =
        open_store_read_only(&env.store).expect("open live store read-only (LIVECHECK_STORE)");
    let (base, model) = resolve_model()
        .expect("LIVECHECK_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required");

    let mut answers = String::new();
    for question in &questions {
        let (answer, _form, retrieval) = run_question(question, &conn, &base, &model, false)
            .unwrap_or_else(|e| panic!("adhoc question failed to run: {e}"));
        answers.push_str(&format!("===== {question} =====\n{answer}\n\n"));
        println!(
            "livecheck-adhoc: chars={} retrieval={retrieval}",
            answer.chars().count()
        );
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ensure_out_dir(&env.out_dir);
        std::fs::write(env.out_dir.join("adhoc-answers.txt"), answers)
            .expect("write adhoc answers artifact");
    }));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

/// Standalone entry for the who-is backstop rescue alone (the pinned
/// suite also runs it via livecheck_run). Stdout carries invariant
/// outcomes only; the answer text goes to the PII-local artifact.
#[test]
#[ignore = "dev-machine: live store + local model, writes local artifacts"]
fn livecheck_backstop() {
    // Same discipline as livecheck_run: a leaked model sidecar starves
    // this 16GB machine, so every exit path must take it down.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(livecheck_backstop_inner));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn livecheck_backstop_inner() {
    let env = LiveEnv::resolve();
    let _clock_pin = apply_corpus_clock_pin(&env.store);
    let conn =
        open_store_read_only(&env.store).expect("open live store read-only (LIVECHECK_STORE)");
    let (base, model) = resolve_model()
        .expect("LIVECHECK_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required");
    let outcome = who_is_backstop_check(&conn, &base, &model).expect("who-is backstop check");
    let failed: Vec<&str> = outcome
        .invariants
        .iter()
        .filter(|(_, pass)| !pass)
        .map(|(name, _)| *name)
        .collect();
    println!(
        "livecheck-backstop: invariants={} failed={:?} chars={}",
        outcome.invariants.len(),
        failed,
        outcome.answer_chars
    );
    ensure_out_dir(&env.out_dir);
    std::fs::write(
        env.out_dir.join("backstop-answer.txt"),
        format!("who-is backstop rescue: {outcome:?}\n"),
    )
    .expect("write backstop artifact");
    assert!(
        failed.is_empty(),
        "livecheck backstop failed invariants: {failed:?}"
    );
}

// ---- front-door lifecycle (dev-machine, real sidecar) ----

/// Port band for the front-door lifecycle test, disjoint from the
/// battery (60410+), pick-stress (60910+), and the app's front door
/// (47610): nobody sweeps it but this test.
const FRONTDOOR_PORT_BASE: u16 = 61410;

/// Explicit-cleanup state shared between the front-door lifecycle test
/// body and its panic handler: the spawned group is killed and reaped
/// on every exit path, mirroring the battery's orphan discipline.
struct FrontdoorCleanup {
    child: Option<std::process::Child>,
    state_dir: Option<PathBuf>,
    port: u16,
}

impl FrontdoorCleanup {
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_group(child.id() as i32);
            let _ = child.wait();
        }
    }
}

/// The sidecar binary + model for the front-door test, resolved from
/// the battery's env commands. A relative binary path is anchored at
/// src-tauri (the working dir differs between invocation styles, and a
/// spawn failure deep inside acquire would misreport as "required").
fn frontdoor_sidecar_command() -> Option<(PathBuf, String)> {
    let cmd = std::env::var_os("LIVECHECK_SIDECAR_CMD")
        .or_else(|| std::env::var_os("GOLDEN_SIDECAR_CMD"))?;
    let words: Vec<String> = cmd
        .to_string_lossy()
        .split_whitespace()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .collect();
    let mut bin = PathBuf::from(words.first()?);
    if bin.is_relative() {
        bin = Path::new(env!("CARGO_MANIFEST_DIR")).join(bin);
    }
    assert!(
        bin.is_file(),
        "frontdoor livecheck: sidecar binary not found at {} — LIVECHECK_SIDECAR_CMD must name \
         the swiftlm binary (absolute, or relative to src-tauri)",
        bin.display()
    );
    let model = words
        .iter()
        .position(|w| w == "--model")
        .and_then(|i| words.get(i + 1))
        .cloned()
        .unwrap_or_else(|| DEFAULT_MODEL.to_string());
    Some((bin, model))
}

/// The front door arms its watchdog from beside the running test
/// binary or via PATH. A `cargo test` binary lives in
/// target/debug/deps — one level below the bin target — so the
/// watchdog is usually found only through PATH; fail fast with the
/// fix instead of minutes into the model load.
fn require_frontdoor_watchdog() {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("sidecar-watchdog")));
    if matches!(&sibling, Some(p) if p.exists()) {
        return;
    }
    let on_path = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join("sidecar-watchdog").exists()))
        .unwrap_or(false);
    assert!(
        on_path,
        "sidecar-watchdog is neither beside the test binary nor on PATH — build it and put it in \
         reach: cargo build --bin sidecar-watchdog, then run with \
         PATH=\"$PWD/target/debug:$PATH\""
    );
}

/// Live processes whose full command line matches the pgrep pattern
/// (pgrep excludes itself).
fn matching_processes(pattern: &str) -> usize {
    std::process::Command::new("pgrep")
        .arg("-f")
        .arg(pattern)
        .output()
        .map(|out| {
            if out.status.success() {
                String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .count()
            } else {
                0
            }
        })
        .unwrap_or(0)
}

/// Poll until no process matches, then return. Panic on timeout: a
/// surviving match is a leaked model process or watchdog.
fn assert_no_processes(pattern: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if matching_processes(pattern) == 0 {
            return;
        }
        if Instant::now() >= deadline {
            panic!("processes still matching {pattern:?}: leaked sidecar/watchdog");
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Reclaim this test's port from an aborted earlier run. The front
/// door spawns `swiftlm --host 127.0.0.1 --port N …`, so the marker
/// must span the args between the binary name and the port (the
/// battery's `swiftlm --port N` marker would never match here).
fn sweep_frontdoor_port(port: u16) {
    let pattern = format!("swiftlm.*--port {port}");
    let Ok(out) = std::process::Command::new("pgrep")
        .arg("-f")
        .arg(&pattern)
        .output()
    else {
        return;
    };
    for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
        if let Ok(pid) = pid.parse::<i32>() {
            // Never signal ourselves: matches in this band are OUR
            // leaked harness instances by construction.
            if pid != std::process::id() as i32 {
                let _ = std::process::Command::new("kill")
                    .arg(pid.to_string())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
}

/// Front-door lifecycle over the REAL sidecar: (a) cold spawn under
/// the watchdog, (b) in-process adoption by a second consumer
/// (shared claims, same base URL, no second spawn), (c) spawner
/// hard-death: 'R' + EOF on the lifeline and the spawner's claim
/// gone must NOT reap the shared sidecar while another claim lives.
/// Loads the real model (minutes on a cold cache). The watchdog's
/// own reap after the last claim clears is NOT waited for; cleanup
/// is explicit. The end state is zero swiftlm + zero watchdog on
/// this door.
#[test]
#[ignore = "dev-machine: real sidecar spawn via the front door (model load; minutes cold)"]
fn frontdoor_spawn_wrap_adopt_and_survive() {
    let cleanup = std::sync::Arc::new(std::sync::Mutex::new(FrontdoorCleanup {
        child: None,
        state_dir: None,
        port: 0,
    }));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe({
        let cleanup = cleanup.clone();
        move || frontdoor_spawn_wrap_adopt_and_survive_inner(&cleanup)
    }));
    let (state_dir, port) = {
        let mut guard = cleanup.lock().unwrap();
        guard.kill();
        (guard.state_dir.take(), guard.port)
    };
    if let Some(dir) = &state_dir {
        assert_no_processes(
            &format!("sidecar-watchdog.*{}", dir.display()),
            Duration::from_secs(20),
        );
    }
    if port != 0 {
        assert_no_processes(&format!("swiftlm.*--port {port}"), Duration::from_secs(10));
    }
    if let Some(dir) = state_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn frontdoor_spawn_wrap_adopt_and_survive_inner(cleanup: &std::sync::Mutex<FrontdoorCleanup>) {
    require_frontdoor_watchdog();
    let (bin, model) = frontdoor_sidecar_command()
        .expect("LIVECHECK_SIDECAR_CMD (absolute) or GOLDEN_SIDECAR_CMD is required");
    let port = FRONTDOOR_PORT_BASE + (std::process::id() % 500) as u16;
    sweep_frontdoor_port(port);
    let state_dir = std::env::temp_dir().join(format!(
        "anymatter-frontdoor-livecheck-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&state_dir).unwrap();
    let door = FrontDoor {
        port,
        state_dir: state_dir.clone(),
    };
    {
        let mut guard = cleanup.lock().unwrap();
        guard.state_dir = Some(state_dir);
        guard.port = port;
    }

    // (a) Cold start: acquire spawns under the watchdog and returns
    // only once /health is ok (the real model load). The child moves
    // into the cleanup leash immediately so every later exit path —
    // including an assertion panic — can kill the group explicitly.
    let mut endpoint =
        frontdoor::acquire(&door, &bin, &model, None).expect("front-door acquire reaches healthy");
    cleanup.lock().unwrap().child = endpoint.child.take();
    assert!(endpoint.spawned, "a free port must spawn, not adopt");
    assert_eq!(endpoint.base_url, door.base_url());
    assert_eq!(endpoint.model_id, model);
    assert!(
        health_model(&endpoint.base_url).is_some(),
        "acquire returned but /health is not ok"
    );

    // (b) Second consumer in-process: claims are a shared flock and
    // the occupied healthy port is adopted — quickly, with the same
    // base URL, and no child or lifeline of its own.
    let adopted_at = Instant::now();
    let second = frontdoor::acquire(&door, &bin, &model, None)
        .expect("a second acquire must adopt the healthy instance");
    assert!(
        adopted_at.elapsed() < Duration::from_secs(10),
        "adoption must be a probe, not a second spawn wait"
    );
    assert!(!second.spawned);
    assert!(second.child.is_none() && second.lifeline.is_none());
    assert_eq!(second.base_url, endpoint.base_url);
    drop(second); // releases only this consumer's claim

    // (c) Spawner hard-death while another claim lives: a foreign
    // ClaimGuard stands in for the second consumer's session; the
    // spawner releases ('R' + EOF) and drops its claim. The watchdog
    // must NOT reap the shared sidecar while any claim is held.
    let base = endpoint.base_url.clone();
    let foreign = ClaimGuard::acquire(&door);
    endpoint.release();
    drop(endpoint);
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        assert!(
            health_model(&base).is_some(),
            "the shared sidecar was reaped while a claim still lived"
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    // Last claim gone: the watchdog would reap after its idle
    // default (300s), not waited for. The harness kills the group
    // explicitly.
    drop(foreign);
}

/// The door consumer as a foreground run: door-harness in its own
/// process group, killed by a terminal-style group SIGINT like a
/// Ctrl-C'd eval run. Panics before the interrupt tear the run down so
/// the battery's post-checks report the real failure, not a leak.
struct InterruptedRun {
    consumer: Option<std::process::Child>,
}

impl InterruptedRun {
    fn new(door: &FrontDoor, harness: &Path, sidecar: &Path, model: &str) -> Self {
        use std::os::unix::process::CommandExt as _;
        let consumer = std::process::Command::new(harness)
            .arg("--acquire")
            .arg("--door-port")
            .arg(door.port.to_string())
            .arg("--state-dir")
            .arg(&door.state_dir)
            .arg("--sidecar")
            .arg(sidecar)
            .arg("--model")
            .arg(model)
            .env("ANYMATTER_DOOR_WATCHDOG_IDLE_SECS", "3")
            .env("ANYMATTER_DOOR_WATCHDOG_POLL_SECS", "0.5")
            .process_group(0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("door-harness spawn");
        Self {
            consumer: Some(consumer),
        }
    }

    fn sigint(&mut self) {
        if let Some(mut child) = self.consumer.take() {
            unsafe { libc::killpg(child.id() as i32, libc::SIGINT) };
            let _ = child.wait();
        }
    }

    /// Block until the consumer prints READY; the child stays owned by
    /// the guard throughout, so a panic mid-wait still tears the run
    /// down.
    fn wait_ready(&mut self, bound: Duration) {
        let child = self
            .consumer
            .as_mut()
            .expect("InterruptedRun::new always sets the consumer");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut line = String::new();
            let mut reader = std::io::BufReader::new(stdout);
            if reader.read_line(&mut line).is_ok() {
                let _ = tx.send(line);
            }
        });
        let line = rx.recv_timeout(bound).expect(
            "no READY within the bound (health confirm timed out or the door consumer died)",
        );
        assert_eq!(
            line.trim(),
            "READY",
            "unexpected first output from door-harness"
        );
    }
}

impl Drop for InterruptedRun {
    fn drop(&mut self) {
        self.sigint();
    }
}

/// The harness binary, resolvable only beside the test binary or via
/// PATH (a `cargo test` binary lives one level below the bin target).
fn require_door_harness() -> PathBuf {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("door-harness")));
    if matches!(&sibling, Some(p) if p.exists()) {
        return sibling.expect("checked above");
    }
    let on_path = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join("door-harness").exists()))
        .unwrap_or(false);
    assert!(
        on_path,
        "door-harness is neither beside the test binary nor on PATH — build it and put it in \
         reach: cargo build --bin door-harness, then run with \
         PATH=\"$PWD/target/debug:$PATH\""
    );
    PathBuf::from("door-harness")
}

/// The interrupt scenario over the REAL sidecar: a terminal-style
/// SIGINT kills the consumer's whole group; the group-isolated
/// watchdog survives, and after the test-scaled idle grace it
/// collects the model. The READY wait doubles as the model-load wait
/// (minutes on a cold cache).
#[test]
#[ignore = "dev-machine: real sidecar interrupt via the front door (model load; minutes cold)"]
fn frontdoor_interrupt_reaps_after_grace() {
    let cleanup = std::sync::Arc::new(std::sync::Mutex::new(FrontdoorCleanup {
        child: None,
        state_dir: None,
        port: 0,
    }));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe({
        let cleanup = cleanup.clone();
        move || frontdoor_interrupt_reaps_after_grace_inner(&cleanup)
    }));
    let (state_dir, port) = {
        let mut guard = cleanup.lock().unwrap();
        guard.kill();
        (guard.state_dir.take(), guard.port)
    };
    if let Some(dir) = &state_dir {
        assert_no_processes(
            &format!("sidecar-watchdog.*{}", dir.display()),
            Duration::from_secs(20),
        );
    }
    if port != 0 {
        assert_no_processes(&format!("swiftlm.*--port {port}"), Duration::from_secs(10));
    }
    if let Some(dir) = state_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

fn frontdoor_interrupt_reaps_after_grace_inner(cleanup: &std::sync::Mutex<FrontdoorCleanup>) {
    require_frontdoor_watchdog();
    let harness = require_door_harness();
    let (bin, model) = frontdoor_sidecar_command()
        .expect("LIVECHECK_SIDECAR_CMD (absolute) or GOLDEN_SIDECAR_CMD is required");
    // A band of its own so the interrupt scenario can run beside
    // frontdoor_spawn_wrap_adopt_and_survive in one battery pass.
    let port = FRONTDOOR_PORT_BASE + 500 + (std::process::id() % 500) as u16;
    sweep_frontdoor_port(port);
    let state_dir = std::env::temp_dir().join(format!(
        "anymatter-frontdoor-interrupt-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&state_dir).unwrap();
    let door = FrontDoor {
        port,
        state_dir: state_dir.clone(),
    };
    {
        let mut guard = cleanup.lock().unwrap();
        guard.state_dir = Some(state_dir.clone());
        guard.port = port;
    }

    let mut run = InterruptedRun::new(&door, &harness, &bin, &model);
    // The READY wait doubles as the model-load wait (minutes cold).
    run.wait_ready(Duration::from_secs(360));

    // Ctrl-C: SIGINT to the consumer's whole foreground group. The
    // run and its pipes die; the sidecar and the watchdog do not.
    run.sigint();

    assert!(
        health_model(&door.base_url()).is_some(),
        "the real sidecar must survive the group SIGINT"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if health_model(&door.base_url()).is_none() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the watchdog never reaped the real sidecar after the interrupt"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    // The watchdog exits moments after the port frees (its kill
    // ladder finishes first). The outer wrapper asserts its exit
    // within a bound.
}

#[test]
fn denial_invariant_targets_mail_not_credentials_or_disclaimers() {
    assert!(denies_access(
        "I cannot directly access your private email from here."
    ));
    assert!(denies_access("Unfortunately I can't access your inbox."));
    assert!(denies_access("I am unable to view your mail."));
    assert!(!denies_access("I cannot modify your mail app or settings."));
    assert!(!denies_access(
        "I cannot access your email from another device or cloud account."
    ));
    assert!(denies_access("I cannot access your email at all, sorry."));
    assert!(!denies_access("I can see your inbox mirror."));
    assert!(!denies_access("You sent the message last Tuesday."));
}

#[test]
fn second_person_invariant_matches_pronouns() {
    assert!(second_person("You sent it, and your reply came later."));
    assert!(!second_person("The message was delivered on Tuesday."));
}

fn singleton_probe() -> ConversationFacts {
    ConversationFacts {
        conversation_id: 9_100,
        member_count: 1,
        members: vec![(1_740_000_000, Some("Re: contract".to_string()))],
    }
}

fn thread_probe() -> ConversationFacts {
    ConversationFacts {
        conversation_id: 9_200,
        member_count: 3,
        members: vec![
            (1_740_000_000, Some("Planning meeting Thursday".to_string())),
            (
                1_740_008_600,
                Some("Re: Planning meeting Thursday".to_string()),
            ),
            (
                1_740_017_200,
                Some("Re: Planning meeting Thursday".to_string()),
            ),
        ],
    }
}

fn nine_member_probe() -> ConversationFacts {
    ConversationFacts {
        conversation_id: 9_300,
        member_count: 9,
        members: (0..9)
            .map(|i| {
                let subject = if i == 0 {
                    "Planning meeting Thursday"
                } else {
                    "Re: Planning meeting Thursday"
                };
                (1_740_000_000 + i * 8_600, Some(subject.to_string()))
            })
            .collect(),
    }
}

fn message_row(subject: &str, sender: &str, date: i64) -> super::form::FormRow {
    sent_row(subject, sender, None, date)
}

fn sent_row(subject: &str, sender: &str, address: Option<&str>, date: i64) -> super::form::FormRow {
    super::form::FormRow {
        kind: RowKind::Message,
        subject: Some(subject.to_string()),
        sender_display: Some(sender.to_string()),
        sender_address: address.map(str::to_string),
        date_unix_s: Some(date),
        message_count: None,
        group: None,
    }
}

fn form_with(rows: Vec<super::form::FormRow>, outcome: super::form::Outcome) -> AnswerForm {
    AnswerForm {
        outcome,
        lang: super::form::Lang::En,
        tool: Some("search_mail".to_string()),
        rows,
        counts: None,
        plain_text: None,
        notes: Vec::new(),
        dropped_rows: 0,
        value: None,
    }
}

fn probes(conv: Option<ConversationFacts>) -> StoreProbes<'static> {
    StoreProbes { conn: None, conv }
}

fn invariant_of(
    answer: &str,
    form: Option<&AnswerForm>,
    conv: Option<ConversationFacts>,
    needle: &str,
) -> bool {
    zorbia_conv_invariants(answer, form, &probes(conv))
        .into_iter()
        .find(|(name, _)| *name == needle)
        .map(|(_, pass)| pass)
        .expect("named invariant exists")
}

/// The real dev store's shape: the pinned contact's newest
/// conversation is a singleton, and the locked set reduces to the
/// one-row form without any store-conditional logic.
#[test]
fn conversation_invariants_pass_on_a_singleton_conversation() {
    use super::form::Outcome;
    let form = form_with(
        vec![message_row("Re: contract", "Sarah Chen", 1_740_000_000)],
        Outcome::Answered,
    );
    let answer = "Sarah Chen — Re: contract (2025-02-19)";
    for (name, pass) in
        zorbia_conv_invariants(answer, Some(&form), &probes(Some(singleton_probe())))
    {
        assert!(pass, "expected {name} to pass");
    }
}

/// The corpus-store shape: the sent question's answer is the fixed
/// search-rows rendering of the owner's sent mail, so typed message
/// rows satisfy the sent check where prose would use second person.
/// A scratch store holding two messages so the direction probe has
/// real evidence: `kind` is the mailbox kind, `sender` the messages'
/// sender.
fn direction_conn(tag: &str, kind: &str, sender: &str) -> (Connection, std::path::PathBuf) {
    let dir = crate::store::testutil::scratch(tag);
    let conn = crate::store::schema::open(&dir.join("anymatter.db")).unwrap();
    conn.execute(
        "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
         VALUES (500, 'livecheck-test://box', 'acct', 'box', ?1, 'import')",
        [kind],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages
           (mail_rowid, mailbox_id, message_id, sender, subject, date_sent, date_received)
         VALUES (900, 500, 900, ?1, 'Re: Kestrel refresh', 1717524037, 1717524037)",
        [sender],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages
           (mail_rowid, mailbox_id, message_id, sender, subject, date_sent, date_received)
         VALUES (901, 500, 901, ?1, 'Re: annual report', 1716573637, 1716573637)",
        [sender],
    )
    .unwrap();
    (conn, dir)
}

/// The corpus-store shape: the sent question's answer is the fixed
/// search-rows rendering of the owner's sent mail, so typed message
/// rows satisfy the sent check where prose would use second person —
/// and the store's sent mailbox carries the direction evidence.
#[test]
fn sent_invariants_pass_on_typed_rows() {
    use super::form::Outcome;
    let (conn, dir) = direction_conn("livecheck-sent-pass", "sent", "owner@example.test");
    let form = form_with(
        vec![
            sent_row(
                "Re: Kestrel refresh",
                "Owner Person",
                Some("owner@example.test"),
                1_717_524_037,
            ),
            sent_row(
                "Re: annual report",
                "Owner Person",
                Some("owner@example.test"),
                1_716_573_637,
            ),
        ],
        Outcome::Answered,
    );
    let answer = "Owner Person — Re: Kestrel refresh (2024-06-04)\nOwner Person — Re: annual report (2024-04-24)";
    let probes = StoreProbes {
        conn: Some(&conn),
        conv: None,
    };
    for (name, pass) in zorbia_sent_invariants(answer, Some(&form), &probes) {
        assert!(pass, "expected {name} to pass");
    }
    let prose_without_person = "The message was delivered on Tuesday.";
    assert!(zorbia_sent_invariants(prose_without_person, None, &probes)
        .into_iter()
        .find(|(name, _)| *name == "second_person")
        .is_some_and(|(_, pass)| !pass));
    drop(conn);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The wrong-direction failure mode: rows of mail RECEIVED from the
/// contact carry the right shape (all message rows, so second_person
/// passes via typed rows) but no owner-direction evidence. The store
/// holds them in an inbox from a non-own sender.
#[test]
fn sent_invariants_fail_on_received_direction_rows() {
    use super::form::Outcome;
    let (conn, dir) = direction_conn(
        "livecheck-sent-wrong-direction",
        "inbox",
        "marc.tremblay@halcyoncafe.example",
    );
    let form = form_with(
        vec![sent_row(
            "Re: Kestrel refresh",
            "Marc Tremblay",
            Some("marc.tremblay@halcyoncafe.example"),
            1_717_524_037,
        )],
        Outcome::Answered,
    );
    let answer = "Marc Tremblay — Re: Kestrel refresh (2024-06-04) — a long enough answer body";
    let probes = StoreProbes {
        conn: Some(&conn),
        conv: None,
    };
    let invariants = zorbia_sent_invariants(answer, Some(&form), &probes);
    let named = |needle: &str| {
        invariants
            .iter()
            .find(|(name, _)| *name == needle)
            .map(|(_, pass)| *pass)
            .expect("named invariant exists")
    };
    assert!(
        named("second_person"),
        "the row shape alone satisfies second_person — that is the trap"
    );
    assert!(
        !named("owner_direction"),
        "mail received from the contact must fail the direction probe"
    );
    drop(conn);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A corpus run that sets LIVECHECK_STORE but forgets
/// LIVECHECK_OUT_DIR must not default into the real battery's out
/// dir: the derived default lives beside the store, the app store
/// (raw or symlinked spelling) keeps ~/.anymatter-livecheck, and a
/// parentless store path lands on the distinct scratch dir.
#[test]
fn non_default_store_derives_its_own_out_dir() {
    let app_out = PathBuf::from("/home/tester/.anymatter-livecheck");
    let scratch = PathBuf::from("/home/tester/.anymatter-livecheck-scratch");
    let app_store =
        PathBuf::from("/home/tester/Library/Application Support/dev.xav.anymatter/anymatter.db");
    assert_eq!(
        default_out_dir(&app_store, &app_store, app_out.clone(), scratch.clone()),
        app_out
    );
    assert_eq!(
        default_out_dir(
            &PathBuf::from("/home/tester/.anymatter-livecheck/corpus-store/anymatter.db"),
            &app_store,
            app_out.clone(),
            scratch.clone(),
        ),
        PathBuf::from("/home/tester/.anymatter-livecheck/corpus-store/anymatter-livecheck")
    );
    assert_eq!(
        default_out_dir(Path::new("/"), &app_store, app_out, scratch.clone()),
        scratch,
        "a parentless store path must never fall back onto the real battery dir"
    );
}

/// The clock pin a battery run would apply: read from the stamp
/// beside the store, trimmed. Absent (the real store) or blank
/// stamps read as None, so wall clock stands.
#[test]
fn corpus_clock_pin_reads_the_stamp_beside_the_store() {
    let dir = crate::store::testutil::scratch("livecheck-clock-pin");
    let store = dir.join("anymatter.db");
    assert_eq!(read_corpus_clock_pin(&store), None, "no stamp: wall clock");

    std::fs::write(dir.join(CORPUS_CLOCK_FILE), "2026-09-25T00:00:00Z\n").unwrap();
    assert_eq!(
        read_corpus_clock_pin(&store),
        Some("2026-09-25T00:00:00Z".to_string()),
        "the stamp pins, trailing newline trimmed"
    );

    std::fs::write(dir.join(CORPUS_CLOCK_FILE), "   \n").unwrap();
    assert_eq!(read_corpus_clock_pin(&store), None, "blank stamp: no pin");

    std::fs::remove_dir_all(&dir).unwrap();
}

/// The corpus-store shape: a multi-message thread renders one message
/// row per member, oldest→newest, every row populated, count equal to
/// the member count, all rows from the one conversation.
#[test]
fn conversation_invariants_pass_on_a_three_member_thread() {
    use super::form::Outcome;
    let rows = vec![
        message_row("Planning meeting Thursday", "Hiroshi Tanaka", 1_740_000_000),
        message_row("Re: Planning meeting Thursday", "Sarah Chen", 1_740_008_600),
        message_row(
            "Re: Planning meeting Thursday",
            "Hiroshi Tanaka",
            1_740_017_200,
        ),
    ];
    let form = form_with(rows, Outcome::Answered);
    let answer = "Hiroshi Tanaka — Planning meeting Thursday; replies through the thread";
    for (name, pass) in zorbia_conv_invariants(answer, Some(&form), &probes(Some(thread_probe()))) {
        assert!(pass, "expected {name} to pass");
    }
}

/// A thread longer than the form's row cap renders only its newest
/// tail: the count invariant holds against the member count capped
/// at the form's row limit, not the probe's uncapped member count.
#[test]
fn conversation_invariants_pass_on_a_thread_over_the_row_cap() {
    use super::form::Outcome;
    let probe = nine_member_probe();
    let rows: Vec<_> = probe
        .members
        .iter()
        .skip(1)
        .map(|(date, subject)| message_row(subject.as_deref().unwrap(), "Hiroshi Tanaka", *date))
        .collect();
    assert_eq!(rows.len(), 8);
    let form = form_with(rows, Outcome::Answered);
    let answer = "Hiroshi Tanaka — Re: Planning meeting Thursday; replies through the thread";
    for (name, pass) in zorbia_conv_invariants(answer, Some(&form), &probes(Some(probe))) {
        assert!(pass, "expected {name} to pass");
    }
}

#[test]
fn conversation_invariants_fail_on_the_locked_violations() {
    use super::form::Outcome;
    let rows = vec![
        message_row("Planning meeting Thursday", "Hiroshi Tanaka", 1_740_000_000),
        message_row("Re: Planning meeting Thursday", "Sarah Chen", 1_740_008_600),
        message_row(
            "Re: Planning meeting Thursday",
            "Hiroshi Tanaka",
            1_740_017_200,
        ),
    ];
    let good = form_with(rows, Outcome::Answered);
    let answer = "thread about Planning meeting Thursday";

    // (d) reversed order.
    let mut reversed = good.clone();
    reversed.rows.reverse();
    assert!(!invariant_of(
        answer,
        Some(&reversed),
        Some(thread_probe()),
        "rows_oldest_first"
    ));

    // (f) a dropped member: rows 2, member count 3.
    let mut dropped = good.clone();
    dropped.rows.pop();
    assert!(!invariant_of(
        answer,
        Some(&dropped),
        Some(thread_probe()),
        "rows_match_member_count"
    ));

    // (c) a row that belongs to no member of the conversation.
    let mut foreign = good.clone();
    foreign.rows[1].subject = Some("Unrelated thread".to_string());
    assert!(!invariant_of(
        answer,
        Some(&foreign),
        Some(thread_probe()),
        "one_conversation"
    ));

    // (c) without a conversation behind the hits.
    assert!(!invariant_of(answer, Some(&good), None, "one_conversation"));
    assert!(!invariant_of(
        answer,
        Some(&good),
        None,
        "rows_match_member_count"
    ));

    // (b) a non-message row and an empty form.
    let mut person_row = good.clone();
    person_row.rows[0].kind = RowKind::Person;
    assert!(!invariant_of(
        answer,
        Some(&person_row),
        Some(thread_probe()),
        "all_rows_message"
    ));
    let empty = form_with(Vec::new(), Outcome::Answered);
    assert!(!invariant_of(
        answer,
        Some(&empty),
        Some(thread_probe()),
        "rows_nonempty"
    ));

    // (e) an empty sender display.
    let mut bare = good.clone();
    bare.rows[0].sender_display = Some("   ".to_string());
    assert!(!invariant_of(
        answer,
        Some(&bare),
        Some(thread_probe()),
        "rows_have_fields"
    ));

    // (a) a non-answered outcome, and no form at all.
    let no_match = form_with(good.rows.clone(), Outcome::NoMatch);
    assert!(!invariant_of(
        answer,
        Some(&no_match),
        Some(thread_probe()),
        "outcome_answered"
    ));
    assert!(!invariant_of(
        answer,
        None,
        Some(thread_probe()),
        "form_emitted"
    ));

    // (g) an answer that names no row subject.
    assert!(!invariant_of(
        "a thread about something else entirely",
        Some(&good),
        Some(thread_probe()),
        "legacy_references_subject"
    ));
}

/// The battery's contract: every check runs on every store — no
/// why-tag codes, no retention filters keyed on store origin. The
/// scan covers everything before this test so the needles' own
/// occurrences here cannot satisfy it.
#[test]
fn skip_gates_are_gone() {
    let source = include_str!("livecheck.rs");
    let machinery = &source[..source.find("fn skip_gates_are_gone").unwrap()];
    for gone in [
        "no-sent-mailbox",
        "import-conversation-rendering",
        "import-sender-profile",
        "checks.retain",
        "has_sent_mailbox",
        "import_only_store",
    ] {
        assert!(
            !machinery.contains(gone),
            "skip machinery must not come back: {gone}"
        );
    }
}

#[test]
fn baseline_diff_flags_regressions_and_drift_only() {
    let baseline = serde_json::json!({"checks": [
        {"id": "a", "invariants": [{"name": "x", "pass": true}], "answer_hash": "1"},
        {"id": "b", "invariants": [{"name": "y", "pass": false}], "answer_hash": "2"}
    ]});
    let latest = serde_json::json!({"checks": [
        {"id": "a", "invariants": [{"name": "x", "pass": false}], "answer_hash": "9"},
        {"id": "b", "invariants": [{"name": "y", "pass": true}], "answer_hash": "2"}
    ]});
    let (regressions, drifted) = diff_against_baseline(&baseline, &latest);
    assert_eq!(regressions, vec!["a/x".to_string()]);
    assert_eq!(drifted, vec!["a".to_string()]);
}
