//! The AnyMatter-owned store: one SQLite database holding the mail
//! mirror, FTS index, and classification ledger. Its lifecycle rides
//! ingest's consent flag — `ensure_enabled` (called from ingest start)
//! opens or creates it; there is no separate flag file or permission.
//!
//! PRIVACY: `StoreStatus` carries counts, ids, and error strings only —
//! never message-derived text.

pub(crate) mod body_sync;
pub(crate) mod embedding_sync;
pub(crate) mod facts;
pub(crate) mod filing;
pub(crate) mod kb;

// The ledger's tables ship in the schema and its precedence guard is
// test-pinned; the type floor writes its rules rows through the same
// guarded upsert inline inside its own transactions (a nested
// transaction cannot ride the caller's), so the API itself stays
// unwired until the triage surface becomes its first consumer.
#[allow(dead_code)]
pub(crate) mod ledger;
// The occasions detector runs from the rebuild funnel; the
// user-correction API (list/suggest/create/rename/delete/assign/
// unassign) is store-only until the tags surface wires it.
#[allow(dead_code)]
pub(crate) mod occasions;
pub(crate) mod rebuild;
pub(crate) mod schema;
pub(crate) mod search;
pub(crate) mod sync;
pub(crate) mod typefloor;
// The vec0 seam: the embed sweep writes through it and the ask
// stage's hybrid search reads KNN through it. The standalone
// one-message upsert wrapper stays test-only (sweeps batch through
// the caller-owned-transaction form), so it carries its own allowance.
pub(crate) mod vec;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Manager};

struct StoreInner {
    conn: Option<rusqlite::Connection>,
    db_path: PathBuf,
    last_error: Option<String>,
    last_sync_error: Option<String>,
    last_open_ms: u64,
}

pub struct Store {
    inner: Mutex<StoreInner>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreStatus {
    pub active: bool,
    pub schema_version: i32,
    pub messages: i64,
    pub classifications: i64,
    pub last_open_unix_ms: u64,
    pub last_error: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_derivation_wipe_unix_ms: Option<u64>,
    pub last_derivation_wipe_scope: Option<String>,
}

impl Store {
    pub fn new(db_path: PathBuf) -> Self {
        Self {
            inner: Mutex::new(StoreInner {
                conn: None,
                db_path,
                last_error: None,
                last_sync_error: None,
                last_open_ms: 0,
            }),
        }
    }

    /// Open (creating if needed) on first call; a no-op afterwards.
    /// Derivation stamps are reconciled under the same lock — this is
    /// the single funnel, including self-heal reopens from job
    /// threads. A wipe here is invisible to the jobs registry; slots
    /// self-correct on the next tick.
    pub(crate) fn ensure_open(&self, now_ms: u64) -> Result<(), String> {
        let mut g = self.lock_inner();
        if g.conn.is_some() {
            return Ok(());
        }
        let opened = schema::open(&g.db_path).and_then(|conn| {
            rebuild::reconcile_derivation_versions(&conn, now_ms)
                .map(|_| conn)
                .map_err(schema::OpenStoreError::from)
        });
        match opened {
            Ok(conn) => {
                g.conn = Some(conn);
                g.last_open_ms = now_ms;
                g.last_error = None;
                g.last_sync_error = None;
                Ok(())
            }
            Err(e) => {
                let msg = e.to_string();
                g.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Full reset: drop the connection, delete the database files,
    /// reopen empty (migrations re-run). The ledger is wiped too.
    pub(crate) fn reset(&self, now_ms: u64) -> Result<StoreStatus, String> {
        let mut g = self.lock_inner();
        g.conn = None;
        reset_files(&g.db_path).map_err(|e| e.to_string())?;
        match schema::open(&g.db_path) {
            Ok(conn) => {
                g.conn = Some(conn);
                g.last_open_ms = now_ms;
                g.last_error = None;
                g.last_sync_error = None;
                Ok(status_of(&g))
            }
            Err(e) => {
                let msg = e.to_string();
                g.last_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    pub(crate) fn status(&self) -> StoreStatus {
        status_of(&self.lock_inner())
    }

    /// Defensive reopen for read paths: an install whose database file
    /// is on disk must never read as empty, so a closed store is opened
    /// before the read. Cheap when already open; a failed open keeps
    /// the closed state (counts degrade to zero, the error is logged
    /// without the raw message — it can embed the db path). Returns
    /// whether this call opened the store, so a caller can run work
    /// that was skipped at launch when the store failed to open.
    pub(crate) fn reopen_if_closed_on_disk(&self, now_ms: u64) -> bool {
        {
            let guard = self.lock_inner();
            if guard.conn.is_some() || !guard.db_path.exists() {
                return false;
            }
        }
        if self.ensure_open(now_ms).is_err() {
            eprintln!("[anymatter:store] reopen from a read path failed");
            return false;
        }
        true
    }

    /// Run `f` against the open connection, if any. The lock is held
    /// only for `f`'s duration — callers must never hold it across
    /// slow work (LLM calls, network).
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&rusqlite::Connection) -> T) -> Option<T> {
        let guard = self.lock_inner();
        guard.conn.as_ref().map(f)
    }

    /// Poisoning is recovered, never propagated: a panicking closure
    /// leaves the SQLite connection consistent (its transactions are
    /// atomic), and poisoning every later call would degrade the whole
    /// process over one panicked writer.
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, StoreInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Counts and ids only — errors degrade to zero, never panic (the
/// release profile aborts on panic).
fn status_of(g: &StoreInner) -> StoreStatus {
    let Some(conn) = g.conn.as_ref() else {
        return StoreStatus {
            active: false,
            schema_version: 0,
            messages: 0,
            classifications: 0,
            last_open_unix_ms: g.last_open_ms,
            last_error: g.last_error.clone(),
            last_sync_error: g.last_sync_error.clone(),
            last_derivation_wipe_unix_ms: None,
            last_derivation_wipe_scope: None,
        };
    };
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0) };
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    let wipe = rebuild::last_derivation_wipe(conn).ok().flatten();
    let (wipe_unix_ms, wipe_scope) = wipe
        .map(|w| (Some(w.unix_ms), Some(w.scope)))
        .unwrap_or((None, None));
    StoreStatus {
        active: true,
        schema_version: version as i32,
        messages: count("SELECT COUNT(*) FROM messages"),
        classifications: count("SELECT COUNT(*) FROM classifications"),
        last_open_unix_ms: g.last_open_ms,
        last_error: g.last_error.clone(),
        last_sync_error: g.last_sync_error.clone(),
        last_derivation_wipe_unix_ms: wipe_unix_ms,
        last_derivation_wipe_scope: wipe_scope,
    }
}

/// Remove the database and its WAL/SHM siblings. Absent files are not
/// an error.
pub(crate) fn reset_files(db_path: &Path) -> std::io::Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = std::ffi::OsString::from(db_path.as_os_str());
        name.push(suffix);
        match std::fs::remove_file(&name) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Wall clock in unix milliseconds — the crate's one now() for store
/// timestamps.
pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Lifecycle hook for the rest of the app (ingest start): open the
/// store if it is not open yet. Cheap when already open.
pub(crate) fn ensure_enabled<R: tauri::Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let store = app
        .try_state::<Store>()
        .ok_or_else(|| "store not managed".to_string())?;
    store.ensure_open(now_unix_ms())
}

// ---- Tauri commands ----

/// Read-only: never creates or opens the database — reports zeros
/// until the store has been opened by the ingest lifecycle. Result is
/// static: async commands taking a reference must return Result, and
/// this one cannot fail.
#[tauri::command]
pub async fn store_status(state: tauri::State<'_, Store>) -> Result<StoreStatus, String> {
    Ok(state.status())
}

/// The trusted surfaces for the destructive reset: the app's own
/// decorated windows.
pub(crate) fn reset_allowed_from(label: &str) -> bool {
    matches!(label, "main" | "settings")
}

/// The "reset AnyMatter data" escape hatch: mirror and ledger are
/// wiped and the jobs registry returns to Idle; a later ingest start
/// re-syncs. Allowed from the trusted window surfaces only.
#[tauri::command]
pub async fn store_reset(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, Store>,
) -> Result<StoreStatus, String> {
    if !reset_allowed_from(window.label()) {
        return Err("store reset is not allowed from this window".to_string());
    }
    let status = state.reset(now_unix_ms())?;
    crate::jobs::reset(&app);
    Ok(status)
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use rusqlite::params;

    use super::Store;

    /// Clock granularity on macOS is ~1µs, so pid+nanos alone collides
    /// when parallel test threads grab scratch dirs in the same tick —
    /// an atomic counter keeps every dir unique.
    static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn scratch(tag: &str) -> PathBuf {
        let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "anymatter-store-{tag}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A store with one inbox mailbox for hand-crafted message rows —
    /// no fixture, no files.
    pub(crate) fn crafted(tag: &str) -> (Store, PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
                     VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox')",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        (store, dir)
    }

    /// A body-ready message row in mailbox 1.
    pub(crate) fn ready_row(store: &Store, rowid: i64, message_id: i64, body: &str) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, sender, subject,
                        body_text, body_state, body_version)
                     VALUES (?1, 1, ?2, 'someone@example.test', 'A subject',
                        ?3, 'ready', 1)",
                    params![rowid, message_id, body],
                )
            })
            .unwrap()
            .unwrap();
    }

    /// A successful extraction LLM reply carrying the normal finish
    /// label — the default shape for fake LLMs.
    pub(crate) fn llm_ok(content: &str) -> crate::store::facts::layer1::LlmOk {
        crate::store::facts::layer1::LlmOk {
            content: content.to_string(),
            note: crate::store::facts::layer1::FinishNote::Stop,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ledger::{self, ClassificationKind, ClassificationSource};
    use crate::store::schema;
    use crate::store::testutil::scratch;

    const MAILBOX: &str = "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
         VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')";
    const MESSAGE: &str =
        "INSERT INTO messages (mail_rowid, mailbox_id, message_id) VALUES (10, 1, 1001)";

    #[test]
    fn reset_is_allowed_from_main_and_settings_only() {
        assert!(reset_allowed_from("main"));
        assert!(reset_allowed_from("settings"));
        assert!(!reset_allowed_from("overlay"));
        assert!(!reset_allowed_from("reply"));
    }

    #[test]
    fn ensure_open_is_idempotent_and_reports_counts() {
        let dir = scratch("lifecycle");
        let db = dir.join("anymatter.db");
        let store = Store::new(db.clone());

        let closed = store.status();
        assert!(!closed.active);
        assert_eq!(closed.schema_version, 0);
        assert_eq!(closed.messages, 0);
        assert_eq!(closed.last_open_unix_ms, 0);

        store.ensure_open(1_000).unwrap();
        store.ensure_open(1_100).unwrap();

        let writer = schema::open(&db).unwrap();
        writer.execute(MAILBOX, []).unwrap();
        writer.execute(MESSAGE, []).unwrap();
        ledger::set_classification(
            &writer,
            1001,
            ClassificationKind::Type,
            "receipt",
            ClassificationSource::Model,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            1_234,
        )
        .unwrap();
        drop(writer);

        let st = store.status();
        assert!(st.active);
        assert!(st.schema_version > 0);
        assert_eq!(st.messages, 1);
        assert_eq!(st.classifications, 1);
        assert_eq!(st.last_open_unix_ms, 1_000);
        assert!(st.last_error.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ensure_open_failure_is_recorded_not_fatal() {
        let dir = scratch("open-fail");
        let store = Store::new(dir.join("missing-dir").join("anymatter.db"));
        let err = store.ensure_open(1_000).unwrap_err();
        assert!(!err.is_empty());

        let st = store.status();
        assert!(!st.active);
        assert_eq!(st.messages, 0);
        assert_eq!(st.classifications, 0);
        assert_eq!(st.last_open_unix_ms, 0);
        assert_eq!(st.last_error.as_deref(), Some(err.as_str()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_files_removes_db_wal_and_shm() {
        let dir = scratch("reset-files");
        let db = dir.join("anymatter.db");
        for suffix in ["", "-wal", "-shm"] {
            let mut name = std::ffi::OsString::from(db.as_os_str());
            name.push(suffix);
            std::fs::write(&name, b"x").unwrap();
        }
        reset_files(&db).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let mut name = std::ffi::OsString::from(db.as_os_str());
            name.push(suffix);
            assert!(!Path::new(&name).exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn with_conn_requires_an_open_store() {
        let dir = scratch("with-conn");
        let store = Store::new(dir.join("anymatter.db"));
        assert!(store.with_conn(|_| 1).is_none());
        store.ensure_open(1_000).unwrap();
        assert_eq!(store.with_conn(|_| 1), Some(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The reopen reports whether THIS call opened the store, so a
    /// caller can rerun launch work that a failed startup open had
    /// skipped. Idempotent afterwards, and an unopenable db answers
    /// false instead of panicking.
    #[test]
    fn reopen_from_a_read_path_reports_whether_it_opened() {
        let dir = scratch("reopen-report");
        let db = dir.join("anymatter.db");
        {
            schema::open(&db).unwrap();
        }
        let store = Store::new(db.clone());
        assert!(
            store.reopen_if_closed_on_disk(1_000),
            "the db file exists and the store was closed"
        );
        assert!(
            !store.reopen_if_closed_on_disk(2_000),
            "an already-open store is not reopened"
        );
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        let unopenable = Store::new(blocker.join("anymatter.db"));
        assert!(!unopenable.reopen_if_closed_on_disk(3_000));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn poisoned_inner_lock_keeps_the_store_usable() {
        let dir = scratch("poison-lock");
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();

        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = store.inner.lock().unwrap();
            panic!("deliberate poison");
        }));
        std::panic::set_hook(prev_hook);
        assert!(poisoned.is_err(), "the mutex is poisoned");

        let st = store.status();
        assert!(st.active);
        assert!(st.last_error.is_none());
        let messages = store.with_conn(|conn| {
            conn.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
                .unwrap()
        });
        assert_eq!(messages, Some(0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn store_reset_wipes_files_and_reopens_empty() {
        let dir = scratch("store-reset");
        let db = dir.join("anymatter.db");
        let store = Store::new(db.clone());
        store.ensure_open(1_000).unwrap();
        let writer = schema::open(&db).unwrap();
        writer.execute(MAILBOX, []).unwrap();
        writer.execute(MESSAGE, []).unwrap();
        drop(writer);
        assert_eq!(store.status().messages, 1);

        let st = store.reset(2_000).unwrap();
        assert!(st.active);
        assert!(st.schema_version > 0);
        assert_eq!(st.messages, 0);
        assert_eq!(st.classifications, 0);

        let st2 = store.status();
        assert_eq!(st2.last_open_unix_ms, 2_000);
        assert!(st2.last_error.is_none());
        assert!(db.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn status_reports_derivation_wipe_only_after_one_happened() {
        let dir = scratch("wipe-status");
        let db = dir.join("anymatter.db");
        let fresh = Store::new(db.clone());
        fresh.ensure_open(1_000).unwrap();
        let st = fresh.status();
        assert_eq!(st.last_derivation_wipe_unix_ms, None);
        assert_eq!(st.last_derivation_wipe_scope, None);

        let writer = schema::open(&db).unwrap();
        writer.execute(MAILBOX, []).unwrap();
        writer.execute(MESSAGE, []).unwrap();
        // A ready body with unknown provenance — the pre-v5 legacy
        // shape — is re-derivation work surfaced through bookkeeping.
        writer
            .execute("UPDATE messages SET body_state = 'ready'", [])
            .unwrap();
        drop(writer);

        let wiped = Store::new(db.clone());
        wiped.ensure_open(5_000).unwrap();
        let st = wiped.status();
        assert_eq!(st.last_derivation_wipe_unix_ms, Some(5_000));
        assert_eq!(st.last_derivation_wipe_scope.as_deref(), Some("bodies"));
        assert_eq!(st.messages, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
